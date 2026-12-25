//! The catalog methods of the Python `WorkspaceService` (and the catalog part of
//! `TelemetryService.learn`): claims, learning from a discovery, search, browse, families,
//! relations and bindings, proposals, and the facts charts read (`catalog_facts`).
//!
//! The catalog lives in `catalog.db`, ATTACHed to every workspace.db connection as schema
//! `catalog` (App::open), so a store write and its event commit in one transaction, as in
//! Python. Every method here is synchronous: call it on a blocking thread.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use serde_json::{Map, Value, json};
use tn_catalog::browse::Browse;
use tn_catalog::models::{Claim, origin_rank, resolve, validate_value};
use tn_catalog::name_facts::{Facts, facts_from_name};
use tn_catalog::packs::builtin_packs;
use tn_catalog::pyx::{py_eq, py_repr, repr_sorted, repr_str};
use tn_catalog::relations::{
    BindingClaim, CORRELATED_MAX_CONFIDENCE, RelationClaim, ResolvedBinding, ResolvedRelation, canonical_ends,
    suggestion, validate_binding, validate_relation,
};
use tn_catalog::rules::{derive_claims, facts_from_claims, normalize_unit};
use tn_catalog::units::metric_names;
use tn_catalog::{CatalogEntry, CatalogError, families, relation_store as rs, sample_store, search, store};
use tn_model::discovery::{Discovery, MetricInfo, with_histogram_bases};
use tn_sources::SourceRef;

use crate::app::App;
use crate::error::{AppError, Result};
use crate::events::Tx;
use crate::{objects, panels, workspaces};

pub const MAX_CLAUDE_BATCH: usize = 200;
pub const MAX_SEARCH: usize = 200;
pub const CLAUDE_MAX_CONFIDENCE: f64 = 0.9;
/// a scan never overrules these
pub const CURATED_ORIGINS: [&str; 4] = ["context", "pack", "claude", "user"];
pub const MAX_PROPOSALS: usize = 50;

impl From<CatalogError> for AppError {
    fn from(e: CatalogError) -> Self {
        match e {
            CatalogError::NotFound(m) => AppError::NotFound(m),
            CatalogError::Invalid(m) => AppError::Invalid(m),
            CatalogError::Store(e) => AppError::Internal(format!("{e:#}")),
        }
    }
}

/// The catalog.db the workspace connection ATTACHes: `<data_dir>/catalog.db`, or with the
/// catalog off (`TN_CATALOG=off`) an empty throwaway file (Python: an in-memory database), so
/// every catalog read answers "nothing learned" and nothing is kept.
pub fn catalog_path(settings: &crate::app::Settings) -> std::path::PathBuf {
    if settings.catalog {
        return settings.data_dir.join("catalog.db");
    }
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("telemetry-nerd-catalog-off-{}-{n}.db", std::process::id()));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", p.display()));
    }
    p
}

/// How the catalog reaches a source by name (`catalog_scan`, `source_learn`, `entities`).
/// The source registry implements it; until then every lookup answers "not yet ported".
pub trait SourceLookup {
    fn source(&self, name: &str) -> Result<SourceRef>;
}

impl SourceLookup for App {
    fn source(&self, name: &str) -> Result<SourceRef> {
        Err(AppError::NotPorted(format!(
            "source {} is not reachable: the source registry is not yet ported to the Rust daemon \
             (TN_DAEMON=rust) (hint: unset TN_DAEMON to use the Python daemon)",
            repr_str(name)
        )))
    }
}

/// `_claude_gate`: confidence and basis rules for anything Claude writes into the catalog.
pub fn claude_gate(item: &Map<String, Value>, cap: f64) -> Result<(f64, String)> {
    let conf = match item.get("confidence") {
        Some(Value::Number(n)) => n.as_f64().filter(|c| *c > 0.0 && *c <= cap),
        _ => None,
    };
    let Some(conf) = conf else {
        return Err(AppError::invalid(format!(
            "confidence must be in (0, {}]: 1.0 is reserved for what the user verified",
            tn_model::pyjson::float_repr(cap)
        )));
    };
    match item.get("basis").and_then(Value::as_str).map(str::trim) {
        Some(b) if !b.is_empty() => Ok((conf, b.to_string())),
        _ => Err(AppError::invalid("basis is required: one line saying what you checked")),
    }
}

fn claim_confidence(origin: &str, actor: &str, confidence: Option<f64>) -> Result<f64> {
    if origin_rank(origin).is_none() {
        return Err(AppError::invalid(format!(
            "unknown origin {}; expected one of {}",
            repr_str(origin),
            repr_sorted(tn_catalog::models::origin_names())
        )));
    }
    if (origin == "user") != (actor == "user") {
        return Err(AppError::invalid(
            "origin 'user' is reserved for the user's own edits (and vice versa)",
        ));
    }
    match confidence {
        None if origin != "user" => Err(AppError::invalid("confidence is required for non-user claims")),
        None => Ok(1.0),
        Some(c) if !(0.0..=1.0).contains(&c) => Err(AppError::tool(format!(
            "invalid arguments: confidence: Input should be {} (hint: fix the listed fields)",
            if c < 0.0 {
                "greater than or equal to 0"
            } else {
                "less than or equal to 1"
            }
        ))),
        Some(c) => Ok(c),
    }
}

/// `_nonneg`: the bounds claim rules out negative values.
pub fn nonneg(bounds: &Value) -> bool {
    let lo = tn_catalog::ycontext::natural_range(bounds.as_str()).0;
    lo.is_some_and(|l| l >= 0.0)
}

/// `relation_row` and `_rel_dict` share these.
pub fn rel_dict(r: &ResolvedRelation) -> Value {
    let w = &r.winner;
    let mut out = json!({
        "subject": r.subject, "kind": r.kind, "object": r.object, "origin": w.origin,
        "confidence": w.confidence, "contested": r.contested,
    });
    if !w.params.is_empty() {
        out["params"] = Value::Object(w.params.clone());
    }
    if let Some(b) = w.basis.as_deref().filter(|b| !b.is_empty()) {
        out["basis"] = json!(b);
    }
    if w.retracted {
        out["retracted"] = json!(true);
    }
    out
}

pub fn bind_dict(b: &ResolvedBinding) -> Value {
    let w = &b.winner;
    let mut out = json!({
        "kind": b.kind, "key": b.key, "roles": w.roles_json(), "join_on": w.join_on,
        "origin": w.origin, "confidence": w.confidence, "contested": b.contested,
    });
    if let Some(basis) = w.basis.as_deref().filter(|b| !b.is_empty()) {
        out["basis"] = json!(basis);
    }
    if w.retracted {
        out["retracted"] = json!(true);
    }
    out
}

/// card_payload.relation_row
fn relation_row(r: &ResolvedRelation) -> Value {
    let w = &r.winner;
    json!({
        "subject": r.subject, "kind": r.kind, "object": r.object, "origin": w.origin,
        "confidence": w.confidence, "contested": r.contested, "basis": w.basis,
    })
}

