//! Behaviour tests ported from `tests/unit/test_bucket_state.py`, `test_left_and_rejoined.py`,
//! `test_bucket_state_algebra.py` and `test_caveats.py` (the fixtures check exact equality; these
//! name the behaviours).

use std::collections::HashMap;

use tn_model::bucket_state::{
    ComputeOptions, Flag, LONG_GAP_MS, Mode, REJOIN_INTERVALS, State, StateRow, coarsen, compute,
    grid, merge, supplied,
};
use tn_model::caveats::{Where, from_bucket_state, runs};
use tn_model::series::{Bucket, FailedSpan};

const STEP: i64 = 60_000;
const RES: i64 = 15_000;

fn bucket(ts: i64, sid: &str, avg: Option<f64>, count: i64) -> Bucket {
    Bucket {
        ts_ms: ts,
        series_id: sid.into(),
        avg,
        min: avg,
        max: avg,
        count: Some(count),
    }
}

fn opts(end_buckets: i64, mode: Mode) -> ComputeOptions {
    ComputeOptions::new(STEP, end_buckets * STEP, STEP, RES, mode)
}

fn run(rows: &[(i64, i64)], end: i64) -> Vec<StateRow> {
    let b: Vec<Bucket> = rows
        .iter()
        .map(|&(t, c)| bucket(t * STEP, "a", Some(1.0), c))
        .collect();
    compute(&b, &["a".to_string()], &opts(end, Mode::Samples)).unwrap()
}

fn states(rows: &[StateRow], sid: &str) -> Vec<State> {
    rows.iter()
        .filter(|r| r.series_id == sid)
        .map(|r| State::from_code(r.state).unwrap())
        .collect()
}

fn flagged(rows: &[StateRow], flag: u16) -> Vec<bool> {
    rows.iter().map(|r| r.flags & flag != 0).collect()
}

use State::*;

#[test]
fn grid_is_inclusive_and_step_aligned() {
    assert_eq!(grid(STEP + 1, 3 * STEP, STEP), vec![2 * STEP, 3 * STEP]);
}

#[test]
fn full_buckets_are_ok_and_one_sample_of_jitter_is_tolerated() {
    let out = run(
        &(1..6)
            .map(|t| (t, if t != 3 { 4 } else { 3 }))
            .collect::<Vec<_>>(),
        5,
    );
    assert_eq!(states(&out, "a"), vec![Ok; 5]);
}

#[test]
fn two_of_four_samples_is_partial() {
    let out = run(
        &(1..6)
            .map(|t| (t, if t == 2 { 2 } else { 4 }))
            .collect::<Vec<_>>(),
        5,
    );
    assert_eq!(states(&out, "a")[1], Partial);
}

#[test]
fn hole_is_empty_and_leading_absence_is_absent() {
    let out = run(&[(3, 4), (5, 4)], 5);
    assert_eq!(states(&out, "a"), vec![Absent, Absent, Ok, Empty, Ok]);
}

#[test]
fn trailing_silence_is_empty_not_absent() {
    assert_eq!(states(&run(&[(1, 4), (2, 4)], 5), "a")[2..], [Empty; 3]);
}

#[test]
fn failed_span_is_unknown_with_zero_observed() {
    let b: Vec<Bucket> = (1..6)
        .map(|t| bucket(t * STEP, "a", Some(1.0), 4))
        .collect();
    let mut o = opts(5, Mode::Samples);
    o.failed = vec![FailedSpan {
        start_ms: 2 * STEP,
        end_ms: 3 * STEP,
        reason: "timeout".into(),
    }];
    let out = compute(&b, &["a".into()], &o).unwrap();
    assert_eq!(states(&out, "a"), vec![Ok, Unknown, Unknown, Ok, Ok]);
    assert_eq!(out[1].observed, 0.0);
    assert_eq!(out[1].expected, 0.0);
}

#[test]
fn presence_mode_uses_non_null_values() {
    let b = vec![
        bucket(STEP, "a", Some(1.0), 0),
        bucket(2 * STEP, "a", None, 7),
        bucket(3 * STEP, "a", Some(2.0), 0),
    ];
    let out = compute(&b, &["a".into()], &opts(3, Mode::Presence)).unwrap();
    assert_eq!(states(&out, "a"), vec![Ok, Empty, Ok]);
}

#[test]
fn series_never_seen_is_empty_everywhere_and_rows_sort_by_series() {
    let b = vec![bucket(STEP, "a", Some(1.0), 4)];
    let out = compute(&b, &["b".into(), "a".into()], &opts(2, Mode::Samples)).unwrap();
    assert_eq!(
        out.iter().map(|r| r.series_id.as_str()).collect::<Vec<_>>(),
        ["a", "a", "b", "b"]
    );
    assert_eq!(states(&out, "b"), vec![Empty, Empty]);
}

