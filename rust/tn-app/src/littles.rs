//! check_littles_law, daemon side (port of `core/littles_ops.py` `LittlesOps.check/last_config`
//! and `TelemetryService.check_littles_law`): the three signals resolved (binding or given), the
//! queries written and fetched on one grid; the check itself (`littles.summary`) runs in the
//! compute process.

use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde_json::{Map, Value, json};
use tn_model::exprkind::rate_interval_ms;
use tn_model::pyjson::repr_str;
use tn_model::time::{format_duration, parse_duration, parse_time};
use tn_sources::QueryLanguage;
use tn_sources::esquery::{EsQuery, Form};

use crate::app::App;
use crate::compute::{LONG_DEADLINE, Request};
use crate::error::{AppError, Result};
use crate::query::{self, QueryArgs};

/// windows aimed for over the range when `window` is auto
const TARGET_WINDOWS: i64 = 12;
const MIN_SUBSTEPS_PER_WINDOW: i64 = 8;
const SUBSTEPS_PER_WINDOW: i64 = 20;
const MAX_SUBSTEPS: i64 = 50_000;
const NICE: [&str; 12] = [
    "1m", "2m", "5m", "10m", "15m", "30m", "1h", "2h", "3h", "6h", "12h", "1d",
];
const ROLES: [&str; 3] = ["arrival_rate", "latency", "concurrency"];
/// terms size of the grouping added to ES queries (more groups are refused by the adapter)
const ES_GROUP_SIZE: i64 = 500;

const NOT_POSSIBLE: &str = "Little's law cannot be checked without a concurrency (in-flight) signal: L must be \
measured, never derived from lambda x W (that would make the check circular)";

static SELECTOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^\s*([A-Za-z_:][A-Za-z0-9_:]*)\s*(\{.*\})?\s*$").expect("regex"));
static PERCENTILE_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(_p\d{2,3}|_pct\d+|quantile|percentile|_median)$").expect("regex"));
static HIST_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"_(bucket|sum|count)$").expect("regex"));
static LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").expect("regex"));
static ES_FIELD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_@][A-Za-z0-9_@.\-]*$").expect("regex"));

fn unit_seconds(u: &str) -> Option<f64> {
    match u {
        "s" => Some(1.0),
        "ms" => Some(1e-3),
        "us" => Some(1e-6),
        "ns" => Some(1e-9),
        _ => None,
    }
}

fn invalid(m: impl Into<String>) -> AppError {
    AppError::invalid(m.into())
}

/// Python's `str.strip(chars)`.
fn strip_chars<'a>(s: &'a str, chars: &[char]) -> &'a str {
    s.trim_matches(|c| chars.contains(&c))
}

fn parse(role: &str, text: &str) -> Result<(String, String)> {
    match SELECTOR.captures(text) {
        Some(c) => Ok((
            c[1].to_string(),
            c.get(2).map(|m| m.as_str().to_string()).unwrap_or_default(),
        )),
        None => Err(invalid(format!(
            "{role}={}: pass a metric name or a selector like name{{job=\"api\"}}; the check writes the rate and the \
             aggregation itself",
            repr_str(text)
        ))),
    }
}

fn scoped(role: &str, text: &str, matchers: &str) -> Result<String> {
    let (name, sel) = parse(role, text)?;
    let own = strip_chars(&sel, &['{', '}']).trim();
    let extra = strip_chars(matchers.trim(), &['{', '}']).trim();
    if extra.is_empty() {
        return Err(invalid(format!(
            "matchers={} is empty: pass label matchers like service=\"checkout\"",
            repr_str(matchers)
        )));
    }
    let lead = if own.is_empty() {
        String::new()
    } else {
        format!("{own}, ")
    };
    Ok(format!("{name}{{{lead}{extra}}}"))
}

fn matchers_of(sel: &str) -> Vec<String> {
    let mut v: Vec<String> = strip_chars(sel, &['{', '}'])
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();
    v.sort();
    v
}

fn nice_window(span_ms: i64, floor_ms: i64) -> Result<i64> {
    let want = (span_ms as f64 / TARGET_WINDOWS as f64).max(floor_ms as f64);
    let nice: Vec<i64> = NICE
        .iter()
        .map(|s| parse_duration(s))
        .collect::<std::result::Result<_, _>>()?;
    Ok(nice
        .iter()
        .copied()
        .find(|w| *w as f64 >= want)
        .unwrap_or(nice[nice.len() - 1]))
}

#[derive(Debug)]
struct Windows {
    start_ms: i64,
    end_ms: i64,
    win: i64,
    step: i64,
    k: i64,
}

fn windows(start: &str, end: &str, window: &str, res: i64, now: i64, scrape_note: Option<&str>) -> Result<Windows> {
    let (s, e) = (parse_time(start, now)?, parse_time(end, now)?);
    let span = e - s;
    if span <= 0 {
        return Err(invalid("end must be after start"));
    }
    let floor = MIN_SUBSTEPS_PER_WINDOW * res;
    let mut win = if window == "auto" {
        nice_window(span, floor)?
    } else {
        parse_duration(window)?
    };
    if win < floor {
        let note = scrape_note.map(|n| format!("; {n}")).unwrap_or_default();
        return Err(invalid(format!(
            "window {} holds fewer than {MIN_SUBSTEPS_PER_WINDOW} scrapes ({} each) (hint: window >= {}){note}",
            format_duration(win),
            format_duration(res),
            format_duration(floor)
        )));
    }
    let step = res.max((win.div_euclid(SUBSTEPS_PER_WINDOW)).div_euclid(res) * res);
    let k = win.div_euclid(step);
    win = k * step;
    let (s, e) = (-((-s).div_euclid(step)) * step, e.div_euclid(step) * step);
    if (e - s).div_euclid(step) > MAX_SUBSTEPS {
        return Err(invalid(
            "range / sub-step is too many points (hint: a shorter range or longer window)",
        ));
    }
    if e - s < 2 * win {
        return Err(invalid(format!(
            "the range holds fewer than two {} windows (hint: a longer range or a shorter window)",
            format_duration(win)
        )));
    }
    Ok(Windows {
        start_ms: s,
        end_ms: e,
        win,
        step,
        k,
    })
}

struct Lat {
    base: String,
    selector: String,
    native: bool,
}

