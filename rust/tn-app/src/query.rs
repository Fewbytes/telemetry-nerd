//! The query pipeline (port of `TelemetryService.query`, `_query_es`, `query_distribution`,
//! `fraction_over` and the classification part of `split_outcome` in `core/service.py`).
//!
//! Source I/O runs on the async runtime; every store call (datasets, workspace.db, the catalog
//! hooks) runs inside `App::blocking`, never across an await.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Map, Value, json};
use tn_charts::mergeability::NONMERGEABLE_CAVEAT;
use tn_model::companions::{SOURCE_AGGREGATED, settle_unobserved};
use tn_model::dataset::DatasetMeta;
use tn_model::distlod::window_histogram;
use tn_model::distribution::{ColumnRow, DIST_N_MIN, DistRow};
use tn_model::exprkind::{self, QUANTILE_HINT};
use tn_model::fraction::{self, Z95, comparison, wilson};
use tn_model::member_gaps::{MemberGap, member_gaps, presence_expr};
use tn_model::outcome::{OUTCOME_LABELS, candidate_labels, classify};
use tn_model::pyjson::{self, repr_str, round_sig};
use tn_model::series::{Bucket, FetchResult};
use tn_model::series_interval::{self as si, MAX_SPACING_PROBES};
use tn_model::time::{TimeRange, format_duration, iso, parse_duration, parse_time, round_half_even};
use tn_sources::promql::PromQlSource;
use tn_sources::{QueryLanguage, SourceError, SourceRef};

use crate::app::App;
use crate::catalog_hooks::{catalog_facts, family_known};
use crate::dataset_store::{self, PutOptions};
use crate::error::{AppError, Result};
use crate::summary::{absence_note, summarize_distribution, time_summary};

pub const MAX_BUCKETS_PER_QUERY: i64 = 50_000;
pub const DIST_TARGET_COLUMNS: i64 = 300;
const NICE_STEPS: [&str; 17] = [
    "1s", "2s", "5s", "10s", "15s", "30s", "1m", "2m", "5m", "10m", "15m", "30m", "1h", "2h", "6h", "12h", "1d",
];

/// `auto_step`: the first nice step at least span/target and the series interval.
pub fn auto_step(rng: TimeRange, resolution_ms: i64, target_buckets: i64) -> i64 {
    let span = (rng.end_ms - rng.start_ms) as f64 / target_buckets as f64;
    let wanted = if (resolution_ms as f64) > span {
        resolution_ms as f64
    } else {
        span
    };
    let steps: Vec<i64> = NICE_STEPS
        .iter()
        .map(|s| parse_duration(s).expect("nice step"))
        .collect();
    steps
        .iter()
        .copied()
        .find(|s| *s as f64 >= wanted)
        .unwrap_or(*steps.last().expect("steps"))
}

/// Align the range to the step and refuse more than MAX_BUCKETS_PER_QUERY of them.
pub fn align_within_limit(rng: TimeRange, step_ms: i64, noun: &str) -> Result<TimeRange> {
    let rng = rng.align(step_ms);
    let count = (rng.end_ms - rng.start_ms).div_euclid(step_ms) + 1;
    if count > MAX_BUCKETS_PER_QUERY {
        return Err(AppError::Source(SourceError::limit(
            format!("{count} {noun} exceeds {MAX_BUCKETS_PER_QUERY} per query"),
            "use a coarser step or a shorter range",
        )));
    }
    Ok(rng)
}

/// the expression of a code output as stored (`code:<node>/<name>`); never PromQL
pub fn is_code_expr(expr: &str) -> bool {
    static CODE_EXPR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^code:[A-Za-z0-9][A-Za-z0-9_-]{0,63}/[a-z][a-z0-9_]{0,63}$").expect("regex")
    });
    let s = tn_model::pytext::strip(expr);
    // Python `$` also matches before a trailing newline
    CODE_EXPR.is_match(s) || s.strip_suffix('\n').is_some_and(|t| CODE_EXPR.is_match(t))
}

/// `refuse_requery`: a code output is fixed data that `what` would have to fetch again.
pub fn refuse_requery(meta: &DatasetMeta, what: &str) -> Result<()> {
    refuse_requery_hint(meta, what, "")
}

/// `refuse_requery(meta, what, hint)`: as [`refuse_requery`] with the caller's hint.
pub fn refuse_requery_hint(meta: &DatasetMeta, what: &str, hint: &str) -> Result<()> {
    if meta.code_node().is_none() {
        return Ok(());
    }
    let p = meta.producer.clone().unwrap_or(json!({}));
    let output = p.get("output").map(pyjson::py_repr).unwrap_or_else(|| "None".into());
    let node = p.get("node").map(pyjson::py_str).unwrap_or_else(|| "None".into());
    let hint = if hint.is_empty() {
        "run the op on the code's input datasets, or compute it in the code over inputs that cover it"
    } else {
        hint
    };
    Err(AppError::invalid(format!(
        "{} is output {output} of code node {node}: fixed data, not a source query, so {what} cannot fetch it again \
         (hint: {hint})",
        meta.id
    )))
}

