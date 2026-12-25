//! Does a claim window have the data to support a claim? (port of `core/coverage_check.py`, spec
//! 2026-10-02 §4.4)
//!
//! Coverage is judged per series, over the evidence series the claim is about (those its
//! `scope.selector` names, `claim_scope::claim_series`), never pooled. One series: the whole
//! claim window counts. Several series: each is judged over its own span inside the window; a
//! member is *without data* when it is silent, low or untrusted, and the claim is blocked only
//! when more than `MAX_WITHOUT_DATA` of the members alive in the window are without data, or none
//! has a sample. See the Python module docstring for the full rules.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::bucket_state::{Flag, LONG_GAP_MS, State, StateRow};
use crate::caveats::{
    CADENCE_OR_LOSS, CADENCE_REASON, Caveat, LEFT_AND_REJOINED, MAX_WHERE_SERIES, Severity, UNOBSERVABLE_MESSAGE,
    Where, median_f, rejoin_text, runs, series_name, total,
};
use crate::claim_scope::{EvidenceLabels, Matcher, claim_series};
use crate::time::{iso, round_half_even};

/// share of expected samples under which a series cannot support a claim
pub const BLOCK_BELOW: f64 = 0.5;
/// share of a claim's series without data above which it is blocked
pub const MAX_WITHOUT_DATA: f64 = 0.5;
/// series named per list in a message (where.series keeps MAX_WHERE_SERIES)
pub const MAX_NAMED: usize = 10;
/// labels that name a member of a fleet, preferred when hinting at a membership check
pub const IDENTITY_LABELS: [&str; 5] = ["pod", "instance", "host", "container", "node"];
/// no series has the claimed labels: blocks
pub const SCOPE_MISMATCH: &str = "scope_mismatch";
/// this evidence is another metric: a caller may skip it
pub const METRIC_MISMATCH: &str = "metric_mismatch";
/// no label matcher of the selector applies here
pub const LABELS_UNCHECKED: &str = "labels_unchecked";
/// scope.selector unreadable: every series judged
pub const SCOPE_UNDETERMINED: &str = "scope_undetermined";

const OK: u8 = State::Ok as u8;
const PARTIAL: u8 = State::Partial as u8;
const ABSENT: u8 = State::Absent as u8;
const UNKNOWN: u8 = State::Unknown as u8;

/// Python `f"{x:.0%}"`.
fn pct(x: f64) -> String {
    format!("{}%", round_half_even(x * 100.0) as i64)
}

fn validator(code: &str, severity: Severity, where_: Where, message: String) -> Caveat {
    Caveat {
        code: code.into(),
        severity,
        message,
        where_: Some(where_),
        source: "validator".into(),
    }
}

/// Caveats on the claim window (start, end] from a dataset's bucket_state rows. `labels`: series
/// id -> labels (`None`: every series in `states`, unlabelled); `selector`: the claim's
/// scope.selector; `metric`: the dataset's metric name when its expression has one; `pinned`:
/// label matchers the dataset's own expression fixes (`claim_scope::pinned_matchers`).
#[allow(clippy::too_many_arguments)]
pub fn claim_coverage(
    states: &[StateRow],
    start_ms: i64,
    end_ms: i64,
    step_ms: i64,
    labels: Option<&EvidenceLabels>,
    selector: Option<&str>,
    metric: Option<&str>,
    pinned: &[Matcher],
) -> Vec<Caveat> {
    let default_labels: EvidenceLabels;
    let labels = match labels {
        Some(l) => l,
        None => {
            default_labels = states.iter().map(|r| (r.series_id.clone(), BTreeMap::new())).collect();
            &default_labels
        }
    };
    let scope = claim_series(selector, labels, metric, pinned);
    let window = || Where {
        spans: Some(vec![(start_ms, end_ms)]),
        series: None,
    };
    if let Some(mismatch) = &scope.mismatch {
        let code = if scope.mismatch_kind.as_deref() == Some("metric") {
            METRIC_MISMATCH
        } else {
            SCOPE_MISMATCH
        };
        return vec![validator(
            code,
            Severity::BlocksClaim,
            window(),
            format!("The claim names series this evidence does not contain: {mismatch}."),
        )];
    }
    let mut out = Vec::new();
    if !scope.notes.is_empty() {
        let severity = if scope.notes.iter().any(|(lv, _)| lv == "warn") {
            Severity::Warn
        } else {
            Severity::Info
        };
        let code = if scope.undetermined {
            SCOPE_UNDETERMINED
        } else {
            "claim_scope"
        };
        let texts: Vec<&str> = scope.notes.iter().map(|(_, t)| t.as_str()).collect();
        out.push(validator(code, severity, window(), format!("{}.", texts.join("; "))));
    }
    if scope.labels_unchecked {
        out.push(validator(
            LABELS_UNCHECKED,
            Severity::Warn,
            window(),
            "None of scope.selector's label matchers applies to this evidence's series, so it \
             does not check the claimed series."
                .into(),
        ));
    }
    let wanted: BTreeSet<&str> = scope.ids.iter().map(String::as_str).collect();
    let df: Vec<&StateRow> = states
        .iter()
        .filter(|r| wanted.contains(r.series_id.as_str()))
        .collect();
    let mut result = verdict(&df, &scope.ids, labels, start_ms, end_ms, step_ms, selector);
    result.extend(out);
    result.extend(post_gap(&df, &scope.ids, labels, start_ms, end_ms, step_ms));
    result
}

