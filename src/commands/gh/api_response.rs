//! The response prefix emitted by `gh api --include` before the response body.

use std::collections::BTreeMap;
use std::io::{BufRead, Read as _};

// The protocol and status code precede the reason phrase in gh's first line.
const STATUS_PREFIX_MAX: u64 = 16;
pub(super) const HEADER_VALUE_MAX: usize = 1024;
const HEADER_LINE_PREFIX_MAX: usize = HEADER_VALUE_MAX + 32;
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

/// Consume the prefix gh added. The callback receives each byte with whether
/// it belongs to that prefix. The forwarded bytes never come from the receipt.
fn read_head(
    input: &mut impl BufRead,
    mut observe: impl FnMut(&[u8], bool),
) -> Option<ResponseHead> {
    let mut line = Vec::new();
    let _ = input.take(STATUS_PREFIX_MAX).read_until(b'\n', &mut line);
    let status = response_status(&line);
    observe(&line, status.is_some());
    let mut head = ResponseHead {
        status: status?,
        rate_limit_headers: BTreeMap::new(),
        truncated: false,
    };
    // gh only prints a status line after its transport parsed a complete
    // HTTP head. A partial prefix after that point contains no body bytes.
    if !line.ends_with(b"\n") && !scan_line(input, |chunk| observe(chunk, true)) {
        head.truncated = true;
        return Some(head);
    }
    loop {
        line.clear();
        let mut clipped = false;
        let complete = scan_line(input, |chunk| {
            observe(chunk, true);
            let kept = (HEADER_LINE_PREFIX_MAX - line.len()).min(chunk.len());
            line.extend_from_slice(chunk.get(..kept).unwrap_or_default());
            clipped |= kept < chunk.len();
        });
        if !complete {
            head.truncated = true;
            return Some(head);
        }
        if matches!(line.as_slice(), b"\n" | b"\r\n") {
            return Some(head);
        }
        keep_header(&mut head, &line, clipped);
    }
}

pub(super) fn keep_header(head: &mut ResponseHead, line: &[u8], clipped: bool) {
    let text = String::from_utf8_lossy(line);
    let Some((name, value)) = text.split_once(':') else {
        return;
    };
    let Some(&name) = RATE_LIMIT_HEADERS
        .iter()
        .find(|allowed| name.eq_ignore_ascii_case(allowed))
    else {
        return;
    };
    let value = value.trim();
    if clipped || value.len() > HEADER_VALUE_MAX {
        head.rate_limit_headers.remove(name);
        head.truncated = true;
    } else {
        head.rate_limit_headers.insert(name, value.to_owned());
    }
}

/// Visit one whole line in chunks, including its newline if present.
fn scan_line(input: &mut impl BufRead, mut visit: impl FnMut(&[u8])) -> bool {
    loop {
        let buffer = match input.fill_buf() {
            Ok(buffer) if !buffer.is_empty() => buffer,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            _ => return false,
        };
        let newline = buffer.iter().position(|&byte| byte == b'\n');
        let count = newline.map_or(buffer.len(), |at| at + 1);
        visit(buffer.get(..count).unwrap_or_default());
        input.consume(count);
        if newline.is_some() {
            return true;
        }
    }
}

pub(super) fn response_status(prefix: &[u8]) -> Option<u16> {
    let mut words = prefix
        .split(u8::is_ascii_whitespace)
        .filter(|word| !word.is_empty());
    let protocol = words.next()?.strip_prefix(b"HTTP/")?;
    let code = words.next()?;
    if matches!(protocol, b"1.0" | b"1.1" | b"2" | b"2.0" | b"3" | b"3.0")
        && code.len() == 3
        && code.iter().all(u8::is_ascii_digit)
    {
        std::str::from_utf8(code).ok()?.parse().ok()
    } else {
        None
    }
}

/// A caller that explicitly requested the headers needs them on stdout too.
/// For an implicit `--include`, send only the body to the caller. Keep
/// draining the child after a write error so its diagnostic can be recorded,
/// except when the caller closed stdout: then stop reading and close the
/// child's stdout, so gh's next write meets the closed pipe and gh ends by
/// `SIGPIPE`, as it does when it writes to the caller's stdout itself.
pub(super) fn relay(
    input: std::process::ChildStdout,
    include: bool,
    call: &super::call_log::Call,
) -> std::io::Result<()> {
    use std::io::Write as _;
    let closed = |written: &std::io::Result<()>| {
        written
            .as_ref()
            .is_err_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe)
    };
    let mut input = std::io::BufReader::new(input);
    let mut output = std::io::stdout().lock();
    let mut written = Ok(());
    let head = read_head(&mut input, |chunk, in_head| {
        if (include || !in_head) && written.is_ok() {
            written = output.write_all(chunk);
        }
    });
    let mut body = Vec::new();
    let mut body_bytes = 0_usize;
    let mut buffer = [0_u8; 8192];
    while !closed(&written) {
        let read = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let chunk = buffer.get(..read).unwrap_or_default();
        if head.is_some() {
            body_bytes = body_bytes.saturating_add(read);
            let kept = read.min(JSON_PARSE_MAX - body.len());
            body.extend_from_slice(chunk.get(..kept).unwrap_or_default());
        }
        if written.is_ok() {
            written = output.write_all(chunk);
        }
    }
    drop(input);
    if let Some(head) = head {
        call.saw_response(head, &body, body_bytes);
    }
    written.and_then(|()| output.flush())
}

/// The body in the forge's captured stdout. A gh shim or test fixture with
/// no response prefix can still supply the plain output.
pub(super) fn strip_head(stdout: &mut Vec<u8>) -> Option<ResponseHead> {
    let mut input = stdout.as_slice();
    let head = read_head(&mut input, |_, _| {})?;
    let consumed = stdout.len() - input.len();
    stdout.drain(..consumed);
    Some(head)
}