/// The four queries, summed by `by` (see `littles_ops._exprs`).
fn exprs(
    by: &[String],
    lat: &Lat,
    arr_name: &str,
    arr_sel: &str,
    arr_form: &str,
    concurrency: &str,
    tile: Option<&str>,
) -> Map<String, Value> {
    let agg = if by.is_empty() {
        "sum".to_string()
    } else {
        format!("sum by ({})", by.join(", "))
    };
    let (f, ri) = match tile {
        Some(t) => ("increase", format!("[{t}]")),
        None => ("rate", "[$__rate_interval]".to_string()),
    };
    let (base, lsel) = (&lat.base, &lat.selector);
    let (sum_q, cnt_q) = if lat.native {
        (
            format!("{agg} (histogram_sum({f}({base}{lsel}{ri})))"),
            format!("{agg} (histogram_count({f}({base}{lsel}{ri})))"),
        )
    } else {
        (
            format!("{agg} ({f}({base}_sum{lsel}{ri}))"),
            format!("{agg} ({f}({base}_count{lsel}{ri}))"),
        )
    };
    let arr_q = match arr_form {
        "gauge" => format!("{agg} ({arr_name}{arr_sel})"),
        "native" => format!("{agg} (histogram_count({f}({arr_name}{arr_sel}{ri})))"),
        "classic" => format!("{agg} ({f}({arr_name}_count{arr_sel}{ri}))"),
        _ => format!("{agg} ({f}({arr_name}{arr_sel}{ri}))"),
    };
    let mut m = Map::new();
    m.insert("arrival_rate".into(), json!(arr_q));
    m.insert("latency_sum".into(), json!(sum_q));
    m.insert("latency_count".into(), json!(cnt_q));
    m.insert("concurrency".into(), json!(format!("{agg} ({concurrency})")));
    m
}

/// `_by_mapping`: (the names on the signals' source, the names on the concurrency source).
fn by_mapping(by: &[String], two_sources: bool, es: bool) -> Result<(Vec<String>, Vec<String>)> {
    let (mut sig, mut conc) = (vec![], vec![]);
    for entry in by {
        let (left, eq, right) = match entry.split_once('=') {
            Some((l, r)) => (l.trim().to_string(), true, r.trim().to_string()),
            None => (entry.trim().to_string(), false, entry.trim().to_string()),
        };
        if eq && !two_sources {
            return Err(invalid(format!(
                "by: {} maps a name across sources, but all signals come from one source: pass the name alone",
                repr_str(entry)
            )));
        }
        if !(if es { &ES_FIELD } else { &LABEL }).is_match(&left) {
            return Err(invalid(format!(
                "by: {} is not {}",
                repr_str(&left),
                if es { "an Elasticsearch field" } else { "a label name" }
            )));
        }
        if !LABEL.is_match(&right) {
            let hint = if es && !eq {
                format!(" (hint: map it to the concurrency source's label, e.g. by=[\"{left}=instance\"])")
            } else {
                String::new()
            };
            return Err(invalid(format!(
                "by: {} is not a label name on the concurrency source{hint}",
                repr_str(&right)
            )));
        }
        sig.push(left);
        conc.push(right);
    }
    let uniq = |v: &[String]| v.iter().collect::<BTreeSet<_>>().len() == v.len();
    if !uniq(&sig) || !uniq(&conc) {
        return Err(invalid("by: a name is given twice"));
    }
    Ok((sig, conc))
}

/// `_es_grouped`: the query's metric aggregation nested under a terms (one field) or composite
/// (2+) grouping.
fn es_grouped(expr: &str, fields: &[String]) -> Result<String> {
    let mut doc: Map<String, Value> = serde_json::from_str(expr).map_err(|e| invalid(e.to_string()))?;
    let aggs = doc.remove("aggs").filter(|v| tn_model::pyjson::truthy(Some(v)));
    let metric = match aggs {
        Some(a) => Some(a),
        None => doc.remove("aggregations"),
    }
    .filter(|v| tn_model::pyjson::truthy(Some(v)));
    let mut group = if fields.len() == 1 {
        json!({"terms": {"field": fields[0], "size": ES_GROUP_SIZE}})
    } else {
        let sources: Vec<Value> = fields
            .iter()
            .map(|f| json!({f.as_str(): {"terms": {"field": f}}}))
            .collect();
        json!({"composite": {"sources": sources, "size": ES_GROUP_SIZE}})
    };
    if let Some(m) = metric {
        group["aggs"] = m;
    }
    doc.insert("aggs".into(), json!({"littles_by": group}));
    Ok(tn_model::pyjson::dumps(&tn_catalog::pyx::sort_keys(&Value::Object(
        doc,
    ))))
}

fn one_interval(ms: i64) -> Value {
    json!({"series_interval": format_duration(ms), "basis": "source", "why": "one series interval for every job"})
}

fn es_parse(text: &str) -> Result<EsQuery> {
    EsQuery::parse(text).map_err(|e| {
        invalid(format!(
            "{} (hint: {})",
            e.message,
            e.hint.clone().unwrap_or_else(|| "None".into())
        ))
    })
}

fn opt_str(v: &Option<String>) -> Value {
    v.as_ref().map_or(Value::Null, |s| json!(s))
}

/// The arguments of check_littles_law.
#[derive(Clone, Debug, Default)]
pub struct LittlesArgs {
    pub source: String,
    pub binding: Option<String>,
    pub arrival_rate: Option<String>,
    pub latency: Option<String>,
    pub concurrency: Option<String>,
    pub concurrency_source: Option<String>,
    pub by: Option<Vec<String>>,
    pub start: String,
    pub end: String,
    pub window: String,
    pub warmup: Option<String>,
    pub latency_unit: Option<String>,
    pub arrivals: String,
    pub matchers: Option<String>,
    pub actor: String,
}

/// What the catalog phase decides: the roles, the expressions' parts, the reads to measure.
struct Plan {
    roles: Map<String, Value>,
    by: Vec<String>,
    conc_by: Vec<String>,
    bound: Value,
    conc_name: String,
    conc_sel: String,
    derived: Value,
    es_queries: Value,
    lat: Lat,
    arr_name: String,
    arr_sel: String,
    arr_form: String,
    arr_is_rate: bool,
    factor: f64,
    unit: String,
    unit_basis: Value,
    reads: Vec<(String, Vec<String>)>,
}

fn facts(app: &App, source: &str, metric: &str) -> Result<tn_catalog::name_facts::Facts> {
    app.catalog_facts(source, metric)
}

