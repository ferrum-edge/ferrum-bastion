//! Secret values held in memory and redaction of captured tool output.

use base64::Engine as _;
use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, Mutex};

pub const REDACTED: &str = "[REDACTED]";

/// A resolved secret value. `Debug`/`Display` never print the value.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    pub fn new(v: impl Into<String>) -> Self {
        SecretValue(v.into())
    }
    /// The plaintext, for handing to a secret store or child-process environment only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Shared set of every secret value resolved in this process; redacts them (and their
/// base64 forms, as printed by `kubectl`) from any text before display or recording.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    values: Arc<Mutex<BTreeSet<String>>>,
}

/// Values shorter than this are not redacted (they would mangle unrelated output); every
/// secret Bastion generates or requires is at least 16 characters.
const MIN_LEN: usize = 6;

/// Lines of a multi-line value shorter than this are not registered on their own (a short
/// line, like the tail of a PEM body, would mangle unrelated output).
const MIN_LINE_LEN: usize = 16;

impl Redactor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a value, its trimmed form and the base64 encodings of both (Secret manifests
    /// encode the value exactly as resolved, trailing newline included). A multi-line value
    /// (a PEM key, a certificate bundled with its key) also registers each of its lines,
    /// trimmed, of at least [`MIN_LINE_LEN`] characters, except PEM armor lines (`-----...`):
    /// raw tool output may render it indented, with CRLF line ends or JSON-escaped (`\n`), and
    /// then the value as a whole never matches.
    pub fn add(&self, value: &str) {
        let v = value.trim();
        if v.len() < MIN_LEN {
            return;
        }
        let b64 = |x: &str| base64::engine::general_purpose::STANDARD.encode(x.as_bytes());
        let mut set = self.values.lock().unwrap_or_else(|e| e.into_inner());
        set.insert(v.to_string());
        set.insert(b64(v));
        if v != value {
            set.insert(value.to_string());
            set.insert(b64(value));
        }
        if v.contains('\n') {
            for line in v.lines().map(str::trim) {
                if line.len() >= MIN_LINE_LEN && !line.starts_with("-----") {
                    set.insert(line.to_string());
                }
            }
        }
    }

    pub fn add_secret(&self, s: &SecretValue) {
        self.add(s.expose());
    }

    pub fn redact(&self, text: &str) -> String {
        let set = self.values.lock().unwrap_or_else(|e| e.into_inner());
        let mut values: Vec<&String> = set.iter().collect();
        // Longest first so a secret containing another secret is fully replaced.
        values.sort_by_key(|v| std::cmp::Reverse(v.len()));
        let mut out = text.to_string();
        for v in values {
            if out.contains(v.as_str()) {
                out = out.replace(v.as_str(), REDACTED);
            }
        }
        out
    }

    /// Redact every string (and object key) of a JSON document.
    pub fn redact_value(&self, v: &serde_json::Value) -> serde_json::Value {
        use serde_json::Value;
        match v {
            Value::String(s) => Value::String(self.redact(s)),
            Value::Array(items) => {
                Value::Array(items.iter().map(|i| self.redact_value(i)).collect())
            }
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, x)| (self.redact(k), self.redact_value(x)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    pub fn len(&self) -> usize {
        self.values.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_plain_and_base64() {
        let r = Redactor::new();
        r.add("s3cr3t-value-123456");
        let b64 = base64::engine::general_purpose::STANDARD.encode("s3cr3t-value-123456");
        let text = format!("error: token s3cr3t-value-123456 invalid; data: {b64}");
        let out = r.redact(&text);
        assert!(!out.contains("s3cr3t"));
        assert!(!out.contains(&b64));
        assert_eq!(out.matches(REDACTED).count(), 2);
    }

    #[test]
    fn untrimmed_values_and_their_base64_are_redacted() {
        let r = Redactor::new();
        r.add("file-secret-0123456789\n");
        let enc = |x: &str| base64::engine::general_purpose::STANDARD.encode(x);
        let text = format!(
            "{} {} {}",
            enc("file-secret-0123456789\n"),
            enc("file-secret-0123456789"),
            "file-secret-0123456789"
        );
        let out = r.redact(&text);
        assert_eq!(out, format!("{REDACTED} {REDACTED} {REDACTED}"));
    }

    #[test]
    fn json_strings_with_escapes_are_redacted() {
        let r = Redactor::new();
        r.add("-----BEGIN PRIVATE KEY-----\nabcdefghijkl\n-----END PRIVATE KEY-----\n"); // gitleaks:allow (test stand-in, not a key)
        let v = serde_json::json!({"detail": ["key: -----BEGIN PRIVATE KEY-----\nabcdefghijkl\n-----END PRIVATE KEY-----\n"]});
        let out = serde_json::to_string(&r.redact_value(&v)).unwrap();
        assert!(!out.contains("abcdefghijkl"), "{out}");
    }

    /// A multi-line value rendered differently than registered (indented in YAML, CRLF line
    /// ends, JSON-escaped `\n` in raw tool output) is still redacted line by line; PEM armor
    /// and short lines are not registered on their own.
    #[test]
    fn multi_line_values_are_redacted_in_any_rendering() {
        let body = [
            "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7",
            "q2VfS0dFPmCEsI+y1kXo3wJbXl5WnB0xv6bTq8dR9a1u2fQYzHk",
            "shortline",
        ];
        let key = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            body.join("\n")
        );
        let r = Redactor::new();
        r.add(&key);
        let indented = format!(
            "data:\n  tls.key: |\n    {}\n",
            key.lines().collect::<Vec<_>>().join("\n    ")
        );
        let crlf = key.replace('\n', "\r\n");
        let escaped = serde_json::to_string(&key).unwrap();
        assert!(escaped.contains("\\n"), "{escaped}");
        for text in [indented, crlf, escaped] {
            let out = r.redact(&format!("error: {text} rejected"));
            for line in &body[..2] {
                assert!(!out.contains(line), "{line} leaked:\n{out}");
            }
            // Armor lines are public framing and stay readable; short lines are not registered.
            assert!(out.contains("BEGIN PRIVATE KEY"), "{out}");
            assert!(out.contains("shortline"), "{out}");
        }
        // Single-line values register nothing more.
        let r = Redactor::new();
        r.add("single-line-secret-value");
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn longest_match_first() {
        let r = Redactor::new();
        r.add("abcdef");
        r.add("abcdefghijkl");
        assert_eq!(r.redact("x abcdefghijkl y"), format!("x {REDACTED} y"));
    }

    #[test]
    fn short_values_ignored_and_debug_hidden() {
        let r = Redactor::new();
        r.add("ab");
        assert_eq!(r.redact("ab ab"), "ab ab");
        let s = SecretValue::new("hunter2hunter2");
        assert_eq!(format!("{s:?} {s}"), format!("{REDACTED} {REDACTED}"));
    }

    #[test]
    fn redactor_is_shared_between_clones() {
        let r = Redactor::new();
        let c = r.clone();
        c.add("shared-secret-value");
        assert_eq!(r.redact("shared-secret-value"), REDACTED);
    }
}
