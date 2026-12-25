//! Bounds notation and plain-selector reading (the pure parts of `charts/ycontext.py` the
//! catalog uses).

use std::sync::LazyLock;

use regex::Regex;
use tn_model::pyjson::format_g;

/// bounds presets -> (natural lower, natural upper); None = unbounded on that side
/// (lo, hi), either end open
pub type Range = (Option<f64>, Option<f64>);

pub const NATURAL: [(&str, Range); 4] = [
    ("≥0", (Some(0.0), None)),
    ("[0,1]", (Some(0.0), Some(1.0))),
    ("[0,100]", (Some(0.0), Some(100.0))),
    ("none", (None, None)),
];

static SELECTOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*([a-zA-Z_:][a-zA-Z0-9_:]*)\s*(\{[^{}]*\})?\s*$").unwrap());
static RATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:rate|irate|increase)\(\s*([a-zA-Z_:][a-zA-Z0-9_:]*\s*(?:\{[^{}]*\})?)\s*\[[^\]]+\]\s*\)\s*$")
        .unwrap()
});
const NUM: &str = r"[-+]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][-+]?\d+)?";
static INTERVAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"^\[\s*({NUM})\s*,\s*({NUM})\s*\]$")).unwrap());
static HALF: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"^(≥|>=|≤|<=)\s*({NUM})$")).unwrap());

/// (metric, `{matchers}` or "") when the whole expression is one plain selector.
pub fn selector_parts(expr: &str) -> Option<(String, String)> {
    let m = SELECTOR.captures(expr)?;
    Some((
        m[1].to_string(),
        m.get(2).map(|g| g.as_str().to_string()).unwrap_or_default(),
    ))
}

/// (metric, `{matchers}` or "") when the expression is rate/irate/increase of one selector.
pub fn counter_rate_parts(expr: &str) -> Option<(String, String)> {
    let m = RATE.captures(expr)?;
    selector_parts(&m[1])
}

pub fn counter_rate_metric(expr: &str) -> Option<String> {
    counter_rate_parts(expr).map(|p| p.0)
}

fn float(s: &str) -> f64 {
    s.parse().unwrap_or(f64::NAN)
}

/// (lo, hi) for a bounds notation: a preset, `[lo,hi]`, `≥lo` or `≤hi`; None if not one.
pub fn parse_bounds(text: &str) -> Option<(Option<f64>, Option<f64>)> {
    let t = text.trim();
    if let Some((_, r)) = NATURAL.iter().find(|(k, _)| *k == t) {
        return Some(*r);
    }
    if let Some(m) = INTERVAL.captures(t) {
        let (lo, hi) = (float(&m[1]), float(&m[2]));
        return (lo < hi).then_some((Some(lo), Some(hi)));
    }
    if let Some(m) = HALF.captures(t) {
        let v = float(&m[2]);
        return Some(if matches!(&m[1], "≥" | ">=") {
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
    if let Some((preset, _)) = NATURAL.iter().find(|(_, r)| *r == rng) {
        return Some(preset.to_string());
    }
    Some(match rng {
        (Some(lo), Some(hi)) => format!("[{},{}]", format_g(lo, 6), format_g(hi, 6)),
        (Some(lo), None) => format!("≥{}", format_g(lo, 6)),
        (None, Some(hi)) => format!("≤{}", format_g(hi, 6)),
        (None, None) => unreachable!("none is a preset"),
    })
}

pub fn natural_range(bounds: Option<&str>) -> (Option<f64>, Option<f64>) {
    parse_bounds(bounds.unwrap_or("")).unwrap_or((None, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds() {
        assert_eq!(canonical_bounds(" [0, 1] ").as_deref(), Some("[0,1]"));
        assert_eq!(canonical_bounds("[100,599]").as_deref(), Some("[100,599]"));
        assert_eq!(canonical_bounds(">=-40").as_deref(), Some("≥-40"));
        assert_eq!(canonical_bounds(">=0").as_deref(), Some("≥0"));
        assert_eq!(canonical_bounds("<=1.50").as_deref(), Some("≤1.5"));
        assert_eq!(canonical_bounds("[1,1]"), None);
        assert_eq!(canonical_bounds("positive"), None);
        assert_eq!(canonical_bounds("[0,1e7]").as_deref(), Some("[0,1e+07]"));
    }

    #[test]
    fn selectors() {
        assert_eq!(
            selector_parts(" up{job=\"a\"} "),
            Some(("up".into(), "{job=\"a\"}".into()))
        );
        assert_eq!(selector_parts("sum(up)"), None);
        assert_eq!(
            counter_rate_metric("rate(x_total{a=\"b\"}[5m])").as_deref(),
            Some("x_total")
        );
    }
}
