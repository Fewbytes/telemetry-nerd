//! Elasticsearch / OpenSearch adapter (port of `sources/elasticsearch.py`): the caller's native
//! Query DSL, bucketed by the adapter.
//!
//! `expr` is an Elasticsearch request body (`esquery`); the adapter adds the time range and a
//! date_histogram of query-step buckets, the way the PromQL adapter adds start/end/step.
//! OpenSearch speaks the same search API, so one adapter serves both flavors; `flavor` only
//! changes how probe() reads the version.
//!
//! Query buckets carry their END time, but an Elasticsearch bucket is [t - step, t) where a
//! Prometheus one is (t - step, t]: a document stamped exactly on a boundary lands one bucket
//! later than a sample would. A `histogram`-typed FIELD is exposed as a metric
//! (`type="histogram"`) that every supported aggregation handles, except `stats` (refused with a
//! specific hint); see the Python module's docstring for the evidence.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Map, Value, json};
use tn_model::discovery::{Discovery, MetricInfo, ORIGIN};
use tn_model::distribution::{BucketScheme, ColumnRow, DistResult, DistRow};
use tn_model::pyjson::{
    dumps, dumps_compact, dumps_compact_unicode, format_g, py_repr, py_str, repr_str, truthy,
};
use tn_model::series::{
    Bucket, FailedSpan, FetchResult, Labels, SeriesRow, labels_json, series_id,
};
use tn_model::time::{TimeRange, format_duration, round_half_even};

use crate::error::{ErrorKind, Result, SourceError};
use crate::esquery::{Anchor, COUNT_AGG, EsQuery, Form, GroupKind, Need, TIME_AGG};
use crate::gate::Gate;
use crate::inflight;
use crate::semantics::{ElasticsearchMissingDataSemantics, elasticsearch};
use crate::sigv4::{SignRequest, Signer};
use crate::spec::{Auth, SourceSpec};
use crate::{Limits, QueryLanguage, Source, TokenSource};

/// `promql.MAX_STEPS_PER_QUERY` (the same ceiling for both adapters)
pub const MAX_STEPS_PER_QUERY: i64 = 11_000;
/// finest query step assumed when none is configured (documents have no series interval)
pub const DEFAULT_RESOLUTION_MS: i64 = 1_000;
pub const NUMERIC_TYPES: [&str; 9] = [
    "long",
    "integer",
    "short",
    "byte",
    "double",
    "float",
    "half_float",
    "scaled_float",
    "unsigned_long",
];
/// pre-aggregated distribution field (values/counts arrays per document, edges fixed at ingest)
pub const HISTOGRAM_FIELD_TYPE: &str = "histogram";
pub const FIELD_CAPS_PROVENANCE: &str = "elasticsearch:_field_caps";
pub const DATE_TYPES: [&str; 2] = ["date", "date_nanos"];
pub const LABEL_TYPES: [&str; 4] = ["keyword", "constant_keyword", "ip", "boolean"];
pub const NDJSON_CONTENT_TYPE: &str = "application/x-ndjson";

fn min_version(flavor: &str) -> (i64, i64) {
    if flavor == "opensearch" {
        (1, 0)
    } else {
        (7, 10)
    }
}

// ---- Python value semantics on JSON ---------------------------------------------------------

/// `float(v)` of a `json.loads` value; `None` where Python raises TypeError/ValueError.
fn py_float(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        // Rust's parser takes inf/infinity/nan in any case, as float() does
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// `int(v)` of a `json.loads` value; `None` where Python raises.
fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite())
                .map(|f| f.trunc() as i64)
        }),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// `x or default` of a `.get()` result.
fn or<'a>(x: Option<&'a Value>, default: &'a Value) -> &'a Value {
    if truthy(x) {
        x.expect("truthy")
    } else {
        default
    }
}

/// `type(v).__name__` of a `json.loads` value.
fn type_name(v: &Value) -> &'static str {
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

fn obj(v: Option<&Value>) -> Option<&Map<String, Value>> {
    v.and_then(Value::as_object)
}

static EMPTY: Value = Value::Null;
static ZERO: Value = Value::Null;

// ---- errors ---------------------------------------------------------------------------------

fn malformed(message: impl Into<String>) -> SourceError {
    SourceError::hinted(
        message,
        "retry; if it persists, check the url points at an Elasticsearch/OpenSearch cluster",
    )
}

fn no_index(pattern: &str) -> SourceError {
    SourceError::hinted(
        format!("index pattern {pattern} matches no index"),
        "check index_pattern (source_connect(..., index_pattern=..., replace=true))",
    )
}

/// `meta` value of a mapping; _field_caps returns each as a list (merged across indices).
fn meta(info: &Value, key: &str) -> Option<String> {
    let m = or(info.get("meta"), &EMPTY);
    let mut v = m.get(key);
    if let Some(Value::Array(a)) = v {
        v = a.first();
    }
    truthy(v).then(|| py_str(v.expect("truthy")))
}

fn field_unit(info: &Value) -> Option<String> {
    meta(info, "unit").map(|u| match u.as_str() {
        "micros" => "us".into(),
        "nanos" => "ns".into(),
        "byte" => "B".into(),
        _ => u,
    })
}

fn field_type(info: &Value) -> Option<String> {
    let t = match info.get("time_series_metric") {
        x if truthy(x) => x.and_then(Value::as_str).map(String::from),
        _ => meta(info, "metric_type"),
    };
    t.filter(|t| t == "gauge" || t == "counter")
}

/// (type, reason) of an Elasticsearch error: root causes first, then the error itself and its
/// caused_by chain.
pub fn causes(err: Option<&Value>) -> Vec<(String, String)> {
    fn walk(e: Option<&Value>, out: &mut Vec<(String, String)>) {
        let Some(Value::Object(e)) = e else { return };
        if let Some(Value::Array(rcs)) = e.get("root_cause") {
            for rc in rcs {
                walk(Some(rc), out);
            }
        }
        if let Some(t) = e.get("type") {
            let reason = e.get("reason").map_or(String::new(), py_str);
            out.push((py_str(t), reason));
        }
        walk(e.get("caused_by"), out);
    }
    let mut out = vec![];
    walk(err, &mut out);
    out
}

