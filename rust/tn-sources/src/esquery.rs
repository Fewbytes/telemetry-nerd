//! Elasticsearch / OpenSearch `expr` (port of `sources/esquery.py`): parse, validate, build the
//! request (pure, no I/O).
//!
//! `expr` is the caller's native request body: a `query` clause plus at most one metric
//! aggregation, optionally inside one `terms` grouping (one field) or one `composite` grouping
//! (2+ fields), plus an optional top-level `runtime_mappings`. Time never appears in it: the
//! adapter wraps the aggregation in a `date_histogram` built from the time range and query step,
//! as the PromQL adapter adds start/end/step.

use std::collections::{BTreeSet, HashSet};

use serde_json::{Map, Value, json};
use tn_model::pyjson::{py_repr, py_str};
use tn_model::time::{TimeRange, parse_duration, round_half_even};

use crate::error::SourceError;

pub const RESERVED_PREFIX: &str = "__tn_";
/// the adapter's date_histogram
pub const TIME_AGG: &str = "__tn_time";
/// the adapter's value_count beside a percentiles aggregation
pub const COUNT_AGG: &str = "__tn_n";
/// the adapter's terms/composite built from query_distribution's `by`
pub const GROUP_AGG: &str = "__tn_by";
/// not an Elasticsearch aggregation: the adapter derives the number in flight from the
/// documents themselves (each request spans [start, start + duration)), see `inflight`
pub const IN_FLIGHT: &str = "in_flight";
pub const IN_FLIGHT_UNITS_MS: [(&str, f64); 4] =
    [("s", 1e3), ("ms", 1.0), ("us", 1e-3), ("ns", 1e-6)];
pub const IN_FLIGHT_MAX_DURATION: &str = "5m";
const METRIC_FORMS: [(&str, Form); 5] = [
    ("value_count", Form::FieldRate),
    ("sum", Form::Sum),
    ("stats", Form::Stats),
    ("percentiles", Form::Percentile),
    ("histogram", Form::Histogram),
];
/// query_distribution forms: no grouping by terms
const DIST_KINDS: [&str; 2] = ["histogram", "range"];
const KINDS: [&str; 9] = [
    "terms",
    "composite",
    "range",
    IN_FLIGHT,
    "value_count",
    "sum",
    "stats",
    "percentiles",
    "histogram",
];
const TOP_KEYS: [&str; 4] = ["query", "aggs", "aggregations", "runtime_mappings"];

pub const FORMS_HINT: &str = concat!(
    "accepted: {\"query\": {...}} alone (documents per second); or \"aggs\" with ONE of ",
    "value_count (a field's values per second), sum (a numeric field's values summed per ",
    "second), stats (mean/min/max/count of a numeric field), percentiles with exactly one ",
    "\"percents\" value; optionally inside one terms aggregation (one series per term) or one ",
    "composite aggregation of 2+ terms sources (one series per combination). Or, not an ",
    "Elasticsearch aggregation, in_flight {\"field\": <duration field>, \"unit\": s|ms|us|ns, ",
    "\"timestamp\": start|end, \"max_duration\": \"5m\"}: the number of requests in flight, ",
    "time-averaged per query bucket, derived from the documents (each spans its duration; no ",
    "grouping). histogram and range only in query_distribution. an optional top-level runtime_mappings defines scripted ",
    "fields usable anywhere in query/aggs. No time range or date_histogram in expr: time is ",
    "start/end/step"
);

/// The expr's shape (`Form` in Python).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Form {
    Rate,
    FieldRate,
    Sum,
    Stats,
    Percentile,
    Histogram,
    Range,
    InFlight,
}

impl Form {
    pub fn as_str(&self) -> &'static str {
        match self {
            Form::Rate => "rate",
            Form::FieldRate => "field_rate",
            Form::Sum => "sum",
            Form::Stats => "stats",
            Form::Percentile => "percentile",
            Form::Histogram => "histogram",
            Form::Range => "range",
            Form::InFlight => "in_flight",
        }
    }
}

/// What the field check requires of a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Numeric,
    Aggregatable,
}

