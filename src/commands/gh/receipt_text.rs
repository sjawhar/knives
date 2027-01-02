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
/// hide the prefix used to identify a credential. A request value echoed
/// inside GitHub's limit wording yields to it; a credential's value never
/// does, so it is hidden last.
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
    for range in argv_echoes(text, echoes.args, truncated, evidence) {
        mark(&mut visibility, range, Visibility::Redact);
    }
    for range in credential_runs(text, credentials, wrapped, evidence) {
        mark(&mut visibility, range, Visibility::Redact);
    }
    let decoded = text.contains('%').then(|| decode_ascii_escapes(text));
    if let Some((decoded, offsets)) = &decoded {
        let mut mark_decoded = |range: Range<usize>, state| {
            if let Some(range) = original_range(offsets, range) {
                mark(&mut visibility, range, state);
            }
        };
        for range in argv_echoes(decoded, echoes.args, truncated, evidence) {
            mark_decoded(range, Visibility::Redact);
        }
        for range in credential_runs(decoded, credentials, wrapped, evidence) {
            mark_decoded(range, Visibility::Redact);
        }
        for found in urls.find_iter(decoded) {
            mark_url(found, &mut mark_decoded);
        }
    }
    for found in urls.find_iter(text) {
        mark_url(found, |range, state| mark(&mut visibility, range, state));
    }
    for range in credential_echoes(text, echoes.credentials, truncated) {
        hide(&mut visibility, range);
    }
    if let Some((decoded, offsets)) = &decoded {
        for range in credential_echoes(decoded, echoes.credentials, truncated) {
            if let Some(range) = original_range(offsets, range) {
                hide(&mut visibility, range);
            }
        }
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

/// Redacts what `range` still shows; bytes already removed stay removed.
fn hide(visibility: &mut [Visibility], range: Range<usize>) {
    for byte in visibility.get_mut(range).into_iter().flatten() {
        if matches!(*byte, Visibility::Keep) {
            *byte = Visibility::Redact;
        }
    }
}

/// The original text's range for a range of its decoded form
/// ([`decode_ascii_escapes`]).
fn original_range(offsets: &[usize], range: Range<usize>) -> Option<Range<usize>> {
    Some(*offsets.get(range.start)?..*offsets.get(range.end)?)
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

/// When gh echoes a request parameter, a header value, a query value
/// supplied in argv, or a title, body, label or comment, remove it even if
/// it has no credential prefix. A search's text is removed in more forms
/// ([`search_forms`]).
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

/// The texts of a call's search that gh sends and an error can echo: each
/// query word of a `gh search` call ([`super::search_terms`]), and each
/// `-S`/`--search` value in every spelling pflag reads (`-Sx`, `-S=x`,
/// `-S x`, `--search=x`, `--search x`).
fn search_texts(args: &[String]) -> Vec<&str> {
    let flags = ["-S", "--search"];
    let mut texts = super::search_terms(args);
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if let Some((_, attached)) = super::find_value_flag(&flags.iter().copied(), word, true) {
            texts.extend(attached.or_else(|| words.next().map(String::as_str)));
        }
    }
    texts.retain(|text| !text.is_empty());
    texts
}

/// The fewest characters of a search text's letter run that is searched for
/// wherever it stands, inside a longer word too.
const RUN_MIN: usize = 3;

/// Each form in which an error can echo a search text ([`search_texts`]):
/// the text; the text as Go's `%q` writes it inside its quotes, which gh
/// uses for a term holding a space, a quote or a line break (gh 2.106.1
/// `pkg/search/query.go` `quote`); each of those JSON-escaped, with and
/// without `\u` escapes for non-ASCII letters; and each run of at least
/// [`RUN_MIN`] letters or digits, in Unicode and in ASCII, so a form that
/// knives does not build still loses the text's words.
fn search_forms(args: &[String]) -> Vec<String> {
    let mut forms = Vec::new();
    for text in search_texts(args) {
        for form in [text.to_owned(), go_quoted(text)] {
            forms.push(json_escaped(&form, false));
            forms.push(json_escaped(&form, true));
            forms.push(form);
        }
        for ascii in [false, true] {
            forms.extend(
                text.split(|ch: char| {
                    !(if ascii {
                        ch.is_ascii_alphanumeric()
                    } else {
                        ch.is_alphanumeric()
                    })
                })
                .filter(|run| run.chars().count() >= RUN_MIN)
                .map(str::to_owned),
            );
        }
    }
    forms.retain(|form| !form.is_empty());
    forms.sort();
    forms.dedup();
    forms
}

/// `text` as Go's `strconv.Quote` writes it, less the quotes around it: a
/// quote and a backslash escaped, a control character as its escape.
fn go_quoted(text: &str) -> String {
    use std::fmt::Write as _;
    let mut quoted = String::with_capacity(text.len());
    for ch in text.chars() {
        let code = u32::from(ch);
        let _ = match ch {
            '"' => quoted.write_str("\\\""),
            '\\' => quoted.write_str("\\\\"),
            '\u{7}' => quoted.write_str("\\a"),
            '\u{8}' => quoted.write_str("\\b"),
            '\u{c}' => quoted.write_str("\\f"),
            '\n' => quoted.write_str("\\n"),
            '\r' => quoted.write_str("\\r"),
            '\t' => quoted.write_str("\\t"),
            '\u{b}' => quoted.write_str("\\v"),
            '\0'..='\u{1f}' | '\u{7f}' => write!(quoted, "\\x{code:02x}"),
            ch if ch.is_control() || (ch.is_whitespace() && ch != ' ') => {
                if code > 0xffff {
                    write!(quoted, "\\U{code:08x}")
                } else {
                    write!(quoted, "\\u{code:04x}")
                }
            }
            ch => quoted.write_char(ch),
        };
    }
    quoted
}

/// `text` as a JSON string holds it, less the quotes around it, with each
/// non-ASCII character as its `\u` escapes when `ascii` is set.
fn json_escaped(text: &str, ascii: bool) -> String {
    use std::fmt::Write as _;
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        let _ = match ch {
            '"' => escaped.write_str("\\\""),
            '\\' => escaped.write_str("\\\\"),
            '\n' => escaped.write_str("\\n"),
            '\r' => escaped.write_str("\\r"),
            '\t' => escaped.write_str("\\t"),
            '\u{8}' => escaped.write_str("\\b"),
            '\u{c}' => escaped.write_str("\\f"),
            '\0'..='\u{1f}' => write!(escaped, "\\u{:04x}", u32::from(ch)),
            ch if ascii && !ch.is_ascii() => ch
                .encode_utf16(&mut [0; 2])
                .iter()
                .try_for_each(|unit| write!(escaped, "\\u{unit:04x}")),
            ch => escaped.write_char(ch),
        };
    }
    escaped
}

