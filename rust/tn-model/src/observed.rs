//! Observed sample counts behind an expression's values (port of `sources/observed.py`, bead
//! 1h9.11): `count_over_time(sel[step])` of the expression's underlying selector, lifted through
//! its aggregations with `sum`, only where that is exact; `None` otherwise.

use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::error::Result;
use crate::exprkind::{close, mask_strings, split_args, strip_comments};
use crate::pytext::{is_space, lstrip, py_regex, rstrip, strip};
use crate::time::format_duration;

const AGGREGATIONS: [&str; 8] = [
    "sum", "avg", "min", "max", "count", "group", "stddev", "stdvar",
];
const PRESERVING: [&str; 38] = [
    "rate",
    "irate",
    "increase",
    "delta",
    "idelta",
    "deriv",
    "predict_linear",
    "resets",
    "changes",
    "avg_over_time",
    "min_over_time",
    "max_over_time",
    "sum_over_time",
    "count_over_time",
    "last_over_time",
    "stddev_over_time",
    "stdvar_over_time",
    "present_over_time",
    "quantile_over_time",
    "mad_over_time",
    "abs",
    "ceil",
    "floor",
    "round",
    "exp",
    "ln",
    "log2",
    "log10",
    "sqrt",
    "sgn",
    "clamp",
    "clamp_min",
    "clamp_max",
    "deg",
    "rad",
    "histogram_count",
    "histogram_sum",
    "histogram_avg",
];
const KEYWORDS: [&str; 14] = [
    "by",
    "without",
    "on",
    "ignoring",
    "group_left",
    "group_right",
    "bool",
    "offset",
    "and",
    "or",
    "unless",
    "atan2",
    "inf",
    "nan",
];
pub const MAX_FOLD_OPERANDS: i64 = 4;
pub const MAX_COUNT_QUERY_LEN: usize = 4096;
const NAME: &str = r"[a-zA-Z_:][a-zA-Z0-9_:]*";
const ARITH: &str = "+-*/%^";

static SELECTOR: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(&format!(
        r"^\s*(?P<sel>(?P<name>{NAME})?\s*(?P<matchers>\{{[^{{}}]*\}})?)\s*(?:\[\s*[0-9][0-9a-zA-Z]*\s*\])?\s*$"
    ))
});
static LITERAL: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(
        r"(?i)^\s*[+-]?\s*(?:(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?|0[xX][0-9a-fA-F]+|inf|nan)\s*$",
    )
});
static CALL: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(&format!(
        r"^\s*(?P<f>{NAME})\s*(?:(?P<kind>by|without)\s*\((?P<labels>[^()]*)\)\s*)?\("
    ))
});
static TRAILING_CLAUSE: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"^\s*(?P<kind>by|without)\s*\((?P<labels>[^()]*)\)\s*$"));
static REJECT_OPS: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(r"[=!<>@]|\b(?:and|or|unless|bool|on|ignoring|group_left|group_right|offset)\b")
});
static SIGN: LazyLock<Regex> = LazyLock::new(|| py_regex(r"^\s*[+-]"));

/// `(?<![a-zA-Z0-9_:.])[0-9]*\.?[0-9]+[eE]$`: `s` ends in the mantissa of a number's exponent.
fn exponent(s: &str) -> bool {
    let Some(t) = s.strip_suffix(['e', 'E']) else {
        return false;
    };
    let m_start = t
        .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
        .len();
    let m = &t[m_start..];
    if m.is_empty() || m.matches('.').count() > 1 || !m.ends_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    !t[..m_start].ends_with(|c: char| c.is_ascii_alphabetic() || c == '_' || c == ':')
}

fn peel(text: &str, masked: &str) -> Result<(String, String)> {
    let (mut text, mut masked) = (text.to_string(), masked.to_string());
    loop {
        let lead = masked.len() - lstrip(&masked).len();
        let t = rstrip(text.get(lead..).unwrap_or("")).to_string();
        let m = rstrip(&masked[lead..]).to_string();
        (text, masked) = (t, m);
        if masked.starts_with('(') && close(&masked, 0)? == masked.len() - 1 {
            let mut t = text.get(1..).unwrap_or("").to_string();
            t.pop();
            text = t;
            masked = masked[1..masked.len() - 1].to_string();
        } else {
            return Ok((text, masked));
        }
    }
}

