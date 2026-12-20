//! One JSON line for each `knives gh` call in an agent context, so the GitHub
//! REST budget an App installation spends can be counted by session.
//!
//! On 2026-12-19 from about 22:59 to 23:29Z the agent App's installation had
//! no REST calls left, and nothing said which session had spent them. Every
//! agent session's `gh` runs this command, so this is where each call is
//! counted. A record never holds a token, a request body, a field value or a
//! query string: the subcommand, at most two words after it, and for `gh api`
//! the method and the path alone.
//!
//! Where it goes: `KNIVES_GH_CALL_LOG_DIR`, else an agent box's durable host
//! disk (`$AGENTBOX_DURABLE/knives/gh-calls`, which every box on the host
//! binds at that path and which outlives the box), else
//! `$XDG_STATE_HOME/knives/gh-calls`. Below it, one directory per UTC day and
//! one file per box, `<day>/<box>.jsonl`, each line appended in one write.
//! Nothing ships the lines off the host: count them where they are.
//!
//! Writing the record changes no output and no exit code: a record that
//! cannot be written is dropped without a word.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// The variable that names the directory the records go to, ahead of the
/// default ([`log_dir`]).
const LOG_DIR_ENV: &str = "KNIVES_GH_CALL_LOG_DIR";

/// The variables any of which, set and not empty, makes the call an agent's:
/// the same list `shims/gh` reads in the dotfiles (`agent_context`).
const AGENT_MARKERS: &[&str] = &[
    "OMP_SESSION_ID",
    "PI_SESSION_FILE",
    "PI_TOOL_BRIDGE_URL",
    "AGENTBOX_SESSION",
    "CLAUDECODE",
    "ENVOY_SESSION_ID",
    "AGENT_SHIM_AGENT",
    "LEGION_ROLE",
    "LEGION_TREE",
    "LEGION_CONTROLLER",
    "LEGION_DAEMON_URL",
];

/// The git config include every agent process carries, which `shims/gh`
/// exports in each call it takes for an agent's, the ones it takes on its SSH
/// rule among them.
const ROUTING_INCLUDE: &str = "gh-app-routes.gitconfig";

/// The most bytes of one argument a record keeps.
const ARGUMENT_MAX: usize = 200;

/// The flags of `gh api` that add a parameter, which make gh's default
/// method POST (gh 2.98 `gh api --help`).
const API_PARAMETER_FLAGS: &[&str] = &["-f", "--raw-field", "-F", "--field", "--input"];

/// How the token gh ran with came to it.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum TokenSource {
    /// knives minted it through the profile's `gh-app-token` helper.
    Minted,
    /// The caller's own `GH_TOKEN`, which knives leaves as it is.
    Inherited,
    /// None: gh ran on its own auth.
    None,
}

/// One call's record, as it is written.
#[derive(Debug, Serialize)]
struct Record<'a> {
    time: String,
    session_id: Option<String>,
    #[serde(rename = "box")]
    box_name: &'a str,
    command: Option<&'a str>,
    args: Vec<&'a str>,
    method: Option<String>,
    path: Option<&'a str>,
    profile: Option<&'a str>,
    owner: Option<&'a str>,
    token: TokenSource,
    exit_code: i32,
}

/// The record of one call, kept while it runs and written once when it ends.
#[derive(Debug)]
pub(super) struct Call {
    /// None outside an agent context: nothing is written.
    started: Option<jiff::Timestamp>,
    profile: Option<String>,
    owner: Option<String>,
    token: TokenSource,
}

impl Call {
    /// The record of a call started now; one that writes nothing outside an
    /// agent context ([`agent_context`]).
    pub(super) fn start() -> Self {
        Self {
            started: agent_context().then(jiff::Timestamp::now),
            profile: None,
            owner: None,
            token: if std::env::var_os("GH_TOKEN").is_some() {
                TokenSource::Inherited
            } else {
                TokenSource::None
            },
        }
    }

    /// The call runs with a token the `profile` helper minted for `owner`.
    pub(super) fn minted(&mut self, profile: &str, owner: Option<&str>) {
        self.profile = Some(profile.to_owned());
        self.owner = owner.map(str::to_owned);
        self.token = TokenSource::Minted;
    }

