//! Follow-ups on a drawn panel (port of `TelemetryService.reframe`, `rescope`, `preview`,
//! `_preview_series`, `ensure_reference`, `set_overlays`, `distribution_panel`,
//! `get_default_range`/`set_default_range` and `WorkspaceService._time_spec`, `_check`,
//! `select_y_view`, `select_data_view`, `set_point_size`, `set_overlays`;
//! `analysis/reference.reference_window`).
//!
//! Store work runs on blocking threads ([`App::blocking`]); source fetches (`query`,
//! `query_distribution`) run on the runtime between them, so no connection crosses an await.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use tn_charts::dataview::SignalViews;
use tn_charts::indexed::{check_index, shifted};
use tn_charts::series_cut::{OTHERS_ID, fold};
use tn_charts::spec::{
    AutoForm, AutoTransform, ChartSpec, Mark, RefMode, Reference, Severity, ValidationIssue, Window, YReframe,
};
use tn_charts::yview::{MAX_SUGGESTIONS, YMode, YView, builtin_label, check_view, index_label, value_stats};
use tn_model::dataset::DatasetMeta;
use tn_model::resample::lod;
use tn_model::time::{TimeRange, format_duration, iso, parse_time};
use tn_sources::SourceError;

use crate::app::App;
use crate::dataset_store;
use crate::error::{AppError, Result};
use crate::panel_payload::series_payload;
use crate::panels::{self, Panel};
use crate::pyjson;
use crate::query::{self, DistributionArgs, QueryArgs, refuse_requery, refuse_requery_hint};
use crate::show::{self, ShowArgs, ShowError, ShowResult, merge_kind, need_compute, series_labels};

const WEEK_MS: i64 = 7 * 86_400_000;

fn pyd_err(e: tn_charts::ValidationError) -> AppError {
    AppError::invalid(e.to_string())
}

fn not_ported(what: &str) -> AppError {
    AppError::NotPorted(format!(
        "{what} is not yet ported to the Rust daemon (TN_DAEMON=rust): it would not answer as the Python daemon does, \
         so it refuses (hint: unset TN_DAEMON to use the Python daemon for it)"
    ))
}

fn spec_of(p: &Panel) -> Result<ChartSpec> {
    ChartSpec::model_validate(&p.spec).map_err(pyd_err)
}

fn panel(app: &App, panel_id: &str) -> Result<Panel> {
    app.with(|con| panels::get(con, panel_id))
}

/// `workspace.set_spec` in the active workspace, with the event `kind` when given.
fn save(app: &App, p: &Panel, spec: &ChartSpec, actor: &str, event: Option<(&str, Value)>) -> Result<Panel> {
    let wid = app.active();
    let dumped = spec.model_dump();
    app.tx(|tx| {
        let p = panels::set_spec(tx, &wid, &p.id, &dumped)?;
        if let Some((kind, payload)) = event {
            app.log.append(tx, &wid, actor, kind, Some(&p.id), payload)?;
        }
        Ok(p)
    })
}

fn dataset_of(out: &Value) -> String {
    out["dataset"].as_str().unwrap_or_default().to_string()
}

/// `_refuse_derived_rescope`: a filter output keeps its parent's expr; re-querying it over a
/// new range would silently show the raw signal under the same question.
fn refuse_derived_rescope(panel_id: &str, meta: &DatasetMeta, spec: &ChartSpec) -> Result<()> {
    if meta.derived.is_some() || spec.signal.is_some() {
        return Err(AppError::invalid(format!(
            "rescope_unsupported_for_derived: {panel_id} is a derived/filtered panel; rescope does not yet re-run its \
             derivation (hint: create a new panel over the new range and re-apply the filter)"
        )));
    }
    Ok(())
}

/// `_reranked`: a rescoped panel over the line budget ranks its series on the new range.
fn reranked(panel_id: &str, before: Option<&Map<String, Value>>, after: Option<&Value>) -> Option<ValidationIssue> {
    let after = after.filter(|a| !a.is_null())?;
    let same = match before {
        None => format!("{panel_id} drew every series as a line"),
        Some(b) if b.get("keep") == after.get("keep") => format!("the same series as {panel_id} are kept"),
        Some(_) => format!("they differ from {panel_id}'s (which ranked its own time range)"),
    };
    Some(ValidationIssue::new(
        "series_cut_reranked",
        Severity::Warning,
        format!("the lines kept over the line budget are ranked on the new time range: {same}"),
    ))
}

fn show_in(
    app: &App,
    ds: &str,
    question: &str,
    actor: &str,
    a: &ShowArgs,
    raw_ok: bool,
    auto: Option<AutoForm>,
) -> std::result::Result<ShowResult, ShowError> {
    show::show(app, &app.active(), ds, question, actor, a, raw_ok, auto)
}

