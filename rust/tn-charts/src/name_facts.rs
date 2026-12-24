//! Unit, type and statistic a chart can state from a metric's name alone (port of
//! `charts/name_facts.py`): the UI layer's floor when the catalog has never learned a metric.

use std::sync::LazyLock;

use regex::Regex;

pub const RULE_PROVENANCE: &str = "inferred from metric name";
/// Tempo/OTel span metrics carry seconds with no unit suffix
pub const SPAN_METRICS_LATENCY: &str = "traces_spanmetrics_latency";
pub const SPAN_METRICS_RULE: &str = "span-metrics convention";

pub const SUFFIX_UNITS: &[(&str, &str)] = &[
    ("_seconds", "s"),
    ("_milliseconds", "ms"),
    ("_microseconds", "us"),
    ("_nanoseconds", "ns"),
    ("_bytes", "B"),
    ("_hertz", "Hz"),
    ("_watts", "W"),
    ("_joules", "J"),
    ("_volts", "V"),
    ("_amperes", "A"),
    ("_celsius", "°C"),
    ("_ratio", "ratio"),
    ("_percent", "%"),
];

/// Prometheus percentile-gauge convention: `..._p99`, `..._p95`, `..._p999`.
pub static PERCENTILE_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|_)p[0-9]{1,3}$").expect("regex"));

/// What a chart needs to know about a metric, and who vouches for it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub unit: Option<String>,
    /// metric type (`counter`, `gauge`, ...); Python's `Facts.type`
    pub kind: Option<String>,
    pub unit_provenance: Option<String>,
    /// mergeability table kind (`mergeability`): drives aggregation guards
    pub statistic: Option<String>,
}

impl Facts {
    pub fn new(
        unit: Option<&str>,
        kind: Option<&str>,
        unit_provenance: Option<&str>,
        statistic: Option<&str>,
    ) -> Facts {
        Facts {
            unit: unit.map(str::to_string),
            kind: kind.map(str::to_string),
            unit_provenance: unit_provenance.map(str::to_string),
            statistic: statistic.map(str::to_string),
        }
    }
}

/// `(unit, rule id)` from the name suffixes; `n` has dots already turned into underscores.
pub fn name_unit(n: &str) -> (Option<&'static str>, Option<String>) {
    let total = n.ends_with("_total");
    let mut base = n.strip_suffix("_total").unwrap_or(n);
    if base.ends_with("_count") {
        return (Some("count"), Some("name:_count".into()));
    }
    for member in ["_sum", "_bucket"] {
        if let Some(b) = base.strip_suffix(member) {
            base = b;
            break;
        }
    }
    for (suffix, unit) in SUFFIX_UNITS {
        if base.ends_with(suffix) {
            return (Some(unit), Some(format!("name:{suffix}")));
        }
    }
    if total {
        (Some("count"), Some("name:_total".into()))
    } else {
        (None, None)
    }
}

/// Rule-only facts: what a chart gets for a metric the catalog has never learned.
pub fn facts_from_name(name: &str) -> Facts {
    let n = name.replace('.', "_");
    let (mut unit, _) = name_unit(&n);
    let mut kind = None;
    if name == SPAN_METRICS_LATENCY {
        unit = Some("s");
        kind = Some("histogram");
    }
    if n.ends_with("_total") {
        kind = Some("counter");
    }
    let statistic = if n.ends_with("_sum") {
        Some("sum")
    } else if n.ends_with("_count") {
        Some("count")
    } else if PERCENTILE_SUFFIX.is_match(&n) {
        Some("percentile")
    } else {
        None
    };
    Facts::new(unit, kind, unit.map(|_| RULE_PROVENANCE), statistic)
}