/// `get_default_range`: the `start` new panels default to (the workspace's setting).
pub fn default_range(app: &App) -> Result<String> {
    let wid = app.active();
    let raw: Option<String> = app.with(|con| {
        Ok(rusqlite::OptionalExtension::optional(con.query_row(
            "SELECT settings FROM workspaces WHERE id = ?1",
            [&wid],
            |r| r.get(0),
        ))?)
    })?;
    let settings: Value = raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or(Value::Null);
    Ok(match settings.get("default_range") {
        None => "now-1h".into(),
        Some(v) => pyjson::py_str(v),
    })
}

/// `_semantics_flags(src)`: source semantics the dataset needs when read back.
pub fn semantics_flags(src: &SourceRef) -> Map<String, Value> {
    let mut out = Map::new();
    let prom = src.as_any().downcast_ref::<PromQlSource>();
    if let Some(p) = prom
        && p.semantics().post_gap_increase_spike.value
    {
        out.insert("post_gap_increase_spike".into(), json!(true));
    }
    let origin = src.resolution_origin();
    if matches!(origin.as_deref(), Some("configured") | Some("learned")) {
        out.insert("series_interval_known".into(), json!(true));
    }
    match origin.as_deref() {
        Some("configured") => {
            out.insert("series_interval_exact".into(), json!(true));
        }
        Some("learned") => {
            let jobs: Map<String, Value> = prom
                .map(|p| p.job_resolution_ms())
                .unwrap_or_default()
                .into_iter()
                .map(|(k, v)| (k, json!(v)))
                .collect();
            out.insert("series_interval_by_job_ms".into(), Value::Object(jobs));
        }
        _ => {}
    }
    out
}

/// `query_series_interval(src, expr, now)`: (series interval, how it was chosen); the metric
/// spacing probes run only where Python's would (a mixed source, at most MAX_SPACING_PROBES
/// uncached metrics).
pub async fn query_series_interval(src: &SourceRef, expr: &str, now_ms: i64) -> (i64, Option<Value>) {
    let source_ms = src.resolution_ms();
    let Some(prom) = src.as_any().downcast_ref::<PromQlSource>() else {
        return (source_ms, None);
    };
    let jobs = prom.job_resolution_ms();
    let origin = src.resolution_origin();
    let is_mixed = si::mixed(origin.as_deref(), true, &jobs);
    if !is_mixed {
        return (source_ms, None);
    }
    let (names, _) = si::expr_metrics(expr);
    let cached: HashSet<String> = names
        .iter()
        .flatten()
        .filter(|m| prom.cached_metric_spacing(m, now_ms).is_some())
        .cloned()
        .collect();
    let mut probed: HashMap<String, si::MetricSpacing> = HashMap::new();
    if let Some(names) = &names {
        let uncached = names.iter().filter(|m| !cached.contains(*m)).count();
        if uncached <= MAX_SPACING_PROBES {
            let found = futures::future::join_all(names.iter().map(|m| prom.metric_spacing(m, now_ms))).await;
            for (m, sp) in names.iter().zip(found) {
                probed.insert(m.clone(), si::MetricSpacing { ms: sp.ms, why: sp.why });
            }
        }
    }
    let (ms, prov) = si::query_series_interval(source_ms, is_mixed, &jobs, expr, &|m| cached.contains(m), &mut |m| {
        probed.get(m).cloned().unwrap_or(si::MetricSpacing {
            ms: None,
            why: "not probed".into(),
        })
    });
    (ms, prov.map(|p| p.to_json()))
}

/// `_fetch_at`: fetch at the query's series interval (only a mixed source is given another).
pub async fn fetch_at(
    src: &SourceRef,
    expr: &str,
    rng: TimeRange,
    step_ms: i64,
    res_ms: i64,
) -> std::result::Result<FetchResult, SourceError> {
    let res = if res_ms == src.resolution_ms() {
        None
    } else {
        Some(res_ms)
    };
    src.fetch(expr, rng, step_ms, res).await
}