/// card_payload.binding_row
fn binding_row(b: &ResolvedBinding) -> Value {
    let w = &b.winner;
    json!({
        "kind": b.kind, "key": b.key, "roles": w.roles_json(), "join_on": w.join_on, "origin": w.origin,
        "confidence": w.confidence, "contested": b.contested,
    })
}

/// rows shown for every metric, claimed or not, so the user can fill a gap in place
pub const EDITABLE: [&str; 7] = [
    "type",
    "unit",
    "bounds",
    "additivity_series",
    "additivity_time",
    "role",
    "description",
];
pub const SHOWN: [&str; 11] = [
    "type",
    "unit",
    "bounds",
    "additivity_series",
    "additivity_time",
    "role",
    "description",
    "histogram_family",
    "thresholds",
    "statistic",
    "typical_range",
];

/// card_payload.field_rows
pub fn field_rows(entry: &CatalogEntry) -> Vec<Value> {
    let conflicts = entry.conflicts();
    let mut rows = Vec::new();
    for f in SHOWN {
        let claims = entry.claims.get(f).cloned().unwrap_or_default();
        if claims.is_empty() && !EDITABLE.contains(&f) {
            continue;
        }
        let win = entry.fields.get(f);
        rows.push(json!({
            "field": f,
            "editable": EDITABLE.contains(&f),
            "value": win.map(|w| w.value.clone()),
            "origin": win.map(|w| w.origin.clone()),
            "confidence": win.map(|w| w.confidence),
            "basis": win.and_then(|w| w.citation.clone()),
            "conflict": conflicts.contains_key(f),
            "claims": claims.iter().map(|c| json!({
                "value": c.value, "origin": c.origin, "confidence": c.confidence, "basis": c.citation,
            })).collect::<Vec<_>>(),
        }));
    }
    rows
}

/// card_payload.browse_row
pub fn browse_row(entry: &CatalogEntry, findings: Vec<Value>, verdict: Option<String>) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("metric".into(), json!(entry.metric));
    out.insert("present".into(), json!(entry.present));
    out.insert("is_family".into(), json!(entry.is_family));
    out.insert("family".into(), json!(entry.family));
    out.insert("dimension".into(), json!(entry.dimension));
    out.insert("family_members".into(), json!(entry.family_members));
    for f in search::KEY_FIELDS {
        out.insert(f.into(), entry.fields.get(f).map_or(Value::Null, |w| w.value.clone()));
    }
    let keyed = |g: &dyn Fn(&Claim) -> Value| -> Value {
        Value::Object(
            search::KEY_FIELDS
                .iter()
                .filter_map(|f| entry.fields.get(*f).map(|c| (f.to_string(), g(c))))
                .collect(),
        )
    };
    out.insert("origins".into(), keyed(&|c| json!(c.origin)));
    out.insert("confidences".into(), keyed(&|c| json!(c.confidence)));
    let mut conflicts: Vec<String> = entry.conflicts().keys().cloned().collect();
    conflicts.sort();
    out.insert("conflicts".into(), json!(conflicts));
    out.insert("findings".into(), json!(findings));
    out.insert("verdict".into(), json!(verdict));
    out.insert("reviewed".into(), json!(search::reviewed(entry)));
    out
}

/// A proposal that passed its checks: (confidence, basis, value, evidence, open-proposal key).
type Checked = (f64, String, Value, Vec<String>, (String, String, String, String));

/// What the learn step answers (`catalog_learn`'s summary).
pub type Summary = Map<String, Value>;

impl App {
    // reads -----------------------------------------------------------------------------

    /// Unit/type for charts: the catalog's winners, else the name rules alone.
    pub fn catalog_facts(&self, source: &str, metric: &str) -> Result<Facts> {
        self.with(|con| catalog_facts(con, source, metric))
    }

    /// Like catalog_facts, but never falls back to name rules (Elasticsearch field paths).
    pub fn catalog_facts_claims_only(&self, source: &str, metric: &str) -> Result<Facts> {
        self.with(|con| {
            let claims = store::claims_for(con, source, metric)?;
            Ok(if claims.is_empty() {
                Facts::default()
            } else {
                facts_from_claims(&claims)
            })
        })
    }

    /// The metric's claims (a family member inherits its family's).
    pub fn catalog_claims(&self, source: &str, metric: &str) -> Result<Vec<Claim>> {
        self.with(|con| Ok(store::claims_for(con, source, metric)?))
    }

    pub fn catalog_has_metric(&self, source: &str, metric: &str) -> Result<bool> {
        self.with(|con| Ok(store::has_metric(con, source, metric)?))
    }

    pub fn catalog_entry(&self, source: &str, metric: &str) -> Result<CatalogEntry> {
        self.with(|con| Ok(store::entry(con, source, metric)?))
    }

    pub fn catalog_list(&self, source: &str, present_only: bool) -> Result<Vec<CatalogEntry>> {
        self.with(|con| Ok(store::list_entries(con, source, present_only, false)?))
    }

    pub fn catalog_names(&self, source: &str, prefix: Option<&str>, limit: i64) -> Result<Vec<String>> {
        self.with(|con| Ok(store::names(con, source, prefix, limit)?))
    }

    /// (bounds claim, origin) for a metric: the catalog winner, else the name rules alone.
    pub fn catalog_bounds(&self, source: &str, metric: &str) -> Result<Option<(String, String)>> {
        self.with(|con| {
            let mut claims = store::claims_for(con, source, metric)?;
            if claims.is_empty() {
                claims = derive_claims(metric, None, &BTreeMap::new())
                    .iter()
                    .map(|c| c.to_claim(0))
                    .collect();
            }
            Ok(resolve(claims.iter().filter(|c| c.field == "bounds"))
                .map(|w| (w.value.as_str().unwrap_or_default().to_string(), w.origin.clone())))
        })
    }

    /// Metrics the catalog says bound `metric` (winning, unretracted `bounded_by` edges).
    pub fn catalog_bounded_by(&self, source: &str, metric: &str) -> Result<Vec<String>> {
        self.with(|con| {
            Ok(
                rs::relations(con, "catalog", source, Some(metric), Some("bounded_by"), false)?
                    .into_iter()
                    .filter(|r| r.subject == metric)
                    .map(|r| r.object)
                    .collect(),
            )
        })
    }

    /// Catalogued metrics this workspace has queried (any dataset expression).
    pub fn catalog_hot(&self, source: &str) -> Result<BTreeSet<String>> {
        let known: BTreeSet<String> = self.catalog_list(source, true)?.into_iter().map(|e| e.metric).collect();
        let metas: Vec<String> = self.duck.with(|con| {
            let mut st = con.prepare("SELECT meta FROM datasets")?;
            let rows = st
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<duckdb::Result<Vec<_>>>()?;
            Ok::<_, AppError>(rows)
        })?;
        let mut used = BTreeSet::new();
        for m in metas {
            let Ok(meta) = serde_json::from_str::<Value>(&m) else {
                continue;
            };
            if meta.get("source").and_then(Value::as_str) == Some(source)
                && meta.get("code_node").is_none_or(Value::is_null)
            {
                used.extend(metric_names(meta.get("expr").and_then(Value::as_str).unwrap_or("")));
            }
        }
        Ok(used.intersection(&known).cloned().collect())
    }