/// A bucket ending at t covers (t - step, t]; it counts when that overlaps the claim window.
fn in_window(r: &StateRow, start_ms: i64, end_ms: i64, step_ms: i64) -> bool {
    r.ts_ms > start_ms && r.ts_ms - step_ms < end_ms
}

/// Values right after a gap that the source computed from before the gap (not real spikes).
fn post_gap(
    df: &[&StateRow],
    ids: &[String],
    labels: &EvidenceLabels,
    start_ms: i64,
    end_ms: i64,
    step_ms: i64,
) -> Vec<Caveat> {
    let hit: Vec<&&StateRow> = df
        .iter()
        .filter(|r| in_window(r, start_ms, end_ms, step_ms) && r.state != UNKNOWN && r.flags & Flag::POST_GAP != 0)
        .collect();
    if hit.is_empty() {
        return vec![];
    }
    let ts: Vec<i64> = hit
        .iter()
        .map(|r| r.ts_ms)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let spans = runs(&ts, step_ms);
    let sids: Vec<String> = hit
        .iter()
        .map(|r| r.series_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let one = ids.len() == 1;
    let on = if one {
        String::new()
    } else {
        format!(" on {}", names(&sids, &namer(ids, labels)))
    };
    let message = format!(
        "Values right after a gap ({} in the claim window{on}) are computed from the sample \
         before the gap, not real spikes; do not cite them as one.",
        total(&spans)
    );
    let series = if one {
        None
    } else {
        Some(sids.into_iter().take(MAX_WHERE_SERIES).collect())
    };
    vec![validator(
        "post_gap_spike",
        Severity::Warn,
        Where {
            spans: Some(spans),
            series,
        },
        message,
    )]
}

/// One series' verdict over the claim window.
#[derive(Clone, Debug, Default)]
struct Member {
    sid: String,
    /// Σobserved / Σexpected over the judged buckets that are not unknown
    share: f64,
    /// an unknown bucket anywhere in the window
    unknown: bool,
    /// judged CADENCE buckets (OK or a lost scrape: counted as missing)
    cadence: i64,
    /// some judged bucket short of expected
    partial: bool,
    /// has a judged bucket (several-series claims: inside its own span)
    alive: bool,
    /// has a sample in the window
    sampled: bool,
    /// first sample, after >= LONG_GAP_MS of window without
    first_after: Option<i64>,
    /// last sample, >= LONG_GAP_MS before the data's end
    last_before: Option<i64>,
    /// silences bucket_state flagged LEFT_AND_REJOINED touching the window
    rejoins: Vec<(i64, i64)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lacking {
    Silent,
    Low,
    Untrusted,
}

impl Member {
    fn lacking(&self) -> Option<Lacking> {
        if self.unknown {
            return Some(Lacking::Untrusted);
        }
        if !self.sampled {
            return Some(Lacking::Silent);
        }
        (self.share < BLOCK_BELOW).then_some(Lacking::Low)
    }
}

/// A row of one series with its CADENCE reading (`_cad`) and the expected count it is judged by.
struct Judged<'a> {
    row: &'a StateRow,
    cad: bool,
    expected: f64,
}

/// `g`: one series' buckets over the whole dataset, in ts order. `own_span`: judge only over its
/// own span (several-series claims), else the whole window.
fn judge(g: &[&StateRow], start_ms: i64, end_ms: i64, step_ms: i64, own_span: bool) -> Member {
    let mut m = Member {
        sid: g[0].series_id.clone(),
        ..Default::default()
    };
    let typical: Vec<f64> = g
        .iter()
        .filter(|r| r.state == OK || r.state == PARTIAL)
        .map(|r| r.expected)
        .collect();
    // `typical.median() or 1.0`: None and 0.0 both fall back
    let fill = match median_f(typical) {
        Some(x) if x != 0.0 => x,
        _ => 1.0,
    };
    let rows: Vec<Judged> = g
        .iter()
        .map(|r| {
            let cad = r.state == UNKNOWN && r.flags & Flag::CADENCE != 0;
            Judged {
                row: r,
                cad,
                expected: if cad { fill } else { r.expected },
            }
        })
        .collect();
    let mut w: Vec<&Judged> = rows
        .iter()
        .filter(|j| in_window(j.row, start_ms, end_ms, step_ms))
        .collect();
    let unknown_ts: Vec<i64> = w
        .iter()
        .filter(|j| j.row.state == UNKNOWN && !j.cad)
        .map(|j| j.row.ts_ms)
        .collect();
    m.unknown = !unknown_ts.is_empty();
    let seen: Vec<i64> = g.iter().filter(|r| r.observed > 0.0).map(|r| r.ts_ms).collect();
    if !seen.is_empty() && !w.is_empty() {
        let first = *seen.iter().min().expect("seen");
        let last = *seen.iter().max().expect("seen");
        let w_lo = w.iter().map(|j| j.row.ts_ms).min().expect("w");
        let w_hi = w.iter().map(|j| j.row.ts_ms).max().expect("w");
        let g_hi = g.iter().map(|r| r.ts_ms).max().expect("g");
        let lead = w_lo < first && (first > w_hi || first - w_lo >= LONG_GAP_MS);
        if lead && !unknown_ts.iter().any(|&t| t < first) {
            m.first_after = Some(first);
        }
        let trail = last < w_hi && g_hi - last >= LONG_GAP_MS;
        if trail && !unknown_ts.iter().any(|&t| t > last) {
            m.last_before = Some(last);
        }
        if own_span {
            // short silence at either edge is lost scrapes: it stays in the span, as missing
            let lo = if m.first_after.is_some() { first } else { w_lo };
            let hi = if m.last_before.is_some() { last } else { w_hi };
            w.retain(|j| lo <= j.row.ts_ms && j.row.ts_ms <= hi);
        }
        let flagged: Vec<i64> = g
            .iter()
            .filter(|r| r.flags & Flag::LEFT_AND_REJOINED != 0)
            .map(|r| r.ts_ms)
            .collect();
        m.rejoins = runs(&flagged, step_ms)
            .into_iter()
            .filter(|&(a, b)| b > start_ms && a < end_ms)
            .collect();
    } else if own_span {
        w.retain(|j| j.row.state != ABSENT); // never sampled: all of it is silent
    }
    m.alive = !w.is_empty() || m.unknown;
    m.sampled = w.iter().any(|j| j.row.observed > 0.0);
    let known: Vec<&&Judged> = w.iter().filter(|j| j.row.state != UNKNOWN || j.cad).collect();
    m.cadence = known.iter().filter(|j| j.cad).count() as i64;
    let exp: f64 = known.iter().map(|j| j.expected).sum();
    let obs: f64 = known.iter().map(|j| j.row.observed).sum();
    m.share = if exp != 0.0 {
        let x = obs / exp;
        if x < 1.0 { x } else { 1.0 } // Python min(1.0, x)
    } else {
        0.0
    };
    m.partial = known.iter().any(|j| j.row.state != OK);
    m
}

fn label_of<'a>(labels: &'a EvidenceLabels, sid: &str, k: &str) -> Option<&'a String> {
    labels.get(sid).and_then(|l| l.get(k))
}

