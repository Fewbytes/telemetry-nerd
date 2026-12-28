//! analyze, daemon side (port of `core/series_diagnostics.py SeriesDiagnostics`' store lookups
//! and fetches, `analysis/born_counters.born_counter/born_ratio`, `analysis/seasonal.cycle_shifts`
//! and the `service.py` analyze orchestration): what the diagnostics run reads besides its
//! dataset (the live sibling of a counter born on its first event, the parts of a ratio over one,
//! the series' earlier history, reference windows) is found in the store or fetched here; the run
//! itself is `diagnostics.summary` in the compute process.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};
use tn_model::dataset::DatasetMeta;
use tn_model::exprkind::{counter_rate_source, events_per_step, range_windows_ms, rate_functions, split_ratio};
use tn_model::pyjson::format_g;
use tn_model::time::{format_duration, parse_time};

use crate::app::App;
use crate::catalog_read::catalog;
use crate::compute::{Context, Request};
use crate::compute_ops::{seasonal_hint, with_cite};
use crate::dataset_store;
use crate::error::{AppError, Result};
use crate::query::{self, QueryArgs};
use crate::uncertainty::mark_statistics;

pub const HISTORY_MIN_STEPS: i64 = 720;
pub const HISTORY_SPANS: i64 = 24;
pub const HISTORY_MAX_STEPS: i64 = 4032;
/// how long analyze waits for a first operating profile (`PROFILE_WAIT_S`)
pub const PROFILE_WAIT: Duration = Duration::from_secs(8);
const DAY_MS: i64 = 86_400_000;

/// analyze(baseline=...) -> the cycle scheme of seasonal comparison whose alignment it reuses
pub fn reference_scheme(baseline: &str) -> Option<&'static str> {
    match baseline {
        "previous" => Some("previous"),
        "day" => Some("1d"),
        "week" => Some("1w"),
        _ => None,
    }
}

/// `seasonal.DEFAULT_K`: cycles per scheme.
pub fn default_k(scheme: &str) -> i64 {
    match scheme {
        "1d" => 7,
        _ => 4,
    }
}

// born counters ------------------------------------------------------------------------------

/// `born_counters.OUTCOME_LABELS`
pub const OUTCOME_LABELS: &[&str] = &[
    "status_code",
    "otel_status_code",
    "http_response_status_code",
    "http_status_code",
    "status",
    "code",
    "status_class",
    "rpc_grpc_status_code",
    "grpc_code",
    "grpc_status",
    "outcome",
    "result",
    "error",
    "error_type",
];

static MATCHER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([A-Za-z_][A-Za-z0-9_]*)\s*(=~|!~|!=|=)\s*("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|`[^`]*`)"#)
        .expect("regex")
});

fn negate(op: &str) -> Option<&'static str> {
    match op {
        "=" => Some("!="),
        "=~" => Some("!~"),
        _ => None,
    }
}

fn outcome(label: &str) -> bool {
    OUTCOME_LABELS.contains(&label)
}

fn metric_of(sel: &str) -> &str {
    sel.split('{').next().unwrap_or("").trim()
}

/// `BornCounter`: an expression over a counter whose outcome children are born on their first
/// event.
#[derive(Clone, Debug, PartialEq)]
pub struct BornCounter {
    pub metric: String,
    pub complement: Option<String>,
}

/// `born_counters.born_counter`.
pub fn born_counter(expr: &str, type_of: &dyn Fn(&str) -> Option<String>) -> Result<Option<BornCounter>> {
    let Some((sel, by)) = counter_rate_source(expr)? else {
        return Ok(None);
    };
    let metric = metric_of(&sel).to_string();
    if metric.is_empty() || type_of(&metric).as_deref() != Some("counter") {
        return Ok(None);
    }
    let brace = sel.find('{');
    let positive: Vec<regex::Captures> = match brace {
        Some(b) => MATCHER
            .captures_iter(&sel[b..])
            .filter(|m| outcome(&m[1]) && negate(&m[2]).is_some())
            .collect(),
        None => vec![],
    };
    let kept = by.iter().any(|l| outcome(l));
    if positive.is_empty() && !kept && !by.iter().any(|l| l == "*") {
        return Ok(None);
    }
    let mut complement = None;
    if let ([m], Some(b)) = (positive.as_slice(), brace) {
        let op = m.get(2).expect("op");
        let sibling = format!(
            "{}{}{}",
            &sel[..b + op.start()],
            negate(op.as_str()).unwrap_or("="),
            &sel[b + op.end()..]
        );
        if expr.matches(sel.as_str()).count() == 1 {
            complement = Some(expr.replacen(sel.as_str(), &sibling, 1).trim().to_string());
        }
    }
    Ok(Some(BornCounter { metric, complement }))
}