/// `attach_counts(values, counts)`: each value's n from the count query (rounded half-even).
pub fn attach_counts(values: FetchResult, counts: &FetchResult) -> FetchResult {
    let mut n: HashMap<(&str, i64), Vec<Option<f64>>> = HashMap::new();
    for b in &counts.buckets {
        n.entry((b.series_id.as_str(), b.ts_ms))
            .or_default()
            .push(b.avg.filter(|x| !x.is_nan()));
    }
    let mut buckets: Vec<Bucket> = vec![];
    for b in &values.buckets {
        let to_count = |x: Option<f64>| Some(x.map_or(0, |v| round_half_even(v) as i64));
        match n.get(&(b.series_id.as_str(), b.ts_ms)) {
            None => buckets.push(Bucket {
                count: to_count(None),
                ..b.clone()
            }),
            Some(list) => {
                for x in list {
                    buckets.push(Bucket {
                        count: to_count(*x),
                        ..b.clone()
                    });
                }
            }
        }
    }
    buckets.sort_by(|a, b| a.series_id.cmp(&b.series_id).then(a.ts_ms.cmp(&b.ts_ms)));
    let mut failed = values.failed.clone();
    for f in &counts.failed {
        if !failed.contains(f) {
            failed.push(f.clone());
        }
    }
    let mut dedup_failed = vec![];
    for f in failed {
        if !dedup_failed.contains(&f) {
            dedup_failed.push(f);
        }
    }
    let mut notes: Vec<String> = vec![];
    for x in values.notes.iter().chain(&counts.notes) {
        if !notes.contains(x) {
            notes.push(x.clone());
        }
    }
    FetchResult {
        buckets,
        series: values.series,
        partial: values.partial,
        failed: dedup_failed,
        notes,
        stale_ended: None,
        reset_cells: None,
    }
}

/// `workspaces.note_source(name)` and the `dataset.created` event, once the query succeeded,
/// in `wid`: the workspace active when the call came in, not when the fetch finished (a switch
/// while a query is in flight must not move its dataset into the other workspace).
fn note_and_log(app: &App, wid: &str, source: &str, actor: &str, dataset: &str, payload: Value) -> Result<()> {
    let wid = wid.to_string();
    let spec = if source == "default" {
        None
    } else {
        app.sources.spec(source).map(|s| s.dump())
    };
    app.tx(|tx| {
        if let Some(spec) = spec {
            let mut sources = crate::workspaces::sources_json(tx, &wid)?;
            if sources.get(source) != Some(&spec) {
                sources.insert(source.to_string(), spec);
                tx.execute(
                    "UPDATE workspaces SET sources = ?1 WHERE id = ?2",
                    rusqlite::params![pyjson::dumps(&Value::Object(sources)), wid],
                )?;
            }
        }
        app.log
            .append(tx, &wid, actor, "dataset.created", Some(dataset), payload)?;
        Ok(())
    })
}

fn parse_range(start: &str, end: &str, now: i64) -> Result<TimeRange> {
    Ok(TimeRange::new(parse_time(start, now)?, parse_time(end, now)?)?)
}

/// `_expand_families`: a name-template family where a metric goes selects all its members.
fn expand_families(app: &App, expr: &str, source: &str, flavor: &str) -> Result<String> {
    if !expr.contains(tn_model::family_query::SLOT) {
        return Ok(expr.to_string());
    }
    let keeps = flavor == "victoriametrics";
    match tn_model::family_query::rewrite(expr, &|t| family_known(app, source, t), keeps) {
        Ok((out, _)) => Ok(out),
        Err(e) => Err(AppError::Source(SourceError::hinted(
            e.0,
            "see the catalog family for the members",
        ))),
    }
}

/// The arguments of `TelemetryService.query`.
#[derive(Clone, Debug)]
pub struct QueryArgs {
    pub expr: String,
    pub start: Option<String>,
    pub end: Option<String>,
    pub step: String,
    pub source: String,
    pub actor: String,
    pub allow_nonmergeable: bool,
    /// (ms, provenance) the expression is read at, pinned by the caller (check_littles_law's
    /// grid); None measures it
    pub series_interval: Option<(i64, Option<Value>)>,
    /// what an op fetched the dataset for (`{"role": "baseline_history", "for": d}`): labels the
    /// dataset.created event and the summary
    pub purpose: Option<Value>,
}

impl QueryArgs {
    pub fn new(expr: &str) -> QueryArgs {
        QueryArgs {
            expr: expr.into(),
            start: None,
            end: None,
            step: "auto".into(),
            source: "default".into(),
            actor: "claude".into(),
            allow_nonmergeable: false,
            series_interval: None,
            purpose: None,
        }
    }
}

