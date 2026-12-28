//! compare_seasonal, daemon side (port of `core/seasonal_ops.py` `SeasonalOps.check/fetch/
//! last_config`, `core/seasonal_dist_ops.py` `SeasonalDistOps.applies/plan/draw/remember` and
//! `TelemetryService.compare_seasonal`): the checks, the cycle alignment (local wall clock, DST
//! aware), the fetches of the previous cycles; the comparison itself runs in the compute process
//! (`seasonal.summary`, `seasonal_dist.compare`).

use std::sync::Arc;

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde_json::{Map, Value, json};
use tn_model::dataset::DatasetMeta;
use tn_model::pyjson::{format_g, repr_str};
use tn_model::time::format_duration;

use crate::app::App;
use crate::compute::Request;
use crate::dataset_store;
use crate::error::{AppError, Result};
use crate::query::{self, DistributionArgs, QueryArgs, refuse_requery_hint};
use crate::uncertainty::{mark_statistics, measurement_items};

/// the cycle schemes, in preference order
pub const SCHEMES: [&str; 3] = ["previous", "1d", "1w"];
pub const MAX_POINTS: i64 = 2000;
/// `signal_ops.SERIES_BUDGET`
pub const SERIES_BUDGET: i64 = 12;
const DAY_MS: i64 = 86_400_000;

pub fn default_k(scheme: &str) -> usize {
    match scheme {
        "previous" | "1w" => 4,
        _ => 7,
    }
}

fn period_days(scheme: &str) -> i64 {
    if scheme == "1w" { 7 } else { 1 }
}

const QUANTILE_REFUSAL: &str = "compare_seasonal refused on a percentile series: a reference band across cycles would \
aggregate percentiles over time (hint: compare the histogram per cycle: query_distribution the histogram, then \
show(mark='histogram', windows=[now, the same window last week]); or compare the request rate or a threshold count \
from fraction_over with compare_seasonal)";

const NO_HISTOGRAM: &str = "compare_seasonal refused on a percentile series whose histogram is not known (summary \
quantiles, or a form not recognised): a reference across cycles would aggregate percentiles over time (hint: compare \
the histogram per cycle: query_distribution the _bucket histogram and compare_seasonal that dataset, or write the \
percentile as histogram_quantile(q, sum by (le) (rate(x_bucket[5m]))); or compare the request rate)";

fn zone(tz: &str) -> Result<TimeZone> {
    TimeZone::get(tz).map_err(|_| {
        AppError::invalid(format!(
            "unknown timezone {} (hint: an IANA name like Europe/Berlin)",
            repr_str(tz)
        ))
    })
}

fn wall(ms: i64, z: &TimeZone) -> DateTime {
    z.to_datetime(Timestamp::from_millisecond(ms).unwrap_or(Timestamp::UNIX_EPOCH))
}

fn days_back(dt: DateTime, days: i64) -> DateTime {
    dt.checked_sub(jiff::Span::new().days(days)).unwrap_or(dt)
}

/// `replace(tzinfo=zone)` (fold=0): the earlier of an ambiguous time; a nonexistent one at the
/// offset before the transition (jiff's compatible disambiguation).
fn to_utc_ms(dt: DateTime, z: &TimeZone) -> i64 {
    z.to_ambiguous_timestamp(dt)
        .compatible()
        .map(|t| t.as_millisecond())
        .unwrap_or(0)
}

/// `seasonal.cycle_shifts`: the UTC shift of each previous cycle j = 1..k.
pub fn cycle_shifts(start_ms: i64, scheme: &str, k: usize, tz: &str, span_ms: i64, step_ms: i64) -> Result<Vec<i64>> {
    if !SCHEMES.contains(&scheme) {
        return Err(AppError::invalid(format!(
            "unknown cycle {}: use {}",
            repr_str(scheme),
            SCHEMES.join(", ")
        )));
    }
    let z = zone(tz)?;
    if scheme == "previous" {
        return Ok((1..=k as i64).map(|j| j * span_ms).collect());
    }
    let days = period_days(scheme);
    if span_ms > days * DAY_MS {
        return Err(AppError::invalid(format!(
            "the time range ({}h) is longer than the {scheme} cycle: previous cycles would overlap it (hint: a \
             shorter time range or a longer cycle)",
            span_ms.div_euclid(3_600_000)
        )));
    }
    let w = wall(start_ms, &z);
    let mut out = vec![];
    for j in 1..=k as i64 {
        let then = to_utc_ms(days_back(w, days * j), &z);
        let shift = start_ms - then;
        if shift.rem_euclid(step_ms) != 0 {
            return Err(AppError::invalid(format!(
                "cycle -{j}x{scheme} in {tz} is {}h back, not a whole number of steps (hint: re-query at a step \
                 dividing 1h)",
                format_g(shift as f64 / 3_600_000.0, 6)
            )));
        }
        out.push(shift);
    }
    Ok(out)
}

