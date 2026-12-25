//! coverage_check against `core/coverage_check.py` (fixture: coverage_check.json, from
//! gen/gen_coverage.py, removed with the Python daemon in 69ix.27.4) and its unit cases.

mod common;

use std::collections::{BTreeMap, HashMap};

use common::{check, finish, load, num};
use serde_json::Value;
use tn_model::bucket_state::{Flag, LONG_GAP_MS, State, StateRow};
use tn_model::caveats::{Caveat, Severity};
use tn_model::claim_scope::{EvidenceLabels, pinned_matchers};
use tn_model::coverage_check::claim_coverage;

fn labels_of(v: &Value) -> Option<EvidenceLabels> {
    let o = v.as_object()?;
    Some(
        o.iter()
            .map(|(k, l)| {
                let m: BTreeMap<String, String> = l
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(a, b)| (a.clone(), b.as_str().unwrap().to_string()))
                    .collect();
                (k.clone(), m)
            })
            .collect(),
    )
}

#[test]
fn claim_coverage_matches_python() {
    let fx = load("coverage_check");
    let mut bad = vec![];
    for c in fx["cases"].as_array().unwrap() {
        let rows: Vec<StateRow> = c["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| StateRow {
                ts_ms: r[0].as_i64().unwrap(),
                series_id: r[1].as_str().unwrap().into(),
                observed: num(&r[2]),
                expected: num(&r[3]),
                state: r[4].as_u64().unwrap() as u8,
                flags: r[5].as_u64().unwrap() as u16,
            })
            .collect();
        let labels = labels_of(&c["labels"]);
        let pinned = pinned_matchers(c["pinned_expr"].as_str());
        let out = claim_coverage(
            &rows,
            c["start"].as_i64().unwrap(),
            c["end"].as_i64().unwrap(),
            c["step"].as_i64().unwrap(),
            labels.as_ref(),
            c["selector"].as_str(),
            c["metric"].as_str(),
            &pinned,
        );
        let got = Value::Array(out.iter().map(Caveat::to_json).collect());
        let inp = serde_json::json!({"start": c["start"], "end": c["end"], "selector": c["selector"]});
        check("claim_coverage", &inp, &got, &c["out"], &mut bad);
    }
    finish(bad);
}

// --- tests/unit/test_coverage_check.py ---------------------------------------------------------

const STEP: i64 = 60_000;
const N: usize = 30;
use State::{Absent as ABSENT, Empty as EMPTY, Ok as OK, Unknown as UNKNOWN};

fn table(states: &[State]) -> Vec<StateRow> {
    states
        .iter()
        .enumerate()
        .map(|(i, s)| StateRow {
            ts_ms: (i as i64 + 1) * STEP,
            series_id: "a".into(),
            observed: if *s == OK { 4.0 } else { 0.0 },
            expected: 4.0,
            state: s.code(),
            flags: 0,
        })
        .collect()
}

fn cc(rows: &[StateRow], start: i64, end: i64) -> Vec<Caveat> {
    claim_coverage(rows, start, end, STEP, None, None, None, &[])
}

fn one(out: Vec<Caveat>) -> Caveat {
    assert_eq!(out.len(), 1, "{out:?}");
    out.into_iter().next().unwrap()
}

fn cs(c: &Caveat) -> (&str, Severity) {
    (c.code.as_str(), c.severity)
}

#[test]
fn single_series_cases() {
    assert!(cc(&table(&[OK; 4]), 0, 4 * STEP).is_empty());
    let c = one(cc(&table(&[OK, UNKNOWN, OK]), 0, 3 * STEP));
    assert_eq!(cs(&c), ("untrusted_data", Severity::BlocksClaim));
    assert!(cc(&table(&[OK, OK, UNKNOWN]), 0, 2 * STEP).is_empty());
    let c = one(cc(&table(&[EMPTY, EMPTY, OK]), 0, 3 * STEP));
    assert_eq!(c.severity, Severity::BlocksClaim);
    let c = one(cc(&table(&[EMPTY, OK, OK, OK]), 0, 4 * STEP));
    assert_eq!(cs(&c), ("missing_data", Severity::Warn));
    let c = one(cc(&table(&[OK; 3]), 10 * STEP, 12 * STEP));
    assert_eq!(cs(&c), ("missing_data", Severity::BlocksClaim));
    let c = one(cc(&table(&[ABSENT, ABSENT, OK]), 0, 2 * STEP));
    assert_eq!(cs(&c), ("missing_data", Severity::BlocksClaim));
    assert!(cc(&table(&[OK, OK]), 70_000, 110_000).is_empty());
    let c = one(cc(&table(&[OK]), STEP, 2 * STEP));
    assert_eq!(c.severity, Severity::BlocksClaim);
}

