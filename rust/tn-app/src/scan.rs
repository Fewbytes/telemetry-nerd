//! `catalog_scan` (port of `TelemetryService.scan_metrics` and `WorkspaceService.record_scan`):
//! T1 sample statistics for a bounded set of catalogued metrics, the `stats` claims they
//! justify (type, bounds, typical_range) and the contradictions they would file as findings.
//!
//! Contradictions are filed as findings (actor "system": no claim-scope check) in the scan's
//! transaction.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use tn_catalog::models::{Claim, resolve, validate_value};
use tn_catalog::sample_store::{self, SampleObservation};
use tn_catalog::store;
use tn_model::pyjson;
use tn_model::samples::{CharacteristicRange, SampleStats, characteristic_range, pool, scan_series};
use tn_model::time::{format_duration, parse_duration};
use tn_sources::QueryLanguage;

use crate::app::App;
use crate::catalog::{CURATED_ORIGINS, nonneg};
use crate::dataset_store;
use crate::error::{AppError, Result};
use crate::query::{self, QueryArgs};

pub const DEFAULT_SCAN: i64 = 25;
/// queries per scan call: a scan is never "all metrics"
pub const MAX_SCAN: i64 = 100;
pub const SCAN_BUDGET_S: f64 = 60.0;
/// samples per series aimed for
pub const SCAN_POINTS: i64 = 120;
/// prefix candidates considered per allowed query (many may be fresh)
pub const SCAN_CANDIDATES: i64 = 20;
pub const SCAN_FRESH_MS: i64 = 86_400_000;
pub const MIN_SCAN_WINDOW_MS: i64 = 300_000;
pub const MAX_SCAN_WINDOW_MS: i64 = 6 * 3_600_000;

pub struct ScanArgs {
    pub source: String,
    pub metrics: Option<Vec<String>>,
    pub prefix: Option<String>,
    pub limit: i64,
    pub window: String,
    pub refresh: bool,
    pub actor: String,
}

/// `_es_field_stats`: json.dumps of the stats aggregation of an Elasticsearch field.
pub fn es_field_stats(field: &str) -> String {
    pyjson::dumps(&json!({"aggs": {"v": {"stats": {"field": field}}}}))
}

/// Python's `x in value` for a histogram_family value (a list of member names).
fn py_contains(value: &Value, item: &str) -> bool {
    match value {
        Value::Array(a) => a.iter().any(|v| v.as_str() == Some(item)),
        Value::String(s) => s.contains(item),
        Value::Object(o) => o.contains_key(item),
        _ => false,
    }
}

fn skip(metric: &str, reason: impl Into<String>) -> Value {
    json!({"metric": metric, "reason": reason.into()})
}