/// `seasonal.point_shifts`: the shift of every point of every previous cycle (k rows of n),
/// None where the same local wall-clock time did not exist that day.
pub fn point_shifts(
    start_ms: i64,
    n: i64,
    step_ms: i64,
    scheme: &str,
    k: usize,
    tz: &str,
) -> Result<Vec<Vec<Option<i64>>>> {
    let first = cycle_shifts(start_ms, scheme, k, tz, n * step_ms, step_ms)?;
    let mut out: Vec<Vec<Option<i64>>> = first.iter().map(|s| vec![Some(*s); n as usize]).collect();
    if scheme == "previous" || tz == "UTC" {
        return Ok(out);
    }
    let z = zone(tz)?;
    let days = period_days(scheme);
    let walls: Vec<DateTime> = (0..n).map(|i| wall(start_ms + i * step_ms, &z)).collect();
    for j in 1..=k {
        for (i, w) in walls.iter().enumerate() {
            let target = days_back(*w, days * j as i64);
            let u = to_utc_ms(target, &z);
            if wall(u, &z) != target {
                out[j - 1][i] = None;
                continue;
            }
            let sh = start_ms + i as i64 * step_ms - u;
            if sh.rem_euclid(step_ms) != 0 {
                return Err(AppError::invalid(format!(
                    "cycle -{j}x{scheme} in {tz} is {}h back at one point, not a whole number of steps (hint: \
                     re-query at a step dividing 1h)",
                    format_g(sh as f64 / 3_600_000.0, 6)
                )));
            }
            out[j - 1][i] = Some(sh);
        }
    }
    Ok(out)
}

/// `seasonal.crosses_dst`: some cycle's points do not share one shift.
pub fn crosses_dst(shifts: &[Vec<Option<i64>>]) -> bool {
    shifts.iter().any(|row| {
        if row.iter().any(Option::is_none) {
            return true;
        }
        let mut u: Vec<i64> = row.iter().flatten().copied().collect();
        u.sort_unstable();
        u.dedup();
        u.len() > 1
    })
}

/// `requested_schemes`: the requested cycle schemes in SCHEMES order; unknown ones refused.
pub fn requested_schemes(cycles: Option<&[String]>) -> Result<Vec<&'static str>> {
    let cycles: Vec<String> = match cycles {
        Some(c) if !c.is_empty() => c.to_vec(),
        _ => SCHEMES.iter().map(|s| s.to_string()).collect(),
    };
    let bad: Vec<&String> = cycles.iter().filter(|c| !SCHEMES.contains(&c.as_str())).collect();
    if !bad.is_empty() {
        let list = bad.iter().map(|b| repr_str(b)).collect::<Vec<_>>().join(", ");
        return Err(AppError::invalid(format!(
            "unknown cycles [{list}]: use {}",
            SCHEMES.join(", ")
        )));
    }
    Ok(SCHEMES
        .iter()
        .copied()
        .filter(|s| cycles.iter().any(|c| c == s))
        .collect())
}

