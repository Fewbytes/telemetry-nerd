//! Over the line budget: which series a line chart draws, and how the rest are summarised
//! (port of `charts/series_cut.py`, 14y). Polars group statistics are reproduced exactly:
//! the median is `lo + (hi - lo) * 0.5` of the middle pair.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::{Map, Value};
use tn_model::series::{Bucket, Labels};

pub const OTHERS_ID: &str = "others";
/// series named in a note; the rest counted
pub const MAX_NAMED: usize = 10;
/// labels whose values name members of one fleet (sorted)
pub const MEMBER_LABELS: &[&str] = &[
    "container",
    "container_id",
    "cpu",
    "device",
    "host",
    "hostname",
    "instance",
    "k8s_container_name",
    "k8s_node_name",
    "k8s_pod_name",
    "node",
    "pod",
    "pod_name",
    "replica",
    "shard",
];
pub const RANK_TEXT: &str = "largest distance from the median across all series at the same step";

// TODO(69ix.24): use tn_model::caveats::series_name
/// `model/caveats.py` `series_name`: `{k="v", ...}` sorted by label name.
pub fn series_name<'a>(labels: impl IntoIterator<Item = (&'a String, &'a String)>) -> String {
    let mut kv: Vec<(&String, &String)> = labels.into_iter().collect();
    kv.sort();
    let parts: Vec<String> = kv.iter().map(|(k, v)| format!("{k}=\"{v}\"")).collect();
    format!("{{{}}}", parts.join(", "))
}

/// The member label when the series are members of one group: one metric (or no name), and
/// every label that varies across them names a member. None otherwise.
pub fn member_label(labels: &[Labels]) -> Option<&'static str> {
    if labels.len() < 2 {
        return None;
    }
    let names: HashSet<Option<&String>> = labels.iter().map(|lb| lb.get("__name__")).collect();
    if names.len() > 1 {
        return None;
    }
    let keys: BTreeSet<&String> = labels
        .iter()
        .flat_map(|lb| lb.keys())
        .filter(|k| *k != "__name__")
        .collect();
    let varying: Vec<&String> = keys
        .into_iter()
        .filter(|k| {
            labels
                .iter()
                .map(|lb| lb.get(*k))
                .collect::<HashSet<_>>()
                .len()
                > 1
        })
        .collect();
    if varying.is_empty() || !varying.iter().all(|k| MEMBER_LABELS.contains(&k.as_str())) {
        return None;
    }
    MEMBER_LABELS
        .iter()
        .find(|k| varying.iter().any(|v| v == *k) && identifies(labels, k))
        .copied()
}

fn identifies(labels: &[Labels], key: &str) -> bool {
    let vals: Vec<Option<&String>> = labels.iter().map(|lb| lb.get(key)).collect();
    !vals.contains(&None) && vals.iter().collect::<HashSet<_>>().len() == vals.len()
}

/// polars' median of a group (nulls left out): `None` for no value.
pub(crate) fn polars_median(mut xs: Vec<f64>) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = xs.len();
    if n % 2 == 1 {
        return Some(xs[n / 2]);
    }
    let (lo, hi) = (xs[n / 2 - 1], xs[n / 2]);
    Some(lo + (hi - lo) * 0.5)
}

fn not_nan(x: Option<f64>) -> Option<f64> {
    x.filter(|v| !v.is_nan())
}

