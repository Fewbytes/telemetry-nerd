//! What the catalog says about a panel's y axis (port of `charts/ycontext.py`, spec §6.2).
//!
//! Numbers in bounds notations are ASCII digits here; Python's `\d` also takes other Unicode
//! decimal digits.

use std::sync::LazyLock;

use regex::Regex;
use tn_model::pyjson::format_g;

use crate::pyre;

/// bounds claim -> (natural lower, natural upper); None = unbounded on that side
/// A natural range: (lower, upper), None = unbounded on that side.
pub type Range = (Option<f64>, Option<f64>);

pub const NATURAL: &[(&str, Range)] = &[
    ("≥0", (Some(0.0), None)),
    ("[0,1]", (Some(0.0), Some(1.0))),
    ("[0,100]", (Some(0.0), Some(100.0))),
    ("none", (None, None)),
];

static SELECTOR: LazyLock<Regex> =
    LazyLock::new(|| pyre::full(r"(?s)\s*([a-zA-Z_:][a-zA-Z0-9_:]*)\s*(\{[^{}]*\})?\s*"));
static RATE: LazyLock<Regex> = LazyLock::new(|| {
    pyre::full(
        r"\s*(?:rate|irate|increase)\(\s*([a-zA-Z_:][a-zA-Z0-9_:]*\s*(?:\{[^{}]*\})?)\s*\[[^\]]+\]\s*\)\s*",
    )
});
const NUM: &str = r"[-+]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][-+]?[0-9]+)?";
static INTERVAL: LazyLock<Regex> =
    LazyLock::new(|| pyre::full(&format!(r"\[\s*({NUM})\s*,\s*({NUM})\s*\]")));
static HALF: LazyLock<Regex> = LazyLock::new(|| pyre::full(&format!(r"(≥|>=|≤|<=)\s*({NUM})")));

/// `(metric, "{matchers}" or "")` when the whole expression is one plain selector.
pub fn selector_parts(expr: &str) -> Option<(String, String)> {
    let c = SELECTOR.captures(expr)?;
    Some((
        c[1].to_string(),
        c.get(2).map_or(String::new(), |m| m.as_str().to_string()),
    ))
}

/// `(metric, "{matchers}" or "")` when the expression is rate/irate/increase of one selector.
pub fn counter_rate_parts(expr: &str) -> Option<(String, String)> {
    let c = RATE.captures(expr)?;
    selector_parts(&c[1])
}

/// The metric when the expression is rate/irate/increase of one plain selector.
pub fn counter_rate_metric(expr: &str) -> Option<String> {
    counter_rate_parts(expr).map(|p| p.0)
}

fn num(s: &str) -> f64 {
    s.parse().unwrap_or(f64::NAN)
}

/// `(lo, hi)` for a bounds notation: a preset, `[lo,hi]`, `≥lo` or `≤hi`; None if not one.
pub fn parse_bounds(text: &str) -> Option<(Option<f64>, Option<f64>)> {
    let t = crate::pyd::py_strip(text);
    if let Some((_, r)) = NATURAL.iter().find(|(k, _)| *k == t) {
        return Some(*r);
    }
    if let Some(c) = INTERVAL.captures(t) {
        let (lo, hi) = (num(&c[1]), num(&c[2]));
        return (lo < hi).then_some((Some(lo), Some(hi)));
    }
    if let Some(c) = HALF.captures(t) {
        let v = num(&c[2]);
        return Some(if matches!(&c[1], "≥" | ">=") {
            (Some(v), None)
        } else {
            (None, Some(v))
        });
    }
    None
}

/// The stored spelling of a bounds notation (`[100,599]`, `≥-40`), or None if invalid.
pub fn canonical_bounds(text: &str) -> Option<String> {
    let rng = parse_bounds(text)?;
    if let Some((k, _)) = NATURAL.iter().find(|(_, r)| *r == rng) {
        return Some(k.to_string());
    }
    Some(match rng {
        (Some(lo), Some(hi)) => format!("[{},{}]", format_g(lo, 6), format_g(hi, 6)),
        (Some(lo), None) => format!("≥{}", format_g(lo, 6)),
        (None, Some(hi)) => format!("≤{}", format_g(hi, 6)),
        (None, None) => unreachable!("presets cover (None, None)"),
    })
}

pub fn natural_range(bounds: Option<&str>) -> (Option<f64>, Option<f64>) {
    parse_bounds(bounds.unwrap_or("")).unwrap_or((None, None))
}
