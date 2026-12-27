//! The write side of T1 operating profiles (port of `core/profiles.py ProfileService.ensure`,
//! `_compute`, `request`, `hourly_result`, `_link_catalog`, `OperatingProfile.summary` and the
//! profile wire of `compute/client.py`): fetch the profile's history from the (paired) source
//! through the series cache, have the compute process compute the statistics (`profile.compute`),
//! store them in workspace.db `operating_profiles`. Concurrent callers share one computation; it
//! runs on its own task, so a caller that stops waiting does not stop it.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use regex::Regex;
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tn_compute::protocol::ProfileWire;
use tn_model::dataset::DatasetMeta;
use tn_model::exprkind::{events_per_step, range_windows_ms};
use tn_model::mergekind::is_selector;
use tn_model::series::FetchResult;
use tn_model::time::{TimeRange, format_duration};
use tn_sources::{SourceError, SourceRef};

use crate::app::App;
use crate::compute::Request;
use crate::error::{AppError, Result};
use crate::profiles::{PROFILE_STEP_MS, Target};

pub const PROFILE_WINDOW_MS: i64 = 30 * 24 * PROFILE_STEP_MS;
/// a failed source is not re-queried on every view
pub const FAILURE_RETRY_MS: i64 = PROFILE_STEP_MS;

type Job = Shared<BoxFuture<'static, Result<Map<String, Value>>>>;

/// The profiles being computed, by (source, profiled expression) (`ProfileService._inflight`).
#[derive(Default)]
pub struct Jobs(Mutex<HashMap<(String, String), Job>>);

/// `catalog.profiles.profile_id`.
pub fn profile_id(source: &str, expr: &str) -> String {
    let d = Sha256::digest(format!("{source}\0{expr}").as_bytes());
    let hex: String = d.iter().map(|b| format!("{b:02x}")).collect();
    format!("op-{}", &hex[..12])
}

/// `ProfileService._profile_source`: the paired profile source when it is live, else the
/// source itself (with a caveat when the pair is down).
fn profile_source(app: &App, name: &str) -> Result<(SourceRef, Vec<String>)> {
    let Some(src) = app.sources.get(name) else {
        return Err(AppError::Source(SourceError::hinted(
            format!("unknown source {}", tn_model::pyjson::repr_str(name)),
            "see source_list for names",
        )));
    };
    let Some(paired) = app.sources.spec(name).and_then(|s| s.profile_source) else {
        return Ok((src, vec![]));
    };
    match app.sources.get(&paired) {
        Some(p) => Ok((p, vec![])),
        None => Ok((src, vec!["profile_source_unavailable".into()])),
    }
}

fn target_of(app: &App, source: &str, expr: &str) -> Result<Target> {
    match crate::profiles::target(app, source, expr) {
        Ok(t) => Ok(t),
        Err(Ok(e)) => Err(AppError::Source(e)),
        Err(Err(e)) => Err(e),
    }
}

struct Row {
    failed_at_ms: Option<i64>,
    error: Option<String>,
}

fn row(app: &App, source: &str, expr: &str) -> Result<Option<Row>> {
    app.with(|con| {
        Ok(con
            .query_row(
                "SELECT failed_at_ms, error FROM operating_profiles WHERE source = ?1 AND expr = ?2",
                [source, expr],
                |r| {
                    Ok(Row {
                        failed_at_ms: r.get(0)?,
                        error: r.get(1)?,
                    })
                },
            )
            .optional()?)
    })
}

fn stale(p: &Map<String, Value>) -> bool {
    p.get("stale").and_then(Value::as_bool).unwrap_or(false)
}