type Shifts = Vec<(&'static str, Vec<Vec<Option<i64>>>)>;

/// `scheme_shifts`: per scheme that applies its point shifts; per scheme that does not, why.
pub fn scheme_shifts(
    meta: &DatasetMeta,
    n: i64,
    schemes: &[&'static str],
    tz: &str,
) -> Result<(Shifts, Map<String, Value>)> {
    let mut shifts = vec![];
    let mut unavailable = Map::new();
    for &scheme in schemes {
        match point_shifts(meta.start_ms, n, meta.step_ms, scheme, default_k(scheme), tz) {
            Ok(s) => shifts.push((scheme, s)),
            Err(e) => {
                let m = e.message().to_string();
                if m.contains("timezone") {
                    return Err(e);
                }
                unavailable.insert(scheme.into(), json!(m));
            }
        }
    }
    if shifts.is_empty() {
        let why: Vec<String> = unavailable
            .values()
            .map(|v| v.as_str().unwrap_or_default().to_string())
            .collect();
        return Err(AppError::invalid(format!("no cycle applies: {}", why.join("; "))));
    }
    Ok((shifts, unavailable))
}

fn points(meta: &DatasetMeta) -> i64 {
    (meta.end_ms - meta.start_ms).div_euclid(meta.step_ms) + 1
}

/// `SeasonalDistOps.applies`: latency (percentile series or distributions) compares histograms.
pub fn dist_applies(meta: &DatasetMeta) -> bool {
    matches!(meta.representation.as_str(), "quantile" | "distribution")
}

fn window_text(start: &str, end: &str, label: &str) -> String {
    format!("{{\"start\": \"{start}\", \"end\": \"{end}\", \"label\": \"{label}\"}}")
}

/// `seasonal_dist_ops.draw_text`: why show(mark="seasonal") draws no latency comparison, and
/// what to draw instead.
pub fn draw_text(dataset_id: &str, last: Option<&Value>) -> String {
    let why = format!(
        "no seasonal panel for {dataset_id}: its compare_seasonal compares one window histogram per cycle (the share \
         above the threshold), not a curve over time, so show(mark=\"seasonal\") draws plain series only"
    );
    let Some(last) = last else {
        return format!(
            "{why} (hint: compare_seasonal(\"{dataset_id}\") first; each cycle of its reference lists a distribution \
             dataset and window to draw with mark=\"histogram\")"
        );
    };
    let s = |v: &Value| tn_model::pyjson::py_str(v);
    let now = &last["now"];
    let mut calls = vec![format!(
        "now: show(\"{}\", question, mark=\"histogram\", windows=[{}])",
        s(&now["dataset"]),
        window_text(&s(&now["start"]), &s(&now["end"]), "now")
    )];
    if let Some(c) = last.get("cycle").filter(|c| tn_model::pyjson::truthy(Some(c))) {
        let j = s(&c["j"]);
        calls.push(format!(
            "previous cycle {j}: show(\"{}\", question, mark=\"histogram\", windows=[{}])",
            s(&c["dataset"]),
            window_text(&s(&c["start"]), &s(&c["end"]), &format!("-{j}"))
        ));
    }
    format!(
        "{why}. Draw the histograms per cycle: {}; any other cycle likewise from series[].reference.cycles[] (dataset, \
         start, end); cite share_over.evidence for the number",
        calls.join("; ")
    )
}

/// `SeasonalOps.check`.
fn check(app: &App, dataset_id: &str) -> Result<DatasetMeta> {
    let meta = dataset_store::meta(app, dataset_id)?;
    if meta.representation == "quantile" {
        return Err(AppError::invalid(QUANTILE_REFUSAL));
    }
    app.signal_check(dataset_id, "compare_seasonal")?;
    if let Some(d) = &meta.derived {
        return Err(AppError::invalid(format!(
            "{dataset_id} is filtered; compare the raw series (hint: compare_seasonal({}))",
            tn_model::pyjson::py_str(&d["from"])
        )));
    }
    let n = points(&meta);
    if n > MAX_POINTS {
        return Err(AppError::invalid(format!(
            "{n} points per series (max {MAX_POINTS}): every previous cycle is fetched at this step (hint: re-query \
             the window at a coarser step)"
        )));
    }
    if dataset_store::series_count(app, dataset_id)? > SERIES_BUDGET {
        return Err(AppError::invalid(format!(
            "more than {SERIES_BUDGET} series (hint: aggregate first, e.g. sum by (...))"
        )));
    }
    Ok(meta)
}

fn is_date(d: &str) -> bool {
    let b = d.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

/// `SeasonalOps.fetch`: the previous cycles of every scheme that applies, fetched through the
/// cache; the configuration is remembered for show(mark="seasonal").
async fn fetch(
    app: &Arc<App>,
    wid: &str,
    dataset_id: &str,
    cycles: Option<&[String]>,
    tz: &str,
    exclude: Option<&[String]>,
    actor: &str,
) -> Result<Value> {
    let (did, tzs) = (dataset_id.to_string(), tz.to_string());
    let cyc: Option<Vec<String>> = cycles.map(<[String]>::to_vec);
    let excl: Vec<String> = exclude.map(<[String]>::to_vec).unwrap_or_default();
    let (meta, shifts, unavailable, days) = app
        .blocking(move |app| {
            let meta = check(app, &did)?;
            let wanted = requested_schemes(cyc.as_deref())?;
            let mut days = vec![];
            for d in &excl {
                if !is_date(d.trim()) {
                    return Err(AppError::invalid(format!(
                        "exclude takes local dates like 2026-12-25, got {}",
                        repr_str(d)
                    )));
                }
                days.push(d.trim().to_string());
            }
            let (s, u) = scheme_shifts(&meta, points(&meta), &wanted, &tzs)?;
            Ok((meta, s, u, days))
        })
        .await?;
    let n = points(&meta);
    let mut refs = Map::new();
    for (scheme, rows) in shifts {
        let mut list = vec![];
        for (j, row) in rows.iter().enumerate() {
            let at: Vec<i64> = (0..n as usize)
                .filter_map(|i| row[i].map(|s| meta.start_ms + i as i64 * meta.step_ms - s))
                .collect();
            if at.is_empty() {
                continue;
            }
            let (a, b) = (*at.iter().min().unwrap_or(&0), *at.iter().max().unwrap_or(&0));
            let mut q = QueryArgs::new(&meta.expr);
            q.start = Some(a.to_string());
            q.end = Some(b.to_string());
            q.step = format_duration(meta.step_ms);
            q.source = meta.source.clone();
            q.actor = actor.to_string();
            let out = query::query(app, wid, q).await?;
            let first = row.iter().flatten().next().copied().unwrap_or(0);
            list.push(json!({"j": j + 1, "shift_ms": first, "start_ms": a, "end_ms": b, "dataset": out["dataset"]}));
        }
        refs.insert(scheme.into(), Value::Array(list));
    }
    let cfg = json!({"tz": tz, "exclude": days, "refs": refs, "unavailable": unavailable});
    app.compute.remember("seasonal", dataset_id, cfg.clone());
    Ok(cfg)
}

/// `SeasonalDistOps.plan`: the now and cycle distributions, fetched (the compute call judges
/// the plan).
async fn plan(
    app: &Arc<App>,
    wid: &str,
    meta: &DatasetMeta,
    cycles: Option<&[String]>,
    tz: &str,
    exclude: Option<&[String]>,
    actor: &str,
) -> Result<Value> {
    let Some(h) = meta.histogram.as_ref().filter(|h| tn_model::pyjson::truthy(Some(h))) else {
        return Err(AppError::invalid(NO_HISTOGRAM));
    };
    let n = points(meta);
    if n > MAX_POINTS {
        return Err(AppError::invalid(format!(
            "{n} steps (max {MAX_POINTS}) (hint: re-query the window at a coarser step)"
        )));
    }
    let wanted = requested_schemes(cycles)?;
    let mut days: Vec<jiff::civil::Date> = vec![];
    for d in exclude.unwrap_or_default() {
        match d.trim().parse::<jiff::civil::Date>() {
            Ok(x) if is_date(d.trim()) => days.push(x),
            _ => {
                let list = exclude
                    .unwrap_or_default()
                    .iter()
                    .map(|x| repr_str(x))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(AppError::invalid(format!(
                    "exclude takes local dates like 2026-12-25, got [{list}]"
                )));
            }
        }
    }
    days.sort();
    days.dedup();
    let sel = h["selector"].as_str().unwrap_or_default().to_string();
    let by: Vec<String> = h["by"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(String::from))
        .collect();
    let step = if meta.representation == "distribution" {
        meta.step_ms
    } else {
        meta.step_ms.max(2 * meta.resolution_ms)
    };
    let (w0, w1) = (meta.start_ms - meta.step_ms, meta.end_ms);
    let fetch = |a: i64, b: i64| {
        let args = DistributionArgs {
            selector: sel.clone(),
            by: by.clone(),
            start: (a + step).to_string(),
            end: b.to_string(),
            step: format_duration(step),
            source: meta.source.clone(),
            actor: actor.to_string(),
        };
        async move {
            let out = query::query_distribution(app, wid, args).await?;
            Ok::<String, AppError>(out["dataset"].as_str().unwrap_or_default().to_string())
        }
    };
    let now_ds = if meta.representation == "distribution" {
        meta.id.clone()
    } else {
        fetch(w0, w1).await?
    };
    let z = zone(if tz == "UTC" { "UTC" } else { tz })?;
    let (shifts, unavailable) = scheme_shifts(meta, n, &wanted, tz)?;
    let mut refs = Map::new();
    let mut excl = Map::new();
    let mut dst = false;
    for (scheme, rows) in shifts {
        dst |= tz != "UTC" && crosses_dst(&rows);
        let (mut list, mut ex) = (vec![], vec![]);
        for (j, row) in rows.iter().enumerate() {
            let ok: Vec<i64> = row.iter().flatten().copied().collect();
            let (Some(first), Some(last)) = (ok.first(), ok.last()) else {
                continue;
            };
            let (a, b) = (w0 - first, w1 - last);
            list.push(json!({"j": j + 1, "start_ms": a, "end_ms": b, "dataset": fetch(a, b).await?}));
            let d0 = wall(a, &z).date();
            let d1 = wall(b - 1, &z).date();
            if days.iter().any(|d| d0 <= *d && *d <= d1) {
                ex.push(json!(j + 1));
            }
        }
        refs.insert(scheme.into(), Value::Array(list));
        excl.insert(scheme.into(), Value::Array(ex));
    }
    Ok(json!({
        "now": now_ds, "w0": w0, "w1": w1, "step": step, "selector": sel, "by": by, "tz": tz,
        "refs": refs, "excluded": excl, "dst": dst, "unavailable": unavailable,
    }))
}

fn ref_datasets(refs: &Value) -> Vec<String> {
    refs.as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .flat_map(|rs| rs.as_array().cloned().unwrap_or_default())
        .filter_map(|r| r["dataset"].as_str().map(String::from))
        .collect()
}

/// `_note_empty_seasonal`: a comparison with no series says what that does not show.
fn note_empty(out: &mut Value, meta: &DatasetMeta) {
    if out["series"].as_array().is_none_or(Vec::is_empty) {
        let win = &out["window"];
        let rng = json!([win["start"], win["end"]]);
        out["empty_result"] = json!(tn_model::summary::absence_note(&meta.source, &meta.expr, Some(&rng)));
    }
}

/// `TelemetryService.compare_seasonal`: now vs the same phase of previous cycles (series), or
/// the window histogram per cycle (latency).
#[allow(clippy::too_many_arguments)]
pub async fn compare_seasonal(
    app: &Arc<App>,
    wid: &str,
    dataset_id: &str,
    cycles: Option<Vec<String>>,
    tz: &str,
    exclude: Option<Vec<String>>,
    actor: &str,
    threshold: Option<f64>,
) -> Result<Value> {
    let did = dataset_id.to_string();
    let meta = app
        .blocking(move |app| {
            let meta = dataset_store::meta(app, &did)?;
            if meta.representation == "estimate" {
                return Err(AppError::NotPorted(
                    "compare_seasonal of a fit (estimate) is not yet ported to the Rust daemon".into(),
                ));
            }
            refuse_requery_hint(
                &meta,
                "compare_seasonal (previous cycles of the same query)",
                "give the code the previous cycles as inputs and compare there, or compare_seasonal an input dataset",
            )?;
            app.need_model("compare_seasonal")?;
            Ok(meta)
        })
        .await?;
    if dist_applies(&meta) {
        let p = plan(app, wid, &meta, cycles.as_deref(), tz, exclude.as_deref(), actor).await?;
        let did = dataset_id.to_string();
        return app
            .blocking(move |app| {
                let mut inputs = vec![did.clone(), p["now"].as_str().unwrap_or_default().to_string()];
                inputs.extend(ref_datasets(&p["refs"]));
                let args = json!({"dataset": did, "plan": p, "threshold": threshold});
                let (v, _) =
                    app.compute_call(Request::new("seasonal_dist.compare", inputs, args, "compare_seasonal"))?;
                let mut out = v["out"].clone();
                app.compute.remember("seasonal_dist", &did, v["last"].clone());
                let mut used = vec![
                    did.clone(),
                    out["histogram"]["now"].as_str().unwrap_or_default().to_string(),
                ];
                for s in out["series"].as_array().into_iter().flatten() {
                    for c in s["reference"]["cycles"].as_array().into_iter().flatten() {
                        if let Some(d) = c.get("dataset").and_then(Value::as_str).filter(|d| !d.is_empty()) {
                            used.push(d.to_string());
                        }
                    }
                }
                let before: Vec<Value> = out["caveats"].as_array().cloned().unwrap_or_default();
                mark_statistics(app, &mut out, &used)?;
                let added: Vec<String> = out["caveats"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|c| !before.contains(c))
                    .filter_map(|c| c.as_str().map(String::from))
                    .collect();
                for c in &added {
                    if let Some(series) = out["series"].as_array_mut() {
                        for s in series {
                            if let Some(v) = s["variation"].as_array_mut() {
                                v.extend(measurement_items(&[c.as_str()]));
                            }
                        }
                    }
                }
                note_empty(&mut out, &meta);
                Ok(out)
            })
            .await;
    }
    let cfg = fetch(app, wid, dataset_id, cycles.as_deref(), tz, exclude.as_deref(), actor).await?;
    let did = dataset_id.to_string();
    app.blocking(move |app| {
        let mut inputs = vec![did.clone()];
        inputs.extend(ref_datasets(&cfg["refs"]));
        let args = json!({"dataset": did, "cfg": cfg});
        let mut req = Request::new("seasonal.summary", inputs, args, "compare_seasonal");
        req.ctx.profile_period = crate::profiles::periods(app, &meta.source, &meta.expr)?;
        let (mut out, _) = app.compute_call(req)?;
        // the band is the cycles' own spread; the input's declared error is not folded in
        mark_statistics(app, &mut out, std::slice::from_ref(&did))?;
        note_empty(&mut out, &meta);
        Ok(out)
    })
    .await
}

/// The seasonal layer `show(mark="seasonal")` draws: a latency dataset is refused (its
/// comparison is one histogram per cycle); else the last compare_seasonal's configuration.
pub fn show_config(app: &App, dataset_id: &str) -> Result<Map<String, Value>> {
    let meta = dataset_store::meta(app, dataset_id)?;
    if dist_applies(&meta) {
        let last = app.compute.last("seasonal_dist", dataset_id);
        return Err(AppError::invalid(draw_text(dataset_id, last.as_ref())));
    }
    match app.compute.last("seasonal", dataset_id) {
        Some(Value::Object(m)) => Ok(m),
        _ => Err(AppError::invalid(format!(
            "no seasonal comparison for {dataset_id} yet (hint: compare_seasonal(\"{dataset_id}\") first; it fetches \
             the previous cycles)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_cycles_move_by_the_span() {
        assert_eq!(cycle_shifts(0, "previous", 3, "UTC", 10, 1).unwrap(), vec![10, 20, 30]);
    }

    #[test]
    fn daily_cycles_follow_local_time_across_dst() {
        // 2026-03-30T10:00Z (12:00 CEST), the day after Europe/Berlin moved to summer time
        let start = 1_774_864_800_000;
        let s = cycle_shifts(start, "1d", 2, "Europe/Berlin", 3_600_000, 300_000).unwrap();
        assert_eq!(s, vec![DAY_MS, 2 * DAY_MS - 3_600_000]);
        assert_eq!(
            cycle_shifts(start, "1d", 2, "UTC", 3_600_000, 300_000).unwrap(),
            vec![DAY_MS, 2 * DAY_MS]
        );
    }

    #[test]
    fn a_nonexistent_local_time_has_no_shift() {
        // 2026-03-30T00:30Z = 02:30 CEST; a day back, 02:30 on Mar 29 did not exist in Berlin
        let start = 1_774_830_600_000;
        let p = point_shifts(start, 1, 300_000, "1d", 1, "Europe/Berlin").unwrap();
        assert_eq!(p, vec![vec![None]]);
        assert!(crosses_dst(&p));
    }

    #[test]
    fn schemes_and_refusals() {
        assert_eq!(
            requested_schemes(Some(&["1w".into(), "previous".into()])).unwrap(),
            vec!["previous", "1w"]
        );
        let e = requested_schemes(Some(&["2d".into()])).unwrap_err();
        assert_eq!(e.message(), "unknown cycles ['2d']: use previous, 1d, 1w");
        assert!(
            cycle_shifts(0, "1d", 1, "Nowhere/X", 1, 1)
                .unwrap_err()
                .message()
                .contains("unknown timezone")
        );
        assert!(is_date("2026-12-25") && !is_date("2026-1-25"));
    }
}
