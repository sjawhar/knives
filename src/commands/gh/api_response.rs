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
];

#[derive(Debug)]
pub(super) struct ResponseHead {
    pub(super) status: u16,
    pub(super) rate_limit_headers: BTreeMap<&'static str, String>,
}

/// Read just the status and headers. Return the consumed bytes even when
/// they were no response prefix, so a caller relaying stdout can copy them.
fn read_head(input: &mut impl BufRead) -> (Vec<u8>, Option<ResponseHead>) {
    let mut input = input.take(HEADER_MAX);
    let mut raw = Vec::new();
    let mut head = None;
    let mut complete = false;
    loop {
        let start = raw.len();
        if !input
            .read_until(b'\n', &mut raw)
            .is_ok_and(|count| count != 0)
        {
            break;
        }
        let line = raw.get(start..).unwrap_or_default();
        if start == 0 {
            head = response_status(line).map(|status| ResponseHead {
                status,
                rate_limit_headers: BTreeMap::new(),
            });
            if head.is_none() {
                break;
            }
        } else if matches!(line, b"\n" | b"\r\n") {
            complete = true;
            break;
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
    (raw, head.filter(|_| complete))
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
    let (raw, head) = read_head(&mut stdout.as_slice());
    if head.is_some() {
        stdout.drain(..raw.len());
    }
    head
}