/// Series ids, the most outstanding first (`RANK_TEXT`; ties: larger |peak|, then id).
/// Series without a finite value come last.
pub fn rank(buckets: &[Bucket], series_ids: &[String]) -> Vec<String> {
    let rows: Vec<(i64, &str, f64)> = buckets
        .iter()
        .filter_map(|b| not_nan(b.avg).map(|a| (b.ts_ms, b.series_id.as_str(), a)))
        .collect();
    let mut per_ts: HashMap<i64, Vec<f64>> = HashMap::new();
    for (t, _, a) in &rows {
        per_ts.entry(*t).or_default().push(*a);
    }
    let med: HashMap<i64, f64> = per_ts
        .into_iter()
        .filter_map(|(t, xs)| polars_median(xs).map(|m| (t, m)))
        .collect();
    let mut score: HashMap<&str, (f64, f64)> = HashMap::new();
    for (t, s, a) in &rows {
        let Some(m) = med.get(t) else { continue };
        let dev = (a - m).abs();
        let peak = a.abs();
        let e = score.entry(s).or_insert((dev, peak));
        // polars max ignores NaN
        if dev > e.0 || e.0.is_nan() {
            e.0 = dev;
        }
        if peak > e.1 || e.1.is_nan() {
            e.1 = peak;
        }
    }
    let mut have: Vec<&str> = score.keys().copied().collect();
    have.sort_by(|a, b| {
        let (sa, sb) = (score[a], score[b]);
        sb.0.partial_cmp(&sa.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(sb.1.partial_cmp(&sa.1).unwrap_or(std::cmp::Ordering::Equal))
            .then(a.cmp(b))
    });
    let mut rest: Vec<&String> = series_ids
        .iter()
        .filter(|s| !score.contains_key(s.as_str()))
        .collect();
    rest.sort();
    have.into_iter()
        .map(str::to_string)
        .chain(rest.into_iter().cloned())
        .collect()
}

/// Short names: only the labels that differ among all the series.
pub fn names(sids: &[String], labels: &BTreeMap<String, Labels>) -> Vec<String> {
    let keys: BTreeSet<&String> = labels.values().flat_map(|lb| lb.keys()).collect();
    let varying: HashSet<&String> = keys
        .into_iter()
        .filter(|k| {
            labels
                .values()
                .map(|lb| lb.get(*k))
                .collect::<HashSet<_>>()
                .len()
                > 1
        })
        .collect();
    sids.iter()
        .map(|s| match labels.get(s) {
            Some(lb) if !lb.is_empty() => {
                let short: Vec<(&String, &String)> =
                    lb.iter().filter(|(k, _)| varying.contains(k)).collect();
                if short.is_empty() {
                    series_name(lb.iter())
                } else {
                    series_name(short)
                }
            }
            _ => s.clone(),
        })
        .collect()
}

pub fn listed(items: &[String]) -> String {
    let shown = items
        .iter()
        .take(MAX_NAMED)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > MAX_NAMED {
        format!("{shown} and {} more", items.len() - MAX_NAMED)
    } else {
        shown
    }
}

/// What the panel shows and what it summarises, in one sentence (panel note, warning).
pub fn cut_note(keep_names: &[String], other_names: &[String], budget: usize) -> String {
    let total = keep_names.len() + other_names.len();
    format!(
        "{total} series exceed the line budget ({budget}): drawn as lines are the {} with the {RANK_TEXT} ({}); the other {} ({}) are one grey 'others' band: their median (line) and min-max (envelope). None is dropped: query or filter them to see them one by one, or aggregate by a coarser label",
        keep_names.len(),
        listed(keep_names),
        other_names.len(),
        listed(other_names)
    )
}

pub const NO_NORMAL: &str = "No normal band is drawn for the grey 'others' band: the band is per series, from each series' operating profile, and the members' bands do not combine into a normal range for their median. Query the members one by one to see theirs.";

pub fn others_baseline(kind: &str) -> Option<&'static str> {
    match kind {
        "window" => Some("the 'others' band: the mean of its median line"),
        "reference" => Some("the 'others' band: the median of the same series then"),
        _ => None,
    }
}

