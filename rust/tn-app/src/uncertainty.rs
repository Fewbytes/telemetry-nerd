//! Input uncertainty of tier-1 op results (port of the parts of `core/uncertainty.py` an op
//! result goes through: `mark_statistics`, `input_status`, `dataset_status`).

use std::collections::HashSet;

use serde_json::{Map, Value, json};
use tn_model::dataset::DatasetMeta;

use crate::app::App;
use crate::dataset_store;
use crate::error::{AppError, Result};

pub const ESTIMATE: &str = "estimate";
pub const NO_UNCERTAINTY: &str = "no_uncertainty";
pub const INPUT_UNCERTAINTY_UNKNOWN: &str = "input_uncertainty_unknown";
pub const UNCERTAINTY_NOT_PROPAGATED: &str = "uncertainty_not_propagated";
pub const UNCERTAINTY_STATUS: [&str; 3] = [NO_UNCERTAINTY, INPUT_UNCERTAINTY_UNKNOWN, UNCERTAINTY_NOT_PROPAGATED];
/// key in an evidence statistic's `params` an op sets when its inputs are not clean
pub const PARAM_KEY: &str = "input_uncertainty";
pub const INPUT_UNKNOWN: &str = "unknown";
pub const INPUT_NOT_PROPAGATED: &str = "not_propagated";

fn param_flag(status: &str) -> &'static str {
    if status == INPUT_UNKNOWN {
        INPUT_UNCERTAINTY_UNKNOWN
    } else {
        UNCERTAINTY_NOT_PROPAGATED
    }
}

/// The uncertainty-status caveat a dataset carries itself, or None.
pub fn own_status(meta: &DatasetMeta) -> Option<String> {
    meta.source_caveats
        .iter()
        .find(|c| {
            UNCERTAINTY_STATUS.contains(&c.as_str())
                && !(meta.representation == ESTIMATE && c.as_str() == NO_UNCERTAINTY)
        })
        .cloned()
}

/// A dataset's uncertainty status: its own caveat, else `input_uncertainty_unknown` when an
/// ancestor is not clean, else None.
pub fn dataset_status(app: &App, meta: &DatasetMeta) -> Result<Option<String>> {
    fn walk(app: &App, m: &DatasetMeta, top: bool, seen: &mut HashSet<String>) -> Result<Option<String>> {
        if !seen.insert(m.id.clone()) {
            return Ok(None);
        }
        if let Some(st) = own_status(m) {
            return Ok(Some(st));
        }
        if !top && m.representation == ESTIMATE && m.source_caveats.iter().any(|c| c == NO_UNCERTAINTY) {
            return Ok(Some(NO_UNCERTAINTY.into()));
        }
        for pid in &m.parents {
            let pm = match dataset_store::meta(app, pid) {
                Ok(pm) => pm,
                Err(AppError::NotFound(_)) => continue,
                Err(e) => return Err(e),
            };
            if walk(app, &pm, false, seen)?.is_some() {
                return Ok(Some(INPUT_UNCERTAINTY_UNKNOWN.into()));
            }
        }
        Ok(None)
    }
    walk(app, meta, true, &mut HashSet::new())
}

/// What a tier-1 statistic computed over these datasets inherits.
pub fn input_status(app: &App, dataset_ids: &[String]) -> Result<Option<&'static str>> {
    let mut out = None;
    let mut seen = HashSet::new();
    for did in dataset_ids {
        if !seen.insert(did.clone()) {
            continue;
        }
        let meta = dataset_store::meta(app, did)?;
        if dataset_status(app, &meta)?.is_some() {
            return Ok(Some(INPUT_UNKNOWN));
        }
        if let Some(Value::Object(u)) = &meta.uncertainty
            && !u.is_empty()
            && !tn_model::pyjson::truthy(u.get("exact"))
        {
            out = Some(INPUT_NOT_PROPAGATED);
        }
    }
    Ok(out)
}

fn is_statistic(o: &Map<String, Value>) -> bool {
    o.get("kind").and_then(Value::as_str) == Some("statistic") && o.contains_key("dataset") && o.contains_key("value")
}

fn collect(v: &Value, out: &mut Vec<Map<String, Value>>) {
    match v {
        Value::Object(o) if is_statistic(o) => out.push(o.clone()),
        Value::Object(o) => o.values().for_each(|x| collect(x, out)),
        Value::Array(a) => a.iter().for_each(|x| collect(x, out)),
        _ => {}
    }
}

