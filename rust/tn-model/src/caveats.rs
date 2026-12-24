//! Structured caveats that know where they apply (port of `model/caveats.py`, spec 2026-10-02
//! §4). `Caveat::to_json` is pydantic's `model_dump()` (key order code, severity, message, where,
//! source).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::{Map, Value, json};

use crate::bucket_state::{Flag, LONG_GAP_MS, REJOIN_INTERVALS, State, StateRow};
use crate::series::FailedSpan;
use crate::time::{format_duration, iso, round_half_even};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Severity {
    Info,
    Warn,
    BlocksClaim,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warn => "warn",
            Severity::BlocksClaim => "blocks_claim",
        }
    }

    pub fn parse(s: &str) -> Option<Severity> {
        Some(match s {
            "info" => Severity::Info,
            "warn" => Severity::Warn,
            "blocks_claim" => Severity::BlocksClaim,
            _ => return None,
        })
    }
}

/// Where a caveat applies: real-time spans `[start, end]` in ms (`None`: everywhere) and series
/// ids (`None`: all series).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Where {
    pub spans: Option<Vec<(i64, i64)>>,
    pub series: Option<Vec<String>>,
}

impl Where {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert(
            "spans".into(),
            match &self.spans {
                None => Value::Null,
                Some(v) => Value::Array(v.iter().map(|(a, b)| json!([a, b])).collect()),
            },
        );
        m.insert(
            "series".into(),
            match &self.series {
                None => Value::Null,
                Some(v) => Value::Array(v.iter().map(|s| Value::String(s.clone())).collect()),
            },
        );
        Value::Object(m)
    }

    pub fn from_json(v: &Value) -> Option<Where> {
        let o = v.as_object()?;
        let spans = match o.get("spans") {
            None | Some(Value::Null) => None,
            Some(Value::Array(a)) => Some(
                a.iter()
                    .map(|p| Some((p.get(0)?.as_i64()?, p.get(1)?.as_i64()?)))
                    .collect::<Option<Vec<_>>>()?,
            ),
            _ => return None,
        };
        let series = match o.get("series") {
            None | Some(Value::Null) => None,
            Some(Value::Array(a)) => Some(
                a.iter()
                    .map(|s| s.as_str().map(String::from))
                    .collect::<Option<Vec<_>>>()?,
            ),
            _ => return None,
        };
        Some(Where { spans, series })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caveat {
    pub code: String,
    pub severity: Severity,
    pub message: String,
    /// `None`: the whole panel
    pub where_: Option<Where>,
    pub source: String,
}

impl Caveat {
    /// A `warn` caveat (the model's default severity).
    pub fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        where_: Option<Where>,
        source: impl Into<String>,
    ) -> Self {
        Caveat {
            code: code.into(),
            severity: Severity::Warn,
            message: message.into(),
            where_,
            source: source.into(),
        }
    }

    pub fn with_severity(mut self, severity: Severity) -> Self {
        self.severity = severity;
        self
    }

    /// `model_dump()`.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("code".into(), Value::String(self.code.clone()));
        m.insert(
            "severity".into(),
            Value::String(self.severity.as_str().into()),
        );
        m.insert("message".into(), Value::String(self.message.clone()));
        m.insert(
            "where".into(),
            self.where_.as_ref().map_or(Value::Null, Where::to_json),
        );
        m.insert("source".into(), Value::String(self.source.clone()));
        Value::Object(m)
    }

    pub fn from_json(v: &Value) -> Option<Caveat> {
        let o = v.as_object()?;
        Some(Caveat {
            code: o.get("code")?.as_str()?.into(),
            severity: match o.get("severity") {
                None => Severity::Warn,
                Some(s) => Severity::parse(s.as_str()?)?,
            },
            message: o.get("message")?.as_str()?.into(),
            where_: match o.get("where") {
                None | Some(Value::Null) => None,
                Some(w) => Some(Where::from_json(w)?),
            },
            source: o.get("source")?.as_str()?.into(),
        })
    }
}

/// Contiguous bucket ends -> time spans; a bucket ending at t covers (t - step, t].
pub fn runs(ts: &[i64], step_ms: i64) -> Vec<(i64, i64)> {
    let mut sorted = ts.to_vec();
    sorted.sort();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for t in sorted {
        match out.last_mut() {
            Some(last) if t - last.1 == step_ms => last.1 = t,
            _ => out.push((t - step_ms, t)),
        }
    }
    out
}

pub const NO_REASON: &str = "source could not tell";
pub const MAX_WHERE_SERIES: usize = 50;