/// Byte spans of the top-level arithmetic operands; None if a comparison, set operator, vector
/// matching or modifier appears at the top level.
fn operands(masked: &str) -> Option<Vec<(usize, usize)>> {
    let mut spans = vec![];
    let (mut depth, mut start, mut prev) = (0i64, 0usize, None::<char>);
    let mut top = String::with_capacity(masked.len());
    for (i, c) in masked.char_indices() {
        if "([{".contains(c) {
            depth += 1;
        } else if ")]}".contains(c) {
            depth -= 1;
        }
        if depth > 0 || ")]}".contains(c) {
            top.push(' ');
            if !is_space(c) {
                prev = Some(c);
            }
            continue;
        }
        top.push(c);
        if ARITH.contains(c) {
            let unary = prev.is_none_or(|p| ARITH.contains(p));
            let exp = "+-".contains(c) && exponent(rstrip(&masked[start..i]));
            if !unary && !exp {
                spans.push((start, i));
                start = i + c.len_utf8();
            }
        }
        if !is_space(c) {
            prev = Some(c);
        }
    }
    spans.push((start, masked.len()));
    if REJECT_OPS.is_match(&top) {
        return None;
    }
    Some(spans)
}

type Leaf = (String, i64);

fn fold(leaves: &[Leaf]) -> Option<Leaf> {
    let mut distinct: Vec<&Leaf> = vec![];
    for l in leaves {
        if !distinct.contains(&l) {
            distinct.push(l);
        }
    }
    let total: i64 = distinct.iter().map(|l| l.1).sum();
    if total > MAX_FOLD_OPERANDS {
        return None;
    }
    let mut query = distinct[0].0.clone();
    for (part, _) in &distinct[1..] {
        query = min2(&query, part);
    }
    (query.chars().count() <= MAX_COUNT_QUERY_LEN).then_some((query, total))
}

fn wrap(wrapper: &str, inner: Option<Vec<Leaf>>) -> Option<Vec<Leaf>> {
    let folded = fold(&inner?)?;
    Some(vec![(format!("{wrapper} ({})", folded.0), folded.1)])
}

fn leaves(text: &str, masked: &str, window: &str) -> Result<Option<Vec<Leaf>>> {
    let (text, masked) = peel(text, masked)?;
    let Some(spans) = operands(&masked) else {
        return Ok(None);
    };
    let sub = |a: usize, b: usize| text.get(a..b.min(text.len())).unwrap_or("").to_string();
    if spans.len() > 1 {
        let vectors: Vec<&(usize, usize)> = spans
            .iter()
            .filter(|(a, b)| !LITERAL.is_match(&masked[*a..*b]))
            .collect();
        if vectors.is_empty() {
            return Ok(None);
        }
        let mut found = vec![];
        for &(a, b) in vectors {
            let Some(part) = leaves(&sub(a, b), &masked[a..b], window)? else {
                return Ok(None);
            };
            found.extend(part);
        }
        return Ok(Some(found));
    }
    if let Some(sign) = SIGN.find(&masked) {
        return leaves(&sub(sign.end(), text.len()), &masked[sign.end()..], window);
    }
    if let Some(call) = CALL.captures(&masked) {
        return call_leaves(&text, &masked, &call, window);
    }
    let Some(sel) = SELECTOR.captures(&masked) else {
        return Ok(None);
    };
    if sel.name("name").is_none() && sel.name("matchers").is_none() {
        return Ok(None);
    }
    if sel
        .name("name")
        .is_some_and(|n| KEYWORDS.contains(&n.as_str().to_lowercase().as_str()))
    {
        return Ok(None);
    }
    let g = sel.name("sel").expect("sel group");
    let selector = strip(&sub(g.start(), g.end())).to_string();
    Ok(Some(vec![(
        format!("count_over_time({selector}[{window}])"),
        1,
    )]))
}