/// Map an Elasticsearch error response to the typed source errors.
pub fn raise_for(status: u16, body: &Map<String, Value>, pattern: &str) -> SourceError {
    let mut cs = causes(body.get("error"));
    if cs.is_empty()
        && let Some(Value::String(e)) = body.get("error")
    {
        cs = vec![("error".into(), e.clone())];
    }
    let kinds: BTreeSet<&str> = cs.iter().map(|(t, _)| t.as_str()).collect();
    let first = cs
        .first()
        .map_or_else(|| format!("HTTP {status}"), |(t, r)| format!("{t}: {r}"));
    if kinds.contains("too_many_buckets_exception") {
        return SourceError::limit(
            format!("too many buckets: {first}"),
            "use a coarser step, a shorter range, a larger histogram interval or fewer groups",
        );
    }
    if kinds.contains("circuit_breaking_exception") {
        return SourceError::limit(
            format!("the query needs too much memory: {first}"),
            "narrow the query: shorter range, coarser step, fewer groups",
        );
    }
    if status == 403 {
        return SourceError::hinted(
            format!("permission denied: {first}"),
            format!("the credentials need read and view_index_metadata on {pattern}"),
        )
        .with_kind(ErrorKind::Forbidden);
    }
    if kinds.contains("index_not_found_exception") {
        return no_index(pattern);
    }
    if status == 429 || status >= 500 {
        return SourceError::unavailable(
            format!("source returned HTTP {status}: {first}"),
            "the cluster is overloaded or failing; retry shortly or narrow the query",
        );
    }
    if cs.iter().any(|(_, r)| r.contains("fielddata")) {
        return SourceError::hinted(
            format!("cannot aggregate a text field: {first}"),
            "aggregate its keyword sub-field instead (e.g. message.keyword); source_learn lists the aggregatable fields",
        );
    }
    SourceError::hinted(
        format!("query failed: {first}"),
        "check the Query DSL / Lucene syntax and the field names; source_learn lists the fields",
    )
}

// ---- response shapes ------------------------------------------------------------------------

/// avg, min, max, count
type Cell = (f64, f64, f64, i64);

fn time_buckets(resp: &Map<String, Value>) -> Result<&Vec<Value>> {
    let aggs = or(resp.get("aggregations"), &EMPTY);
    let time = or(aggs.get(TIME_AGG), &EMPTY);
    match time.get("buckets") {
        Some(Value::Array(b)) => Ok(b),
        _ => Err(malformed(
            "response has no time buckets (aggregations.__tn_time.buckets)",
        )),
    }
}

fn doc_count(b: &Value) -> f64 {
    py_float(or(b.get("doc_count"), &ZERO)).unwrap_or(0.0)
}

/// First..last non-empty time bucket: before the first document is the retention edge and after
/// the last the future, unknown, never zero (min_doc_count 0 fills only between them).
fn interior(buckets: &[Value]) -> &[Value] {
    let full: Vec<usize> = buckets
        .iter()
        .enumerate()
        .filter(|(_, b)| doc_count(b) > 0.0)
        .map(|(i, _)| i)
        .collect();
    match (full.first(), full.last()) {
        (Some(&a), Some(&b)) => &buckets[a..=b],
        _ => &[],
    }
}

/// keys are bucket starts; a query bucket carries its end
fn bucket_ts(b: &Value, step_ms: i64) -> Result<i64> {
    b.get("key")
        .and_then(py_int)
        .map(|k| k + step_ms)
        .ok_or_else(|| malformed(format!("malformed time bucket {}", py_repr(b))))
}

/// (labels, the bucket holding the metric) per series in one time bucket. `composite` has no
/// `sum_other_doc_count` overflow signal: hitting the requested `size` is treated as overflow.
fn groups<'a>(q: &EsQuery, b: &'a Value) -> Result<Vec<(Labels, &'a Value)>> {
    let Some(gname) = q.group_name.as_ref().filter(|_| !q.group_fields.is_empty()) else {
        return Ok(vec![(Labels::new(), b)]);
    };
    let buckets = match b.get(gname) {
        Some(Value::Object(agg)) => match agg.get("buckets") {
            Some(Value::Array(a)) => (agg, a),
            _ => None.ok_or_else(|| grouping_missing(gname))?,
        },
        _ => return Err(grouping_missing(gname)),
    };
    let (agg, buckets) = buckets;
    let group = q.group.clone().unwrap_or(json!({}));
    let size = group.get("size").cloned().unwrap_or(json!(10));
    if q.group_kind == Some(GroupKind::Composite) {
        let full = py_float(&size).is_some_and(|s| buckets.len() as f64 >= s);
        if full {
            return Err(SourceError::limit(
                format!(
                    "composite aggregation on {} returned the full requested size ({}) in a query bucket; results \
                     may be truncated",
                    q.group_fields.join(", "),
                    py_str(&size)
                ),
                "narrow the query or the grouping fields (up to the 500-series limit)",
            ));
        }
        let mut out = vec![];
        for tb in buckets {
            let Some(Value::Object(key)) = tb.get("key") else {
                return Err(malformed(format!(
                    "composite bucket without a key object {}",
                    py_repr(tb)
                )));
            };
            let labels: Labels = q
                .group_fields
                .iter()
                .map(|f| (f.clone(), key.get(f).map_or("None".into(), py_str)))
                .collect();
            out.push((labels, tb));
        }
        return Ok(out);
    }
    let other = or(agg.get("sum_other_doc_count"), &ZERO);
    if py_float(other).is_some_and(|o| o > 0.0) {
        return Err(SourceError::limit(
            format!(
                "terms on {} returned only the top {} terms in a query bucket ({} documents fell in other terms)",
                q.group_fields[0],
                py_str(&size),
                py_str(other)
            ),
            "raise the terms size (up to the 500-series limit) or narrow the query",
        ));
    }
    Ok(buckets
        .iter()
        .map(|tb| {
            let key = tb
                .get("key_as_string")
                .or_else(|| tb.get("key"))
                .unwrap_or(&EMPTY);
            ([(q.group_fields[0].clone(), py_str(key))].into(), tb)
        })
        .collect())
}

fn grouping_missing(gname: &str) -> SourceError {
    malformed(format!(
        "time bucket without its grouping aggregation {}",
        repr_str(gname)
    ))
}

/// One histogram or range leaf bucket's [lo, hi): histogram buckets are `key` wide; range
/// buckets carry explicit `from`/`to`, missing at an open end (-inf / +inf).
fn leaf_bounds(q: &EsQuery, leaf: &Value, width: f64) -> Result<(f64, f64)> {
    let bad = || {
        malformed(format!(
            "malformed {} bucket {}",
            q.form.as_str(),
            py_repr(leaf)
        ))
    };
    if q.form == Form::Range {
        let lo = match leaf.get("from") {
            Some(v) => py_float(v).ok_or_else(bad)?,
            None => f64::NEG_INFINITY,
        };
        let hi = match leaf.get("to") {
            Some(v) => py_float(v).ok_or_else(bad)?,
            None => f64::INFINITY,
        };
        return Ok((lo, hi));
    }
    let lo = leaf.get("key").and_then(py_float).ok_or_else(bad)?;
    Ok((lo, lo + width))
}

fn percentile_value(agg: &Value) -> Option<Option<f64>> {
    let v = match agg.get("values") {
        Some(Value::Object(m)) => m.values().next(),
        Some(Value::Array(a)) if !a.is_empty() => Some(a[0].get("value").unwrap_or(&EMPTY)),
        _ => None,
    };
    match v {
        None | Some(Value::Null) => Some(None),
        Some(v) => py_float(v).map(Some),
    }
}

