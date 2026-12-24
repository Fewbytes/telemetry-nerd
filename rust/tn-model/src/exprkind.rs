//! Classify PromQL so percentiles are never aggregated (port of `analysis/exprkind.py`,
//! principles 4 and 10). A quantile expression must be outermost; the number of observations
//! behind each value is derived from the same histogram so a percentile travels with n.
//!
//! Positions are byte offsets: `mask_strings` blanks each byte of a quoted character, so the
//! masked text and the text stay byte-aligned (Python's character offsets map to the same
//! substrings).

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::error::{Result, ValueError};
use crate::pytext::{py_float, py_regex, strip};
use crate::time::{format_duration, parse_duration};

pub const RATE_INTERVAL: &str = "$__rate_interval";
pub const QUANTILE_HINT: &str = "never aggregate percentiles: aggregate the histogram first and take the quantile \
once, e.g. histogram_quantile(0.95, sum by (region) (rate(x[$__rate_interval]))); \
for summaries query one {quantile=...} selector as is";
pub const AGGREGATED: &str = "percentile aggregation refused: a quantile must be the outermost expression \
(optionally scaled by a number); wrapping it in sum/avg/max/over_time/arithmetic \
aggregates percentiles";
pub const UNSUPPORTED: &str = "percentile aggregation refused: quantile()/median()/median_over_time/quantiles_over_time/\
histogram_quantiles aggregate or multiply percentiles; use histogram_quantile(q, \
sum by (...) (rate(x[$__rate_interval]))) or quantile_over_time on a single series";

const NUM: &str = r"[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?";

static QCALL: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"(?i)\b(histogram_quantile|quantile_over_time)\s*\("));
static OTHER_QUANTILES: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(
        r"(?i)\b(?:median_over_time|quantiles_over_time|histogram_quantiles|(?:quantile|median)\s*(?:(?:by|without)\s*\([^()]*\)\s*)?\()",
    )
});
static SCALE: LazyLock<Regex> = LazyLock::new(|| py_regex(&format!(r"^(?:\s*[*/]\s*{NUM})+\s*$")));
static LEFT_SCALE: LazyLock<Regex> =
    LazyLock::new(|| py_regex(&format!(r"^(?:\s*{NUM}\s*\*)+\s*$")));
static WINDOW: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"\[([0-9]+(?:ms|s|m|h|d|w))(?::[^\]]*)?\]"));
static SIMPLE: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(concat!(
        r"(?i)^\s*(?:sum\s*(?:(?:by|without)\s*\([^()]*\)\s*)?\(\s*(?P<f1>rate|increase)\s*\([^()]*\)\s*\)",
        r"(?:\s*(?:by|without)\s*\([^()]*\))?|(?P<f2>rate|increase)\s*\([^()]*\))\s*$"
    ))
});
static CLASSIC: LazyLock<Regex> = LazyLock::new(|| py_regex(r"_bucket\b|\ble\b"));
static SUMMARY_Q: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r#"\bquantile\s*(?:=~?|!=|!~)\s*["'`]"#));
static SELECTOR: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"^\s*(?:[a-zA-Z_:][a-zA-Z0-9_:]*\s*)?\{[^{}]*\}\s*$"));
static AGG: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(r"(?i)^\s*sum\s*(?:(?P<mod>by|without)\s*\((?P<labels>[^()]*)\)\s*)?\(")
});
static TRAILING_MOD: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"(?i)^\s*(?P<mod>by|without)\s*\((?P<labels>[^()]*)\)\s*$"));
static WINDOWED_CALL: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"(?i)^\s*(?:rate|increase)\s*\("));
static ANY_SELECTOR: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"^\s*[a-zA-Z_:][a-zA-Z0-9_:]*\s*(\{[^{}]*\})?\s*$"));
static WINDOW_ONLY: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(r"^\[\s*(?:[0-9]+(?:ms|s|m|h|d|w|y))+\s*\]$|^\[\s*\$__rate_interval\s*\]$")
});
static HISTOGRAM_HINT: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"(?i)_bucket\b|\bvmrange\b|\bby\s*\([^()]*\ble\b[^()]*\)"));
static MATCHING: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"(?i)^\s*(?:bool\b|on\s*\(|ignoring\s*\(|group_left|group_right)"));
static RATE_FN: LazyLock<Regex> = LazyLock::new(|| py_regex(r"(?i)\b(rate|increase)\s*\("));

