//! Infer a y-axis unit from the metric names of an expression (port of `charts/units.py`), and
//! the token walks that find raw counters and non-mergeable aggregations.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use tn_model::ValueError;

use crate::mergeability::{check_aggregation, non_aggregatable};
use crate::name_facts::{Facts, facts_from_name};

/// The catalog (or the name rules) for a metric name: Python's `Lookup = Callable[[str], Facts]`.
pub type Lookup<'a> = &'a dyn Fn(&str) -> Facts;

static TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-zA-Z_:][a-zA-Z0-9_:]*|[()]").expect("regex"));
static STRING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""[^"]*"|`[^`]*`|'"#).expect("regex"));
static BY_CLAUSE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:by|without)\s*\([^()]*\)").expect("regex"));

/// PromQL/MetricsQL keywords and function names: identifiers that are never metric names.
pub const KEYWORDS: &[&str] = &[
    "and",
    "or",
    "unless",
    "atan2",
    "by",
    "without",
    "on",
    "ignoring",
    "group_left",
    "group_right",
    "offset",
    "bool",
    "start",
    "end",
    "sum",
    "avg",
    "min",
    "max",
    "count",
    "count_values",
    "stddev",
    "stdvar",
    "topk",
    "bottomk",
    "quantile",
    "group",
    "median",
    "rate",
    "irate",
    "resets",
    "changes",
    "increase",
    "delta",
    "idelta",
    "deriv",
    "predict_linear",
    "double_exponential_smoothing",
    "runs",
    "histogram_quantile",
    "histogram_count",
    "histogram_sum",
    "histogram_fraction",
    "histogram_avg",
    "histogram_stddev",
    "histogram_stdvar",
    "abs",
    "absent",
    "absent_over_time",
    "ceil",
    "floor",
    "round",
    "clamp",
    "clamp_max",
    "clamp_min",
    "scalar",
    "sgn",
    "sign",
    "sort",
    "sort_desc",
    "sort_by_label",
    "sort_by_label_desc",
    "sqrt",
    "exp",
    "ln",
    "log2",
    "log10",
    "deg",
    "rad",
    "pi",
    "time",
    "timestamp",
    "vector",
    "year",
    "month",
    "hour",
    "minute",
    "day_of_month",
    "day_of_week",
    "day_of_year",
    "days_in_month",
    "label_replace",
    "label_join",
    "info",
    "avg_over_time",
    "sum_over_time",
    "min_over_time",
    "max_over_time",
    "count_over_time",
    "quantile_over_time",
    "stddev_over_time",
    "stdvar_over_time",
    "present_over_time",
    "last_over_time",
    "mad_over_time",
];

fn is_keyword(t: &str) -> bool {
    KEYWORDS.contains(&t)
}

/// `_STRING.sub(" ", expr)`: string literals (and stray quotes) blanked out.
fn strip_strings(expr: &str) -> String {
    STRING.replace_all(expr, " ").into_owned()
}

fn tokens(text: &str) -> Vec<&str> {
    TOKEN.find_iter(text).map(|m| m.as_str()).collect()
}

/// Rule-only unit for a metric name (the catalog's T0 naming rules).
pub fn unit_from_metric_name(name: &str) -> Option<String> {
    facts_from_name(name).unit
}

pub fn infer_unit(expr: &str, lookup: Lookup) -> Option<String> {
    infer_unit_with_provenance(expr, lookup).0
}

/// Infer the y-axis unit from every metric name in an expression: the unit when every metric
/// that carries one agrees, with the sorted, joined provenance of the claims behind it.
pub fn infer_unit_with_provenance(expr: &str, lookup: Lookup) -> (Option<String>, Option<String>) {
    let text = strip_strings(expr);
    let mut transforms: Vec<Option<&'static str>> = Vec::new();
    let mut units: BTreeSet<String> = BTreeSet::new();
    let mut provenance: BTreeSet<String> = BTreeSet::new();
    let mut prev: Option<&str> = None;
    for token in tokens(&text) {
        if token == "(" {
            transforms.push(transform_of_call(prev));
            prev = None;
        } else if token == ")" {
            transforms.pop();
            prev = None;
        } else {
            prev = Some(token);
            if !is_keyword(token) {
                let (unit, why) = unit_with_transforms(token, &transforms, lookup);
                if let Some(u) = unit {
                    units.insert(u);
                    if let Some(w) = why
                        && !w.is_empty()
                    {
                        provenance.insert(w);
                    }
                }
            }
        }
    }
    if units.len() != 1 {
        return (None, None);
    }
    let unit = units.into_iter().next();
    let why = provenance.into_iter().collect::<Vec<_>>().join(", ");
    (unit, (!why.is_empty()).then_some(why))
}

fn transform_of_call(prev: Option<&str>) -> Option<&'static str> {
    match prev {
        Some("histogram_quantile") => Some("quantile"),
        Some("rate" | "irate" | "deriv") => Some("rate"),
        _ => None,
    }
}

fn unit_with_transforms(
    name: &str,
    transforms: &[Option<&'static str>],
    lookup: Lookup,
) -> (Option<String>, Option<String>) {
    let facts = lookup(name);
    let Some(unit) = facts.unit else {
        return (None, None);
    };
    if transforms.contains(&Some("quantile")) {
        return (Some(unit), facts.unit_provenance);
    }
    if transforms.contains(&Some("rate")) && facts.kind.as_deref() == Some("counter") {
        return (Some(format!("{unit}/s")), facts.unit_provenance);
    }
    (Some(unit), facts.unit_provenance)
}

const COUNTER_SAFE: &[&str] = &[
    "rate",
    "irate",
    "increase",
    "delta",
    "idelta",
    "deriv",
    "resets",
    "changes",
    "rollup_rate",
    "rollup_increase",
    "rollup_deriv",
    "histogram_quantile",
    "histogram_count",
    "histogram_sum",
    "count_over_time",
    "absent",
];

/// Counters used outside any rate-like call: a running total, not a signal. Sorted.
pub fn raw_counters(expr: &str, lookup: Lookup) -> Vec<String> {
    let text = strip_strings(expr);
    let mut calls: Vec<Option<&str>> = Vec::new();
    let mut out: BTreeSet<String> = BTreeSet::new();
    let mut prev: Option<&str> = None;
    for token in tokens(&text) {
        if token == "(" {
            calls.push(prev);
            prev = None;
        } else if token == ")" {
            calls.pop();
            prev = None;
        } else {
            prev = Some(token);
            if !is_keyword(token)
                && lookup(token).kind.as_deref() == Some("counter")
                && !calls.iter().flatten().any(|c| COUNTER_SAFE.contains(c))
            {
                out.insert(token.to_string());
            }
        }
    }
    out.into_iter().collect()
}

/// Identifiers in an expression that could be metric names (not keywords or functions).
/// Over-approximates (label names are included); sorted.
pub fn metric_names(expr: &str) -> BTreeSet<String> {
    let text = strip_strings(expr);
    tokens(&text)
        .into_iter()
        // Python: `t not in "()"` is a substring test, true for "(" and ")" only here
        .filter(|t| *t != "(" && *t != ")" && !is_keyword(t))
        .map(str::to_string)
        .collect()
}

/// Metrics in `expr` whose catalog statistic claim says they must never be aggregated.
pub fn nonaggregatable_metrics(expr: &str, lookup: Lookup) -> Vec<String> {
    metric_names(expr)
        .into_iter()
        .filter(|m| non_aggregatable(lookup(m).statistic.as_deref()))
        .collect()
}

const MERGE_FUNCS: &[&str] = &[
    "sum",
    "avg",
    "min",
    "max",
    "stddev",
    "stdvar",
    "topk",
    "bottomk",
    "quantile",
    "count_values",
    "median",
    "group",
    "sum_over_time",
    "avg_over_time",
    "min_over_time",
    "max_over_time",
    "stddev_over_time",
    "stdvar_over_time",
    "quantile_over_time",
    "median_over_time",
    "mad_over_time",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AggregationViolation {
    pub metric: String,
    pub op: String,
    pub statistic: String,
    pub reason: Option<String>,
    pub caveat: Option<String>,
}

/// Every aggregation wrapping a metric whose catalog `statistic` cannot be combined that way.
/// `Err` is Python's ValueError for a statistic outside the mergeability table.
pub fn nonmergeable_uses(
    expr: &str,
    lookup: Lookup,
    override_: bool,
) -> Result<Vec<AggregationViolation>, ValueError> {
    let stripped = strip_strings(expr);
    let text = BY_CLAUSE.replace_all(&stripped, " ").into_owned();
    let mut calls: Vec<Option<&str>> = Vec::new();
    let mut out = Vec::new();
    let mut prev: Option<&str> = None;
    for token in tokens(&text) {
        if token == "(" {
            calls.push(prev);
            prev = None;
        } else if token == ")" {
            calls.pop();
            prev = None;
        } else {
            prev = Some(token);
            if is_keyword(token) {
                continue;
            }
            let Some(statistic) = lookup(token).statistic else {
                continue;
            };
            let Some(op) = calls
                .iter()
                .rev()
                .flatten()
                .find(|c| MERGE_FUNCS.contains(c))
            else {
                continue;
            };
            let check = check_aggregation(&statistic, op, override_)?;
            if check.forbidden {
                out.push(AggregationViolation {
                    metric: token.to_string(),
                    op: op.to_string(),
                    statistic,
                    reason: check.reason,
                    caveat: check.caveat,
                });
            }
        }
    }
    Ok(out)
}