fn matchers(sel: &str) -> Vec<(String, String, String)> {
    let Some(b) = sel.find('{') else { return vec![] };
    MATCHER
        .captures_iter(&sel[b..])
        .map(|m| (m[1].to_string(), m[2].to_string(), m[3].to_string()))
        .collect()
}

/// `BornRatio`: `A / B` over one counter, A born on its first event.
#[derive(Clone, Debug, PartialEq)]
pub struct BornRatio {
    pub numerator: String,
    pub denominator: String,
}

/// `born_counters.born_ratio`.
pub fn born_ratio(expr: &str, type_of: &dyn Fn(&str) -> Option<String>) -> Result<Option<BornRatio>> {
    let Some((a, b)) = split_ratio(expr)? else {
        return Ok(None);
    };
    let (Some(sa), Some(sb)) = (counter_rate_source(&a)?, counter_rate_source(&b)?) else {
        return Ok(None);
    };
    let Some(born) = born_counter(&a, type_of)? else {
        return Ok(None);
    };
    if born.complement.is_none() {
        return Ok(None);
    }
    let set = |v: &[String]| v.iter().cloned().collect::<std::collections::BTreeSet<_>>();
    if set(&sa.1) != set(&sb.1) || range_windows_ms(&a)? != range_windows_ms(&b)? {
        return Ok(None);
    }
    if rate_functions(&a) != rate_functions(&b) || metric_of(&sb.0) != born.metric {
        return Ok(None);
    }
    let (ma, mb) = (matchers(&sa.0), matchers(&sb.0));
    let ident = |m: &[(String, String, String)]| {
        m.iter()
            .filter(|x| !outcome(&x.0))
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
    };
    if ident(&ma) != ident(&mb) {
        return Ok(None);
    }
    let outcome_b: std::collections::BTreeSet<_> = mb.iter().filter(|x| outcome(&x.0)).cloned().collect();
    let negated: std::collections::BTreeSet<_> = ma
        .iter()
        .filter(|x| outcome(&x.0))
        .filter_map(|(k, op, v)| negate(op).map(|n| (k.clone(), n.to_string(), v.clone())))
        .collect();
    if !outcome_b.is_empty() && outcome_b != negated {
        return Ok(None);
    }
    Ok(Some(BornRatio {
        numerator: a,
        denominator: b,
    }))
}

// pure helpers -------------------------------------------------------------------------------

/// `signal_ops.same_grid`: `a` covers `b`'s range on the same step grid.
pub fn same_grid(a: &DatasetMeta, b: &DatasetMeta) -> bool {
    a.source == b.source
        && a.step_ms == b.step_ms
        && b.step_ms != 0
        && (a.start_ms - b.start_ms).rem_euclid(b.step_ms) == 0
        && a.start_ms <= b.start_ms
        && a.end_ms >= b.end_ms
}

/// `history_steps`: steps of earlier history the departure test asks for.
pub fn history_steps(meta: &DatasetMeta) -> i64 {
    let steps = (meta.end_ms - meta.start_ms).div_euclid(meta.step_ms) + 1;
    (HISTORY_SPANS * steps).clamp(HISTORY_MIN_STEPS, HISTORY_MAX_STEPS)
}

/// `wants_history`: a departure test that ran without the series' earlier history.
pub fn wants_history(out: &Value) -> bool {
    out["series"].as_array().into_iter().flatten().any(|s| {
        s.get("stability")
            .and_then(|st| st.get("departure"))
            .is_some_and(|d| !d.is_null() && d.get("history").is_none())
    })
}

/// `reference_label`.
pub fn reference_label(baseline: &str, k: i64, span_ms: i64, tz: &str) -> String {
    let span = format_duration(span_ms);
    if baseline == "previous" {
        if k == 1 {
            return format!("the preceding {span} time range (fetched separately)");
        }
        return format!("the {k} preceding {span} time ranges (fetched separately)");
    }
    let unit = if baseline == "day" { "day" } else { "week" };
    let place = if tz == "UTC" {
        "UTC".to_string()
    } else {
        format!("local time {tz}")
    };
    let days = if k == 1 {
        format!("previous {unit}")
    } else {
        format!("previous {k} {unit}s")
    };
    format!("the same {span} time range on the {days}, aligned by {place} (fetched separately)")
}