impl Need {
    pub fn as_str(&self) -> &'static str {
        match self {
            Need::Numeric => "numeric",
            Need::Aggregatable => "aggregatable",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupKind {
    Terms,
    Composite,
}

impl GroupKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            GroupKind::Terms => "terms",
            GroupKind::Composite => "composite",
        }
    }
}

/// What the in_flight form's time field marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    Start,
    End,
}

impl Anchor {
    pub fn as_str(&self) -> &'static str {
        match self {
            Anchor::Start => "start",
            Anchor::End => "end",
        }
    }
}

fn refuse(message: impl AsRef<str>) -> SourceError {
    SourceError::hinted(
        format!("unsupported Elasticsearch expr: {}", message.as_ref()),
        FORMS_HINT,
    )
}

/// Python `repr` of a list of strings (`['a', 'b']`).
fn list_repr<S: AsRef<str>>(items: &[S]) -> String {
    py_repr(&Value::Array(
        items
            .iter()
            .map(|s| Value::String(s.as_ref().into()))
            .collect(),
    ))
}

/// `sorted(set(params) - allowed)`.
fn extra_keys(params: &Map<String, Value>, allowed: &[&str]) -> Vec<String> {
    let set: BTreeSet<&String> = params
        .keys()
        .filter(|k| !allowed.contains(&k.as_str()))
        .collect();
    set.into_iter().cloned().collect()
}

/// `dict.get(key)` that reads a JSON null as absent (`None` either way in Python).
fn get<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    m.get(key).filter(|v| !v.is_null())
}

fn one(aggs: Option<&Value>) -> Result<(String, &Map<String, Value>), SourceError> {
    let Some(Value::Object(m)) = aggs else {
        return Err(refuse("aggs must hold exactly one aggregation"));
    };
    if m.len() != 1 {
        return Err(refuse("aggs must hold exactly one aggregation"));
    }
    let (name, body) = m.iter().next().expect("one entry");
    if name.starts_with(RESERVED_PREFIX) {
        return Err(refuse(format!(
            "aggregation names starting with {RESERVED_PREFIX} are reserved ({name})"
        )));
    }
    let Value::Object(body) = body else {
        return Err(refuse(format!("{name}: an aggregation is a JSON object")));
    };
    Ok((name.clone(), body))
}

/// An aggregation's type, its params and its sub-aggregations.
type Agg<'a> = (String, &'a Map<String, Value>, Option<&'a Value>);

/// (aggregation type, its params, its sub-aggregations or None).
fn agg<'a>(name: &str, body: &'a Map<String, Value>) -> Result<Agg<'a>, SourceError> {
    if body.contains_key("aggs") && body.contains_key("aggregations") {
        return Err(refuse(format!(
            "{name}: give aggs or aggregations, not both"
        )));
    }
    let sub = if body.contains_key("aggs") {
        get(body, "aggs")
    } else {
        get(body, "aggregations")
    };
    let kinds: Vec<&String> = body
        .keys()
        .filter(|k| !["aggs", "aggregations", "meta"].contains(&k.as_str()))
        .collect();
    if kinds.len() != 1 {
        return Err(refuse(format!(
            "{name}: expected one aggregation type, got {}",
            list_repr(&kinds)
        )));
    }
    let kind = kinds[0].clone();
    if !KINDS.contains(&kind.as_str()) {
        return Err(refuse(format!("{name}: {kind} is not supported in v1")));
    }
    let Value::Object(params) = &body[&kind] else {
        return Err(refuse(format!("{name}: {kind} takes a JSON object")));
    };
    if params.contains_key("script") {
        return Err(refuse(format!("{name}: scripts are not supported")));
    }
    Ok((kind, params, sub))
}

fn field_of(name: &str, kind: &str, params: Option<&Value>) -> Result<String, SourceError> {
    match params.and_then(|p| p.get("field")) {
        Some(Value::String(f)) if !f.is_empty() => Ok(f.clone()),
        _ => Err(refuse(format!("{name}: {kind} needs a field"))),
    }
}

