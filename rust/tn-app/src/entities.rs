//! entities (port of `core/entity_ops.py`, bead rbz): which services (instances, namespaces,
//! nodes) a source knows, which metric families each reports, and whether each reported
//! recently.
//!
//! Cheap by construction: label-value listings from the source's index (no samples are read),
//! one per candidate label plus one per listed value, all bounded and cached for a minute (per
//! App, in memory). Honest about coverage: an entity appears only through the labels searched,
//! in series with samples inside the window, so the result names the labels searched, those
//! absent, and what was cut off. Every non-empty listing is stored (`label_listings`, q1p): a
//! finding over pooled evidence may cite a single value as its witness.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use futures::future::try_join_all;
use rusqlite::params;
use serde_json::{Map, Value, json};
use tn_catalog::pyx::repr_list;
use tn_catalog::search::family_prefix;
use tn_model::pytext::re_escape;
use tn_sources::SourceError;
use tn_sources::promql::PromQlSource;

use crate::app::App;
use crate::error::{AppError, Result};
use crate::pyjson::{self, repr_str};
use crate::time::{TimeRange, format_duration, iso, parse_duration, parse_time};

/// identifying labels per entity kind, most specific convention first (OTel resource attributes
/// as Prometheus labels, then Prometheus/Kubernetes conventions); sorted by kind
const KIND_LABELS: &[(&str, &[&str])] = &[
    (
        "instance",
        &[
            "service_instance_id",
            "instance",
            "k8s_pod_name",
            "pod",
            "host_name",
            "host",
        ],
    ),
    ("namespace", &["service_namespace", "k8s_namespace_name", "namespace"]),
    ("node", &["k8s_node_name", "node", "nodename", "host_name", "host"]),
    (
        "service",
        &[
            "service_name",
            "service",
            "app",
            "app_kubernetes_io_name",
            "k8s_deployment_name",
            "k8s_statefulset_name",
            "k8s_daemonset_name",
            "container",
            "job",
        ],
    ),
];
pub const MAX_VALUES: i64 = 50;
const MAX_METRICS_SHOWN: usize = 25;
const CACHE_TTL_MS: i64 = 60_000;

/// The model a kind of entity is usually judged with (binding_suggest kind).
fn kind_model(kind: &str) -> Option<&'static str> {
    match kind {
        "service" => Some("RED"),
        "instance" | "node" => Some("USE"),
        _ => None,
    }
}

type Key = (String, String, Option<String>, Option<String>, i64, i64, i64, i64);

/// The one-minute answer cache, keyed as Python keys it.
#[derive(Default)]
pub struct EntityCache(Mutex<HashMap<Key, (i64, Value)>>);

/// The arguments of the `entities` tool.
pub struct EntitiesArgs {
    pub source: String,
    pub kind: String,
    pub label: Option<String>,
    pub metric: Option<String>,
    pub window: String,
    pub recent: String,
    pub end: String,
    pub limit: i64,
}

/// A classic histogram's series (`x_bucket`, `x_count`, `x_sum`) stand for `x`.
pub fn base_name(metric: &str) -> &str {
    for suffix in ["_bucket", "_count", "_sum", "_created"] {
        if let Some(b) = metric.strip_suffix(suffix) {
            return b;
        }
    }
    metric
}

