//! Fork-aware `gh` passthrough.
//!
//! This command executes `gh` directly, so the usual render/run split does not apply:
//! there is no knives result to render.
// allow: SIZE_OK: 3413 lines - single passthrough pipeline; splitting would separate resolution steps that read as one procedure.
use std::collections::BTreeMap;
use std::io::Read as _;
use std::os::unix::{
    fs::PermissionsExt as _,
    process::{CommandExt as _, ExitStatusExt as _},
};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::ledger::{inline_human_text, problem_human_text};

mod api_response;
mod call_log;
mod debug_trace;
mod receipt_auth;
mod receipt_text;

const DEFAULT_HOST: &str = "github.com";

const GIT_WRAPPER: &str = r#"#!/bin/bash
case "$1" in
    symbolic-ref)
        # Only intercept reads (HEAD is last arg), not writes (HEAD followed by ref).
        if [[ "${!#}" == "HEAD" ]]; then
            if [[ " $* " == *" --short "* ]]; then
                printf '%s\n' "$_JJ_BOOKMARK"
            else
                printf 'refs/heads/%s\n' "$_JJ_BOOKMARK"
            fi
            exit 0
        fi
        ;;
    rev-parse)
        if [[ "${!#}" == "HEAD" && " $* " == *" --abbrev-ref "* ]]; then
            printf '%s\n' "$_JJ_BOOKMARK"
            exit 0
        fi
        ;;
    branch)
        if [[ " $* " == *" --show-current "* ]]; then
            printf '%s\n' "$_JJ_BOOKMARK"
            exit 0
        fi
        ;;
esac
# Pass through every other invocation so gh's writes use the real git unchanged.
# The next git gets the PATH tail past this directory, not the full PATH: a shim
# below that finds "the real git" by scanning the whole PATH for content would
# otherwise pick this wrapper and exec back here forever. This directory comes
# from $0, not an inherited wrapper-dir variable: stacked gh shims overwrite
# that, and the wrappers then select each other forever.
_self_dir="${0%/*}"
_path=":$PATH:"
_tail="${_path#*:"$_self_dir":}"
# Not on PATH, or last on it: an empty PATH would send bash's search to the cwd.
if [[ "$_tail" == "$_path" || -z "$_tail" ]]; then
    echo "error: no git past $_self_dir on PATH" >&2
    exit 127
fi
PATH="${_tail%:}" exec git "$@"
"#;

const DETACHED_BOOKMARK: &str = "__jj_detached__";

/// Re-enters the gh shim when invoked directly, otherwise mints an app token when
/// routed, compensates for jj's detached HEAD on `gh pr`, and relays gh's output
/// bytes and exit code unchanged.
///
/// gh's stdin and stdout are the caller's own.
///
/// In an agent context each call that is not handed back to the shim appends
/// one record of itself ([`call_log`]).
///
/// Every successful execution path exits the process, making the `Infallible` success type
/// compiler-checked.
///
/// The one refusal this function prints names the shim it found on `PATH`
/// and what the kernel said about it: a path off disk and an OS message,
/// neither of them this process's words, so both reach the terminal escaped
/// ([`inline_human_text`] — an exec failure is one line). `gh`'s own
/// arguments are never printed here, and the "real gh not found" line is
/// this module's.
pub fn run(args: &[String]) -> anyhow::Result<std::convert::Infallible> {
    if let Some(shim) = reentry_shim() {
        // The shim applies the agent-context rules and the routing include, then
        // re-enters knives with the depth marker and KNIVES_REAL_GH set, so that pass
        // mints normally. Recursion is bounded by construction; the shim's depth
        // guard is the backstop. That pass, not this one, records the call.
        let error = Command::new(&shim).args(args).exec();
        eprintln!(
            "knives gh: cannot exec {}: {}",
            inline_human_text(&shim.display().to_string()),
            inline_human_text(&error.to_string())
        );
        std::process::exit(126);
    }
    // knives reads the call as gh's command finder and gh's built-in alias
    // do; gh gets the caller's own words.
    let read = as_gh_reads(args);
    let call = call_log::Call::start(&read, args);
    // A refusal of the arguments themselves comes before gh is looked up.
    let outcome = argument_refusal(&read).map_or_else(
        || run_gh(&read, args, &call),
        |refusal| {
            eprintln!("knives gh: {refusal}");
            Ok(1)
        },
    );
    // An error goes back to main, which prints it and exits with Incomplete.
    let code = outcome.as_ref().map_or_else(
        |_| i32::from(crate::cli::Exit::Incomplete.code()),
        |code| *code,
    );
    call.finish(code);
    std::process::exit(outcome?);
}

/// The words knives reads a call as: the caller's own, with two readings gh
/// makes before it runs a command.
///
/// - A call with flags before `api`, `search` or `co` reads as that word
///   first, then the words before it, then the words after it. gh's command
///   finder (cobra's `stripFlags`, [`cobra_command_index`]) skips the flags
///   ahead of the command, and cobra then parses them as the command's own,
///   so `gh --help=false api repos/acme/x` and `gh -X GET api repos/acme/x`
///   run gh api with those flags, and knives reads their endpoint, owner and
///   plain http URL as for `api` first.
/// - A call whose first word is then `co` reads as `pr checkout` and the
///   words after it. gh 2.98 writes the alias `co: pr checkout` into a fresh
///   config (`internal/config/config.go`), so an agent's gh has it. knives
///   expands no other alias: gh expands one after knives has read the call.
fn as_gh_reads(args: &[String]) -> std::borrow::Cow<'_, [String]> {
    let command_first = cobra_command_index(args, ROOT_BOOLEANS)
        .filter(|&at| at > 0)
        .and_then(|at| {
            let (before, command_on) = args.split_at_checked(at)?;
            let (command, after) = command_on.split_first()?;
            matches!(command.as_str(), "api" | "search" | "co").then(|| {
                std::iter::once(command)
                    .chain(before)
                    .chain(after)
                    .cloned()
                    .collect()
            })
        });
    let read = command_first.map_or(std::borrow::Cow::Borrowed(args), std::borrow::Cow::Owned);
    match read.split_first() {
        Some((first, rest)) if first == "co" => std::borrow::Cow::Owned(
            ["pr", "checkout"]
                .into_iter()
                .map(str::to_owned)
                .chain(rest.iter().cloned())
                .collect(),
        ),
        _ => read,
    }
}

/// [`run`]'s call once it is knives' own: gh's exit code, or knives' own
/// refusal's. knives reads `args` ([`as_gh_reads`]), and gh runs `words`,
/// the caller's own.
fn run_gh(args: &[String], words: &[String], call: &call_log::Call) -> anyhow::Result<i32> {
    let Ok(real_gh) = real_gh() else {
        eprintln!("knives gh: real gh not found");
        return Ok(127);
    };
    let mut gh = Command::new(real_gh);
    if is_auth_command(args) {
        return Ok(run_auth(&mut gh, words));
    }
    let cwd = std::env::current_dir()?;
    // The target a watching call re-mints for when it outlives its token; only a
    // token knives minted can be renewed, never an inherited GH_TOKEN.
    let mut checkout_guess = None;
    let renew = match routed_token(args, &cwd) {
        Err(code) => return Ok(code),
        Ok(None) => None,
        Ok(Some(routed)) => {
            call.minted(
                &routed.minted.profile,
                credential_path(&routed.target).and_then(|path| path.split('/').next()),
                &routed.minted.token,
            );
            gh.env("GH_TOKEN", routed.minted.token);
            if routed.checkout_guess {
                checkout_guess = Some(routed.target.clone());
            }
            restarts_on_fresh_token(args).then_some(routed.target)
        }
    };
    let renew = renew.as_deref();
    let capture = call.records().then(|| api_capture(args)).flatten();
    if call.trace(capture.is_some()) == debug_trace::Mode::Strip {
        gh.env("GH_DEBUG", "api");
    }
    let Some((subcommand, _)) = pr_for_bookmark_compensation(words, capture) else {
        set_child_args(&mut gh, words, capture);
        return Ok(match checkout_guess {
            Some(target) => {
                gh_exit_code_naming_a_guessed_route(&mut gh, (&target, &cwd), call, capture)
            }
            None if capture.is_some() => run_with_stderr(&mut gh, call, capture).0,
            None => gh_exit_code(&mut gh, renew, Some(call)),
        });
    };
    // Unlike the shim, non-PR calls bypass this read-only probe: only PR calls use
    // its result, so delaying it preserves gh arguments while avoiding needless work.
    // `--ignore-working-copy`: a snapshot would take the repository-wide jj lock.
    let in_jj_repo = jj_command(&cwd)
        .args(["root", "--ignore-working-copy"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !in_jj_repo {
        gh.args(words);
        return Ok(gh_exit_code(&mut gh, renew, Some(call)));
    }

    let bookmark = current_bookmark(&cwd);
    let arguments = match subcommand.as_str() {
        "create" if !has_head_flag(words) => {
            let Some(bookmark) = bookmark.as_deref() else {
                return Ok(no_bookmark());
            };
            let mut arguments = words.to_vec();
            // Before a `--` terminator: after it gh reads every word as a positional.
            let end = before_terminator(words).len();
            arguments.insert(end, bookmark.to_owned());
            arguments.insert(end, "--head".to_owned());
            arguments
        }
        "view" | "checks" | "diff" | "merge" | "checkout" | "edit" | "comment" | "ready"
        | "review" | "update-branch"
            if !has_positional_target(&subcommand, words) =>
        {
            let Some(bookmark) = bookmark.as_deref() else {
                return Ok(no_bookmark());
            };
            inject_positional(words, &subcommand, bookmark)
        }
        _ => words.to_vec(),
    };
    let wrapper = tempfile::tempdir()?;
    std::fs::set_permissions(wrapper.path(), std::fs::Permissions::from_mode(0o700))?;
    let git = wrapper.path().join("git");
    std::fs::write(&git, GIT_WRAPPER)?;
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755))?;
    // The wrapper finds its own PATH entry by string comparison with `${0%/*}`, and
    // gh (Go's `exec.LookPath`) hands it a lexically cleaned `$0`; a TMPDIR spelled
    // `/tmp//` or `/tmp/./` would otherwise never match. Collecting the components
    // is that same cleaning.
    let mut path = wrapper
        .path()
        .components()
        .collect::<PathBuf>()
        .into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    gh.args(&arguments).env("PATH", path).env(
        "_JJ_BOOKMARK",
        bookmark.as_deref().unwrap_or(DETACHED_BOOKMARK),
    );
    Ok(gh_exit_code(&mut gh, renew, Some(call)))
}

/// Jujutsu bookmark compensation is for an explicit `pr` command. Use the
/// caller's word order so an expanded `co` and words inside flags cannot opt in.
fn pr_for_bookmark_compensation(
    words: &[String],
    capture: Option<ApiCapture>,
) -> Option<(String, usize)> {
    let at = cobra_command_index(words, ROOT_BOOLEANS)?;
    if capture.is_some() || words.get(at)?.as_str() != "pr" {
        return None;
    }
    pr_subcommand(words)
}

/// Gives gh the caller's own words, with `--include` right after `api` when
/// knives captures the response ([`ApiCapture::AddInclude`]). `api` comes
/// after any leading flags ([`cobra_command_index`]), so `gh -X GET api
/// <endpoint>` runs as `gh -X GET api --include <endpoint>`.
fn set_child_args(gh: &mut Command, words: &[String], capture: Option<ApiCapture>) {
    if matches!(capture, Some(ApiCapture::AddInclude))
        && let Some(at) = cobra_command_index(words, ROOT_BOOLEANS)
        && let Some((through_command, rest)) = words.split_at_checked(at + 1)
    {
        gh.args(through_command).arg("--include").args(rest);
    } else {
        gh.args(words);
    }
}

/// A `gh auth` call: gh's exit code, or the refusal of one that would reach
/// GitHub with no token where the session requires one ([`without_app_token`]).
/// It runs verbatim, and before the PR scanner: `gh auth token --hostname pr
/// --user view` would otherwise read as `gh pr view` and die on a bookmark it
/// never needed.
fn run_auth(gh: &mut Command, args: &[String]) -> i32 {
    let cwd = std::env::current_dir().ok();
    if let Err(code) = without_app_token(NoAppToken::Auth, args, cwd.as_deref()) {
        return code;
    }
    gh.args(args);
    gh_exit_code(gh, None, None)
}

/// A routed call's minted App token and the target it was minted for.
struct Routed {
    minted: Minted,
    target: String,
    /// The checkout alone chose the target, for a GraphQL call that names no
    /// owner and no repository: a node id names neither, so the token may be
    /// for another owner than the node's.
    checkout_guess: bool,
}

/// Whether knives picks this call's token: `GH_TOKEN` is unset, or, in an
/// agent session, empty while the call carries no other credential of the
/// caller's. gh reads an empty `GH_TOKEN` as unset and falls back to
/// `GITHUB_TOKEN`, an `Authorization` header, or else its config's login,
/// which for a person is the way past App routing, and for an agent session
/// is the placeholder GitHub refuses; so there it is routed as if unset.
fn routes_by_app_token(args: &[String], cwd: &Path) -> bool {
    std::env::var_os("GH_TOKEN").is_none_or(|token| {
        token.is_empty()
            && call_log::agent_context()
            && matches!(
                receipt_auth::Auth::for_args(args, Some(cwd)),
                receipt_auth::Auth::Config { .. }
            )
    })
}

/// The App token this call runs with and the target it was minted for, or None
/// to leave gh on its own auth ([`without_app_token`]): a `GH_TOKEN` the
/// caller set is the caller's choice, so knives routes nothing then, except
/// an empty one in an agent session ([`routes_by_app_token`]). Err carries
/// the exit code when the checkout's git cannot be read, the helper refuses,
/// or [`without_app_token`] refuses a call that would reach GitHub with no
/// token: gh does not run.
///
/// What git said when the checkout's remotes could not be read comes from
/// outside this process and reaches the terminal escaped (several lines when
/// git wraps its advice, so [`problem_human_text`]).
fn routed_token(args: &[String], cwd: &Path) -> Result<Option<Routed>, i32> {
    // A call gh answers without GitHub needs no token: knives asks no helper.
    if no_target_remedy(args).is_none() {
        return Ok(None);
    }
    if !routes_by_app_token(args, cwd) {
        without_app_token(NoAppToken::CallerToken, args, Some(cwd))?;
        return Ok(None);
    }
    // gh sends the GH_TOKEN knives exports only to a GitHub host as written,
    // and only with no Authorization header or URL user of the caller's; and
    // an App token is for github.com alone. So knives mints none for a call
    // gh sends anywhere else, in every session: gh would send a github.com
    // token to a `*.ghe.com` host, and a helper's refusal would stop a call
    // that runs on the caller's own enterprise token. Without a token the
    // call is refused where the session requires one ([`without_app_token`]).
    let elsewhere = (!receipt_auth::Auth::for_args(args, Some(cwd)).reads_gh_token())
        .then_some(NoAppToken::OtherHost)
        .or_else(|| (!reaches_github_api(args, cwd)).then_some(NoAppToken::NotGitHub));
    if let Some(why) = elsewhere {
        without_app_token(why, args, Some(cwd))?;
        return Ok(None);
    }
    let resolved = match resolve_target_url(args, cwd) {
        Ok(resolved) => resolved,
        Err(error) => {
            // A checkout whose git is broken is not an unrouted target:
            // falling through would run gh on ambient auth, and an agent
            // session has none, so the agent would see gh's login error
            // instead of git's.
            eprintln!("knives gh: {}", problem_human_text(&error.to_string()));
            return Err(1);
        }
    };
    let target = match resolved {
        Some(Named::Target(target)) => target,
        Some(Named::Refused) => {
            without_app_token(NoAppToken::NotALogin, args, Some(cwd))?;
            return Ok(None);
        }
        None => {
            without_app_token(NoAppToken::NoTarget, args, Some(cwd))?;
            return Ok(None);
        }
    };
    match mint_token(&target, required_token_lifetime(args)) {
        Mint::Token(minted) => Ok(Some(Routed {
            minted,
            checkout_guess: is_ownerless_graphql(args),
            target,
        })),
        Mint::Refused(code) => Err(code),
        Mint::Unrouted => {
            without_app_token(NoAppToken::Unrouted(&target), args, Some(cwd))?;
            Ok(None)
        }
    }
}

/// The variable that makes a session require a token for each gh call that
/// reaches GitHub, when it is set, not empty and not `0`. The agent gh shim
/// sets it: an agent session has no login of its own for gh to fall back on,
/// and a call with no token gets GitHub's anonymous answers (a 404 for a
/// private repository, the anonymous rate limit) instead of a refusal that
/// says why.
const REQUIRE_TOKEN_ENV: &str = "KNIVES_GH_REQUIRE_TOKEN";

fn token_required() -> bool {
    std::env::var_os(REQUIRE_TOKEN_ENV).is_some_and(|value| !value.is_empty() && value != "0")
}

/// Why a call runs with no App token knives minted.
#[derive(Debug, Clone, Copy)]
enum NoAppToken<'a> {
    /// The caller set `GH_TOKEN`, so knives routes nothing (an empty one
    /// only outside an agent session: [`routes_by_app_token`]).
    CallerToken,
    /// Nothing names the call's repository or owner.
    NoTarget,
    /// The target's owner is no GitHub login.
    NotALogin,
    /// No credential helper knives can be sure git runs gave a token for
    /// this target.
    Unrouted(&'a str),
    /// A `gh auth` call, which knives passes to gh as it is.
    Auth,
    /// gh sends no `GH_TOKEN` with the call: it goes to another host, or it
    /// carries an Authorization header or URL user of the caller's.
    OtherHost,
    /// gh sends the call to a host other than github.com, or the `gh api`
    /// endpoint is a full URL that is not an https URL of GitHub's API
    /// hosts ([`reaches_github_api`]).
    NotGitHub,
}

/// What an agent session reads when knives refuses a call no App token
/// routes: why gh did not run, and that its access is not lost, so no other
/// credential is the fix. Before knives refused these calls, agents read
/// gh's `HTTP 401: Bad credentials` and `gh auth status`'s "token is
/// invalid" as lost access, and asked a person for that person's GitHub
/// token through the secrets broker.
const AGENT_NO_LOGIN: &str = "An agent session has no gh login of its own, so knives did not run gh, which would fail (GitHub answers the placeholder login in its config with HTTP 401 Bad credentials). This is not lost access: do not request a broker key or a person's token, and do not set GH_TOKEN.";

/// Says why a call runs with no App token where that helps the caller, and
/// returns Ok to run it, or refuses it with Err(1). Only a call that reaches
/// GitHub ([`no_target_remedy`] names a remedy) is refused, in two cases.
/// When the session requires a token ([`token_required`]), a call that
/// carries no token of the caller's
/// ([`receipt_auth::Auth::carries_caller_token`]) would run with no token at
/// all. In an agent session ([`call_log::agent_context`]), a call with no
/// target, a target whose owner is no GitHub login, or a target no helper
/// answered for, that carries no credential of the caller's, would run on
/// the placeholder login in the session's gh config, which GitHub answers
/// with HTTP 401 Bad credentials.
///
/// The directory the call runs in and the target no token routes
/// ([`target_display`]) reach the terminal escaped ([`inline_human_text`]);
/// every other word is this module's own.
fn without_app_token(why: NoAppToken<'_>, args: &[String], cwd: Option<&Path>) -> Result<(), i32> {
    let remedy = no_target_remedy(args);
    let agent = call_log::agent_context();
    let required = token_required();
    let no_target = || {
        format!(
            "no target repository (no -R/--repo flag, no <owner>/<repo> argument, no owner in the api path, and no GitHub remote in {})",
            cwd.map_or_else(
                || "this directory".to_owned(),
                |cwd| inline_human_text(&cwd.display().to_string())
            )
        )
    };
    let auth = || receipt_auth::Auth::for_args(args, cwd);
    let refused = if required {
        !auth().carries_caller_token()
    } else {
        agent
            && matches!(
                why,
                NoAppToken::NoTarget | NoAppToken::NotALogin | NoAppToken::Unrouted(_)
            )
            && matches!(auth(), receipt_auth::Auth::Config { .. })
    };
    if let Some(remedy) = remedy
        && refused
    {
        let (reason, remedy) = match why {
            NoAppToken::CallerToken => (
                "GH_TOKEN is set, so knives mints no App token, and gh reads no token of the caller's for this call".to_owned(),
                "Unset GH_TOKEN, so that knives routes an App token.",
            ),
            NoAppToken::NoTarget => (no_target(), remedy),
            NoAppToken::NotALogin => (
                "the target's owner is no GitHub login, so no App token routes this call"
                    .to_owned(),
                "name the repository as <owner>/<repo>, where <owner> is a GitHub login.",
            ),
            NoAppToken::Unrouted(target) => (
                format!(
                    "no App token for {}: git's credential helper for {DEFAULT_HOST} is not gh-app-token (credential.https://{DEFAULT_HOST}/.helper = !gh-app-token <profile> after that key's last reset), or it answered with no token",
                    inline_human_text(&target_display(target))
                ),
                "See Token export in knives' README.",
            ),
            NoAppToken::Auth => (
                "knives mints no App token for gh auth, and no token of the caller's reaches it"
                    .to_owned(),
                remedy,
            ),
            NoAppToken::OtherHost => (
                "knives mints no App token for this call: it goes to another host (by --hostname, GH_HOST or a repository's host), for which gh reads GH_ENTERPRISE_TOKEN or its config, not GH_TOKEN; or it carries an Authorization header or URL user of the caller's that holds no credential; or its URL writes GitHub's API host with a port or a trailing dot, which knives does not read as GitHub's API (gh 2.98 sends no GH_TOKEN there; gh 2.106 drops a port and sends GH_TOKEN, yet not knives' token)".to_owned(),
                "Write GitHub's API host with no port or trailing dot, or pass a credential gh sends to that host.",
            ),
            NoAppToken::NotGitHub => (
                format!(
                    "knives mints an App token only for a call gh sends to {DEFAULT_HOST}, and for a full URL endpoint only when it is an https URL of api.{DEFAULT_HOST} or uploads.{DEFAULT_HOST}; this call goes elsewhere (by --hostname, GH_HOST, a repository's, selector's or fork source's host, or its URL)"
                ),
                "Pass a credential of your own that gh sends to that host, or, for a repository on GitHub, write its endpoint as a path (gh api repos/<owner>/<repo>).",
            ),
        };
        let required = if required {
            format!(" This session requires a token ({REQUIRE_TOKEN_ENV}), so gh does not run.")
        } else {
            String::new()
        };
        let agent = if agent {
            format!(" {AGENT_NO_LOGIN}")
        } else {
            String::new()
        };
        eprintln!("knives gh: {reason}; {remedy}{required}{agent}");
        return Err(1);
    }
    match why {
        NoAppToken::NotALogin => eprintln!(
            "knives gh: the target's owner is no GitHub login, so no App token routes this call; gh runs on its own auth."
        ),
        NoAppToken::NoTarget => {
            if let Some(remedy) = remedy {
                if agent {
                    eprintln!("knives gh: {}; {remedy}", no_target());
                } else {
                    eprintln!(
                        "knives gh: {}; {remedy} Setting GH_TOKEN bypasses App routing.",
                        no_target()
                    );
                }
            }
        }
        NoAppToken::CallerToken
        | NoAppToken::Unrouted(_)
        | NoAppToken::Auth
        | NoAppToken::OtherHost
        | NoAppToken::NotGitHub => {}
    }
    Ok(())
}

/// A target URL as a diagnostic shows it: host and path, without the user
/// and password a `-R https://user:password@host/owner/repo` carries, and
/// without anything from the first `?` or `#` on, wherever it stands. When
/// what is left is not a plain host name followed by an owner and repository
/// of the characters GitHub allows (a malformed URL may leave a password where
/// the host or a port would be), a fixed phrase stands in for it.
fn target_display(url: &str) -> String {
    const FALLBACK: &str = "the repository it names";
    let rest = url.strip_prefix("https://").unwrap_or(url);
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let rest = rest.rsplit_once('@').map_or(rest, |(_, after)| after);
    let Some((host, path)) = rest.split_once('/') else {
        return FALLBACK.to_owned();
    };
    let plain_host = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    let segments: Vec<&str> = path.split('/').collect();
    let plain_path = segments.len() >= 2
        && segments.iter().all(|segment| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        });
    if plain_host && plain_path {
        format!("https://{host}/{path}")
    } else {
        FALLBACK.to_owned()
    }
}

/// knives' refusal of a call whose arguments it does not run, or None: a
/// gh api call that names a plain http URL ([`names_plain_http_url`]; a
/// call with flags before `api` reads as `api` first, [`as_gh_reads`]), a
/// call gh sends to `github.localhost` over plain http
/// ([`receipt_auth::plain_http`]; a call gh answers without GitHub,
/// [`no_target_remedy`], sends nothing there), or a call that reaches
/// GitHub while `GH_HOST` or `GH_REPO` names `github.localhost`
/// ([`environment_names_github_localhost`]) or while gh's hosts.yml or a
/// remote of the checkout does. Each runs before any mint, whatever token
/// the caller holds, and names no argument: an argument can carry a
/// credential.
fn argument_refusal(args: &[String]) -> Option<String> {
    if names_plain_http_url(args) {
        return Some(
            "this gh api call names a plain http:// URL, which gh would send credentials to unencrypted, so gh does not run. Use https:// instead."
                .to_owned(),
        );
    }
    if no_target_remedy(args).is_some() && receipt_auth::plain_http(args, None) {
        return Some(
            "gh would send this call to github.localhost over plain http, credentials included, so gh does not run."
                .to_owned(),
        );
    }
    if no_target_remedy(args).is_some() && environment_names_github_localhost() {
        return Some(
            "GH_HOST or GH_REPO names github.localhost or a subdomain of it, whose API gh reaches over plain http, credentials included, so gh does not run."
                .to_owned(),
        );
    }
    if no_target_remedy(args).is_some() && receipt_auth::config_names_github_localhost(None) {
        return Some(
            "gh's hosts.yml or a git remote of this checkout names github.localhost or a subdomain of it, whose API gh reaches over plain http, credentials included, so gh does not run."
                .to_owned(),
        );
    }
    None
}