fn family(app: &App, source: &str, metric: &str) -> Result<Option<Vec<String>>> {
    if !app.catalog_has_metric(source, metric)? {
        return Ok(None);
    }
    let e = app.catalog_entry(source, metric)?;
    Ok(e.fields
        .get("histogram_family")
        .and_then(|c| c.value.as_array())
        .filter(|a| !a.is_empty())
        .map(|a| a.iter().map(tn_model::pyjson::py_str).collect()))
}

/// `LittlesOps.native_histogram`.
pub fn native_histogram(app: &App, source: &str, base: &str, refusal: Option<&str>) -> Result<bool> {
    if let Some(members) = family(app, source, base)? {
        return Ok(tn_catalog::models::native_family(&members));
    }
    if app.catalog_names(source, None, 1)?.is_empty() {
        return Ok(false);
    }
    if app.catalog_has_metric(source, &format!("{base}_sum"))?
        && app.catalog_has_metric(source, &format!("{base}_count"))?
    {
        return Ok(false);
    }
    if app.catalog_has_metric(source, base)? && facts(app, source, base)?.r#type.as_deref() == Some("histogram") {
        return Ok(true);
    }
    let Some(refusal) = refusal else {
        return Ok(false);
    };
    let tail = refusal.split_once(": ").map_or("", |(_, t)| t);
    Err(invalid(format!(
        "no {base}_sum / {base}_count on {}: {tail}",
        repr_str(source)
    )))
}

fn binding_of(app: &App, source: &str, key: &str) -> Result<tn_catalog::relations::ResolvedBinding> {
    let found = app.global(|con| {
        Ok(tn_catalog::relation_store::bindings(
            con,
            "catalog",
            source,
            Some("littles_law"),
            None,
            false,
        )?)
    })?;
    if let Some(b) = found.iter().find(|b| b.key == key) {
        return Ok(b.clone());
    }
    let keys = found.iter().map(|b| repr_str(&b.key)).collect::<Vec<_>>().join(", ");
    let keys = if keys.is_empty() { "none yet".to_string() } else { keys };
    Err(invalid(format!(
        "no littles_law binding with key {} on {} (bound keys: {keys}; a binding_suggest id is not a key: \
         binding_accept it, then pass its key; or pass arrival_rate, latency and concurrency)",
        repr_str(key),
        repr_str(source)
    )))
}

/// `LittlesOps._roles`.
fn roles_of(app: &App, a: &LittlesArgs) -> Result<(Map<String, Value>, Vec<String>, Value)> {
    let mut roles: Map<String, Value> = ROLES.iter().map(|r| (r.to_string(), Value::Null)).collect();
    let mut join: Vec<String> = vec![];
    let mut bound = Value::Null;
    if let Some(key) = a.binding.as_deref().filter(|b| !b.is_empty()) {
        let b = binding_of(app, &a.source, key)?;
        let mut br = Map::new();
        for (r, v) in &b.winner.roles {
            roles.insert(r.clone(), opt_str(v));
            br.insert(r.clone(), opt_str(v));
        }
        join = b.winner.join_on.clone();
        bound = json!({"key": key, "origin": b.winner.origin, "roles": br});
    }
    for (r, v) in [
        ("arrival_rate", &a.arrival_rate),
        ("latency", &a.latency),
        ("concurrency", &a.concurrency),
    ] {
        if let Some(v) = v.as_deref().filter(|v| !v.is_empty()) {
            roles.insert(r.into(), json!(v));
        }
    }
    let missing: Vec<&str> = ROLES
        .iter()
        .copied()
        .filter(|r| !tn_model::pyjson::truthy(roles.get(*r)))
        .collect();
    if !missing.is_empty() {
        let key = a.binding.as_deref().filter(|b| !b.is_empty()).unwrap_or("service");
        let sug = missing
            .iter()
            .map(|r| {
                let h = tn_catalog::relations::suggestion("littles_law", r).expect("a littles_law role");
                format!("{r}: e.g. {} ({})", h.metric_name(key), h.r#type)
            })
            .collect::<Vec<_>>()
            .join("; ");
        let lead = if missing.contains(&"concurrency") {
            NOT_POSSIBLE
        } else {
            "Little's law needs all three signals: the check cannot be done"
        };
        return Err(invalid(format!(
            "no signal for {}. {lead} (hint: pass it, or instrument it — {sug})",
            missing.join(", ")
        )));
    }
    let roles: Map<String, Value> = ROLES
        .iter()
        .map(|r| (r.to_string(), json!(tn_model::pyjson::py_str(&roles[*r]))))
        .collect();
    Ok((roles, a.by.clone().unwrap_or(join), bound))
}

fn role<'a>(roles: &'a Map<String, Value>, r: &str) -> &'a str {
    roles[r].as_str().unwrap_or_default()
}

/// `LittlesOps._latency`.
fn latency_of(app: &App, source: &str, text: &str) -> Result<Lat> {
    let refusal = format!(
        "latency={} looks like a percentile: Little's law needs the MEAN latency W = rate(_sum) / rate(_count); \
         averaging or reusing a percentile is not a mean (hint: bind the histogram or summary that has _sum and \
         _count, e.g. <service>_request_duration_seconds; with percentiles only, add a histogram)",
        repr_str(text)
    );
    if text.contains("quantile") {
        return Err(invalid(refusal));
    }
    let (name, sel) = parse("latency", text)?;
    if PERCENTILE_NAME.is_match(&name) {
        return Err(invalid(refusal));
    }
    let base = HIST_SUFFIX.replace(&name, "").to_string();
    if facts(app, source, &name)?.statistic.as_deref() == Some("quantile") {
        return Err(invalid(refusal));
    }
    let native = native_histogram(app, source, &base, Some(&refusal))?;
    Ok(Lat {
        base,
        selector: sel,
        native,
    })
}

/// `LittlesOps._unit`: (seconds per unit, the unit, its basis).
fn unit_of(app: &App, source: &str, base: &str, given: Option<&str>, es: bool) -> Result<(f64, String, Value)> {
    if let Some(g) = given.filter(|g| !g.is_empty()) {
        let u = g.trim().to_lowercase();
        return match unit_seconds(&u) {
            Some(f) => Ok((f, u, json!("given"))),
            None => Err(invalid("latency_unit must be one of s, ms, us, ns")),
        };
    }
    let facts_of = |m: &str| {
        if es {
            app.catalog_facts_claims_only(source, m)
        } else {
            facts(app, source, m)
        }
    };
    let mut f = facts_of(base)?;
    if !es && f.unit.as_deref().and_then(unit_seconds).is_none() {
        f = facts_of(&format!("{base}_sum"))?;
    }
    match f.unit.as_deref() {
        Some(u) if unit_seconds(u).is_some() => Ok((
            unit_seconds(u).unwrap_or(1.0),
            u.to_string(),
            json!(
                f.unit_provenance
                    .clone()
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| "catalog".into())
            ),
        )),
        None | Some("count") => Ok((1.0, "s".into(), Value::Null)),
        Some(u) => Err(invalid(format!(
            "{base} has unit {}, not a time: Little's law needs latency in a time unit (hint: pass latency_unit if \
             the catalog is wrong)",
            repr_str(u)
        ))),
    }
}