    /// Append the call's one line, with the exit code knives exits with.
    pub(super) fn finish(self, args: &[String], exit_code: i32) {
        let Some(started) = self.started else {
            return;
        };
        let box_name = box_name();
        let api = args.first().is_some_and(|word| word == "api");
        let record = Record {
            time: started.to_string(),
            session_id: session_id(),
            box_name: &box_name,
            command: args.first().map(String::as_str),
            args: leading_words(args),
            method: api.then(|| api_method(args)),
            path: if api {
                super::api_endpoint(args).map(without_query)
            } else {
                None
            },
            profile: self.profile.as_deref(),
            owner: self.owner.as_deref(),
            token: self.token,
            exit_code,
        };
        let Ok(mut line) = serde_json::to_vec(&record) else {
            return;
        };
        line.push(b'\n');
        let day = started.strftime("%Y-%m-%d").to_string();
        let _ = append(&log_dir().join(day), &format!("{box_name}.jsonl"), &line);
    }
}

/// Whether this call is an agent's: a marker of [`AGENT_MARKERS`] is set, or
/// git's config carries the gh-app routing include ([`ROUTING_INCLUDE`]).
fn agent_context() -> bool {
    if AGENT_MARKERS
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
    {
        return true;
    }
    let count = std::env::var("GIT_CONFIG_COUNT")
        .ok()
        .and_then(|count| count.parse::<usize>().ok())
        .unwrap_or(0);
    (0..count).any(|index| {
        std::env::var_os(format!("GIT_CONFIG_VALUE_{index}"))
            .is_some_and(|value| value.to_string_lossy().ends_with(ROUTING_INCLUDE))
    })
}

/// The session the call belongs to: `OMP_SESSION_ID`, else `AGENTBOX_SESSION`,
/// else the session an agent box's omp reported in its session file
/// (`$XDG_RUNTIME_DIR/agentbox-session`, `session=<id>`), else the id in the
/// name of omp's transcript (`PI_SESSION_FILE`, `<stamp>_<id>.jsonl`), which
/// omp's eval kernel carries in place of the others.
fn session_id() -> Option<String> {
    let set = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
    set("OMP_SESSION_ID")
        .or_else(|| set("AGENTBOX_SESSION"))
        .or_else(|| {
            let file = Path::new(&set("XDG_RUNTIME_DIR")?).join("agentbox-session");
            std::fs::read_to_string(file)
                .ok()?
                .lines()
                .find_map(|line| {
                    line.strip_prefix("session=")
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                })
        })
        .or_else(|| {
            let file = PathBuf::from(set("PI_SESSION_FILE")?);
            let name = file.file_stem()?.to_str()?;
            name.rsplit_once('_').map(|(_, id)| id.to_owned())
        })
}

/// This machine's host name, which names an agent box, made safe as a file
/// name: every byte but an ASCII letter, digit, `.`, `_` and `-` becomes `_`.
fn box_name() -> String {
    let name: String = crate::liveness::host_name()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() || name.starts_with('.') {
        format!("_{name}")
    } else {
        name
    }
}

/// The directory the records go to ([`LOG_DIR_ENV`], an agent box's durable
/// disk, then the state home). A relative value is ignored, as the XDG base
/// directory specification says.
fn log_dir() -> PathBuf {
    let absolute = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    if let Some(dir) = absolute(LOG_DIR_ENV) {
        return dir;
    }
    if let Some(durable) = absolute("AGENTBOX_DURABLE") {
        return durable.join("knives").join("gh-calls");
    }
    absolute("XDG_STATE_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local").join("state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("knives")
        .join("gh-calls")
}

/// `line` appended to `dir/name` in one write, making the directory.
fn append(dir: &Path, name: &str, line: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(name))?
        .write_all(line)
}

/// The words after gh's subcommand, at most two, up to the first flag or
/// `--`: a flag's value can be a body, and the words after it are not read.
/// Each loses its query string, as [`without_query`] cuts a path, and is cut
/// to [`ARGUMENT_MAX`] bytes.
fn leading_words(args: &[String]) -> Vec<&str> {
    args.iter()
        .skip(1)
        .take_while(|word| !word.starts_with('-'))
        .take(2)
        .map(|word| without_query(word))
        .collect()
}

