//! Tables: an external file imported into the datastore as a table dataset (port of
//! `core/tables.py`, `TelemetryService.import_table`, `DatasetStore.put_table` / `get_table` and
//! the parts of `exchange/tables.py` an import reaches: `check_table`, `time_span`,
//! `arrow_type_name`).
//!
//! A table dataset (representation "table") holds any columns, with no series and no time grid,
//! in a DuckDB table of its own (`"tbl_<id>"`). It is evidence about itself, never about a
//! telemetry source: its `source` is `TABLE_SOURCE` (see `is_table_derived`, `scope_hint`).
//!
//! CSV is read here, not by polars: the column types follow polars' inference (`read_csv` with
//! `try_parse_dates=True`, every row inferred) for the forms an export holds: integers, floats,
//! booleans, text, dates (`%Y-%m-%d`, `%Y/%m/%d`, `%Y.%m.%d`, `%d-%m-%Y`, `%d/%m/%Y`, `%d.%m.%Y`),
//! times of day and ISO-8601 date-times (naive, or with `Z` / an offset: UTC). Parquet is read by
//! DuckDB.

use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tn_model::dataset::DatasetMeta;
use tn_model::time::{days_from_civil, format_duration, iso};

use crate::app::App;
use crate::error::{AppError, Result};
use crate::pyjson::{self, repr_str};

pub const TABLE: &str = "table";
/// the `source` of an imported table and of everything computed from one alone
pub const TABLE_SOURCE: &str = "table";
pub const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_CSV_TEXT_BYTES: usize = 5 * 1024 * 1024;
pub const TABLE_MAX_ROWS: usize = 5_000_000;
pub const TABLE_MAX_COLUMNS: usize = 500;
pub const TABLE_MAX_BYTES: usize = 1 << 30;
/// columns listed in a summary; the rest are counted
pub const SUMMARY_COLUMNS: usize = 80;
/// caveat: a naive timestamp column was read as UTC
pub const NAIVE_TIME: &str = "time_column_naive_utc";
const ACTOR: &str = "claude";
const CSV_NULLS: &[&str] = &[
    "", "#N/A", "#N/A N/A", "#NA", "-1.#IND", "-1.#QNAN", "-NaN", "-nan", "1.#IND", "1.#QNAN", "N/A", "NA", "NULL",
    "NaN", "n/a", "nan", "null",
];
const FORMATS: &[(&str, &str, Option<&str>)] = &[
    (".csv", "csv", Some(",")),
    (".tsv", "csv", Some("\t")),
    (".parquet", "parquet", None),
    (".pq", "parquet", None),
];
const RAGGED: &str = "found more fields than defined in 'Schema'\n\nConsider setting 'truncate_ragged_lines=True'.";

static NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_]{0,63}$").unwrap_or_else(|_| unreachable!()));
static INT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-?\d+$").unwrap_or_else(|_| unreachable!()));
static FLOAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[-+]?((\d*\.\d+)([eE][-+]?\d+)?|inf|NaN|(\d+)[eE][-+]?\d+|\d+\.)$").unwrap_or_else(|_| unreachable!())
});
static BOOL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(true|false)$").unwrap_or_else(|_| unreachable!()));
static ZONED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:[Zz]|[+-]\d{2}(?::?\d{2})?)$").unwrap_or_else(|_| unreachable!()));
static DATETIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\d{4})-(\d{1,2})-(\d{1,2})[T ](\d{1,2}):(\d{2})(?::(\d{2})(?:\.(\d{1,9}))?)?(Z|[+-]\d{2}:?\d{2})?$")
        .unwrap_or_else(|_| unreachable!())
});
static TIME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d{1,2}):(\d{2}):(\d{2})(?:\.\d{1,9})?$").unwrap_or_else(|_| unreachable!()));

fn refuse(code: &str, message: impl std::fmt::Display) -> AppError {
    AppError::invalid(format!("{code}: {message}"))
}

/// A column's type as `arrow_type_name` spells it, and how DuckDB stores it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Int,
    Huge,
    Float,
    Bool,
    Text,
    Date,
    Naive,
    Zoned,
    Time,
}

impl Kind {
    fn sql(self) -> &'static str {
        match self {
            Kind::Int => "BIGINT",
            Kind::Huge => "HUGEINT",
            Kind::Float => "DOUBLE",
            Kind::Bool => "BOOLEAN",
            Kind::Text => "VARCHAR",
            Kind::Date => "DATE",
            Kind::Naive => "TIMESTAMP",
            Kind::Zoned => "TIMESTAMPTZ",
            Kind::Time => "TIME",
        }
    }
}

/// A parsed cell.
#[derive(Clone, Debug, PartialEq)]
enum Cell {
    Null,
    Int(i64),
    Huge(i128),
    Float(f64),
    Bool(bool),
    Text(String),
    /// days since the epoch
    Date(i32),
    /// microseconds since the epoch (UTC for a zoned one)
    Micros(i64),
}

struct Column {
    name: String,
    kind: Kind,
    cells: Vec<Cell>,
}

/// A table read for import (`ImportedTable`).
pub struct Imported {
    columns: Vec<Column>,
    rows: usize,
    pub origin: Map<String, Value>,
    pub start_ms: i64,
    pub end_ms: i64,
    pub caveats: Vec<String>,
    /// parquet: the file DuckDB reads (the bytes hashed)
    parquet: Option<PathBuf>,
    parquet_types: Vec<(String, String)>,
}

// --- CSV -------------------------------------------------------------------------------------

/// Records of `text` split on `sep`, quotes honoured (RFC 4180). Blank lines are skipped.
fn csv_records(text: &str, sep: char) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut rec: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut any = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' => {
                quoted = true;
                any = true;
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' => {
                if any || !field.is_empty() || !rec.is_empty() {
                    rec.push(std::mem::take(&mut field));
                    out.push(std::mem::take(&mut rec));
                }
                any = false;
            }
            c if c == sep => {
                rec.push(std::mem::take(&mut field));
                any = true;
            }
            c => {
                field.push(c);
                any = true;
            }
        }
    }
    if any || !field.is_empty() || !rec.is_empty() {
        rec.push(field);
        out.push(rec);
    }
    out
}

