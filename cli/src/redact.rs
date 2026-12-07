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

impl Redactor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&self, value: &str) {
        let v = value.trim();
        if v.len() < MIN_LEN {
            return;
        }
        let mut set = self.values.lock().unwrap_or_else(|e| e.into_inner());
        set.insert(v.to_string());
        set.insert(base64::engine::general_purpose::STANDARD.encode(v.as_bytes()));
        if v != value && value.len() >= MIN_LEN {
            set.insert(value.to_string());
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