// reframe, rescope, preview -----------------------------------------------------------------

/// `reframe`: a NEW panel from reframing `index` of the panel's y context, over the same window
/// and step, marked as reframed from it. The returned panel is as `show` made it (before its
/// own y context is recorded), as Python returns it.
pub async fn reframe(
    app: &Arc<App>,
    panel_id: &str,
    index: i64,
    actor: &str,
) -> std::result::Result<ShowResult, ShowError> {
    let pid = panel_id.to_string();
    let (p, choice, meta) = app
        .blocking(move |app| -> Result<(Panel, YReframe, DatasetMeta)> {
            let p = panel(app, &pid)?;
            let spec = spec_of(&p)?;
            let options = spec.y.context.map(|c| c.reframes).unwrap_or_default();
            if index < 0 || index as usize >= options.len() {
                return Err(AppError::invalid(format!(
                    "panel {pid} has {} reframings; index {index} is out of range",
                    options.len()
                )));
            }
            let choice = options[index as usize].clone();
            let meta = dataset_store::meta(app, &p.dataset_ids[0])?;
            refuse_requery(&meta, "a reframing")?;
            Ok((p, choice, meta))
        })
        .await?;
    let mut q = QueryArgs::new(&choice.expr);
    q.start = Some(meta.start_ms.to_string());
    q.end = Some(meta.end_ms.to_string());
    q.step = format_duration(meta.step_ms);
    q.source = meta.source.clone();
    q.actor = actor.to_string();
    let ds = dataset_of(&query::query(app, q).await?);
    let (pid, actor) = (panel_id.to_string(), actor.to_string());
    app.blocking(move |app| {
        let form = AutoForm {
            transform: AutoTransform::Reframe,
            source_dataset: p.dataset_ids[0].clone(),
            reason: format!("reframed from {pid}: {}. {}", choice.title, choice.reason),
        };
        let a = ShowArgs {
            unit: choice.unit.clone(),
            mark: "auto".into(),
            ..Default::default()
        };
        let question = format!("{} ({})", p.question, choice.title);
        let res = show_in(app, &ds, &question, &actor, &a, true, Some(form));
        if let Ok(r) = &res {
            show::y_context(app, &r.panel.id, &actor)?;
        }
        Ok(res)
    })
    .await?
}

/// `rescope`: a NEW panel over a new time range, marked as rescoped from this one.
pub async fn rescope(
    app: &Arc<App>,
    panel_id: &str,
    start: &str,
    end: &str,
    actor: &str,
) -> std::result::Result<ShowResult, ShowError> {
    let pid = panel_id.to_string();
    let (p, spec, meta) = app
        .blocking(move |app| -> Result<(Panel, ChartSpec, DatasetMeta)> {
            let p = panel(app, &pid)?;
            let spec = spec_of(&p)?;
            let mark = spec.layers.first().map_or("auto", |l| l.mark.as_str());
            if !matches!(mark, "line+envelope" | "fleet" | "spc") {
                return Err(AppError::invalid(format!(
                    "rescope_unsupported_for_mark: {pid} is a {mark} panel; rescope only supports line+envelope, \
                     fleet and spc panels for now (hint: create a new panel over the new range instead)"
                )));
            }
            let meta = dataset_store::meta(app, &p.dataset_ids[0])?;
            refuse_requery(&meta, "a time-range rescope")?;
            refuse_derived_rescope(&pid, &meta, &spec)?;
            let layer = &spec.layers[0];
            if mark == "spc" && layer.windows.is_empty() && layer.spc.is_some() {
                return Err(AppError::invalid(format!(
                    "rescope_unsupported_for_spc_reference: {pid}'s spc baseline is a reference comparison, not an \
                     explicit window; rescope does not yet re-derive it (hint: create a new panel and re-run the \
                     reference comparison)"
                )));
            }
            Ok((p, spec, meta))
        })
        .await?;
    let mut q = QueryArgs::new(&meta.expr);
    q.start = Some(start.to_string());
    q.end = Some(end.to_string());
    q.source = meta.source.clone();
    q.actor = actor.to_string();
    let ds = dataset_of(&query::query(app, q).await?);
    let (pid, actor) = (panel_id.to_string(), actor.to_string());
    app.blocking(move |app| {
        let layer = &spec.layers[0];
        let form = AutoForm {
            transform: AutoTransform::Rescope,
            source_dataset: p.dataset_ids[0].clone(),
            reason: format!("rescoped from {pid}"),
        };
        let mut a = ShowArgs {
            mark: "auto".into(),
            ..Default::default()
        };
        if let Some(u) = spec.y.unit.as_ref().filter(|u| !u.is_empty())
            && spec
                .y
                .unit_provenance
                .as_deref()
                .unwrap_or("")
                .starts_with("provided by")
        {
            a.unit = Some(u.clone()); // an asserted unit; an inferred one is re-inferred
        }
        if let Some(ab) = &spec.y.asserted_bounds {
            a.bounds_lo = ab.lo;
            a.bounds_hi = ab.hi;
            a.bounds_by = Some(ab.by.clone());
        }
        if let Some(at) = &spec.y.asserted_type {
            a.metric_type = Some(at.kind.clone());
        }
        if spec.overlays.normal {
            a.compute = Some(vec!["normal".into()]); // the caller's opt-in carries over
        }
        match layer.mark {
            Mark::Fleet => {
                // the fleet's persisted config is re-run by the compute server
                need_compute(app, &["analysis"], "show it with mark auto")?;
            }
            Mark::Spc => {
                a.mark = "spc".into();
                if let Some(w) = layer.windows.first() {
                    a.windows = vec![Window::new(w.start_ms, w.end_ms, "")];
                }
            }
            _ if !layer.quantiles.is_empty() => {
                a.mark = "line+envelope".into();
                a.quantiles = Some(layer.quantiles.clone());
            }
            _ => {}
        }
        let mut res = match show_in(app, &ds, &p.question, &actor, &a, true, Some(form)) {
            Ok(r) => r,
            Err(e) => return Ok(Err(e)),
        };
        let after = res.panel.spec["layers"][0].get("top");
        if let Some(issue) = reranked(&pid, layer.top.as_ref(), after) {
            res.issues.push(issue);
        }
        let wid = app.active();
        app.tx(|tx| {
            app.log.append(
                tx,
                &wid,
                &actor,
                "panel.rescoped",
                Some(&res.panel.id),
                json!({"from": pid}),
            )?;
            Ok(())
        })?;
        show::y_context(app, &res.panel.id, &actor)?;
        Ok(Ok(res))
    })
    .await?
}