/// `TelemetryService.scan_metrics`.
pub async fn scan_metrics(app: &Arc<App>, wid: &str, a: ScanArgs) -> Result<Value> {
    let src = app.source(&a.source)?;
    let window_ms = parse_duration(&a.window)?;
    if !(MIN_SCAN_WINDOW_MS..=MAX_SCAN_WINDOW_MS).contains(&window_ms) {
        return Err(AppError::invalid(format!(
            "window must be between {} and {}: a short window only suggests behaviour; long-range shape is the \
             operating profile's job",
            format_duration(MIN_SCAN_WINDOW_MS),
            format_duration(MAX_SCAN_WINDOW_MS)
        )));
    }
    let limit = a.limit.clamp(1, MAX_SCAN);
    let res = src.resolution_ms().max(1);
    let step_ms = (res.max(window_ms.div_euclid(SCAN_POINTS)) + res - 1).div_euclid(res) * res;
    let source = a.source.clone();
    let es = src.query_language() == QueryLanguage::EsDsl;
    let mut skipped: Vec<Value> = vec![];
    let targets: Vec<String> = {
        let (source, metrics, prefix) = (source.clone(), a.metrics.clone(), a.prefix.clone());
        let (t, s) = app
            .blocking(move |app| {
                let mut skipped = vec![];
                let targets = match metrics.filter(|m| !m.is_empty()) {
                    Some(metrics) => {
                        let mut targets = vec![];
                        let mut seen = HashSet::new();
                        for m in metrics.into_iter().filter(|m| seen.insert(m.clone())) {
                            if app.catalog_has_metric(&source, &m)? {
                                targets.push(m);
                            } else {
                                skipped.push(skip(&m, "not in the catalog; run source_learn first"));
                            }
                        }
                        targets
                    }
                    None => {
                        let hot = app.catalog_hot(&source)?;
                        match prefix.filter(|p| !p.is_empty()) {
                            Some(p) => {
                                let mut names = app.catalog_names(&source, Some(&p), limit * SCAN_CANDIDATES)?;
                                hot_first(&mut names, &hot);
                                names
                            }
                            None => hot.into_iter().collect(),
                        }
                    }
                };
                Ok((targets, skipped))
            })
            .await?;
        skipped = s;
        t
    };
    let mut scanned: Vec<Value> = vec![];
    let mut failed: Vec<Value> = vec![];
    let t0 = Instant::now();
    let (mut attempted, mut stopped, mut left): (i64, Option<&str>, usize) = (0, None, 0);
    for (i, metric) in targets.iter().enumerate() {
        let pre = {
            let (source, metric) = (source.clone(), metric.clone());
            app.blocking(move |app| precheck(app, &source, &metric, es, a.refresh))
                .await?
        };
        if let Some(reason) = pre {
            skipped.push(skip(metric, reason));
            continue;
        }
        if attempted >= limit {
            (stopped, left) = (Some("limit"), targets.len() - i);
            break;
        }
        if t0.elapsed().as_secs_f64() >= SCAN_BUDGET_S {
            (stopped, left) = (Some("budget"), targets.len() - i);
            break;
        }
        attempted += 1;
        let mut q = QueryArgs::new(&if es { es_field_stats(metric) } else { metric.clone() });
        q.start = Some(format!("now-{}", format_duration(window_ms)));
        q.end = Some("now".into());
        q.step = format_duration(step_ms);
        q.source = source.clone();
        q.actor = a.actor.clone();
        let out = match query::query(app, wid, q).await {
            Ok(out) => out,
            Err(AppError::Source(e)) if e.is_limit() => {
                skipped.push(skip(metric, e.message));
                continue;
            }
            Err(AppError::Source(e)) => {
                failed.push(skip(metric, e.message));
                continue;
            }
            Err(e @ (AppError::Invalid(_) | AppError::WrongWorkspace { .. } | AppError::ComputeUnavailable { .. })) => {
                failed.push(skip(metric, e.message()));
                continue;
            }
            Err(e) => return Err(e),
        };
        let ds = out
            .get("dataset")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let (source2, metric2, actor, wid) = (source.clone(), metric.clone(), a.actor.clone(), wid.to_string());
        let row = app
            .blocking(move |app| {
                let (_, result) = dataset_store::get(app, &ds)?;
                // group by series_id (first appearance), each group in time order
                let mut at: HashMap<&str, usize> = HashMap::new();
                let mut groups: Vec<Vec<(i64, Option<f64>)>> = vec![];
                for b in &result.buckets {
                    let i = *at.entry(b.series_id.as_str()).or_insert_with(|| {
                        groups.push(vec![]);
                        groups.len() - 1
                    });
                    groups[i].push((b.ts_ms, b.avg));
                }
                let per: Vec<_> = groups
                    .into_iter()
                    .map(|mut g| {
                        g.sort_by_key(|(t, _)| *t);
                        scan_series(g.into_iter().map(|(_, v)| v))
                    })
                    .collect();
                let stats = pool(&per);
                let vrange = characteristic_range(result.buckets.iter().map(|b| b.avg));
                let done = app.record_scan(
                    &wid,
                    &source2,
                    &metric2,
                    &stats,
                    &ds,
                    window_ms,
                    step_ms,
                    &actor,
                    vrange.as_ref(),
                    es,
                )?;
                Ok(scan_row(&metric2, &stats, vrange.as_ref(), es, done))
            })
            .await?;
        scanned.push(row);
    }
    Ok(json!({
        "source": source, "window": format_duration(window_ms), "step": format_duration(step_ms),
        "scanned": scanned, "skipped": skipped, "failed": failed,
        "stopped": stopped, "remaining": left,
    }))
}

