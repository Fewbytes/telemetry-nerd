//! Companion series of a stored dataset (`model/companions.py dataset_bundle`): which bucket
//! states it carries and the caveats about them. The pure parts (states, settle_unobserved,
//! post_gap_buckets) are `tn_model::companions`.

use tn_model::bucket_state::StateRow;
use tn_model::caveats::{Caveat, Severity};
pub use tn_model::companions::{
    SOURCE_AGGREGATED, derive_states, post_gap_buckets, settle_unobserved, supplied_states, unobserved_values_hold,
};
use tn_model::dataset::DatasetMeta;
use tn_model::series::FetchResult;

use crate::app::App;
use crate::error::{AppError, Result};

/// A dataset's companions: its bucket states (None: coverage not tracked) and their caveats.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bundle {
    pub bucket_state: Option<Vec<StateRow>>,
    pub caveats: Vec<Caveat>,
}

/// How an op carries bucket_state (`OPS`): "carry" | "recompute" | "derive" | "drop".
pub fn policy(op: &str) -> &'static str {
    match op {
        "query" | "query_distribution" => "derive",
        "lod" | "dist_rebucket" => "recompute",
        "lowpass" | "highpass" | "bandpass" => "carry",
        _ => "drop",
    }
}

/// `dataset_bundle(store, meta, result)`: the carry policy reads the parent via the store.
pub fn dataset_bundle(app: &App, meta: &DatasetMeta, result: &FetchResult) -> Result<Bundle> {
    let derived_op = meta
        .derived
        .as_ref()
        .and_then(|d| d.get("op"))
        .map(tn_model::pyjson::py_str);
    let op = match derived_op {
        Some(op) => op,
        None if meta.code_node().is_some() && meta.calendar_step.is_none() => "code".into(),
        None => "query".into(),
    };
    let mut caveats = vec![];
    let mut bucket_state = None;
    let p = policy(&op);
    let mut dropped = false;
    if meta.supplied() && meta.derived.is_none() {
        bucket_state = Some(supplied_states(meta, result)?);
    } else if p == "derive" {
        bucket_state = Some(derive_states(meta, result)?);
    } else if p == "carry" {
        let from = meta
            .derived
            .as_ref()
            .and_then(|d| d.get("from"))
            .map(tn_model::pyjson::py_str)
            .unwrap_or_default();
        let (src_meta, src_result) = crate::dataset_store::get(app, &from)?;
        match dataset_bundle(app, &src_meta, &src_result)?.bucket_state {
            None => dropped = true,
            Some(src) => {
                let ids: std::collections::HashSet<&str> = result.series.iter().map(|s| s.series_id.as_str()).collect();
                bucket_state = Some(src.into_iter().filter(|r| ids.contains(r.series_id.as_str())).collect());
            }
        }
    } else if p == "recompute" {
        return Err(AppError::invalid(format!(
            "{op} recomputes bucket_state at render time (coarsen), not on stored datasets"
        )));
    } else {
        dropped = true;
    }
    if dropped {
        caveats.push(
            Caveat::new(
                "companion_dropped",
                format!("Coverage is not tracked through {op}."),
                None,
                format!("op:{op}"),
            )
            .with_severity(Severity::Info),
        );
    }
    if SOURCE_AGGREGATED.is_match(&meta.expr) {
        caveats.push(
            Caveat::new(
                "member_coverage_unknown",
                "Aggregated at the source: missing member series cannot be seen.",
                None,
                "bucket_state",
            )
            .with_severity(Severity::Info),
        );
    }
    Ok(Bundle { bucket_state, caveats })
}