/// Series -> a short name: only the labels that differ among the claim's series.
fn namer<'a>(ids: &[String], labels: &'a EvidenceLabels) -> impl Fn(&str) -> String + 'a {
    let keys: BTreeSet<&String> = ids
        .iter()
        .filter_map(|s| labels.get(s))
        .flat_map(|l| l.keys())
        .collect();
    let varying: BTreeSet<String> = keys
        .into_iter()
        .filter(|k| {
            ids.iter()
                .map(|s| label_of(labels, s, k))
                .collect::<BTreeSet<_>>()
                .len()
                > 1
        })
        .cloned()
        .collect();
    move |sid: &str| match labels.get(sid) {
        Some(lb) if !lb.is_empty() => {
            let sub: BTreeMap<String, String> = lb
                .iter()
                .filter(|(k, _)| varying.contains(*k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            series_name(if sub.is_empty() { lb } else { &sub })
        }
        _ => sid.to_string(),
    }
}

/// The label that names the claim's members: a known identity label (pod, instance, ...) first,
/// else the one with the most distinct values. For one series, a known one it carries.
fn identity(ids: &[String], labels: &EvidenceLabels) -> Option<String> {
    let keys: BTreeSet<&String> = ids
        .iter()
        .filter_map(|s| labels.get(s))
        .flat_map(|l| l.keys())
        .collect();
    let counts: BTreeMap<&String, usize> = keys
        .into_iter()
        .map(|k| {
            let n = ids
                .iter()
                .map(|s| label_of(labels, s, k))
                .collect::<BTreeSet<_>>()
                .len();
            (k, n)
        })
        .collect();
    for k in IDENTITY_LABELS {
        if let Some(&n) = counts.get(&k.to_string())
            && (n > 1 || ids.len() == 1)
        {
            return Some(k.to_string());
        }
    }
    // max by (count, key)
    let best = counts.iter().max_by(|a, b| (a.1, a.0).cmp(&(b.1, b.0)));
    match best {
        Some((k, &n)) if n > 1 => Some((*k).clone()),
        _ => None,
    }
}

fn names(sids: &[String], name: &dyn Fn(&str) -> String) -> String {
    let shown: Vec<String> = sids.iter().take(MAX_NAMED).map(|s| name(s)).collect();
    let mut out = shown.join(", ");
    if sids.len() > MAX_NAMED {
        out.push_str(&format!(" and {} more", sids.len() - MAX_NAMED));
    }
    out
}

/// CADENCE buckets among the judged ones: what they are and how they were counted.
fn cadence_text<'a>(members: impl IntoIterator<Item = &'a Member>) -> String {
    let n: i64 = members.into_iter().map(|m| m.cadence).sum();
    if n == 0 {
        return String::new();
    }
    format!(
        " {n} bucket(s) without samples are {CADENCE_OR_LOSS} ({CADENCE_REASON}); they count as \
         missing."
    )
}

