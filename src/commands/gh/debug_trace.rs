//! gh's own HTTP trace (`GH_DEBUG=api`): for a call whose response gh's
//! stdout does not show, the one record of GitHub's status, rate headers and
//! body that costs no request of knives' own.
//!
//! go-gh writes each request's trace to gh's stderr, from a `* Request at
//! <time>` line to a `* Request took <duration>` line; the response's status
//! and headers are the lines that start with `< `. While debugging, gh also
//! writes `[git <args>]` before each git it runs, and after `error connecting
//! to <host>` the resolver's own error, then its advice. When knives asked
//! for the trace ([`Mode::Strip`]) it reads those lines and holds them back,
//! so the caller gets the bytes gh writes without the variable. Body lines
//! carry no prefix: only the two marker lines, each matched whole, open and
//! close a request, so a body line written exactly like a closing line ends
//! that request early, and the lines after it reach the caller. gh writes
//! its own diagnostics after a request ends; a line gh writes while one is
//! open is held and dropped with it. When requests overlap their lines
//! interleave, so no response is read from them. When gh colours its output
//! the trace's lines carry colour codes, which are read past. When the
//! caller asked for the trace ([`Mode::Observe`]) it is read and relayed
//! unchanged.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::bytes::Regex;

use super::api_response::{ResponseHead, keep_header, response_status};

/// The gh commands knives asks for the trace of. Each is built into gh and
/// reaches GitHub through go-gh's client; while debugging, the only other
/// lines they write are the `[git …]` lines, and none writes a line of its
/// own while one of its requests is still open. Extensions, aliases, `gh
/// auth`, `gh codespace`, `gh attestation` and `gh release` (whose `verify`
/// runs the attestation code) write other debug lines or run other programs,
/// and `gh status` can print its error while a request is open, so they are
/// left alone.
const TRACED: &[&str] = &[
    "api", "cache", "gist", "issue", "label", "org", "pr", "project", "repo", "ruleset", "run",
    "search", "secret", "variable", "workflow",
];

/// The most of one line kept to decide what it is and to read it.
const LINE_MAX: usize = 128 * 1024;
/// The most of one request's trace kept to read it; a longer one is not read.
const GROUP_MAX: usize = 1024 * 1024;
/// The most stderr held back from the caller; past it the rest is relayed as
/// gh wrote it, the trace included.
const HELD_MAX: usize = 16 * 1024 * 1024;

const OPENER: &[u8] = b"* Request at ";
const CLOSER: &[u8] = b"* Request took ";
const GIT: &[u8] = b"[git";
const CONNECT_ADVICE: &[u8] = b"check your internet connection or https://githubstatus.com";
/// The most lines held as the resolver's error after a connection error.
const CONNECT_HELD_LINES: usize = 8;
/// Interleaved requests' lines cannot be told apart, and outrank any other
/// reason a group cannot be read.
const OVERLAPPED: &str = "gh's trace shows overlapping requests, so no response is attributable";

/// go's `time.Time.String()`, as httpretty writes the start of a request.
static REQUEST_AT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"\A\* Request at \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}(?:\.\d{1,9})? [+-]\d{4} \S+(?: m=[+-]\d+\.\d{1,9})?\z",
    )
    .ok()
});
/// go's `time.Duration.String()`, as httpretty writes the end of a request.
static REQUEST_TOOK: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"\A\* Request took (?:\d+(?:\.\d+)?(?:ns|us|µs|ms|s|m|h))+\z").ok()
});
/// gh's `run.printArgs`, `fmt.Fprintf(w, "%v\n", args)` with `git` first.
static GIT_COMMAND: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?-u)\A\[git(?: [^\n]*)?\]\z").ok());
/// gh's line for a request the resolver failed, `error connecting to
/// <host>` (internal/ghcmd/cmd.go), with the host.
static CONNECT_ERROR: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?-u)\Aerror connecting to (\S+)\z").ok());
/// A terminal control sequence: httpretty colours every trace line but the
/// two markers when gh is made to colour its output (`GH_FORCE_TTY`,
/// `CLICOLOR_FORCE`).
static CONTROL_SEQUENCE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?-u)\x1b\[[0-?]*[ -/]*[@-~]").ok());

fn full_match(pattern: &LazyLock<Option<Regex>>, line: &[u8]) -> bool {
    pattern
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(line))
}