fn form(q: &EsQuery) -> &'static str {
    q.form.as_str()
}

/// The catalog phase of `LittlesOps.check` (everything before the source is probed).
fn plan(app: &App, a: &LittlesArgs, conc_source: &str, es: bool, conc_es: bool) -> Result<Plan> {
    let (mut roles, by, bound) = roles_of(app, a)?;
    if let Some(m) = &a.matchers {
        if es || conc_es {
            return Err(invalid(
                "matchers is for PromQL signals: on an Elasticsearch/OpenSearch query put the filter in the query itself",
            ));
        }
        let mut out = Map::new();
        for (r, t) in &roles {
            out.insert(r.clone(), json!(scoped(r, t.as_str().unwrap_or_default(), m)?));
        }
        roles = out;
    }
    let (by, conc_by) = by_mapping(&by, conc_source != a.source, es)?;
    let mut derived = Value::Null;
    let (conc_name, conc_sel) = if conc_es {
        let q = es_parse(role(&roles, "concurrency"))?;
        if !matches!(q.form, Form::Stats | Form::InFlight) {
            return Err(invalid(format!(
                "concurrency on an Elasticsearch source is a stats aggregation on the in-flight field (its mean per \
                 step is L) or the in_flight form (derived from the documents' durations); got the {} form",
                form(&q)
            )));
        }
        if q.group.is_some() {
            return Err(invalid(
                "terms grouping in concurrency is not supported: the check runs on one total",
            ));
        }
        if q.form == Form::InFlight {
            if es && conc_source == a.source {
                return Err(invalid(
                    "concurrency derived from the same documents as arrival_rate and latency makes the check \
                     circular: L, lambda and W from one set of requests agree by construction (Little's law is an \
                     identity for them, up to edge terms), so it could not detect a timer that misses queueing or \
                     instances the logs miss (hint: concurrency from an independent instrument, e.g. a Prometheus \
                     in-flight gauge or another tier's logs; query the in_flight form alone to see concurrency over \
                     time)",
                ));
            }
            derived = json!({
                "field": q.field, "timestamp": q.timestamp.map(|t| t.as_str()),
                "max_duration_ms": q.max_duration_ms,
            });
        }
        (q.field.clone().unwrap_or_else(|| "None".into()), String::new())
    } else {
        parse("concurrency", role(&roles, "concurrency"))?
    };
    if !conc_es && facts(app, conc_source, &conc_name)?.r#type.as_deref() == Some("counter") {
        return Err(invalid(format!(
            "concurrency={} is a counter: L is the number in flight, a gauge (hint: bind an in-flight / \
             active-requests gauge)",
            repr_str(&conc_name)
        )));
    }
    let mut es_queries = Value::Null;
    let (lat, arr_name, arr_sel, arr_type) = if es {
        let (arr, lat) = (
            es_parse(role(&roles, "arrival_rate"))?,
            es_parse(role(&roles, "latency"))?,
        );
        if lat.form == Form::Percentile {
            return Err(invalid(format!(
                "latency={} looks like a percentile: Little's law needs the MEAN latency W; a percentile is not a \
                 mean (hint: a stats aggregation on the duration field, e.g. {{\"aggs\": {{\"lat\": {{\"stats\": \
                 {{\"field\": \"event.duration\"}}}}}}}})",
                repr_str(role(&roles, "latency"))
            )));
        }
        if lat.form != Form::Stats {
            return Err(invalid(format!(
                "latency on an Elasticsearch source is a stats aggregation on the duration field (got the {} form)",
                form(&lat)
            )));
        }
        if arr.form != Form::Rate {
            return Err(invalid(format!(
                "arrival_rate on an Elasticsearch source is the rate form: a query with no aggs (documents per \
                 second); got the {} form",
                form(&arr)
            )));
        }
        if arr.group.is_some() || lat.group.is_some() {
            return Err(invalid(
                "terms grouping in arrival_rate/latency is not supported: the check groups them itself (hint: drop \
                 the terms aggregation and pass by=[\"<field>=<label>\"], the ES field and the concurrency source's \
                 label it matches)",
            ));
        }
        es_queries = json!({"arrival_rate": arr.query, "latency": lat.query});
        let base = lat.field.clone().unwrap_or_else(|| "None".into());
        (
            Lat {
                base,
                selector: String::new(),
                native: false,
            },
            String::new(),
            String::new(),
            None,
        )
    } else {
        let lat = latency_of(app, &a.source, role(&roles, "latency"))?;
        let (n, s) = parse("arrival_rate", role(&roles, "arrival_rate"))?;
        let t = facts(app, &a.source, &n)?.r#type;
        (lat, n, s, t)
    };
    let (factor, unit, unit_basis) = unit_of(app, &a.source, &lat.base, a.latency_unit.as_deref(), es)?;
    let mut arr_form = "es".to_string();
    let mut arr_is_rate = true;
    if !es {
        arr_is_rate = arr_type.as_deref() == Some("gauge");
        let arr_hist = arr_type.as_deref() == Some("histogram") || arr_name == lat.base;
        let arr_native = arr_hist && native_histogram(app, &a.source, &arr_name, None)?;
        arr_form = if arr_is_rate {
            "gauge"
        } else if arr_native {
            "native"
        } else if arr_hist {
            "classic"
        } else {
            "counter"
        }
        .into();
    }
    let mut reads: Vec<(String, Vec<String>)> = vec![];
    let mut push = |s: &str, e: String| match reads.iter_mut().find(|(x, _)| x == s) {
        Some((_, v)) => v.push(e),
        None => reads.push((s.to_string(), vec![e])),
    };
    if !es {
        let probe = exprs(&by, &lat, &arr_name, &arr_sel, &arr_form, "", None);
        for r in ["arrival_rate", "latency_sum", "latency_count"] {
            push(&a.source, probe[r].as_str().unwrap_or_default().to_string());
        }
    }
    if !conc_es {
        push(conc_source, format!("{conc_name}{conc_sel}"));
    }
    Ok(Plan {
        roles,
        by,
        conc_by,
        bound,
        conc_name,
        conc_sel,
        derived,
        es_queries,
        lat,
        arr_name,
        arr_sel,
        arr_form,
        arr_is_rate,
        factor,
        unit,
        unit_basis,
        reads,
    })
}