/// Whether `GH_HOST` or `GH_REPO` names a host of the `github.localhost`
/// family, in any case: `github.localhost` itself or any subdomain of it.
/// gh 2.98 reaches that host's API over plain http
/// (`internal/ghinstance/host.go`), and it normalizes a repository's or
/// `GH_HOST`'s host in the family to `github.localhost`, so a subdomain
/// reaches it too. [`receipt_auth::plain_http`] follows the hosts knives
/// reads from the arguments (`--hostname`, a repository's or selector's
/// host, a fork's source). An argument word that holds the name as text,
/// such as a search term or a template, names no host, and gh sends such a
/// call to GitHub over https.
fn environment_names_github_localhost() -> bool {
    ["GH_HOST", "GH_REPO"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .any(|value| text_names_github_localhost(&value))
}

/// Whether `text` names a host of the `github.localhost` family, in any
/// case.
pub(super) fn text_names_github_localhost(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower
        .match_indices("github.localhost")
        .any(|(at, _)| host_starts_at(&lower, at))
}

/// Whether a host name, or a label of one, may start at byte `at` of
/// `word`: at its start, after a `.`, or after a character no host name
/// holds.
fn host_starts_at(word: &str, at: usize) -> bool {
    match word.get(..at).unwrap_or_default().chars().next_back() {
        None | Some('.') => true,
        Some(other) => !(other.is_ascii_alphanumeric() || other == '-'),
    }
}

/// Whether this `gh api` call names a plain `http://` URL. gh 2.98 sends
/// such a URL as it is, unencrypted: with `GH_TOKEN` to a GitHub host, and
/// with the caller's enterprise token to any other (measured through a
/// proxy). Every word gh may take as the endpoint counts, in any case.
fn names_plain_http_url(args: &[String]) -> bool {
    api_positionals(args).into_iter().any(|word| {
        word.get(.."http://".len())
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"))
    })
}

/// The words of a `gh api` call that are neither flags nor their values: the
/// endpoint, and any more, which gh refuses. Each word after `--` is one, and
/// so is a lone `-` (pflag reads it as a positional).
fn api_positionals(args: &[String]) -> Vec<&str> {
    let mut positionals = Vec::new();
    let Some(("api", rest)) = args
        .split_first()
        .map(|(first, rest)| (first.as_str(), rest))
    else {
        return positionals;
    };
    let mut words = rest.iter();
    while let Some(word) = words.next() {
        if word == "--" {
            positionals.extend(words.map(String::as_str));
            break;
        }
        if word == "-" || !word.starts_with('-') {
            positionals.push(word.as_str());
        } else if leaves_value_to_next(API_VALUE_FLAGS, word) {
            words.next();
        }
    }
    positionals
}

/// The boolean flags of gh's root command (gh 2.98): `--help`, which every
/// command inherits, and `--version`.
const ROOT_BOOLEANS: &[&str] = &["help", "version"];

/// The index of the word cobra's command finder (`stripFlags`) takes as the
/// command below the one whose boolean long flags are `booleans`, or None
/// when it finds none (`--` comes first, or a flag takes the last word).
/// Any other `--flag` written without `=`, and every two-letter `-x`
/// (gh's commands define no shorthand at that level, so `-h` too), takes
/// the next word as its value; any other word that starts with `-` is
/// skipped. So `gh -X GET api <url>` runs `gh api`, and `gh -h api <url>`
/// runs a command named `<url>`.
fn cobra_command_index(args: &[String], booleans: &[&str]) -> Option<usize> {
    let mut index = 0;
    while let Some(word) = args.get(index) {
        let takes_next = match word.strip_prefix("--") {
            Some("") => return None,
            Some(name) => !name.contains('=') && !booleans.contains(&name),
            None => word.len() == 2 && word.starts_with('-') && word != "-=",
        };
        if takes_next {
            // cobra stops when no more than one word follows the flag.
            if args.len() - index <= 2 {
                return None;
            }
            index += 2;
            continue;
        }
        if !word.is_empty() && !word.starts_with('-') {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// Whether gh shows help for this call and sends no request. For API, search,
/// and PR checkout, skip the command's known flag values before reading help.
/// Else a flag word may take the next word as its value (`gh issue list -a
/// --help` lists the issues assigned to `--help`). There a help flag can clear
/// help but only sets it when it follows neither a possible value-taking
/// flag nor a possible terminator.
/// `-h` is a value flag in gh auth (`--hostname`), gh config (`--host`) and
/// gh repo create|edit (`--homepage`), so in those groups only a last `-h`
/// sets help: with no value, it is help or an error.
fn asks_for_help(args: &[String]) -> bool {
    let is_true = |value: &str| matches!(value, "1" | "t" | "T" | "true" | "TRUE" | "True");
    let value_flags = match args.first().map(String::as_str) {
        Some("api") => Some(API_VALUE_FLAGS),
        Some("search") => Some(SEARCH_VALUE_FLAGS),
        Some("pr")
            if args
                .get(1)
                .is_some_and(|word| matches!(word.as_str(), "checkout" | "co")) =>
        {
            Some(CHECKOUT_VALUE_FLAGS)
        }
        _ => None,
    };
    if let Some(value_flags) = value_flags {
        let value_flags = value_flags.iter().copied();
        let mut words = args.iter().map(String::as_str);
        let mut help = false;
        while let Some(word) = words.next() {
            match word {
                "--" => break,
                flag if short_flags_ask_for_help(&value_flags, flag) => return true,
                "--help" => help = true,
                flag if find_value_flag(&value_flags, flag, true)
                    .is_some_and(|(_, attached)| attached.is_none()) =>
                {
                    words.next();
                }
                flag => {
                    if let Some(value) = flag.strip_prefix("--help=") {
                        help = is_true(value);
                    }
                }
            }
        }
        return help;
    }
    let h_may_take_value = matches!(
        args.first().map(String::as_str),
        Some("auth" | "config" | "repo")
    );
    let mut help = false;
    let mut previous: Option<&str> = None;
    let mut may_set = true;
    let takes_previous = |previous: Option<&str>| {
        previous.is_some_and(|previous| previous.starts_with('-') && !previous.contains('='))
    };
    for (index, word) in args.iter().enumerate() {
        if word == "--" {
            if !(may_set && takes_previous(previous)) {
                break;
            }
            may_set = false;
        }
        let set = match word.as_str() {
            "--help" => Some(true),
            "-h" => (!h_may_take_value || index + 1 == args.len()).then_some(true),
            _ => word.strip_prefix("--help=").map(is_true),
        };
        match set {
            Some(true) if may_set && !takes_previous(previous) => help = true,
            Some(false) => help = false,
            Some(true) | None => {}
        }
        previous = Some(word);
    }
    help && !args.iter().any(|word| {
        word.strip_prefix("--help=")
            .is_some_and(|value| !is_true(value))
    })
}

/// Whether a word of single-dash flags shows gh's help. gh defines `--help`
/// with no shorthand, so pflag answers an `h` it reads as a flag letter with
/// help at once (`-h`, `-h=false`, `-ih`), before it reads any later
/// `--help=false`. A letter of a flag that takes a value takes the rest of the
/// word as that value (`-Xh`).
fn short_flags_ask_for_help<'flag>(
    value_flags: &(impl Iterator<Item = &'flag str> + Clone),
    word: &str,
) -> bool {
    let Some(letters) = word
        .strip_prefix('-')
        .filter(|letters| !letters.is_empty() && !letters.starts_with('-'))
    else {
        return false;
    };
    for letter in letters.chars() {
        if letter == 'h' {
            return true;
        }
        let mut name = [0; 4];
        let name: &str = letter.encode_utf8(&mut name);
        if value_flags
            .clone()
            .any(|flag| flag.strip_prefix('-') == Some(name))
        {
            return false;
        }
    }
    false
}

/// Whether this is a `gh api graphql` call in which knives finds no owner and
/// no repository (none in the query or its fields, no `GH_REPO`), so only the
/// checkout routes it. A mutation that takes a node id
/// (`enqueuePullRequest`, `archivePullRequest`, …) is such a call. The node
/// id's repository cannot be known without a request: a GitHub node id holds
/// at most the repository's database id, never its owner.
fn is_ownerless_graphql(args: &[String]) -> bool {
    api_endpoint(args) == Some("graphql")
        && owner_from_api_args(args).is_none()
        && named_repository(args).is_none()
}

/// The flags of `gh api` that take their value as the next argument when
/// written without `=` (gh 2.98 `gh api --help`).
const API_VALUE_FLAGS: &[&str] = &[
    "-F",
    "--field",
    "-f",
    "--raw-field",
    "-H",
    "--header",
    "-X",
    "--method",
    "-q",
    "--jq",
    "-t",
    "--template",
    "-p",
    "--preview",
    "--input",
    "--cache",
    "--hostname",
];

/// The endpoint of a `gh api` call: its first positional
/// ([`api_positionals`]), which follows `--` when the call has one, and may
/// be a lone `-`, after which gh still reads flags (`gh api - --hostname
/// <host>`).
fn api_endpoint(args: &[String]) -> Option<&str> {
    api_positionals(args).into_iter().next()
}

#[derive(Debug, Clone, Copy)]
enum ApiCapture {
    AddInclude,
    KeepInclude,
}

/// Adding `--include` to a single, noninteractive API call leaves its body
/// format alone. It changes REST pagination and piped output changes gh's
/// terminal behaviour, so those calls keep their original streams.
fn api_capture(args: &[String]) -> Option<ApiCapture> {
    use std::io::IsTerminal as _;
    if api_endpoint(args).is_none()
        || std::io::stdout().is_terminal()
        || ["GH_FORCE_TTY", "CLICOLOR_FORCE"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
    {
        return None;
    }
    let mut capture = ApiCapture::AddInclude;
    let mut flags = before_terminator(args).iter().skip(1);
    while let Some(argument) = flags.next() {
        if argument.starts_with("-i=") {
            return None;
        }
        // `-i` can precede a shorthand that takes a value, as in `-iq .`.
        if argument.starts_with("-i") {
            capture = ApiCapture::KeepInclude;
        }
        if leaves_value_to_next(API_VALUE_FLAGS, argument) {
            flags.next();
            continue;
        }
        match argument.as_str() {
            "-i" | "--include" | "--include=true" => capture = ApiCapture::KeepInclude,
            "--paginate=false" | "--slurp=false" | "--silent=false" | "--verbose=false" => {}
            flag => {
                let name = flag.split_once('=').map_or(flag, |(name, _)| name);
                if matches!(
                    name,
                    "--include"
                        | "--paginate"
                        | "--slurp"
                        | "--silent"
                        | "--verbose"
                        | "-h"
                        | "--help"
                ) {
                    return None;
                }
            }
        }
    }
    Some(capture)
}

/// What gh writes when GitHub finds no node for a GraphQL node id, as
/// `gh: Could not resolve to a node with the global id of '<id>'.`
fn is_unresolved_node(text: &[u8]) -> bool {
    let text = String::from_utf8_lossy(text);
    text.contains("Could not resolve to ") && text.contains("with the global id")
}

/// Keep the beginning of the line for the message and the end for a status
/// that gh appends after it.
const STDERR_LINE_KEPT: usize = 8 * 1024;
const STDERR_STATUS_KEPT: usize = 512;

/// Copies gh's `stderr` through to ours, each piece as it arrives, so a prompt
/// without a newline shows at once, and reads each line of gh's own output:
/// `call`'s record keeps a rate refusal the line names. gh's trace, when
/// knives asked for it, is held back and read for GitHub's answer
/// ([`debug_trace`]). True when a line says GitHub found no node
/// ([`is_unresolved_node`]). Reads to the end even when our own stderr is
/// gone, so gh never blocks on a full pipe.
fn relay_stderr(mut stderr: std::process::ChildStderr, call: &call_log::Call) -> bool {
    use std::io::Write as _;
    let mut buffer = [0_u8; 8192];
    let mut unresolved = false;
    let mut trace = debug_trace::Filter::new(call.trace_mode());
    let mut relayed = Vec::new();
    let mut read_line = |text: &[u8], end: &[u8]| {
        unresolved = unresolved || is_unresolved_node(text);
        call.saw_stderr_line(text, end);
    };
    loop {
        let read = match stderr.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        trace.feed(
            buffer.get(..read).unwrap_or_default(),
            &mut relayed,
            &mut read_line,
        );
        let _ = std::io::stderr().write_all(&relayed);
        relayed.clear();
        for traced in trace.take_traced() {
            call.saw_trace(traced);
        }
    }
    trace.finish(&mut relayed, &mut read_line);
    let _ = std::io::stderr().write_all(&relayed);
    for traced in trace.take_traced() {
        call.saw_trace(traced);
    }
    unresolved
}

/// Runs gh for a call whose target only the checkout chose
/// ([`Routed::checkout_guess`]), copying each piece of its stderr through as
/// it arrives, so a prompt without a newline shows at once. When gh fails
/// because GitHub found no node, one more stderr line names the owner knives
/// routed to, where that owner came from, and how to name the node's
/// repository: GitHub's answer for a node of another owner is the same as
/// for a node that does not exist.
///
/// That line's three values are not this process's words: the target, and
/// the owner taken from it, were read off the checkout's git remote (a call
/// that named either would not be a guessed route), and the directory comes
/// off disk. Each is one line, so each reaches the terminal through
/// [`inline_human_text`], and the target shows as its repository alone
/// ([`route_repository`]), never the remote URL's user part. gh's own
/// stderr is copied through a pipe as gh wrote it, and knives rewrites none
/// of it; its stdout is the caller's own.
fn gh_exit_code_naming_a_guessed_route(
    gh: &mut Command,
    (target, cwd): (&str, &Path),
    call: &call_log::Call,
    capture: Option<ApiCapture>,
) -> i32 {
    use std::io::Write as _;
    let (code, unresolved) = run_with_stderr(gh, call, capture);
    if code != 0 && unresolved {
        let repository = route_repository(target);
        let owner = repository.split('/').next().unwrap_or_default();
        let _ = writeln!(
            std::io::stderr(),
            "knives gh: GitHub found no node for this call. knives found no owner or repository in the call, so it ran it as the GitHub App of owner {}, which the checkout in {} chose ({}). GitHub gives the same answer for a node in a repository of another owner. Run the call again with GH_REPO=<owner>/<repo> of the node's repository set (gh api takes no -R), or from a checkout of that repository.",
            inline_human_text(owner),
            inline_human_text(&cwd.display().to_string()),
            inline_human_text(repository)
        );
    }
    code
}

/// The repository a route's target names, as `<owner>/<repo>`: its
/// credential path up to any `?` or `#`, without `.git`. A remote URL's
/// user part, query string or fragment may hold a credential, so a line
/// that names a route shows this, never the target.
fn route_repository(target: &str) -> &str {
    let path = credential_path(target).unwrap_or_default();
    let path = path.split(['?', '#']).next().unwrap_or_default();
    path.strip_suffix(".git").unwrap_or(path)
}

fn run_with_stderr(
    gh: &mut Command,
    call: &call_log::Call,
    capture: Option<ApiCapture>,
) -> (i32, bool) {
    gh.stdin(Stdio::inherit()).stderr(Stdio::piped());
    if capture.is_some() {
        gh.stdout(Stdio::piped());
    }
    let Ok(mut child) = gh.spawn() else {
        return (gh_not_found(), false);
    };
    let stderr = child.stderr.take();
    let (unresolved, stdout_result) = if let Some((stdout, capture)) =
        child.stdout.take().zip(capture)
    {
        std::thread::scope(|scope| {
            let stderr_relay = stderr.map(|stream| scope.spawn(move || relay_stderr(stream, call)));
            let stdout_result =
                api_response::relay(stdout, matches!(capture, ApiCapture::KeepInclude), call);
            (
                stderr_relay.is_some_and(|relay| relay.join().unwrap_or(false)),
                stdout_result,
            )
        })
    } else {
        (
            stderr.is_some_and(|stream| relay_stderr(stream, call)),
            Ok(()),
        )
    };
    let status = child.wait();
    let mut code = status
        .as_ref()
        .map_or_else(|_| gh_not_found(), |status| exit_code(*status));
    match stdout_result {
        Ok(()) => {}
        // The caller closed stdout. Without knives gh writes to it itself and
        // ends by SIGPIPE on its next write, and says nothing; the relay closed
        // gh's stdout for that, so only a gh that wrote its last byte first
        // still exits by itself.
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {
            if !status.is_ok_and(|status| status.signal().is_some()) {
                code = 128 + rustix::process::Signal::PIPE.as_raw();
            }
        }
        Err(error) => {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "knives gh: could not relay stdout: {error}"
            );
            if code == 0 {
                code = 1;
            }
        }
    }
    (code, unresolved)
}

/// What names a repository for this command when nothing routed it, or None for
/// a call that runs with no login and so needs no target: a local command,
/// help ([`asks_for_help`]), or gh's root command alone. Only
/// the commands in the `-R` arm take `-R`; gh rejects it elsewhere as an unknown
/// flag. Account-wide commands have no repository to route by, and an App token
/// cannot run them, so they get no `GH_REPO` advice: following it would fail, or
/// fall back to a personal token.
///
/// The command and subcommand are the words gh's command finder takes
/// ([`cobra_command_index`]), so a flag value never reads as a local command:
/// `gh -X alias pr list` runs `gh pr list`. Leading flags on commands that
/// [`as_gh_reads`] leaves in their original order are treated conservatively.
fn no_target_remedy(args: &[String]) -> Option<&'static str> {
    let group = match cobra_command_index(args, ROOT_BOOLEANS) {
        None => return None,
        Some(0) => args.first().map_or("", String::as_str),
        Some(_) => {
            return Some(
                "put gh's flags after its command words (gh pr list -R <owner>/<repo>), so that knives reads the command as gh does.",
            );
        }
    };
    if asks_for_help(args) {
        return None;
    }
    let rest = args.get(1..).unwrap_or_default();
    let subcommand = cobra_command_index(rest, &["help"])
        .and_then(|at| rest.get(at))
        .map(String::as_str);
    let remedy = match (group, subcommand) {
        (
            "alias" | "config" | "completion" | "licenses" | "help" | "version" | "preview"
            | "accessibility" | "actions" | "environment" | "exit-codes" | "formatting" | "mintty"
            | "reference" | "telemetry" | "__complete" | "__completeNoDesc",
            _,
        )
        | ("skill" | "skills", Some("list"))
        | (
            "extension" | "extensions" | "ext",
            Some("list" | "ls" | "remove" | "uninstall" | "create"),
        )
        | ("attestation", Some("trusted-root"))
        | ("auth", None | Some("token" | "switch" | "setup-git" | "git-credential")) => {
            return None;
        }
        // Shows or removes the checkout's default repository: local git config.
        ("repo", Some("set-default"))
            if before_terminator(args).iter().any(|argument| {
                matches!(argument.as_str(), "--view" | "-v" | "--unset" | "-u")
            }) =>
        {
            return None;
        }
        // A command group alone prints its help and sends nothing: a group
        // of gh 2.98's command tree, by name or alias, or a group nested in
        // `gh repo`.
        (
            "pr" | "issue" | "repo" | "release" | "run" | "workflow" | "label" | "cache" | "secret"
            | "variable" | "ruleset" | "rs" | "codespace" | "cs" | "discussion" | "gist"
            | "ssh-key" | "gpg-key" | "org" | "project" | "search" | "attestation" | "at"
            | "agent-task" | "agent-tasks" | "agent" | "agents" | "extension" | "extensions"
            | "ext" | "skill" | "skills",
            None,
        ) => return None,
        ("repo", Some("autolink" | "deploy-key" | "gitignore" | "license"))
            if nested_group_alone(rest) =>
        {
            return None;
        }
        ("auth", _) => {
            "gh auth acts on a login of gh's own, which an agent session does not have: run the call itself (gh pr list -R <owner>/<repo>, gh api repos/<owner>/<repo>), which knives routes to an App token."
        }
        (
            "pr" | "issue" | "release" | "run" | "workflow" | "label" | "cache" | "secret"
            | "variable" | "ruleset" | "browse" | "codespace" | "discussion",
            _,
        )
        | ("repo", Some("autolink" | "deploy-key" | "rename" | "read-file" | "read-dir"))
        | ("search", Some("issues" | "prs" | "code" | "commits"))
        | ("attestation", Some("download" | "verify"))
        | ("project", Some("link" | "unlink"))
        | ("agent-task", Some("create" | "view")) => {
            "pass -R <owner>/<repo>, or run from a checkout of it."
        }
        ("repo", Some(subcommand)) if repo_value_flags(subcommand).is_some() => {
            "name the repository as <owner>/<repo> (gh repo view <owner>/<repo>, gh repo clone <owner>/<repo>)."
        }
        ("gist" | "ssh-key" | "gpg-key" | "org" | "status", _) => {
            "no repository routes this command, an App token cannot run it, and agent sessions have no ambient login."
        }
        ("api", _) => {
            "gh api takes no -R: put the owner in the path (gh api repos/<owner>/<repo>, gh api 'orgs/<org>/repos?per_page=100' --paginate), or set GH_REPO=<owner>/<repo>."
        }
        ("repo", _) => {
            "gh repo takes no -R here: set GH_REPO and name the owner (GH_REPO=<owner>/<repo> gh repo list <owner>), or use gh api repos/<owner>/<repo> or gh api 'orgs/<org>/repos?per_page=100' --paginate."
        }
        _ => {
            "this command takes no -R: set GH_REPO=<owner>/<repo>, and name the repository where the command takes one."
        }
    };
    Some(remedy)
}

/// Whether a group nested in a command group, whose words after the outer
/// group are `rest`, names no subcommand of its own: gh prints its help.
fn nested_group_alone(rest: &[String]) -> bool {
    cobra_command_index(rest, &["help"])
        .and_then(|at| rest.get(at + 1..))
        .is_some_and(|after| cobra_command_index(after, &["help"]).is_none())
}

/// Waits for gh, which owns the caller's stdin and stdout, and returns its exit
/// code. When `call` keeps a record, gh's stderr is relayed through
/// [`relay_stderr`], so the record names a rate refusal gh reported; else gh
/// writes to our stderr itself.
///
/// A watching call whose token knives minted for `renew` outlives no token:
/// gh reads `GH_TOKEN` once, and an installation token lives an hour. So that
/// call runs for [`WATCH_RESTART_AFTER`] at most; then knives ends it, mints a
/// fresh token, says so in one stderr line, and runs the same command again.
/// The last run's status is the call's, so `--exit-status` and gh's own exit
/// codes are kept.
///
/// The unrouted line names the target as [`target_display`] shows it (never
/// a URL's user, password, query or fragment): either this call's own `-R`
/// argument or one read off the checkout's git remote
/// ([`resolve_target_url`]), and a reader of this line cannot tell which, so
/// it reaches the terminal escaped
/// ([`inline_human_text`] — a target is one line). The restart line carries
/// only this module's words and the seconds it waited.
fn gh_exit_code(gh: &mut Command, renew: Option<&str>, call: Option<&call_log::Call>) -> i32 {
    let call = call.filter(|call| call.records());
    gh.stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(if call.is_some() {
            Stdio::piped()
        } else {
            Stdio::inherit()
        });
    let Some(target) = renew else {
        let Ok(mut child) = gh.spawn() else {
            return gh_not_found();
        };
        if let (Some(stderr), Some(call)) = (child.stderr.take(), call) {
            relay_stderr(stderr, call);
        }
        return child.wait().map_or_else(|_| gh_not_found(), exit_code);
    };
    let after = watch_restart_after();
    loop {
        if let Some(code) = exit_code_within(gh, after, call) {
            return code;
        }
        leave_alternate_screen();
        match mint_token(target, WATCH_TOKEN_LIFETIME) {
            Mint::Token(minted) => {
                if let Some(call) = call {
                    call.minted(
                        &minted.profile,
                        credential_path(target).and_then(|path| path.split('/').next()),
                        &minted.token,
                    );
                }
                gh.env("GH_TOKEN", minted.token);
            }
            Mint::Refused(code) => return code,
            Mint::Unrouted => {
                eprintln!(
                    "knives gh: the watch outlived its App token and gh-app-token no longer answers for {}",
                    inline_human_text(&target_display(target))
                );
                return 1;
            }
        }
        eprintln!(
            "knives gh: the watch ran {}s on one App token; running it again on a fresh one",
            after.as_secs()
        );
    }
}

/// How often a watching gh is checked for its exit: the most a watch's own end
/// is delayed in reaching the caller.
const WATCH_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// gh's exit code, or None when it was still running after `after` and knives
/// ended it (SIGTERM: gh keeps no state a restart needs, and unlike SIGINT it
/// cannot pass for gh's own exit 1). One owner checks, signals and reaps, so
/// the signal can only reach this gh: until `try_wait` reaps it, its pid is
/// held, and no other thread can reap it in between. A piped stderr is
/// relayed for `call` on a thread of its own meanwhile.
fn exit_code_within(
    gh: &mut Command,
    after: std::time::Duration,
    call: Option<&call_log::Call>,
) -> Option<i32> {
    let Ok(mut child) = gh.spawn() else {
        return Some(gh_not_found());
    };
    let stderr = child.stderr.take();
    std::thread::scope(|scope| {
        let relay = stderr
            .zip(call)
            .map(|(stderr, call)| scope.spawn(move || relay_stderr(stderr, call)));
        let code = watched_exit_code(&mut child, after);
        if let Some(relay) = relay {
            let _ = relay.join();
        }
        code
    })
}

/// [`exit_code_within`]'s wait on the `child` it started.
fn watched_exit_code(child: &mut std::process::Child, after: std::time::Duration) -> Option<i32> {
    let deadline = std::time::Instant::now() + after;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(WATCH_POLL),
            Ok(None) => {
                let pid = rustix::process::Pid::from_child(child);
                // Unreaped, so the pid is still this gh's; if it ended just now,
                // its own status decides below.
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
                let Ok(status) = child.wait() else {
                    return Some(gh_not_found());
                };
                let terminated = status.signal() == Some(rustix::process::Signal::TERM.as_raw());
                return (!terminated).then(|| exit_code(status));
            }
            Err(_) => return Some(gh_not_found()),
        }
    };
    Some(exit_code(status))
}

/// Leaves the alternate screen a terminated gh left the terminal in: gh enters
/// it for a watch on a terminal and leaves it only on its own exit or SIGINT.
/// Only on a terminal, where leaving a screen not entered does nothing; a
/// redirected stdout gets no control bytes.
fn leave_alternate_screen() {
    use std::io::{IsTerminal as _, Write as _};
    let mut stdout = std::io::stdout();
    if stdout.is_terminal() {
        let _ = stdout.write_all(b"\x1b[?1049l");
        let _ = stdout.flush();
    }
}

/// This maps every spawn failure to 127; unlike bash, it does not distinguish
/// an inaccessible executable with exit code 126.
fn gh_not_found() -> i32 {
    eprintln!("knives gh: real gh not found");
    127
}

/// How long one run of a watching call may use its token:
/// [`WATCH_RESTART_AFTER`], or a positive `KNIVES_GH_WATCH_RESTART_SECS` (tests
/// and a smoke check use a few seconds).
fn watch_restart_after() -> std::time::Duration {
    std::time::Duration::from_secs(
        std::env::var("KNIVES_GH_WATCH_RESTART_SECS")
            .ok()
            .and_then(|seconds| seconds.parse().ok())
            .filter(|seconds| *seconds > 0)
            .unwrap_or(WATCH_RESTART_AFTER),
    )
}

/// The shell's view of a child's status: its exit code, or 128 + the signal that killed it.
fn exit_code(status: std::process::ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(1)
}

/// The refusal of a `gh pr` call that needs a bookmark when `@` has none:
/// its lines on stderr, and its exit code.
fn no_bookmark() -> i32 {
    eprintln!("Error: No jj bookmark at current change (@)");
    eprintln!();
    eprintln!("Create one with:");
    eprintln!("  jj bookmark create <name>");
    eprintln!();
    eprintln!("Or push and create in one step:");
    eprintln!("  jj git push --named=<name>=@");
    1
}

/// The first safe bookmark on `@`, if jj can provide one (shim lines 225-237).
/// Deliberately unlike the shim, whose character class is locale-dependent and accepts
/// non-ASCII under UTF-8 locales: ASCII-only matches the charset the shim comment intends.
///
/// `--ignore-working-copy`: bookmarks ride on `@` through a snapshot, so the answer
/// is the same without one, and a snapshot would take the repository-wide jj lock.
/// A `git checkout` made behind jj's back is not seen until the next jj command.
///
/// Names only: rendering the bookmark objects themselves appends jj's status marks
/// (`feat/x*` for a bookmark ahead of its remote, `feat/x??` for a conflicted one), and
/// the charset check below would then read a real bookmark as none. The names come as
/// JSON: printed as text, jj writes each as a revset must spell it, quoted where its
/// grammar needs (`"feat/wip-"`), which the check would read as no bookmark either.
/// Local bookmarks only: a remote-only `feat/x@origin` on `@` is not a head gh can name.
pub(crate) fn current_bookmark(cwd: &Path) -> Option<String> {
    let output = jj_command(cwd)
        .args([
            "--ignore-working-copy",
            "log",
            "-r",
            "@",
            "--no-graph",
            "-T",
            "json(local_bookmarks.map(|bookmark| bookmark.name()))",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let names: Vec<String> = serde_json::from_slice(&output.stdout).ok()?;
    let bookmark = names.into_iter().next()?;
    let safe = bookmark.chars().all(|character| {
        character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '/' | '-')
    });
    safe.then_some(bookmark)
}

/// `jj` run in `cwd`, for this command's two reads of the checkout.
///
/// On Linux it dies with this process. The knives whose `gh pr` call this
/// process serves holds a jj permit for the call and kills this process when
/// reading its output fails; a `jj` left running would outlive that permit.
/// A parent-death signal rather than a process group of its own: a group
/// would also keep a Ctrl-C meant for knives from reaching this `jj`.
fn jj_command(cwd: &Path) -> Command {
    let mut command = Command::new("jj");
    command.current_dir(cwd);
    #[cfg(target_os = "linux")]
    die_with_parent(&mut command);
    command
}

/// Gives `command`'s child SIGKILL when the thread that starts it exits.
#[cfg(target_os = "linux")]
fn die_with_parent(command: &mut Command) {
    use rustix::process::{Signal, getpid, getppid, set_parent_process_death_signal};

    let parent = getpid();
    // SAFETY: between fork and exec the closure makes two system calls and
    // allocates nothing (a raw errno converts without allocating), which is
    // all a forked child of a threaded process may do.
    unsafe {
        command.pre_exec(move || {
            set_parent_process_death_signal(Some(Signal::KILL))?;
            // A parent that exited before the call above sent no signal.
            if getppid() != Some(parent) {
                return Err(rustix::io::Errno::SRCH.into());
            }
            Ok(())
        });
    }
}

/// The `gh pr <subcommand>` this invocation is, skipping flags (shim lines 308-329).
pub(crate) fn pr_subcommand(args: &[String]) -> Option<(String, usize)> {
    let mut found_pr = false;
    for (index, argument) in before_terminator(args).iter().enumerate() {
        if found_pr {
            if !argument.starts_with('-') {
                return Some((argument.clone(), index));
            }
        } else if argument == "pr" {
            found_pr = true;
        }
    }
    None
}

/// Whether a positional target follows `subcommand` (shim lines 343-384).
pub(crate) fn has_positional_target(subcommand: &str, args: &[String]) -> bool {
    before_terminator(args)
        .iter()
        .position(|argument| argument == subcommand)
        .and_then(|at| positional_after(args, at))
        .is_some()
}

/// The first positional after the subcommand at index `at`, skipping flags and
/// the values of the flags that take one, or the first word after `--`. A
/// value letter anywhere in a cluster takes the next word as pflag reads it,
/// `-R` among them: in `pr checkout -fR acme/widgets <url>` the positional
/// is the URL.
fn positional_after(args: &[String], at: usize) -> Option<&str> {
    let value_flags = command_value_flags(args);
    let flags = before_terminator_with_values(args, &value_flags);
    flags.get(at)?;
    let mut previous_was_value_flag = false;
    for argument in flags.iter().skip(at + 1) {
        if std::mem::take(&mut previous_was_value_flag) {
            continue;
        }
        if !argument.starts_with('-') {
            return Some(argument);
        }
        previous_was_value_flag = find_value_flag(&value_flags, argument, true)
            .is_some_and(|(_, attached)| attached.is_none());
    }
    // Words after `--` are positionals.
    args.get(flags.len() + 1).map(String::as_str)
}

const OUTPUT_VALUE_FLAGS: &[&str] = &["--json", "-t", "--template"];
const CHECKOUT_VALUE_FLAGS: &[&str] = &["-b", "--branch", "--worktree", "-R", "--repo"];

fn command_value_flags(args: &[String]) -> impl Iterator<Item = &'static str> + Clone {
    let (group, _, subcommand) = command_words(args).unwrap_or_default();
    // A leaf flag before the subcommand can itself take `--` as its value.
    // Select these flag sets from the normalized root word alone.
    let group = match args.first().map(String::as_str) {
        Some(root @ ("api" | "search")) => root,
        _ => group,
    };
    let output_flags: &[&str] = match (group, subcommand) {
        ("", _) | ("repo", "edit") => &[],
        ("workflow", "run") => &["-t", "--template"],
        ("auth", "status") => &["--json", "--template"],
        _ => OUTPUT_VALUE_FLAGS,
    };
    let extra: &[&str] = match (group, subcommand) {
        ("api", _) => API_VALUE_FLAGS,
        ("search", _) => SEARCH_VALUE_FLAGS,
        ("repo", name) => repo_value_flags(name).unwrap_or_default(),
        ("pr", "checks") => &["-i"],
        ("pr", "checkout" | "co") => CHECKOUT_VALUE_FLAGS,
        ("pr", "list" | "ls") => &["-a", "-l", "-s", "--app", "--state"],
        ("issue", "list" | "ls") => &[
            "-a",
            "-l",
            "-m",
            "-s",
            "--app",
            "--mentions",
            "--state",
            "--type",
        ],
        ("issue", "develop") => &["-n", "--name", "--branch-repo"],
        ("pr" | "issue", "create") => &["-a", "-l", "-m", "-p", "-r"],
        ("pr" | "issue", "edit") => &[
            "-m",
            "--add-assignee",
            "--remove-assignee",
            "--add-label",
            "--remove-label",
            "--add-project",
            "--remove-project",
            "--add-reviewer",
            "--remove-reviewer",
        ],
        ("pr" | "issue", "close" | "reopen") => &["-c", "-r", "--comment"],
        ("pr", "diff") => &["-e", "--exclude"],
        _ => &[],
    };
    VALUE_FLAGS.iter().chain(output_flags).chain(extra).copied()
}

/// The command group and subcommand a call names, with the subcommand's index:
/// its first two words that are neither flags nor a flag's value (`gh -R
/// acme/widgets pr view` is `pr view`). gh's aliases of `agent-task`
/// (`agent-tasks`, `agent`, `agents`) read as it.
fn command_words(args: &[String]) -> Option<(&str, usize, &str)> {
    let mut group = None;
    let mut previous_was_value_flag = false;
    // Discover the command using only flags whose value rules we already know.
    for (index, argument) in args.iter().enumerate() {
        if std::mem::take(&mut previous_was_value_flag) {
            continue;
        }
        if argument == "--" {
            break;
        }
        if argument.starts_with('-') {
            let output_flags: &[&str] = match group {
                Some("pr" | "issue") => OUTPUT_VALUE_FLAGS,
                _ => &[],
            };
            previous_was_value_flag =
                flag_takes_next_value(&VALUE_FLAGS.iter().chain(output_flags).copied(), argument);
            continue;
        }
        let Some(group) = group else {
            group = Some(match argument.as_str() {
                "agent-tasks" | "agent" | "agents" => "agent-task",
                word => word,
            });
            continue;
        };
        return Some((group, index, argument.as_str()));
    }
    None
}

/// Whether the caller already supplied `--head` (shim lines 332-339).
pub(crate) fn has_head_flag(args: &[String]) -> bool {
    let value_flags = command_value_flags(args);
    let mut arguments = args.iter();
    while let Some(argument) = arguments.next() {
        if argument == "--" {
            break;
        }
        if let Some((flag, attached)) = value_flag(&value_flags, argument) {
            if flag == "--head" {
                return true;
            }
            if attached.is_none() {
                arguments.next();
            }
        }
    }
    false
}

/// Inserts `bookmark` directly after the first `subcommand` (shim lines 388-403).
pub(crate) fn inject_positional(args: &[String], subcommand: &str, bookmark: &str) -> Vec<String> {
    let mut injected = Vec::with_capacity(args.len() + 1);
    let mut inserted = false;
    for argument in args {
        injected.push(argument.clone());
        if !inserted && argument == subcommand {
            injected.push(bookmark.to_owned());
            inserted = true;
        }
    }
    injected
}

/// The caller's explicit real-gh choice: `KNIVES_REAL_GH` when set and non-empty.
/// The shim sets it on every re-entry; a hand-set value chooses the binary and nothing
/// more (whether this is the shim's inner pass is [`reentry_shim`]'s question).
fn real_gh_override() -> Option<PathBuf> {
    std::env::var_os("KNIVES_REAL_GH")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

/// Finds the real `gh`, never returning a marker-bearing shim (shim lines 206-215).
///
/// The `KNIVES_REAL_GH` override is trusted only while it is not provably the
/// shim: a poisoned override pointing back at the shim sustained an unbounded
/// knives<->shim fork chain (2026-08-27, ~300k processes). An unreadable
/// override stays trusted — the spawn fails loudly with exit 127 — because the
/// override never promised to be scannable, only to be the caller's choice.
pub(crate) fn real_gh() -> anyhow::Result<PathBuf> {
    if let Some(candidate) = real_gh_override()
        && shim_marker(&candidate) != Some(true)
    {
        return Ok(candidate);
    }
    first_executable_gh(|candidate| shim_marker(candidate) == Some(false))
        .ok_or_else(|| anyhow::anyhow!("real gh not found"))
}

/// The shim to hand a direct `knives gh` invocation back to: the first executable `gh`
/// on PATH when it carries the shim marker and `KNIVES_GH_SHIM_DEPTH` is unset.
///
/// The shim is what applies the agent-context rules (no keyring login, the routing
/// include) before re-entering knives; a direct invocation from an environment that lost
/// `GIT_CONFIG_*` would otherwise leave gh on the user's own login (measured 2026-09-14:
/// `knives gh -- api user` from an agent session answered the user). The shim sets the
/// depth marker on every pass before re-entering knives, so its presence is the inner
/// pass and there is nothing to hand back. `KNIVES_REAL_GH` does not decide: it is only
/// the binary choice, and a hand-set override with the shim first on PATH still
/// re-enters, so the override is not a way around the shim (a depth marker set but
/// empty is treated as unset for the same reason). With no shim first on PATH nothing
/// is re-entered.
pub(crate) fn reentry_shim() -> Option<PathBuf> {
    if std::env::var_os("KNIVES_GH_SHIM_DEPTH").is_some_and(|depth| !depth.is_empty()) {
        return None;
    }
    let first = first_executable_gh(|_| true)?;
    (shim_marker(&first) == Some(true)).then_some(first)
}

/// The shim owns the receipt when configured. Otherwise the forge already
/// has both streams and can record the response itself.
#[derive(Debug)]
pub(crate) struct ForgeReceipt {
    api: bool,
    direct: Option<call_log::Call>,
}

impl ForgeReceipt {
    pub(crate) fn start(repo: &Path, args: &[&str]) -> Self {
        let direct = call_log::agent_context()
            && first_executable_gh(|_| true).is_some_and(|gh| shim_marker(&gh) == Some(false));
        Self {
            api: matches!(args, ["api", ..]),
            direct: direct.then(|| call_log::Call::start_direct(repo, args)),
        }
    }

    /// Asks gh for its trace when this call keeps a record and reads one.
    pub(crate) fn prepare(&self, gh: &mut Command) {
        if self
            .direct
            .as_ref()
            .is_some_and(|call| call.trace(self.api) == debug_trace::Mode::Strip)
        {
            gh.env("GH_DEBUG", "api");
        }
    }

    /// Records the call from gh's output, and leaves `output.stderr` as gh
    /// writes it without the trace [`ForgeReceipt::prepare`] asked for.
    pub(crate) fn finish(self, output: &mut std::process::Output) {
        let head = self
            .api
            .then(|| api_response::strip_head(&mut output.stdout))
            .flatten();
        if let Some(call) = self.direct {
            let mut trace = debug_trace::Filter::new(call.trace_mode());
            let mut stderr = Vec::with_capacity(output.stderr.len());
            let mut read_line = |text: &[u8], end: &[u8]| call.saw_stderr_line(text, end);
            trace.feed(&output.stderr, &mut stderr, &mut read_line);
            trace.finish(&mut stderr, &mut read_line);
            output.stderr = stderr;
            for traced in trace.into_traced() {
                call.saw_trace(traced);
            }
            if let Some(head) = head {
                call.saw_response(head, &output.stdout, output.stdout.len());
            }
            call.finish(exit_code(output.status));
        }
    }
}

/// The first executable regular file named `gh` on PATH that `accept` takes.
fn first_executable_gh(accept: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|directory| directory.join("gh"))
        .find(|candidate| {
            candidate.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            }) && accept(candidate)
        })
}

