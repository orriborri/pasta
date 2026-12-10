//! Python-compatible JSON serialisation and value semantics.
//!
//! Plan IDs, `registry_sha256`, `changes_sha256` and `patch_sha256` are SHA-256
//! digests of `json.dumps(value, sort_keys=True, ensure_ascii=False)` as the
//! Python `vault.py` wrote them. Plans and state files written by either
//! implementation must stay interchangeable, so this module reproduces that
//! serialisation byte for byte, and the parts of Python's equality, truthiness
//! and `str()`/`repr()` that the toolkit's checks and messages depend on.

use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};

/// `json.dumps(value, sort_keys=True, ensure_ascii=False)`: one line, `", "` and `": "` separators.
pub fn dumps_compact(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, None, 0);
    out
}

/// `json.dumps(value, indent=2, ensure_ascii=False, sort_keys=True)`.
pub fn dumps_pretty(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, Some(2), 0);
    out
}

/// SHA-256 hex digest of the compact serialisation, as `vault.py`'s `digest()`.
pub fn digest(value: &Value) -> String {
    sha256_hex(dumps_compact(value).as_bytes())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let hash = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in hash {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn newline_indent(out: &mut String, width: usize, level: usize) {
    out.push('\n');
    out.extend(std::iter::repeat_n(' ', width * level));
}

fn write_value(out: &mut String, value: &Value, indent: Option<usize>, level: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => out.push_str(&number_repr(n)),
        Value::String(s) => write_json_str(out, s),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                match indent {
                    None => {
                        if i > 0 {
                            out.push_str(", ");
                        }
                    }
                    Some(width) => {
                        if i > 0 {
                            out.push(',');
                        }
                        newline_indent(out, width, level + 1);
                    }
                }
                write_value(out, item, indent, level + 1);
            }
            if let Some(width) = indent {
                newline_indent(out, width, level);
            }
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            // Python sorts keys by code point; UTF-8 byte order is the same order.
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                match indent {
                    None => {
                        if i > 0 {
                            out.push_str(", ");
                        }
                    }
                    Some(width) => {
                        if i > 0 {
                            out.push(',');
                        }
                        newline_indent(out, width, level + 1);
                    }
                }
                write_json_str(out, key);
                out.push_str(": ");
                write_value(out, &map[key], indent, level + 1);
            }
            if let Some(width) = indent {
                newline_indent(out, width, level);
            }
            out.push('}');
        }
    }
}

/// String escaping of Python's `json` encoder with `ensure_ascii=False`.
fn write_json_str(out: &mut String, s: &str) {
    use std::fmt::Write as _;
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// How Python prints a JSON number it parsed: integers exactly, floats with `repr()`.
pub fn number_repr(n: &Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    let text = n.to_string();
    // With serde_json's arbitrary_precision feature a big integer keeps its digits.
    if !text.contains(['.', 'e', 'E'])
        && text
            .trim_start_matches('-')
            .bytes()
            .all(|b| b.is_ascii_digit())
    {
        return text;
    }
    float_repr(n.as_f64().unwrap_or(f64::NAN))
}

/// Python's `repr(float)`: shortest round-trip digits, scientific notation
/// outside `1e-4 <= |x| < 1e16`, and always a `.0` or exponent.
pub fn float_repr(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    let sign = if f.is_sign_negative() { "-" } else { "" };
    if f == 0.0 {
        return format!("{sign}0.0");
    }
    let sci = format!("{:e}", f.abs());
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let body = if (-4..16).contains(&exponent) {
        if exponent >= 0 {
            let int_len = usize::try_from(exponent).unwrap_or(0) + 1;
            if digits.len() <= int_len {
                format!("{digits}{}.0", "0".repeat(int_len - digits.len()))
            } else {
                format!("{}.{}", &digits[..int_len], &digits[int_len..])
            }
        } else {
            let zeros = usize::try_from(-exponent - 1).unwrap_or(0);
            format!("0.{}{digits}", "0".repeat(zeros))
        }
    } else {
        let (first, rest) = digits.split_at(1);
        let fraction = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        let exp_sign = if exponent < 0 { '-' } else { '+' };
        format!("{first}{fraction}e{exp_sign}{:02}", exponent.abs())
    };
    format!("{sign}{body}")
}

/// Python truthiness of a JSON value.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn numeric(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// Python `==` on JSON values: `1 == 1.0 == True`, dicts ignore key order.
pub fn eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| eq(v, w)))
        }
        (Value::Number(x), Value::Number(y)) => {
            if let (Some(p), Some(q)) = (x.as_i64(), y.as_i64()) {
                return p == q;
            }
            if let (Some(p), Some(q)) = (x.as_u64(), y.as_u64()) {
                return p == q;
            }
            x.as_f64() == y.as_f64()
        }
        _ => match (numeric(a), numeric(b)) {
            (Some(p), Some(q)) => p == q,
            _ => false,
        },
    }
}

