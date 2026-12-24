//! Mergeability table for statistics (port of `charts/mergeability.py`, spec §5 [SfE]/[H]):
//! which ones may be aggregated across time or across series, and which must never be.

use tn_model::ValueError;
use tn_model::pyjson::repr_str;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mergeability {
    Mergeable,
    NeedsCounts,
    NonMergeable,
}

impl Mergeability {
    pub fn as_str(self) -> &'static str {
        match self {
            Mergeability::Mergeable => "mergeable",
            Mergeability::NeedsCounts => "needs_counts",
            Mergeability::NonMergeable => "non_mergeable",
        }
    }
}

/// mergeable only via this exact combining operator
pub const NATIVE_OP: &[(&str, &str)] = &[
    ("count", "sum"),
    ("count_below", "sum"),
    ("sum", "sum"),
    ("min", "min"),
    ("max", "max"),
];

/// mergeable only when combined with the per-series/per-bucket observation count
pub const WEIGHTED_OP: &[(&str, &str)] =
    &[("mean", "count_weighted_mean"), ("ratio", "ratio_of_sums")];

/// never mergeable
pub const NON_MERGEABLE: &[&str] = &["median", "percentile", "truncated_mean", "mad", "iqr"];

pub const NONMERGEABLE_CAVEAT: &str = "nonmergeable_aggregation";

pub const HARTMANN_CAVEAT: &str = "Averaging pre-computed percentiles is badly wrong in practice: 24 hourly p90 values averaged to 60.3 ms, while the true p90 of the 811k merged requests was 35.8 ms — a 68.5% error. Cause: low-traffic hours (25-600 req, wide spread) weigh the same as peak hours (35-98k req). Recompute the statistic from the merged histogram or raw data instead of averaging/summing/merging the already-computed values.";

pub const OP_ALIASES: &[(&str, &str)] = &[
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

fn lookup(table: &[(&'static str, &'static str)], k: &str) -> Option<&'static str> {
    table.iter().find(|(a, _)| *a == k).map(|(_, b)| *b)
}

/// The canonical op name for an aggregation spelling (collapses *_over_time variants).
pub fn normalize_op(op: &str) -> &str {
    lookup(OP_ALIASES, op).unwrap_or(op)
}

/// Classify a statistic kind per the table.
pub fn mergeability(statistic: &str) -> Result<Mergeability, ValueError> {
    if NON_MERGEABLE.contains(&statistic) {
        return Ok(Mergeability::NonMergeable);
    }
    if lookup(WEIGHTED_OP, statistic).is_some() {
        return Ok(Mergeability::NeedsCounts);
    }
    if lookup(NATIVE_OP, statistic).is_some() {
        return Ok(Mergeability::Mergeable);
    }
    let mut all: Vec<&str> = NON_MERGEABLE
        .iter()
        .copied()
        .chain(WEIGHTED_OP.iter().map(|x| x.0))
        .chain(NATIVE_OP.iter().map(|x| x.0))
        .collect();
    all.sort_unstable();
    all.dedup();
    let listed: Vec<String> = all.iter().map(|s| repr_str(s)).collect();
    Err(ValueError::new(format!(
        "unknown statistic {}; expected one of [{}]",
        repr_str(statistic),
        listed.join(", ")
    )))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AggregationCheck {
    pub forbidden: bool,
    /// why the aggregation is wrong; None when forbidden is false
    pub reason: Option<String>,
    /// set only when forbidden and override was asked: the Hartmann caveat
    pub caveat: Option<String>,
}

/// Is `op` a meaningful way to combine this statistic across time or series?
pub fn check_aggregation(
    statistic: &str,
    op: &str,
    override_: bool,
) -> Result<AggregationCheck, ValueError> {
    let raw_op = op;
    let op = normalize_op(op);
    let kind = mergeability(statistic)?;
    let (allowed, reason) = match kind {
        Mergeability::NonMergeable => (
            false,
            Some(format!(
                "{statistic} is not mergeable: {} would aggregate an already-computed statistic across time or series, which is not statistically meaningful — recompute it from the merged histogram/raw data instead",
                repr_str(raw_op)
            )),
        ),
        Mergeability::NeedsCounts => {
            let wanted = lookup(WEIGHTED_OP, statistic).unwrap_or_default();
            let allowed = op == wanted;
            (
                allowed,
                (!allowed).then(|| {
                    format!(
                        "{statistic} is only mergeable with access to the per-series/per-bucket counts ({wanted}); {} is a naive aggregate and silently mis-weights low-traffic and high-traffic periods/series the same",
                        repr_str(raw_op)
                    )
                }),
            )
        }
        Mergeability::Mergeable => {
            let wanted = lookup(NATIVE_OP, statistic).unwrap_or_default();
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
        }
    };
    if allowed {
        return Ok(AggregationCheck::default());
    }
    Ok(AggregationCheck {
        forbidden: true,
        reason,
        caveat: override_.then(|| HARTMANN_CAVEAT.to_string()),
    })
}

/// Prometheus summary `quantile=` series and exported p99-style gauges (and median).
pub fn is_precomputed_quantile(statistic: Option<&str>) -> bool {
    matches!(statistic, Some("percentile" | "median"))
}

/// True when this statistic must never be aggregated across time or series at all.
pub fn non_aggregatable(statistic: Option<&str>) -> bool {
    statistic.is_some_and(|s| NON_MERGEABLE.contains(&s))
}
