//! Evidence tools: hypotheses, gaps, the debugging graph and highlights (port of the matching
//! tools of `mcp/server.py` and the scope reading of `mcp/shapes.py`). finding_create is in
//! `findings.rs`, reply in `threads.rs`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tn_app::time::{parse_duration, parse_time};
use tn_app::{App, AppError, pyjson};

use super::{args, schema_of};
use crate::{Cx, Handler, Ported};

macro_rules! ported {
    ($ty:ty, $f:expr) => {
        Ported {
            scoping: crate::Scoping::Global,
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, _cx, raw| {
                let a: $ty = args(raw)?;
                $f(app, a)
            }),
        }
    };
    ($ty:ty, reads $f:expr) => {
        Ported {
            scoping: crate::Scoping::Reads,
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, cx, raw| {
                let a: $ty = args(raw)?;
                $f(app, cx, a)
            }),
        }
    };
    ($ty:ty, writes $f:expr) => {
        Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, cx, raw| {
                let a: $ty = args(raw)?;
                $f(app, cx, a)
            }),
        }
    };
}

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "hypothesis_create" => ported!(HypothesisCreate, writes hypothesis_create),
        "hypothesis_update" => ported!(HypothesisUpdate, writes hypothesis_update),
        "graph_link" => ported!(GraphLink, writes graph_link),
        "graph_show" => ported!(super::NoArgs, reads |app: &App, cx: &Cx, _a| app
            .ws(cx.wid(), tn_app::evidence::graph_view)),
        "gap_create" => ported!(GapCreate, writes gap_create),
        "highlight" => ported!(Highlight, writes highlight),
        "unhighlight" => ported!(Unhighlight, writes |app: &App, cx: &Cx, a: Unhighlight| {
            let wid = cx.home(app, &a.object, "object")?;
            app.unhighlight(&wid, &a.object, "claude")?;
            Ok(json!({"cleared": a.object}))
        }),
        _ => return None,
    })
}

// argument structs (`//` comments only: see tools.rs)

#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ObjectOrText {
    Object(Map<String, Value>),
    Text(String),
}

