//! From extracted definitions and dashboard panels to proposed `context` claims (port of
//! `catalog/context_claims.py`). Pure but for `has_metric`, which the caller answers from the
//! catalog inside its transaction.

use std::collections::HashSet;

use indexmap::IndexMap;
use serde_json::{Value, json};

use crate::context::{CtxError, Extraction, Loose, PanelInfo, grafana_unit, not_ported, py_strip, source_confidence};
use crate::context_yaml::confidence_of;
use crate::models::{Claim, validate_value};
use crate::pyx::{py_eq, py_repr, repr_str};
use crate::ycontext::{counter_rate_metric, selector_parts};

/// Claims proposed per (metric, field); the more confident one wins, and a disagreement between
/// two sources inside one call is reported, not hidden.
#[derive(Debug)]
pub struct Proposals {
    pub now_ms: i64,
    /// in the order first proposed (a dict's)
    pub claims: IndexMap<(String, String), Claim>,
    pub notes: Vec<String>,
    pub unmatched: Vec<Value>,
    pub matched: HashSet<String>,
    pub via_pipeline: usize,
}

impl Proposals {
    pub fn new(now_ms: i64) -> Proposals {
        Proposals {
            now_ms,
            claims: IndexMap::new(),
            notes: vec![],
            unmatched: vec![],
            matched: HashSet::new(),
            via_pipeline: 0,
        }
    }

    pub fn propose(&mut self, metric: &str, field: &str, value: Value, confidence: f64, cite: &str) {
        let Ok(value) = validate_value(field, &value) else {
            return;
        };
        let key = (metric.to_string(), field.to_string());
        if let Some(old) = self.claims.get(&key) {
            if !py_eq(&old.value, &value) {
                let kept = old.confidence >= confidence;
                self.notes.push(format!(
                    "{metric} {field}: {} says {}, {cite} says {}; kept {}",
                    old.citation.as_deref().unwrap_or("None"),
                    py_repr(&old.value),
                    py_repr(&value),
                    if kept { "the first" } else { "the second" }
                ));
                if kept {
                    return;
                }
            } else if old.confidence >= confidence {
                return;
            }
        }
        let claim = Claim::new(field, value, "context", confidence, Some(cite), self.now_ms);
        self.claims.insert(key, claim);
    }
}

/// Match every definition (as registered; pipeline variants need YAML rules, never present
/// here) and every single-metric dashboard panel against the metrics the source has.
pub fn propose_from_extraction(
    found: &Extraction,
    has_metric: &mut dyn FnMut(&str) -> Result<bool, CtxError>,
    now_ms: i64,
) -> Result<Proposals, CtxError> {
    let mut out = Proposals::new(now_ms);
    for d in &found.definitions {
        let confidence = confidence_of(d, false);
        let mut hits = Vec::new();
        for n in &d.names {
            if has_metric(n)? {
                hits.push(n.clone());
            }
        }
        if matches!(d.kind, "histogram" | "summary") && has_metric(&d.base)? {
            hits.push(d.base.clone()); // a native histogram is exposed under its base name
        }
        let cite = d.citation();
        for n in &hits {
            out.matched.insert(n.clone());
            if let Some(h) = d.help.as_deref().map(py_strip).filter(|h| !h.is_empty()) {
                out.propose(n, "description", json!(h), confidence, &cite);
            }
            if let Some(u) = &d.unit {
                out.propose(n, "unit", json!(u), confidence, &cite);
            }
            let counter_gauge = matches!(d.kind, "counter" | "gauge");
            let exact = *n == d.base || (d.names.contains(n) && counter_gauge);
            if (counter_gauge && exact) || (matches!(d.kind, "histogram" | "summary") && *n == d.base) {
                out.propose(n, "type", json!(d.kind), confidence, &cite);
            }
        }
        if hits.is_empty() {
            out.unmatched
                .push(json!({"name": d.base, "where": format!("{}:{}", d.path, d.line)}));
        }
    }
    for p in &found.panels {
        panel_claims(p, has_metric, &mut out)?;
    }
    Ok(out)
}

/// A dashboard panel speaks for a metric only when every expression is about that one metric:
/// a plain selector or a rate of a counter. Its unit becomes that metric's unit.
fn panel_claims(
    p: &PanelInfo,
    has_metric: &mut dyn FnMut(&str) -> Result<bool, CtxError>,
    out: &mut Proposals,
) -> Result<(), CtxError> {
    let mut metrics: HashSet<String> = HashSet::new();
    let mut rate_forms: HashSet<bool> = HashSet::new();
    for expr in &p.exprs {
        let sel = selector_parts(expr);
        let rate = counter_rate_metric(expr);
        let Some(m) = sel.as_ref().map(|s| s.0.clone()).or_else(|| rate.clone()) else {
            return Ok(());
        };
        metrics.insert(m);
        rate_forms.insert(rate.is_some() && sel.is_none());
    }
    if metrics.len() != 1 || rate_forms.len() != 1 {
        return Ok(());
    }
    let metric = metrics.into_iter().next().unwrap();
    let is_rate = rate_forms.into_iter().next().unwrap();
    if !has_metric(&metric)? {
        return Ok(());
    }
    let crash = |what: &str| {
        not_ported(
            &format!("catalog_context of {}", p.path),
            &format!("a dashboard panel whose {what} the Python daemon fails on"),
        )
    };
    let cite = format!("dashboard: {} panel \"{}\"", p.path, p.title);
    let unit_id = match &p.unit_id {
        Loose::Str(s) => Some(s.as_str()),
        Loose::Other { unhashable: true } => return Err(crash("unit (a list or object)")),
        _ => None,
    };
    if let Some(id) = unit_id
        && let Some((unit, per_second)) = grafana_unit(id)
        && per_second == is_rate
    {
        out.matched.insert(metric.clone());
        out.propose(
            &metric,
            "unit",
            json!(unit),
            source_confidence("dashboard"),
            &format!("{cite} (grafana unit {})", repr_str(id)),
        );
    }
    let description = match &p.description {
        Loose::None => None,
        Loose::Str(s) => Some(py_strip(s)).filter(|s| !s.is_empty()),
        Loose::Other { .. } => return Err(crash("description (not a string)")),
    };
    if let Some(d) = description
        && !is_rate
    {
        out.matched.insert(metric.clone());
        out.propose(&metric, "description", json!(d), source_confidence("dashboard"), &cite);
    }
    Ok(())
}