type Pinned = Vec<(String, (i64, Option<Value>))>;

/// `LittlesOps._grid_interval`: (the check's series interval, the pinned reads per source whose
/// jobs differ, the provenance shown).
async fn grid_interval(
    app: &Arc<App>,
    source: &str,
    conc_source: &str,
    reads: &[(String, Vec<String>)],
) -> Result<(i64, Pinned, Value)> {
    let mut per: Vec<(String, (i64, Option<Value>))> = vec![];
    let mut names = vec![source.to_string()];
    if conc_source != source {
        names.push(conc_source.to_string());
    }
    for s in &names {
        let src = app.source(s)?;
        let exprs = reads
            .iter()
            .find(|(x, _)| x == s)
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        let got = if exprs.is_empty() {
            (src.resolution_ms(), None)
        } else {
            let e = exprs.iter().map(|e| format!("({e})")).collect::<Vec<_>>().join(" + ");
            query::query_series_interval(&src, &e, app.now_ms()).await
        };
        per.push((s.clone(), got));
    }
    let res = per.iter().map(|(_, (ms, _))| *ms).max().unwrap_or(0);
    let mut at: Pinned = vec![];
    for (s, (ms, prov)) in &per {
        let Some(prov) = prov else { continue };
        let read = res.min(app.source(s)?.resolution_ms());
        let mut prov = prov.clone();
        if read != *ms {
            let why = format!(
                "{}; read at {}, the check's grid with the other source",
                tn_model::pyjson::py_str(&prov["why"]),
                format_duration(read)
            );
            prov["series_interval"] = json!(format_duration(read));
            prov["why"] = json!(why);
        }
        at.push((s.clone(), (read, Some(prov))));
    }
    let shown: Vec<&Value> = per.iter().filter_map(|(_, (_, p))| p.as_ref()).collect();
    if shown.is_empty() {
        return Ok((res, at, Value::Null));
    }
    if per.len() == 1 {
        return Ok((res, at, shown[0].clone()));
    }
    let by_source: Map<String, Value> = per
        .iter()
        .map(|(s, (ms, p))| (s.clone(), p.clone().unwrap_or_else(|| one_interval(*ms))))
        .collect();
    Ok((
        res,
        at,
        json!({
            "series_interval": format_duration(res), "basis": "sources", "by_source": by_source,
            "why": "the coarser of the two sources' series intervals: one grid for all four signals",
        }),
    ))
}

/// `LittlesOps._probe_scrape`: (the spacing used for the error terms, a note or None).
async fn probe_scrape(app: &Arc<App>, source: &str, selector: &str, res: i64, end: &str) -> (i64, Option<String>) {
    let Ok(src) = app.source(source) else {
        return (res, None);
    };
    let Ok(at) = parse_time(end, app.now_ms()) else {
        return (res, None);
    };
    let got = match src.scrape_interval(selector, Some(at)).await {
        Ok(Some(g)) if g != 0 => g,
        _ => return (res, None),
    };
    if (got - res).abs() <= res.div_euclid(5) {
        return (res, None);
    }
    let name = selector.split('{').next().unwrap_or_default();
    let mut note = format!(
        "{name} is scraped every {} (median sample spacing at the range end) but source {} is read at resolution {}",
        format_duration(got),
        repr_str(source),
        format_duration(res)
    );
    if got < res {
        let q = repr_str(source);
        note += &format!(
            ": the check reads one sample per {} (hint: source_status({q}) shows where the resolution comes from; \
             source_learn(source={q}) re-measures the scrape spacing, or source_connect(name={q}, url=..., \
             resolution=\"{}\", replace=true) sets it, to use them all)",
            format_duration(res),
            format_duration(got)
        );
    } else {
        note += ": samples are re-read between scrapes; the error terms use the scrape spacing";
    }
    (got.max(res), Some(note))
}

