use std::borrow::Cow;

const SENSITIVE_KEYS: &[&str] = &[
    "api_key",
    "apikey",
    "access_token",
    "auth_token",
    "secret_key",
    "secret_token",
    "client_secret",
    "private_key",
    "password",
    "passwd",
    "database_url",
    "authorization",
    "token",
    "secret",
    "credential",
    "credentials",
    "signature",
];

/// Mask recognizable credentials while preserving line count and UTF-8 boundaries.
/// Run on complete input before extracting passages or truncating context.
pub fn redact_sensitive(input: &str) -> String {
    redact_sensitive_cow(input).into_owned()
}

/// Like [`redact_sensitive`], returning a borrowed slice without allocation when nothing matches.
pub fn redact_sensitive_cow(input: &str) -> Cow<'_, str> {
    if !may_contain_sensitive(input) {
        return Cow::Borrowed(input);
    }
    let mut output: Option<String> = None;
    let mut copied = 0usize;
    let mut line_start = 0usize;
    let mut inside_private_key = false;
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for line in input.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let ending = &line[body.len()..];
        let is_pk_marker = body.contains("-----") && contains_ascii_ci(body, b"private key-----");
        if is_pk_marker && contains_ascii_ci(body, b"-----begin") {
            inside_private_key = true;
        }
        if inside_private_key {
            let out = output.get_or_insert_with(|| {
                let mut s = String::with_capacity(input.len());
                s.push_str(&input[..copied]);
                s
            });
            out.push_str("[REDACTED PRIVATE KEY]");
            out.push_str(ending);
            if is_pk_marker && contains_ascii_ci(body, b"-----end") {
                inside_private_key = false;
            }
        } else {
            spans.clear();
            collect_line_spans(body, &mut spans);
            if spans.is_empty() {
                if let Some(out) = output.as_mut() {
                    out.push_str(line);
                }
            } else {
                merged.clear();
                spans.sort_unstable();
                for (start, end) in spans.drain(..) {
                    if let Some(previous) = merged.last_mut()
                        && start <= previous.1
                    {
                        previous.1 = previous.1.max(end);
                    } else {
                        merged.push((start, end));
                    }
                }
                let out = output.get_or_insert_with(|| {
                    let mut s = String::with_capacity(input.len());
                    s.push_str(&input[..copied]);
                    s
                });
                let mut line_copied = 0usize;
                for (start, end) in merged.drain(..) {
                    out.push_str(&body[line_copied..start]);
                    out.push_str("[REDACTED]");
                    line_copied = end;
                }
                out.push_str(&body[line_copied..]);
                out.push_str(ending);
            }
        }
        line_start += line.len();
        copied = line_start;
    }
    match output {
        Some(out) => Cow::Owned(out),
        None => Cow::Borrowed(input),
    }
}

fn may_contain_sensitive(input: &str) -> bool {
    input
        .as_bytes()
        .iter()
        .any(|b| matches!(b, b'=' | b':' | b'-' | b'_'))
        || contains_ascii_ci(input, b"bearer")
        || contains_ascii_ci(input, b"basic")
}

fn contains_ascii_ci(haystack: &str, needle_lower: &[u8]) -> bool {
    let h = haystack.as_bytes();
    if needle_lower.is_empty() || h.len() < needle_lower.len() {
        return false;
    }
    h.windows(needle_lower.len())
        .any(|window| window.eq_ignore_ascii_case(needle_lower))
}

fn collect_line_spans(line: &str, spans: &mut Vec<(usize, usize)>) {
    // URI user information is sensitive even without a DATABASE_URL label.
    for (offset, _) in line.match_indices("://") {
        let start = offset + 3;
        let rest = &line[start..];
        let end = rest
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '/' | '?' | '#' | '\'' | '"' | '`'))
            .unwrap_or(rest.len());
        if let Some(at) = rest[..end].rfind('@')
            && &rest[..at] != "[REDACTED]"
        {
            spans.push((start, start + at));
        }
        let url_end = rest
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '\'' | '"' | '`'))
            .unwrap_or(rest.len());
        if let Some(query_start) = rest[..url_end].find('?') {
            let query = &rest[query_start + 1..url_end];
            let query = query.split('#').next().unwrap_or_default();
            let mut pair_start = start + query_start + 1;
            for pair in query.split('&') {
                // Decode percent escapes in credential names.
                if let Some((key, value)) = pair.split_once('=')
                    && let Some((key, _)) = form_urlencoded::parse(key.as_bytes()).next()
                    && is_sensitive_key_raw(&key)
                    && !value.is_empty()
                    && value != "[REDACTED]"
                {
                    spans.push((
                        pair_start + pair.len() - value.len(),
                        pair_start + pair.len(),
                    ));
                }
                pair_start += pair.len() + 1;
            }
        }
    }
    let mut cursor = 0;
    while cursor < line.len() {
        let character = line[cursor..].chars().next().expect("character boundary");
        if !character.is_ascii_alphanumeric() && character != '_' {
            cursor += character.len_utf8();
            continue;
        }
        let start = cursor;
        while cursor < line.len() && identifier_byte(line.as_bytes()[cursor]) {
            cursor += 1;
        }
        let word = &line[start..cursor];
        if is_sensitive_key_raw(word) {
            let mut value_start = cursor;
            // Quoted keys in JSON, YAML, TOML, and source object literals.
            if matches!(line.as_bytes().get(value_start), Some(b'\'' | b'"')) {
                value_start += 1;
            }
            value_start = skip_space(line, value_start);
            if matches!(line.as_bytes().get(value_start), Some(b'=' | b':')) {
                value_start = skip_space(line, value_start + 1);
                let in_query = matches!(
                    line.as_bytes().get(start.wrapping_sub(1)),
                    Some(b'?' | b'&')
                );
                let span = if in_query {
                    let value = &line[value_start..];
                    let end = value.find(['&', '#']).unwrap_or(value.len());
                    (!value.is_empty() && !value.starts_with("[REDACTED]"))
                        .then_some((value_start, value_start + end))
                } else {
                    value_span(line, value_start)
                };
                if let Some(span) = span {
                    spans.push(span);
                }
            }
        }
        if word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic") {
            let value_start = skip_space(line, cursor);
            if value_start > cursor
                && let Some(span) = value_span(line, value_start)
            {
                spans.push(span);
            }
        }
        if ["sk-", "ghp_", "github_pat_", "glpat-", "xoxb-", "xoxp-"]
            .iter()
            .any(|prefix| word.starts_with(prefix))
            && word.len() > 12
        {
            spans.push((start, cursor));
        }
    }
}