/// Left-and-rejoined silences, one sentence per distinct set of them (a shared outage is one).
fn gap_texts<'a>(members: impl IntoIterator<Item = &'a Member>, name: &dyn Fn(&str) -> String) -> Vec<String> {
    let mut order: Vec<Vec<(i64, i64)>> = Vec::new();
    let mut by_gaps: HashMap<Vec<(i64, i64)>, Vec<String>> = HashMap::new();
    for m in members {
        if !m.rejoins.is_empty() {
            let e = by_gaps.entry(m.rejoins.clone()).or_insert_with(|| {
                order.push(m.rejoins.clone());
                Vec::new()
            });
            e.push(m.sid.clone());
        }
    }
    let mut out: Vec<String> = order
        .iter()
        .take(MAX_NAMED)
        .map(|gaps| rejoin_text(&names(&by_gaps[gaps], name), gaps))
        .collect();
    if order.len() > MAX_NAMED {
        out.push(format!("{} more sets of such gaps", order.len() - MAX_NAMED));
    }
    out
}

fn lifecycle(m: &Member, name: &dyn Fn(&str) -> String) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = m.first_after {
        out.push(format!(
            "{}: no samples before {} in this evidence (it may not have existed yet, or was not \
             scraped)",
            name(&m.sid),
            iso(t)
        ));
    }
    if let Some(t) = m.last_before {
        out.push(format!(
            "{}: no samples since {} in this evidence (it may have left, or may return after the \
             window)",
            name(&m.sid),
            iso(t)
        ));
    }
    out
}

fn churn_hint(ids: &[String], labels: &EvidenceLabels, selector: Option<&str>) -> String {
    let ident = identity(ids, labels);
    let wider = match (&ident, selector) {
        (Some(i), Some(s)) => format!(" (e.g. count by ({i}) ({s}) over a longer range)"),
        _ => String::new(),
    };
    if ids.len() == 1 {
        return format!("To tell, check whether it has samples over a wider window{wider}.");
    }
    let what = match &ident {
        Some(i) => format!("set({i})"),
        None => "the set of series".into(),
    };
    format!(
        "Membership changes within the window: check whether {what} per bucket is consistent \
         over a wider window{wider}."
    )
}

struct Ctx {
    start_ms: i64,
    end_ms: i64,
}