/// `TelemetryService.query`: fetch `expr` as a dataset; `{dataset, summary}`.
pub async fn query(app: &Arc<App>, a: QueryArgs) -> Result<Value> {
    // pinned at entry (see note_and_log)
    let wid = app.active();
    // a session that queries usually analyzes: one worker imports meanwhile (spec 2.2)
    app.compute.prewarm_once();
    if is_code_expr(&a.expr) {
        return Err(AppError::Source(SourceError::hinted(
            format!(
                "{} names a code output (fixed data), not a source query",
                tn_model::pytext::strip(&a.expr)
            ),
            "pass the output's dataset handle to show or the op instead of its expr",
        )));
    }
    let start = match a.start.clone().filter(|s| !s.is_empty()) {
        Some(s) => s,
        None => app.blocking(default_range).await?,
    };
    let end = a.end.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "now".into());
    let src = app.source(&a.source)?;
    if src.query_language() == QueryLanguage::EsDsl {
        return query_es(app, &wid, src, &a, &start, &end).await;
    }
    crate::sources::ensure_resolution(app, &a.source).await?;
    let expr = {
        let (e, s, f) = (a.expr.clone(), a.source.clone(), src.flavor().to_string());
        app.blocking(move |app| expand_families(app, &e, &s, &f)).await?
    };
    let now = app.now_ms();
    let rng = parse_range(&start, &end, now)?;
    let (res_ms, interval_basis) = match a.series_interval.clone() {
        Some(pinned) => pinned,
        None => query_series_interval(&src, &expr, now).await,
    };
    let step_ms = if a.step == "auto" {
        auto_step(rng, res_ms, 600)
    } else {
        parse_duration(&a.step)?
    };
    if step_ms <= 0 {
        return Err(AppError::Source(SourceError::hinted(
            format!("step must be positive, got {}", repr_str(&a.step)),
            "use `auto` or a positive duration like 30s, 1m, 5m",
        )));
    }
    let rng = align_within_limit(rng, step_ms, "buckets")?;
    let raw_expr = expr;
    let mut expr = exprkind::expand(&raw_expr, res_ms, res_ms);
    let mut info = exprkind::analyze(&expr)?;
    if info.quantile.is_some() {
        expr = exprkind::expand(&raw_expr, step_ms, res_ms);
        info = exprkind::analyze(&expr)?;
    }
    if let Some(problem) = &info.problem {
        return Err(AppError::Source(SourceError::hinted(problem.clone(), QUANTILE_HINT)));
    }
    let violations = {
        let (e, s, allow) = (expr.clone(), src.name().to_string(), a.allow_nonmergeable);
        app.blocking(move |app| {
            Ok(tn_charts::units::nonmergeable_uses(
                &e,
                &|m| catalog_facts(app, &s, m),
                allow,
            )?)
        })
        .await?
    };
    if let Some(v) = violations.first()
        && !a.allow_nonmergeable
    {
        return Err(AppError::Source(SourceError::hinted(
            format!("{}: {}", v.metric, v.reason.clone().unwrap_or_else(|| "None".into())),
            "recompute from the merged histogram/raw data, or pass allow_nonmergeable=true to chart it anyway with a caveat",
        )));
    }
    let nonmergeable_caveats: Vec<String> = violations
        .iter()
        .filter_map(|v| v.caveat.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut representation = "bucket_agg".to_string();
    let (mut q, mut n_min, mut histogram) = (None, None, None);
    let mut gaps: Vec<MemberGap> = vec![];
    let sem = semantics_flags(&src);
    let result = if info.quantile.is_none() {
        // a finer subquery step than the source's has its own cache entries
        let ident = if res_ms == src.resolution_ms() {
            src.identity()
        } else {
            format!("{}|res{res_ms}", src.identity())
        };
        let (s2, e2) = (src.clone(), expr.clone());
        let result = app
            .cache
            .get(app, &ident, &expr, rng, step_ms, move |r| {
                let (s, e) = (s2.clone(), e2.clone());
                Box::pin(async move { fetch_at(&s, &e, r, step_ms, res_ms).await })
            })
            .await?;
        let result = settle_unobserved(result, &expr, rng.start_ms, rng.end_ms, step_ms, res_ms, &sem)?;
        gaps = member_gaps_of(&src, &expr, rng, step_ms, res_ms).await;
        result
    } else {
        let qx = info.quantile.clone().expect("quantile");
        representation = "quantile".into();
        q = qx.q;
        if let Some(hs) = exprkind::histogram_source(&expr)? {
            histogram = Some(json!({"selector": hs.selector, "by": hs.by}));
        }
        let (s2, e2) = (src.clone(), expr.clone());
        let values_key = format!("values|{expr}");
        let mut result = app
            .cache
            .get(app, &src.identity(), &values_key, rng, step_ms, move |r| {
                let (s, e) = (s2.clone(), e2.clone());
                Box::pin(async move { s.fetch_values(&e, r, step_ms).await })
            })
            .await?;
        if let Some(count_expr) = qx.count_expr.clone() {
            let s3 = src.clone();
            let ce = count_expr.clone();
            let counts = app
                .cache
                .get(
                    app,
                    &src.identity(),
                    &format!("values|{count_expr}"),
                    rng,
                    step_ms,
                    move |r| {
                        let (s, e) = (s3.clone(), ce.clone());
                        Box::pin(async move { s.fetch_values(&e, r, step_ms).await })
                    },
                )
                .await?;
            result = attach_counts(result, &counts);
            n_min = match q {
                Some(qv) => Some(exprkind::min_samples(qv)?),
                None => None,
            };
        }
        result
    };
    let src_name = src.name().to_string();
    let (actor, source, purpose) = (a.actor.clone(), a.source.clone(), a.purpose.clone());
    app.blocking(move |app| {
        let meta = dataset_store::put(
            app,
            &src_name,
            &expr,
            rng,
            step_ms,
            res_ms,
            &result,
            PutOptions {
                representation: Some(representation),
                quantile: q,
                n_min,
                histogram,
                semantics_flags: sem,
                member_gaps: gaps
                    .iter()
                    .map(|g| json!([g.member, g.start_ms, g.end_ms, g.reporting, g.total]))
                    .collect(),
                series_interval: interval_basis,
                ..Default::default()
            },
        )?;
        let mut summary = time_summary(app, &meta, &result, now, None)?;
        if summary.get("series_count") == Some(&json!(0)) {
            let note = absence_note(&src_name, &expr, summary.get("range"));
            summary.insert("empty_result".into(), json!(note));
        }
        if !nonmergeable_caveats.is_empty() {
            if let Some(Value::Array(c)) = summary.get_mut("caveats") {
                c.push(json!(NONMERGEABLE_CAVEAT));
            }
            let uses: Vec<String> = violations.iter().map(|v| format!("{}({})", v.op, v.metric)).collect();
            summary.insert(
                "nonmergeable".into(),
                json!({"uses": uses, "explanation": nonmergeable_caveats[0]}),
            );
        }
        let mut payload = json!({"expr": expr});
        if let Some(p) = purpose.clone() {
            payload["purpose"] = p.clone();
            summary.insert("purpose".into(), p);
        }
        note_and_log(app, &wid, &source, &actor, &meta.id, payload)?;
        Ok(json!({"dataset": meta.id, "summary": summary}))
    })
    .await
}

