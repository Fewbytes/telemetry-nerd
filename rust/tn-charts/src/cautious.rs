//! Cautious drawing when a line panel's metric type is unknown (port of `charts/cautious.py`,
//! card t2e5.6): possibly a percentile (never re-aggregated), possibly a counter (drawn raw,
//! said so when every series only rises).

use crate::mergeability::non_aggregatable;
use crate::units::{Lookup, metric_names};

pub const TYPE_UNDETERMINED: &str = "type_undetermined";
pub const POSSIBLY_COUNTER: &str = "possibly_counter";

/// merge kinds (analysis.mergekind) whose expression fixes what a bucket holds
pub const EXPRESSION_TYPED: &[&str] = &["time_mean", "sum", "max", "min", "ratio", "quantile"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeCaution {
    pub undetermined: bool,
    pub basis: String,
    pub mergeable: bool,
}

impl TypeCaution {
    fn new(undetermined: bool, basis: impl Into<String>, mergeable: bool) -> TypeCaution {
        TypeCaution {
            undetermined,
            basis: basis.into(),
            mergeable,
        }
    }
}

/// Whether a line panel's metric type is undetermined. `lookup`: None where names say nothing
/// (an Elasticsearch field path).
pub fn type_caution(
    asserted_type: Option<&str>,
    representation: &str,
    expr: Option<&str>,
    merge: &str,
    lookup: Option<Lookup>,
) -> TypeCaution {
    if let Some(t) = asserted_type.filter(|t| !t.is_empty()) {
        return TypeCaution::new(false, format!("type {t}, stated by the caller"), true);
    }
    if representation != "bucket_agg" {
        return TypeCaution::new(false, format!("representation {representation}"), true);
    }
    let Some(expr) = expr else {
        return TypeCaution::new(
            true,
            "no type from the caller, and the data has no source to ask",
            false,
        );
    };
    if EXPRESSION_TYPED.contains(&merge) {
        return TypeCaution::new(false, "fixed by the expression", true);
    }
    if let Some(lookup) = lookup {
        for name in metric_names(expr) {
            let facts = lookup(&name);
            let stat = facts.statistic.as_deref().filter(|s| !s.is_empty());
            let kind = facts.kind.as_deref().filter(|s| !s.is_empty());
            if non_aggregatable(facts.statistic.as_deref()) {
                return TypeCaution::new(
                    false,
                    format!("{name}: a {}", stat.unwrap_or_default()),
                    false,
                );
            }
            if let Some(what) = kind.or(stat) {
                return TypeCaution::new(false, format!("{name}: {what}"), true);
            }
        }
    }
    TypeCaution::new(
        true,
        "no type from the caller, the catalog, the source or the metric name",
        false,
    )
}

/// Every series never falls between consecutive values and rises overall (at least 3 values):
/// the shape of a counter's running total. False for no series.
pub fn only_rises<S, I>(series: S) -> bool
where
    S: IntoIterator<Item = I>,
    I: IntoIterator<Item = Option<f64>>,
{
    let mut seen = false;
    for values in series {
        let xs: Vec<f64> = values.into_iter().flatten().collect();
        if xs.len() < 3 || xs[xs.len() - 1] <= xs[0] {
            return false;
        }
        if xs.windows(2).any(|w| w[1] < w[0]) {
            return false;
        }
        seen = true;
    }
    seen
}

/// `(code, message)` of the notes an undetermined panel carries; none when the type is known.
pub fn caution_messages(
    caution: &TypeCaution,
    rises: bool,
    supplied: bool,
) -> Vec<(String, String)> {
    if !caution.undetermined {
        return vec![];
    }
    let mut out = vec![(
        TYPE_UNDETERMINED.to_string(),
        format!(
            "Type undetermined ({}): drawn under the cautious model. It may be a percentile, so nothing is merged across time: every point is at its own step.",
            caution.basis
        ),
    )];
    if rises {
        let fix = if supplied {
            "difference it into a per-interval rate before drawing"
        } else {
            "chart rate(...[$__rate_interval]) to see what happens per second"
        };
        out.push((
            POSSIBLY_COUNTER.to_string(),
            format!(
                "Type unknown, may need rate(): every series only rises, like a counter's running total, so it is drawn raw. If it is a counter, {fix}."
            ),
        ));
    }
    out
}
