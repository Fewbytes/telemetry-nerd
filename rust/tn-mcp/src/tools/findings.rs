//! finding_create (port of the tool in `mcp/server.py`, `mcp/shapes.py finding_in` with
//! `read_scope`, `read_evidence`, `read_hypotheses` and `explain`, and the pydantic validation
//! of `FindingIn` whose messages `explain` words).

use std::collections::BTreeSet;
use std::sync::LazyLock;
use tn_model::ids::{Kind, ObjRef};

use regex::Regex;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tn_app::time::parse_time;
use tn_app::{App, AppError, pyjson};

use super::{args, schema_of};
use crate::{Cx, Handler, Ported};

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "finding_create" => Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<FindingCreate>,
            handler: Handler::Sync(|app, cx, raw| finding_create(app, cx, args(raw)?)),
        },
        _ => return None,
    })
}

// argument struct (`//` comments only: see tools.rs)

#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ObjOrText {
    Object(Map<String, Value>),
    Text(String),
}

#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ItemsObjOrText {
    List(Vec<ObjOrText>),
    Object(Map<String, Value>),
    Text(String),
}

#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum TextOrInt {
    Text(String),
    Int(i64),
}

impl TextOrInt {
    fn value(&self) -> Value {
        match self {
            TextOrInt::Text(s) => json!(s),
            TextOrInt::Int(i) => json!(i),
        }
    }
}

fn items_value(v: ItemsObjOrText) -> Value {
    let one = |x: ObjOrText| match x {
        ObjOrText::Object(m) => Value::Object(m),
        ObjOrText::Text(s) => Value::String(s),
    };
    match v {
        ItemsObjOrText::List(xs) => Value::Array(xs.into_iter().map(one).collect()),
        ItemsObjOrText::Object(m) => Value::Object(m),
        ItemsObjOrText::Text(s) => Value::String(s),
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindingCreate {
    claim: String,
    evidence: ItemsObjOrText,
    #[serde(default)]
    scope: Option<ObjOrText>,
    #[serde(default)]
    caveats: Option<Vec<String>>,
    #[serde(default)]
    hypothesis: Option<String>,
    #[serde(default)]
    stance: Option<String>,
    #[serde(default)]
    answers_panel: Option<String>,
    #[serde(default)]
    scope_note: Option<String>,
    #[serde(default)]
    hypotheses: Option<ItemsObjOrText>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    selector: Option<String>,
    #[serde(default)]
    start: Option<TextOrInt>,
    #[serde(default)]
    end: Option<TextOrInt>,
    #[serde(default)]
    step: Option<String>,
    #[serde(default)]
    aggregation: Option<String>,
    #[serde(default)]
    range: Option<Vec<TextOrInt>>,
}

// shapes ---------------------------------------------------------------------------------------

fn example(v: &Value) -> String {
    pyjson::dumps_unicode(v)
}

fn evidence_example(kind: &str) -> Value {
    match kind {
        "panel" => json!({"kind": "panel", "panel": "p_..."}),
        "annotation" => json!({"kind": "annotation", "annotation": "a_..."}),
        "citation" => json!({"kind": "citation", "workspace_id": "w_...", "id": "f_..."}),
        "statistic" => json!({"kind": "statistic", "dataset": "d_...", "name": "mean", "value": 0.42,
                              "method": "analyze", "interval": [0.40, 0.44]}),
        _ => json!({"kind": "claim", "source": "default", "metric": "http_requests_total", "field": "unit",
                    "origins": ["context", "pack"]}),
    }
}

const EVIDENCE_KINDS: [&str; 5] = ["panel", "annotation", "statistic", "claim", "citation"];

fn ex(kind: &str) -> String {
    example(&evidence_example(kind))
}

fn ex_with(kind: &str, key: &str, v: &str) -> String {
    let mut e = evidence_example(kind);
    e[key] = json!(v);
    example(&e)
}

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
const FINDING_REQUIRED: [&str; 5] = ["source", "selector", "start", "end", "step"];
const AGGREGATION_AS_WRITTEN: &str = "as written in scope.selector";

static SPLIT: LazyLock<Regex> = LazyLock::new(|| tn_model::pytext::py_regex(r"[\s,]+"));

struct Shape(String);

type ShapeResult<T> = std::result::Result<T, Shape>;

enum Fail {
    Shape(String),
    App(AppError),
}

impl From<Shape> for Fail {
    fn from(s: Shape) -> Self {
        Fail::Shape(s.0)
    }
}

impl From<AppError> for Fail {
    fn from(e: AppError) -> Self {
        Fail::App(e)
    }
}

fn json_text(raw: Value) -> Value {
    if let Value::String(s) = &raw
        && matches!(s.trim_start().chars().next(), Some('{') | Some('['))
        && let Ok(v) = serde_json::from_str::<Value>(s)
    {
        return v;
    }
    raw
}

fn strip(s: &str) -> String {
    tn_model::pytext::strip(s).to_string()
}

/// The kind of an object id (`ObjRef::parse`), else None.
fn id_match(s: &str) -> Option<Kind> {
    ObjRef::parse(s).ok().map(|r| r.kind())
}

/// What the workspace knows, for reading ids.
struct Ctx<'a> {
    app: &'a App,
    wid: String,
}

impl Ctx<'_> {
    fn panels_of(&self, did: &str) -> Result<Vec<String>, AppError> {
        self.app
            .ws(&self.wid, |con| tn_app::findings::panels_of(con, &self.wid, did))
    }

    fn methods_of(&self, did: &str, name: &str) -> Result<BTreeSet<String>, AppError> {
        tn_app::findings::statistic_methods(self.app, did, name)
    }

    fn statistics_of(&self, did: &str) -> Result<Vec<Value>, AppError> {
        let labelled = tn_app::findings::labelled_statistics(self.app, &[did.to_string()])?;
        Ok(tn_model::evidence_discipline::citable_statistics(&labelled, &[], 3))
    }
}

fn from_dataset(did: &str, ctx: &Ctx, w: &str, notes: &mut Vec<String>) -> Result<Value, Fail> {
    let panels = ctx.panels_of(did)?;
    if panels.len() == 1 {
        notes.push(format!(
            "{w}: dataset {did} read as panel {} (the panel drawing it)",
            panels[0]
        ));
        return Ok(json!({"kind": "panel", "panel": panels[0]}));
    }
    if !panels.is_empty() {
        return Err(Fail::Shape(format!(
            "{w}: dataset {did} is drawn by several panels ({}); cite the one the claim rests on, e.g. {}",
            panels.join(", "),
            ex_with("panel", "panel", &panels[0])
        )));
    }
    let stats = ctx.statistics_of(did)?;
    if !stats.is_empty() {
        let names: Vec<String> = stats
            .iter()
            .take(3)
            .map(|st| format!("{} ({})", pyjson::py_str(&st["name"]), pyjson::py_str(&st["source"])))
            .collect();
        return Err(Fail::Shape(format!(
            "{w}: dataset {did} is not evidence by itself. Ops returned labelled statistics for it ({}): cite one as \
             returned, its source kept, e.g. {}; or draw it and cite the panel (show(dataset=\"{did}\", question=...) \
             then {}), which carries no source",
            names.join(", "),
            example(&stats[0]),
            ex("panel")
        )));
    }
    Err(Fail::Shape(format!(
        "{w}: dataset {did} is not evidence by itself and no panel draws it. Cite a statistic an op returned for it, as \
         returned (it carries the variation source): {}; or draw it and cite the panel (show(dataset=\"{did}\", \
         question=...) then {}), which carries no source",
        ex_with("statistic", "dataset", did),
        ex("panel")
    )))
}

