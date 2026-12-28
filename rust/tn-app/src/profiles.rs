//! The read side of T1 operating profiles (port of `core/profiles.py` `profile_target`,
//! `ProfileService.target/cached/_load` and `catalog/profiles.py ProfileStore.get`): what an
//! expression's profile is, and the profile the Python daemon stored for it (workspace.db
//! `operating_profiles`). Never computes: computing a profile is compute work (not ported).

use std::sync::LazyLock;

use regex::{Captures, Regex};
use rusqlite::OptionalExtension;
use serde_json::{Map, Value};
use tn_charts::units::raw_counters;
use tn_model::exprkind::{RATE_INTERVAL, analyze, looks_like_histogram, rate_interval_ms};
use tn_model::mergekind::is_selector;
use tn_model::time::{format_duration, parse_duration};
use tn_sources::esquery::{EsQuery, Form};
use tn_sources::{QueryLanguage, SourceError};

use crate::app::App;
use crate::catalog_read::catalog;
use crate::error::{AppError, Result};

pub const HOUR_MS: i64 = 3_600_000;
pub const PROFILE_STEP_MS: i64 = HOUR_MS;
/// refreshed daily
pub const PROFILE_TTL_MS: i64 = 24 * HOUR_MS;

static METRIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*([a-zA-Z_:][a-zA-Z0-9_:]*)\s*(\{|$)").expect("regex"));
static RATE_CALL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(rate|irate|deriv)\s*\(\s*([^()\[\]]*?)\s*\[\s*([0-9a-z]+)\s*\]\s*\)").expect("regex")
});
static CODE_EXPR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^code:[A-Za-z0-9][A-Za-z0-9_-]{0,63}/[a-z][a-z0-9_]{0,63}$").expect("regex"));

pub fn is_code_expr(expr: &str) -> bool {
    CODE_EXPR.is_match(expr.trim())
}

/// What is profiled at the profile step (`ProfileTarget`).
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub expr: String,
    /// `level` | `rate` | `quantile`
    pub kind: &'static str,
    pub rate_window_ms: Option<i64>,
}

/// Why a target could not be made: `ProfileRefused`/`SourceError` (`Err(Ok(e))`) or a
/// `ValueError` of the expression parser (`Err(Err(e))`).
pub type TargetError = std::result::Result<SourceError, AppError>;

fn refused(msg: &str, hint: &str) -> TargetError {
    Ok(SourceError::new(msg, Some(hint)))
}

/// `profile_target`: counters as rates, rate windows widened to the profile step's
/// $__rate_interval, quantiles stay per-step quantiles.
pub fn profile_target(
    expr: &str,
    lookup: tn_charts::units::Lookup,
    resolution_ms: i64,
    step_ms: i64,
) -> std::result::Result<Target, TargetError> {
    let window = rate_interval_ms(step_ms, resolution_ms);
    let w = format_duration(window);
    let e = expr.trim().replace(RATE_INTERVAL, &w);
    let hist = |e: &str| looks_like_histogram(e).map_err(|x| Err(AppError::from(x)));
    if is_selector(&e) {
        let facts = METRIC.captures(&e).map(|m| lookup(&m[1]));
        let kind = facts.as_ref().and_then(|f| f.kind.as_deref());
        if hist(&e)? || kind == Some("histogram") {
            return Err(refused(
                "a histogram has no single operating range",
                "profile a quantile, histogram_quantile(0.99, sum by (le) (rate(x_bucket[$__rate_interval]))), or the \
                 request rate rate(x_count[...])",
            ));
        }
        if kind == Some("counter") {
            return Ok(Target {
                expr: format!("rate({e}[{w}])"),
                kind: "rate",
                rate_window_ms: Some(window),
            });
        }
        return Ok(Target {
            expr: e,
            kind: "level",
            rate_window_ms: None,
        });
    }
    if !raw_counters(&e, lookup).is_empty() {
        return Err(refused(
            "the expression uses a counter's running total, which only grows",
            "wrap the counter in rate(...[$__rate_interval]) and profile that",
        ));
    }
    if hist(&e)? {
        return Err(refused(
            "histogram buckets drawn as lines have no single operating range",
            "profile histogram_quantile(q, sum by (le) (rate(x_bucket[$__rate_interval])))",
        ));
    }
    let e = RATE_CALL
        .replace_all(&e, |m: &Captures| match parse_duration(&m[3]) {
            Ok(current) if current < window => format!("{}({}[{w}])", &m[1], &m[2]),
            _ => m[0].to_string(),
        })
        .into_owned();
    let windows: Vec<i64> = RATE_CALL
        .captures_iter(&e)
        .filter_map(|m| parse_duration(&m[3]).ok())
        .collect();
    let rate_window = windows.iter().copied().max();
    let quantile = analyze(&e).map_err(|x| Err(AppError::from(x)))?.quantile;
    let kind = if quantile.is_some() {
        "quantile"
    } else if !windows.is_empty() {
        "rate"
    } else {
        "level"
    };
    Ok(Target {
        expr: e,
        kind,
        rate_window_ms: if kind == "level" { None } else { rate_window },
    })
}