/// One query bucket's value of the form, or None when it holds no observation.
fn cell(q: &EsQuery, parent: &Value, step_s: f64) -> Result<Option<Cell>> {
    let bad = || {
        malformed(format!(
            "malformed {} bucket {}",
            q.form.as_str(),
            py_repr(parent)
        ))
    };
    if q.form == Form::Rate {
        let v = parent.get("doc_count").and_then(py_float).ok_or_else(bad)? / step_s;
        return Ok(Some((v, v, v, 1)));
    }
    let name = q.metric_name.as_deref().unwrap_or_default();
    let agg = parent.get(name).filter(|a| a.is_object()).ok_or_else(bad)?;
    match q.form {
        Form::FieldRate | Form::Sum => {
            let v = if truthy(agg.get("value")) {
                py_float(agg.get("value").expect("truthy")).ok_or_else(bad)?
            } else {
                0.0
            } / step_s;
            Ok(Some((v, v, v, 1)))
        }
        Form::Stats => {
            let n = if truthy(agg.get("count")) {
                py_int(agg.get("count").expect("truthy")).ok_or_else(bad)?
            } else {
                0
            };
            if n == 0 {
                return Ok(None);
            }
            let f = |k: &str| agg.get(k).and_then(py_float).ok_or_else(bad);
            Ok(Some((f("avg")?, f("min")?, f("max")?, n)))
        }
        _ => {
            let count = or(parent.get(COUNT_AGG), &EMPTY);
            let n = if truthy(count.get("value")) {
                py_int(count.get("value").expect("truthy")).ok_or_else(bad)?
            } else {
                0
            };
            let v = percentile_value(agg).ok_or_else(bad)?;
            match v {
                Some(v) if n != 0 => Ok(Some((v, v, v, n))),
                _ => Ok(None),
            }
        }
    }
}

fn in_flight_note(q: &EsQuery, docs: usize, longest_ms: f64) -> String {
    let ts = q.timestamp.unwrap_or(Anchor::End);
    let anchor = if ts == Anchor::Start {
        "[timestamp, timestamp + duration)"
    } else {
        "[timestamp − duration, timestamp)"
    };
    format!(
        "in_flight derived from {docs} document(s) of {}: each counted in flight over {anchor} (timestamp = {}, as \
         stated); ASSUMED every request logged once (no sampling) with the duration covering that span; requests \
         still running when queried have no document yet (the newest buckets undercount); longest duration seen \
         {}s (max_duration {})",
        q.field.as_deref().unwrap_or("None"),
        ts.as_str(),
        format_g(longest_ms / 1000.0, 4),
        format_duration(q.max_duration_ms.unwrap_or(0))
    )
}

/// `{**a, **b}` for header lists (later names replace earlier ones, case-insensitively).
fn merge(base: &[(String, String)], extra: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = base.to_vec();
    for (k, v) in extra {
        match out.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(k)) {
            Some(slot) => slot.1 = v.clone(),
            None => out.push((k.clone(), v.clone())),
        }
    }
    out
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// The innermost cause of a transport error (closest to Python's httpx message).
fn transport_text(e: &reqwest::Error) -> String {
    let mut cur: &dyn std::error::Error = e;
    while let Some(next) = cur.source() {
        cur = next;
    }
    cur.to_string()
}

enum Body {
    None,
    Json(Value),
    Text(String),
}

struct Response {
    status: u16,
    bytes: Vec<u8>,
}

/// Knobs of the in_flight scan (module constants in Python; tests lower them).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InFlightLimits {
    pub max_docs: usize,
    pub page: usize,
}

impl Default for InFlightLimits {
    fn default() -> Self {
        InFlightLimits {
            max_docs: inflight::MAX_DOCS,
            page: inflight::PAGE,
        }
    }
}

/// The optional constructor arguments of `ElasticsearchSource(...)`.
#[derive(Default)]
pub struct EsOptions {
    /// `elasticsearch` (default) | `opensearch`
    pub flavor: Option<String>,
    pub resolution_ms: Option<i64>,
    pub limits: Limits,
    pub client: Option<reqwest::Client>,
    pub headers: Vec<(String, String)>,
    pub gate: Option<Gate>,
    pub token_provider: Option<Arc<dyn TokenSource>>,
    /// some Grafana ES/OpenSearch proxies only pass through `_msearch`
    pub via_grafana_proxy: bool,
    pub signer: Option<Signer>,
}

pub struct ElasticsearchSource {
    name: String,
    base_url: String,
    flavor: String,
    pub index_pattern: String,
    pub time_field: String,
    pub via_grafana_proxy: bool,
    resolution_ms: i64,
    origin: &'static str,
    pub limits: Limits,
    pub in_flight_limits: InFlightLimits,
    client: reqwest::Client,
    headers: Vec<(String, String)>,
    gate: Gate,
    token_provider: Option<Arc<dyn TokenSource>>,
    signer: Option<Signer>,
    /// field -> {type: info}, until discover()
    caps: Mutex<HashMap<String, Map<String, Value>>>,
}

impl ElasticsearchSource {
    pub fn new(
        name: &str,
        base_url: &str,
        index_pattern: &str,
        time_field: &str,
        opts: EsOptions,
    ) -> Self {
        let mut headers = vec![("User-Agent".to_string(), crate::http::user_agent())];
        headers = merge(&headers, &opts.headers);
        ElasticsearchSource {
            name: name.into(),
            base_url: base_url.trim_end_matches('/').into(),
            flavor: opts.flavor.unwrap_or_else(|| "elasticsearch".into()),
            index_pattern: index_pattern.into(),
            time_field: time_field.into(),
            via_grafana_proxy: opts.via_grafana_proxy,
            resolution_ms: opts
                .resolution_ms
                .filter(|r| *r != 0)
                .unwrap_or(DEFAULT_RESOLUTION_MS),
            origin: if opts.resolution_ms.is_some_and(|r| r != 0) {
                "configured"
            } else {
                "assumed"
            },
            limits: opts.limits,
            in_flight_limits: InFlightLimits::default(),
            client: opts.client.unwrap_or_else(crate::http::client),
            headers,
            gate: opts.gate.unwrap_or_default(),
            token_provider: opts.token_provider,
            signer: opts.signer,
            caps: Mutex::new(HashMap::new()),
        }
    }

    /// Build a live source; resolves the secret reference now (MissingSecret). OAuth sources
    /// need `data_dir` (their token file lives there).
    pub fn from_spec(
        spec: &SourceSpec,
        environ: &HashMap<String, String>,
        data_dir: Option<&Path>,
    ) -> Result<Self> {
        let mut opts = EsOptions {
            flavor: Some(spec.flavor.clone()),
            resolution_ms: spec.resolution_ms,
            limits: Limits {
                timeout_s: spec.politeness.timeout_s,
                ..Limits::default()
            },
            gate: Some(Gate::new(
                spec.politeness.max_concurrency.max(1) as usize,
                spec.politeness.min_interval_ms.max(0) as u64,
            )),
            via_grafana_proxy: spec.grafana_proxy,
            ..EsOptions::default()
        };
        match &spec.auth {
            Some(Auth::OAuth(oauth)) => {
                let Some(dir) = data_dir else {
                    return Err(SourceError::new("OAuth sources need data_dir", None));
                };
                opts.token_provider = Some(Arc::new(crate::oauth::TokenProvider::new(
                    oauth,
                    &spec.name,
                    &spec.url,
                    dir,
                    environ.clone(),
                )));
            }
            Some(Auth::Static(a)) if a.scheme == "sigv4" => {
                opts.signer = Some(Signer::from_auth(a, environ)?)
            }
            Some(Auth::Static(a)) => opts.headers = a.headers(environ)?,
            None => {}
        }
        Ok(ElasticsearchSource::new(
            &spec.name,
            &spec.url,
            spec.index_pattern.as_deref().unwrap_or_default(),
            spec.time_field.as_deref().unwrap_or_default(),
            opts,
        ))
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn semantics(&self) -> &'static ElasticsearchMissingDataSemantics {
        elasticsearch()
    }

