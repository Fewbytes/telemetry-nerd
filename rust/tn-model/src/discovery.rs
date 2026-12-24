//! What a source can tell us about its metrics (port of `model/discovery.py`). Everything here
//! is a claim from one origin, the source's own metadata/APIs.

use std::collections::BTreeMap;

pub const ORIGIN: &str = "source-metadata";

#[derive(Clone, Debug, PartialEq, Default)]
pub struct MetricInfo {
    pub name: String,
    /// `None` = the source gave no metadata for this name (not "untyped")
    pub metric_type: Option<String>,
    pub help: Option<String>,
    pub unit: Option<String>,
    /// the source API that supplied type/help/unit
    pub provenance: Option<String>,
    /// the value can drop back to zero (counter reset); `None` = unknown
    pub resets: Option<bool>,
}

impl MetricInfo {
    pub fn named(name: &str) -> MetricInfo {
        MetricInfo {
            name: name.into(),
            ..Default::default()
        }
    }
}

/// Prometheus cumulative types (counter, histogram, summary) reset on restart; None if untyped.
pub fn cumulative_resets(t: Option<&str>) -> Option<bool> {
    t.map(|t| matches!(t, "counter" | "histogram" | "summary"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Discovery {
    pub metrics: Vec<MetricInfo>,
    pub label_names: Vec<String>,
    /// histogram base name -> "classic" | "native"
    pub histograms: BTreeMap<String, String>,
    /// series count per metric for the largest metrics only; `None` = unknown
    pub cardinality: Option<BTreeMap<String, i64>>,
    /// fraction of metric names that have metadata (0..1)
    pub metadata_coverage: f64,
    pub caveats: Vec<String>,
    /// any step was cut short or failed
    pub partial: bool,
    pub origin: String,
    /// "prometheus" (naming conventions apply) or "fields" (Elasticsearch document fields)
    pub naming: String,
    /// a series that stops reporting still evaluates for this long; `None` = cannot say
    pub staleness_lookback_ms: Option<i64>,
}

/// `d` with an entry for every classic histogram base name it lacks.
pub fn with_histogram_bases(mut d: Discovery) -> Discovery {
    let have: std::collections::HashSet<String> = d.metrics.iter().map(|m| m.name.clone()).collect();
    for (b, k) in &d.histograms {
        if k == "classic" && !have.contains(b) {
            d.metrics.push(MetricInfo::named(b));
        }
    }
    d
}
