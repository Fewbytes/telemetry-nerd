//! Catalog claims and resolution (port of `catalog/models.py`).
//!
//! A field's value is never stored bare: each origin keeps its own claim and the winner is
//! computed on read, so a lower-ranked claim that contradicts the winner stays visible.

use std::cmp::Ordering;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::pyx::{dumps_sorted, py_eq, py_repr, repr_sorted};
use crate::ycontext::canonical_bounds;
use crate::{CatalogError, Result};

/// precedence: user > claude > stats > context > pack > metadata > rule
pub const ORIGIN_RANK: [(&str, i64); 7] = [
    ("rule", 0),
    ("metadata", 1),
    ("pack", 2),
    ("context", 3),
    ("stats", 4),
    ("claude", 5),
    ("user", 6),
];

pub fn origin_rank(origin: &str) -> Option<i64> {
    ORIGIN_RANK.iter().find(|(o, _)| *o == origin).map(|(_, r)| *r)
}

pub fn origin_names() -> Vec<&'static str> {
    ORIGIN_RANK.iter().map(|(o, _)| *o).collect()
}

pub const FIELDS: [&str; 12] = [
    "type",
    "unit",
    "bounds",
    "additivity_series",
    "additivity_time",
    "role",
    "description",
    "histogram_family",
    "operating_profile_ref",
    "thresholds",
    "statistic",
    "typical_range",
];

pub const PROSE_FIELDS: [&str; 1] = ["description"];
pub const METRIC_TYPES: [&str; 7] = [
    "counter",
    "gauge",
    "histogram",
    "summary",
    "gaugehistogram",
    "info",
    "stateset",
];
pub const BOUNDS: [&str; 4] = ["≥0", "[0,1]", "[0,100]", "none"];
pub const ADDITIVITY: [&str; 3] = ["additive", "intensive", "none"];
const TEXT: [&str; 4] = ["unit", "role", "description", "operating_profile_ref"];
pub const STATISTIC: [&str; 12] = [
    "count",
    "count_below",
    "sum",
    "min",
    "max",
    "mean",
    "ratio",
    "median",
    "percentile",
    "truncated_mean",
    "mad",
    "iqr",
];
pub const THRESHOLD_TONES: [&str; 3] = ["bad", "warn", "info"];

fn finite_number(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()),
        _ => None,
    }
}

fn validate_thresholds(value: &Value) -> Result<()> {
    let Some(list) = value.as_array().filter(|l| !l.is_empty() && l.len() <= 8) else {
        return Err(CatalogError::invalid(
            "thresholds must be a list of 1 to 8 {value, label, tone} objects",
        ));
    };
    for t in list {
        let ok = t.as_object().is_some_and(|o| {
            o.keys()
                .all(|k| matches!(k.as_str(), "value" | "label" | "tone" | "direction"))
                && finite_number(o.get("value")).is_some()
                && o.get("label").and_then(Value::as_str).is_some_and(|l| {
                    let n = l.trim().chars().count();
                    n > 0 && n <= 80
                })
                && o.get("tone")
                    .is_none_or(|x| x.as_str().is_some_and(|s| THRESHOLD_TONES.contains(&s)))
                && o.get("direction")
                    .is_none_or(|x| matches!(x.as_str(), Some("above" | "below")))
        });
        if !ok {
            return Err(CatalogError::invalid(
                "each threshold needs a finite `value`, a short `label`, `tone` bad|warn|info and \
                 optionally `direction` above|below",
            ));
        }
    }
    Ok(())
}

fn validate_typical_range(value: &Value) -> Result<()> {
    let ok = value.as_object().is_some_and(|o| {
        let (lo, hi, n) = (
            finite_number(o.get("lo")),
            finite_number(o.get("hi")),
            finite_number(o.get("n")),
        );
        matches!((lo, hi, n), (Some(lo), Some(hi), Some(n)) if lo <= hi && n > 0.0)
            && o.get("window").is_some_and(Value::is_string)
    });
    if ok {
        Ok(())
    } else {
        Err(CatalogError::invalid(
            "typical_range must be {lo, hi, n, window, ...} with finite lo <= hi and n > 0",
        ))
    }
}