/// `es_profile_target`: the expression unchanged (the step is the profile step already).
pub fn es_profile_target(expr: &str) -> std::result::Result<Target, TargetError> {
    let form = EsQuery::parse(expr).map_err(Ok)?.form;
    let kind = match form {
        Form::Rate | Form::FieldRate | Form::Sum => "rate",
        Form::Stats => "level",
        Form::Percentile => "quantile",
        Form::InFlight => {
            return Err(refused(
                "in_flight reads every document: an operating profile's long time range is beyond its document cap",
                "profile an in-flight field (stats) or a PromQL in-flight gauge instead",
            ));
        }
        Form::Histogram | Form::Range => {
            return Err(refused(
                "a histogram has no single operating range",
                "profile a percentile aggregation instead, or compare distributions with query_distribution",
            ));
        }
    };
    Ok(Target {
        expr: expr.to_string(),
        kind,
        rate_window_ms: None,
    })
}

/// `ProfileService.target`: the profiled expression of what `expr` shows on `source`.
pub fn target(app: &App, source: &str, expr: &str) -> std::result::Result<Target, TargetError> {
    if is_code_expr(expr) {
        return Err(refused(
            &format!(
                "{} is a code output (fixed data): it has no operating profile",
                expr.trim()
            ),
            "profile the code's input expression instead",
        ));
    }
    let Some(src) = app.sources.get(source) else {
        return Err(refused(
            &format!("unknown source {}", crate::pyjson::repr_str(source)),
            "see source_list for names",
        ));
    };
    // the paired profile source, if it is live (else the source itself)
    let psrc = app
        .sources
        .spec(source)
        .and_then(|s| s.profile_source)
        .and_then(|p| app.sources.get(&p))
        .unwrap_or_else(|| src.clone());
    if src.query_language() == QueryLanguage::EsDsl {
        return es_profile_target(expr);
    }
    let lookup = |m: &str| catalog().facts(app, source, m);
    profile_target(expr, &lookup, psrc.resolution_ms(), PROFILE_STEP_MS)
}

/// The stored profile JSON of `(source, expr)` with `stale` set as `_load` sets it, else None.
pub fn load(app: &App, source: &str, expr: &str) -> Result<Option<Map<String, Value>>> {
    let data: Option<Option<String>> = app.global(|con| {
        Ok(con
            .query_row(
                "SELECT data FROM operating_profiles WHERE source = ?1 AND expr = ?2",
                [source, expr],
                |r| r.get(0),
            )
            .optional()?)
    })?;
    let Some(Some(text)) = data else {
        return Ok(None);
    };
    let Value::Object(mut p) = serde_json::from_str::<Value>(&text)? else {
        return Ok(None);
    };
    let computed = p.get("computed_at_ms").and_then(Value::as_i64).unwrap_or(0);
    let tz = app
        .sources
        .spec(source)
        .map_or_else(|| "UTC".to_string(), |s| s.timezone);
    let ptz = p.get("tz").and_then(Value::as_str).unwrap_or("UTC");
    let stale = app.now_ms() - computed >= PROFILE_TTL_MS || ptz != tz;
    p.insert("stale".into(), Value::Bool(stale));
    Ok(Some(p))
}