/// The fields of a `composite` grouping's `sources`, validated to the narrow shape this adapter
/// supports: 2+ sources, each exactly one `{name: {"terms": {"field": ...}}}` entry.
fn composite_fields(name: &str, params: &Map<String, Value>) -> Result<Vec<String>, SourceError> {
    let extra = extra_keys(params, &["sources", "size"]);
    if !extra.is_empty() {
        return Err(refuse(format!(
            "{name}: composite takes sources and size only, not {}",
            list_repr(&extra)
        )));
    }
    let sources = match get(params, "sources") {
        Some(Value::Array(a)) if a.len() >= 2 => a,
        _ => {
            return Err(refuse(format!(
                "{name}: composite needs 2+ sources; group by one field with terms instead"
            )));
        }
    };
    let mut fields = vec![];
    for src in sources {
        let src = match src {
            Value::Object(m) if m.len() == 1 => m,
            _ => {
                return Err(refuse(format!(
                    "{name}: each composite source is one {{\"<source name>\": {{\"terms\": {{\"field\": ...}}}}}}"
                )));
            }
        };
        let (src_name, src_body) = src.iter().next().expect("one entry");
        let plain = matches!(src_body, Value::Object(b) if b.len() == 1 && b.contains_key("terms"));
        if !plain {
            return Err(refuse(format!(
                "{name}: composite source {src_name} must be a plain terms source (no nested aggs, no \
                 date_histogram/histogram sources)"
            )));
        }
        fields.push(field_of(
            &format!("{name}.{src_name}"),
            "terms",
            src_body.get("terms"),
        )?);
    }
    Ok(fields)
}

fn number(x: Option<&Value>) -> Option<f64> {
    match x {
        Some(Value::Number(n)) => n.as_f64(),
        _ => None,
    }
}

/// Validate a `range` aggregation's `ranges` and return the finite boundaries it names,
/// ascending (the open ends of the first/last range are -inf/+inf, carried separately).
fn range_edges(name: &str, params: &Map<String, Value>) -> Result<Vec<f64>, SourceError> {
    let extra = extra_keys(params, &["field", "ranges", "keyed"]);
    if !extra.is_empty() {
        return Err(refuse(format!(
            "{name}: range takes field and ranges only, not {}",
            list_repr(&extra)
        )));
    }
    if params.get("keyed") == Some(&Value::Bool(true)) {
        return Err(refuse(format!("{name}: keyed ranges are not supported")));
    }
    let ranges = match get(params, "ranges") {
        Some(Value::Array(a)) if !a.is_empty() => a,
        _ => {
            return Err(refuse(format!(
                "{name}: range needs a non-empty ranges list"
            )));
        }
    };
    let mut edges: Vec<f64> = vec![];
    for (i, r) in ranges.iter().enumerate() {
        let ok = matches!(r, Value::Object(m) if !m.is_empty() && m.keys().all(|k| k == "from" || k == "to"));
        if !ok {
            return Err(refuse(format!(
                "{name}: ranges[{i}] must be {{\"from\": ..., \"to\": ...}} (at least one)"
            )));
        }
        for k in ["from", "to"] {
            if let Some(v) = r.get(k) {
                let Some(x) = number(Some(v)) else {
                    return Err(refuse(format!("{name}: ranges[{i}].{k} must be a number")));
                };
                if !edges.contains(&x) {
                    edges.push(x);
                }
            }
        }
    }
    edges.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Ok(edges)
}

struct InFlightParams {
    unit_ms: f64,
    timestamp: Anchor,
    max_duration_ms: i64,
}

