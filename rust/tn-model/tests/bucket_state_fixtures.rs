//! Python-generated fixtures (`tests/fixtures/bucket_state*.json`, `caveats*.json`,
//! `calendar*.json`): inputs and outputs of `model/bucket_state.py`, `caveats.py` and
//! `calendar.py`, recorded from the Python unit tests and from seeded random cases. Every output
//! must match exactly (floats bit for bit, NaN as NaN).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;

use serde_json::Value;
use tn_model::bucket_state::{self, ComputeOptions, GroupRow, Mode, StateRow};
use tn_model::calendar::{self, CalendarStep};
use tn_model::caveats;
use tn_model::series::{Bucket, FailedSpan};

fn cases(prefix: &str) -> Vec<Value> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_str().unwrap().starts_with(prefix))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no fixtures {prefix}*");
    files
        .iter()
        .flat_map(|p| {
            let v: Value = serde_json::from_slice(&fs::read(p).unwrap()).unwrap();
            v["cases"].as_array().unwrap().clone()
        })
        .collect()
}

fn f(v: &Value) -> f64 {
    match v {
        Value::String(s) => match s.as_str() {
            "NaN" => f64::NAN,
            "inf" => f64::INFINITY,
            "-inf" => f64::NEG_INFINITY,
            _ => panic!("float {s}"),
        },
        v => v.as_f64().unwrap(),
    }
}

fn of(v: &Value) -> Option<f64> {
    if v.is_null() { None } else { Some(f(v)) }
}

fn i(v: &Value) -> i64 {
    v.as_i64().unwrap()
}

fn s(v: &Value) -> String {
    v.as_str().unwrap().to_string()
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(s).collect()
}

fn buckets(v: &Value) -> Vec<Bucket> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| Bucket {
            ts_ms: i(&r[0]),
            series_id: s(&r[1]),
            avg: of(&r[2]),
            min: of(&r[2]),
            max: of(&r[2]),
            count: r[3].as_i64(),
        })
        .collect()
}

fn states(v: &Value) -> Vec<StateRow> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| StateRow {
            ts_ms: i(&r[0]),
            series_id: s(&r[1]),
            observed: f(&r[2]),
            expected: f(&r[3]),
            state: i(&r[4]) as u8,
            flags: i(&r[5]) as u16,
        })
        .collect()
}

fn failed(v: &Value) -> Vec<FailedSpan> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|x| FailedSpan {
                    start_ms: i(&x[0]),
                    end_ms: i(&x[1]),
                    reason: s(&x[2]),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn names(v: &Value) -> HashMap<String, String> {
    v.as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), s(v)))
        .collect()
}

fn same(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
}

fn state_eq(a: &StateRow, b: &StateRow) -> bool {
    a.ts_ms == b.ts_ms
        && a.series_id == b.series_id
        && same(a.observed, b.observed)
        && same(a.expected, b.expected)
        && a.state == b.state
        && a.flags == b.flags
}

fn group_eq(a: &GroupRow, b: &GroupRow) -> bool {
    a.ts_ms == b.ts_ms
        && a.group == b.group
        && a.alive == b.alive
        && a.reporting == b.reporting
        && same(a.observed, b.observed)
        && same(a.expected, b.expected)
        && a.state == b.state
        && a.flags == b.flags
        && a.silent == b.silent
}

fn diff_rows(got: &[StateRow], want: &[StateRow]) -> Option<String> {
    if got.len() != want.len() {
        return Some(format!("{} rows, want {}", got.len(), want.len()));
    }
    let bad: Vec<String> = got
        .iter()
        .zip(want)
        .filter(|(a, b)| !state_eq(a, b))
        .take(4)
        .map(|(a, b)| format!("got {a:?} want {b:?}"))
        .collect();
    let n = got
        .iter()
        .zip(want)
        .filter(|(a, b)| !state_eq(a, b))
        .count();
    if n == 0 {
        None
    } else {
        Some(format!("{n} rows differ: {}", bad.join("; ")))
    }
}

