//! PromQL / MetricsQL adapter returning min/max/avg/count buckets, never point samples (port of
//! `sources/promql.py`). Prometheus, Thanos, Mimir and VictoriaMetrics speak it.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use regex::Regex;
use serde_json::{Map, Value, json};
use tn_model::discovery::{Discovery, MetricInfo, cumulative_resets};
use tn_model::distribution::DistResult;
use tn_model::pyjson;
use tn_model::series::{Bucket, FailedSpan, FetchResult, Labels, SeriesRow, labels_json, series_id};
use tn_model::time::{TimeRange, format_duration, round_half_even};

use crate::error::{Result, SourceError};
use crate::gate::Gate;
use crate::semantics::{MissingDataSemantics, classify_limit_error, semantics_for};
use crate::spec::{Auth, SourceSpec};
use crate::{Limits, QueryLanguage, Source, TokenSource, http};

pub const MAX_STEPS_PER_QUERY: i64 = 11_000;
/// resolution assumed until the source's scrape spacing is learned (and when it cannot be)
pub const DEFAULT_RESOLUTION_MS: i64 = 15_000;
/// series per selector whose raw samples the resolution probe reads
pub const SPACING_SERIES: i64 = 50;
pub const SPACING_WINDOW: &str = "10m";
/// the per-metric spacing probe counts each series' samples over this window
pub const METRIC_PROBE_WINDOW_MS: i64 = 300_000;
/// ... ending this long before now, so the newest scrapes are ingested and counted
pub const METRIC_PROBE_LAG_MS: i64 = 60_000;
/// an unknown per-metric spacing is probed again after this long
pub const METRIC_UNKNOWN_TTL_MS: i64 = 600_000;
const METADATA_ATTEMPTS: usize = 3;
pub const METADATA_PROVENANCE: &str = "prometheus:/api/v1/metadata";
const METRIC_TYPES: &[&str] = &[
    "counter",
    "gauge",
    "histogram",
    "summary",
    "gaugehistogram",
    "info",
    "stateset",
];
const FIELDS: [&str; 4] = ["avg", "min", "max", "count"];
const VALUES: [&str; 3] = ["avg", "min", "max"];

const HIST_HINT: &str = "select the histogram itself: x_bucket{...} for classic (le) or VictoriaMetrics (vmrange) \
histograms, or the native histogram metric x{...}; group with `by`";

fn selector_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^\s*[a-zA-Z_:][a-zA-Z0-9_:]*\s*(\{[^{}]*\})?\s*$").expect("selector regex"))
}

/// A plain vector selector (`metric{...}`), the only form a range selector `[w]` applies to.
pub fn is_selector(expr: &str) -> bool {
    selector_re().is_match(expr)
}

fn native_histograms() -> SourceError {
    SourceError::hinted(
        "the expression returns native histograms, not numbers",
        "use query_distribution(selector=...) for the distribution, or wrap it in histogram_count / histogram_sum / \
         histogram_fraction / histogram_quantile",
    )
}

fn malformed(message: impl Into<String>) -> SourceError {
    SourceError::hinted(
        message,
        "retry the query; if it persists, check the source version and URL",
    )
}

fn name_collision(a: Option<&str>, b: Option<&str>, labels: &Labels) -> SourceError {
    let shared: Map<String, Value> = labels.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    let opt = |s: Option<&str>| s.map_or("None".to_string(), pyjson::repr_str);
    SourceError::hinted(
        format!(
            "series {} and {} differ only by __name__ (shared labels {}): they cannot be told apart in one dataset",
            opt(a),
            opt(b),
            pyjson::py_repr(&Value::Object(shared))
        ),
        "select one metric name, or aggregate/relabel them apart, e.g. sum by (...) (...) or label_replace(...) to \
         put the name in a label",
    )
}

fn limit_hint(kind: &str) -> &'static str {
    match kind {
        "max_points" => "use a coarser step or a shorter range",
        "max_samples" => "narrow the selector, shorten the range, or use a coarser step",
        "max_series" => "narrow the selector with label filters or aggregate, e.g. sum by (service) (...)",
        "range_too_long" => "shorten the range",
        _ => "narrow the selector, shorten the range, or use a coarser step",
    }
}

/// Server-side query limits are LimitExceeded, never a generic failure.
fn raise_if_limit(message: &str) -> Result<()> {
    if let Some(kind) = classify_limit_error(message) {
        let text: String = message.trim().chars().take(300).collect();
        return Err(SourceError::limit(
            format!("source refused the query: {text}"),
            limit_hint(kind),
        ));
    }
    Ok(())
}

const VM_PARTIAL: &str =
    "VictoriaMetrics returned isPartial=true: some storage nodes did not answer, so the result may be incomplete";

/// Split a response's `warnings` into (partial message or None, informational notes).
pub fn classify_warnings(warnings: Option<&Value>) -> (Option<String>, Vec<String>) {
    static INFO: OnceLock<Regex> = OnceLock::new();
    let info = INFO.get_or_init(|| Regex::new(r"(?i)^\s*PromQL (info|warning):").expect("info regex"));
    let Some(Value::Array(ws)) = warnings else {
        return (None, vec![]);
    };
    let (mut partial, mut notes) = (vec![], vec![]);
    for w in ws {
        let text = pyjson::py_str(w);
        if info.is_match(&text) {
            notes.push(text);
        } else {
            partial.push(text);
        }
    }
    ((!partial.is_empty()).then(|| partial.join("; ")), notes)
}

/// A range query's series plus what the response said about its own completeness.
#[derive(Clone, Debug, Default)]
pub struct Matrix {
    pub result: Vec<Value>,
    pub partial: Option<String>,
    pub notes: Vec<String>,
}

fn dedup_keep_order(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for i in items {
        if !out.contains(&i) {
            out.push(i);
        }
    }
    out
}

/// (failed spans, notes) of one chunk fetch: a partial response makes the whole chunk unknown.
fn completeness(rng: TimeRange, parts: &[&Matrix]) -> (Vec<FailedSpan>, Vec<String>) {
    let msgs = dedup_keep_order(parts.iter().filter_map(|p| p.partial.clone()));
    let notes = dedup_keep_order(parts.iter().flat_map(|p| p.notes.clone()));
    let failed = if msgs.is_empty() {
        vec![]
    } else {
        vec![FailedSpan {
            start_ms: rng.start_ms,
            end_ms: rng.end_ms,
            reason: format!("PartialResponse: {}", msgs.join("; ")),
        }]
    };
    (failed, notes)
}

/// `float(x)` of a JSON sample field (a string such as "1.5", "NaN", "+Inf", or a number).
fn py_float(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let t = s.trim();
            let l = t.to_ascii_lowercase();
            match l.as_str() {
                "nan" | "+nan" | "-nan" => Some(f64::NAN),
                "inf" | "+inf" | "infinity" | "+infinity" => Some(f64::INFINITY),
                "-inf" | "-infinity" => Some(f64::NEG_INFINITY),
                _ => t
                    .replace('_', "")
                    .parse()
                    .ok()
                    .filter(|_| !t.starts_with('_') && !t.ends_with('_')),
            }
        }
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn ms_of(ts_s: f64) -> i64 {
    round_half_even(ts_s * 1000.0) as i64
}