/// `ProfileService.cached`: the stored profile (maybe stale), never computing; None when there
/// is none yet or the expression cannot be profiled.
pub fn cached(app: &App, source: &str, expr: &str) -> Result<Option<Map<String, Value>>> {
    match target(app, source, expr) {
        Ok(t) => load(app, source, &t.expr),
        Err(Ok(_)) => Ok(None),
        Err(Err(e)) => Err(e),
    }
}

/// `card_payload.profile_card`: the profile in a few numbers.
pub fn profile_card(p: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    out.insert("available".into(), Value::Bool(true));
    for k in [
        "window_ms",
        "step_ms",
        "kind",
        "stale",
        "computed_at_ms",
        "series_total",
    ] {
        out.insert(k.into(), p.get(k).cloned().unwrap_or(Value::Null));
    }
    let mut range = p.get("pooled").and_then(Value::as_object).cloned().unwrap_or_default();
    range.shift_remove("n");
    out.insert("range".into(), Value::Object(range));
    out.insert("caveats".into(), p.get("caveats").cloned().unwrap_or(Value::Null));
    let seasonal = p
        .get("series")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|s| s.get("seasonal").filter(|v| !v.is_null()));
    if let Some(s) = seasonal {
        let mut m = Map::new();
        m.insert("period".into(), s.get("period").cloned().unwrap_or(Value::Null));
        m.insert("amplitude".into(), s.get("amplitude").cloned().unwrap_or(Value::Null));
        out.insert("seasonal".into(), Value::Object(m));
    }
    Value::Object(out)
}

/// `_profile_periods`: the seasonal periods of the cached profile, sorted.
pub fn periods(app: &App, source: &str, expr: &str) -> Result<Vec<String>> {
    let Some(p) = cached(app, source, expr)? else {
        return Ok(vec![]);
    };
    let mut out: Vec<String> = p
        .get("series")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| s.get("seasonal").and_then(|x| x.get("period")).and_then(Value::as_str))
        .map(String::from)
        .collect();
    out.sort();
    out.dedup();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tn_charts::name_facts::facts_from_name;

    fn t(expr: &str) -> std::result::Result<Target, TargetError> {
        profile_target(expr, &|m: &str| facts_from_name(m), 15_000, PROFILE_STEP_MS)
    }

    #[test]
    fn targets_as_python() {
        let lv = t("tn_demo_latency_seconds").unwrap();
        assert_eq!((lv.expr.as_str(), lv.kind), ("tn_demo_latency_seconds", "level"));
        let c = t("x_total").unwrap();
        assert_eq!(c.kind, "rate");
        assert_eq!(
            c.expr,
            format!("rate(x_total[{}])", format_duration(rate_interval_ms(HOUR_MS, 15_000)))
        );
        let r = t("rate(x_total[5m])").unwrap();
        assert_eq!(r.kind, "rate");
        assert!(r.expr.starts_with("rate(x_total["), "{}", r.expr);
        assert!(matches!(t("x_bucket"), Err(Ok(_))));
        assert!(matches!(t("sum(x_total)"), Err(Ok(_))));
        let q = t("histogram_quantile(0.9, sum by (le) (rate(x_bucket[5m])))").unwrap();
        assert_eq!(q.kind, "quantile");
    }

    #[test]
    fn code_exprs() {
        assert!(is_code_expr("code:inline/series"));
        assert!(!is_code_expr("up"));
    }
}
