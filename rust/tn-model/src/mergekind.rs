//! How the buckets of a query combine across time (port of `analysis/mergekind.py`, bead 7jme),
//! plus the catalog-driven aggregation guard `nonmergeable_uses` (port of `charts/units.py`
//! with the parts of `charts/mergeability.py` and `charts/name_facts.py` it needs).

use std::sync::LazyLock;

use regex::Regex;

use crate::error::{Result, ValueError};
use crate::exprkind::{
    analyze, counter_rate_source, mask_strings, peel_parens, range_windows_ms, rate_functions,
    split_ratio, strip_comments,
};
use crate::pyjson::repr_str;
use crate::pytext::py_regex;

/// `sample_mean` | `time_mean` | `sum` | `max` | `min` | `ratio` | `quantile` | `unknown`.
pub type MergeKind = &'static str;

/// kinds whose buckets cannot be combined locally: the dataset is shown at its own step
pub const UNMERGEABLE: [&str; 3] = ["ratio", "quantile", "unknown"];

pub fn unmergeable(kind: &str) -> bool {
    UNMERGEABLE.contains(&kind)
}

static PROMQL_SELECTOR: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"^\s*[a-zA-Z_:][a-zA-Z0-9_:]*\s*(\{[^{}]*\})?\s*$"));
static LEAF: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(r"(?i)^\s*(?P<f>[a-z_0-9]+)\s*\(\s*[^\[\]()]*\[[^\[\]:]+\]\s*\)\s*$")
});
const TIME_MEAN_FUNCS: [&str; 4] = ["rate", "irate", "deriv", "avg_over_time"];
const TILE_FUNCS: [&str; 6] = [
    "increase",
    "delta",
    "changes",
    "resets",
    "count_over_time",
    "sum_over_time",
];

/// `sources/promql.py is_selector`: one plain selector.
pub fn is_selector(expr: &str) -> bool {
    PROMQL_SELECTOR.is_match(expr)
}

/// The rule that combines the query buckets of `expr` (fetched at `step_ms`, evaluated every
/// `resolution_ms`) into coarser ones.
pub fn merge_kind(expr: &str, step_ms: i64, resolution_ms: i64) -> Result<MergeKind> {
    if analyze(expr)?.quantile.is_some() {
        return Ok("quantile");
    }
    if is_selector(expr) {
        return Ok("sample_mean");
    }
    let masked = mask_strings(&peel_parens(&strip_comments(expr))?);
    let mut func: Option<String> = LEAF.captures(&masked).map(|c| c["f"].to_lowercase());
    if func.is_none() && counter_rate_source(expr)?.is_some() {
        let fns = rate_functions(expr);
        func = Some(
            if fns.len() == 1 && fns.contains("increase") {
                "increase"
            } else {
                "rate"
            }
            .into(),
        );
    }
    let f = func.as_deref().unwrap_or("");
    if func.is_some() && TIME_MEAN_FUNCS.contains(&f) {
        return Ok("time_mean");
    }
    if func.is_some() && TILE_FUNCS.contains(&f) {
        let tile = range_windows_ms(expr)? == vec![step_ms] && resolution_ms == step_ms;
        return Ok(if tile { "sum" } else { "time_mean" });
    }
    if f == "max_over_time" {
        return Ok("max");
    }
    if f == "min_over_time" {
        return Ok("min");
    }
    Ok(if split_ratio(expr)?.is_some() {
        "ratio"
    } else {
        "unknown"
    })
}

// --- charts/mergeability.py --------------------------------------------------------------------

pub const NONMERGEABLE_CAVEAT: &str = "nonmergeable_aggregation";
pub const HARTMANN_CAVEAT: &str = "Averaging pre-computed percentiles is badly wrong in practice: 24 hourly p90 values \
averaged to 60.3 ms, while the true p90 of the 811k merged requests was 35.8 ms — a \
68.5% error. Cause: low-traffic hours (25-600 req, wide spread) weigh the same as peak \
hours (35-98k req). Recompute the statistic from the merged histogram or raw data instead \
of averaging/summing/merging the already-computed values.";