/// The in_flight form's parameters. `unit` and `timestamp` have no default: a guessed unit is off
/// by 10^3-10^9 and a guessed timestamp shifts every request by its own duration.
fn in_flight(name: &str, params: &Map<String, Value>) -> Result<InFlightParams, SourceError> {
    let extra = extra_keys(params, &["field", "unit", "timestamp", "max_duration"]);
    if !extra.is_empty() {
        return Err(refuse(format!(
            "{name}: in_flight takes field, unit, timestamp and max_duration, not {}",
            list_repr(&extra)
        )));
    }
    let unit = params.get("unit").and_then(Value::as_str);
    let Some(&(_, unit_ms)) = IN_FLIGHT_UNITS_MS.iter().find(|(u, _)| Some(*u) == unit) else {
        let units: Vec<&str> = IN_FLIGHT_UNITS_MS.iter().map(|(u, _)| *u).collect();
        return Err(refuse(format!(
            "{name}: in_flight needs the duration field's unit: one of {} (ECS event.duration is ns)",
            units.join(", ")
        )));
    };
    let timestamp = match params.get("timestamp").and_then(Value::as_str) {
        Some("start") => Anchor::Start,
        Some("end") => Anchor::End,
        _ => {
            return Err(refuse(format!(
                "{name}: in_flight needs timestamp: start (the time field marks when the request began) or end \
                 (when it completed; most access logs)"
            )));
        }
    };
    let text = params
        .get("max_duration")
        .cloned()
        .unwrap_or_else(|| Value::String(IN_FLIGHT_MAX_DURATION.into()));
    let max_ms = parse_duration(&py_str(&text)).map_err(|e| {
        refuse(format!(
            "{name}: max_duration {} is not a duration ({e})",
            py_repr(&text)
        ))
    })?;
    if max_ms <= 0 {
        return Err(refuse(format!("{name}: max_duration must be positive")));
    }
    Ok(InFlightParams {
        unit_ms,
        timestamp,
        max_duration_ms: max_ms,
    })
}

fn runtime_mappings(doc: &Map<String, Value>) -> Result<Option<Map<String, Value>>, SourceError> {
    let Some(rm) = get(doc, "runtime_mappings") else {
        return Ok(None);
    };
    let rm = match rm {
        Value::Object(m) if !m.is_empty() => m,
        _ => return Err(refuse("runtime_mappings must be a non-empty JSON object")),
    };
    for (fname, fbody) in rm {
        if !matches!(fbody, Value::Object(b) if b.contains_key("type")) {
            return Err(refuse(format!(
                "runtime_mappings.{fname} must be {{\"type\": ..., ...}}"
            )));
        }
    }
    Ok(Some(rm.clone()))
}

/// A parsed, validated `expr` (`EsQuery` in Python).
#[derive(Clone, Debug, PartialEq)]
pub struct EsQuery {
    pub query: Value,
    pub form: Form,
    pub metric_name: Option<String>,
    /// `{kind: params}`, sent as written
    pub metric: Option<Value>,
    pub field: Option<String>,
    pub group_name: Option<String>,
    /// the terms/composite params, sent as written
    pub group: Option<Value>,
    pub group_kind: Option<GroupKind>,
    /// 1 field (terms) or 2+ (composite)
    pub group_fields: Vec<String>,
    /// percentile form: percents[0] / 100
    pub q: Option<f64>,
    /// histogram form
    pub interval: Option<f64>,
    /// histogram form
    pub offset: f64,
    /// range form: finite boundaries named by ranges, ascending
    pub edges: Vec<f64>,
    /// in_flight form: milliseconds per unit of the duration field
    pub unit_ms: Option<f64>,
    /// in_flight: what the time field marks
    pub timestamp: Option<Anchor>,
    /// in_flight: how far beyond the range documents are read
    pub max_duration_ms: Option<i64>,
    /// top-level, sent as written
    pub runtime_mappings: Option<Map<String, Value>>,
}

type Group = (String, Value, GroupKind, Vec<String>);

impl EsQuery {
    fn bare(query: Value, form: Form, runtime_mappings: Option<Map<String, Value>>) -> EsQuery {
        EsQuery {
            query,
            form,
            metric_name: None,
            metric: None,
            field: None,
            group_name: None,
            group: None,
            group_kind: None,
            group_fields: vec![],
            q: None,
            interval: None,
            offset: 0.0,
            edges: vec![],
            unit_ms: None,
            timestamp: None,
            max_duration_ms: None,
            runtime_mappings,
        }
    }

