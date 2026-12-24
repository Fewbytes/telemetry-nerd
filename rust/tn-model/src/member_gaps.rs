//! Members of an aggregated query that were silent while others reported (port of
//! `model/member_gaps.py`, card cf49). A companion presence query, one series per member, makes
//! the silence of a dead exporter visible.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::exprkind::{mask_strings, strip_comments};
use crate::pyjson::py_str;
use crate::pytext::{py_regex, strip};
use crate::series::FetchResult;
use crate::time::{format_duration, iso};

pub const CODE: &str = "member_silent";
/// the caveat's `source`
pub const SOURCE: &str = "member_presence";

static RANGE_SELECTOR: LazyLock<Regex> =
    LazyLock::new(|| py_regex(r"([a-zA-Z_:][a-zA-Z0-9_:]*\s*(?:\{[^{}]*\})?)\s*\["));

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberGap {
    /// series_name of the member's labels
    pub member: String,
    pub start_ms: i64,
    pub end_ms: i64,
    /// members that did report in the gap's quietest bucket
    pub reporting: i64,
    /// members seen anywhere in the range
    pub total: i64,
}

/// The query returning one series per member of `expr`'s first range selector.
pub fn presence_expr(expr: &str) -> Option<String> {
    let stripped = strip_comments(expr);
    let text = mask_strings(&stripped);
    let m = RANGE_SELECTOR.captures(&text)?;
    let g = m.get(1)?;
    // Python slices the ORIGINAL expr at the stripped text's character offsets
    let (a, b) = (
        stripped[..g.start()].chars().count(),
        stripped[..g.end()].chars().count(),
    );
    let part: String = expr.chars().skip(a).take(b - a).collect();
    Some(format!("count without (__name__, le) ({})", strip(&part)))
}

/// `caveats.series_name`: `{k="v", ...}` sorted by label name.
pub fn series_name(labels: &serde_json::Map<String, Value>) -> String {
    let mut items: Vec<(&String, &Value)> = labels.iter().collect();
    items.sort_by(|a, b| a.0.cmp(b.0));
    let parts: Vec<String> = items
        .iter()
        .map(|(k, v)| format!("{k}=\"{}\"", py_str(v)))
        .collect();
    format!("{{{}}}", parts.join(", "))
}

/// `caveats.runs`: contiguous bucket ends -> time spans; a bucket ending at t covers (t - step, t].
pub fn runs(ts: &[i64], step_ms: i64) -> Vec<(i64, i64)> {
    let mut sorted = ts.to_vec();
    sorted.sort_unstable();
    let mut out: Vec<(i64, i64)> = vec![];
    for t in sorted {
        match out.last_mut() {
            Some(last) if t - last.1 == step_ms => last.1 = t,
            _ => out.push((t - step_ms, t)),
        }
    }
    out
}

/// Spans where a member returned no point although another did, in time order per member.
pub fn member_gaps(presence: &FetchResult, step_ms: i64) -> Vec<MemberGap> {
    if presence.buckets.is_empty() {
        return vec![];
    }
    let mut seen_at: HashMap<&str, HashSet<i64>> = HashMap::new();
    let mut reporting_at: HashMap<i64, i64> = HashMap::new();
    for b in &presence.buckets {
        seen_at
            .entry(b.series_id.as_str())
            .or_default()
            .insert(b.ts_ms);
        *reporting_at.entry(b.ts_ms).or_default() += 1;
    }
    // dict insertion order: first appearance in `series`, a later duplicate overwrites the name
    let mut names: Vec<(&str, String)> = vec![];
    for s in &presence.series {
        if !seen_at.contains_key(s.series_id.as_str()) {
            continue;
        }
        let name = series_name(&s.labels_map());
        match names.iter_mut().find(|(sid, _)| *sid == s.series_id) {
            Some(slot) => slot.1 = name,
            None => names.push((s.series_id.as_str(), name)),
        }
    }
    let all_ts: Vec<i64> = presence
        .buckets
        .iter()
        .map(|b| b.ts_ms)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut order: Vec<&(&str, String)> = names.iter().collect();
    order.sort_by(|a, b| a.1.cmp(&b.1));
    let total = names.len() as i64;
    let mut out = vec![];
    for (sid, name) in order {
        let seen = &seen_at[sid];
        let born = *seen.iter().min().expect("seen");
        let missing: Vec<i64> = all_ts
            .iter()
            .copied()
            .filter(|t| *t > born && !seen.contains(t))
            .collect();
        for (a, b) in runs(&missing, step_ms) {
            let reporting = missing
                .iter()
                .filter(|t| a < **t && **t <= b)
                .map(|t| reporting_at[t])
                .min()
                .expect("a run holds a missing bucket");
            out.push(MemberGap {
                member: name.clone(),
                start_ms: a,
                end_ms: b,
                reporting,
                total,
            });
        }
    }
    out
}

/// The `member_silent` caveat's message (where: the span `[start_ms, end_ms]`, source
/// `SOURCE`).
pub fn gap_caveat_message(gap: &MemberGap) -> String {
    let (a, b) = (iso(gap.start_ms), iso(gap.end_ms));
    format!(
        "{}: silent {}-{} ({}) while others reported; the aggregate covers {}/{} members there.",
        gap.member,
        &a[11..16],
        &b[11..16],
        format_duration(gap.end_ms - gap.start_ms),
        gap.reporting,
        gap.total
    )
}