impl ObjectOrText {
    fn into_value(self) -> Value {
        match self {
            ObjectOrText::Object(m) => Value::Object(m),
            ObjectOrText::Text(t) => Value::String(t),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HypothesisCreate {
    statement: String,
    #[serde(default)]
    scope: Option<ObjectOrText>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HypothesisUpdate {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    hypothesis: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    alternatives_considered: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    hidden: Option<bool>,
    #[serde(default)]
    hidden_reason: Option<String>,
    #[serde(default)]
    link: Option<Vec<BTreeMap<String, String>>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphLink {
    from: String,
    to: String,
    relation: String,
    #[serde(default)]
    from_kind: Option<String>,
    #[serde(default)]
    to_kind: Option<String>,
    #[serde(default)]
    to_status: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GapCreate {
    #[serde(default)]
    missing_signal: Option<String>,
    #[serde(default)]
    needed_for: Option<String>,
    #[serde(default)]
    suggestion: Option<ObjectOrText>,
    #[serde(default)]
    description: Option<String>,
}

fn default_seconds() -> i64 {
    300
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Highlight {
    object: String,
    #[serde(default)]
    note: Option<String>,
    #[serde(default = "default_seconds")]
    seconds: i64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Unhighlight {
    object: String,
}

// scope reading (shapes.py) ----------------------------------------------------------------

const SCOPE_FIELDS: [&str; 8] = [
    "source",
    "selector",
    "start",
    "end",
    "step",
    "aggregation",
    "baseline_start",
    "baseline_end",
];
const HYPOTHESIS_REQUIRED: [&str; 3] = ["selector", "start", "end"];

fn scope_example() -> Value {
    json!({
        "source": "default",
        "selector": "sum by (code) (rate(http_requests_total{service=\"checkout\"}[1m]))",
        "start": "2026-10-03T13:10:00Z",
        "end": "2026-10-03T13:30:00Z",
        "step": "30s",
        "aggregation": "sum by (code) of rate[1m]",
    })
}

fn example(v: &Value) -> String {
    pyjson::dumps_unicode(v)
}

/// A shape that does not read: "invalid arguments: <message>" with no hint.
fn shape(m: String) -> AppError {
    AppError::tool(format!("invalid arguments: {m}"))
}

/// An object or list sent as JSON text.
fn json_text(raw: Value) -> Value {
    if let Value::String(s) = &raw
        && matches!(s.trim_start().chars().next(), Some('{') | Some('['))
        && let Ok(v) = serde_json::from_str::<Value>(s)
    {
        return v;
    }
    raw
}

fn span(v: &Value, name: &str) -> Result<(Value, Value), AppError> {
    if let Value::Array(a) = v
        && a.len() == 2
    {
        return Ok((a[0].clone(), a[1].clone()));
    }
    if let Value::Object(o) = v {
        for (a, b) in [("start", "end"), ("start_ms", "end_ms"), ("from", "to")] {
            if o.len() == 2 && o.contains_key(a) && o.contains_key(b) {
                return Ok((o[a].clone(), o[b].clone()));
            }
        }
    }
    let ex = scope_example();
    Err(shape(format!(
        "scope.{name}: give [start, end] or {{\"start\": ..., \"end\": ...}}, e.g. \"{name}\": [\"{}\", \"{}\"]",
        ex["start"].as_str().unwrap_or_default(),
        ex["end"].as_str().unwrap_or_default()
    )))
}

/// `read_scope(scope, {}, HYPOTHESIS_REQUIRED)`.
fn read_scope(scope: Value) -> Result<Map<String, Value>, AppError> {
    let ex = scope_example();
    let mut d = match scope {
        Value::Null => Map::new(),
        Value::Object(o) => o,
        _ => return Err(shape(format!("scope: give an object, e.g. {}", example(&ex)))),
    };
    for (alias, a, b) in [
        ("range", "start", "end"),
        ("time_range", "start", "end"),
        ("baseline", "baseline_start", "baseline_end"),
        ("baseline_range", "baseline_start", "baseline_end"),
    ] {
        if d.get(alias).is_some_and(Value::is_null) {
            d.remove(alias);
        }
        if let Some(v) = d.remove(alias) {
            let (lo, hi) = span(&v, alias)?;
            for (k, x) in [(a, lo), (b, hi)] {
                if let Some(have) = d.get(k)
                    && *have != x
                {
                    return Err(shape(format!(
                        "scope.{k} is given twice with different values ({} and {alias} {}); give it once",
                        pyjson::py_repr(have),
                        pyjson::py_repr(&x)
                    )));
                }
                d.insert(k.into(), x);
            }
        }
    }
    let mut unknown: Vec<&String> = d.keys().filter(|k| !SCOPE_FIELDS.contains(&k.as_str())).collect();
    if !unknown.is_empty() {
        unknown.sort();
        return Err(shape(format!(
            "scope: unknown field(s) {}; scope takes {}, e.g. {}",
            unknown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
            SCOPE_FIELDS.join(", "),
            example(&ex)
        )));
    }
    // python iterates the dict in insertion order: rebuild it that way
    let sc = d;
    let missing: Vec<&str> = HYPOTHESIS_REQUIRED
        .iter()
        .copied()
        .filter(|k| sc.get(*k).is_none_or(|v| v.is_null() || v.as_str() == Some("")))
        .collect();
    if let Some(first) = missing.first() {
        let hint: Vec<String> = missing
            .iter()
            .map(|k| format!("\"{k}\": {}", example(&ex[*k])))
            .collect();
        return Err(shape(format!(
            "scope.{first}: field required ({} missing; add {}). A full scope: {}",
            missing
                .iter()
                .map(|k| format!("scope.{k}"))
                .collect::<Vec<_>>()
                .join(", "),
            hint.join(", "),
            example(&ex)
        )));
    }
    Ok(sc)
}

fn to_ms(app: &App, v: &Value) -> Result<Value, AppError> {
    Ok(match v {
        Value::Null => Value::Null,
        other => json!(parse_time(&pyjson::py_str(other), app.now_ms())?),
    })
}

/// `hypothesis_scope` then `HypothesisScope.model_validate`: (stored scope, read_as notes).
fn hypothesis_scope(app: &App, raw: Option<Value>) -> Result<(Value, Vec<String>), AppError> {
    let raw = json_text(raw.unwrap_or(Value::Null));
    match raw {
        Value::Null => return Ok((Value::Null, vec![])),
        Value::String(s) if s.trim().is_empty() => return Ok((Value::Null, vec![])),
        Value::String(s) => {
            let note = "scope stored as text: shown with the hypothesis, not checked; pass {selector, start, end, \
                        source?} to make it checkable";
            return Ok((tn_app::evidence::scope_json(Some(s.trim()), None), vec![note.into()]));
        }
        _ => {}
    }
    let mut sc = read_scope(raw)?;
    sc.retain(|k, _| !k.starts_with("baseline"));
    for k in ["source", "selector", "step", "aggregation"] {
        if let Some(v) = sc.get(k)
            && !v.is_null()
            && !v.is_string()
        {
            return Err(AppError::tool(format!(
                "invalid arguments: {k}: Input should be a valid string (hint: fix the listed fields)"
            )));
        }
    }
    let start = to_ms(app, &sc.remove("start").unwrap_or(Value::Null))?;
    let end = to_ms(app, &sc.remove("end").unwrap_or(Value::Null))?;
    sc.insert("time_range".into(), json!({"start_ms": start, "end_ms": end}));
    if sc
        .get("selector")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty())
    {
        return Err(AppError::tool(
            "invalid arguments: <root>: Value error, a structured scope needs selector, start and end (hint: fix the \
             listed fields)",
        ));
    }
    if let Some(step) = sc.get("step").and_then(Value::as_str)
        && !parse_duration(step).is_ok_and(|d| d > 0)
    {
        return Err(AppError::tool(format!(
            "invalid arguments: <root>: Value error, step must be a positive duration like 30s or 1m, got {} (hint: \
             fix the listed fields)",
            pyjson::repr_str(step)
        )));
    }
    Ok((tn_app::evidence::scope_json(None, Some(&sc)), vec![]))
}

// handlers ---------------------------------------------------------------------------------

fn hypothesis_create(app: &App, cx: &Cx, a: HypothesisCreate) -> Result<Value, AppError> {
    let (scope, notes) = hypothesis_scope(app, a.scope.map(ObjectOrText::into_value))?;
    let h = app.hypothesis_create(cx.wid(), &a.statement, "claude", scope)?;
    let mut out = json!({"hypothesis": h["id"]});
    if !h["scope"].is_null() {
        out["scope"] = tn_app::evidence::exclude_none(&h["scope"]);
    }
    if !notes.is_empty() {
        out["read_as"] = json!(notes);
    }
    Ok(out)
}

fn hypothesis_update(app: &App, cx: &Cx, a: HypothesisUpdate) -> Result<Value, AppError> {
    if let (Some(h), Some(i)) = (&a.hypothesis, &a.id)
        && h != i
    {
        return Err(AppError::tool(format!(
            "hypothesis={} and id={} disagree: give one, e.g. hypothesis_update(hypothesis=\"h_...\", status=\"refuted\")",
            pyjson::repr_str(h),
            pyjson::repr_str(i)
        )));
    }
    let Some(hid) = a.hypothesis.clone().or(a.id.clone()) else {
        return Err(AppError::tool(
            "hypothesis is required: e.g. hypothesis_update(hypothesis=\"h_...\", status=\"refuted\")",
        ));
    };
    let links = a.link.unwrap_or_default();
    if a.status.is_none() && a.hidden.is_none() && links.is_empty() {
        return Err(AppError::tool(
            "give status, hidden or link: e.g. hypothesis_update(hypothesis=\"h_...\", status=\"refuted\") or \
             hypothesis_update(hypothesis=\"h_...\", hidden=true) or hypothesis_update(hypothesis=\"h_...\", \
             link=[{\"finding\": \"f_...\", \"stance\": \"against\"}])",
        ));
    }
    let mut read = Vec::new();
    for item in &links {
        let ok = item.len() == 2
            && item.contains_key("finding")
            && item
                .get("stance")
                .is_some_and(|s| matches!(s.trim().to_lowercase().as_str(), "for" | "against"));
        if !ok {
            let dict: Map<String, Value> = item.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            return Err(AppError::tool(format!(
                "link items are {{\"finding\": \"f_...\", \"stance\": \"for\"|\"against\"}}; got {}",
                pyjson::py_repr(&Value::Object(dict))
            )));
        }
        read.push((item["finding"].clone(), item["stance"].trim().to_lowercase()));
    }
    // R3: the hypothesis changes where it is
    let wid = cx.home(app, &hid, "hypothesis")?;
    let mut out = json!({"hypothesis": hid});
    for (finding, stance) in &read {
        app.hypothesis_link_finding(&wid, &hid, finding, stance, "claude")?;
        match out.get_mut("linked").and_then(Value::as_array_mut) {
            Some(l) => l.push(json!(finding)),
            None => out["linked"] = json!([finding]),
        }
    }
    if let Some(status) = &a.status {
        let st = status.trim().to_lowercase();
        if !tn_app::evidence::STATUSES.contains(&st.as_str()) {
            return Err(AppError::tool(format!(
                "status must be one of proposed, supported, refuted, inconclusive; got {}",
                pyjson::repr_str(status)
            )));
        }
        let h = app.hypothesis_status(
            &wid,
            &hid,
            &st,
            "claude",
            a.note.as_deref(),
            a.alternatives_considered.as_deref(),
            a.reason.as_deref(),
        )?;
        out["status"] = h["status"].clone();
    }
    if let Some(hidden) = a.hidden {
        let h = app.hypothesis_hide(&wid, &hid, hidden, "claude", a.hidden_reason.as_deref())?;
        out["hidden"] = h["hidden"].clone();
    }
    Ok(out)
}

fn graph_link(app: &App, cx: &Cx, a: GraphLink) -> Result<Value, AppError> {
    app.graph_link(
        cx.wid(),
        &a.from,
        &a.to,
        &a.relation,
        "claude",
        a.from_kind.as_deref(),
        a.to_kind.as_deref(),
        a.to_status.as_deref(),
    )
}

const GAP_EXAMPLE: &str = "{\"missing_signal\": \"queue depth of the payments worker\", \"needed_for\": \"saturation of \
                           the payments service\", \"suggestion\": {\"name\": \"payments_queue_depth\", \"type\": \
                           \"gauge\", \"labels\": [\"worker\"]}}";
const METRIC_TYPES: [&str; 4] = ["counter", "gauge", "histogram", "summary"];

fn guess_type(name: &str) -> &'static str {
    if name.ends_with("_total") {
        "counter"
    } else if name.ends_with("_bucket") {
        "histogram"
    } else {
        "gauge"
    }
}

/// `_gap_suggestion`: the shapes Claude tries, read as {name, type, labels?}.
fn gap_suggestion(raw: Value) -> Value {
    match raw {
        Value::String(s) => {
            let parts: Vec<&str> = s
                .trim()
                .split(|c: char| c.is_whitespace() || ":()[],".contains(c))
                .filter(|p| !p.is_empty())
                .collect();
            let Some(first) = parts.first() else {
                return Value::String(s);
            };
            let kind = parts[1..]
                .iter()
                .map(|p| p.to_lowercase())
                .find(|p| METRIC_TYPES.contains(&p.as_str()));
            json!({"name": first, "type": kind.unwrap_or_else(|| guess_type(first).into())})
        }
        Value::Object(mut d) => {
            if !d.contains_key("name") {
                for alias in ["metric", "signal", "metric_name"] {
                    if let Some(v) = d.remove(alias) {
                        d.insert("name".into(), v);
                        break;
                    }
                }
            }
            if let Some(Value::String(l)) = d.get("labels").cloned() {
                let labels: Vec<&str> = l
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .filter(|x| !x.is_empty())
                    .collect();
                d.insert("labels".into(), json!(labels));
            }
            if let Some(Value::String(t)) = d.get("type").cloned() {
                d.insert("type".into(), json!(t.trim().to_lowercase()));
            }
            if !d.contains_key("type")
                && let Some(n) = d.get("name").and_then(Value::as_str)
            {
                let t = guess_type(n);
                d.insert("type".into(), json!(t));
            }
            Value::Object(d)
        }
        other => other,
    }
}

/// `GapIn.model_validate`: the issues, as `_issues` words them.
fn gap_in(missing: Option<String>, needed: Option<String>, sug: Value) -> Result<Value, String> {
    let mut issues = Vec::new();
    let text = |v: &Option<String>, k: &str, issues: &mut Vec<String>| match v {
        None => issues.push(format!("{k}: Input should be a valid string")),
        Some(s) if s.is_empty() => issues.push(format!("{k}: String should have at least 1 character")),
        _ => {}
    };
    text(&missing, "missing_signal", &mut issues);
    text(&needed, "needed_for", &mut issues);
    let suggestion = match &sug {
        Value::Null => Value::Null,
        Value::Object(d) => {
            for k in d.keys() {
                if !["name", "type", "labels"].contains(&k.as_str()) {
                    issues.push(format!("suggestion.{k}: Extra inputs are not permitted"));
                }
            }
            match d.get("name") {
                None => issues.push("suggestion.name: Field required".into()),
                Some(Value::String(n)) if n.is_empty() => {
                    issues.push("suggestion.name: String should have at least 1 character".into())
                }
                Some(Value::String(_)) => {}
                Some(_) => issues.push("suggestion.name: Input should be a valid string".into()),
            }
            match d.get("type") {
                None => issues.push("suggestion.type: Field required".into()),
                Some(Value::String(t)) if METRIC_TYPES.contains(&t.as_str()) => {}
                Some(_) => {
                    issues.push("suggestion.type: Input should be 'counter', 'gauge', 'histogram' or 'summary'".into())
                }
            }
            match d.get("labels") {
                None => {}
                Some(Value::Array(a)) => {
                    for (i, x) in a.iter().enumerate() {
                        if !x.is_string() {
                            issues.push(format!("suggestion.labels.{i}: Input should be a valid string"));
                        }
                    }
                }
                Some(_) => issues.push("suggestion.labels: Input should be a valid list".into()),
            }
            json!({
                "name": d.get("name").cloned().unwrap_or(Value::Null),
                "type": d.get("type").cloned().unwrap_or(Value::Null),
                "labels": d.get("labels").cloned().unwrap_or(json!([])),
            })
        }
        _ => {
            issues.push("suggestion: Input should be a valid dictionary or instance of MetricSuggestion".into());
            Value::Null
        }
    };
    if !issues.is_empty() {
        return Err(issues.join("; "));
    }
    Ok(json!({"missing_signal": missing, "needed_for": needed, "suggestion": suggestion}))
}

fn gap_create(app: &App, cx: &Cx, a: GapCreate) -> Result<Value, AppError> {
    let sug = gap_suggestion(a.suggestion.map(ObjectOrText::into_value).unwrap_or(Value::Null));
    let sug_name = sug.get("name").and_then(Value::as_str).map(String::from);
    let or = |x: Option<String>| x.filter(|s| !s.is_empty());
    let missing = or(a.missing_signal).or(or(a.description.clone())).or(sug_name);
    let needed = or(a.needed_for).or(a.description);
    let fail = |detail: String| AppError::tool(format!("gap_create: {detail}. Expected: {GAP_EXAMPLE}"));
    let data = gap_in(missing, needed, sug).map_err(fail)?;
    match app.gap_create(cx.wid(), &data, "claude") {
        Ok(id) => Ok(json!({"gap": id})),
        Err(AppError::Invalid(m)) => Err(fail(m)),
        Err(e) => Err(e),
    }
}

fn highlight(app: &App, cx: &Cx, a: Highlight) -> Result<Value, AppError> {
    if a.seconds < 0 {
        return Err(AppError::invalid("seconds must be >= 0"));
    }
    let ttl = if a.seconds == 0 { None } else { Some(a.seconds * 1000) };
    let wid = cx.home(app, &a.object, "object")?;
    app.highlight(&wid, &a.object, "claude", a.note.as_deref(), ttl)?;
    Ok(json!({"highlighted": a.object}))
}
