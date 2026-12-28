//! The session retrospective (port of `core/retro_ops.py`, `retro/models.py`, `retro/guard.py`
//! and `retro/store.py`): Claude proposes scoped lessons (and catalog updates, `catalog.rs`), the
//! user decides; approved lessons surface only where their scope matches.
//!
//! Lessons and catalog proposals are global rows of workspace.db (`lessons`,
//! `catalog_proposals`: id, workspace, data), `data` being the object as the Python model dumps
//! it, so a Python-written database reads identically. Every method is synchronous.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tn_catalog::models::{Claim, validate_value};
use tn_catalog::pyx::{py_eq, repr_list, repr_str};
use tn_catalog::store;
use tn_model::claim_scope::{Matcher, leaf_matchers, read_expr};

use crate::app::App;
use crate::error::{AppError, Result};
use crate::events::Tx;
use crate::{objects, panels};

pub const DEFAULT_EXPIRY_MS: i64 = 180 * 86_400_000;
pub const MAX_EXPIRY_MS: i64 = 2 * 365 * 86_400_000;
pub const MAX_LESSON_TEXT: usize = 500;

/// `entity_ops.KIND_LABELS["service"]`: labels whose value names a service.
const SERVICE_LABELS: [&str; 9] = [
    "service_name",
    "service",
    "app",
    "app_kubernetes_io_name",
    "k8s_deployment_name",
    "k8s_statefulset_name",
    "k8s_daemonset_name",
    "container",
    "job",
];
/// the other kinds of `KIND_LABELS` (instance, namespace, node)
const OTHER_KIND_LABELS: [&str; 15] = [
    "service_instance_id",
    "instance",
    "k8s_pod_name",
    "pod",
    "host_name",
    "host",
    "service_namespace",
    "k8s_namespace_name",
    "namespace",
    "k8s_node_name",
    "node",
    "nodename",
    "host_name",
    "host",
    "namespace",
];
/// `evidence_discipline.ENTITY_LABELS`
const ENTITY_LABELS: [&str; 20] = [
    "service_name",
    "service",
    "job",
    "app",
    "application",
    "namespace",
    "deployment",
    "statefulset",
    "daemonset",
    "pod",
    "container",
    "instance",
    "host",
    "hostname",
    "node",
    "cluster",
    "k8s_deployment_name",
    "k8s_pod_name",
    "k8s_namespace_name",
    "service_namespace",
];

fn is_service_label(l: &str) -> bool {
    SERVICE_LABELS.contains(&l)
}

/// labels a lesson scope may pin through `labels` (a service goes through `service`)
static SCOPE_LABELS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    ENTITY_LABELS
        .iter()
        .chain(SERVICE_LABELS.iter())
        .chain(OTHER_KIND_LABELS.iter())
        .copied()
        .filter(|l| !is_service_label(l))
        .collect()
});

fn is_entity_label(l: &str) -> bool {
    is_service_label(l) || SCOPE_LABELS.contains(l)
}

static LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").expect("regex"));
static DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").expect("regex"));

// models ---------------------------------------------------------------------------------

/// Where a lesson applies: one source, optionally one service, one metric family and entity
/// labels (`LessonScope`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Scope {
    pub source: String,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub metric_family: Option<String>,
    #[serde(default)]
    pub labels: Map<String, Value>,
}

impl Scope {
    /// `LessonScope.model_validate(raw)`; Err: pydantic's issues as `loc: msg` strings.
    pub fn validate(raw: &Value) -> std::result::Result<Scope, Vec<String>> {
        let Some(o) = raw.as_object() else {
            return Err(vec![
                "<root>: Input should be a valid dictionary or instance of LessonScope".into(),
            ]);
        };
        let mut issues = Vec::new();
        let source = match o.get("source") {
            None => {
                issues.push("source: Field required".to_string());
                None
            }
            Some(Value::String(s)) if s.is_empty() => {
                issues.push("source: String should have at least 1 character".into());
                None
            }
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => {
                issues.push("source: Input should be a valid string".into());
                None
            }
        };
        let mut opt = |key: &str| -> Option<String> {
            match o.get(key) {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s.trim().is_empty() => {
                    issues.push(format!("{key}: Value error, must not be blank (leave it out instead)"));
                    None
                }
                Some(Value::String(s)) => Some(s.trim().to_string()),
                Some(_) => {
                    issues.push(format!("{key}: Input should be a valid string"));
                    None
                }
            }
        };
        let service = opt("service");
        let metric_family = opt("metric_family");
        let mut labels = Map::new();
        match o.get("labels") {
            None => {}
            Some(Value::Object(m)) => {
                let mut typed = true;
                for (k, v) in m {
                    if !v.is_string() {
                        issues.push(format!("labels.{k}: Input should be a valid string"));
                        typed = false;
                    }
                }
                if typed {
                    match check_labels(m) {
                        Ok(()) => labels = m.clone(),
                        Err(e) => issues.push(format!("labels: Value error, {e}")),
                    }
                }
            }
            Some(_) => issues.push("labels: Input should be a valid dictionary".into()),
        }
        for k in o.keys() {
            if !["source", "service", "metric_family", "labels"].contains(&k.as_str()) {
                issues.push(format!("{k}: Extra inputs are not permitted"));
            }
        }
        if !issues.is_empty() {
            return Err(issues);
        }
        Ok(Scope {
            source: source.unwrap_or_default(),
            service,
            metric_family,
            labels,
        })
    }