/// Observations needed for a meaningful quantile: ~10 beyond it, n >= 10/(1-q).
pub fn min_samples(q: f64) -> Result<i64> {
    if !(0.0 < q && q < 1.0) {
        return Err(ValueError::new(format!(
            "quantile must be in (0, 1), got {}",
            crate::pyjson::float_repr(q)
        )));
    }
    Ok(crate::pytext::py_round(10.0 / (1.0 - q), 6).ceil() as i64)
}

/// Grafana's $__rate_interval: at least 4 scrapes, and never shorter than a step.
pub fn rate_interval_ms(step_ms: i64, resolution_ms: i64) -> i64 {
    (4 * resolution_ms).max(step_ms + resolution_ms)
}

/// The range windows written in an expression (x[1m], subqueries' ranges), in ms.
pub fn range_windows_ms(expr: &str) -> Result<Vec<i64>> {
    let text = strip_comments(expr);
    WINDOW
        .captures_iter(&text)
        .map(|c| parse_duration(&c[1]))
        .collect()
}

pub fn expand(expr: &str, step_ms: i64, resolution_ms: i64) -> String {
    if !expr.contains(RATE_INTERVAL) {
        return expr.to_string();
    }
    expr.replace(
        RATE_INTERVAL,
        &format_duration(rate_interval_ms(step_ms, resolution_ms)),
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuantileExpr {
    pub q: Option<f64>,
    /// `histogram_quantile` | `quantile_over_time` | `summary`
    pub func: String,
    pub count_expr: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ExprAnalysis {
    pub quantile: Option<QuantileExpr>,
    pub problem: Option<String>,
}

fn is_quote(c: char) -> bool {
    matches!(c, '"' | '\'' | '`')
}

/// Drop `# ...` comments (outside quotes): a quote inside a comment must not open a string.
pub fn strip_comments(expr: &str) -> String {
    let chars: Vec<char> = expr.chars().collect();
    let mut out = String::with_capacity(expr.len());
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' && q != '`' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 1;
            } else if c == q {
                quote = None;
            }
        } else if is_quote(c) {
            quote = Some(c);
            out.push(c);
        } else if c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// Remove redundant outer parentheses: `((x))` -> `x`.
pub fn peel_parens(expr: &str) -> Result<String> {
    let mut text = strip(expr).to_string();
    loop {
        let masked = mask_strings(&text);
        if masked.starts_with('(') && close(&masked, 0)? == masked.len() - 1 {
            text = strip(&text[1..text.len() - 1]).to_string();
        } else {
            return Ok(text);
        }
    }
}

/// Blank out quoted text (keeping byte positions) so label values cannot fool the scanner.
pub fn mask_strings(expr: &str) -> String {
    let chars: Vec<(usize, char)> = expr.char_indices().collect();
    let mut out: Vec<u8> = expr.as_bytes().to_vec();
    let blank = |out: &mut Vec<u8>, k: usize| {
        let (at, c) = chars[k];
        for b in &mut out[at..at + c.len_utf8()] {
            *b = b' ';
        }
    };
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i].1;
        if let Some(q) = quote {
            if c == '\\' && q != '`' {
                blank(&mut out, i);
                if i + 1 < chars.len() {
                    blank(&mut out, i + 1);
                }
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            } else {
                blank(&mut out, i);
            }
        } else if is_quote(c) {
            quote = Some(c);
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_default()
}

pub const UNBALANCED: &str = "unbalanced parentheses in expression";

/// Byte index of the bracket closing the one at `open_idx` (any of `([{`).
pub fn close(masked: &str, open_idx: usize) -> Result<usize> {
    let mut depth = 0i64;
    for (i, c) in masked.bytes().enumerate().skip(open_idx) {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(i);
                }
            }
            _ => {}
        }
    }
    Err(ValueError::new(UNBALANCED))
}

