//! Evidence discipline for findings and hypotheses (port of `core/evidence_discipline.py`):
//! which entities a claim or statement names (`mentions`, `known_entities`, `subjects`), what
//! one evidence dataset covers of each entity label (`evidence_cover`, `single_values`), the
//! claim scope against its evidence (`check_claim`), the support / ruled-out gates, the sources
//! of variation of cited statistics (`derive_sources`) and the citable op statistics.
//!
//! Pure, over what the service hands in, as in Python.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::claim_scope::{Matcher, Node, leaf_matchers, parse_expr, read_selector};
use crate::pyjson::{py_repr, py_str};
use crate::pytext::py_regex;

/// labels whose values name an entity a claim can be about (a service, a workload, a host)
pub const ENTITY_LABELS: [&str; 20] = [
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

pub fn is_entity_label(label: &str) -> bool {
    ENTITY_LABELS.contains(&label)
}

const GENERIC: [&str; 11] = [
    "default", "true", "false", "none", "null", "unknown", "all", "other", "total", "yes", "no",
];

const ORDINARY: &[&str] = &[
    "ad",
    "ads",
    "quote",
    "quotes",
    "email",
    "emails",
    "mail",
    "order",
    "orders",
    "user",
    "users",
    "search",
    "image",
    "images",
    "cache",
    "queue",
    "config",
    "data",
    "product",
    "products",
    "price",
    "prices",
    "review",
    "reviews",
    "account",
    "accounts",
    "auth",
    "login",
    "web",
    "api",
    "gateway",
    "proxy",
    "worker",
    "workers",
    "storage",
    "database",
    "db",
    "metrics",
    "logs",
    "traces",
    "events",
    "notification",
    "notifications",
    "report",
    "reports",
    "session",
    "sessions",
    "feature",
    "flag",
    "flags",
    "client",
    "server",
    "backend",
    "admin",
    "test",
    "demo",
    "main",
    "app",
    "edge",
    "core",
    "home",
    "static",
    "public",
    "internal",
];

fn ordinary(value: &str) -> bool {
    ORDINARY.contains(&value.to_lowercase().as_str())
}

const KIND_WORDS: &str = r"(?:services?|svc|microservices?|pods?|jobs?|apps?|applications?|deployments?|namespaces?|containers?|hosts?|nodes?|instances?|workloads?|clusters?)";

fn label_names() -> String {
    let mut ls: Vec<&str> = ENTITY_LABELS.to_vec();
    // sorted(ENTITY_LABELS, key=len, reverse=True): ties keep set order, which is irrelevant
    // to an alternation of distinct words of the same length
    ls.sort_by_key(|l| std::cmp::Reverse(l.len()));
    ls.join("|")
}

/// Python `$` (no MULTILINE): the end, or just before a final newline.
const PY_END: &str = r"\n?\z";

static ENTITY_BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(&format!(
        r#"(?i)(?:\b{KIND_WORDS}\s+|\b(?:{})\s*(?:=~|==|=|:)\s*)["'`]?{PY_END}"#,
        label_names()
    ))
});
static ENTITY_AFTER: LazyLock<Regex> = LazyLock::new(|| py_regex(&format!(r"(?i)\A(?:'s)?[\s\-]+{KIND_WORDS}\b")));
static CONTRAST_BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(&format!(
        r#"(?i)(?:\b(?:unlike|except|excluding|besides|nor|instead\s+of|apart\s+from|aside\s+from|other\s+than|rather\s+than)(?:\s+[^\s,.;:()]+){{0,3}}|\bnot(?:\s+(?:on|in|at|from|for|the))?)\s+["'`]?{PY_END}"#
    ))
});
static UNCHECKED_AFTER: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(
        r"(?i)\A[^.;!?]*?\b(?:was|were|is|are|has|have)\s+not\s+(?:been\s+|yet\s+)*(?:checked|measured|queried|examined|inspected|looked\s+at|tested|evaluated|investigated)\b",
    )
});
static SUBJECT_TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z_:][A-Za-z0-9_:.]*").unwrap());

fn variants(value: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![
        value.to_string(),
        value.replace('-', " "),
        value.replace('-', ""),
        value.replace('-', "_"),
    ];
    out.sort();
    out.dedup();
    out.sort_by_key(|v| std::cmp::Reverse(v.chars().count()));
    out
}

fn nameable(value: &str) -> bool {
    value.chars().count() >= 2 && !GENERIC.contains(&value.to_lowercase().as_str()) && {
        let d = value.replace(['.', ':'], "");
        !(!d.is_empty() && d.chars().all(|c| c.is_numeric()))
    }
}

fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn fold(c: char) -> char {
    let mut l = c.to_lowercase();
    match (l.next(), l.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

/// Does `text` (as chars) at `i` start with `word`, case-insensitively? The end index if so.
fn starts_ci(text: &[char], i: usize, word: &[char]) -> Option<usize> {
    if i + word.len() > text.len() {
        return None;
    }
    text[i..i + word.len()]
        .iter()
        .zip(word)
        .all(|(a, b)| fold(*a) == fold(*b))
        .then_some(i + word.len())
}

fn lookahead_ok(text: &[char], j: usize) -> bool {
    match text.get(j) {
        None => true,
        Some(c) if word_char(*c) => false,
        Some('-') => !text.get(j + 1).is_some_and(|c| c.is_ascii_alphanumeric()),
        _ => true,
    }
}

/// Every match of mentions' pattern: (start, end, suffixed), non-overlapping, leftmost first.
fn occurrences(text: &[char], value: &str) -> Vec<(usize, usize, bool)> {
    let vs: Vec<Vec<char>> = variants(value).iter().map(|v| v.chars().collect()).collect();
    let suffixes: Vec<Vec<char>> = ["-services", "-service", "_services", "_service", "services", "service"]
        .iter()
        .map(|s| s.chars().collect())
        .collect();
    let mut out = vec![];
    let mut i = 0;
    while i < text.len() {
        let behind_ok = (i == 0 || !word_char(text[i - 1]))
            && !(i >= 2 && text[i - 1] == '-' && text[i - 2].is_ascii_alphanumeric());
        let mut hit = None;
        if behind_ok {
            'variants: for v in &vs {
                let Some(e) = starts_ci(text, i, v) else { continue };
                // (?:[-_]?services?)? greedy: with a separator first, then without, then none
                for sep in ['-', '_'] {
                    for suf in &suffixes {
                        if suf[0] != sep {
                            continue;
                        }
                        if let Some(j) = starts_ci(text, e, suf)
                            && lookahead_ok(text, j)
                        {
                            hit = Some((i, j, true));
                            break 'variants;
                        }
                    }
                }
                // the separator is one char class: try - and _ in the order the text has it
                for suf in suffixes.iter().filter(|s| s[0] == 's') {
                    if let Some(j) = starts_ci(text, e, suf)
                        && lookahead_ok(text, j)
                    {
                        hit = Some((i, j, true));
                        break 'variants;
                    }
                }
                if lookahead_ok(text, e) && e > i {
                    hit = Some((i, e, false));
                    break 'variants;
                }
            }
        }
        match hit {
            Some((a, b, s)) => {
                out.push((a, b, s));
                i = b.max(a + 1);
            }
            None => i += 1,
        }
    }
    out
}

fn is_py_space(c: char) -> bool {
    crate::pytext::is_space(c)
}

fn occurrence_names(text: &[char], lo: usize, hi: usize, value: &str, suffixed: bool) -> bool {
    let tok_start = text[..lo]
        .iter()
        .rposition(|c| matches!(c, ' ' | '\t' | '\n'))
        .map_or(0, |p| p + 1);
    let rest: Vec<char> = text[tok_start..]
        .iter()
        .copied()
        .skip_while(|c| is_py_space(*c))
        .take_while(|c| !is_py_space(*c))
        .collect();
    let tok: String = rest
        .iter()
        .collect::<String>()
        .trim_start_matches(['(', '[', '{', '"', '\'', '`'])
        .to_string();
    if tok.starts_with('/') || tok.contains("://") {
        return false;
    }
    let before: String = text[..lo].iter().collect();
    let after: String = text[hi..].iter().collect();
    if CONTRAST_BEFORE.is_match(&before) || UNCHECKED_AFTER.is_match(&after) {
        return false;
    }
    if !ordinary(value) {
        return true;
    }
    let quoted = lo > 0 && hi < text.len() && text[lo - 1] == text[hi] && matches!(text[hi], '`' | '\'' | '"');
    suffixed || quoted || ENTITY_BEFORE.is_match(&before) || ENTITY_AFTER.is_match(&after)
}

/// Does `text` name `value` as a word (payment, PaymentService, product-catalog / product
/// catalog)? See the Python docstring: URL paths, contrasts and "was not checked" clauses do
/// not count, and an ordinary word counts only in an entity-like context.
pub fn mentions(text: &str, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let chars: Vec<char> = text.chars().collect();
    occurrences(&chars, value)
        .into_iter()
        .any(|(lo, hi, suffixed)| occurrence_names(&chars, lo, hi, value, suffixed))
}

// --- what evidence covers -----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Copy)]
pub enum CoverKind {
    Values,
    Matchers,
    Pooled,
    Undetermined,
    All,
    Any,
}

/// What one evidence dataset covers of one entity label.
#[derive(Clone, Debug, PartialEq)]
pub struct Cover {
    pub kind: CoverKind,
    pub values: BTreeSet<String>,
    pub matchers: Vec<Matcher>,
    pub via: Vec<String>,
    pub parts: Vec<Cover>,
    pub why: String,
}

impl Cover {
    fn of(kind: CoverKind) -> Cover {
        Cover {
            kind,
            values: BTreeSet::new(),
            matchers: vec![],
            via: vec![],
            parts: vec![],
            why: String::new(),
        }
    }

    pub fn values(values: BTreeSet<String>) -> Cover {
        Cover {
            values,
            ..Cover::of(CoverKind::Values)
        }
    }

    pub fn pooled() -> Cover {
        Cover::of(CoverKind::Pooled)
    }

    pub fn undetermined(why: &str) -> Cover {
        Cover {
            why: why.into(),
            ..Cover::of(CoverKind::Undetermined)
        }
    }

    pub fn covers(&self, value: &str) -> Option<bool> {
        match self.kind {
            CoverKind::Values => Some(self.values.contains(value)),
            CoverKind::Matchers => Some(self.matchers.iter().all(|m| m.matches(value))),
            CoverKind::All | CoverKind::Any => {
                let got: Vec<Option<bool>> = self.parts.iter().map(|p| p.covers(value)).collect();
                let decisive = self.kind == CoverKind::Any;
                if got.contains(&Some(decisive)) {
                    return Some(decisive);
                }
                if got.contains(&None) { None } else { Some(!decisive) }
            }
            CoverKind::Undetermined => None,
            CoverKind::Pooled => Some(false),
        }
    }

    pub fn describe(&self, label: &str) -> String {
        match self.kind {
            CoverKind::All | CoverKind::Any => {
                let mut parts: Vec<String> = vec![];
                for p in &self.parts {
                    let d = p.describe(label);
                    if !parts.contains(&d) {
                        parts.push(d);
                    }
                }
                format!(
                    "{}{}",
                    if self.kind == CoverKind::All {
                        "each side: "
                    } else {
                        "any of: "
                    },
                    parts.join(" | ")
                )
            }
            CoverKind::Values if !self.via.is_empty() => {
                let v = self.values.iter().next().cloned().unwrap_or_default();
                format!(
                    "{label}=\"{v}\" (pooled over its only {label} value, per {})",
                    self.via.join(", ")
                )
            }
            CoverKind::Values => {
                let shown: Vec<String> = self.values.iter().take(6).map(|v| format!("{label}=\"{v}\"")).collect();
                format!(
                    "{}{}",
                    shown.join(", "),
                    if self.values.len() > 6 { ", ..." } else { "" }
                )
            }
            CoverKind::Matchers => self
                .matchers
                .iter()
                .map(|m| m.to_string())
                .collect::<Vec<_>>()
                .join(", "),
            CoverKind::Pooled => format!("all {label} values pooled (none one by one)"),
            CoverKind::Undetermined => {
                if self.why.is_empty() {
                    format!("{label} unknown (expression not read)")
                } else {
                    format!("{label} unknown (expression not read: {})", self.why)
                }
            }
        }
    }
}

fn combine(kind: CoverKind, parts: Vec<Cover>) -> Cover {
    let mut flat: Vec<Cover> = vec![];
    for p in parts {
        let items = if p.kind == kind { p.parts } else { vec![p] };
        for it in items {
            if !flat.contains(&it) {
                flat.push(it);
            }
        }
    }
    if flat.len() == 1 {
        return flat.pop().unwrap();
    }
    Cover {
        parts: flat,
        ..Cover::of(kind)
    }
}

/// label -> (the one value, witnesses)
pub type Single = BTreeMap<String, (String, Vec<String>)>;

/// Single-value witnesses per selector of an expression (`single_values` bound to a dataset).
pub type SingleFn<'a> = &'a dyn Fn(&str) -> Option<Single>;

fn tree_cover(node: &Node, label: &str, single: &dyn Fn(&str) -> Option<Single>) -> Option<Cover> {
    match node {
        Node::Num => None,
        Node::Opaque { why } => Some(Cover::undetermined(why)),
        Node::Leaf { expr, matchers } => {
            let ms: Vec<Matcher> = matchers.iter().filter(|m| m.label == label).cloned().collect();
            if !ms.is_empty() {
                return Some(Cover {
                    matchers: ms,
                    ..Cover::of(CoverKind::Matchers)
                });
            }
            if let Some(one) = single(expr)
                && let Some((v, via)) = one.get(label)
            {
                return Some(Cover {
                    values: BTreeSet::from([v.clone()]),
                    via: via.clone(),
                    ..Cover::of(CoverKind::Values)
                });
            }
            Some(Cover::pooled())
        }
        Node::BinOp { op, left, right, .. } => {
            let l = tree_cover(left, label, single);
            let r = tree_cover(right, label, single);
            let (l, r) = match (l, r) {
                (l, None) => return l,
                (None, r) => return r,
                (Some(l), Some(r)) => (l, r),
            };
            if op == "or" || op == "," {
                return Some(combine(CoverKind::Any, vec![l, r]));
            }
            if op == "unless" || op == "and" {
                return Some(l);
            }
            if !node.matched(label) {
                return Some(Cover::undetermined(&format!(
                    "{label} is not matched across {}",
                    crate::pyjson::repr_str(op)
                )));
            }
            Some(combine(CoverKind::All, vec![l, r]))
        }
    }
}

/// Per entity label, what a dataset with these series (labels) and expression covers.
/// `single(leaf_expr)`: the single-value witnesses for one selector of the expression.
pub fn evidence_cover(
    expr: Option<&str>,
    series: &[Map<String, Value>],
    readable: bool,
    single: Option<SingleFn<'_>>,
) -> BTreeMap<String, Cover> {
    let mut node = None;
    let mut why = String::new();
    if readable && let Some(e) = expr.filter(|e| !e.is_empty()) {
        match parse_expr(e) {
            Ok(n) => node = Some(n),
            Err(err) => why = err.0,
        }
    }
    let none = |_: &str| None;
    let single: &dyn Fn(&str) -> Option<Single> = single.unwrap_or(&none);
    let mut out = BTreeMap::new();
    for label in ENTITY_LABELS {
        let vals: BTreeSet<String> = series.iter().filter_map(|lb| lb.get(label).map(py_str)).collect();
        let c = if !vals.is_empty() {
            Cover::values(vals)
        } else if let Some(n) = &node {
            tree_cover(n, label, single).unwrap_or_else(Cover::pooled)
        } else {
            Cover::undetermined(&why)
        };
        out.insert(label.to_string(), c);
    }
    out
}

/// A dataset as `single_values` needs it.
#[derive(Clone, Debug)]
pub struct Fetched {
    pub id: String,
    pub expr: String,
    pub source: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub series: Vec<Map<String, Value>>,
    pub step_ms: i64,
}

/// The values of one label a source's index listed over a window (`entities`).
#[derive(Clone, Debug)]
pub struct Listing {
    pub source: String,
    pub label: String,
    pub values: Vec<String>,
    pub truncated: bool,
    pub start_ms: i64,
    pub end_ms: i64,
    pub metric: Option<String>,
    pub via: String,
}

pub fn base_name(metric: &str) -> &str {
    for suffix in ["_bucket", "_count", "_sum", "_created"] {
        if let Some(b) = metric.strip_suffix(suffix) {
            return b;
        }
    }
    metric
}

fn subset(a: &[Matcher], b: &[Matcher]) -> bool {
    a.iter().all(|m| b.contains(m))
}

/// Entity labels a pooled dataset aggregated away whose pooled series hold exactly one value,
/// read from witnesses (see the Python docstring).
pub fn single_values(pooled: &Fetched, others: &[Fetched], listings: &[Listing]) -> Single {
    let read = read_selector(&pooled.expr);
    let Some(ms) = read.matchers else {
        return Single::new();
    };
    let mut names: Vec<String> = vec![];
    for m in &ms {
        if m.label == "__name__" && m.op == "=" && !names.contains(&m.value) {
            names.push(m.value.clone());
        }
    }
    if names.len() != 1 || ms.iter().any(|m| m.label == "__name__" && m.op != "=") {
        return Single::new();
    }
    let mut rest: Vec<Matcher> = vec![];
    for m in ms.iter().filter(|m| m.label != "__name__") {
        if !rest.contains(m) {
            rest.push(m.clone());
        }
    }
    let tol = pooled.step_ms.max(0);
    let (lo, hi) = (pooled.start_ms + tol, pooled.end_ms - tol);
    let mut order: Vec<String> = vec![];
    let mut seen: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut via: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut note = |label: &str, vals: Vec<String>, w: String| {
        if !seen.contains_key(label) {
            order.push(label.to_string());
        }
        seen.entry(label.to_string()).or_default().extend(vals);
        via.entry(label.to_string()).or_default().push(w);
    };
    for w in others {
        if w.id == pooled.id || w.source != pooled.source || w.series.is_empty() {
            continue;
        }
        if w.start_ms > lo || w.end_ms < hi {
            continue;
        }
        let wr = read_selector(&w.expr);
        let Some(wms) = wr.matchers else { continue };
        let mut w_names: Vec<String> = vec![];
        for m in &wms {
            if m.label == "__name__" && m.op == "=" && !w_names.contains(&m.value) {
                w_names.push(m.value.clone());
            }
        }
        let name_count = wms.iter().filter(|m| m.label == "__name__").count();
        if w_names != names || w_names.len() != name_count {
            continue;
        }
        let w_rest: Vec<Matcher> = wms.iter().filter(|m| m.label != "__name__").cloned().collect();
        if !subset(&w_rest, &rest) {
            continue;
        }
        for label in ENTITY_LABELS {
            if rest.iter().any(|m| m.label == label) {
                continue;
            }
            let vals: Vec<Option<String>> = w.series.iter().map(|lb| lb.get(label).map(py_str)).collect();
            if vals.iter().any(Option::is_none) {
                continue;
            }
            note(label, vals.into_iter().flatten().collect(), w.id.clone());
        }
    }
    let name = &names[0];
    for li in listings {
        if li.source != pooled.source || !is_entity_label(&li.label) || li.truncated {
            continue;
        }
        if li.values.is_empty() || rest.iter().any(|m| m.label == li.label) {
            continue;
        }
        if li.start_ms > lo || li.end_ms < hi {
            continue;
        }
        if let Some(m) = &li.metric
            && base_name(m) != base_name(name)
        {
            continue;
        }
        note(&li.label, li.values.clone(), li.via.clone());
    }
    let mut out = Single::new();
    for label in order {
        let vals = &seen[&label];
        if vals.len() == 1 {
            let mut v: Vec<String> = via[&label].clone();
            v.sort();
            v.dedup();
            out.insert(label.clone(), (vals.iter().next().unwrap().clone(), v));
        }
    }
    out
}

/// label -> value -> datasets that hold it.
pub type Known = BTreeMap<String, BTreeMap<String, BTreeSet<String>>>;

/// Every entity value the workspace has seen, in series labels or as an equality matcher of a
/// dataset's expression.
pub fn known_entities(
    series_by_dataset: &[(String, Vec<Map<String, Value>>)],
    exprs: &[(String, Option<String>)],
) -> Known {
    let mut out = Known::new();
    for (did, series) in series_by_dataset {
        for lb in series {
            for (k, v) in lb {
                if let Some(v) = v.as_str()
                    && is_entity_label(k)
                    && nameable(v)
                {
                    out.entry(k.clone())
                        .or_default()
                        .entry(v.into())
                        .or_default()
                        .insert(did.clone());
                }
            }
        }
    }
    for (did, expr) in exprs {
        let Some(e) = expr.as_deref().filter(|e| !e.is_empty()) else {
            continue;
        };
        for m in leaf_matchers(e) {
            if is_entity_label(&m.label) && m.op == "=" && nameable(&m.value) {
                out.entry(m.label.clone())
                    .or_default()
                    .entry(m.value.clone())
                    .or_default()
                    .insert(did.clone());
            }
        }
    }
    out
}

/// Metric names an expression reads (histogram members as their base name).
pub fn expr_metrics(expr: Option<&str>) -> BTreeSet<String> {
    let Some(e) = expr.filter(|e| !e.is_empty()) else {
        return BTreeSet::new();
    };
    leaf_matchers(e)
        .into_iter()
        .filter(|m| m.label == "__name__" && m.op == "=")
        .map(|m| base_name(&m.value).to_string())
        .collect()
}

// --- claim scope ---------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct ClaimScope {
    pub status: &'static str,
    pub named: Vec<String>,
    pub not_covered: Vec<String>,
    pub undetermined: Vec<String>,
    pub message: String,
    pub hint: String,
}

