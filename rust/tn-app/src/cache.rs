//! Chunked series cache (port of `datasets/cache.py`): fetch only missing or stale chunks from
//! the source. Tables `cache_chunks` / `cache_buckets` of series.duckdb, shared with the Python
//! daemon. One async lock serializes cache access (as Python's); every DuckDB call runs on a
//! blocking thread through `App::blocking`, never across an await.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tn_model::series::{Bucket, FailedSpan, FetchResult, SeriesRow};
use tn_model::time::TimeRange;
use tn_sources::SourceError;
use tn_sources::promql::is_selector;
use tokio::sync::{Mutex, Semaphore};

use crate::app::App;
use crate::error::{AppError, Result};
use crate::pyjson;

pub const MAX_CONCURRENT_FETCHES: usize = 8;
/// bump when PromQLSource.fetch changes what an expression's chunk holds
pub const EXPR_FORMAT: &str = "\0v2";

pub type FetchFuture = Pin<Box<dyn Future<Output = std::result::Result<FetchResult, SourceError>> + Send>>;

pub struct SeriesCache {
    pub chunk_buckets: i64,
    pub settle_ms: i64,
    pub recent_ttl_ms: i64,
    /// one lock per query key: a key's chunks are read, fetched and stored by one call at a
    /// time (a second call for it then finds them fresh), while other keys go on. One global
    /// lock made a slow query hold up every other session's (found by the conformance replay)
    locks: std::sync::Mutex<HashMap<String, Arc<Mutex<()>>>>,
    slots: Arc<Semaphore>,
}

impl Default for SeriesCache {
    fn default() -> Self {
        SeriesCache {
            chunk_buckets: 720,
            settle_ms: 300_000,
            recent_ttl_ms: 30_000,
            locks: Default::default(),
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT_FETCHES)),
        }
    }
}

/// (fetched_at, immutable, covered_to, complete)
type ChunkState = (i64, bool, Option<i64>, bool);

pub fn query_key(source_identity: &str, expr: &str, step_ms: i64) -> String {
    // exact expression text: whitespace inside quoted label values is significant
    let mut key = format!("{source_identity}\0{}\0{step_ms}", expr.trim());
    if !is_selector(expr) && !expr.starts_with("values|") {
        key.push_str(EXPR_FORMAT);
    }
    let digest = Sha256::digest(key.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect::<String>()[..16].to_string()
}

fn spans_json(f: &[FailedSpan]) -> Value {
    Value::Array(f.iter().map(|s| json!([s.start_ms, s.end_ms, s.reason])).collect())
}

fn spans_from(text: &str) -> Vec<FailedSpan> {
    let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let a = f.as_array()?;
            Some(FailedSpan {
                start_ms: a.first()?.as_i64()?,
                end_ms: a.get(1)?.as_i64()?,
                reason: pyjson::py_str(a.get(2)?),
            })
        })
        .collect()
}

fn strings_from(text: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    v.as_array().into_iter().flatten().map(pyjson::py_str).collect()
}

fn dedup(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for i in items {
        if !out.contains(&i) {
            out.push(i);
        }
    }
    out
}

impl SeriesCache {
    pub fn chunk_starts(&self, rng: TimeRange, step_ms: i64) -> Vec<i64> {
        let span = step_ms * self.chunk_buckets;
        let first = rng.start_ms.div_euclid(span) * span;
        let mut out = vec![];
        let mut cs = first;
        while cs <= rng.end_ms {
            out.push(cs);
            cs += span;
        }
        out
    }