    pub fn catalog_search(
        &self,
        source: &str,
        query: Option<&str>,
        prefix: Option<&str>,
        needs_review: bool,
        limit: i64,
    ) -> Result<Value> {
        let entries = self.catalog_list(source, true)?;
        let hot = self.catalog_hot(source)?;
        let limit = limit.clamp(1, MAX_SEARCH as i64) as usize;
        Ok(Value::Object(search::search(
            &entries,
            &hot,
            query,
            prefix,
            needs_review,
            limit,
            Some(source),
        )))
    }

    /// One page of the catalog with provenance per row, plus counts for the whole source.
    pub fn catalog_browse(&self, source: &str, b: &Browse) -> Result<Value> {
        self.with(|con| {
            let (total, names, summary) = tn_catalog::browse::browse(con, source, b)?;
            let mut findings = sample_store::findings_for(con, source, &names)?;
            let verdicts = sample_store::verdicts_for(con, source, &names)?;
            let mut rows = Vec::new();
            for n in &names {
                let e = store::entry(con, source, n)?;
                let mut row = browse_row(
                    &e,
                    findings.shift_remove(n).unwrap_or_default(),
                    verdicts.get(n).cloned(),
                );
                if e.is_family {
                    row.insert(
                        "family_info".into(),
                        store::family_info(con, source, n)?.map_or(Value::Null, Value::Object),
                    );
                }
                rows.push(Value::Object(row));
            }
            let summary: Map<String, Value> = summary.into_iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
            Ok(json!({"source": source, "total": total, "offset": b.offset, "rows": rows, "summary": summary}))
        })
    }

    pub fn families_list(&self, source: &str) -> Result<Vec<Value>> {
        self.with(|con| Ok(store::families_list(con, source)?))
    }

    pub fn catalog_overview(&self, source: &str, top: usize) -> Result<Vec<Value>> {
        Ok(search::overview(&self.catalog_list(source, true)?, top))
    }

    /// The metrics of one name group (shared prefix, as `catalog_overview` lists them).
    pub fn catalog_name_group(&self, source: &str, group: &str, limit: usize) -> Result<Value> {
        let g = group.trim().trim_end_matches(['_', '*']).to_string();
        let hot = self.catalog_hot(source)?;
        let entries = self.catalog_list(source, true)?;
        let mut members: Vec<&CatalogEntry> = entries
            .iter()
            .filter(|e| search::family_prefix(&e.metric) == g)
            .collect();
        if members.is_empty() {
            members = entries
                .iter()
                .filter(|e| !g.is_empty() && (e.metric == g || e.metric.starts_with(&format!("{g}_"))))
                .collect();
        }
        members.sort_by(|a, b| a.metric.cmp(&b.metric));
        Ok(json!({
            "family": g,
            "kind": "name_group",
            "total": members.len(),
            "metrics": members.iter().take(limit).map(|e| Value::Object(search::row(e, hot.contains(&e.metric)))).collect::<Vec<_>>(),
        }))
    }

    pub fn family_members(&self, source: &str, template: &str, offset: i64, limit: i64) -> Result<Value> {
        self.with(|con| {
            let Some(mut info) = store::family_info(con, source, template)? else {
                return Err(AppError::not_found(format!(
                    "no family {} on {}",
                    repr_str(template),
                    repr_str(source)
                )));
            };
            let rows = store::family_members(con, source, template, offset, limit.min(200))?;
            info.insert("offset".into(), json!(offset));
            info.insert(
                "members_page".into(),
                json!(
                    rows.iter()
                        .map(|(m, d)| json!({"metric": m, "dimension": d}))
                        .collect::<Vec<_>>()
                ),
            );
            Ok(Value::Object(info))
        })
    }

    /// `catalog_relations`: resolved relations and bindings, optionally only those touching
    /// `metric` or of one `kind`.
    pub fn catalog_relations(
        &self,
        source: &str,
        metric: Option<&str>,
        kind: Option<&str>,
        level: &str,
        include_retracted: bool,
    ) -> Result<(Vec<ResolvedRelation>, Vec<ResolvedBinding>)> {
        if !matches!(level, "catalog" | "workspace") {
            return Err(AppError::invalid(format!(
                "unknown level {}; expected 'catalog' or 'workspace'",
                repr_str(level)
            )));
        }
        let scope = if level == "catalog" { source } else { "" };
        self.with(|con| {
            let rels = rs::relations(con, level, scope, metric, kind, include_retracted)?;
            let binds = rs::bindings(con, level, scope, None, None, include_retracted)?
                .into_iter()
                .filter(|b| metric.is_none_or(|m| b.winner.roles.iter().any(|(_, v)| v.as_deref() == Some(m))))
                .collect();
            Ok((rels, binds))
        })
    }

    /// What the card and the catalog view show for one metric.
    pub fn metric_section(&self, source: &str, metric: &str) -> Result<Value> {
        let entry = self.catalog_entry(source, metric)?;
        let (rels, binds) = self.catalog_relations(source, Some(metric), None, "catalog", false)?;
        self.with(|con| {
            let mut gaps = Vec::new();
            for b in &binds {
                for (role, gid) in rs::binding_gaps(con, "catalog", source, &b.kind, &b.key)? {
                    gaps.push(json!({"id": gid, "binding": format!("{}/{}", b.kind, b.key), "role": role}));
                }
            }
            let family = if entry.is_family {
                let mut f = Map::new();
                f.insert("role".into(), json!("family"));
                if let Some(info) = store::family_info(con, source, metric)? {
                    f.extend(info);
                }
                Value::Object(f)
            } else if entry.family.as_deref().is_some_and(|f| !f.is_empty()) {
                json!({"role": "member", "template": entry.family, "dimension": entry.dimension,
                       "inherited": entry.inherited_from.is_some()})
            } else {
                Value::Null
            };
            Ok(json!({
                "metric": metric,
                "present": entry.present,
                "family": family,
                "fields": field_rows(&entry),
                "relations": rels.iter().map(relation_row).collect::<Vec<_>>(),
                "bindings": binds.iter().map(binding_row).collect::<Vec<_>>(),
                "gaps": gaps,
            }))
        })
    }

