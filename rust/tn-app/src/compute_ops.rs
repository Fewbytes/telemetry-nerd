//! The tier-1 ops that run in the compute process, daemon side (port of the `service.py`
//! orchestration around `RemoteCompute`): spectrum, fleet and filter, and the helpers every op
//! result goes through (`with_cite`, `seasonal_hint`).

use serde_json::{Map, Value, json};
use tn_model::pyjson::{format_g, round_sig};
use tn_model::time::{TimeRange, parse_duration};

use crate::app::App;
use crate::compute::Request;
use crate::dataset_store::{self, PutOptions};
use crate::error::{AppError, Result};
use crate::uncertainty::mark_statistics;

const DAY_S: f64 = 86_400.0;
const WEEK_S: f64 = 7.0 * DAY_S;

/// `signal_ops.human_period`: 3638 -> "1h", 10530 -> "2.9h".
pub fn human_period(seconds: f64) -> String {
    for (unit, size) in [("d", 86_400.0), ("h", 3_600.0), ("m", 60.0)] {
        if seconds >= size {
            return format!("{}{unit}", format_g(round_sig(seconds / size, 3), 6));
        }
    }
    format!("{}s", format_g(round_sig(seconds, 3), 6))
}

/// `seasonal_ops.seasonal_hint`: a suggestion when a significant period (period_s, lo_s, hi_s)
/// covers a day or a week.
pub fn seasonal_hint(dataset_id: &str, periods: &[(f64, f64, f64)]) -> Option<String> {
    for &(p, lo, hi) in periods {
        for (name, target) in [("daily", DAY_S), ("weekly", WEEK_S)] {
            if (lo <= target && target <= hi) || (p - target).abs() <= 0.05 * target {
                let of = if name == "daily" { "day" } else { "week" };
                return Some(format!(
                    "{name} cycle ({}): ask whether now is unusual for this time of {of} with \
                     compare_seasonal(\"{dataset_id}\")",
                    human_period(p)
                ));
            }
        }
    }
    None
}

const SPECIAL: &str = "special_cause";
fn cite_rank(source: &str) -> u8 {
    match source {
        SPECIAL => 0,
        "undetermined" => 1,
        "measurement_system" => 2,
        "common_cause" => 3,
        _ => 9,
    }
}

fn statistic_paths<'a>(v: &'a Value, path: String, out: &mut Vec<(String, &'a Map<String, Value>)>) {
    match v {
        Value::Object(o) => {
            if o.get("kind").and_then(Value::as_str) == Some("statistic")
                && o.contains_key("dataset")
                && o.contains_key("value")
            {
                out.push((path, o));
                return;
            }
            for (k, x) in o {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                statistic_paths(x, p, out);
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                statistic_paths(x, format!("{path}[{i}]"), out);
            }
        }
        _ => {}
    }
}