    fn label(&self, k: &str) -> Option<&str> {
        self.labels.get(k).and_then(Value::as_str)
    }

    pub fn describe(&self) -> String {
        let mut parts = vec![format!("source {}", self.source)];
        if let Some(s) = self.service.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("service {s}"));
        }
        if let Some(f) = self.metric_family.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("metrics {f}"));
        }
        let sorted: BTreeMap<&String, &str> = self
            .labels
            .iter()
            .map(|(k, v)| (k, v.as_str().unwrap_or_default()))
            .collect();
        parts.extend(sorted.into_iter().map(|(k, v)| format!("{k}=\"{v}\"")));
        parts.join(", ")
    }

    /// `model_dump(exclude_none=True)`
    fn dump_some(&self) -> Value {
        let mut o = Map::new();
        o.insert("source".into(), json!(self.source));
        if let Some(s) = &self.service {
            o.insert("service".into(), json!(s));
        }
        if let Some(f) = &self.metric_family {
            o.insert("metric_family".into(), json!(f));
        }
        o.insert("labels".into(), Value::Object(self.labels.clone()));
        Value::Object(o)
    }

    /// `model_dump(exclude_none=True, exclude_defaults=True) | {"source": ...}`
    fn dump_brief(&self) -> Value {
        let mut v = self.dump_some();
        if self.labels.is_empty()
            && let Some(o) = v.as_object_mut()
        {
            o.remove("labels");
        }
        v
    }

    fn key(&self) -> (String, Option<String>, Option<String>, BTreeMap<String, String>) {
        (
            self.source.clone(),
            self.service.clone(),
            self.metric_family.clone(),
            self.labels
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect(),
        )
    }
}

