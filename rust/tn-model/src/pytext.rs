//! Python text and float semantics the ported analysis code relies on: `str.isspace` /
//! `str.strip`, `re`'s `\s`, `float(text)`, the builtin `sum` of floats (Neumaier) and polars'
//! group-by float sum (Kahan, in row order).

use regex::Regex;

/// `str.isspace()` of one character: Unicode White_Space plus the ASCII separators 0x1c-0x1f.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

pub fn lstrip(s: &str) -> &str {
    s.trim_start_matches(is_space)
}

pub fn rstrip(s: &str) -> &str {
    s.trim_end_matches(is_space)
}

/// A Rust regex from a Python `re` pattern: `\s` widened to Python's whitespace set.
pub fn py_regex(pattern: &str) -> Regex {
    let mut out = String::with_capacity(pattern.len() + 16);
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('s') => out.push_str(r"[\s\x1C-\x1F]"),
                Some(n) => {
                    out.push('\\');
                    out.push(n);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    Regex::new(&out).unwrap_or_else(|e| panic!("bad regex {pattern}: {e}"))
}

/// Python `float(text)`: surrounding whitespace, `_` between digits, `inf`/`nan`/`infinity`.
pub fn py_float(text: &str) -> Option<f64> {
    let t = strip(text);
    if t.is_empty() || !t.is_ascii() {
        return None;
    }
    let b = t.as_bytes();
    if t.contains('_') {
        // an underscore must sit between two digits
        for (i, &c) in b.iter().enumerate() {
            if c == b'_' {
                let ok = i > 0
                    && i + 1 < b.len()
                    && b[i - 1].is_ascii_digit()
                    && b[i + 1].is_ascii_digit();
                if !ok {
                    return None;
                }
            }
        }
    }
    let clean: String = t.chars().filter(|c| *c != '_').collect();
    let body = clean.trim_start_matches(['+', '-']);
    if clean.len() - body.len() > 1 {
        return None;
    }
    let lower = body.to_ascii_lowercase();
    if matches!(lower.as_str(), "inf" | "infinity" | "nan") {
        let neg = clean.starts_with('-');
        return Some(match (lower.as_str(), neg) {
            ("nan", _) => f64::NAN,
            (_, true) => f64::NEG_INFINITY,
            _ => f64::INFINITY,
        });
    }
    // Rust accepts the same decimal forms (`1.`, `.5`, `1e5`) but also `inf`-likes handled above
    if !body
        .bytes()
        .next()
        .is_some_and(|c| c.is_ascii_digit() || c == b'.')
    {
        return None;
    }
    clean.parse::<f64>().ok()
}

/// Python's builtin `sum()` of floats (CPython >= 3.12: Neumaier compensated summation).
pub fn py_sum<I: IntoIterator<Item = f64>>(xs: I) -> f64 {
    let (mut s, mut c) = (0.0f64, 0.0f64);
    for x in xs {
        let t = s + x;
        if s.abs() >= x.abs() {
            c += (s - t) + x;
        } else {
            c += (x - t) + s;
        }
        s = t;
    }
    if c != 0.0 && c.is_finite() {
        s += c;
    }
    s
}

/// polars' float `sum()` inside `group_by().agg()` / `.over()`: Kahan summation in row order,
/// nulls skipped (callers pass only the present values).
pub fn kahan_sum<I: IntoIterator<Item = f64>>(xs: I) -> f64 {
    let (mut s, mut c) = (0.0f64, 0.0f64);
    for x in xs {
        let y = x - c;
        let t = s + y;
        c = (t - s) - y;
        s = t;
    }
    s
}

/// polars' float `mean()` in a group: the Kahan sum of the present values over their number.
pub fn kahan_mean(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        None
    } else {
        Some(kahan_sum(xs.iter().copied()) / xs.len() as f64)
    }
}

/// Python `round(x, ndigits)` for a float: the exact binary value rounded half-even.
pub fn py_round(x: f64, ndigits: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.ndigits$}").parse().unwrap_or(x)
}

/// Python `int // int` (floor division).
pub fn floordiv(a: i64, b: i64) -> i64 {
    a.div_euclid(b) - if b < 0 && a.rem_euclid(b) != 0 { 1 } else { 0 }
}

/// Python `re.escape`.
pub fn re_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "()[]{}?*+-|^$\\.&~# \t\n\r\u{b}\u{c}".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_parse_like_python() {
        assert_eq!(py_float(" 0.95 "), Some(0.95));
        assert_eq!(py_float("1_000"), Some(1000.0));
        assert_eq!(py_float("1__0"), None);
        assert_eq!(py_float("-Inf"), Some(f64::NEG_INFINITY));
        assert!(py_float("nan").is_some_and(f64::is_nan));
        assert_eq!(py_float("x"), None);
        assert_eq!(py_float("$q"), None);
        assert_eq!(py_float("5."), Some(5.0));
        assert_eq!(py_float("+-1"), None);
        assert_eq!(floordiv(-7, 2), -4);
        assert_eq!(floordiv(7, 2), 3);
    }
}