/// Why a target is skipped before it is queried (classic base, ES histogram, fresh scan).
fn precheck(app: &App, source: &str, metric: &str, es: bool, refresh: bool) -> Result<Option<String>> {
    let entry = app.catalog_entry(source, metric)?;
    if let Some(h) = entry.fields.get("histogram_family")
        && py_contains(&h.value, &format!("{metric}_bucket"))
    {
        return Ok(Some(format!(
            "classic histogram base name: not a series; scan its {metric}_count or {metric}_sum \
             (query_distribution for its buckets)"
        )));
    }
    if es {
        let field_type = entry
            .claims
            .get("type")
            .and_then(|cs| cs.iter().find(|c| c.origin == "metadata"))
            .map(|c| c.value.clone());
        if field_type.as_ref().and_then(Value::as_str) == Some("histogram") {
            return Ok(Some(
                "histogram field: pre-aggregated buckets, no per-document values to scan (query_distribution reads \
                 its buckets)"
                    .into(),
            ));
        }
    }
    let prev = app.global(|con| Ok(sample_store::get(con, source, metric)?))?;
    if let Some(prev) = prev
        && !refresh
        && app.now_ms() - prev.scanned_ms < SCAN_FRESH_MS
    {
        return Ok(Some("scanned within the last day (refresh=true to redo)".into()));
    }
    Ok(None)
}

fn scan_row(metric: &str, stats: &SampleStats, vrange: Option<&CharacteristicRange>, es: bool, done: Value) -> Value {
    let mut row = json!({
        "metric": metric,
        "verdict": if es { "n/a: document field, no counter/gauge test" } else { stats.verdict() },
        "series": stats.series,
        "samples": stats.n, "increases": stats.increases, "resets": stats.resets,
        "small_decreases": stats.small_decreases, "negatives": stats.negatives,
        "range": vrange.map(|r| json!({
            "p1": r.lo, "p99": r.hi, "min": r.min, "max": r.max,
            "p1_ci95": [r.lo_ci.0, r.lo_ci.1], "p99_ci95": [r.hi_ci.0, r.hi_ci.1],
        })),
    });
    if let (Value::Object(o), Value::Object(d)) = (&mut row, done) {
        o.extend(d);
    }
    row
}