/// `_member_gaps`: members of an aggregating `expr` that were silent while others reported; a
/// refused presence query leaves them unknown (the generic caveat stands in).
async fn member_gaps_of(src: &SourceRef, expr: &str, rng: TimeRange, step_ms: i64, res_ms: i64) -> Vec<MemberGap> {
    let presence = if SOURCE_AGGREGATED.is_match(expr) {
        presence_expr(expr)
    } else {
        None
    };
    let Some(presence) = presence else {
        return vec![];
    };
    match fetch_at(src, &presence, rng, step_ms, res_ms).await {
        Ok(r) => member_gaps(&r, step_ms),
        Err(_) => vec![],
    }
}

/// `_query_es`: an Elasticsearch/OpenSearch query (the native request body; no PromQL pipeline,
/// no series cache).
async fn query_es(app: &Arc<App>, wid: &str, src: SourceRef, a: &QueryArgs, start: &str, end: &str) -> Result<Value> {
    use tn_sources::esquery::{EsQuery, Form};
    let qy = EsQuery::parse(&a.expr)?;
    if qy.form == Form::Histogram {
        return Err(AppError::Source(SourceError::hinted(
            "a histogram aggregation is a distribution, not a time series",
            "use query_distribution(selector=<this expr>, source=...) for counts per value bucket",
        )));
    }
    let now = app.now_ms();
    let rng = parse_range(start, end, now)?;
    let res = src.resolution_ms();
    let step_ms = if a.step == "auto" {
        auto_step(rng, res, 600)
    } else {
        parse_duration(&a.step)?
    };
    if step_ms < res {
        return Err(AppError::Source(SourceError::hinted(
            format!(
                "step {} is finer than source {} accepts ({})",
                format_duration(step_ms),
                repr_str(src.name()),
                format_duration(res)
            ),
            format!("use step >= {} or auto", format_duration(res)),
        )));
    }
    let rng = align_within_limit(rng, step_ms, "buckets")?;
    let mut caveats: Vec<String> = vec![];
    let (mut representation, mut qv, mut n_min) = ("bucket_agg".to_string(), None, None);
    let result = if qy.form == Form::Percentile {
        representation = "quantile".into();
        qv = qy.q;
        n_min = match qy.q {
            Some(q) => Some(exprkind::min_samples(q)?),
            None => None,
        };
        caveats.push("approximate_percentile".into());
        src.fetch_values(&a.expr, rng, step_ms).await?
    } else {
        if matches!(qy.form, Form::Rate | Form::FieldRate) {
            caveats.push("zero_is_no_documents".into());
        }
        src.fetch(&a.expr, rng, step_ms, None).await?
    };
    let sem = semantics_flags(&src);
    let src_name = src.name().to_string();
    let (expr, actor, source, purpose) = (a.expr.clone(), a.actor.clone(), a.source.clone(), a.purpose.clone());
    let wid = wid.to_string();
    app.blocking(move |app| {
        let meta = dataset_store::put(
            app,
            &src_name,
            &expr,
            rng,
            step_ms,
            res,
            &result,
            PutOptions {
                representation: Some(representation),
                quantile: qv,
                n_min,
                semantics_flags: sem,
                caveats,
                query_language: Some("es_dsl".into()),
                ..Default::default()
            },
        )?;
        let mut summary = time_summary(app, &meta, &result, now, None)?;
        if summary.get("series_count") == Some(&json!(0)) {
            let note = absence_note(&src_name, &expr, summary.get("range"));
            summary.insert("empty_result".into(), json!(note));
        }
        let mut payload = json!({"expr": expr});
        if let Some(p) = purpose.clone() {
            payload["purpose"] = p.clone();
            summary.insert("purpose".into(), p);
        }
        note_and_log(app, &wid, &source, &actor, &meta.id, payload)?;
        Ok(json!({"dataset": meta.id, "summary": summary}))
    })
    .await
}