/// Top-level comma-separated arguments of `expr[start..end]` (stripped).
pub fn split_args(expr: &str, masked: &str, start: usize, end: usize) -> Vec<String> {
    let mut args = vec![];
    let (mut depth, mut last) = (0i64, start);
    let mb = masked.as_bytes();
    for (i, &c) in mb.iter().enumerate().take(end).skip(start) {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                args.push(strip(&expr[last..i]).to_string());
                last = i + 1;
            }
            _ => {}
        }
    }
    args.push(strip(&expr[last..end]).to_string());
    args
}

fn count_expr(func: &str, inner: &str) -> Result<Option<String>> {
    if func == "quantile_over_time" {
        return Ok(Some(format!("count_over_time({inner})")));
    }
    let masked = mask_strings(inner);
    let Some(m) = SIMPLE.captures(&masked) else {
        return Ok(None);
    };
    let total = if CLASSIC.is_match(&masked) {
        format!("max without (le) ({inner})")
    } else {
        format!("histogram_count({inner})")
    };
    let f = m
        .name("f1")
        .or_else(|| m.name("f2"))
        .map_or("", |x| x.as_str());
    if f.to_lowercase() == "increase" {
        return Ok(Some(total));
    }
    let windows: BTreeSet<&str> = WINDOW
        .captures_iter(&masked)
        .map(|c| c.get(1).map_or("", |x| x.as_str()))
        .collect();
    if windows.len() != 1 {
        return Ok(None);
    }
    let w = windows.iter().next().copied().unwrap_or("");
    let secs = parse_duration(w)? as f64 / 1000.0;
    Ok(Some(format!(
        "({total}) * {}",
        crate::pyjson::format_g(secs, 6)
    )))
}