fn options(inp: &Value) -> ComputeOptions {
    let mode = if inp["mode"] == "presence" {
        Mode::Presence
    } else {
        Mode::Samples
    };
    let mut o = ComputeOptions::new(
        i(&inp["start_ms"]),
        i(&inp["end_ms"]),
        i(&inp["step_ms"]),
        i(&inp["resolution_ms"]),
        mode,
    );
    o.failed = failed(&inp["failed"]);
    o.source_filled = inp["source_filled"].as_bool().unwrap_or(false);
    o.post_gap_buckets = inp["post_gap_buckets"].as_i64().unwrap_or(0);
    o.interval_known = inp["interval_known"].as_bool().unwrap_or(false);
    if let Some(m) = inp["interval_by_series_ms"].as_object() {
        o.interval_by_series_ms = Some(m.iter().map(|(k, v)| (k.clone(), i(v))).collect());
    }
    if let Some(x) = inp.get("lattice_match").filter(|v| !v.is_null()) {
        o.lattice_match = f(x);
    }
    if let Some(a) = inp["stale_ended"].as_array() {
        o.stale_ended = a.iter().map(s).collect();
    }
    if let Some(a) = inp["reset_cells"].as_array() {
        o.reset_cells = a.iter().map(|c| (s(&c[0]), i(&c[1]))).collect();
    }
    if let Some(a) = inp["slots"].as_array() {
        o.slots = Some(a.iter().map(i).collect());
    }
    o
}

fn report(kind: &str, total: usize, failures: Vec<String>) {
    assert!(total > 0, "no {kind} cases");
    if !failures.is_empty() {
        panic!(
            "{kind}: {} of {total} cases differ:\n{}",
            failures.len(),
            failures
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    eprintln!("{kind}: {total} cases match");
}

fn kind_cases(prefix: &str, kind: &str) -> Vec<Value> {
    cases(prefix)
        .into_iter()
        .filter(|c| c["kind"] == kind)
        .collect()
}

fn label(c: &Value) -> String {
    format!("[{}]", c["test"].as_str().unwrap_or(""))
}

#[test]
fn compute_matches_python() {
    let cs = kind_cases("bucket_state", "compute");
    let mut failures = Vec::new();
    for c in &cs {
        let inp = &c["in"];
        let got = bucket_state::compute(
            &buckets(&inp["buckets"]),
            &strs(&inp["series_ids"]),
            &options(inp),
        );
        match (&c["out"]["error"], got) {
            (Value::String(e), Err(g)) if *e == g.0 => {}
            (Value::String(e), r) => failures.push(format!(
                "{} want error {e}, got {:?}",
                label(c),
                r.map(|r| r.len())
            )),
            (_, Err(g)) => failures.push(format!("{} unexpected error {g}", label(c))),
            (_, Ok(rows)) => {
                if let Some(d) = diff_rows(&rows, &states(&c["out"]["rows"])) {
                    failures.push(format!("{} {d}", label(c)));
                }
            }
        }
    }
    report("compute", cs.len(), failures);
}

#[test]
fn coarsen_matches_python() {
    let cs = kind_cases("bucket_state", "coarsen");
    let mut failures = Vec::new();
    for c in &cs {
        let got = bucket_state::coarsen(&states(&c["in"]["states"]), i(&c["in"]["new_step_ms"]));
        if let Some(d) = diff_rows(&got, &states(&c["out"]["out"])) {
            failures.push(format!("{} {d}", label(c)));
        }
    }
    report("coarsen", cs.len(), failures);
}

#[test]
fn merge_matches_python() {
    let cs = kind_cases("bucket_state", "merge");
    let mut failures = Vec::new();
    for c in &cs {
        let got = bucket_state::merge(&states(&c["in"]["states"]), &names(&c["in"]["group_of"]));
        let want: Vec<GroupRow> = c["out"]["out"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| GroupRow {
                ts_ms: i(&r[0]),
                group: s(&r[1]),
                alive: i(&r[2]) as i32,
                reporting: i(&r[3]) as i32,
                observed: f(&r[4]),
                expected: f(&r[5]),
                state: i(&r[6]) as u8,
                flags: i(&r[7]) as u16,
                silent: strs(&r[8]),
            })
            .collect();
        if got.len() != want.len() || got.iter().zip(&want).any(|(a, b)| !group_eq(a, b)) {
            let first = got.iter().zip(&want).find(|(a, b)| !group_eq(a, b));
            failures.push(format!(
                "{} {} vs {} rows; first {first:?}",
                label(c),
                got.len(),
                want.len()
            ));
        }
    }
    report("merge", cs.len(), failures);
}

#[test]
fn supplied_matches_python() {
    let cs = kind_cases("bucket_state", "supplied");
    let mut failures = Vec::new();
    for c in &cs {
        let inp = &c["in"];
        let slots: Vec<i64> = inp["slots"].as_array().unwrap().iter().map(i).collect();
        let got =
            bucket_state::supplied(&buckets(&inp["buckets"]), &strs(&inp["series_ids"]), &slots);
        if let Some(d) = diff_rows(&got, &states(&c["out"]["out"])) {
            failures.push(format!("{} {d}", label(c)));
        }
    }
    report("supplied", cs.len(), failures);
}

fn caveats_json(cs: &[caveats::Caveat]) -> Value {
    Value::Array(cs.iter().map(caveats::Caveat::to_json).collect())
}

#[test]
fn caveats_match_python() {
    let all = cases("caveats");
    let mut failures = Vec::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for c in &all {
        let kind = s(&c["kind"]);
        *seen.entry(kind.clone()).or_default() += 1;
        let inp = &c["in"];
        let want = &c["out"]["out"];
        let got: Value = match kind.as_str() {
            "from_bucket_state" => caveats_json(&caveats::from_bucket_state(
                &states(&inp["states"]),
                &names(&inp["names"]),
                i(&inp["step_ms"]),
                &failed(&inp["failed"]),
            )),
            "interval_caveats" => caveats_json(&caveats::interval_caveats(
                &states(&inp["states"]),
                &names(&inp["names"]),
                i(&inp["step_ms"]),
                i(&inp["resolution_ms"]),
            )),
            "differing_intervals" => Value::Array(
                caveats::differing_intervals(
                    &states(&inp["states"]),
                    i(&inp["step_ms"]),
                    i(&inp["resolution_ms"]),
                )
                .into_iter()
                .map(|(k, v)| serde_json::json!([k, v]))
                .collect(),
            ),
            "failure_reasons" => {
                let ts: Vec<i64> = inp["ts"].as_array().unwrap().iter().map(i).collect();
                serde_json::json!(caveats::failure_reasons(
                    &failed(&inp["failed"]),
                    &ts,
                    i(&inp["step_ms"])
                ))
            }
            "runs" => {
                let ts: Vec<i64> = inp["ts"].as_array().unwrap().iter().map(i).collect();
                Value::Array(
                    caveats::runs(&ts, i(&inp["step_ms"]))
                        .into_iter()
                        .map(|(a, b)| serde_json::json!([a, b]))
                        .collect(),
                )
            }
            "series_name" => {
                let l: BTreeMap<String, String> = inp["labels"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), s(v)))
                    .collect();
                Value::String(caveats::series_name(&l))
            }
            "rejoin_text" => {
                let spans: Vec<(i64, i64)> = inp["spans"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| (i(&p[0]), i(&p[1])))
                    .collect();
                Value::String(caveats::rejoin_text(&s(&inp["name"]), &spans))
            }
            k => panic!("unknown kind {k}"),
        };
        if &got != want {
            failures.push(format!("{kind} {}\n  got  {got}\n  want {want}", label(c)));
        }
    }
    eprintln!("{seen:?}");
    report("caveats", all.len(), failures);
}