/// `TelemetryService.check_littles_law` + `LittlesOps.check`: the summary the compute process
/// returns; the config is remembered under the concurrency dataset.
pub async fn check_littles_law(app: &Arc<App>, wid: &str, a: LittlesArgs) -> Result<Value> {
    app.need_model("check_littles_law")?;
    crate::sources::ensure_resolution(app, &a.source).await?;
    if let Some(cs) = a.concurrency_source.as_deref().filter(|c| !c.is_empty()) {
        crate::sources::ensure_resolution(app, cs).await?;
    }
    if !matches!(a.arrivals.as_str(), "auto" | "arrivals" | "completions") {
        return Err(invalid("arrivals is auto, arrivals or completions"));
    }
    let source = a.source.clone();
    let conc_source = a
        .concurrency_source
        .clone()
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| source.clone());
    let es = app.source(&source)?.query_language() == QueryLanguage::EsDsl;
    let conc_es = app.source(&conc_source)?.query_language() == QueryLanguage::EsDsl;
    if es && a.binding.as_deref().is_some_and(|b| !b.is_empty()) {
        return Err(invalid(
            "binding is not supported on an Elasticsearch/OpenSearch source (bindings come from PromQL rules): pass \
             arrival_rate, latency and concurrency",
        ));
    }
    if conc_es && a.by.as_ref().is_some_and(|b| !b.is_empty()) {
        return Err(invalid(
            "by is not supported with an Elasticsearch/OpenSearch concurrency query (one total in-flight level per \
             step): drop by",
        ));
    }
    let p = {
        let (a2, cs) = (a.clone(), conc_source.clone());
        app.blocking(move |app| plan(app, &a2, &cs, es, conc_es)).await?
    };
    let (res, at, interval) = grid_interval(app, &source, &conc_source, &p.reads).await?;
    let conc_text = format!("{}{}", p.conc_name, p.conc_sel);
    let (scrape_ms, scrape_note) = if conc_es {
        (res, None)
    } else {
        probe_scrape(app, &conc_source, &conc_text, res, &a.end).await
    };
    let w = windows(&a.start, &a.end, &a.window, res, app.now_ms(), scrape_note.as_deref())?;
    let step = w.step;
    let skip = 1 + match a.warmup.as_deref().filter(|x| !x.is_empty()) {
        Some(x) => -((-parse_duration(x)?).div_euclid(step)),
        None => 0,
    };
    let mut arrivals = a.arrivals.clone();
    let (ex, counter_form, lookback_ms, tile_s, matchers, arr_is_rate);
    if es {
        let (mut arr_x, mut lat_x) = (
            role(&p.roles, "arrival_rate").to_string(),
            role(&p.roles, "latency").to_string(),
        );
        if !p.by.is_empty() {
            arr_x = es_grouped(&arr_x, &p.by)?;
            lat_x = es_grouped(&lat_x, &p.by)?;
        }
        let conc_agg = if p.conc_by.is_empty() {
            "sum".to_string()
        } else {
            format!("sum by ({})", p.conc_by.join(", "))
        };
        let conc = if conc_es {
            role(&p.roles, "concurrency").to_string()
        } else {
            format!("{conc_agg} ({conc_text})")
        };
        ex = json!({"arrival_rate": arr_x, "latency_sum": lat_x, "latency_count": lat_x, "concurrency": conc});
        counter_form = "es_buckets";
        lookback_ms = 0;
        tile_s = json!(step as f64 / 1000.0);
        matchers = json!({"concurrency": matchers_of(&p.conc_sel)});
        if arrivals == "auto" {
            arrivals = "unknown".into();
        }
        arr_is_rate = true;
    } else {
        let tiled = app.source(&source)?.flavor() == "victoriametrics";
        let tile = format_duration(res);
        let mut m = exprs(
            &p.by,
            &p.lat,
            &p.arr_name,
            &p.arr_sel,
            &p.arr_form,
            &conc_text,
            if tiled { Some(tile.as_str()) } else { None },
        );
        if conc_es {
            m.insert("concurrency".into(), json!(role(&p.roles, "concurrency")));
        } else if p.conc_by != p.by {
            m.insert(
                "concurrency".into(),
                json!(format!("sum by ({}) ({conc_text})", p.conc_by.join(", "))),
            );
        }
        ex = Value::Object(m);
        counter_form = if tiled { "increase_tiles" } else { "rate_interval" };
        let mut lb = if tiled {
            0
        } else {
            0.max((rate_interval_ms(step, res) - res).div_euclid(2))
        };
        if conc_es && !tiled {
            lb = 0.max((rate_interval_ms(step, res) - step).div_euclid(2));
        }
        lookback_ms = lb;
        tile_s = if tiled { json!(res as f64 / 1000.0) } else { Value::Null };
        matchers = json!({
            "arrival_rate": matchers_of(&p.arr_sel), "latency": matchers_of(&p.lat.selector),
            "concurrency": matchers_of(&p.conc_sel),
        });
        if arrivals == "auto" {
            let same = p.arr_name == format!("{}_count", p.lat.base) || p.arr_name == p.lat.base;
            arrivals = if same { "completions" } else { "unknown" }.into();
        }
        arr_is_rate = p.arr_is_rate;
    }
    let mut ds = Map::new();
    let mut fetched: Vec<((String, String), Value)> = vec![];
    for (r, e) in ex.as_object().into_iter().flatten() {
        let role_source = if r == "concurrency" { &conc_source } else { &source };
        let e = e.as_str().unwrap_or_default().to_string();
        let key = (role_source.clone(), e.clone());
        if let Some((_, d)) = fetched.iter().find(|(k, _)| *k == key) {
            ds.insert(r.clone(), d.clone());
            continue;
        }
        let mut q = QueryArgs::new(&e);
        q.start = Some(w.start_ms.to_string());
        q.end = Some(w.end_ms.to_string());
        q.step = format_duration(step);
        q.source = role_source.clone();
        q.actor = a.actor.clone();
        // read at the check's grid: the tiles partition the counters at it (iui2)
        q.series_interval = at.iter().find(|(s, _)| s == role_source).map(|(_, v)| v.clone());
        let out = query::query(app, wid, q).await?;
        fetched.push((key, out["dataset"].clone()));
        ds.insert(r.clone(), out["dataset"].clone());
    }
    let cfg = json!({
        "source": source, "datasets": ds, "by": p.by, "by_concurrency": p.conc_by,
        "step_ms": step, "window_ms": w.win,
        "k": w.k, "skip": skip, "start_ms": w.start_ms, "end_ms": w.end_ms,
        "unit_factor": p.factor, "unit": p.unit, "unit_basis": p.unit_basis,
        "lookback_ms": lookback_ms,
        "counter_form": counter_form,
        "tile_s": tile_s,
        "latency_from_stats": es,
        "sources": {"signals": source, "concurrency": conc_source},
        "scrape_ms": scrape_ms, "scrape_probe": scrape_note,
        "resolution_ms": res, "arrivals": arrivals, "arrival_is_rate": arr_is_rate,
        "roles": p.roles, "binding": p.bound, "exprs": ex, "warmup": a.warmup,
        "matchers": matchers, "es_queries": p.es_queries, "concurrency_derived": p.derived,
        "concurrency_es": conc_es, "series_interval": interval,
    });
    let conc_ds = tn_model::pyjson::py_str(&ds["concurrency"]);
    app.compute.remember("littles", &conc_ds, cfg.clone());
    app.blocking(move |app| {
        let inputs: Vec<String> = cfg["datasets"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        let mut req = Request::new("littles.summary", inputs, json!({"cfg": cfg}), "check_littles_law");
        req.deadline = Some(LONG_DEADLINE);
        Ok(app.compute_call(req)?.0)
    })
    .await
}

/// `LittlesOps.last_config`, for show(mark="littles").
pub fn show_config(app: &App, dataset_id: &str) -> Result<Map<String, Value>> {
    match app.compute.last("littles", dataset_id) {
        Some(Value::Object(m)) => Ok(m),
        _ => Err(invalid(format!(
            "no Little's law check on {dataset_id} yet (hint: check_littles_law first; show the concurrency dataset \
             it returns)"
        ))),
    }
}

// the compact view (`core/littles_compact.py`) ------------------------------------------------