pub fn analyze(expr: &str) -> Result<ExprAnalysis> {
    let expr = peel_parens(&strip_comments(expr))?;
    let masked = mask_strings(&expr);
    if OTHER_QUANTILES.is_match(&masked) {
        return Ok(ExprAnalysis {
            quantile: None,
            problem: Some(UNSUPPORTED.into()),
        });
    }
    let calls: Vec<regex::Captures> = QCALL.captures_iter(&masked).collect();
    if calls.is_empty() {
        if SUMMARY_Q.is_match(&masked) {
            if SELECTOR.is_match(&masked) {
                return Ok(ExprAnalysis {
                    quantile: Some(QuantileExpr {
                        q: None,
                        func: "summary".into(),
                        count_expr: None,
                    }),
                    problem: None,
                });
            }
            return Ok(ExprAnalysis {
                quantile: None,
                problem: Some(AGGREGATED.into()),
            });
        }
        return Ok(ExprAnalysis::default());
    }
    let first = &calls[0];
    let whole = first.get(0).expect("match");
    let open_idx = whole.end() - 1;
    let close_idx = close(&masked, open_idx)?;
    let (head, tail) = (&masked[..whole.start()], &masked[close_idx + 1..]);
    if calls.len() > 1
        || (!strip(head).is_empty() && !LEFT_SCALE.is_match(head))
        || (!strip(tail).is_empty() && !SCALE.is_match(tail))
    {
        return Ok(ExprAnalysis {
            quantile: None,
            problem: Some(AGGREGATED.into()),
        });
    }
    let func = first[1].to_lowercase();
    let args = split_args(&expr, &masked, open_idx + 1, close_idx);
    if args.len() != 2 {
        return Ok(ExprAnalysis {
            quantile: None,
            problem: Some(format!("{func} takes 2 arguments, got {}", args.len())),
        });
    }
    let count = count_expr(&func, &args[1])?;
    Ok(ExprAnalysis {
        quantile: Some(QuantileExpr {
            q: py_float(&args[0]),
            func,
            count_expr: count,
        }),
        problem: None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistogramSource {
    pub selector: String,
    pub by: Vec<String>,
}

struct Call {
    modifier: Option<String>,
    labels: Option<String>,
    inner: String,
    masked_inner: String,
    masked_tail: String,
}

fn call(text: &str, pattern: &Regex) -> Result<Option<Call>> {
    let masked = mask_strings(text);
    let Some(m) = pattern.captures(&masked) else {
        return Ok(None);
    };
    let open_idx = m.get(0).expect("match").end() - 1;
    let close_idx = close(&masked, open_idx)?;
    Ok(Some(Call {
        modifier: m.name("mod").map(|x| x.as_str().to_string()),
        labels: m.name("labels").map(|x| x.as_str().to_string()),
        inner: text[open_idx + 1..close_idx].to_string(),
        masked_inner: masked[open_idx + 1..close_idx].to_string(),
        masked_tail: masked[close_idx + 1..].to_string(),
    }))
}

fn labels_of(text: &str) -> Vec<String> {
    text.split(',')
        .map(strip)
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect()
}

/// sum [by (L)] (X) [by (L)], where X is another such sum or rate|increase(SEL[w]):
/// (selector, effective grouping labels incl. le), `["*"]` for a bare rate.
fn sum_source(text: &str) -> Result<Option<(String, Vec<String>)>> {
    let text = peel_parens(text)?;
    let Some(got) = call(&text, &AGG)? else {
        let Some(w) = call(&text, &WINDOWED_CALL)? else {
            return Ok(None);
        };
        if !strip(&w.masked_tail).is_empty() {
            return Ok(None);
        }
        let Some(bracket) = w.masked_inner.rfind('[') else {
            return Ok(None);
        };
        if !ANY_SELECTOR.is_match(&w.masked_inner[..bracket])
            || !WINDOW_ONLY.is_match(strip(&w.masked_inner[bracket..]))
        {
            return Ok(None);
        }
        return Ok(Some((
            strip(&w.inner[..bracket]).to_string(),
            vec!["*".into()],
        )));
    };
    let (mut modifier, mut labels) = (got.modifier, got.labels);
    if !strip(&got.masked_tail).is_empty() {
        let Some(t) = TRAILING_MOD.captures(&got.masked_tail) else {
            return Ok(None);
        };
        if modifier.is_some() {
            return Ok(None);
        }
        modifier = Some(t["mod"].to_string());
        labels = Some(t["labels"].to_string());
    }
    if modifier.is_some_and(|m| m.to_lowercase() == "without") {
        return Ok(None);
    }
    let mut by = labels_of(labels.as_deref().unwrap_or(""));
    let Some((sel, inner_by)) = sum_source(&got.inner)? else {
        return Ok(None);
    };
    if !inner_by.iter().any(|x| x == "*") {
        by.retain(|x| inner_by.contains(x));
    }
    Ok(Some((sel, by)))
}

/// The histogram behind a percentile (histogram_quantile(q, sum by (L) (rate|increase(SEL[w])))).
pub fn histogram_source(expr: &str) -> Result<Option<HistogramSource>> {
    let info = analyze(expr)?;
    match &info.quantile {
        Some(q) if q.func == "histogram_quantile" && info.problem.is_none() => {}
        _ => return Ok(None),
    }
    let expr = peel_parens(&strip_comments(expr))?;
    let masked = mask_strings(&expr);
    let Some(c) = QCALL.find(&masked) else {
        return Ok(None);
    };
    let open_idx = c.end() - 1;
    let args = split_args(&expr, &masked, open_idx + 1, close(&masked, open_idx)?);
    if !AGG.is_match(&mask_strings(&peel_parens(&args[1])?)) {
        return Ok(None);
    }
    let Some((sel, by)) = sum_source(&args[1])? else {
        return Ok(None);
    };
    Ok(Some(HistogramSource {
        selector: sel,
        by: by.into_iter().filter(|x| x != "le" && x != "*").collect(),
    }))
}

/// A non-quantile expression over histogram buckets.
pub fn looks_like_histogram(expr: &str) -> Result<bool> {
    if analyze(expr)?.quantile.is_some() {
        return Ok(false);
    }
    Ok(HISTOGRAM_HINT.is_match(&mask_strings(&strip_comments(expr))))
}

/// `/` as an operator (not inside a label value or comment).
pub fn has_division(expr: &str) -> bool {
    mask_strings(&strip_comments(expr)).contains('/')
}

/// (numerator, denominator) of an expression with exactly one top-level `/` and no
/// vector-matching modifier on it.
pub fn split_ratio(expr: &str) -> Result<Option<(String, String)>> {
    let text = peel_parens(&strip_comments(expr))?;
    let masked = mask_strings(&text);
    let (mut depth, mut cut) = (0i64, None::<usize>);
    for (i, c) in masked.bytes().enumerate() {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'/' if depth == 0 => {
                if cut.is_some() {
                    return Ok(None);
                }
                cut = Some(i);
            }
            _ => {}
        }
    }
    let Some(cut) = cut else {
        return Ok(None);
    };
    if MATCHING.is_match(&masked[cut + 1..]) {
        return Ok(None);
    }
    let (a, b) = (strip(&text[..cut]), strip(&text[cut + 1..]));
    Ok(if !a.is_empty() && !b.is_empty() {
        Some((a.into(), b.into()))
    } else {
        None
    })
}

/// (selector, grouping labels) of `[sum [by (L)]] (rate|increase(SEL[w]))`.
pub fn counter_rate_source(expr: &str) -> Result<Option<(String, Vec<String>)>> {
    sum_source(&peel_parens(&strip_comments(expr))?)
}

/// The windowed counter functions (rate, increase) an expression calls, lower case.
pub fn rate_functions(expr: &str) -> BTreeSet<String> {
    RATE_FN
        .captures_iter(&mask_strings(&strip_comments(expr)))
        .map(|c| c[1].to_lowercase())
        .collect()
}

/// Factor turning a value of `[sum [by (L)]] (rate|increase(SEL[w]))` into events per step.
pub fn events_per_step(expr: &str, step_ms: i64) -> Result<Option<f64>> {
    if counter_rate_source(expr)?.is_none() {
        return Ok(None);
    }
    let fns = rate_functions(expr);
    let windows: BTreeSet<i64> = range_windows_ms(expr)?.into_iter().collect();
    if fns.len() != 1 || windows.len() != 1 || step_ms <= 0 {
        return Ok(None);
    }
    let w = *windows.iter().next().expect("one window");
    if w <= 0 {
        return Ok(None);
    }
    Ok(Some(if fns.contains("increase") {
        step_ms as f64 / w as f64
    } else {
        step_ms as f64 / 1000.0
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantile_outermost() {
        let a = analyze("histogram_quantile(0.9, sum by (le) (rate(x_bucket[5m])))").unwrap();
        let q = a.quantile.unwrap();
        assert_eq!(q.q, Some(0.9));
        assert_eq!(
            q.count_expr.unwrap(),
            "(max without (le) (sum by (le) (rate(x_bucket[5m])))) * 300"
        );
        assert_eq!(
            analyze("avg(histogram_quantile(0.9, x))")
                .unwrap()
                .problem
                .unwrap(),
            AGGREGATED
        );
        assert_eq!(min_samples(0.99).unwrap(), 1000);
        assert_eq!(min_samples(0.5).unwrap(), 20);
        assert!(analyze("(x").is_err());
    }
}