/// Reasons of the failed fetches that touch these buckets (a <= t < b + step); sorted, unique.
pub fn failure_reasons(failed: &[FailedSpan], ts: &[i64], step_ms: i64) -> Vec<String> {
    let mut ordered = ts.to_vec();
    ordered.sort();
    let mut out: BTreeSet<String> = BTreeSet::new();
    for f in failed {
        let i = ordered.partition_point(|&t| t < f.start_ms);
        if i < ordered.len() && ordered[i] < f.end_ms + step_ms {
            out.insert(f.reason.clone());
        }
    }
    out.into_iter().collect()
}

/// `{k="v", ...}` with the labels sorted by name.
pub fn series_name(labels: &BTreeMap<String, String>) -> String {
    let parts: Vec<String> = labels.iter().map(|(k, v)| format!("{k}=\"{v}\"")).collect();
    format!("{{{}}}", parts.join(", "))
}

pub const SUBQUERY_FILLS_GAPS: &str = "subquery_fills_gaps";
pub const CADENCE_OR_LOSS: &str = "cadence_or_loss";
pub const CADENCE_REASON: &str = "0-sample buckets at a regular spacing: a series interval a little slower than the query step, or a scrape lost at that spacing; counts cannot tell";
pub const UNOBSERVABLE_MESSAGE: &str =
    "Coverage unknown: this expression's sample counts cannot be observed (subquery fills gaps).";
pub const LEFT_AND_REJOINED: &str = "left_and_rejoined";
pub const SPIKE_MESSAGE: &str = "value right after a gap is computed from the sample before the gap (VictoriaMetrics): increase/delta include the whole gap's change, idelta returns the raw sample; not a real spike.";
pub const INTERVAL_RATIO: f64 = 1.5;

/// `REJOIN_WHY`.
pub fn rejoin_why() -> String {
    format!(
        "samples on both sides, and longer than the source's lookback ({}) and {REJOIN_INTERVALS} of its series intervals, so more than a few lost scrapes. Cause undetermined: a restart with the same labels, a flapping target or a scrape outage",
        format_duration(LONG_GAP_MS)
    )
}

/// `X left and rejoined: no samples for d (T0–T1); why`.
pub fn rejoin_text(name: &str, spans: &[(i64, i64)]) -> String {
    let when: Vec<String> = spans
        .iter()
        .map(|(a, b)| {
            format!(
                "{} ({}\u{2013}{})",
                format_duration(b - a),
                iso(*a),
                iso(*b)
            )
        })
        .collect();
    format!(
        "{name} left and rejoined: no samples for {}; {}",
        when.join(", "),
        rejoin_why()
    )
}

fn total(spans: &[(i64, i64)]) -> String {
    format_duration(spans.iter().map(|(a, b)| b - a).sum())
}

fn has(r: &StateRow, f: u16) -> bool {
    r.flags & f != 0
}

fn is(r: &StateRow, s: State) -> bool {
    r.state == s.code()
}

/// Polars `median()` of integer timestamps (as Float64).
fn median_ts(mut v: Vec<i64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort();
    let fi = (v.len() - 1) as f64 * 0.5;
    let i = fi as usize;
    if i + 1 >= v.len() || fi == i as f64 {
        return Some(v[i] as f64);
    }
    let (lo, hi) = (v[i] as f64, v[i + 1] as f64);
    Some(if lo == hi {
        lo
    } else {
        (fi - i as f64) * (hi - lo) + lo
    })
}

/// Polars `median()` of floats (NaN sorted last).
fn median_f(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| match (a.is_nan(), b.is_nan()) {
        (true, true) => std::cmp::Ordering::Equal,
        (true, false) => std::cmp::Ordering::Greater,
        (false, true) => std::cmp::Ordering::Less,
        _ => a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal),
    });
    let fi = (v.len() - 1) as f64 * 0.5;
    let i = fi as usize;
    if i + 1 >= v.len() || fi == i as f64 {
        return Some(v[i]);
    }
    let (lo, hi) = (v[i], v[i + 1]);
    Some(if lo == hi {
        lo
    } else {
        (fi - i as f64) * (hi - lo) + lo
    })
}

