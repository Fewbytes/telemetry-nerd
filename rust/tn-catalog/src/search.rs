//! Compact, Claude-facing views over the catalog: search rows and the name-group overview
//! (port of `catalog/search.py`).

use std::collections::{BTreeSet, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::models::CatalogEntry;
use crate::pyx::{py_str, repr_list, repr_str};
use crate::relations::suggestion;

/// fields shown per row (with the origin that wins each)
pub const KEY_FIELDS: [&str; 4] = ["type", "unit", "role", "bounds"];
/// origins that have actually interpreted a metric
pub const INTERPRETING: [&str; 3] = ["pack", "claude", "user"];

const SIGNAL_WORDS: [(&[&str], &str, &str); 6] = [
    (&["latency", "duration", "slow", "elapsed"], "RED", "duration"),
    (&["error", "failure", "fault"], "RED", "errors"),
    (&["rate", "throughput", "traffic"], "RED", "rate"),
    (&["queue", "backlog", "lag", "wait"], "USE", "saturation"),
    (&["utilization", "usage", "busy", "capacity"], "USE", "utilization"),
    (&["concurrency", "inflight", "active"], "littles_law", "concurrency"),
];
const INSTRUMENTATION_WHERE: &str = "name the service or component this question is about (entities(kind=\"service\") lists \
    candidates) and add the metric in its instrumentation; check binding_suggest first in case \
    an existing metric already fills this role under another name. `name_template`'s {key} \
    is a placeholder for that service/instance name, slugified (lower_snake_case)";

/// `node_cpu_seconds_total` -> `node_cpu`; `up` -> `up`.
pub fn family_prefix(metric: &str) -> String {
    let parts: Vec<&str> = metric.split('_').collect();
    if parts.len() > 2 {
        parts[..2].join("_")
    } else {
        metric.to_string()
    }
}

/// Someone (pack, Claude, user) has said what this metric is for, and nothing disagrees.
pub fn reviewed(entry: &CatalogEntry) -> bool {
    entry
        .fields
        .get("role")
        .is_some_and(|r| INTERPRETING.contains(&r.origin.as_str()))
        && entry.conflicts().is_empty()
}

pub fn row(entry: &CatalogEntry, hot: bool) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("metric".into(), json!(entry.metric));
    for f in KEY_FIELDS {
        if let Some(c) = entry.fields.get(f) {
            out.insert(f.into(), c.value.clone());
        }
    }
    let origins: Map<String, Value> = KEY_FIELDS
        .iter()
        .filter_map(|f| entry.fields.get(*f).map(|c| (f.to_string(), json!(c.origin))))
        .collect();
    out.insert("origins".into(), Value::Object(origins));
    let conflicts = entry.conflicts();
    if !conflicts.is_empty() {
        let mut ks: Vec<&String> = conflicts.keys().collect();
        ks.sort();
        out.insert("conflicts".into(), json!(ks));
    }
    out.insert("reviewed".into(), json!(reviewed(entry)));
    if hot {
        out.insert("hot".into(), json!(true));
    }
    out
}

pub const STOPWORDS: [&str; 20] = [
    "a", "an", "and", "the", "of", "for", "per", "in", "on", "by", "to", "or", "with", "from", "at", "is", "are",
    "metric", "metrics", "series",
];

const SYNONYMS: [&str; 13] = [
    "duration latency elapsed",
    "request call",
    "error failure fail failed fault",
    "memory mem",
    "utilization usage util",
    "connection conn",
    "transaction tx",
    "size byte",
    "count total number",
    "rpc grpc",
    "db database sql",
    "service svc",
    "server srv",
];

fn synonyms(word: &str) -> Vec<&'static str> {
    SYNONYMS
        .iter()
        .map(|g| g.split(' ').collect::<Vec<_>>())
        .find(|g| g.contains(&word))
        .unwrap_or_default()
}

static CAMEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([a-z0-9])([A-Z])").unwrap());
static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-z0-9]+").unwrap());

/// Plural to singular, enough for metric words.
fn stem(word: &str) -> String {
    let n = word.chars().count();
    if n > 4 && word.ends_with("ies") {
        return format!("{}y", &word[..word.len() - 3]);
    }
    if n > 3 && word.ends_with('s') && !word.ends_with("ss") {
        return word[..word.len() - 1].to_string();
    }
    word.to_string()
}