impl ClaimScope {
    pub fn to_json(&self) -> Value {
        json!({"status": self.status, "named": self.named, "not_covered": self.not_covered,
               "undetermined": self.undetermined, "message": self.message})
    }
}

fn witnessed(c: &Cover) -> bool {
    match c.kind {
        CoverKind::All | CoverKind::Any => c.parts.iter().any(witnessed),
        _ => c.kind == CoverKind::Values && !c.via.is_empty(),
    }
}

/// Entities the claim names that the evidence (`covers`: dataset -> label -> Cover, in citation
/// order) does not cover.
pub fn check_claim(
    claim: &str,
    covers: &[(String, BTreeMap<String, Cover>)],
    known: &Known,
    selector_undetermined: Option<&str>,
    metrics_of: Option<&BTreeMap<String, BTreeSet<String>>>,
) -> ClaimScope {
    let mut by_value: Vec<(String, Vec<String>)> = vec![];
    for (label, values) in known {
        for value in values.keys() {
            if mentions(claim, value) {
                match by_value.iter_mut().find(|(v, _)| v == value) {
                    Some((_, ls)) => ls.push(label.clone()),
                    None => by_value.push((value.clone(), vec![label.clone()])),
                }
            }
        }
    }
    let covered_dids: BTreeSet<&String> = covers.iter().map(|(d, _)| d).collect();
    let (mut named, mut not_covered, mut undetermined, mut where_) = (vec![], vec![], vec![], vec![]);
    let mut witnessed_by: Vec<String> = vec![];
    for (value, labels) in &by_value {
        let verdicts: Vec<Vec<Option<bool>>> = labels
            .iter()
            .map(|label| {
                covers
                    .iter()
                    .filter_map(|(_, c)| c.get(label).map(|x| x.covers(value)))
                    .collect()
            })
            .collect();
        named.extend(labels.iter().map(|label| format!("{label}=\"{value}\"")));
        if verdicts.iter().any(|v| v.contains(&Some(true))) {
            let mut direct = vec![];
            for (did, c) in covers {
                for lb in labels {
                    if let Some(x) = c.get(lb)
                        && x.covers(value) == Some(true)
                    {
                        direct.push((did, lb, x));
                    }
                }
            }
            if direct.iter().all(|(_, _, x)| witnessed(x)) {
                witnessed_by.extend(direct.iter().map(|(did, lb, x)| format!("{did}: {}", x.describe(lb))));
            }
            continue;
        }
        if verdicts.iter().any(|v| v.contains(&None)) {
            undetermined.push(format!("{}=\"{value}\"", labels[0]));
            continue;
        }
        not_covered.push(format!("{}=\"{value}\"", labels[0]));
        let mut holders: Vec<String> = labels
            .iter()
            .flat_map(|label| known[label][value].iter().cloned())
            .filter(|d| !covered_dids.contains(d))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let cited: BTreeSet<String> = covers
            .iter()
            .flat_map(|(d, _)| metrics_of.and_then(|m| m.get(d)).cloned().unwrap_or_default())
            .collect();
        if let Some(mo) = metrics_of
            && !cited.is_empty()
        {
            let same: Vec<String> = holders
                .iter()
                .filter(|d| mo.get(*d).is_some_and(|ms| !ms.is_disjoint(&cited)))
                .cloned()
                .collect();
            if !holders.is_empty() && same.is_empty() {
                where_.push(format!(
                    "no dataset of {} has {}=\"{value}\" ({} {} it for another metric, which does not cover this \
                     claim): query it by {}, or list the source's {} values over the range (entities: a single \
                     value covers pooled evidence)",
                    cited.iter().cloned().collect::<Vec<_>>().join(", "),
                    labels[0],
                    holders.join(", "),
                    if holders.len() == 1 { "has" } else { "have" },
                    labels[0],
                    labels[0]
                ));
                continue;
            }
            holders = same;
        }
        if !holders.is_empty() {
            where_.push(format!(
                "{} {} {}=\"{value}\"",
                holders.join(", "),
                if holders.len() == 1 { "has" } else { "have" },
                labels[0]
            ));
        }
    }
    let named_labels: BTreeSet<String> = named
        .iter()
        .map(|n| n.split_once('=').map_or(n.as_str(), |(a, _)| a).to_string())
        .collect();
    let cited = covers
        .iter()
        .map(|(did, c)| {
            format!(
                "{did}: {}",
                named_labels
                    .iter()
                    .filter_map(|lb| c.get(lb).map(|x| x.describe(lb)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    if !not_covered.is_empty() {
        let msg = format!(
            "the claim names {}, which its evidence does not cover (cited evidence covers: {})",
            not_covered.join(", "),
            if cited.is_empty() {
                "none of the named entities"
            } else {
                &cited
            }
        );
        return ClaimScope {
            status: "beyond_evidence",
            named,
            not_covered,
            undetermined,
            message: msg,
            hint: where_.join("; "),
        };
    }
    let mut parts = vec![];
    if !undetermined.is_empty() {
        parts.push(format!(
            "whether the evidence covers {} is not known (its expression could not be read)",
            undetermined.join(", ")
        ));
    }
    if let Some(s) = selector_undetermined.filter(|s| !s.is_empty()) {
        parts.push(s.strip_prefix("scope undetermined: ").unwrap_or(s).to_string());
    }
    if !parts.is_empty() {
        return ClaimScope {
            status: "undetermined",
            named,
            not_covered: vec![],
            undetermined,
            message: format!("scope undetermined: {}", parts.join("; ")),
            hint: String::new(),
        };
    }
    let mut message = String::new();
    if !witnessed_by.is_empty() {
        let mut uniq: Vec<String> = vec![];
        for w in witnessed_by {
            if !uniq.contains(&w) {
                uniq.push(w);
            }
        }
        message = format!("covered through a single-value witness: {}", uniq.join("; "));
    }
    ClaimScope {
        status: "covered",
        named,
        not_covered: vec![],
        undetermined: vec![],
        message,
        hint: String::new(),
    }
}

// --- hypotheses ----------------------------------------------------------------------------------

/// Concrete subjects a hypothesis statement names (entity values the workspace has seen, metric
/// names of its datasets, or catalog metric names of its sources via `is_metric`), plus its
/// scope selector's.
pub fn subjects(
    statement: &str,
    known: &Known,
    metrics: &BTreeSet<String>,
    is_metric: &dyn Fn(&str) -> bool,
    selector: Option<&str>,
) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let push = |s: String, out: &mut Vec<String>| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    for (label, values) in known {
        for v in values.keys() {
            if mentions(statement, v) {
                push(format!("{label}=\"{v}\""), &mut out);
            }
        }
    }
    let mut toks: Vec<&str> = vec![];
    for m in SUBJECT_TOKEN.find_iter(statement) {
        if !toks.contains(&m.as_str()) {
            toks.push(m.as_str());
        }
    }
    for tok in toks {
        let tok = tok.trim_end_matches(['.', ':']);
        if metrics.contains(tok) || ((tok.contains('_') || tok.contains(':')) && is_metric(tok)) {
            push(tok.to_string(), &mut out);
        }
    }
    if let Some(sel) = selector.filter(|s| !s.is_empty()) {
        for m in leaf_matchers(sel) {
            if m.op != "=" {
                continue;
            }
            if m.label == "__name__" {
                if metrics.contains(&m.value) || is_metric(&m.value) {
                    push(m.value.clone(), &mut out);
                }
            } else if known.get(&m.label).is_some_and(|vs| vs.contains_key(&m.value)) {
                push(format!("{}=\"{}\"", m.label, m.value), &mut out);
            }
        }
    }
    out
}

/// Why a hypothesis may not be marked supported yet ([] = it may). `others`: (id, status) of
/// every other hypothesis that counts; `rejected`: findings the user rejected.
pub fn support_problems(
    hypothesis_id: &str,
    subject: &[String],
    evidence_for: &[String],
    rejected: &BTreeSet<String>,
    others: &[(String, String)],
    alternatives_considered: Option<&str>,
) -> Vec<String> {
    let mut out = vec![];
    if subject.is_empty() {
        out.push(format!(
            "{hypothesis_id} names no concrete subject: a supported hypothesis says which service, resource or \
             metric it is about (a label value or metric the workspace has queried). Record a sharper hypothesis \
             naming it (hypothesis_create); a vague one does not count as a ruled-out alternative"
        ));
    }
    let standing = evidence_for.iter().filter(|f| !rejected.contains(*f)).count();
    if standing == 0 {
        out.push(format!(
            "{hypothesis_id} has no finding for it{}: record one with finding_create(hypothesis=..., stance='for')",
            if evidence_for.is_empty() {
                ""
            } else {
                " the user has not rejected"
            }
        ));
    }
    let ruled = others.iter().any(|(_, st)| st == "refuted" || st == "inconclusive");
    if !ruled && alternatives_considered.map(str::trim).unwrap_or("").is_empty() {
        out.push(
            "no alternative considered: record the competing explanation as a hypothesis and refute it (or mark \
             it inconclusive) with evidence, or pass alternatives_considered saying which alternatives you ruled \
             out and how"
                .into(),
        );
    }
    out
}

// --- sources of variation ------------------------------------------------------------------------

pub const UNDETERMINED: &str = "undetermined";

const UNTRACED: &str = "not traced to an op result, and it carries no source: what its variation is attributed to \
                        (common cause, special cause, measurement system) is undetermined";
const NONE_CITED: &str = "no cited statistic says what the variation is attributed to: if this finding reports a \
                          change or deviation, its source is undetermined (cite an op's evidence statistic, e.g. \
                          from analyze, compare_seasonal, fleet or binding_verdict)";

fn unverified(s: &str) -> String {
    format!(
        "not traced to an op result: the source {s} was supplied with the citation and no op model stands behind \
         it (principle 16), so it is shown as unverified; cite the op statistic that labels it, or source \
         undetermined"
    )
}

fn flag(evidence: usize, flag: &str, source: &str, message: String) -> Value {
    json!({"evidence": evidence, "flag": flag, "source": source, "message": message})
}

fn ops_label(found: &BTreeSet<String>) -> String {
    let mut xs: Vec<String> = found
        .iter()
        .map(|s| if s.is_empty() { "none".to_string() } else { s.clone() })
        .collect();
    xs.sort();
    xs.join(", ")
}

/// `_short`: whitespace collapsed, cut at a word boundary to `width` chars with an ellipsis.
pub fn short(method: &Value, width: usize) -> String {
    let raw = if crate::pyjson::truthy(Some(method)) {
        py_str(method)
    } else {
        String::new()
    };
    let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= width {
        return text;
    }
    let head: String = text.chars().take(width - 1).collect();
    let cut = head.rsplit_once(' ').map_or(head.as_str(), |(a, _)| a).to_string();
    format!("{cut}…")
}

/// (evidence with derived sources filled in, source flags), or the source_relabelled refusal.
/// `lookup(statistic)`: the sources ops gave it ("" = none), or None when no op emitted it.
pub fn derive_sources(
    evidence: &[Value],
    lookup: &mut dyn FnMut(&Value) -> Option<BTreeSet<String>>,
) -> Result<(Vec<Value>, Vec<Value>), String> {
    let mut ev: Vec<Value> = evidence.to_vec();
    let mut flags = vec![];
    let mut refused = vec![];
    for (i, e) in ev.iter_mut().enumerate() {
        if e.get("kind").and_then(Value::as_str) != Some("statistic") {
            continue;
        }
        let cited = e.get("source").filter(|v| crate::pyjson::truthy(Some(v))).map(py_str);
        let found = lookup(e);
        if let Some(cited) = cited {
            if let Some(f) = &found
                && f.len() == 1
                && f.iter().next() == Some(&cited)
            {
                continue;
            }
            let labelled: BTreeSet<String> = found.iter().flatten().filter(|s| !s.is_empty()).cloned().collect();
            let n = found.as_ref().map_or(0, BTreeSet::len);
            if cited == UNDETERMINED {
                if !labelled.is_empty() && n == 1 {
                    let why = format!(
                        "cited as undetermined; the op that emitted it labelled it {}",
                        ops_label(&labelled)
                    );
                    flags.push(flag(i, "source_downgraded", UNDETERMINED, why));
                }
                continue;
            }
            if labelled.is_empty() {
                flags.push(flag(i, "source_unverified", &cited, unverified(&cited)));
                continue;
            }
            let what = format!(
                "evidence[{i}] ({} {})",
                py_str(e.get("dataset").unwrap_or(&Value::Null)),
                py_repr(e.get("name").unwrap_or(&Value::Null))
            );
            if n > 1 {
                refused.push(format!(
                    "{what}: cited source {cited}, but ops gave this statistic different sources ({}), so its source \
                     is undetermined; cite it with the value and method of the op result that emitted it, or with \
                     source undetermined",
                    ops_label(found.as_ref().unwrap())
                ));
            } else {
                refused.push(format!(
                    "{what}: cited source {cited}, but the op that emitted it labelled it {} (method: {}); an op's \
                     label is a model's output and is kept as is (undetermined is never upgraded, a label is never \
                     swapped): cite it without source (taken from the op) or with source undetermined",
                    ops_label(&labelled),
                    short(e.get("method").unwrap_or(&Value::Null), 80)
                ));
            }
            continue;
        }
        let Some(found) = found else {
            if !crate::pyjson::truthy(e.get("exact")) {
                flags.push(flag(i, "source_undetermined", UNDETERMINED, UNTRACED.into()));
            }
            continue;
        };
        if found.len() > 1 {
            let why = format!(
                "ops gave this statistic different sources ({}): source undetermined; cite the op's statistic as is",
                ops_label(&found)
            );
            flags.push(flag(i, "source_undetermined", UNDETERMINED, why));
        } else if let Some(s) = found.iter().next().filter(|s| !s.is_empty()) {
            e["source"] = json!(s);
            flags.push(flag(
                i,
                "source_derived",
                s,
                format!("source {s} taken from the op result that emitted this statistic"),
            ));
        }
    }
    if !refused.is_empty() {
        return Err(format!("source_relabelled: {}.", refused.join("; ")));
    }
    let data: Vec<usize> = ev
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e.get("kind").and_then(Value::as_str), Some("panel") | Some("statistic")))
        .map(|(i, _)| i)
        .collect();
    if !data.is_empty() && flags.is_empty() && !ev.iter().any(|e| crate::pyjson::truthy(e.get("source"))) {
        flags.push(flag(data[0], "source_undetermined", UNDETERMINED, NONE_CITED.into()));
    }
    Ok((ev, flags))
}

// --- citable op statistics (hk2r) ----------------------------------------------------------------

const CITABLE_PARAMS: [&str; 5] = ["window", "at", "p", "phase", "group"];
pub const MAX_CITABLE: usize = 5;

fn cite_rank(source: &str) -> i64 {
    match source {
        "special_cause" => 0,
        "undetermined" => 1,
        "measurement_system" => 2,
        "common_cause" => 3,
        _ => 9,
    }
}

fn stat_key(e: &Value) -> (String, String, Option<f64>) {
    (
        py_str(e.get("dataset").unwrap_or(&Value::Null)),
        py_str(e.get("name").unwrap_or(&Value::Null)),
        e.get("value").and_then(Value::as_f64),
    )
}

/// Labelled op statistics a finding could cite in place of the panels it rests on.
pub fn citable_statistics(labelled: &[Value], cited: &[Value], limit: usize) -> Vec<Value> {
    let have: Vec<_> = cited
        .iter()
        .filter(|e| e.get("kind").and_then(Value::as_str) == Some("statistic"))
        .map(stat_key)
        .collect();
    let mut sorted: Vec<&Value> = labelled.iter().collect();
    sorted.sort_by_key(|s| cite_rank(s.get("source").and_then(Value::as_str).unwrap_or("")));
    let mut seen = vec![];
    let mut out = vec![];
    for st in sorted {
        let key = stat_key(st);
        if have.contains(&key) || seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let mut o = Map::new();
        for (k, v) in st.as_object().into_iter().flatten() {
            if k != "params" {
                o.insert(k.clone(), v.clone());
            }
        }
        o.insert(
            "method".into(),
            json!(short(st.get("method").unwrap_or(&Value::Null), 100)),
        );
        let params: Map<String, Value> = st
            .get("params")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter(|(k, _)| CITABLE_PARAMS.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !params.is_empty() {
            o.insert("params".into(), Value::Object(params));
        }
        out.push(Value::Object(o));
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// One line telling the caller to cite the op statistics instead of (or beside) panels.
pub fn citable_hint(stats: &[Value], undetermined: bool) -> String {
    let mut dids: Vec<String> = vec![];
    for s in stats {
        let d = py_str(&s["dataset"]);
        if !dids.contains(&d) {
            dids.push(d);
        }
    }
    let lead = if undetermined {
        "this finding's source is undetermined: a panel or annotation carries no variation source"
    } else {
        "the cited panels carry no variation source"
    };
    format!(
        "{lead}, but ops labelled statistics of {} (citable_statistics, special cause first). For a change or \
         deviation, cite the matching one in evidence as given (kind statistic, its source kept): record a new \
         finding with it, or keep this one and say its source is undetermined.",
        dids.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_reads_words() {
        assert!(mentions("errors on checkout rose", "checkout"));
        assert!(mentions("PaymentService is slow", "payment"));
        assert!(mentions("the product catalog is slow", "product-catalog"));
        assert!(!mentions("get-quote failed", "quote"));
        assert!(!mentions("the /api/checkout route", "checkout"));
        assert!(!mentions("unlike checkout, cart is slow", "checkout"));
        assert!(!mentions("a price quote was slow", "quote"));
        assert!(mentions("the quote service is slow", "quote"));
        assert!(mentions("service quote is slow", "quote"));
        assert!(mentions("service_name=\"quote\" is slow", "quote"));
        assert!(mentions("'quote' is slow", "quote"));
        assert!(!mentions("checkout's own latency was not checked", "checkout"));
        assert!(!mentions("valkey-cart is down", "cart"));
        assert!(mentions("cart-service is down", "cart"));
        assert!(mentions("QuoteService is slow", "quote"));
    }
}
