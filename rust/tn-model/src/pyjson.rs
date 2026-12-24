//! Python's `json.dumps` text, for the places where its length is the contract: the brief and the
//! workspace list are trimmed until their dump fits a byte budget (principle 6), so the Rust
//! daemon must measure the same text Python would (`ensure_ascii`, `repr` floats, separators).

use serde_json::Value;

/// `repr(float)`: the shortest round-trip digits, in exponent form when the exponent is < -4 or
/// >= 16 (`1e-05`, `1e+16`), else positional with at least one fractional digit (`3.0`).
pub fn float_repr(v: f64) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0.0".into()
        } else {
            "0.0".into()
        };
    }
    // "{:e}" gives the shortest round-trip digits: d.ddddde<exp>
    let e = format!("{:e}", v);
    let (mant, exp) = e.split_once('e').expect("exponent");
    let exp: i32 = exp.parse().expect("exponent digits");
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let sign = if neg { "-" } else { "" };
    if !(-4..16).contains(&exp) {
        let m = if digits.len() == 1 {
            digits.clone()
        } else {
            format!("{}.{}", &digits[..1], &digits[1..])
        };
        let es = if exp < 0 {
            format!("-{:02}", -exp)
        } else {
            format!("+{exp:02}")
        };
        return format!("{sign}{m}e{es}");
    }
    let point = exp + 1; // digits before the decimal point
    let s = if point <= 0 {
        format!("0.{}{}", "0".repeat((-point) as usize), digits)
    } else if (point as usize) >= digits.len() {
        format!("{}{}.0", digits, "0".repeat(point as usize - digits.len()))
    } else {
        format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
    };
    format!("{sign}{s}")
}

fn string_as(out: &mut String, s: &str, ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (ascii && (c as u32) > 0x7e) => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{:04x}", u));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write(out: &mut String, v: &Value, item: &str, key: &str) {
    write_as(out, v, item, key, true)
}

fn write_as(out: &mut String, v: &Value, item: &str, key: &str, ascii: bool) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if n.is_f64() {
                out.push_str(&float_repr(n.as_f64().unwrap_or(0.0)))
            } else {
                out.push_str(&n.to_string())
            }
        }
        Value::String(s) => string_as(out, s, ascii),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(item);
                }
                write_as(out, x, item, key, ascii);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push_str(item);
                }
                string_as(out, k, ascii);
                out.push_str(key);
                write_as(out, x, item, key, ascii);
            }
            out.push('}');
        }
    }
}

/// `json.dumps(v)`: separators `", "` and `": "`.
pub fn dumps(v: &Value) -> String {
    let mut s = String::new();
    write(&mut s, v, ", ", ": ");
    s
}

/// `json.dumps(v, separators=(",", ":"))` (the MCP tools' `_dump`).
pub fn dumps_compact(v: &Value) -> String {
    let mut s = String::new();
    write(&mut s, v, ",", ":");
    s
}

