//! The data handoff (spec 3.3, 3.4; port of `compute/inputs.py` and the daemon half of
//! `compute/view.py`): the per-dataset Arrow IPC export cache, request directories, and reading
//! a request's output tables back.
//!
//! `<root>/inputs/<store token>/<id>/` holds one dataset in the tier-2 exchange format:
//! `<id>.meta.json` (`version`, `handle`, `tables`, `kind: dataset`, `dataset`: the stored
//! DatasetMeta, `rows`) and uncompressed Arrow IPC files `<id>.arrow` (rows; with `lo`/`hi` when an
//! interval is declared), `<id>.series.arrow`, `<id>.columns.arrow` (distributions). Strings are
//! written as `Utf8View`, the layout polars maps without a copy. Datasets are immutable, so an
//! export is a cache: written once on its first compute use (temp dir, then rename), reused by
//! every later call and worker, deleted with its dataset, trimmed least-recently-used above
//! `TN_COMPUTE_CACHE` (default 2 GiB). Nothing is fsynced.
//!
//! `<root>/req/<token>-<n>/` holds one request's frame inputs and its outputs; the daemon deletes
//! it after reading the outputs back, and every leftover at startup.
//!
//! The export reads DuckDB through the caller's connection (each thread its own: tn-store); the
//! in-memory index has its own lock.

use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, anyhow, bail};
use duckdb::arrow::array::{
    Array, ArrayRef, Float64Array, Int64Array, RecordBatch, StringViewArray,
};
use duckdb::arrow::compute::cast;
use duckdb::arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use serde_json::{Map, Value, json};
use tn_model::series::{Bucket, FetchResult, SeriesRow};

pub const DEFAULT_CACHE_BYTES: u64 = 2 << 30;
/// `exchange.fmt.VERSION`
pub const FORMAT_VERSION: i64 = 1;
pub const TMP_PREFIX: &str = ".tmp-";
const TIME_SERIES: &[&str] = &["bucket_agg", "sample"];

/// `exchange.fmt.check_id`: letters, digits, `_` or `-`, at most 64, not starting with `_`/`-`.
pub fn check_id(id: &str) -> Result<&str> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok {
        Ok(id)
    } else {
        bail!("dataset id {id:?} is not a valid id (letters, digits, _ or -)")
    }
}

pub fn table_file(handle: &str, table: &str) -> String {
    if table == "rows" {
        format!("{handle}.arrow")
    } else {
        format!("{handle}.{table}.arrow")
    }
}

pub fn meta_file(handle: &str) -> String {
    format!("{handle}.meta.json")
}

/// `TN_COMPUTE_CACHE`: bytes, or with a k/m/g suffix.
pub fn cache_bytes(raw: &str) -> u64 {
    let raw = raw.trim().to_lowercase();
    if raw.is_empty() {
        return DEFAULT_CACHE_BYTES;
    }
    let (num, mult) = match raw.chars().last() {
        Some('k') => (&raw[..raw.len() - 1], 1u64 << 10),
        Some('m') => (&raw[..raw.len() - 1], 1 << 20),
        Some('g') => (&raw[..raw.len() - 1], 1 << 30),
        _ => (raw.as_str(), 1),
    };
    num.trim()
        .parse::<f64>()
        .map_or(DEFAULT_CACHE_BYTES, |n| (n * mult as f64) as u64)
}