/// series id -> its own sample interval (whole seconds) for series scraped at a rate other than
/// the source's configured one, sorted by series id.
pub fn differing_intervals(
    states: &[StateRow],
    step_ms: i64,
    resolution_ms: i64,
) -> Vec<(String, i64)> {
    if states.is_empty() || resolution_ms <= 0 || step_ms < resolution_ms {
        return Vec::new();
    }
    let sampled: HashSet<&str> = states
        .iter()
        .filter(|r| r.observed > 0.0)
        .map(|r| r.series_id.as_str())
        .collect();
    let filled: HashSet<&str> = states
        .iter()
        .filter(|r| has(r, Flag::SOURCE_FILLED))
        .map(|r| r.series_id.as_str())
        .collect();
    let mut per: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for r in states {
        let sid = r.series_id.as_str();
        if (is(r, State::Ok) || is(r, State::Partial))
            && sampled.contains(sid)
            && !filled.contains(sid)
        {
            per.entry(sid).or_default().push(r.expected);
        }
    }
    let mut out = Vec::new();
    for (sid, v) in per {
        let expected = median_f(v).unwrap_or(f64::NAN);
        let ratio = step_ms as f64 / expected / resolution_ms as f64;
        if ratio >= INTERVAL_RATIO || ratio <= 1.0 / INTERVAL_RATIO {
            out.push((
                sid.to_string(),
                (round_half_even(step_ms as f64 / expected / 1000.0) as i64).max(1),
            ));
        }
    }
    out
}

/// One dataset-level info caveat for series sampled at a rate other than the configured one.
pub fn interval_caveats(
    states: &[StateRow],
    names: &HashMap<String, String>,
    step_ms: i64,
    resolution_ms: i64,
) -> Vec<Caveat> {
    let diff = differing_intervals(states, step_ms, resolution_ms);
    if diff.is_empty() {
        return Vec::new();
    }
    let mut groups: BTreeMap<i64, Vec<&str>> = BTreeMap::new();
    for (sid, secs) in &diff {
        groups.entry(*secs).or_default().push(sid);
    }
    let step_s = (round_half_even(step_ms as f64 / 1000.0) as i64).max(1);
    let parts: Vec<String> = groups
        .iter()
        .map(|(secs, ids)| {
            let who: Vec<&str> = ids
                .iter()
                .map(|sid| names.get(*sid).map_or(*sid, String::as_str))
                .collect();
            format!(
                "{}: sampled {} every {secs}s",
                who.join(", "),
                if *secs == step_s { "at least" } else { "about" }
            )
        })
        .collect();
    let message = format!(
        "{} (source configured {}); coverage is judged against each series' own rate, so loss lasting most of the window cannot show.",
        parts.join("; "),
        format_duration(resolution_ms)
    );
    vec![
        Caveat::new(
            "interval_differs",
            message,
            Some(Where {
                spans: None,
                series: Some(diff.into_iter().map(|(s, _)| s).collect()),
            }),
            "bucket_state",
        )
        .with_severity(Severity::Info),
    ]
}

/// Time per sample over ok/partial buckets.
fn every(step_ms: i64, rows: &[&StateRow]) -> String {
    let seen: Vec<&&StateRow> = rows
        .iter()
        .filter(|r| is(r, State::Ok) || is(r, State::Partial))
        .collect();
    let samples = seq_sum(seen.iter().map(|r| r.observed));
    if samples != 0.0 {
        let v = (seen.len() as i64 * step_ms) as f64 / samples / 1000.0;
        format!("{}s", (round_half_even(v) as i64).max(1))
    } else {
        "?".into()
    }
}

/// `Series.sum()` of a short column: sequential below polars' pairwise block size (and the
/// values summed here are whole sample counts, where order does not matter).
fn seq_sum<I: IntoIterator<Item = f64>>(xs: I) -> f64 {
    xs.into_iter().fold(0.0, |a, b| a + b)
}

