//! The metric card behind a panel (port of `TelemetryService.panel_card`, `_code_card`,
//! `_card_profile`, `_card_resets`, `_card_quality` and `core/card_payload.py`): the catalog's
//! claims about the metrics it shows (through `catalog_read`), the cached operating profile
//! (read from the store; computing one is compute work, never done here) and data quality.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use tn_charts::units::metric_names;
use tn_charts::ycontext::selector_parts;
use tn_model::dataset::DatasetMeta;
use tn_model::series::Bucket;
use tn_model::time::round_half_even;

use crate::app::App;
use crate::catalog_read::catalog;
use crate::dataset_store;
use crate::error::Result;
use crate::panels;

pub const MAX_METRICS: usize = 3;
/// a measured scrape interval is reused for an hour
pub const SCRAPE_CACHE_MS: i64 = 3_600_000;
const NOT_SCANNED: &str = "not scanned yet (catalog_scan measures it over a short window)";

/// (source, selector) -> (measured at, interval, why there is none)
pub type ScrapeCache = Mutex<HashMap<(String, String), (i64, Option<i64>, Option<String>)>>;

/// `card_payload.gap_pct`: share of expected buckets with no value, over all drawn series.
pub fn gap_pct(buckets: &[Bucket], start_ms: i64, end_ms: i64, step_ms: i64) -> Option<f64> {
    let mut ids: Vec<&str> = buckets.iter().map(|b| b.series_id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    let n = ids.len() as i64;
    let expected = ((end_ms - start_ms).div_euclid(step_ms) + 1) * n;
    if n == 0 || expected <= 0 {
        return None;
    }
    let have = buckets.iter().filter(|b| b.avg.is_some_and(|a| !a.is_nan())).count() as f64;
    let x = (1.0 - have / expected as f64).max(0.0);
    Some(round_half_even(x * 10_000.0) / 10_000.0)
}

/// What the blocking half found: the whole card, or the card waiting for a scrape interval.
enum Pre {
    Done(Value),
    Quality {
        head: Map<String, Value>,
        source: String,
        selector: Option<String>,
        quality: Map<String, Value>,
    },
}

fn prepare(app: &App, wid: &str, panel_id: &str) -> Result<Pre> {
    let p = app.ws(wid, |con| panels::get(con, panel_id))?;
    let (meta, result) = dataset_store::get(app, p.dataset()?)?;
    if meta.code_node().is_some() {
        return Ok(Pre::Done(code_card(app, &meta, &result.buckets)?));
    }
    let parts = selector_parts(&meta.expr);
    let mut names: Vec<String> = metric_names(&meta.expr).into_iter().collect();
    names.sort_by_key(|n| (parts.as_ref().is_none_or(|p| *n != p.0), n.clone()));
    let c = catalog();
    let known: Vec<String> = names
        .into_iter()
        .filter(|n| c.has_metric(app, &meta.source, n))
        .take(MAX_METRICS)
        .collect();
    let metrics: Vec<Value> = known
        .iter()
        .map(|n| c.metric_section(app, &meta.source, n))
        .collect::<Result<_>>()?;
    let mut head = Map::new();
    head.insert("source".into(), json!(meta.source));
    head.insert("learned".into(), json!(!metrics.is_empty()));
    head.insert("metrics".into(), json!(metrics));
    head.insert("profile".into(), card_profile(app, wid, &meta)?);
    let metric = known.first().cloned();
    let selector = if parts.is_some() {
        Some(meta.expr.clone())
    } else {
        metric.clone()
    };
    let series = dataset_store::series_count(app, &meta.id)?;
    let mut quality = Map::new();
    quality.insert("step_ms".into(), json!(meta.step_ms));
    quality.insert("resolution_ms".into(), json!(meta.resolution_ms));
    quality.insert("series".into(), json!(series));
    quality.insert(
        "gap_pct".into(),
        json!(gap_pct(&result.buckets, meta.start_ms, meta.end_ms, meta.step_ms)),
    );
    quality.insert("resets".into(), card_resets(app, &meta.source, metric.as_deref()));
    quality.insert("cardinality".into(), json!({"in_panel": series, "catalog": null}));
    Ok(Pre::Quality {
        head,
        source: meta.source.clone(),
        selector,
        quality,
    })
}

/// `_code_card`: what a code output's dataset itself says.
fn code_card(app: &App, meta: &DatasetMeta, buckets: &[Bucket]) -> Result<Value> {
    let why = "code output: fixed data, not scraped from a source";
    let series = dataset_store::series_count(app, &meta.id)?;
    let mut produced = meta
        .producer
        .as_ref()
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    produced.insert("parents".into(), json!(meta.parents));
    Ok(json!({
        "source": meta.source,
        "metrics": [],
        "learned": false,
        "produced_by": produced,
        "profile": {"available": false, "reason": format!("{why}: no operating profile")},
        "quality": {
            "step_ms": meta.step_ms, "resolution_ms": meta.resolution_ms,
            "scrape_interval_ms": null, "scrape_interval_reason": why, "series": series,
            "gap_pct": gap_pct(buckets, meta.start_ms, meta.end_ms, meta.step_ms),
            "resets": {"measured": false, "reason": why},
            "cardinality": {"in_panel": series, "catalog": null},
        },
    }))
}

/// `_card_profile`: the cached profile, else why there is none (and it is computed in the
/// background).
fn card_profile(app: &App, wid: &str, meta: &DatasetMeta) -> Result<Value> {
    if let Some(p) = crate::profiles::cached(app, &meta.source, &meta.expr)? {
        return Ok(crate::profiles::profile_card(&p));
    }
    match crate::profiles::target(app, &meta.source, &meta.expr) {
        Err(Ok(e)) => Ok(json!({"available": false, "reason": e.message})),
        Err(Err(e)) => Err(e),
        Ok(_) => {
            // compute it in the background
            crate::profile_compute::request(app, wid, &meta.source, &meta.expr);
            Ok(json!({"available": false, "reason": "not computed yet (it is being computed now)"}))
        }
    }
}

/// `_card_resets`: the catalog scan's counter-reset observation of the metric.
fn card_resets(app: &App, source: &str, metric: Option<&str>) -> Value {
    match metric.and_then(|m| catalog().sample_observation(app, source, m)) {
        Some(obs) => obs,
        None => json!({"measured": false, "reason": NOT_SCANNED}),
    }
}

/// `GET /api/panels/{id}/card`.
pub async fn panel_card(app: &Arc<App>, wid: String, panel_id: String) -> Result<Value> {
    let pre = app.blocking(move |a| prepare(a, &wid, &panel_id)).await?;
    let (head, source, selector, mut quality) = match pre {
        Pre::Done(v) => return Ok(v),
        Pre::Quality {
            head,
            source,
            selector,
            quality,
        } => (head, source, selector, quality),
    };
    let (interval, why) = match &selector {
        None => (None, Some("the expression is not a single metric".to_string())),
        Some(sel) => {
            let key = (source.clone(), sel.clone());
            let now = app.now_ms();
            let hit = app.scrape_cache.lock().ok().and_then(|c| c.get(&key).cloned());
            match hit.filter(|h| now - h.0 < SCRAPE_CACHE_MS) {
                Some((_, i, w)) => (i, w),
                None => {
                    let got = match app.sources.get(&source) {
                        None => Err(tn_sources::SourceError::new(
                            format!("unknown source {}", crate::pyjson::repr_str(&source)),
                            None,
                        )),
                        Some(src) => src.scrape_interval(sel, None).await,
                    };
                    let (i, w) = match got {
                        Ok(i) => (
                            i,
                            if i.is_some_and(|x| x != 0) {
                                None
                            } else {
                                Some("fewer than 3 recent samples".to_string())
                            },
                        ),
                        Err(e) => (None, Some(e.message)),
                    };
                    if let Ok(mut c) = app.scrape_cache.lock() {
                        c.insert(key, (app.now_ms(), i, w.clone()));
                    }
                    (i, w)
                }
            }
        }
    };
    let mut q = Map::new();
    for k in ["step_ms", "resolution_ms"] {
        q.insert(k.into(), quality.remove(k).unwrap_or(Value::Null));
    }
    q.insert("scrape_interval_ms".into(), json!(interval));
    q.insert("scrape_interval_reason".into(), json!(why));
    q.extend(quality);
    let mut out = Map::new();
    out.insert("source".into(), head["source"].clone());
    out.insert("metrics".into(), head["metrics"].clone());
    out.insert("learned".into(), head["learned"].clone());
    out.insert("profile".into(), head["profile"].clone());
    out.insert("quality".into(), Value::Object(q));
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(ts: i64, sid: &str, avg: Option<f64>) -> Bucket {
        Bucket {
            ts_ms: ts,
            series_id: sid.into(),
            avg,
            min: avg,
            max: avg,
            count: Some(1),
        }
    }

    #[test]
    fn gap_pct_as_python() {
        let rows = vec![
            b(0, "a", Some(1.0)),
            b(10, "a", None),
            b(0, "b", Some(f64::NAN)),
            b(10, "b", Some(2.0)),
        ];
        assert_eq!(gap_pct(&rows, 0, 10, 10), Some(0.5));
        assert_eq!(gap_pct(&[], 0, 10, 10), None);
        let rows = vec![b(0, "a", Some(1.0)), b(10, "a", Some(1.0)), b(20, "a", None)];
        assert_eq!(gap_pct(&rows, 0, 20, 10), Some(0.3333));
    }
}