impl Ctx {
    fn caveat(&self, code: &str, severity: Severity, message: String, sids: &[String]) -> Caveat {
        let series = (!sids.is_empty()).then(|| sids.iter().take(MAX_WHERE_SERIES).cloned().collect());
        validator(
            code,
            severity,
            Where {
                spans: Some(vec![(self.start_ms, self.end_ms)]),
                series,
            },
            message,
        )
    }
}

fn verdict(
    df: &[&StateRow],
    ids: &[String],
    labels: &EvidenceLabels,
    start_ms: i64,
    end_ms: i64,
    step_ms: i64,
    selector: Option<&str>,
) -> Vec<Caveat> {
    let cx = Ctx { start_ms, end_ms };
    let w: Vec<&&StateRow> = df.iter().filter(|r| in_window(r, start_ms, end_ms, step_ms)).collect();
    if w.is_empty() {
        return vec![cx.caveat(
            "missing_data",
            Severity::BlocksClaim,
            "No data from this dataset in the claim window.".into(),
            &[],
        )];
    }
    if w.iter().any(|r| r.flags & Flag::SOURCE_FILLED != 0) {
        return vec![cx.caveat(
            "untrusted_data",
            Severity::BlocksClaim,
            format!(
                "{UNOBSERVABLE_MESSAGE} Re-query a simpler expression (e.g. split it into its \
                 selectors) instead of retrying this one."
            ),
            &[],
        )];
    }
    // sort by ts (stable), group by series in first-appearance order
    let mut sorted: Vec<&StateRow> = df.to_vec();
    sorted.sort_by_key(|r| r.ts_ms);
    let mut order: Vec<&str> = Vec::new();
    let mut groups: HashMap<&str, Vec<&StateRow>> = HashMap::new();
    for r in sorted {
        groups
            .entry(r.series_id.as_str())
            .or_insert_with(|| {
                order.push(r.series_id.as_str());
                Vec::new()
            })
            .push(r);
    }
    if ids.len() == 1 {
        let m = judge(&groups[order[0]], start_ms, end_ms, step_ms, false);
        return single(&m, labels, &cx, selector);
    }
    let mut members: Vec<Member> = order
        .iter()
        .map(|s| judge(&groups[s], start_ms, end_ms, step_ms, true))
        .collect();
    members.sort_by(|a, b| a.sid.cmp(&b.sid));
    several(&members, ids, labels, &cx, selector)
}

fn single(m: &Member, labels: &EvidenceLabels, cx: &Ctx, selector: Option<&str>) -> Vec<Caveat> {
    let nm = match labels.get(&m.sid) {
        Some(l) if !l.is_empty() => series_name(l),
        _ => m.sid.clone(),
    };
    let fixed = |_: &str| nm.clone();
    let life = lifecycle(m, &fixed);
    let hint = if life.is_empty() {
        String::new()
    } else {
        format!(" {}", churn_hint(std::slice::from_ref(&m.sid), labels, selector))
    };
    let mut extra: String = gap_texts([m], &fixed)
        .iter()
        .chain(life.iter())
        .map(|s| format!(" {s}."))
        .collect();
    extra.push_str(&hint);
    if m.unknown {
        return vec![cx.caveat(
            "untrusted_data",
            Severity::BlocksClaim,
            format!(
                "{nm}: the claim window contains data the source could not return (fetch failed \
                 or unknown)."
            ),
            &[],
        )];
    }
    if !m.sampled {
        return vec![cx.caveat(
            "missing_data",
            Severity::BlocksClaim,
            format!("{nm} has no samples in the claim window.{extra}"),
            &[],
        )];
    }
    if m.share < BLOCK_BELOW {
        return vec![cx.caveat(
            "missing_data",
            Severity::BlocksClaim,
            format!(
                "{nm}: only {} of expected samples in the claim window.{extra}",
                pct(m.share)
            ),
            &[],
        )];
    }
    if m.partial || !life.is_empty() {
        return vec![cx.caveat(
            "missing_data",
            Severity::Warn,
            format!(
                "{nm}: {} of expected samples in the claim window.{}{extra}",
                pct(m.share),
                cadence_text([m])
            ),
            &[],
        )];
    }
    vec![]
}