/// `dict(item["metric"])` and `list(item["values"])`, or the malformed-series error.
fn metric_and_values(item: &Value) -> Result<(Labels, Vec<Value>)> {
    let bad = || malformed(format!("malformed series {} in query result", pyjson::py_repr(item)));
    let m = item.get("metric").and_then(Value::as_object).ok_or_else(bad)?;
    let vals = item.get("values").and_then(Value::as_array).ok_or_else(bad)?;
    let mut labels = Labels::new();
    for (k, v) in m {
        labels.insert(k.clone(), pyjson::py_str(v));
    }
    Ok((labels, vals.clone()))
}

fn sample_pair(sample: &Value) -> Result<(f64, f64)> {
    let bad = || malformed(format!("malformed sample {} in query result", pyjson::py_repr(sample)));
    let a = sample.as_array().ok_or_else(bad)?;
    let ts = a.first().and_then(py_float).ok_or_else(bad)?;
    let v = a.get(1).and_then(py_float).ok_or_else(bad)?;
    Ok((ts, v))
}

/// `f"{x:.3f}"` of a ms timestamp as seconds.
fn secs3(ms: i64) -> String {
    format!("{:.3}", ms as f64 / 1000.0)
}

/// The series interval of one metric on a source whose jobs differ.
#[derive(Clone, Debug, PartialEq)]
pub struct MetricSpacing {
    /// the coarsest learned interval of the jobs its series are in; None: unknown
    pub ms: Option<i64>,
    /// the jobs it was taken from, or why it is unknown
    pub why: String,
    pub at_ms: i64,
}

struct Learned {
    resolution_ms: i64,
    /// configured | learned | assumed
    origin: &'static str,
    learned: Option<Map<String, Value>>,
    /// learned scrape spacing per job label ("" = no job label), sorted by job
    job_resolution_ms: BTreeMap<String, i64>,
    metric_spacing: HashMap<String, MetricSpacing>,
}

pub struct PromQlSource {
    name: String,
    pub base_url: String,
    flavor: String,
    pub backend: Option<String>,
    pub max_range_s: Option<i64>,
    pub configured_resolution_ms: Option<i64>,
    pub limits: Limits,
    headers: Vec<(String, String)>,
    gate: Gate,
    token_provider: Option<Arc<dyn TokenSource>>,
    state: Mutex<Learned>,
}

pub struct PromQlOptions {
    pub flavor: String,
    pub resolution_ms: Option<i64>,
    pub limits: Limits,
    pub headers: Vec<(String, String)>,
    pub gate: Gate,
    pub backend: Option<String>,
    pub token_provider: Option<Arc<dyn TokenSource>>,
    pub max_range_s: Option<i64>,
}

impl Default for PromQlOptions {
    fn default() -> Self {
        PromQlOptions {
            flavor: "victoriametrics".into(),
            resolution_ms: None,
            limits: Limits::default(),
            headers: vec![],
            gate: Gate::default(),
            backend: None,
            token_provider: None,
            max_range_s: None,
        }
    }
}

impl PromQlSource {
    pub fn new(name: &str, base_url: &str, o: PromQlOptions) -> PromQlSource {
        let mut headers = vec![("User-Agent".to_string(), http::user_agent())];
        headers.extend(o.headers);
        PromQlSource {
            name: name.into(),
            base_url: base_url.trim_end_matches('/').into(),
            flavor: o.flavor,
            backend: o.backend,
            max_range_s: o.max_range_s,
            configured_resolution_ms: o.resolution_ms,
            limits: o.limits,
            headers,
            gate: o.gate,
            token_provider: o.token_provider,
            state: Mutex::new(Learned {
                resolution_ms: o.resolution_ms.unwrap_or(DEFAULT_RESOLUTION_MS),
                origin: if o.resolution_ms.is_some() {
                    "configured"
                } else {
                    "assumed"
                },
                learned: None,
                job_resolution_ms: BTreeMap::new(),
                metric_spacing: HashMap::new(),
            }),
        }
    }

    /// Build a live source; resolves the static secret reference now (MissingSecret). An OAuth
    /// source gets its token provider from the caller.
    pub fn from_spec(
        spec: &SourceSpec,
        environ: &HashMap<String, String>,
        token_provider: Option<Arc<dyn TokenSource>>,
    ) -> Result<PromQlSource> {
        let headers = match &spec.auth {
            Some(Auth::Static(a)) => a.headers(environ)?,
            _ => vec![],
        };
        Ok(PromQlSource::new(
            &spec.name,
            &spec.url,
            PromQlOptions {
                flavor: spec.flavor.clone(),
                resolution_ms: spec.resolution_ms,
                limits: Limits {
                    timeout_s: spec.politeness.timeout_s,
                    ..Limits::default()
                },
                headers,
                gate: Gate::new(
                    spec.politeness.max_concurrency as usize,
                    spec.politeness.min_interval_ms as u64,
                ),
                backend: None,
                token_provider: if matches!(spec.auth, Some(Auth::OAuth(_))) {
                    token_provider
                } else {
                    None
                },
                max_range_s: spec.politeness.max_range_s,
            },
        ))
    }

    fn st(&self) -> std::sync::MutexGuard<'_, Learned> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn semantics(&self) -> &'static MissingDataSemantics {
        semantics_for(self.backend.as_deref(), &self.flavor)
    }

    pub fn job_resolution_ms(&self) -> BTreeMap<String, i64> {
        self.st().job_resolution_ms.clone()
    }

    /// `expr` over each step: a range selector, or a subquery evaluated every `resolution_ms`.
    pub fn window(&self, expr: &str, step_ms: i64, resolution_ms: Option<i64>) -> String {
        let window = format_duration(step_ms);
        if is_selector(expr) {
            return format!("{}[{window}]", expr.trim());
        }
        let res = format_duration(resolution_ms.unwrap_or_else(|| self.resolution_ms()));
        format!("({})[{window}:{res}]", expr.trim())
    }

    fn observed_count(&self, expr: &str, step_ms: i64) -> Option<String> {
        if is_selector(expr) {
            return None;
        }
        tn_model::observed::observed_count_query(expr, &format_duration(step_ms))
    }

    /// field -> query, in Python's dict order.
    pub fn build_queries(&self, expr: &str, step_ms: i64, resolution_ms: Option<i64>) -> Vec<(String, String)> {
        let win = self.window(expr, step_ms, resolution_ms);
        let mut q: Vec<(String, String)> = if self.flavor == "victoriametrics" {
            vec![
                ("rollup".into(), format!("rollup({win})")),
                ("count".into(), format!("count_over_time({win})")),
            ]
        } else {
            FIELDS
                .iter()
                .map(|f| (f.to_string(), format!("{f}_over_time({win})")))
                .collect()
        };
        if let Some(observed) = self.observed_count(expr, step_ms) {
            for (k, v) in q.iter_mut() {
                if k == "count" {
                    *v = observed.clone();
                }
            }
        }
        q
    }