pub const MAX_GROUP_ROWS: usize = 10;
const GROUP_COLUMNS: [&str; 9] = [
    "group",
    "verdict",
    "ratio",
    "ci95_lo",
    "ci95_hi",
    "L",
    "lambda_W",
    "flagged_windows",
    "transient_or_promoted",
];
/// evidence params kept in the compact view: where and what (the values repeat the group's)
const KEPT_PARAMS: [&str; 6] = [
    "group",
    "window",
    "phase",
    "promoted_from",
    "reference",
    "input_uncertainty",
];
const SHORT_METHODS: [(&str, &str); 9] = [
    (
        "littles_law_ratio",
        "R = L / (lambda W) over the range, measurement interval",
    ),
    (
        "littles_law_discrepancy",
        "L / (lambda W) - 1 over the range, measurement interval",
    ),
    (
        "mean_concurrency_L",
        "time average of the in-flight gauge, sampling interval",
    ),
    (
        "lambda_times_W",
        "throughput x mean latency (rate(_sum)/rate(_count)), timing interval",
    ),
    (
        "littles_law_systematic_offset",
        "L / (lambda W) shared by the non-transient steady windows",
    ),
    (
        "littles_law_transient",
        "L / (lambda W) - 1 of a transient window, measurement interval",
    ),
    (
        "littles_law_backlog_growth",
        "backlog change over a promoted load-peak window",
    ),
    (
        "littles_law_latency_rise",
        "mean latency rise into a promoted load peak",
    ),
    (
        "littles_law_peak_growth",
        "growth of the discrepancy across repeated load peaks",
    ),
];
const GROUP_DISCREPANCY: [&str; 5] = [
    "difference",
    "difference_ci95",
    "relative",
    "relative_ci95",
    "per_window",
];
/// group keys dropped in the compact view (per-window rows and the error budget's terms)
const BULK: [&str; 6] = [
    "windows",
    "window_columns",
    "sd_terms",
    "bias",
    "arrivals",
    "gauge_samples",
];
const DETAIL_NOTE: &str = "compact: consistent windows' rows, method/meaning texts and unflagged groups' evidence left \
out (flagged ones never). detail=true: all; group=\"<label>=<value>\": one group in full";

pub fn group_name(labels: &Value) -> String {
    let mut parts: Vec<(String, String)> = labels
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), tn_model::pyjson::py_str(v)))
        .collect();
    parts.sort();
    let s = parts
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",");
    if s.is_empty() { "total".into() } else { s }
}

fn truthy(v: Option<&Value>) -> bool {
    tn_model::pyjson::truthy(v)
}

fn len_of(v: Option<&Value>) -> usize {
    v.and_then(Value::as_array).map_or(0, Vec::len)
}

/// Does this group carry anything beyond common-cause noise around L = λW?
pub fn flagged(g: &Value) -> bool {
    let c = &g["classification"];
    g.get("verdict").and_then(Value::as_str) != Some("consistent")
        || truthy(g.get("flagged_windows"))
        || truthy(c.get("transient"))
        || truthy(c.get("promoted"))
        || truthy(g.get("growing").and_then(|x| x.get("growing")))
}

fn special(g: &Value) -> usize {
    let c = &g["classification"];
    len_of(c.get("transient")) + len_of(c.get("promoted"))
}

fn rel(g: &Value) -> f64 {
    match g.get("ratio") {
        Some(r @ Value::Number(_)) => (r.as_f64().unwrap_or(0.0) - 1.0).abs(),
        _ => -1.0,
    }
}

fn short_method(name: &str) -> String {
    let m = SHORT_METHODS
        .iter()
        .find(|(k, _)| *k == name)
        .map_or_else(|| name.replace('_', " "), |(_, v)| v.to_string());
    format!("check_littles_law: {m}")
}

fn evidence(ev: &Value, whole: &Value) -> Value {
    let out: Vec<Value> = ev
        .as_array()
        .into_iter()
        .flatten()
        .map(|st| {
            let params: Map<String, Value> = st
                .get("params")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter(|(k, v)| KEPT_PARAMS.contains(&k.as_str()) && !(k.as_str() == "window" && *v == whole))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let mut item: Map<String, Value> = st
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, v)| !(k.as_str() == "exact" && **v == Value::Bool(false)))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            item.insert(
                "method".into(),
                json!(short_method(&tn_model::pyjson::py_str(&st["name"]))),
            );
            item.insert("params".into(), Value::Object(params));
            Value::Object(item)
        })
        .collect();
    Value::Array(out)
}

fn group_view(g: &Value, top_level: bool, whole: &Value) -> Value {
    let mut out: Map<String, Value> = g
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !BULK.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if top_level {
        out.shift_remove("discrepancy");
        out.shift_remove("classification");
    } else {
        out.shift_remove("common_cause");
        let d = out
            .get("discrepancy")
            .filter(|d| truthy(Some(d)))
            .cloned()
            .unwrap_or(json!({}));
        let d: Map<String, Value> = GROUP_DISCREPANCY
            .iter()
            .filter_map(|k| d.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect();
        out.insert("discrepancy".into(), Value::Object(d));
        let c = out
            .get("classification")
            .filter(|c| truthy(Some(c)))
            .cloned()
            .unwrap_or(json!({}));
        let c: Map<String, Value> = c
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(k, _)| k.as_str() != "promotion")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        out.insert("classification".into(), Value::Object(c));
    }
    if let Some(ev) = out.get("evidence").cloned() {
        out.insert("evidence".into(), evidence(&ev, whole));
    }
    Value::Object(out)
}

fn row(g: &Value) -> Value {
    let ci = g
        .get("ci95")
        .filter(|c| truthy(Some(c)))
        .cloned()
        .unwrap_or(json!([null, null]));
    let get = |k: &str| g.get(k).cloned().unwrap_or(Value::Null);
    json!([
        group_name(&g["labels"]),
        get("verdict"),
        get("ratio"),
        ci[0],
        ci[1],
        get("L"),
        get("lambda_W"),
        len_of(g.get("flagged_windows")),
        special(g),
    ])
}