fn dir_size(d: &Path) -> u64 {
    std::fs::read_dir(d)
        .map(|it| {
            it.filter_map(|e| e.ok())
                .filter_map(|e| e.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

// --- arrow --------------------------------------------------------------------------------------

fn sv() -> DataType {
    DataType::Utf8View
}

fn schema(cols: &[(&str, DataType)]) -> SchemaRef {
    Arc::new(Schema::new(
        cols.iter()
            .map(|(n, t)| Field::new(*n, t.clone(), true))
            .collect::<Vec<_>>(),
    ))
}

/// Write `batches` (cast to `schema`, column by column, by position) as one uncompressed IPC file.
fn write_ipc(path: &Path, schema: &SchemaRef, batches: &[RecordBatch]) -> Result<u64> {
    let f = File::create(path).with_context(|| format!("create {}", path.display()))?;
    let mut w = arrow_ipc::writer::FileWriter::try_new(std::io::BufWriter::new(f), schema)?;
    for b in batches {
        let cols: Vec<ArrayRef> = schema
            .fields()
            .iter()
            .zip(b.columns())
            .map(|(field, col)| {
                if col.data_type() == field.data_type() {
                    Ok(col.clone())
                } else {
                    cast(col.as_ref(), field.data_type())
                }
            })
            .collect::<std::result::Result<_, _>>()?;
        w.write(&RecordBatch::try_new(schema.clone(), cols)?)?;
    }
    w.finish()?;
    drop(w);
    Ok(std::fs::metadata(path)?.len())
}

/// The rows of one query as record batches.
fn query(con: &duckdb::Connection, sql: &str, id: &str) -> Result<(Vec<RecordBatch>, usize)> {
    let mut st = con.prepare(sql)?;
    let batches: Vec<RecordBatch> = st.query_arrow([id])?.collect();
    let n = batches.iter().map(RecordBatch::num_rows).sum();
    Ok((batches, n))
}

/// The tables of one dataset as the tier-2 export writes them (`inputs.dataset_tables`):
/// `(table, file)` written into `dir`, and the rows count.
pub fn write_dataset_tables(
    con: &duckdb::Connection,
    dir: &Path,
    id: &str,
    meta: &Map<String, Value>,
) -> Result<(Map<String, Value>, Option<usize>)> {
    let rep = meta
        .get("representation")
        .and_then(Value::as_str)
        .unwrap_or("bucket_agg");
    let mut files = Map::new();
    let mut put = |table: &str, cols: &[(&str, DataType)], sql: &str| -> Result<usize> {
        let (batches, n) = query(con, sql, id)?;
        let name = table_file(id, table);
        write_ipc(&dir.join(&name), &schema(cols), &batches)?;
        files.insert(table.into(), json!(name));
        Ok(n)
    };
    let series_sql = |t: &str| {
        format!(
            "SELECT series_id, labels FROM series WHERE series_id IN (
               SELECT DISTINCT series_id FROM {t} WHERE dataset_id = ?) ORDER BY series_id"
        )
    };
    let series_cols = [("series_id", sv()), ("labels", sv())];
    let rows = if TIME_SERIES.contains(&rep) || rep == "quantile" {
        let unc = meta.get("uncertainty").and_then(Value::as_object);
        let interval = rep != "quantile"
            && unc.is_some_and(|u| {
                !u.is_empty() && !u.get("exact").and_then(Value::as_bool).unwrap_or(false)
            });
        let mut cols = vec![
            ("ts_ms", DataType::Int64),
            ("series_id", sv()),
            ("avg", DataType::Float64),
            ("min", DataType::Float64),
            ("max", DataType::Float64),
            ("count", DataType::Int64),
        ];
        let extra = if interval {
            cols.push(("lo", DataType::Float64));
            cols.push(("hi", DataType::Float64));
            ", lo, hi"
        } else {
            ""
        };
        let n = put(
            "rows",
            &cols,
            &format!(
                "SELECT ts_ms, series_id, avg, min, max, count{extra} FROM dataset_rows
                 WHERE dataset_id = ? ORDER BY series_id, ts_ms"
            ),
        )?;
        put("series", &series_cols, &series_sql("dataset_rows"))?;
        Some(n)
    } else if rep == "distribution" {
        let n = put(
            "rows",
            &[
                ("ts_ms", DataType::Int64),
                ("series_id", sv()),
                ("bucket_lo", DataType::Float64),
                ("bucket_hi", DataType::Float64),
                ("count", DataType::Float64),
            ],
            "SELECT ts_ms, series_id, bucket_lo, bucket_hi, count FROM dist_rows
             WHERE dataset_id = ? ORDER BY series_id, ts_ms, bucket_lo, bucket_hi",
        )?;
        put(
            "columns",
            &[
                ("ts_ms", DataType::Int64),
                ("series_id", sv()),
                ("n", DataType::Float64),
            ],
            "SELECT ts_ms, series_id, n FROM dist_columns WHERE dataset_id = ? ORDER BY series_id, ts_ms",
        )?;
        put("series", &series_cols, &series_sql("dist_columns"))?;
        Some(n)
    } else {
        None // estimate, samples, table: the meta alone (no compute call reads their rows)
    };
    // the Python export lists the files in the order it wrote them: rows, columns, series
    let order = ["rows", "columns", "series"];
    let mut sorted = Map::new();
    for k in order {
        if let Some(v) = files.remove(k) {
            sorted.insert(k.into(), v);
        }
    }
    Ok((sorted, rows))
}

fn bucket_cols() -> Vec<(&'static str, DataType)> {
    vec![
        ("ts_ms", DataType::Int64),
        ("series_id", sv()),
        ("avg", DataType::Float64),
        ("min", DataType::Float64),
        ("max", DataType::Float64),
        ("count", DataType::Int64),
    ]
}

/// A FetchResult's rows (BUCKET_SCHEMA) and series as two IPC files in `dir`.
pub fn write_frame_tables(
    dir: &Path,
    handle: &str,
    result: &FetchResult,
) -> Result<Map<String, Value>> {
    let b = &result.buckets;
    let rows = RecordBatch::try_new(
        schema(&bucket_cols()),
        vec![
            Arc::new(Int64Array::from_iter_values(b.iter().map(|x| x.ts_ms))),
            Arc::new(StringViewArray::from_iter_values(
                b.iter().map(|x| x.series_id.as_str()),
            )),
            Arc::new(Float64Array::from_iter(b.iter().map(|x| x.avg))),
            Arc::new(Float64Array::from_iter(b.iter().map(|x| x.min))),
            Arc::new(Float64Array::from_iter(b.iter().map(|x| x.max))),
            Arc::new(Int64Array::from_iter(b.iter().map(|x| x.count))),
        ],
    )?;
    let s = &result.series;
    let series = RecordBatch::try_new(
        schema(&[("series_id", sv()), ("labels", sv())]),
        vec![
            Arc::new(StringViewArray::from_iter_values(
                s.iter().map(|x| x.series_id.as_str()),
            )),
            Arc::new(StringViewArray::from_iter_values(
                s.iter().map(|x| x.labels.as_str()),
            )),
        ],
    )?;
    let mut files = Map::new();
    for (t, batch) in [("rows", rows), ("series", series)] {
        let name = table_file(handle, t);
        write_ipc(
            &dir.join(&name),
            &batch.schema(),
            std::slice::from_ref(&batch),
        )?;
        files.insert(t.into(), json!(name));
    }
    Ok(files)
}

fn read_ipc(path: &Path) -> Result<Vec<RecordBatch>> {
    let f = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let r = arrow_ipc::reader::FileReader::try_new(std::io::BufReader::new(f), None)?;
    Ok(r.collect::<std::result::Result<Vec<_>, _>>()?)
}

// --- table datasets (representation "table": any columns, a DuckDB table of their own) ---------

/// `_export` of a table input (`{"rows": get_table(handle)}`): the stored table's rows, in the
/// order they were stored, as `<handle>.arrow` in `dir`; `{rows: file}` and the rows count.
/// `table` is the DuckDB table, quoted. Strings are written as views, as polars writes them.
pub fn write_table_rows(
    con: &duckdb::Connection,
    dir: &Path,
    handle: &str,
    table: &str,
) -> Result<(Map<String, Value>, usize)> {
    check_id(handle)?;
    let mut st = con.prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))?;
    let arrow = st.query_arrow([])?;
    let got = arrow.get_schema();
    let batches: Vec<RecordBatch> = arrow.collect();
    let fields: Vec<Field> = got
        .fields()
        .iter()
        .map(|f| {
            let t = match f.data_type() {
                DataType::Utf8 | DataType::LargeUtf8 => sv(),
                t => t.clone(),
            };
            Field::new(f.name(), t, true)
        })
        .collect();
    let n = batches.iter().map(RecordBatch::num_rows).sum();
    let name = table_file(handle, "rows");
    write_ipc(&dir.join(&name), &Arc::new(Schema::new(fields)), &batches)?;
    let mut files = Map::new();
    files.insert("rows".into(), json!(name));
    Ok((files, n))
}

/// The DuckDB column type a table output's Arrow column is stored as (as DuckDB maps an Arrow
/// stream: timestamps kept in microseconds), and the Arrow type its cells are read in.
fn table_column_type(t: &DataType) -> Result<(String, DataType)> {
    use duckdb::arrow::datatypes::TimeUnit;
    Ok(match t {
        DataType::Int8 => ("TINYINT".into(), t.clone()),
        DataType::Int16 => ("SMALLINT".into(), t.clone()),
        DataType::Int32 => ("INTEGER".into(), t.clone()),
        DataType::Int64 => ("BIGINT".into(), t.clone()),
        DataType::UInt8 => ("UTINYINT".into(), t.clone()),
        DataType::UInt16 => ("USMALLINT".into(), t.clone()),
        DataType::UInt32 => ("UINTEGER".into(), t.clone()),
        DataType::UInt64 => ("UBIGINT".into(), t.clone()),
        DataType::Float16 | DataType::Float32 => ("FLOAT".into(), DataType::Float32),
        DataType::Float64 => ("DOUBLE".into(), t.clone()),
        DataType::Boolean => ("BOOLEAN".into(), t.clone()),
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => {
            ("VARCHAR".into(), DataType::Utf8)
        }
        DataType::Dictionary(_, v)
            if matches!(
                **v,
                DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
            ) =>
        {
            ("VARCHAR".into(), DataType::Utf8)
        }
        DataType::Date32 => ("DATE".into(), t.clone()),
        DataType::Timestamp(_, None) => (
            "TIMESTAMP".into(),
            DataType::Timestamp(TimeUnit::Microsecond, None),
        ),
        DataType::Timestamp(_, Some(z)) => (
            "TIMESTAMPTZ".into(),
            DataType::Timestamp(TimeUnit::Microsecond, Some(z.clone())),
        ),
        DataType::Decimal128(p, s) if *p <= 38 => (format!("DECIMAL({p}, {s})"), DataType::Utf8),
        DataType::Null => ("INTEGER".into(), DataType::Null),
        other => bail!("a table keeps numbers, text, booleans, dates and times, not {other}"),
    })
}

fn table_cell(col: &ArrayRef, i: usize) -> duckdb::types::Value {
    use duckdb::arrow::array::AsArray;
    use duckdb::arrow::datatypes::{
        Date32Type, Float32Type, Float64Type, Int8Type, Int16Type, Int32Type, Int64Type,
        TimestampMicrosecondType, UInt8Type, UInt16Type, UInt32Type, UInt64Type,
    };
    use duckdb::types::{TimeUnit as DT, Value as V};
    if col.is_null(i) {
        return V::Null;
    }
    match col.data_type() {
        DataType::Int8 => V::TinyInt(col.as_primitive::<Int8Type>().value(i)),
        DataType::Int16 => V::SmallInt(col.as_primitive::<Int16Type>().value(i)),
        DataType::Int32 => V::Int(col.as_primitive::<Int32Type>().value(i)),
        DataType::Int64 => V::BigInt(col.as_primitive::<Int64Type>().value(i)),
        DataType::UInt8 => V::UTinyInt(col.as_primitive::<UInt8Type>().value(i)),
        DataType::UInt16 => V::USmallInt(col.as_primitive::<UInt16Type>().value(i)),
        DataType::UInt32 => V::UInt(col.as_primitive::<UInt32Type>().value(i)),
        DataType::UInt64 => V::UBigInt(col.as_primitive::<UInt64Type>().value(i)),
        DataType::Float32 => V::Float(col.as_primitive::<Float32Type>().value(i)),
        DataType::Float64 => V::Double(col.as_primitive::<Float64Type>().value(i)),
        DataType::Boolean => V::Boolean(col.as_boolean().value(i)),
        DataType::Utf8 => V::Text(col.as_string::<i32>().value(i).to_string()),
        DataType::Date32 => V::Date32(col.as_primitive::<Date32Type>().value(i)),
        DataType::Timestamp(_, _) => V::Timestamp(
            DT::Microsecond,
            col.as_primitive::<TimestampMicrosecondType>().value(i),
        ),
        _ => V::Null,
    }
}

/// A tn.put_table output's rows (the plan's IPC file) as the DuckDB table `table` (quoted;
/// `appender` is its bare name), in file order; the rows stored.
pub fn load_table_rows(
    con: &duckdb::Connection,
    path: &Path,
    table: &str,
    appender: &str,
) -> Result<usize> {
    let f = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let r = arrow_ipc::reader::FileReader::try_new(std::io::BufReader::new(f), None)?;
    let schema = r.schema();
    let batches = r.collect::<std::result::Result<Vec<_>, _>>()?;
    if schema.fields().is_empty() {
        bail!("a table output has no columns");
    }
    let mut cols = vec![];
    let mut read_as = vec![];
    for fd in schema.fields() {
        let (sql, t) =
            table_column_type(fd.data_type()).with_context(|| format!("column {:?}", fd.name()))?;
        cols.push(format!("\"{}\" {sql}", fd.name().replace('"', "\"\"")));
        read_as.push(t);
    }
    con.execute_batch(&format!("CREATE TABLE {table} ({})", cols.join(", ")))?;
    let mut app = con.appender(appender)?;
    let mut n = 0;
    for b in &batches {
        let arrays: Vec<ArrayRef> = b
            .columns()
            .iter()
            .zip(&read_as)
            .map(|(c, t)| {
                if *t == DataType::Null {
                    Ok(c.clone())
                } else {
                    as_type(c, t)
                }
            })
            .collect::<Result<_>>()?;
        for i in 0..b.num_rows() {
            let row: Vec<duckdb::types::Value> = arrays.iter().map(|c| table_cell(c, i)).collect();
            app.append_row(duckdb::appender_params_from_iter(row))?;
        }
        n += b.num_rows();
    }
    app.flush()?;
    Ok(n)
}

fn column<'a>(b: &'a RecordBatch, name: &str, what: &str) -> Result<&'a ArrayRef> {
    b.column_by_name(name)
        .ok_or_else(|| anyhow!("compute output {what}: missing columns ['{name}']"))
}

