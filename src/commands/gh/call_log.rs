//! One JSON line for each `knives gh` call in an agent context, so the GitHub
//! REST budget an App installation spends can be counted by session, and each
//! call GitHub refused for rate reasons is counted by the kind of its limit.
//!
//! On 2026-12-19 from about 22:59 to 23:29Z the agent App's installation had
//! no REST calls left, and nothing said which session had spent them. Every
//! agent session's `gh` runs this command, so this is where each call is
//! counted. The saved arguments are limited to the subcommand, at most two
//! words after it, and for `gh api` the method and path. A failed call can
//! also hold a response body or gh's refusal diagnostic.
//!
//! Where it goes: `KNIVES_GH_CALL_LOG_DIR`, else an agent box's durable host
//! disk (`$AGENTBOX_DURABLE/knives/gh-calls`, which every box on the host
//! binds at that path and which outlives the box), else, for a session on the
//! host itself, that same disk at `/mnt/durable/$USER/knives/gh-calls` when
//! the directory exists, so host and box calls land in one tree; else
//! `$XDG_STATE_HOME/knives/gh-calls`. Below it, one directory per UTC day and
//! one file per box, `<day>/<box>.jsonl`, each line appended in one write.
//! Nothing ships the lines off the host: count them where they are.
//!
//! Writing the record changes no output and no exit code: a record that
//! cannot be written is dropped without a word. Reading gh's stderr for it
//! changes how that stderr reaches the caller, not its bytes: see the
//! README's "Call records".

use std::borrow::Cow;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use serde::Serialize;
use serde_json::Value;

use super::api_response::{JSON_PARSE_MAX, ResponseHead};
use super::receipt_text::{
    DIAGNOSTIC_MAX, body_fields, decode_ascii_escapes, graphql_rate_limited, scrub,
};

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
    /// An App installation token (`ghs_`) the profile's `gh-app-token`
    /// helper minted: the call spends that installation's budget.
    Installation,
    /// Another token that helper answered with: the profile's fallback secret
    /// for an owner the App is not installed on.
    Fallback,
    /// The caller's own `GH_TOKEN`, which knives leaves as it is.
    Inherited,
    /// None: gh ran on its own auth.
    None,
}

/// The kind of rate limit GitHub refused a call for, as gh's stderr names it
/// ([`read_stderr_line`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Refusal {
    /// The budget of the token's installation, user or address is spent: a
    /// 403 or 429 whose message says "API rate limit exceeded".
    Primary,
    /// A secondary limit or the abuse detection mechanism, which a budget
    /// with calls left can answer too.
    Secondary,
    /// A GraphQL query refused with a `RATE_LIMITED` error, which GitHub
    /// answers with HTTP 200, so gh names no status.
    Graphql,
    /// HTTP 429 confirms a rate refusal without identifying its limit.
    Unknown,
}

/// One call's record, as it is written.
#[derive(Debug, Serialize)]
struct Record<'a> {
    time: String,
    session_id: Option<String>,
    #[serde(rename = "box")]
    box_name: &'a str,
    command: Option<Cow<'a, str>>,
    args: Vec<Cow<'a, str>>,
    method: Option<String>,
    path: Option<Cow<'a, str>>,
    profile: Option<&'a str>,
    owner: Option<&'a str>,
    token: TokenSource,
    exit_code: i32,
    refusal: Option<Refusal>,
    /// The response status, or the status a diagnostic names without a response.
    http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_body: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_body_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_limit_headers: Option<RateLimitHeaders<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_limit_resource: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_headers_unavailable_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_headers_truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    refusal_stderr: Option<&'a str>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum RateLimitHeaders<'a> {
    Captured(&'a std::collections::BTreeMap<&'static str, String>),
    Unavailable,
}

/// What a call's record holds until it is written.
#[derive(Debug)]
struct Pending {
    started: jiff::Timestamp,
    args: Vec<String>,
    profile: Option<String>,
    owner: Option<String>,
    token: TokenSource,
    refusal: Option<Refusal>,
    http_status: Option<u16>,
    response: Option<Response>,
    refusal_stderr: Option<String>,
    refusal_is_graphql_diagnostic: bool,
}

#[derive(Debug)]
struct Response {
    head: ResponseHead,
    body: Option<String>,
    body_bytes: usize,
    body_limit: Option<Refusal>,
}

