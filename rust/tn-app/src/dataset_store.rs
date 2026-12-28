//! Queried datasets in series.duckdb (port of `datasets/store.py`: `DatasetMeta`, `put`, `get`,
//! `put_distribution`, `get_distribution`, `interval`, `series_count`). The meta is stored as
//! `json.dumps(asdict(meta))`: the field order below is the dataclass's.

use serde_json::{Map, Value};
pub use tn_model::dataset::{DatasetMeta, SUPPLIED_NODE};
use tn_model::distribution::{BucketScheme, ColumnRow, DistResult, DistRow};
use tn_model::series::{Bucket, FailedSpan, FetchResult, SeriesRow};
use tn_model::time::TimeRange;

use crate::app::App;
use crate::error::{AppError, Result};
use crate::pyjson;

fn failed_json(f: &[FailedSpan]) -> Vec<Value> {
    f.iter()
        .map(|s| serde_json::json!([s.start_ms, s.end_ms, s.reason]))
        .collect()
}

/// `_union`: the groups' items, first occurrence kept.
pub fn union(groups: &[&[String]]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for g in groups {
        for c in *g {
            if !out.contains(c) {
                out.push(c.clone());
            }
        }
    }
    out
}

/// What `put` stores besides the fetch result.
#[derive(Default)]
pub struct PutOptions {
    pub representation: Option<String>,
    pub quantile: Option<f64>,
    pub n_min: Option<i64>,
    pub histogram: Option<Value>,
    pub semantics_flags: Map<String, Value>,
    pub caveats: Vec<String>,
    pub query_language: Option<String>,
    pub member_gaps: Vec<Value>,
    pub series_interval: Option<Value>,
    /// a filter's lineage (`derived`: op, from, label, ...)
    pub derived: Option<Value>,
    pub lineage: Option<Lineage>,
    /// per bucket, its declared [lo, hi] (a code output with an interval uncertainty); None: no
    /// interval columns
    pub interval: Option<Vec<(Option<f64>, Option<f64>)>>,
}

/// `Lineage`: provenance of a derived dataset (a filtered code output keeps its producer).
#[derive(Default)]
pub struct Lineage {
    pub producer: Value,
    pub parents: Vec<String>,
    pub unit: Option<String>,
    pub caveats: Vec<String>,
    /// the declared uncertainty (`{exact: true}`, or an interval's method/level/kind)
    pub uncertainty: Option<Value>,
    /// a fit's parameters (an `estimate` dataset)
    pub fit: Option<Value>,
}

/// `put`'s check: lo/hi go with a declared interval uncertainty, and only then.
fn interval_declared(l: Option<&Lineage>) -> bool {
    l.and_then(|l| l.uncertainty.as_ref())
        .and_then(Value::as_object)
        .is_some_and(|u| !u.is_empty() && !crate::pyjson::truthy(u.get("exact")))
}

/// A new dataset id, pinned for the current call until it commits what uses it.
fn new_id(app: &App) -> Result<String> {
    let id = app.mint(tn_model::ids::Kind::Dataset);
    app.pin(&id);
    Ok(id)
}

fn insert_meta(con: &duckdb::Connection, meta: &DatasetMeta) -> Result<()> {
    con.execute(
        "INSERT INTO datasets VALUES (?, ?)",
        duckdb::params![meta.id, pyjson::dumps(&meta.to_json())],
    )?;
    Ok(())
}

fn upsert_series(con: &duckdb::Connection, series: &[SeriesRow]) -> Result<()> {
    let mut st = con.prepare("INSERT OR IGNORE INTO series VALUES (?, ?)")?;
    for s in series {
        st.execute(duckdb::params![s.series_id, s.labels])?;
    }
    Ok(())
}

