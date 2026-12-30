//! Text kept in a receipt is separate from the streams returned to the caller.

use std::ops::Range;
use std::sync::LazyLock;

use regex::{Match, Regex};
use serde_json::{Map, Value};

pub(super) const DIAGNOSTIC_MAX: usize = 4 * 1024;
const REDACTED: &str = "[redacted]";

static URLS: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:[a-z][a-z0-9+.-]*:)?//[^\s<>"`]+|(?:\.\.?/|/)[^\s<>"`?]+\?[^\s<>"`]*"#)
        .ok()
});
static CREDENTIALS: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        (?:gh[pousr]_|github_pat_)[a-z0-9_.~%-]*
        | (?:\b(?:basic|bearer|token|access_token)(?:["']?\s*[=:]\s*|\s+)
           | \b(?:[a-z0-9_.-]*(?:password|passwd|secret|token|api[-_]?key|private[_-]key|credential)
                |authorization|cookie)["']?\s*[=:]\s*)+
          (?:"(?:\\[\s\S]|[^"\\])*(?:"|\\?\z)
           | '(?:\\[\s\S]|[^'\\])*(?:'|\\?\z)
           | [^\s"'<>`,;)\]}]+)
        "#,
    )
    .ok()
});
// Leave percent escapes to the decoded pass, where they can delimit fragments.
static WRAPPED_CREDENTIAL: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?i)\A[\t ]*\r?\n[\t ]*([a-z0-9_.~+/=-]+)["'`,;)\]}]?"#).ok());
static LIMIT_EVIDENCE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:api rate limit (?:already )?exceeded",
        r"|you have exceeded (?:a secondary|the secondary|your secondary|a primary|the primary|your primary|the|your) rate[- ]limit",
        r"|you have triggered an abuse detection mechanism|(?:primary|secondary) rate[- ]limit",
        r"|abuse detection mechanism|installation id [0-9]{1,20})\b"
    )).ok()
});

/// What gh may echo back that a receipt must not keep: the call's own
/// request values, and the values of the credentials gh could send, which
/// need no recognizable shape to be removed.
#[derive(Clone, Copy)]
pub(super) struct Echoes<'a> {
    pub(super) args: &'a [String],
    pub(super) credentials: &'a [String],
}

#[derive(Clone, Copy)]
enum Visibility {
    Keep,
    Redact,
    Remove,
}

/// Find all secrets in the original text so overlapping matches cannot
/// hide the prefix used to identify a credential.
pub(super) fn scrub(text: &str, echoes: Echoes<'_>, truncated: bool) -> String {
    let (Some(urls), Some(credentials), Some(wrapped), Some(evidence)) = (
        URLS.as_ref(),
        CREDENTIALS.as_ref(),
        WRAPPED_CREDENTIAL.as_ref(),
        LIMIT_EVIDENCE.as_ref(),
    ) else {
        return String::new();
    };
    let mut visibility = vec![Visibility::Keep; text.len()];
    mark_echoes(text, echoes, truncated, &mut visibility);
    for found in evidence.find_iter(text) {
        mark(&mut visibility, found.range(), Visibility::Keep);
    }
    for range in credential_runs(text, credentials, wrapped, evidence) {
        mark(&mut visibility, range, Visibility::Redact);
    }
    if text.contains('%') {
        let (decoded, original_offsets) = decode_ascii_escapes(text);
        let mut mark_decoded = |range: Range<usize>, state| {
            if let Some((&start, &end)) = original_offsets
                .get(range.start)
                .zip(original_offsets.get(range.end))
            {
                mark(&mut visibility, start..end, state);
            }
        };
        for range in credential_runs(&decoded, credentials, wrapped, evidence) {
            mark_decoded(range, Visibility::Redact);
        }
        for found in urls.find_iter(&decoded) {
            mark_url(found, &mut mark_decoded);
        }
    }
    for found in urls.find_iter(text) {
        mark_url(found, |range, state| mark(&mut visibility, range, state));
    }
    let mut output = String::with_capacity(text.len());
    let mut redacting = false;
    for (at, ch) in text.char_indices() {
        match visibility.get(at) {
            Some(Visibility::Keep) => {
                output.push(ch);
                redacting = false;
            }
            Some(Visibility::Redact) => {
                if !redacting {
                    output.push_str(REDACTED);
                }
                redacting = true;
            }
            Some(Visibility::Remove) | None => {}
        }
    }
    output
}