fn several(
    members: &[Member],
    ids: &[String],
    labels: &EvidenceLabels,
    cx: &Ctx,
    selector: Option<&str>,
) -> Vec<Caveat> {
    let name = namer(ids, labels);
    let alive: Vec<&Member> = members.iter().filter(|m| m.alive).collect();
    let n = alive.len();
    let kinds: [(Lacking, String); 3] = [
        (Lacking::Silent, "no samples".into()),
        (Lacking::Low, format!("under {} of expected samples", pct(BLOCK_BELOW))),
        (Lacking::Untrusted, "data the source could not return".into()),
    ];
    let by_kind: Vec<Vec<String>> = kinds
        .iter()
        .map(|(k, _)| {
            alive
                .iter()
                .filter(|m| m.lacking() == Some(*k))
                .map(|m| m.sid.clone())
                .collect()
        })
        .collect();
    let lacking: Vec<String> = by_kind.iter().flatten().cloned().collect();
    let parts: Vec<String> = kinds
        .iter()
        .zip(&by_kind)
        .filter(|(_, v)| !v.is_empty())
        .map(|((_, text), v)| format!("{text}: {}", names(v, &name)))
        .collect();
    let parts = parts.join("; ");
    let untrusted = by_kind[2].len();
    let partial: Vec<String> = alive
        .iter()
        .filter(|m| m.lacking().is_none() && m.partial)
        .map(|m| m.sid.clone())
        .collect();
    let life: Vec<String> = members.iter().flat_map(|m| lifecycle(m, &name)).collect();
    let mut shown: String = life.iter().take(MAX_NAMED).map(|s| format!(" {s}.")).collect();
    if life.len() > MAX_NAMED {
        shown.push_str(&format!(" ({} more membership changes.)", life.len() - MAX_NAMED));
    }
    let membership = if life.is_empty() {
        String::new()
    } else {
        format!(
            "Each series is judged over its own span in the window.{shown} {}",
            churn_hint(ids, labels, selector)
        )
    };
    let gaps: String = gap_texts(alive.iter().copied(), &name)
        .iter()
        .map(|s| format!(" {s}."))
        .collect();
    if n == 0 {
        let tail = if membership.is_empty() {
            String::new()
        } else {
            format!(" {membership}")
        };
        return vec![cx.caveat(
            "missing_data",
            Severity::BlocksClaim,
            format!(
                "None of the {} series the claim is about has samples in the claim window.\
                 {gaps}{tail}",
                ids.len()
            ),
            ids,
        )];
    }
    if lacking.len() as f64 > MAX_WITHOUT_DATA * n as f64 {
        let code = if untrusted < lacking.len() {
            "missing_data"
        } else {
            "untrusted_data"
        };
        return vec![cx.caveat(
            code,
            Severity::BlocksClaim,
            format!(
                "{} of {n} series the claim is about lack data in the claim window ({parts}): \
                 more than {} of them, so the rest cannot carry it.{gaps}",
                lacking.len(),
                pct(MAX_WITHOUT_DATA)
            ),
            &lacking,
        )];
    }
    let mut out = Vec::new();
    if !lacking.is_empty() {
        let code = if untrusted == lacking.len() {
            "untrusted_data"
        } else {
            "missing_data"
        };
        out.push(cx.caveat(
            code,
            Severity::Warn,
            format!(
                "{} of {n} series the claim is about lack data in the claim window ({parts}); \
                 the claim rests on the other {}.",
                lacking.len(),
                n - lacking.len()
            ),
            &lacking,
        ));
    }
    if !partial.is_empty() {
        let cad = cadence_text(alive.iter().copied().filter(|m| partial.contains(&m.sid)));
        out.push(cx.caveat(
            "missing_data",
            Severity::Warn,
            format!(
                "{} of {n} series have fewer samples than expected in the claim window: {}.{cad}",
                partial.len(),
                names(&partial, &name)
            ),
            &partial,
        ));
    }
    if !gaps.is_empty() {
        let sids: Vec<String> = alive
            .iter()
            .filter(|m| !m.rejoins.is_empty())
            .map(|m| m.sid.clone())
            .collect();
        out.push(cx.caveat(
            LEFT_AND_REJOINED,
            Severity::Warn,
            format!("Series that left and rejoined (they still count as missing there):{gaps}"),
            &sids,
        ));
    }
    if !membership.is_empty() {
        // Python `m.first_after or m.last_before`: a 0 timestamp is falsy
        let truthy = |t: Option<i64>| matches!(t, Some(x) if x != 0);
        let sids: Vec<String> = members
            .iter()
            .filter(|m| truthy(m.first_after) || truthy(m.last_before))
            .map(|m| m.sid.clone())
            .collect();
        out.push(cx.caveat("membership", Severity::Warn, membership, &sids));
    }
    out
}
