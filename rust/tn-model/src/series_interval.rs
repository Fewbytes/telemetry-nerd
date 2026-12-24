//! The series interval one query is read at (pure parts of `core/series_interval.py`, bead
//! iui2): the coarsest of the expression's metrics' own intervals on a source whose jobs differ,
//! the source's when any is unknown. The probes are the caller's (`spacing`).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::claim_scope::{Node, parse_expr};
use crate::time::format_duration;

/// uncached metrics probed per query; an expression with more is read at the source's interval
pub const MAX_SPACING_PROBES: usize = 4;

/// The metric names every selector of `expr` reads (sorted), or None and why not.
pub fn expr_metrics(expr: &str) -> (Option<Vec<String>>, String) {
    let node = match parse_expr(expr) {
        Ok(n) => n,
        Err(e) => return (None, format!("the expression is not read ({})", e.0)),
    };
    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut stack: Vec<&Node> = vec![&node];
    while let Some(n) = stack.pop() {
        match n {
            Node::BinOp { left, right, .. } => {
                stack.push(left);
                stack.push(right);
            }
            Node::Leaf { expr, matchers } => {
                let exact: Vec<&String> = matchers
                    .iter()
                    .filter(|m| m.label == "__name__" && m.op == "=")
                    .map(|m| &m.value)
                    .collect();
                if exact.len() != 1 {
                    return (None, format!("selector {expr} names no single metric"));
                }
                names.insert(exact[0].clone());
            }
            Node::Num => {}
            Node::Opaque { why } => {
                return (None, format!("part of the expression is not read ({why})"));
            }
        }
    }
    if names.is_empty() {
        return (None, "the expression reads no metric".into());
    }
    (Some(names.into_iter().collect()), String::new())
}

/// `PromQLSource.metric_spacing`'s answer for one metric.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetricSpacing {
    /// the coarsest learned interval of the jobs its series are in; None: unknown
    pub ms: Option<i64>,
    /// the jobs it was taken from, or why it is unknown
    pub why: String,
}

/// How the series interval was chosen (`basis` "source" or "metrics").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provenance {
    pub series_interval: String,
    pub basis: String,
    /// basis "metrics": metric -> "<interval> (<why>)", sorted by metric
    pub by_metric: Option<Vec<(String, String)>>,
    pub why: String,
}

impl Provenance {
    /// The dict Python returns, in its key order.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("series_interval".into(), json!(self.series_interval));
        m.insert("basis".into(), json!(self.basis));
        if let Some(by) = &self.by_metric {
            let o: Map<String, Value> = by.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            m.insert("by_metric".into(), Value::Object(o));
        }
        m.insert("why".into(), json!(self.why));
        Value::Object(m)
    }
}

/// `mixed(src)`: learned resolution, per-metric probes, and jobs at different intervals.
pub fn mixed(
    resolution_origin: Option<&str>,
    can_probe: bool,
    job_resolution_ms: &BTreeMap<String, i64>,
) -> bool {
    let distinct: BTreeSet<&i64> = job_resolution_ms.values().collect();
    resolution_origin == Some("learned") && can_probe && distinct.len() > 1
}

/// `query_series_interval` without the I/O: `is_mixed` is `mixed(src)`, `cached(m)` tells
/// whether a metric's spacing is cached, `spacing(m)` probes it (called for every metric, in
/// name order, once the uncached ones are within `MAX_SPACING_PROBES`).
pub fn query_series_interval(
    source_ms: i64,
    is_mixed: bool,
    job_resolution_ms: &BTreeMap<String, i64>,
    expr: &str,
    cached: &dyn Fn(&str) -> bool,
    spacing: &mut dyn FnMut(&str) -> MetricSpacing,
) -> (i64, Option<Provenance>) {
    if !is_mixed {
        return (source_ms, None);
    }
    let by_job: Vec<String> = job_resolution_ms
        .iter()
        .map(|(j, v)| {
            format!(
                "{} {}",
                if j.is_empty() { "(no job label)" } else { j },
                format_duration(*v)
            )
        })
        .collect();
    let by_job = by_job.join(", ");
    let fallback = |why: String| {
        (
            source_ms,
            Some(Provenance {
                series_interval: format_duration(source_ms),
                basis: "source".into(),
                by_metric: None,
                why: format!("the source's coarsest job ({by_job}): {why}"),
            }),
        )
    };
    let (names, why) = expr_metrics(expr);
    let Some(names) = names else {
        return fallback(why);
    };
    let uncached = names.iter().filter(|m| !cached(m)).count();
    if uncached > MAX_SPACING_PROBES {
        return fallback(format!(
            "{uncached} metrics not measured yet, more than {MAX_SPACING_PROBES} per query"
        ));
    }
    let found: Vec<MetricSpacing> = names.iter().map(|m| spacing(m)).collect();
    for (m, sp) in names.iter().zip(&found) {
        if sp.ms.is_none() {
            return fallback(format!("{m}: {}", sp.why));
        }
    }
    let coarsest = found
        .iter()
        .filter_map(|sp| sp.ms)
        .max()
        .unwrap_or(source_ms);
    let ms = coarsest.min(source_ms);
    let by_metric = names
        .iter()
        .zip(&found)
        .map(|(m, sp)| {
            (
                m.clone(),
                format!("{} ({})", format_duration(sp.ms.unwrap_or(0)), sp.why),
            )
        })
        .collect();
    (
        ms,
        Some(Provenance {
            series_interval: format_duration(ms),
            basis: "metrics".into(),
            by_metric: Some(by_metric),
            why: format!(
                "the coarsest of the expression's metrics; the source's jobs differ ({by_job})"
            ),
        }),
    )
}

/// The panel's `series_interval` note (severity info, source validator): its message.
pub fn interval_note(provenance: Option<&Provenance>) -> Option<String> {
    let p = provenance?;
    let every = &p.series_interval;
    Some(match (&p.basis[..], &p.by_metric) {
        ("metrics", Some(by)) => {
            let metrics: Vec<String> = by.iter().map(|(m, v)| format!("{m} {v}")).collect();
            format!(
                "Read at a {every} series interval, {}: {}.",
                p.why,
                metrics.join("; ")
            )
        }
        _ => format!("Read at a {every} series interval, {}.", p.why),
    })
}
