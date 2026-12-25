//! Plugs the ported catalog (tn-catalog, `catalog.rs`) into the hooks the query pipeline
//! (`catalog_hooks`) and show/card (`catalog_read`) read, in place of their empty-catalog
//! defaults. Installed once by `App::open`.

use serde_json::{Value, json};
use tn_charts::name_facts::Facts;

use crate::app::App;
use crate::catalog_read::{CatalogRead, install};
use crate::error::Result;

fn charts_facts(f: tn_catalog::name_facts::Facts) -> Facts {
    Facts {
        unit: f.unit,
        kind: f.r#type,
        unit_provenance: f.unit_provenance,
        statistic: f.statistic,
    }
}

fn facts(app: &App, source: &str, metric: &str) -> Facts {
    match app.catalog_facts(source, metric) {
        Ok(f) => charts_facts(f),
        // an unreadable catalog reads as an empty one (the name rules)
        Err(_) => tn_charts::name_facts::facts_from_name(metric),
    }
}

fn family_known(app: &App, source: &str, template: &str) -> bool {
    app.with(|con| Ok(tn_catalog::store::family_info(con, source, template)?.is_some()))
        .unwrap_or(false)
}

struct Ported;

impl CatalogRead for Ported {
    fn facts(&self, app: &App, source: &str, metric: &str) -> Facts {
        facts(app, source, metric)
    }

    fn facts_claims_only(&self, app: &App, source: &str, metric: &str) -> Option<Facts> {
        app.catalog_facts_claims_only(source, metric).ok().map(charts_facts)
    }

    fn bounds(&self, app: &App, source: &str, metric: &str) -> Option<(String, String)> {
        app.catalog_bounds(source, metric).ok().flatten()
    }

    fn bounded_by(&self, app: &App, source: &str, metric: &str) -> Vec<String> {
        app.catalog_bounded_by(source, metric).unwrap_or_default()
    }

    fn has_metric(&self, app: &App, source: &str, metric: &str) -> bool {
        app.catalog_has_metric(source, metric).unwrap_or(false)
    }

    fn metric_section(&self, app: &App, source: &str, metric: &str) -> Result<Value> {
        app.metric_section(source, metric)
    }

    /// `raise_context_gaps`: a gap for each context target a pack expects but the source does not
    /// export (once per metric and target): charting the metric without it would hide a limit.
    fn raise_context_gaps(&self, app: &App, source: &str, metric: &str) -> Result<()> {
        let specs = tn_catalog::packs::builtin_packs().relations_for(metric);
        for spec in specs {
            let mut missing: Vec<&String> = spec.needs.iter().filter(|n| !self.has_metric(app, source, n)).collect();
            missing.sort();
            let Some(target) = missing.first().map(|t| t.to_string()) else {
                continue;
            };
            let wid = app.active();
            app.tx(|tx| {
                if tn_catalog::relation_store::binding_gap(tx, "catalog", source, "context", metric, &target)?.is_some()
                {
                    return Ok(());
                }
                let line = match spec
                    .params
                    .get("label")
                    .and_then(Value::as_str)
                    .filter(|l| !l.is_empty())
                {
                    Some(l) => l.to_string(),
                    None if spec.kind == "bounded_by" => "limit".into(),
                    None => "threshold".into(),
                };
                let labels = match spec.params.get("join_on") {
                    Some(Value::Array(a)) => Value::Array(a.clone()),
                    _ => json!([]),
                };
                let gap = app.gap_in(
                    tx,
                    &wid,
                    &format!("{target} (the {line} for {metric})"),
                    &format!("{line} line on charts of {metric}: {}", spec.basis),
                    json!({"name": target, "type": "gauge", "labels": labels}),
                    "system",
                )?;
                tn_catalog::relation_store::set_binding_gap(tx, "catalog", source, "context", metric, &target, &gap)?;
                Ok(())
            })?;
        }
        Ok(())
    }

    fn sample_observation(&self, app: &App, source: &str, metric: &str) -> Option<Value> {
        let obs = app
            .with(|con| Ok(tn_catalog::sample_store::get(con, source, metric)?))
            .ok()
            .flatten()?;
        Some(json!({
            "measured": true, "window_ms": obs.window_ms, "series": obs.series, "samples": obs.n,
            "resets": obs.resets, "small_decreases": obs.small_decreases, "negatives": obs.negatives,
            "verdict": obs.verdict, "scanned_ms": obs.scanned_ms,
        }))
    }
}

fn names(app: &App, source: &str, limit: usize) -> Vec<String> {
    app.catalog_names(source, None, limit as i64).unwrap_or_default()
}

pub fn install_all() {
    let _ = crate::sources::CATALOG_NAMES.set(names);
    let _ = crate::catalog_hooks::CATALOG_FACTS.set(facts);
    let _ = crate::catalog_hooks::FAMILY_KNOWN.set(family_known);
    install(Box::new(Ported));
}
