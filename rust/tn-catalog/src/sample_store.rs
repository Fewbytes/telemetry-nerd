//! Latest sample-scan observation per metric (catalog.db), and the contradiction findings
//! already filed (workspace.db `catalog_findings`) (port of `catalog/sample_store.py`).

use std::collections::HashMap;

use indexmap::IndexMap;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::{Value, json};

use crate::Result;

#[derive(Clone, Debug, PartialEq)]
pub struct SampleObservation {
    pub window_ms: i64,
    pub step_ms: i64,
    pub series: i64,
    pub voting: i64,
    pub n: i64,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub negatives: i64,
    pub increases: i64,
    pub decreases: i64,
    pub resets: i64,
    pub small_decreases: i64,
    pub gauge_voters: i64,
    pub integral: bool,
    pub constant: bool,
    pub verdict: String,
    pub dataset: String,
    pub scanned_ms: i64,
}

const COLS: &str = "window_ms, step_ms, series, voting, n, min, max, negatives, increases, decreases, resets, \
    small_decreases, gauge_voters, integral, constant, verdict, dataset, scanned_ms";

pub fn put(con: &Connection, source: &str, metric: &str, o: &SampleObservation) -> Result<()> {
    con.execute(
        &format!(
            "INSERT OR REPLACE INTO catalog_samples (source, metric, {COLS}) VALUES (?, ?, {})",
            vec!["?"; 18].join(", ")
        ),
        params![
            source,
            metric,
            o.window_ms,
            o.step_ms,
            o.series,
            o.voting,
            o.n,
            o.min,
            o.max,
            o.negatives,
            o.increases,
            o.decreases,
            o.resets,
            o.small_decreases,
            o.gauge_voters,
            o.integral as i64,
            o.constant as i64,
            o.verdict,
            o.dataset,
            o.scanned_ms
        ],
    )?;
    Ok(())
}

pub fn get(con: &Connection, source: &str, metric: &str) -> Result<Option<SampleObservation>> {
    Ok(con
        .prepare_cached(&format!(
            "SELECT {COLS} FROM catalog_samples WHERE source = ? AND metric = ?"
        ))?
        .query_row(params![source, metric], |r| {
            Ok(SampleObservation {
                window_ms: r.get(0)?,
                step_ms: r.get(1)?,
                series: r.get(2)?,
                voting: r.get(3)?,
                n: r.get(4)?,
                min: r.get(5)?,
                max: r.get(6)?,
                negatives: r.get(7)?,
                increases: r.get(8)?,
                decreases: r.get(9)?,
                resets: r.get(10)?,
                small_decreases: r.get(11)?,
                gauge_voters: r.get(12)?,
                integral: r.get::<_, i64>(13)? != 0,
                constant: r.get::<_, i64>(14)? != 0,
                verdict: r.get(15)?,
                dataset: r.get(16)?,
                scanned_ms: r.get(17)?,
            })
        })
        .optional()?)
}

/// kind/id of the contradiction findings filed for each of `metrics`.
pub fn findings_for(con: &Connection, source: &str, metrics: &[String]) -> Result<IndexMap<String, Vec<Value>>> {
    let mut out: IndexMap<String, Vec<Value>> = metrics.iter().map(|m| (m.clone(), Vec::new())).collect();
    if metrics.is_empty() {
        return Ok(out);
    }
    let marks = vec!["?"; metrics.len()].join(",");
    let mut st = con.prepare(&format!(
        "SELECT metric, kind, finding_id FROM catalog_findings WHERE source = ? \
         AND metric IN ({marks}) ORDER BY kind"
    ))?;
    let args: Vec<&str> = std::iter::once(source)
        .chain(metrics.iter().map(String::as_str))
        .collect();
    let mut rows = st.query(params_from_iter(args))?;
    while let Some(r) = rows.next()? {
        let (m, kind, fid): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        if let Some(v) = out.get_mut(&m) {
            v.push(json!({"kind": kind, "id": fid}));
        }
    }
    Ok(out)
}

pub fn verdicts_for(con: &Connection, source: &str, metrics: &[String]) -> Result<HashMap<String, String>> {
    if metrics.is_empty() {
        return Ok(HashMap::new());
    }
    let marks = vec!["?"; metrics.len()].join(",");
    let mut st = con.prepare(&format!(
        "SELECT metric, verdict FROM catalog_samples WHERE source = ? AND metric IN ({marks})"
    ))?;
    let args: Vec<&str> = std::iter::once(source)
        .chain(metrics.iter().map(String::as_str))
        .collect();
    Ok(st
        .query_map(params_from_iter(args), |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn finding(con: &Connection, source: &str, metric: &str, kind: &str) -> Result<Option<String>> {
    Ok(con
        .prepare_cached("SELECT finding_id FROM catalog_findings WHERE source = ? AND metric = ? AND kind = ?")?
        .query_row(params![source, metric, kind], |r| r.get(0))
        .optional()?)
}

pub fn set_finding(con: &Connection, source: &str, metric: &str, kind: &str, finding_id: &str) -> Result<()> {
    con.execute(
        "INSERT OR REPLACE INTO catalog_findings VALUES (?, ?, ?, ?)",
        params![source, metric, kind, finding_id],
    )?;
    Ok(())
}