/// Whether the file's first 512 bytes carry the shim marker; None when the
/// path is not a readable regular file. Sniffing only regular files keeps a
/// FIFO or device override from blocking resolution on open; such a path
/// stays trusted and fails loudly at spawn instead. The sniff-to-spawn race
/// is accepted: exploiting it needs write access to the resolved path.
fn shim_marker(candidate: &Path) -> Option<bool> {
    let marker = b"knives-gh-shim";
    if !std::fs::metadata(candidate).ok()?.is_file() {
        return None;
    }
    // read_to_end, not one read(): a single read may legally return short and
    // miss a marker that sits later in the prefix.
    let mut prefix = Vec::with_capacity(512);
    std::fs::File::open(candidate)
        .and_then(|file| file.take(512).read_to_end(&mut prefix))
        .ok()?;
    Some(prefix.windows(marker.len()).any(|window| window == marker))
}

/// Normalize a remote URL to https form with a trailing .git (shim lines 44-57).
pub(crate) fn normalize_url(url: &str) -> Option<String> {
    if url.is_empty() {
        return None;
    }
    let mut url = url.to_owned();
    if let Some(https) = scp_url(&url) {
        url = https;
    }
    if let Some(rest) = url.strip_prefix("ssh://git@") {
        url = format!("https://{rest}");
    }
    #[allow(
        clippy::case_sensitive_file_extension_comparisons,
        reason = "The canonical remote suffix is the literal lowercase .git."
    )]
    if !url.ends_with(".git") {
        url.push_str(".git");
    }
    Some(url)
}

/// An scp-form `[user@]host:owner/repo` as `https://host/owner/repo`, read the
/// way git (and gh's clone) read it: no `://`, and no `/` before the first `:`.
fn scp_url(url: &str) -> Option<String> {
    if url.contains("://") {
        return None;
    }
    let (user_host, path) = url.split_once(':')?;
    let host = user_host
        .rsplit_once('@')
        .map_or(user_host, |(_, host)| host);
    (!host.is_empty() && !user_host.contains('/') && !path.is_empty())
        .then(|| format!("https://{host}/{path}"))
}

/// An https URL from a gh repo spec: URL, scp-form `[user@]host:owner/repo`,
/// host/owner/repo, or owner/repo (lines 59-73).
pub(crate) fn url_from_spec(spec: &str) -> Option<String> {
    if spec.is_empty() {
        return None;
    }
    if spec.contains("://") || scp_url(spec).is_some() {
        return normalize_url(spec);
    }
    let slashes = spec.matches('/').count();
    if slashes >= 2 {
        normalize_url(&format!("https://{spec}"))
    } else {
        normalize_url(&format!("https://{DEFAULT_HOST}/{spec}"))
    }
}

/// The `path` part a credential request wants: everything after the host (line 192).
/// Unlike the shim, malformed or pathless URLs return None instead of a nonsensical path.
pub(crate) fn credential_path(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let (_, path) = rest.split_once('/')?;
    Some(path)
}

/// The credential helper's answer for one target.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Mint {
    /// The helper answered with this token; gh runs with it.
    Token(Minted),
    /// No helper is routed for the host, or it answered without a password: gh runs
    /// on its own auth.
    Unrouted,
    /// The helper refused — a non-zero exit, a `quit=1` answer, an answer that is not
    /// UTF-8, or it could not run — and has already said why on stderr: knives exits
    /// with this code instead of running gh.
    Refused(i32),
}

/// A token the credential helper minted, and the helper profile that minted
/// it: the word after `!gh-app-token` in git's `credential.<host>.helper`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Minted {
    pub(crate) token: String,
    pub(crate) profile: String,
}

/// `gh auth …` is about the user's own login, never a routed App: `gh auth status` and
/// `gh auth token` report who the user is. Minting here would make `gh auth status`
/// report the cwd repo's App as a login. In an agent session the shim has already
/// refused every `gh auth` verb but `status` before knives runs; this keeps the one
/// that reaches knives honest. The command is the word gh's command finder
/// takes ([`cobra_command_index`]): `gh --help=false auth token` runs gh auth.
pub(crate) fn is_auth_command(args: &[String]) -> bool {
    cobra_command_index(args, ROOT_BOOLEANS)
        .and_then(|at| args.get(at))
        .is_some_and(|command| command == "auth")
}

/// Seconds the token an ordinary gh call starts with must stay valid. gh reads
/// `GH_TOKEN` once and holds it for the whole call, so a token about to expire
/// fails the call partway with `HTTP 401: Bad credentials`; half an hour covers
/// a large `gh run download` or a paginated `gh api` sweep.
const CALL_TOKEN_LIFETIME: u64 = 30 * 60;

/// Seconds a watching call's token must stay valid: a fresh installation
/// token's whole hour, since a watch runs as long as the thing it watches.
/// 2026-10-22: `gh run watch` was handed a cached token with twelve minutes
/// left and died with 401 after 720 s, while watches handed fresher tokens
/// ran 25-40 minutes.
const WATCH_TOKEN_LIFETIME: u64 = 60 * 60;

/// Seconds a watching call runs on one token before knives restarts it on a
/// fresh one: five minutes short of [`WATCH_TOKEN_LIFETIME`], so a token the
/// helper minted a moment before gh started is still valid at the restart.
const WATCH_RESTART_AFTER: u64 = WATCH_TOKEN_LIFETIME - 5 * 60;

/// The variable that tells `gh-app-token` how many seconds the token it returns
/// must stay valid; it mints afresh rather than reuse a cached token with less.
const MIN_LIFETIME_ENV: &str = "GH_APP_TOKEN_MIN_LIFETIME";

/// How long this call's token must stay valid: [`WATCH_TOKEN_LIFETIME`] for a
/// call that watches, [`CALL_TOKEN_LIFETIME`] for every other.
fn required_token_lifetime(args: &[String]) -> u64 {
    if is_watch(args) {
        WATCH_TOKEN_LIFETIME
    } else {
        CALL_TOKEN_LIFETIME
    }
}

/// Whether this call watches until something finishes: `gh run watch`, `gh pr
/// checks --watch`, `gh agent-task create|view --follow`.
fn is_watch(args: &[String]) -> bool {
    let flags = before_terminator(args);
    match command_words(args) {
        Some(("run", _, "watch")) => true,
        Some(("pr", _, "checks")) => bool_flag_set(flags, "--watch"),
        Some(("agent-task", _, "create" | "view")) => bool_flag_set(flags, "--follow"),
        _ => false,
    }
}

/// Whether a watch may be ended and run again on a fresh token: one whose
/// rerun repeats nothing but the waiting, `gh run watch` and `gh pr checks
/// --watch`, each of which shows the current state afresh. Never `gh
/// agent-task … --follow`: gh refuses every agent-task command on any token
/// but a device-flow OAuth login (gh 2.98 `agent-task/agent_task.go`
/// `requireOAuthToken`: an App token in `GH_TOKEN` fails before anything
/// runs), so no App-token follow ever reaches an hour; and a rerun would be
/// wrong anyway, since `create` submits a second task and `view` prints the
/// whole session log again (gh keeps its place in the log only in memory).
fn restarts_on_fresh_token(args: &[String]) -> bool {
    is_watch(args) && !matches!(command_words(args), Some(("agent-task", _, _)))
}

/// Whether boolean flag `name` ends up set, as pflag reads it: the last of
/// `--name` and `--name=<bool>` wins, with `strconv.ParseBool`'s spellings (gh
/// rejects any other value, so it leaves the flag as it was).
fn bool_flag_set(flags: &[String], name: &str) -> bool {
    flags.iter().fold(false, |set, flag| {
        if flag == name {
            return true;
        }
        match flag
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('='))
        {
            Some("1" | "t" | "T" | "true" | "TRUE" | "True") => true,
            Some("0" | "f" | "F" | "false" | "FALSE" | "False") => false,
            _ => set,
        }
    })
}

/// Asks git's routed credential helper for the token gh should run with.
///
/// Reads git's own credential config for the helper git runs
/// ([`gh_app_token_profile`]) and speaks the credential-helper protocol to
/// gh-app-token, which routes by the request path (shim lines 181-204).
/// The routing table stays in gh-app-routes.gitconfig — single source of truth for
/// git and knives alike; knives reads, never owns. The helper answers every
/// owner-bearing request on its own or quits. An owner the App covers gets
/// its installation token. For any other owner, a call that asks for a public
/// read (`GH_APP_TOKEN_PUBLIC_READ=1`, which the helper inherits from knives'
/// environment; the agent gh shim sets it on each call) gets a read-only App
/// token narrowed to one public repository of an owner the App covers, where
/// the profile names that repository: it reads public repositories and writes
/// nothing. Otherwise the call gets the profile's fallback secret (a personal
/// access token) where the profile names one. Any other request, and one for
/// an owner the helper cannot serve, gets a `quit=1` with the reason on
/// stderr. That stderr is relayed as knives' own, and a refusal stops knives
/// before gh runs: the alternative, gh on its own auth, is a "run gh auth
/// login" hint in an agent session and the user's keyring login in an
/// interactive one.
///
/// The exit status is checked and there is an empty-password guard: trusting a
/// failed process's output is wrong even while today's helper never prints a
/// password on a failing path. Only an exit-0 UTF-8 answer with no password is
/// [`Mint::Unrouted`], like a host no helper is configured for; an exit-0 answer
/// knives cannot read is a refusal, not a fall-through to gh's own auth.
///
/// The helper is told how long the token must stay valid (`min_lifetime`
/// seconds, through [`MIN_LIFETIME_ENV`]): it caches tokens and would otherwise
/// hand out one with as little as five minutes left.
///
/// The three refusals printed here name the profile and what the OS said
/// about the helper process: the profile is the word git's own
/// `credential.<host>.helper` config carries after `!gh-app-token`, and the
/// OS message is one line, so both reach the terminal through
/// [`inline_human_text`]. The helper's own stderr is inherited, so what it
/// says it says to gh's terminal itself, as gh's does.
pub(crate) fn mint_token(target_url: &str, min_lifetime: u64) -> Mint {
    let Some(path) = credential_path(target_url) else {
        return Mint::Unrouted;
    };
    // NO .current_dir()/ -C on purpose: this is config, not repo state; unlike
    // gh_resolved_remote, adding a cwd would break the GIT_CONFIG_GLOBAL test override.
    // GIT_CONFIG steers the git config command alone, not git's credential
    // operation, so knives drops it to read the helpers git itself runs.
    let Ok(helpers) = Command::new("git")
        .args([
            "config",
            "--null",
            "--get-regexp",
            r"^credential\.(.*\.)?helper$",
        ])
        .env_remove("GIT_CONFIG")
        .output()
    else {
        return Mint::Unrouted;
    };
    let Some(profile) = std::str::from_utf8(&helpers.stdout)
        .ok()
        .filter(|_| helpers.status.success())
        .and_then(gh_app_token_profile)
    else {
        return Mint::Unrouted;
    };
    let request = format!("protocol=https\nhost={DEFAULT_HOST}\npath={path}\n\n");
    let mut child = match Command::new("gh-app-token")
        .args([profile, "get"])
        .env(MIN_LIFETIME_ENV, min_lifetime.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            eprintln!(
                "knives gh: cannot run gh-app-token {}: {}",
                inline_human_text(profile),
                inline_human_text(&error.to_string())
            );
            return Mint::Refused(127);
        }
    };
    // A helper that decides before reading its request closes stdin early; its
    // answer, not the broken pipe, is what counts.
    if let Some(mut input) = child.stdin.take() {
        let _ = std::io::Write::write_all(&mut input, request.as_bytes());
    }
    let output = match child.wait_with_output() {
        Ok(output) => output,
        Err(error) => {
            eprintln!(
                "knives gh: gh-app-token {}: {}",
                inline_human_text(profile),
                inline_human_text(&error.to_string())
            );
            return Mint::Refused(1);
        }
    };
    if !output.status.success() {
        return Mint::Refused(exit_code(output.status));
    }
    let Ok(answer) = std::str::from_utf8(&output.stdout) else {
        eprintln!(
            "knives gh: gh-app-token {} answered non-UTF-8",
            inline_human_text(profile)
        );
        return Mint::Refused(1);
    };
    if answer
        .lines()
        .any(|line| line == "quit=1" || line == "quit=true")
    {
        return Mint::Refused(1);
    }
    answer
        .lines()
        .find_map(|line| line.strip_prefix("password=").map(str::to_owned))
        // A blank password is no credential: gh would send a blank token.
        .filter(|token| !token.trim().is_empty())
        .map_or(Mint::Unrouted, |token| {
            Mint::Token(Minted {
                token,
                profile: profile.to_owned(),
            })
        })
}