/// The arguments of `TelemetryService.query_distribution`.
#[derive(Clone, Debug)]
pub struct DistributionArgs {
    pub selector: String,
    pub by: Vec<String>,
    pub start: String,
    pub end: String,
    pub step: String,
    pub source: String,
    pub actor: String,
}

/// `TelemetryService.query_distribution`: a histogram as counts per value bucket per step.
pub async fn query_distribution(app: &Arc<App>, a: DistributionArgs) -> Result<Value> {
    // pinned at entry (see note_and_log)
    let wid = app.active();
    let src = app.source(&a.source)?;
    crate::sources::ensure_resolution(app, &a.source).await?;
    let now = app.now_ms();
    let rng = parse_range(&a.start, &a.end, now)?;
    let es = src.query_language() == QueryLanguage::EsDsl;
    let (res_ms, interval_basis) = query_series_interval(&src, &a.selector, now).await;
    let floor = if es { res_ms } else { 2 * res_ms };
    let step_ms = if a.step == "auto" {
        auto_step(rng, floor, DIST_TARGET_COLUMNS)
    } else {
        parse_duration(&a.step)?
    };
    if step_ms < floor {
        let what = if es {
            format!("the finest query step ({})", format_duration(floor))
        } else {
            format!("two series intervals ({})", format_duration(floor))
        };
        return Err(AppError::Source(SourceError::hinted(
            format!("step {} is shorter than {what}", format_duration(step_ms)),
            format!(
                "use step >= {} or auto{}",
                format_duration(floor),
                if es {
                    ""
                } else {
                    "; counts come from increase() per step"
                }
            ),
        )));
    }
    let rng = align_within_limit(rng, step_ms, "columns")?;
    let dist = src.fetch_histogram(&a.selector, &a.by, rng, step_ms).await?;
    let src_name = src.name().to_string();
    let language = src.query_language().as_str();
    let histogram = json!({"selector": tn_model::pytext::strip(&a.selector), "by": a.by});
    let (actor, source) = (a.actor.clone(), a.source.clone());
    app.blocking(move |app| {
        let meta = dataset_store::put_distribution(
            app,
            &src_name,
            rng,
            step_ms,
            res_ms,
            &dist,
            Some(histogram),
            DIST_N_MIN,
            language,
            interval_basis,
        )?;
        let mut summary = summarize_distribution(app, &meta, &dist, now)?;
        if summary.get("series_count") == Some(&json!(0)) {
            let note = absence_note(&src_name, &meta.expr, summary.get("range"));
            summary.insert("empty_result".into(), json!(note));
        }
        note_and_log(app, &wid, &source, &actor, &meta.id, json!({"expr": meta.expr}))?;
        Ok(json!({"dataset": meta.id, "summary": summary}))
    })
    .await
}

fn edge_text(v: f64) -> Value {
    if v.is_infinite() {
        json!(if v > 0.0 { "+Inf" } else { "-Inf" })
    } else {
        json!(v)
    }
}

fn sig4(v: f64) -> Value {
    json!(round_sig(v, 4))
}

type Labelled = (String, Map<String, Value>);

/// `series_labels`: series id -> labels, in the series table's order.
fn series_labels(series: &[tn_model::series::SeriesRow]) -> Vec<(String, Map<String, Value>)> {
    let mut out: Vec<(String, Map<String, Value>)> = vec![];
    for s in series {
        let labels = s.labels_map();
        match out.iter_mut().find(|(id, _)| *id == s.series_id) {
            Some(e) => e.1 = labels,
            None => out.push((s.series_id.clone(), labels)),
        }
    }
    out
}