fn credential_runs<'a>(
    text: &'a str,
    credentials: &'a Regex,
    wrapped: &'a Regex,
    evidence: &'a Regex,
) -> impl Iterator<Item = std::ops::Range<usize>> + 'a {
    let mut phrases = evidence.find_iter(text).peekable();
    let mut covered_until = 0;
    credentials.find_iter(text).filter_map(move |first| {
        let first_end = first.end();
        if first_end <= covered_until {
            return None;
        }
        let mut end = first_end;
        while let Some((fragment_start, fragment_end)) = text
            .get(end..)
            .and_then(|tail| wrapped.captures(tail))
            .and_then(|matched| Some((matched.get(1)?.start(), matched.get(0)?.end())))
        {
            let fragment_start = end + fragment_start;
            while phrases
                .next_if(|phrase| phrase.start() < fragment_start)
                .is_some()
            {}
            // A named limit can start on the line after the credential.
            if phrases
                .peek()
                .is_some_and(|phrase| phrase.start() == fragment_start)
            {
                break;
            }
            end += fragment_end;
        }
        // Look for the next credential in the original input. Its label can
        // overlap a wrapped run while its value extends past it.
        covered_until = end;
        Some(first.start()..end)
    })
}

/// Decode ASCII percent escapes and map each decoded byte boundary to the original.
pub(super) fn decode_ascii_escapes(text: &str) -> (String, Vec<usize>) {
    let mut decoded = String::with_capacity(text.len());
    let mut original_offsets = Vec::with_capacity(text.len() + 1);
    original_offsets.push(0);
    let mut chars = text.char_indices();
    while let Some((at, ch)) = chars.next() {
        if ch == '%'
            && let Some(hex) = text.get(at + 1..at + 3)
            && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
            && let Ok(byte) = u8::from_str_radix(hex, 16)
            && byte.is_ascii()
        {
            decoded.push(char::from(byte));
            original_offsets.push(at + 3);
            let _ = chars.nth(1);
        } else {
            decoded.push(ch);
            original_offsets.extend(at + 1..=at + ch.len_utf8());
        }
    }
    (decoded, original_offsets)
}

fn mark(visibility: &mut [Visibility], range: std::ops::Range<usize>, state: Visibility) {
    if let Some(bytes) = visibility.get_mut(range) {
        bytes.fill(state);
    }
}

fn mark_url(url: Match<'_>, mut mark: impl FnMut(Range<usize>, Visibility)) {
    let raw = url
        .as_str()
        .trim_end_matches([')', ']', '}', ',', ';', '.', '\'']);
    let address = raw.split(['?', '#']).next().unwrap_or_default();
    mark(
        url.start() + address.len()..url.start() + raw.len(),
        Visibility::Remove,
    );
    let Some((scheme, after_scheme)) = address.split_once("//") else {
        return;
    };
    if after_scheme.contains("://") {
        mark(url.start()..url.start() + address.len(), Visibility::Redact);
        return;
    }
    let authority = after_scheme.split('/').next().unwrap_or_default();
    if let Some(at) = authority.rfind('@') {
        let start = url.start() + scheme.len() + 2;
        mark(start..start + at + 1, Visibility::Remove);
    }
}

/// When gh echoes a request parameter, a header value, or a query value
/// supplied in argv, remove it even if it has no credential prefix.
fn request_values(args: &[String]) -> impl Iterator<Item = &str> {
    args.iter().enumerate().flat_map(|(index, arg)| {
        let previous = index
            .checked_sub(1)
            .and_then(|at| args.get(at))
            .map(String::as_str);
        let supplied_text = matches!(
            previous,
            Some("--title" | "-t" | "--body" | "-b" | "--label" | "-l" | "--comment")
        )
        .then_some(arg.as_str());
        let word = ["--raw-field=", "--field=", "--header="]
            .into_iter()
            .find_map(|flag| arg.strip_prefix(flag))
            .unwrap_or(arg);
        let assignment = word.split_once('=').map(|(_, value)| value);
        let header = arg
            .strip_prefix("--header=")
            .or_else(|| arg.strip_prefix("-H").filter(|value| !value.is_empty()))
            .or_else(|| matches!(previous, Some("-H" | "--header")).then_some(word))
            .and_then(|header| header.split_once(':').map(|(_, value)| value.trim()));
        let query = word.split_once('?').into_iter().flat_map(|(_, query)| {
            query
                .split('&')
                .filter_map(|pair| pair.split_once('=').map(|(_, value)| value))
        });
        assignment
            .into_iter()
            .chain(header)
            .chain(query)
            .chain(supplied_text)
            .filter(|value| !value.is_empty())
    })
}