/// `seasonal.cycle_shifts`: the UTC shift of each previous cycle j = 1..k (`1d`/`1w` move by
/// local calendar days in `tz`).
pub fn cycle_shifts(start_ms: i64, scheme: &str, k: i64, tz: &str, span_ms: i64, step_ms: i64) -> Result<Vec<i64>> {
    if !matches!(scheme, "previous" | "1d" | "1w") {
        return Err(AppError::invalid(format!(
            "unknown cycle {}: use previous, 1d, 1w",
            tn_model::pyjson::repr_str(scheme)
        )));
    }
    let zone = jiff::tz::TimeZone::get(tz).map_err(|_| {
        AppError::invalid(format!(
            "unknown timezone {} (hint: an IANA name like Europe/Berlin)",
            tn_model::pyjson::repr_str(tz)
        ))
    })?;
    if scheme == "previous" {
        return Ok((1..=k).map(|j| j * span_ms).collect());
    }
    let days = if scheme == "1d" { 1 } else { 7 };
    if span_ms > days * DAY_MS {
        return Err(AppError::invalid(format!(
            "the time range ({}h) is longer than the {scheme} cycle: previous cycles would overlap it (hint: a \
             shorter time range or a longer cycle)",
            span_ms.div_euclid(3_600_000)
        )));
    }
    let bad = |e: jiff::Error| AppError::Internal(format!("cycle_shifts: {e}"));
    let local = jiff::Timestamp::from_millisecond(start_ms)
        .map_err(bad)?
        .to_zoned_datetime(zone.clone());
    let wall = local.datetime();
    let mut out = vec![];
    for j in 1..=k {
        let then_wall = wall.checked_sub(jiff::Span::new().days(days * j)).map_err(bad)?;
        let then = then_wall.to_zoned_datetime(zone.clone()).map_err(bad)?;
        let shift = start_ms - then.timestamp().as_millisecond();
        if shift.rem_euclid(step_ms) != 0 {
            return Err(AppError::invalid(format!(
                "cycle -{j}x{scheme} in {tz} is {}h back, not a whole number of steps (hint: re-query at a step \
                 dividing 1h)",
                format_g(shift as f64 / 3_600_000.0, 6)
            )));
        }
        out.push(shift);
    }
    Ok(out)
}

/// `_baseline_cover_ms`: the time an analyze baseline spans (its window or reference windows).
fn baseline_cover_ms(baseline: &Value) -> i64 {
    let wins: Vec<&Value> = match baseline.get("windows").and_then(Value::as_array) {
        Some(w) if !w.is_empty() => w.iter().collect(),
        _ => vec![baseline],
    };
    let mut total = 0;
    for w in wins {
        let (Some(s), Some(e)) = (
            w.get("start").and_then(Value::as_str),
            w.get("end").and_then(Value::as_str),
        ) else {
            continue;
        };
        if let (Ok(s), Ok(e)) = (parse_time(s, 0), parse_time(e, 0)) {
            total += e - s;
        }
    }
    total
}

// store lookups ------------------------------------------------------------------------------

fn all_metas(app: &App) -> Result<Vec<DatasetMeta>> {
    let rows: Vec<String> = app.duck.with(|con| {
        let mut st = con.prepare("SELECT meta FROM datasets")?;
        let rows = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<duckdb::Result<Vec<_>>>()?;
        Ok::<_, AppError>(rows)
    })?;
    rows.iter()
        .map(|t| {
            let v: Value = serde_json::from_str(t)?;
            DatasetMeta::from_json(&v).map_err(|e| AppError::Internal(e.0))
        })
        .collect()
}

impl App {
    fn metric_type(&self, source: &str, metric: &str) -> Option<String> {
        catalog().facts(self, source, metric).kind
    }

    /// `SignalOps.born`: the born-on-first-event reading of a source dataset's expression.
    pub fn born(&self, dataset_id: &str) -> Result<Option<BornCounter>> {
        let meta = dataset_store::meta(self, dataset_id)?;
        if meta.code_node().is_some() || meta.derived.is_some() {
            return Ok(None);
        }
        born_counter(&meta.expr, &|m| self.metric_type(&meta.source, m))
    }

    /// `SignalOps.born_ratio`.
    pub fn born_ratio(&self, dataset_id: &str) -> Result<Option<BornRatio>> {
        let meta = dataset_store::meta(self, dataset_id)?;
        if meta.code_node().is_some() || meta.derived.is_some() {
            return Ok(None);
        }
        born_ratio(&meta.expr, &|m| self.metric_type(&meta.source, m))
    }

    /// `SignalOps.events_scale`: value x this = events per step, for a rate of a counter.
    pub fn events_scale(&self, dataset_id: &str, step_ms: i64) -> Result<Option<f64>> {
        let meta = dataset_store::meta(self, dataset_id)?;
        if meta.code_node().is_some() || meta.derived.is_some() {
            return Ok(None);
        }
        let Some((sel, _)) = counter_rate_source(&meta.expr)? else {
            return Ok(None);
        };
        let metric = metric_of(&sel);
        if metric.is_empty() || self.metric_type(&meta.source, metric).as_deref() != Some("counter") {
            return Ok(None);
        }
        Ok(events_per_step(&meta.expr, step_ms)?)
    }

    fn remembered(&self, op: &str, id: &str) -> Option<Value> {
        self.compute.last(op, id)
    }