fn as_type(col: &ArrayRef, t: &DataType) -> Result<ArrayRef> {
    Ok(if col.data_type() == t {
        col.clone()
    } else {
        cast(col.as_ref(), t)?
    })
}

fn strings(col: &ArrayRef) -> Result<Vec<String>> {
    let c = as_type(col, &DataType::Utf8)?;
    let a = c
        .as_any()
        .downcast_ref::<duckdb::arrow::array::StringArray>()
        .ok_or_else(|| anyhow!("not a string column"))?;
    Ok((0..a.len())
        .map(|i| {
            if a.is_null(i) {
                String::new()
            } else {
                a.value(i).to_string()
            }
        })
        .collect())
}

fn floats(col: &ArrayRef) -> Result<Vec<Option<f64>>> {
    let c = as_type(col, &DataType::Float64)?;
    let a = c
        .as_any()
        .downcast_ref::<Float64Array>()
        .ok_or_else(|| anyhow!("not a float column"))?;
    Ok(a.iter().collect())
}

fn ints(col: &ArrayRef) -> Result<Vec<Option<i64>>> {
    let c = as_type(col, &DataType::Int64)?;
    let a = c
        .as_any()
        .downcast_ref::<Int64Array>()
        .ok_or_else(|| anyhow!("not an int column"))?;
    Ok(a.iter().collect())
}

