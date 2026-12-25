//! Repo context as catalog claims (`WorkspaceService.catalog_context`) and the context a chart
//! draws from the catalog (`catalog_context_specs`).

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use tn_catalog::context::{self, CtxError, MAX_BYTES, MAX_FILES};
use tn_catalog::context_claims::propose_from_extraction;
use tn_catalog::models::resolve;
use tn_catalog::{relation_store, sample_store, store};

use crate::app::App;
use crate::error::{AppError, Result};

/// most unmatched definitions and skipped files an answer lists
pub const CONTEXT_REPORT: usize = 50;
/// most context lines a chart draws
pub const MAX_LINES: usize = 6;
/// most reference series among them
pub const MAX_REFERENCES: usize = 2;

impl From<CtxError> for AppError {
    fn from(e: CtxError) -> Self {
        match e {
            CtxError::NotPorted(m) => AppError::NotPorted(m),
            CtxError::Value(m) => AppError::Invalid(m),
            CtxError::Crash(m) => AppError::Internal(m),
            CtxError::Catalog(e) => e.into(),
        }
    }
}

/// One piece of context resolved from the catalog, before any data is fetched
/// (`charts.context_lines.ContextSpec`).
#[derive(Clone, Debug, PartialEq)]
pub struct ContextSpec {
    /// limit | threshold | reference
    pub kind: &'static str,
    /// metric name (or the constant's label)
    pub target: String,
    pub origin: String,
    pub confidence: f64,
    pub basis: String,
    pub params: Map<String, Value>,
    pub label: Option<Value>,
    /// bad | warn | info, as the claim holds it
    pub tone: Option<Value>,
    /// a constant threshold: nothing to fetch
    pub value: Option<f64>,
}

fn rank(kind: &str) -> u8 {
    match kind {
        "limit" => 0,
        "threshold" => 1,
        _ => 2,
    }
}

impl App {
    /// Learn from text Claude read in the repo: code that registers metrics, Grafana dashboards,
    /// markdown metric tables. Writes `context` claims with file:line citations for metrics
    /// this source has; reports definitions it does not have and names it could not read.
    ///
    /// Where a claim disagrees with what the source declares, a pack or a scan, the Python
    /// daemon files a finding: that is not ported, so such a call (not a dry run) refuses before
    /// writing anything. So does a call with source the Rust extractors do not read as Python
    /// does (see tn_catalog::context).
    pub fn catalog_context(
        &self,
        wid: &str,
        source: &str,
        files: &[Value],
        dry_run: bool,
        actor: &str,
    ) -> Result<Value> {
        if files.is_empty() || files.len() > MAX_FILES {
            return Err(AppError::Invalid(format!(
                "send 1 to {MAX_FILES} files per call as [{{path, text}}]"
            )));
        }
        let mut pairs: Vec<(&str, &str)> = Vec::new();
        for f in files {
            let (Some(path), Some(text)) = (
                f.get("path").and_then(Value::as_str),
                f.get("text").and_then(Value::as_str),
            ) else {
                return Err(AppError::Invalid("each file needs a string `path` and `text`".into()));
            };
            if text.len() > MAX_BYTES {
                return Err(AppError::Invalid(format!(
                    "{path}: larger than {MAX_BYTES} bytes; send the relevant part"
                )));
            }
            pairs.push((path, text));
        }
        let found = context::extract(pairs)?;
        self.tx(|tx| {
            let now = self.now_ms();
            let mut has = |n: &str| -> std::result::Result<bool, CtxError> { Ok(store::has_metric(tx, source, n)?) };
            let got = propose_from_extraction(&found, &mut has, now)?;
            let rows: Vec<(&(String, String), &tn_catalog::Claim)> = got.claims.iter().collect();
            let findings: Vec<String> = Vec::new();
            for ((metric, field), claim) in &rows {
                if field != "type" && field != "unit" {
                    continue;
                }
                let others: Vec<tn_catalog::Claim> = store::claims_for(tx, source, metric)?
                    .into_iter()
                    .filter(|c| c.origin != "context" && c.field == *field)
                    .collect();
                let Some(top) = resolve(&others) else { continue };
                if !matches!(top.origin.as_str(), "metadata" | "pack" | "stats")
                    || tn_catalog::pyx::py_eq(&top.value, &claim.value)
                {
                    continue;
                }
                let kind = format!("context_vs_{}_{field}", top.origin);
                if dry_run || sample_store::finding(tx, source, metric, &kind)?.is_some() {
                    continue;
                }
                return Err(AppError::NotPorted(format!(
                    "catalog_context filing a finding ({metric}: {} says {field} is {}, but {} says {}) is not yet \
                     ported to the Rust daemon (TN_DAEMON=rust): findings are not ported (hint: unset TN_DAEMON to \
                     use the Python daemon for it, or send dry_run=true to preview)",
                    claim.citation.as_deref().unwrap_or(""),
                    tn_catalog::pyx::py_repr(&claim.value),
                    tn_catalog::rules::provenance(&top.origin),
                    tn_catalog::pyx::py_repr(&top.value),
                )));
            }
            let mut changed = 0;
            if !dry_run && !rows.is_empty() {
                changed = store::put_claims_bulk(tx, source, rows.iter().map(|((m, _), c)| (m.as_str(), *c)))?;
                let refresh: BTreeSet<&str> = rows
                    .iter()
                    .filter(|((_, f), _)| f == "unit" || f == "type")
                    .map(|((m, _), _)| m.as_str())
                    .collect();
                for metric in refresh {
                    self.refresh_panel_units(tx, wid, source, metric)?;
                }
            }
            let skipped: Vec<Value> = found
                .skipped
                .iter()
                .take(CONTEXT_REPORT)
                .map(|s| {
                    let at = if s.line != 0 {
                        format!("{}:{}", s.path, s.line)
                    } else {
                        s.path.clone()
                    };
                    json!({"where": at, "reason": s.reason})
                })
                .collect();
            let mut out = Map::new();
            out.insert("dry_run".into(), json!(dry_run));
            out.insert("files".into(), json!(files.len()));
            out.insert("definitions".into(), json!(found.definitions.len()));
            out.insert("pipeline_rules".into(), json!(found.transforms.len()));
            out.insert("matched_through_pipeline".into(), json!(got.via_pipeline));
            out.insert("panels".into(), json!(found.panels.len()));
            out.insert("metrics_matched".into(), json!(got.matched.len()));
            out.insert("claims".into(), json!(rows.len()));
            out.insert("claims_changed".into(), json!(changed));
            out.insert("findings".into(), json!(findings));
            out.insert("context_conflicts".into(), json!(got.notes));
            out.insert(
                "unmatched".into(),
                json!(got.unmatched.iter().take(CONTEXT_REPORT).collect::<Vec<_>>()),
            );
            out.insert("unmatched_total".into(), json!(got.unmatched.len()));
            out.insert("skipped".into(), json!(skipped));
            out.insert("skipped_total".into(), json!(found.skipped.len()));
            if dry_run {
                let preview: Vec<Value> = rows
                    .iter()
                    .take(100)
                    .map(|((m, f), c)| {
                        json!({"metric": m, "field": f, "value": c.value, "confidence": c.confidence,
                               "basis": c.citation})
                    })
                    .collect();
                out.insert("preview".into(), json!(preview));
            } else {
                let mut payload = Map::new();
                for k in ["files", "definitions", "metrics_matched", "claims", "claims_changed"] {
                    payload.insert(k.into(), out[k].clone());
                }
                payload.insert("source".into(), json!(source));
                payload.insert("findings".into(), json!(findings));
                self.log
                    .append(tx, wid, actor, "catalog.context_ingested", None, Value::Object(payload))?;
            }
            Ok(Value::Object(out))
        })
    }