#[test]
fn calendar_matches_python() {
    let all = cases("calendar");
    let mut failures = Vec::new();
    for c in &all {
        let inp = &c["in"];
        let err = c["out"]["error"].as_str();
        let want = &c["out"]["out"];
        let got: Result<Value, String> = match c["kind"].as_str().unwrap() {
            "calendar_step" => {
                let ts: Vec<i64> = inp["ts"].as_array().unwrap().iter().map(i).collect();
                Ok(calendar::calendar_step(&ts)
                    .map_or(Value::Null, |c| serde_json::json!([c.months, c.label])))
            }
            "calendar_slots" => {
                let st = CalendarStep {
                    months: i(&inp["months"]),
                    label: s(&inp["label"]),
                };
                calendar::calendar_slots(i(&inp["start_ms"]), i(&inp["end_ms"]), &st)
                    .map(|v| serde_json::json!(v))
                    .map_err(|e| e.0)
            }
            "calendar_step_of_label" => calendar::calendar_step_of_label(&s(&inp["label"]))
                .map(|c| serde_json::json!([c.months, c.label]))
                .map_err(|e| e.0),
            k => panic!("unknown kind {k}"),
        };
        let ok = match (err, &got) {
            (Some(e), Err(g)) => e == g,
            (None, Ok(g)) => g == want,
            _ => false,
        };
        if !ok {
            failures.push(format!(
                "{} {inp}: got {got:?} want {:?}",
                c["kind"], c["out"]
            ));
        }
    }
    report("calendar", all.len(), failures);
}