fn words(text: &str) -> Vec<String> {
    let spaced = CAMEL.replace_all(text, "$1 $2").to_lowercase();
    SPLIT
        .split(&spaced)
        .filter(|t| !t.is_empty())
        .map(String::from)
        .collect()
}

/// Words of a metric name, a dotted semconv name or a HELP text: lower-cased and singular.
pub fn tokens(text: &str) -> Vec<String> {
    words(text).iter().map(|t| stem(t)).collect()
}

pub fn query_terms(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let terms: Vec<String> = words(query)
        .iter()
        .filter(|t| !STOPWORDS.contains(&t.as_str()))
        .map(|t| stem(t))
        .filter(|t| seen.insert(t.clone()))
        .collect();
    if terms.is_empty() { tokens(query) } else { terms }
}

fn hits(term: &str, words: &HashSet<String>) -> bool {
    if words.contains(term) || synonyms(term).iter().any(|s| words.contains(*s)) {
        return true;
    }
    term.chars().count() >= 3 && words.iter().any(|w| w.starts_with(term))
}

fn score(entry: &CatalogEntry, q: &str, terms: &[String]) -> (usize, usize) {
    let name: HashSet<String> = tokens(&entry.metric).into_iter().collect();
    let mut descs: Vec<String> = entry
        .claims
        .get("description")
        .map(|cs| cs.iter().map(|c| py_str(&c.value)).collect())
        .unwrap_or_default();
    if descs.is_empty()
        && let Some(d) = entry.fields.get("description")
    {
        descs.push(py_str(&d.value));
    }
    let desc = descs.join(" ");
    let words: HashSet<String> = if desc.is_empty() {
        HashSet::new()
    } else {
        tokens(&desc).into_iter().collect()
    };
    let (mut matched, mut weight) = (0, 0);
    for t in terms {
        if hits(t, &name) {
            matched += 1;
            weight += 2;
        } else if hits(t, &words) {
            matched += 1;
            weight += 1;
        }
    }
    if entry.metric.to_lowercase().contains(q) || (!desc.is_empty() && desc.to_lowercase().contains(q)) {
        matched = terms.len();
        weight += 3;
    }
    (matched, weight)
}

fn signal_guesses(terms: &[String]) -> Vec<(&'static str, &'static str, String)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for t in terms {
        for (words, kind, role) in SIGNAL_WORDS {
            if words.contains(&t.as_str()) && seen.insert((kind, role)) {
                out.push((kind, role, t.clone()));
            }
        }
    }
    out
}