fn set_status(v: &mut Value, status: &str) {
    match v {
        Value::Object(o) if is_statistic(o) => {
            let params = o.entry("params").or_insert_with(|| json!({}));
            if let Value::Object(p) = params
                && p.get(PARAM_KEY).and_then(Value::as_str) != Some(INPUT_UNKNOWN)
            {
                p.insert(PARAM_KEY.into(), json!(status));
            }
        }
        Value::Object(o) => o.values_mut().for_each(|x| set_status(x, status)),
        Value::Array(a) => a.iter_mut().for_each(|x| set_status(x, status)),
        _ => {}
    }
}

fn bounds(interval: Option<&Value>) -> (Option<f64>, Option<f64>) {
    match interval.and_then(Value::as_array) {
        Some(a) if a.len() == 2 && a.iter().all(Value::is_number) => (a[0].as_f64(), a[1].as_f64()),
        _ => (None, None),
    }
}

/// `DatasetStore.record_statistics`: remember the evidence statistics an op emitted.
pub fn record_statistics(app: &App, stats: &[Map<String, Value>]) -> Result<()> {
    let rows: Vec<_> = stats
        .iter()
        .filter_map(|st| {
            let dataset = st.get("dataset")?.as_str()?.to_string();
            let name = st.get("name")?.as_str()?.to_string();
            let value = st.get("value")?.as_f64()?;
            let method = st.get("method").and_then(Value::as_str).unwrap_or("").to_string();
            let source = st.get("source").and_then(Value::as_str).unwrap_or("").to_string();
            let (lo, hi) = bounds(st.get("interval"));
            let exact = tn_model::pyjson::truthy(st.get("exact"));
            let params = match st.get("params") {
                Some(p @ Value::Object(_)) => Some(tn_model::pyjson::dumps_compact(p)),
                _ => None,
            };
            Some((dataset, name, method, value, source, lo, hi, exact, params))
        })
        .collect();
    // A key this process stored is in the table until its dataset is deleted: skip it (a memo
    // hit records the same statistics again).
    let generation = app.datasets.stat_generation();
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|r| !app.datasets.stat_recorded(&stat_key(&r.0, &r.1, &r.2, r.3, &r.4)))
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    const INSERT: &str = "INSERT OR IGNORE INTO op_statistics (dataset, name, method, value, source, lo, hi, exact, \
                          params) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)";
    if app.duck.in_transaction() {
        // the caller's transaction (none does today): row by row, nothing remembered
        return app.duck.with(|con| {
            let mut st = con.prepare_cached(INSERT)?;
            for r in &rows {
                st.execute(duckdb::params![r.0, r.1, r.2, r.3, r.4, r.5, r.6, r.7, r.8])?;
            }
            Ok::<_, AppError>(())
        });
    }
    // INSERT OR IGNORE row by row costs ~5 ms a row (69ix.53), and a multi-row INSERT OR IGNORE
    // does not keep the rows' order (statistics are cited in the order recorded). So: in one
    // transaction (writers are serialised), read which keys are stored, drop those and repeats
    // (the first of a key wins, as with INSERT OR IGNORE), insert the rest in order.
    let mut datasets: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    datasets.sort_unstable();
    datasets.dedup();
    let stored = app.duck.transaction(|con| {
        let marks = vec!["?"; datasets.len()].join(", ");
        let mut st = con.prepare(&format!(
            "SELECT dataset, name, method, value, source FROM op_statistics WHERE dataset IN ({marks})"
        ))?;
        let mut seen: HashSet<StatKey> = st
            .query_map(duckdb::params_from_iter(datasets.iter()), |r| {
                Ok(stat_key(
                    &r.get::<_, String>(0)?,
                    &r.get::<_, String>(1)?,
                    &r.get::<_, String>(2)?,
                    r.get(3)?,
                    &r.get::<_, String>(4)?,
                ))
            })?
            .collect::<duckdb::Result<_>>()?;
        let new: Vec<_> = rows
            .iter()
            .filter(|r| seen.insert(stat_key(&r.0, &r.1, &r.2, r.3, &r.4)))
            .collect();
        for chunk in new.chunks(STAT_ROWS_PER_INSERT) {
            let marks = vec!["(?, ?, ?, ?, ?, ?, ?, ?, ?)"; chunk.len()].join(", ");
            let mut st = con.prepare_cached(&format!(
                "INSERT INTO op_statistics (dataset, name, method, value, source, lo, hi, exact, params) VALUES {marks}"
            ))?;
            let mut params: Vec<&dyn duckdb::ToSql> = Vec::with_capacity(chunk.len() * 9);
            for r in chunk {
                params.extend([
                    &r.0 as &dyn duckdb::ToSql,
                    &r.1,
                    &r.2,
                    &r.3,
                    &r.4,
                    &r.5,
                    &r.6,
                    &r.7,
                    &r.8,
                ]);
            }
            st.execute(params.as_slice())?;
        }
        Ok::<_, AppError>(seen)
    })?;
    // every key of these datasets is stored now (committed)
    app.datasets.stats_recorded(generation, stored.into_iter().collect());
    Ok(())
}