    /// `SeriesDiagnostics.sibling_of`: the fetched live-sibling dataset, remembered or found.
    pub fn sibling_of(&self, dataset_id: &str) -> Result<Option<String>> {
        if let Some(Value::String(s)) = self.remembered("sibling", dataset_id) {
            return Ok(Some(s));
        }
        let Some(complement) = self.born(dataset_id)?.and_then(|b| b.complement) else {
            return Ok(None);
        };
        let meta = dataset_store::meta(self, dataset_id)?;
        for m in all_metas(self)? {
            if m.expr == complement && same_grid(&m, &meta) && m.code_node().is_none() {
                self.compute.remember("sibling", dataset_id, json!(m.id));
                return Ok(Some(m.id));
            }
        }
        Ok(None)
    }

    /// `SeriesDiagnostics.history_of`: a dataset of the same source, expression and grid ending
    /// the step before this one starts (the longest).
    pub fn history_of(&self, dataset_id: &str) -> Result<Option<String>> {
        if let Some(Value::String(s)) = self.remembered("history", dataset_id) {
            return Ok(Some(s));
        }
        let meta = dataset_store::meta(self, dataset_id)?;
        if meta.code_node().is_some() || meta.derived.is_some() {
            return Ok(None);
        }
        let mut best: Option<DatasetMeta> = None;
        for m in all_metas(self)? {
            if m.id != dataset_id
                && m.source == meta.source
                && m.expr == meta.expr
                && m.step_ms == meta.step_ms
                && m.code_node().is_none()
                && m.derived.is_none()
                && m.end_ms == meta.start_ms - meta.step_ms
                && best.as_ref().is_none_or(|b| m.start_ms < b.start_ms)
            {
                best = Some(m);
            }
        }
        if let Some(b) = &best {
            self.compute.remember("history", dataset_id, json!(b.id));
        }
        Ok(best.map(|b| b.id))
    }

    /// `SeriesDiagnostics.ratio_of`: the fetched (numerator, denominator) of a ratio over a born
    /// counter, remembered or found.
    pub fn ratio_of(&self, dataset_id: &str) -> Result<Option<(String, String)>> {
        if let Some(Value::Array(a)) = self.remembered("ratio", dataset_id)
            && let [Value::String(n), Value::String(d)] = a.as_slice()
        {
            return Ok(Some((n.clone(), d.clone())));
        }
        let Some(br) = self.born_ratio(dataset_id)? else {
            return Ok(None);
        };
        let meta = dataset_store::meta(self, dataset_id)?;
        let metas = all_metas(self)?;
        let mut found = vec![];
        for expr in [&br.numerator, &br.denominator] {
            match metas
                .iter()
                .find(|m| &m.expr == expr && same_grid(m, &meta) && m.code_node().is_none())
            {
                Some(m) => found.push(m.id.clone()),
                None => return Ok(None),
            }
        }
        self.compute.remember("ratio", dataset_id, json!(found));
        Ok(Some((found[0].clone(), found[1].clone())))
    }