fn pods() -> Vec<String> {
    (0..20).map(|i| format!("p{i:02}")).collect()
}

fn fleet_labels() -> EvidenceLabels {
    pods()
        .into_iter()
        .map(|p| {
            let lb: BTreeMap<String, String> =
                [("job".to_string(), "api".to_string()), ("pod".to_string(), p.clone())].into();
            (p, lb)
        })
        .collect()
}

fn rejoin_flags(states: &[State]) -> Vec<u16> {
    let mut flags = vec![0u16; states.len()];
    let mut i = 0;
    while i < states.len() {
        let mut j = i;
        while j < states.len() && states[j] == EMPTY {
            j += 1;
        }
        let bounded = j > i && i > 0 && j < states.len() && states[i - 1] == OK && states[j] == OK;
        if bounded && (j - i) as i64 * STEP >= LONG_GAP_MS {
            for f in &mut flags[i..j] {
                *f = Flag::LEFT_AND_REJOINED;
            }
        }
        i = j.max(i + 1);
    }
    flags
}

fn fleet(special: &[(&str, Vec<State>)]) -> Vec<StateRow> {
    let sp: HashMap<&str, &Vec<State>> = special.iter().map(|(p, s)| (*p, s)).collect();
    let ok = vec![OK; N];
    let mut rows = vec![];
    for p in pods() {
        let states = sp.get(p.as_str()).copied().unwrap_or(&ok);
        for (i, (s, f)) in states.iter().zip(rejoin_flags(states)).enumerate() {
            rows.push(StateRow {
                ts_ms: (i as i64 + 1) * STEP,
                series_id: p.clone(),
                observed: if *s == OK { 4.0 } else { 0.0 },
                expected: 4.0,
                state: s.code(),
                flags: f,
            });
        }
    }
    rows
}

fn run(spec: &[(State, usize)]) -> Vec<State> {
    spec.iter().flat_map(|(s, n)| std::iter::repeat_n(*s, *n)).collect()
}

fn silent() -> Vec<State> {
    run(&[(OK, 5), (EMPTY, 20), (OK, 5)])
}

const W: (i64, i64) = (5 * STEP, 25 * STEP);

fn chk(rows: &[StateRow], selector: &str, window: (i64, i64)) -> Vec<Caveat> {
    claim_coverage(
        rows,
        window.0,
        window.1,
        STEP,
        Some(&fleet_labels()),
        Some(selector),
        Some("up"),
        &[],
    )
}

fn codes(out: Vec<Caveat>) -> BTreeMap<String, Caveat> {
    out.into_iter().map(|c| (c.code.clone(), c)).collect()
}

fn series(c: &Caveat) -> Vec<&str> {
    c.where_
        .as_ref()
        .unwrap()
        .series
        .as_ref()
        .unwrap()
        .iter()
        .map(String::as_str)
        .collect()
}