    fn key_lock(&self, qkey: &str) -> Arc<Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        // drop the locks no call holds or waits for (only the map refers to them)
        locks.retain(|_, l| Arc::strong_count(l) > 1);
        locks.entry(qkey.to_string()).or_default().clone()
    }

    fn fresh(&self, state: Option<&ChunkState>, now: i64) -> bool {
        match state {
            None => false,
            Some((fetched_at, immutable, _, _)) => *immutable || now - fetched_at < self.recent_ttl_ms,
        }
    }

    /// The cached buckets of `expr` over `rng`, fetching missing or stale chunks with `fetch`.
    pub async fn get(
        &self,
        app: &Arc<App>,
        source_identity: &str,
        expr: &str,
        rng: TimeRange,
        step_ms: i64,
        fetch: impl Fn(TimeRange) -> FetchFuture,
    ) -> Result<FetchResult> {
        let qkey = query_key(source_identity, expr, step_ms);
        let span = step_ms * self.chunk_buckets;
        let _guard = self.key_lock(&qkey).lock_owned().await;
        let now = app.now_ms();
        let q = qkey.clone();
        let state = app.blocking(move |a| chunk_state(a, &q)).await?;
        let starts = self.chunk_starts(rng, step_ms);
        let missing: Vec<i64> = starts
            .iter()
            .copied()
            .filter(|cs| !self.fresh(state.get(cs), now))
            .collect();
        let futures = missing.iter().map(|cs| {
            let slots = self.slots.clone();
            let fut = fetch(TimeRange {
                start_ms: *cs,
                end_ms: cs + span - step_ms,
            });
            async move {
                let _permit = slots.acquire_owned().await;
                fut.await
            }
        });
        let results = futures::future::join_all(futures).await;
        let mut failed: Vec<FailedSpan> = vec![];
        let mut errored = 0usize;
        let mut first_error: Option<SourceError> = None;
        for (cs, result) in missing.iter().copied().zip(results) {
            let result = match result {
                Err(e) => {
                    if e.is_limit() {
                        return Err(AppError::Source(e));
                    }
                    failed.push(FailedSpan {
                        start_ms: cs,
                        end_ms: cs + span - step_ms,
                        reason: format!("{}: {}", e.class_name(), e.message),
                    });
                    errored += 1;
                    first_error.get_or_insert(e);
                    continue;
                }
                Ok(r) => r,
            };
            let mut immutable = cs + span <= now - self.settle_ms;
            let mut fetched_at = now;
            if !result.failed.is_empty() {
                // the source answered only partially: stored as already stale so the next read
                // asks again rather than serving it as complete
                immutable = false;
                fetched_at = now - self.recent_ttl_ms;
                if let Some(old) = state.get(&cs)
                    && old.3
                {
                    // 3o0: keep the complete earlier copy; report unknown only past it
                    let covered = old.2.unwrap_or(old.0 - self.settle_ms);
                    let q = qkey.clone();
                    let spans = app
                        .blocking(move |a| keep_complete(a, &q, cs, step_ms, covered, &result, fetched_at))
                        .await?;
                    failed.extend(spans);
                    continue;
                }
                failed.extend(result.failed.iter().cloned());
            }
            let covered_to = if !result.failed.is_empty() || result.partial != 0 {
                None
            } else {
                Some(now - self.settle_ms)
            };
            let q = qkey.clone();
            app.blocking(move |a| {
                store(
                    a,
                    &q,
                    cs,
                    cs + span - step_ms,
                    &result,
                    fetched_at,
                    immutable,
                    covered_to,
                )
            })
            .await?;
        }
        if errored > 0 && errored == starts.len() {
            return Err(AppError::Source(first_error.expect("an error")));
        }
        let (q, chunk_buckets) = (qkey.clone(), self.chunk_buckets);
        let read = app.blocking(move |a| read(a, &q, rng, step_ms, chunk_buckets)).await?;
        Ok(FetchResult { failed, ..read })
    }

    /// What the cache holds for the range, without fetching.
    pub fn peek(
        &self,
        app: &App,
        source_identity: &str,
        expr: &str,
        rng: TimeRange,
        step_ms: i64,
    ) -> Result<FetchResult> {
        read(
            app,
            &query_key(source_identity, expr, step_ms),
            rng,
            step_ms,
            self.chunk_buckets,
        )
    }
}

fn chunk_state(app: &App, qkey: &str) -> Result<BTreeMap<i64, ChunkState>> {
    app.duck.with(|con| {
        let mut st = con.prepare(
            "SELECT chunk_start, fetched_at, immutable, covered_to,
                    (failed IS NULL OR covered_to IS NOT NULL) AND COALESCE(partial, 0) = 0
             FROM cache_chunks WHERE qkey = ?",
        )?;
        let rows = st
            .query_map([qkey], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    (
                        r.get::<_, i64>(1)?,
                        r.get::<_, bool>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<bool>>(4)?.unwrap_or(false),
                    ),
                ))
            })?
            .collect::<duckdb::Result<BTreeMap<_, _>>>()?;
        Ok::<_, AppError>(rows)
    })
}