/// Whether `line` is one of the lines gh writes only while debugging.
fn is_marker(line: &[u8]) -> bool {
    full_match(&REQUEST_AT, line)
        || full_match(&REQUEST_TOOK, line)
        || full_match(&GIT_COMMAND, line)
}

/// `line` without its colour codes.
fn without_colour(line: &[u8]) -> Vec<u8> {
    CONTROL_SEQUENCE.as_ref().map_or_else(
        || line.to_vec(),
        |control| control.replace_all(line, &b""[..]).into_owned(),
    )
}

/// How a call's stderr carries gh's trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Mode {
    /// gh writes no trace knives reads.
    #[default]
    Off,
    /// The caller asked gh for its trace: it is read, and relayed unchanged.
    Observe,
    /// knives asked gh for its trace: it is read, and held back.
    Strip,
}

/// The trace mode of a call whose response gh's stdout does not show, from
/// gh's subcommand. A `GH_DEBUG` the caller set (or a legacy `DEBUG` gh
/// reads) is left as it is.
pub(super) fn mode(command: Option<&str>, args: &[String]) -> Mode {
    if let Some(traces) = caller_debug() {
        return if traces { Mode::Observe } else { Mode::Off };
    }
    match command {
        Some("api") if verbose_api(args) => Mode::Observe,
        Some(command) if TRACED.contains(&command) => Mode::Strip,
        _ => Mode::Off,
    }
}

/// Whether the caller set gh's debug output, and if so whether it holds the
/// HTTP trace, as gh 2.98 `utils.IsDebugEnabled` reads it: `GH_DEBUG` when
/// set, else `DEBUG` when it is `true`, `1`, `yes` or `api`; the trace when
/// the value contains `api`.
fn caller_debug() -> Option<bool> {
    if let Some(value) = std::env::var_os("GH_DEBUG") {
        let value = value.to_string_lossy();
        let enabled = !matches!(value.as_ref(), "" | "0" | "false" | "no");
        return Some(enabled && value.contains("api"));
    }
    let legacy = std::env::var("DEBUG").ok()?;
    matches!(legacy.as_str(), "true" | "1" | "yes" | "api").then_some(legacy == "api")
}

/// `gh api --verbose` writes the same trace itself.
fn verbose_api(args: &[String]) -> bool {
    let mut flags = super::before_terminator(args).iter().skip(1);
    while let Some(argument) = flags.next() {
        if super::leaves_value_to_next(super::API_VALUE_FLAGS, argument) {
            flags.next();
            continue;
        }
        if argument == "--verbose"
            || argument.strip_prefix("--verbose=").is_some_and(|value| {
                !matches!(value, "0" | "f" | "F" | "false" | "FALSE" | "False")
            })
        {
            return true;
        }
    }
    false
}

