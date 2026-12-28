//! show_binding (port of `core/binding_ops.py` `BindingOps.show`, bead czt.3): a bound USE / RED
//! / Little's law metric set as one panel group, plus the group's close, reopen and reframe
//! (`WorkspaceService.group_create` / `close_group` / `reopen_group`,
//! `TelemetryService.reframe_group`).
//!
//! Each role is fetched through the ordinary query / query_distribution paths (concurrently, as
//! Python's `asyncio.gather`) and drawn with `show`, in the form `binding_view` plans for it, over
//! one shared time range and step. A role with no signal becomes a gap card naming the
//! instrumentation that would fill it. Little's law's model panel is check_littles_law's, a
//! compute call: with no compute attached (TN_COMPUTE=off) it is an error card, as Python draws
//! it; with compute on, check_littles_law runs over the group's window, by its join_on, and its
//! concurrency dataset is drawn with the littles mark as the group's check role.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures::future::join_all;
use serde_json::{Map, Value, json};
use tn_catalog::binding_suggest::{find_suggestion, role_candidates};
use tn_catalog::relation_store as rs;
use tn_catalog::relations::{binding_roles, suggestion as instrument_hint};
use tn_charts::spec::{GroupRef, LINE_SERIES_BUDGET};
use tn_charts::yview::value_stats;
use tn_model::dataset::DatasetMeta;
use tn_model::outcome::{candidate_labels, classify};
use tn_model::pyjson::{py_str, repr_str, truthy};
use tn_model::pytext::re_escape;
use tn_model::time::{TimeRange, format_duration, parse_duration, parse_time};

use crate::app::App;
use crate::binding_verdict::{littles_args, role_error};
use crate::binding_view::{
    DIST_FACETS_MAX, Hint, MetricInfo, PlanCtx, RATIO_LEVEL, RATIO_METHOD, RolePlan, error_ratio, natural_bound,
    plan_role, sel, split_matcher,
};
use crate::dataset_store;
use crate::error::{AppError, Result};
use crate::littles::check_littles_law;
use crate::objects;
use crate::query::{DIST_TARGET_COLUMNS, DistributionArgs, QueryArgs, auto_step};
use crate::show::{self, ShowArgs, ShowError};

/// `littles_ops.NOT_POSSIBLE`
pub const NOT_POSSIBLE: &str = "Little's law cannot be checked without a concurrency (in-flight) signal: L must be \
measured, never derived from lambda x W (that would make the check circular)";

/// What `show_binding` is asked to draw.
#[derive(Clone, Debug)]
pub struct BindingArgs {
    /// the call's workspace (the group is drawn there)
    pub wid: String,
    pub source: String,
    pub kind: Option<String>,
    pub key: Option<String>,
    pub suggestion: Option<String>,
    pub start: String,
    pub end: String,
    pub step: String,
    /// in the order given (stored so on the group)
    pub matchers: Vec<(String, String)>,
    pub error_matcher: Option<String>,
    pub actor: String,
    pub reframed_from: Option<String>,
}

/// The binding to draw: a binding_suggest proposal or a confirmed binding.
#[derive(Clone, Debug)]
pub(crate) struct Resolved {
    pub(crate) kind: String,
    pub(crate) key: String,
    pub(crate) roles: Vec<(String, Option<String>)>,
    pub(crate) join_on: Vec<String>,
    hints: HashMap<String, Hint>,
    /// role -> {name, type, labels, why, gap?, where?}
    pub(crate) unfilled: HashMap<String, Map<String, Value>>,
    pub(crate) basis: String,
    origin: Option<String>,
    pub(crate) suggestion: Option<String>,
    native: HashSet<String>,
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(String::from))
        .collect()
}

fn hint_of(d: &Value) -> Hint {
    Hint {
        form: d["form"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| py_str(&d["form"])),
        expr: d.get("expr").and_then(Value::as_str).map(String::from),
    }
}

pub(crate) fn resolve(
    app: &App,
    source: &str,
    kind: Option<&str>,
    key: Option<&str>,
    suggestion: Option<&str>,
) -> Result<Resolved> {
    if let Some(sid) = suggestion.filter(|s| !s.is_empty()) {
        return from_suggestion(app, source, key, sid);
    }
    let (Some(kind), Some(key)) = (kind.filter(|k| !k.is_empty()), key.filter(|k| !k.is_empty())) else {
        return Err(AppError::invalid(
            "show_binding needs kind and key of a confirmed binding, or a suggestion id (binding_suggest)",
        ));
    };
    from_binding(app, source, kind, key)
}

fn from_suggestion(app: &App, source: &str, key: Option<&str>, sid: &str) -> Result<Resolved> {
    let res = app.binding_suggest(source, None, key, 1000, "catalog")?;
    let s = find_suggestion(&res, sid)?;
    let detail = s["detail"].as_object().cloned().unwrap_or_default();
    let roles = s["roles"]
        .as_object()
        .map(|o| {
            o.iter()
                .map(|(r, m)| (r.clone(), m.as_str().map(String::from)))
                .collect()
        })
        .unwrap_or_default();
    let unfilled = s["unfilled"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|u| {
            (
                py_str(&u["role"]),
                u["suggest_instrumentation"].as_object().cloned().unwrap_or_default(),
            )
        })
        .collect();
    Ok(Resolved {
        kind: py_str(&s["kind"]),
        key: py_str(&s["key"]),
        roles,
        join_on: strings(&s["join_on"]),
        hints: detail.iter().map(|(r, d)| (r.clone(), hint_of(d))).collect(),
        unfilled,
        basis: "suggestion".into(),
        origin: None,
        suggestion: s["id"].as_str().map(String::from),
        native: detail
            .values()
            .filter(|d| d.get("histogram").and_then(Value::as_str) == Some("native"))
            .map(|d| py_str(&d["metric"]))
            .collect(),
    })
}

