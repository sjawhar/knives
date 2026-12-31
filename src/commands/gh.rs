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
    let call = call_log::Call::start(args);
    let outcome = run_gh(args, &call);
    // An error goes back to main, which prints it and exits with Incomplete.
    let code = outcome.as_ref().map_or_else(
        |_| i32::from(crate::cli::Exit::Incomplete.code()),
        |code| *code,
    );
    call.finish(code);
    std::process::exit(outcome?);
}

/// [`run`]'s call once it is knives' own: gh's exit code, or knives' own
/// refusal's.
fn run_gh(args: &[String], call: &call_log::Call) -> anyhow::Result<i32> {
    let Ok(real_gh) = real_gh() else {
        eprintln!("knives gh: real gh not found");
        return Ok(127);
    };
    let mut gh = Command::new(real_gh);
    if is_auth_command(args) {
        // Verbatim, and before the PR scanner: `gh auth token --hostname pr --user view`
        // would otherwise read as `gh pr view` and die on a bookmark it never needed.
        gh.args(args);
        return Ok(gh_exit_code(&mut gh, None, None));
    }
    let cwd = std::env::current_dir()?;
    // The target a watching call re-mints for when it outlives its token; only a
    // token knives minted can be renewed, never an inherited GH_TOKEN.
    let mut checkout_guess = None;
    let renew = if routes_by_app_token(args, &cwd) {
        match routed_token(args, &cwd) {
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
        }
    } else {
        None
    };
    let renew = renew.as_deref();
    let capture = call.records().then(|| api_capture(args)).flatten();
    if call.trace(capture.is_some()) == debug_trace::Mode::Strip {
        gh.env("GH_DEBUG", "api");
    }
    let Some((subcommand, _)) = capture.is_none().then(|| pr_subcommand(args)).flatten() else {
        if matches!(capture, Some(ApiCapture::AddInclude)) {
            gh.args(["api", "--include"]).args(args.iter().skip(1));
        } else {
            gh.args(args);
        }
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
        gh.args(args);
        return Ok(gh_exit_code(&mut gh, renew, Some(call)));
    }

    let bookmark = current_bookmark(&cwd);
    let arguments = match subcommand.as_str() {
        "create" if !has_head_flag(args) => {
            let Some(bookmark) = bookmark.as_deref() else {
                return Ok(no_bookmark());
            };
            let mut arguments = args.to_vec();
            // Before a `--` terminator: after it gh reads every word as a positional.
            let end = before_terminator(args).len();
            arguments.insert(end, bookmark.to_owned());
            arguments.insert(end, "--head".to_owned());
            arguments
        }
        "view" | "checks" | "diff" | "merge" | "checkout" | "edit" | "comment" | "ready"
        | "review" | "update-branch"
            if !has_positional_target(&subcommand, args) =>
        {
            let Some(bookmark) = bookmark.as_deref() else {
                return Ok(no_bookmark());
            };
            inject_positional(args, &subcommand, bookmark)
        }
        _ => args.to_vec(),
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
/// to leave gh on its own auth. Err carries the exit code when the checkout's
/// git cannot be read or the helper refuses, or when nothing routes an agent
/// session's call that gh would send with its config's token
/// ([`runs_on_agent_placeholder`]): gh does not run.
///
/// Three values here come from outside this process and reach the terminal
/// escaped: what git said when the checkout's remotes could not be read
/// (several lines when git wraps its advice, so [`problem_human_text`]), and
/// the directory this call runs in and the target no token routes
/// ([`inline_human_text`]). The remedy is this module's own `&'static str`,
/// chosen by gh's subcommand, and the refusal around it is this module's
/// sentences.
fn routed_token(args: &[String], cwd: &Path) -> Result<Option<Routed>, i32> {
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
            const WHY: &str = "knives gh: the target's owner is no GitHub login, so no App token routes this call;";
            if runs_on_agent_placeholder(args, cwd) {
                eprintln!(
                    "{WHY} name the repository as <owner>/<repo>, where <owner> is a GitHub login. {AGENT_NO_LOGIN}"
                );
                return Err(1);
            }
            eprintln!("{WHY} gh runs on its own auth.");
            return Ok(None);
        }
        None => {
            if let Some(remedy) = no_target_remedy(args) {
                let why = format!(
                    "knives gh: no target repository (no -R/--repo flag, no <owner>/<repo> argument, no owner in the api path, and no GitHub remote in {}); {remedy}",
                    inline_human_text(&cwd.display().to_string())
                );
                if runs_on_agent_placeholder(args, cwd) {
                    eprintln!("{why} {AGENT_NO_LOGIN}");
                    return Err(1);
                }
                if call_log::agent_context() {
                    eprintln!("{why}");
                } else {
                    eprintln!("{why} Setting GH_TOKEN bypasses App routing.");
                }
            }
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
        Mint::Unrouted if runs_on_agent_placeholder(args, cwd) => {
            eprintln!(
                "knives gh: no App token for {}: git's credential helper for {DEFAULT_HOST} is not gh-app-token, or it answered with no token. {AGENT_NO_LOGIN}",
                inline_human_text(&target_display(&target))
            );
            Err(1)
        }
        Mint::Unrouted => Ok(None),
    }
}

/// What an agent session reads when knives refuses a call no App token
/// routes: why gh did not run, and that its access is not lost, so no other
/// credential is the fix. Before knives refused these calls, agents read
/// gh's `HTTP 401: Bad credentials` and `gh auth status`'s "token is
/// invalid" as lost access, and asked a person for that person's GitHub
/// token through the secrets broker.
const AGENT_NO_LOGIN: &str = "An agent session has no gh login of its own, so knives did not run gh, which would fail (GitHub answers the placeholder login in its config with HTTP 401 Bad credentials). This is not lost access: do not request a broker key or a person's token, and do not set GH_TOKEN.";

/// Whether gh, run with no token knives minted, would fall back to the login
/// in its own config for an agent session's call. An agent session's gh
/// config holds a placeholder in place of a person's login, which GitHub
/// answers with HTTP 401 Bad credentials, and no login for any other host, so
/// such a call can only fail and is refused before gh runs. A local command
/// ([`no_target_remedy`]) sends nothing, and a call with a credential of the
/// caller's (`GITHUB_TOKEN`, an enterprise token, an `Authorization` header of
/// its own) sends that instead, so both run.
fn runs_on_agent_placeholder(args: &[String], cwd: &Path) -> bool {
    call_log::agent_context()
        && no_target_remedy(args).is_some()
        && matches!(
            receipt_auth::Auth::for_args(args, Some(cwd)),
            receipt_auth::Auth::Config { .. }
        )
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

/// The endpoint of a `gh api` call: its one positional, which follows `--`
/// when the call has one.
fn api_endpoint(args: &[String]) -> Option<&str> {
    let (first, rest) = args.split_first()?;
    if first != "api" {
        return None;
    }
    let mut words = rest.iter();
    while let Some(word) = words.next() {
        if word == "--" {
            return words.next().map(String::as_str);
        }
        if !word.starts_with('-') {
            return Some(word);
        }
        if leaves_value_to_next(API_VALUE_FLAGS, word) {
            words.next();
        }
    }
    None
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
/// [`inline_human_text`]. gh's own stderr is copied through a pipe as gh
/// wrote it, and knives rewrites none of it; its stdout is the caller's own.
fn gh_exit_code_naming_a_guessed_route(
    gh: &mut Command,
    (target, cwd): (&str, &Path),
    call: &call_log::Call,
    capture: Option<ApiCapture>,
) -> i32 {
    use std::io::Write as _;
    let (code, unresolved) = run_with_stderr(gh, call, capture);
    if code != 0 && unresolved {
        let owner = credential_path(target)
            .and_then(|path| path.split('/').next())
            .unwrap_or(target);
        let _ = writeln!(
            std::io::stderr(),
            "knives gh: GitHub found no node for this call. knives found no owner or repository in the call, so it ran it as the GitHub App of owner {}, which the checkout in {} chose ({}). GitHub gives the same answer for a node in a repository of another owner. Run the call again with GH_REPO=<owner>/<repo> of the node's repository set (gh api takes no -R), or from a checkout of that repository.",
            inline_human_text(owner),
            inline_human_text(&cwd.display().to_string()),
            inline_human_text(target)
        );
    }
    code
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
/// a local command that runs with no login and so needs no target. Only
/// the commands in the `-R` arm take `-R`; gh rejects it elsewhere as an unknown
/// flag. Account-wide commands have no repository to route by, and an App token
/// cannot run them, so they get no `GH_REPO` advice: following it would fail, or
/// fall back to a personal token.
fn no_target_remedy(args: &[String]) -> Option<&'static str> {
    if asks_for_help(args) {
        return None;
    }
    let mut words = before_terminator(args)
        .iter()
        .filter(|argument| !argument.starts_with('-'))
        .map(String::as_str);
    let remedy = match (words.next(), words.next()) {
        (
            None
            | Some(
                "alias" | "config" | "completion" | "licenses" | "help" | "version" | "preview"
                | "accessibility" | "actions" | "environment" | "exit-codes" | "formatting"
                | "mintty" | "reference" | "telemetry" | "__complete" | "__completeNoDesc",
            ),
            _,
        )
        // A command group with no subcommand prints the group's help.
        | (
            Some(
                "pr" | "issue" | "release" | "run" | "workflow" | "label" | "cache" | "secret"
                | "variable" | "ruleset" | "codespace" | "repo" | "search" | "attestation"
                | "project" | "agent-task" | "gist" | "ssh-key" | "gpg-key" | "org" | "auth"
                | "extension" | "extensions" | "ext" | "skill" | "skills",
            ),
            None,
        )
        | (Some("skill" | "skills"), Some("list"))
        | (
            Some("extension" | "extensions" | "ext"),
            Some("list" | "ls" | "remove" | "uninstall" | "create"),
        )
        | (Some("attestation"), Some("trusted-root")) => return None,
        // Shows or removes the checkout's default repository: local git config.
        (Some("repo"), Some("set-default"))
            if before_terminator(args)
                .iter()
                .any(|argument| matches!(argument.as_str(), "--view" | "-v" | "--unset" | "-u")) =>
        {
            return None;
        }
        (
            Some(
                "pr" | "issue" | "release" | "run" | "workflow" | "label" | "cache" | "secret"
                | "variable" | "ruleset" | "browse" | "codespace" | "discussion",
            ),
            _,
        )
        | (Some("repo"), Some("autolink" | "deploy-key" | "rename" | "read-file" | "read-dir"))
        | (Some("search"), Some("issues" | "prs" | "code" | "commits"))
        | (Some("attestation"), Some("download" | "verify"))
        | (Some("project"), Some("link" | "unlink"))
        | (Some("agent-task"), Some("create" | "view")) => {
            "pass -R <owner>/<repo>, or run from a checkout of it."
        }
        (Some("repo"), Some(subcommand)) if repo_value_flags(subcommand).is_some() => {
            "name the repository as <owner>/<repo> (gh repo view <owner>/<repo>, gh repo clone <owner>/<repo>)."
        }
        (Some("gist" | "ssh-key" | "gpg-key" | "org" | "status"), _) => {
            "no repository routes this command, an App token cannot run it, and agent sessions have no ambient login."
        }
        (Some("api"), _) => {
            "gh api takes no -R: put the owner in the path (gh api repos/<owner>/<repo>, gh api 'orgs/<org>/repos?per_page=100' --paginate), or set GH_REPO=<owner>/<repo>."
        }
        (Some("repo"), _) => {
            "gh repo takes no -R here: set GH_REPO and name the owner (GH_REPO=<owner>/<repo> gh repo list <owner>), or use gh api repos/<owner>/<repo> or gh api 'orgs/<org>/repos?per_page=100' --paginate."
        }
        _ => {
            "this command takes no -R: set GH_REPO=<owner>/<repo>, and name the repository where the command takes one."
        }
    };
    Some(remedy)
}

/// Whether gh prints a command's help and stops, sending nothing to GitHub:
/// `--help`, or `-h` where the command gives that letter no other meaning
/// (in `gh repo edit` it is `--homepage`, which takes a value).
fn asks_for_help(args: &[String]) -> bool {
    let value_flags = command_value_flags(args);
    let mut words = before_terminator_with_values(args, &value_flags).iter();
    while let Some(word) = words.next() {
        if flag_takes_next_value(&value_flags, word) {
            words.next();
        } else if word == "--help" || word == "-h" {
            return true;
        }
    }
    false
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
/// The target the unrouted line names is an owner and repository: either
/// this call's own `-R` argument or one read off the checkout's git remote
/// ([`resolve_target_url`]), and a reader of this line cannot tell which, so
/// it reaches the terminal escaped ([`inline_human_text`] — a target is one
/// line). The restart line carries only this module's words and the seconds
/// it waited.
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
/// the values of the flags that take one, or the first word after `--`.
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
        previous_was_value_flag = flag_takes_next_value(&value_flags, argument);
    }
    // Words after `--` are positionals.
    args.get(flags.len() + 1).map(String::as_str)
}

const OUTPUT_VALUE_FLAGS: &[&str] = &["--json", "-t", "--template"];

fn command_value_flags(args: &[String]) -> impl Iterator<Item = &'static str> + Clone {
    let (group, _, subcommand) = command_words(args).unwrap_or_default();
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
/// that reaches knives honest.
pub(crate) fn is_auth_command(args: &[String]) -> bool {
    args.first().map(String::as_str) == Some("auth")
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
/// Reads git's own credential config and speaks the credential-helper protocol
/// to gh-app-token, which routes by the request path (shim lines 181-204).
/// The routing table stays in gh-app-routes.gitconfig — single source of truth for
/// git and knives alike; knives reads, never owns. The helper answers every
/// owner-bearing request on its own or quits: an owner the App covers gets an
/// installation token, any other owner the profile's fallback secret, and an
/// owner it cannot serve a `quit=1` with the reason on stderr. That stderr is
/// relayed as knives' own, and a refusal stops knives before gh runs: the
/// alternative, gh on its own auth, is a "run gh auth login" hint in an agent
/// session and the user's keyring login in an interactive one.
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
    let helper_key = format!("credential.https://{DEFAULT_HOST}/.helper");
    // NO .current_dir()/ -C on purpose: this is config, not repo state; unlike
    // gh_resolved_remote, adding a cwd would break the GIT_CONFIG_GLOBAL test override.
    let Ok(helpers) = Command::new("git")
        .args(["config", "--get-all"])
        .arg(helper_key)
        .output()
    else {
        return Mint::Unrouted;
    };
    let Some(profile) = std::str::from_utf8(&helpers.stdout)
        .ok()
        .filter(|_| helpers.status.success())
        .and_then(|helpers| {
            helpers
                .lines()
                .find_map(|helper| helper.strip_prefix("!gh-app-token "))
        })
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
        .filter(|token| !token.is_empty())
        .map_or(Mint::Unrouted, |token| {
            Mint::Token(Minted {
                token,
                profile: profile.to_owned(),
            })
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
/// ([`gh_exit_code_naming_a_guessed_route`]). An endpoint path
/// owner that is no login is [`Named::Refused`].
pub(crate) fn owner_from_api_args(args: &[String]) -> Option<Named> {
    if args.first().map(String::as_str) == Some("search") {
        return search_owner_flag(args).map(Named::Target);
    }
    if args.first().map(String::as_str) != Some("api") {
        return None;
    }
    for argument in args.iter().skip(1) {
        if argument.starts_with('-') {
            continue;
        }
        let bare = argument.strip_prefix('/').unwrap_or(argument);
        for prefix in ["repos/", "orgs/", "users/"] {
            if let Some(rest) = bare.strip_prefix(prefix) {
                let owner = rest.split('/').next().unwrap_or("");
                let owner = owner.split('?').next().unwrap_or("");
                if !owner.is_empty() && !owner.contains('{') {
                    return Some(Named::owner(owner));
                }
                return None;
            }
        }
    }
    // Deliberate, unreachable divergences: the shim's independent `['"]` classes
    // accept `owner:"acme'`, while we require matching quotes (mismatched quotes are
    // invalid GraphQL); its sequential prefix stripping maps `repos/orgs/foo` to
    // `foo`, while we yield `orgs` (those apparent path owners are GitHub-reserved).
    let args = before_terminator(args);
    let joined = args.join(" ");
    // LEFTMOST match wins across BOTH patterns — the shim's single alternation
    // regex returns the first match in the text, so a query naming
    // organization(login:"a") before repository(owner:"b") routes to "a".
    // Checking one keyword fully before the other would invert that.
    let candidates = [("repository", "owner"), ("organization", "login")]
        .into_iter()
        .filter_map(|(keyword, field)| graphql_field(&joined, keyword, field))
        .min_by_key(|(offset, _)| *offset);
    match candidates {
        Some((_, GraphqlValue::Literal(owner))) => Some(Named::Target(owner)),
        // The query names the owner through a variable; its value travels as a
        // separate `-f owner=acme` field argument (how knives' own forge queries
        // and gh's documentation write it).
        Some((_, GraphqlValue::Variable(name))) => field_argument(args, &name).map(Named::Target),
        None => None,
    }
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

/// The first `--owner` value of a `gh search` call (`--owner x` or `--owner=x`)
/// when it is owner-shaped. `--repo` is read by `repo_flag`. A word that is
/// another flag's value is no flag, as gh reads it: `gh search issues --label
/// --owner acme` searches for `acme` with the label `--owner`, by no owner.
fn search_owner_flag(args: &[String]) -> Option<String> {
    let mut words = before_terminator(args).iter().skip(1);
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
            return is_owner_shaped(value).then(|| value.to_owned());
        }
    }
    None
}

/// The value bound to GraphQL variable `name` by a `gh api` field argument, in
/// every spelling gh's flag parser accepts: `-f name=value`, `-fname=value`,
/// `-f=name=value`, the same three for `-F`, and `--raw-field`/`--field` as
/// `--flag name=value` or `--flag=name=value`. A value gh reads from a file
/// (`-F name=@path`) or that is not shaped like a login is no signal; `-F`
/// coercions such as `true` or `42` pass the charset and route like the login
/// they spell, which is what `-f` would have sent anyway.
fn field_argument(args: &[String], name: &str) -> Option<String> {
    let mut index = 0;
    while let Some(argument) = args.get(index) {
        let assignment = match argument.as_str() {
            "-f" | "-F" | "--raw-field" | "--field" => {
                index += 1;
                args.get(index).map(String::as_str)
            }
            _ => argument
                .strip_prefix("--raw-field=")
                .or_else(|| argument.strip_prefix("--field="))
                .or_else(|| argument.strip_prefix("-f"))
                .or_else(|| argument.strip_prefix("-F"))
                .map(|attached| attached.strip_prefix('=').unwrap_or(attached)),
        };
        if let Some((key, value)) = assignment.and_then(|assignment| assignment.split_once('='))
            && key == name
            && is_owner_shaped(value)
        {
            return Some(value.to_owned());
        }
        index += 1;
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
    let mut positional = None;
    let mut org = None;
    let mut rest = args.iter().skip(subcommand.at + 1);
    while let Some(argument) = rest.next() {
        if argument == "--" {
            positional = positional.or_else(|| rest.next());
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
            positional = positional.or(Some(argument));
        }
    }
    if let Some(org) = org.filter(|org| is_owner_shaped(org)) {
        return Some(Named::Target(format!("{org}/gh-api")));
    }
    positional
        .filter(|spec| spec.contains('/'))
        .map(|spec| Named::routed(spec.clone()))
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
            let flag = value_flags
                .clone()
                // A buried R can be part of an unrecognized shorthand's value.
                .find(|flag| flag.strip_prefix('-') == Some(name) && (start == 0 || name != "R"))?;
            let rest = letters.get(end..)?;
            let attached = (!rest.is_empty()).then(|| rest.strip_prefix('=').unwrap_or(rest));
            Some((flag, attached))
        })
}

/// The explicit repository, using the last value of gh's scalar repository flag.
pub(crate) fn repo_flag(args: &[String]) -> Option<Named> {
    // Search can query several repositories. Keep its first routing target.
    let search = matches!(command_words(args), Some(("search", _, _)));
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
/// number only a leading run of digits. Another host's URL routes nothing: the
/// App's routes cover the default host alone.
fn github_selector_repo(selector: &str, kinds: &[&str]) -> Option<String> {
    let (host, owner, repo) = selector_repository(selector, kinds)?;
    (host == DEFAULT_HOST).then(|| format!("{owner}/{repo}"))
}

fn selector_repository<'a>(
    selector: &'a str,
    kinds: &[&str],
) -> Option<(String, &'a str, &'a str)> {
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
    let path = path.split(['?', '#']).next().unwrap_or_default();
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
    .then(|| (host.to_owned(), owner, repo))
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
/// in the text, quote-agnostic, returned with the byte offset of the match so
/// callers can pick the leftmost across several keywords (shim parity: one
/// regex, first match wins). Shim line 113 requires the field to be first inside
/// the parentheses.
fn graphql_field(text: &str, keyword: &str, field: &str) -> Option<(usize, GraphqlValue)> {
    let mut search = text;
    let mut consumed = 0usize; // byte offset of `search` within `text`
    while let Some(at) = search.find(keyword) {
        let match_offset = consumed + at;
        let after = &search[at + keyword.len()..];
        let after_ws = after.trim_start();
        if let Some(body) = after_ws.strip_prefix('(') {
            // Shim line 113 requires the field first, preventing a later field
            // from minting a token for the wrong owner.
            if let Some(rest) = body.trim_start().strip_prefix(field) {
                let rest = rest.trim_start();
                if let Some(rest) = rest.strip_prefix(':') {
                    let rest = rest.trim_start();
                    if let Some(quote) = rest.chars().next().filter(|c| matches!(c, '"' | '\'')) {
                        let value: String =
                            rest.chars().skip(1).take_while(|c| *c != quote).collect();
                        if is_owner_shaped(&value) {
                            return Some((match_offset, GraphqlValue::Literal(value)));
                        }
                    } else if let Some(variable) = rest.strip_prefix('$') {
                        let name: String = variable
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                            .collect();
                        if !name.is_empty() {
                            return Some((match_offset, GraphqlValue::Variable(name)));
                        }
                    }
                }
            }
        }
        consumed += at + keyword.len();
        search = &search[at + keyword.len()..];
    }
    None
}

/// The pure routing functions, for the `gh_routing` fuzz target
/// (`fuzz/fuzz_targets/gh_routing.rs`), which checks their properties on every
/// argument list. Built only under `cargo fuzz` (`--cfg fuzzing`): the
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
        ] {
            assert_eq!(
                github_selector_repo(&selector, kinds).as_deref(),
                expected,
                "{selector}"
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
    fn the_owner_must_be_the_first_field_inside_the_parens() {
        // Shim parity (line 113): `repository(name:.., owner:..)` does NOT match —
        // the field must come first — so the later organization(login:) wins.
        // Field-anywhere scanning minted a token for the WRONG owner here.
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            owner_from_api_args(&args(&[
                "api",
                "graphql",
                "-f",
                r#"query=query { repository(name: "x", owner: "a") { id } organization(login: "b") { id } }"#,
            ])),
            target("b")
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
