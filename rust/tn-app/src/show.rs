//! `show`: draw a dataset queried from a source as a panel (port of `TelemetryService.show_auto`,
//! `show`, `_over_line_budget`, `_same_distribution_panel`, `_switch_distribution_view`,
//! `_verify_unit`, `_es_unit`, `_value_range`, `y_context` and `WorkspaceService.set_y_context`).
//!
//! Compute features (an analysis mark, a filter, `compute=[...]`) refuse with
//! `compute_unavailable` under TN_COMPUTE=off, as Python does; with compute attached the Rust
//! daemon has none to run them, so they fail as not yet ported. The catalog is read through
//! `catalog_read` (empty until the catalog is ported).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde_json::{Map, Value, json};
use tn_charts::derived_bounds::{Derived, derive_bounds};
use tn_charts::series_cut::{RANK_TEXT, cut_note, member_label, names, rank};
use tn_charts::spec::{
    AssertedBounds, AssertedMetricType, AutoForm, AutoTransform, ChartSpec, LINE_SERIES_BUDGET, Layer, Mark, RangeMode,
    Severity, ValidationIssue, WINDOW_MARKS, Window, YContext, auto_spec, validate,
};
use tn_charts::unit_check::check_unit;
use tn_charts::units::{infer_unit_with_provenance, raw_counters};
use tn_charts::ycontext::{NATURAL, counter_rate_metric, counter_rate_parts, natural_range, selector_parts};
use tn_model::dataset::DatasetMeta;
use tn_model::exprkind::RATE_INTERVAL;
use tn_model::exprkind::has_division;
use tn_model::pyjson::format_g;
use tn_model::series::{Labels, SeriesRow};
use tn_model::time::{format_duration, iso};

use crate::app::App;
use crate::catalog_read::catalog;
use crate::dataset_store;
use crate::error::{AppError, Result};
use crate::panels::{self, Panel};

/// panels whose whole payload is compute output (`panel_compute.ANALYSIS_MARKS`)
pub const ANALYSIS_MARKS: &[&str] = &["spc", "fleet", "seasonal", "littles", "spectrum", "spectrogram"];
/// what `show(compute=...)` can opt in to
const SHOW_FEATURES: &[&str] = &["normal"];
/// every compute feature, in `FEATURES`' order
pub const FEATURES: &[&str] = &["marginal", "filter", "normal", "analysis"];
const UNCHECKED_NO_CATALOG: &str = "unit supplied by caller, unchecked: no catalog";

fn not_ported(what: &str) -> AppError {
    AppError::NotPorted(format!(
        "{what} is not yet ported to the Rust daemon (TN_DAEMON=rust): it would not answer as the Python daemon does, \
         so it refuses (hint: unset TN_DAEMON to use the Python daemon for it)"
    ))
}

/// `_auto_segment`: the nice duration nearest span/16, clamped to [16 steps, span/4].
fn auto_segment(span_ms: i64, step_ms: i64) -> i64 {
    const NICE: [i64; 11] = [5, 10, 15, 30, 60, 120, 180, 360, 720, 1440, 2880];
    let want = span_ms as f64 / 16.0;
    let mut seg = NICE[0] * 60_000;
    for m in NICE {
        let s = m * 60_000;
        if (s as f64 - want).abs() < (seg as f64 - want).abs() {
            seg = s;
        }
    }
    seg.max(16 * step_ms).min(span_ms.div_euclid(4))
}

/// `_need_compute`: no compute attached (TN_COMPUTE=off) refuses with compute_unavailable.
pub fn need_compute(app: &App, features: &[&str], plain: &str) -> Result<()> {
    if !app.compute.enabled() {
        return Err(AppError::compute_unavailable(features, plain));
    }
    Ok(())
}

/// `parse_features`: None (not given), "none"/"" (render core only), or feature names.
pub fn parse_features(raw: Option<&[String]>) -> Result<Option<Vec<String>>> {
    let Some(items) = raw else { return Ok(None) };
    let mut names: Vec<String> = items
        .iter()
        .map(|x| tn_charts::pyd::py_strip(x).to_string())
        .filter(|x| !x.is_empty() && x != "none")
        .collect();
    names.sort();
    names.dedup();
    let unknown: Vec<String> = names
        .iter()
        .filter(|n| !FEATURES.contains(&n.as_str()))
        .map(|n| crate::pyjson::repr_str(n))
        .collect();
    if !unknown.is_empty() {
        return Err(AppError::invalid(format!(
            "unknown compute feature {}: the panel compute features are {} (or 'none' for the render core only)",
            unknown.join(", "),
            FEATURES.join(", ")
        )));
    }
    Ok(Some(names))
}

const HOW: &[(&str, &str)] = &[
    ("marginal", "show_marginal"),
    ("filter", "filter()"),
    ("analysis", "show with the analysis mark (spc, fleet, seasonal, ...)"),
];

/// `show_features`.
fn show_features(raw: Option<&[String]>) -> Result<Vec<String>> {
    let names = parse_features(raw)?.unwrap_or_default();
    let elsewhere: Vec<&String> = names.iter().filter(|n| !SHOW_FEATURES.contains(&n.as_str())).collect();
    if !elsewhere.is_empty() {
        let how: Vec<String> = elsewhere
            .iter()
            .map(|n| {
                let h = HOW.iter().find(|(k, _)| k == n).map_or("", |(_, h)| *h);
                format!("{n}: use {h}")
            })
            .collect();
        return Err(AppError::invalid(format!(
            "show(compute=...) opts in to {} only; {}",
            SHOW_FEATURES.join(", "),
            how.join("; ")
        )));
    }
    Ok(names)
}

/// What `show` was asked to draw (the tool's and the route's arguments).
#[derive(Clone, Debug, Default)]
pub struct ShowArgs {
    pub unit: Option<String>,
    pub mark: String,
    pub windows: Vec<Window>,
    pub quantiles: Option<Vec<f64>>,
    pub view: Option<String>,
    pub segment: Option<String>,
    pub overlap: Option<f64>,
    pub raw: bool,
    pub bounds_lo: Option<f64>,
    pub bounds_hi: Option<f64>,
    /// who vouched for the bounds (default: the actor)
    pub bounds_by: Option<String>,
    pub metric_type: Option<String>,
    pub compute: Option<Vec<String>>,
    /// the bar mark's rules (plot_data bars; default: amounts from zero)
    pub bar: Option<tn_charts::spec::BarSpec>,
    /// the panel is one role of a panel group (plot_data(set=...))
    pub group: Option<tn_charts::spec::GroupRef>,
}

pub struct ShowResult {
    pub panel: Panel,
    pub issues: Vec<ValidationIssue>,
    pub reused: bool,
}

/// `ChartRejected` or any other refusal.
pub enum ShowError {
    Rejected(Vec<ValidationIssue>),
    App(AppError),
}

