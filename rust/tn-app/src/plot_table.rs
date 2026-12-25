//! Plot mode input: numbers handed over by the caller (Claude), parsed once into a [`PlotTable`]
//! (port of `core/plot_table.py`, `core/plot_csv.py` and the parser of `core/inline_series.py`).
//! A failure is a tool error whose text opens with the stable reason code, worded as the Python
//! `PlotTableError`; a limit is refused, never truncated.

use std::fmt::Display;

use regex::Regex;
use serde_json::{Map, Value};

use crate::error::{AppError, Result};
use crate::pyjson::{float_repr, py_repr, py_str, repr_str};
use crate::time::{parse_iso_time, parse_time};

pub const MAX_SERIES_PER_PANEL: usize = 8;
pub const MAX_POINTS_PER_TIME_SERIES: usize = 100_000;
pub const MAX_VALUES_PER_SAMPLE: usize = 1_000_000;
pub const MAX_BARS: usize = 50;
/// rows and columns of a heatmap matrix
pub const MAX_MATRIX_SIDE: usize = 100;
pub const MAX_CSV_BYTES: usize = 5 * 1024 * 1024;
pub const MAX_LABEL_CHARS: usize = 80;
/// charts/spec.py
pub const LINE_SERIES_BUDGET: usize = 5;
pub const MAX_WINDOWS: usize = 4;

pub const PIE_LIKE_KINDS: &[&str] = &["pie", "donut", "doughnut", "radial", "sunburst", "3d_pie"];
pub const PIE_REFUSAL: &str = "Pie charts are never rendered: angle and area are read less accurately than length, and \
slices are hard to compare. Use `kind=bar` (sorted, zero baseline) for parts of a whole.";
pub const CUMULATIVE_KINDS: &[&str] = &["ecdf", "qq", "quantile_curve", "ccdf"];
pub const SAMPLE_PLOT_KINDS: &[&str] = &["histogram", "ecdf", "qq", "quantile_curve", "ccdf"];
pub const BAR_KINDS: &[&str] = &["bar", "bar_grouped"];
const TIME_COLUMN_NAMES: &[&str] = &["ts", "time", "timestamp"];
pub const ANONYMOUS_COLUMN: &str = "values";
const MATRIX_COLUMN_PREFIX: &str = "c";