/// `preview`: a dataset over a different range for this panel, without touching it, plus a
/// plain line-series payload to draw it with (none of a panel's caveats or overlays).
pub async fn preview(
    app: &Arc<App>,
    panel_id: &str,
    start: &str,
    end: &str,
    actor: &str,
    width_px: i64,
) -> Result<Value> {
    let pid = panel_id.to_string();
    let meta = app
        .blocking(move |app| {
            let p = panel(app, &pid)?;
            let meta = dataset_store::meta(app, &p.dataset_ids[0])?;
            refuse_requery(&meta, "a time-range preview")?;
            refuse_derived_rescope(&pid, &meta, &spec_of(&p)?)?;
            Ok(meta)
        })
        .await?;
    let mut q = QueryArgs::new(&meta.expr);
    q.start = Some(start.to_string());
    q.end = Some(end.to_string());
    q.source = meta.source.clone();
    q.actor = actor.to_string();
    let mut out = query::query(app, q).await?;
    let ds = dataset_of(&out);
    let extra = app
        .blocking(move |app| {
            let new_meta = dataset_store::meta(app, &ds)?;
            let mut extra = Map::new();
            extra.insert("start_ms".into(), json!(new_meta.start_ms));
            extra.insert("end_ms".into(), json!(new_meta.end_ms));
            if new_meta.representation != "distribution" {
                let (series, step) = preview_series(app, &ds, width_px)?;
                extra.insert("series".into(), Value::Array(series));
                extra.insert("effective_step_ms".into(), json!(step));
            }
            Ok(extra)
        })
        .await?;
    if let Value::Object(o) = &mut out {
        o.extend(extra);
    }
    Ok(out)
}

/// `_preview_series`: just enough to draw an unattached dataset at this width.
fn preview_series(app: &App, dataset_id: &str, width_px: i64) -> Result<(Vec<Value>, i64)> {
    let (meta, result) = dataset_store::get(app, dataset_id)?;
    let interval = dataset_store::interval(app, &meta)?;
    let (table, step) = if meta.representation == "quantile" || interval.is_some() || meta.calendar_step.is_some() {
        // never re-aggregate percentiles over time, nor a declared interval, nor calendar slots
        (result.buckets.clone(), meta.step_ms)
    } else {
        let rng = TimeRange {
            start_ms: meta.start_ms,
            end_ms: meta.end_ms,
        };
        lod(&result.buckets, meta.step_ms, &rng, width_px, &merge_kind(&meta)?)?
    };
    let labels = series_labels(&result.series);
    Ok((series_payload(&table, &labels, interval.as_deref())?, step))
}

// references ----------------------------------------------------------------------------------