const NATIVE_OP: [(&str, &str); 5] = [
    ("count", "sum"),
    ("count_below", "sum"),
    ("sum", "sum"),
    ("min", "min"),
    ("max", "max"),
];
const WEIGHTED_OP: [(&str, &str); 2] =
    [("mean", "count_weighted_mean"), ("ratio", "ratio_of_sums")];
const NON_MERGEABLE: [&str; 5] = ["median", "percentile", "truncated_mean", "mad", "iqr"];
const OP_ALIASES: [(&str, &str); 10] = [
    ("sum_over_time", "sum"),
    ("min_over_time", "min"),
    ("max_over_time", "max"),
    ("count_over_time", "sum"),
    ("avg_over_time", "avg"),
    ("stddev_over_time", "stddev"),
    ("stdvar_over_time", "stdvar"),
    ("quantile_over_time", "quantile"),
    ("median_over_time", "median"),
    ("mad_over_time", "mad"),
];

fn lookup<'a>(table: &'a [(&'a str, &'a str)], k: &str) -> Option<&'a str> {
    table.iter().find(|(a, _)| *a == k).map(|(_, b)| *b)
}

/// The canonical op name for an aggregation spelling (collapses *_over_time variants).
pub fn normalize_op(op: &str) -> &str {
    lookup(&OP_ALIASES, op).unwrap_or(op)
}

/// `mergeable` | `needs_counts` | `non_mergeable`.
pub fn mergeability(statistic: &str) -> Result<&'static str> {
    if NON_MERGEABLE.contains(&statistic) {
        return Ok("non_mergeable");
    }
    if lookup(&WEIGHTED_OP, statistic).is_some() {
        return Ok("needs_counts");
    }
    if lookup(&NATIVE_OP, statistic).is_some() {
        return Ok("mergeable");
    }
    let mut all: Vec<&str> = NON_MERGEABLE.to_vec();
    all.extend(WEIGHTED_OP.iter().map(|x| x.0));
    all.extend(NATIVE_OP.iter().map(|x| x.0));
    all.sort();
    all.dedup();
    let list: Vec<String> = all.iter().map(|x| repr_str(x)).collect();
    Err(ValueError::new(format!(
        "unknown statistic {}; expected one of [{}]",
        repr_str(statistic),
        list.join(", ")
    )))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AggregationCheck {
    pub forbidden: bool,
    pub reason: Option<String>,
    pub caveat: Option<String>,
}

/// Is `op` a meaningful way to combine this statistic across time or series?
pub fn check_aggregation(statistic: &str, op: &str, override_: bool) -> Result<AggregationCheck> {
    let (raw_op, op) = (op, normalize_op(op));
    let kind = mergeability(statistic)?;
    let (allowed, reason) = if kind == "non_mergeable" {
        (
            false,
            Some(format!(
                "{statistic} is not mergeable: {} would aggregate an already-computed \
statistic across time or series, which is not statistically meaningful — \
recompute it from the merged histogram/raw data instead",
                repr_str(raw_op)
            )),
        )
    } else if kind == "needs_counts" {
        let wanted = lookup(&WEIGHTED_OP, statistic).unwrap_or("");
        let allowed = op == wanted;
        (
            allowed,
            (!allowed).then(|| {
                format!(
                    "{statistic} is only mergeable with access to the per-series/per-bucket \
counts ({wanted}); {} is a naive aggregate and silently mis-weights \
low-traffic and high-traffic periods/series the same",
                    repr_str(raw_op)
                )
            }),
        )
    } else {
        let wanted = lookup(&NATIVE_OP, statistic).unwrap_or("");
        let allowed = op == wanted;
        (
            allowed,
            (!allowed).then(|| {
                format!(
                    "{statistic} is mergeable only via {} across time/series; {} is not the right aggregator for it",
                    repr_str(wanted),
                    repr_str(raw_op)
                )
            }),
        )
    };
    if allowed {
        return Ok(AggregationCheck {
            forbidden: false,
            reason: None,
            caveat: None,
        });
    }
    Ok(AggregationCheck {
        forbidden: true,
        reason,
        caveat: override_.then(|| HARTMANN_CAVEAT.to_string()),
    })
}

