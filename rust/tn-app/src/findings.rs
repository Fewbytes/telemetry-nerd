//! Findings (port of the finding parts of `core/workspace_service.py`, `workspace/objects.py`,
//! `core/uncertainty.py` (`evidence_flags`), `core/code_outputs.py` (`evidence_problem`),
//! `core/cause_hint.py` and the `DatasetStore` statistic / label lookups they read).
//!
//! `finding_create` takes a FindingIn already read and validated (tn-mcp `findings.rs`, the
//! port of `mcp/shapes.py finding_in`) as the JSON pydantic dumps, checks its evidence, its
//! coverage and its claim scope, derives the sources of variation and the uncertainty flags,
//! and records it with its graph edges and events, in one transaction.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use tn_model::claim_scope::{self, EvidenceLabels};
use tn_model::dataset::DatasetMeta;
use tn_model::evidence_discipline as ed;
use tn_model::pyjson::{py_repr, py_str, repr_str, truthy};

use crate::app::App;
use crate::error::{AppError, Result};
use crate::events::Tx;
use crate::uncertainty::{
    ESTIMATE, INPUT_UNCERTAINTY_UNKNOWN, NO_UNCERTAINTY, PARAM_KEY, UNCERTAINTY_NOT_PROPAGATED, dataset_status,
    own_status,
};
use crate::{dataset_store, evidence, objects, panels};

pub const INLINE_SOURCE: &str = "inline";
pub const TABLE_SOURCE: &str = "table";
const UNCERTAINTY_UNKNOWN: &str = "uncertainty_unknown";

// dataset store lookups ----------------------------------------------------------------------

/// `DatasetStore.list_metas`: every dataset's meta.
pub fn list_metas(app: &App) -> Result<Vec<DatasetMeta>> {
    let raw: Vec<String> = app.duck.with(|con| {
        let mut st = con.prepare("SELECT meta FROM datasets")?;
        let rows = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<duckdb::Result<Vec<_>>>()?;
        Ok::<_, AppError>(rows)
    })?;
    raw.iter()
        .map(|m| {
            let v: Value = serde_json::from_str(m)?;
            DatasetMeta::from_json(&v).map_err(|e| AppError::Internal(e.0))
        })
        .collect()
}

pub fn exists(app: &App, id: &str) -> Result<bool> {
    app.duck.with(|con| {
        let n: i64 = con.query_row("SELECT COUNT(*) FROM datasets WHERE id = ?", [id], |r| r.get(0))?;
        Ok::<_, AppError>(n > 0)
    })
}

/// `DatasetStore.series_labels_by_dataset`: dataset id -> the labels of each of its series.
pub fn series_labels_by_dataset(app: &App) -> Result<BTreeMap<String, Vec<Map<String, Value>>>> {
    let rows: Vec<(String, Option<String>)> = app.duck.with(|con| {
        let mut st = con.prepare(
            "SELECT d.dataset_id, s.labels FROM (
                 SELECT DISTINCT dataset_id, series_id FROM dataset_rows
                 UNION SELECT DISTINCT dataset_id, series_id FROM dist_columns) d
               JOIN series s ON s.series_id = d.series_id",
        )?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?
            .collect::<duckdb::Result<Vec<_>>>()?;
        Ok::<_, AppError>(rows)
    })?;
    let mut out: BTreeMap<String, Vec<Map<String, Value>>> = BTreeMap::new();
    for (did, raw) in rows {
        if let Some(Ok(Value::Object(lb))) = raw.map(|r| serde_json::from_str::<Value>(&r)) {
            out.entry(did).or_default().push(lb);
        }
    }
    Ok(out)
}

/// `DatasetStore.labelled_statistics`: evidence statistics ops emitted for `datasets` with a
/// variation source, as citable statistics, in the order they were recorded.
pub fn labelled_statistics(app: &App, datasets: &[String]) -> Result<Vec<Value>> {
    if datasets.is_empty() {
        return Ok(vec![]);
    }
    type Row = (
        String,
        String,
        Option<String>,
        f64,
        String,
        Option<f64>,
        Option<f64>,
        Option<bool>,
        Option<String>,
    );
    let rows: Vec<Row> = app.duck.with(|con| {
        let marks = vec!["?"; datasets.len()].join(", ");
        let mut st = con.prepare(&format!(
            "SELECT dataset, name, method, value, source, lo, hi, exact, params FROM op_statistics \
             WHERE dataset IN ({marks}) AND source != ''"
        ))?;
        let rows = st
            .query_map(duckdb::params_from_iter(datasets.iter()), |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            })?
            .collect::<duckdb::Result<Vec<_>>>()?;
        Ok::<_, AppError>(rows)
    })?;
    Ok(rows
        .into_iter()
        .map(|(did, name, method, value, source, lo, hi, exact, params)| {
            let mut st = Map::new();
            st.insert("kind".into(), json!("statistic"));
            st.insert("dataset".into(), json!(did));
            st.insert("name".into(), json!(name));
            st.insert("value".into(), json!(value));
            if exact.unwrap_or(false) {
                st.insert("exact".into(), json!(true));
            } else if let (Some(lo), Some(hi)) = (lo, hi) {
                st.insert("interval".into(), json!([lo, hi]));
            } else {
                st.insert("uncertainty_unknown".into(), json!(true));
            }
            let method = method.filter(|m| !m.is_empty()).unwrap_or_else(|| "op result".into());
            st.insert("method".into(), json!(method));
            st.insert("source".into(), json!(source));
            let params = params
                .filter(|p| !p.is_empty())
                .and_then(|p| serde_json::from_str::<Value>(&p).ok())
                .unwrap_or_else(|| json!({}));
            st.insert("params".into(), params);
            Value::Object(st)
        })
        .collect())
}

/// `DatasetStore.statistic_methods`.
pub fn statistic_methods(app: &App, dataset: &str, name: &str) -> Result<BTreeSet<String>> {
    app.duck.with(|con| {
        let mut st =
            con.prepare("SELECT DISTINCT method FROM op_statistics WHERE dataset = ? AND name = ? AND method != ''")?;
        let rows = st
            .query_map([dataset, name], |r| r.get::<_, String>(0))?
            .collect::<duckdb::Result<BTreeSet<_>>>()?;
        Ok::<_, AppError>(rows)
    })
}