impl Response {
    fn refusal(&self, stderr: Option<Refusal>) -> Option<Refusal> {
        let status = self.head.status;
        if status == 200 {
            return self.body_limit.or(stderr);
        }
        let body = self.body_limit;
        let known = |kind: &Refusal| *kind != Refusal::Unknown;
        if let Some(kind) = body.filter(known).or_else(|| stderr.filter(known)) {
            return Some(kind);
        }
        let headers = &self.head.rate_limit_headers;
        match status {
            403 | 429 if headers.contains_key("retry-after") => Some(Refusal::Secondary),
            403 | 429
                if headers
                    .get("x-ratelimit-remaining")
                    .is_some_and(|value| value == "0") =>
            {
                Some(Refusal::Primary)
            }
            _ => body.or(stderr),
        }
    }
}

struct BodyRefusal {
    kind: Refusal,
    graphql_error: Option<usize>,
}

fn classify_response_body(body: &Value, status: u16, graphql: bool) -> Option<BodyRefusal> {
    if graphql && status == 200 {
        let errors = body.get("errors")?.as_array()?;
        let (index, kind) = errors
            .iter()
            .enumerate()
            .filter_map(|(index, error)| {
                let named = error
                    .get("message")
                    .and_then(Value::as_str)
                    .and_then(|message| named_graphql_limit(&message.to_ascii_lowercase()));
                let kind = match named {
                    Some(Refusal::Secondary) => Refusal::Secondary,
                    _ if graphql_rate_limited(error) => Refusal::Graphql,
                    _ => named?,
                };
                Some((index, kind))
            })
            .min_by_key(|(_, kind)| match kind {
                Refusal::Secondary => 0,
                Refusal::Graphql => 1,
                _ => 2,
            })?;
        return Some(BodyRefusal {
            kind,
            graphql_error: Some(index),
        });
    }
    let message = body
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    classify_limit(&message.to_ascii_lowercase(), Some(status)).map(|kind| BodyRefusal {
        kind,
        graphql_error: None,
    })
}

/// The record of one call, written once: when knives ends the call, or when
/// SIGTERM, SIGINT or SIGHUP ends knives first ([`record_on_signal`]).
#[derive(Debug)]
pub(super) struct Call {
    /// None outside an agent context: nothing is written.
    pending: Option<Arc<Mutex<Option<Pending>>>>,
    /// The signal delivered to knives, which the signal handler itself stores
    /// at delivery; 0 for none.
    signalled: Arc<AtomicUsize>,
}

impl Call {
    /// The record of a call with these arguments, started now; one that
    /// writes nothing outside an agent context ([`agent_context`]).
    pub(super) fn start(args: &[String]) -> Self {
        Self::start_inner(args, true)
    }

    /// The forge can use this inside a process running many gh children.
    pub(super) fn start_direct(args: &[&str]) -> Self {
        let args: Vec<_> = args.iter().map(|word| (*word).to_owned()).collect();
        Self::start_inner(&args, false)
    }

    fn start_inner(args: &[String], watch_signals: bool) -> Self {
        let signalled = Arc::new(AtomicUsize::new(0));
        if !agent_context() {
            return Self {
                pending: None,
                signalled,
            };
        }
        let pending = Arc::new(Mutex::new(Some(Pending {
            started: jiff::Timestamp::now(),
            args: args.to_vec(),
            profile: None,
            owner: None,
            token: if std::env::var_os("GH_TOKEN").is_some() {
                TokenSource::Inherited
            } else {
                TokenSource::None
            },
            refusal: None,
            http_status: None,
            response: None,
            refusal_stderr: None,
            refusal_is_graphql_diagnostic: false,
        })));
        if watch_signals {
            record_on_signal(Arc::clone(&pending), Arc::clone(&signalled));
        }
        Self {
            pending: Some(pending),
            signalled,
        }
    }