/// Caveats of a bucket_state frame (`compute`, `coarsen` or `supplied` rows).
pub fn from_bucket_state(
    states: &[StateRow],
    names: &HashMap<String, String>,
    step_ms: i64,
    failed: &[FailedSpan],
) -> Vec<Caveat> {
    if states.is_empty() {
        return Vec::new();
    }
    let mut out = untrusted(states, step_ms, failed);
    // df.sort("ts_ms", maintain_order=True).group_by("series_id", maintain_order=True)
    let mut order: Vec<&StateRow> = states.iter().collect();
    order.sort_by_key(|r| r.ts_ms);
    let mut groups: Vec<(&str, Vec<&StateRow>)> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    for r in order {
        let k = *at.entry(r.series_id.as_str()).or_insert_with(|| {
            groups.push((r.series_id.as_str(), Vec::new()));
            groups.len() - 1
        });
        groups[k].1.push(r);
    }
    for (sid, g) in groups {
        let name = names.get(sid).map_or(sid, String::as_str);
        let ts_where = |f: &dyn Fn(&StateRow) -> bool| {
            g.iter()
                .filter(|r| f(r))
                .map(|r| r.ts_ms)
                .collect::<Vec<i64>>()
        };
        let empty_ts = ts_where(&|r| is(r, State::Empty));
        let partial_ts = ts_where(&|r| is(r, State::Partial));
        let (empty, partial) = (runs(&empty_ts, step_ms), runs(&partial_ts, step_ms));
        let trouble = || {
            let mut all = empty_ts.clone();
            all.extend(&partial_ts);
            runs(&all, step_ms)
        };
        if (!empty.is_empty() || !partial.is_empty()) && g.iter().any(|r| has(r, Flag::SUPPLIED)) {
            let n = seq_sum(g.iter().map(|r| r.observed)) as i64;
            let slots = seq_sum(g.iter().map(|r| r.expected)) as i64;
            out.push(Caveat::new(
                "missing_data",
                format!(
                    "{name}: no value supplied at {} of {slots} steps (n={n}, missing={}).",
                    slots - n,
                    slots - n
                ),
                Some(Where {
                    spans: Some(trouble()),
                    series: Some(vec![sid.to_string()]),
                }),
                "supplied",
            ));
        } else if !empty.is_empty() || !partial.is_empty() {
            let mut parts = Vec::new();
            if !empty.is_empty() {
                parts.push(format!("no samples for {}", total(&empty)));
            }
            if !partial.is_empty() {
                parts.push(format!(
                    "fewer samples than expected for {}",
                    total(&partial)
                ));
            }
            let cadence = ts_where(&|r| is(r, State::Partial) && has(r, Flag::CADENCE));
            if !cadence.is_empty() {
                let spans = runs(&cadence, step_ms);
                parts.push(format!(
                    "{} of it {CADENCE_OR_LOSS} ({CADENCE_REASON})",
                    total(&spans)
                ));
            }
            out.push(Caveat::new(
                "missing_data",
                format!("{name}: {}.", parts.join(", ")),
                Some(Where {
                    spans: Some(trouble()),
                    series: Some(vec![sid.to_string()]),
                }),
                "bucket_state",
            ));
        }
        let spike = runs(
            &ts_where(&|r| !is(r, State::Unknown) && has(r, Flag::POST_GAP)),
            step_ms,
        );
        if !spike.is_empty() {
            out.push(Caveat::new(
                "post_gap_spike",
                format!("{name}: {SPIKE_MESSAGE}"),
                Some(Where {
                    spans: Some(spike),
                    series: Some(vec![sid.to_string()]),
                }),
                "bucket_state",
            ));
        }
        let rejoin = runs(&ts_where(&|r| has(r, Flag::LEFT_AND_REJOINED)), step_ms);
        if !rejoin.is_empty() {
            out.push(Caveat::new(
                LEFT_AND_REJOINED,
                format!("{}.", rejoin_text(name, &rejoin)),
                Some(Where {
                    spans: Some(rejoin),
                    series: Some(vec![sid.to_string()]),
                }),
                "bucket_state",
            ));
        }
        if g.iter().any(|r| has(r, Flag::INTERVAL_CHANGE)) {
            out.push(interval_change_caveat(sid, name, &g, step_ms));
        }
        let absent = runs(&ts_where(&|r| is(r, State::Absent)), step_ms);
        if !absent.is_empty() {
            out.push(
                Caveat::new(
                    "absent_part",
                    format!(
                        "{name}: first seen {} after the window starts (membership change is normal lifecycle, not a fault; n moves).",
                        total(&absent)
                    ),
                    Some(Where { spans: Some(absent), series: Some(vec![sid.to_string()]) }),
                    "bucket_state",
                )
                .with_severity(Severity::Info),
            );
        }
    }
    out
}