/// Catalog rows matching `query` word by word (plurals, synonyms, prefixes); the best partial
/// matches when nothing matches every word. Ranked: hot, then match weight, then name.
pub fn search(
    entries: &[CatalogEntry],
    hot: &BTreeSet<String>,
    query: Option<&str>,
    prefix: Option<&str>,
    needs_review: bool,
    limit: usize,
    source: Option<&str>,
) -> Map<String, Value> {
    let q: String = query
        .filter(|s| !s.is_empty())
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    let has_q = !q.is_empty();
    let terms: Vec<String> = if has_q { query_terms(&q) } else { Vec::new() };
    let mut pool = 0;
    let mut scored: Vec<(&CatalogEntry, usize, usize)> = Vec::new();
    for e in entries {
        if prefix.is_some_and(|p| !p.is_empty() && !e.metric.starts_with(p)) {
            continue;
        }
        if needs_review && reviewed(e) {
            continue;
        }
        pool += 1;
        let (m, w) = if has_q { score(e, &q, &terms) } else { (0, 0) };
        scored.push((e, m, w));
    }
    let mut full: Vec<(&CatalogEntry, usize, usize)> = scored
        .iter()
        .copied()
        .filter(|x| !has_q || x.1 == terms.len())
        .collect();
    let mut partial = false;
    if has_q && full.is_empty() && terms.len() > 1 {
        let need = 1.max(crate::pyx::ceil_div(terms.len() as i64, 2) as usize);
        full = scored.iter().copied().filter(|x| x.1 >= need).collect();
        partial = true;
    }
    full.sort_by(|a, b| {
        (
            !hot.contains(&a.0.metric),
            std::cmp::Reverse(a.1),
            std::cmp::Reverse(a.2),
            &a.0.metric,
        )
            .cmp(&(
                !hot.contains(&b.0.metric),
                std::cmp::Reverse(b.1),
                std::cmp::Reverse(b.2),
                &b.0.metric,
            ))
    });
    let shown = &full[..full.len().min(limit)];
    let mut out = Map::new();
    out.insert("total".into(), json!(full.len()));
    out.insert("returned".into(), json!(shown.len()));
    let results: Vec<Value> = shown
        .iter()
        .map(|(e, m, _)| {
            let mut r = row(e, hot.contains(&e.metric));
            if partial {
                r.insert("matched".into(), json!(format!("{m}/{}", terms.len())));
            }
            Value::Object(r)
        })
        .collect();
    out.insert("results".into(), json!(results));
    if has_q {
        out.insert("terms".into(), json!(terms));
    }
    if partial && !shown.is_empty() {
        out.insert("match".into(), json!("partial"));
        out.insert(
            "note".into(),
            json!(format!(
                "no catalogued metric matches every word of {}; these match at least half \
                 (see `matched`). Check the names before using them.",
                repr_str(query.unwrap_or(""))
            )),
        );
    }
    if full.is_empty() {
        let where_ = source
            .filter(|s| !s.is_empty())
            .map(|s| format!(" in source {}", repr_str(s)))
            .unwrap_or_default();
        let mut parts = Vec::new();
        if has_q {
            parts.push(format!("words {}", repr_list(&terms)));
        }
        if let Some(p) = prefix.filter(|p| !p.is_empty()) {
            parts.push(format!("prefix {}", repr_str(p)));
        }
        if needs_review {
            parts.push("needs_review".into());
        }
        let what = if parts.is_empty() {
            "the filters".to_string()
        } else {
            parts.join(" and ")
        };
        let mut note = format!(
            "no catalogued metric matches {what}{where_} (searched names and descriptions of {pool} metrics, \
             with plurals, synonyms and prefixes). This says what the catalog holds, not what the source \
             emits: an absent name is not evidence that a service or signal is absent. Try other words or a \
             prefix, `entities` for which services report which metric families, or source_learn if the \
             catalog may be stale."
        );
        let guesses = signal_guesses(&terms);
        let filtered = prefix.is_some_and(|p| !p.is_empty()) || needs_review;
        if has_q && !filtered && !guesses.is_empty() {
            let candidates: Vec<Value> = guesses
                .iter()
                .map(|(kind, role, term)| {
                    let s = suggestion(kind, role).expect("every signal word names a role");
                    json!({
                        "model": format!("{kind}.{role}"),
                        "matched_word": term,
                        "name_template": s.name,
                        "type": s.r#type,
                        "why": s.why,
                    })
                })
                .collect();
            out.insert(
                "suggest_instrumentation".into(),
                json!({"candidates": candidates, "where": INSTRUMENTATION_WHERE}),
            );
            note.push_str(
                " The words resemble a model signal (see `suggest_instrumentation`), worth \
                 instrumenting if nothing already covers it under another name.",
            );
        }
        // the note goes where Python's dict puts it: after terms (and before the suggestion)
        let sugg = out.shift_remove("suggest_instrumentation");
        out.insert("note".into(), json!(note));
        if let Some(s) = sugg {
            out.insert("suggest_instrumentation".into(), s);
        }
    }
    out
}

/// Metric families (by name prefix), the least-reviewed and largest first.
pub fn overview(entries: &[CatalogEntry], top: usize) -> Vec<Value> {
    let mut fam: IndexMap<String, Vec<bool>> = IndexMap::new();
    for e in entries {
        fam.entry(family_prefix(&e.metric)).or_default().push(reviewed(e));
    }
    let mut rows: Vec<(String, usize, usize)> = fam
        .into_iter()
        .map(|(f, r)| {
            let n = r.len();
            (f, n, r.iter().filter(|x| **x).count())
        })
        .collect();
    rows.sort_by(|a, b| (std::cmp::Reverse(a.1 - a.2), &a.0).cmp(&(std::cmp::Reverse(b.1 - b.2), &b.0)));
    rows.into_iter()
        .take(top)
        .map(|(f, n, r)| json!({"family": f, "metrics": n, "reviewed": r}))
        .collect()
}