    /// The call runs with `token`, which the `profile` helper minted for
    /// `owner`. Only whether it is an installation token is kept.
    pub(super) fn minted(&self, profile: &str, owner: Option<&str>, token: &str) {
        let Some(pending) = &self.pending else {
            return;
        };
        if let Some(pending) = pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            pending.profile = Some(profile.to_owned());
            pending.owner = owner.map(str::to_owned);
            pending.token = if token.starts_with("ghs_") {
                TokenSource::Installation
            } else {
                TokenSource::Fallback
            };
        }
    }

    /// Whether this call keeps a record, so its stderr is worth reading.
    pub(super) const fn records(&self) -> bool {
        self.pending.is_some()
    }

    /// Keep the first refusal diagnostic. A status can disambiguate a
    /// preceding diagnostic that could only be read as a GraphQL refusal.
    pub(super) fn saw_stderr_line(&self, line: &[u8], tail: &[u8]) {
        let Some(pending) = &self.pending else {
            return;
        };
        let (refusal, status) = read_stderr_line(line, tail);
        if refusal.is_none() && status.is_none() {
            return;
        }
        if let Some(pending) = pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            let message = String::from_utf8_lossy(line);
            let diagnostic = is_diagnostic(&message).then(|| {
                let clean = scrub(
                    &message,
                    &pending.args,
                    line.len() == super::STDERR_LINE_KEPT,
                );
                clean
                    .get(..clean.floor_char_boundary(DIAGNOSTIC_MAX))
                    .unwrap_or_default()
                    .to_owned()
            });
            if let Some(refusal) = refusal
                && (pending.refusal.is_none()
                    || pending.refusal == Some(Refusal::Unknown) && refusal != Refusal::Unknown
                    || pending.http_status.is_none() && status.is_some())
            {
                pending.refusal = Some(refusal);
                pending.refusal_is_graphql_diagnostic = diagnostic.is_some()
                    && (message.starts_with("GraphQL: ") || message.contains(": GraphQL: "));
                if let Some(diagnostic) = diagnostic {
                    pending.refusal_stderr = Some(diagnostic);
                }
            } else if pending.refusal_stderr.is_none() {
                pending.refusal_stderr = diagnostic;
            }
            pending.http_status = pending.http_status.or(status);
        }
    }

    /// Keep the HTTP response separately from the diagnostic gh derives from it.
    pub(super) fn saw_response(&self, mut head: ResponseHead, body: &[u8], body_bytes: usize) {
        let Some(pending) = &self.pending else {
            return;
        };
        if let Some(pending) = pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            let graphql = super::api_endpoint(&pending.args)
                .is_some_and(|endpoint| endpoint.trim_start_matches('/') == "graphql");
            if head.status >= 400 || head.status == 200 && graphql {
                let json = (body_bytes == body.len() && body_bytes <= JSON_PARSE_MAX)
                    .then(|| serde_json::from_slice::<Value>(body).ok())
                    .flatten();
                let body_limit = json
                    .as_ref()
                    .and_then(|json| classify_response_body(json, head.status, graphql));
                let body = json.as_ref().and_then(|json| {
                    let preferred_error = body_limit.as_ref().and_then(|limit| limit.graphql_error);
                    body_fields(json, graphql, preferred_error, &pending.args)
                });
                for (name, value) in &mut head.rate_limit_headers {
                    // A valid count or standard resource name can also appear in argv.
                    let public_counter = if *name == "x-ratelimit-resource" {
                        matches!(
                            value.as_str(),
                            "core" | "graphql" | "search" | "code_search"
                        )
                    } else {
                        value.bytes().all(|byte| byte.is_ascii_digit())
                    };
                    let args = if public_counter {
                        &[]
                    } else {
                        pending.args.as_slice()
                    };
                    *value = scrub(value, args, false);
                }
                pending.response = Some(Response {
                    head,
                    body,
                    body_bytes,
                    body_limit: body_limit.map(|limit| limit.kind),
                });
            }
        }
    }

    /// Append the call's one line, with the exit code knives exits with,
    /// unless a signal's record was written first. The write holds the
    /// record's lock, so a signal thread that wakes meanwhile waits for the
    /// line rather than end the process before it is out. When a caught signal
    /// was delivered, as when it reached knives and gh together, the call then
    /// ends by that signal ([`end_by_signal`]), as it did before knives kept a
    /// record.
    pub(super) fn finish(&self, exit_code: i32) {
        let Some(pending) = self.pending.as_deref() else {
            return;
        };
        {
            let mut held = pending.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(record) = held.take() {
                record.write(exit_code);
            }
        }
        if let Ok(signal @ 1..) = i32::try_from(self.signalled.load(Ordering::SeqCst)) {
            end_by_signal(pending, signal);
        }
    }
}