/// Buckets of the kept series, then one "others" series (id `OTHERS_ID`) folded as `split`
/// does: per step the median of the others' means, the min of their minimums, the max of
/// their maximums, their summed counts (0 when none reported a count, as polars sums).
pub fn fold(buckets: &[Bucket], keep: &[String]) -> Vec<Bucket> {
    let kept_ids: HashSet<&str> = keep.iter().map(String::as_str).collect();
    let (kept, rest): (Vec<&Bucket>, Vec<&Bucket>) = buckets
        .iter()
        .partition(|b| kept_ids.contains(b.series_id.as_str()));
    if rest.is_empty() {
        return buckets.to_vec();
    }
    #[derive(Default)]
    struct Acc {
        avg: Vec<f64>,
        min: Option<f64>,
        max: Option<f64>,
        count: i64,
    }
    let mut by_ts: BTreeMap<i64, Acc> = BTreeMap::new();
    for b in rest {
        let a = by_ts.entry(b.ts_ms).or_default();
        if let Some(x) = not_nan(b.avg) {
            a.avg.push(x);
        }
        if let Some(x) = not_nan(b.min) {
            a.min = Some(a.min.map_or(x, |m| m.min(x)));
        }
        if let Some(x) = not_nan(b.max) {
            a.max = Some(a.max.map_or(x, |m| m.max(x)));
        }
        a.count += b.count.unwrap_or(0);
    }
    let mut out: Vec<Bucket> = kept.into_iter().cloned().collect();
    out.extend(by_ts.into_iter().map(|(ts, a)| Bucket {
        ts_ms: ts,
        series_id: OTHERS_ID.to_string(),
        avg: polars_median(a.avg),
        min: a.min,
        max: a.max,
        count: Some(a.count),
    }));
    out
}

/// A Python number of a payload row (int or float), for the summary arithmetic.
#[derive(Clone, Copy, Debug)]
enum Num {
    I(i64),
    F(f64),
}

impl Num {
    fn of(v: &Value) -> Option<Num> {
        match v {
            Value::Number(n) => n.as_i64().map(Num::I).or_else(|| n.as_f64().map(Num::F)),
            Value::Bool(b) => Some(Num::I(*b as i64)),
            _ => None,
        }
    }
    fn f(self) -> f64 {
        match self {
            Num::I(i) => i as f64,
            Num::F(x) => x,
        }
    }
    fn value(self) -> Value {
        match self {
            Num::I(i) => Value::from(i),
            Num::F(x) => crate::pyd::fv(x),
        }
    }
    fn lt(self, o: Num) -> bool {
        match (self, o) {
            (Num::I(a), Num::I(b)) => a < b,
            _ => self.f() < o.f(),
        }
    }
}

