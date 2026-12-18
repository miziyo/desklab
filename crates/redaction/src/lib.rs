//! Secret redaction. Runs once, when an event is written. Stored data is never re-scanned on read.
//!
//! The patterns target well-known credential formats. They are deliberately conservative: a
//! false negative leaks a secret into local history, a false positive only hides some text.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

pub const MASK: &str = "[REDACTED]";

struct Rule {
    re: Regex,
    /// Capture group that holds the secret. 0 = whole match.
    group: usize,
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let r = |pattern: &str, group: usize| Rule { re: Regex::new(pattern).expect("valid redaction regex"), group };
    vec![
        // PEM private keys.
        r(r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----", 0),
        // Provider API keys with recognisable prefixes.
        r(r"\bsk-ant-[A-Za-z0-9_\-]{20,}", 0),
        r(r"\bsk-(?:proj-|live-|test-)?[A-Za-z0-9_\-]{20,}", 0),
        r(r"\bgh[pousr]_[A-Za-z0-9]{30,}", 0),
        r(r"\bgithub_pat_[A-Za-z0-9_]{40,}", 0),
        r(r"\bxox[abprs]-[A-Za-z0-9\-]{10,}", 0),
        r(r"\bAKIA[0-9A-Z]{16}\b", 0),
        r(r"\bAIza[0-9A-Za-z_\-]{35}\b", 0),
        r(r"\bhf_[A-Za-z0-9]{30,}", 0),
        r(r"\beyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}", 0), // JWT
        // Authorization headers.
        r(r"(?i)\b(?:authorization|proxy-authorization)\s*:\s*(?:bearer|basic|token)\s+([A-Za-z0-9._~+/=\-]{12,})", 1),
        r(r"(?i)\bbearer\s+([A-Za-z0-9._~+/=\-]{20,})", 1),
        // Credentials in URLs: scheme://user:password@host
        r(r"\b[a-z][a-z0-9+.\-]*://[^\s/:@]+:([^\s/@]{3,})@", 1),
        // key=value / key: value assignments with secret-looking key names.
        r(
            r#"(?i)\b[A-Z0-9_\-]*(?:api[_\-]?key|secret|token|passw(?:or)?d|pwd|private[_\-]?key|access[_\-]?key|client[_\-]?secret)[A-Z0-9_\-]*\s*[:=]\s*["']?([^\s"',;]{8,})"#,
            1,
        ),
    ]
});

/// Replace secrets in one string. Returns the input unchanged (no allocation) when nothing matches.
pub fn redact_str(input: &str) -> std::borrow::Cow<'_, str> {
    let mut out: Option<String> = None;
    for rule in RULES.iter() {
        let current = out.as_deref().unwrap_or(input);
        if !rule.re.is_match(current) {
            continue;
        }
        let mut result = String::with_capacity(current.len());
        let mut last = 0;
        for caps in rule.re.captures_iter(current) {
            let Some(m) = caps.get(rule.group) else { continue };
            if m.as_str() == MASK {
                continue;
            }
            result.push_str(&current[last..m.start()]);
            result.push_str(MASK);
            last = m.end();
        }
        result.push_str(&current[last..]);
        out = Some(result);
    }
    match out {
        Some(s) => std::borrow::Cow::Owned(s),
        None => std::borrow::Cow::Borrowed(input),
    }
}

/// Redact every string inside a JSON value, in place. Returns how many strings changed.
pub fn redact_json(value: &mut Value) -> usize {
    match value {
        Value::String(s) => {
            if let std::borrow::Cow::Owned(new) = redact_str(s) {
                *s = new;
                1
            } else {
                0
            }
        }
        Value::Array(items) => items.iter_mut().map(redact_json).sum(),
        Value::Object(map) => map.values_mut().map(redact_json).sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_known_formats() {
        let cases = [
            "key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123",
            "token ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "aws AKIAABCDEFGHIJKLMNOP here",
            "Authorization: Bearer abcdefghijklmnop1234",
            "postgres://admin:hunter2pass@db.local/x",
            "OPENAI_API_KEY=abcd1234efgh5678",
            "password: \"correct-horse-battery\"",
        ];
        for c in cases {
            let out = redact_str(c);
            assert!(out.contains(MASK), "not masked: {c} -> {out}");
        }
    }

    #[test]
    fn keeps_normal_text() {
        let cases = [
            "The token count was 1234 for this turn.",
            "Use the passwd command to change it.",
            "https://example.com/path?q=1",
            "Context window: 100000 tokens (14% used)",
        ];
        for c in cases {
            assert_eq!(redact_str(c), c, "changed: {c}");
        }
    }

    #[test]
    fn redacts_nested_json() {
        let mut v = serde_json::json!({ "a": ["x", { "b": "API_KEY=supersecretvalue1" }], "n": 3 });
        assert_eq!(redact_json(&mut v), 1);
        assert!(v.to_string().contains(MASK));
        assert!(!v.to_string().contains("supersecretvalue1"));
    }
}
