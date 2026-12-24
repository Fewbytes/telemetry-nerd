//! Relations (typed edges) and model bindings (role-based) between metrics or datasets (port of
//! `catalog/relations.py`). Both are claims per origin, like catalog fields: the highest-ranked
//! origin decides, and a claim may be a retraction.

use std::cmp::Ordering;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::models::origin_rank;
use crate::pyx::{dumps_sorted, py_repr, repr_list, repr_sorted, repr_str};
use crate::{CatalogError, Result};

pub const RELATION_KINDS: [&str; 7] = [
    "derived_from",
    "part_of",
    "same_quantity",
    "upstream_of",
    "bounded_by",
    "threshold_by",
    "correlated",
];
/// endpoint order carries no meaning, so (a, b) and (b, a) are one edge
pub const SYMMETRIC: [&str; 2] = ["same_quantity", "correlated"];
/// empirical association is evidence, never truth
pub const CORRELATED_MAX_CONFIDENCE: f64 = 0.7;

pub const BINDING_ROLES: [(&str, [&str; 3]); 3] = [
    ("littles_law", ["arrival_rate", "latency", "concurrency"]),
    ("RED", ["rate", "errors", "duration"]),
    ("USE", ["utilization", "saturation", "errors"]),
];

pub fn binding_roles(kind: &str) -> Option<&'static [&'static str; 3]> {
    BINDING_ROLES.iter().find(|(k, _)| *k == kind).map(|(_, r)| r)
}

static LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());
static SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-zA-Z0-9_]+").unwrap());

/// Instrumentation to recommend when a binding role has no signal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Suggestion {
    /// may contain {key}
    pub name: &'static str,
    pub r#type: &'static str,
    pub labels: &'static [&'static str],
    pub why: &'static str,
}

impl Suggestion {
    pub fn metric_name(&self, key: &str) -> String {
        self.name.replace("{key}", &metric_slug(key))
    }
}

const SR: &[&str] = &["service", "route"];
const INST: &[&str] = &["instance"];

pub const SUGGESTIONS: [((&str, &str), Suggestion); 9] = [
    (
        ("littles_law", "arrival_rate"),
        Suggestion {
            name: "{key}_requests_total",
            r#type: "counter",
            labels: SR,
            why: "arrivals per second λ",
        },
    ),
    (
        ("littles_law", "latency"),
        Suggestion {
            name: "{key}_request_duration_seconds",
            r#type: "histogram",
            labels: SR,
            why: "time in system W",
        },
    ),
    (
        ("littles_law", "concurrency"),
        Suggestion {
            name: "{key}_active_requests",
            r#type: "gauge",
            labels: SR,
            why: "requests in flight L",
        },
    ),
    (
        ("RED", "rate"),
        Suggestion {
            name: "{key}_requests_total",
            r#type: "counter",
            labels: SR,
            why: "request rate",
        },
    ),
    (
        ("RED", "errors"),
        Suggestion {
            name: "{key}_request_errors_total",
            r#type: "counter",
            labels: SR,
            why: "failed requests",
        },
    ),
    (
        ("RED", "duration"),
        Suggestion {
            name: "{key}_request_duration_seconds",
            r#type: "histogram",
            labels: SR,
            why: "latency distribution",
        },
    ),
    (
        ("USE", "utilization"),
        Suggestion {
            name: "{key}_utilization_ratio",
            r#type: "gauge",
            labels: INST,
            why: "fraction of capacity in use",
        },
    ),
    (
        ("USE", "saturation"),
        Suggestion {
            name: "{key}_queue_depth",
            r#type: "gauge",
            labels: INST,
            why: "work waiting for the resource",
        },
    ),
    (
        ("USE", "errors"),
        Suggestion {
            name: "{key}_errors_total",
            r#type: "counter",
            labels: INST,
            why: "resource errors",
        },
    ),
];

pub fn suggestion(kind: &str, role: &str) -> Option<&'static Suggestion> {
    SUGGESTIONS
        .iter()
        .find(|((k, r), _)| *k == kind && *r == role)
        .map(|(_, s)| s)
}