/// `wire.cite_line`: where an op result's citable statistics are (labelled ones first).
pub fn cite_line(out: &Value, limit: usize) -> Option<String> {
    let mut found = vec![];
    statistic_paths(out, String::new(), &mut found);
    if found.is_empty() {
        return None;
    }
    let src = |st: &Map<String, Value>| {
        st.get("source")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    let mut labelled: Vec<&(String, &Map<String, Value>)> = found.iter().filter(|x| src(x.1).is_some()).collect();
    labelled.sort_by_key(|x| cite_rank(&src(x.1).unwrap_or_default()));
    let picks: Vec<&(String, &Map<String, Value>)> = if labelled.is_empty() {
        found.iter().take(1).collect()
    } else {
        labelled.iter().take(limit).copied().collect()
    };
    let name = |st: &Map<String, Value>| tn_model::pyjson::py_str(st.get("name").unwrap_or(&Value::Null));
    let place = picks
        .iter()
        .map(|(p, st)| match src(st) {
            Some(s) => format!("{p} ({}, {s})", name(st)),
            None => format!("{p} ({})", name(st)),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let total = if labelled.is_empty() {
        found.len()
    } else {
        labelled.len()
    };
    let more = total.saturating_sub(picks.len());
    let more = if more > 0 {
        format!(" (+{more} more)")
    } else {
        String::new()
    };
    Some(format!(
        "cite: evidence {place}{more}: pass as is to finding_create(evidence=[...]); its source is kept, a panel has \
         none"
    ))
}

/// `wire.with_cite`: `out` with its `cite` line last.
pub fn with_cite(mut out: Value) -> Value {
    if let Some(line) = cite_line(&out, 3)
        && let Value::Object(o) = &mut out
    {
        o.shift_remove("cite");
        o.insert("cite".into(), json!(line));
    }
    out
}

fn dur(s: Option<&str>) -> Result<Option<i64>> {
    match s.filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => parse_duration(s)
            .map(Some)
            .map_err(|e| AppError::invalid(e.to_string())),
    }
}

/// `analysis/timeops.time_op_problem`: why `op` cannot run on this dataset, or None.
pub fn time_op_problem(op: &str, representation: &str, counters: &[String], percentiles: &[String]) -> Option<String> {
    const HINT: &str = "(hint: apply it to the request rate, to histogram_sum/histogram_count rates, or to threshold \
                        counts from query_distribution + fraction_over)";
    if !percentiles.is_empty() {
        return Some(format!(
            "{op} refused on {}: the catalog says it is an already-computed percentile, and this would aggregate it \
             over time or across series {HINT}",
            percentiles.join(", ")
        ));
    }
    Some(match representation {
        "quantile" => format!("{op} refused on a percentile series: it would aggregate percentiles over time {HINT}"),
        "distribution" => {
            format!(
                "{op} needs a time series, this is a distribution (hint: query a rate or a threshold count over time)"
            )
        }
        "estimate" => format!(
            "{op} needs a time series, this is a fit (parameters, no rows) (hint: apply it to the fit's prediction \
             dataset, or cite the fit's parameters)"
        ),
        _ if !counters.is_empty() => format!(
            "{op} refused on raw counter {}: a running total has no periods (hint: use rate(x[$__rate_interval]))",
            counters.join(", ")
        ),
        _ => return None,
    })
}

/// `series_diagnostics.default_baseline`: the first half of the observed range, whole steps.
pub fn default_baseline(meta: &tn_model::dataset::DatasetMeta, now_ms: Option<i64>) -> (i64, i64) {
    let end = if future_range(meta, now_ms) {
        meta.end_ms.min(now_ms.unwrap_or(meta.end_ms))
    } else {
        meta.end_ms
    };
    let steps = (end - meta.start_ms).div_euclid(meta.step_ms) + 1;
    (meta.start_ms, meta.start_ms + steps.div_euclid(2) * meta.step_ms)
}

/// `series_diagnostics.future_range`: now falls inside the requested range.
pub fn future_range(meta: &tn_model::dataset::DatasetMeta, now_ms: Option<i64>) -> bool {
    now_ms.is_some_and(|n| meta.start_ms <= n && n < meta.end_ms)
}

/// `series_diagnostics.resolve_baseline`: (start, end, basis) of an analyze baseline.
pub fn resolve_baseline(
    meta: &tn_model::dataset::DatasetMeta,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    now_ms: Option<i64>,
) -> Result<(i64, i64, String)> {
    if start_ms.is_none() && end_ms.is_none() {
        let (s, e) = default_baseline(meta, now_ms);
        let basis = if future_range(meta, now_ms) {
            "first half of the observed range (default; the requested range extends past now)"
        } else {
            "first half of the range (default)"
        };
        return Ok((s, e, basis.into()));
    }
    let s = start_ms.unwrap_or(meta.start_ms);
    let e = end_ms.unwrap_or(meta.end_ms + meta.step_ms);
    if !(meta.start_ms - meta.step_ms <= s && s < e && e <= meta.end_ms + meta.step_ms) {
        use tn_model::time::iso;
        return Err(AppError::invalid(format!(
            "baseline {}..{} must lie inside the dataset range {}..{} (hint: pick a calm stretch before the period \
             you want to judge)",
            iso(s),
            iso(e),
            iso(meta.start_ms),
            iso(meta.end_ms)
        )));
    }
    Ok((s, e, "stated".into()))
}

impl App {
    /// The seasonal layer `show(mark="seasonal")` draws (`SeasonalDistOps.applies` refuses a
    /// latency dataset; else `SeasonalOps.last_config`). (Ported with compare_seasonal.)
    pub fn seasonal_show_config(&self, _dataset_id: &str) -> Result<Map<String, Value>> {
        Err(AppError::NotPorted(
            "show(mark=\"seasonal\") is not yet ported to the Rust daemon".into(),
        ))
    }

    /// `LittlesOps.last_config` for `show(mark="littles")`. (Ported with check_littles_law.)
    pub fn littles_show_config(&self, _dataset_id: &str) -> Result<Map<String, Value>> {
        Err(AppError::NotPorted(
            "show(mark=\"littles\") is not yet ported to the Rust daemon".into(),
        ))
    }

    /// `SignalOps.check`: the dataset `op` may run on (refusals as the Python daemon's).
    pub fn signal_check(&self, dataset_id: &str, op: &str) -> Result<tn_model::dataset::DatasetMeta> {
        let meta = dataset_store::meta(self, dataset_id)?;
        let (counters, flagged) = if meta.code_node().is_some() {
            (vec![], vec![])
        } else {
            let lookup = |m: &str| crate::catalog_read::catalog().facts(self, &meta.source, m);
            (
                tn_charts::units::raw_counters(&meta.expr, &lookup),
                tn_charts::units::nonaggregatable_metrics(&meta.expr, &lookup),
            )
        };
        if let Some(p) = time_op_problem(op, &meta.representation, &counters, &flagged) {
            return Err(AppError::invalid(p));
        }
        Ok(meta)
    }

    /// `RemoteCompute.diagnostics_ctx`: the inputs and ctx of a diagnostics run (siblings, ratios,
    /// history, profile), resolved from the store. (Ported with analyze.)
    pub fn diagnostics_ctx(
        &self,
        _dataset_id: &str,
        _reference: Option<&Value>,
    ) -> Result<(Vec<String>, crate::compute::Context)> {
        Err(AppError::NotPorted(
            "the diagnostics context (analyze) is not yet ported to the Rust daemon".into(),
        ))
    }

    /// `RemoteCompute.panel_analysis`: an analysis panel's payload (spc, fleet, seasonal,
    /// littles, spectrum, spectrogram), computed by the worker.
    pub fn panel_analysis(&self, dataset_id: &str, layer0: &Value, width_px: i64) -> Result<Value> {
        let mark = layer0["mark"].as_str().unwrap_or_default().to_string();
        let mut inputs = vec![dataset_id.to_string()];
        let mut ctx = crate::compute::Context::default();
        match mark.as_str() {
            "spc" => {
                let r = layer0.get("spc").filter(|v| !v.is_null());
                (inputs, ctx) = self.diagnostics_ctx(dataset_id, r)?;
            }
            "seasonal" => {
                for rs in layer0["seasonal"]["refs"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values())
                {
                    for r in rs.as_array().into_iter().flatten() {
                        if let Some(d) = r["dataset"].as_str() {
                            inputs.push(d.to_string());
                        }
                    }
                }
            }
            "littles" => {
                for d in layer0["littles"]["datasets"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values())
                {
                    if let Some(d) = d.as_str() {
                        inputs.push(d.to_string());
                    }
                }
            }
            _ => {}
        }
        let args = json!({"dataset": dataset_id, "layer": layer0, "width_px": width_px});
        let mut req = Request::new("panel.analysis", inputs, args, &mark);
        req.ctx = ctx;
        Ok(self.compute_call(req)?.0)
    }

    /// `TelemetryService.spectrum`.
    pub fn spectrum(
        &self,
        dataset_id: &str,
        top: i64,
        min_period: Option<&str>,
        max_period: Option<&str>,
    ) -> Result<Value> {
        self.need_model("spectrum")?;
        let args = json!({
            "dataset": dataset_id, "top": top, "min_period_ms": dur(min_period)?,
            "max_period_ms": dur(max_period)?,
        });
        let (mut out, _) = self.compute_call(Request::new(
            "spectrum.summary",
            vec![dataset_id.into()],
            args,
            "spectrum",
        ))?;
        let mut found = vec![];
        for s in out["series"].as_array().into_iter().flatten() {
            for p in s["peaks"].as_array().into_iter().flatten() {
                if p["significant"] == true {
                    let iv = &p["interval_s"];
                    found.push((
                        p["period_s"].as_f64().unwrap_or(f64::NAN),
                        iv[0].as_f64().unwrap_or(f64::NAN),
                        iv[1].as_f64().unwrap_or(f64::NAN),
                    ));
                }
            }
        }
        if let Some(h) = seasonal_hint(dataset_id, &found) {
            out["suggest"] = json!(h);
        }
        mark_statistics(self, &mut out, &[dataset_id.to_string()])?;
        Ok(out)
    }

    /// `FleetOps.last_config`: the options of the latest fleet() on a dataset, defaults first.
    pub fn fleet_config(&self, dataset_id: &str) -> Value {
        self.compute
            .last("fleet", dataset_id)
            .unwrap_or_else(|| json!({"by": null, "scale": "auto", "normalise": "none", "band_window": null}))
    }

    /// `TelemetryService.fleet`.
    pub fn fleet(
        &self,
        dataset_id: &str,
        by: Option<Vec<String>>,
        scale: &str,
        normalise: &str,
        band_window: Option<i64>,
    ) -> Result<Value> {
        self.need_model("fleet")?;
        let args = json!({
            "dataset": dataset_id, "by": by, "scale": scale, "normalise": normalise,
            "band_window": band_window,
        });
        let (mut out, _) = self.compute_call(Request::new("fleet.summary", vec![dataset_id.into()], args, "fleet"))?;
        self.compute.remember(
            "fleet",
            dataset_id,
            json!({"by": by, "scale": scale, "normalise": normalise, "band_window": band_window}),
        );
        mark_statistics(self, &mut out, &[dataset_id.to_string()])?;
        Ok(out)
    }

    /// `TelemetryService.filter`: a low-/high-/band-pass filtered dataset, stored derived.
    pub fn filter(
        &self,
        dataset_id: &str,
        kind: &str,
        period: &str,
        reason: &str,
        period_hi: Option<&str>,
        actor: &str,
    ) -> Result<Value> {
        if !matches!(kind, "lowpass" | "highpass" | "bandpass") {
            return Err(AppError::invalid("kind must be lowpass, highpass or bandpass"));
        }
        crate::show::need_compute(self, &["filter"], "show the unfiltered dataset")?;
        let period_ms = parse_duration(period).map_err(|e| AppError::invalid(e.to_string()))?;
        let period_hi_ms = dur(period_hi)?;
        let args = json!({
            "dataset": dataset_id, "kind": kind, "period_ms": period_ms, "period_hi_ms": period_hi_ms,
            "reason": reason,
        });
        let (v, mut outs) =
            self.compute_call(Request::new("signal.filter", vec![dataset_id.into()], args, "filter"))?;
        let (result, _) = outs
            .remove("filtered")
            .ok_or_else(|| AppError::Internal("signal.filter wrote no filtered output".into()))?;
        let meta = dataset_store::meta(self, dataset_id)?;
        let derived = v["derived"].clone();
        let lineage = meta.code_node().is_some().then(|| {
            // still the code's output, now filtered: its uncertainty is unknown (spec 5.3)
            let mut caveats: Vec<String> = meta
                .source_caveats
                .iter()
                .filter(|c| !crate::uncertainty::UNCERTAINTY_STATUS.contains(&c.as_str()))
                .cloned()
                .collect();
            caveats.push(crate::uncertainty::NO_UNCERTAINTY.into());
            dataset_store::Lineage {
                producer: meta.producer.clone().unwrap_or_else(|| json!({})),
                parents: vec![meta.id.clone()],
                unit: meta.unit.clone(),
                caveats,
            }
        });
        let new = dataset_store::put(
            self,
            &meta.source,
            &meta.expr,
            TimeRange {
                start_ms: meta.start_ms,
                end_ms: meta.end_ms,
            },
            meta.step_ms,
            meta.resolution_ms,
            &result,
            PutOptions {
                representation: Some(meta.representation.clone()),
                quantile: meta.quantile,
                n_min: meta.n_min,
                histogram: meta.histogram.clone(),
                query_language: Some(meta.query_language.clone()),
                derived: Some(derived.clone()),
                lineage,
                ..Default::default()
            },
        )?;
        let mut d = Map::new();
        for k in ["op", "from", "label"] {
            d.insert(k.into(), derived.get(k).cloned().unwrap_or(Value::Null));
        }
        let wid = self.active();
        self.tx(|tx| {
            self.log.append(
                tx,
                &wid,
                actor,
                "dataset.created",
                Some(&new.id),
                json!({"expr": meta.expr, "derived": d}),
            )?;
            Ok(())
        })?;
        Ok(json!({"dataset": new.id, "summary": v["summary"]}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods_read_as_python() {
        assert_eq!(human_period(3638.0), "1.01h");
        assert_eq!(human_period(10530.0), "2.92h");
        assert_eq!(human_period(86400.0), "1d");
        assert_eq!(human_period(45.0), "45s");
    }

    #[test]
    fn a_daily_peak_hints_compare_seasonal() {
        let h = seasonal_hint("d1", &[(86000.0, 80000.0, 90000.0)]).unwrap();
        assert!(h.starts_with("daily cycle (23.9h)"), "{h}");
        assert!(seasonal_hint("d1", &[(3600.0, 3500.0, 3700.0)]).is_none());
    }

    #[test]
    fn cite_lines_rank_special_cause_first() {
        let out = json!({"a": {"kind": "statistic", "dataset": "d1", "value": 1, "name": "x", "source": "common_cause"},
                         "b": [{"kind": "statistic", "dataset": "d1", "value": 2, "name": "y", "source": "special_cause"}]});
        let line = cite_line(&out, 3).unwrap();
        assert!(
            line.starts_with("cite: evidence b[0] (y, special_cause), a (x, common_cause): pass"),
            "{line}"
        );
        let v = with_cite(json!({"cite": 1, "z": {"kind": "statistic", "dataset": "d", "value": 0, "name": "n"}}));
        assert_eq!(v.as_object().unwrap().keys().next_back().unwrap(), "cite");
    }
}