/// The profile of the `!gh-app-token <profile>` helper git runs for each path
/// on the App's host, from git's credential helper entries in config order
/// (`git config --null --get-regexp`: `key\nvalue\0`, or `key\0` for an
/// entry with no value), or None where knives cannot be sure which one git
/// runs.
///
/// git applies `credential.helper` and each `credential.<url>.helper` whose
/// URL matches the request (an empty `<url>` matches every one), in config
/// order, and an empty value clears the helpers listed before it. knives
/// matches no URL: it trusts the one key that matches every path on the
/// host, `credential.https://<host>/.helper`. An entry before that key's
/// last empty value is cleared, whatever key holds it. The entry right after
/// it must be that key's `!gh-app-token <profile>`: git runs any helper
/// before it first, and takes that helper's answer. After it, another key
/// that resets or names gh-app-token may match the request
/// (`credential.helper` always does), and git then runs another helper
/// first, or none. git dies on an entry with no value whose key matches.
/// knives mints nothing in each of those cases, nor for a profile that is
/// not one plain word, which git's shell may read otherwise (`'agent'`,
/// `$PROFILE`, `agent extra`).
fn gh_app_token_profile(entries: &str) -> Option<&str> {
    let exact_key = format!("credential.https://{DEFAULT_HOST}/.helper");
    let entries = entries
        .split_terminator('\0')
        .map(|entry| {
            entry
                .split_once('\n')
                .map(|(key, value)| (key == exact_key, value))
        })
        .collect::<Option<Vec<_>>>()?;
    let start = entries
        .iter()
        .rposition(|&(exact, value)| exact && value.is_empty())
        .map_or(0, |reset| reset + 1);
    let (&(exact, helper), later) = entries.get(start..)?.split_first()?;
    if !exact
        || later
            .iter()
            .any(|&(exact, value)| !exact && (value.is_empty() || value.contains("gh-app-token")))
    {
        return None;
    }
    helper.strip_prefix("!gh-app-token ").filter(|profile| {
        !profile.is_empty()
            && profile
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    })
}

/// [`Named`]'s home: a private module, so the type is public only through the
/// `cfg(fuzzing)` module that the `gh_routing` fuzz target calls.
mod named {
    /// What a call's arguments name as its target.
    #[derive(Debug, PartialEq, Eq)]
    #[cfg_attr(
        not(fuzzing),
        allow(
            unreachable_pub,
            reason = "public only through the cfg(fuzzing) module"
        )
    )]
    pub enum Named {
        /// The owner, repository spec or URL to route by. Its owner is a
        /// GitHub login, and the spec routes to that owner.
        Target(String),
        /// A target knives does not route: its owner is no GitHub login, or
        /// its spec routes to another owner than the one gh acts on. `gh api
        /// repos/a:b/x` and `-R a:b/x` act on owner `a:b`, while `a:b/x` reads
        /// as an scp-form spec for host `a` and so routes to owner `b`. A token
        /// for any other owner is the wrong one, so knives mints none, no later
        /// source stands in for the target, and gh runs on its own auth.
        Refused,
    }
}
use named::Named;

impl Named {
    /// An owner as a target: itself when it is a login.
    fn owner(owner: &str) -> Self {
        if is_owner_shaped(owner) {
            Self::Target(owner.to_owned())
        } else {
            Self::Refused
        }
    }

    /// A `-R` or `GH_REPO` value as a target: itself when the owner gh reads
    /// from it is a login and is the owner it routes to.
    fn repository(spec: String) -> Self {
        let routed = routed_owner(&spec);
        let named = if GH_URL_PREFIXES
            .iter()
            .any(|prefix| spec.starts_with(prefix))
        {
            url_owner(&spec)
        } else {
            full_name_owner(&spec)
        };
        if named.is_some_and(is_owner_shaped) && named == routed.as_deref() {
            Self::Target(spec)
        } else {
            Self::Refused
        }
    }

    /// A `gh repo` repository positional as a target, read the way
    /// `url_from_spec` reads it (scp form included): itself when the owner it
    /// routes to is a login.
    fn routed(spec: String) -> Self {
        if routed_owner(&spec).as_deref().is_some_and(is_owner_shaped) {
            Self::Target(spec)
        } else {
            Self::Refused
        }
    }
}

/// The prefixes that make gh read a `-R` or `GH_REPO` value as a URL (gh 2.98
/// `git.IsURL`, measured with `gh browse -R <value> -n`). `HTTPS://` and
/// `host:owner/repo` are not among them: gh reads those as `[HOST/]OWNER/REPO`.
const GH_URL_PREFIXES: [&str; 7] = [
    "git@",
    "ssh:",
    "git+ssh:",
    "git:",
    "http:",
    "git+https:",
    "https:",
];

/// The OWNER of a `-R` or `GH_REPO` value gh reads as a URL: the first path
/// segment after the host of `scheme://host/OWNER/…`, or after the `:` of
/// `git@host:OWNER/…`. A URL with a missing or empty host names no owner, as
/// gh refuses it ("no hostname detected"): `ssh:owner/repo`,
/// `https:///owner/repo`, `ssh://git@/owner/repo`, `git@:owner/repo`.
fn url_owner(spec: &str) -> Option<&str> {
    let (authority, path) = match spec.strip_prefix("git@") {
        Some(rest) => rest.split_once(':')?,
        None => spec.split_once("://")?.1.split_once('/')?,
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split_once(':').map_or(host, |(host, _)| host);
    if host.is_empty() {
        return None;
    }
    path.split('/').next()
}

/// The OWNER of a `[HOST/]OWNER/REPO` value, as gh reads `-R` and `GH_REPO`
/// (gh 2.98 `ghrepo.FromFullName`): two or three `/`-separated parts, none
/// empty. gh refuses any other shape.
fn full_name_owner(spec: &str) -> Option<&str> {
    let mut parts = spec.splitn(4, '/');
    let parts = [parts.next(), parts.next(), parts.next(), parts.next()];
    if parts.iter().flatten().any(|part| part.is_empty()) {
        return None;
    }
    match parts {
        [Some(owner), Some(_), None, None] | [Some(_), Some(owner), Some(_), None] => Some(owner),
        _ => None,
    }
}

/// The owner a spec routes to: the first path segment of the URL
/// `url_from_spec` builds, which the credential request names.
fn routed_owner(spec: &str) -> Option<String> {
    let url = url_from_spec(spec)?;
    let owner = credential_path(&url)?.split('/').next()?;
    Some(owner.to_owned())
}

/// The owner a `gh api` or `gh search` invocation targets, or None when it carries no signal.
///
/// These invocations often run outside the target repo's checkout and carry no
/// -R, so remote-based resolution would route the token to the wrong owner —
/// that is the failure this exists for (shim lines 80-86). Pure node-id
/// GraphQL mutations genuinely have no signal: the checkout routes them, and
/// when GitHub then finds no node, knives names that route and `GH_REPO`
/// ([`gh_exit_code_naming_a_guessed_route`]). An endpoint path, given alone
/// or as a full URL of GitHub's API hosts ([`api_path`]), routes by its owner
/// segment; an endpoint path owner that is no login is [`Named::Refused`].
pub(crate) fn owner_from_api_args(args: &[String]) -> Option<Named> {
    if args.first().map(String::as_str) == Some("search") {
        return search_owner_flag(args);
    }
    if args.first().map(String::as_str) != Some("api") {
        return None;
    }
    // The endpoint is gh's one positional ([`api_endpoint`]), never a flag's
    // value such as `--template`'s.
    let path = api_path(api_endpoint(args)?)?;
    // Go's client sends no fragment, and GitHub reads an escape of an
    // unreserved character as that character.
    let path = decode_unreserved(path.split(['?', '#']).next().unwrap_or_default());
    let bare = path.strip_prefix('/').unwrap_or(&path);
    for prefix in ["repos/", "orgs/", "users/"] {
        if let Some(rest) = bare.strip_prefix(prefix) {
            let owner = rest.split('/').next().unwrap_or_default();
            // gh fills `{owner}` and `:owner` with its base repository's
            // owner, which GH_REPO or the checkout names, as knives' later
            // sources do; another placeholder there is no login.
            let placeholder = owner
                .strip_prefix(':')
                .or_else(|| owner.strip_prefix('{')?.strip_suffix('}'))
                == Some("owner");
            if owner.is_empty() || placeholder {
                return None;
            }
            return Some(Named::owner(owner));
        }
    }
    // Only a GraphQL call names its owner, and only in its query: the value
    // of a `query=` field. A template, jq filter or header gh never sends as
    // the query names none. With `--input`, gh sends that file as the body,
    // and a value gh reads from standard input or a file knives cannot read
    // is unknown: then no owner is known, and the call routes as an ownerless
    // GraphQL call does.
    if bare != "graphql" {
        return None;
    }
    // Deliberate, unreachable divergences: the shim's independent `['"]` classes
    // accept `owner:"acme'`, while we require matching quotes (mismatched quotes are
    // invalid GraphQL); its sequential prefix stripping maps `repos/orgs/foo` to
    // `foo`, while we yield `orgs` (those apparent path owners are GitHub-reserved).
    let api = api_fields(args);
    if api.input {
        return None;
    }
    let mut query = String::new();
    for &(typed, field) in &api.fields {
        if let Some(value) = field.strip_prefix("query=") {
            query.push_str(&field_value(typed, value)?);
            query.push(' ');
        }
    }
    let fields = api.fields;
    // LEFTMOST match wins across BOTH patterns — the shim's single alternation
    // regex returns the first match in the text, so a query naming
    // organization(login:"a") before repository(owner:"b") routes to "a".
    // Checking one keyword fully before the other would invert that.
    let candidates = [("repository", "owner"), ("organization", "login")]
        .into_iter()
        .filter_map(|(keyword, field)| graphql_field(&query, keyword, field))
        .min_by_key(|(offset, _)| *offset);
    match candidates {
        Some((_, GraphqlValue::Literal(owner))) => Some(Named::Target(owner)),
        // The query names the owner through a variable; its value travels as a
        // separate `-f owner=acme` field argument (how knives' own forge queries
        // and gh's documentation write it).
        Some((_, GraphqlValue::Variable(name))) => {
            field_argument(&fields, &name).map(Named::Target)
        }
        None => None,
    }
}

/// `path` with each `%XX` escape of an unreserved character (RFC 3986:
/// letters, digits, `-._~`) decoded, as GitHub reads it; any other escape is
/// kept, and an owner that holds one is no login.
fn decode_unreserved(path: &str) -> std::borrow::Cow<'_, str> {
    if !path.contains('%') {
        return std::borrow::Cow::Borrowed(path);
    }
    let mut decoded = String::with_capacity(path.len());
    let mut rest = path;
    while let Some((before, after)) = rest.split_once('%') {
        decoded.push_str(before);
        let byte = after
            .get(..2)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            .filter(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(byte));
        if let Some(byte) = byte {
            decoded.push(char::from(byte));
            rest = after.get(2..).unwrap_or_default();
        } else {
            decoded.push('%');
            rest = after;
        }
    }
    decoded.push_str(rest);
    std::borrow::Cow::Owned(decoded)
}

/// The path a `gh api` endpoint word names on GitHub's API host: the word
/// itself, or, for a full https URL, its path when the URL's host is one of
/// GitHub's API hosts as written (`api.<host>`, `uploads.<host>`, in any
/// case, with no port, trailing dot or user), and None for any other.
///
/// gh sends an endpoint holding `://` as it is (`pkg/cmd/api/http.go`
/// `httpRequest`) and picks the token by the request's host
/// (`api/http_client.go`). So a full URL of an API host gets `GH_TOKEN` and
/// must route by its owner as its path alone does, or it runs on the
/// checkout's owner's token, or on none. A full URL of another host names
/// no owner, and knives mints nothing for it
/// ([`receipt_auth::Auth::reads_gh_token`]); neither does one with a user,
/// whose credentials Go's client sends in place of the token. Nor does one
/// whose API host has a port or a trailing dot: gh 2.98 picks the token by
/// the host with its port (`getHost`) and sends no `GH_TOKEN` there; gh
/// 2.106 drops the port first (`getHostname`) and sends the caller's
/// `GH_TOKEN`, if any, but no token knives mints; a trailing dot gets none
/// in either. A plain http URL names none either: knives refuses it before
/// routing ([`names_plain_http_url`]). Any other word is read as a path, as
/// before: gh fails on each such word that holds `://`, so no token of it
/// reaches GitHub.
fn api_path(word: &str) -> Option<&str> {
    let Some((scheme, rest)) = word.split_once("://") else {
        return Some(word);
    };
    if scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    if !scheme.eq_ignore_ascii_case("https") {
        return Some(word);
    }
    let (authority, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    is_api_host(authority).then(|| path.strip_prefix('/').unwrap_or(path))
}

/// Whether `authority` is one of GitHub's API hosts as written:
/// `api.<host>` or `uploads.<host>`, in any case, with no user, port or
/// trailing dot.
fn is_api_host(authority: &str) -> bool {
    authority.split_once('.').is_some_and(|(name, domain)| {
        ["api", "uploads"]
            .iter()
            .any(|api| name.eq_ignore_ascii_case(api))
            && domain.eq_ignore_ascii_case(DEFAULT_HOST)
    })
}

/// Whether gh sends this call where an App token of knives' is for:
/// `github.com` as gh normalizes the call's effective host
/// ([`receipt_auth::on_github`]: `--hostname`, `GH_HOST`, a repository's,
/// selector's or fork source's host, a search's `GH_HOST`), and, for a full
/// URL endpoint, an https URL of GitHub's API hosts
/// ([`full_url_off_api_host`]).
fn reaches_github_api(args: &[String], cwd: &Path) -> bool {
    !full_url_off_api_host(args) && receipt_auth::on_github(args, Some(cwd))
}

/// Whether a `gh api` call's endpoint is a full URL (it holds `://`) other
/// than an https URL of GitHub's API hosts ([`is_api_host`]). gh sends
/// `GH_TOKEN` to `<host>` itself, its subdomains and `*.ghe.com` as well,
/// so a minted App token would reach a host that is not GitHub's API, and
/// a URL of another scheme is no request to GitHub's API: knives mints none
/// for such a call.
fn full_url_off_api_host(args: &[String]) -> bool {
    if args.first().map(String::as_str) != Some("api") {
        return false;
    }
    let Some((scheme, rest)) = api_endpoint(args).and_then(|endpoint| endpoint.split_once("://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !(scheme.eq_ignore_ascii_case("https") && is_api_host(authority))
}

/// Flags that take their value as the next argument when written without `=`,
/// in every gh command that has them. gh (pflag) reads that next argument as the
/// value even when it is `--`. Only flags that take a value in every gh command
/// that has them are listed. `command_value_flags` adds flags whose value
/// rules depend on the command, such as `-l` and `--json`.
const VALUE_FLAGS: &[&str] = &[
    "-R",
    "--repo",
    "--owner",
    "-q",
    "--jq",
    "-b",
    "--body",
    "-F",
    "--body-file",
    "--branch",
    "--reason",
    "--color",
    "--interval",
    "--subject",
    "--match-head-commit",
    "--author-email",
    "-A",
    "--label",
    "--milestone",
    "--project",
    "--reviewer",
    "--assignee",
    "-T",
    "--title",
    "--recover",
    "--notes",
    "--notes-file",
    "--head",
    "-H",
    "--base",
    "-B",
    "--limit",
    "-L",
    "--search",
    "-S",
    "--author",
    "--method",
    "-X",
    "--hostname",
    "--field",
    "--raw-field",
    "--header",
    "--input",
    "--cache",
    "--ref",
    "--workflow",
    "--event",
    "--team",
    "--commenter",
];

fn takes_value(flag: &str) -> bool {
    VALUE_FLAGS.contains(&flag)
}

/// The arguments gh parses as flags: everything before the first `--` that
/// gh takes as a terminator. After it gh reads every word as a positional (a
/// search term, say), so owner scans read flags only and a search for the words
/// `--owner acme` routes nowhere. A `--` directly after a value-taking flag
/// without `=` is that flag's value, not a terminator: `--body -- -R acme/x`
/// still targets acme/x.
fn before_terminator(args: &[String]) -> &[String] {
    before_terminator_with_values(args, &command_value_flags(args))
}

fn before_terminator_with_values<'args>(
    args: &'args [String],
    value_flags: &(impl Iterator<Item = &'static str> + Clone),
) -> &'args [String] {
    let mut index = 0;
    while let Some(argument) = args.get(index) {
        if argument == "--" {
            return args.get(..index).unwrap_or(args);
        }
        index += if flag_takes_next_value(value_flags, argument) {
            2
        } else {
            1
        };
    }
    args
}

/// The subcommands of `gh search`, which have no aliases (gh 2.106.1
/// `pkg/cmd/search/search.go`). Any other word where the subcommand stands
/// is text gh fails on, not a subcommand.
const SEARCH_CHILDREN: &[&str] = &["code", "commits", "issues", "prs", "repos"];

/// The flags that take a value in the `gh search` subcommands (gh 2.98 `gh
/// search code|commits|issues|prs|repos --help`). None is boolean in another
/// search subcommand, so their union reads every one of them.
const SEARCH_VALUE_FLAGS: &[&str] = &[
    "--extension",
    "--filename",
    "-q",
    "--jq",
    "--json",
    "--language",
    "-L",
    "--limit",
    "--match",
    "--owner",
    "-R",
    "--repo",
    "--size",
    "-t",
    "--template",
    "--author",
    "--author-date",
    "--author-email",
    "--author-name",
    "--committer",
    "--committer-date",
    "--committer-email",
    "--committer-name",
    "--hash",
    "--order",
    "--parent",
    "--sort",
    "--tree",
    "--visibility",
    "--app",
    "--assignee",
    "--closed",
    "--commenter",
    "--comments",
    "--created",
    "--interactions",
    "--involves",
    "--label",
    "--mentions",
    "--milestone",
    "--project",
    "--reactions",
    "--search-type",
    "--state",
    "--team-mentions",
    "--updated",
    "-B",
    "--base",
    "--checks",
    "-H",
    "--head",
    "--merged-at",
    "--review",
    "--review-requested",
    "--reviewed-by",
    "--followers",
    "--forks",
    "--good-first-issues",
    "--help-wanted-issues",
    "--include-forks",
    "--license",
    "--number-topics",
    "--stars",
    "--topic",
];

/// The owner of a `gh search` call's `--owner` flags (`--owner x` or
/// `--owner=x`), read as gh reads them: pflag's string slice (v1.1.0
/// `string_slice.go`) reads each occurrence as one CSV record
/// ([`csv_record`]) and appends its fields, an empty value adding none, and
/// gh's query skips an empty field (gh 2.106.1 `pkg/search/query.go`). The
/// first non-empty field routes as an owner ([`Named::owner`]); a value that
/// is no CSV record, which gh refuses before any request, is
/// [`Named::Refused`]. `--repo` is read by `repo_flag`. A word that is
/// another flag's value is no flag, as gh reads it: `gh search issues --label
/// --owner acme` searches for `acme` with the label `--owner`, by no owner.
fn search_owner_flag(args: &[String]) -> Option<Named> {
    let mut words = before_terminator(args).iter().skip(1);
    let mut owners = Vec::new();
    while let Some(argument) = words.next() {
        let value = if argument == "--owner" {
            words.next().map(String::as_str)
        } else if let Some(value) = argument.strip_prefix("--owner=") {
            Some(value)
        } else {
            if takes_value(argument) || leaves_value_to_next(SEARCH_VALUE_FLAGS, argument) {
                words.next();
            }
            None
        };
        if let Some(value) = value {
            let Some(fields) = csv_record(value) else {
                return Some(Named::Refused);
            };
            owners.extend(fields);
        }
    }
    owners
        .iter()
        .find(|owner| !owner.is_empty())
        .map(|owner| Named::owner(owner))
}

/// The fields of the first record in `text` as Go's `encoding/csv`
/// `Reader.Read` returns them with its defaults, which pflag reads a string
/// slice flag's value with (`readAsCSV`); an empty text has no field. Go
/// reads `\r\n` as `\n`, drops a last `\r`, and skips empty lines before the
/// record. A quoted field may hold a comma, a line break and a doubled
/// quote. None where Go returns an error: no record, a quote inside an
/// unquoted field, text after a closing quote, or a quote left open.
fn csv_record(text: &str) -> Option<Vec<String>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    let text = text.strip_suffix('\r').unwrap_or(text).replace("\r\n", "\n");
    let mut rest = text.trim_start_matches('\n');
    if rest.is_empty() {
        return None;
    }
    let mut fields = Vec::new();
    loop {
        let tail = if let Some(quoted) = rest.strip_prefix('"') {
            let mut field = String::new();
            let mut tail = quoted;
            loop {
                let (inside, after) = tail.split_once('"')?;
                field.push_str(inside);
                tail = after;
                match tail.strip_prefix('"') {
                    Some(after) => {
                        field.push('"');
                        tail = after;
                    }
                    None => break,
                }
            }
            if !tail.is_empty() && !tail.starts_with([',', '\n']) {
                return None;
            }
            fields.push(field);
            tail
        } else {
            let end = rest.find([',', '\n']).unwrap_or(rest.len());
            let (field, tail) = rest.split_at(end);
            if field.contains('"') {
                return None;
            }
            fields.push(field.to_owned());
            tail
        };
        match tail.strip_prefix(',') {
            Some(after) => rest = after,
            None => return Some(fields),
        }
    }
}

/// The words of a `gh search` call's query: each positional after its
/// subcommand, which gh joins into the query text, and every word after a
/// `--`. A flag's value is no query word (`--owner octocat`). The call may
/// have flags before `search` or before its subcommand, as gh's command
/// finder reads them ([`cobra_command_index`]). A word where the subcommand
/// stands that is no subcommand of gh's ([`SEARCH_CHILDREN`]) counts as
/// query text too: gh fails on it, and may echo it.
pub(super) fn search_terms(args: &[String]) -> Vec<&str> {
    let Some(rest) = cobra_command_index(args, ROOT_BOOLEANS)
        .filter(|&at| args.get(at).is_some_and(|word| word == "search"))
        .and_then(|at| args.get(at + 1..))
    else {
        return Vec::new();
    };
    let Some(subcommand) = cobra_command_index(rest, ROOT_BOOLEANS) else {
        return Vec::new();
    };
    let mut terms: Vec<&str> = rest
        .get(subcommand)
        .filter(|word| !SEARCH_CHILDREN.contains(&word.as_str()))
        .map(String::as_str)
        .into_iter()
        .collect();
    let mut words = rest.iter().skip(subcommand + 1);
    while let Some(word) = words.next() {
        if word == "--" {
            terms.extend(words.map(String::as_str));
            break;
        }
        if word == "-" || !word.starts_with('-') {
            terms.push(word.as_str());
        } else if leaves_value_to_next(SEARCH_VALUE_FLAGS, word) {
            words.next();
        }
    }
    terms
}

/// A `gh api` call's field flags and whether it sends `--input`.
struct ApiFields<'a> {
    /// The `key=value` assignment of each field flag, in order, with whether
    /// it is a typed field (`-F`/`--field`), whose `@path` value gh reads
    /// from that file.
    fields: Vec<(bool, &'a str)>,
    /// gh sends the `--input` file as the request body.
    input: bool,
}

/// The `key=value` assignments of a `gh api` call's field flags, in order:
/// each value of `-f`/`--raw-field` and `-F`/`--field`, in every spelling
/// pflag accepts (`-f a=b`, `-fa=b`, `-f=a=b`, `--field a=b`,
/// `--field=a=b`, and a short-flag cluster such as `-if a=b`). Every other
/// value flag's value is skipped, so text in a `--template`, `--jq` or
/// `-H` value is never a field, and the scan ends at the first `--` that is
/// no flag's value.
fn api_fields(args: &[String]) -> ApiFields<'_> {
    let mut api = ApiFields {
        fields: Vec::new(),
        input: false,
    };
    let mut words = args.iter().skip(1);
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        let Some((flag, attached)) = value_flag(&API_VALUE_FLAGS.iter().copied(), word) else {
            continue;
        };
        let value = attached.or_else(|| words.next().map(String::as_str));
        match flag {
            "-f" | "--raw-field" => api.fields.extend(value.map(|value| (false, value))),
            "-F" | "--field" => api.fields.extend(value.map(|value| (true, value))),
            "--input" => api.input = true,
            _ => {}
        }
    }
    api
}

/// The value gh sends for a field: its text, or, for a typed field whose
/// value starts with `@`, the bytes of that file, relative to the working
/// directory. None when knives cannot know it: `@-`, standard input, which
/// gh reads and knives leaves to it, or a file that is not a regular file
/// knives can read as UTF-8.
fn field_value(typed: bool, value: &str) -> Option<std::borrow::Cow<'_, str>> {
    let Some(path) = value.strip_prefix('@').filter(|_| typed) else {
        return Some(std::borrow::Cow::Borrowed(value));
    };
    if path == "-" {
        return None;
    }
    let file = receipt_auth::regular_file(Path::new(path))?;
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::Read::take(file, FIELD_FILE_MAX), &mut text)
        .ok()?;
    Some(std::borrow::Cow::Owned(text))
}

/// The most of a field's file knives reads.
const FIELD_FILE_MAX: u64 = 1 << 20;

/// The value bound to GraphQL variable `name` by a `gh api` field
/// ([`api_fields`]), read as gh sends it ([`field_value`]): the first
/// field of that key whose value is shaped like a login. A value knives
/// cannot know is no owner, and neither is one that is not shaped like a
/// login; `-F` coercions such as `true` or `42` pass the charset and route
/// like the login they spell, which is what `-f` would have sent anyway.
fn field_argument(fields: &[(bool, &str)], name: &str) -> Option<String> {
    for &(typed, field) in fields {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        if key != name {
            continue;
        }
        let value = field_value(typed, value)?;
        if is_owner_shaped(&value) {
            return Some(value.into_owned());
        }
    }
    None
}