fn mark_echoes(text: &str, echoes: Echoes<'_>, truncated: bool, visibility: &mut [Visibility]) {
    let credentials = echoes
        .credentials
        .iter()
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .map(|value| (value, true));
    let arguments = request_values(echoes.args).map(|value| (value, false));
    for (value, credential) in arguments.chain(credentials) {
        let clipped = if truncated {
            clipped_echo(text, value)
        } else {
            None
        };
        let matches = text
            .match_indices(value)
            .map(|(start, _)| start..start + value.len());
        for range in matches.chain(clipped.map(|start| start..text.len())) {
            // A short argument inside a longer word is likely that word; a
            // credential is removed wherever it appears.
            if credential
                || value.len() >= 8
                || Some(range.start) == clipped
                || !embedded_in_word(text, &range)
            {
                mark(visibility, range, Visibility::Redact);
            }
        }
    }
}

fn embedded_in_word(text: &str, range: &std::ops::Range<usize>) -> bool {
    text.get(..range.start)
        .and_then(|before| before.chars().next_back())
        .is_some_and(char::is_alphanumeric)
        || text
            .get(range.end..)
            .and_then(|after| after.chars().next())
            .is_some_and(char::is_alphanumeric)
}

fn clipped_echo(text: &str, value: &str) -> Option<usize> {
    let start = text.ceil_char_boundary(text.len().saturating_sub(value.len().saturating_sub(1)));
    text.get(start..)?.char_indices().find_map(|(offset, _)| {
        let start = start + offset;
        let suffix = text.get(start..)?;
        value.starts_with(suffix).then_some(start)
    })
}

pub(super) fn graphql_rate_limited(error: &Value) -> bool {
    ["/type", "/extensions/type", "/extensions/code"]
        .iter()
        .any(|path| error.pointer(path).and_then(Value::as_str) == Some("RATE_LIMITED"))
}

fn records_limit(error: &Value) -> bool {
    graphql_rate_limited(error)
        || error
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(|message| {
                let message = message.to_ascii_lowercase();
                message.contains("rate limit")
                    || message.contains("rate-limit")
                    || message.contains("abuse detection mechanism")
            })
}

pub(super) fn body_fields(
    body: &Value,
    graphql: bool,
    preferred_error: Option<usize>,
    echoes: Echoes<'_>,
) -> Option<String> {
    let fields = if graphql {
        let errors = body.get("errors")?.as_array()?;
        let preferred = preferred_error.and_then(|index| errors.get(index));
        let remaining = errors
            .iter()
            .enumerate()
            .filter_map(|(index, error)| (Some(index) != preferred_error).then_some(error));
        let errors: Vec<_> = preferred
            .into_iter()
            .chain(
                remaining
                    .clone()
                    .filter(|error| graphql_rate_limited(error)),
            )
            .chain(
                remaining
                    .clone()
                    .filter(|error| !graphql_rate_limited(error) && records_limit(error)),
            )
            .chain(remaining.filter(|error| !records_limit(error)))
            .take(4)
            .map(|error| select_text(error, &[("type", 64), ("message", 768)], echoes))
            .filter(|error| !error.is_empty())
            .collect();
        serde_json::json!({"errors": errors})
    } else {
        let mut fields = select_text(
            body,
            &[
                ("message", 2048),
                ("documentation_url", 1024),
                ("status", 64),
            ],
            echoes,
        );
        if let Some(status) = body.get("status").filter(|value| value.is_number()) {
            let original = status.to_string();
            let clean = scrub(&original, echoes, false);
            let status = if clean == original {
                status.clone()
            } else {
                Value::String(clean)
            };
            fields.insert("status".to_owned(), status);
        }
        Value::Object(fields)
    };
    serde_json::to_string(&fields)
        .ok()
        .filter(|text| text.len() <= DIAGNOSTIC_MAX)
}

fn select_text(body: &Value, fields: &[(&str, usize)], echoes: Echoes<'_>) -> Map<String, Value> {
    fields
        .iter()
        .filter_map(|&(name, limit)| {
            let text = scrub(body.get(name)?.as_str()?, echoes, false);
            let mut escaped = 0;
            let end = text
                .char_indices()
                .find_map(|(at, ch)| {
                    escaped += match ch {
                        '"' | '\\' | '\r' | '\n' | '\t' | '\u{8}' | '\u{c}' => 2,
                        '\0'..='\u{1f}' => 6,
                        _ => ch.len_utf8(),
                    };
                    (escaped > limit).then_some(at)
                })
                .unwrap_or(text.len());
            Some((name.to_owned(), Value::String(text.get(..end)?.to_owned())))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_credential_is_removed_even_inside_a_word() {
        let credentials = ["Zq7".to_owned()];
        let echoes = Echoes {
            args: &[],
            credentials: &credentials,
        };
        let kept = scrub("API rate limit exceeded for IDZq7x.", echoes, false);
        assert!(!kept.contains("Zq7"), "{kept}");
        assert!(kept.contains("API rate limit exceeded"), "{kept}");
    }
}
