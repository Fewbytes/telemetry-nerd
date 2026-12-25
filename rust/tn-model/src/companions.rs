//! Companion series and how ops carry them (pure parts of `model/companions.py`, spec
//! 2026-10-02 §3): the bucket_state of a stored dataset (`derive_states`, `supplied_states`),
//! how far a gap's change reaches after it (`post_gap_buckets`), and `settle_unobserved`, which
//! decides the fetched buckets that carry a value but observed no sample. The store-reading
//! `dataset_bundle` lives in tn-app (`companions`).
//!
//! Positions are byte offsets into the masked text (`exprkind::mask_strings` keeps bytes
//! aligned), as in exprkind.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::bucket_state::{self, ComputeOptions, LATTICE_MATCH, LATTICE_MATCH_CONFIGURED, Mode, State, StateRow};
use crate::calendar::{calendar_slots, calendar_step_of_label};
use crate::dataset::DatasetMeta;
use crate::error::Result;
use crate::exprkind::{close, mask_strings, range_windows_ms, strip_comments};
use crate::observed::counts_are_observed;
use crate::pytext::{lstrip, py_regex, rstrip};
use crate::series::{FailedSpan, FetchResult};
use crate::time::parse_duration;

/// An aggregation the source computes (its members cannot be seen).
pub static SOURCE_AGGREGATED: LazyLock<Regex> = LazyLock::new(|| {
    py_regex(
        r"(?i)\b(sum|avg|min|max|count|group|stddev|stdvar|topk|bottomk|quantile|count_values)\b\s*(by|without)?\s*(\([^)]*\))?\s*\(",
    )
});

static PREVIOUS_SAMPLE_FUNCS: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"(?i)\b(increase_pure|increase|delta|idelta)\s*\("));
static TILE_FUNCS: LazyLock<Regex> = LazyLock::new(|| py_regex(r"(?i)\b(increase_pure|increase|delta)\s*\("));
static RANGE_BODY: LazyLock<Regex> = LazyLock::new(|| py_regex(r"^\s*((?:[0-9]+[a-z]+)+)\s*(?::[^\]]*)?$"));
static SUBQUERY_CLOSE: LazyLock<Regex> = LazyLock::new(|| py_regex(r"\)\s*\["));
static LABEL_LISTS: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"(?i)\b(?:by|without|on|ignoring|group_left|group_right)\s*\([^()]*\)"));
static OFFSET: LazyLock<Regex> = LazyLock::new(|| py_regex(r"(?i)\boffset\s+-?[0-9a-z]+"));
static MATCHERS: LazyLock<Regex> = LazyLock::new(|| py_regex(r"\{[^{}]*\}"));
static BRACKETS: LazyLock<Regex> = LazyLock::new(|| py_regex(r"\[[^\]]*\]"));
static OPERAND: LazyLock<Regex> = LazyLock::new(|| py_regex(r"[a-zA-Z_:][\w:]*|\{\}"));

const NOT_SELECTORS: [&str; 13] = [
    "by",
    "without",
    "on",
    "ignoring",
    "group_left",
    "group_right",
    "bool",
    "and",
    "or",
    "unless",
    "offset",
    "inf",
    "nan",
];

/// Range in ms of the `[...]` opening at `open_idx` (a subquery's step is ignored), None if it is
/// not a literal duration.
fn bracket_duration(text: &str, open_idx: usize) -> Option<i64> {
    let end = close(text, open_idx).ok()?;
    let body = text.get(open_idx + 1..end)?;
    let m = RANGE_BODY.captures(body)?;
    parse_duration(&m[1]).ok()
}