/// `reference_window`: the panel's grid shifted back (previous window or last week).
pub fn reference_window(start_ms: i64, end_ms: i64, step_ms: i64, mode: &str) -> Result<(i64, i64, i64, String)> {
    if step_ms <= 0 || end_ms < start_ms {
        return Err(AppError::invalid(
            "the panel window must have end >= start and a positive step",
        ));
    }
    let span = end_ms - start_ms + step_ms;
    let (shift, label) = match mode {
        "previous" => (span, "previous window"),
        "week" => {
            if WEEK_MS % step_ms != 0 {
                return Err(AppError::invalid(
                    "the step does not divide a week, so last week's buckets do not line up; use reference=previous \
                     or re-query at a standard step",
                ));
            }
            if span > WEEK_MS {
                return Err(AppError::invalid(
                    "the window is longer than a week, so last week overlaps it; use reference=previous",
                ));
            }
            (WEEK_MS, "same window last week")
        }
        "profile" => {
            return Err(AppError::invalid(
                "the operating profile is not a shifted window: it is read from the profile service \
                 (ensure_reference), not from reference_window",
            ));
        }
        other => {
            return Err(AppError::invalid(format!(
                "unknown reference {}: use previous, week or profile",
                pyjson::repr_str(other)
            )));
        }
    };
    Ok((start_ms - shift, end_ms - shift, shift, label.to_string()))
}

/// `ensure_reference`: the panel's stored reference for `mode`, else one fetched now (the
/// shifted window, and its distributions for a histogram-backed panel). Not stored here.
pub async fn ensure_reference(app: &Arc<App>, panel_id: &str, mode: &str, actor: &str) -> Result<Reference> {
    let (pid, m) = (panel_id.to_string(), mode.to_string());
    let (stored, meta) = app
        .blocking(move |app| -> Result<(Option<Reference>, Option<DatasetMeta>)> {
            let p = panel(app, &pid)?;
            let spec = spec_of(&p)?;
            if spec.layers.iter().any(|l| l.mark != Mark::LineEnvelope) {
                return Err(AppError::invalid(format!(
                    "marginals and indexed views apply to time-series panels; {} is not one",
                    p.id
                )));
            }
            if let Some(r) = spec.references.get(&m) {
                return Ok((Some(r.clone()), None));
            }
            let meta = dataset_store::meta(app, &p.dataset_ids[0])?;
            let what = if m == "profile" {
                "the operating profile".to_string()
            } else {
                format!("a {m} reference window")
            };
            refuse_requery_hint(
                &meta,
                &what,
                "give the code the reference window as an input and show both outputs, or use the indexed view with \
                 baseline=window",
            )?;
            Ok((None, Some(meta)))
        })
        .await?;
    if let Some(r) = stored {
        return Ok(r);
    }
    let meta = meta.ok_or_else(|| AppError::Internal("ensure_reference: no dataset meta".into()))?;
    if mode == "profile" {
        return Err(not_ported("the operating profile reference (compute)"));
    }
    let (rs, re, shift, label) = reference_window(meta.start_ms, meta.end_ms, meta.step_ms, mode)?;
    let mut q = QueryArgs::new(&meta.expr);
    q.start = Some(rs.to_string());
    q.end = Some(re.to_string());
    q.step = format_duration(meta.step_ms);
    q.source = meta.source.clone();
    q.actor = actor.to_string();
    let series = dataset_of(&query::query(app, q).await?);
    let (mut dist, mut dist_cur) = (None, None);
    if let Some(h) = meta.histogram.as_ref().filter(|h| pyjson::truthy(Some(h))) {
        let src = app.source(&meta.source)?;
        let dstep = format_duration(meta.step_ms.max(2 * src.resolution_ms()));
        let (selector, by) = histogram_parts(h);
        for (s, e, slot) in [(meta.start_ms, meta.end_ms, &mut dist_cur), (rs, re, &mut dist)] {
            let out = query::query_distribution(
                app,
                DistributionArgs {
                    selector: selector.clone(),
                    by: by.clone(),
                    start: s.to_string(),
                    end: e.to_string(),
                    step: dstep.clone(),
                    source: meta.source.clone(),
                    actor: actor.to_string(),
                },
            )
            .await?;
            *slot = Some(dataset_of(&out));
        }
    }
    Ok(Reference {
        mode: RefMode::parse(mode).ok_or_else(|| AppError::invalid(format!("unknown reference {mode}")))?,
        label,
        start_ms: rs,
        end_ms: re,
        shift_ms: shift,
        series,
        dist,
        dist_current: dist_cur,
    })
}

fn histogram_parts(h: &Value) -> (String, Vec<String>) {
    let selector = h.get("selector").map(pyjson::py_str).unwrap_or_default();
    let by = h
        .get("by")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(pyjson::py_str).collect())
        .unwrap_or_default();
    (selector, by)
}