    async fn attempt(
        &self,
        method: &Method,
        url: &str,
        params: &[(String, String)],
        body: &Body,
        headers: &[(String, String)],
        timeout_s: f64,
    ) -> Result<Response> {
        let mut req = self
            .client
            .request(method.clone(), url)
            .timeout(Duration::from_secs_f64(timeout_s));
        if !params.is_empty() {
            req = req.query(params);
        }
        let mut hs = headers.to_vec();
        match body {
            Body::None => {}
            Body::Json(v) => {
                if header(&hs, "content-type").is_none() {
                    hs.push(("Content-Type".into(), "application/json".into()));
                }
                req = req.body(dumps_compact_unicode(v));
            }
            Body::Text(t) => req = req.body(t.clone()),
        }
        for (k, v) in &hs {
            req = req.header(k, v);
        }
        let map_err = |e: reqwest::Error| {
            if e.is_timeout() {
                SourceError::unavailable(
                    format!("query timed out after {}s", format_g(timeout_s, 6)),
                    "narrow the query, shorten the range, or use a coarser step",
                )
            } else {
                SourceError::unavailable(
                    format!("cannot reach {}: {}", self.base_url, transport_text(&e)),
                    "check the source url and that the cluster is up",
                )
            }
        };
        let _slot = self.gate.slot().await;
        let resp = req.send().await.map_err(map_err)?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(map_err)?.to_vec();
        Ok(Response { status, bytes })
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        params: &[(String, String)],
        body: Body,
        extra_headers: &[(String, String)],
        timeout_s: Option<f64>,
    ) -> Result<Map<String, Value>> {
        let url = format!("{}{}", self.base_url, path);
        let timeout_s = timeout_s
            .filter(|t| *t != 0.0)
            .unwrap_or(self.limits.timeout_s);
        let mut headers = merge(&self.headers, extra_headers);
        if let Some(tp) = &self.token_provider {
            headers = merge(&headers, &tp.headers().await?);
        }
        let mut body = body;
        if let Some(signer) = &self.signer {
            // a signature covers the exact bytes sent: serialize now and send that text
            if let Body::Json(v) = &body {
                body = Body::Text(dumps_compact(v));
                if header(&headers, "content-type").is_none() {
                    headers.push(("Content-Type".into(), "application/json".into()));
                }
            }
            let payload: &[u8] = match &body {
                Body::Text(t) => t.as_bytes(),
                _ => b"",
            };
            let signed = signer
                .sign(&SignRequest {
                    method: method.as_str(),
                    url: &url,
                    headers: &headers,
                    body: payload,
                    params,
                })
                .await?;
            headers = merge(&headers, &signed);
        }
        let mut resp = self
            .attempt(&method, &url, params, &body, &headers, timeout_s)
            .await?;
        if resp.status == 401
            && let Some(tp) = &self.token_provider
        {
            let auth = header(&headers, "authorization").unwrap_or_default();
            let rejected = auth.strip_prefix("Bearer ").unwrap_or(auth).to_string();
            if tp.on_401_checked(&rejected).await? {
                headers = merge(&merge(&self.headers, extra_headers), &tp.headers().await?);
                resp = self
                    .attempt(&method, &url, params, &body, &headers, timeout_s)
                    .await?;
            }
        }
        if resp.status == 401 && self.token_provider.is_some() {
            return Err(SourceError::hinted(
                format!(
                    "authentication failed (HTTP 401) querying {}",
                    self.base_url
                ),
                "re-run source_connect to log in again",
            ));
        }
        if resp.status == 401 {
            return Err(SourceError::hinted(
                "authentication failed",
                "check the secret reference and auth_scheme: apikey for Elasticsearch API keys, bearer for \
                 service-account tokens and JWTs, basic for user:pass",
            ));
        }
        let data: Value = match serde_json::from_slice(&resp.bytes) {
            Ok(v) => v,
            Err(_) if resp.status == 429 || resp.status >= 500 => {
                return Err(SourceError::unavailable(
                    format!("source returned HTTP {}", resp.status),
                    "the cluster is overloaded or failing; retry shortly",
                ));
            }
            Err(_) => {
                return Err(SourceError::unavailable(
                    format!("non-JSON response from source (HTTP {})", resp.status),
                    "check the url points at an Elasticsearch/OpenSearch cluster, not a proxy or login page",
                ));
            }
        };
        let Value::Object(data) = data else {
            return Err(malformed(format!(
                "unexpected response body {}",
                type_name(&data)
            )));
        };
        if resp.status >= 400 {
            return Err(raise_for(resp.status, &data, &self.index_pattern));
        }
        Ok(data)
    }

    async fn get(
        &self,
        path: &str,
        params: &[(&str, &str)],
        timeout_s: Option<f64>,
    ) -> Result<Map<String, Value>> {
        let params: Vec<(String, String)> = params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self.request(Method::GET, path, &params, Body::None, &[], timeout_s)
            .await
    }

    fn caps_path(&self) -> String {
        format!("/{}/_field_caps", self.index_pattern)
    }

    fn version(&self, root: &Map<String, Value>) -> Result<Map<String, Value>> {
        let v = obj(root.get("version")).cloned().unwrap_or_default();
        let number = v.get("number").map_or(String::new(), py_str);
        let found = if v.get("distribution") == Some(&json!("opensearch")) {
            "opensearch"
        } else {
            "elasticsearch"
        };
        let mut out = Map::new();
        out.insert("distribution".into(), json!(found));
        let parts: Vec<Option<i64>> = number
            .split('.')
            .take(2)
            .map(|x| x.trim().parse::<i64>().ok())
            .collect();
        let (major, minor) = match parts.as_slice() {
            [Some(a), Some(b)] => (*a, *b),
            _ => {
                out.insert(
                    "version".into(),
                    if number.is_empty() {
                        Value::Null
                    } else {
                        json!(number)
                    },
                );
                return Ok(out);
            }
        };
        let need = min_version(found);
        if (major, minor) < need {
            return Err(SourceError::hinted(
                format!(
                    "{found} {number} is not supported (needs >= {}.{})",
                    need.0, need.1
                ),
                "supported: Elasticsearch >= 7.10, OpenSearch >= 1.0",
            ));
        }
        out.insert("version".into(), json!(number));
        if found != self.flavor {
            out.insert(
                "flavor_mismatch".into(),
                json!(format!(
                    "connected as {} but the cluster reports {found} (the search API is the same; reconnect with \
                     flavor={} to silence this)",
                    self.flavor,
                    repr_str(found)
                )),
            );
        }
        Ok(out)
    }