    async fn stale_ended(&self, expr: &str, rng: TimeRange, step_ms: i64) -> Result<Option<Vec<String>>> {
        let lookback = self.semantics().stale_end_lookback();
        let Some(lookback) = lookback else {
            return Ok(None);
        };
        let Some(max_ms) = lookback.max_ms else {
            return Ok(None);
        };
        if !is_selector(expr) {
            return Ok(None);
        }
        let matrix = self
            .query_range(&format!("timestamp({})", expr.trim()), rng, step_ms)
            .await?;
        let mut ended = vec![];
        for item in &matrix.result {
            let bad = || malformed(format!("malformed series {} in query result", pyjson::py_repr(item)));
            let (mut labels, values) = metric_and_values(item)?;
            let last = values.last().ok_or_else(bad)?;
            let pair = last.as_array().ok_or_else(bad)?;
            let step_s = pair.first().and_then(py_float).ok_or_else(bad)?;
            let sample_s = pair.get(1).and_then(py_float).ok_or_else(bad)?;
            labels.remove("__name__");
            let next_step_ms = ms_of(step_s) + step_ms;
            let age_ms = next_step_ms - ms_of(sample_s);
            let within = if lookback.exclusive {
                age_ms < max_ms
            } else {
                age_ms <= max_ms
            };
            if next_step_ms <= rng.end_ms && within {
                ended.push(series_id(&self.name, &labels));
            }
        }
        ended.sort();
        Ok(Some(ended))
    }

    async fn stale_ended_in(
        &self,
        expr: &str,
        rng: TimeRange,
        step_ms: i64,
        sids: &[String],
    ) -> Result<Option<Vec<String>>> {
        let ended = self.stale_ended(expr, rng, step_ms).await?;
        let keep: BTreeSet<&String> = sids.iter().collect();
        Ok(ended.map(|e| e.into_iter().filter(|s| keep.contains(s)).collect()))
    }

    async fn reset_cells(
        &self,
        expr: &str,
        rng: TimeRange,
        step_ms: i64,
        sids: &[String],
        resolution_ms: Option<i64>,
    ) -> Result<Option<Vec<(String, i64)>>> {
        if !self.semantics().reset_visible_in_step_window.value {
            return Ok(None);
        }
        let kept: BTreeSet<&String> = sids.iter().collect();
        let win = self.window(expr, step_ms, resolution_ms);
        let matrix = self.query_range(&format!("resets({win})"), rng, step_ms).await?;
        let mut cells = vec![];
        for item in &matrix.result {
            let (mut labels, values) = metric_and_values(item)?;
            let mut samples = vec![];
            for s in &values {
                let (t, v) = sample_pair(s)
                    .map_err(|_| malformed(format!("malformed series {} in query result", pyjson::py_repr(item))))?;
                samples.push((ms_of(t), v));
            }
            labels.remove("__name__");
            let sid = series_id(&self.name, &labels);
            if kept.contains(&sid) {
                cells.extend(
                    samples
                        .into_iter()
                        .filter(|(_, v)| *v > 0.0)
                        .map(|(ts, _)| (sid.clone(), ts)),
                );
            }
        }
        cells.sort();
        Ok(Some(cells))
    }

    fn check_steps(rng: TimeRange, step_ms: i64) -> Result<()> {
        let steps = (rng.end_ms - rng.start_ms).div_euclid(step_ms) + 1;
        if steps > MAX_STEPS_PER_QUERY {
            return Err(SourceError::limit(
                format!("{steps} steps exceeds {MAX_STEPS_PER_QUERY} per query"),
                "use a coarser step or a shorter range",
            ));
        }
        Ok(())
    }

    async fn attempt(
        &self,
        url: &str,
        params: &[(String, String)],
        headers: &[(String, String)],
        timeout_s: f64,
    ) -> Result<(u16, String)> {
        let _slot = self.gate.slot().await;
        let mut req = http::client()
            .get(url)
            .query(params)
            .timeout(Duration::from_secs_f64(timeout_s));
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let resp = req.send().await.map_err(|e| self.transport_error(e, timeout_s))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.map_err(|e| self.transport_error(e, timeout_s))?;
        Ok((status, text))
    }

    fn transport_error(&self, e: reqwest::Error, timeout_s: f64) -> SourceError {
        if e.is_timeout() {
            return SourceError::unavailable(
                format!("query timed out after {}s", pyjson::float_repr(timeout_s)),
                "narrow the selector, shorten the range, or use a coarser step",
            );
        }
        SourceError::unavailable(
            format!("cannot reach {}: {}", self.base_url, error_text(&e)),
            "check the source URL and that the server is running",
        )
    }

    /// GET `path` and return the success envelope.
    pub async fn get_json(&self, path: &str, params: &[(String, String)], timeout_s: Option<f64>) -> Result<Value> {
        let url = format!("{}{path}", self.base_url);
        let timeout_s = timeout_s.unwrap_or(self.limits.timeout_s);
        let mut headers = self.headers.clone();
        if let Some(tp) = &self.token_provider {
            headers.extend(tp.headers().await?);
        }
        let (mut status, mut text) = self.attempt(&url, params, &headers, timeout_s).await?;
        if status == 401
            && let Some(tp) = &self.token_provider
        {
            let rejected = headers
                .iter()
                .find(|(k, _)| k == "Authorization")
                .map(|(_, v)| v.strip_prefix("Bearer ").unwrap_or(v).to_string())
                .unwrap_or_default();
            if tp.on_401_checked(&rejected).await? {
                let mut fresh = self.headers.clone();
                fresh.extend(tp.headers().await?);
                (status, text) = self.attempt(&url, params, &fresh, timeout_s).await?;
            }
        }
        if status == 401 && self.token_provider.is_some() {
            return Err(SourceError::hinted(
                format!("authentication failed (HTTP 401) querying {}", self.base_url),
                "re-run source_connect to log in again",
            ));
        }
        if status == 429 || status >= 500 {
            return Err(SourceError::unavailable(
                format!("source returned HTTP {status}"),
                "the source is overloaded or failing; retry shortly or narrow the query",
            ));
        }
        let body: Value = match serde_json::from_str(&text) {
            Ok(b) => b,
            Err(_) => {
                raise_if_limit(&text)?;
                return Err(SourceError::unavailable(
                    format!("non-JSON response from source (HTTP {status})"),
                    "check the source URL points at a Prometheus-compatible API, not a proxy page",
                ));
            }
        };
        let Some(obj) = body.as_object() else {
            return Err(malformed(format!("unexpected response body {}", py_type(&body))));
        };
        if obj.get("status").and_then(Value::as_str) != Some("success") {
            let err = obj.get("error").map(pyjson::py_str);
            raise_if_limit(err.as_deref().unwrap_or(""))?;
            return Err(SourceError::hinted(
                format!("query failed: {}", err.unwrap_or_else(|| format!("HTTP {status}"))),
                "check PromQL/MetricsQL syntax and metric names",
            ));
        }
        Ok(body)
    }