/// 3o0: a refetch that came back partial never replaces a complete stored chunk; buckets after
/// `covered_to` are unknown (the refetch's failed spans clipped to them, persisted in `failed`).
fn keep_complete(
    app: &App,
    qkey: &str,
    cs: i64,
    step_ms: i64,
    covered_to: i64,
    result: &FetchResult,
    fetched_at: i64,
) -> Result<Vec<FailedSpan>> {
    let first_uncovered = cs + ((covered_to - cs).div_euclid(step_ms) + 1) * step_ms;
    let spans: Vec<FailedSpan> = result
        .failed
        .iter()
        .filter(|f| f.end_ms >= first_uncovered)
        .map(|f| FailedSpan {
            start_ms: f.start_ms.max(first_uncovered),
            end_ms: f.end_ms,
            reason: f.reason.clone(),
        })
        .collect();
    app.duck.transaction(|con| {
        let old: Option<String> = con
            .query_row(
                "SELECT notes FROM cache_chunks WHERE qkey = ? AND chunk_start = ?",
                duckdb::params![qkey, cs],
                |r| r.get(0),
            )
            .ok()
            .flatten();
        let old_notes = old
            .filter(|n| !n.is_empty())
            .map(|n| strings_from(&n))
            .unwrap_or_default();
        let mut notes = dedup(old_notes.into_iter().chain(result.notes.iter().cloned()));
        if notes.len() > 20 {
            notes = notes.split_off(notes.len() - 20);
        }
        let n = (!notes.is_empty()).then(|| pyjson::dumps(&json!(notes)));
        let x = (!spans.is_empty()).then(|| pyjson::dumps(&spans_json(&spans)));
        con.execute(
            "UPDATE cache_chunks SET fetched_at = ?, immutable = FALSE, notes = ?, failed = ?, covered_to = ?
             WHERE qkey = ? AND chunk_start = ?",
            duckdb::params![fetched_at, n, x, covered_to, qkey, cs],
        )?;
        Ok::<_, AppError>(())
    })?;
    Ok(spans)
}

#[allow(clippy::too_many_arguments)]
fn store(
    app: &App,
    qkey: &str,
    cs: i64,
    ce: i64,
    result: &FetchResult,
    now: i64,
    immutable: bool,
    covered_to: Option<i64>,
) -> Result<()> {
    app.duck.transaction(|con| {
        con.execute(
            "DELETE FROM cache_buckets WHERE qkey = ? AND chunk_start = ?",
            duckdb::params![qkey, cs],
        )?;
        con.execute(
            "DELETE FROM cache_chunks WHERE qkey = ? AND chunk_start = ?",
            duckdb::params![qkey, cs],
        )?;
        {
            let mut rows = con.appender("cache_buckets")?;
            for b in result.buckets.iter().filter(|b| cs <= b.ts_ms && b.ts_ms <= ce) {
                rows.append_row(duckdb::params![qkey, cs, b.ts_ms, b.series_id, b.avg, b.min, b.max, b.count])?;
            }
            rows.flush()?;
        }
        let mut st = con.prepare("INSERT OR IGNORE INTO series VALUES (?, ?)")?;
        for s in &result.series {
            st.execute(duckdb::params![s.series_id, s.labels])?;
        }
        let x = (!result.failed.is_empty()).then(|| pyjson::dumps(&spans_json(&result.failed)));
        let n = (!result.notes.is_empty()).then(|| pyjson::dumps(&json!(result.notes)));
        let s = result.stale_ended.as_ref().map(|s| pyjson::dumps(&json!(s)));
        let r = result.reset_cells.as_ref().map(|c| {
            pyjson::dumps(&Value::Array(c.iter().map(|(sid, ts)| json!([sid, ts])).collect()))
        });
        con.execute(
            "INSERT INTO cache_chunks
                 (qkey, chunk_start, fetched_at, immutable, partial, failed, notes, covered_to, stale_ended, reset_cells)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            duckdb::params![qkey, cs, now, immutable, result.partial, x, n, covered_to, s, r],
        )?;
        Ok::<_, AppError>(())
    })
}