// y views, data views, point size, overlays ------------------------------------------------

/// `_time_spec`: the panel and its spec, for panels whose y axis is a value axis.
fn time_spec(app: &App, panel_id: &str, fleet: bool) -> Result<(Panel, ChartSpec)> {
    let p = panel(app, panel_id)?;
    let spec = spec_of(&p)?;
    let ok = |m: Mark| m == Mark::LineEnvelope || (fleet && m == Mark::Fleet);
    if spec.layers.iter().any(|l| !ok(l.mark)) {
        return Err(AppError::invalid(format!(
            "y-views apply to time-series panels; {} is a heatmap/histogram with its own value-axis controls",
            p.id
        )));
    }
    Ok((p, spec))
}

/// `_check`: a y view's refusals (raised) and warnings.
fn check(app: &App, p: &Panel, view: &YView, spec: &ChartSpec) -> Result<Vec<String>> {
    let (meta, result) = dataset_store::get(app, &p.dataset_ids[0])?;
    if spec.layers[0].mark == Mark::Fleet && matches!(view.mode, YMode::Indexed | YMode::Meaningful | YMode::Log) {
        return Err(AppError::invalid(format!(
            "{} views do not apply to a fleet panel's spread band",
            view.mode.as_str()
        )));
    }
    if view.mode == YMode::Indexed {
        let baseline = view.baseline.map_or("window", |b| b.as_str());
        let mut on_grid = match spec.references.get(baseline).filter(|_| baseline != "window") {
            Some(r) => Some(shifted(&dataset_store::get(app, &r.series)?.1.buckets, r.shift_ms)),
            None => None,
        };
        // display names: the stored labels text, as Python's `series.to_dicts()` gives it
        let mut names: HashMap<String, String> = result
            .series
            .iter()
            .map(|s| (s.series_id.clone(), s.labels.clone()))
            .collect();
        let mut cur = result.buckets.clone();
        if let Some(top) = spec.layers[0].top.as_ref().filter(|t| !t.is_empty()) {
            // cut over the line budget: judge the rows drawn, "others" folded
            let keep: Vec<String> = top
                .get("keep")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(pyjson::py_str).collect())
                .unwrap_or_default();
            cur = fold(&cur, &keep);
            on_grid = on_grid.map(|g| fold(&g, &keep));
            names.insert(OTHERS_ID.to_string(), "the 'others' band".into());
        }
        return Ok(check_index(
            baseline,
            &meta.representation,
            meta.n_min,
            &cur,
            on_grid.as_deref(),
            &names,
        )?);
    }
    Ok(check_view(
        view,
        &value_stats(&result.buckets, &meta.representation, meta.n_min),
        spec.y.context.as_ref(),
    )?)
}

/// What the user picked on a panel's y axis (`select_y_view`'s keywords).
#[derive(Clone, Debug, Default)]
pub struct YPick {
    pub mode: Option<String>,
    pub lo: Option<f64>,
    pub hi: Option<f64>,
    pub suggestion: Option<String>,
    pub baseline: Option<String>,
}

/// `select_y_view`: the user's y view (a built-in mode or one of Claude's suggestions).
pub fn select_y_view(
    app: &App,
    panel_id: &str,
    actor: &str,
    pick: &YPick,
    reference: Option<Reference>,
) -> Result<Panel> {
    let (p, mut spec) = time_spec(app, panel_id, true)?;
    if let Some(r) = reference {
        spec.references.insert(r.mode.as_str(), r);
    }
    let view = if let Some(s) = &pick.suggestion {
        spec.y
            .views
            .iter()
            .find(|v| v.id.as_deref() == Some(s.as_str()))
            .cloned()
            .ok_or_else(|| AppError::not_found(format!("view {s} not found on {}", p.id)))?
    } else if let Some(mode) = &pick.mode {
        let label = if mode == "indexed" {
            index_label(pick.baseline.as_deref().unwrap_or(""))
        } else {
            None
        };
        let label = label.or_else(|| builtin_label(mode)).unwrap_or(mode.as_str());
        YView::model_validate(&json!({
            "mode": mode, "label": label, "lo": pick.lo, "hi": pick.hi, "baseline": pick.baseline,
        }))
        .map_err(pyd_err)?
    } else {
        return Err(AppError::invalid("give a mode or a suggestion id"));
    };
    check(app, &p, &view, &spec)?; // refusals raise; band warnings are shown in the UI as clipping
    spec.y.selected = (view.mode != YMode::Auto).then(|| view.clone());
    let payload = json!({
        "mode": view.mode.as_str(),
        "label": view.label,
        "lo": view.lo,
        "hi": view.hi,
        "suggestion": view.id,
        "reason": view.reason,
        "baseline": view.baseline.map(|b| b.as_str()),
    });
    save(app, &p, &spec, actor, Some(("panel.y_view_selected", payload)))
}