/// `TelemetryService.fraction_over`: P(X > x) over a window of a distribution dataset.
pub fn fraction_over(
    app: &App,
    dataset_id: &str,
    x: f64,
    start: Option<&str>,
    end: Option<&str>,
    by_series: bool,
) -> Result<Value> {
    let (meta, dist) = dataset_store::get_distribution(app, dataset_id)?;
    let now = app.now_ms();
    let w0 = match start {
        None => meta.start_ms - meta.step_ms,
        Some(s) => parse_time(s, now)?,
    };
    let w1 = match end {
        None => meta.end_ms,
        Some(e) => parse_time(e, now)?,
    };
    if w1 <= w0 {
        return Err(AppError::invalid("window end must be after its start"));
    }
    let (rows, cols, labels): (Vec<DistRow>, Vec<ColumnRow>, Vec<Labelled>) = if by_series {
        (dist.rows.clone(), dist.columns.clone(), series_labels(&dist.series))
    } else {
        let rows = dist
            .rows
            .iter()
            .map(|r| DistRow {
                series_id: "all".into(),
                ..r.clone()
            })
            .collect();
        // one column per step: counts are additive across series
        let mut by_ts: Vec<(i64, Vec<f64>)> = vec![];
        let mut at: HashMap<i64, usize> = HashMap::new();
        for c in &dist.columns {
            match at.get(&c.ts_ms) {
                Some(&i) => by_ts[i].1.push(c.n),
                None => {
                    at.insert(c.ts_ms, by_ts.len());
                    by_ts.push((c.ts_ms, vec![c.n]));
                }
            }
        }
        let cols = by_ts
            .into_iter()
            .map(|(ts, ns)| ColumnRow {
                ts_ms: ts,
                series_id: "all".into(),
                n: tn_model::pytext::kahan_sum(ns),
            })
            .collect();
        (rows, cols, vec![("all".to_string(), Map::new())])
    };
    let hists: HashMap<String, tn_model::distlod::WindowHist> = window_histogram(&rows, &cols, meta.step_ms, w0, w1)
        .into_iter()
        .collect();
    let n_min = meta.n_min.unwrap_or(0) as f64;
    let mut out = vec![];
    for (sid, lb) in labels {
        let h = hists.get(&sid);
        let r = h.and_then(|h| fraction::fraction_over(&h.lo, &h.hi, &h.c, x));
        let (Some(h), Some(r)) = (h, r) else {
            out.push(json!({"labels": lb, "n": 0, "fraction": null, "caveats": ["no_data"]}));
            continue;
        };
        let lo_ci = wilson(r.above, r.n, Z95).0;
        let hi_ci = wilson(r.above + r.inside, r.n, Z95).1;
        let exact = r.exact();
        let value = if exact { r.lo() } else { (r.lo() + r.hi()) / 2.0 };
        let mut res = Map::new();
        res.insert("labels".into(), Value::Object(lb));
        res.insert("window".into(), json!([iso(h.start_ms), iso(h.end_ms)]));
        res.insert("steps".into(), json!(h.columns));
        res.insert("n".into(), sig4(r.n));
        res.insert("exact".into(), json!(exact));
        res.insert(
            "fraction".into(),
            if exact {
                sig4(r.lo())
            } else {
                json!([sig4(r.lo()), sig4(r.hi())])
            },
        );
        res.insert(
            "count_over".into(),
            if exact {
                sig4(r.above)
            } else {
                json!([sig4(r.above), sig4(r.above + r.inside)])
            },
        );
        res.insert("ci95".into(), json!([sig4(lo_ci), sig4(hi_ci)]));
        res.insert(
            "caveats".into(),
            if r.n < n_min { json!(["low_count"]) } else { json!([]) },
        );
        res.insert(
            "evidence".into(),
            json!({
                "kind": "statistic", "dataset": dataset_id, "name": "fraction_over",
                "value": value, "interval": [lo_ci, hi_ci], "exact": false,
                "method": "bucket counts + Wilson 95%",
                "params": {"x": x, "n": r.n, "exact_at_edge": exact},
            }),
        );
        if !exact && let Some((blo, bhi)) = r.bucket {
            res.insert("inside_bucket".into(), json!([edge_text(blo), edge_text(bhi)]));
        }
        out.push(Value::Object(res));
    }
    let mut result = json!({
        "dataset": dataset_id,
        "x": x,
        "compare": comparison(dist.scheme.lower_inclusive()),
        "series": out,
    });
    crate::uncertainty::mark_statistics(app, &mut result, &[dataset_id.to_string()])?;
    Ok(result)
}