impl App {
    /// `WorkspaceService.record_scan`: store a sample scan; write the `stats` claims it
    /// justifies; a contradiction it would file as a finding refuses (findings are not ported).
    ///
    /// `per_document`: the samples are per-step aggregates of a document field
    /// (Elasticsearch), so monotonicity says nothing about counter vs gauge and no type is
    /// claimed. A stats claim never replaces a pack, Claude or user claim that disagrees;
    /// bounds are only claimed to fill a gap.
    #[allow(clippy::too_many_arguments)]
    pub fn record_scan(
        &self,
        wid: &str,
        source: &str,
        metric: &str,
        stats: &SampleStats,
        dataset: &str,
        window_ms: i64,
        step_ms: i64,
        actor: &str,
        value_range: Option<&CharacteristicRange>,
        per_document: bool,
    ) -> Result<Value> {
        self.ws_tx(wid, |tx| {
            let now = self.now_ms();
            sample_store::put(
                tx,
                source,
                metric,
                &SampleObservation {
                    window_ms,
                    step_ms,
                    series: stats.series,
                    voting: stats.voting,
                    n: stats.n,
                    min: stats.min,
                    max: stats.max,
                    negatives: stats.negatives,
                    increases: stats.increases,
                    decreases: stats.decreases,
                    resets: stats.resets,
                    small_decreases: stats.small_decreases,
                    gauge_voters: stats.gauge_voters,
                    integral: stats.integral,
                    constant: stats.constant,
                    verdict: stats.verdict().into(),
                    dataset: dataset.into(),
                    scanned_ms: now,
                },
            )?;
            let others: Vec<Claim> = store::claims_for(tx, source, metric)?
                .into_iter()
                .filter(|c| c.origin != "stats")
                .collect();
            let declared_type = resolve(others.iter().filter(|c| c.field == "type")).cloned();
            let declared_bounds = resolve(others.iter().filter(|c| c.field == "bounds")).cloned();
            let window = format_duration(window_ms);
            let mut claims: Vec<&str> = vec![];
            let put = |field: &str, value: Value, confidence: f64, basis: String| -> Result<()> {
                let value = validate_value(field, &value)?;
                store::put_claim(
                    tx,
                    source,
                    metric,
                    &Claim {
                        field: field.into(),
                        value,
                        origin: "stats".into(),
                        confidence,
                        verified_by: None,
                        citation: Some(basis),
                        ts_ms: now,
                    },
                )?;
                if field == "unit" || field == "type" {
                    self.refresh_panel_units(tx, wid, source, metric)?;
                }
                Ok(())
            };

            let evidence_type = if per_document {
                None
            } else if stats.counter_like() {
                Some("counter")
            } else if stats.gauge_like() {
                Some("gauge")
            } else {
                None
            };
            if let Some(et) = evidence_type {
                let curated_disagrees = declared_type
                    .as_ref()
                    .is_some_and(|d| CURATED_ORIGINS.contains(&d.origin.as_str()) && d.value.as_str() != Some(et));
                if !curated_disagrees {
                    put("type", json!(et), 0.6, format!("sample scan over {window}"))?;
                    claims.push("type");
                }
            }
            if stats.nonnegative() && declared_bounds.is_none() {
                put("bounds", json!("≥0"), 0.4, format!("no negative samples in {window}"))?;
                claims.push("bounds");
            }
            // the characteristic range (4f1): never a bound; a counter's raw values are a
            // running total, their range says nothing
            let declared_is = |t: &str| declared_type.as_ref().is_some_and(|d| d.value.as_str() == Some(t));
            let is_counter = evidence_type == Some("counter") || (evidence_type.is_none() && declared_is("counter"));
            if let Some(r) = value_range
                && !is_counter
            {
                put(
                    "typical_range",
                    r.claim_value(&window, stats.series),
                    0.5,
                    format!(
                        "sample scan over {window}: p1–p99 of {} samples across {} series (observed, not a bound)",
                        r.n, stats.series
                    ),
                )?;
                claims.push("typical_range");
            }

            let basis = match &declared_type {
                Some(d) if d.origin == "rule" => "(a name convention only)".to_string(),
                Some(d) => format!("(declared by {})", d.origin),
                None => String::new(),
            };
            let checks = [
                (
                    "gauge_grows",
                    declared_is("gauge") && stats.grows_only(),
                    format!("{metric} is declared a gauge {basis} but only increased over {window}"),
                    "increases",
                    stats.increases,
                ),
                (
                    "counter_decreases",
                    !per_document && declared_is("counter") && stats.small_decreases > 0,
                    format!("{metric} is declared a counter {basis} but decreased without resetting over {window}"),
                    "small_decreases",
                    stats.small_decreases,
                ),
                (
                    "negative_values",
                    stats.negatives > 0
                        && (declared_is("counter") || declared_bounds.as_ref().is_some_and(|b| nonneg(&b.value))),
                    format!("{metric} has negative samples although it is claimed non-negative over {window}"),
                    "negatives",
                    stats.negatives,
                ),
            ];
            let mut findings: Vec<String> = vec![];
            for (kind, hit, claim, name, count) in checks {
                if !hit || sample_store::finding(tx, source, metric, kind)?.is_some() {
                    continue;
                }
                let data = json!({
                    "claim": claim,
                    "scope": {"source": source, "selector": metric,
                              "time_range": {"start_ms": now - window_ms, "end_ms": now},
                              "step": format_duration(step_ms), "aggregation": "raw samples (one per step)",
                              "baseline_range": null},
                    "evidence": [{"kind": "statistic", "dataset": dataset, "name": name, "value": count as f64,
                                  "interval": null, "exact": true, "uncertainty_unknown": false,
                                  "method": "sample scan",
                                  "params": {"series": stats.series, "samples": stats.n, "window": window},
                                  "source": null}],
                    "caveats": ["short_window"],
                    "hypotheses": [],
                    "answers_panel": null,
                    "scope_note": null,
                });
                let f = self.finding_create_in(tx, wid, data, actor)?;
                let fid = f["id"].as_str().unwrap_or_default().to_string();
                sample_store::set_finding(tx, source, metric, kind, &fid)?;
                findings.push(fid);
            }
            self.log.append(
                tx,
                actor,
                "catalog.scanned",
                None,
                json!({"source": source, "metric": metric, "verdict": stats.verdict(), "claims": claims,
                       "findings": findings}),
            )?;
            Ok(json!({"claims": claims, "findings": findings}))
        })
    }
}