/// `statistics.median`: the middle item, or the mean of the middle two.
fn py_median(xs: &[Num]) -> Value {
    let mut s = xs.to_vec();
    s.sort_by(|a, b| {
        if a.lt(*b) {
            std::cmp::Ordering::Less
        } else if b.lt(*a) {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    let n = s.len();
    if n % 2 == 1 {
        return s[n / 2].value();
    }
    let (a, b) = (s[n / 2 - 1], s[n / 2]);
    let m = match (a, b) {
        (Num::I(x), Num::I(y)) => (x as i128 + y as i128) as f64 / 2.0,
        _ => (a.f() + b.f()) / 2.0,
    };
    crate::pyd::fv(m)
}

/// `min(xs)` / `max(xs)`: the first extreme item.
fn py_extreme(xs: &[Num], want_max: bool) -> Value {
    let mut best = xs[0];
    for x in &xs[1..] {
        let better = if want_max { best.lt(*x) } else { x.lt(best) };
        if better {
            best = *x;
        }
    }
    best.value()
}

/// `sum(xs)`: exact over ints, then CPython's compensated (Neumaier) float sum.
fn py_sum(xs: &[Num]) -> Value {
    let mut i_total: i64 = 0;
    let mut it = xs.iter();
    let mut first_float = None;
    for x in it.by_ref() {
        match x {
            Num::I(i) => i_total += i,
            Num::F(f) => {
                first_float = Some(i_total as f64 + f);
                break;
            }
        }
    }
    let Some(mut s) = first_float else {
        return Value::from(i_total);
    };
    let mut c = 0.0f64;
    for x in it {
        let x = x.f();
        let t = s + x;
        if s.abs() >= x.abs() {
            c += (s - t) + x;
        } else {
            c += (x - t) + s;
        }
        s = t;
    }
    if c != 0.0 && c.is_finite() {
        s += c;
    }
    crate::pyd::fv(s)
}

/// `series_payload` rows -> the kept rows (in `keep` order), then one "others" row: per step
/// the median of the others' values, the min of their minimums, the max of their maximums,
/// their summed counts, and how many reported (`reporting`).
pub fn split(series: &[Value], keep: &[String], other_names: &[String]) -> Vec<Value> {
    let id_of = |s: &Value| s.get("id").and_then(Value::as_str).map(str::to_string);
    let mut by_id: HashMap<String, &Value> = HashMap::new();
    for s in series {
        if let Some(i) = id_of(s) {
            by_id.insert(i, s);
        }
    }
    let kept: Vec<Value> = keep
        .iter()
        .filter_map(|k| by_id.get(k).map(|v| (*v).clone()))
        .collect();
    let kept_ids: HashSet<&String> = keep.iter().collect();
    let rest: Vec<&Value> = series
        .iter()
        .filter(|s| id_of(s).is_none_or(|i| !kept_ids.contains(&i)))
        .collect();
    if rest.is_empty() {
        return kept;
    }
    const FIELDS: [&str; 4] = ["avg", "min", "max", "count"];
    let mut cols: BTreeMap<i64, [Vec<Num>; 4]> = BTreeMap::new();
    let empty = vec![];
    for s in &rest {
        let ts = s.get("ts").and_then(Value::as_array).unwrap_or(&empty);
        for (i, t) in ts.iter().enumerate() {
            let t = t.as_i64().unwrap_or_default();
            let c = cols.entry(t).or_default();
            for (k, f) in FIELDS.iter().enumerate() {
                let v = s.get(*f).and_then(|a| a.get(i)).and_then(Num::of);
                if let Some(v) = v
                    && !v.f().is_nan()
                {
                    c[k].push(v);
                }
            }
        }
    }
    let col = |k: usize, f: &dyn Fn(&[Num]) -> Value| -> Value {
        Value::Array(
            cols.values()
                .map(|c| {
                    if c[k].is_empty() {
                        Value::Null
                    } else {
                        f(&c[k])
                    }
                })
                .collect(),
        )
    };
    let mut summary = Map::new();
    summary.insert("kind".into(), "others".into());
    summary.insert("members".into(), Value::from(rest.len()));
    summary.insert(
        "names".into(),
        Value::Array(
            other_names
                .iter()
                .take(MAX_NAMED)
                .map(|n| Value::String(n.clone()))
                .collect(),
        ),
    );
    summary.insert(
        "more".into(),
        Value::from(other_names.len().saturating_sub(MAX_NAMED)),
    );
    summary.insert("line".into(), "median".into());
    summary.insert("band".into(), "min-max".into());
    let mut row = Map::new();
    row.insert("id".into(), OTHERS_ID.into());
    row.insert("labels".into(), Value::Object(Map::new()));
    row.insert(
        "ts".into(),
        Value::Array(cols.keys().map(|t| Value::from(*t)).collect()),
    );
    row.insert("avg".into(), col(0, &py_median));
    row.insert("min".into(), col(1, &|xs| py_extreme(xs, false)));
    row.insert("max".into(), col(2, &|xs| py_extreme(xs, true)));
    row.insert("count".into(), col(3, &py_sum));
    row.insert(
        "reporting".into(),
        Value::Array(cols.values().map(|c| Value::from(c[0].len())).collect()),
    );
    row.insert("summary".into(), Value::Object(summary));
    let mut out = kept;
    out.push(Value::Object(row));
    out
}