/// Where `value` appears in `text`, each with whether it is the start of
/// `value` cut off at the end of a truncated `text`.
fn echo_ranges<'a>(
    text: &'a str,
    value: &'a str,
    truncated: bool,
) -> impl Iterator<Item = (Range<usize>, bool)> + 'a {
    let clipped = truncated.then(|| clipped_echo(text, value)).flatten();
    text.match_indices(value)
        .map(|(start, _)| (start..start + value.len(), false))
        .chain(clipped.map(|start| (start..text.len(), true)))
}

/// The request values of `args` that `text` echoes, less the bytes of
/// GitHub's limit wording, which a short value such as a count can match.
/// A search's form of [`RUN_MIN`] characters or more is removed wherever it
/// stands, inside a longer word too.
fn argv_echoes(
    text: &str,
    args: &[String],
    truncated: bool,
    evidence: &Regex,
) -> Vec<Range<usize>> {
    let mut echoed = vec![false; text.len()];
    let searched = search_forms(args);
    let values = request_values(args)
        .map(|value| (value, false))
        .chain(searched.iter().map(|form| (form.as_str(), true)));
    for (value, search) in values {
        let anywhere = value.len() >= 8 || (search && value.chars().count() >= RUN_MIN);
        for (range, clipped) in echo_ranges(text, value, truncated) {
            // A short argument inside a longer word is likely that word.
            if (clipped || anywhere || !embedded_in_word(text, &range))
                && let Some(bytes) = echoed.get_mut(range)
            {
                bytes.fill(true);
            }
        }
    }
    for found in evidence.find_iter(text) {
        if let Some(bytes) = echoed.get_mut(found.range()) {
            bytes.fill(false);
        }
    }
    let mut runs = Vec::new();
    let mut start = None;
    for (at, flag) in echoed.into_iter().chain([false]).enumerate() {
        match (flag, start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                runs.push(from..at);
                start = None;
            }
            _ => {}
        }
    }
    runs
}