fn from_id(r: &str, ctx: &Ctx, w: &str, notes: &mut Vec<String>) -> Result<Value, Fail> {
    let rid = strip(r);
    let Some(p) = id_match(&rid) else {
        return Err(Fail::Shape(format!(
            "{w}: {} is not an evidence id; cite e.g. {} or {}",
            pyjson::repr_str(r),
            ex("panel"),
            ex("annotation")
        )));
    };
    match p {
        Kind::Panel => return Ok(json!({"kind": "panel", "panel": rid})),
        Kind::Annotation => return Ok(json!({"kind": "annotation", "annotation": rid})),
        Kind::Dataset => return from_dataset(&rid, ctx, w, notes),
        _ => {}
    }
    let why = match p {
        Kind::Code => format!(
            "{rid} is a code node: cite a statistic from its outputs ({}) or show an output dataset and cite the panel \
             ({})",
            ex("statistic"),
            ex("panel")
        ),
        Kind::Hypothesis => format!(
            "{rid} is a hypothesis: pass hypothesis={} with stance='for'|'against'",
            pyjson::repr_str(&rid)
        ),
        Kind::Finding => format!("{rid} is a finding: cite the evidence it rests on ({})", ex("panel")),
        Kind::Gap => format!("{rid} is a gap (a missing signal), not evidence"),
        Kind::Thread | Kind::Message => format!("{rid} is a thread: a reply cannot be evidence"),
        _ => format!("{rid} names no evidence kind; cite e.g. {}", ex("panel")),
    };
    Err(Fail::Shape(format!("{w}: {why}")))
}

fn fill_method(mut item: Map<String, Value>, ctx: &Ctx, w: &str, notes: &mut Vec<String>) -> Result<Value, Fail> {
    if pyjson::truthy(item.get("method")) {
        return Ok(Value::Object(item));
    }
    let (Some(Value::String(did)), Some(Value::String(name))) =
        (item.get("dataset").cloned(), item.get("name").cloned())
    else {
        return Ok(Value::Object(item));
    };
    let methods = ctx.methods_of(&did, &name)?;
    if methods.len() == 1 {
        let m = methods.into_iter().next().unwrap();
        notes.push(format!(
            "{w}: method {} taken from the op that emitted {name}",
            pyjson::repr_str(&m)
        ));
        item.insert("method".into(), json!(m));
    }
    Ok(Value::Object(item))
}

fn ref_item(kind: &str, id: &str) -> Value {
    let mut m = Map::new();
    m.insert("kind".into(), json!(kind));
    m.insert(kind.into(), json!(id));
    Value::Object(m)
}

/// `{**d, "kind": k}`: kind replaced in place, or appended.
fn with_kind(d: &Map<String, Value>, k: &str) -> Map<String, Value> {
    let mut o = d.clone();
    o.insert("kind".into(), json!(k));
    o
}

const STAT_KEYS: [&str; 7] = [
    "name",
    "value",
    "interval",
    "exact",
    "uncertainty_unknown",
    "method",
    "params",
];
const CLAIM_KEYS: [&str; 4] = ["metric", "field", "origins", "note"];
const REF_KEYS: [&str; 3] = ["panel", "annotation", "dataset"];

fn from_dict(d: &Map<String, Value>, ctx: &Ctx, w: &str, notes: &mut Vec<String>) -> Result<Vec<Value>, Fail> {
    let keys: BTreeSet<&str> = d.keys().map(String::as_str).filter(|k| *k != "kind").collect();
    match d.get("kind") {
        Some(Value::String(kind)) => {
            let k = strip(kind).to_lowercase();
            if k == "panel" || k == "annotation" {
                if !d.contains_key(&k)
                    && let Some(Value::String(rid)) = d.get("id")
                    && keys == BTreeSet::from(["id"])
                {
                    let rid = strip(rid);
                    let ok = id_match(&rid).is_some_and(|p| {
                        (p == Kind::Panel && k == "panel") || (p == Kind::Annotation && k == "annotation")
                    });
                    if !ok {
                        return Err(Fail::Shape(format!(
                            "{w}: {} is not an {k} id; e.g. {}",
                            pyjson::repr_str(&rid),
                            ex(&k)
                        )));
                    }
                    return Ok(vec![ref_item(&k, &rid)]);
                }
                return Ok(vec![Value::Object(with_kind(d, &k))]);
            }
            if k == "dataset" {
                let did = d.get("dataset").or_else(|| d.get("id"));
                let extra = keys.iter().any(|x| *x != "dataset" && *x != "id");
                let Some(Value::String(did)) = did.filter(|_| !extra) else {
                    return Err(Fail::Shape(format!(
                        "{w}: 'dataset' is not an evidence kind. A number computed from a dataset is a statistic: {}; a \
                         drawn dataset is a panel: {}",
                        ex("statistic"),
                        ex("panel")
                    )));
                };
                return Ok(vec![from_dataset(&strip(did), ctx, w, notes)?]);
            }
            if k == "code" || k == "code_node" {
                let r = [d.get("code_node"), d.get("id")]
                    .into_iter()
                    .flatten()
                    .find(|v| pyjson::truthy(Some(v)))
                    .map(pyjson::py_str)
                    .unwrap_or_else(|| "c".into());
                return Ok(vec![from_id(&r, ctx, w, notes)?]);
            }
            if k == "statistic" {
                return Ok(vec![fill_method(with_kind(d, &k), ctx, w, notes)?]);
            }
            Ok(vec![Value::Object(with_kind(d, &k))])
        }
        Some(_) => Err(Fail::Shape(format!("{w}: kind must be a string; e.g. {}", ex("panel")))),
        None => {
            let stat = keys.iter().any(|k| STAT_KEYS.contains(k));
            let claim = keys.iter().any(|k| CLAIM_KEYS.contains(k));
            let refs: Vec<&str> = REF_KEYS.iter().copied().filter(|k| keys.contains(k)).collect();
            if stat && !claim && refs.iter().all(|r| *r == "dataset") {
                let mut o = Map::new();
                o.insert("kind".into(), json!("statistic"));
                for (k, v) in d {
                    o.insert(k.clone(), v.clone());
                }
                return Ok(vec![fill_method(o, ctx, w, notes)?]);
            }
            if claim && !stat && refs.is_empty() {
                let mut o = Map::new();
                o.insert("kind".into(), json!("claim"));
                for (k, v) in d {
                    o.insert(k.clone(), v.clone());
                }
                return Ok(vec![Value::Object(o)]);
            }
            if keys == BTreeSet::from(["id", "workspace_id"]) {
                // an explicit cross-workspace citation (design section 9)
                return Ok(vec![Value::Object(with_kind(d, "citation"))]);
            }
            if keys == BTreeSet::from(["id"])
                && let Some(Value::String(rid)) = d.get("id")
            {
                return Ok(vec![from_id(rid, ctx, w, notes)?]);
            }
            let unknown: Vec<&str> = keys.iter().copied().filter(|k| !REF_KEYS.contains(k)).collect();
            if refs.is_empty() || !unknown.is_empty() {
                let shown: Vec<&str> = if unknown.is_empty() {
                    keys.iter().copied().collect()
                } else {
                    unknown
                };
                return Err(Fail::Shape(format!(
                    "{w}: cannot tell which evidence kind {} is ({} read as no single kind); give kind, e.g. {}, {} or {}",
                    example(&Value::Object(d.clone())),
                    shown.join(", "),
                    ex("panel"),
                    ex("annotation"),
                    ex("statistic")
                )));
            }
            let mut out = vec![];
            for k in refs {
                let vals: Vec<Value> = match &d[k] {
                    Value::Array(a) => a.clone(),
                    v => vec![v.clone()],
                };
                for v in vals {
                    let Value::String(v) = v else {
                        return Err(Fail::Shape(format!(
                            "{w}: {k} must be an id string; e.g. {}",
                            ex("panel")
                        )));
                    };
                    if k == "dataset" {
                        out.push(from_dataset(&strip(&v), ctx, w, notes)?);
                    } else {
                        out.push(ref_item(k, &strip(&v)));
                    }
                }
            }
            Ok(out)
        }
    }
}