/// `ProfileService.ensure`: the profile, computed now if missing, older than a day, or forced.
/// A failure is remembered for an hour: until then the last good profile (stale) is returned,
/// or the failure raised.
pub async fn ensure(app: &Arc<App>, source: &str, expr: &str, force: bool) -> Result<Map<String, Value>> {
    let (s, e) = (source.to_string(), expr.to_string());
    let (t, psrc, caveats, have, failed) = app
        .blocking(move |a| {
            let t = target_of(a, &s, &e)?;
            let (psrc, caveats) = profile_source(a, &s)?;
            let have = crate::profiles::load(a, &s, &t.expr)?;
            let failed = row(a, &s, &t.expr)?;
            Ok((t, psrc, caveats, have, failed))
        })
        .await?;
    if !force {
        if let Some(h) = &have
            && !stale(h)
        {
            return Ok(h.clone());
        }
        if let Some(r) = failed
            && let Some(at) = r.failed_at_ms
            && app.now_ms() - at < FAILURE_RETRY_MS
        {
            if let Some(h) = have {
                return Ok(h);
            }
            return Err(AppError::Source(SourceError::hinted(
                format!("profiling failed recently: {}", r.error.unwrap_or_default()),
                format!(
                    "retried automatically after {}; or pass refresh=true",
                    format_duration(FAILURE_RETRY_MS)
                ),
            )));
        }
    }
    let key = (source.to_string(), t.expr.clone());
    let job = {
        let mut jobs = app.profile_jobs.0.lock().unwrap_or_else(|e| e.into_inner());
        match jobs.get(&key) {
            Some(j) => j.clone(),
            None => {
                let (a, s, k) = (app.clone(), source.to_string(), key.clone());
                let handle = tokio::spawn(async move {
                    let out = compute(&a, &s, &t, &psrc, caveats).await;
                    a.profile_jobs.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&k);
                    out
                });
                let job: Job = async move {
                    handle
                        .await
                        .unwrap_or_else(|e| Err(AppError::Internal(format!("profile task failed: {e}"))))
                }
                .boxed()
                .shared();
                jobs.insert(key, job.clone());
                job
            }
        }
    };
    job.await
}

/// `ProfileService.request`: what is cached; when missing or stale, computed in the background.
/// Never fails.
pub fn request(app: &App, source: &str, expr: &str) -> Option<Map<String, Value>> {
    let t = target_of(app, source, expr).ok()?;
    let have = crate::profiles::load(app, source, &t.expr).ok().flatten();
    if have.as_ref().is_some_and(|h| !stale(h)) {
        return have;
    }
    let inflight = app
        .profile_jobs
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&(source.to_string(), t.expr.clone()));
    if !inflight && let Ok(rt) = tokio::runtime::Handle::try_current() {
        let (a, s, e) = (app.arc(), source.to_string(), expr.to_string());
        rt.spawn(async move {
            if let Err(e) = ensure(&a, &s, &e, false).await {
                tracing::info!("background operating profile failed: {}", e.message());
            }
        });
    }
    have
}

async fn fetch_history(app: &Arc<App>, t: &Target, psrc: &SourceRef, rng: TimeRange) -> Result<(FetchResult, bool)> {
    let step = PROFILE_STEP_MS;
    let ident = psrc.identity();
    let (s, e) = (psrc.clone(), t.expr.clone());
    if is_selector(&t.expr) {
        let r = app
            .cache
            .get(app, &ident, &t.expr, rng, step, move |r| {
                let (s, e) = (s.clone(), e.clone());
                Box::pin(async move { s.fetch(&e, r, step, None).await })
            })
            .await?;
        Ok((r, true))
    } else {
        let r = app
            .cache
            .get(app, &ident, &format!("values|{}", t.expr), rng, step, move |r| {
                let (s, e) = (s.clone(), e.clone());
                Box::pin(async move { s.fetch_values(&e, r, step).await })
            })
            .await?;
        Ok((r, false))
    }
}

fn source_tz(app: &App, source: &str) -> String {
    app.sources
        .spec(source)
        .map_or_else(|| "UTC".to_string(), |s| s.timezone)
}