/// `TelemetryService.split_outcome`: classify the outcome label, then query and show the
/// successful and the failed requests as two panels.
pub async fn split_outcome(app: &Arc<App>, dataset_id: &str, actor: &str) -> Result<Value> {
    let id = dataset_id.to_string();
    let meta = app.blocking(move |app| dataset_store::meta(app, &id)).await?;
    refuse_requery(&meta, "split_outcome (the histogram by outcome label)")?;
    let h = match &meta.histogram {
        Some(h) if pyjson::truthy(Some(h)) => h.clone(),
        _ => {
            return Err(AppError::invalid(
                "splitting by outcome needs a histogram-backed dataset (a latency distribution or a histogram_quantile \
                 series)",
            ));
        }
    };
    let src = app.source(&meta.source)?;
    let cands = candidate_labels(&src.discover().await?.label_names);
    if cands.is_empty() {
        return Err(AppError::invalid(format!(
            "this source has no outcome-like label ({}, ...); nothing to split by",
            OUTCOME_LABELS[..4].join(", ")
        )));
    }
    let dstep = meta.step_ms.max(2 * src.resolution_ms());
    let rng = TimeRange::new(meta.start_ms, meta.end_ms)?;
    let selector = h.get("selector").map(pyjson::py_str).unwrap_or_default();
    let mut found = None;
    for label in &cands {
        let dist = src
            .fetch_histogram(&selector, std::slice::from_ref(label), rng, dstep)
            .await?;
        if let Some(f) = dist.failed.first() {
            return Err(AppError::Source(SourceError::unavailable(
                format!(
                    "the outcome-label probe on `{label}` got only a partial response ({}); its values cannot be \
                     classified reliably",
                    f.reason
                ),
                "retry shortly",
            )));
        }
        let values: Vec<String> = series_labels(&dist.series)
            .into_iter()
            .filter_map(|(_, lb)| lb.get(label).filter(|v| pyjson::truthy(Some(v))).map(pyjson::py_str))
            .collect();
        let outcomes = classify(label, &values);
        if !outcomes.success.is_empty() || !outcomes.failure.is_empty() {
            found = Some(outcomes);
            break;
        }
    }
    let Some(found) = found else {
        let list: Vec<String> = cands.iter().map(|c| repr_str(c)).collect();
        return Err(AppError::invalid(format!(
            "none of the outcome labels [{}] has classifiable values on this histogram",
            list.join(", ")
        )));
    };
    let mut out = Map::new();
    out.insert("label".into(), json!(found.label));
    out.insert("excluded".into(), json!(found.excluded));
    out.insert("dataset".into(), json!(dataset_id));
    for (kind, values) in [("success", &found.success), ("failure", &found.failure)] {
        if values.is_empty() {
            out.insert(kind.into(), Value::Null);
            continue;
        }
        let sel = tn_model::outcome::add_matcher(&selector, &found.label, values)?;
        let what = if kind == "success" { "successful" } else { "failed" };
        let question = format!(
            "How long do {what} requests take ({}=~{})?",
            found.label,
            values.join("|")
        );
        let (start, end, step) = (
            meta.start_ms.to_string(),
            meta.end_ms.to_string(),
            format_duration(meta.step_ms),
        );
        let distribution = meta.representation == "distribution";
        let got = if distribution {
            let by = h
                .get("by")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(pyjson::py_str).collect())
                .unwrap_or_default();
            query_distribution(
                app,
                DistributionArgs {
                    selector: sel,
                    by,
                    start,
                    end,
                    step,
                    source: meta.source.clone(),
                    actor: actor.into(),
                },
            )
            .await?
        } else {
            let expr = meta.expr.replace(&selector, &sel);
            if expr == meta.expr {
                return Err(AppError::invalid(
                    "the histogram selector is not written out in the expression",
                ));
            }
            let mut qa = QueryArgs::new(&expr);
            qa.start = Some(start);
            qa.end = Some(end);
            qa.step = step;
            qa.source = meta.source.clone();
            qa.actor = actor.into();
            query(app, qa).await?
        };
        let ds = got["dataset"].as_str().unwrap_or_default().to_string();
        let (ds2, actor2) = (ds.clone(), actor.to_string());
        let panel = app
            .blocking(move |app| {
                let wid = app.active();
                let a = crate::show::ShowArgs {
                    mark: "auto".into(),
                    ..Default::default()
                };
                let res = crate::show::show(app, &wid, &ds2, &question, &actor2, &a, !distribution, None).map_err(
                    |e| match e {
                        // the wrapper does not catch ChartRejected: it is a crash there
                        crate::show::ShowError::Rejected(issues) => AppError::Internal(format!(
                            "ChartRejected: {}",
                            crate::show::ShowError::rejected_text(&issues)
                        )),
                        crate::show::ShowError::App(e) => e,
                    },
                )?;
                if !distribution {
                    crate::show::y_context(app, &res.panel.id, &actor2)?;
                }
                Ok(res.panel.id)
            })
            .await?;
        out.insert(kind.into(), json!({"panel": panel, "dataset": ds, "values": values}));
    }
    if out["failure"].is_null() {
        out.insert(
            "note".into(),
            json!(format!(
                "no failed requests ({}) in this window: nothing to compare",
                found.label
            )),
        );
    }
    Ok(Value::Object(out))
}