/// pydantic's `model_dump_json()`: compact separators, non-ASCII characters as they are.
pub fn dumps_pydantic(v: &Value) -> String {
    match v {
        Value::String(s) => serde_json::to_string(s).unwrap_or_default(),
        Value::Array(a) => format!("[{}]", a.iter().map(dumps_pydantic).collect::<Vec<_>>().join(",")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, x)| format!("{}:{}", serde_json::to_string(k).unwrap_or_default(), dumps_pydantic(x)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        other => dumps_compact(other),
    }
}

/// `json.dumps(v, ensure_ascii=False, separators=(",", ":"))`: the bytes httpx sends for
/// `json=` request bodies.
pub fn dumps_compact_unicode(v: &Value) -> String {
    let mut s = String::new();
    write_as(&mut s, v, ",", ":", false);
    s
}

/// `repr(str)` (Python's quoting of a string inside a message: `'w3'`, `"it's"`).
pub fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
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
            c if !printable(c) => {
                let n = c as u32;
                out.push_str(&if n < 0x100 {
                    format!("\\x{n:02x}")
                } else if n < 0x10000 {
                    format!("\\u{n:04x}")
                } else {
                    format!("\\U{n:08x}")
                })
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `str.isprintable()` of one character (what `repr` leaves unescaped): not a control, format,
/// private-use or separator character other than the space.
fn printable(c: char) -> bool {
    let n = c as u32;
    if c == ' ' {
        return true;
    }
    !(c.is_control()
        || c.is_whitespace()
        || matches!(n, 0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x180e | 0x200b..=0x200f | 0x202a..=0x202e
            | 0x2060..=0x2064 | 0x2066..=0x206f | 0xfeff | 0xfff9..=0xfffb | 0x110bd | 0x1d173..=0x1d17a
            | 0xe0001 | 0xe0020..=0xe007f | 0xe000..=0xf8ff | 0xf0000..=0x10ffff))
}

/// `str(v)` of the Python value `json.loads` gives (an f-string field).
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// `repr(v)` of the Python value `json.loads` gives for `v`.
pub fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) if n.is_f64() => float_repr(n.as_f64().unwrap_or(0.0)),
        Value::Number(n) => n.to_string(),
        Value::String(s) => repr_str(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Python truthiness of a JSON value.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `json.dumps(v, ensure_ascii=False)` (default separators).
pub fn dumps_unicode(v: &Value) -> String {
    // ensure_ascii only changes non-ASCII characters: undo it by re-serialising strings raw
    match v {
        Value::String(s) => serde_json::to_string(s).unwrap_or_default(),
        Value::Array(a) => format!("[{}]", a.iter().map(dumps_unicode).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, x)| format!("{}: {}", serde_json::to_string(k).unwrap_or_default(), dumps_unicode(x)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => dumps(other),
    }
}

/// Python's `format(v, f".{precision}g")` / `%.{precision}g`: `precision` significant digits,
/// trailing zeros dropped, exponent form when the exponent is < -4 or >= precision.
pub fn format_g(v: f64, precision: usize) -> String {
    let p = precision.max(1);
    if v.is_nan() {
        return "nan".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let sci = format!("{:.*e}", p - 1, v);
    let (mant, e) = sci.split_once('e').unwrap_or((&sci, "0"));
    let e: i32 = e.parse().unwrap_or(0);
    if e >= -4 && e < p as i32 {
        let decimals = (p as i32 - 1 - e).max(0) as usize;
        let s = format!("{:.*}", decimals, v);
        return if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        };
    }
    let mant = if mant.contains('.') {
        mant.trim_end_matches('0').trim_end_matches('.')
    } else {
        mant
    };
    format!("{mant}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
}

/// `float(f"{x:.{digits}g}")`: `x` rounded to `digits` significant digits.
pub fn round_sig(x: f64, digits: usize) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    format_g(x, digits).parse().unwrap_or(x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn floats_print_like_python_repr() {
        for (v, want) in [
            (3.0, "3.0"),
            (0.1, "0.1"),
            (1e-5, "1e-05"),
            (0.0001, "0.0001"),
            (1e16, "1e+16"),
            (1234567890123456.0, "1234567890123456.0"),
            (-2.5, "-2.5"),
            (1.5e300, "1.5e+300"),
            (123.456, "123.456"),
        ] {
            assert_eq!(float_repr(v), want, "{v}");
        }
    }

    #[test]
    fn dumps_like_python() {
        let v = json!({"a": [1, 2.0, "é\n"], "b": null});
        assert_eq!(dumps(&v), r#"{"a": [1, 2.0, "\u00e9\n"], "b": null}"#);
        assert_eq!(dumps_compact(&v), r#"{"a":[1,2.0,"\u00e9\n"],"b":null}"#);
        assert_eq!(dumps_compact_unicode(&v), "{\"a\":[1,2.0,\"é\\n\"],\"b\":null}");
        assert_eq!(repr_str("w3"), "'w3'");
        assert_eq!(repr_str("it's"), "\"it's\"");
        assert_eq!(format_g(0.17454, 4), "0.1745");
        assert_eq!(format_g(1234567.0, 4), "1.235e+06");
        assert_eq!(format_g(0.0000123, 3), "1.23e-05");
        assert_eq!(format_g(15.0, 6), "15");
        assert_eq!(round_sig(0.0549612, 4), 0.05496);
    }
}