fn open_of(text: &str, close_idx: usize) -> Option<usize> {
    let b = text.as_bytes();
    let mut depth = 0i64;
    for i in (0..=close_idx.min(b.len().saturating_sub(1))).rev() {
        match b[i] {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn top_level_bracket(text: &str, start: usize, end: usize) -> Option<usize> {
    let b = text.as_bytes();
    let mut depth = 0i64;
    for (i, &c) in b.iter().enumerate().take(end.min(b.len())).skip(start) {
        if c == b'[' && depth == 0 {
            return Some(i);
        }
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
    }
    None
}

fn safe_close(text: &str, idx: usize) -> usize {
    close(text, idx).unwrap_or(text.len())
}

/// Sum of the ranges of subqueries `(...)[range:step]` whose parenthesised expression holds the
/// call.
fn enclosing_subquery_ms(text: &str, call_open: usize, call_close: usize) -> i64 {
    let mut total = 0;
    for m in SUBQUERY_CLOSE.find_iter(text) {
        let bracket = m.end() - 1;
        let end = safe_close(text, bracket);
        if !text.get(bracket..end).is_some_and(|s| s.contains(':')) {
            continue;
        }
        let Some(paren) = open_of(text, m.start()) else {
            continue;
        };
        if paren <= call_open && m.start() >= call_close {
            total += bracket_duration(text, bracket).unwrap_or(0);
        }
    }
    total
}

/// How far (ms) the spike of each increase/increase_pure/delta/idelta call reaches in the
/// output: its own range (idelta: none) plus the ranges of subqueries around it; None where a
/// range cannot be parsed. Empty when the expression has no such call.
pub fn previous_sample_windows(expr: &str) -> Vec<Option<i64>> {
    let text = mask_strings(&strip_comments(expr));
    let mut out = vec![];
    for call in PREVIOUS_SAMPLE_FUNCS.captures_iter(&text) {
        let whole = call.get(0).expect("match");
        let open = whole.end() - 1;
        let Ok(end) = close(&text, open) else {
            out.push(None);
            continue;
        };
        let bracket = top_level_bracket(&text, whole.end(), end);
        let mut own = bracket.and_then(|b| bracket_duration(&text, b));
        if call[1].eq_ignore_ascii_case("idelta") {
            own = own.map(|_| 0);
        }
        out.push(own.map(|o| o + enclosing_subquery_ms(&text, open, end)));
    }
    out
}

/// How many buckets after a gap carry the gap: a reach of w covers ceil(w / step) steps; the
/// first bucket only if the range cannot be parsed or for idelta. 0: not applicable.
pub fn post_gap_buckets(expr: &str, step_ms: i64) -> i64 {
    let reaches = previous_sample_windows(expr);
    if reaches.is_empty() {
        return 0;
    }
    reaches
        .iter()
        .flatten()
        .filter(|w| **w != 0)
        .map(|w| -((-w).div_euclid(step_ms)))
        .fold(1, i64::max)
}

fn prev_char(text: &str, at: usize) -> Option<char> {
    text[..at].chars().next_back()
}

/// Whether a selector of the expression is read without a range window (an instant reading).
fn instant_operand(expr: &str) -> bool {
    let masked = mask_strings(&strip_comments(expr));
    let text = MATCHERS.replace_all(&masked, "{}");
    let text = LABEL_LISTS.replace_all(&text, " ");
    let text = OFFSET.replace_all(&text, " ");
    let text = BRACKETS.replace_all(&text, "[]").into_owned();
    for m in OPERAND.find_iter(&text) {
        let before = rstrip(&text[..m.start()]);
        if m.start() > 0 && prev_char(&text, m.start()).is_some_and(|c| c.is_alphanumeric() || "_:.".contains(c)) {
            continue; // inside a number or a longer name
        }
        let mut rest = lstrip(&text[m.end()..]);
        let tok = m.as_str();
        if tok == "{}" {
            if before
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || "_:".contains(c))
            {
                continue; // the matchers of a named selector, judged with its name
            }
        } else if NOT_SELECTORS.contains(&tok.to_lowercase().as_str()) || rest.starts_with('(') {
            continue;
        } else if let Some(r) = rest.strip_prefix("{}") {
            rest = lstrip(r);
        }
        if !rest.starts_with('[') {
            return true;
        }
    }
    false
}

/// (shortest range window longer than the step, whether it reads increase() tiles), or None
/// when a value without a sample is never the expression's own.
fn unobserved_rule(expr: &str, step_ms: i64) -> Result<Option<(Option<i64>, bool)>> {
    let windows = range_windows_ms(expr)?;
    if windows.is_empty() || instant_operand(expr) {
        return Ok(None);
    }
    let short: Vec<i64> = windows.iter().copied().filter(|w| *w <= step_ms).collect();
    let wide: Vec<i64> = windows.iter().copied().filter(|w| *w > step_ms).collect();
    if !short.is_empty() {
        if short.iter().any(|w| *w != step_ms) {
            return Ok(None);
        }
        let text = mask_strings(&strip_comments(expr));
        let mut tiles = 0usize;
        for call in TILE_FUNCS.find_iter(&text) {
            let end = safe_close(&text, call.end() - 1);
            let own = top_level_bracket(&text, call.end(), end).and_then(|b| bracket_duration(&text, b));
            tiles += usize::from(own == Some(step_ms));
        }
        if tiles != short.len() {
            return Ok(None);
        }
    }
    Ok(Some((wide.iter().copied().min(), !short.is_empty())))
}

/// Whether the value an expression has in a bucket that observed no sample of its own can be
/// the expression's real value there, not a fill (uup).
pub fn unobserved_values_hold(expr: &str, step_ms: i64) -> Result<bool> {
    Ok(unobserved_rule(expr, step_ms)?.is_some())
}

/// What `_states` needs besides the buckets.
pub struct StatesInput<'a> {
    pub expr: &'a str,
    pub start_ms: i64,
    pub end_ms: i64,
    pub step_ms: i64,
    pub resolution_ms: i64,
    pub failed: Vec<FailedSpan>,
    pub semantics_flags: &'a Map<String, Value>,
    pub stale_ended: Vec<String>,
    pub reset_cells: Vec<(String, i64)>,
    pub mode: Mode,
    pub slots: Option<Vec<i64>>,
}

/// series_id -> its job's learned interval (None: no per-job intervals recorded).
fn series_intervals(result: &FetchResult, by_job: Option<&Value>) -> Option<HashMap<String, i64>> {
    let by_job = by_job?.as_object()?;
    let mut out = HashMap::new();
    for s in &result.series {
        let labels = s.labels_map();
        let job = labels.get("job").map(crate::pyjson::py_str).unwrap_or_default();
        if let Some(v) = by_job.get(&job).and_then(Value::as_i64) {
            out.insert(s.series_id.clone(), v);
        }
    }
    Some(out)
}

fn flag(flags: &Map<String, Value>, key: &str) -> bool {
    crate::pyjson::truthy(flags.get(key))
}

/// `_states`: bucket_state of `result` under the query's settings.
pub fn states(result: &FetchResult, i: &StatesInput) -> Result<Vec<StateRow>> {
    let ids: Vec<String> = result.series.iter().map(|s| s.series_id.clone()).collect();
    let mut o = ComputeOptions::new(i.start_ms, i.end_ms, i.step_ms, i.resolution_ms, i.mode);
    o.failed = i.failed.clone();
    o.source_filled = !counts_are_observed(i.expr);
    o.post_gap_buckets = if flag(i.semantics_flags, "post_gap_increase_spike") {
        post_gap_buckets(i.expr, i.step_ms)
    } else {
        0
    };
    o.interval_known = flag(i.semantics_flags, "series_interval_known");
    o.interval_by_series_ms = series_intervals(result, i.semantics_flags.get("series_interval_by_job_ms"));
    o.lattice_match = if flag(i.semantics_flags, "series_interval_exact") {
        LATTICE_MATCH_CONFIGURED
    } else {
        LATTICE_MATCH
    };
    o.stale_ended = i.stale_ended.clone();
    o.reset_cells = i.reset_cells.clone();
    o.slots = i.slots.clone();
    bucket_state::compute(&result.buckets, &ids, &o)
}

/// The dataset's calendar slots (None without a calendar step).
pub fn calendar_of(meta: &DatasetMeta) -> Result<Option<Vec<i64>>> {
    match &meta.calendar_step {
        None => Ok(None),
        Some(label) => {
            let step = calendar_step_of_label(label)?;
            Ok(Some(calendar_slots(meta.start_ms, meta.end_ms, &step)?))
        }
    }
}

/// `meta.slots`: calendar slots, else `step_ms` apart from `start_ms`.
pub fn slots(meta: &DatasetMeta) -> Result<Vec<i64>> {
    if let Some(s) = calendar_of(meta)? {
        return Ok(s);
    }
    let mut out = vec![];
    let mut t = meta.start_ms;
    while t <= meta.end_ms {
        out.push(t);
        t += meta.step_ms.max(1);
    }
    Ok(out)
}

/// `meta.expected_buckets`: buckets the range holds on this dataset's grid.
pub fn expected_buckets(meta: &DatasetMeta) -> Result<i64> {
    if let Some(s) = calendar_of(meta)? {
        return Ok(s.len() as i64);
    }
    Ok((meta.end_ms - meta.start_ms).div_euclid(meta.step_ms) + 1)
}

/// bucket_state of data the caller supplied: a value per slot or none, nothing inferred.
pub fn supplied_states(meta: &DatasetMeta, result: &FetchResult) -> Result<Vec<StateRow>> {
    let ids: Vec<String> = result.series.iter().map(|s| s.series_id.clone()).collect();
    Ok(bucket_state::supplied(&result.buckets, &ids, &slots(meta)?))
}

/// bucket_state of a stored dataset: pure function of its buckets, failed spans, expression and
/// the semantics hints recorded at query time.
pub fn derive_states(meta: &DatasetMeta, result: &FetchResult) -> Result<Vec<StateRow>> {
    let reset_cells = meta
        .reset_cells
        .iter()
        .flatten()
        .filter_map(|c| {
            let a = c.as_array()?;
            Some((crate::pyjson::py_str(a.first()?), a.get(1)?.as_i64()?))
        })
        .collect();
    let failed = meta
        .failed_spans
        .iter()
        .filter_map(|f| {
            let a = f.as_array()?;
            Some(FailedSpan {
                start_ms: a.first()?.as_i64()?,
                end_ms: a.get(1)?.as_i64()?,
                reason: crate::pyjson::py_str(a.get(2)?),
            })
        })
        .collect();
    states(
        result,
        &StatesInput {
            expr: &meta.expr,
            start_ms: meta.start_ms,
            end_ms: meta.end_ms,
            step_ms: meta.step_ms,
            resolution_ms: meta.resolution_ms,
            failed,
            semantics_flags: &meta.semantics_flags,
            stale_ended: meta.stale_ended_series.clone().unwrap_or_default(),
            reset_cells,
            mode: if meta.coverage_by_presence() {
                Mode::Presence
            } else {
                Mode::Samples
            },
            slots: calendar_of(meta)?,
        },
    )
}

/// Per row of `rows` (sorted by series, ts): whether a count-0 row's value rests on samples.
fn supported(rows: &[crate::series::Bucket], wide_ms: Option<i64>, tiles: bool, step_ms: i64) -> Vec<bool> {
    // buckets that observed samples, per series: (ts, count) in row order
    let mut seen: HashMap<&str, Vec<(i64, i64)>> = HashMap::new();
    for r in rows {
        let c = r.count.unwrap_or(0);
        if c != 0 {
            seen.entry(r.series_id.as_str()).or_default().push((r.ts_ms, c));
        }
    }
    // the bucket before's count, of a duplicate (series, ts) the last row's
    let mut count_at: HashMap<(&str, i64), i64> = HashMap::new();
    let mut last: HashMap<&str, i64> = HashMap::new();
    let mut by_phase: HashMap<(&str, i64), Vec<i64>> = HashMap::new();
    for (sid, list) in &seen {
        for &(ts, c) in list {
            count_at.insert((sid, ts), c);
            let l = last.entry(sid).or_insert(ts);
            *l = (*l).max(ts);
            by_phase.entry((sid, ts.rem_euclid(step_ms))).or_default().push(ts);
        }
    }
    for v in by_phase.values_mut() {
        v.sort_unstable();
    }
    rows.iter()
        .map(|r| {
            if r.count != Some(0) {
                return true;
            }
            let sid = r.series_id.as_str();
            let mut ok = true;
            if let Some(w) = wide_ms {
                let back = w.div_euclid(step_ms) - 1;
                let prev = by_phase.get(&(sid, r.ts_ms.rem_euclid(step_ms))).and_then(|v| {
                    let i = v.partition_point(|t| *t < r.ts_ms);
                    (i > 0).then(|| v[i - 1])
                });
                ok = prev.is_some_and(|p| r.ts_ms - p <= back * step_ms);
            }
            if tiles {
                let later = last.get(sid).is_some_and(|l| r.ts_ms < *l);
                let before = count_at.get(&(sid, r.ts_ms - step_ms)).copied().unwrap_or(0);
                ok = ok && (later || before >= 2);
            }
            ok
        })
        .collect()
}

/// Decide the fetched buckets that carry a value but observed no sample (count 0): kept where
/// the value is the expression's own and samples support it, else dropped as missing data
/// (never a fabricated value or zero).
#[allow(clippy::too_many_arguments)]
pub fn settle_unobserved(
    result: FetchResult,
    expr: &str,
    start_ms: i64,
    end_ms: i64,
    step_ms: i64,
    resolution_ms: i64,
    semantics_flags: &Map<String, Value>,
) -> Result<FetchResult> {
    if result.buckets.is_empty() || !result.buckets.iter().any(|b| b.count == Some(0)) {
        return Ok(result);
    }
    let rule = unobserved_rule(expr, step_ms)?;
    let kept: Vec<crate::series::Bucket> = match rule {
        Some((wide, tiles)) if counts_are_observed(expr) => {
            let st = states(
                &result,
                &StatesInput {
                    expr,
                    start_ms,
                    end_ms,
                    step_ms,
                    resolution_ms,
                    failed: result.failed.clone(),
                    semantics_flags,
                    stale_ended: vec![],
                    reset_cells: vec![],
                    mode: Mode::Samples,
                    slots: None,
                },
            )?;
            let ok: HashSet<(&str, i64)> = st
                .iter()
                .filter(|r| r.state == State::Ok as u8)
                .map(|r| (r.series_id.as_str(), r.ts_ms))
                .collect();
            let mut rows = result.buckets.clone();
            rows.sort_by(|a, b| a.series_id.cmp(&b.series_id).then(a.ts_ms.cmp(&b.ts_ms)));
            let sup = supported(&rows, wide, tiles, step_ms);
            rows.into_iter()
                .zip(sup)
                .filter(|(b, s)| {
                    let rests = ok.contains(&(b.series_id.as_str(), b.ts_ms)) && *s;
                    // Kleene: a null count keeps the row only where it rests on samples
                    match b.count {
                        Some(0) => rests,
                        Some(_) => true,
                        None => rests,
                    }
                })
                .map(|(b, _)| b)
                .collect()
        }
        _ => result
            .buckets
            .iter()
            .filter(|b| b.count.is_some_and(|c| c != 0))
            .cloned()
            .collect(),
    };
    let present: HashSet<&str> = kept.iter().map(|b| b.series_id.as_str()).collect();
    let series = result
        .series
        .iter()
        .filter(|s| present.contains(s.series_id.as_str()))
        .cloned()
        .collect();
    Ok(FetchResult {
        buckets: kept,
        series,
        ..result
    })
}