/// `ProfileService._compute`.
async fn compute(
    app: &Arc<App>,
    source: &str,
    t: &Target,
    psrc: &SourceRef,
    caveats: Vec<String>,
) -> Result<Map<String, Value>> {
    let now = app.now_ms();
    let step = PROFILE_STEP_MS;
    let end = now.div_euclid(step) * step;
    let rng = TimeRange {
        start_ms: end - PROFILE_WINDOW_MS + step,
        end_ms: end,
    };
    let fetched = match fetch_history(app, t, psrc, rng).await {
        Ok((r, _)) if !r.failed.is_empty() => {
            Err(SourceError::unavailable(r.failed[0].reason.clone(), "retry shortly"))
        }
        Ok(x) => Ok(x),
        Err(AppError::Source(e)) => Err(e),
        Err(e) => return Err(e),
    };
    let pid = profile_id(source, &t.expr);
    let (result, extremes) = match fetched {
        Ok(x) => x,
        Err(e) => {
            let (s, x, msg, p) = (source.to_string(), t.expr.clone(), e.message.clone(), pid.clone());
            app.blocking(move |a| {
                let wid = a.active();
                a.tx(|tx| {
                    tx.execute(
                        "INSERT INTO operating_profiles (id, source, expr, status, computed_at_ms, data, error, \
                         failed_at_ms) VALUES (?1, ?2, ?3, 'failed', ?4, NULL, ?5, ?4) ON CONFLICT (source, expr) DO \
                         UPDATE SET status = 'failed', error = excluded.error, failed_at_ms = excluded.failed_at_ms",
                        rusqlite::params![p, s, x, now, msg],
                    )?;
                    a.log.append(
                        tx,
                        &wid,
                        "system",
                        "profile.failed",
                        Some(&p),
                        json!({"source": s, "expr": x, "error": msg}),
                    )?;
                    Ok(())
                })
            })
            .await?;
            return Err(AppError::Source(SourceError {
                message: format!("profiling failed: {}", e.message),
                ..e
            }));
        }
    };
    let tz = source_tz(app, source);
    let args = json!({
        "history": "history", "start_ms": rng.start_ms, "end_ms": rng.end_ms, "step_ms": step,
        "extremes": extremes, "kind": t.kind, "tz": tz,
    });
    let partial = result.partial != 0;
    let stats = app
        .blocking(move |app| {
            let mut req = Request::new("profile.compute", vec![], args, "operating_profile");
            req.frames = vec![("history".into(), result)];
            Ok(app.compute_call(req)?.0)
        })
        .await?;
    let Value::Object(mut p) = stats else {
        return Err(AppError::Internal("profile.compute answered no object".into()));
    };
    let mut cav = caveats;
    if partial {
        cav.push("partial".into());
    }
    cav.extend(
        p.get("caveats")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|c| c.as_str().map(String::from)),
    );
    p.insert("caveats".into(), json!(cav));
    p.insert("id".into(), json!(pid));
    p.insert("source".into(), json!(source));
    p.insert("profiled_from".into(), json!(psrc.name()));
    p.insert("expr".into(), json!(t.expr));
    p.insert("rate_window_ms".into(), json!(t.rate_window_ms));
    p.insert("window_ms".into(), json!(PROFILE_WINDOW_MS));
    p.insert("computed_at_ms".into(), json!(now));
    p.shift_remove("stale");
    let data = serde_json::to_string(&Value::Object(p.clone()))?;
    let (s, x, pp) = (source.to_string(), t.expr.clone(), p.clone());
    app.blocking(move |a| {
        let wid = a.active();
        a.tx(|tx| {
            tx.execute(
                "INSERT INTO operating_profiles (id, source, expr, status, computed_at_ms, data, error, failed_at_ms) \
                 VALUES (?1, ?2, ?3, 'ok', ?4, ?5, NULL, NULL) ON CONFLICT (source, expr) DO UPDATE SET status = \
                 'ok', computed_at_ms = excluded.computed_at_ms, data = excluded.data, error = NULL, failed_at_ms = \
                 NULL",
                rusqlite::params![pp["id"].as_str().unwrap_or_default(), s, x, now, data],
            )?;
            a.log.append(
                tx,
                &wid,
                "system",
                "profile.computed",
                pp["id"].as_str(),
                json!({"source": s, "expr": x, "series": pp["series_total"], "caveats": pp["caveats"]}),
            )?;
            Ok(())
        })?;
        link_catalog(a, &s, &pp)
    })
    .await?;
    p.insert("stale".into(), json!(false));
    Ok(p)
}

