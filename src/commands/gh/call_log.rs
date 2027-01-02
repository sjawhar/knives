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
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};

use serde::Serialize;
use serde_json::Value;

use super::api_response::{HEADER_VALUE_MAX, JSON_PARSE_MAX, ResponseHead};
use super::debug_trace::{self, Mode, Traced};
use super::receipt_auth::{Auth, url_host};
use super::receipt_text::{
    DIAGNOSTIC_MAX, Echoes, body_fields, credential_forms, decode_ascii_escapes,
    graphql_rate_limited, scrub,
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

/// The flags of `gh api` that add a field, which make gh's default method
/// POST (gh 2.106.1 `pkg/cmd/api/api.go`: fields, or an `--input` file,
/// with no method flag).
const API_FIELD_FLAGS: &[&str] = &["-f", "--raw-field", "-F", "--field"];

/// The variables gh reads a credential from (gh 2.98 `gh help environment`).
const CREDENTIAL_VARIABLES: &[&str] = &[
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// How the token gh ran with came to it.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum TokenSource {
    /// An App installation token (`ghs_`) the profile's `gh-app-token`
    /// helper minted: the call spends that installation's budget. The
    /// read-only token the helper answers a public read with, for an owner
    /// the App does not cover, is one too: it is narrowed to a public
    /// repository of an owner the App covers, and spends the budget of that
    /// owner's installation, not of the record's `owner`.
    Installation,
    /// Another token that helper answered with: the fallback secret (a
    /// personal access token) of a profile that names one, for an owner the
    /// App is not installed on.
    Fallback,
    /// A token from the environment gh inherited.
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
    /// A refusal whose limit the receipt cannot name: HTTP 429 without one,
    /// or gh's stderr naming one with no response of GitHub's to confirm it.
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
    profile: Option<Cow<'a, str>>,
    owner: Option<Cow<'a, str>>,
    token: TokenSource,
    token_source: &'static str,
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
    /// The caller's word order, when command and alias parsing changed it.
    original_args: Option<Vec<String>>,
    profile: Option<String>,
    owner: Option<String>,
    token: TokenSource,
    token_source: &'static str,
    /// Whether gh sends a token knives exports as `GH_TOKEN`.
    reads_gh_token: bool,
    credentials: Credentials,
    refusal: Option<Refusal>,
    http_status: Option<u16>,
    response: Option<Response>,
    refusal_stderr: Option<String>,
    refusal_is_graphql_diagnostic: bool,
    trace: Mode,
    /// Why gh's trace gave no response, when it gave none.
    trace_gap: Option<&'static str>,
}

impl Pending {
    fn echoes(&self) -> Echoes<'_> {
        Echoes {
            args: &self.args,
            credentials: &self.credentials.0,
        }
    }

    fn labels(&self) -> (usize, Option<Cow<'_, str>>, Vec<Cow<'_, str>>) {
        command_and_words(
            &self.args,
            self.original_args.as_deref(),
            &self.credentials.0,
        )
    }
}

/// The values of the credentials gh could send this call: the variables gh
/// reads and the token knives minted. A receipt removes each wherever it
/// appears, whatever its shape; nothing writes or prints them.
#[derive(Default)]
struct Credentials(Vec<String>);

impl std::fmt::Debug for Credentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Credentials({} values)", self.0.len())
    }
}

impl Credentials {
    fn from_environment() -> Self {
        Self(
            CREDENTIAL_VARIABLES
                .iter()
                .filter_map(std::env::var_os)
                .map(|value| value.to_string_lossy().into_owned())
                .filter(|value| !value.is_empty())
                .collect(),
        )
    }
}

#[derive(Debug)]
struct Response {
    head: ResponseHead,
    body: Option<String>,
    body_bytes: usize,
    /// The body parsed as JSON, so it says whether it names a limit.
    body_read: bool,
    body_limit: Option<Refusal>,
}