/// The compact view of a check_littles_law result; `group`: one group's name, in full.
pub fn compact(out: &Value, group: Option<&str>) -> Result<Value> {
    let groups: Vec<Value> = out.get("groups").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut res: Map<String, Value> = out
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !matches!(k.as_str(), "total" | "groups" | "method" | "assumptions"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let assumptions: Vec<Value> = out
        .get("assumptions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|a| {
            let mut m = Map::new();
            m.insert("name".into(), a["name"].clone());
            m.insert("status".into(), a["status"].clone());
            if a.get("status").and_then(Value::as_str) == Some("flagged")
                && let Some(d) = a.get("detail")
            {
                m.insert("detail".into(), d.clone());
            }
            Value::Object(m)
        })
        .collect();
    res.insert("assumptions".into(), Value::Array(assumptions));
    if let Some(Value::Object(c)) = res.get("classification").cloned() {
        let mut c: Map<String, Value> = c.into_iter().filter(|(k, _)| k != "promotion").collect();
        if let Some(Value::Object(sys)) = c.get("systematic").cloned()
            && sys.contains_key("meaning")
        {
            let sys: Map<String, Value> = sys.into_iter().filter(|(k, _)| k != "meaning").collect();
            c.insert("systematic".into(), Value::Object(sys));
        }
        res.insert("classification".into(), Value::Object(c));
    }
    let warnings: Vec<String> = out
        .get("warnings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(tn_model::pyjson::py_str)
        .collect();
    let summary = out.get("summary").and_then(Value::as_str).unwrap_or_default();
    if !warnings.is_empty() && warnings.iter().all(|w| summary.contains(w.as_str())) {
        res.insert(
            "warnings".into(),
            json!(format!(
                "{} warning(s), quoted in full at the end of summary",
                warnings.len()
            )),
        );
    }
    let total = &out["total"];
    let whole = total
        .get("evidence")
        .and_then(Value::as_array)
        .and_then(|e| e.first())
        .map(|e| {
            e.get("params")
                .and_then(|p| p.get("window"))
                .cloned()
                .unwrap_or(Value::Null)
        })
        .unwrap_or(Value::Null);
    res.insert("total".into(), group_view(total, true, &whole));
    if let Some(gn) = group {
        match groups.iter().find(|g| group_name(&g["labels"]) == gn) {
            Some(h) => {
                res.insert("group".into(), h.clone());
            }
            None => {
                let names = groups
                    .iter()
                    .take(MAX_GROUP_ROWS)
                    .map(|g| group_name(&g["labels"]))
                    .collect::<Vec<_>>()
                    .join(", ");
                let names = if names.is_empty() { "none".to_string() } else { names };
                return Err(invalid(format!(
                    "no group {} in this result (groups: {names})",
                    repr_str(gn)
                )));
            }
        }
    }
    if !groups.is_empty() {
        let mut ranked = groups.clone();
        ranked.sort_by(|a, b| {
            (!flagged(a))
                .cmp(&!flagged(b))
                .then((-rel(a)).partial_cmp(&-rel(b)).unwrap_or(std::cmp::Ordering::Equal))
                .then(group_name(&a["labels"]).cmp(&group_name(&b["labels"])))
        });
        let marked: Vec<&Value> = ranked.iter().filter(|g| flagged(g)).collect();
        let n = MAX_GROUP_ROWS.max(marked.len()).min(ranked.len());
        res.insert("group_columns".into(), json!(GROUP_COLUMNS));
        res.insert("groups".into(), Value::Array(ranked[..n].iter().map(row).collect()));
        if !marked.is_empty() {
            let fg: Vec<Value> = marked.iter().map(|g| group_view(g, false, &whole)).collect();
            res.insert("flagged_groups".into(), Value::Array(fg));
        }
        let rest = &ranked[n..];
        if !rest.is_empty() {
            let ratios: Vec<&Value> = rest
                .iter()
                .filter_map(|g| g.get("ratio").filter(|r| r.is_number()))
                .collect();
            let mut verdicts = Map::new();
            for g in rest {
                let v = tn_model::pyjson::py_str(g.get("verdict").unwrap_or(&Value::Null));
                let c = verdicts.get(&v).and_then(Value::as_i64).unwrap_or(0);
                verdicts.insert(v, json!(c + 1));
            }
            let f = |v: &&Value| v.as_f64().unwrap_or(0.0);
            let lo = ratios
                .iter()
                .min_by(|a, b| f(a).partial_cmp(&f(b)).unwrap_or(std::cmp::Ordering::Equal));
            let hi = ratios
                .iter()
                .rev()
                .max_by(|a, b| f(a).partial_cmp(&f(b)).unwrap_or(std::cmp::Ordering::Equal));
            let range = match (lo, hi) {
                (Some(l), Some(h)) => json!([l, h]),
                _ => Value::Null,
            };
            res.insert(
                "other_groups".into(),
                json!({
                    "count": rest.len(), "verdicts": verdicts, "ratio_range": range,
                    "note": "none flagged; not listed one by one (group=... or detail=true)",
                }),
            );
        }
    }
    res.insert("detail".into(), json!(DETAIL_NOTE));
    Ok(Value::Object(res))
}

/// The compact view's evidence statistics (recorded beside the op's own).
pub fn statistics(res: &Value) -> Vec<Map<String, Value>> {
    let mut out: Vec<Map<String, Value>> = vec![];
    let mut add = |ev: Option<&Value>| {
        for st in ev.and_then(Value::as_array).into_iter().flatten() {
            if let Value::Object(m) = st {
                out.push(m.clone());
            }
        }
    };
    add(res["total"].get("evidence"));
    for g in res
        .get("flagged_groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        add(g.get("evidence"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_and_scoping() {
        assert_eq!(
            parse("x", "a_b{job=\"x\"}").unwrap(),
            ("a_b".into(), "{job=\"x\"}".into())
        );
        assert!(parse("x", "rate(a[5m])").is_err());
        assert_eq!(
            scoped("x", "a{job=\"x\"}", "{svc=\"c\"}").unwrap(),
            "a{job=\"x\", svc=\"c\"}"
        );
        assert_eq!(scoped("x", "a", "svc=\"c\"").unwrap(), "a{svc=\"c\"}");
        assert_eq!(matchers_of("{b=\"1\", a=\"2\"}"), vec!["a=\"2\"", "b=\"1\""]);
    }

    #[test]
    fn windows_on_the_substep_grid() {
        let w = windows("0", "3600000", "auto", 5_000, 0, None).unwrap();
        assert_eq!((w.win, w.step, w.k), (300_000, 15_000, 20));
        assert!(
            windows("0", "60000", "auto", 5_000, 0, None)
                .unwrap_err()
                .message()
                .contains("fewer than two")
        );
    }

    #[test]
    fn by_maps_names_across_sources() {
        let (s, c) = by_mapping(&["host.name=instance".into()], true, true).unwrap();
        assert_eq!((s, c), (vec!["host.name".to_string()], vec!["instance".to_string()]));
        assert!(by_mapping(&["a=b".into()], false, false).is_err());
        assert!(by_mapping(&["a".into(), "a".into()], false, false).is_err());
    }
}