static BARE_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[a-zA-Z_:][a-zA-Z0-9_:]*\s*$").expect("regex"));
static RATE_OF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^rate\(\s*([a-zA-Z_:][a-zA-Z0-9_:]*)\[[0-9a-z]+\]\)$").expect("regex"));

/// `_bare_metric`: the catalogued metric a profile is of, when viewed by bare name.
fn bare_metric(p: &Map<String, Value>) -> Option<String> {
    let e = p.get("expr").and_then(Value::as_str)?;
    if BARE_NAME.is_match(e) {
        return Some(e.trim().to_string());
    }
    let m = RATE_OF.captures(e)?;
    (p.get("kind").and_then(Value::as_str) == Some("rate")).then(|| m[1].to_string())
}

/// `ProfileService._link_catalog`: a catalogued metric viewed by bare name points at its profile.
fn link_catalog(app: &App, source: &str, p: &Map<String, Value>) -> Result<()> {
    let Some(metric) = bare_metric(p) else { return Ok(()) };
    if !app.catalog_has_metric(source, &metric)? {
        return Ok(());
    }
    let id = p.get("id").cloned().unwrap_or(Value::Null);
    let mine = app
        .catalog_claims(source, &metric)?
        .into_iter()
        .find(|c| c.field == "operating_profile_ref" && c.origin == "stats");
    if mine.is_some_and(|c| c.value == id) {
        return Ok(());
    }
    let citation = format!(
        "T1 profile of {} over {}",
        p.get("expr").and_then(Value::as_str).unwrap_or_default(),
        format_duration(p.get("window_ms").and_then(Value::as_i64).unwrap_or(0))
    );
    app.catalog_claim(
        &app.active(),
        source,
        &metric,
        "operating_profile_ref",
        &id,
        "stats",
        "system",
        Some(1.0),
        None,
        Some(&citation),
    )?;
    Ok(())
}

/// `seasonal_wanted`: some series has a seasonal model.
pub fn seasonal_wanted(p: &Map<String, Value>) -> bool {
    p.get("series")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|s| {
            s.get("seasonal")
                .filter(|x| !x.is_null())
                .is_some_and(|x| x.get("period").and_then(Value::as_str) != Some("none"))
        })
}

/// `counts_apply`: a profiled rate over a window covering its step.
pub fn counts_apply(p: &Map<String, Value>) -> bool {
    if p.get("kind").and_then(Value::as_str) != Some("rate") {
        return false;
    }
    let expr = p.get("expr").and_then(Value::as_str).unwrap_or_default();
    let step = p.get("step_ms").and_then(Value::as_i64).unwrap_or(PROFILE_STEP_MS);
    let windows: std::collections::BTreeSet<i64> = range_windows_ms(expr).unwrap_or_default().into_iter().collect();
    let scale = events_per_step(expr, step).ok().flatten();
    scale.is_some() && windows.len() == 1 && windows.iter().next().is_some_and(|w| *w >= step)
}

/// `ProfileService.hourly_result`: the profile's hourly history as the series cache holds it
/// (never fetches); None when not cached or a chunk failed.
pub fn hourly_result(app: &App, p: &Map<String, Value>) -> Result<Option<FetchResult>> {
    let from = p.get("profiled_from").and_then(Value::as_str).unwrap_or_default();
    let Some(psrc) = app.sources.get(from) else {
        return Ok(None);
    };
    let expr = p.get("expr").and_then(Value::as_str).unwrap_or_default();
    let qexpr = if is_selector(expr) {
        expr.to_string()
    } else {
        format!("values|{expr}")
    };
    let num = |k: &str| p.get(k).and_then(Value::as_i64).unwrap_or(0);
    let rng = TimeRange {
        start_ms: num("start_ms"),
        end_ms: num("end_ms"),
    };
    let got = app
        .cache
        .peek(app, &psrc.identity(), &qexpr, rng, num("step_ms").max(1))?;
    Ok(if got.failed.is_empty() { Some(got) } else { None })
}