    async fn date_fields(&self) -> Result<Vec<String>> {
        let caps = self
            .get(&self.caps_path(), &[("fields", "*")], None)
            .await?;
        let mut out: Vec<String> = obj(caps.get("fields"))
            .map(|fields| {
                fields
                    .iter()
                    .filter(|(f, t)| {
                        !f.starts_with('_')
                            && obj(Some(t))
                                .is_some_and(|t| DATE_TYPES.iter().any(|d| t.contains_key(*d)))
                    })
                    .map(|(f, _)| f.clone())
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        Ok(out)
    }

    async fn search(
        &self,
        q: &EsQuery,
        rng: TimeRange,
        step_ms: i64,
    ) -> Result<(Map<String, Value>, Vec<FailedSpan>)> {
        let steps = (rng.end_ms - rng.start_ms).div_euclid(step_ms) + 1;
        if steps > MAX_STEPS_PER_QUERY {
            return Err(SourceError::limit(
                format!("{steps} steps exceeds {MAX_STEPS_PER_QUERY} per query"),
                "use a coarser step or a shorter range",
            ));
        }
        self.check_fields(q).await?;
        let body = q.body(rng, step_ms, &self.time_field, self.limits.timeout_s);
        self.run_search(body, rng).await
    }

    /// POST one search; a timed-out or partly failed response marks `span` failed.
    async fn run_search(
        &self,
        body: Value,
        span: TimeRange,
    ) -> Result<(Map<String, Value>, Vec<FailedSpan>)> {
        let resp = if self.via_grafana_proxy {
            self.msearch_one(&body).await?
        } else {
            let path = format!("/{}/_search", self.index_pattern);
            self.request(Method::POST, &path, &[], Body::Json(body), &[], None)
                .await?
        };
        let shards = obj(resp.get("_shards")).cloned().unwrap_or_default();
        let total_zero = match shards.get("total") {
            Some(Value::Number(n)) => n.as_f64() == Some(0.0),
            Some(Value::Bool(false)) => true,
            _ => false,
        };
        if total_zero {
            return Err(no_index(&self.index_pattern));
        }
        let mut reasons = vec![];
        if resp.get("timed_out") == Some(&Value::Bool(true)) {
            reasons.push(format!(
                "the cluster timed out after {}s and returned partial results",
                format_g(self.limits.timeout_s, 6)
            ));
        }
        let failed_n = or(shards.get("failed"), &ZERO);
        if py_float(failed_n).is_some_and(|f| f > 0.0) {
            let fails = or(shards.get("failures"), &EMPTY);
            let why = match fails.as_array().and_then(|a| a.first()) {
                Some(f @ Value::Object(_)) => causes(f.get("reason")),
                _ => vec![],
            };
            let mut r = format!(
                "{} of {} shards failed",
                py_str(failed_n),
                shards.get("total").map_or("None".into(), py_str)
            );
            if let Some((t, w)) = why.first() {
                r.push_str(&format!(" ({t}: {w})"));
            }
            reasons.push(r);
        }
        let failed = if reasons.is_empty() {
            vec![]
        } else {
            vec![FailedSpan {
                start_ms: span.start_ms,
                end_ms: span.end_ms,
                reason: format!("PartialResponse: {}", reasons.join("; ")),
            }]
        };
        Ok((resp, failed))
    }

    /// POST the search `body` through the multi-search endpoint (the only search endpoint some
    /// Grafana ES/OpenSearch proxies pass through). A per-item error comes back inside the item.
    async fn msearch_one(&self, body: &Value) -> Result<Map<String, Value>> {
        let ndjson = format!(
            "{}\n{}\n",
            dumps(&json!({"index": self.index_pattern})),
            dumps(body)
        );
        let extra = [("Content-Type".to_string(), NDJSON_CONTENT_TYPE.to_string())];
        let data = self
            .request(
                Method::POST,
                "/_msearch",
                &[],
                Body::Text(ndjson),
                &extra,
                None,
            )
            .await?;
        let item = match data.get("responses") {
            Some(Value::Array(r)) if !r.is_empty() => &r[0],
            _ => return Err(malformed("_msearch response has no responses")),
        };
        let Value::Object(item) = item else {
            return Err(malformed("_msearch response item is not an object"));
        };
        if item.contains_key("error") {
            let status = if truthy(item.get("status")) {
                item.get("status").and_then(py_int).unwrap_or(400)
            } else {
                400
            };
            return Err(raise_for(
                status.clamp(0, u16::MAX as i64) as u16,
                item,
                &self.index_pattern,
            ));
        }
        Ok(item.clone())
    }

    async fn field_types(&self, field: &str) -> Result<Map<String, Value>> {
        if let Some(t) = self.caps.lock().expect("caps lock").get(field) {
            return Ok(t.clone());
        }
        let caps = self
            .get(&self.caps_path(), &[("fields", field)], None)
            .await?;
        if matches!(caps.get("indices"), Some(Value::Array(a)) if a.is_empty()) {
            return Err(no_index(&self.index_pattern));
        }
        let types: Map<String, Value> = obj(caps.get("fields"))
            .and_then(|f| obj(f.get(field)))
            .map(|t| {
                t.iter()
                    .filter(|(k, _)| *k != "unmapped")
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        self.caps
            .lock()
            .expect("caps lock")
            .insert(field.into(), types.clone());
        Ok(types)
    }

    /// Elasticsearch answers an aggregation on an unmapped field with empty results, which would
    /// read as "no data": every aggregated field is checked against the mapping first.
    async fn check_fields(&self, q: &EsQuery) -> Result<()> {
        for (field, need) in q.fields() {
            let types = self.field_types(&field).await?;
            if types.is_empty() {
                return Err(SourceError::hinted(
                    format!(
                        "field {field} is not in the mapping of {}",
                        self.index_pattern
                    ),
                    "source_learn lists the fields (then catalog_search)",
                ));
            }
            if types.len() > 1 {
                let mut names: Vec<&String> = types.keys().collect();
                names.sort();
                let names: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
                return Err(SourceError::hinted(
                    format!(
                        "field {field} is mapped as {} across the indices of {}",
                        names.join(", "),
                        self.index_pattern
                    ),
                    "narrow index_pattern to indices that agree, or aggregate another field",
                ));
            }
            let (kind, info) = types.iter().next().expect("one type");
            if kind == HISTOGRAM_FIELD_TYPE && need == Need::Numeric {
                if q.form == Form::Stats {
                    return Err(SourceError::hinted(
                        format!(
                            "field {field} is a pre-aggregated histogram field; stats is not supported against it"
                        ),
                        "Elasticsearch rejects stats/extended_stats on a histogram-typed field; use sum, percentiles, \
                         histogram or range instead (each is weighted by the field's stored counts)",
                    ));
                }
            } else if need == Need::Numeric && !NUMERIC_TYPES.contains(&kind.as_str()) {
                return Err(SourceError::hinted(
                    format!("field {field} is {kind}, not numeric"),
                    "stats, percentiles and histogram need a numeric field; source_learn lists the numeric fields as \
                     metrics",
                ));
            }
            if need == Need::Aggregatable && !truthy(info.get("aggregatable")) {
                return Err(SourceError::hinted(
                    format!("field {field} ({kind}) is not aggregatable"),
                    format!("use its keyword sub-field, e.g. {field}.keyword"),
                ));
            }
        }
        Ok(())
    }

    async fn fetch_form(&self, q: &EsQuery, rng: TimeRange, step_ms: i64) -> Result<FetchResult> {
        if q.form == Form::Histogram || q.form == Form::Range {
            return Err(SourceError::hinted(
                format!(
                    "a {} aggregation is a distribution, not a time series",
                    q.form.as_str()
                ),
                "use query_distribution(selector=<this expr>, source=...) for counts per value bucket",
            ));
        }
        if q.form == Form::InFlight {
            return self.fetch_in_flight(q, rng, step_ms).await;
        }
        let (resp, failed) = self.search(q, rng, step_ms).await?;
        let step_s = step_ms as f64 / 1000.0;
        let mut cells: BTreeMap<(String, i64), Cell> = BTreeMap::new();
        let mut labels_by_sid: BTreeMap<String, Labels> = BTreeMap::new();
        let buckets = time_buckets(&resp)?;
        let inner = interior(buckets);
        for b in inner {
            let ts = bucket_ts(b, step_ms)?;
            for (labels, parent) in groups(q, b)? {
                let sid = series_id(&self.name, &labels);
                labels_by_sid.insert(sid.clone(), labels);
                if let Some(c) = cell(q, parent, step_s)? {
                    cells.insert((sid, ts), c);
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
                "group by a field with fewer values, or narrow the query",
            ));
        }
        if matches!(q.form, Form::Rate | Form::FieldRate | Form::Sum) && q.group.is_some() {
            // a term absent from an interior query bucket had no matching documents there
            for sid in labels_by_sid.keys() {
                for b in inner {
                    cells
                        .entry((sid.clone(), bucket_ts(b, step_ms)?))
                        .or_insert((0.0, 0.0, 0.0, 1));
                }
            }
        }
        let sids: BTreeSet<&String> = cells.keys().map(|(s, _)| s).collect();
        let series = sids
            .iter()
            .map(|s| SeriesRow {
                series_id: (*s).clone(),
                labels: labels_json(&labels_by_sid[*s]),
            })
            .collect();
        let rows = cells
            .iter()
            .map(|((sid, ts), c)| Bucket {
                ts_ms: *ts,
                series_id: sid.clone(),
                avg: Some(c.0),
                min: Some(c.1),
                max: Some(c.2),
                count: Some(c.3),
            })
            .collect();
        Ok(FetchResult {
            buckets: rows,
            series,
            failed,
            ..FetchResult::default()
        })
    }

    /// The number of requests in flight per query bucket, derived from every document in the
    /// read range (`inflight`): one count request bounds the volume (refused above max_docs,
    /// never truncated) and plans slices of at most one page each.
    async fn fetch_in_flight(
        &self,
        q: &EsQuery,
        rng: TimeRange,
        step_ms: i64,
    ) -> Result<FetchResult> {
        let anchor = q.timestamp.unwrap_or(Anchor::End);
        let unit_ms = q.unit_ms.unwrap_or(1.0);
        let max_dur = q.max_duration_ms.unwrap_or(0);
        let (lo, hi) = inflight::read_range(rng.start_ms, rng.end_ms, step_ms, max_dur, anchor);
        let steps = -(-(hi - lo)).div_euclid(step_ms);
        if steps > MAX_STEPS_PER_QUERY {
            return Err(SourceError::limit(
                format!(
                    "{steps} steps (the range plus max_duration) exceeds {MAX_STEPS_PER_QUERY} per query"
                ),
                "use a coarser step or a shorter range",
            ));
        }
        self.check_fields(q).await?;
        let timeout = self.limits.timeout_s;
        let (resp, mut failed) = self
            .run_search(
                q.in_flight_count_body(lo, hi, step_ms, &self.time_field, timeout),
                rng,
            )
            .await?;
        let mut counts = vec![];
        for b in time_buckets(&resp)? {
            let bad = || malformed(format!("malformed time bucket {}", py_repr(b)));
            let key = b.get("key").and_then(py_int).ok_or_else(bad)?;
            let n = if truthy(b.get("doc_count")) {
                b.get("doc_count").and_then(py_int).ok_or_else(bad)?
            } else {
                0
            };
            counts.push((key, n));
        }
        let total: i64 = counts.iter().map(|(_, n)| n).sum();
        let lim = self.in_flight_limits;
        if total > lim.max_docs as i64 {
            return Err(SourceError::limit(
                format!(
                    "in_flight reads every document: {total} in the range plus max_duration (at most {})",
                    lim.max_docs
                ),
                "a shorter range or a narrower query; nothing is sampled or truncated",
            ));
        }
        let slices = inflight::plan_slices(&counts, step_ms, inflight::SLICE_DOCS as i64).map_err(|e| {
            SourceError::limit(
                format!("in_flight: {e}"),
                "use a shorter step (slices are read one query step at most per request) or a narrower query",
            )
        })?;
        let (mut ts, mut dur) = (vec![], vec![]);
        let mut missing = 0usize;
        let field = q.field.clone().unwrap_or_default();
        for (s_lo, s_hi, _) in slices {
            let body = q.in_flight_docs_body(
                s_lo.max(lo),
                s_hi.min(hi),
                lim.page,
                &self.time_field,
                timeout,
            );
            let (page, more) = self.run_search(body, rng).await?;
            failed.extend(more);
            let hits = match or(page.get("hits"), &EMPTY).get("hits") {
                Some(Value::Array(h)) => h,
                _ => return Err(malformed("in_flight slice response has no hits.hits")),
            };
            if hits.len() >= lim.page {
                return Err(SourceError::limit(
                    format!(
                        "in_flight: a slice returned a full page ({}) where the count planned fewer: documents \
                         arrived while reading",
                        lim.page
                    ),
                    "retry, or end the range before the newest (still ingesting) data",
                ));
            }
            for h in hits {
                let f = or(h.get("fields"), &EMPTY);
                let first = |name: &str| {
                    let v = or(f.get(name), &EMPTY);
                    match v {
                        Value::Array(a) => a.first().cloned().unwrap_or(Value::Null),
                        Value::Null => Value::Null,
                        other => other.clone(),
                    }
                };
                let (t, d) = (first(&self.time_field), first(&field));
                let (Some(tv), Some(dv)) = (py_float(&t), py_float(&d)) else {
                    missing += 1;
                    continue;
                };
                if dv < 0.0 || !dv.is_finite() {
                    missing += 1;
                    continue;
                }
                ts.push(tv);
                dur.push(dv);
            }
        }
        let (start, end) = inflight::spans(&ts, &dur, unit_ms, anchor);
        let grid: Vec<i64> = (rng.start_ms..=rng.end_ms)
            .step_by(step_ms as usize)
            .collect();
        let got = inflight::derive(&start, &end, &grid, step_ms);
        let longest = if dur.is_empty() {
            0.0
        } else {
            dur.iter().copied().fold(f64::NEG_INFINITY, f64::max) * unit_ms
        };
        let mut notes = vec![in_flight_note(q, ts.len(), longest)];
        if missing > 0 {
            notes.push(format!(
                "in_flight: {missing} document(s) without a usable duration or timestamp were left out: their \
                 requests are not counted, so L is a lower bound where they ran"
            ));
        }
        if longest > max_dur as f64 {
            // a request longer than max_duration reaching in from outside the read range was missed
            let reach = (longest - max_dur as f64) as i64;
            let (a, b) = if anchor == Anchor::Start {
                (rng.start_ms, rng.end_ms.min(rng.start_ms + reach))
            } else {
                (rng.start_ms.max(rng.end_ms - reach), rng.end_ms)
            };
            failed.push(FailedSpan {
                start_ms: a,
                end_ms: b,
                reason: format!(
                    "Undercount: requests up to {}s long seen, longer than max_duration {}: ones reaching in from \
                     outside the documents read are missed here (raise max_duration)",
                    format_g(longest / 1000.0, 4),
                    format_duration(max_dur)
                ),
            });
        }
        let sid = series_id(&self.name, &Labels::new());
        let buckets: Vec<Bucket> = (0..got.ends.len())
            .map(|i| Bucket {
                ts_ms: got.ends[i],
                series_id: sid.clone(),
                avg: Some(got.avg[i]),
                min: Some(got.min[i]),
                max: Some(got.max[i]),
                count: Some(1),
            })
            .collect();
        let series = if buckets.is_empty() {
            vec![]
        } else {
            vec![SeriesRow {
                series_id: sid,
                labels: labels_json(&Labels::new()),
            }]
        };
        Ok(FetchResult {
            buckets,
            series,
            failed,
            notes,
            ..FetchResult::default()
        })
    }
}

#[async_trait]
impl Source for ElasticsearchSource {
    fn name(&self) -> &str {
        &self.name
    }

    /// the cache key changes when the index pattern or the time field does
    fn identity(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}",
            self.flavor, self.base_url, self.index_pattern, self.time_field, self.resolution_ms
        )
    }

    fn resolution_ms(&self) -> i64 {
        self.resolution_ms
    }

    fn query_language(&self) -> QueryLanguage {
        QueryLanguage::EsDsl
    }

    fn flavor(&self) -> &str {
        &self.flavor
    }

    async fn fetch(
        &self,
        expr: &str,
        rng: TimeRange,
        step_ms: i64,
        _resolution_ms: Option<i64>,
    ) -> Result<FetchResult> {
        let q = EsQuery::parse(expr)?;
        if q.form == Form::Percentile {
            return Err(SourceError::hinted(
                "a percentile is read per query bucket, never rolled up",
                "query() routes a percentiles aggregation to fetch_values",
            ));
        }
        self.fetch_form(&q, rng, step_ms).await
    }

    /// Every non-histogram form, one value per query bucket (percentiles included).
    async fn fetch_values(&self, expr: &str, rng: TimeRange, step_ms: i64) -> Result<FetchResult> {
        self.fetch_form(&EsQuery::parse(expr)?, rng, step_ms).await
    }

    /// Document counts per value bucket per query bucket. The value buckets are chosen by the
    /// query (interval/offset for histogram, explicit ranges for range), not by the source.
    async fn fetch_histogram(
        &self,
        selector: &str,
        by: &[String],
        rng: TimeRange,
        step_ms: i64,
    ) -> Result<DistResult> {
        let mut q = EsQuery::parse(selector)?;
        if q.form != Form::Histogram && q.form != Form::Range {
            return Err(SourceError::hinted(
                "query_distribution needs a histogram or range aggregation",
                "selector = {\"query\": {...}, \"aggs\": {\"lat\": {\"histogram\": {\"field\": \"<numeric field>\", \
                 \"interval\": 25}}}} (or \"range\" with explicit \"ranges\"); group with by",
            ));
        }
        if !by.is_empty() {
            q = q.with_group(by, self.limits.max_series + 1);
        }
        let (resp, failed) = self.search(&q, rng, step_ms).await?;
        let width = if q.form == Form::Histogram {
            q.interval.unwrap_or(0.0)
        } else {
            0.0
        };
        let mut rows: Vec<DistRow> = vec![];
        let mut cols: BTreeMap<(String, i64), f64> = BTreeMap::new();
        let mut labels_by_sid: BTreeMap<String, Labels> = BTreeMap::new();
        let buckets = time_buckets(&resp)?;
        let inner = interior(buckets);
        let metric = q.metric_name.clone().unwrap_or_default();
        for b in inner {
            let ts = bucket_ts(b, step_ms)?;
            for (labels, parent) in groups(&q, b)? {
                let sid = series_id(&self.name, &labels);
                labels_by_sid.insert(sid.clone(), labels);
                let leaves = match or(parent.get(&metric), &EMPTY).get("buckets") {
                    Some(Value::Array(l)) => l,
                    _ => {
                        return Err(malformed(format!(
                            "bucket without its histogram {}",
                            repr_str(&metric)
                        )));
                    }
                };
                let mut n = 0.0;
                for leaf in leaves {
                    let c = py_float(or(leaf.get("doc_count"), &ZERO)).unwrap_or(0.0);
                    if c > 0.0 {
                        let (lo, hi) = leaf_bounds(&q, leaf, width)?;
                        rows.push(DistRow {
                            ts_ms: ts,
                            series_id: sid.clone(),
                            bucket_lo: lo,
                            bucket_hi: hi,
                            count: c,
                        });
                        n += c;
                    }
                }
                cols.insert((sid, ts), n);
            }
        }
        if labels_by_sid.len() > self.limits.max_series {
            return Err(SourceError::limit(
                format!(
                    "histogram has {} series (limit {})",
                    labels_by_sid.len(),
                    self.limits.max_series
                ),
                "group by a field with fewer values (by=[...]) or narrow the query",
            ));
        }
        // a group absent from an interior query bucket: zero documents
        for sid in labels_by_sid.keys() {
            for b in inner {
                cols.entry((sid.clone(), bucket_ts(b, step_ms)?))
                    .or_insert(0.0);
            }
        }
        if rows.len() > self.limits.max_points {
            return Err(SourceError::limit(
                format!(
                    "histogram has {} non-empty cells (limit {})",
                    rows.len(),
                    self.limits.max_points
                ),
                "use a coarser step, a shorter range or a larger interval",
            ));
        }
        rows.sort_by(|a, b| {
            (&a.series_id, a.ts_ms).cmp(&(&b.series_id, b.ts_ms)).then(
                a.bucket_lo
                    .partial_cmp(&b.bucket_lo)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
        });
        let columns = cols
            .into_iter()
            .map(|((sid, ts), n)| ColumnRow {
                ts_ms: ts,
                series_id: sid,
                n,
            })
            .collect();
        let series = labels_by_sid
            .iter()
            .map(|(s, l)| SeriesRow {
                series_id: s.clone(),
                labels: labels_json(l),
            })
            .collect();
        let scheme = if q.form == Form::Histogram {
            BucketScheme {
                width: Some(width),
                offset: Some(q.offset),
                ..BucketScheme::of("linear")
            }
        } else {
            BucketScheme {
                edges: q.edges.clone(),
                ..BucketScheme::of("custom")
            }
        };
        Ok(DistResult {
            rows,
            columns,
            series,
            scheme,
            expr: selector.into(),
            caveats: vec!["query_chosen_buckets".into()],
            failed,
        })
    }

    /// Version (flavor-aware) and the time field: `GET /`, then `_field_caps` of time_field.
    async fn probe(&self) -> Result<Value> {
        let t0 = Instant::now();
        let mut out = Map::new();
        out.insert("reachable".into(), json!(true));
        match self.get("/", &[], None).await {
            Err(e) if e.kind == ErrorKind::Forbidden => {
                out.insert(
                    "version_unavailable".into(),
                    json!("403 on / (no monitor privilege): version not checked"),
                );
            }
            Err(e) => return Err(e),
            Ok(root) => out.extend(self.version(&root)?),
        }
        let caps = self
            .get(
                &self.caps_path(),
                &[("fields", self.time_field.as_str())],
                None,
            )
            .await?;
        let indices = caps.get("indices").and_then(Value::as_array);
        if indices.is_some_and(|i| i.is_empty()) {
            return Err(no_index(&self.index_pattern));
        }
        let types: BTreeSet<String> = obj(caps.get("fields"))
            .and_then(|f| obj(f.get(&self.time_field)))
            .map(|t| t.keys().filter(|k| *k != "unmapped").cloned().collect())
            .unwrap_or_default();
        if types.is_empty() || !types.iter().all(|t| DATE_TYPES.contains(&t.as_str())) {
            let what = if types.is_empty() {
                "is not in the mapping".to_string()
            } else {
                format!(
                    "is {}, not a date",
                    types.iter().cloned().collect::<Vec<_>>().join(", ")
                )
            };
            let dates = self.date_fields().await?;
            let dates = if dates.is_empty() {
                "none".to_string()
            } else {
                dates.join(", ")
            };
            return Err(SourceError::hinted(
                format!(
                    "time field {} {what} (index pattern {}; date fields: {dates})",
                    self.time_field, self.index_pattern
                ),
                "reconnect with time_field set to one of the date fields",
            ));
        }
        let latency = round_half_even(t0.elapsed().as_secs_f64() * 1000.0) as i64;
        out.insert("latency_ms".into(), json!(latency));
        out.insert("index_pattern".into(), json!(self.index_pattern));
        out.insert("time_field".into(), json!(self.time_field));
        if let Some(i) = indices {
            out.insert("indices".into(), json!(i.len()));
        }
        Ok(Value::Object(out))
    }

    /// One _field_caps call: numeric aggregatable fields fill the metric role, aggregatable
    /// keyword/ip/boolean fields are the candidate `by` / terms fields.
    async fn discover(&self) -> Result<Discovery> {
        self.caps.lock().expect("caps lock").clear(); // field checks re-read the mapping
        let caps = self
            .get(
                &self.caps_path(),
                &[("fields", "*"), ("include_unmapped", "false")],
                Some(self.limits.discover_timeout_s),
            )
            .await?;
        let Some(fields) = obj(caps.get("fields")) else {
            return Err(malformed("field_caps response has no fields"));
        };
        let nested: Vec<&String> = fields
            .iter()
            .filter(|(_, t)| obj(Some(t)).is_some_and(|t| t.contains_key("nested")))
            .map(|(f, _)| f)
            .collect();
        let mut numeric: Vec<MetricInfo> = vec![];
        let mut labels: Vec<String> = vec![];
        let (mut conflicts, mut nested_skipped) = (0usize, 0usize);
        let mut names: Vec<&String> = fields.keys().collect();
        names.sort();
        for name in names {
            let Some(types) = obj(fields.get(name)) else {
                continue;
            };
            if name.starts_with('_') {
                continue; // metadata fields (_id, _index, ...)
            }
            let kinds: Vec<&String> = types
                .keys()
                .filter(|k| *k != "object" && *k != "nested")
                .collect();
            if kinds.is_empty() {
                continue;
            }
            if nested.iter().any(|p| name.starts_with(&format!("{p}."))) {
                nested_skipped += 1; // needs a nested aggregation (not a v1 form)
                continue;
            }
            if kinds.len() > 1 {
                conflicts += 1; // mapped with different types across the pattern's indices
                continue;
            }
            let kind = kinds[0].as_str();
            let info = &types[kind];
            if !truthy(info.get("aggregatable")) {
                continue;
            }
            if kind == HISTOGRAM_FIELD_TYPE {
                numeric.push(MetricInfo {
                    name: name.clone(),
                    metric_type: Some("histogram".into()),
                    help: None,
                    unit: field_unit(info),
                    provenance: Some(FIELD_CAPS_PROVENANCE.into()),
                    resets: Some(false),
                });
            } else if NUMERIC_TYPES.contains(&kind) {
                let ftype = field_type(info);
                numeric.push(MetricInfo {
                    name: name.clone(),
                    resets: ftype.as_ref().map(|t| t == "counter"),
                    metric_type: ftype,
                    help: None,
                    unit: field_unit(info),
                    provenance: Some(FIELD_CAPS_PROVENANCE.into()),
                });
            } else if LABEL_TYPES.contains(&kind) {
                labels.push(name.clone());
            }
        }
        let mut caveats = vec!["cardinality_unavailable".to_string()];
        let mut partial = false;
        for (count, code) in [
            (conflicts, "mapping_conflict"),
            (nested_skipped, "nested_fields_skipped"),
        ] {
            if count > 0 {
                caveats.push(format!("{code}:{count}"));
                partial = true;
            }
        }
        let coverage = if numeric.is_empty() {
            1.0
        } else {
            numeric
                .iter()
                .filter(|m| m.unit.is_some() || m.metric_type.is_some())
                .count() as f64
                / numeric.len() as f64
        };
        if numeric.len() > self.limits.max_metrics {
            caveats.push(format!(
                "metrics_truncated:{}/{}",
                self.limits.max_metrics,
                numeric.len()
            ));
            numeric.truncate(self.limits.max_metrics);
            partial = true;
        }
        if numeric.is_empty() {
            caveats.push("no_numeric_fields".into()); // not an error: the rate form needs no field
        }
        Ok(Discovery {
            metrics: numeric,
            label_names: labels,
            histograms: BTreeMap::new(),
            cardinality: None,
            metadata_coverage: coverage,
            caveats,
            partial,
            origin: ORIGIN.into(),
            naming: "fields".into(),
            staleness_lookback_ms: None,
        })
    }

    /// documents are events, not samples of a series
    async fn scrape_interval(&self, _selector: &str, _at_ms: Option<i64>) -> Result<Option<i64>> {
        Ok(None)
    }

    fn resolution_info(&self) -> Value {
        let mut note =
            "documents have no series interval: this is the finest query step the source accepts"
                .to_string();
        if self.origin == "assumed" {
            note.push_str(&format!(
                " (assumed {}; connect with resolution=... to change it)",
                format_duration(DEFAULT_RESOLUTION_MS)
            ));
        }
        json!({
            "resolution": format_duration(self.resolution_ms),
            "origin": self.origin,
            "note": note,
        })
    }

    fn resolution_origin(&self) -> Option<String> {
        Some(self.origin.into())
    }

    async fn close(&self) {
        if let Some(tp) = &self.token_provider {
            tp.close().await;
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