/// The daemon's read of one output (`view.read_frame_output`): checked against the bucket and
/// series schemas; returns the frame and its meta document.
pub fn read_frame_output(dir: &Path, name: &str) -> Result<(FetchResult, Map<String, Value>)> {
    let doc: Map<String, Value> = serde_json::from_slice(
        &std::fs::read(dir.join(meta_file(name)))
            .with_context(|| format!("compute output {name}: no meta"))?,
    )?;
    if doc.get("version").and_then(Value::as_i64) != Some(FORMAT_VERSION)
        || doc.get("kind").and_then(Value::as_str) != Some("frame")
    {
        bail!(
            "compute output {name}: unexpected meta {}",
            doc.get("version").map_or("None".into(), Value::to_string)
        );
    }
    let mut buckets = vec![];
    for b in read_ipc(&dir.join(table_file(name, "rows")))? {
        let ts = ints(column(&b, "ts_ms", name)?)?;
        let sid = strings(column(&b, "series_id", name)?)?;
        let avg = floats(column(&b, "avg", name)?)?;
        let min = floats(column(&b, "min", name)?)?;
        let max = floats(column(&b, "max", name)?)?;
        let count = ints(column(&b, "count", name)?)?;
        for i in 0..b.num_rows() {
            buckets.push(Bucket {
                ts_ms: ts[i].unwrap_or_default(),
                series_id: sid[i].clone(),
                avg: avg[i],
                min: min[i],
                max: max[i],
                count: count[i],
            });
        }
    }
    let mut series = vec![];
    for b in read_ipc(&dir.join(table_file(name, "series")))? {
        let sid = strings(column(&b, "series_id", name)?)?;
        let lab = strings(column(&b, "labels", name)?)?;
        series.extend(
            sid.into_iter()
                .zip(lab)
                .map(|(series_id, labels)| SeriesRow { series_id, labels }),
        );
    }
    Ok((
        FetchResult {
            buckets,
            series,
            ..Default::default()
        },
        doc,
    ))
}