    pub fn parse(expr: &str) -> Result<EsQuery, SourceError> {
        let doc: Value =
            serde_json::from_str(expr).map_err(|e| refuse(format!("expr is not JSON ({e})")))?;
        let Value::Object(doc) = doc else {
            return Err(refuse("expr must be a JSON object with query and/or aggs"));
        };
        let extra = extra_keys(&doc, &TOP_KEYS);
        if !extra.is_empty() {
            return Err(refuse(format!(
                "unexpected keys {}: expr holds only query, aggs and runtime_mappings",
                list_repr(&extra)
            )));
        }
        if doc.contains_key("aggs") && doc.contains_key("aggregations") {
            return Err(refuse("give aggs or aggregations, not both"));
        }
        let query = doc
            .get("query")
            .cloned()
            .unwrap_or_else(|| json!({"match_all": {}}));
        if !query.is_object() {
            return Err(refuse("query must be a JSON object (Query DSL)"));
        }
        let rm = runtime_mappings(&doc)?;
        if !doc.contains_key("aggs") && !doc.contains_key("aggregations") {
            return Ok(EsQuery::bare(query, Form::Rate, rm));
        }
        let aggs = if doc.contains_key("aggs") {
            get(&doc, "aggs")
        } else {
            get(&doc, "aggregations")
        };
        let (name, body) = one(aggs)?;
        let (kind, params, sub) = agg(&name, body)?;
        if kind != "terms" && kind != "composite" {
            if sub.is_some() {
                return Err(refuse(format!(
                    "{name}: a {kind} aggregation takes no sub-aggregations"
                )));
            }
            return EsQuery::metric(query, &name, &kind, params, None, rm);
        }
        let (gkind, fields) = if kind == "terms" {
            (
                GroupKind::Terms,
                vec![field_of(
                    &name,
                    &kind,
                    Some(&Value::Object(params.clone())),
                )?],
            )
        } else {
            (GroupKind::Composite, composite_fields(&name, params)?)
        };
        let group: Group = (name.clone(), Value::Object(params.clone()), gkind, fields);
        let Some(sub) = sub else {
            let mut q = EsQuery::bare(query, Form::Rate, rm);
            q.group_name = Some(group.0);
            q.group = Some(group.1);
            q.group_kind = Some(group.2);
            q.group_fields = group.3;
            return Ok(q);
        };
        let (mname, mbody) = one(Some(sub))?;
        let (mkind, mparams, msub) = agg(&mname, mbody)?;
        if mkind == "terms" || mkind == "composite" {
            return Err(refuse(format!(
                "{mname}: two-level nesting isn't supported; use one composite aggregation for multi-field grouping"
            )));
        }
        if DIST_KINDS.contains(&mkind.as_str()) {
            return Err(refuse(format!(
                "{mname}: group a {mkind} with query_distribution's by, not terms"
            )));
        }
        if mkind == IN_FLIGHT {
            return Err(refuse(format!(
                "{mname}: in_flight takes no terms grouping (one total per step)"
            )));
        }
        if msub.is_some() {
            return Err(refuse(format!(
                "{mname}: aggregations nest at most terms -> metric"
            )));
        }
        EsQuery::metric(query, &mname, &mkind, mparams, Some(group), rm)
    }