fn quote(v: &str) -> String {
    v.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Series of one metric, a histogram's member series included.
pub fn metric_matcher(metric: &str) -> String {
    format!(
        "{{__name__=~\"{}(?:_bucket|_count|_sum)?\"}}",
        re_escape(base_name(metric))
    )
}

fn with_label(selector: Option<&str>, label: &str, value: &str) -> String {
    let eq = format!("{label}=\"{}\"", quote(value));
    match selector {
        None => format!("{{{eq}}}"),
        Some(s) => format!("{},{eq}}}", &s[..s.len() - 1]),
    }
}

/// `^[a-zA-Z_][a-zA-Z0-9_]*$` as Python matches it (`$` also matches before a final newline).
fn is_label_name(s: &str) -> bool {
    let s = s.strip_suffix('\n').unwrap_or(s);
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `entities`: validate, answer from the cache within a minute, else list and cache.
pub async fn entities(app: &Arc<App>, a: EntitiesArgs) -> Result<Value> {
    let Some(labels) = KIND_LABELS.iter().find(|(k, _)| *k == a.kind).map(|(_, l)| *l) else {
        let kinds: Vec<&str> = KIND_LABELS.iter().map(|(k, _)| *k).collect();
        return Err(AppError::invalid(format!(
            "kind must be one of {}, got {}",
            repr_list(&kinds),
            repr_str(&a.kind)
        )));
    };
    if let Some(l) = &a.label
        && !is_label_name(l)
    {
        return Err(AppError::invalid(format!("{} is not a label name", repr_str(l))));
    }
    let src = app.source(&a.source)?;
    if src.as_any().downcast_ref::<PromQlSource>().is_none() {
        return Err(AppError::Source(SourceError::hinted(
            format!("source {} cannot list label values", repr_str(&a.source)),
            "query one metric with `sum by (<label>) (...)` instead",
        )));
    }
    let now = app.now_ms();
    let end_ms = parse_time(&a.end, now)?;
    let win_ms = parse_duration(&a.window)?;
    let recent_ms = parse_duration(&a.recent)?;
    if win_ms <= 0 || !(0 < recent_ms && recent_ms <= win_ms) {
        return Err(AppError::invalid(
            "window must be positive and recent at most the window",
        ));
    }
    let limit = a.limit.clamp(1, MAX_VALUES) as usize;
    let key: Key = (
        a.source.clone(),
        a.kind.clone(),
        a.label.clone(),
        a.metric.clone(),
        win_ms,
        recent_ms,
        end_ms.div_euclid(CACHE_TTL_MS),
        limit as i64,
    );
    let hit = app.entity_cache.0.lock().ok().and_then(|c| {
        c.get(&key)
            .filter(|(at, _)| now - at < CACHE_TTL_MS)
            .map(|(_, v)| v.clone())
    });
    if let Some(Value::Object(mut out)) = hit {
        out.insert("cached".into(), Value::Bool(true));
        return Ok(Value::Object(out));
    }
    let searched: Vec<String> = match &a.label {
        Some(l) => vec![l.clone()],
        None => labels.iter().map(|l| l.to_string()).collect(),
    };
    let prom = src.as_any().downcast_ref::<PromQlSource>().expect("checked above");
    let out = run(app, prom, &a, &searched, end_ms, win_ms, recent_ms, limit).await?;
    if let Ok(mut c) = app.entity_cache.0.lock() {
        c.retain(|_, (at, _)| now - *at < CACHE_TTL_MS);
        c.insert(key, (now, out.clone()));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn run(
    app: &Arc<App>,
    src: &PromQlSource,
    a: &EntitiesArgs,
    searched: &[String],
    end_ms: i64,
    win_ms: i64,
    recent_ms: i64,
    limit: usize,
) -> Result<Value> {
    let rng = TimeRange {
        start_ms: end_ms - win_ms,
        end_ms,
    };
    // an empty metric is no metric (Python's truthiness), but it stays in the cache key
    let metric = a.metric.as_deref().filter(|m| !m.is_empty());
    let sel = metric.map(metric_matcher);
    let match_: Vec<String> = sel.iter().cloned().collect();
    // one listing per candidate label; `limit + 1` tells "more" from "exactly limit"
    let found = try_join_all(
        searched
            .iter()
            .map(|lb| src.label_values(lb, &match_, Some(rng), Some(limit + 1))),
    )
    .await?;
    let values: Vec<(&String, Vec<String>)> = searched.iter().zip(found).filter(|(_, v)| !v.is_empty()).collect();
    record_listings(app, &a.source, &values, limit, rng, a.metric.clone()).await?;
    let labels: Vec<Value> = values
        .iter()
        .map(|(lb, v)| {
            json!({
                "label": lb,
                "values": v.len().min(limit),
                "truncated": v.len() > limit,
                "sample": &v[..v.len().min(10)],
            })
        })
        .collect();
    let window = [iso(rng.start_ms), iso(rng.end_ms)];
    let mut base = Map::new();
    base.insert("source".into(), json!(a.source));
    base.insert("kind".into(), json!(a.kind));
    base.insert("window".into(), json!(window));
    base.insert("recent".into(), json!(format_duration(recent_ms)));
    if let Some(m) = metric {
        base.insert("metric".into(), json!(m));
    }
    base.insert("labels".into(), Value::Array(labels));
    let present: HashSet<&str> = values.iter().map(|(lb, _)| lb.as_str()).collect();
    let mut coverage = Map::new();
    coverage.insert("searched_labels".into(), json!(searched));
    coverage.insert(
        "absent_labels".into(),
        json!(
            searched
                .iter()
                .filter(|lb| !present.contains(lb.as_str()))
                .collect::<Vec<_>>()
        ),
    );
    coverage.insert(
        "note".into(),
        json!(
            "Entities are listed only through the labels searched and only from series with samples in the \
             window. An entity named by another label, or silent for the whole window, is not listed: say 'not \
             found under these labels in this window', never 'does not exist'."
        ),
    );
    if values.is_empty() {
        let wher = metric.map(|m| format!(" of {}", repr_str(m))).unwrap_or_default();
        let note = format!(
            "no series{wher} in source {} carries any of the labels {} in {}..{}. Absence of evidence is not \
             evidence of absence: try `label=` with this source's own identity label, a longer window, or \
             catalog_search for the signal.",
            repr_str(&a.source),
            repr_list(searched),
            window[0],
            window[1]
        );
        base.insert("entities".into(), json!([]));
        base.insert("coverage".into(), Value::Object(coverage));
        base.insert("note".into(), json!(note));
        return Ok(Value::Object(base));
    }
    // the first searched label with values (values keep the searched order)
    let (primary, all) = (values[0].0.clone(), &values[0].1);
    let names = &all[..all.len().min(limit)];
    let recent_rng = TimeRange {
        start_ms: end_ms - recent_ms,
        end_ms,
    };
    let active: HashSet<String> = src
        .label_values(&primary, &match_, Some(recent_rng), Some(all.len() + 1))
        .await?
        .into_iter()
        .collect();
    let per_value = try_join_all(names.iter().map(|v| async {
        let m = [with_label(sel.as_deref(), &primary, v)];
        src.label_values("__name__", &m, Some(rng), None).await
    }))
    .await?;
    let model = kind_model(&a.kind);
    let bindings = match model {
        Some(m) => {
            let (source, m, label) = (a.source.clone(), m.to_string(), primary.clone());
            app.blocking(move |x| bindings_on(x, &source, &m, &label)).await?
        }
        None => Vec::new(),
    };
    let rows: Vec<Value> = names
        .iter()
        .zip(&per_value)
        .map(|(v, metrics)| entity_row(&primary, v, metrics, active.contains(v), model, &bindings))
        .collect();
    if names.iter().any(|v| !active.contains(v)) {
        coverage.insert(
            "silent".into(),
            json!(format!(
                "active_recent=false: samples in the window but none in the last {}. Silent is not healthy and \
                 not gone (principle 9).",
                format_duration(recent_ms)
            )),
        );
    }
    if all.len() > limit {
        coverage.insert(
            "truncated".into(),
            json!(format!("only the first {limit} values of {primary} are listed")),
        );
    }
    base.insert("primary_label".into(), json!(primary));
    base.insert("entities".into(), Value::Array(rows));
    base.insert("coverage".into(), Value::Object(coverage));
    Ok(Value::Object(base))
}

/// `Store.record_listing` for every non-empty listing (q1p): the values listed (sorted), whether
/// the listing was cut off, its window and metric.
async fn record_listings(
    app: &Arc<App>,
    source: &str,
    values: &[(&String, Vec<String>)],
    limit: usize,
    rng: TimeRange,
    metric: Option<String>,
) -> Result<()> {
    if values.is_empty() {
        return Ok(());
    }
    let rows: Vec<(String, Vec<String>, bool)> = values
        .iter()
        .map(|(lb, v)| ((*lb).clone(), v[..v.len().min(limit)].to_vec(), v.len() > limit))
        .collect();
    let source = source.to_string();
    app.blocking(move |x| {
        let ts = x.now_ms();
        x.global(|con| {
            for (label, mut vals, truncated) in rows {
                vals.sort();
                con.execute(
                    "INSERT INTO label_listings (source, label, metric, start_ms, end_ms, label_values, \
                     truncated, ts_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (source, label, metric, start_ms, end_ms) DO UPDATE SET \
                     label_values = excluded.label_values, truncated = excluded.truncated, \
                     ts_ms = excluded.ts_ms",
                    params![
                        source,
                        label,
                        metric.clone().unwrap_or_default(),
                        rng.start_ms,
                        rng.end_ms,
                        pyjson::dumps(&json!(vals)),
                        truncated as i64,
                        ts
                    ],
                )
                .map_err(|e| AppError::Internal(format!("label_listings: {e}")))?;
            }
            Ok(())
        })
    })
    .await
}

struct Fit {
    id: Value,
    metrics: BTreeSet<String>,
}

/// binding_suggest proposals joined on `label`, with the metrics each role uses.
fn bindings_on(app: &App, source: &str, model: &str, label: &str) -> Result<Vec<Fit>> {
    let res = app.binding_suggest(source, Some(model), None, 1000, "catalog")?;
    let mut out = Vec::new();
    for s in res["suggestions"].as_array().into_iter().flatten() {
        let joined = s["join_on"]
            .as_array()
            .is_some_and(|j| j.iter().any(|x| x.as_str() == Some(label)));
        if !joined {
            continue;
        }
        let metrics = s["roles"]
            .as_object()
            .into_iter()
            .flat_map(|o| o.values())
            .filter_map(|m| m.as_str().filter(|m| !m.is_empty()).map(String::from))
            .collect();
        out.push(Fit {
            id: s["id"].clone(),
            metrics,
        });
    }
    Ok(out)
}

/// One entity: its metric families, and the binding proposals its series fit.
fn entity_row(
    label: &str,
    value: &str,
    metrics: &[String],
    active: bool,
    model: Option<&str>,
    bindings: &[Fit],
) -> Value {
    let bases: Vec<&str> = metrics
        .iter()
        .map(|m| base_name(m))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let families: BTreeSet<String> = bases.iter().map(|b| family_prefix(b)).collect();
    let mut row = Map::new();
    row.insert("label".into(), json!(label));
    row.insert("value".into(), json!(value));
    row.insert("active_recent".into(), json!(active));
    row.insert("families".into(), json!(families));
    row.insert("metrics".into(), json!(&bases[..bases.len().min(MAX_METRICS_SHOWN)]));
    if bases.len() > MAX_METRICS_SHOWN {
        row.insert("metrics_more".into(), json!(bases.len() - MAX_METRICS_SHOWN));
    }
    if let Some(model) = model {
        let names: HashSet<&str> = metrics
            .iter()
            .map(String::as_str)
            .chain(bases.iter().copied())
            .collect();
        let fits: Vec<&Fit> = bindings
            .iter()
            .filter(|b| b.metrics.iter().any(|m| names.contains(m.as_str())))
            .collect();
        row.insert(
            "bindings".into(),
            Value::Array(fits.iter().map(|b| b.id.clone()).collect()),
        );
        if !fits.is_empty() {
            row.insert(
                "next".into(),
                json!(format!("binding_suggest(kind=\"{model}\", key=\"{value}\")")),
            );
        }
    }
    Value::Object(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_matchers() {
        assert_eq!(base_name("x_bucket"), "x");
        assert_eq!(base_name("x_total"), "x_total");
        assert_eq!(
            metric_matcher("a.b_count"),
            "{__name__=~\"a\\.b(?:_bucket|_count|_sum)?\"}"
        );
        assert_eq!(with_label(None, "job", "a\"b"), "{job=\"a\\\"b\"}");
        assert_eq!(
            with_label(Some("{__name__=~\"x\"}"), "job", "a"),
            "{__name__=~\"x\",job=\"a\"}"
        );
        assert!(is_label_name("_a1") && !is_label_name("1a") && !is_label_name("a-b") && !is_label_name(""));
    }
}