/// The value if it is valid for the field (bounds in their stored spelling), else ValueError.
pub fn validate_value(field: &str, value: &Value) -> Result<Value> {
    if !FIELDS.contains(&field) {
        return Err(CatalogError::invalid(format!(
            "unknown catalog field {}; expected one of {}",
            crate::pyx::repr_str(field),
            repr_sorted(FIELDS)
        )));
    }
    if field == "bounds" {
        return match value.as_str().and_then(canonical_bounds) {
            Some(c) => Ok(Value::String(c)),
            None => Err(CatalogError::invalid(format!(
                "invalid bounds {}; expected one of {}, or a numeric range '[lo,hi]' (lo < hi), '≥lo' or '≤hi'",
                py_repr(value),
                repr_sorted(BOUNDS)
            ))),
        };
    }
    let enumeration: Option<&[&str]> = match field {
        "type" => Some(&METRIC_TYPES),
        "additivity_series" | "additivity_time" => Some(&ADDITIVITY),
        "statistic" => Some(&STATISTIC),
        _ => None,
    };
    if let Some(e) = enumeration {
        if !value.as_str().is_some_and(|s| e.contains(&s)) {
            return Err(CatalogError::invalid(format!(
                "invalid {field} {}; expected one of {}",
                py_repr(value),
                repr_sorted(e.iter().copied())
            )));
        }
    } else if TEXT.contains(&field) {
        if !value.as_str().is_some_and(|s| !s.trim().is_empty()) {
            return Err(CatalogError::invalid(format!("{field} must be a non-empty string")));
        }
    } else if field == "thresholds" {
        validate_thresholds(value)?;
    } else if field == "typical_range" {
        validate_typical_range(value)?;
    } else if field == "histogram_family"
        && !value
            .as_array()
            .is_some_and(|a| !a.is_empty() && a.iter().all(Value::is_string))
    {
        return Err(CatalogError::invalid(
            "histogram_family must be a non-empty list of metric names",
        ));
    }
    Ok(value.clone())
}