/// `json.dumps(it, sort_keys=True)`: the key duplicates are dropped by.
fn canonical(v: &Value) -> String {
    fn sort(v: &Value) -> Value {
        match v {
            Value::Object(o) => {
                let mut ks: Vec<&String> = o.keys().collect();
                ks.sort();
                Value::Object(ks.into_iter().map(|k| (k.clone(), sort(&o[k]))).collect())
            }
            Value::Array(a) => Value::Array(a.iter().map(sort).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&sort(v)).unwrap_or_default()
}

fn read_evidence(raw: Value, ctx: &Ctx) -> Result<(Vec<Value>, Vec<String>), Fail> {
    let mut notes = vec![];
    let raw = match json_text(raw) {
        v @ (Value::String(_) | Value::Object(_)) => Value::Array(vec![v]),
        v => v,
    };
    let items_in = match raw {
        Value::Array(a) if !a.is_empty() => a,
        _ => {
            return Err(Fail::Shape(format!(
                "evidence: give a list of evidence items, e.g. [{}]",
                ex("panel")
            )));
        }
    };
    let mut items = vec![];
    for (i, it) in items_in.iter().enumerate() {
        let w = format!("evidence.{i}");
        match it {
            Value::String(s) => {
                let parts: Vec<&str> = SPLIT.split(s).filter(|p| !p.is_empty()).collect();
                if parts.len() > 1 && parts.iter().all(|p| id_match(p).is_some()) {
                    for p in parts {
                        items.push(from_id(p, ctx, &w, &mut notes)?);
                    }
                } else {
                    items.push(from_id(s, ctx, &w, &mut notes)?);
                }
            }
            Value::Object(d) => items.extend(from_dict(d, ctx, &w, &mut notes)?),
            _ => {
                return Err(Fail::Shape(format!(
                    "{w}: an evidence item is an object, e.g. {}",
                    ex("panel")
                )));
            }
        }
    }
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    for it in items {
        if seen.insert(canonical(&it)) {
            out.push(it);
        }
    }
    Ok((out, notes))
}

fn span(v: &Value, name: &str) -> ShapeResult<(Value, Value)> {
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
    let e = scope_example();
    Err(Shape(format!(
        "scope.{name}: give [start, end] or {{\"start\": ..., \"end\": ...}}, e.g. \"{name}\": [\"{}\", \"{}\"]",
        e["start"].as_str().unwrap_or_default(),
        e["end"].as_str().unwrap_or_default()
    )))
}

/// `read_scope(scope, flat)` for a finding: (scope fields, notes).
fn read_scope(scope: Value, flat: Vec<(&str, Value)>) -> ShapeResult<(Map<String, Value>, Vec<String>)> {
    let ex_scope = scope_example();
    let scope = match json_text(scope) {
        Value::Null => Map::new(),
        Value::Object(o) => o,
        _ => return Err(Shape(format!("scope: give an object, e.g. {}", example(&ex_scope)))),
    };
    let passed: Map<String, Value> = flat
        .into_iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let mut sc = Map::new();
    for mut d in [scope, passed] {
        for (alias, a, b) in [
            ("range", "start", "end"),
            ("time_range", "start", "end"),
            ("baseline", "baseline_start", "baseline_end"),
            ("baseline_range", "baseline_start", "baseline_end"),
        ] {
            if d.get(alias).is_some_and(Value::is_null) {
                d.shift_remove(alias);
            }
            if let Some(v) = d.shift_remove(alias) {
                let (lo, hi) = span(&v, alias)?;
                for (k, x) in [(a, lo), (b, hi)] {
                    if let Some(have) = d.get(k)
                        && *have != x
                    {
                        return Err(Shape(format!(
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
            return Err(Shape(format!(
                "scope: unknown field(s) {}; scope takes {}, e.g. {}",
                unknown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
                SCOPE_FIELDS.join(", "),
                example(&ex_scope)
            )));
        }
        for (k, v) in d {
            if let Some(have) = sc.get(&k)
                && *have != v
            {
                return Err(Shape(format!(
                    "scope.{k} is given twice with different values ({} and {}); give it once",
                    pyjson::py_repr(have),
                    pyjson::py_repr(&v)
                )));
            }
            sc.insert(k, v);
        }
    }
    let missing: Vec<&str> = FINDING_REQUIRED
        .iter()
        .copied()
        .filter(|k| sc.get(*k).is_none_or(|v| v.is_null() || v.as_str() == Some("")))
        .collect();
    if let Some(first) = missing.first() {
        let hint: Vec<String> = missing
            .iter()
            .map(|k| format!("\"{k}\": {}", example(&ex_scope[*k])))
            .collect();
        return Err(Shape(format!(
            "scope.{first}: field required ({} missing; add {}). A full scope: {}",
            missing
                .iter()
                .map(|k| format!("scope.{k}"))
                .collect::<Vec<_>>()
                .join(", "),
            hint.join(", "),
            example(&ex_scope)
        )));
    }
    let mut notes = vec![];
    if sc
        .get("aggregation")
        .is_none_or(|v| v.is_null() || v.as_str() == Some(""))
    {
        sc.insert("aggregation".into(), json!(AGGREGATION_AS_WRITTEN));
        notes.push(format!(
            "scope.aggregation not given: recorded as {}",
            pyjson::repr_str(AGGREGATION_AS_WRITTEN)
        ));
    }
    Ok((sc, notes))
}

fn hypotheses_example() -> Value {
    json!([{"id": "h_a...", "stance": "for"}, {"id": "h_b...", "stance": "against"}])
}

fn read_hypotheses(raw: Value) -> ShapeResult<Vec<Value>> {
    let raw = json_text(raw);
    if raw.is_null() {
        return Ok(vec![]);
    }
    let bad = || {
        Shape(format!(
            "hypotheses: give a list of {{id, stance}} links, e.g. {} (stance for or against, one per hypothesis)",
            example(&hypotheses_example())
        ))
    };
    let raw = match raw {
        Value::Object(o) if !o.is_empty() && o.keys().all(|k| id_match(k) == Some(Kind::Hypothesis)) => {
            Value::Array(o.into_iter().map(|(k, v)| json!({"id": k, "stance": v})).collect())
        }
        Value::Object(o) => Value::Array(vec![Value::Object(o)]),
        other => other,
    };
    let Value::Array(items) = raw else {
        return Err(bad());
    };
    let mut out = vec![];
    for item in items {
        let Value::Object(mut d) = item else {
            return Err(bad());
        };
        if d.contains_key("hypothesis") && !d.contains_key("id") {
            let v = d.shift_remove("hypothesis").unwrap();
            d.insert("id".into(), v);
        }
        let keys: BTreeSet<&str> = d.keys().map(String::as_str).collect();
        if keys != BTreeSet::from(["id", "stance"]) || !d["id"].is_string() {
            return Err(bad());
        }
        let Some(stance) = d["stance"].as_str().map(|s| strip(s).to_lowercase()) else {
            return Err(bad());
        };
        if stance != "for" && stance != "against" {
            return Err(bad());
        }
        out.push(json!({"id": strip(d["id"].as_str().unwrap()), "stance": stance}));
    }
    Ok(out)
}

// FindingIn validation (pydantic's messages) -------------------------------------------------

type Loc = Vec<String>;
type Issues = Vec<(Loc, String)>;

fn loc(parts: &[&str]) -> Loc {
    parts.iter().map(|s| s.to_string()).collect()
}

fn sub(base: &Loc, more: &[&str]) -> Loc {
    let mut l = base.clone();
    l.extend(more.iter().map(|s| s.to_string()));
    l
}

fn v_str(v: Option<&Value>, l: Loc, min1: bool, issues: &mut Issues) -> Option<String> {
    match v {
        None => {
            issues.push((l, "Field required".into()));
            None
        }
        Some(Value::String(s)) if min1 && s.is_empty() => {
            issues.push((l, "String should have at least 1 character".into()));
            None
        }
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            issues.push((l, "Input should be a valid string".into()));
            None
        }
    }
}

fn v_float(v: Option<&Value>, l: Loc, issues: &mut Issues) -> Option<f64> {
    let x = match v {
        None => {
            issues.push((l, "Field required".into()));
            return None;
        }
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => match tn_model::pytext::py_float(s) {
            Some(x) => Some(x),
            None => {
                issues.push((
                    l,
                    "Input should be a valid number, unable to parse string as a number".into(),
                ));
                return None;
            }
        },
        Some(_) => None,
    };
    match x {
        None => {
            issues.push((l, "Input should be a valid number".into()));
            None
        }
        Some(x) if !x.is_finite() => {
            issues.push((l, "Input should be a finite number".into()));
            None
        }
        Some(x) => Some(x),
    }
}

fn v_bool(v: Option<&Value>, l: Loc, default: bool, issues: &mut Issues) -> Option<bool> {
    match v {
        None => Some(default),
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(0.0) => Some(false),
            Some(1.0) => Some(true),
            _ => {
                issues.push((l, "Input should be a valid boolean, unable to interpret input".into()));
                None
            }
        },
        Some(Value::String(s)) => match s.to_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
            _ => {
                issues.push((l, "Input should be a valid boolean, unable to interpret input".into()));
                None
            }
        },
        Some(_) => {
            issues.push((l, "Input should be a valid boolean".into()));
            None
        }
    }
}

fn v_int(v: Option<&Value>, l: Loc, issues: &mut Issues) -> Option<i64> {
    match v.and_then(Value::as_i64) {
        Some(i) => Some(i),
        None => {
            issues.push((
                l,
                if v.is_none() {
                    "Field required"
                } else {
                    "Input should be a valid integer"
                }
                .into(),
            ));
            None
        }
    }
}

fn extras(o: &Map<String, Value>, allowed: &[&str], base: &Loc, issues: &mut Issues) {
    for k in o.keys() {
        if !allowed.contains(&k.as_str()) {
            issues.push((sub(base, &[k]), "Extra inputs are not permitted".into()));
        }
    }
}

fn v_span(v: &Value, l: Loc, issues: &mut Issues) -> Value {
    let Value::Object(o) = v else {
        issues.push((l, "Input should be a valid dictionary or instance of TimeSpan".into()));
        return Value::Null;
    };
    let before = issues.len();
    let a = v_int(o.get("start_ms"), sub(&l, &["start_ms"]), issues);
    let b = v_int(o.get("end_ms"), sub(&l, &["end_ms"]), issues);
    extras(o, &["start_ms", "end_ms"], &l, issues);
    if issues.len() > before {
        return Value::Null;
    }
    let (a, b) = (a.unwrap(), b.unwrap());
    if b <= a {
        issues.push((l, "Value error, end_ms must be after start_ms".into()));
        return Value::Null;
    }
    json!({"start_ms": a, "end_ms": b})
}

fn v_scope(sc: &Map<String, Value>, issues: &mut Issues) -> Value {
    let l = loc(&["scope"]);
    let source = v_str(sc.get("source"), sub(&l, &["source"]), true, issues);
    let selector = v_str(sc.get("selector"), sub(&l, &["selector"]), true, issues);
    let tr = match sc.get("time_range") {
        None => {
            issues.push((sub(&l, &["time_range"]), "Field required".into()));
            Value::Null
        }
        Some(v) => v_span(v, sub(&l, &["time_range"]), issues),
    };
    let step = v_str(sc.get("step"), sub(&l, &["step"]), false, issues);
    if let Some(s) = &step
        && !tn_model::time::parse_duration(s).is_ok_and(|d| d > 0)
    {
        issues.push((
            sub(&l, &["step"]),
            format!(
                "Value error, step must be a positive duration like 30s or 1m, got {}",
                pyjson::repr_str(s)
            ),
        ));
    }
    let aggregation = v_str(sc.get("aggregation"), sub(&l, &["aggregation"]), true, issues);
    let baseline = match sc.get("baseline_range") {
        None | Some(Value::Null) => Value::Null,
        Some(v) => v_span(v, sub(&l, &["baseline_range"]), issues),
    };
    json!({"source": source, "selector": selector, "time_range": tr, "step": step, "aggregation": aggregation,
           "baseline_range": baseline})
}

/// `(?<![a-z0-9])(?:p|q|pct)(?P<pct>\d+(?:\.\d+)?)(?![0-9])|(?<![a-z])(?P<median>median)(?![a-z])
/// (?!\s+absolute)|(?P<nth>\d+(?:\.\d+)?)(?:st|nd|rd|th)\s*percentile|quantile|percentile`
/// (IGNORECASE) searched: the group that matched first.
enum Pct {
    Digits(String),
    Median,
    Nth(String),
    Plain,
}

fn number_at(c: &[char], i: usize) -> Option<usize> {
    let mut j = i;
    while j < c.len() && c[j].is_ascii_digit() {
        j += 1;
    }
    if j == i {
        return None;
    }
    if j + 1 < c.len() && c[j] == '.' && c[j + 1].is_ascii_digit() {
        j += 1;
        while j < c.len() && c[j].is_ascii_digit() {
            j += 1;
        }
    }
    Some(j)
}

fn ci_at(c: &[char], i: usize, word: &str) -> Option<usize> {
    let w: Vec<char> = word.chars().collect();
    (i + w.len() <= c.len()
        && c[i..i + w.len()]
            .iter()
            .zip(&w)
            .all(|(a, b)| a.to_ascii_lowercase() == *b))
    .then_some(i + w.len())
}

fn percentile(name: &str) -> Option<Pct> {
    let c: Vec<char> = name.chars().collect();
    let alpha = |x: char| x.is_ascii_alphabetic();
    for i in 0..c.len() {
        // pct
        if i == 0 || !(c[i - 1].is_ascii_alphanumeric()) {
            for pre in ["p", "q", "pct"] {
                if let Some(j) = ci_at(&c, i, pre)
                    && let Some(e) = number_at(&c, j)
                {
                    return Some(Pct::Digits(c[j..e].iter().collect()));
                }
            }
        }
        // median
        if (i == 0 || !alpha(c[i - 1]))
            && let Some(j) = ci_at(&c, i, "median")
            && !c.get(j).is_some_and(|x| alpha(*x))
        {
            let mut k = j;
            while k < c.len() && tn_model::pytext::is_space(c[k]) {
                k += 1;
            }
            if !(k > j && ci_at(&c, k, "absolute").is_some()) {
                return Some(Pct::Median);
            }
        }
        // nth
        if let Some(e) = number_at(&c, i) {
            for suf in ["st", "nd", "rd", "th"] {
                if let Some(j) = ci_at(&c, e, suf) {
                    let mut k = j;
                    while k < c.len() && tn_model::pytext::is_space(c[k]) {
                        k += 1;
                    }
                    if ci_at(&c, k, "percentile").is_some() {
                        return Some(Pct::Nth(c[i..e].iter().collect()));
                    }
                }
            }
        }
        if ci_at(&c, i, "quantile").is_some() || ci_at(&c, i, "percentile").is_some() {
            return Some(Pct::Plain);
        }
    }
    None
}

fn statistic_model(
    value: f64,
    interval: Option<(f64, f64)>,
    exact: bool,
    unknown: bool,
    name: &str,
    params: &Map<String, Value>,
) -> Option<String> {
    let stated = interval.is_some() as i32 + exact as i32 + unknown as i32;
    if exact && interval.is_some() {
        return Some("contradictory: exact=true cannot be combined with an interval".into());
    }
    if stated > 1 {
        return Some("contradictory: uncertainty_unknown=true goes without interval and exact".into());
    }
    if exact && value.fract() != 0.0 {
        return Some("exact=true is only for integral quantities such as counts".into());
    }
    if stated == 0 {
        return Some(
            "no_uncertainty: a statistic states its uncertainty: an interval [lo, hi] (derive one: bootstrap, effective \
             n, bucket bounds, Wilson), exact=true for exact quantities such as counts, or uncertainty_unknown=true \
             when none can be derived (the finding then shows 'uncertainty unknown')"
                .into(),
        );
    }
    if let Some((lo, hi)) = interval
        && lo > hi
    {
        return Some("interval must be [lo, hi] with lo <= hi".into());
    }
    let pct = percentile(tn_model::pytext::strip(name))?;
    let q: Option<f64> = match pct {
        Pct::Digits(s) | Pct::Nth(s) => s.parse::<f64>().ok().map(|x| x / 100.0),
        Pct::Median => Some(0.5),
        Pct::Plain => params.get("q").and_then(|v| match v {
            Value::Bool(b) => Some(*b as i64 as f64),
            Value::Number(n) => n.as_f64(),
            _ => None,
        }),
    };
    let Some(q) = q.filter(|q| 0.0 < *q && *q < 1.0) else {
        return Some("a quantile statistic needs params.q in (0, 1), e.g. 0.95".into());
    };
    let n = match params.get("n") {
        Some(Value::Number(n)) if n.is_i64() => n.as_i64(),
        Some(Value::Number(n)) if n.as_f64().is_some_and(|x| x.fract() == 0.0 && x.is_finite()) => {
            n.as_f64().map(|x| x as i64)
        }
        _ => None,
    };
    let Some(n) = n else {
        return Some(
            "percentile_without_n: a percentile needs params.n, the number of observations behind it (e.g. \
             histogram_count over the same window)"
                .into(),
        );
    };
    let need = tn_model::exprkind::min_samples(q).unwrap_or(0);
    if n < need {
        return Some(format!(
            "percentile_not_meaningful: n={n} < {need} needed for q={}; report the count or the mean instead",
            pyjson::float_repr(q)
        ));
    }
    None
}

const SOURCES: [&str; 4] = ["common_cause", "special_cause", "measurement_system", "undetermined"];

fn v_evidence_item(it: &Value, i: usize, issues: &mut Issues) -> Value {
    let base = loc(&["evidence", &i.to_string()]);
    let Value::Object(o) = it else {
        issues.push((base, "Input should be a valid dictionary".into()));
        return Value::Null;
    };
    let kind = match o.get("kind") {
        None => {
            issues.push((base, "Unable to extract tag using discriminator 'kind'".into()));
            return Value::Null;
        }
        Some(k) => pyjson::py_str(k),
    };
    if !EVIDENCE_KINDS.contains(&kind.as_str()) {
        issues.push((
            base,
            format!(
                "Input tag '{kind}' found using 'kind' does not match any of the expected tags: 'panel', 'annotation', \
                 'statistic', 'claim', 'citation'"
            ),
        ));
        return Value::Null;
    }
    let l = sub(&base, &[&kind]);
    let before = issues.len();
    match kind.as_str() {
        "panel" | "annotation" => {
            let r = v_str(o.get(&kind), sub(&l, &[&kind]), false, issues);
            extras(o, &["kind", &kind], &l, issues);
            let mut m = Map::new();
            m.insert("kind".into(), json!(kind));
            m.insert(kind.clone(), json!(r));
            Value::Object(m)
        }
        "citation" => {
            let w = v_str(o.get("workspace_id"), sub(&l, &["workspace_id"]), false, issues);
            let id = v_str(o.get("id"), sub(&l, &["id"]), false, issues);
            if let Some(w) = &w
                && tn_model::ids::WorkspaceId::parse(w).is_err()
            {
                issues.push((
                    sub(&l, &["workspace_id"]),
                    format!("{} is not a workspace id (w_...)", pyjson::repr_str(w)),
                ));
            }
            if let Some(id) = &id
                && tn_model::ids::ObjRef::parse(id).is_err()
            {
                issues.push((
                    sub(&l, &["id"]),
                    format!("{} is not an object id", pyjson::repr_str(id)),
                ));
            }
            extras(o, &["kind", "workspace_id", "id"], &l, issues);
            json!({"kind": "citation", "workspace_id": w, "id": id})
        }
        "claim" => {
            let source = v_str(o.get("source"), sub(&l, &["source"]), true, issues);
            let metric = v_str(o.get("metric"), sub(&l, &["metric"]), true, issues);
            let field = v_str(o.get("field"), sub(&l, &["field"]), true, issues);
            let origins = match o.get("origins") {
                None => {
                    issues.push((sub(&l, &["origins"]), "Field required".into()));
                    Value::Null
                }
                Some(Value::Array(a)) => {
                    let n0 = issues.len();
                    let vals: Vec<Option<String>> = a
                        .iter()
                        .enumerate()
                        .map(|(j, x)| v_str(Some(x), sub(&l, &["origins", &j.to_string()]), false, issues))
                        .collect();
                    if issues.len() == n0 && a.len() < 2 {
                        issues.push((
                            sub(&l, &["origins"]),
                            format!("List should have at least 2 items after validation, not {}", a.len()),
                        ));
                    }
                    json!(vals)
                }
                Some(_) => {
                    issues.push((sub(&l, &["origins"]), "Input should be a valid list".into()));
                    Value::Null
                }
            };
            let note = match o.get("note") {
                None | Some(Value::Null) => Value::Null,
                Some(v) => json!(v_str(Some(v), sub(&l, &["note"]), false, issues)),
            };
            extras(o, &["kind", "source", "metric", "field", "origins", "note"], &l, issues);
            json!({"kind": "claim", "source": source, "metric": metric, "field": field, "origins": origins,
                   "note": note})
        }
        _ => {
            let dataset = v_str(o.get("dataset"), sub(&l, &["dataset"]), false, issues);
            let name = v_str(o.get("name"), sub(&l, &["name"]), true, issues);
            let value = v_float(o.get("value"), sub(&l, &["value"]), issues);
            let interval = match o.get("interval") {
                None | Some(Value::Null) => None,
                Some(Value::Array(a)) => {
                    let il = sub(&l, &["interval"]);
                    if a.len() > 2 {
                        issues.push((
                            il,
                            format!("Tuple should have at most 2 items after validation, not {}", a.len()),
                        ));
                        None
                    } else {
                        let lo = v_float(a.first(), sub(&il, &["0"]), issues);
                        let hi = v_float(a.get(1), sub(&il, &["1"]), issues);
                        lo.zip(hi)
                    }
                }
                Some(_) => {
                    issues.push((sub(&l, &["interval"]), "Input should be a valid tuple".into()));
                    None
                }
            };
            let exact = v_bool(o.get("exact"), sub(&l, &["exact"]), false, issues);
            let unknown = v_bool(
                o.get("uncertainty_unknown"),
                sub(&l, &["uncertainty_unknown"]),
                false,
                issues,
            );
            let method = v_str(o.get("method"), sub(&l, &["method"]), true, issues);
            let params = match o.get("params") {
                None => Map::new(),
                Some(Value::Object(p)) => p.clone(),
                Some(_) => {
                    issues.push((sub(&l, &["params"]), "Input should be a valid dictionary".into()));
                    Map::new()
                }
            };
            let source = match o.get("source") {
                None | Some(Value::Null) => Value::Null,
                Some(Value::String(s)) if SOURCES.contains(&s.as_str()) => json!(s),
                Some(_) => {
                    issues.push((
                        sub(&l, &["source"]),
                        "Input should be 'common_cause', 'special_cause', 'measurement_system' or 'undetermined'"
                            .into(),
                    ));
                    Value::Null
                }
            };
            extras(
                o,
                &[
                    "kind",
                    "dataset",
                    "name",
                    "value",
                    "interval",
                    "exact",
                    "uncertainty_unknown",
                    "method",
                    "params",
                    "source",
                ],
                &l,
                issues,
            );
            if issues.len() == before
                && let Some(why) = statistic_model(
                    value.unwrap(),
                    interval,
                    exact.unwrap(),
                    unknown.unwrap(),
                    name.as_deref().unwrap_or_default(),
                    &params,
                )
            {
                issues.push((l, format!("Value error, {why}")));
            }
            json!({"kind": "statistic", "dataset": dataset, "name": name, "value": value,
                   "interval": interval.map(|(a, b)| json!([a, b])), "exact": exact, "uncertainty_unknown": unknown,
                   "method": method, "params": params, "source": source})
        }
    }
}

/// `FindingIn.model_validate(payload)`: pydantic's dump, or its errors (loc, msg).
fn validate_finding(mut d: Map<String, Value>) -> std::result::Result<Value, Issues> {
    // _legacy_link (mode="before")
    let h = d.shift_remove("hypothesis").unwrap_or(Value::Null);
    let st = d.shift_remove("stance").unwrap_or(Value::Null);
    if h.is_null() != st.is_null() {
        return Err(vec![(
            vec![],
            "Value error, hypothesis and stance must be given together".into(),
        )]);
    }
    if !h.is_null() {
        let links = d
            .get("hypotheses")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        match links.iter().find(|x| x.get("id") == Some(&h)) {
            Some(same) => {
                if same.get("stance") != Some(&st) {
                    return Err(vec![(
                        vec![],
                        format!(
                            "Value error, hypothesis {} is given twice with different stances",
                            pyjson::py_str(&h)
                        ),
                    )]);
                }
            }
            None => {
                let mut l = vec![json!({"id": h, "stance": st})];
                l.extend(links);
                d.insert("hypotheses".into(), Value::Array(l));
            }
        }
    }
    let mut issues: Issues = vec![];
    let claim = v_str(d.get("claim"), loc(&["claim"]), true, &mut issues);
    let scope = match d.get("scope") {
        Some(Value::Object(sc)) => v_scope(sc, &mut issues),
        _ => Value::Null,
    };
    let evidence: Vec<Value> = d["evidence"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(i, it)| v_evidence_item(it, i, &mut issues))
        .collect();
    let mut hyps: Vec<(String, String)> = vec![];
    for (i, x) in d
        .get("hypotheses")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        let l = loc(&["hypotheses", &i.to_string()]);
        let id = v_str(x.get("id"), sub(&l, &["id"]), true, &mut issues);
        let stance = match x.get("stance").and_then(Value::as_str) {
            Some(s @ ("for" | "against")) => Some(s.to_string()),
            _ => {
                issues.push((sub(&l, &["stance"]), "Input should be 'for' or 'against'".into()));
                None
            }
        };
        if let (Some(a), Some(b)) = (id, stance) {
            hyps.push((a, b));
        }
    }
    if !issues.is_empty() {
        return Err(issues);
    }
    // _links (mode="after")
    let mut seen: Vec<(String, String)> = vec![];
    for (id, stance) in &hyps {
        match seen.iter().find(|(i, _)| i == id) {
            Some((_, s)) if s != stance => {
                return Err(vec![(
                    vec![],
                    format!("Value error, a finding cannot be both for and against {id}"),
                )]);
            }
            Some(_) => {}
            None => seen.push((id.clone(), stance.clone())),
        }
    }
    Ok(json!({
        "claim": claim,
        "scope": scope,
        "evidence": evidence,
        "caveats": d.get("caveats").cloned().unwrap_or(json!([])),
        "hypotheses": seen.iter().map(|(i, s)| json!({"id": i, "stance": s})).collect::<Vec<_>>(),
        "answers_panel": d.get("answers_panel").cloned().unwrap_or(Value::Null),
        "scope_note": d.get("scope_note").cloned().unwrap_or(Value::Null),
    }))
}

/// `explain`: pydantic errors of FindingIn, each with a minimal valid example for its field.
fn explain(issues: &Issues, evidence: &[Value]) -> String {
    let sx = scope_example();
    let mut parts = vec![];
    for (l, msg) in issues {
        let mut path = if l.is_empty() {
            "<root>".to_string()
        } else {
            l.join(".")
        };
        let mut hint = String::new();
        if l.first().map(String::as_str) == Some("evidence") && l.len() > 1 && l[1].chars().all(|c| c.is_ascii_digit())
        {
            let i: usize = l[1].parse().unwrap_or(usize::MAX);
            let mut kind = l.get(2).filter(|k| EVIDENCE_KINDS.contains(&k.as_str())).cloned();
            let from_loc = kind.is_some();
            if kind.is_none()
                && let Some(e) = evidence.get(i)
            {
                kind = e
                    .get("kind")
                    .and_then(Value::as_str)
                    .filter(|k| EVIDENCE_KINDS.contains(k))
                    .map(String::from);
            }
            if kind.is_some() && l.len() > 2 {
                let mut p = vec![l[0].clone(), l[1].clone()];
                p.extend(l[3..].iter().cloned());
                path = p.join(".");
            }
            let _ = from_loc;
            hint = match kind.as_deref() {
                Some("statistic") if l.len() > 3 && l[3..] == ["method".to_string()] => format!(
                    "name the op that computed it (pass the op's evidence statistic as returned), e.g. {}",
                    ex("statistic")
                ),
                Some(k) => format!("e.g. {}", ex(k)),
                None => format!(
                    "kinds are panel, annotation, statistic, claim, citation: e.g. {} or {}",
                    ex("panel"),
                    ex("statistic")
                ),
            };
        } else if l.first().map(String::as_str) == Some("scope") {
            let field = l.get(1).map(String::as_str);
            match field {
                Some(f @ ("time_range" | "baseline_range")) => {
                    let pre = if f == "time_range" { "" } else { "baseline_" };
                    path = format!("scope.{pre}start/{pre}end");
                    hint = format!(
                        "e.g. \"{pre}start\": \"{}\", \"{pre}end\": \"{}\"",
                        sx["start"].as_str().unwrap_or_default(),
                        sx["end"].as_str().unwrap_or_default()
                    );
                }
                Some(f) if sx.get(f).is_some() => hint = format!("e.g. \"{f}\": {}", example(&sx[f])),
                _ => hint = format!("e.g. {}", example(&sx)),
            }
        } else if matches!(l.first().map(String::as_str), Some("stance") | Some("hypotheses")) || msg.contains("stance")
        {
            hint = format!("e.g. hypotheses={}", example(&hypotheses_example()));
        }
        parts.push(if hint.is_empty() {
            format!("{path}: {msg}")
        } else {
            format!("{path}: {msg} ({hint})")
        });
    }
    parts.join("; ")
}

fn to_ms(app: &App, v: &Value) -> Result<Value, AppError> {
    Ok(match v {
        Value::Null => Value::Null,
        other => json!(parse_time(&pyjson::py_str(other), app.now_ms())?),
    })
}

/// `finding_in`: the arguments as a validated FindingIn, and how short forms were read.
fn finding_in(app: &App, ctx: &Ctx, a: FindingCreate) -> Result<(Value, Vec<String>), Fail> {
    let flat = vec![
        ("source", json!(a.source)),
        ("selector", json!(a.selector)),
        ("start", a.start.as_ref().map_or(Value::Null, TextOrInt::value)),
        ("end", a.end.as_ref().map_or(Value::Null, TextOrInt::value)),
        ("step", json!(a.step)),
        ("aggregation", json!(a.aggregation)),
        (
            "range",
            a.range
                .as_ref()
                .map_or(Value::Null, |r| Value::Array(r.iter().map(TextOrInt::value).collect())),
        ),
    ];
    let scope = match a.scope {
        None => Value::Null,
        Some(ObjOrText::Object(m)) => Value::Object(m),
        Some(ObjOrText::Text(s)) => Value::String(s),
    };
    let (mut sc, sc_notes) = read_scope(scope, flat)?;
    let (evidence, ev_notes) = read_evidence(items_value(a.evidence), ctx)?;
    let start = sc.shift_remove("start").unwrap_or(Value::Null);
    let end = sc.shift_remove("end").unwrap_or(Value::Null);
    let bs = sc.shift_remove("baseline_start").unwrap_or(Value::Null);
    let be = sc.shift_remove("baseline_end").unwrap_or(Value::Null);
    sc.insert(
        "time_range".into(),
        json!({"start_ms": to_ms(app, &start)?, "end_ms": to_ms(app, &end)?}),
    );
    if !bs.is_null() || !be.is_null() {
        sc.insert(
            "baseline_range".into(),
            json!({"start_ms": to_ms(app, &bs)?, "end_ms": to_ms(app, &be)?}),
        );
    }
    let hyps = read_hypotheses(a.hypotheses.map(items_value).unwrap_or(Value::Null))?;
    let stance = a.stance.map(|s| strip(&s).to_lowercase());
    let mut payload = Map::new();
    payload.insert("claim".into(), json!(a.claim));
    payload.insert("caveats".into(), json!(a.caveats.unwrap_or_default()));
    payload.insert("hypothesis".into(), json!(a.hypothesis));
    payload.insert("stance".into(), json!(stance));
    payload.insert("answers_panel".into(), json!(a.answers_panel));
    payload.insert("scope_note".into(), json!(a.scope_note));
    payload.insert("hypotheses".into(), Value::Array(hyps));
    payload.insert("scope".into(), Value::Object(sc));
    payload.insert("evidence".into(), Value::Array(evidence.clone()));
    let data = validate_finding(payload).map_err(|issues| Fail::Shape(explain(&issues, &evidence)))?;
    let mut notes = sc_notes;
    notes.extend(ev_notes);
    Ok((data, notes))
}

/// `_finding_result`: what the server derived for the recorded finding.
fn finding_result(app: &App, wid: &str, f: &Value) -> Value {
    let id = pyjson::py_str(&f["id"]);
    let mut out = json!({"finding": id, "url": app.link(wid, &id)});
    if f["hypotheses"].as_array().is_some_and(|a| !a.is_empty()) {
        out["hypotheses"] = f["hypotheses"].clone();
    }
    if f["evidence_flags"].as_array().is_some_and(|a| !a.is_empty()) {
        out["uncertainty"] = f["evidence_flags"].clone();
    }
    if !f["scope_check"].is_null() {
        out["scope"] = f["scope_check"].clone();
    }
    let sources = tn_app::findings::sources(f);
    if !sources.is_empty() {
        out["sources"] = json!(sources);
    }
    if f["source_flags"].as_array().is_some_and(|a| !a.is_empty()) {
        out["source_flags"] = f["source_flags"].clone();
    }
    out
}

fn finding_create(app: &App, cx: &Cx, a: FindingCreate) -> Result<Value, AppError> {
    let wid = cx.wid().to_string();
    let ctx = Ctx { app, wid: wid.clone() };
    let (data, read_as) = match finding_in(app, &ctx, a) {
        Ok(x) => x,
        Err(Fail::Shape(m)) => return Err(AppError::tool(format!("invalid arguments: {m}"))),
        Err(Fail::App(e)) => return Err(e),
    };
    let f = app.finding_create(&wid, data, "claude")?;
    let mut out = finding_result(app, &wid, &f);
    let (citable, cite) = app.finding_citable(cx.wid(), &f)?;
    if !citable.is_empty() {
        out["citable_statistics"] = json!(citable);
        out["cite"] = json!(cite);
    }
    let hyps = app.ws(&wid, tn_app::objects::hypotheses)?;
    if let Some(h) = tn_app::findings::cause_hint(&f, &hyps) {
        out["hint"] = json!(h);
    }
    if !read_as.is_empty() {
        out["read_as"] = json!(read_as);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_read_like_python() {
        assert!(matches!(percentile("p95"), Some(Pct::Digits(s)) if s == "95"));
        assert!(matches!(percentile("pct99.9"), Some(Pct::Digits(s)) if s == "99.9"));
        assert!(matches!(percentile("latency_p50"), Some(Pct::Digits(s)) if s == "50"));
        assert!(percentile("http2xx").is_none());
        assert!(matches!(percentile("median"), Some(Pct::Median)));
        assert!(percentile("median absolute deviation").is_none());
        assert!(matches!(percentile("95th percentile"), Some(Pct::Nth(s)) if s == "95"));
        assert!(matches!(percentile("a quantile"), Some(Pct::Plain)));
        assert!(percentile("mean").is_none());
    }

    // the FindingIn / StatisticRef rules (was tests/unit/test_models.py; mtew) ------------------

    fn scope() -> Value {
        json!({"source": "default", "selector": "checkout_latency{service=\"checkout\"}",
               "time_range": {"start_ms": 1_000, "end_ms": 61_000}, "step": "30s", "aggregation": "avg"})
    }

    fn finding(extra: Value) -> Map<String, Value> {
        let mut d = json!({"claim": "p99 doubled", "scope": scope(),
                           "evidence": [{"kind": "panel", "panel": "p1"}]});
        for (k, v) in extra.as_object().unwrap() {
            if v.is_null() {
                d.as_object_mut().unwrap().remove(k);
            } else {
                d[k] = v.clone();
            }
        }
        d.as_object().unwrap().clone()
    }

    fn issues(d: Map<String, Value>) -> String {
        match validate_finding(d) {
            Ok(v) => panic!("accepted: {v}"),
            Err(is) => is
                .iter()
                .map(|(l, m)| format!("{}: {m}", l.join(".")))
                .collect::<Vec<_>>()
                .join("; "),
        }
    }

    fn stat(extra: Value) -> Map<String, Value> {
        let mut st = json!({"kind": "statistic", "dataset": "d1", "name": "x", "value": 1.5, "method": "m"});
        for (k, v) in extra.as_object().unwrap() {
            st[k] = v.clone();
        }
        finding(json!({"evidence": [st]}))
    }

    #[test]
    fn a_citation_names_a_workspace_and_an_object() {
        let ok = json!({"kind": "citation", "workspace_id": "w_06hbs6cbk9phr8y3", "id": "f_06hbs6cbk9phr8y3"});
        let v = validate_finding(finding(json!({"evidence": [ok]}))).unwrap();
        assert_eq!(v["evidence"][0]["workspace_id"], json!("w_06hbs6cbk9phr8y3"));
        let bad = json!({"kind": "citation", "workspace_id": "p_06hbs6cbk9phr8y3", "id": "x"});
        let m = issues(finding(json!({"evidence": [bad]})));
        assert!(
            m.contains("not a workspace id") && m.contains("not an object id"),
            "{m}"
        );
        let extra = json!({"kind": "citation", "workspace_id": "w_06hbs6cbk9phr8y3", "id": "f_06hbs6cbk9phr8y3",
                           "panel": "p_06hbs6cbk9phr8y3"});
        assert!(issues(finding(json!({"evidence": [extra]}))).contains("panel"));
    }

    #[test]
    fn a_scope_needs_every_field() {
        // unknown fields, an empty range and a bad step are refused where the arguments are read
        // (tests/workspace_tools.rs)
        validate_finding(finding(json!({}))).unwrap();
        for key in ["source", "selector", "time_range", "step", "aggregation"] {
            let mut sc = scope();
            sc.as_object_mut().unwrap().remove(key);
            let m = issues(finding(json!({"scope": sc})));
            assert!(m.contains(key), "{key}: {m}");
        }
        let mut sc = scope();
        sc["step"] = json!("soon");
        assert!(issues(finding(json!({"scope": sc}))).contains("duration"));
    }

    #[test]
    fn a_hypothesis_link_needs_its_stance() {
        let m = issues(finding(json!({"hypothesis": "h1"})));
        assert!(m.contains("stance"), "{m}");
        validate_finding(finding(json!({"hypothesis": "h1", "stance": "for"}))).unwrap();
        let m = issues(finding(json!({"hypothesis": "h1", "stance": "for",
                                       "hypotheses": [{"id": "h1", "stance": "against"}]})));
        assert!(m.contains("different stances"), "{m}");
    }

    #[test]
    fn a_statistic_states_its_uncertainty() {
        let m = issues(stat(json!({})));
        assert!(m.contains("derive one"), "{m}");
        validate_finding(stat(json!({"interval": [1.0, 2.0]}))).unwrap();
        validate_finding(stat(json!({"value": 42, "exact": true}))).unwrap();
        issues(stat(json!({"interval": [2, 1]})));
        // exact
        let m = issues(stat(json!({"value": 3, "exact": true, "interval": [3, 3]})));
        assert!(m.contains("contradictory"), "{m}");
        let m = issues(stat(json!({"value": 2.5, "exact": true})));
        assert!(m.contains("integral"), "{m}");
        validate_finding(stat(json!({"value": 3.0, "exact": true}))).unwrap();
        // unknown: stated, never mixed with an interval or exact (spec 5.3)
        validate_finding(stat(json!({"uncertainty_unknown": true}))).unwrap();
        for mixed in [
            json!({"uncertainty_unknown": true, "interval": [1, 2]}),
            json!({"value": 2, "uncertainty_unknown": true, "exact": true}),
        ] {
            let m = issues(stat(mixed));
            assert!(m.contains("uncertainty_unknown=true goes without"), "{m}");
        }
    }

    #[test]
    fn non_finite_numbers_are_refused() {
        for bad in ["NaN", "Infinity", "-Infinity"] {
            let f: f64 = bad.parse().unwrap_or(f64::NAN);
            let v = serde_json::Number::from_f64(f).map(Value::Number);
            // serde_json cannot hold a non-finite number: the wire sends them as the strings
            // Python's json writes, which the float fields read and refuse
            let bad_value = v.unwrap_or(json!(bad));
            issues(stat(json!({"value": bad_value, "interval": [0, 1]})));
            issues(stat(json!({"value": 1, "interval": [0, bad_value]})));
            issues(stat(json!({"value": 1, "interval": [bad_value, 2]})));
        }
    }

    fn pct(extra: Value) -> Result<Value, String> {
        let mut st = json!({"kind": "statistic", "dataset": "d1", "name": "p95", "value": 0.7,
                            "interval": [0.6, 0.8], "method": "histogram_quantile"});
        for (k, v) in extra.as_object().unwrap() {
            st[k] = v.clone();
        }
        validate_finding(finding(json!({"evidence": [st]})))
            .map_err(|is| is.iter().map(|(_, m)| m.clone()).collect::<Vec<_>>().join("; "))
    }

    #[test]
    fn a_percentile_statistic_carries_a_meaningful_n() {
        assert!(pct(json!({})).unwrap_err().contains("percentile_without_n"));
        assert!(
            pct(json!({"params": {"n": 13}}))
                .unwrap_err()
                .contains("percentile_not_meaningful")
        );
        assert_eq!(
            pct(json!({"params": {"n": 2328}})).unwrap()["evidence"][0]["params"]["n"],
            json!(2328)
        );
        // q from the name or params
        let m = pct(json!({"name": "p99.9", "params": {"n": 2000}})).unwrap_err();
        assert!(m.contains("percentile_not_meaningful"), "needs 10000: {m}");
        assert!(
            pct(json!({"name": "quantile", "params": {"n": 5000}}))
                .unwrap_err()
                .contains("params.q")
        );
        pct(json!({"name": "quantile", "params": {"n": 5000, "q": 0.99}})).unwrap();
        pct(json!({"name": "mean_latency", "params": {}})).unwrap();
        for name in [
            "p95_latency",
            "latency_p99",
            "median_age",
            "95th percentile",
            "q99",
            "pct99",
            "quantiles",
        ] {
            let m = pct(json!({"name": name})).unwrap_err();
            assert!(
                m.contains("percentile_without_n") || m.contains("params.q"),
                "{name}: {m}"
            );
        }
        pct(json!({"params": {"n": 5000.0}})).unwrap();
        pct(json!({"name": "median absolute deviation", "params": {}})).unwrap();
    }
}