/// `suggest_y_view`: Claude's suggested y view (at most MAX_SUGGESTIONS per panel; the same
/// label replaces, `replace` clears the others). The view's id and its warnings.
pub fn suggest_y_view(
    app: &App,
    panel_id: &str,
    view: &YView,
    actor: &str,
    replace: bool,
    reference: Option<Reference>,
) -> Result<(YView, Vec<String>)> {
    let (p, mut spec) = time_spec(app, panel_id, true)?;
    if let Some(r) = reference {
        spec.references.insert(r.mode.as_str(), r);
    }
    let warnings = check(app, &p, view, &spec)?;
    let keep: Vec<YView> = if replace {
        vec![]
    } else {
        spec.y.views.iter().filter(|v| v.label != view.label).cloned().collect()
    };
    if keep.len() >= MAX_SUGGESTIONS {
        return Err(AppError::invalid(format!(
            "{} already has {MAX_SUGGESTIONS} suggested views; pass replace=true to start over",
            p.id
        )));
    }
    let n = 1 + spec
        .y
        .views
        .iter()
        .filter_map(|v| v.id.as_deref())
        .filter_map(|id| id.get(1..).and_then(|d| d.parse::<i64>().ok()))
        .max()
        .unwrap_or(0);
    let mut raw = view.model_dump();
    raw["id"] = json!(format!("v{n}"));
    raw["author"] = json!(actor);
    let saved = YView::model_validate(&raw).map_err(pyd_err)?;
    spec.y.views = keep.into_iter().chain([saved.clone()]).collect();
    let payload = json!({"view": tn_charts::pyd::exclude_none(saved.model_dump()), "warnings": warnings});
    save(app, &p, &spec, actor, Some(("panel.y_view_suggested", payload)))?;
    Ok((saved, warnings))
}

/// `select_data_view`: filtered / raw / overlay / removed on a panel drawn from filter().
pub fn select_data_view(app: &App, panel_id: &str, view: &str, actor: &str) -> Result<Panel> {
    let p = panel(app, panel_id)?;
    let mut spec = spec_of(&p)?;
    let Some(signal) = &spec.signal else {
        return Err(AppError::invalid("data views apply to panels drawn from filter()"));
    };
    let mut raw = signal.model_dump();
    raw["selected"] = json!(view);
    let signal = SignalViews::model_validate(&raw).map_err(pyd_err)?;
    let payload = json!({"view": view, "default": signal.default.as_str(), "filter": signal.filter});
    spec.signal = Some(signal);
    save(app, &p, &spec, actor, Some(("panel.data_view_selected", payload)))
}

/// `set_point_size`: the user's marker size (cosmetic: no event); None = automatic.
pub fn set_point_size(app: &App, panel_id: &str, size: Option<&str>, actor: &str) -> Result<Panel> {
    let (p, spec) = time_spec(app, panel_id, false)?;
    let mut raw = spec.model_dump();
    raw["point_size"] = json!(size);
    let spec = ChartSpec::model_validate(&raw).map_err(pyd_err)?;
    save(app, &p, &spec, actor, None)
}

/// Overlay switches; only the given ones change.
#[derive(Clone, Copy, Debug, Default)]
pub struct OverlayFlags {
    pub normal: Option<bool>,
    pub limit: Option<bool>,
    pub ghost: Option<bool>,
}

/// `WorkspaceService.set_overlays`.
fn store_overlays(
    app: &App,
    panel_id: &str,
    actor: &str,
    f: OverlayFlags,
    reference: Option<Reference>,
) -> Result<Panel> {
    let (p, mut spec) = time_spec(app, panel_id, false)?;
    if let Some(v) = f.normal {
        spec.overlays.normal = v;
    }
    if let Some(v) = f.limit {
        spec.overlays.limit = v;
    }
    if let Some(v) = f.ghost {
        spec.overlays.ghost = v;
    }
    if let Some(r) = reference {
        spec.references.insert(r.mode.as_str(), r);
    }
    let payload = spec.overlays.model_dump();
    save(app, &p, &spec, actor, Some(("panel.overlays_set", payload)))
}