impl From<AppError> for ShowError {
    fn from(e: AppError) -> Self {
        ShowError::App(e)
    }
}

impl ShowError {
    /// `str(ChartRejected)`: `[rule] message` joined by `; `.
    pub fn rejected_text(issues: &[ValidationIssue]) -> String {
        issues
            .iter()
            .map(|i| format!("[{}] {}", i.rule, i.message))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

fn pyd_err(e: tn_charts::ValidationError) -> AppError {
    AppError::invalid(e.to_string())
}

pub fn merge_kind(meta: &DatasetMeta) -> Result<String> {
    if meta.representation == "quantile" {
        return Ok("quantile".into());
    }
    if meta.code_node().is_some() || meta.query_language != "promql" {
        return Ok("sample_mean".into());
    }
    Ok(tn_model::mergekind::merge_kind(&meta.expr, meta.step_ms, meta.resolution_ms)?.to_string())
}

/// `series_labels`: series id -> labels, in the series table's order.
pub fn series_labels(series: &[SeriesRow]) -> Vec<(String, Map<String, Value>)> {
    series.iter().map(|s| (s.series_id.clone(), s.labels_map())).collect()
}

/// The labels as string maps (for `series_cut`).
pub fn string_labels(labels: &[(String, Map<String, Value>)]) -> BTreeMap<String, Labels> {
    labels
        .iter()
        .map(|(sid, m)| {
            let l: Labels = m.iter().map(|(k, v)| (k.clone(), crate::pyjson::py_str(v))).collect();
            (sid.clone(), l)
        })
        .collect()
}

/// `show_auto`: a plain selector of a counter is drawn as its rate, from a new dataset over the
/// same window and step (said so on the panel); `raw` draws what was asked. A rate query the
/// source or the arguments refuse falls through to the raw chart (with its raw_counter warning).
pub async fn show_auto(
    app: &Arc<App>,
    wid: &str,
    dataset_id: &str,
    question: &str,
    actor: &str,
    a: &ShowArgs,
) -> std::result::Result<ShowResult, ShowError> {
    let ds = dataset_id.to_string();
    let (raw, mark) = (a.raw, a.mark.clone());
    let counter = app
        .blocking(move |app| {
            let meta = dataset_store::meta(app, &ds)?;
            let parts = selector_parts(&meta.expr);
            let auto_ok = !raw
                && mark == "auto"
                && meta.derived.is_none()
                && meta.representation == "bucket_agg"
                && meta.code_node().is_none()
                && meta.query_language == "promql"
                && parts.is_some();
            Ok(match parts {
                Some((metric, _))
                    if auto_ok && catalog().facts(app, &meta.source, &metric).kind.as_deref() == Some("counter") =>
                {
                    Some((metric, meta))
                }
                _ => None,
            })
        })
        .await?;
    if let Some((metric, meta)) = counter {
        let mut q = crate::query::QueryArgs::new(&format!(
            "rate({}[{RATE_INTERVAL}])",
            tn_model::pytext::strip(&meta.expr)
        ));
        q.start = Some(meta.start_ms.to_string());
        q.end = Some(meta.end_ms.to_string());
        q.step = format_duration(meta.step_ms);
        q.source = meta.source.clone();
        q.actor = actor.to_string();
        match crate::query::query(app, q).await {
            Ok(out) => {
                let rate = out["dataset"].as_str().unwrap_or_default().to_string();
                let form = AutoForm {
                    transform: AutoTransform::Rate,
                    source_dataset: dataset_id.to_string(),
                    reason: format!("{metric} is a counter (a running total); its per-second rate is drawn"),
                };
                let (wid, question, actor, a) = (wid.to_string(), question.to_string(), actor.to_string(), a.clone());
                return app
                    .blocking(move |app| Ok(show(app, &wid, &rate, &question, &actor, &a, false, Some(form))))
                    .await?;
            }
            Err(AppError::Source(_) | AppError::Invalid(_)) => {}
            Err(e) => return Err(e.into()),
        }
    }
    let (wid, ds, question, actor, a) = (
        wid.to_string(),
        dataset_id.to_string(),
        question.to_string(),
        actor.to_string(),
        a.clone(),
    );
    app.blocking(move |app| Ok(show(app, &wid, &ds, &question, &actor, &a, a.raw, None)))
        .await?
}

#[allow(clippy::too_many_arguments)]
pub fn show(
    app: &App,
    wid: &str,
    dataset_id: &str,
    question: &str,
    actor: &str,
    a: &ShowArgs,
    raw_ok: bool,
    auto: Option<AutoForm>,
) -> std::result::Result<ShowResult, ShowError> {
    show_in_group(app, wid, dataset_id, question, actor, a, raw_ok, auto, None)
}

/// `show(..., group=GroupRef(...))`: the panel is one role of a panel group (show_binding).
#[allow(clippy::too_many_arguments)]
pub fn show_in_group(
    app: &App,
    wid: &str,
    dataset_id: &str,
    question: &str,
    actor: &str,
    a: &ShowArgs,
    raw_ok: bool,
    auto: Option<AutoForm>,
    group: Option<tn_charts::spec::GroupRef>,
) -> std::result::Result<ShowResult, ShowError> {
    let opted = show_features(a.compute.as_deref())?;
    if !opted.is_empty() {
        let f: Vec<&str> = opted.iter().map(String::as_str).collect();
        need_compute(app, &f, "drop the compute opt-in")?;
    }
    let mark = a.mark.as_str();
    let meta = dataset_store::meta(app, dataset_id)?;
    if meta.representation == "estimate" {
        return Err(not_ported("show of a fit (estimate)").into());
    }
    if ANALYSIS_MARKS.contains(&mark) {
        need_compute(app, &["analysis"], "show it with mark auto")?;
    } else if meta.derived.is_some() && mark == "auto" {
        need_compute(app, &["filter"], "show the unfiltered dataset")?;
    }
    let code_node = meta.code_node();
    let mut unit = a.unit.clone();
    let mut provenance = unit
        .as_ref()
        .filter(|u| !u.is_empty())
        .map(|_| format!("provided by {actor}"));
    let mut unit_warning = None;
    if unit.as_deref().is_some_and(|u| !u.is_empty()) && code_node.is_none() {
        let (u, p, w) = verify_unit(app, &meta, unit.as_deref().unwrap_or_default(), provenance)?;
        unit = Some(u);
        provenance = p;
        unit_warning = w;
    }
    let no_unit = unit.as_deref().is_none_or(str::is_empty);
    if no_unit && let (Some(node), Some(u)) = (&code_node, &meta.unit) {
        unit = Some(u.clone());
        provenance = Some(format!("declared by code node {node}"));
    }
    let es = meta.query_language == "es_dsl";
    if unit.as_deref().is_none_or(str::is_empty) && es {
        (unit, provenance) = es_unit(app, &meta)?;
    }
    let lookup = |m: &str| catalog().facts(app, &meta.source, m);
    let mut spec = auto_spec(
        dataset_id,
        if code_node.is_some() || es {
            None
        } else {
            Some(&meta.expr)
        },
        unit.as_deref(),
        provenance.as_deref(),
        &meta.representation,
        &lookup,
    );
    spec.auto = auto;
    spec.group = group.or_else(|| a.group.clone());
    if a.bounds_lo.is_some() || a.bounds_hi.is_some() {
        spec.y.asserted_bounds = Some(
            AssertedBounds::new(a.bounds_lo, a.bounds_hi, a.bounds_by.as_deref().unwrap_or(actor)).map_err(pyd_err)?,
        );
    }
    if let Some(t) = &a.metric_type {
        spec.y.asserted_type =
            Some(AssertedMetricType::model_validate(&json!({"type": t, "by": actor})).map_err(pyd_err)?);
    }
    let mut panel_datasets = vec![dataset_id.to_string()];
    if mark == "spectrum" || mark == "spectrogram" {
        app.signal_check(dataset_id, mark)?;
        let m = if mark == "spectrum" {
            Mark::Spectrum
        } else {
            Mark::Spectrogram
        };
        let mut layer = Layer::new(m, dataset_id);
        if mark == "spectrogram" {
            let span = meta.end_ms - meta.start_ms + meta.step_ms;
            let seg = match a.segment.as_deref().filter(|s| !s.is_empty()) {
                Some(s) => tn_model::time::parse_duration(s).map_err(|e| AppError::invalid(e.to_string()))?,
                None => auto_segment(span, meta.step_ms),
            };
            let (lo, hi) = (16 * meta.step_ms, span.div_euclid(4));
            if !(lo <= seg && seg <= hi) {
                return Err(AppError::invalid(format!(
                    "segment {} must lie between {} (16 steps) and {} (a quarter of the range)",
                    format_duration(seg),
                    format_duration(lo),
                    format_duration(hi)
                ))
                .into());
            }
            layer.segment_ms = Some(seg);
            layer.overlap = Some(a.overlap.unwrap_or(0.5));
        }
        spec.layers = vec![layer];
    } else if mark == "spc" {
        app.signal_check(dataset_id, "analyze")?;
        if a.windows.len() > 1 {
            return Err(AppError::invalid("spc takes at most one window: the baseline").into());
        }
        let w = a.windows.first().cloned();
        let mut layer = Layer::new(Mark::Spc, dataset_id);
        if let Some(w) = w {
            crate::compute_ops::resolve_baseline(&meta, Some(w.start_ms), Some(w.end_ms), None)?;
            layer.windows = vec![Window {
                start_ms: w.start_ms,
                end_ms: w.end_ms,
                label: "baseline".into(),
            }];
        } else {
            layer.spc = app
                .compute
                .last("analyze", dataset_id)
                .and_then(|v| v.as_object().cloned());
        }
        spec.layers = vec![layer];
    } else if mark == "seasonal" {
        let cfg = app.seasonal_show_config(dataset_id)?;
        let mut layer = Layer::new(Mark::Seasonal, dataset_id);
        layer.seasonal = Some(cfg);
        spec.layers = vec![layer];
    } else if mark == "littles" {
        let cfg = app.littles_show_config(dataset_id)?;
        for d in cfg
            .get("datasets")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|m| m.values())
        {
            if let Some(d) = d.as_str()
                && !panel_datasets.iter().any(|x| x == d)
            {
                panel_datasets.push(d.to_string());
            }
        }
        let mut layer = Layer::new(Mark::Littles, dataset_id);
        layer.littles = Some(cfg);
        spec.layers = vec![layer];
        if spec.y.unit.as_deref().is_none_or(str::is_empty) {
            spec.y.unit = Some("requests".into());
        }
    } else if mark == "fleet" {
        let cfg = app.fleet_config(dataset_id);
        // validates (percentiles, units, members) now
        app.panel_analysis(dataset_id, &json!({"mark": "fleet", "fleet": cfg}), 800)?;
        let mut layer = Layer::new(Mark::Fleet, dataset_id);
        layer.fleet = cfg.as_object().cloned();
        spec.layers = vec![layer];
    } else if meta.representation == "samples" {
        let m = if mark == "auto" {
            Some(Mark::Histogram)
        } else {
            Mark::parse(mark)
        };
        let Some(m) = m else {
            return Err(bad_mark(dataset_id, mark).into());
        };
        let mut layer = Layer::new(m, dataset_id);
        layer.columns = crate::sample_payload::sample_columns(app, dataset_id)?
            .into_iter()
            .map(|(label, _)| label)
            .collect();
        layer.bar = a.bar.clone().unwrap_or_default();
        spec.layers = vec![layer];
    } else if let (Some(d), "auto") = (meta.derived.as_ref(), mark) {
        let op = d["op"].as_str().unwrap_or_default();
        let views = tn_charts::dataview::offered_views(op);
        let view = match a.view.as_deref() {
            Some(v) => {
                let parsed = tn_charts::dataview::DataView::parse(v).filter(|x| views.contains(x));
                let Some(p) = parsed else {
                    return Err(AppError::invalid(format!(
                        "view {} is not offered for a {op} ({})",
                        tn_model::pyjson::repr_str(v),
                        views.iter().map(|x| x.as_str()).collect::<Vec<_>>().join(", ")
                    ))
                    .into());
                };
                p
            }
            None => views[0],
        };
        let from = d["from"].as_str().unwrap_or_default().to_string();
        let mut context = Layer::new(Mark::LineEnvelope, &from);
        context.role = tn_charts::spec::Role::Context;
        spec.layers = vec![Layer::new(Mark::LineEnvelope, dataset_id), context];
        spec.signal = Some(tn_charts::dataview::SignalViews {
            filter: d["label"].as_str().unwrap_or_default().to_string(),
            kind: tn_charts::dataview::FilterKind::parse(op).unwrap_or(tn_charts::dataview::FilterKind::Lowpass),
            reason: d["reason"].as_str().unwrap_or_default().to_string(),
            offered: views,
            default: view,
            selected: None,
        });
        panel_datasets = vec![dataset_id.to_string(), from];
    } else if mark != "auto" {
        for w in &a.windows {
            if !(meta.start_ms - meta.step_ms <= w.start_ms && w.start_ms < w.end_ms && w.end_ms <= meta.end_ms) {
                return Err(AppError::invalid(format!(
                    "window {}..{} is outside the dataset range",
                    iso(w.start_ms),
                    iso(w.end_ms)
                ))
                .into());
            }
        }
        let Some(m) = Mark::parse(mark) else {
            return Err(bad_mark(dataset_id, mark).into());
        };
        let mut layer = Layer::new(m, dataset_id);
        layer.windows = a.windows.clone();
        if let Some(q) = &a.quantiles {
            layer.quantiles = q.clone();
        }
        spec.layers = vec![layer];
        if WINDOW_MARKS.contains(&m) {
            spec.view_questions
                .insert(mark, tn_charts::pyd::py_strip(question).to_string());
        }
    }
    let mut cut = vec![];
    let count = dataset_store::series_count(app, dataset_id)?;
    if (mark == "auto" || mark == "line+envelope")
        && spec.layers.len() == 1
        && spec.layers[0].mark == Mark::LineEnvelope
        && count > LINE_SERIES_BUDGET as i64
    {
        cut = over_line_budget(app, &meta, &mut spec, mark)?;
    }
    let mut counts = HashMap::new();
    let mut reps = HashMap::new();
    for d in &panel_datasets {
        counts.insert(d.clone(), dataset_store::series_count(app, d)?);
        reps.insert(d.clone(), dataset_store::meta(app, d)?.representation);
    }
    let mut issues = validate(&spec, &counts, Some(&reps));
    issues.extend(cut);
    let counters = if spec.layers[0].mark == Mark::LineEnvelope && meta.derived.is_none() && code_node.is_none() && !es
    {
        raw_counters(&meta.expr, &lookup)
    } else {
        vec![]
    };
    if !counters.is_empty() && !(spec.auto.is_some() || raw_ok) {
        issues.push(ValidationIssue::new(
            "raw_counter",
            Severity::Warning,
            format!(
                "{} is a counter, so this draws a running total that only grows; chart rate(...[$__rate_interval]) to \
                 see what happens",
                counters.join(", ")
            ),
        ));
    }
    if spec.y.asserted_bounds.is_some()
        && (spec.signal.is_some()
            || spec
                .layers
                .iter()
                .any(|l| !matches!(l.mark, Mark::LineEnvelope | Mark::Fleet)))
    {
        spec.y.asserted_bounds = None;
        issues.push(ValidationIssue::new(
            "bounds_not_applied",
            Severity::Warning,
            "bounds_lo/bounds_hi were not stored: this panel has no plain value axis (heatmap, histogram, spc, spectrum, \
             filter views)",
        ));
    }
    if let Some(w) = unit_warning {
        issues.push(ValidationIssue::new("unit_unverified", Severity::Warning, w));
    }
    let normal_ok = spec.layers.len() == 1
        && spec.layers[0].mark == Mark::LineEnvelope
        && spec.signal.is_none()
        && meta.code_node().is_none();
    let normal = opted.iter().any(|f| f == "normal");
    spec.overlays.normal = normal && normal_ok;
    if normal && !normal_ok {
        issues.push(ValidationIssue::new(
            "compute_not_applied",
            Severity::Warning,
            "compute 'normal' was not applied: the normal band is drawn on line panels of a queried series only",
        ));
    }
    let errors: Vec<ValidationIssue> = issues
        .iter()
        .filter(|i| i.severity == Severity::Error)
        .cloned()
        .collect();
    if !errors.is_empty() {
        return Err(ShowError::Rejected(errors));
    }
    let warnings: Vec<ValidationIssue> = issues.into_iter().filter(|i| i.severity == Severity::Warning).collect();
    if !spec.view_questions.is_empty() && spec.group.is_none() {
        let explicit_unit = a.unit.is_some();
        if let Some(same) = same_distribution_panel(app, wid, &spec, explicit_unit)? {
            return Ok(switch_distribution_view(
                app, wid, same, &spec, question, actor, warnings,
            )?);
        }
    }
    let spec_json = spec.model_dump();
    let panel = app.tx(|tx| {
        let p = panels::create(tx, wid, question, &spec_json, &panel_datasets, app.now_ms())?;
        app.log.append(
            tx,
            wid,
            actor,
            "panel.created",
            Some(&p.id),
            json!({"question": p.question}),
        )?;
        Ok(p)
    })?;
    Ok(ShowResult {
        panel,
        issues: warnings,
        reused: false,
    })
}

/// pydantic's refusal of `Layer(mark=...)` with a mark that is not one.
fn bad_mark(dataset_id: &str, mark: &str) -> AppError {
    let mut layer = Layer::new(Mark::LineEnvelope, dataset_id).model_dump();
    layer["mark"] = json!(mark);
    pyd_err(
        Layer::model_validate(&layer)
            .err()
            .unwrap_or_else(|| tn_charts::ValidationError {
                title: "Layer".into(),
                errors: vec![],
            }),
    )
}

/// `_same_distribution_panel`: the newest open distribution panel of the workspace drawing the
/// same dataset over the same time ranges (another mark is another view of it).
fn same_distribution_panel(app: &App, wid: &str, spec: &ChartSpec, explicit_unit: bool) -> Result<Option<Panel>> {
    let layer = &spec.layers[0];
    let want: Vec<(i64, i64)> = layer.windows.iter().map(|w| (w.start_ms, w.end_ms)).collect();
    let window_marks: Vec<&str> = WINDOW_MARKS.iter().map(|m| m.as_str()).collect();
    for p in app.with(|con| panels::list(con, wid, false))? {
        let layers = p.spec["layers"].as_array().cloned().unwrap_or_default();
        if layers.len() != 1
            || crate::pyjson::truthy(p.spec.get("group"))
            || crate::pyjson::truthy(p.spec.get("signal"))
        {
            continue;
        }
        let have = &layers[0];
        if !have["mark"].as_str().is_some_and(|m| window_marks.contains(&m))
            || have["data"].as_str() != Some(&layer.data)
        {
            continue;
        }
        let got: Vec<(i64, i64)> = have["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|w| (w["start_ms"].as_i64().unwrap_or(0), w["end_ms"].as_i64().unwrap_or(0)))
            .collect();
        if got != want {
            continue;
        }
        if explicit_unit && p.spec["y"]["unit"].as_str() != spec.y.unit.as_deref() {
            continue;
        }
        return Ok(Some(p));
    }
    Ok(None)
}

/// `_switch_distribution_view`: open `panel` on the view `spec` asks for.
fn switch_distribution_view(
    app: &App,
    wid: &str,
    panel: Panel,
    spec: &ChartSpec,
    question: &str,
    actor: &str,
    mut warnings: Vec<ValidationIssue>,
) -> Result<ShowResult> {
    let q = tn_charts::pyd::py_strip(question);
    if q.is_empty() {
        return Err(AppError::invalid("every panel must answer an explicit question"));
    }
    let new = &spec.layers[0];
    let mut old = ChartSpec::model_validate(&panel.spec).map_err(pyd_err)?;
    let was = old.layers[0].mark;
    if old.view_questions.is_empty() {
        old.view_questions.insert(was.as_str(), panel.question.clone());
    }
    old.layers[0].mark = new.mark;
    old.layers[0].quantiles = new.quantiles.clone();
    old.view_questions.insert(new.mark.as_str(), q.to_string());
    let dumped = old.model_dump();
    let p = app.tx(|tx| {
        let p = panels::set_spec(tx, wid, &panel.id, &dumped)?;
        app.log.append(
            tx,
            wid,
            actor,
            "panel.view_switched",
            Some(&p.id),
            json!({"view": new.mark.as_str(), "from": was.as_str(), "question": q}),
        )?;
        Ok(p)
    })?;
    let views = format!(
        "histogram, ECDF, quantile, CCDF{}",
        if new.windows.len() == 2 { " and Q-Q" } else { "" }
    );
    warnings.push(ValidationIssue::new(
        "reused_panel",
        Severity::Warning,
        format!(
            "{} already draws this dataset over the same time ranges: it now opens on {} with this question as that \
             view's title, no second panel drawn ({views} are toggles of one panel; tell the user which toggle answers \
             what)",
            p.id,
            new.mark.as_str()
        ),
    ));
    Ok(ShowResult {
        panel: p,
        issues: warnings,
        reused: true,
    })
}

/// `_over_line_budget`: more series than a line chart draws are cut to the most outstanding
/// lines plus one "others" band (the fleet view needs compute).
fn over_line_budget(app: &App, meta: &DatasetMeta, spec: &mut ChartSpec, mark: &str) -> Result<Vec<ValidationIssue>> {
    if meta.representation == "quantile" || dataset_store::interval(app, meta)?.is_some() {
        return Ok(vec![]);
    }
    let (_, result) = dataset_store::get(app, &meta.id)?;
    let labels = string_labels(&series_labels(&result.series));
    let sids: Vec<String> = result.series.iter().map(|s| s.series_id.clone()).collect();
    let values: Vec<Labels> = sids
        .iter()
        .map(|s| labels.get(s).cloned().unwrap_or_default())
        .collect();
    let mut not_fleet = String::new();
    if mark == "auto"
        && let Some(member) = member_label(&values)
        && app.compute.enabled()
    {
        let cfg = app.fleet_config(&meta.id);
        // validates (percentiles, units, members)
        match app.panel_analysis(&meta.id, &json!({"mark": "fleet", "fleet": cfg}), 800) {
            Err(AppError::Invalid(e)) => not_fleet = format!(" (not drawn as a fleet of {member}s: {e})"),
            Err(e) => return Err(e),
            Ok(_) => {
                let mut layer = Layer::new(Mark::Fleet, &meta.id);
                layer.fleet = cfg.as_object().cloned();
                spec.layers = vec![layer];
                return Ok(vec![ValidationIssue::new(
                    "series_budget_fleet",
                    Severity::Warning,
                    format!(
                        "{} series exceed the line budget ({LINE_SERIES_BUDGET}) and differ only by {member}: drawn as \
                         a fleet (spread band, median, outlying members as lines; every member is in the band). Run \
                         fleet({}) for the outlier tests and member counts",
                        sids.len(),
                        meta.id
                    ),
                )]);
            }
        }
    }
    let order = rank(&result.buckets, &sids);
    let k = LINE_SERIES_BUDGET - 1;
    let (keep, rest) = order.split_at(k.min(order.len()));
    let all = names(&sids, &labels);
    let named: HashMap<&String, &String> = sids.iter().zip(&all).collect();
    let keep_names: Vec<String> = keep.iter().map(|s| named[s].clone()).collect();
    let rest_names: Vec<String> = rest.iter().map(|s| named[s].clone()).collect();
    let note = cut_note(&keep_names, &rest_names, LINE_SERIES_BUDGET);
    let mut top = Map::new();
    top.insert("keep".into(), json!(keep));
    top.insert("total".into(), json!(sids.len()));
    top.insert("rank".into(), json!(RANK_TEXT));
    top.insert("note".into(), json!(note));
    top.insert("others".into(), json!(rest_names));
    spec.layers[0].top = Some(top);
    Ok(vec![ValidationIssue::new(
        "series_cut",
        Severity::Warning,
        format!("{note}{not_fleet}"),
    )])
}

/// `_es_unit`: the aggregated field's catalog unit for the stats, percentile and histogram
/// forms; none for the rate forms.
fn es_unit(app: &App, meta: &DatasetMeta) -> Result<(Option<String>, Option<String>)> {
    use tn_sources::esquery::{EsQuery, Form};
    let q = EsQuery::parse(&meta.expr)?;
    let Some(field) = q
        .field
        .as_ref()
        .filter(|_| !matches!(q.form, Form::Rate | Form::FieldRate | Form::InFlight))
    else {
        return Ok((None, None));
    };
    let unit = catalog()
        .facts_claims_only(app, &meta.source, field)
        .and_then(|f| f.unit)
        .filter(|u| !u.is_empty());
    Ok(match unit {
        Some(u) => (Some(u), Some(format!("catalog unit of field {field}"))),
        None => (None, None),
    })
}

/// `_derived_bounds`: bounds the rule library carries for a derived expression.
pub fn derived_bounds(app: &App, meta: &DatasetMeta) -> Option<Derived> {
    let src = meta.source.as_str();
    let c = catalog();
    let nonneg = |m: &str| {
        if c.facts(app, src, m).kind.as_deref() == Some("counter") {
            return true;
        }
        c.bounds(app, src, m)
            .is_some_and(|b| natural_range(Some(&b.0)).0 == Some(0.0))
    };
    derive_bounds(
        &meta.expr,
        &|m: &str| c.bounds(app, src, m).map(|b| b.0),
        &nonneg,
        &|m: &str| c.facts(app, src, m).unit,
        &|a: &str, b: &str| c.bounded_by(app, src, a).iter().any(|x| x == b),
    )
}

/// `_value_range`: finite (min, max) over every series and step of a series dataset.
fn value_range(app: &App, id: &str) -> Option<(f64, f64)> {
    let (_, result) = dataset_store::get(app, id).ok()?;
    if result.buckets.is_empty() {
        return None;
    }
    let fold = |xs: Vec<f64>, f: fn(f64, f64) -> f64| xs.into_iter().reduce(f);
    let lo = fold(
        result
            .buckets
            .iter()
            .filter_map(|b| b.min)
            .filter(|x| !x.is_nan())
            .collect(),
        f64::min,
    )?;
    let hi = fold(
        result
            .buckets
            .iter()
            .filter_map(|b| b.max)
            .filter(|x| !x.is_nan())
            .collect(),
        f64::max,
    )?;
    (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
}

/// `_verify_unit`: an asserted unit checked against what the catalog (or a derived-bounds rule)
/// says the expression returns and against the data range.
fn verify_unit(
    app: &App,
    meta: &DatasetMeta,
    unit: &str,
    provenance: Option<String>,
) -> Result<(String, Option<String>, Option<String>)> {
    let (expected, why) = if meta.query_language == "es_dsl" {
        es_unit(app, meta)?
    } else if meta.representation == "distribution" {
        (None, None)
    } else if let Some(d) = derived_bounds(app, meta) {
        (Some(d.unit.clone()), Some(format!("rule: {}", d.basis)))
    } else if has_division(&meta.expr) {
        (None, None)
    } else {
        let lookup = |m: &str| catalog().facts(app, &meta.source, m);
        infer_unit_with_provenance(&meta.expr, &lookup)
    };
    let check = check_unit(unit, expected.as_deref(), why.as_deref(), value_range(app, &meta.id));
    if let Some(p) = check.problem {
        return Err(AppError::invalid(p));
    }
    let provenance = if let Some(n) = &check.provenance_note {
        Some(format!("{}; {n}", provenance.unwrap_or_else(|| "None".into())))
    } else if expected.is_none() && !app.settings.catalog {
        Some(format!(
            "{}; {UNCHECKED_NO_CATALOG}",
            provenance.unwrap_or_else(|| "None".into())
        ))
    } else {
        provenance
    };
    Ok((unit.to_string(), provenance, check.warning))
}

/// `_bounds_text`: the catalog's notation where it has one, else an interval.
fn bounds_text(lo: Option<f64>, hi: Option<f64>) -> String {
    for (text, rng) in NATURAL {
        if *rng == (lo, hi) && *text != "none" {
            return text.to_string();
        }
    }
    format!(
        "[{}, {}]",
        lo.map_or("-∞".to_string(), |x| format_g(x, 6)),
        hi.map_or("∞".to_string(), |x| format_g(x, 6))
    )
}

fn spec_label(cs: &crate::catalog_context::ContextSpec) -> Option<String> {
    cs.label.as_ref().and_then(Value::as_str).map(str::to_string)
}

/// `_fetch_context_line`: a constant, or the target metric fetched under the panel's own labels
/// over its window and step. A source failure is a note, not an error.
fn context_line(
    app: &App,
    meta: &DatasetMeta,
    panel_matchers: &str,
    cs: &crate::catalog_context::ContextSpec,
    notes: &mut Vec<String>,
) -> Result<Option<tn_charts::spec::YLimit>> {
    use tn_charts::spec::{LineKind, Tone, YLimit};
    let mk = |hi: f64| YLimit {
        metric: cs.target.clone(),
        dataset: None,
        hi,
        basis: cs.basis.clone(),
        kind: LineKind::parse(cs.kind).unwrap_or(LineKind::Limit),
        label: spec_label(cs),
        origin: Some(cs.origin.clone()),
        confidence: Some(cs.confidence),
        tone: cs.tone.as_ref().and_then(Value::as_str).and_then(Tone::parse),
        value: None,
    };
    if let Some(v) = cs.value {
        return Ok(Some(YLimit {
            value: Some(v),
            ..mk(v)
        }));
    }
    let note = if cs.kind == "limit" {
        "limit_unavailable"
    } else {
        "context_unavailable"
    };
    let expr = tn_charts::context_lines::line_expr(&cs.target, &cs.params, panel_matchers);
    let mut args = crate::query::QueryArgs::new(&expr);
    args.start = Some(meta.start_ms.to_string());
    args.end = Some(meta.end_ms.to_string());
    args.step = format_duration(meta.step_ms);
    args.source = meta.source.clone();
    args.actor = "system".into();
    let arc = app.arc();
    let fetched = app.block_on(crate::query::query(&arc, args)).and_then(|out| {
        let ds = out["dataset"].as_str().unwrap_or_default().to_string();
        let (m, result) = dataset_store::get(app, &ds)?;
        let hi = tn_charts::yview::value_stats(&result.buckets, &m.representation, m.n_min).hi;
        Ok((ds, hi))
    });
    let (ds, hi) = match fetched {
        Ok(x) => x,
        Err(AppError::Source(e)) => {
            notes.push(format!("{note}: {} could not be fetched ({})", cs.target, e.message));
            return Ok(None);
        }
        Err(AppError::Invalid(e)) => {
            notes.push(format!("{note}: {} could not be fetched ({e})", cs.target));
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let zero_unlimited = tn_model::pyjson::truthy(cs.params.get("zero_is_unlimited"));
    match hi {
        Some(h) if h <= 0.0 && zero_unlimited => {
            notes.push(format!(
                "{note}: {} is 0 here, which means unlimited, so no line is drawn",
                cs.target
            ));
            Ok(None)
        }
        None => {
            notes.push(format!("{note}: {} has no data under these labels", cs.target));
            Ok(None)
        }
        Some(h) => Ok(Some(YLimit {
            dataset: Some(ds),
            ..mk(h)
        })),
    }
}

/// `_reframes`: pack substitutions, and used-as-a-fraction-of-its-limit where a hard limit was
/// drawn for this panel.
fn reframes(
    app: &App,
    meta: &DatasetMeta,
    metric: &str,
    panel_matchers: &str,
    specs: &[crate::catalog_context::ContextSpec],
    lines: &[tn_charts::spec::YLimit],
) -> Vec<tn_charts::spec::YReframe> {
    use tn_charts::context_lines::{headroom, line_expr, percent_of_limit, swap_metric};
    use tn_charts::spec::{LineKind, ReframeKind, YReframe};
    let c = catalog();
    let mut out = Vec::new();
    for rule in tn_catalog::packs::builtin_packs().reframes_for(metric) {
        if !c.has_metric(app, &meta.source, &rule.replace_with) {
            continue;
        }
        if let Some(expr) = swap_metric(meta.expr.trim(), &rule.metric, &rule.replace_with) {
            out.push(YReframe {
                title: rule.title.clone(),
                reason: rule.reason.clone(),
                basis: rule.basis.clone(),
                expr,
                kind: ReframeKind::Substitute,
                unit: None,
            });
        }
    }
    for cs in specs {
        let drawn = lines.iter().any(|l| l.metric == cs.target && l.kind == LineKind::Limit);
        if cs.kind != "limit" || cs.value.is_some() || !drawn {
            continue;
        }
        let bound = line_expr(&cs.target, &cs.params, panel_matchers);
        let join_on: Option<Vec<String>> = cs
            .params
            .get("join_on")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect());
        let name = spec_label(cs)
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| cs.target.clone());
        out.push(YReframe {
            title: format!("show as % of {name}"),
            reason: "used as a fraction of its limit needs no second axis to be read".into(),
            basis: format!("{} {}: {}", cs.origin, cs.kind, cs.target),
            expr: percent_of_limit(meta.expr.trim(), &bound, join_on.as_deref()),
            kind: ReframeKind::PercentOfLimit,
            unit: Some("%".into()),
        });
        out.push(YReframe {
            title: format!("show headroom to {name}"),
            reason: "what is left carries the limit with it: no second line to compare against".into(),
            basis: format!("{} {}: {}", cs.origin, cs.kind, cs.target),
            expr: headroom(meta.expr.trim(), &bound, join_on.as_deref()),
            kind: ReframeKind::Headroom,
            unit: None,
        });
        break; // the strongest limit only
    }
    out
}

/// `_typical_range`: the catalog's observed range of a metric's values, for a y view.
fn typical_range(app: &App, source: &str, metric: &str) -> Result<Option<tn_charts::spec::YTypical>> {
    if !catalog().has_metric(app, source, metric) {
        return Ok(None);
    }
    let e = app.catalog_entry(source, metric)?;
    let Some(r) = e.fields.get("typical_range") else {
        return Ok(None);
    };
    let Some(v) = r.value.as_object() else {
        return Ok(None);
    };
    let q: Vec<f64> = v
        .get("q")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .map(|a| a.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_else(|| vec![0.01, 0.99]);
    let text = |x: Option<&Value>| match x {
        Some(Value::String(s)) => s.clone(),
        Some(v) => tn_model::pyjson::dumps(v),
        None => "?".to_string(),
    };
    let basis = format!(
        "p{}–p{} of {} samples ({} series) over a {} scan on {}; observed, not a bound",
        format_g(q[0] * 100.0, 6),
        format_g(q[1] * 100.0, 6),
        text(v.get("n")),
        text(v.get("series")),
        text(v.get("window")),
        &iso(r.ts_ms)[..10],
    );
    let num = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN);
    Ok(Some(tn_charts::spec::YTypical {
        lo: num("lo"),
        hi: num("hi"),
        label: "typical range".into(),
        basis,
    }))
}

/// `y_context`: what the catalog says about a time panel's y axis, recorded on the panel.
pub fn y_context(app: &App, panel_id: &str, actor: &str) -> Result<Option<YContext>> {
    let p = app.with(|con| panels::get(con, panel_id))?;
    let spec = ChartSpec::model_validate(&p.spec).map_err(pyd_err)?;
    let fleet = spec.layers.iter().all(|l| l.mark == Mark::Fleet);
    let lines = spec.layers.iter().all(|l| l.mark == Mark::LineEnvelope);
    if !(fleet || lines) || spec.signal.is_some() {
        return Ok(None);
    }
    let meta = dataset_store::meta(app, &p.dataset_ids[0])?;
    if meta.code_node().is_some() {
        return Ok(None);
    }
    let c = catalog();
    let mut ctx = YContext::default();
    let parts = selector_parts(&meta.expr);
    let metric = parts
        .as_ref()
        .map(|p| p.0.clone())
        .or_else(|| counter_rate_metric(&meta.expr));
    let catalogued = metric.as_ref().is_some_and(|m| c.has_metric(app, &meta.source, m));
    let mut unit: Option<(String, String)> = None;
    let derived = if parts.is_some() {
        None
    } else {
        derived_bounds(app, &meta)
    };
    if let Some(ab) = &spec.y.asserted_bounds {
        ctx.natural_lo = ab.lo;
        ctx.natural_hi = ab.hi;
        ctx.bounds = Some(bounds_text(ab.lo, ab.hi));
        ctx.bounds_origin = Some(ab.by.clone());
        ctx.bounds_basis = Some(format!("asserted by {}", ab.by));
    } else if let (Some(m), Some(_)) = (&metric, &parts) {
        if let Some((b, origin)) = c.bounds(app, &meta.source, m) {
            let (lo, hi) = natural_range(Some(&b));
            ctx.bounds = Some(b);
            ctx.bounds_origin = Some(origin);
            ctx.natural_lo = lo;
            ctx.natural_hi = hi;
        }
    } else if let Some(d) = &derived {
        ctx.natural_lo = Some(d.lo);
        ctx.natural_hi = Some(d.hi);
        ctx.bounds = Some(d.bounds.clone());
        ctx.bounds_origin = Some("rule".into());
        ctx.bounds_basis = Some(d.basis.clone());
        ctx.bounds_confidence = Some(d.confidence);
        unit = Some((d.unit.clone(), format!("rule: {}", d.basis)));
    } else if let Some(m) = &metric
        && c.facts(app, &meta.source, m).kind.as_deref() == Some("counter")
    {
        ctx.natural_lo = Some(0.0);
        ctx.bounds = Some("≥0".into());
        ctx.bounds_origin = Some("counter rate".into());
    }
    if ctx.bounds.is_none() && metric.is_none() {
        ctx.notes
            .push("natural_bounds_unknown: the expression is not a single metric".into());
    }
    if let Some((m, _)) = &parts {
        ctx.typical = typical_range(app, &meta.source, m)?;
    }
    if fleet {
        // the spread band shares the members' value axis: bounds apply (unless the fleet is
        // normalised to each member's median); limits and profiles are per series
        let normalised = spec.layers[0]
            .fleet
            .as_ref()
            .and_then(|f| f.get("normalise"))
            .and_then(Value::as_str)
            == Some("member");
        if normalised && ctx.bounds.is_some() {
            ctx = YContext::default();
            ctx.notes
                .push("natural_bounds_unknown: the fleet is normalised per member".into());
            unit = None;
        }
        set_y_context(app, &p, spec, &ctx, actor, unit)?;
        return Ok(Some(ctx));
    }
    // the catalog holds no context specs for an unknown metric: no lines, no reframes
    let specs = match (&metric, catalogued) {
        (Some(m), true) => app.catalog_context_specs(&meta.source, m)?,
        _ => vec![],
    };
    let level = parts.is_some(); // a plain selector; otherwise a rate of a counter (or nothing)
    let panel_matchers = parts
        .clone()
        .or_else(|| counter_rate_parts(&meta.expr))
        .map(|p| p.1)
        .unwrap_or_default();
    for cs in &specs {
        let applies = cs.params.get("applies_to").and_then(Value::as_str).unwrap_or("level");
        if metric.is_some() && applies == "rate" && level {
            continue; // a bound on the rate says nothing about the running total
        }
        if applies == "level" && !level {
            if cs.kind == "limit" {
                ctx.notes
                    .push("limit_unavailable: the physical limit bounds the metric itself, not its rate".into());
            }
            continue;
        }
        if let Some(line) = context_line(app, &meta, &panel_matchers, cs, &mut ctx.notes)? {
            ctx.lines.push(line);
        }
    }
    if let Some(m) = &metric {
        c.raise_context_gaps(app, &meta.source, m)?;
        ctx.reframes = reframes(app, &meta, m, &panel_matchers, &specs, &ctx.lines);
    }
    if spec.overlays.normal {
        if !app.compute.enabled() {
            ctx.notes.push("profile_unavailable: no compute server attached".into());
        } else {
            let mut notes = std::mem::take(&mut ctx.notes);
            let got = app.block_on(crate::profile_compute::y_profile(&app.arc(), &meta, &mut notes))?;
            ctx.notes = notes;
            ctx.profile = got.map(|v| tn_charts::spec::YProfile {
                lo: v["lo"].as_f64().unwrap_or(0.0),
                hi: v["hi"].as_f64().unwrap_or(0.0),
                label: v["label"].as_str().unwrap_or_default().to_string(),
            });
        }
    }
    set_y_context(app, &p, spec, &ctx, actor, unit)?;
    Ok(Some(ctx))
}

/// `WorkspaceService.set_y_context`.
fn set_y_context(
    app: &App,
    p: &Panel,
    mut spec: ChartSpec,
    ctx: &YContext,
    actor: &str,
    unit: Option<(String, String)>,
) -> Result<Panel> {
    if spec
        .layers
        .iter()
        .any(|l| !matches!(l.mark, Mark::LineEnvelope | Mark::Fleet))
    {
        return Err(AppError::invalid(format!(
            "y-views apply to time-series panels; {} is a heatmap/histogram with its own value-axis controls",
            p.id
        )));
    }
    spec.y.context = Some(ctx.clone());
    if let Some((u, why)) = unit
        && !spec
            .y
            .unit_provenance
            .as_deref()
            .unwrap_or("")
            .starts_with("provided by")
    {
        spec.y.unit = Some(u);
        spec.y.unit_provenance = Some(why);
    }
    spec.y.range_mode = if ctx.has_reference() {
        RangeMode::Reference
    } else {
        RangeMode::Data
    };
    let wid = app
        .with(|con| panels::owner(con, &p.id))?
        .ok_or_else(|| AppError::not_found(format!("panel {} not found", p.id)))?;
    let dumped = spec.model_dump();
    let payload = json!({
        "bounds": ctx.bounds,
        "bounds_origin": ctx.bounds_origin,
        "limit": ctx.limit().map(|l| l.metric.clone()),
        "lines": ctx.lines.iter().map(|l| format!("{}:{}", l.kind.as_str(), l.metric)).collect::<Vec<_>>(),
        "reframes": ctx.reframes.iter().map(|r| r.title.clone()).collect::<Vec<_>>(),
        "profile": ctx.profile.is_some(),
        "notes": ctx.notes,
    });
    app.tx(|tx| {
        let p = panels::set_spec(tx, &wid, &p.id, &dumped)?;
        app.log
            .append(tx, &wid, actor, "panel.y_context", Some(&p.id), payload)?;
        Ok(p)
    })
}

/// `seasonal_suggestion`: the cached operating profile has a daily/weekly seasonal model.
pub fn seasonal_suggestion(app: &App, dataset_id: &str, mark: &str) -> Result<Option<String>> {
    let meta = dataset_store::meta(app, dataset_id)?;
    if mark != "auto" || meta.representation != "bucket_agg" || meta.derived.is_some() || meta.code_node().is_some() {
        return Ok(None);
    }
    let periods = crate::profiles::periods(app, &meta.source, &meta.expr)?;
    if !periods.iter().any(|p| p == "hour_of_day" || p == "hour_of_week") {
        return Ok(None);
    }
    let cyc = if periods.iter().any(|p| p == "hour_of_week") {
        "week"
    } else {
        "day"
    };
    Ok(Some(format!(
        "the operating profile is seasonal ({}): ask whether now is unusual for this time of {cyc} with \
         compare_seasonal(\"{dataset_id}\")",
        periods.join(", ")
    )))
}

/// The MCP `show` answer: {panel, url, warnings, reused?, auto?, drawn_dataset?,
/// y_range_notes?, reframings?, context?, suggest?}.
pub fn tool_answer(
    app: &App,
    res: &ShowResult,
    url: String,
    ctx: Option<&YContext>,
    dataset_id: &str,
    mark: &str,
) -> Result<Value> {
    let mut out = Map::new();
    out.insert("panel".into(), json!(res.panel.id));
    out.insert("url".into(), json!(url));
    out.insert(
        "warnings".into(),
        json!(res.issues.iter().map(|i| i.message.clone()).collect::<Vec<_>>()),
    );
    if res.reused {
        out.insert("reused".into(), json!(true));
    }
    if let Some(a) = res.panel.spec.get("auto").filter(|a| crate::pyjson::truthy(Some(a))) {
        out.insert(
            "auto".into(),
            json!({"transform": a["transform"], "from": a["source_dataset"], "reason": a["reason"]}),
        );
        out.insert("drawn_dataset".into(), json!(res.panel.dataset_ids[0]));
    }
    if let Some(c) = ctx {
        if !c.notes.is_empty() {
            out.insert("y_range_notes".into(), json!(c.notes));
        }
        if !c.reframes.is_empty() {
            out.insert(
                "reframings".into(),
                json!(
                    c.reframes
                        .iter()
                        .enumerate()
                        .map(|(i, r)| json!({"index": i, "title": r.title, "reason": r.reason, "basis": r.basis}))
                        .collect::<Vec<_>>()
                ),
            );
        }
        if !c.lines.is_empty() {
            out.insert(
                "context".into(),
                json!(c
                    .lines
                    .iter()
                    .map(|l| json!({"kind": l.kind.as_str(), "line": l.label.clone().unwrap_or_else(|| l.metric.clone()),
                                    "origin": l.origin, "basis": l.basis}))
                    .collect::<Vec<_>>()),
            );
        }
    }
    if let Some(hint) = seasonal_suggestion(app, dataset_id, mark)? {
        out.insert("suggest".into(), json!(hint));
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_text_as_python() {
        assert_eq!(bounds_text(Some(0.0), Some(1.0)), "[0,1]");
        assert_eq!(bounds_text(Some(0.0), None), "≥0");
        assert_eq!(bounds_text(Some(2.0), Some(5.5)), "[2, 5.5]");
        assert_eq!(bounds_text(None, Some(3.0)), "[-∞, 3]");
    }

    #[test]
    fn compute_features_as_python() {
        let f = |xs: &[&str]| -> Vec<String> { xs.iter().map(|s| s.to_string()).collect() };
        assert_eq!(show_features(Some(&f(&["normal", " none"]))).ok(), Some(f(&["normal"])));
        let e = show_features(Some(&f(&["marginal", "filter"]))).err().unwrap();
        assert_eq!(
            e.message(),
            "show(compute=...) opts in to normal only; filter: use filter(); marginal: use show_marginal"
        );
        let e = parse_features(Some(&f(&["bogus"]))).err().unwrap();
        assert_eq!(
            e.message(),
            "unknown compute feature 'bogus': the panel compute features are marginal, filter, normal, analysis (or \
             'none' for the render core only)"
        );
    }

    #[test]
    fn compute_unavailable_text() {
        let e = AppError::compute_unavailable(&["analysis"], "show it with mark auto");
        assert_eq!(
            e.message(),
            "compute_unavailable: analysis needs a compute server and none is attached; show it with mark auto to draw \
             the plain chart"
        );
    }
}