/// Where `text` holds a credential's value, whatever surrounds it, as it is
/// or in a base64 form ([`credential_forms`]).
fn credential_echoes(text: &str, credentials: &[String], truncated: bool) -> Vec<Range<usize>> {
    credentials
        .iter()
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .flat_map(credential_forms)
        .flat_map(|form| {
            echo_ranges(text, &form, truncated)
                .map(|(range, _)| range)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The fewest characters of a base64 fragment searched for: a shorter one
/// would match unrelated text.
const FRAGMENT_MIN: usize = 8;

/// `value` and its base64 forms, standard and URL-safe, padded and not: of
/// the value alone, of the `x-access-token:<value>` pair gh's git credential
/// helper answers with, and, at each of the three byte alignments, the
/// characters that encode only the value's bytes, so a pair with any other
/// prefix is found too.
pub(super) fn credential_forms(value: &str) -> Vec<String> {
    let mut forms = vec![value.to_owned()];
    for plain in [value.to_owned(), format!("x-access-token:{value}")] {
        for url_safe in [false, true] {
            let padded = base64(plain.as_bytes(), url_safe);
            forms.push(padded.trim_end_matches('=').to_owned());
            forms.push(padded);
        }
    }
    for shift in 0..3 {
        let mut shifted = vec![0_u8; shift];
        shifted.extend_from_slice(value.as_bytes());
        let first = (shift * 8).div_ceil(6);
        let end = shifted.len() * 8 / 6;
        for url_safe in [false, true] {
            let encoded = base64(&shifted, url_safe);
            if let Some(fragment) = encoded
                .get(first..end)
                .filter(|fragment| fragment.len() >= FRAGMENT_MIN)
            {
                forms.push(fragment.to_owned());
            }
        }
    }
    forms.retain(|form| !form.is_empty());
    forms.sort();
    forms.dedup();
    forms
}

/// RFC 4648 base64 of `bytes`, padded, in the URL-safe alphabet when asked.
fn base64(bytes: &[u8], url_safe: bool) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = chunk.iter().enumerate().fold(0_u32, |word, (at, &byte)| {
            word | (u32::from(byte) << (16 - 8 * at))
        });
        for index in 0..4 {
            if index > chunk.len() {
                encoded.push('=');
                continue;
            }
            let sextet = usize::try_from((word >> (18 - 6 * index)) & 63).unwrap_or_default();
            let symbol = ALPHABET.get(sextet).copied().unwrap_or(b'=');
            encoded.push(match (url_safe, symbol) {
                (true, b'+') => '-',
                (true, b'/') => '_',
                (_, symbol) => char::from(symbol),
            });
        }
    }
    encoded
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

    #[test]
    fn a_percent_encoded_credential_without_a_prefix_is_removed() {
        let credentials = ["Zq7".to_owned(), "tok+1/2=".to_owned()];
        let echoes = Echoes {
            args: &[],
            credentials: &credentials,
        };
        let kept = scrub(
            "API rate limit exceeded for %5Aq7 and tok%2B1%2F2%3D.",
            echoes,
            false,
        );
        for shown in ["%5Aq7", "Zq7", "tok%2B1%2F2%3D", "tok+1/2="] {
            assert!(!kept.contains(shown), "{kept}");
        }
        assert!(kept.starts_with("API rate limit exceeded for "), "{kept}");
    }

    #[test]
    fn a_credential_inside_github_s_limit_wording_is_removed() {
        let credentials = ["12345".to_owned()];
        let echoes = Echoes {
            args: &[],
            credentials: &credentials,
        };
        let kept = scrub(
            "API rate limit exceeded for installation ID 12345.",
            echoes,
            false,
        );
        assert!(!kept.contains("12345"), "{kept}");
        assert!(
            kept.starts_with("API rate limit exceeded for installation ID "),
            "{kept}"
        );
    }

    #[test]
    fn an_argument_inside_github_s_limit_wording_is_kept() {
        let args = ["api".to_owned(), "-f".to_owned(), "id=170684165".to_owned()];
        let echoes = Echoes {
            args: &args,
            credentials: &[],
        };
        let message = "API rate limit exceeded for installation ID 170684165.";
        assert_eq!(scrub(message, echoes, false), message);
    }

    #[test]
    fn a_search_s_query_text_that_an_error_echoes_is_removed() {
        // Given: a search error that echoes the query, as GitHub's 422 does,
        // for the call as knives reads it and as the caller wrote it.
        let message = "Invalid search proof-marker-56a07b by octocat";
        for call in [
            &[
                "search",
                "issues",
                "--owner",
                "octocat",
                "proof-marker-56a07b",
            ][..],
            &[
                "search",
                "--help=false",
                "issues",
                "proof-marker-56a07b",
                "--owner",
                "octocat",
            ],
            &[
                "--help=false",
                "search",
                "-L",
                "1",
                "issues",
                "--",
                "proof-marker-56a07b",
            ],
            &["issue", "list", "--search", "proof-marker-56a07b"],
        ] {
            let args: Vec<String> = call.iter().map(|word| (*word).to_owned()).collect();
            let echoes = Echoes {
                args: &args,
                credentials: &[],
            };

            // Then: the query text is gone, and a flag's value is kept.
            let kept = scrub(message, echoes, false);
            assert!(!kept.contains("proof-marker"), "{call:?}: {kept}");
            assert!(kept.contains("octocat"), "{call:?}: {kept}");
        }

        // Control: a call whose words are no search query keeps the text.
        let args: Vec<String> = ["api", "repos/octocat/x"].map(str::to_owned).to_vec();
        let echoes = Echoes {
            args: &args,
            credentials: &[],
        };
        assert_eq!(scrub(message, echoes, false), message);
    }

    #[test]
    fn a_search_term_is_removed_in_every_form_an_error_can_echo() {
        // Given: a search term with a quote, a backslash and a non-ASCII
        // letter. gh writes it into `q` quoted as Go's %q does
        // (`pkg/search/query.go` `quote`), and the review's loopback fixture
        // answered 422 with that decoded `q` in its message, JSON-escaped by
        // Python's json.dumps (ensure_ascii).
        let term = "sentinel\"pr\u{ed}vate\\marker";
        let words = ["--owner=octocat", "search", "issues", term].map(str::to_owned);
        let args = super::super::as_gh_reads(&words).into_owned();
        let echoes = Echoes {
            args: &args,
            credentials: &[],
        };
        let body =
            br#"{"message": "Invalid search \"sentinel\\\"pr\u00edvate\\\\marker\" user:octocat"}"#;
        let json: Value = serde_json::from_slice(body).expect("fixture JSON");

        // When: knives keeps the body's fields, and scrubs the same echo as
        // raw JSON text and as gh's quoted form alone.
        let kept = body_fields(&json, false, None, echoes).expect("fields");
        let raw = scrub(
            r#"q=\"sentinel\\\"pr\u00edvate\\\\marker\" user:octocat"#,
            echoes,
            false,
        );
        let quoted = scrub(
            "Invalid search \"sentinel\\\"pr\u{ed}vate\\\\marker\"",
            echoes,
            false,
        );

        // Then: no run of the term's letters survives, and the owner and
        // GitHub's own words do.
        for text in [&kept, &raw, &quoted] {
            for run in ["sentinel", "pr\u{ed}vate", "vate", "marker"] {
                assert!(!text.contains(run), "{run}: {text}");
            }
            assert!(text.contains(REDACTED), "{text}");
        }
        assert!(kept.contains("Invalid search"), "{kept}");
        assert!(kept.contains("octocat"), "{kept}");
        assert!(raw.contains("octocat"), "{raw}");

        // And: a short term is removed in its quoted form too.
        let words = ["search", "issues", "x\"y"].map(str::to_owned);
        let echoes = Echoes {
            args: &words,
            credentials: &[],
        };
        let kept = scrub(r#"Invalid search "x\"y" now"#, echoes, false);
        assert!(!kept.contains(r#"x\"y"#), "{kept}");
        assert!(kept.contains("Invalid search"), "{kept}");

        // And: a `--search` value is removed in each spelling pflag reads.
        let message = "Invalid search proof-marker-56a07b by octocat";
        for search in [
            &["-Sproof-marker-56a07b"][..],
            &["-S=proof-marker-56a07b"],
            &["--search=proof-marker-56a07b"],
            &["-S", "proof-marker-56a07b"],
            &["--search", "proof-marker-56a07b"],
        ] {
            let mut args = vec!["issue".to_owned(), "list".to_owned()];
            args.extend(search.iter().map(|word| (*word).to_owned()));
            let echoes = Echoes {
                args: &args,
                credentials: &[],
            };
            let kept = scrub(message, echoes, false);
            assert!(!kept.contains("proof-marker"), "{search:?}: {kept}");
            assert!(!kept.contains("56a07b"), "{search:?}: {kept}");
            assert!(kept.contains("octocat"), "{search:?}: {kept}");
        }
    }

    #[test]
    fn a_credential_in_base64_is_removed() {
        let credentials = ["Opaque~Cred??>>".to_owned()];
        let echoes = Echoes {
            args: &[],
            credentials: &credentials,
        };
        // Standard and URL-safe, the value alone and gh's git credential
        // pair, and a pair with another user (python3 base64 module).
        for encoded in [
            "T3BhcXVlfkNyZWQ/Pz4+",
            "T3BhcXVlfkNyZWQ_Pz4-",
            "eC1hY2Nlc3MtdG9rZW46T3BhcXVlfkNyZWQ/Pz4+",
            "eC1hY2Nlc3MtdG9rZW46T3BhcXVlfkNyZWQ_Pz4-",
            "c29tZW9uZTpPcGFxdWV+Q3JlZD8/Pj4=",
        ] {
            let kept = scrub(
                &format!("GitHub said {encoded} for this call"),
                echoes,
                false,
            );
            assert!(kept.contains(REDACTED), "{kept}");
            for shown in [encoded, "T3BhcXVlfkNyZWQ", "PcGFxdWV+Q3JlZD8/Pj"] {
                assert!(!kept.contains(shown), "{kept}");
            }
            assert!(kept.starts_with("GitHub said "), "{kept}");
        }
    }

    #[test]
    fn base64_matches_rfc_4648() {
        for (plain, standard, url_safe) in [
            ("", "", ""),
            ("f", "Zg==", "Zg=="),
            ("fo", "Zm8=", "Zm8="),
            ("foo", "Zm9v", "Zm9v"),
            (
                "Opaque~Cred??>>",
                "T3BhcXVlfkNyZWQ/Pz4+",
                "T3BhcXVlfkNyZWQ_Pz4-",
            ),
        ] {
            assert_eq!(base64(plain.as_bytes(), false), standard);
            assert_eq!(base64(plain.as_bytes(), true), url_safe);
        }
    }
}