/// `TelemetryService.set_overlays`: turning the ghost on fetches last week; turning the normal
/// band on opts in to compute: its operating profile is computed and the y context picks it up.
pub async fn set_overlays(app: &Arc<App>, panel_id: &str, actor: &str, f: OverlayFlags) -> Result<Value> {
    if f.normal == Some(true) {
        need_compute(app, &["normal"], "leave the normal band off")?;
    }
    let reference = if f.ghost == Some(true) {
        Some(ensure_reference(app, panel_id, "week", actor).await?)
    } else {
        None
    };
    let (pid, actor) = (panel_id.to_string(), actor.to_string());
    app.blocking(move |app| {
        let p = store_overlays(app, &pid, &actor, f, reference)?;
        if f.normal == Some(true) {
            // the normal band's operating profile is computed now; the y context picks it up
            show::y_context(app, &pid, &actor)?;
        }
        Ok(json!({"panel": p.id, "overlays": p.spec["overlays"]}))
    })
    .await
}

// distribution of a selection --------------------------------------------------------------

/// `distribution_panel`: the histogram of a selected time range (and the one before it), from
/// the panel's distribution dataset or one queried from its histogram.
pub async fn distribution_panel(
    app: &Arc<App>,
    panel_id: &str,
    start_ms: i64,
    end_ms: i64,
    baseline: &str,
    actor: &str,
) -> std::result::Result<Panel, ShowError> {
    if end_ms <= start_ms {
        return Err(AppError::invalid("selection end must be after its start").into());
    }
    let pid = panel_id.to_string();
    let (p, mut meta) = app
        .blocking(move |app| {
            let p = panel(app, &pid)?;
            let meta = dataset_store::meta(app, &p.dataset_ids[0])?;
            Ok((p, meta))
        })
        .await?;
    let requery =
        |selector: String, by: Vec<String>, start: i64, end: i64, step: i64, source: String| DistributionArgs {
            selector,
            by,
            start: start.to_string(),
            end: end.to_string(),
            step: format_duration(step),
            source,
            actor: actor.to_string(),
        };
    let truthy = |m: &DatasetMeta| m.histogram.as_ref().filter(|h| pyjson::truthy(Some(h))).cloned();
    if meta.representation != "distribution" {
        refuse_requery(&meta, "a distribution of the selection")?;
        let Some(h) = truthy(&meta) else {
            return Err(AppError::Source(SourceError::hinted(
                "no histogram behind this panel",
                "distributions come from histograms: use query_distribution on the _bucket or native histogram metric",
            ))
            .into());
        };
        let src = app.source(&meta.source)?;
        let step = meta.step_ms.max(2 * src.resolution_ms());
        let (selector, by) = histogram_parts(&h);
        let out = query::query_distribution(
            app,
            requery(selector, by, meta.start_ms, meta.end_ms, step, meta.source.clone()),
        )
        .await?;
        meta = reload(app, &out).await?;
    }
    let mut windows = vec![Window::new(start_ms, end_ms, "selection")];
    let span = end_ms - start_ms;
    if baseline == "previous"
        && let Some(h) = truthy(&meta)
        && start_ms - span < meta.start_ms - meta.step_ms
    {
        // the dataset does not reach back far enough for the comparison that was asked for:
        // widen it to cover the previous window instead of silently dropping the baseline
        let (selector, by) = histogram_parts(&h);
        let out = query::query_distribution(
            app,
            requery(
                selector,
                by,
                start_ms - span,
                meta.end_ms,
                meta.step_ms,
                meta.source.clone(),
            ),
        )
        .await?;
        meta = reload(app, &out).await?;
    }
    if baseline == "previous" && start_ms - span >= meta.start_ms - meta.step_ms {
        windows.push(Window::new(start_ms - span, start_ms, "previous"));
    }
    let (a, b) = (iso(start_ms), iso(end_ms));
    let question = format!(
        "How are values distributed between {}Z and {}Z{}",
        &a[11..16],
        &b[11..16],
        if windows.len() > 1 {
            ", compared with the preceding time range?"
        } else {
            "?"
        }
    );
    let unit = p
        .spec
        .get("y")
        .and_then(|y| y.get("unit"))
        .and_then(Value::as_str)
        .map(String::from);
    let actor = actor.to_string();
    app.blocking(move |app| {
        let a = ShowArgs {
            unit,
            mark: "histogram".into(),
            windows,
            ..Default::default()
        };
        Ok(show_in(app, &meta.id, &question, &actor, &a, false, None).map(|r| r.panel))
    })
    .await?
}

async fn reload(app: &Arc<App>, out: &Value) -> Result<DatasetMeta> {
    let id = dataset_of(out);
    app.blocking(move |app| dataset_store::meta(app, &id)).await
}

// workspace default range ------------------------------------------------------------------

/// `get_default_range`: the workspace setting as stored (default "now-1h").
pub fn get_default_range(app: &App) -> Result<Value> {
    let settings = settings_of(app, &app.active())?;
    Ok(settings
        .get("default_range")
        .cloned()
        .unwrap_or_else(|| json!("now-1h")))
}