/// `RemoteCompute.profile_wire`: the cached operating profile of a dataset's expression, and
/// its hourly history (an input frame) when a model reads it, as `ctx.profile`.
pub fn profile_wire(app: &App, meta: &DatasetMeta, hourly: bool) -> Result<Option<ProfileWire>> {
    let Some(p) = crate::profiles::cached(app, &meta.source, &meta.expr)? else {
        return Ok(None);
    };
    Ok(Some(wire_of(app, &p, hourly)?))
}

/// `RemoteCompute._profile_wire`.
pub fn wire_of(app: &App, p: &Map<String, Value>, hourly: bool) -> Result<ProfileWire> {
    let id = p.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
    let mut handle = None;
    if hourly && (seasonal_wanted(p) || counts_apply(p)) {
        let h = format!(
            "h-{id}-{}",
            p.get("computed_at_ms").and_then(Value::as_i64).unwrap_or(0)
        );
        let cache = app.compute.input_cache(app)?;
        // the handle names the profile's computation: its frame, once exported, is the same
        // history, so it is not read from the series cache again (69ix.53: 8-35 ms a call)
        if cache.has_frame(&h).map_err(|e| AppError::Internal(format!("{e:#}")))? {
            handle = Some(h);
        } else if let Some(got) = hourly_result(app, p)?
            && !got.buckets.is_empty()
        {
            cache
                .ensure_frame(&h, &got)
                .map_err(|e| AppError::Internal(format!("{e:#}")))?;
            handle = Some(h);
        }
    }
    Ok(ProfileWire {
        id,
        json: p.clone(),
        hourly: handle,
    })
}

