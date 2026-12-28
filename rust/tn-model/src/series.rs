//! Series identity and the bucket representation shared by every layer (port of
//! `model/series.py`). A polars frame of `BUCKET_SCHEMA` is a `Vec<Bucket>`; the order of rows
//! is the order Python's frame had (callers sort where Python sorts).

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::pyjson;

/// A label set, sorted by name (Python sorts the dict before every dump).
pub type Labels = BTreeMap<String, String>;

/// One row of `BUCKET_SCHEMA`: `avg`/`min`/`max` are `None` for "no value" and `Some(NaN)` for
/// a non-finite observation (the two differ, as polars' null and NaN do).
#[derive(Clone, Debug, PartialEq)]
pub struct Bucket {
    pub ts_ms: i64,
    pub series_id: String,
    pub avg: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub count: Option<i64>,
}

/// One row of `SERIES_SCHEMA`: `labels` is the `labels_json` text.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SeriesRow {
    pub series_id: String,
    pub labels: String,
}

impl SeriesRow {
    /// The labels as a JSON object (`json.loads(labels)`).
    pub fn labels_map(&self) -> Map<String, Value> {
        serde_json::from_str::<Value>(&self.labels)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }
}

/// Inclusive bucket-ts span `[a, b]` of a failed fetch and its `"ErrorClass: message"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedSpan {
    pub start_ms: i64,
    pub end_ms: i64,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FetchResult {
    pub buckets: Vec<Bucket>,
    pub series: Vec<SeriesRow>,
    /// incomplete source cells dropped (a bucket the source only half-returned)
    pub partial: i64,
    /// chunks that failed (bucket_state UNKNOWN)
    pub failed: Vec<FailedSpan>,
    /// informational source warnings (not missing data): `source_warning` caveats
    pub notes: Vec<String>,
    /// ids of series a staleness marker ended; `None`: the source cannot tell
    pub stale_ended: Option<Vec<String>>,
    /// (series id, bucket ts) of buckets whose window held a counter reset; `None`: cannot see
    pub reset_cells: Option<Vec<(String, i64)>>,
}

impl FetchResult {
    pub fn empty() -> FetchResult {
        FetchResult::default()
    }
}

/// `json.dumps(dict(sorted(labels.items())), separators=(",", ":"))`.
pub fn labels_json(labels: &Labels) -> String {
    let m: Map<String, Value> = labels
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    pyjson::dumps_compact(&Value::Object(m))
}

/// sha256 of the canonical `{source, labels}` JSON, first 16 hex digits.
pub fn series_id(source: &str, labels: &Labels) -> String {
    let m: Map<String, Value> = labels
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let mut o = Map::new();
    o.insert("source".into(), Value::String(source.into()));
    o.insert("labels".into(), Value::Object(m));
    let canonical = pyjson::dumps_compact(&Value::Object(o));
    Sha256::digest(canonical.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_match_python() {
        // python: series_id("default", {"instance": "a"})
        let l: Labels = [("instance".to_string(), "a".to_string())].into();
        assert_eq!(labels_json(&l), r#"{"instance":"a"}"#);
        assert_eq!(series_id("default", &l).len(), 16);
        // python: series_id("inline", {"series": "q"}) and {"series": "cats"}
        let one = |v: &str| -> Labels { [("series".to_string(), v.to_string())].into() };
        assert_eq!(series_id("inline", &one("q")), "9e35f451bb441835");
        assert_eq!(series_id("inline", &one("cats")), "f0a683e4f1d02d37");
    }
}