fn civil_ok(y: i64, m: i64, d: i64) -> bool {
    (1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// A date in one of polars' inferred forms: (format index, days since the epoch).
fn date_of(s: &str) -> Option<(usize, i32)> {
    for (i, sep) in ['-', '/', '.'].iter().enumerate() {
        let parts: Vec<&str> = s.split(*sep).collect();
        if parts.len() != 3
            || !parts
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let n: Vec<i64> = parts.iter().filter_map(|p| p.parse().ok()).collect();
        if parts[0].len() == 4 && parts[1].len() <= 2 && parts[2].len() <= 2 && civil_ok(n[0], n[1], n[2]) {
            return Some((i, days_from_civil(n[0], n[1], n[2]) as i32));
        }
        if parts[2].len() == 4 && parts[0].len() <= 2 && parts[1].len() <= 2 && civil_ok(n[2], n[1], n[0]) {
            return Some((3 + i, days_from_civil(n[2], n[1], n[0]) as i32));
        }
    }
    None
}

/// An ISO-8601 date-time: (zoned, microseconds since the epoch, UTC when zoned).
fn datetime_of(s: &str) -> Option<(bool, i64)> {
    let c = DATETIME.captures(s)?;
    let num = |i: usize| c.get(i).map_or(Some(0), |m| m.as_str().parse::<i64>().ok());
    let (y, mo, d, h, mi, sec) = (num(1)?, num(2)?, num(3)?, num(4)?, num(5)?, num(6)?);
    if !civil_ok(y, mo, d) || h > 23 || mi > 59 || sec > 59 {
        return None;
    }
    let frac = c.get(7).map_or(0, |m| {
        let digits = format!("{:0<6}", m.as_str());
        digits[..6].parse::<i64>().unwrap_or(0)
    });
    let mut us = ((days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec) * 1_000_000) + frac;
    let zone = c.get(8).map(|m| m.as_str());
    if let Some(z) = zone
        && z != "Z"
    {
        let sign = if z.starts_with('-') { -1 } else { 1 };
        let digits: String = z[1..].chars().filter(char::is_ascii_digit).collect();
        let (oh, om): (i64, i64) = (digits[..2].parse().ok()?, digits[2..].parse().ok()?);
        us -= sign * (oh * 3600 + om * 60) * 1_000_000;
    }
    Some((zone.is_some(), us))
}

/// What one non-null cell reads as, for inference.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Seen {
    Int,
    Huge,
    Float,
    Bool,
    Date(usize),
    Naive,
    Zoned,
    Time,
    Text,
}

fn seen(s: &str) -> Seen {
    if INT.is_match(s) {
        return if s.parse::<i64>().is_ok() {
            Seen::Int
        } else if s.parse::<i128>().is_ok() {
            Seen::Huge
        } else {
            Seen::Text
        };
    }
    if FLOAT.is_match(s) {
        return Seen::Float;
    }
    if BOOL.is_match(s) {
        return Seen::Bool;
    }
    if let Some((f, _)) = date_of(s) {
        return Seen::Date(f);
    }
    if let Some((zoned, _)) = datetime_of(s) {
        return if zoned { Seen::Zoned } else { Seen::Naive };
    }
    if TIME.is_match(s) {
        return Seen::Time;
    }
    Seen::Text
}

/// polars' supertype of two inferred cells: numbers widen, anything else mixed is text.
fn merge(a: Seen, b: Seen) -> Seen {
    use Seen::*;
    match (a, b) {
        _ if a == b => a,
        (Int, Huge) | (Huge, Int) => Huge,
        (Int | Huge, Float) | (Float, Int | Huge) => Float,
        _ => Text,
    }
}

fn py_float(s: &str) -> f64 {
    match s.trim_start_matches('+') {
        "inf" => f64::INFINITY,
        "-inf" => f64::NEG_INFINITY,
        t => t.parse().unwrap_or(f64::NAN),
    }
}

fn typed(raw: &[Option<String>]) -> (Kind, Vec<Cell>) {
    let mut kind: Option<Seen> = None;
    for s in raw.iter().flatten() {
        let k = seen(s);
        kind = Some(kind.map_or(k, |a| merge(a, k)));
    }
    let kind = match kind.unwrap_or(Seen::Text) {
        Seen::Int => Kind::Int,
        Seen::Huge => Kind::Huge,
        Seen::Float => Kind::Float,
        Seen::Bool => Kind::Bool,
        Seen::Date(_) => Kind::Date,
        Seen::Naive => Kind::Naive,
        Seen::Zoned => Kind::Zoned,
        Seen::Time => Kind::Time,
        Seen::Text => Kind::Text,
    };
    let cells = raw
        .iter()
        .map(|c| match c {
            None => Cell::Null,
            Some(s) => match kind {
                Kind::Int => s.parse().map_or(Cell::Null, Cell::Int),
                Kind::Huge => s.parse().map_or(Cell::Null, Cell::Huge),
                Kind::Float => Cell::Float(py_float(s)),
                Kind::Bool => Cell::Bool(s.eq_ignore_ascii_case("true")),
                Kind::Date => date_of(s).map_or(Cell::Null, |(_, d)| Cell::Date(d)),
                Kind::Naive | Kind::Zoned => datetime_of(s).map_or(Cell::Null, |(_, us)| Cell::Micros(us)),
                Kind::Time | Kind::Text => Cell::Text(s.clone()),
            },
        })
        .collect();
    (kind, cells)
}

fn parse_csv(data: &[u8], sep: &str, what: &str) -> Result<(Vec<Column>, usize)> {
    let unreadable = |e: &str| {
        let hint = if e.contains("utf-8") {
            " (text that is not UTF-8? re-encode the file as UTF-8)"
        } else {
            ""
        };
        refuse("unreadable", format!("{what} is not a readable csv file: {e}{hint}"))
    };
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    if data.is_empty() {
        return Err(unreadable("empty data from BytesIO"));
    }
    let text = std::str::from_utf8(data).map_err(|_| unreadable("invalid utf-8 sequence"))?;
    let sep = sep.chars().next().unwrap_or(',');
    let mut records = csv_records(text, sep).into_iter();
    let header = records.next().unwrap_or_default();
    let mut seen: Vec<&str> = Vec::new();
    for n in &header {
        if seen.contains(&n.as_str()) {
            return Err(refuse(
                "bad_table",
                format!("{what} has two columns named {}", repr_str(n)),
            ));
        }
        seen.push(n);
    }
    let width = header.len();
    let mut raw: Vec<Vec<Option<String>>> = vec![Vec::new(); width];
    let mut rows = 0;
    for rec in records {
        if rec.len() > width {
            return Err(unreadable(RAGGED));
        }
        for (c, col) in raw.iter_mut().enumerate() {
            let v = rec.get(c).filter(|v| !CSV_NULLS.contains(&v.as_str())).cloned();
            col.push(v);
        }
        rows += 1;
    }
    let columns = header
        .into_iter()
        .zip(raw)
        .map(|(name, cells)| {
            let (kind, cells) = typed(&cells);
            Column { name, kind, cells }
        })
        .collect();
    Ok((columns, rows))
}

// --- check_table, time_span ------------------------------------------------------------------

/// DuckDB's time zone, as Arrow names a TIMESTAMPTZ column read back.
fn time_zone(app: &App) -> String {
    let tz: Option<String> = app
        .duck
        .with(|con| {
            Ok::<_, AppError>(
                con.query_row("SELECT current_setting('TimeZone')", [], |r| r.get(0))
                    .ok(),
            )
        })
        .ok()
        .flatten();
    tz.unwrap_or_else(|| "UTC".into())
}

fn type_name(kind: Kind, tz: &str) -> String {
    match kind {
        Kind::Int => "int64".into(),
        Kind::Huge => "int128".into(),
        Kind::Float => "double".into(),
        Kind::Bool => "bool".into(),
        Kind::Text => "string".into(),
        Kind::Date => "date32[day]".into(),
        Kind::Naive => "timestamp[us]".into(),
        Kind::Zoned => format!("timestamp[us, tz={tz}]"),
        Kind::Time => "time64[ns]".into(),
    }
}

/// polars' `estimated_size` of the columns (fixed width, strings by their bytes).
fn estimated_size(columns: &[Column]) -> usize {
    columns
        .iter()
        .map(|c| {
            let width = match c.kind {
                Kind::Huge => 16,
                Kind::Bool => 1,
                Kind::Date => 4,
                Kind::Text | Kind::Time => 16,
                _ => 8,
            };
            let text: usize = c
                .cells
                .iter()
                .map(|v| match v {
                    Cell::Text(s) if s.len() > 12 => s.len(),
                    _ => 0,
                })
                .sum();
            c.cells.len() * width + text
        })
        .sum()
}

fn check_table(columns: &[Column], rows: usize, what: &str, tz: &str) -> Result<()> {
    if columns.is_empty() {
        return Err(refuse("bad_table", format!("{what} has no columns")));
    }
    if columns.len() > TABLE_MAX_COLUMNS {
        return Err(refuse(
            "over_limit",
            format!(
                "{what} has {} columns, at most {TABLE_MAX_COLUMNS}: select the columns the question needs first",
                columns.len()
            ),
        ));
    }
    if rows > TABLE_MAX_ROWS {
        return Err(refuse(
            "over_limit",
            format!("{what} has {rows} rows, at most {TABLE_MAX_ROWS}: filter or aggregate it first"),
        ));
    }
    let size = estimated_size(columns);
    if size > TABLE_MAX_BYTES {
        return Err(refuse(
            "over_limit",
            format!(
                "{what} takes {} MiB decoded, at most {} MiB: select fewer columns or rows first",
                size >> 20,
                TABLE_MAX_BYTES >> 20
            ),
        ));
    }
    let mut seen: Vec<String> = Vec::new();
    for c in columns {
        if c.name.trim().is_empty() || c.name.chars().count() > 128 {
            return Err(refuse(
                "bad_table",
                format!("{what} has a column name {} (empty or > 128)", repr_str(&c.name)),
            ));
        }
        if seen.contains(&c.name.to_lowercase()) {
            return Err(refuse(
                "bad_table",
                format!("{what} has two columns named {}", repr_str(&c.name)),
            ));
        }
        seen.push(c.name.to_lowercase());
    }
    for c in columns {
        if c.kind == Kind::Time {
            return Err(refuse(
                "bad_table",
                format!(
                    "column {} of {what} has type {}; a table keeps numbers, text, booleans, dates and times",
                    repr_str(&c.name),
                    type_name(c.kind, tz)
                ),
            ));
        }
    }
    Ok(())
}

/// `time_span`: the time column's (min, max) in epoch ms; ISO-8601 text is parsed and the
/// column replaced by the timestamps.
fn time_span(columns: &mut [Column], name: &str, what: &str, tz: &str) -> Result<(i64, i64)> {
    let bad = |m: String| AppError::invalid(format!("bad_time_column: {m}"));
    let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
    let Some(col) = columns.iter_mut().find(|c| c.name == name) else {
        let more = if names.len() > 20 { ", ..." } else { "" };
        return Err(bad(format!(
            "{what}: time column {} is not a column (columns: {}{more})",
            repr_str(name),
            names[..names.len().min(20)].join(", ")
        )));
    };
    let ms: Vec<Option<i64>> = match col.kind {
        Kind::Text => {
            let texts: Vec<&str> = col
                .cells
                .iter()
                .filter_map(|c| match c {
                    Cell::Text(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect();
            if let Some(naive) = texts.iter().find(|s| !ZONED.is_match(s)) {
                return Err(bad(format!(
                    "{} is text that is not ISO-8601 with a timezone ({} has no timezone); convert it in run_code, or \
                     import without time_column",
                    repr_str(name),
                    repr_str(naive)
                )));
            }
            let mut cells = Vec::with_capacity(col.cells.len());
            for c in &col.cells {
                cells.push(match c {
                    Cell::Text(s) => match datetime_of(s) {
                        Some((_, us)) => Cell::Micros(us / 1000 * 1000),
                        None => {
                            return Err(bad(format!(
                                "{} is text that is not ISO-8601 with a timezone (conversion from `str` to \
                                 `datetime[ms, UTC]` failed in column '{name}' for 1 out of {} values: [{}]); convert \
                                 it in run_code, or import without time_column",
                                repr_str(name),
                                texts.len(),
                                repr_str(s).replace('\'', "\"")
                            )));
                        }
                    },
                    _ => Cell::Null,
                });
            }
            col.cells = cells;
            col.kind = Kind::Zoned;
            col.cells
                .iter()
                .map(|c| match c {
                    Cell::Micros(us) => Some(us.div_euclid(1000)),
                    _ => None,
                })
                .collect()
        }
        Kind::Date => col
            .cells
            .iter()
            .map(|c| match c {
                Cell::Date(d) => Some(*d as i64 * 86_400_000),
                _ => None,
            })
            .collect(),
        Kind::Naive | Kind::Zoned => col
            .cells
            .iter()
            .map(|c| match c {
                Cell::Micros(us) => Some(us.div_euclid(1000)),
                _ => None,
            })
            .collect(),
        Kind::Int => col
            .cells
            .iter()
            .map(|c| match c {
                Cell::Int(v) => Some(*v),
                _ => None,
            })
            .collect(),
        Kind::Huge => col
            .cells
            .iter()
            .map(|c| match c {
                Cell::Huge(v) => Some(*v as i64),
                _ => None,
            })
            .collect(),
        k => {
            return Err(bad(format!(
                "{} has type {}; a time column holds timestamps, dates, epoch milliseconds or ISO-8601 text",
                repr_str(name),
                type_name(k, tz)
            )));
        }
    };
    let have: Vec<i64> = ms.into_iter().flatten().collect();
    let (Some(lo), Some(hi)) = (have.iter().min(), have.iter().max()) else {
        return Err(bad(format!("{} has no values", repr_str(name))));
    };
    Ok((*lo, *hi))
}

// --- reading the file ------------------------------------------------------------------------

/// `os.path.realpath`: links resolved; a path that does not exist is resolved as far as it does.
fn realpath(path: &str) -> PathBuf {
    let p = Path::new(path);
    if let Ok(r) = std::fs::canonicalize(p) {
        return r;
    }
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    let mut head = p;
    while let Some(parent) = head.parent() {
        if let Some(name) = head.file_name() {
            rest.push(name);
        }
        if let Ok(r) = std::fs::canonicalize(parent) {
            let mut out = r;
            for n in rest.iter().rev() {
                out.push(n);
            }
            return out;
        }
        head = parent;
    }
    p.to_path_buf()
}

fn strerror(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// (bytes, origin, format, delimiter, resolved path) of a file read
type FileRead = (Vec<u8>, Map<String, Value>, &'static str, Option<&'static str>, PathBuf);

/// The bytes of the one file `path` names, its origin and its (format, delimiter).
fn read_file(path: &str) -> Result<FileRead> {
    if path.trim().is_empty() || path.contains('\0') {
        return Err(refuse(
            "bad_path",
            format!("path {} is not a file path", repr_str(path)),
        ));
    }
    if !path.starts_with('/') {
        return Err(refuse(
            "bad_path",
            format!(
                "{} is relative; give an absolute path on the daemon's machine (a relative path would be read against \
                 the daemon's working directory)",
                repr_str(path)
            ),
        ));
    }
    let real = realpath(path);
    let shown = real.to_string_lossy().to_string();
    let suffix = real
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    let Some((_, form, delimiter)) = FORMATS.iter().find(|(s, _, _)| *s == suffix) else {
        return Err(refuse(
            "unsupported_format",
            format!(
                "{} is not a .csv, .tsv, .parquet, .pq file (judged by the name of the file read)",
                repr_str(&shown)
            ),
        ));
    };
    let mut f = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&real)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(refuse("not_found", format!("no file at {}", repr_str(&shown))));
        }
        Err(e) if e.kind() == std::io::ErrorKind::IsADirectory => {
            return Err(refuse(
                "bad_path",
                format!("{} is a directory, not a file", repr_str(&shown)),
            ));
        }
        Err(e) => return Err(refuse("unreadable", format!("{}: {}", repr_str(&shown), strerror(&e)))),
    };
    let st = f
        .metadata()
        .map_err(|e| refuse("unreadable", format!("{}: {}", repr_str(&shown), strerror(&e))))?;
    if !st.is_file() {
        return Err(refuse(
            "bad_path",
            format!("{} is not a regular file", repr_str(&shown)),
        ));
    }
    if st.len() > MAX_FILE_BYTES {
        return Err(refuse(
            "over_limit",
            format!(
                "{} is {} MiB, at most {} MiB: export the columns and rows the question needs",
                repr_str(&shown),
                st.len() >> 20,
                MAX_FILE_BYTES >> 20
            ),
        ));
    }
    let mut data = Vec::new();
    (&mut f)
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| refuse("unreadable", format!("{}: {}", repr_str(&shown), strerror(&e))))?;
    if data.len() as u64 > MAX_FILE_BYTES {
        return Err(refuse(
            "over_limit",
            format!("{} grew past {} MiB", repr_str(&shown), MAX_FILE_BYTES >> 20),
        ));
    }
    let mtime_ms = (st.mtime() as f64 + st.mtime_nsec() as f64 / 1e9) * 1000.0;
    let mut origin = Map::new();
    origin.insert("kind".into(), json!("file"));
    origin.insert("path".into(), json!(path));
    origin.insert("resolved".into(), json!(shown));
    origin.insert("format".into(), json!(form));
    origin.insert("bytes".into(), json!(data.len()));
    origin.insert("sha256".into(), json!(hex(&Sha256::digest(&data))));
    origin.insert("mtime".into(), json!(iso(mtime_ms as i64)));
    Ok((data, origin, form, *delimiter, real))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `read_import`: the file at `path` or the CSV text `csv` (exactly one).
pub fn read_import(
    app: &App,
    path: Option<&str>,
    csv: Option<&str>,
    time_column: Option<&str>,
    delimiter: Option<&str>,
) -> Result<Imported> {
    if path.is_none() == csv.is_none() {
        return Err(refuse("bad_path", "pass exactly one of path or csv"));
    }
    let delimiters = [(",", ","), (";", ";"), ("\t", "\t"), ("tab", "\t")];
    let chosen = match delimiter {
        None => None,
        Some(d) => match delimiters.iter().find(|(k, _)| *k == d) {
            Some((_, v)) => Some(*v),
            None => {
                return Err(refuse(
                    "bad_table",
                    format!("delimiter must be one of , ; tab, got {}", repr_str(d)),
                ));
            }
        },
    };
    let (data, mut origin, form, mut sep, what, real) = match (csv, path) {
        (Some(text), _) => {
            let data = text.as_bytes().to_vec();
            if data.len() > MAX_CSV_TEXT_BYTES {
                return Err(refuse(
                    "over_limit",
                    format!(
                        "CSV text is {} KiB, at most {} MiB: write it to a file and import the path",
                        data.len() >> 10,
                        MAX_CSV_TEXT_BYTES >> 20
                    ),
                ));
            }
            let mut origin = Map::new();
            origin.insert("kind".into(), json!("csv_text"));
            origin.insert("format".into(), json!("csv"));
            origin.insert("bytes".into(), json!(data.len()));
            origin.insert("sha256".into(), json!(hex(&Sha256::digest(&data))));
            (data, origin, "csv", Some(","), "the CSV text".to_string(), None)
        }
        (None, p) => {
            let (data, origin, form, sep, real) = read_file(p.unwrap_or_default())?;
            let what = pyjson::py_str(&origin["resolved"]);
            (data, origin, form, sep, what, Some(real))
        }
    };
    if let Some(d) = chosen {
        if form != "csv" {
            return Err(refuse("bad_table", "delimiter applies to CSV only"));
        }
        sep = Some(d);
    }
    if sep != Some(",") {
        origin.insert("delimiter".into(), json!(sep));
    }
    let tz = time_zone(app);
    let mut imported = if form == "parquet" {
        read_parquet(app, &data, real.as_deref(), &what, &tz)?
    } else {
        let (columns, rows) = parse_csv(&data, sep.unwrap_or(","), &what)?;
        Imported {
            columns,
            rows,
            origin: Map::new(),
            start_ms: 0,
            end_ms: 0,
            caveats: vec![],
            parquet: None,
            parquet_types: vec![],
        }
    };
    imported.origin = origin;
    if imported.parquet.is_none() {
        check_table(&imported.columns, imported.rows, &what, &tz)?;
    }
    if let Some(tc) = time_column {
        if imported.parquet.is_some() {
            let (lo, hi, naive) = parquet_time_span(app, &imported, tc, &what, &tz)?;
            if naive {
                imported.caveats.push(NAIVE_TIME.into());
            }
            (imported.start_ms, imported.end_ms) = (lo, hi);
        } else {
            if imported.columns.iter().any(|c| c.name == tc && c.kind == Kind::Naive) {
                imported.caveats.push(NAIVE_TIME.into());
            }
            (imported.start_ms, imported.end_ms) = time_span(&mut imported.columns, tc, &what, &tz)?;
        }
    }
    Ok(imported)
}

// --- parquet (read by DuckDB) ----------------------------------------------------------------

/// The Arrow name of a DuckDB column type (as polars reads the stored table back).
fn duck_type_name(t: &str, tz: &str) -> Option<String> {
    let t = t.to_uppercase();
    Some(
        match t.as_str() {
            "TINYINT" => "int8",
            "SMALLINT" => "int16",
            "INTEGER" => "int32",
            "BIGINT" => "int64",
            "HUGEINT" => "int128",
            "UTINYINT" => "uint8",
            "USMALLINT" => "uint16",
            "UINTEGER" => "uint32",
            "UBIGINT" => "uint64",
            "FLOAT" => "float",
            "DOUBLE" => "double",
            "BOOLEAN" => "bool",
            "VARCHAR" => "string",
            "DATE" => "date32[day]",
            "TIMESTAMP" | "TIMESTAMP_MS" | "TIMESTAMP_NS" | "TIMESTAMP_S" => "timestamp[us]",
            "TIMESTAMP WITH TIME ZONE" => return Some(format!("timestamp[us, tz={tz}]")),
            "\"NULL\"" | "NULL" => "null",
            d if d.starts_with("DECIMAL(") => {
                return Some(format!(
                    "decimal128({})",
                    d.trim_start_matches("DECIMAL(").trim_end_matches(')')
                ));
            }
            _ => return None,
        }
        .to_string(),
    )
}

fn read_parquet(app: &App, data: &[u8], real: Option<&Path>, what: &str, tz: &str) -> Result<Imported> {
    let unreadable = |e: String| refuse("unreadable", format!("{what} is not a readable parquet file: {e}"));
    // DuckDB reads a file: the bytes hashed, written aside, so a file swapped in is never read
    let dir = std::env::temp_dir().join(format!("tn-import-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| unreadable(e.to_string()))?;
    let file = dir.join(format!("{}.parquet", hex(&Sha256::digest(data))));
    std::fs::write(&file, data).map_err(|e| unreadable(e.to_string()))?;
    let _ = real;
    let src = file.to_string_lossy().replace('\'', "''");
    let (types, rows) = app
        .duck
        .with(|con| {
            let mut st = con.prepare(&format!("DESCRIBE SELECT * FROM read_parquet('{src}')"))?;
            let types: Vec<(String, String)> = st
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<duckdb::Result<_>>()?;
            let rows: i64 = con.query_row(&format!("SELECT count(*) FROM read_parquet('{src}')"), [], |r| r.get(0))?;
            Ok::<_, AppError>((types, rows as usize))
        })
        .map_err(|e| unreadable(e.message().to_string()))?;
    if rows > TABLE_MAX_ROWS || types.len() > TABLE_MAX_COLUMNS {
        return Err(refuse(
            "over_limit",
            format!(
                "{what} has {rows} rows x {} columns, at most {TABLE_MAX_ROWS} x {TABLE_MAX_COLUMNS}",
                types.len()
            ),
        ));
    }
    if types.is_empty() {
        return Err(refuse("bad_table", format!("{what} has no columns")));
    }
    let mut named = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (n, t) in &types {
        if n.trim().is_empty() || n.chars().count() > 128 {
            return Err(refuse(
                "bad_table",
                format!("{what} has a column name {} (empty or > 128)", repr_str(n)),
            ));
        }
        if seen.contains(&n.to_lowercase()) {
            return Err(refuse(
                "bad_table",
                format!("{what} has two columns named {}", repr_str(n)),
            ));
        }
        seen.push(n.to_lowercase());
        match duck_type_name(t, tz) {
            Some(name) => named.push((n.clone(), name)),
            None => {
                return Err(refuse(
                    "bad_table",
                    format!(
                        "column {} of {what} has type {}; a table keeps numbers, text, booleans, dates and times",
                        repr_str(n),
                        t.to_lowercase()
                    ),
                ));
            }
        }
    }
    Ok(Imported {
        columns: vec![],
        rows,
        origin: Map::new(),
        start_ms: 0,
        end_ms: 0,
        caveats: vec![],
        parquet: Some(file),
        parquet_types: named,
    })
}

fn parquet_time_span(app: &App, t: &Imported, column: &str, what: &str, tz: &str) -> Result<(i64, i64, bool)> {
    let bad = |m: String| AppError::invalid(format!("bad_time_column: {m}"));
    let Some((_, ty)) = t.parquet_types.iter().find(|(n, _)| n == column) else {
        let names: Vec<&str> = t.parquet_types.iter().map(|(n, _)| n.as_str()).collect();
        let more = if names.len() > 20 { ", ..." } else { "" };
        return Err(bad(format!(
            "{what}: time column {} is not a column (columns: {}{more})",
            repr_str(column),
            names[..names.len().min(20)].join(", ")
        )));
    };
    let src = t
        .parquet
        .as_ref()
        .map(|p| p.to_string_lossy().replace('\'', "''"))
        .unwrap_or_default();
    let c = format!("\"{}\"", column.replace('"', "\"\""));
    let expr = if ty.starts_with("timestamp") || ty.starts_with("date") {
        format!("epoch_ms(CAST({c} AS TIMESTAMP))")
    } else if ty.starts_with("int") || ty.starts_with("uint") {
        format!("CAST({c} AS BIGINT)")
    } else {
        return Err(bad(format!(
            "{} has type {ty}; a time column holds timestamps, dates, epoch milliseconds or ISO-8601 text",
            repr_str(column)
        )));
    };
    let (lo, hi): (Option<i64>, Option<i64>) = app.duck.with(|con| {
        Ok::<_, AppError>(con.query_row(
            &format!("SELECT min({expr}), max({expr}) FROM read_parquet('{src}')"),
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    })?;
    let (Some(lo), Some(hi)) = (lo, hi) else {
        return Err(bad(format!("{} has no values", repr_str(column))));
    };
    let _ = tz;
    Ok((lo, hi, ty == "timestamp[us]"))
}

// --- storing and reading a table dataset -----------------------------------------------------

fn table_name(id: &str) -> Result<String> {
    if id.is_empty() || id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(AppError::invalid(format!("not a dataset id: {}", repr_str(id))));
    }
    Ok(format!("\"tbl_{id}\""))
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn cell_sql(c: &Cell) -> duckdb::types::Value {
    use duckdb::types::{TimeUnit, Value as V};
    match c {
        Cell::Null => V::Null,
        Cell::Int(v) => V::BigInt(*v),
        Cell::Huge(v) => V::HugeInt(*v),
        Cell::Float(v) => V::Double(*v),
        Cell::Bool(v) => V::Boolean(*v),
        Cell::Text(s) => V::Text(s.clone()),
        Cell::Date(d) => V::Date32(*d),
        Cell::Micros(us) => V::Timestamp(TimeUnit::Microsecond, *us),
    }
}

/// `DatasetStore.put_table`: the rows in a DuckDB table of their own, the meta beside them.
fn put_table(
    app: &App,
    t: &Imported,
    name: &str,
    time_column: Option<&str>,
    description: Option<&str>,
) -> Result<Value> {
    let tz = time_zone(app);
    let id = app.with(|con| Ok(tn_store::workspace_db::next_id(con, "d")?))?;
    let tbl = table_name(&id)?;
    let columns: Vec<Value> = if t.parquet.is_some() {
        t.parquet_types
            .iter()
            .map(|(n, ty)| json!({"name": n, "type": ty}))
            .collect()
    } else {
        t.columns
            .iter()
            .map(|c| json!({"name": c.name, "type": type_name(c.kind, &tz)}))
            .collect()
    };
    let resolved = t.origin.get("resolved").map_or("CSV text".to_string(), pyjson::py_str);
    let meta = json!({
        "id": id,
        "source": TABLE_SOURCE,
        "expr": format!("table:{name}"),
        "start_ms": t.start_ms,
        "end_ms": t.end_ms,
        "step_ms": 0,
        "resolution_ms": 0,
        "representation": TABLE,
        "created_at_ms": app.now_ms(),
        "partial": 0,
        "quantile": null,
        "n_min": null,
        "scheme": null,
        "histogram": null,
        "source_caveats": t.caveats,
        "derived": null,
        "failed_spans": [],
        "member_gaps": [],
        "semantics_flags": {},
        "stale_ended_series": null,
        "reset_cells": null,
        "producer": {
            "kind": "import",
            "description": description.filter(|d| !d.is_empty()).map_or(format!("imported from {resolved}"), String::from),
        },
        "parents": [],
        "unit": null,
        "uncertainty": null,
        "fit": null,
        "query_language": "promql",
        "calendar_step": null,
        "series_interval": null,
        "table": {
            "name": name,
            "key": [],
            "intervals": {},
            "exact": [],
            "time_column": time_column,
            "origin": t.origin,
            "columns": columns,
            "rows": t.rows,
        },
    });
    app.duck.transaction(|con| {
        if let Some(file) = &t.parquet {
            let src = file.to_string_lossy().replace('\'', "''");
            con.execute_batch(&format!("CREATE TABLE {tbl} AS SELECT * FROM read_parquet('{src}')"))?;
        } else {
            let cols = t
                .columns
                .iter()
                .map(|c| format!("{} {}", quote(&c.name), c.kind.sql()))
                .collect::<Vec<_>>()
                .join(", ");
            con.execute_batch(&format!("CREATE TABLE {tbl} ({cols})"))?;
            let mut app_rows = con.appender(&format!("tbl_{id}"))?;
            for r in 0..t.rows {
                let row: Vec<duckdb::types::Value> = t.columns.iter().map(|c| cell_sql(&c.cells[r])).collect();
                app_rows.append_row(duckdb::appender_params_from_iter(row))?;
            }
            app_rows.flush()?;
        }
        con.execute(
            "INSERT INTO datasets VALUES (?, ?)",
            duckdb::params![id, pyjson::dumps(&meta)],
        )?;
        Ok::<_, AppError>(())
    })?;
    if let Some(file) = &t.parquet {
        let _ = std::fs::remove_file(file);
    }
    Ok(meta)
}

/// `DatasetStore.put_table` for a tn.put_table output (the kernel's ingest plan): the rows of
/// `rows_file` (Arrow IPC) stored as given in a DuckDB table of their own. `info` is
/// DatasetMeta.table without `columns` and `rows`, which are read off the stored table. No time
/// grid: start/end are the time column's range when it has one, else 0.
#[allow(clippy::too_many_arguments)]
pub fn put_code_table(
    app: &App,
    rows_file: &Path,
    source: &str,
    expr: &str,
    info: Map<String, Value>,
    lineage: crate::dataset_store::Lineage,
    start_ms: i64,
    end_ms: i64,
) -> Result<DatasetMeta> {
    let tz = time_zone(app);
    let id = app.with(|con| Ok(tn_store::workspace_db::next_id(con, "d")?))?;
    let tbl = table_name(&id)?;
    let mut meta = DatasetMeta::new(&id, source, expr, tn_model::time::TimeRange { start_ms, end_ms }, 0, 0);
    meta.representation = TABLE.into();
    meta.created_at_ms = app.now_ms();
    meta.source_caveats = lineage.caveats;
    meta.producer = Some(lineage.producer);
    meta.parents = lineage.parents;
    meta.unit = lineage.unit;
    meta.uncertainty = lineage.uncertainty;
    meta.fit = lineage.fit;
    app.duck.transaction(|con| {
        let n = tn_compute::inputs::load_table_rows(con, rows_file, &tbl, &format!("tbl_{id}"))
            .map_err(|e| AppError::Internal(format!("{expr}: {e:#}")))?;
        let mut st = con.prepare(&format!("DESCRIBE SELECT * FROM {tbl}"))?;
        let columns: Vec<Value> = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<duckdb::Result<Vec<_>>>()?
            .into_iter()
            .map(|(n, t)| {
                let ty = duck_type_name(&t, &tz).unwrap_or_else(|| t.to_lowercase());
                json!({"name": n, "type": ty})
            })
            .collect();
        let mut table = info;
        table.insert("columns".into(), Value::Array(columns));
        table.insert("rows".into(), json!(n));
        meta.table = Some(Value::Object(table));
        con.execute(
            "INSERT INTO datasets VALUES (?, ?)",
            duckdb::params![id, pyjson::dumps(&meta.to_json())],
        )?;
        Ok::<_, AppError>(())
    })?;
    Ok(meta)
}

/// `_export` of a table input: its rows, as stored, in `dir` (`{rows: file}`, the rows count).
pub fn export_rows(app: &App, dir: &Path, id: &str) -> Result<(Map<String, Value>, usize)> {
    let tbl = table_name(id)?;
    app.duck.with(|con| {
        tn_compute::inputs::write_table_rows(con, dir, id, &tbl).map_err(|e| AppError::Internal(format!("{id}: {e:#}")))
    })
}

/// Every table dataset's meta, in the order they were stored.
fn table_metas(app: &App) -> Result<Vec<DatasetMeta>> {
    let raw: Vec<String> = app.duck.with(|con| {
        let mut st = con.prepare("SELECT meta FROM datasets ORDER BY rowid")?;
        let rows = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<duckdb::Result<_>>()?;
        Ok::<_, AppError>(rows)
    })?;
    Ok(raw
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter_map(|v| DatasetMeta::from_json(&v).ok())
        .filter(|m| m.representation == TABLE)
        .collect())
}

fn info(meta: &DatasetMeta) -> Map<String, Value> {
    meta.table
        .as_ref()
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// The rows of a table dataset, in the order they were stored.
pub struct TableRows {
    /// (name, Arrow type name) per column
    pub columns: Vec<(String, String)>,
    /// row-major cells
    pub rows: Vec<Vec<duckdb::types::Value>>,
}

impl TableRows {
    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|(n, _)| n == name)
    }
}

/// `DatasetStore.get_table`: a table dataset's meta and rows.
pub fn get_table(app: &App, id: &str) -> Result<(DatasetMeta, TableRows)> {
    let meta = crate::dataset_store::meta(app, id)?;
    if meta.representation != TABLE {
        return Err(AppError::invalid(format!(
            "dataset {id} is {}, not a table",
            meta.representation
        )));
    }
    let tbl = table_name(id)?;
    let columns: Vec<(String, String)> = info(&meta)
        .get("columns")
        .and_then(Value::as_array)
        .map(|cs| {
            cs.iter()
                .map(|c| (pyjson::py_str(&c["name"]), pyjson::py_str(&c["type"])))
                .collect()
        })
        .unwrap_or_default();
    let width = columns.len();
    let rows = app.duck.with(|con| {
        let mut st = con.prepare(&format!("SELECT * FROM {tbl} ORDER BY rowid"))?;
        let mut q = st.query([])?;
        let mut out = Vec::new();
        while let Some(r) = q.next()? {
            let mut row = Vec::with_capacity(width);
            for i in 0..width {
                row.push(r.get::<_, duckdb::types::Value>(i)?);
            }
            out.push(row);
        }
        Ok::<_, AppError>(out)
    })?;
    Ok((meta, TableRows { columns, rows }))
}

/// Whether `meta` is a table or computed with one (a table anywhere in its lineage): evidence
/// about the table, not about a source (`is_table_derived`).
pub fn is_table_derived(meta: &DatasetMeta) -> bool {
    meta.source == TABLE_SOURCE
}

/// The table's own name (`DatasetMeta.table["name"]`), else its expr.
pub fn table_label(meta: &DatasetMeta) -> String {
    info(meta)
        .get("name")
        .filter(|n| pyjson::truthy(Some(n)))
        .map_or(meta.expr.clone(), pyjson::py_str)
}

/// A finding scope for evidence from this table dataset (`scope_hint`).
pub fn scope_hint(meta: &DatasetMeta) -> Value {
    let (start, end) = if meta.end_ms > meta.start_ms || meta.start_ms != 0 {
        let start = meta.start_ms.div_euclid(1000) * 1000;
        (start, (-(-meta.end_ms).div_euclid(1000) * 1000).max(start + 1000))
    } else {
        let end = -(-meta.created_at_ms).div_euclid(1000) * 1000;
        (end - 1000, end)
    };
    json!({
        "source": TABLE_SOURCE,
        "selector": table_label(meta),
        "start": iso(start),
        "end": iso(end),
        "step": format_duration(end - start),
        "aggregation": "table",
    })
}

const NUMERIC_PREFIXES: &[&str] = &["int", "uint", "double", "float", "decimal", "halffloat"];

/// The numeric columns of a table dataset, by name (as `cite_hint` judges them).
pub fn numeric_columns(meta: &DatasetMeta) -> Vec<String> {
    info(meta)
        .get("columns")
        .and_then(Value::as_array)
        .map(|cs| {
            cs.iter()
                .filter(|c| {
                    let t = pyjson::py_str(&c["type"]);
                    NUMERIC_PREFIXES.iter().any(|p| t.starts_with(p))
                })
                .map(|c| pyjson::py_str(&c["name"]))
                .collect()
        })
        .unwrap_or_default()
}

/// `cite_hint(meta, None)`: a citation skeleton naming the column to cite.
pub fn cite_hint(meta: &DatasetMeta) -> Value {
    cite_hint_rows(meta, None)
}

/// `cite_hint(meta, rows)`: a ready citation of one cell, as stored (the column to cite, first
/// row); without rows, the skeleton.
pub fn cite_hint_rows(meta: &DatasetMeta, rows: Option<&TableRows>) -> Value {
    let i = info(meta);
    let intervals = i
        .get("intervals")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let exact: Vec<String> = i
        .get("exact")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(pyjson::py_str).collect())
        .unwrap_or_default();
    let numeric = numeric_columns(meta);
    let pick = numeric
        .iter()
        .find(|c| intervals.contains_key(*c))
        .or_else(|| numeric.iter().find(|c| exact.contains(c)))
        .or(numeric.first());
    let mut stat = Map::new();
    stat.insert("kind".into(), json!("statistic"));
    stat.insert("dataset".into(), json!(meta.id));
    stat.insert("name".into(), json!(pick.map_or("<column>", |s| s.as_str())));
    if let (Some(rows), Some(pick)) = (rows.filter(|r| !r.rows.is_empty()), pick) {
        let first = &rows.rows[0];
        let cell = |c: &str| {
            rows.column(c)
                .map_or(Value::Null, |k| py_value(&first[k], &rows.columns[k].1))
        };
        let time_column = i.get("time_column").map(pyjson::py_str);
        let key: Vec<String> = match i.get("key").and_then(Value::as_array).filter(|k| !k.is_empty()) {
            Some(k) => k.iter().map(pyjson::py_str).collect(),
            None => rows
                .columns
                .iter()
                .map(|(n, _)| n.clone())
                .filter(|c| !numeric.contains(c) && Some(c) != time_column.as_ref())
                .take(2)
                .collect(),
        };
        stat.insert("value".into(), cell(pick));
        if let Some(lh) = intervals.get(pick).and_then(Value::as_array) {
            let lo = lh.first().map(pyjson::py_str).unwrap_or_default();
            let hi = lh.get(1).map(pyjson::py_str).unwrap_or_default();
            stat.insert("interval".into(), json!([cell(&lo), cell(&hi)]));
        } else if exact.contains(pick) {
            stat.insert("exact".into(), json!(true));
        } else {
            stat.insert("uncertainty_unknown".into(), json!(true));
        }
        let method = meta
            .producer
            .as_ref()
            .and_then(|p| p.get("description"))
            .filter(|d| pyjson::truthy(Some(d)))
            .map_or_else(|| json!("<how it was computed>"), Value::clone);
        stat.insert("method".into(), method);
        if rows.rows.len() > 1 {
            let row: Map<String, Value> = key.iter().map(|k| (k.clone(), num(cell(k)))).collect();
            stat.insert("params".into(), json!({"row": row}));
        }
    }
    Value::Object(stat)
}

/// A stored cell as Python reads it from polars (`row(named=True)`): numbers, text, booleans
/// as such; dates and times as `str()` gives them.
fn py_value(v: &duckdb::types::Value, ty: &str) -> Value {
    use duckdb::types::Value as V;
    match v {
        V::Null => Value::Null,
        V::Boolean(b) => json!(b),
        V::Float(x) => json!(*x as f64),
        V::Double(x) => json!(x),
        V::Timestamp(unit, t) => {
            use duckdb::types::TimeUnit as U;
            let us = match unit {
                U::Second => t * 1_000_000,
                U::Millisecond => t * 1000,
                U::Microsecond => *t,
                U::Nanosecond => t.div_euclid(1000),
            };
            let (secs, frac) = (us.div_euclid(1_000_000), us.rem_euclid(1_000_000));
            let s = iso(secs * 1000);
            let mut out = format!("{} {}", &s[..10], &s[11..19]);
            if frac != 0 {
                out.push_str(&format!(".{frac:06}"));
            }
            if ty.contains("tz=") {
                out.push_str("+00:00");
            }
            json!(out)
        }
        V::Text(t) => json!(t),
        V::Date32(_) => json!(cell_str(v)),
        V::TinyInt(_)
        | V::SmallInt(_)
        | V::Int(_)
        | V::BigInt(_)
        | V::UTinyInt(_)
        | V::USmallInt(_)
        | V::UInt(_)
        | V::UBigInt(_) => serde_json::from_str(&cell_str(v)).unwrap_or(Value::Null),
        V::HugeInt(x) => serde_json::from_str(&x.to_string()).unwrap_or_else(|_| json!(x.to_string())),
        V::Decimal(d) => json!(d.to_string()),
        other => json!(format!("{other:?}")),
    }
}

/// `_num`: a float to 6 significant digits, anything else as is.
fn num(v: Value) -> Value {
    match v.as_f64() {
        Some(x) if v.is_f64() => json!(pyjson::round_sig(x, 6)),
        _ => v,
    }
}

/// `summary(meta)`: what a tool answer says about a table dataset, never its rows.
pub fn summary(meta: &DatasetMeta) -> Value {
    summary_rows(meta, None, false)
}

/// rows a `preview` lists (a small table: a code output's grouped aggregate, to cite from)
pub const PREVIEW_ROWS: usize = 20;

/// `summary(meta, rows, preview)`: with `preview`, up to PREVIEW_ROWS rows of a small table;
/// with rows, a ready citation of its first row.
pub fn summary_rows(meta: &DatasetMeta, rows: Option<&TableRows>, preview: bool) -> Value {
    let i = info(meta);
    let cols = i.get("columns").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut out = Map::new();
    out.insert("dataset".into(), json!(meta.id));
    out.insert("name".into(), i.get("name").cloned().unwrap_or(Value::Null));
    out.insert("representation".into(), json!(TABLE));
    out.insert("rows".into(), i.get("rows").cloned().unwrap_or(Value::Null));
    out.insert(
        "columns".into(),
        json!(
            cols.iter()
                .take(SUMMARY_COLUMNS)
                .map(|c| format!("{}: {}", pyjson::py_str(&c["name"]), pyjson::py_str(&c["type"])))
                .collect::<Vec<_>>()
        ),
    );
    if cols.len() > SUMMARY_COLUMNS {
        out.insert("more_columns".into(), json!(cols.len() - SUMMARY_COLUMNS));
    }
    for k in ["key", "intervals", "exact", "time_column", "origin"] {
        if let Some(v) = i.get(k).filter(|v| pyjson::truthy(Some(v))) {
            out.insert(k.into(), v.clone());
        }
    }
    if i.get("time_column").is_some_and(|v| pyjson::truthy(Some(v))) {
        out.insert("time_range".into(), json!([iso(meta.start_ms), iso(meta.end_ms)]));
    }
    if let Some(u) = meta.uncertainty.as_ref().filter(|u| pyjson::truthy(Some(u))) {
        out.insert("uncertainty".into(), u.clone());
    }
    if !meta.source_caveats.is_empty() {
        out.insert("caveats".into(), json!(meta.source_caveats));
    }
    if let Some(rows) = rows.filter(|r| preview && r.rows.len() <= PREVIEW_ROWS) {
        let listed: Vec<Value> = rows
            .rows
            .iter()
            .map(|r| {
                let m: Map<String, Value> = rows
                    .columns
                    .iter()
                    .zip(r)
                    .map(|((n, ty), v)| (n.clone(), num(py_value(v, ty))))
                    .collect();
                Value::Object(m)
            })
            .collect();
        out.insert("preview".into(), Value::Array(listed));
    }
    out.insert("cite".into(), cite_hint_rows(meta, rows));
    out.insert("scope".into(), scope_hint(meta));
    Value::Object(out)
}

/// `TelemetryService.import_table`: one file (or CSV text) as a table dataset; the same name
/// and content imported again returns the stored dataset.
#[allow(clippy::too_many_arguments)]
pub fn import_table(
    app: &App,
    wid: &str,
    name: &str,
    path: Option<&str>,
    csv: Option<&str>,
    time_column: Option<&str>,
    delimiter: Option<&str>,
    description: Option<&str>,
) -> Result<Value> {
    if !NAME.is_match(name) {
        return Err(refuse(
            "bad_name",
            format!(
                "output name {} must be lowercase letters, digits and _ (start with a letter, at most 64 chars)",
                repr_str(name)
            ),
        ));
    }
    let got = read_import(app, path, csv, time_column, delimiter)?;
    let sha = pyjson::py_str(&got.origin["sha256"]);
    let same_name: Vec<DatasetMeta> = table_metas(app)?
        .into_iter()
        .filter(|m| m.code_node().is_none() && info(m).get("name").and_then(Value::as_str) == Some(name))
        .collect();
    let reused = same_name.iter().find(|m| {
        let i = info(m);
        i.get("origin").and_then(|o| o.get("sha256")).and_then(Value::as_str) == Some(sha.as_str())
            && i.get("time_column").and_then(Value::as_str) == time_column
    });
    let meta = match reused {
        Some(m) => m.clone(),
        None => {
            let v = put_table(app, &got, name, time_column, description)?;
            if let Some(file) = &got.parquet {
                let _ = std::fs::remove_file(file);
            }
            DatasetMeta::from_json(&v).map_err(|e| AppError::Internal(e.0))?
        }
    };
    let mut payload = json!({"expr": meta.expr, "table": name, "sha256": sha, "rows": got.rows});
    if reused.is_some() {
        payload["reused"] = json!(true);
    }
    app.tx(|tx| {
        app.log
            .append(tx, wid, ACTOR, "dataset.created", Some(&meta.id), payload)?;
        Ok(())
    })?;
    let mut out = summary(&meta);
    if reused.is_some() {
        out["reused"] = json!(true);
    }
    let others: Vec<&str> = same_name
        .iter()
        .map(|m| m.id.as_str())
        .filter(|i| *i != meta.id)
        .collect();
    if !others.is_empty() {
        out["same_name"] = json!(others);
    }
    Ok(out)
}

/// A cell as Python's `str()` spells it (bar names drawn from a table column).
fn cell_str(v: &duckdb::types::Value) -> String {
    use duckdb::types::Value as V;
    match v {
        V::Null => String::new(),
        V::Boolean(b) => if *b { "True" } else { "False" }.into(),
        V::TinyInt(x) => x.to_string(),
        V::SmallInt(x) => x.to_string(),
        V::Int(x) => x.to_string(),
        V::BigInt(x) => x.to_string(),
        V::HugeInt(x) => x.to_string(),
        V::UTinyInt(x) => x.to_string(),
        V::USmallInt(x) => x.to_string(),
        V::UInt(x) => x.to_string(),
        V::UBigInt(x) => x.to_string(),
        V::Float(x) => pyjson::float_repr(*x as f64),
        V::Double(x) => pyjson::float_repr(*x),
        V::Text(s) => s.clone(),
        V::Date32(d) => iso(*d as i64 * 86_400_000)[..10].to_string(),
        other => format!("{other:?}"),
    }
}

fn cell_f64(v: &duckdb::types::Value) -> Option<f64> {
    use duckdb::types::Value as V;
    Some(match v {
        V::TinyInt(x) => *x as f64,
        V::SmallInt(x) => *x as f64,
        V::Int(x) => *x as f64,
        V::BigInt(x) => *x as f64,
        V::HugeInt(x) => *x as f64,
        V::UTinyInt(x) => *x as f64,
        V::USmallInt(x) => *x as f64,
        V::UInt(x) => *x as f64,
        V::UBigInt(x) => *x as f64,
        V::Float(x) => *x as f64,
        V::Double(x) => *x,
        V::Decimal(d) => d.to_string().parse().ok()?,
        _ => return None,
    })
}

/// `plot_columns`: the columns of a table dataset to draw (plot_data(table=...)): {column:
/// values}, the label column's values as bar names, and the declared intervals as whiskers.
#[allow(clippy::type_complexity)]
pub fn plot_columns(
    app: &App,
    dataset: &str,
    columns: &[String],
    labels: Option<&str>,
) -> Result<(Map<String, Value>, Option<Vec<String>>, Option<Map<String, Value>>)> {
    let (meta, rows) = get_table(app, dataset)?;
    let i = info(&meta);
    if columns.is_empty() {
        return Err(AppError::invalid("table.columns: name the numeric columns to draw"));
    }
    for c in columns.iter().map(String::as_str).chain(labels) {
        if rows.column(c).is_none() {
            return Err(AppError::invalid(format!(
                "table {dataset} has no column {}",
                repr_str(c)
            )));
        }
    }
    let values = |ix: usize| -> Vec<Option<f64>> { rows.rows.iter().map(|r| cell_f64(&r[ix])).collect() };
    let mut data = Map::new();
    for c in columns {
        let ix = rows.column(c).unwrap_or_default();
        let ty = &rows.columns[ix].1;
        if !NUMERIC_PREFIXES.iter().any(|p| ty.starts_with(p)) {
            return Err(AppError::invalid(format!(
                "column {} of {dataset} has type {ty}: only numbers are drawn",
                repr_str(c)
            )));
        }
        data.insert(c.clone(), json!(values(ix)));
    }
    let names = labels.map(|l| {
        let ix = rows.column(l).unwrap_or_default();
        rows.rows.iter().map(|r| cell_str(&r[ix])).collect::<Vec<_>>()
    });
    let declared = i
        .get("intervals")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut whiskers = Map::new();
    for c in columns {
        let Some(Value::Array(pair)) = declared.get(c) else {
            continue;
        };
        let (Some(lo), Some(hi)) = (
            pair.first().and_then(Value::as_str).and_then(|n| rows.column(n)),
            pair.get(1).and_then(Value::as_str).and_then(|n| rows.column(n)),
        ) else {
            continue;
        };
        let v = values(rows.column(c).unwrap_or_default());
        let (lo, hi) = (values(lo), values(hi));
        whiskers.insert(
            c.clone(),
            json!(
                v.iter()
                    .zip(lo.iter().zip(&hi))
                    .map(|(v, (a, b))| match (v, a, b) {
                        (Some(_), Some(a), Some(b)) => json!([a, b]),
                        _ => Value::Null,
                    })
                    .collect::<Vec<_>>()
            ),
        );
    }
    Ok((data, names, (!whiskers.is_empty()).then_some(whiskers)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_types_as_polars() {
        let (cols, rows) = parse_csv(
            b"time,service,version,count,share,flag\n2026-01-04T21:00:00Z,api,1.2,3,0.25,true\n2026-01-04T22:30:00+01:00,\"w,b\",,5,1,False\n",
            ",",
            "x",
        )
        .unwrap();
        assert_eq!(rows, 2);
        let kinds: Vec<Kind> = cols.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            vec![Kind::Zoned, Kind::Text, Kind::Float, Kind::Int, Kind::Float, Kind::Bool]
        );
        assert_eq!(cols[1].cells[1], Cell::Text("w,b".into()));
        assert_eq!(cols[2].cells[1], Cell::Null);
        assert_eq!(cols[0].cells[1], Cell::Micros(1_767_562_200_000_000));
        assert_eq!(seen("+1"), Seen::Text);
        assert_eq!(seen("+1.5"), Seen::Float);
        assert_eq!(seen("01/02/2026"), Seen::Date(4));
        assert_eq!(seen("2026-13-01"), Seen::Text);
        assert_eq!(seen("10:00:00"), Seen::Time);
        assert!(parse_csv(b"a\n1,2\n", ",", "x").is_err());
    }
}