// --- a kernel's ingest plan (tier-2 outputs) -------------------------------------------------------

/// Bucket rows (BUCKET_SCHEMA, with `lo`/`hi` when the file has them) as the plan wrote them.
pub type IntervalRows = Vec<(Option<f64>, Option<f64>)>;

pub fn read_bucket_rows(path: &Path) -> Result<(Vec<Bucket>, Option<IntervalRows>)> {
    let what = path.display().to_string();
    let mut buckets = vec![];
    let mut interval: Option<IntervalRows> = None;
    for b in read_ipc(path)? {
        let ts = ints(column(&b, "ts_ms", &what)?)?;
        let sid = strings(column(&b, "series_id", &what)?)?;
        let avg = floats(column(&b, "avg", &what)?)?;
        let min = floats(column(&b, "min", &what)?)?;
        let max = floats(column(&b, "max", &what)?)?;
        let count = ints(column(&b, "count", &what)?)?;
        let lohi = match (b.column_by_name("lo"), b.column_by_name("hi")) {
            (Some(lo), Some(hi)) => Some((floats(lo)?, floats(hi)?)),
            _ => None,
        };
        for i in 0..b.num_rows() {
            buckets.push(Bucket {
                ts_ms: ts[i].unwrap_or_default(),
                series_id: sid[i].clone(),
                avg: avg[i],
                min: min[i],
                max: max[i],
                count: count[i],
            });
            if let Some((lo, hi)) = &lohi {
                interval.get_or_insert_with(Vec::new).push((lo[i], hi[i]));
            }
        }
    }
    Ok((buckets, interval))
}

pub fn read_series(path: &Path) -> Result<Vec<SeriesRow>> {
    let what = path.display().to_string();
    let mut series = vec![];
    for b in read_ipc(path)? {
        let sid = strings(column(&b, "series_id", &what)?)?;
        let lab = strings(column(&b, "labels", &what)?)?;
        series.extend(
            sid.into_iter()
                .zip(lab)
                .map(|(series_id, labels)| SeriesRow { series_id, labels }),
        );
    }
    Ok(series)
}

/// DIST_SCHEMA rows.
pub fn read_dist_rows(path: &Path) -> Result<Vec<tn_model::distribution::DistRow>> {
    let what = path.display().to_string();
    let mut out = vec![];
    for b in read_ipc(path)? {
        let ts = ints(column(&b, "ts_ms", &what)?)?;
        let sid = strings(column(&b, "series_id", &what)?)?;
        let lo = floats(column(&b, "bucket_lo", &what)?)?;
        let hi = floats(column(&b, "bucket_hi", &what)?)?;
        let n = floats(column(&b, "count", &what)?)?;
        for i in 0..b.num_rows() {
            out.push(tn_model::distribution::DistRow {
                ts_ms: ts[i].unwrap_or_default(),
                series_id: sid[i].clone(),
                bucket_lo: lo[i].unwrap_or(f64::NAN),
                bucket_hi: hi[i].unwrap_or(f64::NAN),
                count: n[i].unwrap_or(0.0),
            });
        }
    }
    Ok(out)
}

/// COLUMN_SCHEMA rows.
pub fn read_dist_columns(path: &Path) -> Result<Vec<tn_model::distribution::ColumnRow>> {
    let what = path.display().to_string();
    let mut out = vec![];
    for b in read_ipc(path)? {
        let ts = ints(column(&b, "ts_ms", &what)?)?;
        let sid = strings(column(&b, "series_id", &what)?)?;
        let n = floats(column(&b, "n", &what)?)?;
        for i in 0..b.num_rows() {
            out.push(tn_model::distribution::ColumnRow {
                ts_ms: ts[i].unwrap_or_default(),
                series_id: sid[i].clone(),
                n: n[i].unwrap_or(0.0),
            });
        }
    }
    Ok(out)
}

// --- the cache ----------------------------------------------------------------------------------

#[derive(Default)]
struct Index {
    /// id -> bytes, least recently used first
    order: VecDeque<(String, u64)>,
}

impl Index {
    fn touch(&mut self, id: &str) -> bool {
        match self.order.iter().position(|(k, _)| k == id) {
            Some(i) => {
                let e = self.order.remove(i).expect("in range");
                self.order.push_back(e);
                true
            }
            None => false,
        }
    }
    fn put(&mut self, id: &str, size: u64) {
        if let Some(i) = self.order.iter().position(|(k, _)| k == id) {
            self.order.remove(i);
        }
        self.order.push_back((id.to_string(), size));
    }
    fn total(&self) -> u64 {
        self.order.iter().map(|(_, s)| s).sum()
    }
}