/// `sorted(names, key=lambda n: (n not in hot, n))`.
fn hot_first(names: &mut [String], hot: &BTreeSet<String>) {
    names.sort_by(|x, y| (!hot.contains(x), x).cmp(&(!hot.contains(y), y)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Settings;
    use crate::clock::Clock;

    fn open(name: &str) -> Arc<App> {
        let dir = std::env::temp_dir().join(format!("tn-app-scan-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings = Settings {
            data_dir: dir,
            ui_url: "http://x".into(),
            version: "0".into(),
            commit: "0".into(),
            compute_off: true,
            catalog: true,
            source_url: None,
            source_flavor: None,
            resolution_ms: None,
        };
        App::open(settings, Clock::frozen(6_000_000_000)).unwrap()
    }

    /// 40 samples of one series that only grows (counter-like, non-negative).
    fn growing() -> SampleStats {
        pool(&[scan_series((0..40).map(|i| Some(i as f64)))])
    }

    fn events(app: &App, wid: &str) -> Vec<String> {
        app.ws(wid, |con| app.log.since(con, wid, 0, 1000))
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect()
    }

    #[test]
    fn scan_claims_type_and_bounds() {
        let app = open("claims");
        let wid = crate::workspaces::binding(&app, "test").unwrap();
        let st = growing();
        assert_eq!(st.verdict(), "counter-like");
        let r = characteristic_range((0..40).map(|i| Some(i as f64)));
        let done = app
            .record_scan(
                &wid,
                "default",
                "q",
                &st,
                "d1",
                1_800_000,
                15_000,
                "system",
                r.as_ref(),
                false,
            )
            .unwrap();
        // a counter's raw values have no typical range
        assert_eq!(done, json!({"claims": ["type", "bounds"], "findings": []}));
        let claims = app.catalog_claims("default", "q").unwrap();
        let ty = claims.iter().find(|c| c.field == "type").unwrap();
        assert_eq!((ty.value.clone(), ty.origin.as_str()), (json!("counter"), "stats"));
        assert_eq!(ty.citation.as_deref(), Some("sample scan over 30m"));
        let obs = app
            .global(|con| Ok(sample_store::get(con, "default", "q")?))
            .unwrap()
            .unwrap();
        assert_eq!(
            (obs.n, obs.verdict.as_str(), obs.scanned_ms),
            (40, "counter-like", 6_000_000_000)
        );
        assert_eq!(events(&app, &wid).last().map(String::as_str), Some("catalog.scanned"));
    }

    /// A declared gauge that only grows files a finding citing the scan's dataset: with no such
    /// dataset the finding is refused and the scan's writes roll back with it.
    #[test]
    fn a_finding_that_fails_rolls_the_scan_back() {
        let app = open("finding");
        let wid = crate::workspaces::binding(&app, "test").unwrap();
        app.catalog_claim(
            &wid,
            "default",
            "q",
            "type",
            &json!("gauge"),
            "user",
            "user",
            None,
            None,
            None,
        )
        .unwrap();
        let before = events(&app, &wid);
        let err = app
            .record_scan(
                &wid,
                "default",
                "q",
                &growing(),
                "d1",
                1_800_000,
                15_000,
                "system",
                None,
                false,
            )
            .unwrap_err();
        let AppError::NotFound(m) = err else { panic!("{err:?}") };
        assert_eq!(m, "dataset d1 not found");
        assert_eq!(events(&app, &wid), before);
        assert!(
            app.global(|con| Ok(sample_store::get(con, "default", "q")?))
                .unwrap()
                .is_none()
        );
        let claims = app.catalog_claims("default", "q").unwrap();
        assert!(claims.iter().all(|c| c.origin != "stats"));
    }

    #[test]
    fn es_field_stats_is_json_dumps() {
        assert_eq!(es_field_stats("a.b"), r#"{"aggs": {"v": {"stats": {"field": "a.b"}}}}"#);
        assert_eq!(
            es_field_stats("é"),
            r#"{"aggs": {"v": {"stats": {"field": "\u00e9"}}}}"#
        );
    }
}
