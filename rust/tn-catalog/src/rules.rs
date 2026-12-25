//! T0 rules: deterministic claims from source metadata and naming conventions (port of
//! `catalog/rules.py`). `metadata` is what the source declared (TYPE/HELP/UNIT); `rule` is what
//! the name conventions imply.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use tn_model::discovery::MetricInfo;

use crate::models::{Claim, resolve};
use crate::name_facts::{
    Facts, PERCENTILE_SUFFIX, RULE_PROVENANCE, SPAN_METRICS_LATENCY, SPAN_METRICS_RULE, name_unit,
};
use crate::pyx::repr_str;

/// how an origin is described next to a unit/type on a chart or in the metric card
pub fn provenance(origin: &str) -> &'static str {
    match origin {
        "user" => "set by user",
        "claude" => "provided by claude",
        "stats" => "measured from data",
        "context" => "repo, docs or dashboard",
        "pack" => "knowledge pack",
        "metadata" => "source metadata",
        _ => RULE_PROVENANCE,
    }
}

const MEMBERS: [&str; 3] = ["_bucket", "_sum", "_count"];

#[derive(Clone, Debug, PartialEq)]
pub struct ClaimSpec {
    pub field: String,
    pub value: Value,
    pub origin: String,
    pub confidence: f64,
    pub citation: Option<String>,
}

impl ClaimSpec {
    pub fn new(field: &str, value: Value, origin: &str, confidence: f64, citation: Option<String>) -> ClaimSpec {
        ClaimSpec {
            field: field.into(),
            value,
            origin: origin.into(),
            confidence,
            citation,
        }
    }

    pub fn to_claim(&self, ts_ms: i64) -> Claim {
        Claim {
            field: self.field.clone(),
            value: self.value.clone(),
            origin: self.origin.clone(),
            confidence: self.confidence,
            verified_by: None,
            citation: self.citation.clone(),
            ts_ms,
        }
    }
}

/// declared unit strings -> canonical; "1" (UCUM dimensionless) says nothing, so it is omitted
pub fn normalize_unit(declared: Option<&str>) -> Option<&'static str> {
    Some(match declared?.trim().to_lowercase().as_str() {
        "s" | "second" | "seconds" => "s",
        "ms" | "millisecond" | "milliseconds" => "ms",
        "us" | "microseconds" => "us",
        "ns" | "nanoseconds" => "ns",
        "by" | "b" | "byte" | "bytes" => "B",
        "hz" => "Hz",
        "w" => "W",
        "j" => "J",
        "cel" => "°C",
        "ratio" => "ratio",
        "percent" | "%" => "%",
        _ => return None,
    })
}

fn spec(out: &mut Vec<ClaimSpec>, field: &str, value: Value, origin: &str, conf: f64, why: impl Into<String>) {
    out.push(ClaimSpec::new(field, value, origin, conf, Some(why.into())));
}