pub struct InputCache {
    pub root: PathBuf,
    pub inputs: PathBuf,
    req_root: PathBuf,
    token: String,
    pub max_bytes: u64,
    index: Mutex<Index>,
    seq: AtomicU64,
    /// exports written (cache misses), for tests and measurements
    pub exports: AtomicU64,
}

impl InputCache {
    /// Exports live under the store's token: a new store on this data dir reuses dataset ids,
    /// never their exports. Other tokens' exports and every request dir are removed (a crash
    /// leaves req dirs, spec 3.4).
    pub fn open(root: &Path, token: &str, max_bytes: u64) -> Result<InputCache> {
        check_id(token)?;
        let inputs = root.join("inputs").join(token);
        let req_root = root.join("req");
        std::fs::create_dir_all(&inputs)?;
        if let Ok(it) = std::fs::read_dir(root.join("inputs")) {
            for e in it.flatten() {
                if e.path() != inputs {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        let _ = std::fs::remove_dir_all(&req_root);
        std::fs::create_dir_all(&req_root)?;
        let mut found = vec![];
        for e in std::fs::read_dir(&inputs)?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let p = e.path();
            if name.starts_with(TMP_PREFIX) {
                let _ = std::fs::remove_dir_all(&p);
            } else if p.is_dir() {
                let mtime = e.metadata().and_then(|m| m.modified()).ok();
                found.push((mtime, name, dir_size(&p)));
            }
        }
        found.sort();
        let mut index = Index::default();
        for (_, name, size) in found {
            index.put(&name, size);
        }
        Ok(InputCache {
            root: root.to_path_buf(),
            inputs,
            req_root,
            token: token.to_string(),
            max_bytes,
            index: Mutex::new(index),
            seq: AtomicU64::new(1),
            exports: AtomicU64::new(0),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn path(&self, id: &str) -> Result<PathBuf> {
        Ok(self.inputs.join(check_id(id)?))
    }

    fn hit(&self, id: &str, d: &Path) -> bool {
        let mut ix = self.lock();
        ix.touch(id) && d.is_dir()
    }

    /// The export of dataset `id` (`meta`: its stored DatasetMeta JSON), written now on a miss
    /// from `con` (the calling thread's own DuckDB connection).
    pub fn ensure(
        &self,
        con: &duckdb::Connection,
        id: &str,
        meta: &Map<String, Value>,
    ) -> Result<PathBuf> {
        let d = self.path(id)?;
        if self.hit(id, &d) {
            return Ok(d);
        }
        let size = self.write(&d, id, |tmp| {
            let (tables, rows) = write_dataset_tables(con, tmp, id, meta)?;
            let mut body = Map::new();
            body.insert("version".into(), json!(FORMAT_VERSION));
            body.insert("handle".into(), json!(id));
            body.insert("tables".into(), Value::Object(tables));
            body.insert("kind".into(), json!("dataset"));
            body.insert("dataset".into(), Value::Object(meta.clone()));
            if let Some(n) = rows {
                body.insert("rows".into(), json!(n));
            }
            Ok(body)
        })?;
        self.lock().put(id, size);
        self.trim(id);
        Ok(d)
    }

    /// Whether the frame under `handle` ([`Self::ensure_frame`]) is exported already.
    pub fn has_frame(&self, handle: &str) -> Result<bool> {
        let d = self.path(handle)?;
        Ok(self.hit(handle, &d))
    }

    /// A cached frame that is no dataset (a profile's hourly history), under a handle the caller
    /// makes immutable (it names the profile and its computation time).
    pub fn ensure_frame(&self, handle: &str, result: &FetchResult) -> Result<PathBuf> {
        let d = self.path(handle)?;
        if self.hit(handle, &d) {
            return Ok(d);
        }
        let size = self.write(&d, handle, |tmp| {
            let tables = write_frame_tables(tmp, handle, result)?;
            let mut body = Map::new();
            body.insert("version".into(), json!(FORMAT_VERSION));
            body.insert("handle".into(), json!(handle));
            body.insert("tables".into(), Value::Object(tables));
            body.insert("kind".into(), json!("frame"));
            body.insert("rows".into(), json!(result.buckets.len()));
            Ok(body)
        })?;
        self.lock().put(handle, size);
        self.trim(handle);
        Ok(d)
    }

    fn write(
        &self,
        fin: &Path,
        handle: &str,
        f: impl FnOnce(&Path) -> Result<Map<String, Value>>,
    ) -> Result<u64> {
        let n = self.seq.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .inputs
            .join(format!("{TMP_PREFIX}{handle}.{}-{n}", std::process::id()));
        std::fs::create_dir_all(&tmp)?;
        let out = (|| -> Result<u64> {
            let body = f(&tmp)?;
            std::fs::write(
                tmp.join(meta_file(handle)),
                serde_json::to_vec(&Value::Object(body))?,
            )?;
            let size = dir_size(&tmp);
            match std::fs::rename(&tmp, fin) {
                Ok(()) => {
                    self.exports.fetch_add(1, Ordering::Relaxed);
                }
                // another thread exported it first: the same immutable data
                Err(_) => {
                    let _ = std::fs::remove_dir_all(&tmp);
                }
            }
            Ok(size)
        })();
        if out.is_err() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        out
    }

    /// Delete the exports of deleted datasets (dataset delete, workspace delete).
    pub fn forget(&self, ids: &[String]) {
        for id in ids {
            let Ok(p) = self.path(id) else { continue };
            {
                let mut ix = self.lock();
                if let Some(i) = ix.order.iter().position(|(k, _)| k == id) {
                    ix.order.remove(i);
                }
            }
            let _ = std::fs::remove_dir_all(p);
        }
    }

    fn trim(&self, keep: &str) {
        let victims: Vec<String> = {
            let mut ix = self.lock();
            let mut total = ix.total();
            let mut out = vec![];
            let mut i = 0;
            while total > self.max_bytes && i < ix.order.len() {
                if ix.order[i].0 == keep {
                    i += 1;
                    continue;
                }
                let (id, size) = ix.order.remove(i).expect("in range");
                total -= size;
                out.push(id);
            }
            out
        };
        for id in victims {
            // a worker may still read it: its mmap keeps the unlinked inode alive
            let _ = std::fs::remove_dir_all(self.inputs.join(id));
        }
    }

    pub fn total_bytes(&self) -> u64 {
        self.lock().total()
    }

    // --- requests ---------------------------------------------------------------------------------

    /// A fresh `req/<token>-<n>/` with `in/` and `out/`.
    pub fn request_dir(&self) -> Result<PathBuf> {
        let n = self.seq.fetch_add(1, Ordering::Relaxed);
        let d = self.req_root.join(format!("{}-{n}", self.token));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("out"))?;
        std::fs::create_dir_all(d.join("in"))?;
        Ok(d)
    }

    /// A frame input for one request only (deleted with the request directory).
    pub fn request_frame(&self, req: &Path, handle: &str, result: &FetchResult) -> Result<PathBuf> {
        check_id(handle)?;
        let d = req.join("in").join(handle);
        std::fs::create_dir_all(&d)?;
        let tables = write_frame_tables(&d, handle, result)?;
        let body =
            json!({"version": FORMAT_VERSION, "handle": handle, "kind": "frame", "tables": tables});
        std::fs::write(d.join(meta_file(handle)), serde_json::to_vec(&body)?)?;
        Ok(d)
    }

    pub fn done(req: &Path) {
        let _ = std::fs::remove_dir_all(req);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tn-compute-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("scratch");
        d
    }

    fn db() -> duckdb::Connection {
        let con = tn_store::duck::open_in_memory().expect("duckdb");
        con.execute_batch(
            "CREATE TABLE dataset_rows (dataset_id VARCHAR, ts_ms BIGINT, series_id VARCHAR, avg DOUBLE,
               min DOUBLE, max DOUBLE, count BIGINT, lo DOUBLE, hi DOUBLE);
             CREATE TABLE series (series_id VARCHAR PRIMARY KEY, labels VARCHAR);
             INSERT INTO dataset_rows VALUES ('d1', 2000, 's2', 2.5, 2, 3, 2, NULL, NULL),
               ('d1', 1000, 's1', 1.0, 1, 1, 1, NULL, NULL), ('d1', 2000, 's1', NULL, NULL, NULL, 0, NULL, NULL),
               ('d2', 1000, 's1', 9, 9, 9, 1, 8, 10);
             INSERT INTO series VALUES ('s1', '{\"a\":\"1\"}'), ('s2', '{\"a\":\"2\"}');",
        )
        .expect("rows");
        con
    }

    fn meta(id: &str, unc: Option<Value>) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("id".into(), json!(id));
        m.insert("representation".into(), json!("bucket_agg"));
        m.insert("uncertainty".into(), unc.unwrap_or(Value::Null));
        m
    }

    #[test]
    fn exports_once_with_views_and_reads_back() {
        let root = scratch("export");
        let c = InputCache::open(&root, "tok1", DEFAULT_CACHE_BYTES).expect("cache");
        let con = db();
        let d = c.ensure(&con, "d1", &meta("d1", None)).expect("export");
        let again = c.ensure(&con, "d1", &meta("d1", None)).expect("hit");
        assert_eq!(d, again);
        assert_eq!(c.exports.load(Ordering::Relaxed), 1);
        let doc: Value =
            serde_json::from_slice(&std::fs::read(d.join("d1.meta.json")).expect("meta"))
                .expect("json");
        assert_eq!(
            doc["tables"],
            json!({"rows": "d1.arrow", "series": "d1.series.arrow"})
        );
        assert_eq!(doc["rows"], 3);
        assert_eq!(doc["kind"], "dataset");
        let rows = read_ipc(&d.join("d1.arrow")).expect("rows");
        let s = rows[0].schema();
        assert_eq!(
            s.field_with_name("series_id").expect("col").data_type(),
            &DataType::Utf8View
        );
        assert!(s.field_with_name("lo").is_err(), "no interval declared");
        let ts = ints(rows[0].column(0)).expect("ts");
        assert_eq!(
            ts,
            vec![Some(1000), Some(2000), Some(2000)],
            "ordered by series, then time"
        );
        // an interval is exported as lo/hi
        let d2 = c
            .ensure(&con, "d2", &meta("d2", Some(json!({"kind": "declared"}))))
            .expect("export");
        let rows = read_ipc(&d2.join("d2.arrow")).expect("rows");
        assert_eq!(
            floats(rows[0].column_by_name("hi").expect("hi")).expect("hi"),
            vec![Some(10.0)]
        );
        c.forget(&["d1".into()]);
        assert!(!d.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn trims_least_recently_used_and_clears_requests_and_other_tokens() {
        let root = scratch("trim");
        std::fs::create_dir_all(root.join("req/old-1")).expect("req");
        std::fs::create_dir_all(root.join("inputs/other/d9")).expect("other");
        let c = InputCache::open(&root, "tok", 1).expect("cache");
        assert!(!root.join("req/old-1").exists() && !root.join("inputs/other").exists());
        let con = db();
        let d1 = c.ensure(&con, "d1", &meta("d1", None)).expect("d1");
        let d2 = c.ensure(&con, "d2", &meta("d2", None)).expect("d2");
        assert!(
            !d1.exists() && d2.exists(),
            "over budget: the older export goes"
        );
        let req = c.request_dir().expect("req");
        let fr = FetchResult {
            buckets: vec![Bucket {
                ts_ms: 1,
                series_id: "s".into(),
                avg: Some(1.5),
                min: None,
                max: None,
                count: Some(3),
            }],
            series: vec![SeriesRow {
                series_id: "s".into(),
                labels: "{}".into(),
            }],
            ..Default::default()
        };
        let fin = c.request_frame(&req, "history", &fr).expect("frame");
        // a frame written as an output reads back the same
        let out = req.join("out").join("filtered");
        std::fs::create_dir_all(&out).expect("out");
        write_frame_tables(&out, "filtered", &fr).expect("tables");
        std::fs::write(
            out.join("filtered.meta.json"),
            br#"{"version": 1, "kind": "frame"}"#,
        )
        .expect("meta");
        let (back, _) = read_frame_output(&out, "filtered").expect("read");
        assert_eq!(back.buckets, fr.buckets);
        assert_eq!(back.series, fr.series);
        assert!(fin.join("history.arrow").exists());
        InputCache::done(&req);
        assert!(!req.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ids_are_checked() {
        assert!(check_id("d12").is_ok());
        assert!(check_id("h-op-1-2").is_ok());
        assert!(check_id("../x").is_err());
        assert!(check_id("").is_err());
        assert_eq!(cache_bytes("2g"), 2 << 30);
        assert_eq!(cache_bytes(""), DEFAULT_CACHE_BYTES);
    }

    #[test]
    fn a_table_output_is_stored_as_given_and_exported_back() {
        use duckdb::arrow::array::{
            BooleanArray, Date32Array, Float32Array, Int32Array, TimestampMicrosecondArray,
        };
        use duckdb::arrow::datatypes::TimeUnit;
        let d = scratch("table-rows");
        let con = db();
        let sch = schema(&[
            ("road", sv()),
            ("n", DataType::Int32),
            ("share", DataType::Float32),
            ("ok", DataType::Boolean),
            ("day", DataType::Date32),
            (
                "at",
                DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
            ),
        ]);
        let batch = RecordBatch::try_new(
            sch.clone(),
            vec![
                Arc::new(StringViewArray::from(vec![Some("a"), None])),
                Arc::new(Int32Array::from(vec![Some(3), Some(-1)])),
                Arc::new(Float32Array::from(vec![Some(0.5), None])),
                Arc::new(BooleanArray::from(vec![Some(true), Some(false)])),
                Arc::new(Date32Array::from(vec![Some(20_458), None])),
                Arc::new(
                    TimestampMicrosecondArray::from(vec![Some(1_767_571_200_000_000), None])
                        .with_timezone("UTC"),
                ),
            ],
        )
        .expect("batch");
        let file = d.join("out.arrow");
        write_ipc(&file, &sch, &[batch]).expect("ipc");
        assert_eq!(
            load_table_rows(&con, &file, "\"tbl_d9\"", "tbl_d9").expect("load"),
            2
        );
        let types: Vec<String> = con
            .prepare("DESCRIBE SELECT * FROM tbl_d9")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<duckdb::Result<_>>()
            .unwrap();
        assert_eq!(
            types,
            [
                "VARCHAR",
                "INTEGER",
                "FLOAT",
                "BOOLEAN",
                "DATE",
                "TIMESTAMP WITH TIME ZONE"
            ]
        );
        let (files, n) = write_table_rows(&con, &d, "d9", "\"tbl_d9\"").expect("export");
        assert_eq!(n, 2);
        assert_eq!(files["rows"], json!("d9.arrow"));
        let back = read_ipc(&d.join("d9.arrow")).expect("read");
        let b = &back[0];
        assert_eq!(b.schema().field(0).data_type(), &DataType::Utf8View);
        assert_eq!(strings(b.column(0)).unwrap(), ["a", ""]);
        assert!(b.column(0).is_null(1));
        assert_eq!(ints(b.column(1)).unwrap()[..1], [Some(3)]);
        assert!(b.column(2).is_null(1));
        // a column a table cannot keep is refused, naming it
        let bad = schema(&[("xs", DataType::Binary)]);
        let empty = RecordBatch::new_empty(bad.clone());
        write_ipc(&d.join("bad.arrow"), &bad, &[empty]).expect("ipc");
        let e = load_table_rows(&con, &d.join("bad.arrow"), "\"tbl_d10\"", "tbl_d10").unwrap_err();
        assert!(format!("{e:#}").contains("column \"xs\""), "{e:#}");
        let _ = std::fs::remove_dir_all(d);
    }
}