#[test]
fn empty_inputs() {
    let mut o = opts(1, Mode::Samples);
    o.end_ms = STEP - 1;
    assert!(compute(&[], &["a".into()], &o).unwrap().is_empty());
    assert!(
        compute(&[], &[], &opts(1, Mode::Samples))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn expected_follows_the_series_not_the_configured_resolution() {
    let out = run(&(1..6).map(|t| (t, 1)).collect::<Vec<_>>(), 5);
    assert_eq!(states(&out, "a"), vec![Ok; 5]);
    assert!(out.iter().all(|r| r.expected == 1.0));
    let out = run(&[(1, 1), (2, 1), (4, 1), (5, 1)], 5);
    assert_eq!(states(&out, "a"), vec![Ok, Ok, Empty, Ok, Ok]);
}

#[test]
fn rate_change_flags_the_half_that_is_not_the_baseline() {
    let rows: Vec<(i64, i64)> = [4, 4, 4, 4, 1, 1, 1, 1]
        .iter()
        .enumerate()
        .map(|(i, c)| (i as i64 + 1, *c))
        .collect();
    let out = run(&rows, 8);
    assert_eq!(
        flagged(&out, Flag::INTERVAL_CHANGE),
        [vec![false; 4], vec![true; 4]].concat()
    );
    assert_eq!(states(&out, "a"), [vec![Ok; 4], vec![Partial; 4]].concat());
}

#[test]
fn alternating_low_counts_are_steady_not_a_rate_change() {
    let rows: Vec<(i64, i64)> = (1..=10)
        .map(|t| (t, if t % 2 == 1 { 2 } else { 1 }))
        .collect();
    assert!(
        !flagged(&run(&rows, 10), Flag::INTERVAL_CHANGE)
            .iter()
            .any(|&b| b)
    );
}

#[test]
fn duplicate_series_ts_rows_are_refused() {
    let b = vec![
        bucket(STEP, "a", Some(1.0), 4),
        bucket(STEP, "a", Some(2.0), 4),
    ];
    let err = compute(&b, &["a".into()], &opts(2, Mode::Samples)).unwrap_err();
    assert_eq!(
        err.0,
        "bucket_state needs one row per (series_id, ts_ms); 1 bucket(s) are repeated, e.g. ('a', 60000)"
    );
}

#[test]
fn slots_need_presence_mode() {
    let mut o = opts(2, Mode::Samples);
    o.slots = Some(vec![STEP]);
    assert!(
        compute(&[], &["a".into()], &o)
            .unwrap_err()
            .0
            .contains("need mode='presence'")
    );
}

#[test]
fn stale_ended_series_reads_suspect_after_its_last_sample() {
    let b: Vec<Bucket> = (1..=3)
        .map(|t| bucket(t * STEP, "a", Some(1.0), 4))
        .collect();
    let mut o = opts(6, Mode::Samples);
    o.stale_ended = vec!["a".into()];
    let out = compute(&b, &["a".into()], &o).unwrap();
    assert_eq!(
        states(&out, "a"),
        vec![Ok, Ok, Ok, Suspect, Suspect, Suspect]
    );
    assert_eq!(
        flagged(&out, Flag::STALE_MARKER),
        [vec![false; 3], vec![true; 3]].concat()
    );
    let co = coarsen(&out, 3 * STEP);
    assert_eq!(states(&co, "a"), vec![Ok, Suspect]);
}

#[test]
fn reset_and_post_gap_flags_keep_the_state() {
    let b: Vec<Bucket> = [1, 2, 4, 5, 6]
        .iter()
        .map(|&t| bucket(t * STEP, "a", Some(1.0), 4))
        .collect();
    let mut o = opts(6, Mode::Samples);
    o.reset_cells = vec![("a".into(), 2 * STEP)];
    o.post_gap_buckets = 2;
    let out = compute(&b, &["a".into()], &o).unwrap();
    assert_eq!(states(&out, "a"), vec![Ok, Ok, Empty, Ok, Ok, Ok]);
    assert_eq!(
        flagged(&out, Flag::RESET),
        [false, true, false, false, false, false]
    );
    assert_eq!(
        flagged(&out, Flag::POST_GAP),
        [false, false, false, true, true, false]
    );
}

#[test]
fn long_mid_window_gap_bounded_by_samples_is_left_and_rejoined() {
    assert_eq!((LONG_GAP_MS, REJOIN_INTERVALS), (300_000, 5));
    let series = |missing: std::ops::Range<i64>| -> Vec<(i64, i64)> {
        (1..=30)
            .filter(|t| !missing.contains(t))
            .map(|t| (t, 4))
            .collect()
    };
    let rejoined = |out: &[StateRow]| -> Vec<i64> {
        out.iter()
            .enumerate()
            .filter(|(_, r)| r.flags & Flag::LEFT_AND_REJOINED != 0)
            .map(|(i, _)| i as i64 + 1)
            .collect()
    };
    let out = run(&series(10..17), 30);
    assert_eq!(states(&out, "a")[9..16], [Empty; 7]);
    assert_eq!(rejoined(&out), (10..17).collect::<Vec<_>>());
    assert_eq!(
        rejoined(&run(&series(10..15), 30)),
        (10..15).collect::<Vec<_>>()
    );
    assert!(rejoined(&run(&series(10..14), 30)).is_empty());
    let cav = from_bucket_state(&out, &HashMap::new(), STEP, &[]);
    assert!(cav.iter().any(|c| {
        c.code == "left_and_rejoined"
            && c.message
                .starts_with("a left and rejoined: no samples for 7m (")
    }));
}

#[test]
fn coarsen_and_merge_follow_states() {
    let row = |ts: i64, sid: &str, obs: f64, st: State, flags: u16| StateRow {
        ts_ms: ts,
        series_id: sid.into(),
        observed: obs,
        expected: if st == Unknown { 0.0 } else { 4.0 },
        state: st.code(),
        flags,
    };
    let fine = vec![
        row(60_000, "a", 4.0, Ok, 0),
        row(120_000, "a", 0.0, Empty, 0),
        row(60_000, "b", 0.0, Absent, 0),
        row(120_000, "b", 0.0, Unknown, Flag::CADENCE),
    ];
    let co = coarsen(&fine, 120_000);
    assert_eq!(states(&co, "a"), vec![Partial]);
    assert_eq!(states(&co, "b"), vec![Unknown]);
    assert_eq!((co[0].observed, co[0].expected), (4.0, 8.0));
    let g: HashMap<String, String> = [("a".into(), "g".into()), ("b".into(), "g".into())].into();
    let m = merge(&fine, &g);
    assert_eq!(m.len(), 2);
    assert_eq!(
        (m[0].alive, m[0].reporting, State::from_code(m[0].state)),
        (1, 1, Some(Ok))
    );
    // a cadence unknown next to an EMPTY member: nothing reports, so unknown
    assert_eq!(
        (m[1].alive, m[1].reporting, State::from_code(m[1].state)),
        (2, 0, Some(Unknown))
    );
    assert_eq!(m[1].silent, vec!["a".to_string()]);
}

#[test]
fn supplied_data_states_and_caveat() {
    let b = vec![
        bucket(60_000, "a", Some(1.0), 1),
        bucket(180_000, "a", Some(f64::NAN), 1),
    ];
    let out = supplied(&b, &["a".into()], &[60_000, 120_000, 180_000]);
    assert_eq!(states(&out, "a"), vec![Ok, Empty, Ok]);
    assert!(out.iter().all(|r| r.flags == Flag::SUPPLIED));
    let cav = from_bucket_state(&out, &HashMap::new(), 60_000, &[]);
    assert_eq!(
        cav[0].message,
        "a: no value supplied at 1 of 3 steps (n=2, missing=1)."
    );
    assert_eq!(
        cav[0].where_,
        Some(Where {
            spans: Some(vec![(60_000, 120_000)]),
            series: Some(vec!["a".into()])
        })
    );
    assert_eq!(cav[0].source, "supplied");
}

#[test]
fn untrusted_caveat_cites_its_failures() {
    let b: Vec<Bucket> = (1..6)
        .map(|t| bucket(t * STEP, "a", Some(1.0), 4))
        .collect();
    let mut o = opts(5, Mode::Samples);
    o.failed = vec![FailedSpan {
        start_ms: 2 * STEP,
        end_ms: 3 * STEP,
        reason: "TimeoutError: slow".into(),
    }];
    let out = compute(&b, &["a".into()], &o).unwrap();
    let cav = from_bucket_state(&out, &HashMap::new(), STEP, &o.failed);
    assert_eq!(cav[0].code, "untrusted_data");
    assert_eq!(cav[0].message, "Data unknown for 2m (TimeoutError: slow).");
    let j = cav[0].to_json();
    assert_eq!(j["where"]["spans"], serde_json::json!([[60_000, 180_000]]));
    assert!(j["where"]["series"].is_null());
    assert_eq!(runs(&[180_000, 120_000], STEP), vec![(60_000, 180_000)]);
}