/// The characters a GitHub login or organization name may carry.
fn is_owner_shaped(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The repository a command targets when its arguments name none (no `-R`, no
/// `gh repo` repository positional): gh's own `GH_REPO` override, inside a
/// checkout or not (shim parity has no equivalent; the shim predates scripts
/// that target by environment).
fn gh_repo_environment() -> Option<String> {
    std::env::var("GH_REPO")
        .ok()
        .filter(|spec| !spec.is_empty())
}

/// The flags that take a value in each `gh repo` subcommand whose first
/// positional is the repository it acts on (gh 2.98 `--help`, the hidden
/// `garden` and `credits` included), or None for the other subcommands:
/// `rename`'s positional is the new name and `list`'s an owner.
fn repo_value_flags(subcommand: &str) -> Option<&'static [&'static str]> {
    Some(match subcommand {
        "view" => &["-b", "--branch", "-q", "--jq", "--json", "-t", "--template"],
        "clone" => &["-u", "--upstream-remote-name"],
        "fork" => &["--fork-name", "--org", "--remote-name"],
        "edit" => &[
            "--add-topic",
            "--default-branch",
            "-d",
            "--description",
            "-h",
            "--homepage",
            "--remove-topic",
            "--squash-merge-commit-message",
            "--visibility",
        ],
        "sync" => &["-b", "--branch", "-s", "--source"],
        "delete" | "archive" | "unarchive" | "set-default" | "garden" | "credits" => &[],
        _ => return None,
    })
}

/// A `gh repo view|clone|fork|…` call: one of the subcommands whose first
/// positional is the repository it acts on. gh rejects `-R` on all of them, so
/// a `-R` or `--repo=` word there is some flag's value and never the target.
struct RepoSubcommand<'a> {
    /// The subcommand's index in the arguments.
    at: usize,
    name: &'a str,
    value_flags: &'static [&'static str],
}

/// The `gh repo` subcommand this call is, when it is one that takes a
/// repository positional.
fn repo_subcommand(args: &[String]) -> Option<RepoSubcommand<'_>> {
    let mut words = before_terminator(args)
        .iter()
        .enumerate()
        .filter(|(_, argument)| !argument.starts_with('-'));
    if words.next().map(|(_, word)| word.as_str()) != Some("repo") {
        return None;
    }
    let (at, name) = words.next()?;
    Some(RepoSubcommand {
        at,
        name,
        value_flags: repo_value_flags(name)?,
    })
}

/// The target a [`RepoSubcommand`] call names, if any: its first positional,
/// the repository gh acts on whatever the checkout or `GH_REPO` says. gh reads
/// the first word after `--` as that positional too (`gh repo view --
/// acme/widgets`). A bare name is a repository of the caller's own account,
/// whose owner knives cannot know, so only a spec with an owner counts.
/// `gh repo fork --org ORG` creates the fork in ORG, so ORG is its target, by
/// owner alone as a `gh api` path owner is. A spec whose owner is no login is
/// [`Named::Refused`].
fn repo_subcommand_target(args: &[String], subcommand: &RepoSubcommand<'_>) -> Option<Named> {
    let (positional, org) = repo_subcommand_words(args, subcommand);
    if let Some(org) = org.filter(|org| is_owner_shaped(org)) {
        return Some(Named::Target(format!("{org}/gh-api")));
    }
    positional
        .filter(|spec| spec.contains('/'))
        .map(|spec| Named::routed(spec.to_owned()))
}

/// A [`RepoSubcommand`] call's first positional, and for `gh repo fork`
/// its last `--org` value.
fn repo_subcommand_words<'a>(
    args: &'a [String],
    subcommand: &RepoSubcommand<'_>,
) -> (Option<&'a str>, Option<&'a str>) {
    let mut positional = None;
    let mut org = None;
    let mut rest = args.iter().skip(subcommand.at + 1);
    while let Some(argument) = rest.next() {
        if argument == "--" {
            positional = positional.or_else(|| rest.next().map(String::as_str));
            break;
        }
        if subcommand.name == "fork" {
            // pflag keeps the last value of a repeated string flag.
            if argument == "--org" {
                org = rest.next().map(String::as_str);
                continue;
            }
            if let Some(value) = argument.strip_prefix("--org=") {
                org = Some(value);
                continue;
            }
        }
        if leaves_value_to_next(subcommand.value_flags, argument) {
            rest.next();
        } else if !argument.starts_with('-') {
            positional = positional.or(Some(argument.as_str()));
        }
    }
    (positional, org)
}

/// The source repository a `gh repo fork` call names, whose host gh sends
/// the call to whatever `--org` says.
pub(super) fn fork_source(args: &[String]) -> Option<&str> {
    let subcommand = repo_subcommand(args).filter(|subcommand| subcommand.name == "fork")?;
    repo_subcommand_words(args, &subcommand).0
}

/// Whether `argument` takes the next argument as its value: one of
/// `value_flags` written alone, or a cluster of short flags (`-wb main`) whose
/// first value-taking letter is its last. A value letter inside the cluster
/// takes the rest of it as its value (`-bmain`), as pflag reads it.
fn leaves_value_to_next(value_flags: &[&str], argument: &str) -> bool {
    flag_takes_next_value(&value_flags.iter().copied(), argument)
}

fn flag_takes_next_value<'a>(
    value_flags: &(impl Iterator<Item = &'a str> + Clone),
    argument: &str,
) -> bool {
    value_flag(value_flags, argument).is_some_and(|(_, attached)| attached.is_none())
}

/// Identifies the flag that takes a value and the remainder attached to it.
fn value_flag<'flag, 'arg>(
    value_flags: &(impl Iterator<Item = &'flag str> + Clone),
    argument: &'arg str,
) -> Option<(&'flag str, Option<&'arg str>)> {
    find_value_flag(value_flags, argument, false)
}

fn find_value_flag<'flag, 'arg>(
    value_flags: &(impl Iterator<Item = &'flag str> + Clone),
    argument: &'arg str,
    allow_clustered_repo: bool,
) -> Option<(&'flag str, Option<&'arg str>)> {
    if argument.starts_with("--") {
        let (name, value) = argument
            .split_once('=')
            .map_or((argument, None), |(name, value)| (name, Some(value)));
        let flag = value_flags.clone().find(|flag| *flag == name)?;
        return Some((flag, value));
    }
    let letters = argument.strip_prefix('-')?;
    letters
        .char_indices()
        .take_while(|(_, letter)| *letter != '=')
        .find_map(|(start, letter)| {
            let end = start + letter.len_utf8();
            let name = letters.get(start..end)?;
            let flag = value_flags.clone().find(|flag| {
                flag.strip_prefix('-') == Some(name)
                    && (allow_clustered_repo || start == 0 || name != "R")
            })?;
            let rest = letters.get(end..)?;
            // pflag drops a `=` after the letter only when something follows
            // it: `-X=GET` is GET, and `-X=` is the value `=`.
            let attached = (!rest.is_empty()).then(|| {
                rest.strip_prefix('=')
                    .filter(|value| !value.is_empty())
                    .unwrap_or(rest)
            });
            Some((flag, attached))
        })
}

/// The explicit repository, using the last value of gh's scalar repository flag.
pub(crate) fn repo_flag(args: &[String]) -> Option<Named> {
    // Search can query several repositories. Keep its first routing target.
    let search = args.first().is_some_and(|word| word == "search")
        || matches!(command_words(args), Some(("search", _, _)));
    let value_flags = command_value_flags(args);
    let mut args = before_terminator_with_values(args, &value_flags).iter();
    let mut repository = None;
    while let Some(argument) = args.next() {
        if let Some((flag, attached)) = value_flag(&value_flags, argument) {
            let value = attached.or_else(|| args.next().map(String::as_str));
            if matches!(flag, "-R" | "--repo") {
                repository = value;
                if search {
                    break;
                }
            }
        }
    }
    repository.map(|value| Named::repository(value.to_owned()))
}

/// The `<owner>/<repo>` a `gh pr`, `gh issue` or `gh agent-task view` selector
/// URL names (`gh pr view https://<DEFAULT_HOST>/acme/widgets/pull/7`). gh acts on
/// the URL's repository whatever `-R`, `GH_REPO` or the checkout say (gh 2.98:
/// `pr/shared/finder.go` `ParseURL`, `issue/shared/lookup.go`
/// `tryParseIssueFromURL`). `gh run` and `gh workflow` take numeric ids, never
/// URLs, so they have no such selector. A URL whose owner is no login is
/// [`Named::Refused`].
fn selector_url_target(args: &[String]) -> Option<Named> {
    let (selector, kinds) = selector_url(args)?;
    let repository = github_selector_repo(selector, kinds)?;
    let owner = repository.split('/').next().unwrap_or_default();
    Some(if is_owner_shaped(owner) {
        Named::Target(repository)
    } else {
        Named::Refused
    })
}

fn selector_url(args: &[String]) -> Option<(&str, &'static [&'static str])> {
    let (group, at, subcommand) = command_words(args)?;
    let kinds: &[&str] = match (group, subcommand) {
        ("pr", _) | ("agent-task", "view") => &["pull"],
        ("issue", _) => &["issues", "pull"],
        _ => return None,
    };
    Some((positional_after(args, at)?, kinds))
}

/// The `<owner>/<repo>` of an http(s) URL on the App's host whose path is
/// `/<owner>/<repo>/<kind>/<number>…` for one of `kinds`, read as gh reads it
/// (Go's `url.Parse`, then gh's own host normalization): the scheme in any
/// case, userinfo and port dropped, the host lowercased without `www.`, the
/// path percent-decoded (`%70ull` is `pull`, `%2F` a `/`), the number only a
/// leading run of digits. Another host's URL routes nothing: the App's
/// routes cover the default host alone.
fn github_selector_repo(selector: &str, kinds: &[&str]) -> Option<String> {
    let (host, owner, repo) = selector_repository(selector, kinds)?;
    (host == DEFAULT_HOST).then(|| format!("{owner}/{repo}"))
}

/// The host, owner and repository of a selector URL ([`github_selector_repo`]),
/// or None where gh reads no such URL, a `%` that starts no escape outside
/// the query among them (Go's `url.Parse` fails there). An ASCII escape in
/// the path reads as its character, as gh reads Go's decoded `URL.Path`; any
/// other escape stays as written, so an owner holding one is no login. A
/// host holding an escape stays as written, which is no host name, so the
/// call counts as going to another host.
fn selector_repository(selector: &str, kinds: &[&str]) -> Option<(String, String, String)> {
    let (scheme, rest) = selector.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split_once(':').map_or(host, |(host, _)| host);
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host.is_empty() {
        return None;
    }
    let (path, fragment) = path.split_once('#').unwrap_or((path, ""));
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    let escapes_valid = |text: &str| {
        text.match_indices('%').all(|(at, _)| {
            text.get(at + 1..at + 3)
                .is_some_and(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        })
    };
    if ![authority, path, fragment].into_iter().all(escapes_valid) {
        return None;
    }
    let path = receipt_text::decode_ascii_escapes(path).0;
    let mut segments = path.strip_prefix('/')?.split('/');
    let (owner, repo, kind, number) = (
        segments.next()?,
        segments.next()?,
        segments.next()?,
        segments.next()?,
    );
    (!owner.is_empty()
        && !repo.is_empty()
        && kinds.contains(&kind)
        && number.starts_with(|character: char| character.is_ascii_digit()))
    .then(|| (host.to_owned(), owner.to_owned(), repo.to_owned()))
}

/// The https URL targeted by this invocation (shim lines 75-179), as
/// [`Named::Target`]; [`Named::Refused`] when the arguments name a target whose
/// owner is no login; or `Ok(None)` when nothing routes (outside any
/// repository, or a repository with no usable remote).
///
/// Errs when routing needs git and the invocation sits inside a checkout whose
/// git cannot be read — a broken worktree registration, say. Arguments that
/// name the target themselves (a PR or issue selector URL, `-R`, a `gh repo`
/// repository positional, `GH_REPO`, a `gh api` owner) read no git and still
/// resolve. The caller reports git's own words and stops: resolving
/// such a checkout to "no target" would run gh on ambient auth, which an agent
/// session does not have, so the agent would see gh's login error instead of
/// git's.
pub(crate) fn resolve_target_url(
    args: &[String],
    cwd: &Path,
) -> Result<Option<Named>, crate::bind::BindError> {
    // The first target the arguments name decides. One whose owner is no login
    // routes nothing, and no later source stands in for it.
    let (api_owner, repo_spec) = match (owner_from_api_args(args), named_repository(args)) {
        (Some(Named::Refused), _) | (None, Some(Named::Refused)) => {
            return Ok(Some(Named::Refused));
        }
        (Some(Named::Target(owner)), _) => (Some(owner), None),
        (None, Some(Named::Target(spec))) => (None, Some(spec)),
        (None, None) => (None, None),
    };
    let needs_git_inputs = api_owner.is_none() && repo_spec.is_none();
    let resolved_remote = needs_git_inputs
        .then(|| gh_resolved_remotes(cwd).into_iter().next())
        .flatten();
    let registry = needs_git_inputs
        .then(|| crate::config::load(&crate::config::default_config_path()).ok())
        .flatten();
    let bound = match registry
        .as_ref()
        .map(|registry| crate::bind::here(registry, cwd))
    {
        Some(Ok(fork)) => Some(fork),
        Some(Err(crate::bind::Unbound::Unreadable(error))) => return Err(error),
        Some(Err(_)) | None => None,
    };
    let registered_entry = bound.as_ref().map(|fork| fork.entry);
    let requires_remotes = needs_git_inputs
        && (resolved_remote
            .as_ref()
            .is_some_and(|resolved| resolved.value == "base")
            || registered_entry.is_none());
    let remotes = if requires_remotes {
        match bound.as_ref().map(|fork| fork.checkout.remotes.clone()) {
            Some(remotes) => remotes,
            None => match crate::bind::checkout_root(cwd) {
                Some(root) => crate::bind::remotes(&root)?,
                None => BTreeMap::new(),
            },
        }
    } else {
        BTreeMap::new()
    };

    Ok(resolve_from_inputs(TargetInputs {
        api_owner: api_owner.as_deref(),
        repo_spec: repo_spec.as_deref(),
        resolved_remote: resolved_remote.as_ref().map(|resolved| ResolvedRemote {
            name: &resolved.name,
            value: &resolved.value,
        }),
        registered_entry,
        remotes: &remotes,
    })
    .map(Named::Target))
}

/// The repository the call names apart from a `gh api` owner: a selector URL,
/// a `gh repo` positional or `-R`, then `GH_REPO`.
fn named_repository(args: &[String]) -> Option<Named> {
    selector_url_target(args)
        .or_else(|| {
            repo_subcommand(args).map_or_else(
                || repo_flag(args),
                |subcommand| repo_subcommand_target(args, &subcommand),
            )
        })
        .or_else(|| gh_repo_environment().map(Named::repository))
}

/// A `gh-resolved` marker owned after parsing git config at the process boundary.
struct OwnedResolvedRemote {
    name: String,
    value: String,
}

/// A borrowed `gh-resolved` marker supplied to the pure target resolver.
struct ResolvedRemote<'a> {
    name: &'a str,
    value: &'a str,
}

/// The borrowed candidates for the pure target-resolution seam.
struct TargetInputs<'a> {
    api_owner: Option<&'a str>,
    repo_spec: Option<&'a str>,
    resolved_remote: Option<ResolvedRemote<'a>>,
    registered_entry: Option<&'a crate::config::RepoEntry>,
    remotes: &'a BTreeMap<String, String>,
}

/// Resolves steps 0–3 in shim order: API owner, explicit repo, marker, then remotes.
///
/// Steps 0–2 are terminal when their inputs exist; only their absence advances to the
/// next step (shim lines 123-178).
fn resolve_from_inputs(inputs: TargetInputs<'_>) -> Option<String> {
    if let Some(owner) = inputs.api_owner {
        return url_from_spec(&format!("{owner}/gh-api"));
    }
    if let Some(spec) = inputs.repo_spec {
        return url_from_spec(spec);
    }
    if let Some(resolved) = inputs.resolved_remote {
        return if resolved.value == "base" {
            inputs
                .remotes
                .get(resolved.name)
                .and_then(|url| normalize_url(url))
        } else {
            url_from_spec(resolved.value)
        };
    }
    preferred_remote_url(inputs.registered_entry, inputs.remotes)
}

/// The `gh repo set-default` markers in the order git reports them.
fn gh_resolved_remotes(cwd: &Path) -> Vec<OwnedResolvedRemote> {
    // `bind::git` forbids discovery above its directory, so run it from the checkout root.
    let Some(output) = crate::bind::checkout_root(cwd)
        .and_then(|root| {
            crate::bind::git(&root)
                .args(["config", "--get-regexp", "^remote\\..*\\.gh-resolved$"])
                .output()
                .ok()
        })
        .filter(|output| output.status.success())
    else {
        return Vec::new();
    };
    let Ok(markers) = std::str::from_utf8(&output.stdout) else {
        return Vec::new();
    };
    markers
        .lines()
        .filter_map(|line| {
            // An empty marker remains terminal for the App target resolver.
            let (key_with_value, value) =
                line.rsplit_once(char::is_whitespace).unwrap_or((line, ""));
            let (key, _) = key_with_value.rsplit_once(".gh-resolved")?;
            let name = key.strip_prefix("remote.")?;
            Some(OwnedResolvedRemote {
                name: name.to_owned(),
                value: value.to_owned(),
            })
        })
        .collect()
}

/// Prefers configured fork roles before the shim's ordered remote fallback (shim lines 165-178).
///
/// Role-first selection is our intentional divergence: the shim has no registry concept,
/// and a registered fork with nonstandard remote names would otherwise misroute.
///
/// A remote whose URL names no repository on a host ([`remote_target_url`]) is
/// passed over, as gh passes it over for the next remote.
fn preferred_remote_url(
    registered_entry: Option<&crate::config::RepoEntry>,
    remotes: &BTreeMap<String, String>,
) -> Option<String> {
    if let Some(entry) = registered_entry {
        return [crate::config::Role::Upstream, crate::config::Role::Origin]
            .into_iter()
            .find_map(|role| normalize_url(entry.remote(role)));
    }

    ["upstream", "github", "origin"]
        .into_iter()
        .find_map(|name| remotes.get(name).and_then(|url| remote_target_url(url)))
        .or_else(|| {
            remotes
                .iter()
                .filter(|(name, _)| !matches!(name.as_str(), "upstream" | "github" | "origin"))
                .find_map(|(_, url)| remote_target_url(url))
        })
}

/// A remote's URL as a target: its https form, when that names a repository on
/// a host. A local path or `file://` URL names none, as a clone of a local
/// repository (`git clone /work/repo`) has for its `origin`; gh skips such a
/// remote for the next one, so routing by it would mint no token for the
/// repository gh acts on.
fn remote_target_url(url: &str) -> Option<String> {
    normalize_url(url).filter(|url| credential_path(url).is_some())
}

/// How a GraphQL query names an owner: inline, or through a variable whose value
/// arrives as a separate field argument.
enum GraphqlValue {
    Literal(String),
    Variable(String),
}

/// First `keyword ( ... field : "value" ... )` or `keyword ( ... field : $var ... )`
/// in the text, returned with the byte offset of the match so callers can pick
/// the leftmost across several keywords (shim parity: one regex, first match
/// wins). The field may stand anywhere in the argument list: GraphQL
/// arguments have no order ([`graphql_argument`]). The keyword counts only
/// as a whole GraphQL name outside strings and comments ([`graphql_code`]).
fn graphql_field(text: &str, keyword: &str, field: &str) -> Option<(usize, GraphqlValue)> {
    let (text, code) = graphql_code(text);
    let mut from = 0;
    while let Some(at) = text.get(from..)?.find(keyword).map(|at| from + at) {
        from = at + keyword.len();
        let whole = text
            .get(..at)
            .and_then(|before| before.chars().next_back())
            .is_none_or(|before| !is_graphql_name_char(before));
        if !whole || !code.get(at).copied().unwrap_or_default() {
            continue;
        }
        let list = text
            .get(from..)
            .and_then(|after| after.trim_start().strip_prefix('('));
        if let Some(value) = list.and_then(|list| graphql_argument(list, field)) {
            return Some((at, value));
        }
    }
    None
}

/// `text` with each GraphQL comment, `#` to the end of its line outside a
/// string, blanked to spaces of the same width, and for each byte whether
/// it is code: outside strings and comments. A string is quoted with `"`,
/// or `'` as the shim read it, with `\` escapes.
fn graphql_code(text: &str) -> (String, Vec<bool>) {
    let mut blanked = String::with_capacity(text.len());
    let mut code = Vec::with_capacity(text.len());
    let mut quote = None;
    let mut escaped = false;
    let mut comment = false;
    for character in text.chars() {
        let width = character.len_utf8();
        if comment && !matches!(character, '\n' | '\r') {
            blanked.extend(std::iter::repeat_n(' ', width));
            code.extend(std::iter::repeat_n(false, width));
            continue;
        }
        comment = false;
        let mut is_code = false;
        if let Some(open) = quote {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == open {
                quote = None;
            }
        } else if character == '#' {
            comment = true;
            blanked.push(' ');
            code.push(false);
            continue;
        } else if matches!(character, '"' | '\'') {
            quote = Some(character);
        } else {
            is_code = true;
        }
        blanked.push(character);
        code.extend(std::iter::repeat_n(is_code, width));
    }
    (blanked, code)
}

/// Whether `character` may be part of a GraphQL name (`[_A-Za-z0-9]`).
const fn is_graphql_name_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

/// The value of argument `field` in the GraphQL argument list that `list`
/// starts (the text after its `(`, comments blanked), wherever it stands in
/// the list: a quoted login, or a `$variable`. The list ends at its first
/// `)` outside quotes. Quoted text is skipped, so a name inside a string
/// value is no argument, and a name counts only where one starts: after no
/// character of a name or `$` (`"widgets"owner:"acme"` names acme).
fn graphql_argument(list: &str, field: &str) -> Option<GraphqlValue> {
    let mut quote = None;
    let mut escaped = false;
    let mut previous: Option<char> = None;
    for (at, character) in list.char_indices() {
        let starts_name =
            previous.is_none_or(|before| !(is_graphql_name_char(before) || before == '$'));
        previous = Some(character);
        if let Some(open) = quote {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == open {
                quote = None;
            }
            continue;
        }
        match character {
            '"' | '\'' => {
                quote = Some(character);
                continue;
            }
            ')' => return None,
            _ => {}
        }
        let Some(rest) = list
            .get(at..)
            .and_then(|rest| rest.strip_prefix(field))
            .and_then(|rest| rest.trim_start().strip_prefix(':'))
            .filter(|_| starts_name)
        else {
            continue;
        };
        let rest = rest.trim_start();
        if let Some(quote) = rest.chars().next().filter(|c| matches!(c, '"' | '\'')) {
            let value: String = rest.chars().skip(1).take_while(|c| *c != quote).collect();
            return is_owner_shaped(&value).then_some(GraphqlValue::Literal(value));
        }
        let name: String = rest
            .strip_prefix('$')?
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        return (!name.is_empty()).then_some(GraphqlValue::Variable(name));
    }
    None
}

/// The pure routing functions, for the `gh_routing` fuzz target.
///
/// The target (`fuzz/fuzz_targets/gh_routing.rs`) checks their properties on
/// every argument list. Built only under `cargo fuzz` (`--cfg fuzzing`): the
/// functions stay private to every shipped build.
#[cfg(fuzzing)]
pub mod fuzzing {
    pub use super::named::Named;

    pub fn repo_flag(args: &[String]) -> Option<Named> {
        super::repo_flag(args)
    }

    pub fn owner_from_api_args(args: &[String]) -> Option<Named> {
        super::owner_from_api_args(args)
    }

    pub fn selector_url_target(args: &[String]) -> Option<Named> {
        super::selector_url_target(args)
    }

    pub fn url_from_spec(spec: &str) -> Option<String> {
        super::url_from_spec(spec)
    }

    pub fn normalize_url(url: &str) -> Option<String> {
        super::normalize_url(url)
    }

    pub fn before_terminator(args: &[String]) -> &[String] {
        super::before_terminator(args)
    }

    pub fn command_words(args: &[String]) -> Option<(&str, usize, &str)> {
        super::command_words(args)
    }

    pub fn positional_after(args: &[String], at: usize) -> Option<&str> {
        super::positional_after(args, at)
    }

    pub fn is_owner_shaped(value: &str) -> bool {
        super::is_owner_shaped(value)
    }

    pub fn takes_value(args: &[String], flag: &str) -> bool {
        super::flag_takes_next_value(&super::command_value_flags(args), flag)
    }