fn check_labels(m: &Map<String, Value>) -> std::result::Result<(), String> {
    for (k, v) in m {
        if is_service_label(k) {
            return Err(format!("{} names a service: pass it as scope.service", repr_str(k)));
        }
        if !LABEL.is_match(k) || !SCOPE_LABELS.contains(k.as_str()) {
            let all: Vec<&str> = SCOPE_LABELS.iter().copied().collect();
            return Err(format!(
                "label {} is not an entity label; scope labels are one of {}",
                repr_str(k),
                repr_list(&all)
            ));
        }
        if v.as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err(format!("label {} needs a non-empty value", repr_str(k)));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScopeCheck {
    pub covered_by: Vec<String>,
    /// `{id, why}`
    #[serde(default)]
    pub partial: Vec<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Lesson {
    pub id: String,
    pub text: String,
    pub scope: Scope,
    pub evidence: Vec<String>,
    #[serde(default = "proposed")]
    pub status: String,
    pub author: String,
    pub workspace: String,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    #[serde(default)]
    pub decided_at_ms: Option<i64>,
    #[serde(default)]
    pub comment: Option<String>,
    /// the text as Claude proposed it, when the user edited it before approving
    #[serde(default)]
    pub proposed_text: Option<String>,
    #[serde(default)]
    pub refuted_by: Vec<String>,
    #[serde(default)]
    pub refute_reason: Option<String>,
    pub scope_check: ScopeCheck,
}

fn proposed() -> String {
    "proposed".into()
}

impl Lesson {
    /// `expired` is derived from expires_at_ms, never stored.
    pub fn state(&self, now_ms: i64) -> &str {
        if self.status == "approved" && now_ms >= self.expires_at_ms {
            "expired"
        } else {
            &self.status
        }
    }

    pub fn view(&self, now_ms: i64) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(o) = v.as_object_mut() {
            o.insert("state".into(), json!(self.state(now_ms)));
        }
        v
    }
}

/// `expires_at`: a duration from now (`90d`, `26w`) or a date / ISO time; default 180 days; at
/// most two years ahead.
pub fn expires_at(expires: Option<&str>, now_ms: i64) -> Result<i64> {
    let text = expires.map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return Ok(now_ms + DEFAULT_EXPIRY_MS);
    }
    let at = match tn_model::time::parse_duration(text) {
        Ok(d) => now_ms + d,
        Err(_) => {
            let parsed = if DATE.is_match(text) {
                tn_model::time::parse_time(&format!("{text}T00:00:00+00:00"), now_ms)
            } else {
                tn_model::time::parse_time(text, now_ms)
            };
            parsed.map_err(|_| {
                AppError::invalid(format!(
                    "expires {}: a duration such as 90d or a date such as 2027-03-01",
                    repr_str(text)
                ))
            })?
        }
    };
    if at <= now_ms {
        return Err(AppError::invalid(format!(
            "expires {} is not in the future",
            repr_str(text)
        )));
    }
    if at - now_ms > MAX_EXPIRY_MS {
        return Err(AppError::invalid("expires is at most two years ahead: systems change"));
    }
    Ok(at)
}

// store ----------------------------------------------------------------------------------

const ORDER: &str = "ORDER BY id";

fn all_rows(con: &Connection, table: &str) -> Result<Vec<String>> {
    let mut st = con.prepare(&format!("SELECT data FROM {table} {ORDER}"))?;
    let rows = st
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn one_row(con: &Connection, table: &str, kind: &str, id: &str) -> Result<String> {
    con.query_row(&format!("SELECT data FROM {table} WHERE id = ?1"), [id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| AppError::not_found(format!("{kind} {id} not found")))
}

fn put_row(con: &Connection, table: &str, id: &str, workspace: &str, data: &str) -> Result<()> {
    con.execute(
        &format!(
            "INSERT INTO {table} (id, workspace, data) VALUES (?1, ?2, ?3) \
             ON CONFLICT (id) DO UPDATE SET data = excluded.data"
        ),
        rusqlite::params![id, workspace, data],
    )?;
    Ok(())
}

pub fn lessons(con: &Connection) -> Result<Vec<Lesson>> {
    all_rows(con, "lessons")?
        .iter()
        .map(|r| serde_json::from_str(r).map_err(AppError::from))
        .collect()
}

pub fn lesson(con: &Connection, id: &str) -> Result<Lesson> {
    Ok(serde_json::from_str(&one_row(con, "lessons", "lesson", id)?)?)
}

fn put_lesson(con: &Connection, l: &Lesson) -> Result<()> {
    put_row(con, "lessons", &l.id, &l.workspace, &serde_json::to_string(l)?)
}

pub fn proposals(con: &Connection) -> Result<Vec<Value>> {
    all_rows(con, "catalog_proposals")?
        .iter()
        .map(|r| serde_json::from_str(r).map_err(AppError::from))
        .collect()
}

pub fn proposal(con: &Connection, id: &str) -> Result<Value> {
    Ok(serde_json::from_str(&one_row(
        con,
        "catalog_proposals",
        "proposal",
        id,
    )?)?)
}

// the scope guard (retro/guard.py) ----------------------------------------------------------

/// What one evidence item is about; `alternatives` None: its scope could not be read.
#[derive(Clone, Debug)]
pub struct EvidenceScope {
    pub id: String,
    pub source: Option<String>,
    pub alternatives: Option<Vec<Vec<Matcher>>>,
    pub metrics: BTreeSet<String>,
    pub why: Option<String>,
}

fn unread_scope(id: &str, source: Option<String>, why: &str) -> EvidenceScope {
    EvidenceScope {
        id: id.into(),
        source,
        alternatives: None,
        metrics: BTreeSet::new(),
        why: Some(why.into()),
    }
}

/// An evidence item from the expressions behind it; None stands for an expression that cannot
/// be read (a code output, a filter).
pub fn evidence_from_exprs(id: &str, source: Option<String>, exprs: &[Option<String>]) -> EvidenceScope {
    let mut alts: Vec<Vec<Matcher>> = Vec::new();
    let mut metrics = BTreeSet::new();
    let mut unread: Vec<String> = Vec::new();
    for expr in exprs {
        let Some(expr) = expr.as_deref().filter(|e| !e.is_empty()) else {
            unread.push("a code output or derived dataset".into());
            continue;
        };
        let read = read_expr(expr);
        let Some(ra) = read.alternatives else {
            unread.push(format!("{} ({})", repr_str(expr), read.why.unwrap_or_default()));
            continue;
        };
        metrics.extend(
            leaf_matchers(expr)
                .into_iter()
                .filter(|m| m.label == "__name__" && m.op == "=")
                .map(|m| m.value),
        );
        metrics.extend(
            ra.iter()
                .flatten()
                .filter(|m| m.label == "__name__" && m.op == "=")
                .map(|m| m.value.clone()),
        );
        alts.extend(ra);
    }
    if alts.is_empty() {
        return unread_scope(
            id,
            source,
            &format!("scope undetermined: cannot read {}", unread.join("; ")),
        );
    }
    EvidenceScope {
        id: id.into(),
        source,
        alternatives: Some(alts),
        metrics,
        why: None,
    }
}

fn restricts(m: &Matcher) -> bool {
    if !is_entity_label(&m.label) {
        return false;
    }
    if m.op == "!=" && m.value.is_empty() {
        return false;
    }
    !(m.op == "=~" && (m.value == ".*" || m.value == ".+"))
}

/// `fnmatch.fnmatchcase` (`*`, `?`, `[...]`, `[!...]`).
fn fnmatchcase(name: &str, pat: &str) -> bool {
    let chars: Vec<char> = pat.chars().collect();
    let mut re = String::from("(?s)\\A(?:");
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            '[' => {
                let mut j = i;
                if j < chars.len() && chars[j] == '!' {
                    j += 1;
                }
                if j < chars.len() && chars[j] == ']' {
                    j += 1;
                }
                while j < chars.len() && chars[j] != ']' {
                    j += 1;
                }
                if j >= chars.len() {
                    re.push_str("\\[");
                } else {
                    let mut stuff: String = chars[i..j].iter().collect::<String>().replace('\\', "\\\\");
                    i = j + 1;
                    if let Some(rest) = stuff.strip_prefix('!') {
                        stuff = format!("^{rest}");
                    } else if stuff.starts_with('^') {
                        stuff = format!("\\{stuff}");
                    }
                    re.push('[');
                    re.push_str(&stuff.replace('[', "\\["));
                    re.push(']');
                }
            }
            c => re.push_str(&regex::escape(&c.to_string())),
        }
    }
    re.push_str(")\\z");
    Regex::new(&re).is_ok_and(|r| r.is_match(name))
}

pub fn in_family(metric: &str, family: &str) -> bool {
    if family.contains('*') {
        fnmatchcase(metric, family)
    } else {
        metric.starts_with(family)
    }
}

/// The alternative's matchers that narrow the population: (on service labels, on the others).
fn restricting(alt: &[Matcher]) -> (Vec<&Matcher>, Vec<&Matcher>) {
    let r: Vec<&Matcher> = alt.iter().filter(|m| restricts(m)).collect();
    (
        r.iter().copied().filter(|m| is_service_label(&m.label)).collect(),
        r.iter().copied().filter(|m| !is_service_label(&m.label)).collect(),
    )
}

fn joined(ms: &[&Matcher]) -> String {
    ms.iter().map(|m| m.to_string()).collect::<Vec<_>>().join(", ")
}

fn covers_alt(scope: &Scope, alt: &[Matcher]) -> Option<String> {
    let (services, others) = restricting(alt);
    if !services.is_empty() {
        let Some(svc) = &scope.service else {
            return Some(format!("is about {} only, not the whole source", joined(&services)));
        };
        if !services.iter().any(|m| m.matches(svc)) {
            return Some(format!("is about {}, not service {svc}", joined(&services)));
        }
    }
    for m in others {
        let Some(pinned) = scope.label(&m.label) else {
            return Some(format!(
                "is about {m} only: add {} to the lesson's scope labels",
                m.label
            ));
        };
        if !m.matches(pinned) {
            return Some(format!("is about {m}, not {}=\"{pinned}\"", m.label));
        }
    }
    None
}

fn unrelated(scope: &Scope, ev: &EvidenceScope) -> Option<String> {
    if let Some(w) = &ev.why {
        return Some(w.clone());
    }
    if ev.source.as_deref() != Some(scope.source.as_str()) {
        let src = ev.source.as_deref().map_or("None".to_string(), repr_str);
        return Some(format!("is on source {src}, the lesson on {}", repr_str(&scope.source)));
    }
    None
}

fn why_each(whys: &[(String, Option<String>)]) -> String {
    whys.iter()
        .map(|(i, w)| format!("{i} {}", w.as_deref().unwrap_or("None")))
        .collect::<Vec<_>>()
        .join("; ")
}

/// None when `ev` carries the whole lesson scope; else why not.
pub fn covers(scope: &Scope, ev: &EvidenceScope) -> Option<String> {
    if let Some(w) = unrelated(scope, ev) {
        return Some(w);
    }
    let alts = ev.alternatives.as_deref().unwrap_or_default();
    if let Some(fam) = &scope.metric_family
        && !fam.is_empty()
        && !ev.metrics.iter().any(|m| in_family(m, fam))
    {
        let named = if ev.metrics.is_empty() {
            "no metric name it can read".to_string()
        } else {
            ev.metrics.iter().cloned().collect::<Vec<_>>().join(", ")
        };
        return Some(format!("is about {named}, not metric family {}", repr_str(fam)));
    }
    let whys: Vec<Option<String>> = alts.iter().map(|a| covers_alt(scope, a)).collect();
    if whys.iter().any(Option::is_none) {
        return None;
    }
    whys.into_iter().next().flatten()
}

/// The guard: at least one item covers the whole scope, else a refusal saying what each item
/// is about.
pub fn check(scope: &Scope, items: &[EvidenceScope]) -> Result<ScopeCheck> {
    let whys: Vec<(String, Option<String>)> = items.iter().map(|ev| (ev.id.clone(), covers(scope, ev))).collect();
    let covered: Vec<String> = whys
        .iter()
        .filter(|(_, w)| w.is_none())
        .map(|(i, _)| i.clone())
        .collect();
    if covered.is_empty() {
        return Err(AppError::invalid(format!(
            "lesson_beyond_evidence: no evidence covers the scope ({}): {}. Narrow the scope to what \
             the evidence is about (scope.service, scope.labels), or cite evidence that covers it",
            scope.describe(),
            why_each(&whys)
        )));
    }
    Ok(ScopeCheck {
        covered_by: covered,
        partial: whys
            .iter()
            .filter_map(|(i, w)| w.as_ref().map(|w| json!({"id": i, "why": w})))
            .collect(),
    })
}

/// None when `ev` is about part of the lesson's scope (so it can refute it); else why not.
pub fn overlaps(scope: &Scope, ev: &EvidenceScope) -> Option<String> {
    if let Some(w) = unrelated(scope, ev) {
        return Some(w);
    }
    if let Some(fam) = &scope.metric_family
        && !fam.is_empty()
        && !ev.metrics.is_empty()
        && !ev.metrics.iter().any(|m| in_family(m, fam))
    {
        return Some(format!("is not about metric family {}", repr_str(fam)));
    }
    for alt in ev.alternatives.as_deref().unwrap_or_default() {
        let (services, others) = restricting(alt);
        if let Some(svc) = &scope.service
            && !svc.is_empty()
            && !services.is_empty()
            && !services.iter().any(|m| m.matches(svc))
        {
            continue;
        }
        if others
            .iter()
            .all(|m| scope.label(&m.label).is_none_or(|v| m.matches(v)))
        {
            return None;
        }
    }
    Some(format!(
        "is about other entities than the lesson's ({})",
        scope.describe()
    ))
}

// the service ----------------------------------------------------------------------------

fn comment(c: Option<&str>) -> Option<String> {
    c.map(str::trim).filter(|c| !c.is_empty()).map(String::from)
}

fn casefold(s: &str) -> String {
    s.to_lowercase().replace('ß', "ss")
}

impl App {
    /// What a finding or panel of workspace `wid` is about (NotFound when there is no such
    /// object there).
    pub fn evidence_scope(&self, wid: &str, obj_id: &str) -> Result<EvidenceScope> {
        if tn_model::ids::kind_of(obj_id) == Some(tn_model::ids::Kind::Finding) {
            // a finding as the Python daemon wrote it (findings are not created here yet)
            let f = self.ws(wid, |con| objects::get(con, "finding", obj_id))?;
            let source = f["scope"]["source"].as_str().map(String::from);
            if f["verdict"] == "rejected" {
                return Ok(unread_scope(obj_id, source, "was rejected"));
            }
            let selector = f["scope"]["selector"].as_str().map(String::from);
            return Ok(evidence_from_exprs(obj_id, source, &[selector]));
        }
        let panel = self.ws(wid, |con| panels::get(con, obj_id))?;
        let mut metas = Vec::new();
        for did in &panel.datasets {
            match crate::dataset_store::meta(self, did) {
                Ok(m) => metas.push(m),
                Err(AppError::NotFound(_)) => continue,
                Err(e) => return Err(e),
            }
        }
        let sources: BTreeSet<&str> = metas.iter().map(|m| m.source.as_str()).collect();
        if sources.len() != 1 {
            let why = if sources.is_empty() {
                "draws no dataset"
            } else {
                "mixes sources"
            };
            return Ok(unread_scope(obj_id, None, why));
        }
        let source = sources.into_iter().next().map(String::from);
        let exprs: Vec<Option<String>> = metas
            .iter()
            .map(|m| {
                let readable = m.derived.as_ref().is_none_or(Value::is_null)
                    && m.code_node().is_none()
                    && !crate::query::is_code_expr(&m.expr)
                    && m.representation != "table";
                readable.then(|| m.expr.clone())
            })
            .collect();
        Ok(evidence_from_exprs(obj_id, source, &exprs))
    }

    /// The workspace each evidence object lives in (None: none holds it), in the order given.
    fn evidence_where(&self, ids: &[String]) -> Result<Vec<(String, Option<String>)>> {
        ids.iter()
            .map(|i| Ok((i.clone(), crate::scope::locate(self, i, None)?)))
            .collect()
    }

    /// R4: every evidence id is a finding or panel of `wid`, the workspace the call acts in.
    fn check_exist(&self, wid: &str, ids: &[String]) -> Result<()> {
        let mut missing = Vec::new();
        self.ws(wid, |con| {
            for i in ids {
                if !crate::scope::holds(con, i)? {
                    match crate::scope::reference_error(self, wid, i, "finding or panel") {
                        e @ AppError::WrongWorkspace { .. } => return Err(e),
                        _ => missing.push(i.clone()),
                    }
                }
            }
            Ok(())
        })?;
        if missing.is_empty() {
            Ok(())
        } else {
            Err(AppError::not_found(format!(
                "no such finding or panel: {}",
                missing.join(", ")
            )))
        }
    }

    /// A methodology lesson, refused unless its evidence covers its whole scope.
    pub fn lesson_propose(
        &self,
        wid: &str,
        text: &str,
        scope: Scope,
        evidence: &[String],
        expires: Option<&str>,
        actor: &str,
    ) -> Result<Lesson> {
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err(AppError::invalid("a lesson needs its text"));
        }
        let ids = crate::catalog::evidence_ids(Some(&json!(evidence)))?;
        if ids.is_empty() {
            return Err(AppError::invalid(
                "lesson_without_evidence: cite the findings (f…) or panels (p…) the lesson comes from",
            ));
        }
        self.check_exist(wid, &ids)?;
        let items = ids
            .iter()
            .map(|i| self.evidence_scope(wid, i))
            .collect::<Result<Vec<_>>>()?;
        let scope_check = check(&scope, &items)?;
        let now = self.now_ms();
        let others = self.global(lessons)?;
        for other in &others {
            let state = other.state(now);
            if casefold(&other.text) == casefold(&text)
                && other.scope.key() == scope.key()
                && (state == "proposed" || state == "approved")
            {
                return Err(AppError::invalid(format!("already on file as {} ({state})", other.id)));
            }
        }
        let expires_at_ms = expires_at(expires, now)?;
        if text.chars().count() > MAX_LESSON_TEXT {
            return Err(AppError::tool(format!(
                "invalid arguments: text: String should have at most {MAX_LESSON_TEXT} characters \
                 (hint: fix the listed fields)"
            )));
        }
        self.ws_tx(wid, |tx| {
            let lesson = Lesson {
                id: self.mint(tn_model::ids::Kind::Lesson),
                text: text.clone(),
                scope: scope.clone(),
                evidence: ids.clone(),
                status: "proposed".into(),
                author: actor.into(),
                workspace: wid.into(),
                created_at_ms: now,
                expires_at_ms,
                decided_at_ms: None,
                comment: None,
                proposed_text: None,
                refuted_by: vec![],
                refute_reason: None,
                scope_check: scope_check.clone(),
            };
            put_lesson(tx, &lesson)?;
            self.log.append(
                tx,
                actor,
                "lesson.proposed",
                Some(&lesson.id),
                json!({"text": text, "scope": scope.dump_some(), "evidence": ids}),
            )?;
            Ok(lesson)
        })
    }

    /// The user approves (optionally editing text or expiry) or rejects a proposed lesson.
    #[allow(clippy::too_many_arguments)]
    pub fn decide_lesson(
        &self,
        wid: &str,
        lesson_id: &str,
        decision: &str,
        actor: &str,
        text: Option<&str>,
        expires: Option<&str>,
        comment_: Option<&str>,
    ) -> Result<Lesson> {
        if actor != "user" {
            return Err(AppError::invalid("only the user decides lessons"));
        }
        let lesson = self.global(|con| lesson(con, lesson_id))?;
        if lesson.status != "proposed" {
            return Err(AppError::invalid(format!("{} is already {}", lesson.id, lesson.status)));
        }
        let now = self.now_ms();
        let mut updated = lesson.clone();
        updated.status = if decision == "approve" { "approved" } else { "rejected" }.into();
        updated.decided_at_ms = Some(now);
        updated.comment = comment(comment_);
        if decision == "approve"
            && let Some(t) = text
            && t.trim() != lesson.text
        {
            if t.trim().is_empty() {
                return Err(AppError::invalid("a lesson needs its text"));
            }
            updated.text = t.trim().into();
            updated.proposed_text = Some(lesson.text.clone());
        }
        if decision == "approve"
            && let Some(e) = expires
            && !e.trim().is_empty()
        {
            updated.expires_at_ms = expires_at(Some(e), now)?;
        }
        if updated.text.chars().count() > MAX_LESSON_TEXT {
            return Err(AppError::invalid(format!(
                "1 validation error for Lesson\ntext\n  String should have at most {MAX_LESSON_TEXT} characters"
            )));
        }
        self.ws_tx(wid, |tx| {
            put_lesson(tx, &updated)?;
            let mut p = json!({"decision": decision, "text": updated.text,
                               "edited": updated.proposed_text.is_some()});
            if let Some(c) = &updated.comment {
                p["comment"] = json!(c);
            }
            self.log.append(tx, actor, "lesson.decided", Some(&lesson.id), p)?;
            Ok(())
        })?;
        Ok(updated)
    }

    /// Mark an approved lesson refuted. Claude cites a finding whose scope overlaps the
    /// lesson's; the user's own refutation needs only the reason.
    pub fn refute_lesson(
        &self,
        wid: &str,
        lesson_id: &str,
        evidence: &[String],
        reason: &str,
        actor: &str,
    ) -> Result<Lesson> {
        if reason.trim().is_empty() {
            return Err(AppError::invalid(
                "reason is required: what the finding shows against the lesson",
            ));
        }
        let lesson = self.global(|con| lesson(con, lesson_id))?;
        if lesson.status != "approved" {
            return Err(AppError::invalid(format!(
                "{} is {}: only an approved lesson is refuted (a proposed one is rejected)",
                lesson.id, lesson.status
            )));
        }
        let ids = crate::catalog::evidence_ids(Some(&json!(evidence)))?;
        if ids
            .iter()
            .any(|i| tn_model::ids::kind_of(i) != Some(tn_model::ids::Kind::Finding))
        {
            return Err(AppError::invalid("a lesson is refuted by findings (f_...), not panels"));
        }
        self.check_exist(wid, &ids)?;
        if actor != "user" {
            if ids.is_empty() {
                return Err(AppError::invalid(
                    "cite the finding (f_...) that contradicts the lesson",
                ));
            }
            let whys = ids
                .iter()
                .map(|i| Ok((i.clone(), overlaps(&lesson.scope, &self.evidence_scope(wid, i)?))))
                .collect::<Result<Vec<_>>>()?;
            if whys.iter().all(|(_, w)| w.is_some()) {
                return Err(AppError::invalid(format!(
                    "no cited finding is about the lesson's scope ({}): {}",
                    lesson.scope.describe(),
                    why_each(&whys)
                )));
            }
        }
        let mut updated = lesson.clone();
        updated.status = "refuted".into();
        updated.refuted_by = ids.clone();
        updated.refute_reason = Some(reason.trim().into());
        self.ws_tx(wid, |tx| {
            put_lesson(tx, &updated)?;
            self.log.append(
                tx,
                actor,
                "lesson.refuted",
                Some(&lesson.id),
                json!({"text": lesson.text, "evidence": ids, "reason": reason.trim()}),
            )?;
            Ok(())
        })?;
        Ok(updated)
    }

    /// The user approves (optionally with an edited value) or rejects a catalog proposal.
    /// Approval writes the claim: origin claude verified_by user, or origin user when edited.
    pub fn decide_proposal(
        &self,
        wid: &str,
        proposal_id: &str,
        decision: &str,
        actor: &str,
        value: Option<&Value>,
        comment_: Option<&str>,
    ) -> Result<Value> {
        if actor != "user" {
            return Err(AppError::invalid("only the user decides proposals"));
        }
        let p = self.global(|con| proposal(con, proposal_id))?;
        let status = p["status"].as_str().unwrap_or("proposed");
        if status != "proposed" {
            return Err(AppError::invalid(format!("{proposal_id} is already {status}")));
        }
        let value = value.filter(|v| !v.is_null());
        let edited = decision == "approve" && value.is_some_and(|v| !py_eq(v, &p["value"]));
        let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
        let (source, metric, field) = (s("source"), s("metric"), s("field"));
        let now = self.now_ms();
        let mut updated = p.clone();
        let comment = comment(comment_);
        if let Some(o) = updated.as_object_mut() {
            o.insert(
                "status".into(),
                json!(if decision == "approve" { "approved" } else { "rejected" }),
            );
            o.insert("decided_at_ms".into(), json!(now));
            o.insert(
                "decided_value".into(),
                if edited {
                    value.cloned().unwrap_or(Value::Null)
                } else {
                    Value::Null
                },
            );
            o.insert("edited".into(), json!(edited));
            o.insert("comment".into(), json!(comment));
        }
        self.ws_tx(wid, |tx| {
            if decision == "approve" {
                if !store::has_metric(tx, &source, &metric)? {
                    return Err(AppError::not_found(format!(
                        "unknown metric {} on {}",
                        repr_str(&metric),
                        repr_str(&source)
                    )));
                }
                self.approved_claim(tx, wid, &p, if edited { value } else { None })?;
            }
            put_row(
                tx,
                "catalog_proposals",
                proposal_id,
                p["workspace"].as_str().unwrap_or(wid),
                &serde_json::to_string(&updated)?,
            )?;
            let mut payload = json!({
                "decision": decision, "metric": metric, "field": field,
                "value": if edited { value.cloned().unwrap_or(Value::Null) } else { p["value"].clone() },
                "edited": edited,
            });
            if let Some(c) = &comment {
                payload["comment"] = json!(c);
            }
            self.log
                .append(tx, actor, "proposal.decided", Some(proposal_id), payload)?;
            Ok(())
        })?;
        Ok(updated)
    }

    /// The claim an approval writes. Its event is `proposal.decided` (one per mutation).
    fn approved_claim(&self, tx: &Tx<'_>, wid: &str, p: &Value, edited: Option<&Value>) -> Result<()> {
        let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
        let (source, metric, field, id) = (s("source"), s("metric"), s("field"), s("id"));
        let evidence: Vec<String> = p["evidence"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
            .unwrap_or_default();
        let refs = if evidence.is_empty() {
            String::new()
        } else {
            format!("; evidence {}", evidence.join(", "))
        };
        let now = self.now_ms();
        let claim = match edited {
            Some(v) => Claim {
                field: field.clone(),
                value: validate_value(&field, v)?,
                origin: "user".into(),
                confidence: 1.0,
                verified_by: None,
                citation: Some(format!("edited from proposal {id}")),
                ts_ms: now,
            },
            None => Claim {
                field: field.clone(),
                value: p["value"].clone(),
                origin: "claude".into(),
                confidence: p["confidence"].as_f64().unwrap_or_default(),
                verified_by: Some("user".into()),
                citation: Some(format!("{} (proposal {id}{refs})", s("basis"))),
                ts_ms: now,
            },
        };
        store::put_claim(tx, &source, &metric, &claim)?;
        if field == "unit" || field == "type" {
            self.refresh_panel_units(tx, wid, &source, &metric)?;
        }
        Ok(())
    }

    /// Approved, unexpired lessons whose whole scope matches; `held` counts the approved lessons
    /// on the source whose narrower scope the call did not name.
    pub fn lessons_for(
        &self,
        source: &str,
        services: &[String],
        metric_families: &[String],
        labels: &BTreeMap<String, String>,
    ) -> Result<Value> {
        let services: BTreeSet<&str> = services.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        let families: BTreeSet<&str> = metric_families
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        let now = self.now_ms();
        self.global(|con| {
            let mut hit = Vec::new();
            let mut held = 0;
            for l in lessons(con)? {
                if l.state(now) != "approved" || l.scope.source != source {
                    continue;
                }
                let s = &l.scope;
                if s.service.as_deref().is_none_or(|x| services.contains(x))
                    && s.metric_family.as_deref().is_none_or(|x| families.contains(x))
                    && s.labels
                        .iter()
                        .all(|(k, v)| labels.get(k).map(String::as_str) == v.as_str())
                {
                    let ev: Vec<Value> = self
                        .evidence_where(&l.evidence)?
                        .into_iter()
                        .map(|(i, w)| json!({"id": i, "workspace": w}))
                        .collect();
                    hit.push(json!({
                        "id": l.id, "text": l.text, "scope": s.dump_brief(), "evidence": ev,
                        "expires_at_ms": l.expires_at_ms,
                    }));
                } else {
                    held += 1;
                }
            }
            Ok(json!({"source": source, "lessons": hit, "held": held}))
        })
    }

    /// Every proposal and lesson (newest first), each with the workspace of its evidence.
    pub fn proposals_listing(&self, status: Option<&str>) -> Result<Value> {
        let now = self.now_ms();
        self.global(|con| {
            let where_ = |ids: &[String]| -> Result<Value> {
                Ok(Value::Object(
                    self.evidence_where(ids)?
                        .into_iter()
                        .map(|(i, w)| (i, json!(w)))
                        .collect(),
                ))
            };
            let mut ls = Vec::new();
            for l in lessons(con)?.into_iter().rev() {
                let mut v = l.view(now);
                v["evidence_where"] = where_(&l.evidence)?;
                ls.push(v);
            }
            let mut cat = Vec::new();
            for mut p in proposals(con)?.into_iter().rev() {
                let ev: Vec<String> = p["evidence"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
                    .unwrap_or_default();
                p["evidence_where"] = where_(&ev)?;
                cat.push(p);
            }
            if let Some(st) = status {
                ls.retain(|x| x["state"] == st);
                cat.retain(|x| x["status"] == st);
            }
            let pending = cat.iter().filter(|x| x["status"] == "proposed").count()
                + ls.iter().filter(|x| x["state"] == "proposed").count();
            Ok(json!({"catalog": cat, "lessons": ls, "pending": pending}))
        })
    }

    /// For the SessionStart hook: approved lesson counts per connected source (never their
    /// text) and how many proposals await review.
    pub fn proposals_summary(&self, connected: Option<&BTreeSet<String>>) -> Result<Value> {
        let now = self.now_ms();
        self.global(|con| {
            let ls = lessons(con)?;
            let mut per: BTreeMap<String, i64> = BTreeMap::new();
            for l in &ls {
                if l.state(now) == "approved" && connected.is_none_or(|c| c.contains(&l.scope.source)) {
                    *per.entry(l.scope.source.clone()).or_default() += 1;
                }
            }
            let pending = ls.iter().filter(|l| l.status == "proposed").count()
                + proposals(con)?.iter().filter(|p| p["status"] == "proposed").count();
            Ok(json!({"lessons": per, "pending": pending}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnmatch_reads_globs() {
        assert!(fnmatchcase("http_requests_total", "http_*"));
        assert!(fnmatchcase("http_x", "http_?"));
        assert!(!fnmatchcase("grpc_x", "http_*"));
        assert!(fnmatchcase("a1", "a[0-9]"));
        assert!(!fnmatchcase("a1", "a[!0-9]"));
        assert!(in_family("node_cpu_seconds_total", "node_"));
    }

    #[test]
    fn scope_validation_words_issues_as_pydantic() {
        let e = Scope::validate(&json!({"service": " ", "labels": {"job": "x"}, "x": 1})).unwrap_err();
        assert_eq!(
            e,
            vec![
                "source: Field required",
                "service: Value error, must not be blank (leave it out instead)",
                "labels: Value error, 'job' names a service: pass it as scope.service",
                "x: Extra inputs are not permitted",
            ]
        );
        let s = Scope::validate(&json!({"source": "vm", "service": " api ", "labels": {"pod": "p1"}})).unwrap();
        assert_eq!(s.service.as_deref(), Some("api"));
        assert_eq!(s.describe(), "source vm, service api, pod=\"p1\"");
    }

    #[test]
    fn guard_refuses_a_source_wide_lesson_from_one_service() {
        let ev = evidence_from_exprs("p1", Some("vm".into()), &[Some("up{job=\"api\"}".into())]);
        let wide = Scope::validate(&json!({"source": "vm"})).unwrap();
        assert!(check(&wide, std::slice::from_ref(&ev)).is_err());
        let narrow = Scope::validate(&json!({"source": "vm", "service": "api"})).unwrap();
        let c = check(&narrow, &[ev]).unwrap();
        assert_eq!(c.covered_by, vec!["p1"]);
    }

    #[test]
    fn expiry_reads_durations_and_dates() {
        let now = 1_790_000_000_000;
        assert_eq!(expires_at(None, now).unwrap(), now + DEFAULT_EXPIRY_MS);
        assert_eq!(expires_at(Some("90d"), now).unwrap(), now + 90 * 86_400_000);
        assert!(expires_at(Some("3y"), now).is_err());
        assert!(expires_at(Some("2027-03-01"), now).is_ok());
    }

    /// A finding as the Python daemon writes it carries a lesson, and Claude refutes the
    /// approved lesson with a finding about the same service (findings are read, not created).
    #[test]
    fn findings_carry_and_refute_lessons() {
        let dir = std::env::temp_dir().join(format!("tn-app-retro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings = crate::app::Settings {
            data_dir: dir,
            ui_url: "http://x".into(),
            version: "0".into(),
            commit: "0".into(),
            compute_off: true,
            catalog: true,
            source_url: None,
            source_flavor: None,
            resolution_ms: None,
        };
        let app = App::open(settings, crate::clock::Clock::frozen(1_767_571_200_000)).unwrap();
        let finding = |id: &str, selector: &str| {
            json!({"id": id, "claim": "c", "scope": {"source": "default", "selector": selector},
                   "author": "claude", "created_at_ms": 0, "verdict": null})
        };
        let w = crate::workspaces::binding(&app, "test").unwrap();
        let (f1, f2) = (
            app.mint(tn_model::ids::Kind::Finding),
            app.mint(tn_model::ids::Kind::Finding),
        );
        app.ws_tx(&w, |con| {
            objects::insert(con, "finding", &finding(&f1, "up{job=\"node-exporter\"}"), None)?;
            objects::insert(con, "finding", &finding(&f2, "up{job=\"api\"}"), None)
        })
        .unwrap();
        let scope = Scope::validate(&json!({"source": "default", "service": "node-exporter"})).unwrap();
        let wide = Scope::validate(&json!({"source": "default"})).unwrap();
        let e = app
            .lesson_propose(&w, "x", wide, std::slice::from_ref(&f1), None, "claude")
            .unwrap_err();
        assert!(e.message().starts_with("lesson_beyond_evidence"), "{e}");
        let l = app
            .lesson_propose(&w, "check up first", scope, std::slice::from_ref(&f1), None, "claude")
            .unwrap();
        assert!(l.id.starts_with("ls_"), "{}", l.id);
        assert_eq!(l.scope_check.covered_by, vec![f1.clone()]);
        app.decide_lesson(&w, &l.id, "approve", "user", None, None, None)
            .unwrap();
        let hit = app
            .lessons_for("default", &["node-exporter".into()], &[], &BTreeMap::new())
            .unwrap();
        assert_eq!(hit["lessons"][0]["id"], json!(l.id));
        let e = app
            .refute_lesson(&w, &l.id, std::slice::from_ref(&f2), "moved", "claude")
            .unwrap_err();
        assert!(
            e.message().starts_with("no cited finding is about the lesson's scope"),
            "{e}"
        );
        let out = app
            .refute_lesson(&w, &l.id, std::slice::from_ref(&f1), "it restarted", "claude")
            .unwrap();
        assert_eq!(out.status, "refuted");
        assert_eq!(out.refuted_by, vec![f1.clone()]);
        let held = app
            .lessons_for("default", &["node-exporter".into()], &[], &BTreeMap::new())
            .unwrap();
        assert_eq!(held["lessons"], json!([]));
    }
}