    /// `catalog_get`: one metric's full entry, with relations, bindings and conflicts.
    pub fn catalog_get(&self, source: &str, metric: &str) -> Result<Value> {
        let e = self.catalog_entry(source, metric)?;
        let (rels, binds) = self.catalog_relations(source, Some(metric), None, "catalog", false)?;
        let mut out = Map::new();
        out.insert("relations".into(), json!(rels.iter().map(rel_dict).collect::<Vec<_>>()));
        out.insert(
            "bindings".into(),
            json!(binds.iter().map(bind_dict).collect::<Vec<_>>()),
        );
        out.extend(e.to_json(true));
        out.insert(
            "resolved".into(),
            Value::Object(e.fields.iter().map(|(f, c)| (f.clone(), c.value.clone())).collect()),
        );
        out.insert(
            "conflicts".into(),
            Value::Object(
                e.conflicts()
                    .into_iter()
                    .map(|(f, cs)| (f, Value::Array(cs.iter().map(Claim::to_json).collect())))
                    .collect(),
            ),
        );
        Ok(Value::Object(out))
    }

    // writes ----------------------------------------------------------------------------

    /// Record `origin`'s claim on a metric field; the resolved value is computed on read.
    #[allow(clippy::too_many_arguments)]
    pub fn catalog_claim(
        &self,
        wid: &str,
        source: &str,
        metric: &str,
        field: &str,
        value: &Value,
        origin: &str,
        actor: &str,
        confidence: Option<f64>,
        verified_by: Option<&str>,
        citation: Option<&str>,
    ) -> Result<Claim> {
        self.tx(|tx| {
            self.catalog_claim_in(
                tx,
                wid,
                source,
                metric,
                field,
                value,
                origin,
                actor,
                confidence,
                verified_by,
                citation,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn catalog_claim_in(
        &self,
        tx: &Tx<'_>,
        wid: &str,
        source: &str,
        metric: &str,
        field: &str,
        value: &Value,
        origin: &str,
        actor: &str,
        confidence: Option<f64>,
        verified_by: Option<&str>,
        citation: Option<&str>,
    ) -> Result<Claim> {
        let confidence = claim_confidence(origin, actor, confidence)?;
        let value = validate_value(field, value)?;
        let claim = Claim {
            field: field.into(),
            value: value.clone(),
            origin: origin.into(),
            confidence,
            verified_by: verified_by.map(String::from),
            citation: citation.map(String::from),
            ts_ms: self.now_ms(),
        };
        store::put_claim(tx, source, metric, &claim)?;
        self.log.append(
            tx,
            wid,
            actor,
            "catalog.claimed",
            None,
            json!({"source": source, "metric": metric, "field": field, "value": value,
                   "origin": origin, "confidence": confidence}),
        )?;
        if field == "unit" || field == "type" {
            self.refresh_panel_units(tx, wid, source, metric)?;
        }
        Ok(claim)
    }

    /// Panels draw their axis unit from the catalog: when a claim changes a metric's unit (or
    /// type), re-derive it for open panels that use the metric. A unit someone stated
    /// explicitly when the panel was shown ("provided by ...") stays.
    pub(crate) fn refresh_panel_units(&self, tx: &Tx<'_>, wid: &str, source: &str, metric: &str) -> Result<()> {
        for p in panels::list(tx, wid, false)? {
            if p.closed || p.dataset_ids.is_empty() {
                continue;
            }
            let Ok(meta) = crate::datasets::meta(self, &p.dataset_ids[0]) else {
                continue;
            };
            let Some(y) = p.spec.get("y").and_then(Value::as_object) else {
                continue;
            };
            let expr = meta.get("expr").and_then(Value::as_str).unwrap_or("");
            if meta.get("code_node").is_some_and(|c| !c.is_null())
                || meta.get("source").and_then(Value::as_str) != Some(source)
                || !metric_names(expr).contains(metric)
            {
                continue;
            }
            let prov_now = y.get("unit_provenance").and_then(Value::as_str);
            if prov_now.unwrap_or("").starts_with("provided by") {
                continue;
            }
            let lookup = |m: &str| catalog_facts(tx, source, m).unwrap_or_else(|_| facts_from_name(m));
            let (unit, why) = tn_catalog::units::infer_unit_with_provenance(expr, &lookup);
            let unit_now = y.get("unit").and_then(Value::as_str);
            if (unit.as_deref(), why.as_deref()) == (unit_now, prov_now) {
                continue;
            }
            let mut spec = p.spec.clone();
            spec["y"]["unit"] = json!(unit);
            spec["y"]["unit_provenance"] = json!(why);
            panels::set_spec(tx, wid, &p.id, &spec)?;
            self.log.append(
                tx,
                wid,
                "system",
                "panel.unit_refreshed",
                Some(&p.id),
                json!({"metric": metric, "unit": unit, "provenance": why}),
            )?;
        }
        Ok(())
    }

    /// The source_learn tool's answer (mcp/server.py) from what `catalog_learn` returned and
    /// the resolution learned after it (`TelemetryService.learn`: `{**out, "resolution": res}`
    /// when there is one).
    pub fn source_learn_answer(&self, source: &str, mut summary: Summary, resolution: Option<Value>) -> Result<Value> {
        if let Some(res) = resolution {
            summary.insert("resolution".into(), res);
        }
        let templates = summary.shift_remove("families").unwrap_or(json!(0));
        summary.insert("name_template_families".into(), templates);
        summary.insert("families".into(), json!(self.catalog_overview(source, 30)?));
        summary.insert(
            "next".into(),
            json!(
                "catalog_family(family=<a families[].family>) lists its metrics; catalog_search(query=<words>) \
                 matches names and descriptions; entities(kind=\"service\") lists the services and the families \
                 each reports"
            ),
        );
        Ok(Value::Object(summary))
    }

    /// Reconcile the inventory with a fresh metric listing; claims survive removal.
    pub fn catalog_relearn(
        &self,
        wid: &str,
        source: &str,
        names: &[String],
        actor: &str,
        complete: bool,
    ) -> Result<tn_catalog::RelearnDiff> {
        self.tx(|tx| {
            let diff = store::relearn(tx, source, names, self.now_ms(), complete)?;
            self.log.append(
                tx,
                wid,
                actor,
                "catalog.relearned",
                None,
                json!({"source": source, "complete": complete, "new": diff.new.len(),
                       "removed": diff.removed.len(), "returned": diff.returned.len()}),
            )?;
            Ok(diff)
        })
    }

    /// Re-learn a source from its discovery: reconcile the inventory, then write T0 claims
    /// (declared metadata + name rules + packs) in bulk. One event, not one per claim.
    pub fn catalog_learn(&self, wid: &str, source: &str, discovery: &Discovery, actor: &str) -> Result<Summary> {
        let discovery = with_histogram_bases(discovery.clone());
        let names: Vec<String> = discovery.metrics.iter().map(|m| m.name.clone()).collect();
        let complete = !discovery.caveats.iter().any(|c| c.starts_with("metrics_truncated"));
        let packs = builtin_packs();
        self.tx(|tx| {
            let diff = store::relearn(tx, source, &names, self.now_ms(), complete)?;
            let ts = self.now_ms();
            let (fam_n, fam_members, changed, relations_changed);
            if discovery.naming == "fields" {
                fam_n = 0;
                fam_members = 0;
                let mut rows: Vec<(String, Claim)> = Vec::new();
                for m in &discovery.metrics {
                    for s in derive_claims(&m.name, Some(m), &BTreeMap::new()) {
                        if s.origin == "metadata" {
                            rows.push((m.name.clone(), s.to_claim(ts)));
                        }
                    }
                }
                for m in &discovery.metrics {
                    for s in packs.claims_for(&m.name) {
                        rows.push((m.name.clone(), s.to_claim(ts)));
                    }
                }
                changed = store::put_claims_bulk(tx, source, rows.iter().map(|(m, c)| (m.as_str(), c)))?;
                relations_changed = 0;
            } else {
                let bases: BTreeSet<&str> = discovery
                    .histograms
                    .iter()
                    .filter(|(_, k)| *k == "classic")
                    .map(|(b, _)| b.as_str())
                    .collect();
                let cands: Vec<&str> = names
                    .iter()
                    .map(String::as_str)
                    .filter(|n| !bases.contains(n))
                    .collect();
                let detection = families::detect(&cands);
                let rejected = store::rejected(tx, source)?;
                let assignment: BTreeMap<&str, &(String, String)> = detection
                    .assignment
                    .iter()
                    .filter(|(_, ta)| !rejected.contains(&ta.0))
                    .map(|(n, ta)| (n.as_str(), ta))
                    .collect();
                let fam = store::families_apply(tx, source, &detection, ts)?;
                fam_n = fam.families;
                fam_members = fam.members;
                let mut rows: Vec<(String, Claim)> = Vec::new();
                for m in discovery
                    .metrics
                    .iter()
                    .filter(|m| !assignment.contains_key(m.name.as_str()))
                {
                    for s in derive_claims(&m.name, Some(m), &discovery.histograms)
                        .into_iter()
                        .chain(packs.claims_for(&m.name))
                    {
                        rows.push((m.name.clone(), s.to_claim(ts)));
                    }
                }
                rows.extend(family_claims(&discovery.metrics, &detection, &rejected, ts));
                changed = store::put_claims_bulk(tx, source, rows.iter().map(|(m, c)| (m.as_str(), c)))?;
                let name_set: BTreeSet<&str> = names.iter().map(String::as_str).collect();
                let mut pack_relations = Vec::new();
                for m in &discovery.metrics {
                    for spec in packs.relations_for(&m.name) {
                        if spec.needs.iter().all(|n| name_set.contains(n.as_str())) && spec.object != m.name {
                            pack_relations.push(RelationClaim {
                                level: "catalog".into(),
                                source: source.into(),
                                subject: m.name.clone(),
                                kind: spec.kind.clone(),
                                object: spec.object.clone(),
                                origin: "pack".into(),
                                confidence: spec.confidence,
                                retracted: false,
                                params: spec.params.clone(),
                                basis: Some(spec.basis.clone()),
                                ts_ms: ts,
                            });
                        }
                    }
                }
                relations_changed = rs::put_relations(tx, &pack_relations)?;
            }
            let mut summary = Map::new();
            summary.insert("source".into(), json!(source));
            summary.insert("metrics".into(), json!(names.len()));
            summary.insert("new".into(), json!(diff.new.len()));
            summary.insert("removed".into(), json!(diff.removed.len()));
            summary.insert("returned".into(), json!(diff.returned.len()));
            summary.insert("claims_changed".into(), json!(changed));
            summary.insert("relations_changed".into(), json!(relations_changed));
            summary.insert("families".into(), json!(fam_n));
            summary.insert("family_members".into(), json!(fam_members));
            summary.insert("complete".into(), json!(complete));
            summary.insert("caveats".into(), json!(discovery.caveats));
            self.log
                .append(tx, wid, actor, "catalog.learned", None, Value::Object(summary.clone()))?;
            Ok(summary)
        })
    }

    /// Confirm or split a name-template family. Anyone may decide, but nobody overrides the
    /// user.
    #[allow(clippy::too_many_arguments)]
    pub fn catalog_family_decide(
        &self,
        wid: &str,
        source: &str,
        template: &str,
        action: &str,
        origin: &str,
        actor: &str,
        basis: Option<&str>,
    ) -> Result<Value> {
        if !matches!(action, "confirm" | "split") {
            return Err(AppError::invalid("action must be 'confirm' or 'split'"));
        }
        if (origin == "user") != (actor == "user") {
            return Err(AppError::invalid(
                "origin 'user' is reserved for the user's own decisions (and vice versa)",
            ));
        }
        self.tx(|tx| {
            let Some(info) = store::family_info(tx, source, template)? else {
                return Err(AppError::not_found(format!(
                    "no family {} on {}",
                    repr_str(template),
                    repr_str(source)
                )));
            };
            if info["status"] == "confirmed" && info["decided_by"] == "user" && actor != "user" {
                return Err(AppError::invalid(
                    "the user confirmed this family; only the user can change that",
                ));
            }
            let now = self.now_ms();
            let released = if action == "confirm" {
                store::family_confirm(tx, source, template, origin, basis, now)?;
                0
            } else {
                store::family_split(tx, source, template, origin, now)?
            };
            self.log.append(
                tx,
                wid,
                actor,
                if action == "confirm" {
                    "catalog.family_confirmed"
                } else {
                    "catalog.family_split"
                },
                None,
                json!({"source": source, "template": template, "origin": origin,
                       "members": info["members"], "released": released}),
            )?;
            Ok(json!({"template": template, "action": action, "members": info["members"], "released": released}))
        })
    }

    /// Claude's batched catalog writes (origin claude, basis required, confidence capped); bad
    /// items are rejected one by one, never the batch.
    pub fn catalog_write_claude(&self, wid: &str, source: &str, items: &[Value]) -> Result<Vec<Value>> {
        if items.len() > MAX_CLAUDE_BATCH {
            return Err(AppError::invalid(format!(
                "at most {MAX_CLAUDE_BATCH} claims per call, got {}",
                items.len()
            )));
        }
        let empty = Map::new();
        let mut results = Vec::new();
        for raw in items {
            let item = raw.as_object().unwrap_or(&empty);
            let metric = tn_catalog::pyx::py_str(item.get("metric").unwrap_or(&Value::Null));
            let fld = tn_catalog::pyx::py_str(item.get("field").unwrap_or(&Value::Null));
            let base = |extra: Value| {
                let mut o = json!({"metric": metric, "field": fld});
                if let (Some(o), Value::Object(e)) = (o.as_object_mut(), extra) {
                    o.extend(e);
                }
                o
            };
            let attempt = (|| -> Result<()> {
                let confidence = match item.get("confidence") {
                    Some(Value::Number(n)) => n.as_f64().filter(|c| *c > 0.0 && *c <= CLAUDE_MAX_CONFIDENCE),
                    Some(Value::Bool(b)) => {
                        Some(if *b { 1.0 } else { 0.0 }).filter(|c| *c > 0.0 && *c <= CLAUDE_MAX_CONFIDENCE)
                    }
                    _ => None,
                };
                let Some(confidence) = confidence else {
                    return Err(AppError::invalid(
                        "confidence must be in (0, 0.9]: 1.0 is reserved for what the user verified",
                    ));
                };
                let basis = match item.get("basis").and_then(Value::as_str) {
                    Some(b) if !b.trim().is_empty() => b.trim().to_string(),
                    _ => return Err(AppError::invalid("basis is required: one line saying what you checked")),
                };
                self.catalog_entry(source, &metric)?;
                let value = item.get("value").cloned().unwrap_or(Value::Null);
                self.catalog_claim(
                    wid,
                    source,
                    &metric,
                    &fld,
                    &value,
                    "claude",
                    "claude",
                    Some(confidence),
                    None,
                    Some(&basis),
                )?;
                Ok(())
            })();
            match attempt {
                Err(AppError::NotFound(_)) => {
                    results.push(base(json!({"status": "rejected", "reason": format!(
                        "unknown metric {} on {}; run source_learn first", repr_str(&metric), repr_str(source))})));
                    continue;
                }
                Err(AppError::Invalid(m)) => {
                    results.push(base(json!({"status": "rejected", "reason": m})));
                    continue;
                }
                Err(e) => return Err(e),
                Ok(()) => {}
            }
            let e = self.catalog_entry(source, &metric)?;
            let win = &e.fields[fld.as_str()];
            let effective = win.origin == "claude" && py_eq(&win.value, item.get("value").unwrap_or(&Value::Null));
            let mut res = base(json!({"status": "accepted", "effective": effective}));
            if !effective {
                res["outranked_by"] = json!(win.origin);
            }
            results.push(res);
        }
        Ok(results)
    }

    /// Claude's catalog proposals (retro_ops.catalog_propose): one result per item; nothing is
    /// written to the catalog until the user approves.
    pub fn catalog_propose(&self, wid: &str, source: &str, items: &[Value]) -> Result<Vec<Value>> {
        if items.len() > MAX_PROPOSALS {
            return Err(AppError::invalid(format!(
                "at most {MAX_PROPOSALS} proposals per call, got {}",
                items.len()
            )));
        }
        let mut open: BTreeMap<(String, String, String, String), String> = BTreeMap::new();
        self.with(|con| {
            let mut st = con.prepare(
                "SELECT data FROM catalog_proposals ORDER BY CAST(ltrim(id, 'abcdefghijklmnopqrstuvwxyz') AS INTEGER)",
            )?;
            let rows = st
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for r in rows {
                let p: Value = serde_json::from_str(&r)?;
                if p["status"] == "proposed" {
                    let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
                    open.insert((s("source"), s("metric"), s("field"), py_repr(&p["value"])), s("id"));
                }
            }
            Ok(())
        })?;
        let empty = Map::new();
        let mut results = Vec::new();
        for raw in items {
            let item = raw.as_object().unwrap_or(&empty);
            let metric = tn_catalog::pyx::py_str(item.get("metric").unwrap_or(&Value::Null));
            let fld = tn_catalog::pyx::py_str(item.get("field").unwrap_or(&Value::Null));
            let checked = (|| -> Result<Checked> {
                let (confidence, basis) = claude_gate(item, CLAUDE_MAX_CONFIDENCE)?;
                let value = validate_value(&fld, item.get("value").unwrap_or(&Value::Null))?;
                if !self.catalog_has_metric(source, &metric)? {
                    return Err(AppError::invalid(format!(
                        "unknown metric {} on {}; run source_learn",
                        repr_str(&metric),
                        repr_str(source)
                    )));
                }
                let evidence = evidence_ids(item.get("evidence"))?;
                self.with(|con| {
                    let missing: Vec<&String> = evidence
                        .iter()
                        .filter(|i| {
                            let w = if i.starts_with('f') {
                                objects::owner(con, i)
                            } else {
                                panels::owner(con, i)
                            };
                            matches!(w, Ok(None))
                        })
                        .collect();
                    if missing.is_empty() {
                        Ok(())
                    } else {
                        Err(AppError::not_found(format!(
                            "no such finding or panel: {}",
                            missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                        )))
                    }
                })?;
                let key = (source.to_string(), metric.clone(), fld.clone(), py_repr(&value));
                if let Some(id) = open.get(&key) {
                    return Err(AppError::invalid(format!(
                        "already proposed as {id}, awaiting the user"
                    )));
                }
                let e = self.catalog_entry(source, &metric)?;
                if let Some(w) = e.fields.get(fld.as_str())
                    && py_eq(&w.value, &value)
                    && (w.origin == "user" || w.verified_by.as_deref() == Some("user"))
                {
                    return Err(AppError::invalid(
                        "the catalog already holds this, confirmed by the user",
                    ));
                }
                Ok((confidence, basis, value, evidence, key))
            })();
            let (confidence, basis, value, evidence, key) = match checked {
                Ok(x) => x,
                Err(AppError::NotFound(m) | AppError::Invalid(m)) => {
                    results.push(json!({"metric": metric, "field": fld, "status": "rejected", "reason": m}));
                    continue;
                }
                Err(e) => return Err(e),
            };
            let id = self.tx(|tx| {
                let id = tn_store::workspace_db::next_id(tx, "cp")?;
                let p = json!({
                    "id": id, "source": source, "metric": metric, "field": fld, "value": value,
                    "confidence": confidence, "basis": basis, "evidence": evidence, "status": "proposed",
                    "author": "claude", "workspace": wid, "created_at_ms": self.now_ms(),
                    "decided_at_ms": null, "decided_value": null, "edited": false, "comment": null,
                });
                tx.execute(
                    "INSERT INTO catalog_proposals (id, workspace, data) VALUES (?1, ?2, ?3) \
                     ON CONFLICT (id) DO UPDATE SET data = excluded.data",
                    rusqlite::params![id, wid, serde_json::to_string(&p)?],
                )?;
                self.log.append(
                    tx,
                    wid,
                    "claude",
                    "proposal.created",
                    Some(&id),
                    json!({"source": source, "metric": metric, "field": fld, "value": value}),
                )?;
                Ok(id)
            })?;
            open.insert(key, id.clone());
            results.push(json!({"metric": metric, "field": fld, "status": "proposed", "proposal": id}));
        }
        Ok(results)
    }

    // relations and bindings ------------------------------------------------------------

    fn check_endpoint(&self, con: &Connection, level: &str, source: &str, name: &str) -> Result<()> {
        match level {
            "catalog" => {
                if !store::has_metric(con, source, name)? {
                    return Err(AppError::not_found(format!(
                        "unknown metric {} on {}; run source_learn first",
                        repr_str(name),
                        repr_str(source)
                    )));
                }
                Ok(())
            }
            "workspace" => {
                crate::datasets::meta(self, name)
                    .map_err(|_| AppError::not_found(format!("dataset {} not found", repr_str(name))))?;
                Ok(())
            }
            _ => Err(AppError::invalid(format!(
                "unknown level {}; expected 'catalog' or 'workspace'",
                repr_str(level)
            ))),
        }
    }

    /// Claim (or retract) a typed edge between two metrics (catalog) or datasets (workspace).
    #[allow(clippy::too_many_arguments)]
    pub fn relate(
        &self,
        wid: &str,
        source: &str,
        subject: &str,
        kind: &str,
        target: &str,
        origin: &str,
        actor: &str,
        confidence: Option<f64>,
        basis: Option<&str>,
        params: Map<String, Value>,
        retract: bool,
        level: &str,
    ) -> Result<ResolvedRelation> {
        let confidence = claim_confidence(origin, actor, confidence)?;
        validate_relation(kind, subject, target, &params)?;
        let (subject, target) = canonical_ends(kind, subject, target);
        self.tx(|tx| {
            for end in [&subject, &target] {
                self.check_endpoint(tx, level, source, end)?;
            }
            if level == "catalog"
                && let Some(expr) = params.get("expr").and_then(Value::as_str).filter(|e| !e.is_empty())
            {
                for name in metric_names(expr) {
                    self.check_endpoint(tx, level, source, &name)?;
                }
            }
            let scope = if level == "catalog" { source } else { "" };
            rs::put_relations(
                tx,
                &[RelationClaim {
                    level: level.into(),
                    source: scope.into(),
                    subject: subject.clone(),
                    kind: kind.into(),
                    object: target.clone(),
                    origin: origin.into(),
                    confidence,
                    retracted: retract,
                    params: params.clone(),
                    basis: basis.map(String::from),
                    ts_ms: self.now_ms(),
                }],
            )?;
            self.log.append(
                tx,
                wid,
                actor,
                "relation.claimed",
                None,
                json!({"level": level, "source": scope, "subject": subject, "kind": kind,
                       "object": target, "origin": origin, "retracted": retract, "confidence": confidence}),
            )?;
            rs::relations(tx, level, scope, None, Some(kind), true)?
                .into_iter()
                .find(|r| r.subject == subject && r.object == target)
                .ok_or_else(|| AppError::Internal("the relation just written is missing".into()))
        })
    }

    /// Claude's batched relation writes: origin claude, basis required, confidence capped.
    pub fn relate_claude(&self, wid: &str, source: &str, items: &[Value], level: &str) -> Result<Vec<Value>> {
        if items.len() > MAX_CLAUDE_BATCH {
            return Err(AppError::invalid(format!(
                "at most {MAX_CLAUDE_BATCH} claims per call, got {}",
                items.len()
            )));
        }
        let empty = Map::new();
        let mut results = Vec::new();
        for raw in items {
            let item = raw.as_object().unwrap_or(&empty);
            let mut base = Map::new();
            for k in ["subject", "kind", "object"] {
                base.insert(k.into(), item.get(k).cloned().unwrap_or(Value::Null));
            }
            let s = |k: &str| tn_catalog::pyx::py_str(item.get(k).unwrap_or(&Value::Null));
            let attempt = (|| -> Result<ResolvedRelation> {
                let cap = if item.get("kind").and_then(Value::as_str) == Some("correlated") {
                    CORRELATED_MAX_CONFIDENCE
                } else {
                    CLAUDE_MAX_CONFIDENCE
                };
                let (confidence, basis) = claude_gate(item, cap)?;
                let params = match item.get("params") {
                    None | Some(Value::Null) => Map::new(),
                    Some(Value::Object(o)) => o.clone(),
                    Some(_) => return Err(AppError::invalid("params must be an object")),
                };
                self.relate(
                    wid,
                    source,
                    &s("subject"),
                    &s("kind"),
                    &s("object"),
                    "claude",
                    "claude",
                    Some(confidence),
                    Some(&basis),
                    params,
                    tn_model::pyjson::truthy(item.get("retract")),
                    level,
                )
            })();
            let mut res = base;
            match attempt {
                Ok(r) => {
                    let effective = r.winner.origin == "claude";
                    res.insert("status".into(), json!("accepted"));
                    res.insert("effective".into(), json!(effective));
                    if !effective {
                        res.insert("outranked_by".into(), json!(r.winner.origin));
                    }
                }
                Err(AppError::NotFound(m) | AppError::Invalid(m)) => {
                    res.insert("status".into(), json!("rejected"));
                    res.insert("reason".into(), json!(m));
                }
                Err(e) => return Err(e),
            }
            results.push(Value::Object(res));
        }
        Ok(results)
    }

    /// Claim (or retract) a role-based model binding. An unfilled role in the winning claim
    /// raises a Gap recommending the missing instrumentation (once per role).
    #[allow(clippy::too_many_arguments)]
    pub fn bind(
        &self,
        wid: &str,
        source: &str,
        kind: &str,
        key: &str,
        roles: &[(String, Option<String>)],
        origin: &str,
        actor: &str,
        join_on: &[String],
        confidence: Option<f64>,
        basis: Option<&str>,
        retract: bool,
        level: &str,
    ) -> Result<(ResolvedBinding, Vec<String>)> {
        let confidence = claim_confidence(origin, actor, confidence)?;
        validate_binding(kind, roles, join_on)?;
        if key.trim().is_empty() {
            return Err(AppError::invalid("binding key (service/resource name) is required"));
        }
        self.tx(|tx| {
            for m in roles.iter().filter_map(|(_, m)| m.as_deref()) {
                self.check_endpoint(tx, level, source, m)?;
            }
            let scope = if level == "catalog" { source } else { "" };
            rs::put_binding(
                tx,
                &BindingClaim {
                    level: level.into(),
                    source: scope.into(),
                    kind: kind.into(),
                    key: key.into(),
                    origin: origin.into(),
                    confidence,
                    retracted: retract,
                    roles: roles.to_vec(),
                    join_on: join_on.to_vec(),
                    basis: basis.map(String::from),
                    ts_ms: self.now_ms(),
                },
            )?;
            let roles_json: Map<String, Value> = roles.iter().map(|(r, m)| (r.clone(), json!(m))).collect();
            self.log.append(
                tx,
                wid,
                actor,
                "binding.claimed",
                None,
                json!({"level": level, "source": scope, "kind": kind, "key": key, "origin": origin,
                       "retracted": retract, "roles": roles_json, "confidence": confidence}),
            )?;
            let resolved = rs::bindings(tx, level, scope, Some(kind), Some(key), true)?
                .into_iter()
                .next()
                .ok_or_else(|| AppError::Internal("the binding just written is missing".into()))?;
            let gaps = if resolved.winner.retracted {
                Vec::new()
            } else {
                self.gaps_for_unfilled(tx, wid, level, scope, &resolved, actor)?
            };
            Ok((resolved, gaps))
        })
    }

    fn gaps_for_unfilled(
        &self,
        tx: &Tx<'_>,
        wid: &str,
        level: &str,
        scope: &str,
        resolved: &ResolvedBinding,
        actor: &str,
    ) -> Result<Vec<String>> {
        let mut created = Vec::new();
        for (role, metric) in &resolved.winner.roles {
            if metric.is_some() || rs::binding_gap(tx, level, scope, &resolved.kind, &resolved.key, role)?.is_some() {
                continue;
            }
            let hint = suggestion(&resolved.kind, role)
                .ok_or_else(|| AppError::Internal(format!("no suggestion for {}/{role}", resolved.kind)))?;
            let gap = self.gap_in(
                tx,
                wid,
                &format!("{role} signal for {} on '{}'", resolved.kind, resolved.key),
                &format!("{} model of '{}': {}", resolved.kind, resolved.key, hint.why),
                json!({"name": hint.metric_name(&resolved.key), "type": hint.r#type, "labels": hint.labels}),
                actor,
            )?;
            rs::set_binding_gap(tx, level, scope, &resolved.kind, &resolved.key, role, &gap)?;
            created.push(gap);
        }
        Ok(created)
    }

    /// `gap_create` inside the caller's transaction.
    pub(crate) fn gap_in(
        &self,
        tx: &Tx<'_>,
        wid: &str,
        missing: &str,
        needed_for: &str,
        suggestion: Value,
        actor: &str,
    ) -> Result<String> {
        if workspaces::get(tx, wid)?.kind == "charts" {
            return Err(AppError::invalid(
                "a gap is not available on the Charts page (panels only): promote the panel with \
                 workspace_promote to start an investigation, then record it there",
            ));
        }
        let id = tn_store::workspace_db::next_id(tx, "g")?;
        let g = json!({
            "missing_signal": missing, "needed_for": needed_for, "suggestion": suggestion,
            "id": id, "author": actor, "created_at_ms": self.now_ms(),
        });
        objects::insert(tx, wid, "gap", &g, None)?;
        self.log.append(
            tx,
            wid,
            actor,
            "gap.created",
            Some(&id),
            json!({"missing_signal": missing, "needed_for": needed_for}),
        )?;
        Ok(id)
    }

    /// `bind_claude`: catalog_bind's write and answer.
    #[allow(clippy::too_many_arguments)]
    pub fn bind_claude(
        &self,
        wid: &str,
        source: &str,
        kind: &str,
        key: &str,
        roles: &[(String, Option<String>)],
        join_on: &[String],
        confidence: Option<f64>,
        basis: Option<&str>,
        retract: bool,
        level: &str,
    ) -> Result<Value> {
        let mut gate = Map::new();
        gate.insert("confidence".into(), confidence.map_or(Value::Null, |c| json!(c)));
        gate.insert("basis".into(), basis.map_or(Value::Null, |b| json!(b)));
        let (conf, why) = claude_gate(&gate, CLAUDE_MAX_CONFIDENCE)?;
        let (resolved, gaps) = self.bind(
            wid,
            source,
            kind,
            key,
            roles,
            "claude",
            "claude",
            join_on,
            Some(conf),
            Some(&why),
            retract,
            level,
        )?;
        let win = &resolved.winner;
        let effective = win.origin == "claude";
        let mut out = Map::new();
        out.insert(
            "binding".into(),
            json!({"kind": kind, "key": key, "roles": win.roles_json(), "join_on": win.join_on,
                   "retracted": win.retracted}),
        );
        out.insert("effective".into(), json!(effective));
        if !effective {
            out.insert("outranked_by".into(), json!(win.origin));
        }
        out.insert("gaps".into(), json!(gaps));
        Ok(Value::Object(out))
    }
}

/// `catalog_facts` on a given connection.
pub fn catalog_facts(con: &Connection, source: &str, metric: &str) -> Result<Facts> {
    let claims = store::claims_for(con, source, metric)?;
    Ok(if claims.is_empty() {
        facts_from_name(metric)
    } else {
        facts_from_claims(&claims)
    })
}

/// `retro.models.evidence_ids`: finding/panel ids, stripped and deduplicated.
fn evidence_ids(v: Option<&Value>) -> Result<Vec<String>> {
    let list: Vec<String> = match v {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| tn_catalog::pyx::py_str(x).trim().to_string())
            .collect(),
        // `list(x)` of a string is its characters
        Some(Value::String(s)) => s.chars().map(|c| c.to_string().trim().to_string()).collect(),
        Some(other) => vec![tn_catalog::pyx::py_str(other)],
    };
    let mut out: Vec<String> = Vec::new();
    for x in list {
        if !out.contains(&x) {
            out.push(x);
        }
    }
    let re = regex::Regex::new(r"^[pf]\d+$").expect("static regex");
    let bad: Vec<&String> = out.iter().filter(|x| !re.is_match(x)).collect();
    if !bad.is_empty() {
        return Err(AppError::invalid(format!(
            "evidence must be finding or panel ids (f3, p7), got {}",
            tn_catalog::pyx::repr_list(&bad)
        )));
    }
    Ok(out)
}

/// T0 claims for family pseudo-metrics: what the cluster is, and the type/unit its members
/// agree on (declared by at least 95% of them).
fn family_claims(
    infos: &[MetricInfo],
    detection: &families::Detection,
    rejected: &BTreeSet<String>,
    ts: i64,
) -> Vec<(String, Claim)> {
    let assignment = &detection.assignment;
    let mut by_family: BTreeMap<&str, Vec<&MetricInfo>> = BTreeMap::new();
    for m in infos {
        if let Some((t, _)) = assignment.get(&m.name)
            && !rejected.contains(t)
        {
            by_family.entry(t.as_str()).or_default().push(m);
        }
    }
    let mut out = Vec::new();
    for f in &detection.families {
        if rejected.contains(&f.template) {
            continue;
        }
        let Some(members) = by_family.get(f.template.as_str()) else {
            continue;
        };
        let example = &assignment[&members[0].name].1;
        out.push((
            f.template.clone(),
            Claim::new(
                "description",
                json!(format!(
                    "{} metrics share this name template; the part where * stands is a dimension encoded in \
                     the metric name (for example {}).",
                    f.members,
                    repr_str(example)
                )),
                "rule",
                0.5,
                Some("name-template clustering"),
                ts,
            ),
        ));
        let types: Vec<Option<String>> = members.iter().map(|m| m.metric_type.clone()).collect();
        let units: Vec<Option<String>> = members
            .iter()
            .map(|m| normalize_unit(m.unit.as_deref()).map(String::from))
            .collect();
        for (field, values) in [("type", types), ("unit", units)] {
            // Counter.most_common(1): the highest count, the first seen among ties
            let mut counts: Vec<(Option<String>, usize)> = Vec::new();
            for v in values {
                match counts.iter_mut().find(|(k, _)| *k == v) {
                    Some(e) => e.1 += 1,
                    None => counts.push((v, 1)),
                }
            }
            let mut top = &counts[0];
            for c in &counts {
                if c.1 > top.1 {
                    top = c;
                }
            }
            if let Some(v) = &top.0
                && top.1 as f64 >= 0.95 * members.len() as f64
            {
                out.push((
                    f.template.clone(),
                    Claim::new(
                        field,
                        json!(v),
                        "metadata",
                        0.9,
                        Some(&format!("declared by {} of {} members", top.1, members.len())),
                        ts,
                    ),
                ));
            }
        }
    }
    out
}