fn identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn is_sensitive_key_raw(word: &str) -> bool {
    let bytes = word.as_bytes();
    SENSITIVE_KEYS.iter().any(|sensitive| {
        let s = sensitive.as_bytes();
        // Exact match (case-insensitive, '-' treated as '_')
        if bytes.len() == s.len()
            && bytes.iter().zip(s).all(|(&a, &b)| {
                let a = if a == b'-' {
                    b'_'
                } else {
                    a.to_ascii_lowercase()
                };
                a == b
            })
        {
            return true;
        }
        // Compact match (ignoring '_' and '-')
        let mut bi = bytes
            .iter()
            .map(|&c| {
                if c == b'-' {
                    b'_'
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .filter(|&c| c != b'_');
        let mut si = s.iter().copied().filter(|&c| c != b'_');
        loop {
            match (bi.next(), si.next()) {
                (Some(a), Some(b)) if a == b => {}
                (None, None) => return true,
                _ => return false,
            }
        }
    }) || SENSITIVE_KEYS.iter().any(|sensitive| {
        // Suffix after '_' or '-'
        let s = sensitive.as_bytes();
        if bytes.len() <= s.len() {
            return false;
        }
        let split = bytes.len() - s.len();
        matches!(bytes[split - 1], b'_' | b'-')
            && bytes[split..].iter().zip(s).all(|(&a, &b)| {
                let a = if a == b'-' {
                    b'_'
                } else {
                    a.to_ascii_lowercase()
                };
                a == b
            })
    })
}

fn skip_space(line: &str, start: usize) -> usize {
    start
        + line[start..]
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .map(char::len_utf8)
            .sum::<usize>()
}

fn value_span(line: &str, start: usize) -> Option<(usize, usize)> {
    let rest = &line[start..];
    if rest.is_empty() || rest.starts_with("[REDACTED]") {
        return None;
    }
    if let Some(quote @ ('\'' | '"')) = rest.chars().next() {
        let mut escaped = false;
        for (offset, character) in rest[1..].char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if character == '\\' {
                escaped = true;
                continue;
            }
            if character == quote {
                let end = start + 1 + offset;
                return (end > start + 1 && &line[start + 1..end] != "[REDACTED]")
                    .then_some((start + 1, end));
            }
        }
        return Some((start + 1, line.len()));
    }
    // Authorization includes a scheme followed by its credential.
    if rest
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("bearer "))
        || rest
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("basic "))
    {
        return value_span(line, skip_space(line, start + rest.find(' ').unwrap_or(0)));
    }
    let end = rest
        .char_indices()
        .find(|(_, ch)| {
            ch.is_whitespace() || matches!(ch, ',' | ';' | '}' | ']' | '\'' | '"' | '`')
        })
        .map_or(line.len(), |(offset, _)| start + offset);
    (end > start).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redacts_common_secret_forms() {
        let input = "Authorization: Bearer secret-token\nAPI_KEY=abc123\nerror uses sk-123456789012345\nGITHUB_TOKEN=ghp_1234567890abcdef\nSECRET_KEY=supersecret123";
        let redacted = redact_sensitive(input);
        for value in [
            "secret-token",
            "abc123",
            "sk-123456789012345",
            "ghp_1234567890abcdef",
            "supersecret123",
        ] {
            assert!(!redacted.contains(value));
        }
        assert!(redacted.contains("[REDACTED]"));
    }

    #[test]
    fn redacts_query_credentials_with_encoded_and_camel_case_keys() {
        for key in [
            "api%5Fkey",
            "accessToken",
            "credential",
            "api-key",
            "X-Amz-Signature",
        ] {
            let input =
                format!("https://example.invalid/v1?{key}=private-query-value&model=public");
            let redacted = redact_sensitive(&input);
            assert!(!redacted.contains("private-query-value"), "{key}");
            assert!(redacted.contains("model=public"));
            assert_eq!(redact_sensitive(&redacted), redacted);
        }
    }

    #[test]
    fn redact_sensitive_cow_borrows_clean_text_without_allocation() {
        let clean = "Rust E0382 borrow of moved value in src/main.rs:10";
        assert!(matches!(redact_sensitive_cow(clean), Cow::Borrowed(_)));
        let with_url = "Visit https://example.com/docs/page for details";
        assert!(matches!(redact_sensitive_cow(with_url), Cow::Borrowed(_)));
        let secret = "Authorization: Bearer tok-12345";
        assert!(matches!(redact_sensitive_cow(secret), Cow::Owned(_)));
        assert!(!redact_sensitive_cow(secret).contains("tok-12345"));
    }
}