/// `OperatingProfile.summary`: the compact form for Claude (no bucket arrays).
pub fn summary(p: &Map<String, Value>, max_series: usize) -> Value {
    let g = |k: &str| p.get(k).cloned().unwrap_or(Value::Null);
    let dur = |k: &str| match p.get(k).and_then(Value::as_i64) {
        Some(v) if v != 0 => json!(format_duration(v)),
        _ => Value::Null,
    };
    let mut series = vec![];
    for s in p
        .get("series")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(max_series)
    {
        let mut range = s.get("range").and_then(Value::as_object).cloned().unwrap_or_default();
        range.shift_remove("n");
        let mut row = json!({
            "labels": s["labels"],
            "n": s["n"],
            "coverage": tn_model::pytext::py_round(s["coverage"].as_f64().unwrap_or(0.0), 3),
            "history": match s.get("history_ms").and_then(Value::as_i64) {
                Some(h) if h != 0 => json!(format_duration(h)),
                _ => Value::Null,
            },
            "range": range,
            "caveats": s.get("caveats").cloned().unwrap_or_else(|| json!([])),
        });
        if let Some(se) = s.get("seasonal").filter(|x| x.is_object()) {
            let full: Vec<&Value> = se["buckets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|b| !b["level"].is_null())
                .collect();
            let level = |b: &Value| b["level"].as_f64().unwrap_or(0.0);
            let mut peak: Option<&Value> = None;
            let mut trough: Option<&Value> = None;
            for b in &full {
                if peak.is_none_or(|p| level(b) > level(p)) {
                    peak = Some(b);
                }
                if trough.is_none_or(|t| level(b) < level(t)) {
                    trough = Some(b);
                }
            }
            let mut widths: Vec<f64> = full
                .iter()
                .map(|b| b["hi"].as_f64().unwrap_or(0.0) - b["lo"].as_f64().unwrap_or(0.0))
                .collect();
            widths.sort_by(f64::total_cmp);
            row["seasonal"] = json!({
                "period": se["period"],
                "tz": se["tz"],
                "amplitude": se["amplitude"],
                "peak_bucket": peak.map_or(Value::Null, |b| b["i"].clone()),
                "trough_bucket": trough.map_or(Value::Null, |b| b["i"].clone()),
                "median_band_width": widths.get(widths.len() / 2).copied(),
                "band_coverage": se["band_coverage"],
                "scores": se["scores"],
                "sparse_buckets": se["sparse_buckets"],
            });
        }
        series.push(row);
    }
    json!({
        "id": g("id"),
        "expr": g("expr"),
        "kind": g("kind"),
        "source": g("source"),
        "profiled_from": g("profiled_from"),
        "window": format_duration(p.get("window_ms").and_then(Value::as_i64).unwrap_or(0)),
        "timezone": p.get("tz").cloned().unwrap_or_else(|| json!("UTC")),
        "step": format_duration(p.get("step_ms").and_then(Value::as_i64).unwrap_or(0)),
        "rate_window": dur("rate_window_ms"),
        "computed_at_ms": g("computed_at_ms"),
        "stale": p.get("stale").cloned().unwrap_or(json!(false)),
        "pooled": g("pooled"),
        "series_total": g("series_total"),
        "caveats": g("caveats"),
        "series": series,
    })
}

/// `TelemetryService.operating_profile`: the profile of what `expr` shows, computed now if
/// missing or a day old.
pub async fn operating_profile(app: &Arc<App>, expr: &str, source: &str, refresh: bool) -> Result<Value> {
    app.need_model("operating_profile")?;
    let p = ensure(app, source, expr, refresh).await?;
    Ok(summary(&p, 12))
}

/// The y context's operating range (`_fetch_profile`): the profile's pooled range, if it is (or
/// within a short wait will be) known; else a note.
pub async fn y_profile(app: &Arc<App>, meta: &DatasetMeta, notes: &mut Vec<String>) -> Result<Option<Value>> {
    let job = ensure(app, &meta.source, &meta.expr, false);
    let prof = match tokio::time::timeout(crate::diagnostics::PROFILE_WAIT, job).await {
        Err(_) => {
            notes.push("profile_pending: the operating profile is still being computed".into());
            return Ok(None);
        }
        Ok(Err(AppError::Source(e))) => {
            notes.push(format!("profile_unavailable: {}", e.message));
            return Ok(None);
        }
        Ok(Err(AppError::Invalid(m))) => {
            notes.push(format!("profile_unavailable: {m}"));
            return Ok(None);
        }
        Ok(Err(e)) => return Err(e),
        Ok(Ok(p)) => p,
    };
    let r = &prof["pooled"];
    let extremes = tn_model::pyjson::truthy(prof.get("extremes"));
    let (lo, hi) = if extremes {
        (r["envelope_lo"].as_f64(), r["envelope_hi"].as_f64())
    } else {
        (r["p005"].as_f64(), r["p995"].as_f64())
    };
    match (lo, hi) {
        (Some(lo), Some(hi)) if lo < hi => Ok(Some(json!({
            "lo": lo,
            "hi": hi,
            "label": format!(
                "normal range ({})",
                format_duration(prof.get("window_ms").and_then(Value::as_i64).unwrap_or(0))
            ),
        }))),
        _ => {
            notes.push("profile_unavailable: the profile has no usable range".into());
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_as_python() {
        // hashlib.sha256(b"default\0up").hexdigest()[:12]
        let want = {
            let d = Sha256::digest(b"default\0up");
            d.iter().map(|b| format!("{b:02x}")).collect::<String>()[..12].to_string()
        };
        assert_eq!(profile_id("default", "up"), format!("op-{want}"));
    }

    #[test]
    fn bare_metrics() {
        let p = |e: &str, k: &str| {
            let mut m = Map::new();
            m.insert("expr".into(), json!(e));
            m.insert("kind".into(), json!(k));
            m
        };
        assert_eq!(bare_metric(&p("up", "level")).as_deref(), Some("up"));
        assert_eq!(bare_metric(&p("rate(x_total[5m])", "rate")).as_deref(), Some("x_total"));
        assert_eq!(bare_metric(&p("sum(rate(x_total[5m]))", "rate")), None);
    }
}