/// A `histogram_family` claim's members describe a native histogram: no `_bucket` series.
pub fn native_family<S: AsRef<str>>(members: &[S]) -> bool {
    !members.iter().any(|m| m.as_ref().ends_with("_bucket"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Claim {
    pub field: String,
    pub value: Value,
    pub origin: String,
    pub confidence: f64,
    pub verified_by: Option<String>,
    /// where this came from: file:line, URL, rule id, ...
    pub citation: Option<String>,
    pub ts_ms: i64,
}

impl Claim {
    pub fn new(field: &str, value: Value, origin: &str, confidence: f64, citation: Option<&str>, ts_ms: i64) -> Claim {
        Claim {
            field: field.into(),
            value,
            origin: origin.into(),
            confidence,
            verified_by: None,
            citation: citation.map(String::from),
            ts_ms,
        }
    }

    /// `model_dump()`.
    pub fn to_json(&self) -> Value {
        json!({
            "field": self.field,
            "value": self.value,
            "origin": self.origin,
            "confidence": self.confidence,
            "verified_by": self.verified_by,
            "citation": self.citation,
            "ts_ms": self.ts_ms,
        })
    }

    fn rank_cmp(&self, other: &Claim) -> Ordering {
        let r = |c: &Claim| origin_rank(&c.origin).unwrap_or(-1);
        r(self)
            .cmp(&r(other))
            .then(
                self.confidence
                    .partial_cmp(&other.confidence)
                    .unwrap_or(Ordering::Equal),
            )
            .then(self.ts_ms.cmp(&other.ts_ms))
            .then_with(|| dumps_sorted(&self.value).cmp(&dumps_sorted(&other.value)))
    }
}

/// Winner: highest origin rank, then confidence, then recency (then the value, so resolution
/// is independent of input order). The first of equal maxima, as Python's `max`.
pub fn resolve<'a>(claims: impl IntoIterator<Item = &'a Claim>) -> Option<&'a Claim> {
    let mut best: Option<&Claim> = None;
    for c in claims {
        if best.is_none_or(|b| c.rank_cmp(b) == Ordering::Greater) {
            best = Some(c);
        }
    }
    best
}

/// Winner first (stable for equal ranks, as `sorted(reverse=True)`).
pub fn ordered(claims: impl IntoIterator<Item = Claim>) -> Vec<Claim> {
    let mut v: Vec<Claim> = claims.into_iter().collect();
    v.sort_by(|a, b| b.rank_cmp(a));
    v
}

#[derive(Clone, Debug, PartialEq)]
pub struct CatalogEntry {
    pub source: String,
    pub metric: String,
    /// false once a re-learn no longer sees the metric (claims are kept)
    pub present: bool,
    pub first_seen_ms: i64,
    pub last_seen_ms: i64,
    /// resolved value per field
    pub fields: IndexMap<String, Claim>,
    /// every claim per field, winner first
    pub claims: IndexMap<String, Vec<Claim>>,
    pub family: Option<String>,
    pub dimension: Option<String>,
    pub is_family: bool,
    pub family_members: Option<i64>,
    /// claims shown are the family's (the member has none of its own)
    pub inherited_from: Option<String>,
}

impl CatalogEntry {
    /// Fields where a lower-ranked claim disagrees with the winner (prose never conflicts).
    pub fn conflicts(&self) -> IndexMap<String, Vec<Claim>> {
        self.claims
            .iter()
            .filter(|(f, cs)| {
                !PROSE_FIELDS.contains(&f.as_str()) && cs[1..].iter().any(|c| !py_eq(&c.value, &cs[0].value))
            })
            .map(|(f, cs)| {
                (
                    f.clone(),
                    cs[1..]
                        .iter()
                        .filter(|c| !py_eq(&c.value, &cs[0].value))
                        .cloned()
                        .collect(),
                )
            })
            .collect()
    }

    pub fn field_value(&self, field: &str) -> Option<&Value> {
        self.fields.get(field).map(|c| &c.value)
    }

    /// `model_dump(exclude=...)` with the excluded keys left out.
    pub fn to_json(&self, exclude_fields: bool) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("source".into(), json!(self.source));
        m.insert("metric".into(), json!(self.metric));
        m.insert("present".into(), json!(self.present));
        m.insert("first_seen_ms".into(), json!(self.first_seen_ms));
        m.insert("last_seen_ms".into(), json!(self.last_seen_ms));
        if !exclude_fields {
            m.insert(
                "fields".into(),
                Value::Object(self.fields.iter().map(|(f, c)| (f.clone(), c.to_json())).collect()),
            );
        }
        m.insert(
            "claims".into(),
            Value::Object(
                self.claims
                    .iter()
                    .map(|(f, cs)| (f.clone(), Value::Array(cs.iter().map(Claim::to_json).collect())))
                    .collect(),
            ),
        );
        m.insert("family".into(), json!(self.family));
        m.insert("dimension".into(), json!(self.dimension));
        m.insert("is_family".into(), json!(self.is_family));
        m.insert("family_members".into(), json!(self.family_members));
        m.insert("inherited_from".into(), json!(self.inherited_from));
        m
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct RelearnDiff {
    pub new: Vec<String>,
    pub removed: Vec<String>,
    pub returned: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(origin: &str, conf: f64, ts: i64, v: Value) -> Claim {
        Claim::new("unit", v, origin, conf, None, ts)
    }

    #[test]
    fn precedence() {
        let cs = [
            c("rule", 0.9, 5, json!("s")),
            c("pack", 0.1, 1, json!("ms")),
            c("pack", 0.1, 2, json!("us")),
        ];
        assert_eq!(resolve(&cs).unwrap().value, json!("us"));
        let o = ordered(cs.to_vec());
        assert_eq!(
            o.iter().map(|c| c.value.as_str().unwrap()).collect::<Vec<_>>(),
            ["us", "ms", "s"]
        );
    }

    #[test]
    fn validation() {
        assert_eq!(validate_value("bounds", &json!(">=0")).unwrap(), json!("≥0"));
        let e = validate_value("bounds", &json!("x")).unwrap_err().to_string();
        assert_eq!(
            e,
            "invalid bounds 'x'; expected one of ['[0,100]', '[0,1]', 'none', '≥0'], or a numeric range '[lo,hi]' (lo < hi), '≥lo' or '≤hi'"
        );
        assert!(validate_value("type", &json!("counter")).is_ok());
        assert_eq!(
            validate_value("type", &json!("timer")).unwrap_err().to_string(),
            "invalid type 'timer'; expected one of ['counter', 'gauge', 'gaugehistogram', 'histogram', 'info', 'stateset', 'summary']"
        );
        assert!(validate_value("thresholds", &json!([{"value": 1, "label": "SLO", "tone": "bad"}])).is_ok());
        assert!(validate_value("thresholds", &json!([{"value": true, "label": "SLO"}])).is_err());
        assert!(validate_value("typical_range", &json!({"lo": 1, "hi": 2, "n": 3, "window": "30m"})).is_ok());
        assert!(validate_value("role", &json!("  ")).is_err());
        assert!(
            validate_value("nope", &json!(1))
                .unwrap_err()
                .to_string()
                .starts_with("unknown catalog field 'nope'")
        );
    }
}