/// `word`, cut to at most [`ARGUMENT_MAX`] bytes on a character boundary.
fn truncate(word: &str) -> &str {
    let mut end = word.len().min(ARGUMENT_MAX);
    while !word.is_char_boundary(end) {
        end -= 1;
    }
    word.get(..end).unwrap_or_default()
}

/// The HTTP method a `gh api` call asks for: its last `-X`/`--method`, in
/// upper case, else POST when it adds a parameter, else GET, as gh decides.
fn api_method(args: &[String]) -> String {
    let words = super::before_terminator(args);
    let mut method = None;
    let mut parameters = false;
    let mut index = 0;
    while let Some(word) = words.get(index) {
        index += 1;
        if word == "-X" || word == "--method" {
            method = words.get(index).cloned();
            index += 1;
        } else if let Some(value) = word.strip_prefix("--method=") {
            method = Some(value.to_owned());
        } else if let Some(value) = word.strip_prefix("-X").filter(|value| !value.is_empty()) {
            method = Some(value.to_owned());
        } else if API_PARAMETER_FLAGS.iter().any(|flag| {
            word == flag
                || word
                    .strip_prefix(flag)
                    .is_some_and(|rest| rest.starts_with('=') || !flag.starts_with("--"))
        }) {
            parameters = true;
            if API_PARAMETER_FLAGS.contains(&word.as_str()) {
                index += 1;
            }
        } else if super::leaves_value_to_next(super::API_VALUE_FLAGS, word) {
            index += 1;
        }
    }
    method.map_or_else(
        || if parameters { "POST" } else { "GET" }.to_owned(),
        |method| truncate(&method).to_ascii_uppercase(),
    )
}

/// `endpoint` without its query string, which can hold search terms, cut to
/// [`ARGUMENT_MAX`] bytes.
fn without_query(endpoint: &str) -> &str {
    truncate(endpoint.split_once('?').map_or(endpoint, |(path, _)| path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|&word| word.to_owned()).collect()
    }

    #[test]
    fn the_method_is_the_last_one_named_else_post_with_a_parameter_else_get() {
        for (args, method) in [
            (&["api", "repos/a/b"][..], "GET"),
            (&["api", "repos/a/b", "-f", "x=1"], "POST"),
            (&["api", "repos/a/b", "-Fx=1"], "POST"),
            (&["api", "repos/a/b", "--field=x=1"], "POST"),
            (&["api", "repos/a/b", "--input", "body.json"], "POST"),
            (&["api", "-X", "patch", "repos/a/b"], "PATCH"),
            (&["api", "-XDELETE", "repos/a/b"], "DELETE"),
            (&["api", "--method=put", "repos/a/b", "-f", "x=1"], "PUT"),
            (&["api", "-X", "GET", "search/issues", "-f", "q=x"], "GET"),
            (&["api", "repos/a/b", "-H", "-f", "--jq", "-X"], "GET"),
            (&["api", "repos/a/b", "--", "-XPOST"], "GET"),
        ] {
            assert_eq!(api_method(&words(args)), method, "{args:?}");
        }
    }

    #[test]
    fn the_leading_words_stop_at_the_first_flag_and_keep_two() {
        for (args, expected) in [
            (
                &["pr", "view", "12", "--json", "title"][..],
                &["view", "12"][..],
            ),
            (&["pr", "comment", "--body", "secret", "12"], &["comment"]),
            (&["issue", "list", "-R", "a/b"], &["list"]),
            (&["api", "graphql", "-f", "query=x"], &["graphql"]),
            (&["search", "issues", "a", "b"], &["issues", "a"]),
            (&["status"], &[]),
        ] {
            assert_eq!(leading_words(&words(args)), expected, "{args:?}");
        }
    }

    #[test]
    fn an_argument_is_cut_on_a_character_boundary() {
        let long = "é".repeat(ARGUMENT_MAX);
        let cut = truncate(&long);
        assert!(cut.len() <= ARGUMENT_MAX);
        assert_eq!(cut.len(), ARGUMENT_MAX);
        assert!(long.starts_with(cut));
    }

    #[test]
    fn the_path_loses_its_query() {
        assert_eq!(without_query("search/issues?q=secret"), "search/issues");
        assert_eq!(without_query("repos/a/b/pulls"), "repos/a/b/pulls");
    }
}