/// Writes the call's record when SIGTERM, SIGINT or SIGHUP ends knives before
/// the call ends, then dies by that signal, as knives did before: the record
/// takes the shell's code for it, 128 + the signal. The calls a caller's
/// timeout stops this way, a `gh run watch` above all, are the ones that run
/// longest and spend the most. SIGKILL cannot be caught, so a call it ends
/// has no record.
///
/// Each signal's handler stores it in `signalled` at delivery, and the thread
/// holds the record's lock from its wakeup until the signal ends the process:
/// a signal sent to the whole process group also ends gh, and the main
/// thread's [`Call::finish`] then ends the process by the signal too, rather
/// than exit with a code of its own. A signal the process started with
/// ignored (a `nohup` or a background job's) is left ignored, by knives and by
/// the gh it execs, as before: a caught signal would reach gh at its default
/// action. When which signals are ignored cannot be read, none is caught. The
/// thread registers the handlers and this returns once they are in place, so
/// a signal after it is recorded, and a thread that cannot start leaves every
/// signal as it was.
fn record_on_signal(pending: Arc<Mutex<Option<Pending>>>, signalled: Arc<AtomicUsize>) {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let Some(ignored) = ignored_signals() else {
        return;
    };
    let caught: Vec<i32> = [SIGTERM, SIGINT, SIGHUP]
        .into_iter()
        .filter(|signal| {
            u32::try_from(*signal - 1)
                .ok()
                .and_then(|bit| 1_u64.checked_shl(bit))
                .is_some_and(|bit| ignored & bit == 0)
        })
        .collect();
    if caught.is_empty() {
        return;
    }
    let (ready, registered) = mpsc::sync_channel(0);
    let spawned = std::thread::Builder::new()
        .name("gh-call-signal".to_owned())
        .spawn(move || {
            let Ok(mut signals) = signal_hook::iterator::Signals::new(&caught) else {
                return;
            };
            for &signal in &caught {
                if let Ok(value) = usize::try_from(signal) {
                    let _ =
                        signal_hook::flag::register_usize(signal, Arc::clone(&signalled), value);
                }
            }
            let _ = ready.send(());
            let Some(signal) = signals.forever().next() else {
                return;
            };
            end_by_signal(&pending, signal);
        });
    if spawned.is_ok() {
        let _ = registered.recv();
    }
}

/// Writes the record unless the call wrote it, then ends the process by
/// `signal`, holding the record's lock throughout: the main thread's
/// [`Call::finish`] waits on it rather than exit with a code of its own.
#[expect(
    clippy::significant_drop_tightening,
    reason = "the lock is held until the signal ends the process"
)]
fn end_by_signal(pending: &Mutex<Option<Pending>>, signal: i32) -> ! {
    let mut held = pending.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(pending) = held.take() {
        pending.write(128 + signal);
    }
    let _ = signal_hook::low_level::emulate_default_handler(signal);
    std::process::exit(128 + signal);
}

/// The signals this process ignores, as the `SigIgn` mask of
/// `/proc/self/status` gives them (bit n-1 for signal n); None when it cannot
/// be read.
fn ignored_signals() -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| {
            let mask = line.strip_prefix("SigIgn:")?.trim();
            u64::from_str_radix(mask, 16).ok()
        })
}

impl Pending {
    /// Append this call's one line, with `exit_code`.
    fn write(&self, exit_code: i32) {
        let box_name = box_name();
        let (at, command, words) = command_and_words(&self.args);
        // From the subcommand on, as the `gh api` readers read a call.
        let call = self.args.get(at..).unwrap_or_default();
        let api = command.as_deref() == Some("api");
        let failed = exit_code != 0;
        let response = self.response.as_ref().filter(|_| failed);
        let typed_graphql = failed
            && !api
            && response.is_none()
            && self.http_status.is_none()
            && self.refusal_is_graphql_diagnostic;
        let record = Record {
            time: self.started.to_string(),
            session_id: session_id(),
            box_name: &box_name,
            command,
            args: words,
            method: if api { api_method(call) } else { None },
            path: if api {
                super::api_endpoint(call).and_then(kept)
            } else {
                None
            },
            profile: self.profile.as_deref(),
            owner: self.owner.as_deref(),
            token: self.token,
            exit_code,
            // gh echoes text a person wrote, such as an issue title, to
            // stderr on success, so only a failed call is read as refused.
            refusal: response
                .map_or(self.refusal, |response| response.refusal(self.refusal))
                .filter(|_| failed),
            http_status: response
                .map(|response| response.head.status)
                .or(self.http_status)
                .filter(|_| failed),
            response_body: response.and_then(|response| response.body.as_deref()),
            response_body_bytes: response
                .filter(|response| response.body.is_none())
                .map(|response| response.body_bytes),
            rate_limit_headers: response
                .map(|response| RateLimitHeaders::Captured(&response.head.rate_limit_headers))
                .or_else(|| typed_graphql.then_some(RateLimitHeaders::Unavailable)),
            rate_limit_resource: typed_graphql.then_some("graphql"),
            response_headers_unavailable_reason: typed_graphql
                .then_some("gh typed command exposes no response headers"),
            response_headers_truncated: response
                .and_then(|response| response.head.truncated.then_some(true)),
            refusal_stderr: self.refusal_stderr.as_deref().filter(|_| failed),
        };
        let Ok(mut line) = serde_json::to_vec(&record) else {
            return;
        };
        line.push(b'\n');
        let day = self.started.strftime("%Y-%m-%d").to_string();
        if let Some(dir) = log_dir() {
            let _ = append(&dir.join(day), &format!("{box_name}.jsonl"), &line);
        }
    }
}

