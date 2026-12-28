//! What `show`, panel data and the metric card read from the metric catalog
//! (`WorkspaceService.catalog_facts`, `catalog_bounds`, `catalog.has_metric`, ...), as a narrow
//! hook: until the catalog is ported the Rust daemon reads an EMPTY catalog (no metric known, no
//! claims, relations or packs), so every answer falls back to the name rules, as the Python
//! daemon's does for a metric nobody has learned. The catalog port installs its reader with
//! [`install`].

use std::sync::OnceLock;

use serde_json::Value;
use tn_charts::name_facts::{Facts, SPAN_METRICS_LATENCY, name_unit};

use crate::app::App;
use crate::error::Result;

pub trait CatalogRead: Send + Sync {
    /// `catalog_facts`: the catalog's winners, else the name rules alone (`catalog_hooks`).
    fn facts(&self, app: &App, source: &str, metric: &str) -> Facts {
        crate::catalog_hooks::catalog_facts(app, source, metric)
    }

    /// `catalog_facts_claims_only` (`facts_from_claims(claims_for(...))`): no name rules.
    fn facts_claims_only(&self, _app: &App, _source: &str, _metric: &str) -> Option<Facts> {
        None
    }

    /// `catalog_bounds`: (bounds claim, origin), the catalog winner else the name rules.
    fn bounds(&self, _app: &App, _source: &str, metric: &str) -> Option<(String, String)> {
        name_bounds(metric).map(|b| (b.to_string(), "rule".to_string()))
    }

    /// `catalog_bounded_by`: metrics the catalog says bound `metric`.
    fn bounded_by(&self, _app: &App, _source: &str, _metric: &str) -> Vec<String> {
        vec![]
    }

    /// `catalog.has_metric`.
    fn has_metric(&self, _app: &App, _source: &str, _metric: &str) -> bool {
        false
    }

    /// `metric_section`: the card's section of a known metric (only asked for known ones).
    fn metric_section(&self, _app: &App, _source: &str, _metric: &str) -> Result<Value> {
        Ok(Value::Null)
    }

    /// `catalog_context_specs` is empty: the y context has no lines and no reframes.
    /// `raise_context_gaps`: a gap per pack context target the source lacks (no packs: none).
    fn raise_context_gaps(&self, _app: &App, _wid: &str, _source: &str, _metric: &str) -> Result<()> {
        Ok(())
    }

    /// `ws.samples.get(source, metric)`: the catalog scan's sample observation of a metric.
    fn sample_observation(&self, _app: &App, _source: &str, _metric: &str) -> Option<Value> {
        None
    }
}

struct Empty;
impl CatalogRead for Empty {}

static READER: OnceLock<Box<dyn CatalogRead>> = OnceLock::new();

/// Install the catalog's reader (once; the catalog port calls it at daemon start).
pub fn install(reader: Box<dyn CatalogRead>) {
    let _ = READER.set(reader);
}

pub fn catalog() -> &'static dyn CatalogRead {
    match READER.get() {
        Some(r) => r.as_ref(),
        None => &Empty,
    }
}

/// `derive_claims(metric)`'s bounds claim (the name rules alone).
pub fn name_bounds(metric: &str) -> Option<&'static str> {
    let n = metric.replace('.', "_");
    let (mut unit, _) = name_unit(&n);
    if metric == SPAN_METRICS_LATENCY {
        unit = Some("s");
    }
    match unit? {
        "s" | "ms" | "us" | "ns" | "B" | "Hz" | "W" | "J" | "count" => Some("≥0"),
        "ratio" => Some("[0,1]"),
        "%" => Some("≥0"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_rules_bound_units() {
        assert_eq!(name_bounds("tn_demo_latency_seconds"), Some("≥0"));
        assert_eq!(name_bounds("x_ratio"), Some("[0,1]"));
        assert_eq!(name_bounds("cpu_percent"), Some("≥0"));
        assert_eq!(name_bounds("reqs_total"), Some("≥0"));
        assert_eq!(name_bounds("up"), None);
        assert_eq!(name_bounds("x_celsius"), None);
    }
}