    pub async fn query_range(&self, query: &str, rng: TimeRange, step_ms: i64) -> Result<Matrix> {
        if let Some(max) = self.max_range_s
            && rng.end_ms - rng.start_ms > max * 1000
        {
            return Err(SourceError::limit(
                format!(
                    "range of {}s exceeds the {max}s this shared source allows per query ({})",
                    (rng.end_ms - rng.start_ms).div_euclid(1000),
                    self.name
                ),
                format!("query at most {max}s at a time (split the range, or ask a narrower window)"),
            ));
        }
        let step = format!("{:.3}", step_ms as f64 / 1000.0);
        let step = format!("{}s", step.trim_end_matches('0').trim_end_matches('.'));
        let mut params = vec![
            ("query".to_string(), query.to_string()),
            ("start".to_string(), secs3(rng.start_ms)),
            ("end".to_string(), secs3(rng.end_ms)),
            ("step".to_string(), step),
        ];
        if self.flavor == "victoriametrics" {
            params.push(("nocache".into(), "1".into()));
        }
        let body = self.get_json("/api/v1/query_range", &params, None).await?;
        let data = body.get("data");
        let Some(data) = data
            .and_then(Value::as_object)
            .filter(|d| d.contains_key("resultType") && d.contains_key("result"))
        else {
            return Err(malformed("response missing data.resultType / data.result"));
        };
        if data["resultType"] != "matrix" {
            return Err(SourceError::hinted(
                format!("expected matrix result, got {}", pyjson::py_str(&data["resultType"])),
                "use an expression that returns a range of values, not a scalar or string",
            ));
        }
        let Some(result) = data["result"].as_array() else {
            return Err(malformed("data.result is not a list"));
        };
        let (mut partial, notes) = classify_warnings(body.get("warnings"));
        if body.get("isPartial") == Some(&Value::Bool(true)) {
            partial = Some(match partial {
                Some(p) if !p.is_empty() => format!("{VM_PARTIAL}; {p}"),
                _ => VM_PARTIAL.to_string(),
            });
        }
        Ok(Matrix {
            result: result.clone(),
            partial,
            notes,
        })
    }

    fn observed_cells(&self, result: &[Value]) -> Result<BTreeSet<(String, i64)>> {
        let mut cells = BTreeSet::new();
        for item in result {
            let bad = || malformed(format!("malformed series {} in query result", pyjson::py_repr(item)));
            let (mut labels, values) = metric_and_values(item).map_err(|_| bad())?;
            labels.remove("__name__");
            let sid = series_id(&self.name, &labels);
            for s in &values {
                let (t, v) = sample_pair(s).map_err(|_| bad())?;
                if v > 0.0 {
                    cells.insert((sid.clone(), ms_of(t)));
                }
            }
        }
        Ok(cells)
    }

    async fn check_le_layouts(&self, selector: &str, by: &[String], at_ms: i64) -> Result<()> {
        let probe = format!(
            "count by (le{}) ({selector})",
            by.iter().map(|b| format!(", {b}")).collect::<String>()
        );
        let params = vec![("query".to_string(), probe), ("time".to_string(), secs3(at_ms))];
        let Ok(body) = self.get_json("/api/v1/query", &params, None).await else {
            return Ok(());
        };
        let Some(items) = body.get("data").and_then(|d| d.get("result")).and_then(Value::as_array) else {
            return Ok(());
        };
        let mut counts: Vec<(Vec<String>, Vec<u64>)> = vec![];
        for item in items {
            let Some(m) = item.get("metric").and_then(Value::as_object) else {
                return Ok(());
            };
            let Some(v) = item.get("value").and_then(|v| v.get(1)).and_then(py_float) else {
                return Ok(());
            };
            let key: Vec<String> = by
                .iter()
                .map(|b| m.get(b).map(pyjson::py_str).unwrap_or_default())
                .collect();
            let bits = v.to_bits();
            match counts.iter_mut().find(|(k, _)| *k == key) {
                Some((_, set)) => {
                    if !set.contains(&bits) {
                        set.push(bits)
                    }
                }
                None => counts.push((key, vec![bits])),
            }
        }
        if counts.iter().any(|(_, c)| c.len() > 1) {
            return Err(SourceError::hinted(
                "series in the same group have different bucket layouts (le sets), so summing by le gives wrong \
                 cumulative counts",
                "group by the label that distinguishes the layouts (by=[...], e.g. job or service), or narrow the \
                 selector to one layout",
            ));
        }
        Ok(())
    }

    // discovery ---------------------------------------------------------------------------

    async fn listing(&self, path: &str, params: &[(String, String)]) -> Result<Value> {
        let body = self
            .get_json(path, params, Some(self.limits.discover_timeout_s))
            .await?;
        Ok(body.get("data").cloned().unwrap_or(Value::Null))
    }

    async fn discover_metadata(&self, names: &BTreeSet<String>) -> Option<BTreeMap<String, Meta>> {
        let mut union: BTreeMap<String, Meta> = BTreeMap::new();
        let mut succeeded = false;
        for _ in 0..METADATA_ATTEMPTS {
            let Ok(data) = self.listing("/api/v1/metadata", &[]).await else {
                continue;
            };
            let Some(data) = data.as_object() else {
                continue;
            };
            succeeded = true;
            for (name, entries) in data {
                if union.contains_key(name) {
                    continue;
                }
                let Some(e) = entries.as_array().and_then(|a| a.first()) else {
                    continue;
                };
                let kind = e
                    .get("type")
                    .and_then(Value::as_str)
                    .filter(|k| METRIC_TYPES.contains(k));
                let text = |k: &str| {
                    e.get(k)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                };
                union.insert(
                    name.clone(),
                    Meta {
                        metric_type: kind.map(String::from),
                        help: text("help"),
                        unit: text("unit"),
                    },
                );
            }
            if names.iter().all(|n| union.contains_key(n)) {
                break;
            }
        }
        succeeded.then_some(union)
    }