/// Rows per INSERT statement of [`record_statistics`] (9 parameters each).
const STAT_ROWS_PER_INSERT: usize = 100;

/// op_statistics' primary key (dataset, name, method, value, source); -0.0 is 0.0 as in SQL.
pub(crate) type StatKey = (String, String, String, u64, String);

fn stat_key(dataset: &str, name: &str, method: &str, value: f64, source: &str) -> StatKey {
    let v = if value == 0.0 { 0.0f64 } else { value };
    (
        dataset.to_string(),
        name.to_string(),
        method.to_string(),
        v.to_bits(),
        source.to_string(),
    )
}

/// `analysis/sources.py MEASUREMENT_CAVEATS`: caveat codes that describe the measurement
/// system, with their finding text.
pub const MEASUREMENT_CAVEATS: &[(&str, &str)] = &[
    ("gaps", "gaps in the series (steps without data)"),
    ("partial", "partial buckets (fewer samples than expected)"),
    ("missing_data", "missing or partial samples"),
    (
        "untrusted_data",
        "data unknown for part of the range (failed fetch or unobservable)",
    ),
    ("unobservable_counts", "sample counts unobservable"),
    (
        "post_gap_spike",
        "a value right after a gap carries the whole gap's change",
    ),
    ("interval_change", "the series interval changed within the time range"),
    (
        "interval_differs",
        "a series whose series interval differs from the configured one",
    ),
    (
        "absent_part",
        "a series first seen after the time range starts (membership change is normal lifecycle, not a fault; it \
         moves n and so the aggregates)",
    ),
    ("coarsened", "coarsened to a wider step than requested"),
    ("fake_resolution", "query step finer than the series interval"),
    (
        "sample_and_hold",
        "each reading held over several steps (a source refreshed less often than the step: its series interval, \
         or a refresh period in the data)",
    ),
    ("sampling_artifact", "a spectral peak at the sampling interval"),
    ("extrapolated", "rate extrapolated at the query-window edges"),
    ("resets", "counter resets"),
    ("members_missing", "members not reporting while alive"),
    ("members_skipped", "members with too little data to test"),
    ("member_coverage_unknown", "member coverage unknown"),
    ("members_partial", "members with partial data"),
    ("skipped_series", "series skipped"),
    ("latency_unit_assumed", "latency unit assumed"),
    ("estimated_counts", "counts estimated"),
    ("counts_unknown", "counts unknown"),
    ("n_unknown", "sample count unknown"),
    ("no_uncertainty", "input uncertainty unknown"),
    (
        "input_uncertainty_unknown",
        "input uncertainty unknown: intervals are lower bounds",
    ),
    (
        "uncertainty_not_propagated",
        "input intervals not propagated: intervals are lower bounds",
    ),
    (
        "absent_as_zero",
        "a counter series born on its first event read as 0 where absent while its live sibling reported \
         (assumption)",
    ),
];

/// `measurement_items(caveats)`: measurement-system items for the caveats that describe the
/// instruments (in order, once each).
pub fn measurement_items(caveats: &[&str]) -> Vec<Value> {
    let mut seen: Vec<&str> = vec![];
    let mut out = vec![];
    for c in caveats {
        if seen.contains(c) {
            continue;
        }
        seen.push(c);
        if let Some((_, finding)) = MEASUREMENT_CAVEATS.iter().find(|(k, _)| k == c) {
            out.push(json!({"source": "measurement_system", "finding": finding, "caveat": c}));
        }
    }
    out
}

/// `mark_statistics(out, datasets, dataset_ids)` (in place): every evidence statistic gets
/// `params.input_uncertainty` and `out["caveats"]` the matching caveat when the inputs are not
/// clean; every statistic is recorded. An op result with a `variation` list gets the caveat's
/// measurement-system item.
pub fn mark_statistics(app: &App, out: &mut Value, dataset_ids: &[String]) -> Result<()> {
    let mut stats = vec![];
    collect(out, &mut stats);
    record_statistics(app, &stats)?;
    let Some(status) = input_status(app, dataset_ids)? else {
        return Ok(());
    };
    set_status(out, status);
    if let Value::Object(o) = out {
        let caveats = o.entry("caveats").or_insert_with(|| json!([]));
        let mut added = None;
        if let Value::Array(c) = caveats {
            let flag = param_flag(status);
            if !c.contains(&json!(flag)) {
                c.push(json!(flag));
                added = Some(flag);
            }
        }
        // spec 5.4: unknown or unpropagated input error is the measurement system's
        if let (Some(flag), Some(Value::Array(v))) = (added, o.get_mut("variation")) {
            v.extend(measurement_items(&[flag]));
        }
    }
    Ok(())
}
