//! The expression reading of `charts/units.py` the catalog needs: which identifiers of an
//! expression may be metric names, and the y-axis unit they imply.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::name_facts::Facts;

static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-zA-Z_:][a-zA-Z0-9_:]*|[()]").unwrap());
static STRING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""[^"]*"|`[^`]*`|'"#).unwrap());

/// PromQL/MetricsQL keywords and function names: identifiers that are never metric names.
pub const KEYWORDS: [&str; 94] = [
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

fn keyword(t: &str) -> bool {
    KEYWORDS.contains(&t)
}

fn tokens(expr: &str) -> Vec<String> {
    let text = STRING.replace_all(expr, " ");
    TOKEN.find_iter(&text).map(|m| m.as_str().to_string()).collect()
}

/// Identifiers that could be metric names (not keywords or functions); over-approximates
/// (label names are included): callers intersect with known metrics.
pub fn metric_names(expr: &str) -> BTreeSet<String> {
    tokens(expr)
        .into_iter()
        .filter(|t| t != "(" && t != ")" && !keyword(t))
        .collect()
}

fn transform_of_call(prev: Option<&str>) -> Option<&'static str> {
    match prev {
        Some("histogram_quantile") => Some("quantile"),
        Some("rate" | "irate" | "deriv") => Some("rate"),
        _ => None,
    }
}

/// `infer_unit_with_provenance`: the unit when every metric name that carries one agrees.
pub fn infer_unit_with_provenance(expr: &str, lookup: &dyn Fn(&str) -> Facts) -> (Option<String>, Option<String>) {
    let mut transforms: Vec<Option<&str>> = Vec::new();
    let mut units: BTreeSet<String> = BTreeSet::new();
    let mut provenance: BTreeSet<String> = BTreeSet::new();
    let mut prev: Option<String> = None;
    for token in tokens(expr) {
        if token == "(" {
            transforms.push(transform_of_call(prev.as_deref()));
            prev = None;
        } else if token == ")" {
            transforms.pop();
            prev = None;
        } else {
            if !keyword(&token) {
                let f = lookup(&token);
                if let Some(unit) = f.unit.clone() {
                    let unit = if transforms.contains(&Some("quantile")) {
                        unit
                    } else if transforms.contains(&Some("rate")) && f.r#type.as_deref() == Some("counter") {
                        format!("{unit}/s")
                    } else {
                        unit
                    };
                    units.insert(unit);
                    if let Some(w) = f.unit_provenance.filter(|w| !w.is_empty()) {
                        provenance.insert(w);
                    }
                }
            }
            prev = Some(token);
        }
    }
    if units.len() != 1 {
        return (None, None);
    }
    let p = provenance.into_iter().collect::<Vec<_>>().join(", ");
    (units.into_iter().next(), (!p.is_empty()).then_some(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::name_facts::facts_from_name;

    #[test]
    fn names_and_units() {
        let n = metric_names("sum by (job) (rate(http_requests_total{code=\"500\"}[5m]))");
        // label names and the duration unit are over-approximated, as in Python
        assert_eq!(
            n.into_iter().collect::<Vec<_>>(),
            vec!["code", "http_requests_total", "job", "m"]
        );
        assert_eq!(
            infer_unit_with_provenance(
                "histogram_quantile(0.9, rate(lat_seconds_bucket[5m]))",
                &facts_from_name
            ),
            (Some("s".into()), Some("inferred from metric name".into()))
        );
        assert_eq!(
            infer_unit_with_provenance("rate(node_cpu_seconds_total[5m])", &facts_from_name),
            (Some("s/s".into()), Some("inferred from metric name".into()))
        );
        assert_eq!(
            infer_unit_with_provenance("a_bytes + b_seconds", &facts_from_name),
            (None, None)
        );
    }
}