/// gh writes plain diagnostics and diagnostics wrapped by a command.
fn is_diagnostic(text: &str) -> bool {
    [": HTTP ", ": GraphQL: "].into_iter().any(|marker| {
        text.split_once(marker).is_some_and(|(prefix, _)| {
            !prefix.is_empty() && prefix.len() <= 128 && !prefix.contains(['{', '"', '<', '>'])
        })
    }) || ["gh: ", "GraphQL: ", "HTTP "]
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

/// What one line gh wrote to its stderr says of GitHub's answer: the kind of
/// rate limit it refused the call for, and the HTTP status the line names.
/// gh 2.106 writes `gh: <message> (HTTP <status>)` for `gh api`, or
/// `gh: HTTP <status>` when the body carries no message; `HTTP <status>:
/// <message> (<url>)` for its other commands, or `HTTP <status> (<url>)`
/// with no message; and `GraphQL: <message>` or `gh: <message>` with no
/// status for a GraphQL error GitHub answered with HTTP 200. The message is
/// GitHub's own: "You have exceeded a secondary rate limit", "You have
/// triggered an abuse detection mechanism", or "API rate limit exceeded" /
/// "API rate limit already exceeded for installation ID <n>" (for user ID, or
/// address). A bare phrase in arbitrary output can be an echoed label.
fn read_stderr_line(line: &[u8], tail: &[u8]) -> (Option<Refusal>, Option<u16>) {
    let text = String::from_utf8_lossy(line).to_ascii_lowercase();
    let status = http_status(&text)
        .or_else(|| http_status(&String::from_utf8_lossy(tail).to_ascii_lowercase()));
    let named =
        if matches!(status, None | Some(200)) && is_diagnostic(&String::from_utf8_lossy(line)) {
            let graphql = text
                .strip_prefix("graphql: ")
                .or_else(|| text.split_once(": graphql: ").map(|(_, message)| message));
            graphql.map_or_else(
                || text.strip_prefix("gh: ").and_then(named_graphql_limit),
                |messages| {
                    // go-gh joins the messages with a comma and a space.
                    messages
                        .split(", ")
                        .filter_map(named_graphql_limit)
                        .min_by_key(|kind| *kind != Refusal::Secondary)
                },
            )
        } else {
            None
        };
    (named.or_else(|| classify_limit(&text, status)), status)
}

fn named_graphql_limit(message: &str) -> Option<Refusal> {
    if [
        "you have exceeded a secondary rate limit",
        "you have exceeded a secondary rate-limit",
        "you have triggered an abuse detection mechanism",
    ]
    .iter()
    .any(|prefix| message.starts_with(prefix))
    {
        Some(Refusal::Secondary)
    } else if [
        "api rate limit exceeded",
        "api rate limit already exceeded",
        "you have exceeded a primary rate limit",
        "you have exceeded the primary rate limit",
        "you have exceeded your primary rate limit",
        "you have exceeded the rate limit",
        "you have exceeded your rate limit",
    ]
    .iter()
    .any(|prefix| message.starts_with(prefix))
    {
        Some(Refusal::Primary)
    } else {
        None
    }
}

fn classify_limit(text: &str, status: Option<u16>) -> Option<Refusal> {
    if matches!(status, Some(403 | 429))
        && [
            "secondary rate limit",
            "secondary rate-limit",
            "abuse detection mechanism",
        ]
        .iter()
        .any(|phrase| text.contains(phrase))
    {
        Some(Refusal::Secondary)
    } else if text.contains("api rate limit exceeded")
        || text.contains("api rate limit already exceeded")
    {
        match status {
            Some(403 | 429) => Some(Refusal::Primary),
            None | Some(200) => Some(Refusal::Graphql),
            _ => None,
        }
    } else if status == Some(429) || status == Some(403) && text.contains("rate limit") {
        Some(Refusal::Unknown)
    } else {
        None
    }
}

/// The first HTTP status `text` names as gh writes one: `HTTP <nnn>` followed
/// by `)`, `:`, ` (` or the end of the line, so a status echoed in other words
/// is no status.
fn http_status(text: &str) -> Option<u16> {
    text.match_indices("http ").find_map(|(at, _)| {
        let rest = text.get(at + 5..)?;
        let digits = rest.get(..3)?;
        let after = rest.get(3..)?.trim_end_matches(['\n', '\r']);
        (digits.bytes().all(|b| b.is_ascii_digit())
            && (after.is_empty() || [")", ":", " ("].iter().any(|end| after.starts_with(end))))
        .then(|| digits.parse().ok())
        .flatten()
    })
}

/// Whether this call is an agent's: a marker of [`AGENT_MARKERS`] is set, or
/// git's config carries the gh-app routing include ([`ROUTING_INCLUDE`]).
pub(super) fn agent_context() -> bool {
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
/// (`$XDG_RUNTIME_DIR/agentbox-session`, `session=<id>`), else the session of
/// omp's transcript (`PI_SESSION_FILE`), which omp's eval kernel carries in
/// place of the others: the id in its name (`<stamp>_<id>.jsonl`), or, for a
/// subagent's transcript at any depth (`<stamp>_<id>/<name>/…/<name>.jsonl`),
/// in the name of the nearest directory above it that carries one.
fn session_id() -> Option<String> {
    let set = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
    let id_after_stamp = |name: &str| {
        name.rsplit_once('_')
            .map(|(_, id)| id)
            .filter(|id| id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
            .map(str::to_owned)
    };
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
            id_after_stamp(file.file_stem()?.to_str()?).or_else(|| {
                file.ancestors()
                    .skip(1)
                    .find_map(|dir| id_after_stamp(dir.file_name()?.to_str()?))
            })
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
/// disk, the host's durable disk, then the state home), or None where none of
/// them is set. A relative value is ignored, as the XDG base directory
/// specification says. The host's durable disk is `/mnt/durable/$USER`, the
/// directory the agent box launcher binds into every box as
/// `AGENTBOX_DURABLE`; a box with none has `AGENTBOX_DURABLE=none`, which
/// skips it.
fn log_dir() -> Option<PathBuf> {
    let absolute = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    if let Some(dir) = absolute(LOG_DIR_ENV) {
        return Some(dir);
    }
    if let Some(durable) = absolute("AGENTBOX_DURABLE") {
        return Some(durable.join("knives").join("gh-calls"));
    }
    let host_durable = std::env::var_os("AGENTBOX_DURABLE")
        .is_none()
        .then(|| std::env::var_os("USER"))
        .flatten()
        .filter(|user| !user.is_empty())
        .map(|user| Path::new("/mnt/durable").join(user))
        .filter(|dir| dir.is_dir());
    if let Some(durable) = host_durable {
        return Some(durable.join("knives").join("gh-calls"));
    }
    let state = absolute("XDG_STATE_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local").join("state")))?;
    Some(state.join("knives").join("gh-calls"))
}

/// `line` appended to `dir/name` in one write, making the directory. The file
/// opens without waiting, and only a regular file takes the line: a FIFO with
/// no reader at that path would otherwise hold knives after gh has ended.
fn append(dir: &Path, name: &str, line: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
        .open(dir.join(name))?;
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    file.write_all(line)
}

/// Where gh's subcommand stands in `args`, the subcommand, and the words after
/// it that a record keeps. Ahead of the subcommand gh reads every flag but
/// `--help` and `--version` as taking a value (`-h` too: `gh -h x pr list`), the next word unless the
/// flag carries it (`--repo=x`, `-Rx`), so those words are passed over: `gh -R
/// acme/widgets pr view 5` is `pr` with `view 5`, and `gh -f a=b api x` is
/// `api`. After it come at most two words, up to the first flag, since a
/// flag's value can be a body, and up to the first word [`kept`] refuses; one
/// alone for `gh search`, whose second word is the query.
fn command_and_words(args: &[String]) -> (usize, Option<Cow<'_, str>>, Vec<Cow<'_, str>>) {
    let words = super::before_terminator(args);
    let mut index = 0;
    while let Some(word) = words.get(index) {
        if !word.starts_with('-') {
            break;
        }
        let carries_value = word.contains('=') || (!word.starts_with("--") && word.len() > 2);
        let bare = matches!(word.as_str(), "--help" | "--version");
        index += if carries_value || bare { 1 } else { 2 };
    }
    let Some(command) = words.get(index) else {
        return (index, None, Vec::new());
    };
    let keep = if command == "search" { 1 } else { 2 };
    let kept_words = words
        .get(index + 1..)
        .unwrap_or_default()
        .iter()
        .take_while(|word| !word.starts_with('-'))
        .map_while(|word| kept(word))
        .take(keep)
        .collect();
    (index, kept(command), kept_words)
}

/// The prefixes of GitHub's tokens: an App installation's, an OAuth app's, a
/// user-to-server, a refresh and a personal one, classic and fine-grained.
const TOKEN_PREFIXES: &[&str] = &["ghs_", "gho_", "ghu_", "ghr_", "ghp_", "github_pat_"];

/// `word` as a record keeps it ([`clean`]), or None for a word a record never
/// holds: free text (whitespace or a control character: a title, a body, a
/// search's terms) and anything holding a GitHub token's prefix.
fn kept(word: &str) -> Option<Cow<'_, str>> {
    let free_text = word.chars().any(|c| c.is_whitespace() || c.is_control());
    let decoded = word.contains('%').then(|| decode_ascii_escapes(word).0);
    let token = TOKEN_PREFIXES
        .iter()
        .any(|prefix| decoded.as_deref().unwrap_or(word).contains(prefix));
    (!free_text && !token).then(|| clean(word))
}

/// `word` without its query string, which can hold search terms, and without
/// the user and password ahead of a URL's host (`https://user:token@host/…`,
/// or `user:token@host/…` with no scheme), cut to [`ARGUMENT_MAX`] bytes.
fn clean(word: &str) -> Cow<'_, str> {
    let word = word.split_once('?').map_or(word, |(path, _)| path);
    let (scheme, rest) = word
        .split_once("://")
        .map_or((None, word), |(scheme, rest)| (Some(scheme), rest));
    let authority = rest.split('/').next().unwrap_or_default();
    let user = authority
        .rfind('@')
        .filter(|&at| scheme.is_some() || authority.get(..at).is_some_and(|u| u.contains(':')));
    user.map_or_else(
        || Cow::Borrowed(truncate(word)),
        |at| {
            let host_on = rest.get(at + 1..).unwrap_or_default();
            let cleaned = scheme.map_or_else(|| host_on.to_owned(), |s| format!("{s}://{host_on}"));
            Cow::Owned(truncate(&cleaned).to_owned())
        },
    )
}