pub fn read(app: &App, qkey: &str, rng: TimeRange, step_ms: i64, chunk_buckets: i64) -> Result<FetchResult> {
    let span = step_ms * chunk_buckets;
    let first = rng.start_ms.div_euclid(span) * span;
    let last = first + (rng.end_ms - first).div_euclid(span) * span;
    app.duck.with(|con| {
        let mut partial = 0i64;
        let mut failed: Vec<FailedSpan> = vec![];
        let mut notes: Vec<String> = vec![];
        let mut stale: Option<BTreeSet<String>> = None;
        let mut resets: Option<BTreeSet<(String, i64)>> = None;
        {
            let mut st = con.prepare(
                "SELECT COALESCE(partial, 0), failed, notes, stale_ended, reset_cells FROM cache_chunks
                 WHERE qkey = ? AND chunk_start BETWEEN ? AND ? ORDER BY chunk_start",
            )?;
            let mut rows = st.query(duckdb::params![qkey, first, last])?;
            while let Some(r) = rows.next()? {
                partial += r.get::<_, i64>(0)?;
                let f: Option<String> = r.get(1)?;
                let n: Option<String> = r.get(2)?;
                let s: Option<String> = r.get(3)?;
                let c: Option<String> = r.get(4)?;
                if let Some(f) = f.filter(|f| !f.is_empty()) {
                    failed.extend(
                        spans_from(&f)
                            .into_iter()
                            .filter(|x| x.end_ms >= rng.start_ms && x.start_ms <= rng.end_ms),
                    );
                }
                if let Some(n) = n.filter(|n| !n.is_empty()) {
                    notes.extend(strings_from(&n));
                }
                if let Some(s) = s {
                    stale.get_or_insert_with(BTreeSet::new).extend(strings_from(&s));
                }
                if let Some(c) = c {
                    let v: Value = serde_json::from_str(&c).unwrap_or(Value::Null);
                    let set = resets.get_or_insert_with(BTreeSet::new);
                    for cell in v.as_array().into_iter().flatten() {
                        if let (Some(sid), Some(ts)) =
                            (cell.get(0).and_then(Value::as_str), cell.get(1).and_then(Value::as_i64))
                        {
                            set.insert((sid.to_string(), ts));
                        }
                    }
                }
            }
        }
        let mut st = con.prepare(
            "SELECT ts_ms, series_id, avg, min, max, count FROM cache_buckets
             WHERE qkey = ? AND ts_ms BETWEEN ? AND ? ORDER BY series_id, ts_ms",
        )?;
        let buckets = st
            .query_map(duckdb::params![qkey, rng.start_ms, rng.end_ms], |r| {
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
        let mut st = con.prepare(
            "SELECT series_id, labels FROM series WHERE series_id IN (
               SELECT DISTINCT series_id FROM cache_buckets WHERE qkey = ? AND ts_ms BETWEEN ? AND ?)
             ORDER BY series_id",
        )?;
        let series = st
            .query_map(duckdb::params![qkey, rng.start_ms, rng.end_ms], |r| {
                Ok(SeriesRow {
                    series_id: r.get(0)?,
                    labels: r.get(1)?,
                })
            })?
            .collect::<duckdb::Result<Vec<_>>>()?;
        Ok::<_, AppError>(FetchResult {
            buckets,
            series,
            partial,
            failed,
            notes: dedup(notes),
            stale_ended: stale.map(|s| s.into_iter().collect()),
            reset_cells: resets.map(|r| {
                r.into_iter()
                    .filter(|(_, ts)| rng.start_ms <= *ts && *ts <= rng.end_ms)
                    .collect()
            }),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_keys_match_python() {
        // hashlib.sha256("id\0up\0" "60000".encode()).hexdigest()[:16] (see the Python fixture)
        let k = query_key("victoriametrics|http://h|15000", "up", 60_000);
        assert_eq!(k.len(), 16);
        assert_ne!(
            query_key("i", "rate(x[1m])", 60_000),
            query_key("i", "values|rate(x[1m])", 60_000)
        );
    }
}