pub fn metric_slug(key: &str) -> String {
    let s = SLUG.replace_all(key, "_");
    let s = s.trim_matches('_').to_lowercase();
    if s.is_empty() { "service".into() } else { s }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RelationClaim {
    pub level: String,
    pub source: String,
    pub subject: String,
    pub kind: String,
    pub object: String,
    pub origin: String,
    pub confidence: f64,
    pub retracted: bool,
    pub params: Map<String, Value>,
    pub basis: Option<String>,
    pub ts_ms: i64,
}

impl RelationClaim {
    /// `model_dump()`.
    pub fn to_json(&self) -> Value {
        json!({
            "level": self.level, "source": self.source, "subject": self.subject, "kind": self.kind,
            "object": self.object, "origin": self.origin, "confidence": self.confidence,
            "retracted": self.retracted, "params": self.params, "basis": self.basis, "ts_ms": self.ts_ms,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BindingClaim {
    pub level: String,
    pub source: String,
    pub kind: String,
    pub key: String,
    pub origin: String,
    pub confidence: f64,
    pub retracted: bool,
    /// every role of the kind, in the order given; None = no signal (raises a Gap)
    pub roles: Vec<(String, Option<String>)>,
    pub join_on: Vec<String>,
    pub basis: Option<String>,
    pub ts_ms: i64,
}

impl BindingClaim {
    pub fn roles_json(&self) -> Value {
        Value::Object(self.roles.iter().map(|(r, m)| (r.clone(), json!(m))).collect())
    }

    pub fn role(&self, role: &str) -> Option<&str> {
        self.roles
            .iter()
            .find(|(r, _)| r == role)
            .and_then(|(_, m)| m.as_deref())
    }

    /// `model_dump()`.
    pub fn to_json(&self) -> Value {
        json!({
            "level": self.level, "source": self.source, "kind": self.kind, "key": self.key,
            "origin": self.origin, "confidence": self.confidence, "retracted": self.retracted,
            "roles": self.roles_json(), "join_on": self.join_on, "basis": self.basis, "ts_ms": self.ts_ms,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedRelation {
    pub subject: String,
    pub kind: String,
    pub object: String,
    pub winner: RelationClaim,
    /// a lower-ranked claim disagrees (asserts what the winner retracts, or the reverse)
    pub contested: bool,
    pub claims: Vec<RelationClaim>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedBinding {
    pub kind: String,
    pub key: String,
    pub winner: BindingClaim,
    pub contested: bool,
    pub claims: Vec<BindingClaim>,
}

/// What `winner` ranks by: origin, confidence, recency, then the claim's sorted JSON.
pub trait Ranked {
    fn origin(&self) -> &str;
    fn confidence(&self) -> f64;
    fn ts_ms(&self) -> i64;
    fn dump(&self) -> Value;
}

impl Ranked for RelationClaim {
    fn origin(&self) -> &str {
        &self.origin
    }
    fn confidence(&self) -> f64 {
        self.confidence
    }
    fn ts_ms(&self) -> i64 {
        self.ts_ms
    }
    fn dump(&self) -> Value {
        self.to_json()
    }
}

impl Ranked for BindingClaim {
    fn origin(&self) -> &str {
        &self.origin
    }
    fn confidence(&self) -> f64 {
        self.confidence
    }
    fn ts_ms(&self) -> i64 {
        self.ts_ms
    }
    fn dump(&self) -> Value {
        self.to_json()
    }
}

fn rank_cmp<C: Ranked>(a: &C, b: &C) -> Ordering {
    let r = |c: &C| origin_rank(c.origin()).unwrap_or(-1);
    r(a).cmp(&r(b))
        .then(a.confidence().partial_cmp(&b.confidence()).unwrap_or(Ordering::Equal))
        .then(a.ts_ms().cmp(&b.ts_ms()))
        .then_with(|| dumps_sorted(&a.dump()).cmp(&dumps_sorted(&b.dump())))
}

/// Highest origin rank, then confidence, then recency; fully order-independent.
pub fn winner<C: Ranked>(claims: &[C]) -> Option<&C> {
    let mut best: Option<&C> = None;
    for c in claims {
        if best.is_none_or(|b| rank_cmp(c, b) == Ordering::Greater) {
            best = Some(c);
        }
    }
    best
}

pub fn canonical_ends(kind: &str, subject: &str, obj: &str) -> (String, String) {
    if SYMMETRIC.contains(&kind) {
        let (a, b) = if subject <= obj { (subject, obj) } else { (obj, subject) };
        (a.into(), b.into())
    } else {
        (subject.into(), obj.into())
    }
}

/// kinds whose target is drawn on the subject's chart
pub const BOUND_KINDS: [&str; 2] = ["bounded_by", "threshold_by"];
pub const TONES: [&str; 3] = ["bad", "warn", "info"];
const BOUND_PARAMS: [&str; 7] = [
    "join_on",
    "matchers",
    "applies_to",
    "zero_is_unlimited",
    "expr",
    "tone",
    "label",
];

fn label_ok(s: &str) -> bool {
    LABEL.is_match(s)
}

/// Optional params of bounded_by / threshold_by: how the target lines up with the subject.
pub fn validate_bound_params(kind: &str, params: &Map<String, Value>) -> Result<()> {
    let unknown: Vec<&String> = params.keys().filter(|k| !BOUND_PARAMS.contains(&k.as_str())).collect();
    if !unknown.is_empty() {
        return Err(CatalogError::invalid(format!(
            "{kind} params not understood: {}",
            repr_sorted(unknown)
        )));
    }
    if let Some(j) = params.get("join_on") {
        let ok = j
            .as_array()
            .is_some_and(|a| !a.is_empty() && a.iter().all(|x| x.as_str().is_some_and(label_ok)));
        if !ok {
            return Err(CatalogError::invalid("join_on must be a non-empty list of label names"));
        }
    }
    if let Some(m) = params.get("matchers") {
        let ok = m
            .as_object()
            .is_some_and(|o| !o.is_empty() && o.iter().all(|(k, v)| label_ok(k) && v.is_string()));
        if !ok {
            return Err(CatalogError::invalid("matchers must map label names to string values"));
        }
    }
    if let Some(a) = params.get("applies_to")
        && !matches!(a.as_str(), Some("level" | "rate"))
    {
        return Err(CatalogError::invalid("applies_to must be 'level' or 'rate'"));
    }
    if params.get("zero_is_unlimited").is_some_and(|z| !z.is_boolean()) {
        return Err(CatalogError::invalid("zero_is_unlimited must be true or false"));
    }
    if let Some(e) = params.get("expr")
        && !e.as_str().is_some_and(|s| {
            let n = s.trim().chars().count();
            n > 0 && n <= 300
        })
    {
        return Err(CatalogError::invalid(
            "expr must be a non-empty string of at most 300 characters",
        ));
    }
    if let Some(t) = params.get("tone") {
        if kind != "threshold_by" {
            return Err(CatalogError::invalid("tone only applies to threshold_by"));
        }
        if !t.as_str().is_some_and(|s| TONES.contains(&s)) {
            return Err(CatalogError::invalid(format!(
                "tone must be one of {}",
                repr_list(&TONES)
            )));
        }
    }
    if let Some(l) = params.get("label")
        && !l.as_str().is_some_and(|s| {
            let n = s.chars().count();
            n > 0 && n <= 80
        })
    {
        return Err(CatalogError::invalid("label must be a short non-empty string"));
    }
    Ok(())
}

pub fn validate_relation(kind: &str, subject: &str, obj: &str, params: &Map<String, Value>) -> Result<()> {
    if !RELATION_KINDS.contains(&kind) {
        return Err(CatalogError::invalid(format!(
            "unknown relation kind {}; expected one of {}",
            repr_str(kind),
            repr_sorted(RELATION_KINDS)
        )));
    }
    if subject == obj {
        return Err(CatalogError::invalid("a relation needs two different endpoints"));
    }
    if kind == "correlated" {
        let coef = params.get("coefficient");
        let ok = match coef {
            Some(Value::Number(n)) => n.as_f64().is_some_and(|c| (-1.0..=1.0).contains(&c)),
            Some(Value::Bool(_)) => true, // Python: bool is an int (True == 1)
            _ => false,
        };
        if !ok {
            return Err(CatalogError::invalid("correlated needs params.coefficient in [-1, 1]"));
        }
        if !params.get("lag_ms").is_some_and(|l| l.is_i64() || l.is_u64()) {
            return Err(CatalogError::invalid("correlated needs integer params.lag_ms"));
        }
        if !params
            .get("scope")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return Err(CatalogError::invalid(
                "correlated needs params.scope: where/when the association was measured",
            ));
        }
    } else if BOUND_KINDS.contains(&kind) {
        validate_bound_params(kind, params)?;
    } else if !params.is_empty() {
        return Err(CatalogError::invalid(format!(
            "{kind} takes no params, got {}",
            repr_sorted(params.keys())
        )));
    }
    Ok(())
}

pub fn validate_binding(kind: &str, roles: &[(String, Option<String>)], join_on: &[String]) -> Result<()> {
    let Some(expected) = binding_roles(kind) else {
        return Err(CatalogError::invalid(format!(
            "unknown binding kind {}; expected one of {}",
            repr_str(kind),
            repr_sorted(BINDING_ROLES.iter().map(|(k, _)| *k))
        )));
    };
    let mut got: Vec<&str> = roles.iter().map(|(r, _)| r.as_str()).collect();
    got.sort();
    got.dedup();
    let mut want: Vec<&str> = expected.to_vec();
    want.sort();
    if got != want {
        return Err(CatalogError::invalid(format!(
            "{kind} needs exactly the roles {} (null for a missing signal), got {}",
            repr_sorted(want),
            repr_sorted(roles.iter().map(|(r, _)| r.as_str()))
        )));
    }
    let bad: Vec<&String> = join_on.iter().filter(|l| !label_ok(l)).collect();
    if !bad.is_empty() {
        return Err(CatalogError::invalid(format!(
            "join_on has invalid label names: {}",
            repr_list(&bad)
        )));
    }
    Ok(())
}

/// `repr` of a params value in a message (used by callers that echo params).
pub fn params_repr(v: &Value) -> String {
    py_repr(v)
}