    fn metric(
        query: Value,
        name: &str,
        kind: &str,
        params: &Map<String, Value>,
        group: Option<Group>,
        rm: Option<Map<String, Value>>,
    ) -> Result<EsQuery, SourceError> {
        let pv = Value::Object(params.clone());
        let field = field_of(name, kind, Some(&pv))?;
        let mut q = EsQuery::bare(query, Form::Rate, rm);
        q.metric_name = Some(name.into());
        let mut metric = Map::new();
        metric.insert(kind.into(), pv);
        q.metric = Some(Value::Object(metric));
        q.field = Some(field);
        if let Some((gname, g, gkind, gfields)) = group {
            q.group_name = Some(gname);
            q.group = Some(g);
            q.group_kind = Some(gkind);
            q.group_fields = gfields;
        }
        match kind {
            "percentiles" => {
                let p = match params.get("percents") {
                    Some(Value::Array(a)) if a.len() == 1 => {
                        number(a.first()).filter(|p| *p > 0.0 && *p < 100.0)
                    }
                    _ => None,
                };
                let Some(p) = p else {
                    return Err(refuse(format!(
                        "{name}: percentiles needs exactly one percents value in (0, 100), e.g. [99]; several \
                         percentiles are several queries"
                    )));
                };
                q.form = Form::Percentile;
                q.q = Some(p / 100.0);
            }
            "histogram" => {
                let Some(interval) = number(params.get("interval")).filter(|i| *i > 0.0) else {
                    return Err(refuse(format!(
                        "{name}: histogram needs a positive numeric interval"
                    )));
                };
                if params.get("keyed") == Some(&Value::Bool(true)) {
                    return Err(refuse(format!(
                        "{name}: keyed histograms are not supported"
                    )));
                }
                let offset = match params.get("offset") {
                    None => 0.0,
                    Some(v) => number(Some(v)).ok_or_else(|| {
                        refuse(format!("{name}: histogram offset must be a number"))
                    })?,
                };
                q.form = Form::Histogram;
                q.interval = Some(interval);
                q.offset = offset;
            }
            "range" => {
                q.form = Form::Range;
                q.edges = range_edges(name, params)?;
            }
            IN_FLIGHT => {
                let p = in_flight(name, params)?;
                q.form = Form::InFlight;
                q.unit_ms = Some(p.unit_ms);
                q.timestamp = Some(p.timestamp);
                q.max_duration_ms = Some(p.max_duration_ms);
            }
            _ => {
                q.form = METRIC_FORMS
                    .iter()
                    .find(|(k, _)| *k == kind)
                    .map(|(_, f)| *f)
                    .expect("a metric kind");
            }
        }
        Ok(q)
    }

    /// This query grouped by `fields` (query_distribution's `by`): one adapter terms level for a
    /// single field, or one composite level for 2+ fields.
    pub fn with_group(&self, fields: &[String], size: usize) -> EsQuery {
        let (group, kind) = if fields.len() == 1 {
            (json!({"field": fields[0], "size": size}), GroupKind::Terms)
        } else {
            let sources: Vec<Value> = fields
                .iter()
                .map(|f| {
                    let mut m = Map::new();
                    m.insert(f.clone(), json!({"terms": {"field": f}}));
                    Value::Object(m)
                })
                .collect();
            (
                json!({"sources": sources, "size": size}),
                GroupKind::Composite,
            )
        };
        EsQuery {
            group_name: Some(GROUP_AGG.into()),
            group: Some(group),
            group_kind: Some(kind),
            group_fields: fields.to_vec(),
            ..self.clone()
        }
    }

    /// Every field an aggregation names, with what the field check requires of it. A field
    /// defined by `runtime_mappings` isn't a real mapped field, so it is exempt.
    pub fn fields(&self) -> Vec<(String, Need)> {
        let runtime: HashSet<&String> = self
            .runtime_mappings
            .iter()
            .flat_map(|m| m.keys())
            .collect();
        let mut out = vec![];
        if let Some(f) = &self.field
            && !runtime.contains(f)
        {
            let need = if self.form == Form::FieldRate {
                Need::Aggregatable
            } else {
                Need::Numeric
            };
            out.push((f.clone(), need));
        }
        out.extend(
            self.group_fields
                .iter()
                .filter(|f| !runtime.contains(f))
                .map(|f| (f.clone(), Need::Aggregatable)),
        );
        out
    }

    fn filter(&self, time_field: &str, gte: i64, lt: i64) -> Value {
        let mut range = Map::new();
        range.insert(
            time_field.into(),
            json!({"gte": gte, "lt": lt, "format": "epoch_millis"}),
        );
        json!({"bool": {"filter": [self.query, {"range": Value::Object(range)}]}})
    }

