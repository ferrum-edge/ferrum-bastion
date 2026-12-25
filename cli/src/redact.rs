//! Secret values held in memory and redaction of captured tool output.

use base64::Engine as _;
use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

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
    values: Arc<Mutex<Values>>,
}

#[derive(Debug, Default)]
struct Values {
    set: BTreeSet<String>,
    /// `set`, longest first; dropped when a value is registered and made again on the next use.
    ordered: Option<Arc<Vec<String>>>,
}

impl Values {
    fn insert(&mut self, v: String) {
        if self.set.insert(v) {
            self.ordered = None;
        }
    }
}

/// Values shorter than this are not redacted (they would mangle unrelated output); every
/// secret Bastion generates or requires is at least 16 characters.
const MIN_LEN: usize = 6;

/// Lines of a multi-line value shorter than this are not registered on their own (a short
/// line, like the tail of a PEM body, would mangle unrelated output).
const MIN_LINE_LEN: usize = 16;

/// Bytes [`Redactor::after_cut`] compares at most (a few milliseconds): thousands of values of
/// usual length fit in many times over.
const MAX_CUT_WORK: usize = 16 * 1024 * 1024;

/// The end of a value that begins before `start` and ends after it, if there is one. `None` when
/// `work`, the bytes compared so far, passes [`MAX_CUT_WORK`].
fn value_across(
    text: &[u8],
    values: &[String],
    start: usize,
    work: &mut usize,
) -> Option<Option<usize>> {
    for v in values.iter().map(String::as_bytes) {
        for at in start.saturating_sub(v.len() - 1)..start {
            let same = text[at..].iter().zip(v).take_while(|(a, b)| a == b).count();
            *work += same + 1;
            if *work > MAX_CUT_WORK {
                return None;
            }
            if same == v.len() {
                return Some(Some(at + same));
            }
        }
    }
    Some(None)
}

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
        let mut set = self.lock();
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

    fn lock(&self) -> MutexGuard<'_, Values> {
        self.values.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every value registered so far, longest first, so a secret containing another secret is
    /// fully replaced. Sorted once per set of values; the lock is not held while text is scanned.
    fn ordered(&self) -> Arc<Vec<String>> {
        let mut values = self.lock();
        if let Some(o) = &values.ordered {
            return Arc::clone(o);
        }
        let mut v: Vec<String> = values.set.iter().cloned().collect();
        v.sort_by_key(|v| std::cmp::Reverse(v.len()));
        let o = Arc::new(v);
        values.ordered = Some(Arc::clone(&o));
        o
    }

    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_string();
        for v in self.ordered().iter() {
            if out.contains(v.as_str()) {
                out = out.replace(v.as_str(), REDACTED);
            }
        }
        out
    }

    /// The part of `text` that is safe to redact and show when an unknown beginning of it was cut
    /// off. The cut may have gone through a registered value, whose remaining end matches nothing:
    /// as many bytes as such a remainder can have are dropped, and the rest of any whole value
    /// that would then be cut in turn. `None` when no such part is found: the text is too short
    /// to tell, or the search (values that overlap each other again and again) reached
    /// [`MAX_CUT_WORK`]. Nothing of the text may be shown then.
    pub fn after_cut<'t>(&self, text: &'t str) -> Option<&'t str> {
        let values = self.ordered();
        let Some(longest) = values.first().map(String::len) else {
            return Some(text);
        };
        if text.len() < longest.saturating_mul(2) {
            return None;
        }
        let bytes = text.as_bytes();
        let mut start = longest - 1;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        let mut work = 0usize;
        // Move past every value that begins before `start` and ends after it.
        while let Some(end) = value_across(bytes, &values, start, &mut work)? {
            start = end;
        }
        text.get(start..)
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
        self.lock().set.len()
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

    /// The ordered values are shared by every use until another value is registered, which the
    /// next use sees, from any clone.
    #[test]
    fn values_are_sorted_once_per_registration() {
        let r = Redactor::new();
        r.add("first-secret-value");
        let doc = serde_json::json!({"a first-secret-value": ["first-secret-value", {"b": "x"}]});
        let before = r.ordered();
        let out = r.redact_value(&doc).to_string();
        assert!(!out.contains("first-secret"), "{out}");
        assert!(Arc::ptr_eq(&before, &r.ordered()));
        // Registering a known value again changes nothing.
        r.add("first-secret-value");
        assert!(Arc::ptr_eq(&before, &r.ordered()));
        r.clone().add("second-secret-value-longer");
        assert!(!Arc::ptr_eq(&before, &r.ordered()));
        assert_eq!(r.redact("second-secret-value-longer"), REDACTED);
        assert!(r.ordered().windows(2).all(|w| w[0].len() >= w[1].len()));
    }

    /// A value is redacted by every use that starts after its registration returned.
    #[test]
    fn concurrent_registrations_are_visible_at_once() {
        let r = Redactor::new();
        std::thread::scope(|s| {
            for t in 0..4 {
                let r = r.clone();
                s.spawn(move || {
                    for i in 0..50 {
                        let v = format!("secret-of-thread-{t}-number-{i:03}");
                        r.add(&v);
                        assert_eq!(r.redact(&v), REDACTED);
                    }
                });
            }
        });
        assert_eq!(r.ordered().len(), r.len());
    }

    /// Wherever output is cut, no part of a value (or of its base64 form, or of a short line of
    /// a multi-line value) that was whole in the output is shown.
    #[test]
    fn no_part_of_a_value_survives_a_cut() {
        let r = Redactor::new();
        let secret = "S3CR3T-abcdefghij-0123456789"; // gitleaks:allow (test stand-in, not a key)
        let key = "KEYLINE-aaaaaaaaaaaaaaaa\nKEYLINE-bbbbbbbbbbbbbbbb\nKEYEND";
        r.add(secret);
        r.add(key);
        let b64 = base64::engine::general_purpose::STANDARD.encode(secret);
        let filler = "plain words ".repeat(40);
        let whole = format!("{filler}{secret}{key}{b64}{secret}{filler}\u{20ac} done");
        let traces: Vec<String> = [secret, key, b64.as_str()]
            .iter()
            .flat_map(|v| {
                let n = v.len();
                (0..=n - 4).map(move |i| v[i..i + 4].to_string())
            })
            .collect();
        let mut shown_some = false;
        for cut in (0..whole.len()).filter(|i| whole.is_char_boundary(*i)) {
            let safe = r.after_cut(&whole[cut..]).unwrap_or_default();
            assert!(whole.ends_with(safe));
            let shown = r.redact(safe);
            for t in &traces {
                assert!(
                    !shown.contains(t.as_str()),
                    "cut at {cut}: {t:?} in {shown:?}"
                );
            }
            shown_some |= shown.ends_with("done");
        }
        assert!(shown_some);
        // Nothing registered: nothing to hide.
        assert_eq!(Redactor::new().after_cut("abc"), Some("abc"));
    }

    /// Sixteen zeros and a long other value make every offset of a stream of zeros a cut through
    /// a value: the search gives up after a fixed amount of work instead of moving on byte by
    /// byte, and nothing is shown.
    #[test]
    fn the_search_for_a_safe_cut_is_bounded() {
        let r = Redactor::new();
        r.add("0000000000000000");
        r.add(&format!("{}1", "0".repeat(4096)));
        let started = std::time::Instant::now();
        assert_eq!(r.after_cut(&"0".repeat(1024 * 1024)), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        // An unrelated long value: the same stream, cheap to compare, but as many steps.
        let r = Redactor::new();
        r.add("0000000000000000");
        r.add(&"x9".repeat(4096));
        assert_eq!(r.after_cut(&"0".repeat(1024 * 1024)), None);
        // Many usual values stay far below the bound.
        let r = Redactor::new();
        for i in 0..2000 {
            r.add(&format!("secret-value-number-{i:05}-0123456789abcdef"));
        }
        let text = "plain output\n".repeat(80_000);
        assert!(
            r.after_cut(&text)
                .is_some_and(|t| t.ends_with("plain output\n"))
        );
    }
}