/// Store a fetched series dataset (`DatasetStore.put`, without lineage: queries only).
#[allow(clippy::too_many_arguments)]
pub fn put(
    app: &App,
    source: &str,
    expr: &str,
    rng: TimeRange,
    step_ms: i64,
    resolution_ms: i64,
    result: &FetchResult,
    o: PutOptions,
) -> Result<DatasetMeta> {
    let id = new_id(app)?;
    let mut meta = DatasetMeta::new(&id, source, expr, rng, step_ms, resolution_ms);
    meta.created_at_ms = app.now_ms();
    meta.partial = result.partial;
    if let Some(r) = o.representation {
        meta.representation = r;
    }
    meta.quantile = o.quantile;
    meta.n_min = o.n_min;
    meta.histogram = o.histogram;
    meta.failed_spans = failed_json(&result.failed);
    meta.member_gaps = o.member_gaps;
    meta.semantics_flags = o.semantics_flags;
    meta.stale_ended_series = result.stale_ended.clone();
    meta.reset_cells = result
        .reset_cells
        .as_ref()
        .map(|c| c.iter().map(|(s, t)| serde_json::json!([s, t])).collect());
    if let Some(q) = o.query_language {
        meta.query_language = q;
    }
    meta.series_interval = o.series_interval;
    meta.derived = o.derived;
    let notes: Vec<String> = result.notes.iter().map(|n| format!("source_warning:{n}")).collect();
    let lineage_caveats = o.lineage.as_ref().map(|l| l.caveats.clone()).unwrap_or_default();
    meta.source_caveats = union(&[&lineage_caveats, &o.caveats, &notes]);
    if o.interval.is_some() != interval_declared(o.lineage.as_ref()) {
        return Err(AppError::invalid(
            "lo/hi columns go with a declared interval uncertainty, and only then",
        ));
    }
    if let Some(iv) = &o.interval
        && iv.len() != result.buckets.len()
    {
        return Err(AppError::Internal("an interval per bucket".into()));
    }
    if let Some(l) = o.lineage {
        meta.producer = Some(l.producer);
        meta.parents = l.parents;
        meta.unit = l.unit;
        meta.uncertainty = l.uncertainty;
        meta.fit = l.fit;
    }
    let interval = o.interval;
    app.duck.transaction(|con| {
        insert_meta(con, &meta)?;
        {
            let mut rows = con.appender("dataset_rows")?;
            for (i, b) in result.buckets.iter().enumerate() {
                let (lo, hi) = interval.as_ref().map_or((None, None), |iv| iv[i]);
                rows.append_row(duckdb::params![
                    meta.id,
                    b.ts_ms,
                    b.series_id,
                    b.avg,
                    b.min,
                    b.max,
                    b.count,
                    lo,
                    hi
                ])?;
            }
            rows.flush()?;
        }
        upsert_series(con, &result.series)?;
        Ok::<_, AppError>(())
    })?;
    Ok(meta)
}

pub fn meta(app: &App, id: &str) -> Result<DatasetMeta> {
    DatasetMeta::from_json(&crate::datasets::meta(app, id)?).map_err(|e| AppError::Internal(e.0))
}

fn read_series(con: &duckdb::Connection, table: &str, id: &str) -> Result<Vec<SeriesRow>> {
    let mut st = con.prepare(&format!(
        "SELECT series_id, labels FROM series WHERE series_id IN (
           SELECT DISTINCT series_id FROM {table} WHERE dataset_id = ?) ORDER BY series_id"
    ))?;
    let rows = st
        .query_map([id], |r| {
            Ok(SeriesRow {
                series_id: r.get(0)?,
                labels: r.get(1)?,
            })
        })?
        .collect::<duckdb::Result<Vec<_>>>()?;
    Ok(rows)
}