/// What gh's trace showed of one request.
#[derive(Debug)]
pub(super) enum Traced {
    /// GitHub's answer: its status, the rate headers knives keeps, the body
    /// as the trace printed it (none when the trace printed none), and
    /// whether the request went to the GraphQL endpoint.
    Response {
        head: ResponseHead,
        body: Option<Vec<u8>>,
        graphql: bool,
    },
    /// Why the trace gives no answer to the request.
    Unreadable(&'static str),
}

/// Reads gh's stderr as it arrives: relays what the caller gets, holds back
/// the trace knives asked for, and names each complete line of gh's own
/// output to the caller's reader.
#[derive(Debug)]
pub(super) struct Filter {
    mode: Mode,
    /// The current line's start, for deciding what it is and reading it.
    line: Vec<u8>,
    line_clipped: bool,
    /// The current line's start and end as the refusal reader takes them.
    kept: Vec<u8>,
    tail: Vec<u8>,
    /// Whether the current line is gh's own output; None while undecided.
    output: Option<bool>,
    /// Stderr held back from the caller: the undecided line, or the open
    /// requests' lines.
    held: Vec<u8>,
    /// The open requests' lines, read when the last of them ends.
    group: Vec<Vec<u8>>,
    group_bytes: usize,
    /// Why the open requests' lines cannot be read, once that is known.
    group_fault: Option<&'static str>,
    depth: usize,
    /// The lines after gh's `error connecting to <host>`, until they show
    /// whether they are the resolver's error.
    connect: Option<ConnectHold>,
    /// Held lines of gh's own that reached the caller and not yet the
    /// reader, as the reader takes them.
    unread: Vec<(Vec<u8>, Vec<u8>)>,
    /// Each request whose trace ended since it was last taken, in order.
    traced: Vec<Traced>,
}

/// What follows gh's `error connecting to <host>` under `GH_DEBUG`: the
/// resolver's error, `lookup <host>…` (go's `net.DNSError`), then gh's
/// advice. Its lines are held until the advice shows what they are.
#[derive(Debug)]
struct ConnectHold {
    host: Vec<u8>,
    bytes: Vec<u8>,
    lines: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Filter {
    pub(super) const fn new(mode: Mode) -> Self {
        Self {
            mode,
            line: Vec::new(),
            line_clipped: false,
            kept: Vec::new(),
            tail: Vec::new(),
            output: None,
            held: Vec::new(),
            group: Vec::new(),
            group_bytes: 0,
            group_fault: None,
            depth: 0,
            connect: None,
            unread: Vec::new(),
            traced: Vec::new(),
        }
    }

    /// Takes the next bytes of gh's stderr. What the caller gets now is
    /// appended to `out`; each complete line of gh's own output goes to
    /// `on_line` as its first [`super::STDERR_LINE_KEPT`] bytes and its last
    /// [`super::STDERR_STATUS_KEPT`].
    pub(super) fn feed(
        &mut self,
        chunk: &[u8],
        out: &mut Vec<u8>,
        on_line: &mut impl FnMut(&[u8], &[u8]),
    ) {
        for part in chunk.split_inclusive(|byte| *byte == b'\n') {
            let complete = part.ends_with(b"\n");
            let text = part.strip_suffix(b"\n").unwrap_or(part);
            self.keep(text);
            if self.mode == Mode::Off {
                out.extend_from_slice(part);
            } else {
                self.read_part(part, text, out);
            }
            if complete {
                self.end_line(out, on_line);
            }
        }
    }

    /// gh's stderr ended: a line without its newline is read as complete,
    /// and whatever is still held reaches the caller, so an unended trace
    /// costs the caller none of gh's own lines.
    pub(super) fn finish(&mut self, out: &mut Vec<u8>, on_line: &mut impl FnMut(&[u8], &[u8])) {
        if !self.kept.is_empty() || !self.line.is_empty() || self.output.is_some() {
            self.end_line(out, on_line);
        }
        self.release_connect(out);
        self.read_unread(on_line);
        if self.depth > 0 {
            out.append(&mut self.held);
            for line in &self.group {
                let end = line.len().min(super::STDERR_LINE_KEPT);
                let tail = line.len().saturating_sub(super::STDERR_STATUS_KEPT);
                on_line(
                    line.get(..end).unwrap_or_default(),
                    line.get(tail..).unwrap_or_default(),
                );
            }
            self.traced
                .push(Traced::Unreadable("gh's trace ended inside a request"));
        }
        out.append(&mut self.held);
    }

    pub(super) fn into_traced(self) -> Vec<Traced> {
        self.traced
    }

    /// What the trace showed of each request whose trace ended since the
    /// last call, so a record a signal writes mid-call holds it.
    pub(super) fn take_traced(&mut self) -> Vec<Traced> {
        std::mem::take(&mut self.traced)
    }

    fn keep(&mut self, text: &[u8]) {
        let room = super::STDERR_LINE_KEPT.saturating_sub(self.kept.len());
        self.kept
            .extend_from_slice(text.get(..room.min(text.len())).unwrap_or_default());
        self.tail.extend_from_slice(text);
        self.tail
            .drain(..self.tail.len().saturating_sub(super::STDERR_STATUS_KEPT));
    }

    fn read_part(&mut self, part: &[u8], text: &[u8], out: &mut Vec<u8>) {
        let room = LINE_MAX.saturating_sub(self.line.len());
        self.line
            .extend_from_slice(text.get(..room.min(text.len())).unwrap_or_default());
        self.line_clipped |= text.len() > room;
        if self.mode == Mode::Observe || self.output == Some(true) {
            out.extend_from_slice(part);
            return;
        }
        self.held.extend_from_slice(part);
        if self.output.is_none()
            && self.depth == 0
            && self.connect.is_none()
            && !could_be_marker(&self.line)
        {
            self.output = Some(true);
            out.append(&mut self.held);
        }
        if self.held.len() > HELD_MAX {
            self.release_connect(out);
            out.append(&mut self.held);
            self.mode = Mode::Observe;
            self.traced.push(Traced::Unreadable(
                "gh's trace outgrew what knives holds back",
            ));
        }
    }

    fn end_line(&mut self, out: &mut Vec<u8>, on_line: &mut impl FnMut(&[u8], &[u8])) {
        let output = self.mode == Mode::Off || self.read_line(out);
        self.read_unread(on_line);
        if output {
            out.append(&mut self.held);
            on_line(&self.kept, &self.tail);
        } else if self.depth == 0 {
            self.held.clear();
        }
        self.line.clear();
        self.line_clipped = false;
        self.kept.clear();
        self.tail.clear();
        self.output = None;
    }

    /// Whether the complete current line is gh's own output; a trace line
    /// moves the request count and is kept for reading.
    fn read_line(&mut self, out: &mut Vec<u8>) -> bool {
        if self.output == Some(true) {
            self.connect = self.connect_error();
            return true;
        }
        if self.depth > 0 {
            if full_match(&REQUEST_AT, &self.line) {
                self.depth += 1;
                self.group_fault = Some(OVERLAPPED);
            } else if full_match(&REQUEST_TOOK, &self.line) {
                self.depth -= 1;
            }
            self.keep_group_line();
            if self.depth == 0 {
                let traced = self.read_group();
                self.traced.push(traced);
            }
            return false;
        }
        if let Some(output) = self.hold_connect_line() {
            return output;
        }
        self.release_connect(out);
        if full_match(&REQUEST_AT, &self.line) {
            self.depth = 1;
            self.group.clear();
            self.group_bytes = 0;
            self.group_fault = None;
            self.keep_group_line();
            return false;
        }
        if is_marker(&self.line) {
            return false;
        }
        self.connect = self.connect_error();
        true
    }

    /// The hold that starts after the current line when it is gh's
    /// `error connecting to <host>` and knives holds the trace back.
    fn connect_error(&self) -> Option<ConnectHold> {
        if self.mode != Mode::Strip || self.line_clipped {
            return None;
        }
        let host = CONNECT_ERROR.as_ref()?.captures(&self.line)?.get(1)?;
        Some(ConnectHold {
            host: host.as_bytes().to_vec(),
            bytes: Vec::new(),
            lines: Vec::new(),
        })
    }

    /// Reads the complete current line after gh's `error connecting to
    /// <host>`. gh's advice ends the resolver's error, which is dropped, and
    /// is output: Some(true). A line of that error is held: Some(false).
    /// Any other line is None, and what was held is the caller's.
    fn hold_connect_line(&mut self) -> Option<bool> {
        let hold = self.connect.as_mut()?;
        if self.line == CONNECT_ADVICE {
            self.connect = None;
            return Some(true);
        }
        let resolver = if hold.lines.is_empty() {
            self.line
                .strip_prefix(b"lookup ")
                .and_then(|rest| rest.strip_prefix(hold.host.as_slice()))
                .is_some_and(|rest| rest.starts_with(b" on ") || rest.starts_with(b": "))
        } else {
            hold.lines.len() < CONNECT_HELD_LINES && !is_marker(&self.line)
        };
        if !resolver || self.line_clipped {
            return None;
        }
        hold.bytes.append(&mut self.held);
        hold.lines.push((self.kept.clone(), self.tail.clone()));
        Some(false)
    }

    /// Gives the caller the lines held after a connection error that gh's
    /// advice did not follow; the reader gets them next.
    fn release_connect(&mut self, out: &mut Vec<u8>) {
        if let Some(hold) = self.connect.take() {
            out.extend_from_slice(&hold.bytes);
            self.unread.extend(hold.lines);
        }
    }

    fn read_unread(&mut self, on_line: &mut impl FnMut(&[u8], &[u8])) {
        for (kept, tail) in self.unread.drain(..) {
            on_line(&kept, &tail);
        }
    }

    fn keep_group_line(&mut self) {
        self.group_bytes = self.group_bytes.saturating_add(self.line.len());
        if self.line_clipped || self.group_bytes > GROUP_MAX {
            self.group_fault
                .get_or_insert("gh's trace of the request is too long to read");
        } else {
            self.group.push(without_colour(&self.line));
        }
    }

    fn read_group(&self) -> Traced {
        self.group_fault
            .map_or_else(|| read_request(&self.group), Traced::Unreadable)
    }
}

/// Whether gh's trace marker lines could still start with `line`.
fn could_be_marker(line: &[u8]) -> bool {
    [OPENER, CLOSER, GIT]
        .iter()
        .any(|marker| line.starts_with(marker) || marker.starts_with(line))
}

/// One request's trace, from its opening line to its closing one.
fn read_request(lines: &[Vec<u8>]) -> Traced {
    let graphql = lines
        .iter()
        .find_map(|line| line.strip_prefix(b"* Request to "))
        .is_some_and(|url| {
            String::from_utf8_lossy(url)
                .split(['?', '#'])
                .next()
                .is_some_and(|address| address.ends_with("/graphql"))
        });
    let mut rest = lines.iter().map(Vec::as_slice);
    let Some(status) = rest
        .by_ref()
        .find_map(|line| line.strip_prefix(b"< ").and_then(response_status))
    else {
        return Traced::Unreadable(
            "gh's trace shows no response: the request failed before GitHub answered",
        );
    };
    let mut head = ResponseHead {
        status,
        rate_limit_headers: BTreeMap::new(),
        truncated: false,
    };
    for line in rest.by_ref() {
        let Some(header) = line.strip_prefix(b"< ") else {
            break;
        };
        keep_header(&mut head, header, false);
    }
    let mut body: Vec<&[u8]> = rest.collect();
    body.pop();
    if body.last().is_some_and(|line| line.is_empty()) {
        body.pop();
    }
    let printed = !body.is_empty() && !body.iter().any(|line| line.starts_with(b"* "));
    Traced::Response {
        head,
        body: printed.then(|| body.join(&b'\n')),
        graphql,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stderr stock gh 2.98.0 wrote under `GH_DEBUG=api` for a `gh pr
    /// list` GitHub refused with a GraphQL `RATE_LIMITED` error, shortened
    /// only in its query.
    const TRACE: &str = concat!(
        "[git remote -v]\n",
        "[git config --get-regexp ^remote\\..*\\.gh-resolved$]\n",
        "* Request at 2026-12-30 16:09:35.298300997 +0000 UTC m=+0.448545162\n",
        "* Request to http://api.github.localhost/graphql\n",
        "> POST /graphql HTTP/1.1\n",
        "> Host: api.github.localhost\n",
        "> Authorization: token \u{2588}\u{2588}\u{2588}\u{2588}\n",
        "> Content-Type: application/json; charset=utf-8\n",
        "\n",
        "GraphQL query:\n",
        "query PullRequestList($owner: String!) {\n",
        "      repository(owner: $owner, name: $repo) { id }\n",
        "    }\n",
        "GraphQL variables: {\"limit\":30,\"owner\":\"acme\",\"repo\":\"widgets\"}\n",
        "\n",
        "< HTTP/1.1 200 OK\n",
        "< Content-Length: 129\n",
        "< Content-Type: application/json; charset=utf-8\n",
        "< X-Ratelimit-Remaining: 0\n",
        "< X-Ratelimit-Resource: graphql\n",
        "\n",
        "{\n",
        "  \"data\": null,\n",
        "  \"errors\": [\n",
        "    {\n",
        "      \"type\": \"RATE_LIMITED\",\n",
        "      \"message\": \"API rate limit already exceeded for installation ID 170684165.\"\n",
        "    }\n",
        "  ]\n",
        "}\n",
        "\n",
        "* Request took 20.321037ms\n",
    );
    const DIAGNOSTIC: &str =
        "GraphQL: API rate limit already exceeded for installation ID 170684165.\n";

    fn run(mode: Mode, chunks: &[&[u8]]) -> (Vec<u8>, Vec<Vec<u8>>, Vec<Traced>) {
        let mut filter = Filter::new(mode);
        let mut out = Vec::new();
        let mut lines = Vec::new();
        let mut on_line = |line: &[u8], _: &[u8]| lines.push(line.to_vec());
        for chunk in chunks {
            filter.feed(chunk, &mut out, &mut on_line);
        }
        filter.finish(&mut out, &mut on_line);
        (out, lines, filter.into_traced())
    }

    fn bytewise(text: &str) -> Vec<&[u8]> {
        text.as_bytes().chunks(1).collect()
    }

    /// The one request the trace showed.
    fn only(mut traced: Vec<Traced>) -> Traced {
        assert_eq!(traced.len(), 1, "{traced:?}");
        traced.pop().expect("one request")
    }

    #[test]
    fn a_stripped_trace_leaves_gh_s_own_stderr_and_reads_the_response() {
        let stderr = format!("{TRACE}{DIAGNOSTIC}");
        for chunks in [vec![stderr.as_bytes()], bytewise(&stderr)] {
            let (out, lines, traced) = run(Mode::Strip, &chunks);
            assert_eq!(out, DIAGNOSTIC.as_bytes());
            assert_eq!(lines, vec![DIAGNOSTIC.trim_end().as_bytes().to_vec()]);
            let Traced::Response {
                head,
                body,
                graphql,
            } = only(traced)
            else {
                panic!("no response read");
            };
            assert_eq!(head.status, 200);
            assert!(graphql);
            assert_eq!(
                head.rate_limit_headers.get("x-ratelimit-remaining"),
                Some(&"0".to_owned())
            );
            let body: serde_json::Value =
                serde_json::from_slice(&body.expect("body printed")).expect("body is JSON");
            assert_eq!(
                body.pointer("/errors/0/type"),
                Some(&serde_json::json!("RATE_LIMITED"))
            );
        }
    }

    #[test]
    fn an_observed_trace_reaches_the_caller_unchanged() {
        let stderr = format!("{TRACE}{DIAGNOSTIC}");
        let (out, lines, traced) = run(Mode::Observe, &bytewise(&stderr));
        assert_eq!(out, stderr.as_bytes());
        assert_eq!(lines, vec![DIAGNOSTIC.trim_end().as_bytes().to_vec()]);
        assert!(matches!(only(traced), Traced::Response { .. }));
    }

    #[test]
    fn lines_that_only_resemble_markers_reach_the_caller() {
        let stderr = concat!(
            "* Request at noon\n",
            "[gitk]\n",
            "[git status\n",
            "* Request took a while\n",
            "* Req",
        );
        let (out, lines, traced) = run(Mode::Strip, &bytewise(stderr));
        assert_eq!(out, stderr.as_bytes());
        assert_eq!(lines.len(), 5);
        assert!(traced.is_empty(), "{traced:?}");
    }

    #[test]
    fn an_unended_trace_returns_every_held_byte() {
        let open = TRACE
            .split_once("* Request took")
            .map(|(open, _)| open)
            .expect("trace has a closing line");
        let stderr = format!("{open}panic: gh crashed\n");
        let (out, _, traced) = run(Mode::Strip, &[stderr.as_bytes()]);
        let gh_own = concat!(
            "[git remote -v]\n",
            "[git config --get-regexp ^remote\\..*\\.gh-resolved$]\n"
        );
        assert_eq!(
            out,
            stderr.strip_prefix(gh_own).expect("git lines").as_bytes()
        );
        assert!(matches!(only(traced), Traced::Unreadable(_)));
    }

    #[test]
    fn overlapping_requests_are_stripped_but_not_read() {
        let (first, second) = TRACE
            .split_once("* Request to")
            .expect("trace names its address");
        let stderr = format!(
            "{first}* Request at 2026-12-30 16:09:35.3 +0000 UTC\n* Request to{second}* Request took 1ms\n{DIAGNOSTIC}"
        );
        let (out, _, traced) = run(Mode::Strip, &[stderr.as_bytes()]);
        assert_eq!(out, DIAGNOSTIC.as_bytes());
        assert!(matches!(only(traced), Traced::Unreadable(_)));
    }

    #[test]
    fn the_resolver_error_gh_adds_while_debugging_is_held_back() {
        let stderr = "error connecting to api.github.com\nlookup api.github.com: no such host\ncheck your internet connection or https://githubstatus.com\n";
        let (out, _, _) = run(Mode::Strip, &bytewise(stderr));
        assert_eq!(
            out,
            b"error connecting to api.github.com\ncheck your internet connection or https://githubstatus.com\n"
        );
    }

    #[test]
    fn a_resolver_error_of_several_lines_is_held_back_until_gh_s_advice() {
        let stderr = concat!(
            "error connecting to api.github.com\n",
            "lookup api.github.com on 10.0.0.2:53: server misbehaving\n",
            "and a second line of it\n",
            "check your internet connection or https://githubstatus.com\n",
        );
        for chunks in [vec![stderr.as_bytes()], bytewise(stderr)] {
            let (out, lines, _) = run(Mode::Strip, &chunks);
            assert_eq!(
                String::from_utf8_lossy(&out),
                "error connecting to api.github.com\ncheck your internet connection or https://githubstatus.com\n"
            );
            assert_eq!(lines.len(), 2, "{lines:?}");
        }
    }

    #[test]
    fn lines_after_a_connection_error_that_gh_s_advice_does_not_end_reach_the_caller() {
        for stderr in [
            "error connecting to proxy.example\nHTTP 403: API rate limit exceeded for installation ID 1. (https://x)\n",
            "error connecting to api.github.com\nlookup api.github.com: no such host\n",
            "error connecting to api.github.com\nlookup api.github.com: no such host\ngh: Not Found (HTTP 404)\n",
            "error connecting to api.github.com and more\ncheck your internet connection or https://githubstatus.com\n",
        ] {
            for chunks in [vec![stderr.as_bytes()], bytewise(stderr)] {
                let (out, lines, _) = run(Mode::Strip, &chunks);
                assert_eq!(String::from_utf8_lossy(&out), stderr);
                let expected: Vec<Vec<u8>> = stderr
                    .lines()
                    .map(|line| line.as_bytes().to_vec())
                    .collect();
                assert_eq!(lines, expected, "{stderr}");
            }
        }
    }

    #[test]
    fn a_coloured_trace_is_read_past_its_colour_codes() {
        // httpretty v0.1.4 printer.go: `printResponseHeader` and
        // `printHeaders` colour with `\x1b[<sequence>m…\x1b[0m`, and gh's
        // JSON formatter colours the body; the two markers carry none.
        let stderr = concat!(
            "* Request at 2026-12-30 16:09:35.298300997 +0000 UTC m=+0.448545162\n",
            "* Request to \x1b[34mhttp://api.github.localhost/repos/acme/widgets/actions/runs\x1b[0m\n",
            "> \x1b[34;1mGET\x1b[0m \x1b[33m/repos/acme/widgets/actions/runs\x1b[0m \x1b[34mHTTP/1.1\x1b[0m\n",
            "> \x1b[34;1mHost\x1b[0m\x1b[31m:\x1b[0m \x1b[33mapi.github.localhost\x1b[0m\n",
            "\n",
            "< \x1b[34;1mHTTP/1.1\x1b[0m \x1b[31m403 Forbidden\x1b[0m\n",
            "< \x1b[34;1mContent-Type\x1b[0m\x1b[31m:\x1b[0m \x1b[33mapplication/json; charset=utf-8\x1b[0m\n",
            "< \x1b[34;1mX-Ratelimit-Remaining\x1b[0m\x1b[31m:\x1b[0m \x1b[33m0\x1b[0m\n",
            "< \x1b[34;1mX-Ratelimit-Resource\x1b[0m\x1b[31m:\x1b[0m \x1b[33mcore\x1b[0m\n",
            "\n",
            "\x1b[1;38m{\x1b[m\n",
            "  \x1b[1;34m\"message\"\x1b[m\x1b[1;38m:\x1b[m \x1b[32m\"API rate limit exceeded for installation ID 170684165.\"\x1b[m\n",
            "\x1b[1;38m}\x1b[m\n",
            "\n",
            "* Request took 20.321037ms\n",
        );
        let diagnostic = "failed to get runs: HTTP 403: API rate limit exceeded for installation ID 170684165. (http://api.github.localhost/repos/acme/widgets/actions/runs)\n";
        let stderr = format!("{stderr}{diagnostic}");
        let (out, _, traced) = run(Mode::Strip, &bytewise(&stderr));
        assert_eq!(String::from_utf8_lossy(&out), diagnostic);
        let Traced::Response { head, body, .. } = only(traced) else {
            panic!("no response read");
        };
        assert_eq!(head.status, 403);
        assert_eq!(
            head.rate_limit_headers.get("x-ratelimit-remaining"),
            Some(&"0".to_owned())
        );
        let body: serde_json::Value =
            serde_json::from_slice(&body.expect("body printed")).expect("body is JSON");
        assert_eq!(
            body.pointer("/message"),
            Some(&serde_json::json!(
                "API rate limit exceeded for installation ID 170684165."
            ))
        );
    }

    #[test]
    fn each_request_s_answer_is_given_in_order() {
        let refused = TRACE.replace("< HTTP/1.1 200 OK", "< HTTP/1.1 403 Forbidden");
        let stderr = format!("{refused}{TRACE}{DIAGNOSTIC}");
        let (_, _, traced) = run(Mode::Strip, &[stderr.as_bytes()]);
        let statuses: Vec<u16> = traced
            .iter()
            .filter_map(|traced| match traced {
                Traced::Response { head, .. } => Some(head.status),
                Traced::Unreadable(_) => None,
            })
            .collect();
        assert_eq!(statuses, [403, 200]);
    }

    #[test]
    fn a_request_that_failed_before_an_answer_reads_as_none() {
        let stderr = concat!(
            "* Request at 2026-12-30 16:09:35.585282072 +0000 UTC m=+0.119532504\n",
            "* Request to http://api.github.localhost/graphql\n",
            "> POST /graphql HTTP/1.1\n",
            "\n",
            "* proxyconnect tcp: dial tcp 127.0.0.1:39865: connect: connection refused\n",
            "* Request took 3.838421ms\n",
        );
        let (out, _, traced) = run(Mode::Strip, &[stderr.as_bytes()]);
        assert_eq!(out, b"");
        assert!(matches!(only(traced), Traced::Unreadable(_)));
    }
}