fn call_leaves(
    text: &str,
    masked: &str,
    call: &Captures,
    window: &str,
) -> Result<Option<Vec<Leaf>>> {
    let func = call["f"].to_lowercase();
    let open_idx = call.get(0).expect("match").end() - 1;
    let close_idx = close(masked, open_idx)?;
    if text.len() < close_idx
        || !text.is_char_boundary(open_idx + 1)
        || !text.is_char_boundary(close_idx)
    {
        return Ok(None);
    }
    let args = split_args(text, masked, open_idx + 1, close_idx);
    let masked_args = split_args(masked, masked, open_idx + 1, close_idx);
    let rest = &masked[close_idx + 1..];
    let (mut kind, mut labels) = (
        call.name("kind").map(|m| m.as_str().to_string()),
        call.name("labels").map(|m| m.as_str().to_string()),
    );
    if AGGREGATIONS.contains(&func.as_str()) {
        if !strip(rest).is_empty() {
            let Some(t) = TRAILING_CLAUSE.captures(rest) else {
                return Ok(None);
            };
            if kind.is_some() {
                return Ok(None);
            }
            kind = Some(t["kind"].to_string());
            labels = Some(t["labels"].to_string());
        }
        if args.len() != 1 {
            return Ok(None);
        }
        let wrapper = match &kind {
            Some(k) => {
                let names: Vec<&str> = labels
                    .as_deref()
                    .unwrap_or("")
                    .split(',')
                    .map(strip)
                    .filter(|x| !x.is_empty())
                    .collect();
                format!("sum {} ({})", k.to_lowercase(), names.join(", "))
            }
            None => "sum".to_string(),
        };
        return Ok(wrap(&wrapper, leaves(&args[0], &masked_args[0], window)?));
    }
    if kind.is_some() || !strip(rest).is_empty() {
        return Ok(None);
    }
    let vectors: Vec<usize> = (0..masked_args.len())
        .filter(|&i| !LITERAL.is_match(&masked_args[i]))
        .collect();
    if vectors.len() != 1 {
        return Ok(None);
    }
    if func == "histogram_quantile" {
        if args.len() != 2 || vectors != [1] {
            return Ok(None);
        }
        return Ok(wrap(
            "sum without (le, vmrange)",
            leaves(&args[1], &masked_args[1], window)?,
        ));
    }
    if PRESERVING.contains(&func.as_str()) {
        return leaves(&args[vectors[0]], &masked_args[vectors[0]], window);
    }
    Ok(None)
}

/// Per-series minimum of two count vectors, keeping only series present on both sides.
fn min2(x: &str, y: &str) -> String {
    format!("(({x}) <= ({y})) or (({y}) and ({x}))")
}

/// Query for the samples the source observed behind each value of `expr`, per series and
/// bucket `step` (a formatted duration, e.g. "1m"), or None if no exact count can be derived.
pub fn observed_count_query(expr: &str, step: &str) -> Option<String> {
    let text = strip_comments(expr);
    let masked = mask_strings(&text);
    match leaves(&text, &masked, step) {
        Ok(Some(l)) => fold(&l).map(|f| f.0),
        _ => None, // unbalanced parentheses: let the source report the syntax error
    }
}

/// `observed_count_query` with the bucket given in ms.
pub fn observed_count_query_ms(expr: &str, step_ms: i64) -> Option<String> {
    observed_count_query(expr, &format_duration(step_ms))
}

/// True if the adapter's `count` for `expr` is observed samples.
pub fn counts_are_observed(expr: &str) -> bool {
    observed_count_query(expr, "1m").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        assert_eq!(
            observed_count_query("rate(x[5m])", "1m").unwrap(),
            "count_over_time(x[1m])"
        );
        assert_eq!(
            observed_count_query("sum by (job) (x)", "1m").unwrap(),
            "sum by (job) (count_over_time(x[1m]))"
        );
        assert_eq!(
            observed_count_query("a / b", "1m").unwrap(),
            "((count_over_time(a[1m])) <= (count_over_time(b[1m]))) or ((count_over_time(b[1m])) and (count_over_time(a[1m])))"
        );
        assert_eq!(
            observed_count_query("x * 1e-3", "1m").unwrap(),
            "count_over_time(x[1m])"
        );
        assert!(observed_count_query("x > 1", "1m").is_none());
        assert!(observed_count_query("(x", "1m").is_none());
    }
}