/// `eq` against a string.
pub fn eq_str(value: &Value, s: &str) -> bool {
    matches!(value, Value::String(v) if v == s)
}

/// Python `repr()` of a string.
pub fn repr_str(s: &str) -> String {
    use std::fmt::Write as _;
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c < ' ' || ('\u{7f}'..='\u{a0}').contains(&c) || c == '\u{ad}' => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            '\u{1680}'
            | '\u{2000}'..='\u{200f}'
            | '\u{2028}'..='\u{202f}'
            | '\u{205f}'..='\u{2064}'
            | '\u{3000}'
            | '\u{feff}' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python `repr()` of a parsed JSON value (`None`, `True`, `['a', 'b']`, …).
pub fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => {
            let text = number_repr(n);
            match text.as_str() {
                "NaN" => "nan".into(),
                "Infinity" => "inf".into(),
                "-Infinity" => "-inf".into(),
                _ => text,
            }
        }
        Value::String(s) => repr_str(s),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Python `repr()` of a list of strings.
pub fn repr_str_list<S: AsRef<str>>(items: &[S]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|s| repr_str(s.as_ref()))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// Python `str()` of a parsed JSON value.
pub fn str_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => repr(other),
    }
}

/// Python's name for a JSON value's type, for error messages.
pub fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) => {
            if n.is_f64() {
                "float"
            } else {
                "int"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Items produced by Python's `for x in value`: list items, a string's
/// characters or a dict's keys. `None` for values Python cannot iterate.
pub fn iter_items(value: &Value) -> Option<Vec<Value>> {
    match value {
        Value::Array(items) => Some(items.clone()),
        Value::String(s) => Some(s.chars().map(|c| Value::String(c.to_string())).collect()),
        Value::Object(map) => Some(map.keys().map(|k| Value::String(k.clone())).collect()),
        _ => None,
    }
}

/// Python `needle in container` for a string needle. `None` where Python raises `TypeError`.
pub fn contains(container: &Value, needle: &str) -> Option<bool> {
    match container {
        Value::Array(items) => Some(items.iter().any(|v| eq_str(v, needle))),
        Value::Object(map) => Some(map.contains_key(needle)),
        Value::String(s) => Some(s.contains(needle)),
        _ => None,
    }
}

/// `dict.get(key, default)` on an object.
pub fn get_or<'a>(map: &'a Map<String, Value>, key: &str, default: &'a Value) -> &'a Value {
    map.get(key).unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compact_matches_python_dumps() {
        let value = json!({"b": [1, 2.5, null, true], "a": {"z": "x\"y\\\n\u{1}é"}, "c": []});
        assert_eq!(
            dumps_compact(&value),
            r#"{"a": {"z": "x\"y\\\n\u0001é"}, "b": [1, 2.5, null, true], "c": []}"#
        );
    }

    #[test]
    fn pretty_matches_python_indent_two() {
        let value = json!({"b": [1, {}], "a": "x"});
        assert_eq!(
            dumps_pretty(&value),
            "{\n  \"a\": \"x\",\n  \"b\": [\n    1,\n    {}\n  ]\n}"
        );
    }

    #[test]
    fn floats_print_like_python_repr() {
        for (f, expected) in [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (1e-4, "0.0001"),
            (1e-5, "1e-05"),
            (1.5e-7, "1.5e-07"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (123_456.789, "123456.789"),
            (-2.5e22, "-2.5e+22"),
            (-0.0, "-0.0"),
        ] {
            assert_eq!(float_repr(f), expected, "{f}");
        }
    }

    #[test]
    fn python_equality_and_truthiness() {
        assert!(eq(&json!(1), &json!(1.0)));
        assert!(eq(&json!(true), &json!(1)));
        assert!(!eq(&json!("1"), &json!(1)));
        assert!(eq(&json!({"a": [1, 2]}), &json!({"a": [1.0, 2]})));
        assert!(!truthy(&json!(0.0)));
        assert!(truthy(&json!(" ")));
        assert!(!truthy(&json!({})));
    }

    #[test]
    fn repr_matches_python() {
        assert_eq!(repr_str("it's"), "\"it's\"");
        assert_eq!(repr_str("a\nb'\""), "'a\\nb\\'\"'");
        assert_eq!(repr(&json!(["x", 1, null, true])), "['x', 1, None, True]");
    }
}
