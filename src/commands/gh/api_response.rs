//! The response prefix emitted by `gh api --include` before the response body.

use std::collections::BTreeMap;
use std::io::{BufRead, Read as _};

const HEADER_MAX: u64 = 64 * 1024;
pub(super) const JSON_PARSE_MAX: usize = 64 * 1024;

const RATE_LIMIT_HEADERS: &[&str] = &[
    "x-ratelimit-limit",
    "x-ratelimit-remaining",
    "x-ratelimit-used",
    "x-ratelimit-reset",
    "x-ratelimit-resource",
    "retry-after",
    "x-github-request-id",
];

#[derive(Debug)]
pub(super) struct ResponseHead {
    pub(super) status: u16,
    pub(super) rate_limit_headers: BTreeMap<&'static str, String>,
    pub(super) truncated: bool,
}

/// Read up to the header capture limit and parse only complete lines.
/// Return the prefix even when it must be relayed as ordinary stdout.
fn read_head(input: &mut impl BufRead) -> (Vec<u8>, Option<ResponseHead>) {
    let mut input = input.take(HEADER_MAX);
    let mut raw = Vec::new();
    let mut head = None;
    loop {
        let start = raw.len();
        if !input
            .read_until(b'\n', &mut raw)
            .is_ok_and(|count| count != 0)
        {
            break;
        }
        let line = raw.get(start..).unwrap_or_default();
        if !line.ends_with(b"\n") {
            break;
        }
        if start == 0 {
            head = response_status(line).map(|status| ResponseHead {
                status,
                rate_limit_headers: BTreeMap::new(),
                truncated: false,
            });
            if head.is_none() {
                break;
            }
        } else if matches!(line, b"\n" | b"\r\n") {
            return (raw, head);
        } else if let Some(head) = &mut head {
            let text = String::from_utf8_lossy(line);
            if let Some((name, value)) = text.split_once(':')
                && let Some(&name) = RATE_LIMIT_HEADERS
                    .iter()
                    .find(|allowed| name.eq_ignore_ascii_case(allowed))
            {
                head.rate_limit_headers
                    .insert(name, value.trim().to_owned());
            }
        }
    }
    let truncated = head.filter(|_| input.limit() == 0).map(|mut head| {
        head.truncated = true;
        head
    });
    (raw, truncated)
}

/// Consume the rest of an oversized header block without buffering it.
/// The blank line can straddle the capture limit or a buffer boundary.
fn drain_head(input: &mut impl BufRead, prefix: &[u8], mut forward: impl FnMut(&[u8])) -> bool {
    let mut line_start = prefix.ends_with(b"\n");
    let mut after_cr = prefix.ends_with(b"\n\r");
    loop {
        let buffer = match input.fill_buf() {
            Ok(buffer) if !buffer.is_empty() => buffer,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            _ => return false,
        };
        let blank = buffer.iter().position(|&byte| {
            let blank = byte == b'\n' && (line_start || after_cr);
            after_cr = line_start && byte == b'\r';
            line_start = byte == b'\n';
            blank
        });
        let length = blank.map_or(buffer.len(), |end| end + 1);
        forward(buffer.get(..length).unwrap_or_default());
        input.consume(length);
        if blank.is_some() {
            return true;
        }
    }
}

fn response_status(line: &[u8]) -> Option<u16> {
    let text = std::str::from_utf8(line).ok()?;
    let mut words = text.split_ascii_whitespace();
    let protocol = words.next()?.strip_prefix("HTTP/")?;
    let code = words.next()?;
    (matches!(protocol, "1.0" | "1.1" | "2" | "2.0" | "3" | "3.0")
        && code.len() == 3
        && code.bytes().all(|byte| byte.is_ascii_digit()))
    .then(|| code.parse().ok())
    .flatten()
}

/// A caller that explicitly requested the headers needs them on stdout too.
/// For an implicit `--include`, send only the body to the caller. Keep
/// draining the child after a write error so its diagnostic can be recorded.
pub(super) fn relay(
    input: std::process::ChildStdout,
    include: bool,
    call: &super::call_log::Call,
) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut input = std::io::BufReader::new(input);
    let (raw, head) = read_head(&mut input);
    let mut output = std::io::stdout().lock();
    let mut written = if include || head.is_none() {
        output.write_all(&raw)
    } else {
        Ok(())
    };
    if head.as_ref().is_some_and(|head| head.truncated) {
        drain_head(&mut input, &raw, |chunk| {
            if include && written.is_ok() {
                written = output.write_all(chunk);
            }
        });
    }
    let mut body = Vec::new();
    let mut body_bytes = 0_usize;
    let mut buffer = [0_u8; 8192];
    loop {
        let read = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let chunk = buffer.get(..read).unwrap_or_default();
        if written.is_ok() {
            written = output.write_all(chunk);
        }
        if head.is_some() {
            body_bytes = body_bytes.saturating_add(read);
            let kept = read.min(JSON_PARSE_MAX - body.len());
            body.extend_from_slice(chunk.get(..kept).unwrap_or_default());
        }
    }
    if let Some(head) = head {
        call.saw_response(head, &body, body_bytes);
    }
    written.and_then(|()| output.flush())
}

/// The body in the forge's captured stdout. A gh shim or test fixture with
/// no response prefix can still supply the plain output.
pub(super) fn strip_head(stdout: &mut Vec<u8>) -> Option<ResponseHead> {
    let mut input = stdout.as_slice();
    let (raw, head) = read_head(&mut input);
    let head = head?;
    if head.truncated && !drain_head(&mut input, &raw, |_| {}) {
        return None;
    }
    let consumed = stdout.len() - input.len();
    stdout.drain(..consumed);
    Some(head)
}