    /// `RemoteCompute.diagnostics_ctx`: the inputs and ctx of a diagnostics run.
    pub fn diagnostics_inputs(&self, dataset_id: &str, reference: Option<&Value>) -> Result<(Vec<String>, Context)> {
        let ref_ds: Vec<String> = reference
            .and_then(|r| r.get("refs"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|r| r["dataset"].as_str().map(String::from))
            .collect();
        let hist = if reference.is_some() {
            None
        } else {
            self.history_of(dataset_id)?
        };
        let mut sib_keys = vec![dataset_id.to_string()];
        sib_keys.extend(ref_ds.iter().cloned());
        sib_keys.extend(hist.iter().cloned());
        let mut siblings: Vec<(String, Option<String>)> = vec![];
        for d in &sib_keys {
            siblings.push((d.clone(), self.sibling_of(d)?));
        }
        let mut ratios: Vec<(String, Option<(String, String)>)> = vec![];
        for d in std::iter::once(dataset_id.to_string()).chain(ref_ds.iter().cloned()) {
            let r = self.ratio_of(&d)?;
            ratios.push((d, r));
        }
        let mut inputs = sib_keys.clone();
        inputs.extend(siblings.iter().filter_map(|(_, s)| s.clone()));
        for (_, r) in &ratios {
            if let Some((n, d)) = r {
                inputs.push(n.clone());
                inputs.push(d.clone());
            }
        }
        let meta = dataset_store::meta(self, dataset_id)?;
        let ctx = Context {
            siblings: siblings.into_iter().collect::<BTreeMap<_, _>>(),
            ratios: ratios
                .into_iter()
                .map(|(d, r)| (d, r.map(|(n, x)| vec![n, x])))
                .collect(),
            history: [(dataset_id.to_string(), hist)].into_iter().collect(),
            profile: crate::profile_compute::profile_wire(self, &meta, true)?,
            ..Default::default()
        };
        Ok((inputs, ctx))
    }

    /// `RemoteCompute.diagnostics_summary` + `TelemetryService.analyze` after it: remember,
    /// hint, statistics (the window baseline path).
    fn analyze_window(&self, dataset_id: &str, start: Option<&str>, end: Option<&str>) -> Result<Value> {
        self.need_model("analyze")?;
        let now = self.now_ms();
        let parse = |s: Option<&str>| -> Result<Option<i64>> {
            match s.filter(|s| !s.is_empty()) {
                None => Ok(None),
                Some(s) => Ok(Some(parse_time(s, now)?)),
            }
        };
        let (s, e) = (parse(start)?, parse(end)?);
        let mut out = self.diagnostics_summary(dataset_id, s, e, None, Some(now))?;
        self.compute.remember("analyze", dataset_id, Value::Null);
        analyze_hint(dataset_id, &mut out);
        mark_statistics(self, &mut out, &[dataset_id.to_string()])?;
        Ok(out)
    }

    fn diagnostics_summary(
        &self,
        dataset_id: &str,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        reference: Option<&Value>,
        now_ms: Option<i64>,
    ) -> Result<Value> {
        let (inputs, ctx) = self.diagnostics_inputs(dataset_id, reference)?;
        let args = json!({
            "dataset": dataset_id, "start_ms": start_ms, "end_ms": end_ms, "ref": reference,
        });
        let mut req = Request::new("diagnostics.summary", inputs, args, "analyze");
        req.ctx = ctx;
        req.now_ms = now_ms;
        Ok(self.compute_call(req)?.0)
    }
}

/// `_analyze_hint`: a daily or weekly period among the frequency periods suggests
/// compare_seasonal.
fn analyze_hint(dataset_id: &str, out: &mut Value) {
    let mut found = vec![];
    for s in out["series"].as_array().into_iter().flatten() {
        for p in s
            .get("frequency")
            .and_then(|f| f.get("periods"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let iv = &p["interval_s"];
            found.push((
                p["period_s"].as_f64().unwrap_or(f64::NAN),
                iv[0].as_f64().unwrap_or(f64::NAN),
                iv[1].as_f64().unwrap_or(f64::NAN),
            ));
        }
    }
    if let Some(h) = seasonal_hint(dataset_id, &found) {
        out["suggest"] = json!(h);
    }
}

// fetches --------------------------------------------------------------------------------------

fn query_args(meta: &DatasetMeta, expr: &str, start: i64, end: i64, actor: &str) -> QueryArgs {
    let mut a = QueryArgs::new(expr);
    a.start = Some(start.to_string());
    a.end = Some(end.to_string());
    a.step = format_duration(meta.step_ms);
    a.source = meta.source.clone();
    a.actor = actor.to_string();
    a
}

/// A fetch that fails is no reading (`except (SourceError, ValueError): return None`).
fn soft(e: AppError) -> Result<()> {
    match e {
        AppError::Source(_) | AppError::Invalid(_) | AppError::Tool(_) => Ok(()),
        other => Err(other),
    }
}

fn dataset_of(out: &Value) -> String {
    out["dataset"].as_str().unwrap_or_default().to_string()
}

async fn meta_of(app: &Arc<App>, id: &str) -> Result<DatasetMeta> {
    let id = id.to_string();
    app.blocking(move |a| dataset_store::meta(a, &id)).await
}

/// `SeriesDiagnostics.fetch_sibling`.
pub async fn fetch_sibling(app: &Arc<App>, wid: &str, dataset_id: &str, actor: &str) -> Result<Option<String>> {
    let id = dataset_id.to_string();
    let (hit, born, meta) = app
        .blocking(move |a| Ok((a.sibling_of(&id)?, a.born(&id)?, dataset_store::meta(a, &id)?)))
        .await?;
    if hit.is_some() {
        return Ok(hit);
    }
    let Some(complement) = born.and_then(|b| b.complement) else {
        return Ok(None);
    };
    let out = match query::query(
        app,
        wid,
        query_args(&meta, &complement, meta.start_ms, meta.end_ms, actor),
    )
    .await
    {
        Ok(o) => o,
        Err(e) => return soft(e).map(|_| None),
    };
    let sib = dataset_of(&out);
    if !same_grid(&meta_of(app, &sib).await?, &meta) {
        return Ok(None);
    }
    app.compute.remember("sibling", dataset_id, json!(sib));
    Ok(Some(sib))
}

/// `SeriesDiagnostics.fetch_history`.
pub async fn fetch_history(app: &Arc<App>, wid: &str, dataset_id: &str, actor: &str) -> Result<Option<String>> {
    let id = dataset_id.to_string();
    let (hit, meta, scale) = app
        .blocking(move |a| {
            let meta = dataset_store::meta(a, &id)?;
            Ok((a.history_of(&id)?, meta.clone(), a.events_scale(&id, meta.step_ms)?))
        })
        .await?;
    if hit.is_some() {
        return Ok(hit);
    }
    if meta.code_node().is_some() || meta.derived.is_some() || scale.is_none() {
        return Ok(None);
    }
    let end = meta.start_ms - meta.step_ms;
    let mut args = query_args(
        &meta,
        &meta.expr,
        end - (history_steps(&meta) - 1) * meta.step_ms,
        end,
        actor,
    );
    args.purpose = Some(json!({"role": "baseline_history", "for": dataset_id}));
    let out = match query::query(app, wid, args).await {
        Ok(o) => o,
        Err(e) => return soft(e).map(|_| None),
    };
    let hist = dataset_of(&out);
    if meta_of(app, &hist).await?.step_ms != meta.step_ms {
        return Ok(None);
    }
    app.compute.remember("history", dataset_id, json!(hist));
    if meta.query_language == "promql" {
        fetch_sibling(app, wid, &hist, actor).await?;
    }
    Ok(Some(hist))
}

/// `SeriesDiagnostics.fetch_ratio`.
pub async fn fetch_ratio(app: &Arc<App>, wid: &str, dataset_id: &str, actor: &str) -> Result<Option<(String, String)>> {
    let id = dataset_id.to_string();
    let (hit, br, meta) = app
        .blocking(move |a| Ok((a.ratio_of(&id)?, a.born_ratio(&id)?, dataset_store::meta(a, &id)?)))
        .await?;
    if hit.is_some() {
        return Ok(hit);
    }
    let Some(br) = br else { return Ok(None) };
    let mut got = vec![];
    for expr in [&br.numerator, &br.denominator] {
        let out = match query::query(app, wid, query_args(&meta, expr, meta.start_ms, meta.end_ms, actor)).await {
            Ok(o) => o,
            Err(e) => return soft(e).map(|_| None),
        };
        let d = dataset_of(&out);
        if !same_grid(&meta_of(app, &d).await?, &meta) {
            return Ok(None);
        }
        got.push(d);
    }
    app.compute.remember("ratio", dataset_id, json!(got));
    Ok(Some((got[0].clone(), got[1].clone())))
}

/// `SeriesDiagnostics.fetch_reference`: the reference baseline windows (same expr, step,
/// source), fetched through the cache.
pub async fn fetch_reference(
    app: &Arc<App>,
    wid: &str,
    dataset_id: &str,
    baseline: &str,
    cycles: i64,
    tz: &str,
    actor: &str,
) -> Result<Value> {
    let Some(scheme) = reference_scheme(baseline) else {
        return Err(AppError::invalid(format!(
            "unknown baseline {}: use window (default), previous, day, week",
            tn_model::pyjson::repr_str(baseline)
        )));
    };
    let k = default_k(scheme);
    if !(1..=k).contains(&cycles) {
        return Err(AppError::invalid(format!(
            "baseline_cycles for {baseline} must be 1..{k}"
        )));
    }
    let id = dataset_id.to_string();
    let meta = app.blocking(move |a| a.signal_check(&id, "analyze")).await?;
    if let Some(d) = &meta.derived {
        return Err(AppError::invalid(format!(
            "{dataset_id} is filtered; analyze the raw series against a reference (hint: analyze({}, baseline={}))",
            tn_model::pyjson::py_str(&d["from"]),
            tn_model::pyjson::repr_str(baseline)
        )));
    }
    let span = meta.end_ms - meta.start_ms + meta.step_ms;
    let shifts = cycle_shifts(meta.start_ms, scheme, cycles, tz, span, meta.step_ms)?;
    let mut refs = vec![];
    for (j, sh) in shifts.iter().enumerate() {
        let out = query::query(
            app,
            wid,
            query_args(&meta, &meta.expr, meta.start_ms - sh, meta.end_ms - sh, actor),
        )
        .await?;
        refs.push(json!({"j": j + 1, "shift_ms": sh, "dataset": out["dataset"]}));
    }
    Ok(json!({
        "baseline": baseline, "tz": tz, "cycles": cycles, "refs": refs,
        "label": reference_label(baseline, cycles, span, tz),
    }))
}

// the analyze tool -----------------------------------------------------------------------------

/// `TelemetryService.analyze_profiled`: analyze over a window baseline, fetching the live
/// sibling / ratio parts first, the earlier history when the departure needs it, and the
/// operating profile when the SPC centre needs its seasonal shape.
pub async fn analyze_profiled(
    app: &Arc<App>,
    wid: &str,
    dataset_id: &str,
    baseline_start: Option<String>,
    baseline_end: Option<String>,
) -> Result<Value> {
    app.need_model("analyze")?;
    let promql = meta_of(app, dataset_id).await?.query_language == "promql";
    if promql {
        fetch_sibling(app, wid, dataset_id, "claude").await?;
        fetch_ratio(app, wid, dataset_id, "claude").await?;
    }
    let run = {
        let (id, s, e) = (dataset_id.to_string(), baseline_start.clone(), baseline_end.clone());
        move |app: Arc<App>| {
            let (id, s, e) = (id.clone(), s.clone(), e.clone());
            async move {
                app.blocking(move |a| a.analyze_window(&id, s.as_deref(), e.as_deref()))
                    .await
            }
        }
    };
    let mut out = run(app.clone()).await?;
    if wants_history(&out) {
        let id = dataset_id.to_string();
        let none = app.blocking(move |a| a.history_of(&id)).await?.is_none();
        if none && fetch_history(app, wid, dataset_id, "claude").await?.is_some() {
            out = run(app.clone()).await?;
        }
    }
    seasonal_centre(app, wid, dataset_id, out, || run(app.clone())).await
}

/// `TelemetryService.analyze_reference`: SPC limits from separately fetched earlier windows.
pub async fn analyze_reference(
    app: &Arc<App>,
    wid: &str,
    dataset_id: &str,
    baseline: &str,
    cycles: i64,
    tz: &str,
) -> Result<Value> {
    app.need_model("analyze")?;
    let meta = meta_of(app, dataset_id).await?;
    query::refuse_requery_hint(
        &meta,
        &format!("analyze(baseline={})", tn_model::pyjson::repr_str(baseline)),
        "analyze it with a window baseline inside its range, or give the code the earlier window as an input",
    )?;
    let reference = fetch_reference(app, wid, dataset_id, baseline, cycles, tz, "claude").await?;
    if meta_of(app, dataset_id).await?.query_language == "promql" {
        let mut ds = vec![dataset_id.to_string()];
        ds.extend(
            reference["refs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["dataset"].as_str().map(String::from)),
        );
        for d in ds {
            fetch_sibling(app, wid, &d, "claude").await?;
            fetch_ratio(app, wid, &d, "claude").await?;
        }
    }
    let run = {
        let id = dataset_id.to_string();
        let r = reference.clone();
        move |app: Arc<App>| {
            let (id, r) = (id.clone(), r.clone());
            async move {
                app.blocking(move |a| {
                    let mut out = a.diagnostics_summary(&id, None, None, Some(&r), Some(a.now_ms()))?;
                    a.compute.remember("analyze", &id, r.clone());
                    analyze_hint(&id, &mut out);
                    Ok(out)
                })
                .await
            }
        }
    };
    let out = run(app.clone()).await?;
    seasonal_centre(app, wid, dataset_id, out, || run(app.clone())).await
}

fn uses_profile(o: &Value) -> bool {
    o["series"].as_array().into_iter().flatten().any(|s| {
        let v = &s["spc"]["centre"]["seasonal"];
        match v {
            Value::String(t) => t.contains("profile"),
            Value::Null | Value::Bool(false) => false,
            other => tn_model::pyjson::dumps(other).contains("profile"),
        }
    })
}

fn flag(mut o: Value, status: &str, reason: &str, caveat: Option<&str>) -> Value {
    o["seasonal_centre"] = json!({"status": status, "reason": reason});
    if let Some(c) = caveat
        && let Value::Object(m) = &mut o
    {
        let cav = m.entry("caveats").or_insert_with(|| json!([]));
        if let Value::Array(a) = cav
            && !a.contains(&json!(c))
        {
            a.push(json!(c));
        }
    }
    o
}

/// `_seasonal_centre`: a baseline shorter than 2 days cannot fit a daily/weekly cycle itself;
/// without a cached profile, compute it (bounded wait) and re-run, and say what happened.
async fn seasonal_centre<F, Fut>(app: &Arc<App>, wid: &str, dataset_id: &str, out: Value, rerun: F) -> Result<Value>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    let meta = meta_of(app, dataset_id).await?;
    if uses_profile(&out) {
        return Ok(flag(
            out,
            "profile",
            "the operating profile's seasonal shape is the centre",
            None,
        ));
    }
    let (src, expr) = (meta.source.clone(), meta.expr.clone());
    let cached = app.blocking(move |a| crate::profiles::cached(a, &src, &expr)).await?;
    if meta.code_node().is_some() || meta.derived.is_some() || cached.is_some() {
        return Ok(out);
    }
    if baseline_cover_ms(out.get("baseline").unwrap_or(&Value::Null)) >= 2 * DAY_MS {
        return Ok(out);
    }
    let unavailable = |out: Value, e: &str| {
        flag(
            out,
            "unavailable",
            &format!(
                "the baseline spans < 2 days and no operating profile can be computed ({e}): a daily/weekly cycle \
                 is not modelled in the centre"
            ),
            Some("seasonal_profile_unavailable"),
        )
    };
    let (src, expr) = (meta.source.clone(), meta.expr.clone());
    let target = app
        .blocking(move |a| Ok(crate::profiles::target(a, &src, &expr)))
        .await?;
    match target {
        Err(Ok(e)) => return Ok(unavailable(out, &e.message)),
        Err(Err(AppError::Invalid(m))) => return Ok(unavailable(out, &m)),
        Err(Err(e)) => return Err(e),
        Ok(_) => {}
    }
    let job = crate::profile_compute::ensure(app, wid, &meta.source, &meta.expr, false);
    let prof = match tokio::time::timeout(PROFILE_WAIT, job).await {
        Err(_) => {
            return Ok(flag(
                out,
                "pending",
                "the baseline spans < 2 days and the operating profile (its seasonal shape) is still being computed: \
                 the centre is flat for now; re-run analyze shortly",
                Some("seasonal_profile_pending"),
            ));
        }
        Ok(Err(AppError::Source(e))) => return Ok(unavailable(out, &e.message)),
        Ok(Err(AppError::Invalid(m))) => return Ok(unavailable(out, &m)),
        Ok(Err(e)) => return Err(e),
        Ok(Ok(p)) => p,
    };
    let new = rerun().await?;
    let history = format_duration(prof.get("window_ms").and_then(Value::as_i64).unwrap_or(0));
    if uses_profile(&new) {
        return Ok(flag(
            new,
            "computed_now",
            &format!(
                "the operating profile ({history}) was computed for this analysis; its seasonal shape is the centre"
            ),
            None,
        ));
    }
    Ok(flag(
        new,
        "not_seasonal",
        &format!(
            "the operating profile ({history}) models no daily/weekly cycle for these series (none found, or too \
             little history to fit one): the centre is flat"
        ),
        None,
    ))
}

/// The `analyze` tool (mcp/server.py): a window baseline or a fetched reference, cited.
#[allow(clippy::too_many_arguments)]
pub async fn analyze_tool(
    app: &Arc<App>,
    wid: &str,
    dataset: &str,
    baseline_start: Option<String>,
    baseline_end: Option<String>,
    baseline: &str,
    baseline_cycles: i64,
    tz: &str,
) -> Result<Value> {
    if baseline != "window" {
        if baseline_start.is_some() || baseline_end.is_some() {
            return Err(AppError::invalid(format!(
                "baseline={} is fetched separately: drop baseline_start/end",
                tn_model::pyjson::repr_str(baseline)
            )));
        }
        return Ok(with_cite(
            analyze_reference(app, wid, dataset, baseline, baseline_cycles, tz).await?,
        ));
    }
    Ok(with_cite(
        analyze_profiled(app, wid, dataset, baseline_start, baseline_end).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counter(m: &str) -> Option<String> {
        (m.ends_with("_total")).then(|| "counter".to_string())
    }

    #[test]
    fn born_counters_find_their_complement() {
        let b = born_counter(r#"sum(rate(http_requests_total{code="500"}[5m]))"#, &counter)
            .unwrap()
            .unwrap();
        assert_eq!(b.metric, "http_requests_total");
        assert_eq!(
            b.complement.as_deref(),
            Some(r#"sum(rate(http_requests_total{code!="500"}[5m]))"#)
        );
        assert!(
            born_counter("sum(rate(http_requests_total[5m]))", &counter)
                .unwrap()
                .is_none()
        );
        assert!(born_counter(r#"rate(up{code="1"}[5m])"#, &counter).unwrap().is_none());
    }

    #[test]
    fn a_ratio_over_a_born_counter() {
        let e = r#"sum(rate(x_total{code="500"}[5m])) / sum(rate(x_total[5m]))"#;
        let r = born_ratio(e, &counter).unwrap().unwrap();
        assert_eq!(r.denominator, "sum(rate(x_total[5m]))");
        let e2 = r#"sum(rate(x_total{code="500"}[5m])) / sum(rate(y_total[5m]))"#;
        assert!(born_ratio(e2, &counter).unwrap().is_none());
    }

    #[test]
    fn cycle_shifts_follow_local_days() {
        let start = 1_767_571_200_000; // 2026-01-05T00:00Z
        assert_eq!(
            cycle_shifts(start, "previous", 2, "UTC", 3_600_000, 60_000).unwrap(),
            [3_600_000, 7_200_000]
        );
        assert_eq!(
            cycle_shifts(start, "1d", 1, "UTC", 3_600_000, 60_000).unwrap(),
            [DAY_MS]
        );
        // 2026-03-29 Europe/Berlin: the previous day is 23 h back across the spring change
        let after = 1_774_771_200_000; // 2026-03-29T08:00Z
        assert_eq!(
            cycle_shifts(after, "1d", 1, "Europe/Berlin", 3_600_000, 60_000).unwrap(),
            [23 * 3_600_000]
        );
        assert!(cycle_shifts(start, "1d", 1, "Nowhere/Land", 3_600_000, 60_000).is_err());
    }

    #[test]
    fn labels_say_where_the_reference_is() {
        assert_eq!(
            reference_label("previous", 1, 3_615_000, "UTC"),
            "the preceding 3615s time range (fetched separately)"
        );
        assert_eq!(
            reference_label("week", 2, 3_600_000, "Europe/Berlin"),
            "the same 1h time range on the previous 2 weeks, aligned by local time Europe/Berlin (fetched separately)"
        );
    }
}