    async fn discover_cardinality(&self) -> Option<BTreeMap<String, i64>> {
        let params = vec![
            ("limit".to_string(), "100".to_string()),
            ("topN".to_string(), "100".to_string()),
        ];
        let data = self.listing("/api/v1/status/tsdb", &params).await.ok()?;
        let rows = data.get("seriesCountByMetricName")?.as_array()?;
        let mut out = BTreeMap::new();
        for r in rows {
            let name = r.get("name").map(pyjson::py_str)?;
            let v = r.get("value")?;
            let n = match v {
                Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64))?,
                Value::String(s) => s.trim().parse().ok()?,
                _ => return None,
            };
            out.insert(name, n);
        }
        Some(out)
    }

    /// Values of one label among series matching `match_` with samples in `rng` (the index
    /// answers it). Sorted; at most `limit` when given.
    pub async fn label_values(
        &self,
        label: &str,
        match_: &[String],
        rng: Option<TimeRange>,
        limit: Option<usize>,
    ) -> Result<Vec<String>> {
        let mut params: Vec<(String, String)> = match_.iter().map(|m| ("match[]".to_string(), m.clone())).collect();
        if let Some(r) = rng {
            params.push(("start".into(), secs3(r.start_ms)));
            params.push(("end".into(), secs3(r.end_ms)));
        }
        if let Some(l) = limit {
            params.push(("limit".into(), l.to_string()));
        }
        let body = self
            .get_json(&format!("/api/v1/label/{label}/values"), &params, None)
            .await?;
        let Some(data) = body.get("data").and_then(Value::as_array) else {
            return Err(malformed(format!("label values for {label} are not a list")));
        };
        let mut vals: Vec<String> = data.iter().map(pyjson::py_str).collect();
        vals.sort();
        if let Some(l) = limit {
            vals.truncate(l);
        }
        Ok(vals)
    }

    /// Per job label: the median sample spacing (ms) of each series of `selector` with >= 3 raw
    /// samples in the SPACING_WINDOW up to `at_ms`, for at most SPACING_SERIES series.
    pub async fn sample_spacing(&self, selector: &str, at_ms: Option<i64>) -> Result<BTreeMap<String, Vec<i64>>> {
        let mut params = vec![
            ("query".to_string(), format!("{}[{SPACING_WINDOW}]", selector.trim())),
            ("limit".to_string(), SPACING_SERIES.to_string()),
        ];
        if let Some(t) = at_ms {
            params.push(("time".into(), secs3(t)));
        }
        let body = self.get_json("/api/v1/query", &params, None).await?;
        let mut out: BTreeMap<String, Vec<i64>> = BTreeMap::new();
        let result = body.get("data").and_then(|d| d.get("result")).and_then(Value::as_array);
        for r in result.into_iter().flatten() {
            let Some(values) = r.get("values").and_then(Value::as_array) else {
                continue;
            };
            if values.len() < 3 {
                continue;
            }
            let ts: Vec<f64> = values.iter().filter_map(|v| v.get(0).and_then(py_float)).collect();
            let mut gaps: Vec<f64> = ts.windows(2).map(|w| w[1] - w[0]).collect();
            gaps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let ms = round_half_even(gaps[gaps.len() / 2] * 1000.0) as i64;
            if ms > 0 {
                let job = r
                    .get("metric")
                    .and_then(|m| m.get("job"))
                    .map(pyjson::py_str)
                    .unwrap_or_default();
                out.entry(job).or_default().push(ms);
            }
        }
        Ok(out)
    }

    /// Measure the scrape spacing: the median raw-sample spacing per series of `up`, else of the
    /// first candidate metric with recent samples; the resolution becomes the coarsest job's.
    pub async fn measure_resolution(&self, candidates: &[String]) -> Value {
        let mut by_job = BTreeMap::new();
        let mut probed: Option<String> = None;
        let sels: Vec<String> = std::iter::once("up".to_string())
            .chain(candidates.iter().cloned())
            .collect();
        for sel in sels {
            match self.sample_spacing(&sel, None).await {
                Ok(b) if !b.is_empty() => {
                    by_job = b;
                    probed = Some(sel);
                    break;
                }
                _ => continue,
            }
        }
        let mut info = Map::new();
        info.insert("probed".into(), json!(probed));
        info.insert("window".into(), json!(SPACING_WINDOW));
        if by_job.is_empty() {
            info.insert(
                "note".into(),
                json!(format!(
                    "no series with >= 3 samples in the last {SPACING_WINDOW}: scrape spacing unknown"
                )),
            );
            self.st().learned = Some(info);
            return self.resolution_info();
        }
        let jobs: BTreeMap<String, i64> = by_job
            .iter()
            .map(|(j, v)| {
                let mut v = v.clone();
                v.sort();
                let med = v[v.len() / 2];
                (
                    j.clone(),
                    1_000.max(round_half_even(med as f64 / 1_000.0) as i64 * 1_000),
                )
            })
            .collect();
        let coarsest = jobs.values().copied().max().unwrap_or(1_000);
        let learned = coarsest.clamp(1_000, 3_600_000);
        info.insert("resolution_ms".into(), json!(learned));
        let named: Map<String, Value> = jobs
            .iter()
            .map(|(j, ms)| {
                (
                    if j.is_empty() {
                        "(no job label)".to_string()
                    } else {
                        j.clone()
                    },
                    json!(format_duration(*ms)),
                )
            })
            .collect();
        info.insert("by_job".into(), Value::Object(named));
        info.insert("series".into(), json!(by_job.values().map(Vec::len).sum::<usize>()));
        let distinct: BTreeSet<i64> = jobs.values().copied().collect();
        if distinct.len() > 1 {
            info.insert(
                "note".into(),
                json!(
                    "jobs are scraped at different intervals: the series interval used is the coarsest, so every series \
                     has a sample per step; finer jobs are read at it"
                ),
            );
        }
        {
            let mut st = self.st();
            st.job_resolution_ms = jobs;
            st.metric_spacing.clear();
            st.learned = Some(info);
            if self.configured_resolution_ms.is_none() {
                st.resolution_ms = learned;
                st.origin = "learned";
            }
        }
        self.resolution_info()
    }

    pub fn cached_metric_spacing(&self, metric: &str, now_ms: i64) -> Option<MetricSpacing> {
        let st = self.st();
        let got = st.metric_spacing.get(metric)?;
        if got.ms.is_none() && now_ms - got.at_ms > METRIC_UNKNOWN_TTL_MS {
            return None;
        }
        Some(got.clone())
    }

    /// The series interval of `metric`: the coarsest learned per-job interval of the jobs its
    /// series are in, when every series holds the samples its job's interval gives.
    pub async fn metric_spacing(&self, metric: &str, now_ms: i64) -> MetricSpacing {
        if let Some(got) = self.cached_metric_spacing(metric, now_ms) {
            return got;
        }
        let (origin, jobs_empty) = {
            let st = self.st();
            (st.origin, st.job_resolution_ms.is_empty())
        };
        if origin != "learned" || jobs_empty {
            return MetricSpacing {
                ms: None,
                why: "the per-job series intervals are not learned".into(),
                at_ms: now_ms,
            };
        }
        let win = format_duration(METRIC_PROBE_WINDOW_MS);
        let params = vec![
            (
                "query".to_string(),
                format!(
                    "min by (job) (count_over_time({{__name__={}}}[{win}]))",
                    pyjson::dumps(&json!(metric))
                ),
            ),
            ("time".to_string(), secs3(now_ms - METRIC_PROBE_LAG_MS)),
        ];
        let body = match self.get_json("/api/v1/query", &params, None).await {
            Ok(b) => b,
            Err(e) => {
                return MetricSpacing {
                    ms: None,
                    why: format!("the spacing probe failed ({e})"),
                    at_ms: now_ms,
                };
            }
        };
        let result = body
            .get("data")
            .and_then(|d| d.get("result"))
            .cloned()
            .unwrap_or(Value::Null);
        let got = self.spacing_of(metric, &result, now_ms);
        self.st().metric_spacing.insert(metric.to_string(), got.clone());
        got
    }

    fn spacing_of(&self, metric: &str, result: &Value, now_ms: i64) -> MetricSpacing {
        let win = format_duration(METRIC_PROBE_WINDOW_MS);
        let mut rows: Vec<(String, f64)> = vec![];
        for r in result.as_array().into_iter().flatten() {
            let job = r
                .get("metric")
                .and_then(|m| m.get("job"))
                .map(pyjson::py_str)
                .unwrap_or_default();
            if let Some(v) = r.get("value").and_then(|v| v.get(1)).and_then(py_float) {
                rows.push((job, v));
            }
        }
        if rows.is_empty() {
            return MetricSpacing {
                ms: None,
                why: format!("no samples of {metric} in the {win} probed"),
                at_ms: now_ms,
            };
        }
        rows.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        });
        let job_res = self.st().job_resolution_ms.clone();
        let mut jobs: Vec<(String, i64)> = vec![];
        for (job, count) in rows {
            let name = if job.is_empty() {
                "(no job label)".to_string()
            } else {
                job.clone()
            };
            let Some(interval) = job_res.get(&job).copied() else {
                return MetricSpacing {
                    ms: None,
                    why: format!("job {name} has no learned series interval"),
                    at_ms: now_ms,
                };
            };
            let expected = METRIC_PROBE_WINDOW_MS / interval;
            if expected < 4 || count < (expected - 1) as f64 {
                return MetricSpacing {
                    ms: None,
                    why: format!(
                        "a series of job {name} holds {} samples in {win}, not the {expected} its {} interval gives (a \
                         recording rule, missed scrapes or a series that started in the window)",
                        pyjson::format_g(count, 6),
                        format_duration(interval)
                    ),
                    at_ms: now_ms,
                };
            }
            match jobs.iter_mut().find(|(j, _)| *j == name) {
                Some(e) => e.1 = interval,
                None => jobs.push((name, interval)),
            }
        }
        let ms = jobs.iter().map(|(_, v)| *v).max();
        let why = format!(
            "job {}",
            jobs.iter()
                .map(|(j, v)| format!("{j} {}", format_duration(*v)))
                .collect::<Vec<_>>()
                .join(", ")
        );
        MetricSpacing { ms, why, at_ms: now_ms }
    }

    /// Release the token provider (OAuth).
    pub async fn aclose(&self) {
        if let Some(tp) = &self.token_provider {
            tp.close().await;
        }
    }
}