fn settings_of(app: &App, wid: &str) -> Result<Map<String, Value>> {
    let raw: Option<String> = app.with(|con| {
        Ok(rusqlite::OptionalExtension::optional(con.query_row(
            "SELECT settings FROM workspaces WHERE id = ?1",
            [wid],
            |r| r.get(0),
        ))?)
    })?;
    let raw = raw.ok_or_else(|| AppError::not_found(format!("workspace {wid} not found")))?;
    Ok(serde_json::from_str::<Value>(&raw)?
        .as_object()
        .cloned()
        .unwrap_or_default())
}

/// `set_default_range`: a start that is before now (every defaulted query ends at now).
pub fn set_default_range(app: &App, value: &str) -> Result<String> {
    let now = app.now_ms();
    if parse_time(value, now)? >= now {
        return Err(AppError::invalid(format!(
            "default range {} must start before now (e.g. now-1h)",
            pyjson::repr_str(value)
        )));
    }
    let wid = app.active();
    let mut settings = settings_of(app, &wid)?;
    settings.insert("default_range".into(), json!(value));
    app.with(|con| {
        con.execute(
            "UPDATE workspaces SET settings = ?1 WHERE id = ?2",
            rusqlite::params![pyjson::dumps(&Value::Object(settings)), wid],
        )?;
        Ok(())
    })?;
    Ok(value.to_string())
}

// marginal ---------------------------------------------------------------------------------

/// `WorkspaceService.set_marginal`.
fn store_marginal(
    app: &App,
    panel_id: &str,
    marginal: Option<tn_charts::spec::Marginal>,
    reference: Option<Reference>,
    actor: &str,
) -> Result<Panel> {
    let (p, mut spec) = time_spec(app, panel_id, false)?;
    let payload = json!({
        "reference": marginal.as_ref().map(|m| m.reference.as_str()),
        "label": match (&marginal, &reference) {
            (Some(_), Some(r)) => json!(r.label),
            _ => Value::Null,
        },
        "reason": marginal.as_ref().and_then(|m| m.reason.clone()),
    });
    if let Some(r) = reference {
        spec.references.insert(r.mode.as_str(), r);
    }
    spec.marginal = marginal;
    save(app, &p, &spec, actor, Some(("panel.marginal_set", payload)))
}

/// `TelemetryService.set_marginal`: the marginal histogram beside a time panel (a compute
/// feature), or none (`reference` None).
pub async fn set_marginal(
    app: &Arc<App>,
    panel_id: &str,
    reference: Option<&str>,
    actor: &str,
    reason: Option<&str>,
) -> Result<Value> {
    let (pid, who) = (panel_id.to_string(), actor.to_string());
    let Some(reference) = reference else {
        app.blocking(move |app| store_marginal(app, &pid, None, None, &who))
            .await?;
        return Ok(json!({"panel": panel_id, "marginal": null}));
    };
    need_compute(app, &["marginal"], "leave the panel without a marginal")?;
    let r = ensure_reference(app, panel_id, reference, actor).await?;
    let reason = reason.map(String::from);
    app.blocking(move |app| {
        let m = tn_charts::spec::Marginal::model_validate(&json!({
            "reference": r.mode.as_str(), "author": who, "reason": reason,
        }))
        .map_err(pyd_err)?;
        let p = store_marginal(app, &pid, Some(m), Some(r.clone()), &who)?;
        let spec = spec_of(&p)?;
        let meta = crate::dataset_store::meta(app, &p.dataset_ids[0])?;
        let m = crate::panel_payload::marginal_payload(app, &p, &spec, &meta)?;
        let (now, prev) = (&m["windows"][0], &m["windows"][1]);
        Ok(json!({
            "panel": p.id,
            "basis": m["basis"],
            "what": m["what"],
            "reference": r.label,
            "n": {"now": now["n"], "reference": prev["n"]},
            "datasets": [r.series, r.dist],
        }))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_windows_shift_the_grid() {
        let (s, e, shift, label) = reference_window(1_000_000, 4_600_000, 60_000, "previous").unwrap();
        assert_eq!(
            (s, e, shift, label.as_str()),
            (-2_660_000, 940_000, 3_660_000, "previous window")
        );
        let (_, _, shift, _) = reference_window(1_000_000, 4_600_000, 60_000, "week").unwrap();
        assert_eq!(shift, WEEK_MS);
        assert!(reference_window(0, 10, 7_000_001, "week").is_err());
        assert!(reference_window(0, 10, 60_000, "profile").is_err());
        assert!(
            reference_window(0, 10, 60_000, "day")
                .unwrap_err()
                .message()
                .contains("'day'")
        );
    }
}