/// `word`, cut to at most [`ARGUMENT_MAX`] bytes on a character boundary.
fn truncate(word: &str) -> &str {
    let mut end = word.len().min(ARGUMENT_MAX);
    while !word.is_char_boundary(end) {
        end -= 1;
    }
    word.get(..end).unwrap_or_default()
}

/// The HTTP method a `gh api` call asks for, `args` from `api` on: its last
/// `-X`/`--method`, in upper case, else POST when it adds a parameter, else
/// GET, as gh decides; None for a named method a record keeps no word of
/// ([`kept`]).
fn api_method(args: &[String]) -> Option<String> {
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
        || Some(if parameters { "POST" } else { "GET" }.to_owned()),
        |method| kept(&method).map(|method| method.to_ascii_uppercase()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|&word| word.to_owned()).collect()
    }

    #[test]
    fn a_stderr_line_names_the_refusal_kind_and_the_status() {
        for (line, refusal, status) in [
            (
                "gh: API rate limit exceeded for user ID 1. (HTTP 403)",
                Some(Refusal::Primary),
                Some(403),
            ),
            (
                "HTTP 429: API rate limit exceeded for 10.0.0.1. (https://forge.example/x)",
                Some(Refusal::Primary),
                Some(429),
            ),
            (
                "gh: You have exceeded a Secondary Rate Limit. (HTTP 403)",
                Some(Refusal::Secondary),
                Some(403),
            ),
            (
                "HTTP 429: Too Many Requests (https://x)",
                Some(Refusal::Unknown),
                Some(429),
            ),
            (
                "GraphQL: API rate limit already exceeded for installation ID 2.",
                Some(Refusal::Primary),
                None,
            ),
            ("gh: Not Found (HTTP 404)", None, Some(404)),
            ("gh: HTTP 429", Some(Refusal::Unknown), Some(429)),
            ("gh: HTTP 502", None, Some(502)),
            (
                "could not add label: 'HTTP 429 retry' not found",
                None,
                None,
            ),
            (
                "HTTP 429 (https://forge.example/repos/a/b)",
                Some(Refusal::Unknown),
                Some(429),
            ),
            (
                "could not add label: 'secondary rate limit' not found",
                None,
                None,
            ),
            ("HTTP 2: not a status", None, None),
            ("see the HTTP 4031) docs", None, None),
            ("", None, None),
        ] {
            assert_eq!(
                read_stderr_line(line.as_bytes(), b""),
                (refusal, status),
                "{line}"
            );
        }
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
            assert_eq!(
                api_method(&words(args)).as_deref(),
                Some(method),
                "{args:?}"
            );
        }
        // A named method a record keeps no word of: free text or a token.
        assert_eq!(api_method(&words(&["api", "-X", "a b", "x"])), None);
        assert_eq!(api_method(&words(&["api", "-X", "ghp_x", "x"])), None);
    }

    #[test]
    fn the_kept_words_pass_leading_flags_stop_at_a_flag_or_free_text_and_keep_two() {
        for (args, command, expected) in [
            (
                &["pr", "view", "12", "--json", "title"][..],
                Some("pr"),
                &["view", "12"][..],
            ),
            (
                &["-R", "a/b", "pr", "view", "5"],
                Some("pr"),
                &["view", "5"],
            ),
            (
                &["pr", "comment", "--body", "secret", "12"],
                Some("pr"),
                &["comment"],
            ),
            (&["issue", "list", "-R", "a/b"], Some("issue"), &["list"]),
            (
                &["api", "graphql", "-f", "query=x"],
                Some("api"),
                &["graphql"],
            ),
            (&["search", "issues", "a", "b"], Some("search"), &["issues"]),
            (
                &["agent-task", "create", "Fix the private bug"],
                Some("agent-task"),
                &["create"],
            ),
            (
                &["secret", "set", "ghp_personaltoken"],
                Some("secret"),
                &["set"],
            ),
            (&["status"], Some("status"), &[]),
            (&["--version"], None, &[]),
            // gh reads a flag ahead of the subcommand as taking a value.
            (&["-f", "password=hunter2", "api", "x"], Some("api"), &["x"]),
            (
                &["-t", "Fixit", "issue", "create"],
                Some("issue"),
                &["create"],
            ),
            (&["--repo=a/b", "pr", "list"], Some("pr"), &["list"]),
            (&["-Ra/b", "pr", "list"], Some("pr"), &["list"]),
            (&["--help", "pr"], Some("pr"), &[]),
            // gh reads -h ahead of the subcommand as taking a value too.
            (
                &["-h", "Fixit", "issue", "create"],
                Some("issue"),
                &["create"],
            ),
        ] {
            let owned = words(args);
            let (_, got_command, got) = command_and_words(&owned);
            assert_eq!(got_command.as_deref(), command, "{args:?}");
            assert_eq!(got, expected, "{args:?}");
        }
    }

    #[test]
    fn an_argument_is_cut_on_a_character_boundary() {
        // A three-byte character: byte 200 falls inside the 67th.
        let long = "€".repeat(ARGUMENT_MAX);
        let cut = truncate(&long);
        assert_eq!(cut.len(), 198);
        assert!(long.starts_with(cut));
    }

    #[test]
    fn a_word_loses_its_query_and_a_urls_user_and_password() {
        for (word, expected) in [
            ("search/issues?q=secret", "search/issues"),
            ("repos/a/b/pulls", "repos/a/b/pulls"),
            (
                // Split so that no added line reads as a URL with a password.
                concat!(
                    "https://x-access-token:",
                    "placeholder",
                    "@forge.example/a/b"
                ),
                "https://forge.example/a/b",
            ),
            (
                "https://user@api.forge.example/repos/a/b",
                "https://api.forge.example/repos/a/b",
            ),
            ("user:token@forge.example/a/b", "forge.example/a/b"),
            ("git@forge.example:a/b", "git@forge.example:a/b"),
        ] {
            assert_eq!(clean(word), expected, "{word}");
        }
    }
}