/// `DatasetStore.get`: a series dataset's meta and buckets (the fetch-time fields live in meta).
pub fn get(app: &App, id: &str) -> Result<(DatasetMeta, FetchResult)> {
    let meta = meta(app, id)?;
    match meta.representation.as_str() {
        "distribution" => {
            return Err(AppError::invalid(format!(
                "dataset {id} is a distribution; use get_distribution"
            )));
        }
        "samples" => {
            return Err(AppError::invalid(format!(
                "dataset {id} is a windowless sample; use get_samples"
            )));
        }
        "table" => {
            let name = meta
                .table
                .as_ref()
                .and_then(|t| t.get("name"))
                .cloned()
                .unwrap_or(Value::Null);
            return Err(AppError::invalid(format!(
                "dataset {id} is a table ({}), not a time series: read it in run_code (tn.table), draw its columns \
                 with plot_data(table={{'dataset': '{id}', ...}})",
                pyjson::py_repr(&name)
            )));
        }
        _ => {}
    }
    let (buckets, series) = app.duck.with(|con| {
        let mut st = con.prepare(
            "SELECT ts_ms, series_id, avg, min, max, count FROM dataset_rows
             WHERE dataset_id = ? ORDER BY series_id, ts_ms",
        )?;
        let buckets = st
            .query_map([id], |r| {
                Ok(Bucket {
                    ts_ms: r.get(0)?,
                    series_id: r.get(1)?,
                    avg: r.get(2)?,
                    min: r.get(3)?,
                    max: r.get(4)?,
                    count: r.get(5)?,
                })
            })?
            .collect::<duckdb::Result<Vec<_>>>()?;
        Ok::<_, AppError>((buckets, read_series(con, "dataset_rows", id)?))
    })?;
    Ok((
        meta,
        FetchResult {
            buckets,
            series,
            ..Default::default()
        },
    ))
}

/// Per-row declared [lo, hi] of a dataset with an interval uncertainty, else None.
/// (ts_ms, series_id, lo, hi) of a declared interval
pub type IntervalRow = (i64, String, Option<f64>, Option<f64>);