/// A refusal: `<reason>: <message>` (a ValueError the tools pass on as is).
pub fn refuse(reason: &str, message: impl Display) -> AppError {
    AppError::tool(format!("{reason}: {message}"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlotColumn {
    pub label: String,
    /// None is a missing value (JSON null)
    pub values: Vec<Option<f64>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlotTable {
    pub columns: Vec<PlotColumn>,
    /// one per row (bar category, matrix row), if supplied
    pub row_labels: Option<Vec<String>>,
    /// one per row, strictly increasing: a time axis
    pub time_ms: Option<Vec<i64>>,
}

impl PlotTable {
    pub fn row_count(&self) -> usize {
        self.columns.first().map_or(0, |c| c.values.len())
    }
}

/// A line the caller supplied: strictly increasing stamps, finite values.
#[derive(Clone, Debug, PartialEq)]
pub struct InlineSeries {
    pub label: String,
    pub ts_ms: Vec<i64>,
    pub values: Vec<f64>,
}

/// Python's `%g`: 6 significant digits, trailing zeros dropped.
pub fn fmt_g(v: f64) -> String {
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    if v.is_nan() {
        return "nan".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let exp = v.abs().log10().floor() as i32;
    // the exponent after rounding to 6 significant digits
    let sci = format!("{:.5e}", v);
    let (mant, e) = sci.split_once('e').unwrap_or((&sci, "0"));
    let e: i32 = e.parse().unwrap_or(exp);
    if (-4..6).contains(&e) {
        let decimals = (5 - e).max(0) as usize;
        let s = format!("{:.*}", decimals, v);
        let s = if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        };
        return s;
    }
    let mant = if mant.contains('.') {
        mant.trim_end_matches('0').trim_end_matches('.')
    } else {
        mant
    };
    format!("{mant}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
}

pub fn over_limit(limit: &str, maximum: usize, received: usize, column: Option<&str>) -> AppError {
    let target = column
        .map(|c| format!(" in column {}", repr_str(c)))
        .unwrap_or_default();
    refuse(
        "over_limit",
        format!("{limit}: limit is {maximum}, received {received}{target}"),
    )
}

pub fn check_column_count(count: usize, maximum: usize) -> Result<()> {
    if count > maximum {
        return Err(over_limit("series (columns) per panel", maximum, count, None));
    }
    Ok(())
}

pub fn check_label(label: &str, place: &str, taken: &[&str]) -> Result<()> {
    if label.trim().is_empty() {
        return Err(refuse("missing_label", format!("{place} has a blank label")));
    }
    let n = label.chars().count();
    if n > MAX_LABEL_CHARS {
        let head: String = label.chars().take(MAX_LABEL_CHARS).collect();
        return Err(over_limit("label length", MAX_LABEL_CHARS, n, Some(&head)));
    }
    if taken.contains(&label) {
        return Err(refuse(
            "duplicate_label",
            format!("label {} is used twice ({place})", repr_str(label)),
        ));
    }
    Ok(())
}

/// `number`: null is a missing value; a bool, string or non-finite number is refused.
fn number(raw: &Value, place: &str) -> Result<Option<f64>> {
    match raw {
        Value::Null => Ok(None),
        Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => Ok(n.as_f64()),
        other => Err(refuse(
            "not_finite",
            format!(
                "{place}: {} is not a finite number (use null for a missing value)",
                py_repr(other)
            ),
        )),
    }
}

/// A time-column cell: epoch milliseconds, or an ISO-8601 string with timezone.
fn time_cell(raw: &Value, place: &str) -> Result<Option<f64>> {
    match raw {
        Value::String(s) => parse_iso_time(s)
            .map(|t| Some(t as f64))
            .map_err(|e| refuse("ts_unparseable", format!("{place}: {}", e.message()))),
        other => number(other, place),
    }
}

fn time_column_index(labels: &[&str]) -> Result<usize> {
    let named: Vec<usize> = labels
        .iter()
        .enumerate()
        .filter(|(_, l)| TIME_COLUMN_NAMES.contains(&l.to_lowercase().as_str()))
        .map(|(i, _)| i)
        .collect();
    if named.len() > 1 {
        return Err(refuse("duplicate_label", "data has more than one time column"));
    }
    Ok(named.first().copied().unwrap_or(0))
}

fn row_labels(labels: Option<&[String]>, row_count: usize) -> Result<Option<Vec<String>>> {
    let Some(names) = labels else { return Ok(None) };
    if names.len() != row_count {
        return Err(refuse(
            "ragged",
            format!("labels has {} entries for {row_count} rows", names.len()),
        ));
    }
    for (i, name) in names.iter().enumerate() {
        let seen: Vec<&str> = names[..i].iter().map(String::as_str).collect();
        check_label(name, &format!("labels[{i}]"), &seen)?;
    }
    Ok(Some(names.to_vec()))
}

/// `{"a": [...], "b": [...]}`: keys are the labels; every column the same length unless
/// `unequal_lengths`. `time_column`: one of them is the time axis (not counted as a series; its
/// cells may be ISO-8601 strings).
pub fn parse_plot_columns(
    columns: &Map<String, Value>,
    labels: Option<&[String]>,
    time_column: bool,
    max_columns: usize,
    unequal_lengths: bool,
) -> Result<PlotTable> {
    if columns.is_empty() {
        return Err(refuse("empty", "data holds no columns"));
    }
    let keys: Vec<&str> = columns.keys().map(String::as_str).collect();
    let time_label = if time_column {
        Some(keys[time_column_index(&keys)?])
    } else {
        None
    };
    check_column_count(columns.len().saturating_sub(time_column as usize), max_columns)?;
    let mut parsed: Vec<PlotColumn> = Vec::new();
    for (label, raw) in columns {
        let taken: Vec<&str> = parsed.iter().map(|c| c.label.as_str()).collect();
        check_label(label, &format!("column {}", repr_str(label)), &taken)?;
        let Value::Array(cells) = raw else {
            return Err(refuse(
                "not_finite",
                format!("column {} must be a list of numbers", repr_str(label)),
            ));
        };
        if cells.is_empty() {
            return Err(refuse("empty", format!("column {} is empty", repr_str(label))));
        }
        if cells.len() > MAX_VALUES_PER_SAMPLE {
            return Err(over_limit(
                "values per column",
                MAX_VALUES_PER_SAMPLE,
                cells.len(),
                Some(label),
            ));
        }
        let is_time = time_label == Some(label.as_str());
        let values = cells
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let place = format!("column {}, index {i}", repr_str(label));
                if is_time {
                    time_cell(v, &place)
                } else {
                    number(v, &place)
                }
            })
            .collect::<Result<Vec<_>>>()?;
        parsed.push(PlotColumn {
            label: label.clone(),
            values,
        });
    }
    let first = parsed[0].values.len();
    if !unequal_lengths && parsed.iter().any(|c| c.values.len() != first) {
        let detail = parsed
            .iter()
            .map(|c| format!("{} has {}", repr_str(&c.label), c.values.len()))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(refuse("ragged", format!("columns differ in length: {detail}")));
    }
    let rows = row_labels(labels, first)?;
    Ok(PlotTable {
        columns: parsed,
        row_labels: rows,
        time_ms: None,
    })
}

/// `[1.2, 3.4, ...]`: one anonymous column named `values`.
pub fn parse_plot_array(values: &Value, labels: Option<&[String]>) -> Result<PlotTable> {
    let mut m = Map::new();
    m.insert(ANONYMOUS_COLUMN.into(), values.clone());
    parse_plot_columns(&m, labels, false, MAX_SERIES_PER_PANEL, false)
}

/// `[[...], [...]]`: rows of equal length; `columns` names the columns (default c0, c1, ...).
/// `time_column`: the first column is the time axis.
pub fn parse_plot_matrix(
    rows: &[Value],
    labels: Option<&[String]>,
    columns: Option<&[String]>,
    time_column: bool,
    max_columns: usize,
) -> Result<PlotTable> {
    if rows.is_empty() {
        return Err(refuse("empty", "matrix holds no rows"));
    }
    let mut cells: Vec<&Vec<Value>> = Vec::with_capacity(rows.len());
    for (r, row) in rows.iter().enumerate() {
        match row {
            Value::Array(a) => cells.push(a),
            _ => {
                return Err(refuse(
                    "not_finite",
                    format!("matrix row {r} must be a list of numbers"),
                ));
            }
        }
    }
    let width = cells[0].len();
    if width == 0 {
        return Err(refuse("empty", "matrix row 0 is empty"));
    }
    for (r, row) in cells.iter().enumerate() {
        if row.len() != width {
            return Err(refuse(
                "ragged",
                format!("matrix row {r} has {} values, row 0 has {width}", row.len()),
            ));
        }
    }
    check_column_count(width - time_column as usize, max_columns)?;
    if rows.len() > MAX_VALUES_PER_SAMPLE {
        return Err(over_limit("values per column", MAX_VALUES_PER_SAMPLE, rows.len(), None));
    }
    let names: Vec<String> = match columns {
        None => (0..width).map(|c| format!("{MATRIX_COLUMN_PREFIX}{c}")).collect(),
        Some(n) if n.len() != width => {
            return Err(refuse(
                "ragged",
                format!("columns has {} labels for {width} matrix columns", n.len()),
            ));
        }
        Some(n) => n.to_vec(),
    };
    let mut parsed: Vec<PlotColumn> = Vec::new();
    for (c, name) in names.iter().enumerate() {
        let taken: Vec<&str> = parsed.iter().map(|p| p.label.as_str()).collect();
        check_label(name, &format!("column {c}"), &taken)?;
        let values = cells
            .iter()
            .enumerate()
            .map(|(r, row)| {
                let place = format!("column {}, row {r}", repr_str(name));
                if time_column && c == 0 {
                    time_cell(&row[c], &place)
                } else {
                    number(&row[c], &place)
                }
            })
            .collect::<Result<Vec<_>>>()?;
        parsed.push(PlotColumn {
            label: name.clone(),
            values,
        });
    }
    let rl = row_labels(labels, rows.len())?;
    Ok(PlotTable {
        columns: parsed,
        row_labels: rl,
        time_ms: None,
    })
}

/// The table with its time column (ts, time or timestamp, else the first) moved to `time_ms`.
pub fn with_time_axis(table: PlotTable) -> Result<PlotTable> {
    let labels: Vec<&str> = table.columns.iter().map(|c| c.label.as_str()).collect();
    let at = time_column_index(&labels)?;
    let time = &table.columns[at];
    let mut stamps = Vec::with_capacity(time.values.len());
    for (r, v) in time.values.iter().enumerate() {
        match v {
            Some(x) if x.fract() == 0.0 => stamps.push(*x as i64),
            _ => {
                let shown = v.map_or("None".to_string(), float_repr);
                return Err(refuse(
                    "ts_unparseable",
                    format!(
                        "time column {}, row {r}: {shown} is not epoch milliseconds",
                        repr_str(&time.label)
                    ),
                ));
            }
        }
    }
    for r in 1..stamps.len() {
        if stamps[r] <= stamps[r - 1] {
            return Err(refuse(
                "ts_not_increasing",
                format!("time column {}, row {r} does not increase", repr_str(&time.label)),
            ));
        }
    }
    let mut rest = table.columns.clone();
    rest.remove(at);
    if rest.is_empty() {
        return Err(refuse("empty", "data has a time column but no value column"));
    }
    Ok(PlotTable {
        columns: rest,
        row_labels: table.row_labels,
        time_ms: Some(stamps),
    })
}

/// Refuse a pie-like kind (never mapped to bar) and any kind that cannot be drawn yet.
pub fn check_kind(kind: &str) -> Result<()> {
    if PIE_LIKE_KINDS.contains(&kind.trim().to_lowercase().as_str()) {
        return Err(refuse("refused_form", PIE_REFUSAL));
    }
    if kind != "line" {
        return Err(refuse(
            "unknown_kind",
            format!("kind {} is not drawable; supported: ('line',)", repr_str(kind)),
        ));
    }
    Ok(())
}

pub fn check_compute_opt_in(compute: Option<&str>) -> Result<()> {
    if let Some(c) = compute {
        return Err(refuse(
            "compute_unavailable",
            format!(
                "compute={} needs a compute server and none is reachable; drop the `compute` field to draw the plain chart.",
                repr_str(c)
            ),
        ));
    }
    Ok(())
}

pub fn check_matrix_rows(table: &PlotTable) -> Result<()> {
    let rows = table.columns.first().map_or(0, |c| c.values.len());
    if rows > MAX_MATRIX_SIDE {
        return Err(over_limit("matrix rows", MAX_MATRIX_SIDE, rows, None));
    }
    Ok(())
}

/// At most MAX_WINDOWS samples compared, and a Q-Q plot takes exactly two.
pub fn check_cumulative_shape(kind: &str, table: &PlotTable) -> Result<()> {
    check_column_count(table.columns.len(), MAX_WINDOWS)?;
    if kind == "qq" && table.columns.len() != 2 {
        return Err(refuse(
            "kind_shape_mismatch",
            format!(
                "qq plots the quantiles of one column against another: it needs exactly 2 columns, got {}",
                table.columns.len()
            ),
        ));
    }
    Ok(())
}

/// A line plot holds at most LINE_SERIES_BUDGET lines.
pub fn check_line_series_count(count: usize) -> Result<()> {
    check_column_count(count, MAX_SERIES_PER_PANEL)?;
    if count > LINE_SERIES_BUDGET {
        return Err(refuse(
            "over_limit",
            format!(
                "{count} lines in one plot, the limit is {LINE_SERIES_BUDGET}: call plot_data once per group of at most \
                 {LINE_SERIES_BUDGET} series (small multiples) and keep the same y-range on each so they compare"
            ),
        ));
    }
    Ok(())
}

/// Validate `[{label, ts: [...], values: [...]}]`; `ts` entries are epoch ms or ISO-8601.
pub fn parse_inline_series(raw: &[Map<String, Value>], now_ms: i64) -> Result<Vec<InlineSeries>> {
    if raw.is_empty() {
        return Err(AppError::tool("series must hold at least one series"));
    }
    let list = |v: Option<&Value>| -> Vec<Value> {
        match v {
            Some(Value::Array(a)) => a.clone(),
            _ => Vec::new(),
        }
    };
    let mut out: Vec<InlineSeries> = Vec::new();
    for (i, s) in raw.iter().enumerate() {
        let label = s.get("label").map(py_str).unwrap_or_default().trim().to_string();
        if label.is_empty() {
            return Err(AppError::tool(format!("series[{i}] needs a label")));
        }
        if out.iter().any(|o| o.label == label) {
            return Err(AppError::tool(format!(
                "series label {} is used twice",
                repr_str(&label)
            )));
        }
        let (ts, values) = (list(s.get("ts")), list(s.get("values")));
        if ts.is_empty() || ts.len() != values.len() {
            return Err(AppError::tool(format!(
                "series {}: ts and values must be non-empty and the same length (got {} and {})",
                repr_str(&label),
                ts.len(),
                values.len()
            )));
        }
        let stamps = ts
            .iter()
            .map(|t| parse_time(&py_str(t), now_ms).map_err(|e| AppError::tool(e.message())))
            .collect::<Result<Vec<i64>>>()?;
        for at in 1..stamps.len() {
            if stamps[at] <= stamps[at - 1] {
                return Err(refuse(
                    "ts_not_increasing",
                    format!(
                        "series {}: ts must be strictly increasing, index {at} does not increase",
                        repr_str(&label)
                    ),
                ));
            }
        }
        let mut floats = Vec::with_capacity(values.len());
        for (at, v) in values.iter().enumerate() {
            // a bool is an int in Python
            let x = match v {
                Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
                Value::Bool(b) => Some(*b as i64 as f64),
                _ => None,
            };
            match x {
                Some(x) => floats.push(x),
                None => {
                    return Err(refuse(
                        "not_finite",
                        format!(
                            "series {}: values must be finite numbers, index {at} is {}",
                            repr_str(&label),
                            py_repr(v)
                        ),
                    ));
                }
            }
        }
        out.push(InlineSeries {
            label,
            ts_ms: stamps,
            values: floats,
        });
    }
    Ok(out)
}

/// One line per value column; an empty cell is left out so the line shows a gap there.
pub fn csv_inline_series(table: &PlotTable) -> Result<Vec<InlineSeries>> {
    let Some(time) = &table.time_ms else {
        return Err(refuse(
            "kind_shape_mismatch",
            "a line needs a time column named ts, time or timestamp",
        ));
    };
    Ok(table
        .columns
        .iter()
        .map(|c| {
            let (ts, values): (Vec<i64>, Vec<f64>) = time
                .iter()
                .zip(&c.values)
                .filter_map(|(t, v)| v.map(|v| (*t, v)))
                .unzip();
            InlineSeries {
                label: c.label.clone(),
                ts_ms: ts,
                values,
            }
        })
        .collect())
}

// CSV ---------------------------------------------------------------------------------------

/// Python's `csv.reader(..., strict=True)` (excel dialect), blank rows dropped.
fn read_csv(text: &str) -> Result<Vec<Vec<String>>> {
    let malformed = |e: &str| refuse("csv_malformed", format!("CSV is malformed: {e}"));
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    // state: start of field, in unquoted field, in quoted field, quote inside quoted field
    #[derive(PartialEq)]
    enum S {
        Start,
        Plain,
        Quoted,
        QuoteInQuoted,
    }
    let mut st = S::Start;
    let mut line_has_content = false;
    let end_row = |row: &mut Vec<String>, field: &mut String, rows: &mut Vec<Vec<String>>, content: bool| {
        if content {
            row.push(std::mem::take(field));
            rows.push(std::mem::take(row));
        } else {
            field.clear();
            row.clear();
        }
    };
    while let Some(c) = chars.next() {
        match st {
            S::Start | S::Plain => match c {
                ',' => {
                    row.push(std::mem::take(&mut field));
                    line_has_content = true;
                    st = S::Start;
                }
                '\n' | '\r' => {
                    if c == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    let content = line_has_content || !field.is_empty() || st == S::Plain;
                    end_row(&mut row, &mut field, &mut rows, content);
                    line_has_content = false;
                    st = S::Start;
                }
                '"' if st == S::Start => {
                    st = S::Quoted;
                    line_has_content = true;
                }
                c => {
                    field.push(c);
                    st = S::Plain;
                }
            },
            S::Quoted => match c {
                '"' => st = S::QuoteInQuoted,
                c => field.push(c),
            },
            S::QuoteInQuoted => match c {
                '"' => {
                    field.push('"');
                    st = S::Quoted;
                }
                ',' => {
                    row.push(std::mem::take(&mut field));
                    st = S::Start;
                }
                '\n' | '\r' => {
                    if c == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    end_row(&mut row, &mut field, &mut rows, true);
                    line_has_content = false;
                    st = S::Start;
                }
                _ => return Err(malformed("',' expected after '\"'")),
            },
        }
    }
    match st {
        S::Quoted => return Err(malformed("unexpected end of data")),
        S::QuoteInQuoted => end_row(&mut row, &mut field, &mut rows, true),
        S::Plain => end_row(&mut row, &mut field, &mut rows, true),
        S::Start => {
            let content = line_has_content;
            end_row(&mut row, &mut field, &mut rows, content);
        }
    }
    Ok(rows)
}

fn read_rows(text: &str) -> Result<Vec<Vec<String>>> {
    let body = text.trim_start_matches('\u{feff}');
    let first_line = body.split('\n').next().unwrap_or("");
    if first_line.to_lowercase().starts_with("sep=") {
        return Err(refuse(
            "csv_unsupported_delimiter",
            "a leading sep= line is not supported; use ','",
        ));
    }
    let rows = read_csv(body)?;
    if rows.is_empty() {
        return Err(refuse("empty", "CSV is empty"));
    }
    if rows[0].len() == 1 {
        for (d, name) in [(';', "semicolon"), ('\t', "tab")] {
            if rows[0][0].contains(d) {
                return Err(refuse(
                    "csv_unsupported_delimiter",
                    format!("the header looks {name}-delimited; only ',' is supported"),
                ));
            }
        }
    }
    Ok(rows)
}

fn py_float(cell: &str) -> Option<f64> {
    let t = cell.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_lowercase();
    let unsigned = lower.trim_start_matches(['+', '-']);
    if matches!(unsigned, "inf" | "infinity" | "nan") {
        return t.parse::<f64>().ok().or(Some(if lower.contains("nan") {
            f64::NAN
        } else if lower.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        }));
    }
    if !t
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
    {
        return None;
    }
    t.parse().ok()
}

/// First row is the header, delimiter `,`. A ts/time/timestamp column is the time axis; a column
/// with a non-numeric cell is the label column (at most one); the rest are numeric, an empty cell
/// a missing value.
pub fn parse_plot_csv(text: &str, now_ms: i64) -> Result<PlotTable> {
    if text.len() > MAX_CSV_BYTES {
        return Err(over_limit("CSV size in bytes", MAX_CSV_BYTES, text.len(), None));
    }
    let rows = read_rows(text)?;
    let (header, body) = (&rows[0], &rows[1..]);
    if body.is_empty() {
        return Err(refuse("empty", "CSV has a header but no data rows"));
    }
    if body.len() > MAX_POINTS_PER_TIME_SERIES {
        return Err(over_limit(
            "points per series",
            MAX_POINTS_PER_TIME_SERIES,
            body.len(),
            None,
        ));
    }
    for (i, row) in body.iter().enumerate() {
        if row.len() != header.len() {
            return Err(refuse(
                "ragged",
                format!(
                    "CSV row {} has {} cells, the header has {}",
                    i + 2,
                    row.len(),
                    header.len()
                ),
            ));
        }
    }
    let names: Vec<String> = header.iter().map(|h| h.trim().to_string()).collect();
    for (c, name) in names.iter().enumerate() {
        let seen: Vec<&str> = names[..c].iter().map(String::as_str).collect();
        check_label(name, &format!("CSV column {c}"), &seen)?;
    }
    let time_idx: Vec<usize> = (0..names.len())
        .filter(|&c| TIME_COLUMN_NAMES.contains(&names[c].to_lowercase().as_str()))
        .collect();
    if time_idx.len() > 1 {
        return Err(refuse("csv_malformed", "CSV has more than one time column"));
    }
    let cells: Vec<Vec<String>> = (0..names.len())
        .map(|c| body.iter().map(|row| row[c].trim().to_string()).collect())
        .collect();
    let label_idx: Vec<usize> = (0..names.len())
        .filter(|c| !time_idx.contains(c) && !cells[*c].iter().all(|v| v.is_empty() || py_float(v).is_some()))
        .collect();
    if label_idx.len() > 1 {
        let shown = label_idx
            .iter()
            .map(|&c| repr_str(&names[c]))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(refuse(
            "csv_malformed",
            format!("CSV has more than one non-numeric column: [{shown}]"),
        ));
    }
    let numeric: Vec<usize> = (0..names.len())
        .filter(|c| !time_idx.contains(c) && !label_idx.contains(c))
        .collect();
    if numeric.is_empty() {
        return Err(refuse("empty", "CSV has no numeric column"));
    }
    check_column_count(numeric.len(), MAX_SERIES_PER_PANEL)?;
    let mut columns = Vec::with_capacity(numeric.len());
    for &c in &numeric {
        let mut values = Vec::with_capacity(body.len());
        for (i, v) in cells[c].iter().enumerate() {
            if v.is_empty() {
                values.push(None);
                continue;
            }
            let x = py_float(v).unwrap_or(f64::NAN);
            if !x.is_finite() {
                return Err(refuse(
                    "not_finite",
                    format!(
                        "column {}, CSV row {}: {} is not a finite number (use null for a missing value)",
                        repr_str(&names[c]),
                        i + 2,
                        float_repr(x)
                    ),
                ));
            }
            values.push(Some(x));
        }
        if values.iter().all(Option::is_none) {
            return Err(refuse("empty", format!("column {} has no values", repr_str(&names[c]))));
        }
        columns.push(PlotColumn {
            label: names[c].clone(),
            values,
        });
    }
    let row_labels = label_idx.first().map(|&c| cells[c].clone());
    let time_ms = match time_idx.first() {
        None => None,
        Some(&c) => {
            let mut stamps = Vec::with_capacity(body.len());
            for (i, cell) in cells[c].iter().enumerate() {
                let t = parse_time(cell, now_ms).map_err(|e| {
                    refuse(
                        "ts_unparseable",
                        format!("time cell {} in CSV row {}: {}", repr_str(cell), i + 2, e.message()),
                    )
                })?;
                stamps.push(t);
            }
            for r in 1..stamps.len() {
                if stamps[r] <= stamps[r - 1] {
                    return Err(refuse(
                        "ts_not_increasing",
                        format!("time in CSV row {} does not increase", r + 2),
                    ));
                }
            }
            Some(stamps)
        }
    };
    Ok(PlotTable {
        columns,
        row_labels,
        time_ms,
    })
}

// bars --------------------------------------------------------------------------------------

/// Bars need a label each (at most MAX_BARS); `bar` is one column, `bar_grouped` 2..MAX_WINDOWS.
pub fn check_bar_shape(kind: &str, table: &PlotTable) -> Result<()> {
    if table.row_labels.is_none() {
        return Err(refuse("missing_label", format!("{kind} needs labels: one per bar")));
    }
    if table.row_count() > MAX_BARS {
        return Err(over_limit("bars per bar chart", MAX_BARS, table.row_count(), None));
    }
    let count = table.columns.len();
    if kind == "bar" && count != 1 {
        return Err(refuse(
            "kind_shape_mismatch",
            format!("bar draws one column, got {count}: use kind=bar_grouped to compare columns"),
        ));
    }
    if kind == "bar_grouped" {
        check_column_count(count, MAX_WINDOWS)?;
        if count < 2 {
            return Err(refuse(
                "kind_shape_mismatch",
                "bar_grouped needs 2 to 4 columns: use kind=bar for one",
            ));
        }
    }
    Ok(())
}

pub type Whiskers = Vec<(String, Vec<Option<(f64, f64)>>)>;

/// scale "ratio" needs every value > 0; `intervals` maps a column to one [lo, hi] or null per row.
pub fn check_bar_values(
    table: &PlotTable,
    scale: &str,
    intervals: Option<&Map<String, Value>>,
) -> Result<Option<Whiskers>> {
    if scale != "linear" && scale != "ratio" {
        return Err(refuse(
            "kind_shape_mismatch",
            format!("scale must be one of linear, ratio, got {}", repr_str(scale)),
        ));
    }
    let ratio = scale == "ratio";
    let labels = table.row_labels.clone().unwrap_or_default();
    if ratio {
        for c in &table.columns {
            for (i, v) in c.values.iter().enumerate() {
                if let Some(v) = v
                    && *v <= 0.0
                {
                    let at = labels.get(i).cloned().unwrap_or_else(|| i.to_string());
                    return Err(refuse(
                        "not_positive",
                        format!(
                            "scale=ratio needs values > 0 (a ratio of positive amounts); column {}, row {i} ({at}) is {}",
                            repr_str(&c.label),
                            fmt_g(*v)
                        ),
                    ));
                }
            }
        }
    }
    let Some(intervals) = intervals else { return Ok(None) };
    let mut out: Whiskers = Vec::new();
    for (name, raw) in intervals {
        let Some(column) = table.columns.iter().find(|c| &c.label == name) else {
            let have = table
                .columns
                .iter()
                .map(|c| c.label.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(refuse(
                "bad_interval",
                format!(
                    "intervals names column {}, which data does not have (columns: {have})",
                    repr_str(name)
                ),
            ));
        };
        let rows = match raw {
            Value::Array(a) if a.len() == table.row_count() => a,
            _ => {
                return Err(refuse(
                    "bad_interval",
                    format!(
                        "intervals[{}] needs one [lo, hi] or null per row ({})",
                        repr_str(name),
                        table.row_count()
                    ),
                ));
            }
        };
        let mut got = Vec::with_capacity(rows.len());
        for (i, pair) in rows.iter().enumerate() {
            let v = column.values[i];
            if pair.is_null() {
                got.push(None);
                continue;
            }
            let place = format!("intervals[{}] row {i}", repr_str(name));
            let Some(v) = v else {
                return Err(refuse(
                    "bad_interval",
                    format!("{place}: the value is null, so the interval must be null"),
                ));
            };
            let nums: Option<Vec<f64>> = match pair {
                Value::Array(p) if p.len() == 2 => p
                    .iter()
                    .map(|x| match x {
                        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
                        Value::Bool(b) => Some(*b as i64 as f64),
                        _ => None,
                    })
                    .collect(),
                _ => None,
            };
            let Some(nums) = nums else {
                return Err(refuse(
                    "bad_interval",
                    format!("{place} must be [lo, hi] of finite numbers"),
                ));
            };
            let (lo, hi) = (nums[0], nums[1]);
            if !(lo <= v && v <= hi) {
                return Err(refuse(
                    "bad_interval",
                    format!(
                        "{place}: [{}, {}] does not hold the value {}",
                        fmt_g(lo),
                        fmt_g(hi),
                        fmt_g(v)
                    ),
                ));
            }
            if ratio && lo <= 0.0 {
                return Err(refuse(
                    "not_positive",
                    format!("{place}: a ratio interval needs lo > 0, got {}", fmt_g(lo)),
                ));
            }
            got.push(Some((lo, hi)));
        }
        out.push((name.clone(), got));
    }
    Ok(Some(out))
}

pub const RATIO_ON_ZERO_BASELINE: &str = "ratio_on_zero_baseline";
const UNIT_RATIO_WORDS: &[&str] = &[
    "ratio", "ratios", "x", "×", "vs", "versus", "index", "indexed", "change", "baseline", "fold",
];
const QUESTION_RATIO_WORDS: &[&str] = &["ratio", "ratios", "change"];
const RATIO_PHRASES: &[&str] = &["to baseline", "relative to", "% change", "percent change", "pct change"];
const DIMENSIONLESS_UNITS: &[&str] = &["", "ratio", "x", "×", "1", "fold", "times"];

fn tokens(text: &str) -> Vec<String> {
    let re = Regex::new(r"[a-z]+|×|%").expect("token regex");
    let mut t: Vec<String> = re.find_iter(text).map(|m| m.as_str().to_string()).collect();
    t.sort();
    t.dedup();
    t
}

/// Why linear (amount) bars look like ratios or changes against a baseline, or None.
pub fn ratio_suspicion(question: &str, unit: Option<&str>, table: &PlotTable) -> Option<String> {
    let u = unit.unwrap_or("").trim().to_lowercase();
    let q = question.to_lowercase();
    if let Some(hit) = tokens(&u).into_iter().find(|w| UNIT_RATIO_WORDS.contains(&w.as_str())) {
        return Some(format!("the unit names a ratio or change ({})", repr_str(&hit)));
    }
    if let Some(hit) = tokens(&q)
        .into_iter()
        .find(|w| QUESTION_RATIO_WORDS.contains(&w.as_str()))
    {
        return Some(format!("the question names a ratio or change ({})", repr_str(&hit)));
    }
    let per_time = Regex::new(r"\s/\s*(s|sec|second|seconds|m|min|minute|h|hour|day|d|ms)\b").expect("regex");
    let spaced = Regex::new(r"\s/\s").expect("regex");
    for (text, place) in [(&u, "unit"), (&q, "question")] {
        if let Some(p) = RATIO_PHRASES.iter().find(|p| text.contains(**p)) {
            return Some(format!(
                "the {place} names a change against a baseline ({})",
                repr_str(p)
            ));
        }
        if spaced.is_match(text) && !per_time.is_match(text) {
            return Some(format!("the {place} is a quotient (' / ')"));
        }
    }
    let values: Vec<f64> = table
        .columns
        .iter()
        .flat_map(|c| c.values.iter().flatten().copied())
        .collect();
    if (u == "%" || u == "percent") && values.iter().any(|v| *v < 0.0) {
        return Some("the values are percentages with negatives (a % change, not a share)".into());
    }
    if DIMENSIONLESS_UNITS.contains(&u.as_str())
        && values.len() >= 2
        && values.iter().all(|v| 0.0 < *v && *v < 10.0)
        && values.iter().any(|v| *v < 1.0)
        && values.iter().any(|v| *v > 1.0)
    {
        return Some("every value lies between 0 and 10, on both sides of 1".into());
    }
    None
}

pub fn ratio_warning(why: &str) -> String {
    format!(
        "{RATIO_ON_ZERO_BASELINE}: {why}, but the bars are drawn as amounts from zero, where x0.5 and x2 look unequal and \
         no change (1) is unmarked. If the values are ratios (a / b, now / baseline), draw again with scale=\"ratio\" \
         (log axis centred on 1); for % change pass 1 + pct/100 with scale=\"ratio\". If they are amounts or shares of a \
         whole, keep this."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn g_format_like_python() {
        for (v, want) in [
            (0.0, "0"),
            (1.5, "1.5"),
            (2.0, "2"),
            (1e-5, "1e-05"),
            (1234567.0, "1.23457e+06"),
            (0.62, "0.62"),
            (f64::INFINITY, "inf"),
            (f64::NEG_INFINITY, "-inf"),
        ] {
            assert_eq!(fmt_g(v), want);
        }
    }

    #[test]
    fn csv_reads_quotes_and_blank_lines() {
        let rows = read_csv("a,b\n\n\"x,y\",\"q\"\"\"\r\n1,\n").unwrap();
        assert_eq!(rows, vec![vec!["a", "b"], vec!["x,y", "q\""], vec!["1", ""]]);
        assert!(read_csv("\"a").is_err());
    }

    #[test]
    fn refusals_name_their_reason() {
        let e = parse_plot_csv("ts;a\n1;2\n", 0).unwrap_err();
        assert_eq!(
            e.message(),
            "csv_unsupported_delimiter: the header looks semicolon-delimited; only ',' is supported"
        );
        let t = parse_plot_array(&json!([0, 2]), Some(&["a".into(), "b".into()])).unwrap();
        let e = check_bar_values(&t, "ratio", None).unwrap_err();
        assert_eq!(
            e.message(),
            "not_positive: scale=ratio needs values > 0 (a ratio of positive amounts); column 'values', row 0 (a) is 0"
        );
    }
}