fn norm_method(m: &str) -> String {
    m.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `_cited_precision`: half a unit in the last significant digit `value` was written with.
pub fn cited_precision(value: f64) -> f64 {
    let text = tn_model::pyjson::float_repr(value.abs());
    if text.contains('e') || text.contains("inf") || text.contains("nan") {
        return 0.0;
    }
    let (whole, frac) = text.split_once('.').unwrap_or((&text, ""));
    let frac = frac.trim_end_matches('0');
    if !frac.is_empty() {
        return 0.5 * 10f64.powf(-(frac.chars().count() as f64));
    }
    let zeros = whole.len() - whole.trim_end_matches('0').len();
    0.5 * 10f64.powf(zeros as f64)
}

/// `DatasetStore.statistic_sources`: the sources ('' = none) ops gave a statistic; None when
/// no op emitted it.
pub fn statistic_sources(
    app: &App,
    dataset: &str,
    name: &str,
    method: &str,
    value: f64,
) -> Result<Option<BTreeSet<String>>> {
    let rows: Vec<(String, f64, String)> = app.duck.with(|con| {
        let mut st = con.prepare(
            "SELECT DISTINCT coalesce(method, ''), value, coalesce(source, '') FROM op_statistics \
             WHERE dataset = ? AND name = ?",
        )?;
        let rows = st
            .query_map([dataset, name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<duckdb::Result<Vec<_>>>()?;
        Ok::<_, AppError>(rows)
    })?;
    if rows.is_empty() {
        return Ok(None);
    }
    let exact: Vec<&(String, f64, String)> = rows.iter().filter(|r| r.1 == value).collect();
    let narrowed: Vec<&(String, f64, String)> = if !exact.is_empty() {
        exact
    } else {
        let tol = cited_precision(value);
        let near: Vec<_> = rows
            .iter()
            .filter(|r| (r.1 - value).abs() <= tol * (1.0 + 1e-9))
            .collect();
        if near.is_empty() { rows.iter().collect() } else { near }
    };
    let want = norm_method(method);
    let same: Vec<_> = narrowed
        .iter()
        .filter(|r| !want.is_empty() && norm_method(&r.0) == want)
        .collect();
    let pick: Vec<&String> = if same.is_empty() {
        narrowed.iter().map(|r| &r.2).collect()
    } else {
        same.iter().map(|r| &r.2).collect()
    };
    Ok(Some(pick.into_iter().cloned().collect()))
}

/// `WorkspaceStore.listings(source)`: the label listings `entities` stored, oldest first.
pub fn listings(con: &Connection, source: &str) -> Result<Vec<ed::Listing>> {
    let mut st = con.prepare(
        "SELECT label, metric, start_ms, end_ms, label_values, truncated FROM label_listings \
         WHERE source = ?1 ORDER BY ts_ms",
    )?;
    let rows: Vec<(String, Option<String>, i64, i64, String, i64)> = st
        .query_map([source], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows
        .into_iter()
        .map(|(label, metric, start_ms, end_ms, values, truncated)| {
            let metric = metric.filter(|m| !m.is_empty());
            let values: Vec<String> = serde_json::from_str(&values).unwrap_or_default();
            let of = metric.as_ref().map(|m| format!(", metric={m}")).unwrap_or_default();
            let via = format!(
                "entities({label}{of}: one value over {}..{})",
                tn_model::time::iso(start_ms),
                tn_model::time::iso(end_ms)
            );
            ed::Listing {
                source: source.into(),
                label,
                values,
                truncated: truncated != 0,
                start_ms,
                end_ms,
                metric,
                via,
            }
        })
        .collect())
}

fn is_code_expr(expr: &str) -> bool {
    crate::query::is_code_expr(expr)
}

/// `_readable`: the dataset's expr is the query that produced it.
pub fn readable(meta: &DatasetMeta) -> bool {
    meta.derived.is_none() && meta.code_node().is_none() && !is_code_expr(&meta.expr) && meta.representation != "table"
}

// evidence problems ------------------------------------------------------------------------

/// `code_outputs.evidence_problem`: why citing a dataset would misstate it, or None.
pub fn evidence_problem(meta: &DatasetMeta, statistic: Option<&Value>) -> Option<String> {
    if meta.source == INLINE_SOURCE && !meta.parents.is_empty() {
        return Some(format!(
            "{} draws the values of table {}: it illustrates. Cite the table's cells as statistics (params.row names \
             the row)",
            meta.id,
            meta.parents.join(", ")
        ));
    }
    if meta.source == INLINE_SOURCE {
        return Some(format!(
            "{} holds data supplied by the caller, not measured from a source: it illustrates, it is not evidence. \
             Cite a panel or statistic over a connected source",
            meta.id
        ));
    }
    if meta.code_node().is_none() || meta.representation != ESTIMATE {
        return None;
    }
    let Some(st) = statistic else {
        return Some(format!(
            "{} is a fit: cite one of its parameters as a statistic, not a panel",
            meta.id
        ));
    };
    let name = py_str(&st["name"]);
    let params = meta
        .fit
        .as_ref()
        .and_then(|f| f.get("params"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let Some(p) = params.get(&name) else {
        return Some(format!(
            "{} has no fit parameter {} (parameters: {})",
            meta.id,
            repr_str(&name),
            params.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    };
    let cited = |s: &Value| -> (Option<f64>, Option<Vec<f64>>, bool) {
        let iv = s
            .get("interval")
            .filter(|v| !v.is_null())
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_f64).collect::<Vec<_>>());
        (s.get("value").and_then(Value::as_f64), iv, truthy(s.get("exact")))
    };
    let stored = cited(p);
    if cited(st) != stored {
        let what = match (&stored.1, stored.2) {
            (Some(_), _) => format!("interval={}", py_repr(&p["interval"])),
            (None, true) => "exact=true".into(),
            _ => "no interval (cite it with uncertainty_unknown=true)".into(),
        };
        return Some(format!(
            "fit parameter {} of {} is value={}, {what}: cite it as stored",
            repr_str(&name),
            meta.id,
            py_str(&p["value"])
        ));
    }
    None
}

/// `tables.is_table_derived`.
pub fn is_table_derived(meta: &DatasetMeta) -> bool {
    meta.source == TABLE_SOURCE
}

fn table_scope_hint(meta: &DatasetMeta) -> Value {
    let (start, end) = if meta.end_ms > meta.start_ms || meta.start_ms != 0 {
        let start = meta.start_ms.div_euclid(1000) * 1000;
        (start, (-((-meta.end_ms).div_euclid(1000)) * 1000).max(start + 1000))
    } else {
        let end = -((-meta.created_at_ms).div_euclid(1000)) * 1000;
        (end - 1000, end)
    };
    let name = meta
        .table
        .as_ref()
        .and_then(|t| t.get("name"))
        .filter(|n| truthy(Some(n)))
        .map(py_str)
        .unwrap_or_else(|| meta.expr.clone());
    json!({"source": TABLE_SOURCE, "selector": name, "start": tn_model::time::iso(start),
           "end": tn_model::time::iso(end), "step": tn_model::time::format_duration(end - start),
           "aggregation": "table"})
}

/// `tables.scope_problem`: imported data is evidence about itself.
pub fn table_scope_problem(scope_source: &str, metas: &[DatasetMeta]) -> Option<String> {
    if let Some(m) = metas.iter().find(|m| is_table_derived(m))
        && scope_source != TABLE_SOURCE
    {
        return Some(format!(
            "imported_data_scope: {} is (computed from) an imported table, evidence about that table, not about \
             source {}: give scope.source={} and scope.selector the table name, e.g. {}",
            m.id,
            repr_str(scope_source),
            repr_str(TABLE_SOURCE),
            py_repr(&table_scope_hint(m))
        ));
    }
    let other: Vec<&str> = metas
        .iter()
        .filter(|m| !is_table_derived(m))
        .map(|m| m.id.as_str())
        .collect();
    if scope_source == TABLE_SOURCE && !other.is_empty() {
        return Some(format!(
            "imported_data_scope: scope.source={} is for evidence from imported tables, but {} come from a telemetry \
             source: make two findings",
            repr_str(TABLE_SOURCE),
            other.join(", ")
        ));
    }
    None
}

// uncertainty flags ------------------------------------------------------------------------

fn flag_message(flag: &str) -> &str {
    match flag {
        UNCERTAINTY_UNKNOWN | NO_UNCERTAINTY => {
            "uncertainty unknown: the value has no interval and is not exact (unknown, not zero)"
        }
        INPUT_UNCERTAINTY_UNKNOWN => {
            "input uncertainty unknown: the interval covers this step only; the error of what it was computed from is \
             unknown, so it is a lower bound"
        }
        UNCERTAINTY_NOT_PROPAGATED => {
            "uncertainty not propagated: the interval leaves out the inputs' declared intervals, so it is a lower bound"
        }
        other => other,
    }
}

fn status_flag(status: Option<String>) -> Option<String> {
    match status.as_deref() {
        Some(NO_UNCERTAINTY) | Some(INPUT_UNCERTAINTY_UNKNOWN) => Some(INPUT_UNCERTAINTY_UNKNOWN.into()),
        _ => status,
    }
}

fn parents_status(app: &App, meta: &DatasetMeta) -> Result<Option<String>> {
    for pid in &meta.parents {
        let pm = match dataset_store::meta(app, pid) {
            Ok(m) => m,
            Err(AppError::NotFound(_)) => continue,
            Err(e) => return Err(e),
        };
        if dataset_status(app, &pm)?.is_some() {
            return Ok(Some(INPUT_UNCERTAINTY_UNKNOWN.into()));
        }
    }
    Ok(None)
}

fn statistic_flags(app: &App, r: &Value) -> Result<Vec<String>> {
    let meta = dataset_store::meta(app, &py_str(&r["dataset"]))?;
    let mut flags: Vec<String> = vec![];
    let no_interval = r.get("interval").is_none_or(Value::is_null);
    if truthy(r.get("uncertainty_unknown")) || (no_interval && !truthy(r.get("exact"))) {
        flags.push(UNCERTAINTY_UNKNOWN.into());
    } else if meta.representation == ESTIMATE {
        let st = match own_status(&meta) {
            Some(s) => Some(s),
            None => parents_status(app, &meta)?,
        };
        if let Some(f) = status_flag(st) {
            flags.push(f);
        }
    } else if let Some(f) = status_flag(dataset_status(app, &meta)?) {
        flags.push(f);
    }
    if let Some(declared) = r.get("params").and_then(|p| p.get(PARAM_KEY)).and_then(Value::as_str) {
        match declared {
            "unknown" => flags.push(INPUT_UNCERTAINTY_UNKNOWN.into()),
            "not_propagated" => flags.push(UNCERTAINTY_NOT_PROPAGATED.into()),
            _ => {}
        }
    }
    if flags.iter().any(|f| f == UNCERTAINTY_UNKNOWN) {
        return Ok(vec![UNCERTAINTY_UNKNOWN.into()]);
    }
    if flags.iter().any(|f| f == INPUT_UNCERTAINTY_UNKNOWN) {
        return Ok(vec![INPUT_UNCERTAINTY_UNKNOWN.into()]);
    }
    let mut out = vec![];
    for f in flags {
        if !out.contains(&f) {
            out.push(f);
        }
    }
    Ok(out)
}

fn panel_flags(app: &App, dataset_ids: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = vec![];
    for did in dataset_ids {
        let meta = dataset_store::meta(app, did)?;
        let f = match dataset_status(app, &meta)? {
            Some(s) if s == NO_UNCERTAINTY => Some(UNCERTAINTY_UNKNOWN.to_string()),
            other => other,
        };
        if let Some(f) = f
            && !out.contains(&f)
        {
            out.push(f);
        }
    }
    Ok(out)
}

/// An explicit cross-workspace citation (design section 9) `{kind: citation, workspace_id, id}`:
/// the one reference that may leave the workspace (R4). It names another workspace (one of
/// this workspace's objects is cited as panel or annotation evidence), which exists, and an
/// object there. It is context, not evidence: it adds no dataset, flag or coverage.
fn check_citation(app: &App, wid: &str, r: &Value) -> Result<()> {
    let (cw, cid) = (py_str(&r["workspace_id"]), py_str(&r["id"]));
    if cw == wid {
        return Err(AppError::invalid(format!(
            "{cid} is in this workspace: cite it as evidence ({{\"kind\": \"panel\", \"panel\": ...}}), \
             not as a citation"
        )));
    }
    let state = app
        .state(&cw)
        .map_err(|_| AppError::not_found(format!("workspace {cw} not found")))?;
    if state == "deleting" {
        return Err(AppError::not_found(format!("workspace {cw} not found")));
    }
    if !app.ws(&cw, |con| crate::scope::holds(con, &cid))? {
        return Err(AppError::not_found(format!(
            "{cid} not found in workspace {}",
            crate::scope::named(app, &cw)
        )));
    }
    Ok(())
}

/// A finding as read: a citation of a workspace deleted since reads as
/// `{..., "deleted_workspace": wid}` (design section 9).
pub fn resolve_citations(app: &App, mut f: Value) -> Value {
    if let Some(ev) = f.get_mut("evidence").and_then(Value::as_array_mut) {
        for r in ev.iter_mut().filter(|r| r["kind"] == "citation") {
            let w = py_str(&r["workspace_id"]);
            if !matches!(app.state(&w).as_deref(), Ok("open" | "closed")) {
                r["deleted_workspace"] = json!(w);
            }
        }
    }
    f
}

/// `uncertainty.evidence_flags`: [{evidence, flag, message}] for a finding's evidence.
fn evidence_flags(app: &App, con: &Connection, refs: &[Value]) -> Result<Vec<Value>> {
    let mut out = vec![];
    for (i, r) in refs.iter().enumerate() {
        let (flags, what) = match r["kind"].as_str() {
            Some("statistic") => (
                statistic_flags(app, r)?,
                format!("statistic {} of {}", py_repr(&r["name"]), py_str(&r["dataset"])),
            ),
            Some("panel") => {
                let pid = py_str(&r["panel"]);
                let dids = panels::get(con, &pid)?.datasets;
                (panel_flags(app, &dids)?, format!("panel {pid}"))
            }
            _ => continue,
        };
        for f in flags {
            out.push(json!({"evidence": i, "flag": f, "message": format!("{what}: {}", flag_message(&f))}));
        }
    }
    Ok(out)
}

// claim coverage and scope -------------------------------------------------------------------

fn evidence_datasets(con: &Connection, data: &Value) -> Result<Vec<String>> {
    let mut out: Vec<String> = vec![];
    for r in data["evidence"].as_array().into_iter().flatten() {
        let ids = match r["kind"].as_str() {
            Some("panel") => panels::get(con, &py_str(&r["panel"]))?
                .datasets
                .into_iter()
                .take(1)
                .collect(),
            Some("statistic") => vec![py_str(&r["dataset"])],
            _ => vec![],
        };
        for d in ids {
            if !out.contains(&d) {
                out.push(d);
            }
        }
    }
    Ok(out)
}

struct Scope<'a> {
    selector: &'a str,
    start_ms: i64,
    end_ms: i64,
}

fn scope_of(data: &Value) -> Scope<'_> {
    let sc = &data["scope"];
    Scope {
        selector: sc["selector"].as_str().unwrap_or_default(),
        start_ms: sc["time_range"]["start_ms"].as_i64().unwrap_or_default(),
        end_ms: sc["time_range"]["end_ms"].as_i64().unwrap_or_default(),
    }
}

/// Per evidence dataset, what it covers of each entity label, with single-value witnesses.
fn evidence_covers(
    app: &App,
    con: &Connection,
    dids: &[String],
    by_dataset: &BTreeMap<String, Vec<Map<String, Value>>>,
    metas: &[DatasetMeta],
) -> Result<Vec<(String, BTreeMap<String, ed::Cover>)>> {
    let fetched: Vec<ed::Fetched> = metas
        .iter()
        .filter(|m| readable(m) && !m.expr.is_empty())
        .map(|m| ed::Fetched {
            id: m.id.clone(),
            expr: m.expr.clone(),
            source: m.source.clone(),
            start_ms: m.start_ms,
            end_ms: m.end_ms,
            series: by_dataset.get(&m.id).cloned().unwrap_or_default(),
            step_ms: m.step_ms,
        })
        .collect();
    let mut out = vec![];
    for did in dids {
        let meta = dataset_store::meta(app, did)?;
        let lis = listings(con, &meta.source)?;
        let single = |leaf: &str| -> Option<ed::Single> {
            let pooled = ed::Fetched {
                id: meta.id.clone(),
                expr: leaf.into(),
                source: meta.source.clone(),
                start_ms: meta.start_ms,
                end_ms: meta.end_ms,
                series: vec![],
                step_ms: meta.step_ms,
            };
            Some(ed::single_values(&pooled, &fetched, &lis))
        };
        let ok = readable(&meta) && !meta.expr.is_empty();
        let series = by_dataset.get(did).cloned().unwrap_or_default();
        let cover = ed::evidence_cover(
            Some(&meta.expr),
            &series,
            readable(&meta),
            if ok { Some(&single) } else { None },
        );
        out.push((did.clone(), cover));
    }
    Ok(out)
}

/// `_witnessed_scope`.
fn witnessed_scope(
    app: &App,
    con: &Connection,
    dids: &[String],
    selector: &str,
) -> Result<Vec<(String, bool, String)>> {
    let read = claim_scope::read_expr(selector);
    let Some(alts) = read.alternatives else {
        return Ok(vec![]);
    };
    let by_dataset = series_labels_by_dataset(app)?;
    let metas = list_metas(app)?;
    let covers = evidence_covers(app, con, dids, &by_dataset, &metas)?;
    let mut out = vec![];
    for (did, cover) in &covers {
        let mut contra = String::new();
        let mut done = false;
        for alt in &alts {
            let wanted: Vec<&claim_scope::Matcher> =
                alt.iter().filter(|m| m.label != "__name__" && !m.matches("")).collect();
            let seen: Vec<(&claim_scope::Matcher, Option<&ed::Cover>)> =
                wanted.iter().map(|m| (*m, cover.get(&m.label))).collect();
            if wanted.is_empty()
                || seen
                    .iter()
                    .any(|(_, c)| c.is_none_or(|c| c.kind != ed::CoverKind::Values || c.via.is_empty()))
            {
                continue;
            }
            let bad: Vec<&(&claim_scope::Matcher, Option<&ed::Cover>)> = seen
                .iter()
                .filter(|(m, c)| !c.unwrap().values.iter().all(|v| m.matches(v)))
                .collect();
            if bad.is_empty() {
                let how: Vec<String> = seen.iter().map(|(m, c)| c.unwrap().describe(&m.label)).collect();
                out.push((
                    did.clone(),
                    true,
                    format!(
                        "scope.selector checked through a single-value witness: {}",
                        how.join("; ")
                    ),
                ));
                done = true;
                break;
            }
            let (m, c) = bad[0];
            contra = format!(
                "scope.selector names {m}, but this evidence pools {}",
                c.unwrap().describe(&m.label)
            );
        }
        if !done && !contra.is_empty() {
            out.push((did.clone(), false, contra));
        }
    }
    Ok(out)
}

/// `_check_claim_coverage`: refuse a claim whose window lacks the data to support it; warn on
/// partial coverage (the warnings join the caveats).
fn check_claim_coverage(app: &App, con: &Connection, data: &mut Value) -> Result<()> {
    use tn_model::caveats::Severity;
    let sc = scope_of(data);
    let (selector, start_ms, end_ms) = (sc.selector.to_string(), sc.start_ms, sc.end_ms);
    let mut blocking: Vec<String> = vec![];
    let mut warnings: Vec<String> = vec![];
    let mut mismatched: Vec<String> = vec![];
    let mut unchecked: Vec<String> = vec![];
    let mut scope_notes: Vec<(String, Vec<String>)> = vec![];
    let note = |notes: &mut Vec<(String, Vec<String>)>, msg: String, did: &str| match notes
        .iter_mut()
        .find(|(m, _)| *m == msg)
    {
        Some((_, ds)) => ds.push(did.into()),
        None => notes.push((msg, vec![did.into()])),
    };
    let mut checked = 0usize;
    for did in evidence_datasets(con, data)? {
        let m = dataset_store::meta(app, &did)?;
        if !(m.representation == "bucket_agg" || m.representation == "quantile") || is_table_derived(&m) {
            continue;
        }
        let (meta, result) = dataset_store::get(app, &did)?;
        let Some(states) = crate::companions::dataset_bundle(app, &meta, &result)?.bucket_state else {
            continue;
        };
        let plain = meta.derived.is_none() && meta.code_node().is_none();
        let parts = if plain {
            tn_charts::ycontext::selector_parts(&meta.expr)
                .or_else(|| tn_charts::ycontext::counter_rate_parts(&meta.expr))
        } else {
            None
        };
        checked += 1;
        let labels: EvidenceLabels = result
            .series
            .iter()
            .map(|s| {
                (
                    s.series_id.clone(),
                    s.labels_map().iter().map(|(k, v)| (k.clone(), py_str(v))).collect(),
                )
            })
            .collect();
        let pinned = if plain {
            claim_scope::pinned_matchers(Some(&meta.expr))
        } else {
            vec![]
        };
        let caveats = tn_model::coverage_check::claim_coverage(
            &states,
            start_ms,
            end_ms,
            meta.step_ms,
            Some(&labels),
            Some(&selector),
            parts.as_ref().map(|p| p.0.as_str()),
            &pinned,
        );
        for c in caveats {
            match c.code.as_str() {
                tn_model::coverage_check::METRIC_MISMATCH => mismatched.push(format!("{did}: {}", c.message)),
                tn_model::coverage_check::LABELS_UNCHECKED => unchecked.push(did.clone()),
                "claim_scope" | tn_model::coverage_check::SCOPE_UNDETERMINED => note(&mut scope_notes, c.message, &did),
                _ => {
                    if c.severity == Severity::BlocksClaim {
                        blocking.push(format!("{did}: {}", c.message));
                    } else {
                        warnings.push(format!("{did}: {}", c.message));
                    }
                }
            }
        }
    }
    if !unchecked.is_empty() && !selector.is_empty() {
        for (did, ok, why) in witnessed_scope(app, con, &unchecked.clone(), &selector)? {
            if ok {
                unchecked.retain(|d| *d != did);
                note(&mut scope_notes, why, &did);
            } else if !why.is_empty() {
                unchecked.retain(|d| *d != did);
                blocking.push(format!("{did}: {why}"));
            }
        }
    }
    if !mismatched.is_empty() && mismatched.len() == checked {
        let mut b = mismatched.clone();
        b.extend(blocking);
        blocking = b;
    } else {
        warnings.extend(mismatched.iter().map(|m| format!("{m} Not checked for coverage.")));
        if !unchecked.is_empty() && unchecked.len() == checked - mismatched.len() {
            blocking.push(format!(
                "{}: no evidence carries the labels scope.selector names (none of its label matchers applies to any \
                 evidence series), so nothing checked the claimed series. Pooled evidence counts as one label value's \
                 only when a witness shows the pooled series hold that value alone: a dataset of the same metric by \
                 that label, or an entities listing over the range finding one value.",
                unchecked.join(", ")
            ));
        }
    }
    warnings.extend(
        scope_notes
            .iter()
            .map(|(msg, dids)| format!("{}: {msg}", dids.join(", "))),
    );
    if !blocking.is_empty() {
        return Err(AppError::invalid(format!(
            "insufficient coverage for this claim: {} (hint: coverage is judged per series that scope.selector's label \
             matchers name: name only series with data in the window, narrow scope.time_range to where they have \
             samples, or cite evidence that contains the series claimed)",
            blocking.join(" ")
        )));
    }
    if !warnings.is_empty()
        && let Some(cv) = data["caveats"].as_array_mut()
    {
        cv.extend(warnings.into_iter().map(Value::String));
    }
    Ok(())
}

/// `_claim_scope`: the claim's scope against its evidence; refuses a claim naming entities its
/// evidence does not cover unless it carries a scope_note. None when no data is cited.
fn claim_scope_check(app: &App, con: &Connection, data: &Value) -> Result<Option<Value>> {
    let dids = evidence_datasets(con, data)?;
    if dids.is_empty() {
        return Ok(None);
    }
    let by_dataset = series_labels_by_dataset(app)?;
    let metas = list_metas(app)?;
    let covers = evidence_covers(app, con, &dids, &by_dataset, &metas)?;
    let series: Vec<(String, Vec<Map<String, Value>>)> =
        by_dataset.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let exprs: Vec<(String, Option<String>)> = metas
        .iter()
        .filter(|m| readable(m))
        .map(|m| (m.id.clone(), Some(m.expr.clone())))
        .collect();
    let known = ed::known_entities(&series, &exprs);
    let metrics_of: BTreeMap<String, BTreeSet<String>> = metas
        .iter()
        .filter(|m| readable(m))
        .map(|m| (m.id.clone(), ed::expr_metrics(Some(&m.expr))))
        .collect();
    let read = claim_scope::read_expr(scope_of(data).selector);
    let why = read
        .alternatives
        .is_none()
        .then(|| claim_scope::undetermined_note(read.why.as_deref()));
    let claim = data["claim"].as_str().unwrap_or_default();
    let scope = ed::check_claim(claim, &covers, &known, why.as_deref(), Some(&metrics_of));
    let note = data["scope_note"].as_str().unwrap_or("").trim().to_string();
    if scope.status == "beyond_evidence" && note.is_empty() {
        let hint = if scope.hint.is_empty() {
            String::new()
        } else {
            format!("{}: cite them, or ", scope.hint)
        };
        return Err(AppError::invalid(format!(
            "claim_beyond_evidence: {}. Hint: {hint}narrow the claim to what the evidence covers, or pass scope_note \
             saying why the claim reaches beyond its evidence (the finding is then flagged beyond_evidence)",
            scope.message
        )));
    }
    Ok(Some(scope.to_json()))
}

// the store ------------------------------------------------------------------------------------

fn refuse_in_charts(con: &Connection, wid: &str, what: &str) -> Result<()> {
    if crate::workspaces::row(con, wid)?.kind == "charts" {
        return Err(AppError::invalid(format!(
            "{what} is not available on the Charts page (panels only): promote the panel with workspace_promote to \
             start an investigation, then record it there"
        )));
    }
    Ok(())
}

fn set_answered(app: &App, con: &Connection, wid: &str, panel_id: &str, finding_id: &str) -> Result<()> {
    crate::scope::require_local(app, con, wid, panel_id, "panel")?;
    con.execute(
        "UPDATE panels SET status = 'answered', answered_by = ?1 WHERE id = ?2",
        params![finding_id, panel_id],
    )?;
    Ok(())
}

/// `ObjectStore.link_evidence`: the finding's supports / refutes edge to the hypothesis.
fn link_evidence(app: &App, con: &Connection, wid: &str, hypothesis: &str, finding: &str, stance: &str) -> Result<()> {
    crate::scope::require_local(app, con, wid, hypothesis, "hypothesis")?;
    objects::get(con, "hypothesis", hypothesis)?;
    let relation = if stance == "for" { "supports" } else { "refutes" };
    evidence::graph_link(
        app,
        con,
        wid,
        finding,
        hypothesis,
        relation,
        Some("finding"),
        None,
        None,
    )?;
    Ok(())
}

/// The finding's variation sources (spec 5.4): the cited ones, plus `undetermined` when the
/// server flagged that no source could be established for part of the evidence.
pub fn sources(f: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for e in f["evidence"].as_array().into_iter().flatten() {
        if let Some(s) = e.get("source").and_then(Value::as_str).filter(|s| !s.is_empty())
            && !out.iter().any(|x| x == s)
        {
            out.push(s.into());
        }
    }
    let undetermined = f["source_flags"]
        .as_array()
        .is_some_and(|a| a.iter().any(|x| x["flag"] == "source_undetermined"));
    if undetermined && !out.iter().any(|x| x == "undetermined") {
        out.push("undetermined".into());
    }
    out
}

/// `cause_hint`: a special-cause finding whose subject no open hypothesis names.
pub fn cause_hint(f: &Value, hypotheses: &[Value]) -> Option<String> {
    if !sources(f).iter().any(|s| s == "special_cause") {
        return None;
    }
    if f["hypotheses"]
        .as_array()
        .is_some_and(|a| a.iter().any(|x| x["stance"] == "for"))
    {
        return None;
    }
    let live: Vec<&Value> = hypotheses.iter().filter(|h| h["status"] != "refuted").collect();
    let named_re = regex::Regex::new(r#"^[\w.]+="(.*)"$"#).expect("regex");
    let mut subj: Vec<String> = vec![];
    for n in f["scope_check"]["named"].as_array().into_iter().flatten() {
        let n = py_str(n);
        let v = named_re
            .captures(&n)
            .map_or(n.clone(), |c| c.get(1).map_or("", |m| m.as_str()).to_string());
        if !v.is_empty() && !subj.contains(&v) {
            subj.push(v);
        }
    }
    if !subj.is_empty() {
        let text = live
            .iter()
            .map(|h| h["statement"].as_str().unwrap_or_default().to_lowercase())
            .collect::<Vec<_>>()
            .join(" ");
        if subj.iter().any(|v| text.contains(&v.to_lowercase())) {
            return None;
        }
    } else if !live.is_empty() {
        return None;
    }
    let who = if subj.is_empty() {
        "the episode".to_string()
    } else {
        subj.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
    };
    Some(format!(
        "{} records a special-cause change ({who}) and no open hypothesis names {}. Open a cause hypothesis for this \
         episode (hypothesis_create naming the concrete subject: {who}, a flag, a deploy, a load change), open at least \
         one competing cause, and test both with findings (stance for/against). A question-framing or decoy hypothesis \
         does not explain it.",
        py_str(&f["id"]),
        if subj.len() <= 1 { "it" } else { "them" }
    ))
}

/// The panels drawing `did` as their main dataset (open panels of the workspace, newest first).
pub fn panels_of(con: &Connection, _wid: &str, did: &str) -> Result<Vec<String>> {
    Ok(panels::list(con, false)?
        .into_iter()
        .filter(|p| p.datasets.first().map(String::as_str) == Some(did))
        .map(|p| p.id.into_string())
        .collect())
}

impl App {
    /// `WorkspaceService.finding_create` over a validated FindingIn (pydantic's dump).
    pub fn finding_create(&self, wid: &str, data: Value, actor: &str) -> Result<Value> {
        self.ws_tx(wid, |tx: &Tx<'_>| self.finding_create_in(tx, wid, data, actor))
    }

    /// `finding_create` inside the caller's transaction (catalog_scan files its findings so).
    pub fn finding_create_in(&self, tx: &Tx<'_>, wid: &str, mut data: Value, actor: &str) -> Result<Value> {
        {
            let con: &Connection = tx;
            refuse_in_charts(con, wid, "a finding")?;
            for r in data["evidence"].as_array().cloned().unwrap_or_default() {
                match r["kind"].as_str() {
                    Some("panel") => {
                        let pid = py_str(&r["panel"]);
                        // R4: a finding cites panels of its own workspace
                        crate::scope::require_local(self, con, wid, &pid, "panel")?;
                        for did in panels::get(con, &pid)?.datasets {
                            if let Some(why) = evidence_problem(&dataset_store::meta(self, &did)?, None) {
                                return Err(AppError::invalid(format!("panel {pid} is not evidence: {why}")));
                            }
                        }
                    }
                    Some("statistic") => {
                        let did = py_str(&r["dataset"]);
                        if !exists(self, &did)? {
                            return Err(AppError::not_found(format!("dataset {did} not found")));
                        }
                        let meta = dataset_store::meta(self, &did)?;
                        let why = match evidence_problem(&meta, Some(&r)) {
                            Some(w) => Some(w),
                            None => self.table_evidence_problem(&meta, &r)?,
                        };
                        if let Some(why) = why {
                            return Err(AppError::invalid(format!(
                                "statistic {} is not evidence: {why}",
                                py_repr(&r["name"])
                            )));
                        }
                    }
                    Some("annotation") => {
                        objects::get(con, "annotation", &py_str(&r["annotation"]))?;
                    }
                    Some("citation") => check_citation(self, wid, &r)?,
                    Some("claim") => {
                        let (src, m) = (py_str(&r["source"]), py_str(&r["metric"]));
                        if !tn_catalog::store::has_metric(con, &src, &m)? {
                            return Err(AppError::not_found(format!(
                                "no catalog entry for {} on {}",
                                repr_str(&m),
                                repr_str(&src)
                            )));
                        }
                    }
                    _ => {}
                }
            }
            let ev_metas: Vec<DatasetMeta> = evidence_datasets(con, &data)?
                .iter()
                .map(|d| dataset_store::meta(self, d))
                .collect::<Result<_>>()?;
            if let Some(why) = table_scope_problem(data["scope"]["source"].as_str().unwrap_or_default(), &ev_metas) {
                return Err(AppError::invalid(why));
            }
            check_claim_coverage(self, con, &mut data)?;
            let mut scope_check = Value::Null;
            let mut source_flags: Vec<Value> = vec![];
            if actor != "system" {
                scope_check = claim_scope_check(self, con, &data)?.unwrap_or(Value::Null);
                let ev = data["evidence"].as_array().cloned().unwrap_or_default();
                let mut failed: Option<AppError> = None;
                let mut lookup = |st: &Value| -> Option<BTreeSet<String>> {
                    let got = statistic_sources(
                        self,
                        &py_str(&st["dataset"]),
                        &py_str(&st["name"]),
                        st.get("method").and_then(Value::as_str).unwrap_or(""),
                        st["value"].as_f64().unwrap_or(f64::NAN),
                    );
                    match got {
                        Ok(v) => v,
                        Err(e) => {
                            failed.get_or_insert(e);
                            None
                        }
                    }
                };
                let derived = ed::derive_sources(&ev, &mut lookup);
                if let Some(e) = failed {
                    return Err(e);
                }
                let (ev, flags) = derived.map_err(AppError::invalid)?;
                data["evidence"] = Value::Array(ev);
                source_flags = flags;
            }
            for link in data["hypotheses"].as_array().cloned().unwrap_or_default() {
                let h = py_str(&link["id"]);
                crate::scope::require_local(self, con, wid, &h, "hypothesis")?;
                objects::get(con, "hypothesis", &h)?;
            }
            if let Some(p) = data["answers_panel"].as_str() {
                crate::scope::require_local(self, con, wid, p, "panel")?;
                panels::get(con, p)?;
            }
            let flags = evidence_flags(self, con, data["evidence"].as_array().map(Vec::as_slice).unwrap_or(&[]))?;
            let id = self.mint(tn_model::ids::Kind::Finding);
            let mut f = data.as_object().cloned().unwrap_or_default();
            f.insert("id".into(), json!(id));
            f.insert("author".into(), json!(actor));
            f.insert("created_at_ms".into(), json!(self.now_ms()));
            f.insert("verdict".into(), Value::Null);
            f.insert("verdict_comment".into(), Value::Null);
            f.insert("evidence_flags".into(), json!(flags));
            f.insert("scope_check".into(), scope_check);
            f.insert("source_flags".into(), json!(source_flags));
            let f = Value::Object(f);
            objects::insert(con, "finding", &f, data["answers_panel"].as_str())?;
            for link in data["hypotheses"].as_array().cloned().unwrap_or_default() {
                link_evidence(self, con, wid, &py_str(&link["id"]), &id, &py_str(&link["stance"]))?;
            }
            for r in data["evidence"].as_array().cloned().unwrap_or_default() {
                if r["kind"] == "citation" {
                    // section 9: the citing workspace records it, so a delete of the cited one
                    // names this finding in its confirm prompt
                    con.execute(
                        "INSERT OR IGNORE INTO external_refs (workspace, id, by) VALUES (?1, ?2, ?3)",
                        rusqlite::params![py_str(&r["workspace_id"]), py_str(&r["id"]), id],
                    )?;
                    continue;
                }
                let cited = match r["kind"].as_str() {
                    Some("panel") => py_str(&r["panel"]),
                    Some("statistic") => py_str(&r["dataset"]),
                    _ => continue,
                };
                evidence::graph_link(self, con, wid, &cited, &id, "supports", Some("evidence"), None, None)?;
            }
            let mut payload = Map::new();
            payload.insert("claim".into(), f["claim"].clone());
            payload.insert("hypotheses".into(), f["hypotheses"].clone());
            payload.insert("answers_panel".into(), f["answers_panel"].clone());
            if f["evidence_flags"].as_array().is_some_and(|a| !a.is_empty()) {
                payload.insert("evidence_flags".into(), f["evidence_flags"].clone());
            }
            if !f["scope_check"].is_null() && f["scope_check"]["status"] != "covered" {
                payload.insert("scope".into(), f["scope_check"].clone());
            }
            self.log
                .append(tx, actor, "finding.created", Some(&id), Value::Object(payload))?;
            if let Some(p) = data["answers_panel"].as_str() {
                set_answered(self, con, wid, p, &id)?;
                self.log
                    .append(tx, actor, "panel.answered", Some(p), json!({"finding": id}))?;
            }
            Ok(f)
        }
    }

    /// `tables.evidence_problem` for a table dataset (other representations: None).
    fn table_evidence_problem(&self, meta: &DatasetMeta, _statistic: &Value) -> Result<Option<String>> {
        if meta.representation != "table" {
            return Ok(None);
        }
        Err(AppError::NotPorted(
            "finding_create citing a table dataset's cells is not yet ported to the Rust daemon".into(),
        ))
    }

    /// `WorkspaceService.finding_verdict`.
    pub fn finding_verdict(
        &self,
        wid: &str,
        id: &str,
        verdict: &str,
        actor: &str,
        comment: Option<&str>,
    ) -> Result<Value> {
        self.ws_tx(wid, |tx| {
            let mut f = objects::get(tx, "finding", id)?;
            f["verdict"] = json!(verdict);
            f["verdict_comment"] = json!(comment);
            objects::update(tx, id, &f)?;
            self.log.append(
                tx,
                actor,
                "finding.verdict",
                Some(id),
                json!({"verdict": verdict, "comment": comment, "claim": f["claim"]}),
            )?;
            Ok(f)
        })
    }

    /// `WorkspaceService.hypothesis_link_finding`: add `stance` towards the hypothesis to an
    /// existing finding (refused when it takes the opposite one; the same link is a no-op).
    pub fn hypothesis_link_finding(
        &self,
        wid: &str,
        hypothesis: &str,
        finding: &str,
        stance: &str,
        actor: &str,
    ) -> Result<Value> {
        self.ws_tx(wid, |tx| {
            let con: &Connection = tx;
            // R4: the finding linked is in the hypothesis's workspace
            crate::scope::require_local(self, con, wid, finding, "finding")?;
            let mut f = objects::get(con, "finding", finding)?;
            objects::get(con, "hypothesis", hypothesis)?;
            let current = f["hypotheses"]
                .as_array()
                .and_then(|a| a.iter().find(|x| x["id"] == hypothesis))
                .map(|x| py_str(&x["stance"]));
            if current.as_deref() != Some(stance) {
                if let Some(cur) = current {
                    return Err(AppError::invalid(format!(
                        "{finding} is already {cur} {hypothesis}: a finding cannot be both for and against the same \
                         hypothesis"
                    )));
                }
                link_evidence(self, con, wid, hypothesis, finding, stance)?;
                if let Some(a) = f["hypotheses"].as_array_mut() {
                    a.push(json!({"id": hypothesis, "stance": stance}));
                }
                objects::update(con, finding, &f)?;
                self.log.append(
                    tx,
                    actor,
                    "hypothesis.finding_linked",
                    Some(hypothesis),
                    json!({"finding": finding, "stance": stance}),
                )?;
            }
            objects::with_evidence(con, objects::get(con, "hypothesis", hypothesis)?)
        })
    }

    /// `WorkspaceService.citable_statistics(f)`: (labelled op statistics of the datasets f's
    /// panels and annotations draw, a hint to cite them).
    pub fn finding_citable(&self, wid: &str, f: &Value) -> Result<(Vec<Value>, Option<String>)> {
        let mut dids: Vec<String> = vec![];
        self.ws(wid, |con| {
            for r in f["evidence"].as_array().into_iter().flatten() {
                let pid = match r["kind"].as_str() {
                    Some("panel") => Some(py_str(&r["panel"])),
                    Some("annotation") => objects::get(con, "annotation", &py_str(&r["annotation"]))
                        .ok()
                        .and_then(|a| a["panel"].as_str().map(String::from)),
                    _ => None,
                };
                let Some(pid) = pid else { continue };
                if let Ok(p) = panels::get(con, &pid) {
                    dids.extend(p.datasets);
                }
            }
            Ok(())
        })?;
        let mut uniq: Vec<String> = vec![];
        for d in dids {
            if !uniq.contains(&d) {
                uniq.push(d);
            }
        }
        let stats = ed::citable_statistics(
            &labelled_statistics(self, &uniq)?,
            f["evidence"].as_array().map(Vec::as_slice).unwrap_or(&[]),
            ed::MAX_CITABLE,
        );
        if stats.is_empty() {
            return Ok((vec![], None));
        }
        let undetermined = sources(f).iter().any(|s| s == "undetermined");
        let hint = ed::citable_hint(&stats, undetermined);
        Ok((stats, Some(hint)))
    }

    /// `WorkspaceService.hypothesis_subjects`: concrete subjects a statement (and its scope's
    /// selector) names.
    pub fn hypothesis_subjects(
        &self,
        con: &Connection,
        statement: &str,
        selector: Option<&str>,
    ) -> Result<Vec<String>> {
        let metas = list_metas(self)?;
        let by_dataset = series_labels_by_dataset(self)?;
        let series: Vec<(String, Vec<Map<String, Value>>)> = by_dataset.into_iter().collect();
        let exprs: Vec<(String, Option<String>)> = metas
            .iter()
            .filter(|m| readable(m))
            .map(|m| (m.id.clone(), Some(m.expr.clone())))
            .collect();
        let known = ed::known_entities(&series, &exprs);
        let mut metrics = BTreeSet::new();
        for m in &metas {
            if m.expr.is_empty() || is_code_expr(&m.expr) {
                continue;
            }
            for x in claim_scope::read_selector(&m.expr).matchers.unwrap_or_default() {
                if x.label == "__name__" && x.op == "=" {
                    metrics.insert(x.value);
                }
            }
        }
        let mut srcs: Vec<String> = vec![];
        for m in &metas {
            if !srcs.contains(&m.source) {
                srcs.push(m.source.clone());
            }
        }
        let is_metric = |t: &str| {
            srcs.iter()
                .any(|s| tn_catalog::store::has_metric(con, s, t).unwrap_or(false))
        };
        Ok(ed::subjects(statement, &known, &metrics, &is_metric, selector))
    }

    /// Findings the user rejected.
    pub fn rejected_findings(&self, con: &Connection, _wid: &str) -> Result<BTreeSet<String>> {
        Ok(objects::list(con, "finding", true)?
            .iter()
            .filter(|f| f["verdict"] == "rejected")
            .filter_map(|f| f["id"].as_str().map(String::from))
            .collect())
    }
}

/// Look up an object kind by id without failing (for read paths).
pub fn find(con: &Connection, kind: &str, id: &str) -> Result<Option<Value>> {
    Ok(con
        .query_row(
            "SELECT data FROM objects WHERE id = ?1 AND kind = ?2",
            params![id, kind],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|s| serde_json::from_str(&s).ok()))
}