#[derive(Clone, Debug)]
struct Meta {
    metric_type: Option<String>,
    help: Option<String>,
    unit: Option<String>,
}

/// Classic: _bucket with _sum and _count series. Native: typed histogram with no _bucket.
fn histogram_families(names: &BTreeSet<String>, meta: &BTreeMap<String, Meta>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for n in names {
        if let Some(base) = n.strip_suffix("_bucket")
            && names.contains(&format!("{base}_sum"))
            && names.contains(&format!("{base}_count"))
        {
            out.insert(base.to_string(), "classic".to_string());
        }
    }
    for (key, m) in meta {
        if m.metric_type.as_deref() != Some("histogram") {
            continue;
        }
        let base = key.strip_suffix("_bucket").unwrap_or(key).to_string();
        if out.contains_key(&base) {
            continue;
        }
        let kind = if names.contains(&format!("{base}_bucket")) {
            "classic"
        } else {
            "native"
        };
        out.insert(base, kind.to_string());
    }
    out
}

/// `type(v).__name__` of a JSON value as Python sees it.
fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// The innermost cause's text of a transport error (httpx prints the OS error).
fn error_text(e: &reqwest::Error) -> String {
    let mut src: &dyn std::error::Error = e;
    while let Some(s) = src.source() {
        src = s;
    }
    src.to_string()
}

