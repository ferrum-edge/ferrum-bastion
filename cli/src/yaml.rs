//! Writing strings as YAML scalars that every consumer reads back as the same string.
//!
//! The YAML serializer quotes what YAML 1.2 would read as another type (`null`, `true`, `1.5`).
//! Ansible (PyYAML) and some Go tools read YAML 1.1, where more plain words are not strings: `no`
//! and `on` are booleans, `2026-12-25` is a date, `12:30:45` and `1_000` are numbers. Those are
//! quoted here as well.

use serde_json::Value;
use serde_norway::Value as Yaml;

/// `s` as a double-quoted YAML scalar, for YAML written as text: a JSON string, with the
/// characters escaped that JSON allows as they are and YAML does not, or reads as line breaks.
pub fn quoted(s: &str) -> String {
    let mut out = String::new();
    for c in Value::String(s.to_string()).to_string().chars() {
        match c {
            '\u{7f}'..='\u{9f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{feff}'
            | '\u{fffe}'
            | '\u{ffff}' => {
                out.push_str(&format!("\\u{:04x}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out
}

/// Serialize `v`, quoting the strings a YAML 1.1 reader would take for another type.
pub fn to_string(v: &Value) -> Result<String, serde_norway::Error> {
    let plain = serde_norway::to_string(v)?;
    if !has_ambiguous(v) {
        return Ok(plain);
    }
    // The serializer offers no quoting style, but quotes any scalar starting with `: `. Mark the
    // ambiguous strings that way, then take the mark out from behind the opening quote. The mark
    // occurs nowhere else in the document.
    let mut mark = String::from(": quote ");
    while plain.contains(mark.trim_start_matches(':')) {
        mark.insert(2, '_');
    }
    let text = serde_norway::to_string(&marked(v, &mark)?)?;
    Ok(text.replace(&format!("'{mark}"), "'"))
}

fn has_ambiguous(v: &Value) -> bool {
    match v {
        Value::String(s) => ambiguous(s),
        Value::Array(a) => a.iter().any(has_ambiguous),
        Value::Object(o) => o.iter().any(|(k, v)| ambiguous(k) || has_ambiguous(v)),
        _ => false,
    }
}

/// `v` with `mark` before every ambiguous string. A YAML mapping keeps the order it is built in,
/// so marking a key does not move it.
fn marked(v: &Value, mark: &str) -> Result<Yaml, serde_norway::Error> {
    let text = |s: &str| {
        Yaml::String(if ambiguous(s) {
            format!("{mark}{s}")
        } else {
            s.to_string()
        })
    };
    Ok(match v {
        Value::String(s) => text(s),
        Value::Array(a) => Yaml::Sequence(
            a.iter()
                .map(|x| marked(x, mark))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(o) => Yaml::Mapping(
            o.iter()
                .map(|(k, x)| Ok((text(k), marked(x, mark)?)))
                .collect::<Result<_, serde_norway::Error>>()?,
        ),
        other => serde_norway::to_value(other)?,
    })
}

/// True for a string that YAML 1.1 reads as a boolean, null, number, date, merge key or default
/// key when it is written plain. Never true for a string holding a quote or a control
/// character (tab and line break included): the serializer writes those in double quotes or as a
/// block, where [`to_string`] would not find its mark.
fn ambiguous(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "y" | "n" | "yes" | "no" | "on" | "off" | "true" | "false" | "null" | "~" | "=" | "<<"
    ) || is_number(s)
        || is_date(s)
}

/// Integers (decimal, `0x`, `0o`, `0b`, with `_`), floats and base-60 numbers (`12:30:45`).
fn is_number(s: &str) -> bool {
    let s = s.strip_prefix(['+', '-']).unwrap_or(s);
    let lower = s.to_ascii_lowercase();
    if let Some(digits) = ["0x", "0o", "0b"]
        .iter()
        .find_map(|p| lower.strip_prefix(p))
    {
        return !digits.is_empty() && digits.chars().all(|c| c.is_ascii_hexdigit() || c == '_');
    }
    let (mantissa, exponent) = lower.split_once('e').unwrap_or((&lower, "0"));
    let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
    mantissa.contains(|c: char| c.is_ascii_digit())
        && mantissa.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        && mantissa
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '_' | '.' | ':'))
        && mantissa.matches('.').count() <= 1
        && !exponent.is_empty()
        && exponent.chars().all(|c| c.is_ascii_digit())
}

/// `2026-12-25`, alone or followed by a time. Not with a tab in between: the serializer already
/// double-quotes a string that holds one.
fn is_date(s: &str) -> bool {
    let date = s.split(['T', 't', ' ']).next().unwrap_or_default();
    let time = &s[date.len()..];
    let parts: Vec<&str> = date.split('-').collect();
    matches!(parts.as_slice(), [y, m, d]
        if y.len() == 4 && (1..=2).contains(&m.len()) && (1..=2).contains(&d.len()))
        && parts.iter().all(|p| p.chars().all(|c| c.is_ascii_digit()))
        && time
            .chars()
            .all(|c| c.is_ascii_digit() || "Tt Zz:.+-".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const STRINGS: &[&str] = &[
        "null",
        "~",
        "",
        "true",
        "False",
        "yes",
        "No",
        "on",
        "OFF",
        "y",
        "1",
        "0x1F",
        "0o17",
        "017",
        "1_000",
        "1e3",
        "1.5",
        ".5",
        ".inf",
        ".nan",
        "12:30:45",
        "-1:30.5",
        "2026-12-25",
        "2026-12-25T10:00:00Z",
        "2026-12-25 10:00:00 +1",
        "2026-12-25\t10:00:00Z",
        "2026-12-25\t",
        "2026-12-25T10:00:00Z\n",
        "2026-12-25\u{a0}10:00:00Z",
        "\t",
        "\tno",
        "no\t",
        "no\r",
        "no\u{0}",
        "1\u{7f}",
        "1\u{85}",
        "1\u{2028}",
        "1\u{feff}",
        "12:30\t",
        "\u{661}",
        "no\\",
        " lead",
        "trail ",
        "a: b",
        "a:",
        "a #b",
        "#x",
        "- a",
        "*a",
        "&a",
        "!a",
        "%a",
        "{a",
        "[a",
        "'no'",
        "\"no\"",
        "no\nyes: on\n",
        "=",
        "<<",
        "---",
        "': quote no",
        ": quote on",
    ];

    /// YAML 1.1 words the serializer itself writes plain.
    const YAML_1_1: &[&str] = &[
        "yes",
        "No",
        "on",
        "OFF",
        "y",
        "1_000",
        "12:30:45",
        "-1:30.5",
        "685_230.15",
        "2026-12-25",
        "2026-12-25T10:00:00Z",
        "=",
        "<<",
    ];

    #[test]
    fn every_string_loads_back_as_itself() {
        for s in STRINGS {
            let doc = json!({"value": s, "list": [s, "plain"], *s: 1});
            let text = to_string(&doc).unwrap();
            let back: Value = serde_norway::from_str(&text).unwrap();
            assert_eq!(back, doc, "{s:?}:\n{text}");
            let back: Value = serde_norway::from_str(&format!("k: {}\n", quoted(s))).unwrap();
            assert_eq!(back, json!({"k": s}));
        }
        // All in one document: the mark must survive strings that look like it.
        let doc = json!({ "all": STRINGS });
        let back: Value = serde_norway::from_str(&to_string(&doc).unwrap()).unwrap();
        assert_eq!(back, doc);
    }

    #[test]
    fn yaml_1_1_words_are_quoted() {
        for s in YAML_1_1 {
            let text = to_string(&json!({"k": s, "l": [s]})).unwrap();
            assert_eq!(text, format!("k: '{s}'\nl:\n- '{s}'\n"));
        }
        assert_eq!(crate::util::to_yaml(&json!(["no"])).unwrap(), "- 'no'\n");
        // A quoted key stays in its sorted place.
        let text = to_string(&json!({"a": 1, "on": "no", "z": 2})).unwrap();
        assert_eq!(text, "a: 1\n'on': 'no'\nz: 2\n");
    }

    #[test]
    fn other_values_keep_their_form() {
        let doc = json!({"a": true, "b": null, "c": 1, "d": "1.0.1", "e": "10.0.0.0/8",
                         "f": "v1.2", "g": "prod-eu", "h": "1e", "i": "nonsense"});
        assert_eq!(
            to_string(&doc).unwrap(),
            serde_norway::to_string(&doc).unwrap()
        );
    }

    /// No ambiguous string is one the serializer quotes on its own, whatever character it holds:
    /// otherwise the mark would stay in the value.
    #[test]
    fn any_character_in_an_ambiguous_string_survives() {
        for c in (0..=0xffu32).chain([0x2028, 0x2029, 0xfeff]) {
            let c = char::from_u32(c).unwrap();
            for word in [
                "no",
                "12:30:45",
                "2026-12-25",
                "2026-12-25T10:00:00Z",
                "0x1F",
            ] {
                for at in [0, 2, word.len()] {
                    let mut s = word.to_string();
                    s.insert(at, c);
                    let doc = json!({"k": s, "l": [s, "on"]});
                    let text = to_string(&doc).unwrap();
                    let back: Value = serde_norway::from_str(&text).unwrap();
                    assert_eq!(back, doc, "{s:?}:\n{text}");
                }
            }
        }
    }
}