    /// Context the catalog holds for a metric's chart: hard limits, thresholds (metric-valued
    /// relations and constant `thresholds` claims) and reference series, each with who said so.
    /// Limits first, then thresholds, then references; capped so a chart stays legible.
    pub fn catalog_context_specs(&self, source: &str, metric: &str) -> Result<Vec<ContextSpec>> {
        self.with(|con| {
            let mut out: Vec<ContextSpec> = Vec::new();
            for r in relation_store::relations(con, "catalog", source, Some(metric), None, false)? {
                let w = &r.winner;
                let basis = w
                    .basis
                    .clone()
                    .filter(|b| !b.is_empty())
                    .unwrap_or_else(|| r.kind.clone());
                if matches!(r.kind.as_str(), "bounded_by" | "threshold_by") && r.subject == metric {
                    let kind = if r.kind == "bounded_by" { "limit" } else { "threshold" };
                    let tone = (kind == "threshold").then(|| w.params.get("tone").cloned().unwrap_or(json!("warn")));
                    out.push(ContextSpec {
                        kind,
                        target: r.object.clone(),
                        origin: w.origin.clone(),
                        confidence: w.confidence,
                        basis,
                        params: w.params.clone(),
                        label: w.params.get("label").cloned(),
                        tone,
                        value: None,
                    });
                } else if r.kind == "same_quantity" {
                    let other = if r.subject == metric { &r.object } else { &r.subject };
                    out.push(ContextSpec {
                        kind: "reference",
                        target: other.clone(),
                        origin: w.origin.clone(),
                        confidence: w.confidence,
                        basis,
                        params: w.params.clone(),
                        label: None,
                        tone: None,
                        value: None,
                    });
                }
            }
            let claims = store::claims_for(con, source, metric)?;
            if let Some(win) = resolve(claims.iter().filter(|c| c.field == "thresholds")) {
                for t in win.value.as_array().into_iter().flatten() {
                    let label = t.get("label").cloned().unwrap_or(Value::Null);
                    let value = match t.get("value") {
                        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
                        Some(v) => v.as_f64().unwrap_or(f64::NAN),
                        None => f64::NAN,
                    };
                    out.push(ContextSpec {
                        kind: "threshold",
                        target: label.as_str().unwrap_or_default().to_string(),
                        origin: win.origin.clone(),
                        confidence: win.confidence,
                        basis: win
                            .citation
                            .clone()
                            .filter(|c| !c.is_empty())
                            .unwrap_or_else(|| format!("{} claim", win.origin)),
                        params: Map::new(),
                        label: Some(label),
                        tone: Some(t.get("tone").cloned().unwrap_or(json!("info"))),
                        value: Some(value),
                    });
                }
            }
            out.sort_by(|a, b| {
                rank(a.kind)
                    .cmp(&rank(b.kind))
                    .then(
                        b.confidence
                            .partial_cmp(&a.confidence)
                            .unwrap_or(std::cmp::Ordering::Equal),
                    )
                    .then_with(|| a.target.cmp(&b.target))
            });
            let mut refs = 0;
            let mut kept = Vec::new();
            for c in out {
                if c.kind == "reference" {
                    refs += 1;
                    if refs > MAX_REFERENCES {
                        continue;
                    }
                }
                kept.push(c);
            }
            kept.truncate(MAX_LINES);
            Ok(kept)
        })
    }
}