#[test]
fn claim_on_a_silent_pod_blocks_and_on_a_healthy_one_passes() {
    let states = fleet(&[("p03", silent())]);
    let c = one(chk(&states, r#"up{pod="p03"}"#, W));
    assert!(c.severity == Severity::BlocksClaim && c.message.contains(r#"pod="p03"} has no samples"#));
    assert!(c.message.contains("left and rejoined"));
    assert!(chk(&states, r#"up{pod="p04"}"#, W).is_empty());
}

#[test]
fn fleet_claim_with_two_silent_pods_warns_naming_both() {
    let out = codes(chk(
        &fleet(&[("p03", silent()), ("p11", silent())]),
        r#"up{job="api"}"#,
        W,
    ));
    let c = &out["missing_data"];
    assert!(c.severity == Severity::Warn && c.message.starts_with("2 of 20 series"));
    assert!(c.message.contains(r#"{pod="p03"}"#) && c.message.contains(r#"{pod="p11"}"#));
    assert_eq!(series(c), ["p03", "p11"]);
    assert!(!out.contains_key("membership"));
}

#[test]
fn fleet_claim_with_most_pods_silent_blocks() {
    let p = pods();
    let sp: Vec<(&str, Vec<State>)> = p[..11].iter().map(|s| (s.as_str(), silent())).collect();
    let c = one(chk(&fleet(&sp), "up", W));
    assert!(c.severity == Severity::BlocksClaim && c.message.starts_with("11 of 20 series"));
    assert!(c.message.contains("and 1 more"));
    let out = chk(&fleet(&sp[..10]), "up", W);
    assert!(!out.is_empty() && out.iter().all(|c| c.severity == Severity::Warn));
}

#[test]
fn late_born_and_early_ended_pods_are_not_missing_in_a_fleet_claim() {
    let born = run(&[(ABSENT, 10), (OK, 20)]);
    let ended = run(&[(OK, 15), (EMPTY, 15)]);
    let c = one(chk(&fleet(&[("p01", born), ("p02", ended)]), "up", W));
    assert_eq!(cs(&c), ("membership", Severity::Warn));
    assert!(
        c.message
            .contains("no samples before 1970-01-01T00:11:00+00:00 in this evidence")
    );
    assert!(c.message.contains("may not have existed yet"));
    assert!(c.message.contains("no samples since 1970-01-01T00:15:00+00:00"));
    assert!(c.message.contains("may return after the window"));
    assert!(c.message.contains("count by (pod) (up)"));
    assert_eq!(series(&c), ["p01", "p02"]);
}

#[test]
fn short_edge_silences_are_missing_data_not_membership() {
    for short in [run(&[(OK, 27), (EMPTY, 3)]), run(&[(ABSENT, 3), (OK, 27)])] {
        let out = codes(chk(&fleet(&[("p02", short)]), "up", (0, N as i64 * STEP)));
        assert!(!out.contains_key("membership"));
        assert!(
            out["missing_data"]
                .message
                .starts_with("1 of 20 series have fewer samples")
        );
    }
}

#[test]
fn single_pod_claim_counts_time_outside_its_samples_as_unobserved() {
    let ended = run(&[(OK, 8), (EMPTY, 22)]);
    let c = one(chk(&fleet(&[("p02", ended)]), r#"up{pod="p02"}"#, W));
    assert!(c.severity == Severity::BlocksClaim && c.message.contains("no samples since"));
    assert!(
        c.message
            .contains("To tell, check whether it has samples over a wider window")
    );
    assert!(c.message.contains(r#"count by (pod) (up{pod="p02"})"#));
    let born = run(&[(ABSENT, 20), (OK, 10)]);
    let c = one(chk(&fleet(&[("p01", born)]), r#"up{pod="p01"}"#, W));
    assert!(c.severity == Severity::BlocksClaim && c.message.contains("no samples before"));
    assert!(!c.message.contains("missing") && !c.message.contains("born"));
}

#[test]
fn unknown_on_another_pod_does_not_block_a_single_pod_claim() {
    let states = fleet(&[("p07", run(&[(OK, 10), (UNKNOWN, 5), (OK, 15)]))]);
    assert!(chk(&states, r#"up{pod="p01"}"#, W).is_empty());
    let c = one(chk(&states, r#"up{pod="p07"}"#, W));
    assert_eq!(cs(&c), ("untrusted_data", Severity::BlocksClaim));
    let c = one(chk(&states, "up", W));
    assert_eq!(cs(&c), ("untrusted_data", Severity::Warn));
    assert!(c.message.contains(r#"{pod="p07"}"#));
}

#[test]
fn unknown_before_the_first_sample_on_every_pod_blocks_a_fleet_claim() {
    let p = pods();
    let head = run(&[(UNKNOWN, 10), (OK, 20)]);
    let sp: Vec<(&str, Vec<State>)> = p.iter().map(|s| (s.as_str(), head.clone())).collect();
    let c = one(chk(&fleet(&sp), "up", (0, N as i64 * STEP)));
    assert_eq!(cs(&c), ("untrusted_data", Severity::BlocksClaim));
    assert!(c.message.starts_with("20 of 20 series"));
}

#[test]
fn selector_reading() {
    let out = codes(chk(
        &fleet(&[("p03", silent())]),
        r#"up{pod="p03"} / on(pod) other{pod="p03"}"#,
        W,
    ));
    assert!(
        out["missing_data"]
            .message
            .starts_with(r#"{job="api", pod="p03"} has no samples"#)
    );
    assert!(!out.contains_key("scope_undetermined"));
    let sel = r#"label_replace(up{pod="p03"}, "x", "$1", "pod", "(.*)")"#;
    let out = codes(chk(&fleet(&[("p03", silent())]), sel, W));
    assert!(out["missing_data"].message.starts_with("1 of 20 series"));
    let note = &out["scope_undetermined"];
    assert!(note.severity == Severity::Warn && note.message.starts_with("scope undetermined"));
    assert!(note.message.contains("checked over every evidence series"));
}

#[test]
fn selector_notes_survive_clean_data() {
    let agg: EvidenceLabels = [("j".to_string(), [("job".to_string(), "api".to_string())].into())].into();
    let states = [StateRow {
        ts_ms: STEP,
        series_id: "j".into(),
        observed: 4.0,
        expected: 4.0,
        state: 0,
        flags: 0,
    }];
    let out = codes(claim_coverage(
        &states,
        0,
        STEP,
        STEP,
        Some(&agg),
        Some(r#"up{pod="p03"}"#),
        None,
        &[],
    ));
    assert_eq!(out.keys().collect::<Vec<_>>(), ["claim_scope", "labels_unchecked"]);
    let c = &out["claim_scope"];
    assert_eq!(c.severity, Severity::Warn);
    assert!(c.message.contains(r#"pod="p03" not applied"#) && c.message.contains("__name__"));
}

#[test]
fn selector_matching_no_evidence_series_blocks() {
    let f = fleet(&[]);
    let c = one(chk(&f, r#"up{pod="nope"}"#, W));
    assert_eq!(cs(&c), ("scope_mismatch", Severity::BlocksClaim));
    let c = one(chk(&f, r#"down{pod="p01"}"#, W));
    assert_eq!(cs(&c), ("metric_mismatch", Severity::BlocksClaim));
    assert!(c.message.contains("metric 'up'"));
    assert_eq!(one(chk(&f, "rate(down[5m])", W)).code, "metric_mismatch");
    assert_eq!(one(chk(&f, "down OFFSET 5m", W)).code, "metric_mismatch");
    let c = one(claim_coverage(
        &f,
        W.0,
        W.1,
        STEP,
        Some(&fleet_labels()),
        Some(r#"up{pod="nope"}"#),
        None,
        &[],
    ));
    assert_eq!(c.code, "scope_mismatch");
}

#[test]
fn selector_forms() {
    let states = fleet(&[("p03", silent())]);
    for sel in [
        r#"rate(up{pod=~"p0[4-9]"}[5m])"#,
        r#"sum by (pod) (rate(up{pod!="p03"}[5m]))"#,
        r#"up{pod!="p03"} offset 5m"#,
        r#"max_over_time(up{pod!="p03"}[10m:1m])"#,
        r#"up{pod!="p03"} @ 1700000000"#,
        r#"up{pod!="p03", zone=~".*"}"#,
        r#"up{pod!="p03", zone!="x"}"#,
    ] {
        assert!(chk(&states, sel, W).is_empty(), "{sel}");
    }
    assert_eq!(chk(&states, r#"up{pod=~"p0"}"#, W)[0].code, "scope_mismatch");
    let c = one(chk(&states, r#"up{pod!~"p0[0-24-9]|p1."}"#, W));
    assert_eq!(c.severity, Severity::BlocksClaim);
    let out = codes(chk(&states, r#"up{pod="p03", zone="eu"}"#, W));
    assert_eq!(out["missing_data"].severity, Severity::BlocksClaim);
    assert!(out["claim_scope"].message.contains("zone"));
}

#[test]
fn long_mid_gap_reads_as_left_and_rejoined() {
    let all = (0, N as i64 * STEP);
    let gap = run(&[(OK, 8), (EMPTY, 6), (OK, 16)]);
    let c = one(chk(&fleet(&[("p05", gap.clone())]), r#"up{pod="p05"}"#, all));
    assert_eq!(c.severity, Severity::Warn);
    assert!(
        c.message.contains(
            "left and rejoined: no samples for 6m (1970-01-01T00:08:00+00:00\u{2013}1970-01-01T00:14:00+00:00)"
        )
    );
    assert!(!c.message.contains("not distinguished"));
    let short = run(&[(OK, 8), (EMPTY, 2), (OK, 20)]);
    let c = one(chk(&fleet(&[("p05", short)]), r#"up{pod="p05"}"#, all));
    assert!(!c.message.contains("rejoined"));
    let out = chk(&fleet(&[("p05", gap)]), "up", all);
    assert_eq!(out.len(), 2);
    assert!(out[0].message.starts_with("1 of 20 series have fewer samples"));
    assert!(out[1].code == "left_and_rejoined" && out[1].message.starts_with("Series that left and rejoined"));
    assert_eq!(series(&out[1]), ["p05"]);
}

#[test]
fn series_first_seen_after_the_window_is_named_not_dropped() {
    let late = run(&[(ABSENT, 27), (OK, 3)]);
    let c = one(chk(&fleet(&[("p09", late)]), "up", W));
    assert!(c.code == "membership" && series(&c) == ["p09"]);
    assert!(
        c.message
            .contains(r#"{pod="p09"}: no samples before 1970-01-01T00:28:00+00:00 in this evidence"#)
    );
}