pub fn interval(app: &App, meta: &DatasetMeta) -> Result<Option<Vec<IntervalRow>>> {
    let declared = meta
        .uncertainty
        .as_ref()
        .is_some_and(|u| !pyjson::truthy(u.get("exact")) && u.as_object().is_some_and(|o| !o.is_empty()));
    if !declared {
        return Ok(None);
    }
    let id = meta.id.clone();
    app.duck.with(|con| {
        let mut st = con.prepare(
            "SELECT ts_ms, series_id, lo, hi FROM dataset_rows WHERE dataset_id = ? ORDER BY series_id, ts_ms",
        )?;
        let rows = st
            .query_map([&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<duckdb::Result<Vec<_>>>()?;
        Ok::<_, AppError>(Some(rows))
    })
}

/// Store a distribution dataset (`DatasetStore.put_distribution`, queries only).
#[allow(clippy::too_many_arguments)]
pub fn put_distribution(
    app: &App,
    source: &str,
    rng: TimeRange,
    step_ms: i64,
    resolution_ms: i64,
    dist: &DistResult,
    histogram: Option<Value>,
    n_min: i64,
    query_language: &str,
    series_interval: Option<Value>,
) -> Result<DatasetMeta> {
    put_distribution_with(
        app,
        source,
        rng,
        step_ms,
        resolution_ms,
        dist,
        histogram,
        n_min,
        query_language,
        series_interval,
        None,
    )
}

/// `put_distribution` with a code output's lineage (no lo/hi: exact or undeclared only).
#[allow(clippy::too_many_arguments)]
pub fn put_distribution_with(
    app: &App,
    source: &str,
    rng: TimeRange,
    step_ms: i64,
    resolution_ms: i64,
    dist: &DistResult,
    histogram: Option<Value>,
    n_min: i64,
    query_language: &str,
    series_interval: Option<Value>,
    lineage: Option<Lineage>,
) -> Result<DatasetMeta> {
    if interval_declared(lineage.as_ref()) {
        return Err(AppError::invalid(
            "a distribution has no lo/hi columns: only exact or undeclared",
        ));
    }
    let id = new_id(app)?;
    let mut meta = DatasetMeta::new(&id, source, &dist.expr, rng, step_ms, resolution_ms);
    meta.representation = "distribution".into();
    meta.created_at_ms = app.now_ms();
    meta.n_min = Some(n_min);
    meta.scheme = Some(dist.scheme.to_json());
    meta.histogram = histogram;
    meta.failed_spans = failed_json(&dist.failed);
    meta.query_language = query_language.into();
    meta.series_interval = series_interval;
    let lineage_caveats = lineage.as_ref().map(|l| l.caveats.clone()).unwrap_or_default();
    meta.source_caveats = union(&[&dist.caveats, &lineage_caveats]);
    if let Some(l) = lineage {
        meta.producer = Some(l.producer);
        meta.parents = l.parents;
        meta.unit = l.unit;
        meta.uncertainty = l.uncertainty;
        meta.fit = l.fit;
    }
    app.duck.transaction(|con| {
        insert_meta(con, &meta)?;
        {
            let mut rows = con.appender("dist_rows")?;
            for r in &dist.rows {
                rows.append_row(duckdb::params![
                    meta.id,
                    r.ts_ms,
                    r.series_id,
                    r.bucket_lo,
                    r.bucket_hi,
                    r.count
                ])?;
            }
            rows.flush()?;
        }
        {
            let mut cols = con.appender("dist_columns")?;
            for c in &dist.columns {
                cols.append_row(duckdb::params![meta.id, c.ts_ms, c.series_id, c.n])?;
            }
            cols.flush()?;
        }
        upsert_series(con, &dist.series)?;
        Ok::<_, AppError>(())
    })?;
    Ok(meta)
}

pub fn get_distribution(app: &App, id: &str) -> Result<(DatasetMeta, DistResult)> {
    let meta = meta(app, id)?;
    if meta.representation != "distribution" {
        return Err(AppError::invalid(format!(
            "dataset {id} is {}, not a distribution",
            meta.representation
        )));
    }
    let (rows, columns, series) = app.duck.with(|con| {
        let mut st = con.prepare(
            "SELECT ts_ms, series_id, bucket_lo, bucket_hi, count FROM dist_rows
             WHERE dataset_id = ? ORDER BY series_id, ts_ms, bucket_lo, bucket_hi",
        )?;
        let rows = st
            .query_map([id], |r| {
                Ok(DistRow {
                    ts_ms: r.get(0)?,
                    series_id: r.get(1)?,
                    bucket_lo: r.get(2)?,
                    bucket_hi: r.get(3)?,
                    count: r.get(4)?,
                })
            })?
            .collect::<duckdb::Result<Vec<_>>>()?;
        let mut st =
            con.prepare("SELECT ts_ms, series_id, n FROM dist_columns WHERE dataset_id = ? ORDER BY series_id, ts_ms")?;
        let columns = st
            .query_map([id], |r| {
                Ok(ColumnRow {
                    ts_ms: r.get(0)?,
                    series_id: r.get(1)?,
                    n: r.get(2)?,
                })
            })?
            .collect::<duckdb::Result<Vec<_>>>()?;
        Ok::<_, AppError>((rows, columns, read_series(con, "dist_columns", id)?))
    })?;
    let scheme = BucketScheme::from_json(meta.scheme.as_ref().unwrap_or(&Value::Null));
    let dist = DistResult {
        rows,
        columns,
        series,
        scheme,
        expr: meta.expr.clone(),
        caveats: meta.source_caveats.clone(),
        failed: vec![],
    };
    Ok((meta, dist))
}

/// Distinct series of a dataset (`DatasetStore.series_count`).
pub fn series_count(app: &App, id: &str) -> Result<i64> {
    let m = meta(app, id)?;
    let (table, col) = match m.representation.as_str() {
        "samples" => ("sample_values", "column_ix"),
        "distribution" => ("dist_columns", "series_id"),
        _ => ("dataset_rows", "series_id"),
    };
    app.duck.with(|con| {
        let n: i64 = con.query_row(
            &format!("SELECT count(DISTINCT {col}) FROM {table} WHERE dataset_id = ?"),
            [id],
            |r| r.get(0),
        )?;
        Ok::<_, AppError>(n)
    })
}
