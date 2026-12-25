//! Dataset summaries (`core/summary.py`, `service._time_summary`): the pure summaries are
//! `tn_model::summary`; this adds the bundle (read through the store) and the cache's settle
//! time.

use serde_json::{Map, Value};
use tn_model::dataset::DatasetMeta;
use tn_model::distribution::DistResult;
use tn_model::exprkind::looks_like_histogram;
use tn_model::series::FetchResult;
pub use tn_model::summary::{ABSENCE_ADVICE, TOP, absence_note, produced_by, summarize};

use crate::app::App;
use crate::companions::{Bundle, dataset_bundle};
use crate::error::Result;

/// `service._time_summary(meta, result, now, bundle)`: the summary judged from the bundle's
/// states (an empty frame where coverage is not tracked); its "caveats" a JSON array of codes.
pub fn time_summary(
    app: &App,
    meta: &DatasetMeta,
    result: &FetchResult,
    now_ms: i64,
    bundle: Option<&Bundle>,
) -> Result<Map<String, Value>> {
    let owned;
    let bundle = match bundle {
        Some(b) => b,
        None => {
            owned = dataset_bundle(app, meta, result)?;
            &owned
        }
    };
    let states: &[tn_model::bucket_state::StateRow] = bundle.bucket_state.as_deref().unwrap_or(&[]);
    let mut summary = summarize(meta, result, now_ms, app.cache.settle_ms, TOP, Some(states))?;
    if meta.representation == "bucket_agg"
        && meta.query_language == "promql"
        && looks_like_histogram(&meta.expr)?
        && let Some(Value::Array(c)) = summary.get_mut("caveats")
    {
        c.push(Value::from("histogram_as_lines"));
    }
    Ok(summary)
}

/// `summarize_distribution(meta, dist, now_ms=..., settle_ms=cache.settle_ms)`.
pub fn summarize_distribution(
    app: &App,
    meta: &DatasetMeta,
    dist: &DistResult,
    now_ms: i64,
) -> Result<Map<String, Value>> {
    Ok(tn_model::summary::summarize_distribution(
        meta,
        dist,
        now_ms,
        app.cache.settle_ms,
        TOP,
    )?)
}