    pub fn names_plain_http_url(args: &[String]) -> bool {
        super::names_plain_http_url(args)
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        reason = "indexing a result in a test is the assertion; a panic is the failure"
    )]

    use super::*;
    use std::collections::BTreeMap;

    /// The jj `knives gh` starts dies with the thread that started it. The
    /// knives that ran this `gh` call kills it on a failed read under a jj
    /// permit, and a jj left running would outlive that permit.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_jj_knives_gh_starts_dies_with_its_parent() {
        use crate::config::test_support::{EnvironmentGuard, environment_lock};
        use std::time::{Duration, Instant};

        let _environment = environment_lock();
        let environment = EnvironmentGuard::capture(&["PATH"]);
        let directory = tempfile::tempdir().expect("create the fake jj's directory");
        let fake = directory.path().join("jj");
        std::fs::write(&fake, "#!/bin/sh\nexec sleep 30\n").expect("write the fake jj");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755))
            .expect("make the fake jj executable");
        environment.set(
            "PATH",
            &format!(
                "{}:{}",
                directory.path().display(),
                std::env::var("PATH").expect("read PATH")
            ),
        );
        let cwd = directory.path().to_path_buf();
        let mut child = std::thread::spawn(move || {
            jj_command(&cwd)
                .args(["root"])
                .stdout(Stdio::null())
                .spawn()
                .expect("start the fake jj")
        })
        .join()
        .expect("the starting thread does not panic");

        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll the fake jj") {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(
            status.and_then(|status| status.signal()),
            Some(9),
            "the jj outlived the thread that started it by 10 s: {status:?}"
        );
    }

    /// The routing functions' answer for a target they route by.
    #[allow(
        clippy::unnecessary_wraps,
        reason = "the routing functions answer an Option, and the assertions compare to one"
    )]
    fn target(value: &str) -> Option<Named> {
        Some(Named::Target(value.to_owned()))
    }

    fn with_env<T>(vars: &[(&'static str, &str)], run: impl FnOnce() -> T) -> T {
        let _lock = crate::config::test_support::environment_lock();
        let names: Vec<&'static str> = vars.iter().map(|(name, _)| *name).collect();
        let guard = crate::config::test_support::EnvironmentGuard::capture(&names);
        for (name, value) in vars {
            guard.set(name, value);
        }
        run()
        // `guard` restores every captured variable when it drops.
    }

    /// [`with_env`] with `PATH` prefixed by `directory`. The prefix is applied
    /// under the lock: another test may hold `PATH` at a scratch value while
    /// this one prepares, and a `PATH` read outside the lock would carry that
    /// value in — and lose `git`.
    fn with_path_prefix<T>(
        directory: &Path,
        vars: &[(&'static str, &str)],
        run: impl FnOnce() -> T,
    ) -> T {
        let _lock = crate::config::test_support::environment_lock();
        let mut names: Vec<&'static str> = vars.iter().map(|(name, _)| *name).collect();
        names.push("PATH");
        let guard = crate::config::test_support::EnvironmentGuard::capture(&names);
        let path = format!(
            "{}:{}",
            directory.display(),
            std::env::var("PATH").expect("PATH")
        );
        guard.set("PATH", &path);
        for (name, value) in vars {
            guard.set(name, value);
        }
        run()
    }

    #[test]
    fn remote_urls_normalize_to_https_with_a_git_suffix() {
        // The shim's stable matching form: https, trailing .git (lines 44-57).
        let host = concat!("github", ".com");
        assert_eq!(
            normalize_url(&format!("git@{host}:acme/work.git")).unwrap(),
            format!("https://{host}/acme/work.git")
        );
        assert_eq!(
            normalize_url(&format!("git@{host}:acme/work")).unwrap(),
            format!("https://{host}/acme/work.git")
        );
        assert_eq!(
            normalize_url(&format!("ssh://git@{host}/acme/work.git")).unwrap(),
            format!("https://{host}/acme/work.git")
        );
        assert_eq!(
            normalize_url(&format!("https://{host}/acme/work")).unwrap(),
            format!("https://{host}/acme/work.git")
        );
        assert_eq!(
            normalize_url(&format!("git@{host}:")).unwrap(),
            format!("git@{host}:.git")
        );
        assert_eq!(
            normalize_url("git@:acme/work").unwrap(),
            "git@:acme/work.git"
        );
        assert_eq!(
            normalize_url(&format!("https://{host}/acme/work.GIT")).unwrap(),
            format!("https://{host}/acme/work.GIT.git")
        );
        assert_eq!(normalize_url(""), None);
    }

    #[test]
    fn a_repo_spec_becomes_a_url_whatever_its_shape() {
        let host = concat!("github", ".com");
        // owner/repo defaults onto the default host (line 71).
        assert_eq!(
            url_from_spec("acme/work").unwrap(),
            format!("https://{host}/acme/work.git")
        );
        // host/owner/repo keeps its host (line 69).
        assert_eq!(
            url_from_spec("forge.example/acme/work").unwrap(),
            "https://forge.example/acme/work.git"
        );
        assert_eq!(
            url_from_spec("forge.example/acme/work/extra").unwrap(),
            "https://forge.example/acme/work/extra.git"
        );
        // A full URL passes through normalization (line 64).
        assert_eq!(
            url_from_spec(&format!("https://{host}/acme/work.git")).unwrap(),
            format!("https://{host}/acme/work.git")
        );
        // So does an scp-form remote with any user or none, which gh's clone takes
        // as a repository argument.
        for spec in [
            format!("git@{host}:acme/work.git"),
            format!("alice@{host}:acme/work"),
            format!("{host}:acme/work"),
        ] {
            assert_eq!(
                url_from_spec(&spec).unwrap(),
                format!("https://{host}/acme/work.git"),
                "{spec}"
            );
        }
        assert_eq!(url_from_spec(""), None);
    }

    #[test]
    fn the_credential_path_is_everything_after_the_host() {
        let host = concat!("github", ".com");
        assert_eq!(
            credential_path(&format!("https://{host}/acme/work.git")).unwrap(),
            "acme/work.git"
        );
        assert_eq!(credential_path("not a url"), None);
        assert_eq!(credential_path(&format!("https://{host}")), None);
        assert_eq!(credential_path("http://forge.example/acme/work.git"), None);
    }

    /// Runs [`mint_token`] for `acme/work` with git routing the default host to a
    /// fake `gh-app-token` whose body is `script`; the scratch dir is returned so
    /// a test can read what the fake recorded.
    fn mint_through(script: &str) -> (tempfile::TempDir, Mint) {
        let dir = tempfile::tempdir().expect("scratch");
        let fake = dir.path().join("gh-app-token");
        std::fs::write(&fake, script).expect("write fake helper");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let gitconfig = dir.path().join("gitconfig");
        let host = concat!("github", ".com");
        std::fs::write(
            &gitconfig,
            format!("[credential \"https://{host}/\"]\n\thelper = !gh-app-token acme\n"),
        )
        .expect("write gitconfig");
        let gitconfig_path = gitconfig.display().to_string();
        let mint = with_path_prefix(
            dir.path(),
            &[
                ("GIT_CONFIG_GLOBAL", &gitconfig_path),
                ("GIT_CONFIG_SYSTEM", "/dev/null"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_COUNT", "0"),
            ],
            || {
                mint_token(
                    &format!("https://{host}/acme/work.git"),
                    CALL_TOKEN_LIFETIME,
                )
            },
        );
        (dir, mint)
    }

    #[test]
    fn a_routed_target_gets_a_minted_token() {
        // Given: a fake gh-app-token that echoes a password when fed a path.
        // When: minting for a target under the routed host.
        let (dir, mint) = mint_through(
            "#!/bin/sh\ncat > \"$0.request\"\nprintf '%s' \"$GH_APP_TOKEN_MIN_LIFETIME\" > \"$0.lifetime\"\nprintf 'username=x-access-token\\npassword=tok-%s\\n' \"$1\"\n",
        );

        // Then: the token comes back, the helper saw the credential request, and
        // it was told how long the token must stay valid.
        assert_eq!(
            mint,
            Mint::Token(Minted {
                token: "tok-acme".to_owned(),
                profile: "acme".to_owned()
            })
        );
        let request = std::fs::read_to_string(dir.path().join("gh-app-token.request"))
            .expect("request captured");
        assert!(request.contains("path=acme/work.git"), "{request}");
        let lifetime = std::fs::read_to_string(dir.path().join("gh-app-token.lifetime"))
            .expect("lifetime captured");
        assert_eq!(lifetime, CALL_TOKEN_LIFETIME.to_string());
    }

    #[test]
    fn a_watching_call_needs_a_fresh_tokens_hour_and_any_other_half_an_hour() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        for watching in [
            &["run", "watch", "123"][..],
            &["run", "watch", "-R", "acme/widgets", "123", "--exit-status"],
            &["pr", "checks", "7", "--watch"],
            &["pr", "checks", "--watch=true", "--fail-fast"],
            &["pr", "checks", "--watch=false", "--watch"],
            &["pr", "checks", "--watch=0", "--watch=T"],
            &["agent-task", "view", "--follow"],
            &["agent-task", "create", "do it", "--follow"],
            &["agent", "view", "1", "--log", "--follow"],
            &["agents", "view", "--follow"],
            &["agent-tasks", "view", "--follow"],
            &["-R", "acme/widgets", "run", "watch", "123"],
            &["--repo", "acme/widgets", "pr", "checks", "--watch"],
        ] {
            assert_eq!(
                required_token_lifetime(&args(watching)),
                WATCH_TOKEN_LIFETIME,
                "{watching:?}"
            );
        }
        for ordinary in [
            &["run", "view", "123"][..],
            &["pr", "checks", "7"],
            &["pr", "checks", "--watch", "--watch=false"],
            &["pr", "checks", "--watch", "--watch=0"],
            &["pr", "checks", "--watch", "--watch=F"],
            &["-R", "run", "pr", "view", "watch"],
            &["pr", "view", "--watch"],
            &["api", "repos/acme/widgets"],
            &["search", "issues", "--", "run", "watch"],
            &["pr", "checks", "--", "--watch"],
        ] {
            assert_eq!(
                required_token_lifetime(&args(ordinary)),
                CALL_TOKEN_LIFETIME,
                "{ordinary:?}"
            );
        }
        // A watch outlives the five minutes a cached token may have left, and a
        // fresh installation token lives exactly the hour a watch asks for.
        const { assert!(CALL_TOKEN_LIFETIME > 5 * 60) };
        assert_eq!(WATCH_TOKEN_LIFETIME, 60 * 60);
        // A watch restarts on a fresh token five minutes before its token expires.
        assert_eq!(WATCH_RESTART_AFTER, 55 * 60);
    }

    #[test]
    fn a_selector_url_names_its_repository_as_gh_reads_it() {
        let host = concat!("github", ".com");
        let pull: &[&str] = &["pull"];
        let issue: &[&str] = &["issues", "pull"];
        for (selector, kinds, expected) in [
            (
                format!("https://{host}/acme/widgets/pull/7"),
                pull,
                Some("acme/widgets"),
            ),
            (
                format!("https://{host}/acme/widgets/pull/7/files"),
                pull,
                Some("acme/widgets"),
            ),
            (
                format!("http://{host}/acme/widgets/pull/7#top"),
                pull,
                Some("acme/widgets"),
            ),
            (
                format!("https://www.{host}/acme/widgets/pull/7"),
                pull,
                Some("acme/widgets"),
            ),
            (
                format!(
                    "https://{}:443/acme/widgets/pull/7?x=1",
                    host.to_ascii_uppercase()
                ),
                pull,
                Some("acme/widgets"),
            ),
            (
                format!("https://bot@{host}/acme/widgets/pull/7"),
                pull,
                Some("acme/widgets"),
            ),
            (
                format!("https://{host}/acme/widgets/issues/3"),
                issue,
                Some("acme/widgets"),
            ),
            (
                format!("https://{host}/acme/widgets/pull/3"),
                issue,
                Some("acme/widgets"),
            ),
            (format!("https://{host}/acme/widgets/issues/3"), pull, None),
            (format!("https://{host}/acme/widgets/pull/"), pull, None),
            (format!("https://{host}/acme/widgets/pull/x7"), pull, None),
            (
                format!("https://{host}/acme/widgets/actions/runs/9"),
                issue,
                None,
            ),
            (format!("https://{host}/acme/widgets"), pull, None),
            (format!("https://{host}//widgets/pull/7"), pull, None),
            (
                "https://forge.example/acme/widgets/pull/7".to_owned(),
                pull,
                None,
            ),
            (format!("ssh://{host}/acme/widgets/pull/7"), pull, None),
            (format!("{host}/acme/widgets/pull/7"), pull, None),
            ("7".to_owned(), pull, None),
            (
                format!("HTTPS://{host}/acme/widgets/pull/7"),
                pull,
                Some("acme/widgets"),
            ),
            (
                format!("Http://{host}/acme/widgets/issues/7"),
                issue,
                Some("acme/widgets"),
            ),
            // gh matches the decoded path (Go's url.Parse, then URL.Path).
            (
                format!("https://{host}/%6Fctocat/Hello-World/pull/5"),
                pull,
                Some("octocat/Hello-World"),
            ),
            (
                format!("https://{host}/octocat/Hello-World/%70ull/5"),
                pull,
                Some("octocat/Hello-World"),
            ),
            (
                format!("https://{host}/octocat%2FHello-World/pull%2F5"),
                pull,
                Some("octocat/Hello-World"),
            ),
            (
                format!("https://{host}/octocat/Hello-World/%69ssues/5"),
                issue,
                Some("octocat/Hello-World"),
            ),
            // Go's url.Parse refuses a `%` that starts no escape, so gh reads
            // no URL there.
            (
                format!("https://{host}/octocat/Hello-World/pull/5%zz"),
                pull,
                None,
            ),
            (
                format!("https://{host}/octocat/Hello-World/pull/5%"),
                pull,
                None,
            ),
        ] {
            assert_eq!(
                github_selector_repo(&selector, kinds).as_deref(),
                expected,
                "{selector}"
            );
        }
    }

    #[test]
    fn an_escaped_selector_url_is_read_on_its_own_host() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // Given: a checkout selector URL on an enterprise host whose kind is
        // escaped, with the alias after a flag and first.
        let url = "https://acme.ghe.com/octocat/Hello-World/%70ull/5";
        for call in [
            args(&["pr", "checkout", url]),
            as_gh_reads(&args(&["--help=false", "co", url])).into_owned(),
            as_gh_reads(&args(&["co", url])).into_owned(),
        ] {
            // When/Then: it is a pull request selector of acme.ghe.com, as
            // gh reads it, so the call goes to that host.
            let read = selector_url(&call)
                .and_then(|(selector, kinds)| selector_repository(selector, kinds))
                .map(|(host, owner, repo)| (host, owner.to_string(), repo.to_string()));
            assert_eq!(
                read,
                Some((
                    "acme.ghe.com".to_owned(),
                    "octocat".to_owned(),
                    "Hello-World".to_owned()
                )),
                "{call:?}"
            );
            assert_eq!(selector_url_target(&call), None, "{call:?}");
        }
        // And: an escaped owner on github.com names that owner.
        let url = format!("https://{DEFAULT_HOST}/%6Fctocat/Hello-World/pull/5");
        for call in [
            args(&["pr", "checkout", &url]),
            as_gh_reads(&args(&["--help=false", "co", &url])).into_owned(),
        ] {
            assert_eq!(
                selector_url_target(&call),
                target("octocat/Hello-World"),
                "{call:?}"
            );
        }
    }

    #[test]
    fn a_clustered_repo_flag_takes_its_separate_value_before_the_selector() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // Given: pflag reads `-fR acme/widgets` as `-f -R acme/widgets`, so
        // the URL after it is gh pr checkout's selector.
        let url = "https://acme.ghe.com/octocat/Hello-World/pull/5";
        for call in [
            args(&["pr", "checkout", "-fR", "acme/widgets", url]),
            as_gh_reads(&args(&["--help=false", "co", "-fR", "acme/widgets", url])).into_owned(),
            as_gh_reads(&args(&["co", "-fR", "acme/widgets", url])).into_owned(),
        ] {
            // When/Then: knives reads the URL as the selector.
            assert_eq!(
                selector_url(&call).map(|(selector, _)| selector),
                Some(url),
                "{call:?}"
            );
            // And: a clustered -R is still no source of the repository.
            assert_eq!(repo_flag(&call), None, "{call:?}");
        }
    }

    #[test]
    fn a_host_that_is_no_hostname_is_neither_github_nor_a_gh_token_host() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let host = DEFAULT_HOST;
        // Given: --hostname values that end in `.github.com` but are no
        // hostname: gh forms `https://api.acme.ghe.com?x=.github.com/`,
        // whose host is api.acme.ghe.com, and sends GH_TOKEN there.
        let spoofs = [
            format!("acme.ghe.com?x=.{host}"),
            format!("acme.ghe.com/.{host}"),
            format!("acme.ghe.com#.{host}"),
            format!("x y.{host}"),
            format!("acme.ghe.com@.{host}"),
        ];
        for spoof in &spoofs {
            for call in [
                args(&["api", &format!("--hostname={spoof}"), "repos/acme/widgets"]),
                args(&["api", "--hostname", spoof, "repos/acme/widgets"]),
                as_gh_reads(&args(&[
                    &format!("--hostname={spoof}"),
                    "api",
                    "repos/acme/widgets",
                ]))
                .into_owned(),
            ] {
                // When/Then: knives reads no github.com and no host gh sends
                // GH_TOKEN to, so it mints nothing.
                assert!(!receipt_auth::on_github(&call, None), "{call:?}");
                assert!(
                    !receipt_auth::Auth::for_args(&call, None).reads_gh_token(),
                    "{call:?}"
                );
            }
        }
        // Control: a hostname of github.com is github.com.
        for hostname in [
            host.to_owned(),
            format!("api.{host}"),
            "GitHub.com".to_owned(),
        ] {
            let call = args(&["api", "--hostname", &hostname, "user"]);
            assert!(receipt_auth::on_github(&call, None), "{call:?}");
            assert!(
                receipt_auth::Auth::for_args(&call, None).reads_gh_token(),
                "{call:?}"
            );
        }
    }

    #[test]
    fn a_search_owner_is_read_as_the_string_slice_gh_parses() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // Given: `--owner` values as pflag's StringSlice reads them (v1.1.0
        // `string_slice.go`): each occurrence a CSV record, quotes allowed,
        // an empty value adding nothing, occurrences accumulating.
        for (call, expected) in [
            (
                &["--owner=\"octocat\"", "search", "issues", "bug"][..],
                target("octocat"),
            ),
            (
                &["search", "issues", "--owner=\"octocat\"", "bug"],
                target("octocat"),
            ),
            (
                &["search", "issues", "--owner", "\"octocat\"", "bug"],
                target("octocat"),
            ),
            (
                &["--owner=", "search", "issues", "--owner=octocat", "bug"],
                target("octocat"),
            ),
            (
                &["search", "issues", "--owner=", "--owner=octocat", "bug"],
                target("octocat"),
            ),
            (
                &["search", "issues", "--owner", "", "--owner", "octocat"],
                target("octocat"),
            ),
            (
                &["--owner=octocat,another", "search", "issues", "bug"],
                target("octocat"),
            ),
            (
                &["search", "issues", "--owner=octocat,another", "bug"],
                target("octocat"),
            ),
            (
                &["search", "issues", "--owner=,octocat", "bug"],
                target("octocat"),
            ),
            (
                &["search", "issues", "--owner=octocat", "--owner=", "bug"],
                target("octocat"),
            ),
            (
                &["search", "issues", "--owner=\"a,b\",octocat", "bug"],
                Some(Named::Refused),
            ),
            // A first effective owner that is no login routes nothing, and no
            // later source stands in for it.
            (
                &["search", "issues", "--owner=a:b", "--owner=octocat"],
                Some(Named::Refused),
            ),
            // gh refuses a value that is no CSV record, and sends nothing.
            (
                &["search", "issues", "--owner=oct\"ocat"],
                Some(Named::Refused),
            ),
            (&["search", "issues", "--owner="], None),
            (&["--owner=", "search", "issues", "bug"], None),
        ] {
            assert_eq!(
                owner_from_api_args(&as_gh_reads(&args(call))),
                expected,
                "{call:?}"
            );
        }
    }

    #[test]
    fn a_routed_target_with_an_empty_password_leaves_gh_on_its_own_auth() {
        // Given: a routed helper that responds with an empty password and exit 0.
        // When: the helper provides no token value.
        let (_dir, mint) = mint_through("#!/bin/sh\ncat > /dev/null\nprintf 'password=\\n'\n");

        // Then: gh runs on its own auth, as for a host no helper is configured for.
        assert_eq!(mint, Mint::Unrouted);
    }

    #[test]
    fn a_routed_target_with_a_blank_password_leaves_gh_on_its_own_auth() {
        // Given: a routed helper whose password is whitespace alone.
        for password in [" ", "\\t", "  \\r"] {
            let script = format!("#!/bin/sh\ncat > /dev/null\nprintf 'password={password}\\n'\n");
            let (_dir, mint) = mint_through(&script);

            // Then: it is no token.
            assert_eq!(mint, Mint::Unrouted, "{password:?}");
        }
    }

    #[test]
    fn a_helper_that_exits_non_zero_refuses_with_its_code() {
        // Given: a routed helper that fails the way gh-app-token does for an owner it
        // cannot serve: quit=1 on stdout, the reason on stderr, exit 1. A password it
        // printed anyway must not be trusted.
        // When: minting.
        let (_dir, mint) = mint_through(
            "#!/bin/sh\ncat > /dev/null\necho 'gh-app-token: no App installation for owner acme' >&2\nprintf 'quit=1\\npassword=tok-stale\\n'\nexit 3\n",
        );

        // Then: the refusal carries the helper's exit code; knives must not run gh.
        assert_eq!(mint, Mint::Refused(3));
    }

    #[test]
    fn a_quit_answer_with_exit_zero_refuses() {
        // Given: a helper that answers quit=1 but exits 0, as git's protocol allows.
        // When: minting.
        let (_dir, mint) = mint_through("#!/bin/sh\ncat > /dev/null\nprintf 'quit=1\\n'\n");

        // Then: quit is a refusal, not a fall-through to gh's own auth.
        assert_eq!(mint, Mint::Refused(1));
    }

    #[test]
    fn a_non_utf8_answer_with_exit_zero_refuses() {
        // Given: a helper that exits 0 with a password knives cannot read as UTF-8.
        // When: minting.
        let (_dir, mint) =
            mint_through("#!/bin/sh\ncat > /dev/null\nprintf 'password=\\377\\376\\n'\n");

        // Then: an unreadable answer is a refusal, not a fall-through to gh's own auth.
        assert_eq!(mint, Mint::Refused(1));
    }

    #[test]
    fn a_helper_that_decides_before_reading_its_request_is_still_heard() {
        // Given: a helper that exits without consuming stdin (knives' write hits a
        // closed pipe).
        // When: minting.
        let (_dir, mint) = mint_through("#!/bin/sh\nexit 2\n");

        // Then: its exit status, not the broken pipe, decides the outcome.
        assert_eq!(mint, Mint::Refused(2));
    }

    #[test]
    fn an_unrouted_target_leaves_gh_on_its_own_auth() {
        // Given: Git has no credential helper for the default host.
        // GIT_CONFIG_GLOBAL/NOSYSTEM mask global+system, not a repo-local helper; this checkout has none.
        let dir = tempfile::tempdir().expect("scratch");
        let gitconfig = dir.path().join("gitconfig");
        std::fs::write(&gitconfig, "").expect("write gitconfig");
        let gitconfig_path = gitconfig.display().to_string();
        let host = concat!("github", ".com");

        // When: minting a token for the default host.
        let mint = with_env(
            &[
                ("GIT_CONFIG_GLOBAL", &gitconfig_path),
                ("GIT_CONFIG_SYSTEM", "/dev/null"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_COUNT", "0"),
            ],
            || {
                mint_token(
                    &format!("https://{host}/acme/work.git"),
                    CALL_TOKEN_LIFETIME,
                )
            },
        );

        // Then: nothing is routed, so gh runs on its own auth.
        assert_eq!(mint, Mint::Unrouted);
    }

    #[test]
    fn rest_paths_yield_their_owner_segment() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            owner_from_api_args(&args(&["api", "repos/acme/work/pulls"])),
            target("acme")
        );
        assert_eq!(
            owner_from_api_args(&args(&["api", "/orgs/acme/teams"])),
            target("acme")
        );
        assert_eq!(
            owner_from_api_args(&args(&["api", "users/someone"])),
            target("someone")
        );
        // Query strings on bare segments are stripped (shim line 99).
        assert_eq!(
            owner_from_api_args(&args(&["api", "orgs/acme?page=2"])),
            target("acme")
        );
        // Placeholders expand from the current repo: no owner signal (line 101).
        assert_eq!(
            owner_from_api_args(&args(&["api", "repos/{owner}/{repo}/pulls"])),
            None
        );
        // Flags are skipped while scanning for the path (line 92).
        assert_eq!(
            owner_from_api_args(&args(&["api", "-X", "POST", "repos/acme/work/issues"])),
            target("acme")
        );
        assert_eq!(owner_from_api_args(&args(&["api", "repos/"])), None);
        assert_eq!(owner_from_api_args(&args(&["api", "orgs/?page=2"])), None);
        assert_eq!(
            owner_from_api_args(&args(&["pr", "list", "repos/acme/work"])),
            None
        );
    }

    #[test]
    fn an_endpoint_owner_that_is_no_login_routes_nothing() {
        // Given: `gh api repos/a:b/x`. gh acts on owner `a:b`, while `a:b/gh-api`
        // reads as an scp-form spec for host `a`, which routed it to owner `b`.
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let call = args(&["api", "repos/a:b/x"]);
        let scratch = tempfile::tempdir().expect("scratch");

        // When: resolving its target with GH_REPO set, outside any checkout.
        let resolved = with_env(&[("GH_REPO", "acme/work")], || {
            resolve_target_url(&call, scratch.path())
        });

        // Then: the call is refused, and GH_REPO does not stand in for it.
        assert_eq!(owner_from_api_args(&call), Some(Named::Refused));
        assert_eq!(resolved, Ok(Some(Named::Refused)));
        // A login in the same place still routes.
        assert_eq!(
            owner_from_api_args(&args(&["api", "repos/a-b/x"])),
            target("a-b")
        );
    }

    /// The full URLs of GitHub's API hosts that `gh api` sends `GH_TOKEN` to,
    /// for `path`: REST and GraphQL on `api.`, release assets on `uploads.`,
    /// over https, in any case. Not with a trailing dot or a port on the
    /// host, which knives does not read as GitHub's API ([`api_path`]).
    fn api_urls(path: &str) -> Vec<String> {
        let host = DEFAULT_HOST;
        let upper = format!("API.{}", host.to_ascii_uppercase());
        vec![
            format!("https://api.{host}/{path}"),
            format!("https://uploads.{host}/{path}"),
            format!("HTTPS://{upper}/{path}"),
        ]
    }

    #[test]
    fn a_full_api_url_routes_by_the_owner_in_its_path() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        for path in [
            "repos/acme/work/pulls",
            "orgs/acme/teams",
            "users/acme",
            "repos/acme/work/releases/1/assets?name=notes.txt",
            "orgs/acme?page=2",
        ] {
            for url in api_urls(path) {
                // Given: `gh api <url>`, the endpoint gh sends as it is.
                // When: reading its owner, with and without flags before it.
                // Then: the owner is the one its path names, as for the path alone.
                assert_eq!(
                    owner_from_api_args(&args(&["api", &url])),
                    target("acme"),
                    "{url}"
                );
                assert_eq!(
                    owner_from_api_args(&args(&["api", "-X", "POST", &url])),
                    target("acme"),
                    "{url}"
                );
                assert_eq!(
                    owner_from_api_args(&args(&["api", "--", &url])),
                    target("acme"),
                    "{url}"
                );
            }
        }
        // An owner that is no login is refused there as in the path alone, and a
        // placeholder or ownerless path is no signal.
        for (path, expected) in [
            ("repos/a:b/x", Some(Named::Refused)),
            ("repos/{owner}/{repo}/pulls", None),
            ("user", None),
            ("rate_limit", None),
            ("", None),
        ] {
            assert_eq!(
                owner_from_api_args(&args(&["api", path])),
                expected,
                "{path}"
            );
            for url in api_urls(path) {
                assert_eq!(
                    owner_from_api_args(&args(&["api", &url])),
                    expected,
                    "{url}"
                );
            }
        }
        // GraphQL's owner comes from the query, whichever way the endpoint is given.
        let query = r#"query=query { repository(owner: "acme", name: "work") { id } }"#;
        for url in api_urls("graphql") {
            assert_eq!(
                owner_from_api_args(&args(&["api", &url, "-f", query])),
                target("acme"),
                "{url}"
            );
        }
    }

    #[test]
    fn a_full_url_of_another_host_names_no_owner() {
        // Given: full URLs whose path names owner acme, on a host that is not
        // GitHub's API host as written: plain http (knives refuses it before
        // routing), a port or trailing dots, the web host, lookalikes, a URL
        // with a user (gh sends the user's credentials instead), another
        // scheme, a malformed port, or no `//`.
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let host = DEFAULT_HOST;
        for url in [
            format!("http://api.{host}/repos/acme/work"),
            format!("HTTP://API.{}/repos/acme/work", host.to_ascii_uppercase()),
            format!("https://api.{host}../repos/acme/work"),
            format!("https://{host}/repos/acme/work"),
            format!("https://api.{host}.example/repos/acme/work"),
            format!("https://evil.example/api.{host}/repos/acme/work"),
            format!("https://api.{host}:x/repos/acme/work"),
            format!("https://api.{host}:443/repos/acme/work"),
            format!("https://api.{host}./repos/acme/work"),
            format!("https://uploads.{host}.:443/repos/acme/work"),
            format!("https://someone@api.{host}/repos/acme/work"),
            format!("https://api.{host}@evil.example/repos/acme/work"),
            format!("ftp://api.{host}/repos/acme/work"),
            "https://forge.example/api/v3/repos/acme/work".to_owned(),
            format!("https:/api.{host}/repos/acme/work"),
        ] {
            // When: reading the owner of `gh api <url>`.
            // Then: it names none.
            assert_eq!(owner_from_api_args(&args(&["api", &url])), None, "{url}");
        }
    }

    #[test]
    fn an_endpoint_owner_is_read_as_github_reads_the_path() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let host = DEFAULT_HOST;
        // Given: endpoints with a fragment (Go's client sends none), escapes
        // of unreserved characters (GitHub reads them as the characters),
        // other escapes, and gh's placeholders in the owner's place.
        for (endpoint, expected) in [
            (
                format!("https://api.{host}/users/acme#frag"),
                target("acme"),
            ),
            ("users/acme#frag".to_owned(), target("acme")),
            ("repos/%61cme/widgets".to_owned(), target("acme")),
            (
                format!("https://api.{host}/%72epos/acme/widgets"),
                target("acme"),
            ),
            ("repos/a%2Fb/widgets".to_owned(), Some(Named::Refused)),
            ("repos/{owner}/{repo}".to_owned(), None),
            ("repos/:owner/:repo".to_owned(), None),
            ("repos/{repo}/x".to_owned(), Some(Named::Refused)),
            ("repos/:repo/x".to_owned(), Some(Named::Refused)),
        ] {
            // When: reading the owner of `gh api <endpoint>`.
            // Then: it is the owner GitHub acts on, or none knives can know.
            assert_eq!(
                owner_from_api_args(&args(&["api", &endpoint])),
                expected,
                "{endpoint}"
            );
        }
        // A template's value is not the endpoint.
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "--template",
                "repos/decoy/x",
                "repos/acme/widgets"
            ])),
            target("acme")
        );
    }

    #[test]
    fn gh_finds_the_command_after_flags_as_cobra_does() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // Given: argument lists measured against gh 2.98's command finder.
        for (call, expected) in [
            (&["api", "user"][..], Some(0)),
            (&["--help=false", "api", "user"], Some(1)),
            (&["--help", "api", "user"], Some(1)),
            (&["--version", "api", "user"], Some(1)),
            (&["-X", "GET", "api", "user"], Some(2)),
            (&["-XGET", "api", "user"], Some(1)),
            (&["--method=GET", "api", "user"], Some(1)),
            (&["--method", "GET", "api", "user"], Some(2)),
            (&["-f", "a=1", "api", "user"], Some(2)),
            // `-h` takes the next word: the command is `user`.
            (&["-h", "api", "user"], Some(2)),
            (&["-i", "api", "user"], Some(2)),
            (&["", "api", "user"], Some(1)),
            // A flag that takes the last word, or `--`, leaves no command.
            (&["-X", "api"], None),
            (&["--", "api", "user"], None),
            (&["--version"], None),
            (&[], None),
        ] {
            // When/Then: the command's index is the one gh runs.
            assert_eq!(
                cobra_command_index(&args(call), ROOT_BOOLEANS),
                expected,
                "{call:?}"
            );
        }
        // Below the root, `--version` takes a value like any other flag.
        assert_eq!(
            cobra_command_index(&args(&["--version", "x", "status"]), &["help"]),
            Some(2)
        );
    }

    #[test]
    fn a_call_with_flags_before_api_search_or_co_reads_as_the_command_first() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // Given: calls whose flags come before the command gh runs.
        for (call, read) in [
            (
                &["--help=false", "api", "repos/octocat/x"][..],
                &["api", "--help=false", "repos/octocat/x"][..],
            ),
            (
                &["-X", "GET", "api", "repos/octocat/x"],
                &["api", "-X", "GET", "repos/octocat/x"],
            ),
            (
                &["--hostname", "acme.ghe.com", "api", "user"],
                &["api", "--hostname", "acme.ghe.com", "user"],
            ),
            (
                &["--help=false", "search", "issues", "--owner", "octocat"],
                &["search", "--help=false", "issues", "--owner", "octocat"],
            ),
            (
                &["--help=false", "co", "5"],
                &["pr", "checkout", "--help=false", "5"],
            ),
            // The command first, or another command, reads as it is.
            (&["co", "5"], &["pr", "checkout", "5"]),
            (&["api", "user"], &["api", "user"]),
            (&["-R", "o/r", "pr", "view"], &["-R", "o/r", "pr", "view"]),
            // `-h` takes the next word, so gh runs a command named `user`.
            (&["-h", "api", "user"], &["-h", "api", "user"]),
            (&["--", "api", "user"], &["--", "api", "user"]),
        ] {
            // When/Then: knives reads the words gh's command runs with.
            assert_eq!(as_gh_reads(&args(call)).as_ref(), args(read), "{call:?}");
        }
        // And: the owner is the one the command first names.
        for call in [
            &["--help=false", "api", "repos/octocat/x"][..],
            &["--limit", "5", "search", "issues", "--owner", "octocat"],
        ] {
            assert_eq!(
                owner_from_api_args(&as_gh_reads(&args(call))),
                target("octocat"),
                "{call:?}"
            );
        }
    }

    #[test]
    fn response_capture_keeps_the_original_leading_api_flags() {
        let words = ["-X", "GET", "api", "repos/octocat/x"].map(str::to_owned);
        let mut child = Command::new("gh");
        set_child_args(&mut child, &words, Some(ApiCapture::AddInclude));
        assert_eq!(
            child.get_args().collect::<Vec<_>>(),
            ["-X", "GET", "api", "--include", "repos/octocat/x"]
        );
    }

    #[test]
    fn api_help_after_a_leading_flag_value_needs_no_token() {
        for (args, local) in [
            (&["--template", "--", "api", "--help", "user"][..], true),
            (&["--template", "--help", "api", "user"], false),
            (&["--help=false", "api", "--", "--help"], false),
            (&["--help=true", "api", "user", "--help=false"], false),
            // gh 2.106.1 shows help for any -h, whatever follows it; a later
            // --help=false clears an earlier --help.
            (&["--help=false", "api", "user", "-h", "--help=false"], true),
            (
                &["--help=false", "api", "user", "--help", "--help=false"],
                false,
            ),
            (&["-h=false", "api", "repos/octocat/x"], true),
            (&["--help=false", "api", "-ih", "user"], true),
            (&["--help=false", "api", "-Xh", "user"], false),
            (&["--template", "--", "search", "issues", "--help"], true),
            (&["--worktree", "--", "co", "5", "--help"], true),
            (&["-fR", "--help", "co", "5"], false),
        ] {
            let words: Vec<_> = args.iter().map(|word| (*word).to_owned()).collect();
            assert_eq!(
                no_target_remedy(&as_gh_reads(&words)).is_none(),
                local,
                "{args:?}"
            );
        }
    }

    #[test]
    fn a_search_target_can_follow_a_leading_template_whose_value_is_double_dash() {
        for (flag, value, owner, repo) in [
            ("--owner", "octocat", target("octocat"), None),
            ("-R", "octocat/x", None, target("octocat/x")),
            ("--repo", "octocat/x", None, target("octocat/x")),
        ] {
            let words = ["--template", "--", "search", "issues", flag, value].map(str::to_owned);
            let read = as_gh_reads(&words);
            assert_eq!(
                (owner_from_api_args(&read), repo_flag(&read)),
                (owner, repo),
                "{words:?}"
            );
        }
        let words =
            ["--help=false", "search", "issues", "--", "--owner", "decoy"].map(str::to_owned);
        assert_eq!(owner_from_api_args(&as_gh_reads(&words)), None);
    }

    #[test]
    fn a_leading_worktree_path_does_not_hide_the_checkout_alias_selector() {
        for path in ["other-worktree", "", "--"] {
            let words = [
                "--worktree",
                path,
                "co",
                "https://github.com/octocat/x/pull/5",
            ]
            .map(str::to_owned);
            assert_eq!(
                selector_url_target(&as_gh_reads(&words)),
                target("octocat/x"),
                "{words:?}"
            );
        }
    }

    #[test]
    fn a_checkout_alias_with_a_leading_worktree_flag_refuses_a_plain_http_host() {
        let words = [
            "--worktree",
            "other-worktree",
            "co",
            "https://github.localhost/octocat/x/pull/5",
        ]
        .map(str::to_owned);
        let refusal = argument_refusal(&as_gh_reads(&words));
        assert!(refusal.is_some_and(|reason| reason.contains("gh would send this call")));
    }

    #[test]
    fn pr_words_in_flag_values_do_not_trigger_bookmark_compensation() {
        for args in [
            &["-H", "pr", "--hostname", "view"][..],
            &["--help=false", "api", "pr", "--template", "view"],
        ] {
            let words: Vec<_> = args.iter().map(|word| (*word).to_owned()).collect();
            assert_eq!(pr_for_bookmark_compensation(&words, None), None, "{args:?}");
        }
        let words = ["-R", "octocat/x", "pr", "view"].map(str::to_owned);
        assert_eq!(
            pr_for_bookmark_compensation(&words, None),
            Some(("view".to_owned(), 3))
        );
    }

    #[test]
    fn only_a_help_flag_gh_reads_as_help_makes_a_call_local() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        for (call, local) in [
            (&["pr", "list", "--help"][..], true),
            (&["pr", "list", "-h"], true),
            (&["pr", "list", "-L", "5", "--help"], true),
            (&["pr", "list", "--help=true"], true),
            (&["help", "pr"], true),
            (&["--version"], true),
            (&["version"], true),
            (&["alias", "list"], true),
            (&["repo", "view", "-h"], true),
            (&["auth", "token"], true),
            (&["auth", "-h", "status", "token"], true),
            (&["auth", "git-credential", "get"], true),
            (&["auth"], true),
            // A command group alone prints its help and sends nothing.
            (&["pr"], true),
            (&["issue"], true),
            (&["repo"], true),
            (&["search"], true),
            (&["agent-task"], true),
            // A leaf command alone runs.
            (&["status"], false),
            (&["browse"], false),
            // gh's group aliases and nested groups print their help too.
            (&["cs"], true),
            (&["ext"], true),
            (&["rs"], true),
            (&["at"], true),
            (&["repo", "autolink"], true),
            (&["repo", "deploy-key"], true),
            (&["repo", "gitignore"], true),
            (&["repo", "license"], true),
            (&["repo", "autolink", "list"], false),
            (&["cs", "list"], false),
            // A flag word before it may take `--help` as its value.
            (&["issue", "list", "-a", "--help"], false),
            (&["pr", "list", "--draft", "--help"], false),
            // The last help flag decides, and a clearing one always counts.
            (&["pr", "list", "--help", "--help=false"], false),
            (&["pr", "list", "--help", "--draft", "--help=false"], false),
            (&["pr", "list", "--help=garbage"], false),
            // A clearing one counts anywhere, after any `--`: a `--` may be
            // a flag's value any number of times.
            (
                &[
                    "api",
                    "user",
                    "--help",
                    "-p",
                    "--",
                    "-p",
                    "--",
                    "--help=false",
                ],
                false,
            ),
            (&["pr", "list", "--help", "--", "--help=0"], false),
            // After `--` it is a positional.
            (&["pr", "list", "--", "--help"], false),
            // `-h` takes a value here, unless it is the last word.
            (
                &["repo", "create", "x", "-h", "https://example.invalid"],
                false,
            ),
            (
                &["repo", "-h", "https://example.invalid", "create", "x"],
                false,
            ),
            (&["auth", "status", "-h", "example.invalid"], false),
            // The subcommand is the word gh's command finder takes.
            (&["auth", "-h", "token", "status"], false),
            (&["auth", "status"], false),
            (&["attestation", "-X", "trusted-root", "verify"], false),
            // A flag before the command: gh may run another command.
            (&["-X", "alias", "pr", "list"], false),
            (&["--help", "pr"], false),
            (&["api", "user"], false),
        ] {
            // When/Then: no remedy means the call reaches no API.
            assert_eq!(no_target_remedy(&args(call)).is_none(), local, "{call:?}");
        }
    }

    #[test]
    fn a_plain_http_url_is_found_in_any_endpoint_word() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let host = DEFAULT_HOST;
        let api = format!("http://api.{host}/user");
        let fragment = format!("http://api.{host}#@forge.example/user");
        for (call, refused) in [
            (vec!["api", api.as_str()], true),
            (vec!["api", "-X", "GET", &api], true),
            (vec!["--template", "--", "api", "--", &api], true),
            (vec!["--template", &api, "api", "user"], false),
            (vec!["", "--", "api", &api], false),
            (vec!["api", "--", &api], true),
            // An unknown flag's value may be what gh reads as the endpoint.
            (vec!["api", "--new-flag", "user", &api], true),
            (vec!["api", &fragment], true),
            (vec!["api", "http://[::1]:80/user"], true),
            (vec!["api", "HTTP://forge.example/user"], true),
            (vec!["api", &format!("https://api.{host}/user")], false),
            (vec!["api", "-H", &format!("X-Url: {api}"), "user"], false),
            (vec!["api", "-f", &format!("url={api}"), "user"], false),
            (vec!["pr", "view", &api], false),
        ] {
            assert_eq!(
                names_plain_http_url(&as_gh_reads(&args(&call))),
                refused,
                "{call:?}"
            );
        }
    }

    #[test]
    fn the_profile_is_the_helper_git_runs_after_the_last_reset() {
        let exact = format!("credential.https://{DEFAULT_HOST}/.helper");
        let other = format!("credential.https://{DEFAULT_HOST}.helper");
        let entry = |key: &str, value: &str| format!("{key}\n{value}\0");
        for (entries, expected) in [
            (
                [
                    entry(&exact, "!gh-app-token old"),
                    entry(&exact, ""),
                    entry(&exact, "!gh-app-token agent"),
                ]
                .concat(),
                Some("agent"),
            ),
            // Other keys before the exact key's last reset are cleared.
            (
                [
                    entry(&other, ""),
                    entry(&other, "!gh auth git-credential"),
                    entry("credential.helper", "!gh-app-token human"),
                    entry("credential.helper", "store"),
                    entry(&exact, ""),
                    entry(&exact, "!gh-app-token agent"),
                ]
                .concat(),
                Some("agent"),
            ),
            // A helper between the reset and ours runs first, and git takes
            // its answer.
            (
                [
                    entry(&exact, ""),
                    entry("credential.helper", "store"),
                    entry(&exact, "!gh-app-token agent"),
                ]
                .concat(),
                None,
            ),
            (
                [
                    entry(&exact, "!early"),
                    entry(&exact, "!gh-app-token agent"),
                ]
                .concat(),
                None,
            ),
            // After it, another key may reset or name gh-app-token.
            (
                [entry(&exact, "!gh-app-token agent"), entry(&other, "")].concat(),
                None,
            ),
            (
                [
                    entry(&exact, ""),
                    entry(&exact, "!gh-app-token agent"),
                    entry("credential.helper", "!gh-app-token human"),
                ]
                .concat(),
                None,
            ),
            // A profile git's shell may read as another word.
            (entry(&exact, "!gh-app-token 'agent'"), None),
            (entry(&exact, "!gh-app-token $PROFILE"), None),
            (entry(&exact, "!gh-app-token agent extra"), None),
            (entry(&exact, "!gh-app-token  agent"), None),
            // An entry with no value, a reset alone, or a gh-app-token helper
            // whose profile knives cannot read.
            (
                format!(
                    "credential.helper\0{}",
                    entry(&exact, "!gh-app-token agent")
                ),
                None,
            ),
            (entry(&exact, ""), None),
            (entry(&exact, "!/usr/local/bin/gh-app-token agent"), None),
            (entry(&exact, "!gh-app-token "), None),
            (String::new(), None),
        ] {
            assert_eq!(gh_app_token_profile(&entries), expected, "{entries:?}");
        }
    }

    #[test]
    fn a_full_api_url_routes_before_gh_repo_outside_a_checkout() {
        // Given: `gh api` with the full URL of acme's repository, and GH_REPO
        // naming another, outside any checkout.
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let scratch = tempfile::tempdir().expect("scratch");
        let host = DEFAULT_HOST;
        let full = args(&["api", &format!("https://api.{host}/repos/acme/work")]);
        let relative = args(&["api", "repos/acme/work"]);

        // When: resolving the target of each.
        let (resolved, expected) = with_env(&[("GH_REPO", "elsewhere/thing")], || {
            (
                resolve_target_url(&full, scratch.path()),
                resolve_target_url(&relative, scratch.path()),
            )
        });

        // Then: the full URL routes to acme, as the path alone does.
        let Ok(Some(Named::Target(url))) = &resolved else {
            panic!("no target: {resolved:?}");
        };
        assert_eq!(
            credential_path(url).and_then(|path| path.split('/').next()),
            Some("acme")
        );
        assert_eq!(resolved, expected);
    }

    #[test]
    fn a_repository_flag_or_selector_naming_no_login_routes_nothing() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let host = concat!("github", ".com");
        // gh reads `-R a:b/x` and `-R <host>:acme/work` as OWNER `a:b` and
        // `<host>:acme`, while url_from_spec reads them as scp form; gh refuses
        // a URL with no host (`ssh:acme/work`, `https:///acme/work`,
        // `ssh://git@/acme/work`: "no hostname detected"), which url_from_spec
        // reads with an empty host or as scp form for host `ssh` (the
        // gh_routing fuzz target found the scp case).
        for spec in [
            "a:b/x".to_owned(),
            format!("{host}:acme/work"),
            "ssh:acme/work".to_owned(),
            "https:acme/work".to_owned(),
            "https:///acme/work".to_owned(),
            "ssh://git@/acme/work".to_owned(),
            "git@:acme/work".to_owned(),
            "https://bot@:443/acme/work".to_owned(),
            "a b/x".to_owned(),
            "acme//".to_owned(),
            String::new(),
        ] {
            assert_eq!(
                repo_flag(&args(&["pr", "list", "-R", &spec])),
                Some(Named::Refused),
                "{spec}"
            );
        }
        for spec in [
            "acme/work".to_owned(),
            format!("{host}/acme/work"),
            format!("https://{host}/acme/work"),
            format!("https://bot@{host}:443/acme/work"),
            format!("git@{host}:acme/work"),
        ] {
            assert_eq!(
                repo_flag(&args(&["pr", "list", "-R", &spec])),
                target(&spec),
                "{spec}"
            );
        }
        assert_eq!(
            selector_url_target(&args(&[
                "pr",
                "view",
                &format!("https://{host}/a:b/x/pull/1")
            ])),
            Some(Named::Refused)
        );
        assert_eq!(
            selector_url_target(&args(&[
                "pr",
                "view",
                &format!("https://{host}/acme/x/pull/1")
            ])),
            target("acme/x")
        );
    }

    #[test]
    fn a_search_owner_flag_that_is_another_flags_value_routes_nothing() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // gh 2.98: `gh search issues --label --owner acme --web` opens
        // `q=acme+label:--owner`: `--owner` is the label, and no owner filters.
        assert_eq!(
            owner_from_api_args(&args(&["search", "issues", "--label", "--owner", "acme"])),
            None
        );
        assert_eq!(
            owner_from_api_args(&args(&[
                "search",
                "prs",
                "--review-requested",
                "--owner=rival",
                "--owner",
                "acme"
            ])),
            target("acme")
        );
        // gh 2.98: `gh search issues -L 5 --owner acme --web` filters `user:acme`.
        for flags in [
            &["-L", "5"][..],
            &["-wL", "5"],
            &["--web"],
            &["--sort=created"],
        ] {
            let mut words = vec!["search", "issues"];
            words.extend(flags);
            words.extend(["--owner", "acme"]);
            assert_eq!(
                owner_from_api_args(&args(&words)),
                target("acme"),
                "{words:?}"
            );
        }
    }

    #[test]
    fn the_first_path_shaped_argument_ends_the_rest_scan() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "repos/{owner}/{repo}",
                "-f",
                r#"query=query { repository(owner: "acme") { id } }"#,
            ])),
            None
        );
    }

    #[test]
    fn graphql_bodies_yield_their_first_owner() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "-f",
                r#"query=query { repository(owner: "acme", name: "work") { id } }"#,
            ])),
            target("acme")
        );
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "-f",
                "query=query { organization(login: 'acme') { id } }",
            ])),
            target("acme")
        );
        // Pure node-id mutations carry no owner signal (line 84).
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "-f",
                "query=mutation { addProjectV2ItemById(input: {}) { item { id } } }",
            ])),
            None
        );
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "-f",
                r#"query=query { repository (owner: "x") { id } }"#,
            ])),
            target("x")
        );
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "-f",
                r#"query=query { repository(owner: "ac me") { id } }"#,
            ])),
            None
        );
    }

    #[test]
    fn the_leftmost_graphql_owner_wins_across_both_patterns() {
        // Shim parity: its single alternation regex takes the FIRST match in
        // the text, whichever pattern it is.
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "-f",
                r#"query=query { organization(login: "first") { id } repository(owner: "second", name: "x") { id } }"#,
            ])),
            target("first")
        );
    }

    #[test]
    fn the_owner_is_read_in_any_place_of_its_argument_list() {
        // GraphQL arguments have no order: `repository(name:.., owner:..)`
        // acts on owner `a`, which comes before organization(login:) in the
        // text. An `owner` that is no argument name of the list (inside a
        // string value, or part of a longer name) is not read.
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        for (query, expected) in [
            (
                r#"query=query { repository(name: "x", owner: "a") { id } organization(login: "b") { id } }"#,
                target("a"),
            ),
            (
                r#"query=query { repository(followRenames: true name: "x" owner: $o) { id } }"#,
                None,
            ),
            (
                r#"query=query { repository(name: "x,owner:\"c\"", repoowner: "d") { id } }"#,
                None,
            ),
            // A comment hides what follows it on its line.
            (
                "query={repository(name:\"widgets\" # owner:\"oldorg\"\n owner:\"acme\"){id}}",
                target("acme"),
            ),
            (
                "query={repository(name:\"widgets\"\n# repository(owner:\"oldorg\")\nowner:\"acme\"){id}}",
                target("acme"),
            ),
            (
                "query=# repository(owner:\"oldorg\")\n{organization(login:\"acme\"){id}}",
                target("acme"),
            ),
            // A name may follow a string with no space between them.
            (
                r#"query={repository(name:"widgets"owner:"acme"){id}}"#,
                target("acme"),
            ),
            // A keyword inside a string is no field.
            (
                r#"query={search(query:"repository(owner:\"oldorg\")"){x} repository(owner:"acme"){id}}"#,
                target("acme"),
            ),
        ] {
            assert_eq!(
                owner_from_api_args(&args(&["api", "graphql", "-f", query])),
                expected,
                "{query}"
            );
        }
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "-f",
                r#"query=query($o: String!) { repository(name: "x", owner: $o) { id } }"#,
                "-f",
                "o=acme",
            ])),
            target("acme")
        );
    }

    #[test]
    fn no_option_value_but_a_query_field_names_a_graphql_owner() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let decoy = r#"repository(owner:"decoy")"#;
        let query = r#"query={repository(owner:"acme",name:"w"){id}}"#;
        for flag in ["--template", "-t", "--jq", "-q", "-H", "--header", "-p"] {
            assert_eq!(
                owner_from_api_args(&args(&["api", "graphql", flag, decoy, "-f", query])),
                target("acme"),
                "{flag}"
            );
        }
        // A field that binds no query variable is no signal, and `query`
        // names an owner only as a field's key.
        assert_eq!(
            owner_from_api_args(&args(&["api", "graphql", "-f", &format!("q={decoy}")])),
            None
        );
    }

    #[test]
    fn api_owner_scans_stop_at_the_terminator_but_the_endpoint_does_not() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let query = "query=query($owner:String!){repository(owner:$owner,name:\"x\"){id}}";
        assert_eq!(
            owner_from_api_args(&args(&["api", "graphql", "-f", query, "-f", "owner=acme"])),
            target("acme")
        );
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "-f",
                query,
                "--",
                "-f",
                "owner=acme"
            ])),
            None
        );
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "--",
                "repository(owner:\"acme\")"
            ])),
            None
        );
        assert_eq!(
            owner_from_api_args(&args(&["api", "--", "repos/acme/x"])),
            target("acme")
        );
    }

    #[test]
    fn a_variable_bound_graphql_owner_resolves_through_its_field_argument() {
        // knives' own forge queries bind the target as `-f owner=… -f name=…`
        // and reference `$owner` in the query, so the query text alone names no
        // owner. A run from a fork checkout asking about a *different* repo
        // (the consumer-head query) then routed by cwd to the fork's owner and
        // answered "Could not resolve to a Repository" for the private consumer.
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let query = "query=query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) { id } }";
        for argv in [
            vec![
                "api",
                "graphql",
                "-f",
                "owner=acme",
                "-f",
                "name=work",
                "-f",
                query,
            ],
            vec!["api", "graphql", "-F", "owner=acme", "-f", query],
            vec!["api", "graphql", "--raw-field", "owner=acme", "-f", query],
            vec!["api", "graphql", "--raw-field=owner=acme", "-f", query],
            vec!["api", "graphql", "--field", "owner=acme", "-f", query],
            vec!["api", "graphql", "--field=owner=acme", "-f", query],
            // pflag's attached short spellings.
            vec!["api", "graphql", "-fowner=acme", "-f", query],
            vec!["api", "graphql", "-f=owner=acme", "-f", query],
            vec!["api", "graphql", "-Fowner=acme", "-f", query],
            // The query may precede its bindings.
            vec!["api", "graphql", "-f", query, "-f", "owner=acme"],
        ] {
            assert_eq!(
                owner_from_api_args(&args(&argv)),
                target("acme"),
                "argv {argv:?}"
            );
        }
        // Variable names are matched whole: `$owner` is not bound by `owner_id=`.
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "-f",
                "owner_id=acme",
                "-f",
                query
            ])),
            None
        );
        // An unbound variable is no signal; gh would reject the query anyway.
        assert_eq!(
            owner_from_api_args(&args(&["api", "graphql", "-f", query])),
            None
        );
        // A binding gh reads from a file or that is not an owner-shaped value is no signal.
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "-F",
                "owner=@owner.txt",
                "-f",
                query
            ])),
            None
        );
        // Leftmost still wins when the earlier field is variable-bound.
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "-f",
                "org=first",
                "-f",
                r#"query=query($org: String!) { organization(login: $org) { id } repository(owner: "second", name: "x") { id } }"#,
            ])),
            target("first")
        );
    }

    #[test]
    fn gh_repo_in_the_environment_targets_like_the_repo_flag() {
        // gh's own `GH_REPO` override selects the repository when the command is
        // not run inside its checkout; -R beats it, as in gh.
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let host = DEFAULT_HOST;
        let scratch = tempfile::tempdir().expect("tempdir");
        with_env(&[("GH_REPO", "acme/work")], || {
            assert_eq!(
                resolve_target_url(&args(&["pr", "list"]), scratch.path()),
                Ok(target(&format!("https://{host}/acme/work.git")))
            );
            assert_eq!(
                resolve_target_url(
                    &args(&["api", "repos/{owner}/{repo}/pulls"]),
                    scratch.path()
                ),
                Ok(target(&format!("https://{host}/acme/work.git")))
            );
            assert_eq!(
                resolve_target_url(&args(&["pr", "list", "-R", "other/repo"]), scratch.path()),
                Ok(target(&format!("https://{host}/other/repo.git")))
            );
            // A path literal is the request's real target and still wins.
            assert_eq!(
                resolve_target_url(&args(&["api", "repos/literal/repo/pulls"]), scratch.path()),
                Ok(target(&format!("https://{host}/literal/gh-api.git")))
            );
        });
        with_env(&[("GH_REPO", "")], || {
            assert_eq!(
                resolve_target_url(&args(&["pr", "list"]), scratch.path()),
                Ok(None)
            );
        });
    }

    #[test]
    fn only_a_graphql_call_naming_no_owner_or_repository_is_a_checkout_guess() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let node = r#"query=query{node(id:"PR_x"){id}}"#;
        let enqueue =
            r#"query=mutation{enqueuePullRequest(input:{pullRequestId:"PR_x"}){clientMutationId}}"#;
        let owner = r#"query=query{repository(owner:"acme",name:"work"){id}}"#;
        let variable = r#"query=query($o:String!){repository(owner:$o,name:"work"){id}}"#;
        with_env(&[("GH_REPO", "")], || {
            assert!(is_ownerless_graphql(&args(&["api", "graphql", "-f", node])));
            assert!(is_ownerless_graphql(&args(&[
                "api", "graphql", "-f", enqueue
            ])));
            // The endpoint is the one positional, past flag values and `--`.
            assert!(is_ownerless_graphql(&args(&["api", "-f", node, "graphql"])));
            assert!(is_ownerless_graphql(&args(&[
                "api", "-f", node, "--", "graphql"
            ])));
            // `-if` is `-i -f`: its value is the next word.
            assert!(is_ownerless_graphql(&args(&[
                "api", "-if", node, "graphql"
            ])));
            // The query or a field names the owner.
            assert!(!is_ownerless_graphql(&args(&[
                "api", "graphql", "-f", owner
            ])));
            assert!(!is_ownerless_graphql(&args(&[
                "api", "graphql", "-f", variable, "-f", "o=acme"
            ])));
            // Not GraphQL: a REST path, `graphql` as a flag's value, or another
            // command.
            assert!(!is_ownerless_graphql(&args(&["api", "rate_limit"])));
            assert!(!is_ownerless_graphql(&args(&[
                "api",
                "rate_limit",
                "--template",
                "graphql"
            ])));
            assert!(!is_ownerless_graphql(&args(&["pr", "list"])));
        });
        // GH_REPO names the repository.
        with_env(&[("GH_REPO", "acme/work")], || {
            assert!(!is_ownerless_graphql(&args(&[
                "api", "graphql", "-f", node
            ])));
        });
    }

    #[test]
    fn an_unresolved_node_is_read_from_ghs_own_line() {
        assert!(is_unresolved_node(
            b"gh: Could not resolve to a node with the global id of 'PR_x'.\n"
        ));
        assert!(is_unresolved_node(
            b"gh: Could not resolve to a PullRequest with the global id of 'PR_x'.\n"
        ));
        assert!(!is_unresolved_node(
            b"gh: Could not resolve to a Repository with the name 'acme/work'.\n"
        ));
        assert!(!is_unresolved_node(b"gh: Bad credentials (HTTP 401)\n"));
    }

    #[test]
    fn the_repo_flag_is_found_in_all_five_spellings() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        for argv in [
            vec!["pr", "list", "-R", "acme/work"],
            vec!["pr", "list", "--repo", "acme/work"],
            vec!["pr", "list", "--repo=acme/work"],
            vec!["pr", "list", "-R=acme/work"],
            vec!["pr", "list", "-Racme/work"],
        ] {
            assert_eq!(
                repo_flag(&args(&argv)),
                target("acme/work"),
                "spelling {argv:?}"
            );
        }
        assert_eq!(repo_flag(&args(&["pr", "list"])), None);
        // A dangling -R with no value is not a target.
        assert_eq!(repo_flag(&args(&["pr", "list", "-R"])), None);
        assert_eq!(
            repo_flag(&args(&["pr", "comment", "1", "--body", "-Racme/work"])),
            None
        );
        assert_eq!(
            repo_flag(&args(&[
                "pr",
                "view",
                "7",
                "--template",
                "-Rliteral/text",
                "-Racme/work"
            ])),
            target("acme/work")
        );
        assert_eq!(
            repo_flag(&args(&["pr", "view", "7", "-wt", "-Rliteral/text"])),
            None
        );
    }

    #[test]
    fn registry_roles_beat_literal_remote_names_during_target_resolution() {
        let host = DEFAULT_HOST;
        let entry = crate::config::RepoEntry::new(
            format!("git@{host}:registered/upstream"),
            format!("git@{host}:registered/origin"),
        );
        let remotes = BTreeMap::from([
            (
                "upstream".to_owned(),
                format!("https://{host}/wrong/remote"),
            ),
            (
                "legacy-primary".to_owned(),
                format!("https://{host}/also/wrong"),
            ),
        ]);

        assert_eq!(
            resolve_from_inputs(TargetInputs {
                api_owner: None,
                repo_spec: None,
                resolved_remote: None,
                registered_entry: Some(&entry),
                remotes: &remotes,
            }),
            Some(format!("https://{host}/registered/upstream.git"))
        );
    }

    #[test]
    fn a_dangling_base_marker_does_not_fall_through_to_other_targets() {
        // Shim lines 151-164: a gh-resolved marker ends resolution even if its
        // named base remote can no longer produce a URL.
        let host = DEFAULT_HOST;
        let entry = crate::config::RepoEntry::new(
            format!("git@{host}:registered/upstream"),
            format!("git@{host}:registered/origin"),
        );
        let remotes = BTreeMap::from([(
            "origin".to_owned(),
            format!("https://{host}/fallback/repository"),
        )]);

        assert_eq!(
            resolve_from_inputs(TargetInputs {
                api_owner: None,
                repo_spec: None,
                resolved_remote: Some(ResolvedRemote {
                    name: "missing",
                    value: "base",
                }),
                registered_entry: Some(&entry),
                remotes: &remotes,
            }),
            None
        );
    }

    #[test]
    fn an_empty_explicit_repo_spec_does_not_fall_through_to_remotes() {
        // Shim lines 137-150: --repo= invokes the URL conversion and returns,
        // even when its value is empty.
        let host = DEFAULT_HOST;
        let remotes = BTreeMap::from([(
            "origin".to_owned(),
            format!("https://{host}/fallback/repository"),
        )]);

        assert_eq!(
            resolve_from_inputs(TargetInputs {
                api_owner: None,
                repo_spec: Some(""),
                resolved_remote: None,
                registered_entry: None,
                remotes: &remotes,
            }),
            None
        );
    }

    #[test]
    fn higher_priority_target_inputs_win_before_registry_and_remotes() {
        let host = DEFAULT_HOST;
        let remotes = BTreeMap::from([(
            "origin".to_owned(),
            format!("https://{host}/fallback/repository"),
        )]);

        assert_eq!(
            resolve_from_inputs(TargetInputs {
                api_owner: Some("api-owner"),
                repo_spec: Some("explicit/repository"),
                resolved_remote: Some(ResolvedRemote {
                    name: "origin",
                    value: "configured/repository",
                }),
                registered_entry: None,
                remotes: &remotes,
            }),
            Some(format!("https://{host}/api-owner/gh-api.git"))
        );
    }

    #[test]
    fn configured_and_fallback_remotes_follow_the_shim_preference_order() {
        let host = DEFAULT_HOST;
        let remotes = BTreeMap::from([
            (
                "zebra".to_owned(),
                format!("https://{host}/zebra/repository"),
            ),
            (
                "github".to_owned(),
                format!("https://{host}/github/repository"),
            ),
            (
                "alpha".to_owned(),
                format!("https://{host}/alpha/repository"),
            ),
        ]);

        assert_eq!(
            resolve_from_inputs(TargetInputs {
                api_owner: None,
                repo_spec: None,
                resolved_remote: Some(ResolvedRemote {
                    name: "zebra",
                    value: "base",
                }),
                registered_entry: None,
                remotes: &remotes,
            }),
            Some(format!("https://{host}/zebra/repository.git"))
        );
        assert_eq!(
            resolve_from_inputs(TargetInputs {
                api_owner: None,
                repo_spec: None,
                resolved_remote: None,
                registered_entry: None,
                remotes: &remotes,
            }),
            Some(format!("https://{host}/github/repository.git"))
        );

        let remotes = BTreeMap::from([
            (
                "zebra".to_owned(),
                format!("https://{host}/zebra/repository"),
            ),
            (
                "alpha".to_owned(),
                format!("https://{host}/alpha/repository"),
            ),
        ]);
        assert_eq!(
            resolve_from_inputs(TargetInputs {
                api_owner: None,
                repo_spec: None,
                resolved_remote: None,
                registered_entry: None,
                remotes: &remotes,
            }),
            Some(format!("https://{host}/alpha/repository.git"))
        );
    }

    #[test]
    fn a_double_dash_that_is_a_flag_value_does_not_terminate_the_scans() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // gh reads `--` after a value flag written without `=` as its value.
        assert_eq!(
            repo_flag(&args(&[
                "pr", "comment", "5", "--body", "--", "-R", "acme/w"
            ])),
            target("acme/w")
        );
        assert_eq!(
            owner_from_api_args(&args(&[
                "search", "issues", "--title", "--", "--owner", "acme"
            ])),
            target("acme")
        );
        assert!(has_head_flag(&args(&[
            "pr", "create", "--title", "--", "--head", "x"
        ])));
        // `--body=--` is one argument; the bare `--` after it still terminates.
        assert_eq!(
            repo_flag(&args(&["pr", "comment", "--body=--", "--", "-R", "acme/w"])),
            None
        );
        // A boolean flag does not take `--` as a value.
        assert_eq!(
            repo_flag(&args(&["pr", "comment", "--web", "--", "-R", "acme/w"])),
            None
        );
        // Short flags that are boolean in some commands never swallow the next word.
        for (subcommand, flag) in [("merge", "-r"), ("merge", "-m"), ("view", "-c")] {
            assert!(
                has_positional_target(subcommand, &args(&["pr", subcommand, flag, "123"])),
                "{subcommand} {flag}"
            );
            assert_eq!(
                repo_flag(&args(&["pr", subcommand, flag, "--", "-R", "acme/w"])),
                None,
                "{subcommand} {flag}"
            );
        }
        // Where they do take a value, the value is not the target.
        assert!(!has_positional_target(
            "edit",
            &args(&["pr", "edit", "-m", "v1"])
        ));
        assert!(!has_positional_target(
            "checks",
            &args(&["pr", "checks", "-i", "5"])
        ));
        // Flags boolean in some other command (`issue develop -l`, `workflow run
        // --json`, `secret set --user`, `auth status -t`, `repo edit --template`,
        // `codespace create --status`) never swallow a real terminator.
        for (command, flag) in [
            (["issue", "develop"], "-l"),
            (["workflow", "run"], "--json"),
            (["secret", "set"], "--user"),
            (["auth", "status"], "-t"),
            (["repo", "edit"], "--template"),
            (["codespace", "create"], "--status"),
        ] {
            let mut words = command.to_vec();
            words.extend([flag, "--", "-R", "acme/w"]);
            assert_eq!(repo_flag(&args(&words)), None, "{command:?} {flag}");
        }
        // `pr view` still reads its own value flags.
        assert!(!has_positional_target(
            "view",
            &args(&["pr", "view", "--json", "x"])
        ));
        assert!(!has_positional_target(
            "view",
            &args(&["pr", "view", "-t", "tpl"])
        ));
    }

    #[test]
    fn the_pr_scans_stop_at_the_terminator() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            pr_subcommand(&args(&["search", "issues", "--", "pr", "view"])),
            None
        );
        assert_eq!(
            pr_subcommand(&args(&["pr", "--", "view"])),
            None,
            "words after `--` are never the subcommand"
        );
        assert!(!has_head_flag(&args(&[
            "pr", "create", "--", "--head", "x"
        ])));
        assert!(has_head_flag(&args(&["pr", "create", "--head", "x", "--"])));
        assert!(has_positional_target(
            "view",
            &args(&["pr", "view", "--", "123"])
        ));
        assert!(!has_positional_target("view", &args(&["pr", "view", "--"])));
        assert!(!has_positional_target(
            "view",
            &args(&["pr", "view", "--json", "x", "--"])
        ));
        // The subcommand only after `--` is not the subcommand; a value flag
        // right before `--` takes `--` as its value, so the next word is positional.
        assert!(!has_positional_target("view", &args(&["pr", "--", "view"])));
        assert!(has_positional_target(
            "view",
            &args(&["pr", "view", "--json", "--", "123"])
        ));
    }

    #[test]
    fn the_pr_subcommand_is_found_past_intervening_flags() {
        // Given: gh arguments with and without a pull-request command.
        let args = |arguments: &[&str]| {
            arguments
                .iter()
                .map(|argument| (*argument).to_owned())
                .collect::<Vec<_>>()
        };

        // When: locating the pull-request subcommand.
        let direct = pr_subcommand(&args(&["pr", "view", "123"]));
        let after_flag = pr_subcommand(&args(&["pr", "-R", "create"]));

        // Then: flags between `pr` and the subcommand are skipped (shim line 317).
        assert_eq!(
            direct.map(|(subcommand, _)| subcommand),
            Some("view".to_owned())
        );
        assert_eq!(
            after_flag.map(|(subcommand, _)| subcommand),
            Some("create".to_owned())
        );
        assert_eq!(pr_subcommand(&args(&["issue", "list"])), None);
        assert_eq!(pr_subcommand(&args(&["api", "repos/a/b"])), None);
    }

    #[test]
    fn positional_targets_are_detected_through_value_taking_flags() {
        // Given: pull-request view invocations with flags, values, and targets.
        let args = |arguments: &[&str]| {
            arguments
                .iter()
                .map(|argument| (*argument).to_owned())
                .collect::<Vec<_>>()
        };

        // When: checking for a positional target after the subcommand.
        let only_repo_value =
            has_positional_target("view", &args(&["pr", "view", "--repo", "acme/work"]));
        let direct_target = has_positional_target("view", &args(&["pr", "view", "123"]));
        let target_after_repo =
            has_positional_target("view", &args(&["pr", "view", "--repo", "acme/work", "123"]));
        let inline_json = has_positional_target("view", &args(&["pr", "view", "--json=title"]));

        // Then: flag values do not become targets, including `--flag=value` forms.
        assert!(!only_repo_value);
        assert!(direct_target);
        assert!(target_after_repo);
        assert!(!inline_json);
    }

    #[test]
    fn head_flags_include_the_inline_value_form() {
        // Given: commands without a head, with a separate head, and with an inline head.
        let args = |arguments: &[&str]| {
            arguments
                .iter()
                .map(|argument| (*argument).to_owned())
                .collect::<Vec<_>>()
        };

        // When: looking for the `--head` control flag.
        let absent = has_head_flag(&args(&["pr", "create"]));
        let separate = has_head_flag(&args(&["pr", "create", "--head", "feat/x"]));
        let inline = has_head_flag(&args(&["pr", "create", "--head=feat/x"]));

        // Then: both supported spellings prevent automatic injection.
        assert!(!absent);
        assert!(separate);
        assert!(inline);
    }

    #[test]
    fn the_bookmark_lands_directly_after_the_subcommand() {
        // Given: a view invocation whose flags follow the subcommand.
        let args = |arguments: &[&str]| {
            arguments
                .iter()
                .map(|argument| (*argument).to_owned())
                .collect::<Vec<_>>()
        };

        // When: inserting the current bookmark as the default pull-request target.
        let injected =
            inject_positional(&args(&["pr", "view", "--json", "title"]), "view", "feat/x");

        // Then: the bookmark is the argument immediately after the subcommand.
        assert_eq!(injected, args(&["pr", "view", "feat/x", "--json", "title"]));
    }

    /// A PATH of two directories: a marked shim `gh` first, then a clean `gh`.
    fn shim_then_real_path(scratch: &Path) -> (String, PathBuf, PathBuf) {
        let shim_dir = scratch.join("shim");
        let real_dir = scratch.join("real");
        std::fs::create_dir(&shim_dir).expect("create shim directory");
        std::fs::create_dir(&real_dir).expect("create real directory");
        let shim = shim_dir.join("gh");
        let real = real_dir.join("gh");
        std::fs::write(&shim, "#!/bin/sh\n# knives-gh-shim\n").expect("write shim");
        std::fs::write(&real, "#!/bin/sh\n").expect("write real gh");
        for executable in [&shim, &real] {
            std::fs::set_permissions(executable, std::fs::Permissions::from_mode(0o755))
                .expect("chmod executable");
        }
        let path = format!("{}:{}", shim_dir.display(), real_dir.display());
        (path, shim, real)
    }

    const REENTRY_ENV: [&str; 3] = ["KNIVES_GH_SHIM_DEPTH", "KNIVES_REAL_GH", "PATH"];

    #[test]
    fn a_direct_invocation_re_enters_the_shim_first_on_path() {
        // Given: no depth marker (knives was not invoked by the shim) and a PATH whose
        // first gh is the marked shim.
        let scratch = tempfile::tempdir().expect("scratch");
        let (path, shim, _) = shim_then_real_path(scratch.path());
        let _lock = crate::config::test_support::environment_lock();
        let guard = crate::config::test_support::EnvironmentGuard::capture(&REENTRY_ENV);
        guard.remove("KNIVES_GH_SHIM_DEPTH");
        guard.remove("KNIVES_REAL_GH");
        guard.set("PATH", &path);

        // When: deciding whether to hand the call back to the shim.
        let reentry = reentry_shim();

        // Then: the shim gets the call, so its agent-context rules apply before any minting.
        assert_eq!(reentry, Some(shim));
    }

    #[test]
    fn a_hand_set_override_without_the_depth_marker_still_re_enters() {
        // Given: KNIVES_REAL_GH set by hand (not by the shim, which also sets the depth
        // marker) and the same shim-first PATH.
        let scratch = tempfile::tempdir().expect("scratch");
        let (path, shim, real) = shim_then_real_path(scratch.path());
        let real_value = real.display().to_string();
        let _lock = crate::config::test_support::environment_lock();
        let guard = crate::config::test_support::EnvironmentGuard::capture(&REENTRY_ENV);
        guard.remove("KNIVES_GH_SHIM_DEPTH");
        guard.set("KNIVES_REAL_GH", &real_value);
        guard.set("PATH", &path);

        // When / Then: the override is not a way around the shim; it is re-entered.
        assert_eq!(reentry_shim(), Some(shim));
    }

    #[test]
    fn a_shim_re_entry_does_not_re_enter_again() {
        // Given: the depth marker and KNIVES_REAL_GH set, as the shim sets both on every
        // pass into knives, and the same shim-first PATH.
        let scratch = tempfile::tempdir().expect("scratch");
        let (path, _, real) = shim_then_real_path(scratch.path());
        let real_value = real.display().to_string();
        let _lock = crate::config::test_support::environment_lock();
        let guard = crate::config::test_support::EnvironmentGuard::capture(&REENTRY_ENV);
        guard.set("KNIVES_GH_SHIM_DEPTH", "1");
        guard.set("KNIVES_REAL_GH", &real_value);
        guard.set("PATH", &path);

        // When: deciding whether to re-enter.
        let reentry = reentry_shim();

        // Then: nothing to hand back; this pass mints and runs the real gh.
        assert_eq!(reentry, None);
        assert_eq!(real_gh().expect("use override"), real);
    }

    #[test]
    fn no_shim_on_path_means_no_re_entry() {
        // Given: no override and a PATH whose only gh is clean (a machine without the shim).
        let scratch = tempfile::tempdir().expect("scratch");
        let real = scratch.path().join("gh");
        std::fs::write(&real, "#!/bin/sh\n").expect("write real gh");
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755))
            .expect("chmod real gh");
        let path = scratch.path().display().to_string();
        let _lock = crate::config::test_support::environment_lock();
        let guard = crate::config::test_support::EnvironmentGuard::capture(&REENTRY_ENV);
        guard.remove("KNIVES_GH_SHIM_DEPTH");
        guard.remove("KNIVES_REAL_GH");
        guard.set("PATH", &path);

        // When / Then: today's behaviour stands; PATH gh is the real gh.
        assert_eq!(reentry_shim(), None);
        assert_eq!(real_gh().expect("find real gh"), real);
    }

    #[test]
    fn real_gh_skips_a_path_candidate_marked_as_the_knives_shim() {
        // Given: a PATH where the first executable gh carries the shim marker.
        let scratch = tempfile::tempdir().expect("scratch");
        let (path, _, real) = shim_then_real_path(scratch.path());
        let _lock = crate::config::test_support::environment_lock();
        let guard =
            crate::config::test_support::EnvironmentGuard::capture(&["KNIVES_REAL_GH", "PATH"]);
        guard.remove("KNIVES_REAL_GH");
        guard.set("PATH", &path);

        // When: resolving the actual gh executable.
        let selected = real_gh().expect("find unmarked gh");

        // Then: recursion through the knives shim is impossible.
        assert_eq!(selected, real);
    }

    #[test]
    fn real_gh_uses_the_explicit_override_before_scanning_path() {
        // Given: an explicit real-gh override and a PATH containing only a marked shim.
        let scratch = tempfile::tempdir().expect("scratch");
        let shim = scratch.path().join("gh");
        let override_path = scratch.path().join("provided-gh");
        std::fs::write(&shim, "#!/bin/sh\n# knives-gh-shim\n").expect("write shim");
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755))
            .expect("chmod shim");
        let path = scratch.path().display().to_string();
        let override_value = override_path.display().to_string();
        let _lock = crate::config::test_support::environment_lock();
        let guard =
            crate::config::test_support::EnvironmentGuard::capture(&["KNIVES_REAL_GH", "PATH"]);
        guard.set("KNIVES_REAL_GH", &override_value);
        guard.set("PATH", &path);

        // When: resolving the actual gh executable.
        let selected = real_gh().expect("use override");

        // Then: the shim does not need to be scanned or executable at the override path.
        assert_eq!(selected, override_path);
    }

    #[test]
    fn a_marker_bearing_override_is_rejected_in_favor_of_the_path_scan() {
        // Given: KNIVES_REAL_GH pointing at a marked shim (a mis-resolved
        // environment), and a PATH that holds a clean gh.
        let scratch = tempfile::tempdir().expect("scratch");
        let shim = scratch.path().join("gh-shim");
        let real_dir = scratch.path().join("real");
        std::fs::create_dir(&real_dir).expect("create real directory");
        let real = real_dir.join("gh");
        std::fs::write(&shim, "#!/bin/sh\n# knives-gh-shim\n").expect("write shim");
        std::fs::write(&real, "#!/bin/sh\n").expect("write real gh");
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755))
            .expect("chmod real gh");
        let path = real_dir.display().to_string();
        let override_value = shim.display().to_string();
        let _lock = crate::config::test_support::environment_lock();
        let guard =
            crate::config::test_support::EnvironmentGuard::capture(&["KNIVES_REAL_GH", "PATH"]);
        guard.set("KNIVES_REAL_GH", &override_value);
        guard.set("PATH", &path);

        // When: resolving the actual gh executable.
        let selected = real_gh().expect("fall back to the scan");

        // Then: the poisoned override cannot re-enter the shim.
        assert_eq!(selected, real);
    }

    #[test]
    fn a_marker_bearing_override_with_no_clean_gh_errors() {
        // Given: a marked override and a PATH holding only another marked shim.
        let scratch = tempfile::tempdir().expect("scratch");
        let override_shim = scratch.path().join("gh-shim");
        let path_dir = scratch.path().join("shims");
        std::fs::create_dir(&path_dir).expect("create shim directory");
        let path_shim = path_dir.join("gh");
        std::fs::write(&override_shim, "#!/bin/sh\n# knives-gh-shim\n").expect("write override");
        std::fs::write(&path_shim, "#!/bin/sh\n# knives-gh-shim\n").expect("write path shim");
        std::fs::set_permissions(&path_shim, std::fs::Permissions::from_mode(0o755))
            .expect("chmod path shim");
        let path = path_dir.display().to_string();
        let override_value = override_shim.display().to_string();
        let _lock = crate::config::test_support::environment_lock();
        let guard =
            crate::config::test_support::EnvironmentGuard::capture(&["KNIVES_REAL_GH", "PATH"]);
        guard.set("KNIVES_REAL_GH", &override_value);
        guard.set("PATH", &path);

        // When: resolving the actual gh executable with nothing clean to fall back to.
        let selected = real_gh();

        // Then: a marker-bearing shim is never returned, even under failure pressure.
        assert!(selected.is_err(), "must not return a shim: {selected:?}");
    }
}