impl Response {
    /// The limit GitHub's answer names: in its body, else by its headers. A
    /// body that names none outranks gh's stderr, which gh writes from that
    /// same body; gh's stderr counts only when the body could not be read.
    fn refusal(&self, stderr: Option<Refusal>) -> Option<Refusal> {
        let body = self.body_limit;
        if let Some(kind) = body.filter(|kind| *kind != Refusal::Unknown) {
            return Some(kind);
        }
        let headers = &self.head.rate_limit_headers;
        match self.head.status {
            403 | 429 if headers.contains_key("retry-after") => Some(Refusal::Secondary),
            403 | 429
                if headers
                    .get("x-ratelimit-remaining")
                    .is_some_and(|value| value == "0") =>
            {
                Some(Refusal::Primary)
            }
            _ => body.or_else(|| stderr.filter(|_| !self.body_read)),
        }
    }

    /// Whether GitHub's answer refused the call for a limit.
    fn refuses(&self) -> bool {
        self.refusal(None).is_some()
    }
}

/// GitHub's answer to a call's request: its head, the body as far as knives
/// read it, the body's full length, and whether it answered a GraphQL query.
struct Answer<'a> {
    head: ResponseHead,
    body: &'a [u8],
    body_bytes: usize,
    graphql: bool,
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
    classify_limit(&message.to_ascii_lowercase(), status).map(|kind| BodyRefusal {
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
    /// How gh's stderr carries its trace ([`Call::trace`]).
    trace: OnceLock<Mode>,
    /// The signal delivered to knives, which the signal handler itself stores
    /// at delivery; 0 for none.
    signalled: Arc<AtomicUsize>,
}

impl Call {
    /// The record of a call with these arguments, started now; one that
    /// writes nothing outside an agent context ([`agent_context`]).
    pub(super) fn start(args: &[String], words: &[String]) -> Self {
        Self::start_inner(args, words, true, None)
    }

    /// The forge can use this inside a process running many gh children.
    pub(super) fn start_direct(repo: &Path, args: &[&str]) -> Self {
        let args: Vec<_> = args.iter().map(|word| (*word).to_owned()).collect();
        Self::start_inner(&args, &args, false, Some(repo))
    }

    fn start_inner(
        args: &[String],
        words: &[String],
        watch_signals: bool,
        cwd: Option<&Path>,
    ) -> Self {
        let signalled = Arc::new(AtomicUsize::new(0));
        if !agent_context() {
            return Self {
                pending: None,
                trace: OnceLock::new(),
                signalled,
            };
        }
        let auth = Auth::for_args(args, cwd);
        let pending = Arc::new(Mutex::new(Some(Pending {
            started: jiff::Timestamp::now(),
            args: args.to_vec(),
            original_args: (args != words).then(|| words.to_vec()),
            profile: None,
            owner: None,
            token: token_kind(auth),
            token_source: auth.source(),
            reads_gh_token: auth.reads_gh_token(),
            credentials: Credentials::from_environment(),
            refusal: None,
            http_status: None,
            response: None,
            refusal_stderr: None,
            refusal_is_graphql_diagnostic: false,
            trace: Mode::Off,
            trace_gap: None,
        })));
        if watch_signals {
            record_on_signal(Arc::clone(&pending), Arc::clone(&signalled));
        }
        Self {
            pending: Some(pending),
            trace: OnceLock::new(),
            signalled,
        }
    }

    /// Decides once how this call reads gh's trace ([`debug_trace::mode`]):
    /// a call that keeps no record, or whose response gh's stdout shows
    /// (`captured`), reads none.
    pub(super) fn trace(&self, captured: bool) -> Mode {
        *self.trace.get_or_init(|| {
            let Some(pending) = self.pending.as_deref().filter(|_| !captured) else {
                return Mode::Off;
            };
            pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut()
                .map_or(Mode::Off, |pending| {
                    let (_, command, _) = pending.labels();
                    let mode = debug_trace::mode(command.as_deref(), &pending.args);
                    pending.trace = mode;
                    mode
                })
        })
    }

    /// The mode [`Call::trace`] decided, or [`Mode::Off`] before it.
    pub(super) fn trace_mode(&self) -> Mode {
        self.trace.get().copied().unwrap_or_default()
    }

    /// What gh's trace showed of this call's last request. Each run of a
    /// watch replaces the last one's, unless that one refused the call.
    pub(super) fn saw_trace(&self, traced: Traced) {
        match traced {
            Traced::Response {
                head,
                body,
                graphql,
            } => {
                let body = body.unwrap_or_default();
                self.keep_response(Answer {
                    head,
                    body: &body,
                    body_bytes: body.len(),
                    graphql,
                });
            }
            Traced::Unreadable(reason) => self.with_pending(|pending| {
                if !pending.response.as_ref().is_some_and(Response::refuses) {
                    pending.response = None;
                }
                pending.trace_gap = Some(reason);
            }),
        }
    }

    fn with_pending(&self, change: impl FnOnce(&mut Pending)) {
        let Some(pending) = &self.pending else {
            return;
        };
        if let Some(pending) = pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            change(pending);
        }
    }

    /// The call runs with `token`, which the `profile` helper minted for
    /// `owner` and knives exports as `GH_TOKEN`. Only whether it is an
    /// installation token is kept; the value is kept only to remove it from
    /// the receipt. gh does not send that token with a header of the
    /// caller's or to an enterprise host, so such a call keeps its source.
    pub(super) fn minted(&self, profile: &str, owner: Option<&str>, token: &str) {
        let Some(pending) = &self.pending else {
            return;
        };
        if let Some(pending) = pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            pending.credentials.0.push(token.to_owned());
            if !pending.reads_gh_token {
                return;
            }
            pending.profile = Some(profile.to_owned());
            pending.owner = owner.map(str::to_owned);
            pending.token_source = "GH_TOKEN";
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
            let suffix = String::from_utf8_lossy(tail);
            let request_url = status
                .filter(|_| message.starts_with("HTTP ") || message.contains(": HTTP "))
                .and_then(|_| diagnostic_url(&suffix).or_else(|| diagnostic_url(&message)));
            if pending.token_source != "authorization_header"
                && let Some(host) = request_url.and_then(url_host)
            {
                let auth = Auth::for_host(host);
                if pending.profile.is_none()
                    || matches!(
                        auth,
                        Auth::Config { enterprise: true }
                            | Auth::Environment("GH_ENTERPRISE_TOKEN" | "GITHUB_ENTERPRISE_TOKEN")
                    )
                {
                    pending.profile = None;
                    pending.owner = None;
                    pending.token = token_kind(auth);
                    pending.token_source = auth.source();
                }
            }
            let diagnostic = is_diagnostic(&message).then(|| {
                let clean = scrub(
                    &message,
                    pending.echoes(),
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
                    && (message.starts_with("GraphQL: ")
                        || message.contains(": GraphQL: ")
                        || request_url.is_some_and(|url| {
                            url.split(['?', '#'])
                                .next()
                                .is_some_and(|path| path.ends_with("/graphql"))
                        }));
                if let Some(diagnostic) = diagnostic {
                    pending.refusal_stderr = Some(diagnostic);
                }
            } else if pending.refusal_stderr.is_none() {
                pending.refusal_stderr = diagnostic;
            }
            pending.http_status = pending.http_status.or(status);
        }
    }

    /// Keep the `gh api` response separately from the diagnostic gh derives
    /// from it.
    pub(super) fn saw_response(&self, head: ResponseHead, body: &[u8], body_bytes: usize) {
        let graphql = self.pending.as_deref().is_some_and(|pending| {
            pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .and_then(|pending| super::api_endpoint(&pending.args))
                .is_some_and(|endpoint| endpoint.trim_start_matches('/') == "graphql")
        });
        self.keep_response(Answer {
            head,
            body,
            body_bytes,
            graphql,
        });
    }

    /// Keep a refused response: its status, the rate headers with their
    /// values scrubbed, and the body's selected fields. The record holds the
    /// first answer that refused the call for a limit, which is the evidence
    /// the record exists for; until one does, it holds the last request's
    /// answer, so one that refused nothing clears an earlier.
    fn keep_response(&self, answer: Answer<'_>) {
        let Answer {
            mut head,
            body,
            body_bytes,
            graphql,
        } = answer;
        self.with_pending(|pending| {
            if pending.response.as_ref().is_some_and(Response::refuses) {
                return;
            }
            pending.trace_gap = None;
            pending.response = None;
            if head.status >= 400 || head.status == 200 && graphql {
                let json = (body_bytes == body.len() && body_bytes <= JSON_PARSE_MAX)
                    .then(|| serde_json::from_slice::<Value>(body).ok())
                    .flatten();
                let body_limit = json
                    .as_ref()
                    .and_then(|json| classify_response_body(json, head.status, graphql));
                let body = json.as_ref().and_then(|json| {
                    let preferred_error = body_limit.as_ref().and_then(|limit| limit.graphql_error);
                    body_fields(json, graphql, preferred_error, pending.echoes())
                });
                let mut truncated = head.truncated;
                head.rate_limit_headers.retain(|name, value| {
                    // A valid count or standard resource name can also appear in argv.
                    let public_counter = if *name == "x-ratelimit-resource" {
                        matches!(
                            value.as_str(),
                            "core" | "graphql" | "search" | "code_search"
                        )
                    } else {
                        value.bytes().all(|byte| byte.is_ascii_digit())
                    };
                    let echoes = Echoes {
                        args: if public_counter { &[] } else { &pending.args },
                        credentials: &pending.credentials.0,
                    };
                    *value = scrub(value, echoes, false);
                    let kept = value.len() <= HEADER_VALUE_MAX;
                    truncated |= !kept;
                    kept
                });
                head.truncated = truncated;
                pending.response = Some(Response {
                    head,
                    body,
                    body_bytes,
                    body_read: json.is_some(),
                    body_limit: body_limit.map(|limit| limit.kind),
                });
            }
        });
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
        let credentials = &self.credentials.0;
        let (at, command, words) = self.labels();
        // From the command on, as the API readers read the call.
        let call = self.args.get(at..).unwrap_or_default();
        let api = command.as_deref() == Some("api");
        let failed = exit_code != 0;
        let response = self.response.as_ref().filter(|_| failed);
        // A refusal gh's stderr named, with no response of GitHub's to read.
        let unconfirmed = failed && response.is_none() && self.refusal.is_some();
        let typed_graphql = unconfirmed
            && (self.refusal_is_graphql_diagnostic
                || matches!(
                    super::command_words(&self.args),
                    Some(("pr", _, "list" | "ls"))
                ));
        let record = Record {
            time: self.started.to_string(),
            session_id: session_id(),
            box_name: &box_name,
            command,
            args: words,
            method: if api {
                api_method(call, credentials)
            } else {
                None
            },
            // gh sends no fragment, and one may hold a credential.
            path: if api {
                super::api_endpoint(call)
                    .map(|path| path.split_once('#').map_or(path, |(path, _)| path))
                    .and_then(|path| kept(path, credentials))
            } else {
                None
            },
            profile: self
                .profile
                .as_deref()
                .and_then(|profile| kept(profile, credentials)),
            owner: self
                .owner
                .as_deref()
                .and_then(|owner| kept(owner, credentials)),
            token: self.token,
            token_source: self.token_source,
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
                .or_else(|| unconfirmed.then_some(RateLimitHeaders::Unavailable)),
            rate_limit_resource: typed_graphql.then_some("graphql"),
            response_headers_unavailable_reason: unconfirmed.then(|| self.headers_gap(api)),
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

impl Pending {
    /// Why a refusal's record holds no response of GitHub's.
    const fn headers_gap(&self, api: bool) -> &'static str {
        match (self.trace_gap, self.trace) {
            (Some(reason), _) => reason,
            (None, Mode::Strip | Mode::Observe) => "gh's trace shows no response to this call",
            (None, Mode::Off) if api => "gh api printed no response knives could read",
            (None, Mode::Off) => "gh typed command exposes no response headers",
        }
    }
}

const fn token_kind(auth: Auth) -> TokenSource {
    match auth {
        Auth::Environment(_) => TokenSource::Inherited,
        Auth::Config { .. } | Auth::RequestHeader { .. } => TokenSource::None,
    }
}

/// go-gh HTTP errors end with the request URL in parentheses.
fn diagnostic_url(text: &str) -> Option<&str> {
    let (_, url) = text.trim_end().strip_suffix(')')?.rsplit_once(" (")?;
    (url.starts_with("https://") || url.starts_with("http://")).then_some(url)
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
///
/// A line that is not gh's diagnostic ([`is_diagnostic`]) names neither: an
/// echoed label can hold a refusal's words and a status alike.
///
/// A line with no status names no limit: go-gh joins the messages of all a
/// response's GraphQL errors with ", ", and a message can hold ", " too, so
/// the line cannot say which error, if any, a limit refused. Only GitHub's
/// response names it ([`Response::refusal`]).
fn read_stderr_line(line: &[u8], tail: &[u8]) -> (Option<Refusal>, Option<u16>) {
    if !is_diagnostic(&String::from_utf8_lossy(line)) {
        return (None, None);
    }
    let text = String::from_utf8_lossy(line).to_ascii_lowercase();
    let status = http_status(&text)
        .or_else(|| http_status(&String::from_utf8_lossy(tail).to_ascii_lowercase()));
    let refusal = match status {
        None | Some(200) => LIMIT_WORDS
            .iter()
            .any(|words| text.contains(words))
            .then_some(Refusal::Unknown),
        Some(status) => classify_limit(&text, status),
    };
    (refusal, status)
}

/// Words of GitHub's that name a rate limit, in lower case.
const LIMIT_WORDS: [&str; 8] = [
    "secondary rate limit",
    "secondary rate-limit",
    "abuse detection mechanism",
    "api rate limit exceeded",
    "api rate limit already exceeded",
    "primary rate limit",
    "exceeded the rate limit",
    "exceeded your rate limit",
];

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

fn classify_limit(text: &str, status: u16) -> Option<Refusal> {
    if matches!(status, 403 | 429)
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
        matches!(status, 403 | 429).then_some(Refusal::Primary)
    } else if status == 429 || status == 403 && text.contains("rate limit") {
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

/// The command's index in `args`, the command Cobra finds in the caller's
/// words, and up to two words after it. The `co` alias reads as `pr checkout`.
/// Stop at the first flag or word [`kept`] refuses. Keep only the subcommand
/// for `gh search`, whose next word is the query: the word Cobra finds as
/// the subcommand, also past a flag and its value (`search --owner o issues`),
/// when it is one of gh's search children ([`super::SEARCH_CHILDREN`]); any
/// other word there is query text gh fails on, and no label.
fn command_and_words<'a>(
    args: &'a [String],
    original_args: Option<&'a [String]>,
    credentials: &[String],
) -> (usize, Option<Cow<'a, str>>, Vec<Cow<'a, str>>) {
    let words = original_args.unwrap_or(args);
    let Some(index) = super::cobra_command_index(words, super::ROOT_BOOLEANS) else {
        return (0, None, Vec::new());
    };
    let Some(command) = words.get(index).map(String::as_str) else {
        return (0, None, Vec::new());
    };
    let (command, alias_word) = if command == "co" {
        ("pr", Some("checkout"))
    } else {
        (command, None)
    };
    let after = words.get(index + 1..).unwrap_or_default();
    let kept_words = if command == "search" {
        super::cobra_command_index(after, super::ROOT_BOOLEANS)
            .and_then(|at| after.get(at))
            .filter(|word| super::SEARCH_CHILDREN.contains(&word.as_str()))
            .and_then(|word| kept(word, credentials))
            .into_iter()
            .collect()
    } else {
        alias_word
            .into_iter()
            .chain(after.iter().map(String::as_str))
            .take_while(|word| !word.starts_with('-'))
            .map_while(|word| kept(word, credentials))
            .take(2)
            .collect()
    };
    // Where the command stands in `args`, the words knives read, which may
    // put it ahead of the caller's leading flags.
    let at = super::cobra_command_index(args, super::ROOT_BOOLEANS).unwrap_or(index);
    (at, kept(command, credentials), kept_words)
}

/// The prefixes of GitHub's tokens: an App installation's, an OAuth app's, a
/// user-to-server, a refresh and a personal one, classic and fine-grained.
const TOKEN_PREFIXES: &[&str] = &["ghs_", "gho_", "ghu_", "ghr_", "ghp_", "github_pat_"];

/// `word` as a record keeps it ([`clean`]), or None for a word a record never
/// holds: free text (whitespace or a control character: a title, a body, a
/// search's terms), anything holding a GitHub token's prefix in any case,
/// and anything holding the value of a credential gh could send
/// (`credentials`), as it is, percent-decoded or in base64.
fn kept<'a>(word: &'a str, credentials: &[String]) -> Option<Cow<'a, str>> {
    let free_text = word.chars().any(|c| c.is_whitespace() || c.is_control());
    let decoded = word.contains('%').then(|| decode_ascii_escapes(word).0);
    let plain = decoded.as_deref().unwrap_or(word);
    let lower = plain.to_ascii_lowercase();
    let token = TOKEN_PREFIXES.iter().any(|prefix| lower.contains(prefix));
    let credential = credentials
        .iter()
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .flat_map(credential_forms)
        .any(|form| word.contains(&form) || plain.contains(&form));
    (!free_text && !token && !credential).then(|| clean(word))
}

/// `word` without its query string, which can hold search terms, without a
/// URL's fragment, which gh never sends and which can hold a credential, and
/// without the user and password ahead of a URL's host
/// (`https://user:token@host/…`, or `user:token@host/…` with no scheme), cut
/// to [`ARGUMENT_MAX`] bytes.
fn clean(word: &str) -> Cow<'_, str> {
    let word = word.split_once('?').map_or(word, |(path, _)| path);
    let word = if word.contains("://") {
        word.split_once('#').map_or(word, |(url, _)| url)
    } else {
        word
    };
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

/// The HTTP method a `gh api` call asks for, `args` from `api` on, as gh
/// 2.106.1 decides it (`pkg/cmd/api/api.go`): its last `-X`/`--method`, in
/// upper case, an empty one being Go's empty method, GET; else POST when it
/// adds a field or names a non-empty input file (the last `--input` is the
/// one gh reads), else GET. None for a named method a record keeps no word
/// of ([`kept`]). Flags read as pflag reads them: a value letter in a
/// cluster of short flags takes the rest of the word, less a leading `=`
/// that something follows, or else the next word (`-iXPOST`, `-X=post`,
/// `-iX POST`); so `-X=` asks for the method `=`, which Go's client refuses
/// before any request.
fn api_method(args: &[String], credentials: &[String]) -> Option<String> {
    let words = super::before_terminator(args);
    let value_flags = super::API_VALUE_FLAGS.iter().copied();
    let mut method = None;
    let mut fields = false;
    let mut input = None;
    let mut index = 0;
    while let Some(word) = words.get(index) {
        index += 1;
        let Some((flag, attached)) = super::find_value_flag(&value_flags, word, true) else {
            continue;
        };
        let value = attached.map(str::to_owned).or_else(|| {
            let next = words.get(index).cloned();
            index += 1;
            next
        });
        match flag {
            "-X" | "--method" => method = value,
            "--input" => input = value,
            flag => fields |= API_FIELD_FLAGS.contains(&flag),
        }
    }
    let parameters = fields || input.is_some_and(|file| !file.is_empty());
    match method.as_deref() {
        None => Some(if parameters { "POST" } else { "GET" }.to_owned()),
        Some("") => Some("GET".to_owned()),
        Some(method) => kept(method, credentials).map(|method| method.to_ascii_uppercase()),
    }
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
                Some(Refusal::Unknown),
                None,
            ),
            (
                "GraphQL: Invalid label, API rate limit exceeded, for this query",
                Some(Refusal::Unknown),
                None,
            ),
            (
                "gh: You have exceeded a secondary rate limit.",
                Some(Refusal::Unknown),
                None,
            ),
            ("GraphQL: Could not resolve to a Repository.", None, None),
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
            (
                "label 'secondary rate limit (HTTP 403)' was not found",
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
            (&["api", "-X=delete", "repos/a/b"], "DELETE"),
            (&["api", "-iXPOST", "repos/a/b"], "POST"),
            (&["api", "-iX", "post", "repos/a/b"], "POST"),
            (&["api", "repos/a/b", "-iFx=1"], "POST"),
            (&["api", "--method=put", "repos/a/b", "-f", "x=1"], "PUT"),
            (&["api", "-X", "GET", "search/issues", "-f", "q=x"], "GET"),
            (&["api", "repos/a/b", "-H", "-f", "--jq", "-X"], "GET"),
            (&["api", "repos/a/b", "--", "-XPOST"], "GET"),
            (&["api", "-X=GET", "repos/a/b"], "GET"),
            // gh sends POST only for fields or a non-empty input file, and the
            // last `--input` is the one it reads; an explicit empty method is
            // Go's empty method, GET.
            (&["api", "--input=", "repos/a/b"], "GET"),
            (&["api", "--input", "", "repos/a/b"], "GET"),
            (
                &["api", "--input=decoy.json", "--input=", "repos/a/b"],
                "GET",
            ),
            (
                &["api", "--input=", "--input=body.json", "repos/a/b"],
                "POST",
            ),
            (&["api", "--method=", "repos/a/b"], "GET"),
            (&["api", "--method=", "repos/a/b", "-f", "x=1"], "GET"),
            // pflag reads `-X=` as the method `=`, which gh tries and Go's
            // client refuses before any request.
            (&["api", "-X=", "repos/a/b"], "="),
        ] {
            assert_eq!(
                api_method(&words(args), &[]).as_deref(),
                Some(method),
                "{args:?}"
            );
        }
        // And: the same calls with the flags before `api`, as knives reads
        // them ([`super::super::as_gh_reads`]).
        for (args, method) in [
            (&["--input=", "api", "repos/a/b"][..], "GET"),
            (
                &["--input=decoy.json", "api", "--input=", "repos/a/b"],
                "GET",
            ),
            (&["--method=", "api", "repos/a/b"], "GET"),
            (&["-X=GET", "api", "repos/a/b"], "GET"),
            (&["-iXPOST", "api", "repos/a/b"], "POST"),
            (&["-iX", "post", "api", "repos/a/b"], "POST"),
            (&["-X=delete", "api", "repos/a/b"], "DELETE"),
            (&["-iFx=1", "api", "repos/a/b"], "POST"),
        ] {
            let read = super::super::as_gh_reads(&words(args)).into_owned();
            assert_eq!(read.first().map(String::as_str), Some("api"), "{args:?}");
            assert_eq!(api_method(&read, &[]).as_deref(), Some(method), "{args:?}");
        }
        // A named method a record keeps no word of: free text or a token.
        assert_eq!(api_method(&words(&["api", "-X", "a b", "x"]), &[]), None);
        assert_eq!(api_method(&words(&["api", "-X", "ghp_x", "x"]), &[]), None);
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
                &["search", "--owner", "octocat", "issues", "a"],
                Some("search"),
                &["issues"],
            ),
            (&["search", "-L1", "prs", "a"], Some("search"), &["prs"]),
            // Only one of gh's search children is a label: a word gh takes as
            // query text where the subcommand is missing is not kept.
            (
                &["search", "--owner", "octocat", "proof-marker-56a07b"],
                Some("search"),
                &[],
            ),
            (&["search", "proof-marker-56a07b"], Some("search"), &[]),
            (&["search", "Issues", "a"], Some("search"), &[]),
            (&["search", "code", "a"], Some("search"), &["code"]),
            (&["search", "commits"], Some("search"), &["commits"]),
            (&["search", "repos", "a"], Some("search"), &["repos"]),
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
            let (_, got_command, got) = command_and_words(&owned, None, &[]);
            assert_eq!(got_command.as_deref(), command, "{args:?}");
            assert_eq!(got, expected, "{args:?}");
        }
    }

    #[test]
    fn a_leading_flag_does_not_erase_the_call_labels() {
        for (args, command, expected) in [
            (
                &["-X", "GET", "api", "repos/octocat/x"][..],
                "api",
                &["repos/octocat/x"][..],
            ),
            (
                &["--owner", "octocat", "search", "issues", "private-query"],
                "search",
                &["issues"],
            ),
            (&["--branch", "work", "co", "5"], "pr", &["checkout", "5"]),
        ] {
            let original = words(args);
            let read = super::super::as_gh_reads(&original);
            let (at, got_command, got) = command_and_words(&read, Some(&original), &[]);
            assert_eq!(at, 0, "{args:?}");
            assert_eq!(got_command.as_deref(), Some(command), "{args:?}");
            assert_eq!(got, expected, "{args:?}");
        }
    }

    #[test]
    fn an_empty_word_does_not_label_root_or_hide_a_command() {
        for (args, command) in [
            (&["", "--", "api", "user"][..], None),
            (&["", "--version"], None),
            (&["", "--help", "pr", "view"], Some("pr")),
        ] {
            assert_eq!(
                command_and_words(&words(args), None, &[]).1.as_deref(),
                command
            );
        }
    }

    #[test]
    fn a_word_holding_a_credential_or_an_uppercase_token_prefix_is_never_kept() {
        let credentials = ["OpaqueArgCred".to_owned()];
        for word in [
            "repos/a/OpaqueArgCred/pulls",
            "repos/a/Opaque%41rgCred/pulls",
            "T3BhcXVlQXJnQ3JlZA",
            "GHP_UpperCaseFixture",
            "Ghs%5FMixedCaseFixture",
        ] {
            assert_eq!(kept(word, &credentials), None, "{word}");
        }
        assert_eq!(
            kept("repos/a/b/pulls", &credentials).as_deref(),
            Some("repos/a/b/pulls")
        );
        let owned = words(&["pr", "view", "OpaqueArgCred", "--json", "title"]);
        let (_, command, got) = command_and_words(&owned, None, &credentials);
        assert_eq!(command.as_deref(), Some("pr"));
        assert_eq!(got, ["view"]);
        let owned = words(&["OpaqueArgCred", "pr", "list"]);
        assert_eq!(command_and_words(&owned, None, &credentials).1, None);
        for method in ["OpaqueArgCred", "GHP_x"] {
            assert_eq!(
                api_method(&words(&["api", "-X", method, "x"]), &credentials),
                None,
                "{method}"
            );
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