/// One `untrusted_data` caveat per set of series that share their unknown spans.
fn untrusted(df: &[StateRow], step_ms: i64, failed: &[FailedSpan]) -> Vec<Caveat> {
    let unknown: Vec<&StateRow> = df.iter().filter(|r| is(r, State::Unknown)).collect();
    if unknown.is_empty() {
        return Vec::new();
    }
    let n_series = df
        .iter()
        .map(|r| r.series_id.as_str())
        .collect::<HashSet<_>>()
        .len();
    let mut by_sid: BTreeMap<&str, Vec<&StateRow>> = BTreeMap::new();
    for r in &unknown {
        by_sid.entry(r.series_id.as_str()).or_default().push(r);
    }
    type Spans = Vec<(i64, i64)>;
    let mut groups: Vec<(Spans, Vec<&str>)> = Vec::new();
    for (sid, rows) in &by_sid {
        let ts: Vec<i64> = rows.iter().map(|r| r.ts_ms).collect();
        let spans = runs(&ts, step_ms);
        match groups.iter_mut().find(|(s, _)| *s == spans) {
            Some((_, sids)) => sids.push(sid),
            None => groups.push((spans, vec![sid])),
        }
    }
    let mut out = Vec::new();
    for (spans, sids) in groups {
        let rows: Vec<&&StateRow> = sids.iter().flat_map(|s| by_sid[s].iter()).collect();
        let ts: Vec<i64> = rows
            .iter()
            .map(|r| r.ts_ms)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut reasons = failure_reasons(failed, &ts, step_ms);
        if rows.iter().any(|r| has(r, Flag::CADENCE)) {
            reasons.push(CADENCE_REASON.into());
        }
        let shown = if reasons.is_empty() {
            NO_REASON.to_string()
        } else {
            reasons.join("; ")
        };
        let mut message = format!("Data unknown for {} ({shown}).", total(&spans));
        if rows.iter().any(|r| has(r, Flag::SOURCE_FILLED)) {
            message = UNOBSERVABLE_MESSAGE.into();
            if !reasons.is_empty() {
                message += &format!(" Also failed fetches ({}).", reasons.join("; "));
            }
        }
        if sids.len() > MAX_WHERE_SERIES && sids.len() != n_series {
            message += &format!(
                " Affects {} series (the first {MAX_WHERE_SERIES} are named).",
                sids.len()
            );
        }
        let series = if sids.len() == n_series {
            None
        } else {
            Some(
                sids.iter()
                    .take(MAX_WHERE_SERIES)
                    .map(|s| s.to_string())
                    .collect(),
            )
        };
        out.push(Caveat::new(
            "untrusted_data",
            message,
            Some(Where {
                spans: Some(spans),
                series,
            }),
            "bucket_state",
        ));
    }
    out
}

fn interval_change_caveat(sid: &str, name: &str, g: &[&StateRow], step_ms: i64) -> Caveat {
    let changed: Vec<&StateRow> = g
        .iter()
        .filter(|r| has(r, Flag::INTERVAL_CHANGE))
        .copied()
        .collect();
    let other: Vec<&StateRow> = g
        .iter()
        .filter(|r| !has(r, Flag::INTERVAL_CHANGE))
        .copied()
        .collect();
    let spans = runs(
        &changed.iter().map(|r| r.ts_ms).collect::<Vec<_>>(),
        step_ms,
    );
    let other_at = median_ts(
        other
            .iter()
            .filter(|r| r.observed > 0.0)
            .map(|r| r.ts_ms)
            .collect(),
    );
    let changed_at = median_ts(changed.iter().map(|r| r.ts_ms).collect());
    let early = matches!((other_at, changed_at), (Some(o), Some(c)) if c < o);
    let f0 = g.iter().filter(|r| r.observed > 0.0).map(|r| r.ts_ms).min();
    fn drop_f0<'a>(p: &[&'a StateRow], f0: Option<i64>) -> Vec<&'a StateRow> {
        match f0 {
            None => Vec::new(),
            Some(f) => p.iter().filter(|r| r.ts_ms != f).copied().collect(),
        }
    }
    let (pa, pb) = if early {
        (&changed, &other)
    } else {
        (&other, &changed)
    };
    let around = if early {
        spans[spans.len() - 1].1
    } else {
        spans[0].0
    };
    let a = every(step_ms, &drop_f0(pa, f0));
    let b = every(step_ms, &drop_f0(pb, f0));
    Caveat::new(
        "interval_change",
        format!(
            "{name}: sample rate changed within the window (about every {a} \u{2192} {b} around {}); buckets at the other rate may read ok or partial.",
            iso(around)
        ),
        Some(Where { spans: Some(spans), series: Some(vec![sid.to_string()]) }),
        "bucket_state",
    )
    .with_severity(Severity::Info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_and_names() {
        assert_eq!(runs(&[180, 60, 120, 300], 60), vec![(0, 180), (240, 300)]);
        let l: BTreeMap<String, String> =
            [("b".into(), "2".into()), ("a".into(), "1".into())].into();
        assert_eq!(series_name(&l), r#"{a="1", b="2"}"#);
        assert!(rejoin_why().contains("(5m) and 5 of its"));
    }
}