#[async_trait]
impl Source for PromQlSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn identity(&self) -> String {
        format!("{}|{}|{}", self.flavor, self.base_url, self.resolution_ms())
    }

    fn resolution_ms(&self) -> i64 {
        self.st().resolution_ms
    }

    fn query_language(&self) -> QueryLanguage {
        QueryLanguage::Promql
    }

    fn flavor(&self) -> &str {
        &self.flavor
    }

    async fn fetch(&self, expr: &str, rng: TimeRange, step_ms: i64, resolution_ms: Option<i64>) -> Result<FetchResult> {
        Self::check_steps(rng, step_ms)?;
        let queries = self.build_queries(expr, step_ms, resolution_ms);
        let derived = self.observed_count(expr, step_ms).is_some();
        let results: Vec<Matrix> =
            futures::future::try_join_all(queries.iter().map(|(_, q)| self.query_range(q, rng, step_ms))).await?;
        // (sid, ts) -> field -> value (None: present as null)
        let mut cells: BTreeMap<(String, i64), BTreeMap<&'static str, Option<f64>>> = BTreeMap::new();
        let mut labels_by_sid: BTreeMap<String, Labels> = BTreeMap::new();
        let mut named: HashMap<(String, String), Option<String>> = HashMap::new();
        for ((query_field, _), matrix) in queries.iter().zip(&results) {
            for item in &matrix.result {
                if item.as_object().is_some_and(|o| o.contains_key("histograms")) {
                    return Err(native_histograms());
                }
                let (mut labels, samples) = metric_and_values(item)?;
                let field: Option<String> = if query_field == "rollup" {
                    labels.remove("rollup")
                } else {
                    Some(query_field.clone())
                };
                let name = labels.remove("__name__");
                let Some(field) = field.and_then(|f| FIELDS.iter().find(|x| **x == f).copied()) else {
                    continue;
                };
                let sid = series_id(&self.name, &labels);
                let key = (field.to_string(), sid.clone());
                if let Some(prev) = named.get(&key) {
                    return Err(name_collision(prev.as_deref(), name.as_deref(), &labels));
                }
                named.insert(key, name);
                labels_by_sid.insert(sid.clone(), labels);
                for sample in &samples {
                    let (ts, value) = sample_pair(sample)?;
                    let v = if value.is_finite() { value } else { f64::NAN };
                    cells
                        .entry((sid.clone(), ms_of(ts)))
                        .or_default()
                        .insert(field, Some(v));
                }
            }
        }
        if labels_by_sid.len() > self.limits.max_series {
            return Err(SourceError::limit(
                format!(
                    "query returned {} series (limit {})",
                    labels_by_sid.len(),
                    self.limits.max_series
                ),
                "narrow the selector with label filters or aggregate, e.g. sum by (service) (...)",
            ));
        }
        if cells.len() > self.limits.max_points {
            return Err(SourceError::limit(
                format!(
                    "query returned {} buckets (limit {})",
                    cells.len(),
                    self.limits.max_points
                ),
                "use a coarser step, a shorter range, or narrow the selector",
            ));
        }
        let mut notes_extra: Vec<String> = vec![];
        let partial: i64;
        let mut complete: BTreeMap<(String, i64), [Option<f64>; 4]> = BTreeMap::new();
        let get = |c: &BTreeMap<&'static str, Option<f64>>, f: &str| c.get(f).copied().flatten();
        let has = |c: &BTreeMap<&'static str, Option<f64>>, f: &str| c.contains_key(f);
        if derived {
            let no_value = |c: &BTreeMap<&'static str, Option<f64>>| !VALUES.iter().any(|f| has(c, f));
            let mut unobserved: BTreeMap<(String, i64), [Option<f64>; 4]> = BTreeMap::new();
            for (k, c) in &cells {
                let count_none = get(c, "count").is_none();
                if count_none && VALUES.iter().all(|f| has(c, f)) {
                    unobserved.insert(k.clone(), [get(c, "avg"), get(c, "min"), get(c, "max"), Some(0.0)]);
                }
                if !count_none && (no_value(c) || FIELDS.iter().all(|f| has(c, f))) {
                    complete.insert(
                        k.clone(),
                        [get(c, "avg"), get(c, "min"), get(c, "max"), get(c, "count")],
                    );
                }
            }
            partial = cells
                .values()
                .filter(|c| {
                    let n = VALUES.iter().filter(|f| has(c, f)).count();
                    n > 0 && n < 3
                })
                .count() as i64;
            let valued: BTreeSet<String> = complete
                .iter()
                .filter(|(_, c)| c[0].is_some())
                .map(|((sid, _), _)| sid.clone())
                .collect();
            let all: BTreeSet<String> = complete.keys().map(|(sid, _)| sid.clone()).collect();
            let dropped: Vec<String> = all.difference(&valued).cloned().collect();
            if !dropped.is_empty() {
                complete.retain(|(sid, _), _| valued.contains(sid));
                let mut names: Vec<String> = dropped.iter().map(|sid| labels_json(&labels_by_sid[sid])).collect();
                names.sort();
                let more = if names.len() > 3 {
                    format!(" (+{} more)", names.len() - 3)
                } else {
                    String::new()
                };
                notes_extra.push(format!(
                    "{} series had samples but no value anywhere in the time range (or labels that match no value \
                     series) and are left out: {}{more}",
                    dropped.len(),
                    names.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
                ));
            }
            let kept: BTreeSet<String> = complete.keys().map(|(sid, _)| sid.clone()).collect();
            labels_by_sid.retain(|sid, _| kept.contains(sid));
            for (k, c) in unobserved {
                if valued.contains(&k.0) {
                    complete.insert(k, c);
                }
            }
        } else {
            for (k, c) in &cells {
                if FIELDS.iter().all(|f| has(c, f)) && get(c, "count").is_some() {
                    complete.insert(
                        k.clone(),
                        [get(c, "avg"), get(c, "min"), get(c, "max"), get(c, "count")],
                    );
                }
            }
            partial = (cells.len() - complete.len()) as i64;
        }
        let buckets: Vec<Bucket> = complete
            .iter()
            .map(|((sid, ts), c)| Bucket {
                ts_ms: *ts,
                series_id: sid.clone(),
                avg: c[0],
                min: c[1],
                max: c[2],
                count: c[3].map(|n| round_half_even(n) as i64),
            })
            .collect();
        let sids: Vec<String> = labels_by_sid.keys().cloned().collect();
        let series: Vec<SeriesRow> = sids
            .iter()
            .map(|s| SeriesRow {
                series_id: s.clone(),
                labels: labels_json(&labels_by_sid[s]),
            })
            .collect();
        let refs: Vec<&Matrix> = results.iter().collect();
        let (failed, mut notes) = completeness(rng, &refs);
        notes.extend(notes_extra);
        let stale_ended = self.stale_ended_in(expr, rng, step_ms, &sids).await?;
        let reset_cells = self.reset_cells(expr, rng, step_ms, &sids, resolution_ms).await?;
        Ok(FetchResult {
            buckets,
            series,
            partial,
            failed,
            notes,
            stale_ended,
            reset_cells,
        })
    }

    async fn fetch_values(&self, expr: &str, rng: TimeRange, step_ms: i64) -> Result<FetchResult> {
        Self::check_steps(rng, step_ms)?;
        let observed_q = tn_model::observed::observed_count_query(expr, &format_duration(step_ms));
        let (matrix, count_matrix) = match &observed_q {
            None => (self.query_range(expr.trim(), rng, step_ms).await?, None),
            Some(q) => {
                let (a, b) = futures::future::try_join(
                    self.query_range(expr.trim(), rng, step_ms),
                    self.query_range(q, rng, step_ms),
                )
                .await?;
                (a, Some(b))
            }
        };
        let mut rows: Vec<(i64, String, Option<f64>)> = vec![];
        let mut labels_by_sid: BTreeMap<String, Labels> = BTreeMap::new();
        let mut named: HashMap<String, Option<String>> = HashMap::new();
        for item in &matrix.result {
            if item.as_object().is_some_and(|o| o.contains_key("histograms")) {
                return Err(native_histograms());
            }
            let (mut labels, samples) = metric_and_values(item)?;
            let name = labels.remove("__name__");
            let sid = series_id(&self.name, &labels);
            if let Some(prev) = named.get(&sid) {
                return Err(name_collision(prev.as_deref(), name.as_deref(), &labels));
            }
            named.insert(sid.clone(), name);
            labels_by_sid.insert(sid.clone(), labels);
            for sample in &samples {
                let (ts, value) = sample_pair(sample)?;
                rows.push((ms_of(ts), sid.clone(), value.is_finite().then_some(value)));
            }
        }
        if labels_by_sid.len() > self.limits.max_series {
            return Err(SourceError::limit(
                format!(
                    "query returned {} series (limit {})",
                    labels_by_sid.len(),
                    self.limits.max_series
                ),
                "narrow the selector with label filters or aggregate the histogram by fewer labels",
            ));
        }
        if let Some(cm) = &count_matrix {
            let observed = self.observed_cells(&cm.result)?;
            rows.retain(|r| observed.contains(&(r.1.clone(), r.0)));
            let kept: BTreeSet<String> = rows.iter().map(|r| r.1.clone()).collect();
            labels_by_sid.retain(|sid, _| kept.contains(sid));
        }
        rows.sort_by(|a, b| (&a.1, a.0).cmp(&(&b.1, b.0)));
        let buckets: Vec<Bucket> = rows
            .iter()
            .map(|(ts, sid, v)| Bucket {
                ts_ms: *ts,
                series_id: sid.clone(),
                avg: *v,
                min: *v,
                max: *v,
                count: Some(1),
            })
            .collect();
        let sids: Vec<String> = labels_by_sid.keys().cloned().collect();
        let series = sids
            .iter()
            .map(|s| SeriesRow {
                series_id: s.clone(),
                labels: labels_json(&labels_by_sid[s]),
            })
            .collect();
        let mut parts = vec![&matrix];
        if let Some(cm) = &count_matrix {
            parts.push(cm);
        }
        let (failed, notes) = completeness(rng, &parts);
        Ok(FetchResult {
            buckets,
            series,
            partial: 0,
            failed,
            notes,
            stale_ended: self.stale_ended_in(expr, rng, step_ms, &sids).await?,
            reset_cells: None,
        })
    }

    async fn fetch_histogram(&self, selector: &str, by: &[String], rng: TimeRange, step_ms: i64) -> Result<DistResult> {
        if !is_selector(selector) {
            return Err(SourceError::hinted(
                format!("not a metric selector: {}", pyjson::repr_str(selector)),
                HIST_HINT,
            ));
        }
        Self::check_steps(rng, step_ms)?;
        let expr = tn_model::histogram::histogram_expr(selector, by, step_ms)
            .map_err(|e| SourceError::hinted(e.0, "`by` takes plain label names other than le/vmrange"))?;
        let matrix = self.query_range(&expr, rng, step_ms).await?;
        let mut dist = tn_model::histogram::from_matrix(&self.name, &matrix.result, &expr).map_err(|e| {
            // the name clash is a SourceError of its own in Python, with its own hint
            let hint = if tn_model::histogram::is_name_clash(&e) {
                tn_model::histogram::NAME_CLASH_HINT
            } else {
                HIST_HINT
            };
            SourceError::hinted(e.0, hint)
        })?;
        if dist.scheme.kind == "classic" {
            self.check_le_layouts(selector, by, rng.end_ms).await?;
        }
        if dist.series.len() > self.limits.max_series {
            return Err(SourceError::limit(
                format!(
                    "histogram has {} series (limit {})",
                    dist.series.len(),
                    self.limits.max_series
                ),
                "group by fewer labels (by=[...]) or narrow the selector",
            ));
        }
        if dist.rows.len() > self.limits.max_points {
            return Err(SourceError::limit(
                format!(
                    "histogram has {} non-empty cells (limit {})",
                    dist.rows.len(),
                    self.limits.max_points
                ),
                "use a coarser step or a shorter range",
            ));
        }
        let (failed, notes) = completeness(rng, &[&matrix]);
        if !failed.is_empty() || !notes.is_empty() {
            dist.failed = failed;
            dist.caveats.extend(notes.iter().map(|n| format!("source_warning:{n}")));
        }
        Ok(dist)
    }

    async fn probe(&self) -> Result<Value> {
        let t0 = Instant::now();
        let mut info = Map::new();
        match self.get_json("/api/v1/status/buildinfo", &[], None).await {
            Ok(body) => {
                if let Some(data) = body.get("data").and_then(Value::as_object) {
                    for k in ["application", "version"] {
                        if let Some(v) = data.get(k) {
                            info.insert(k.into(), json!(pyjson::py_str(v)));
                        }
                    }
                }
            }
            Err(_) => {
                self.get_json("/api/v1/query", &[("query".into(), "1".into())], None)
                    .await?;
            }
        }
        let mut out = Map::new();
        out.insert("reachable".into(), json!(true));
        out.insert(
            "latency_ms".into(),
            json!(round_half_even(t0.elapsed().as_secs_f64() * 1000.0) as i64),
        );
        out.extend(info);
        Ok(Value::Object(out))
    }

    async fn discover(&self) -> Result<Discovery> {
        let mut caveats: Vec<String> = vec![];
        let mut partial = false;
        let names = self.listing("/api/v1/label/__name__/values", &[]).await?;
        let Some(arr) = names.as_array().filter(|a| a.iter().all(Value::is_string)) else {
            return Err(malformed("label values for __name__ are not a list of strings"));
        };
        let mut names: Vec<String> = arr.iter().filter_map(|v| v.as_str().map(String::from)).collect();
        if names.len() > self.limits.max_metrics {
            caveats.push(format!("metrics_truncated:{}/{}", self.limits.max_metrics, names.len()));
            names.truncate(self.limits.max_metrics);
            partial = true;
        }
        let name_set: BTreeSet<String> = names.iter().cloned().collect();
        let mut meta = match self.discover_metadata(&name_set).await {
            Some(m) => m,
            None => {
                caveats.push("metadata_unavailable".into());
                partial = true;
                BTreeMap::new()
            }
        };
        let coverage = if names.is_empty() {
            1.0
        } else {
            names.iter().filter(|n| meta.contains_key(*n)).count() as f64 / names.len() as f64
        };
        if !meta.is_empty() && coverage < 1.0 {
            caveats.push(format!(
                "metadata_coverage:{}%",
                round_half_even(coverage * 100.0) as i64
            ));
        }
        let label_names = match self.listing("/api/v1/labels", &[]).await {
            Ok(Value::Array(a)) => a.iter().map(pyjson::py_str).collect(),
            _ => {
                caveats.push("labels_unavailable".into());
                partial = true;
                vec![]
            }
        };
        let cardinality = self.discover_cardinality().await;
        if cardinality.is_none() {
            caveats.push("cardinality_unavailable".into());
            partial = true;
        } else {
            caveats.push("cardinality_top_only".into());
        }
        let histograms = histogram_families(&name_set, &meta);
        let lookback = self.semantics().stale_end_lookback();
        let bases: Vec<String> = histograms
            .iter()
            .filter(|(b, k)| *k == "classic" && !name_set.contains(*b))
            .map(|(b, _)| b.clone())
            .collect();
        for b in &bases {
            if !meta.contains_key(b)
                && let Some(m) = meta.get(&format!("{b}_bucket")).cloned()
            {
                meta.insert(b.clone(), m);
            }
        }
        let metrics = names
            .iter()
            .chain(bases.iter())
            .map(|n| match meta.get(n) {
                Some(m) => MetricInfo {
                    name: n.clone(),
                    metric_type: m.metric_type.clone(),
                    help: m.help.clone(),
                    unit: m.unit.clone(),
                    provenance: Some(METADATA_PROVENANCE.into()),
                    resets: cumulative_resets(m.metric_type.as_deref()),
                },
                None => MetricInfo::named(n),
            })
            .collect();
        Ok(Discovery {
            metrics,
            label_names,
            histograms,
            cardinality,
            metadata_coverage: coverage,
            caveats,
            partial,
            origin: tn_model::discovery::ORIGIN.into(),
            naming: "prometheus".into(),
            staleness_lookback_ms: lookback.and_then(|l| l.max_ms),
        })
    }

    async fn scrape_interval(&self, selector: &str, at_ms: Option<i64>) -> Result<Option<i64>> {
        let mut params = vec![
            ("query".to_string(), format!("{}[10m]", selector.trim())),
            ("limit".to_string(), "1".to_string()),
        ];
        if let Some(t) = at_ms {
            params.push(("time".into(), secs3(t)));
        }
        let body = self.get_json("/api/v1/query", &params, None).await?;
        let Some(first) = body
            .get("data")
            .and_then(|d| d.get("result"))
            .and_then(Value::as_array)
            .and_then(|r| r.first())
        else {
            return Ok(None);
        };
        let Some(values) = first.get("values").and_then(Value::as_array).filter(|v| v.len() >= 3) else {
            return Ok(None);
        };
        let ts: Vec<f64> = values.iter().filter_map(|v| v.get(0).and_then(py_float)).collect();
        let mut gaps: Vec<f64> = ts.windows(2).map(|w| w[1] - w[0]).collect();
        gaps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        Ok(gaps.get(gaps.len() / 2).map(|g| round_half_even(g * 1000.0) as i64))
    }

    fn resolution_info(&self) -> Value {
        let st = self.st();
        let mut out = Map::new();
        out.insert("resolution".into(), json!(format_duration(st.resolution_ms)));
        out.insert("origin".into(), json!(st.origin));
        if st.origin == "assumed" {
            out.insert(
                "note".into(),
                json!(format!(
                    "assumed {}: the scrape spacing is not learned yet (source_learn measures it; or connect with \
                     resolution=...)",
                    format_duration(DEFAULT_RESOLUTION_MS)
                )),
            );
        }
        if let Some(m) = &st.learned {
            let mut measured: Map<String, Value> = m
                .iter()
                .filter(|(k, _)| *k != "resolution_ms")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let got = m.get("resolution_ms").and_then(Value::as_i64);
            if let Some(g) = got {
                measured.insert("resolution".into(), json!(format_duration(g)));
            }
            out.insert("measured".into(), Value::Object(measured));
            if st.origin == "configured"
                && let Some(g) = got.filter(|g| *g != 0)
                && (g - st.resolution_ms).abs() > st.resolution_ms.div_euclid(5)
            {
                out.insert(
                    "mismatch".into(),
                    json!(format!(
                        "configured {} but series are scraped every {} (hint: reconnect without resolution to use the \
                         measured spacing)",
                        format_duration(st.resolution_ms),
                        format_duration(g)
                    )),
                );
            }
        }
        Value::Object(out)
    }

    fn resolution_origin(&self) -> Option<String> {
        Some(self.st().origin.to_string())
    }

    fn can_learn_resolution(&self) -> bool {
        true
    }

    async fn learn_resolution(&self, candidates: &[String]) -> Value {
        self.measure_resolution(candidates).await
    }

    async fn close(&self) {
        self.aclose().await;
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_and_windows() {
        assert!(is_selector("up"));
        assert!(is_selector(" x_total{job=\"a\"} "));
        assert!(!is_selector("rate(x[1m])"));
        let s = PromQlSource::new("default", "http://h", PromQlOptions::default());
        assert_eq!(s.window("up", 60_000, None), "up[1m]");
        assert_eq!(s.window("rate(x[1m])", 60_000, None), "(rate(x[1m]))[1m:15s]");
        let q = PromQlSource::new(
            "p",
            "http://h",
            PromQlOptions {
                flavor: "prometheus".into(),
                ..Default::default()
            },
        );
        let names: Vec<String> = q
            .build_queries("up", 60_000, None)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(names, ["avg", "min", "max", "count"]);
    }

    #[test]
    fn warnings_split() {
        let (p, n) = classify_warnings(Some(&json!(["PromQL info: x", "store down"])));
        assert_eq!(p.as_deref(), Some("store down"));
        assert_eq!(n, vec!["PromQL info: x".to_string()]);
    }
}