    fn date_histogram(time_field: &str, step_ms: i64, from_ms: i64) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert(
            "date_histogram".into(),
            json!({
                "field": time_field,
                "fixed_interval": format!("{step_ms}ms"),
                "offset": format!("+{}ms", from_ms.rem_euclid(step_ms)),
                "min_doc_count": 0,
            }),
        );
        m
    }

    fn with_runtime(&self, mut req: Map<String, Value>) -> Value {
        if let Some(rm) = &self.runtime_mappings
            && !rm.is_empty()
        {
            req.insert("runtime_mappings".into(), Value::Object(rm.clone()));
        }
        Value::Object(req)
    }

    /// in_flight, first request: documents per `step_ms` bucket of the time field over [lo, hi)
    /// (bucket starts at lo + k step), to bound the volume and plan the slices.
    pub fn in_flight_count_body(
        &self,
        lo: i64,
        hi: i64,
        step_ms: i64,
        time_field: &str,
        timeout_s: f64,
    ) -> Value {
        let mut aggs = Map::new();
        aggs.insert(
            TIME_AGG.into(),
            Value::Object(EsQuery::date_histogram(time_field, step_ms, lo)),
        );
        let mut req = Map::new();
        req.insert("size".into(), json!(0));
        req.insert("track_total_hits".into(), json!(false));
        req.insert("timeout".into(), json!(timeout_text(timeout_s)));
        req.insert("query".into(), self.filter(time_field, lo, hi));
        req.insert("aggs".into(), Value::Object(aggs));
        self.with_runtime(req)
    }

    /// in_flight, one slice: the time field and the duration of every document in [lo, hi) (doc
    /// values only; `size` is above the slice's counted documents).
    pub fn in_flight_docs_body(
        &self,
        lo: i64,
        hi: i64,
        size: usize,
        time_field: &str,
        timeout_s: f64,
    ) -> Value {
        let mut sort = Map::new();
        sort.insert(time_field.into(), json!("asc"));
        let mut req = Map::new();
        req.insert("size".into(), json!(size));
        req.insert("track_total_hits".into(), json!(false));
        req.insert("_source".into(), json!(false));
        req.insert("timeout".into(), json!(timeout_text(timeout_s)));
        req.insert("query".into(), self.filter(time_field, lo, hi));
        req.insert(
            "docvalue_fields".into(),
            json!([{"field": time_field, "format": "epoch_millis"}, self.field]),
        );
        req.insert("sort".into(), json!([Value::Object(sort)]));
        self.with_runtime(req)
    }

    /// The request sent: the caller's query and aggregation under a date_histogram of `step_ms`
    /// buckets whose END times run from rng.start_ms to rng.end_ms.
    pub fn body(&self, rng: TimeRange, step_ms: i64, time_field: &str, timeout_s: f64) -> Value {
        let mut metrics = Map::new();
        if let (Some(m), Some(name)) = (&self.metric, &self.metric_name) {
            metrics.insert(name.clone(), m.clone());
        }
        if self.form == Form::Percentile {
            metrics.insert(
                COUNT_AGG.into(),
                json!({"value_count": {"field": self.field}}),
            );
        }
        let mut inner = metrics.clone();
        if let (Some(group), Some(gname)) = (&self.group, &self.group_name) {
            let mut grouping = Map::new();
            grouping.insert(
                self.group_kind.unwrap_or(GroupKind::Terms).as_str().into(),
                group.clone(),
            );
            if !metrics.is_empty() {
                grouping.insert("aggs".into(), Value::Object(metrics));
            }
            inner = Map::new();
            inner.insert(gname.clone(), Value::Object(grouping));
        }
        let mut time_agg = EsQuery::date_histogram(time_field, step_ms, rng.start_ms);
        if !inner.is_empty() {
            time_agg.insert("aggs".into(), Value::Object(inner));
        }
        let mut aggs = Map::new();
        aggs.insert(TIME_AGG.into(), Value::Object(time_agg));
        let mut req = Map::new();
        req.insert("size".into(), json!(0));
        req.insert("track_total_hits".into(), json!(false));
        req.insert("timeout".into(), json!(timeout_text(timeout_s)));
        req.insert(
            "query".into(),
            self.filter(time_field, rng.start_ms - step_ms, rng.end_ms),
        );
        req.insert("aggs".into(), Value::Object(aggs));
        self.with_runtime(req)
    }
}

/// `f"{round(timeout_s * 1000)}ms"`.
fn timeout_text(timeout_s: f64) -> String {
    format!("{}ms", round_half_even(timeout_s * 1000.0) as i64)
}