/// Claims for one metric. `families` maps histogram base name -> "classic" | "native".
pub fn derive_claims(name: &str, info: Option<&MetricInfo>, families: &BTreeMap<String, String>) -> Vec<ClaimSpec> {
    let mut out = Vec::new();
    if let Some(info) = info {
        if let Some(t) = &info.metric_type {
            spec(&mut out, "type", json!(t), "metadata", 0.9, "declared TYPE");
        }
        if let Some(unit) = normalize_unit(info.unit.as_deref()) {
            let declared = info.unit.as_deref().unwrap_or_default();
            spec(
                &mut out,
                "unit",
                json!(unit),
                "metadata",
                0.9,
                format!("declared UNIT {}", repr_str(declared)),
            );
        }
        if let Some(h) = info.help.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
            spec(&mut out, "description", json!(h), "metadata", 0.9, "declared HELP");
        }
    }

    let n = name.replace('.', "_");
    let mut counter = false;
    let (mut unit, mut rule) = name_unit(&n);
    if name == SPAN_METRICS_LATENCY {
        unit = Some("s");
        rule = Some(SPAN_METRICS_RULE.to_string());
        spec(&mut out, "type", json!("histogram"), "rule", 0.8, SPAN_METRICS_RULE);
    }
    if let Some(u) = unit {
        let conf = if rule.as_deref() == Some("name:_total") {
            0.5
        } else {
            0.7
        };
        out.push(ClaimSpec::new("unit", json!(u), "rule", conf, rule.clone()));
    }

    if n.ends_with("_total") {
        counter = true;
        spec(&mut out, "type", json!("counter"), "rule", 0.8, "name:_total");
    } else if n.ends_with("_info") {
        spec(&mut out, "additivity_series", json!("none"), "rule", 0.8, "name:_info");
    }

    let summary = info.is_some_and(|i| i.metric_type.as_deref() == Some("summary"));
    if summary && !(n.ends_with("_sum") || n.ends_with("_count")) {
        spec(
            &mut out,
            "statistic",
            json!("percentile"),
            "rule",
            0.8,
            "summary base series (quantile label)",
        );
    } else if n.ends_with("_sum") {
        spec(&mut out, "statistic", json!("sum"), "rule", 0.5, "name:_sum");
    } else if n.ends_with("_count") {
        spec(&mut out, "statistic", json!("count"), "rule", 0.5, "name:_count");
    } else if PERCENTILE_SUFFIX.is_match(&n) {
        spec(
            &mut out,
            "statistic",
            json!("percentile"),
            "rule",
            0.6,
            "name:_pNN percentile convention",
        );
    }

    let base: Option<String> = MEMBERS.iter().find_map(|m| n.strip_suffix(m).map(String::from));
    let kind = families
        .get(name)
        .or_else(|| base.as_ref().and_then(|b| families.get(b)))
        .map(String::as_str);
    let fam_base: Option<String> = if families.contains_key(name) {
        Some(name.to_string())
    } else {
        base.clone()
    };
    if kind == Some("classic") && base.as_ref().is_some_and(|b| families.contains_key(b)) {
        counter = true;
        let b = base.as_deref().unwrap_or_default();
        spec(
            &mut out,
            "type",
            json!("counter"),
            "rule",
            0.7,
            format!("member of histogram {b}"),
        );
    }
    if kind == Some("classic") && families.contains_key(name) {
        spec(
            &mut out,
            "type",
            json!("histogram"),
            "rule",
            0.9,
            "classic histogram base: _bucket/_sum/_count",
        );
    }
    if let (Some(kind), Some(fb)) = (kind, fam_base) {
        let classic = kind == "classic";
        let members: Vec<String> = if classic {
            MEMBERS.iter().map(|m| format!("{fb}{m}")).collect()
        } else {
            vec![fb]
        };
        let why = if classic {
            "classic histogram: _bucket/_sum/_count series"
        } else {
            "metadata histogram without _bucket series (native)"
        };
        spec(
            &mut out,
            "histogram_family",
            json!(members),
            "rule",
            if classic { 0.95 } else { 0.9 },
            why,
        );
    }

    let push_rule = |out: &mut Vec<ClaimSpec>, f: &str, v: &str, c: f64| {
        out.push(ClaimSpec::new(f, json!(v), "rule", c, rule.clone()));
    };
    match unit {
        Some("s" | "ms" | "us" | "ns" | "B" | "Hz" | "W" | "J" | "count") => push_rule(&mut out, "bounds", "≥0", 0.7),
        Some("ratio") => push_rule(&mut out, "bounds", "[0,1]", 0.6),
        Some("%") => push_rule(&mut out, "bounds", "≥0", 0.4),
        _ => {}
    }

    if counter {
        spec(&mut out, "additivity_series", json!("additive"), "rule", 0.8, "counter");
        spec(
            &mut out,
            "additivity_time",
            json!("additive"),
            "rule",
            0.8,
            "counter (increase)",
        );
    } else if matches!(unit, Some("ratio" | "%")) {
        push_rule(&mut out, "additivity_series", "intensive", 0.7);
        push_rule(&mut out, "additivity_time", "intensive", 0.7);
    } else if unit == Some("B") && !n.ends_with("_info") {
        push_rule(&mut out, "additivity_series", "additive", 0.5);
    }
    out
}

/// Resolve the unit and type winners among already-stored claims.
pub fn facts_from_claims(claims: &[Claim]) -> Facts {
    let unit = resolve(claims.iter().filter(|c| c.field == "unit"));
    let kind = resolve(claims.iter().filter(|c| c.field == "type"));
    let statistic = resolve(claims.iter().filter(|c| c.field == "statistic"));
    let s = |c: Option<&Claim>| c.and_then(|c| c.value.as_str().map(String::from));
    Facts {
        unit: s(unit),
        r#type: s(kind),
        unit_provenance: unit.map(|c| provenance(&c.origin).to_string()),
        statistic: s(statistic),
    }
}