fn from_binding(app: &App, source: &str, kind: &str, key: &str) -> Result<Resolved> {
    let found: Vec<_> = app
        .global(|con| Ok(rs::bindings(con, "catalog", source, Some(kind), Some(key), false)?))?
        .into_iter()
        .filter(|b| !b.winner.retracted)
        .collect();
    let Some(first) = found.first() else {
        let have: Vec<String> = app
            .global(|con| Ok(rs::bindings(con, "catalog", source, None, None, false)?))?
            .iter()
            .map(|b| format!("{}:{}", b.kind, b.key))
            .collect();
        let bound = if have.is_empty() {
            String::new()
        } else {
            format!("; bound: {}", have.join(", "))
        };
        return Err(AppError::not_found(format!(
            "no confirmed {kind} binding for {} on {}{bound}. Use binding_suggest and pass its id as `suggestion`, or \
             confirm one first.",
            repr_str(key),
            repr_str(source)
        )));
    };
    let w = first.winner.clone();
    let (hints, native, ranked) = hints_for(app, source, kind, &w.roles)?;
    let gaps = app.global(|con| Ok(rs::binding_gaps(con, "catalog", source, kind, key)?))?;
    let mut unfilled = HashMap::new();
    for (role, metric) in &w.roles {
        if metric.is_some() {
            continue;
        }
        let Some(h) = instrument_hint(kind, role) else {
            continue;
        };
        let mut u = Map::new();
        u.insert("name".into(), json!(h.metric_name(key)));
        u.insert("type".into(), json!(h.r#type));
        u.insert("labels".into(), json!(h.labels));
        u.insert("why".into(), json!(h.why));
        u.insert("gap".into(), json!(gaps.get(role)));
        u.insert("where".into(), json!(where_for(&ranked, role, key)));
        unfilled.insert(role.clone(), u);
    }
    Ok(Resolved {
        kind: kind.into(),
        key: key.into(),
        roles: w.roles.clone(),
        join_on: w.join_on.clone(),
        hints,
        unfilled,
        basis: "binding".into(),
        origin: Some(w.origin.clone()),
        suggestion: None,
        native,
    })
}

type Hints = (HashMap<String, Hint>, HashSet<String>, Vec<Value>);

/// Forms and expr hints for a confirmed binding's metrics, from the suggestions that propose the
/// same metrics (most roles in common first); the ranked suggestions are returned so an unfilled
/// role can reuse one's `where`.
fn hints_for(app: &App, source: &str, kind: &str, roles: &[(String, Option<String>)]) -> Result<Hints> {
    let sugg = match app.binding_suggest(source, Some(kind), None, 1000, "catalog") {
        Ok(r) => r["suggestions"].as_array().cloned().unwrap_or_default(),
        Err(AppError::Invalid(_)) => return Ok((HashMap::new(), HashSet::new(), vec![])),
        Err(e) => return Err(e),
    };
    let proposes = |s: &Value, r: &str, m: &str| role_candidates(s, r).iter().any(|c| c["metric"].as_str() == Some(m));
    let overlap = |s: &Value| -> usize {
        roles
            .iter()
            .filter(|(r, m)| m.as_deref().is_some_and(|m| proposes(s, r, m)))
            .count()
    };
    let mut ranked = sugg;
    ranked.sort_by_key(|s| std::cmp::Reverse(overlap(s)));
    let mut hints: HashMap<String, Hint> = HashMap::new();
    let mut native = HashSet::new();
    for s in &ranked {
        for (role, metric) in roles {
            let Some(metric) = metric else {
                continue;
            };
            if hints.contains_key(role) {
                continue;
            }
            if let Some(c) = role_candidates(s, role)
                .into_iter()
                .find(|c| c["metric"].as_str() == Some(metric))
            {
                hints.insert(role.clone(), hint_of(&c));
                if c.get("histogram").and_then(Value::as_str) == Some("native") {
                    native.insert(metric.clone());
                }
            }
        }
    }
    Ok((hints, native, ranked))
}

fn where_for(ranked: &[Value], role: &str, key: &str) -> String {
    ranked
        .iter()
        .flat_map(|s| s["unfilled"].as_array().cloned().unwrap_or_default())
        .find(|u| u["role"].as_str() == Some(role))
        .map(|u| py_str(&u["suggest_instrumentation"]["where"]))
        .unwrap_or_else(|| format!("the {key} entity"))
}

/// `LittlesOps.native_histogram` (no refusal): a native histogram has no _bucket/_sum/_count.
fn native_histogram(app: &App, source: &str, base: &str) -> Result<bool> {
    if app.catalog_has_metric(source, base)? {
        let entry = app.catalog_entry(source, base)?;
        if let Some(h) = entry.fields.get("histogram_family") {
            let members = strings(&h.value);
            if truthy(Some(&h.value)) && !members.is_empty() {
                return Ok(!members.iter().any(|m| m.ends_with("_bucket")));
            }
        }
    }
    if app.catalog_names(source, None, 1)?.is_empty() {
        return Ok(false); // nothing known: classic; the queries come back empty if wrong
    }
    let has = |m: &str| app.catalog_has_metric(source, m);
    if has(&format!("{base}_sum"))? && has(&format!("{base}_count"))? {
        return Ok(false);
    }
    Ok(has(base)? && app.catalog_facts(source, base)?.r#type.as_deref() == Some("histogram"))
}

fn info(app: &App, source: &str, metric: &str, native: &HashSet<String>) -> Result<MetricInfo> {
    let bounded = !app.catalog_bounded_by(source, metric)?.is_empty();
    let mtype = app.catalog_facts(source, metric)?.r#type;
    let is_native =
        native.contains(metric) || (mtype.as_deref() == Some("histogram") && native_histogram(app, source, metric)?);
    Ok(MetricInfo {
        name: metric.into(),
        r#type: mtype,
        native: is_native,
        bounded,
    })
}

pub(crate) type Plans = (Vec<(String, MetricInfo)>, Vec<RolePlan>);

/// Each filled role's metric facts and drawing plan.
pub(crate) fn plans(
    app: &App,
    source: &str,
    b: &Resolved,
    mt: &[(String, String)],
    error_matcher: Option<&str>,
) -> Result<Plans> {
    let names = app.catalog_names(source, None, 100_000)?;
    let mut infos: Vec<(String, MetricInfo)> = vec![];
    for (role, m) in &b.roles {
        if let Some(m) = m {
            infos.push((role.clone(), info(app, source, m, &b.native)?));
        }
    }
    let rate_role = match b.kind.as_str() {
        "RED" => Some("rate"),
        "littles_law" => Some("arrival_rate"),
        _ => None,
    };
    let rate_metric = rate_role.and_then(|r| infos.iter().find(|(x, _)| x == r).map(|(_, i)| i.clone()));
    let mut out = vec![];
    for (role, i) in &infos {
        let cx = PlanCtx {
            key: &b.key,
            join_on: &b.join_on,
            matchers: mt,
            hint: b.hints.get(role),
            rate_metric: rate_metric.as_ref(),
            error_matcher,
            names: &names,
        };
        out.push(plan_role(&b.kind, role, i, &cx)?);
    }
    Ok((infos, out))
}

/// A generic-scope RED errors role whose label_split hint names no status label: probe the
/// metric's own label values for one that classifies into failure values (as split_outcome
/// does). None when no candidate label's values classify.
async fn probe_error_matcher(
    app: &Arc<App>,
    source: &str,
    b: &Resolved,
    mt: &[(String, String)],
    rng: TimeRange,
) -> Result<Option<String>> {
    if b.kind != "RED" {
        return Ok(None);
    }
    let Some(metric) = b.roles.iter().find(|(r, _)| r == "errors").and_then(|(_, m)| m.clone()) else {
        return Ok(None);
    };
    let Some(hint) = b.hints.get("errors").filter(|h| h.form == "label_split") else {
        return Ok(None);
    };
    match split_matcher(Some(hint)) {
        Some(m) if !m.is_empty() && m.contains('<') => {}
        _ => return Ok(None), // a named status label: already resolved, nothing to probe
    }
    let src = app.source(source)?;
    let cands = candidate_labels(&src.discover().await?.label_names);
    if cands.is_empty() {
        return Ok(None);
    }
    let step_ms = (rng.end_ms - rng.start_ms).max(src.resolution_ms());
    let selector = sel(&metric, mt, None)?;
    for label in &cands {
        let Ok(result) = src
            .fetch(&format!("sum by ({label}) ({selector})"), rng, step_ms, None)
            .await
        else {
            continue;
        };
        let values: Vec<String> = show::series_labels(&result.series)
            .into_iter()
            .filter_map(|(_, lb)| lb.get(label).filter(|v| truthy(Some(v))).map(py_str))
            .collect();
        if values.is_empty() {
            continue;
        }
        let outcomes = classify(label, &values);
        if !outcomes.failure.is_empty() {
            let alts: Vec<String> = outcomes.failure.iter().map(|v| re_escape(v)).collect();
            return Ok(Some(format!("{label}=~\"{}\"", alts.join("|"))));
        }
    }
    Ok(None)
}

/// One step for every role of a group.
pub(crate) fn grid_step(rng: TimeRange, step: &str, res_ms: i64, plans: &[RolePlan]) -> Result<i64> {
    let dist = plans.iter().any(|p| p.form == "distribution");
    if step != "auto" {
        let s = parse_duration(step)?;
        if s <= 0 {
            return Err(AppError::invalid(format!(
                "step must be positive, got {}",
                repr_str(step)
            )));
        }
        return Ok(s);
    }
    let line = auto_step(rng, res_ms, 600);
    // one step for every role so the panels line up: the distribution's (coarser) when there is
    // one, since increase() per column needs two scrapes
    Ok(if dist {
        line.max(auto_step(rng, 2 * res_ms, DIST_TARGET_COLUMNS))
    } else {
        line
    })
}

/// One role of a panel group (`GroupRole`), dumped in the model's field order.
#[derive(Clone, Debug, Default)]
struct Role {
    role: String,
    metric: Option<String>,
    panel: Option<String>,
    form: Option<String>,
    view: String,
    members: Option<i64>,
    notes: Vec<String>,
    suggestion: Option<Value>,
    why: Option<String>,
    r#where: Option<String>,
    gap: Option<String>,
    error: Option<String>,
}

impl Role {
    fn base(p: &RolePlan) -> Role {
        Role {
            role: p.role.clone(),
            metric: Some(p.metric.clone()),
            form: Some(p.form.clone()),
            ..Default::default()
        }
    }

    fn error(p: &RolePlan, error: String, notes: Vec<String>) -> Role {
        Role {
            view: "error".into(),
            error: Some(error),
            notes,
            ..Role::base(p)
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "role": self.role, "metric": self.metric, "panel": self.panel, "form": self.form,
            "view": self.view, "members": self.members, "notes": self.notes,
            "suggestion": self.suggestion, "why": self.why, "where": self.r#where, "gap": self.gap,
            "error": self.error, "verdict": null,
        })
    }
}

fn text_of(u: &Map<String, Value>, k: &str) -> Option<String> {
    u.get(k).filter(|v| truthy(Some(v))).map(py_str)
}

/// An unfilled role: the instrumentation that would fill it (and its gap, if one is open).
fn gap_role(b: &Resolved, role: &str) -> Role {
    let u = b.unfilled.get(role).cloned().unwrap_or_default();
    let h = instrument_hint(&b.kind, role);
    let labels = match u.get("labels").filter(|l| truthy(Some(l))) {
        Some(l) => l.clone(),
        None => json!(h.map(|h| h.labels.to_vec()).unwrap_or_default()),
    };
    Role {
        role: role.into(),
        view: "gap".into(),
        suggestion: Some(json!({
            "name": text_of(&u, "name").or_else(|| h.map(|h| h.metric_name(&b.key))),
            "type": text_of(&u, "type").or_else(|| h.map(|h| h.r#type.to_string())),
            "labels": labels,
        })),
        why: text_of(&u, "why").or_else(|| h.map(|h| h.why.to_string())),
        gap: u.get("gap").and_then(Value::as_str).map(String::from),
        r#where: Some(text_of(&u, "where").unwrap_or_else(|| format!("the {} entity", b.key))),
        ..Default::default()
    }
}

/// Python's exception type name of an error a role catches as a crash.
fn type_name(e: &AppError) -> &'static str {
    match e {
        AppError::NotFound(_) => "NotFound",
        AppError::Invalid(_) => "ValueError",
        AppError::Tool(_) => "ToolError",
        AppError::WrongWorkspace { .. } => "WrongWorkspace",
        AppError::Source(_) => "SourceError",
        AppError::ComputeUnavailable { .. } => "ComputeUnavailable",
        AppError::NotPorted(_) | AppError::Internal(_) => "Exception",
    }
}

/// `role_crash`: a role failed with something no role anticipates (a bug).
pub(crate) fn role_crash(role: &str, e: &AppError, doing: &str) -> String {
    let m = e.message();
    format!(
        "internal error {doing} the {role} role: {}: {} (a telemetry-nerd bug, not your arguments; the other roles \
         are unaffected; query this role's metric directly meanwhile)",
        type_name(e),
        if m.is_empty() { "(no message)" } else { m }
    )
}

/// What one role's fetch gives: its dataset, members (distributions) and notes.
pub(crate) struct Got {
    pub(crate) dataset: String,
    members: Option<i64>,
    notes: Vec<String>,
}

fn when(rng: TimeRange, step_ms: i64, source: &str, actor: &str, expr: &str) -> QueryArgs {
    let mut q = QueryArgs::new(expr);
    q.start = Some(rng.start_ms.to_string());
    q.end = Some(rng.end_ms.to_string());
    q.step = format_duration(step_ms);
    q.source = source.into();
    q.actor = actor.into();
    q
}

async fn query_ds(app: &Arc<App>, wid: &str, q: QueryArgs) -> Result<String> {
    Ok(py_str(&crate::query::query(app, wid, q).await?["dataset"]))
}

#[allow(clippy::too_many_arguments)]
async fn distribution_ds(
    app: &Arc<App>,
    wid: &str,
    selector: &str,
    by: &[String],
    rng: TimeRange,
    step_ms: i64,
    source: &str,
    actor: &str,
) -> Result<String> {
    let out = crate::query::query_distribution(
        app,
        wid,
        DistributionArgs {
            selector: selector.into(),
            by: by.to_vec(),
            start: rng.start_ms.to_string(),
            end: rng.end_ms.to_string(),
            step: format_duration(step_ms),
            source: source.into(),
            actor: actor.into(),
        },
    )
    .await?;
    Ok(py_str(&out["dataset"]))
}

/// One role's dataset, as planned, over the group's window and step.
pub(crate) async fn fetch(
    app: &Arc<App>,
    wid: &str,
    source: &str,
    p: &RolePlan,
    rng: TimeRange,
    step_ms: i64,
    actor: &str,
) -> Result<Got> {
    if let Some(u) = &p.unresolved {
        return Err(AppError::invalid(u.clone()));
    }
    if p.form == "distribution" {
        let selector = p.selector.clone().unwrap_or_default();
        let mut ds = distribution_ds(app, wid, &selector, &p.by, rng, step_ms, source, actor).await?;
        let d = ds.clone();
        let n = app.blocking(move |app| dataset_store::series_count(app, &d)).await?;
        let mut notes = vec![];
        if !p.by.is_empty() && n > DIST_FACETS_MAX {
            ds = distribution_ds(app, wid, &selector, &[], rng, step_ms, source, actor).await?;
            notes.push(format!(
                "{n} members merged into one distribution (histograms merge exactly); per member: \
                 query_distribution(by={})",
                tn_model::pyjson::py_repr(&json!(p.by))
            ));
        }
        return Ok(Got {
            dataset: ds,
            members: Some(n),
            notes,
        });
    }
    if p.form == "error_ratio" {
        let (num, den) = (p.num.clone().unwrap_or_default(), p.den.clone().unwrap_or_default());
        let (n, d) = futures::join!(
            query_ds(app, wid, when(rng, step_ms, source, actor, &num)),
            query_ds(app, wid, when(rng, step_ms, source, actor, &den)),
        );
        let (n, d) = (n?, d?);
        let (wid, actor) = (wid.to_string(), actor.to_string());
        return app
            .blocking(move |app| {
                let (nm, nr) = dataset_store::get(app, &n)?;
                let (dm, dr) = dataset_store::get(app, &d)?;
                let (rows, series, notes) = error_ratio(&nr, &dr, dm.step_ms);
                let id = put_ratio(app, &nm, &dm, &rows, &series)?;
                let expr = format!("({}) / ({})", nm.expr, dm.expr);
                app.ws_tx(&wid, |tx| {
                    app.log
                        .append(tx, &actor, "dataset.created", Some(&id), json!({"expr": expr}))?;
                    Ok(())
                })?;
                Ok(Got {
                    dataset: id,
                    members: None,
                    notes,
                })
            })
            .await;
    }
    let ds = query_ds(
        app,
        wid,
        when(rng, step_ms, source, actor, p.expr.as_deref().unwrap_or("")),
    )
    .await?;
    Ok(Got {
        dataset: ds,
        members: None,
        notes: vec![],
    })
}

/// `datasets.put` of an error ratio: lineage (producer, parents, unit) and a declared Wilson
/// interval stored as lo/hi.
fn put_ratio(
    app: &App,
    nm: &DatasetMeta,
    dm: &DatasetMeta,
    rows: &[crate::binding_view::RatioRow],
    series: &[tn_model::series::SeriesRow],
) -> Result<String> {
    let id = app.mint(tn_model::ids::Kind::Dataset);
    let rng = TimeRange::new(dm.start_ms, dm.end_ms)?;
    let mut meta = DatasetMeta::new(
        &id,
        &dm.source,
        &format!("({}) / ({})", nm.expr, dm.expr),
        rng,
        dm.step_ms,
        dm.resolution_ms,
    );
    meta.created_at_ms = app.now_ms();
    meta.query_language = dm.query_language.clone();
    meta.producer = Some(json!({
        "kind": "binding", "op": "error_ratio",
        "description": "errors / requests per step, Wilson interval",
    }));
    meta.parents = vec![nm.id.clone(), dm.id.clone()];
    meta.unit = Some("ratio".into());
    meta.uncertainty = Some(json!({"method": RATIO_METHOD, "level": RATIO_LEVEL, "kind": "confidence"}));
    app.duck.transaction(|con| {
        con.execute(
            "INSERT INTO datasets VALUES (?, ?)",
            duckdb::params![meta.id, tn_model::pyjson::dumps(&meta.to_json())],
        )?;
        {
            let mut ap = con.appender("dataset_rows")?;
            for r in rows {
                let b = &r.bucket;
                ap.append_row(duckdb::params![
                    meta.id,
                    b.ts_ms,
                    b.series_id,
                    b.avg,
                    b.min,
                    b.max,
                    b.count,
                    r.lo,
                    r.hi
                ])?;
            }
            ap.flush()?;
        }
        let mut st = con.prepare("INSERT OR IGNORE INTO series VALUES (?, ?)")?;
        for s in series {
            st.execute(duckdb::params![s.series_id, s.labels])?;
        }
        Ok::<_, AppError>(())
    })?;
    Ok(id)
}

/// `_utilization_bounds`: a utilization's natural axis 0..1 (or 0..100 in percent), when the
/// catalog/derivation rules do not decide it and the data agree with it.
fn utilization_bounds(app: &App, ds: &str, a: &mut ShowArgs) -> Result<()> {
    let (meta, result) = dataset_store::get(app, ds)?;
    if show::derived_bounds(app, &meta).is_some() {
        return Ok(());
    }
    let st = value_stats(&result.buckets, &meta.representation, meta.n_min);
    let (Some(lo), Some(hi)) = (st.lo, st.hi) else {
        return Ok(());
    };
    if let Some(bound) = natural_bound(lo, hi, &meta.expr) {
        a.bounds_lo = Some(0.0);
        a.bounds_hi = Some(bound);
        a.bounds_by = Some("the USE utilization role (a share of capacity)".into());
    }
    Ok(())
}

/// What `show` raised, as `_draw` treats it: (ValueError, LookupError, ChartRejected) are the
/// role's error; anything else is a crash the role shows; not ported fails the call.
fn draw_error(p: &RolePlan, e: ShowError, notes: Vec<String>) -> Result<Role> {
    match e {
        ShowError::Rejected(issues) => Ok(Role::error(p, ShowError::rejected_text(&issues), notes)),
        ShowError::App(e @ AppError::NotPorted(_)) => Err(e),
        ShowError::App(
            e @ (AppError::Invalid(_)
            | AppError::Tool(_)
            | AppError::WrongWorkspace { .. }
            | AppError::ComputeUnavailable { .. }),
        ) => Ok(Role::error(p, e.message().to_string(), notes)),
        ShowError::App(e) => Ok(Role::error(p, role_crash(&p.role, &e, "drawing"), notes)),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw(app: &App, wid: &str, gid: &str, p: &RolePlan, got: Result<Got>, actor: &str) -> Result<Role> {
    let got = match got {
        Ok(g) => g,
        Err(e @ AppError::NotPorted(_)) => return Err(e),
        Err(e) => {
            let err = match &e {
                AppError::Internal(_) => role_crash(&p.role, &e, "fetching"),
                _ => e.message().to_string(),
            };
            return Ok(Role::error(p, err, p.notes.clone()));
        }
    };
    let ds = got.dataset.clone();
    let mut notes: Vec<String> = p.notes.iter().chain(&got.notes).cloned().collect();
    let group = Some(GroupRef {
        id: gid.into(),
        role: p.role.clone(),
    });
    if p.form == "distribution" {
        let a = ShowArgs {
            mark: "auto".into(),
            ..Default::default()
        };
        return match show::show_in_group(app, wid, &ds, &p.question, actor, &a, false, None, group) {
            Ok(res) => Ok(Role {
                panel: Some(res.panel.id.into_string()),
                view: "heatmap".into(),
                members: got.members,
                notes,
                ..Role::base(p)
            }),
            Err(e) => draw_error(p, e, notes),
        };
    }
    let n = match dataset_store::series_count(app, &ds) {
        Ok(n) => n,
        Err(e) => return draw_error(p, ShowError::App(e), notes),
    };
    if n == 0 {
        let expr = dataset_store::meta(app, &ds)?.expr;
        return Ok(Role::error(
            p,
            format!("no data for {} in this window (expr: {expr})", p.metric),
            notes,
        ));
    }
    let fleet = n > LINE_SERIES_BUDGET as i64;
    let mut a = ShowArgs {
        unit: p.unit.clone(),
        mark: if fleet { "fleet" } else { "auto" }.into(),
        ..Default::default()
    };
    if let Some((lo, hi)) = p.bounds {
        a.bounds_lo = Some(lo);
        a.bounds_hi = Some(hi);
        a.bounds_by = Some("the RED errors role (a share of requests)".into());
    } else if p.form == "utilization"
        && let Err(e) = utilization_bounds(app, &ds, &mut a)
    {
        return draw_error(p, ShowError::App(e), notes);
    }
    let res = match show::show_in_group(app, wid, &ds, &p.question, actor, &a, true, None, group) {
        Ok(r) => r,
        Err(e) => return draw_error(p, e, notes),
    };
    if fleet {
        notes.push(format!("{n} members: drawn as a fleet (spread band, median, outliers)"));
    }
    Ok(Role {
        panel: Some(res.panel.id.into_string()),
        view: if fleet { "fleet" } else { "lines" }.into(),
        members: Some(n),
        notes,
        ..Role::base(p)
    })
}

fn group_json(b: &Resolved, a: &BindingArgs, id: &str, author: &str, now: i64, rng: TimeRange, step_ms: i64) -> Value {
    let matchers: Map<String, Value> = a.matchers.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    json!({
        "id": id, "kind": b.kind, "key": b.key, "source": a.source, "author": author,
        "created_at_ms": now, "start_ms": rng.start_ms, "end_ms": rng.end_ms, "step_ms": step_ms,
        "calendar_step": null, "basis": b.basis, "binding_origin": b.origin, "suggestion": b.suggestion,
        "join_on": b.join_on, "matchers": matchers, "error_matcher": a.error_matcher, "roles": [],
        "notes": [], "closed": false, "reframed_from": a.reframed_from, "verdict": null,
    })
}

/// `BindingOps._littles`: the model panel of a Little's law group, check_littles_law's L vs λ·W
/// over the group's window drawn with its own mark. The check is czt.2's; this only shows it.
/// An anticipated failure (ROLE_FAILURES) is the role's error, anything else a crash; not
/// ported fails the call.
fn littles_role(app: &App, wid: &str, gid: &str, key: &str, out: Result<Value>, actor: &str) -> Result<Role> {
    let base = || Role {
        role: "check".into(),
        form: Some("littles".into()),
        view: "error".into(),
        ..Default::default()
    };
    let failed = |e: AppError| -> Result<Role> {
        Ok(Role {
            error: Some(role_error("check", e, "drawing")?),
            ..base()
        })
    };
    let out = match out {
        Ok(o) => o,
        Err(e) => return failed(e),
    };
    let ds = py_str(&out["datasets"]["concurrency"]);
    let a = ShowArgs {
        mark: "littles".into(),
        ..Default::default()
    };
    let group = Some(GroupRef {
        id: gid.into(),
        role: "check".into(),
    });
    let question = format!("Is {key}'s L consistent with λ·W?");
    let res = match show::show_in_group(app, wid, &ds, &question, actor, &a, false, None, group) {
        Ok(r) => r,
        Err(ShowError::Rejected(issues)) => {
            return Ok(Role {
                error: Some(ShowError::rejected_text(&issues)),
                ..base()
            });
        }
        Err(ShowError::App(e)) => return failed(e),
    };
    Ok(Role {
        panel: Some(res.panel.id.into_string()),
        view: "model".into(),
        notes: vec![format!(
            "verdict: {} (check_littles_law, window {})",
            py_str(&out["verdict"]),
            py_str(&out["window"])
        )],
        ..base()
    })
}

/// `BindingOps.show`: the binding drawn as one panel group; the stored group (`model_dump`).
pub async fn show_binding(app: &Arc<App>, mut a: BindingArgs) -> Result<Value> {
    let wid = a.wid.clone();
    let (source, kind, key, sid) = (a.source.clone(), a.kind.clone(), a.key.clone(), a.suggestion.clone());
    let b = app
        .blocking(move |app| resolve(app, &source, kind.as_deref(), key.as_deref(), sid.as_deref()))
        .await?;
    let src = app.source(&a.source)?;
    let now = app.now_ms();
    let rng = TimeRange::new(parse_time(&a.start, now)?, parse_time(&a.end, now)?)?;
    let mt = a.matchers.clone();
    let mut probed = None;
    if a.error_matcher.is_none() {
        probed = probe_error_matcher(app, &a.source, &b, &mt, rng).await?;
        if probed.is_some() {
            a.error_matcher = probed.clone();
        }
    }
    let (source, b2, mt2, em) = (a.source.clone(), b.clone(), mt.clone(), a.error_matcher.clone());
    let (infos, mut plans) = app
        .blocking(move |app| plans(app, &source, &b2, &mt2, em.as_deref()))
        .await?;
    if probed.is_some()
        && let Some(ep) = plans.iter_mut().find(|p| p.role == "errors")
    {
        ep.notes.push(
            "status label found by probing the source's own values (candidate_labels/classify, as split_outcome \
             does), not read from a known semantic label"
                .into(),
        );
    }
    let roles_of = binding_roles(&b.kind).map(|r| r.to_vec()).unwrap_or_default();
    let has = |r: &str| infos.iter().any(|(x, _)| x == r);
    let littles_full = b.kind == "littles_law" && roles_of.iter().all(|r| has(r));
    let has_concurrency = has("concurrency");
    let step_ms = grid_step(rng, &a.step, src.resolution_ms(), &plans)?;
    let (b2, a2, wid2) = (b.clone(), a.clone(), wid.clone());
    let group = app
        .blocking(move |app| {
            app.ws_tx(&wid2, |tx| {
                let id = app.mint(tn_model::ids::Kind::Group);
                let g = group_json(&b2, &a2, &id, &a2.actor, app.now_ms(), rng, step_ms);
                objects::insert(tx, "panel_group", &g, None)?;
                app.log.append(
                    tx,
                    &a2.actor,
                    "panel_group.created",
                    Some(&id),
                    json!({"kind": b2.kind, "key": b2.key, "panels": []}),
                )?;
                Ok(g)
            })
        })
        .await?;
    let gid = py_str(&group["id"]);
    let fetched = join_all(
        plans
            .iter()
            .map(|p| fetch(app, &wid, &a.source, p, rng, step_ms, &a.actor)),
    )
    .await;
    // `_littles`: the model panel's check, run once every role's dataset is fetched (as Python
    // awaits it after the roles); drawn below, after the roles' panels
    let checked = if littles_full && !app.settings.compute_off {
        Some(match littles_args(&a.source, &b, &infos, &mt, rng, &a.actor) {
            Ok(la) => check_littles_law(app, &wid, la).await,
            Err(e) => Err(e),
        })
    } else {
        None
    };
    let (b2, a2, wid2, gid2) = (b.clone(), a.clone(), wid.clone(), gid.clone());
    app.blocking(move |app| {
        let mut by_role: HashMap<String, (RolePlan, Result<Got>)> = plans
            .into_iter()
            .zip(fetched)
            .map(|(p, g)| (p.role.clone(), (p, g)))
            .collect();
        let mut roles: Vec<Role> = vec![];
        for role in &roles_of {
            roles.push(match by_role.remove(*role) {
                Some((p, got)) => draw(app, &wid2, &gid2, &p, got, &a2.actor)?,
                None => gap_role(&b2, role),
            });
        }
        if let Some(out) = checked {
            roles.push(littles_role(app, &wid2, &gid2, &b2.key, out, &a2.actor)?);
        } else if littles_full {
            // check_littles_law needs a model: with no compute attached it refuses, and the
            // check role shows that refusal (ROLE_FAILURES)
            let e = AppError::compute_unavailable(&["check_littles_law"], "show the dataset with a plain mark");
            roles.push(Role {
                role: "check".into(),
                form: Some("littles".into()),
                view: "error".into(),
                error: Some(e.message().to_string()),
                ..Default::default()
            });
        } else if b2.kind == "littles_law" && !has_concurrency {
            // the check is not possible: say so where its panel would be, with the gauge to add
            let g = gap_role(&b2, "concurrency");
            let why = format!(
                "{NOT_POSSIBLE}; L is not estimated. Instrument: {}",
                g.why.clone().unwrap_or_else(|| "None".into())
            );
            roles.push(Role {
                role: "check".into(),
                form: Some("littles".into()),
                why: Some(why),
                ..g
            });
        }
        for r in roles.iter_mut() {
            let Some(pid) = r.panel.clone().filter(|_| r.view == "lines" || r.view == "fleet") else {
                continue;
            };
            match show::y_context(app, &wid, &pid, &a2.actor) {
                Ok(_) => {}
                Err(e @ AppError::NotPorted(_)) => return Err(e),
                Err(e) => {
                    let msg = role_crash(&r.role, &e, "setting the y axis context of");
                    r.notes.push(msg);
                }
            }
        }
        let notes: Vec<String> = if b2.join_on.is_empty() {
            vec![]
        } else {
            vec![format!(
                "join_on {}: label names are conventions",
                b2.join_on.join(", ")
            )]
        };
        let mut g = app.group_get(&wid, &gid2)?;
        g["roles"] = Value::Array(roles.iter().map(Role::to_json).collect());
        g["notes"] = json!(notes);
        let n = roles.len();
        app.ws_tx(&wid, |tx| {
            objects::update(tx, &gid2, &g)?;
            app.log
                .append(tx, &a2.actor, "panel_group.updated", Some(&gid2), json!({"roles": n}))?;
            Ok(())
        })?;
        Ok(g)
    })
    .await
}

/// The group's panels, in role order.
pub fn group_panels(g: &Value) -> Vec<String> {
    g["roles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r.get("panel").filter(|p| truthy(Some(p))).map(py_str))
        .collect()
}

impl App {
    pub fn group_get(&self, wid: &str, gid: &str) -> Result<Value> {
        self.ws(wid, |con| objects::get(con, "panel_group", gid))
    }

    /// `close_group`: the group and every panel in it (one action for the whole model view).
    pub fn close_group(&self, wid: &str, gid: &str, actor: &str) -> Result<Value> {
        self.ws_tx(wid, |tx| {
            let mut g = objects::get(tx, "panel_group", gid)?;
            for pid in group_panels(&g) {
                if !crate::panels::get(tx, &pid)?.closed {
                    crate::panels::set_closed(tx, &pid, true)?;
                    self.log
                        .append(tx, actor, "panel.closed", Some(&pid), json!({"group": gid}))?;
                }
            }
            g["closed"] = json!(true);
            objects::update(tx, gid, &g)?;
            self.log.append(tx, actor, "panel_group.closed", Some(gid), json!({}))?;
            Ok(g)
        })
    }

    /// `reopen_group`: undo close_group; an open group is left as is.
    pub fn reopen_group(&self, wid: &str, gid: &str, actor: &str) -> Result<Value> {
        self.ws_tx(wid, |tx| {
            let mut g = objects::get(tx, "panel_group", gid)?;
            if !truthy(g.get("closed")) {
                return Ok(g);
            }
            for pid in group_panels(&g) {
                if crate::panels::get(tx, &pid)?.closed {
                    crate::panels::set_closed(tx, &pid, false)?;
                    self.log
                        .append(tx, actor, "panel.reopened", Some(&pid), json!({"group": gid}))?;
                }
            }
            g["closed"] = json!(false);
            objects::update(tx, gid, &g)?;
            self.log
                .append(tx, actor, "panel_group.reopened", Some(gid), json!({}))?;
            Ok(g)
        })
    }
}

/// `reframe_group`: the same panel group over another window, a NEW group marked as reframed
/// from this one (which stays as it was).
pub async fn reframe_group(
    app: &Arc<App>,
    wid: &str,
    gid: &str,
    start_ms: i64,
    end_ms: i64,
    actor: &str,
) -> Result<Value> {
    let (w, id) = (wid.to_string(), gid.to_string());
    let g = app.blocking(move |app| app.group_get(&w, &id)).await?;
    let suggestion = if g["basis"].as_str() == Some("suggestion") {
        g["suggestion"].as_str().map(String::from)
    } else {
        None
    };
    let a = BindingArgs {
        wid: wid.to_string(),
        source: py_str(&g["source"]),
        kind: g["kind"].as_str().map(String::from),
        key: g["key"].as_str().map(String::from),
        suggestion,
        start: start_ms.to_string(),
        end: end_ms.to_string(),
        step: "auto".into(),
        matchers: g["matchers"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), py_str(v)))
            .collect(),
        error_matcher: g["error_matcher"].as_str().map(String::from),
        actor: actor.into(),
        reframed_from: Some(py_str(&g["id"])),
    };
    show_binding(app, a).await
}

/// What show_binding answers (`group_summary`): panel ids per role, how each is drawn, gaps.
/// `url`: the group's UI link ([`App::link`]).
pub fn group_summary(g: &Value, url: &str) -> Value {
    let mut roles = Map::new();
    let mut gaps = vec![];
    for r in g["roles"].as_array().into_iter().flatten() {
        let role = py_str(&r["role"]);
        if r["view"] == "gap" {
            gaps.push(json!(role));
            roles.insert(
                role,
                json!({"gap": r["gap"], "suggest": r["suggestion"], "why": r["why"]}),
            );
            continue;
        }
        let mut d = Map::new();
        d.insert("metric".into(), r["metric"].clone());
        d.insert("form".into(), r["form"].clone());
        d.insert("view".into(), r["view"].clone());
        if truthy(r.get("panel")) {
            d.insert("panel".into(), r["panel"].clone());
        }
        if !r["members"].is_null() {
            d.insert("members".into(), r["members"].clone());
        }
        if truthy(r.get("error")) {
            d.insert("error".into(), r["error"].clone());
        }
        if truthy(r.get("notes")) {
            d.insert("notes".into(), r["notes"].clone());
        }
        roles.insert(role, Value::Object(d));
    }
    let basis = match g["basis"].as_str() {
        Some("suggestion") => g["suggestion"].clone(),
        Some("supplied") => json!("supplied by caller"),
        _ => json!(format!("binding ({})", g["binding_origin"].as_str().unwrap_or("None"))),
    };
    let id = py_str(&g["id"]);
    let mut out = json!({
        "group": id,
        "url": url,
        "kind": g["kind"], "key": g["key"], "basis": basis,
        "range": {
            "start": tn_model::time::iso(g["start_ms"].as_i64().unwrap_or(0)),
            "end": tn_model::time::iso(g["end_ms"].as_i64().unwrap_or(0)),
        },
        "step": format_duration(g["step_ms"].as_i64().unwrap_or(0)),
        "roles": roles,
        "gaps": gaps,
    });
    if truthy(g.get("notes")) {
        out["notes"] = g["notes"].clone();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Settings;
    use crate::clock::Clock;

    fn app(name: &str) -> (Arc<App>, std::path::PathBuf) {
        let d = std::env::temp_dir().join(format!("tn-binding-show-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let settings = Settings {
            data_dir: d.clone(),
            ui_url: "http://127.0.0.1:1".into(),
            version: "t".into(),
            commit: "t".into(),
            compute_off: true,
            catalog: false,
            source_url: Some("http://127.0.0.1:1".into()),
            source_flavor: Some("prometheus".into()),
            resolution_ms: Some(15_000),
        };
        (App::open(settings, Clock::frozen(1_767_571_200_000)).unwrap(), d)
    }

    #[test]
    fn the_littles_check_role_shows_a_failure_and_refuses_what_is_not_ported() {
        let (app, d) = app("littles");
        let wid = crate::workspaces::binding(&app, "test").unwrap();
        let role = |out: Result<Value>| littles_role(&app, &wid, "pg1", "svc:littles", out, "claude");
        // an anticipated failure (ROLE_FAILURES) is the check's error, as check_littles_law says it
        let r = role(Err(AppError::invalid("window must be positive"))).unwrap();
        assert_eq!(
            (r.role.as_str(), r.form.as_deref(), r.view.as_str()),
            ("check", Some("littles"), "error")
        );
        assert_eq!(r.error.as_deref(), Some("window must be positive"));
        assert!(r.panel.is_none());
        // anything else is a crash: named, the other roles unaffected
        let r = role(Err(AppError::Internal("boom".into()))).unwrap();
        assert!(
            r.error
                .as_deref()
                .unwrap()
                .starts_with("internal error drawing the check role: Exception: boom")
        );
        // a check whose dataset cannot be shown: the show's refusal is the role's error
        let r = role(Ok(
            json!({"datasets": {"concurrency": "d404"}, "verdict": "consistent", "window": "5m"}),
        ))
        .unwrap();
        assert_eq!(r.view, "error");
        assert!(r.error.as_deref().unwrap().contains("d404"), "{:?}", r.error);
        // not ported fails the call: the daemon never answers differently from Python
        assert!(matches!(
            role(Err(AppError::NotPorted("x".into()))),
            Err(AppError::NotPorted(_))
        ));
        let _ = std::fs::remove_dir_all(d);
    }
}