pub fn non_aggregatable(statistic: Option<&str>) -> bool {
    statistic.is_some_and(|s| NON_MERGEABLE.contains(&s))
}

// --- charts/name_facts.py (the statistic only) ---------------------------------------------------

static PERCENTILE_SUFFIX: LazyLock<Regex> = LazyLock::new(|| py_regex(r"(?:^|_)p[0-9]{1,3}$"));

/// `facts_from_name(name).statistic`: the tier-0 statistic a metric's name implies.
pub fn statistic_from_name(name: &str) -> Option<String> {
    let n = name.replace('.', "_");
    if n.ends_with("_sum") {
        Some("sum".into())
    } else if n.ends_with("_count") {
        Some("count".into())
    } else if PERCENTILE_SUFFIX.is_match(&n) {
        Some("percentile".into())
    } else {
        None
    }
}

// --- charts/units.py nonmergeable_uses -----------------------------------------------------------

static TOKEN: LazyLock<Regex> = LazyLock::new(|| py_regex(r"[a-zA-Z_:][a-zA-Z0-9_:]*|[()]"));
static UNITS_STRING: LazyLock<Regex> = LazyLock::new(|| py_regex(r#""[^"]*"|`[^`]*`|'"#));
static BY_CLAUSE: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"(?i)\b(?:by|without)\s*\([^()]*\)"));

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

const MERGE_FUNCS: [&str; 21] = [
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

/// Every avg/sum/min/max/*_over_time-style aggregation wrapping a metric whose `statistic`
/// (from `lookup`, e.g. `statistic_from_name`) says it cannot be combined that way. Errors only
/// for a statistic the mergeability table does not know (Python's ValueError).
pub fn nonmergeable_uses(
    expr: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    override_: bool,
) -> Result<Vec<AggregationViolation>> {
    let mut calls: Vec<Option<String>> = vec![];
    let mut out = vec![];
    let mut prev: Option<String> = None;
    let no_strings = UNITS_STRING.replace_all(expr, " ");
    let text = BY_CLAUSE.replace_all(&no_strings, " ");
    for m in TOKEN.find_iter(&text) {
        let token = m.as_str();
        if token == "(" {
            calls.push(prev.take());
        } else if token == ")" {
            calls.pop();
            prev = None;
        } else {
            prev = Some(token.to_string());
            if KEYWORDS.contains(&token) {
                continue;
            }
            let Some(statistic) = lookup(token) else {
                continue;
            };
            let Some(op) = calls
                .iter()
                .rev()
                .flatten()
                .find(|c| MERGE_FUNCS.contains(&c.as_str()))
            else {
                continue;
            };
            let check = check_aggregation(&statistic, op, override_)?;
            if check.forbidden {
                out.push(AggregationViolation {
                    metric: token.into(),
                    op: op.clone(),
                    statistic,
                    reason: check.reason,
                    caveat: check.caveat,
                });
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(merge_kind("x", 60_000, 15_000).unwrap(), "sample_mean");
        assert_eq!(
            merge_kind("rate(x[5m])", 60_000, 15_000).unwrap(),
            "time_mean"
        );
        assert_eq!(
            merge_kind("increase(x[1m])", 60_000, 60_000).unwrap(),
            "sum"
        );
        assert_eq!(merge_kind("a / b", 60_000, 60_000).unwrap(), "ratio");
        let v = nonmergeable_uses("avg(app_latency_p99)", &statistic_from_name, false).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].op, "avg");
    }
}
