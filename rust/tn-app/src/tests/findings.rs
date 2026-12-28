//! Findings: a cited op statistic's variation source (was tests/unit/test_statistic_sources.py
//! and test_source_integrity.py; beads tcfz, i6y5), claim coverage refusals (the coverage half
//! of test_workspace_service.py), data the caller typed in, and cause_hint
//! (test_cause_hint.py, bead t75).

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use tn_model::evidence_discipline::derive_sources;
use tn_model::series::{Bucket, FetchResult, SeriesRow};
use tn_model::time::TimeRange;

use super::kit::*;
use crate::App;
use crate::dataset_store::{self, PutOptions};
use crate::findings::{cause_hint, statistic_sources};
use crate::uncertainty::record_statistics;

const LITTLES_METHOD: &str = "Little's law L = lambda W over the whole range: ratio of the measured mean \
                              concurrency to arrival rate times mean latency";
const BACKLOG_METHOD: &str = "backlog growth window promoted by check_littles_law (arrivals outpace \
                              departures)";
const TRANSIENT_METHOD: &str = "relative discrepancy L / (lambda W) - 1 of a transient window, measurement \
                                interval; source: special cause";

fn st(dataset: &str, name: &str, value: f64, method: &str, source: Option<&str>) -> Map<String, Value> {
    let mut m = json!({"kind": "statistic", "dataset": dataset, "name": name, "value": value,
                       "interval": null, "method": method, "params": {}});
    if let Some(s) = source {
        m["source"] = json!(s);
    }
    m.as_object().unwrap().clone()
}

fn set(xs: &[&str]) -> Option<BTreeSet<String>> {
    Some(xs.iter().map(|s| s.to_string()).collect())
}

fn sources(app: &App, dataset: &str, name: &str, method: &str, value: f64) -> Option<BTreeSet<String>> {
    statistic_sources(app, dataset, name, method, value).unwrap()
}

/// What check_littles_law (1m windows) emitted on d4 in eval round 4's overload_spike run: the
/// whole-range ratio consistent (measurement system), the load peak promoted (backlog growth,
/// special cause), the drain a transient window (special cause).
fn littles(name: &str) -> std::sync::Arc<App> {
    let app = open(name);
    record_statistics(
        &app,
        &[
            st(
                "d4",
                "littles_law_ratio",
                1.005,
                LITTLES_METHOD,
                Some("measurement_system"),
            ),
            st(
                "d4",
                "littles_law_backlog_growth",
                393.0,
                BACKLOG_METHOD,
                Some("special_cause"),
            ),
            st(
                "d4",
                "littles_law_transient",
                0.3601,
                TRANSIENT_METHOD,
                Some("special_cause"),
            ),
        ],
    )
    .unwrap();
    app
}

#[test]
fn a_shortened_method_still_finds_the_ops_source() {
    let app = littles("fs-short");
    assert_eq!(
        sources(&app, "d4", "littles_law_backlog_growth", "check_littles_law", 393.0),
        set(&["special_cause"])
    );
    assert_eq!(
        sources(&app, "d4", "littles_law_transient", "", 0.3601),
        set(&["special_cause"])
    );
    assert_eq!(
        sources(&app, "d4", "littles_law_ratio", "Littles law", 1.005),
        set(&["measurement_system"])
    );
}

#[test]
fn never_emitted_is_untraced() {
    let app = littles("fs-never");
    assert_eq!(sources(&app, "d4", "mean", "check_littles_law", 1.0), None);
    assert_eq!(sources(&app, "d5", "littles_law_ratio", LITTLES_METHOD, 1.005), None);
}

#[test]
fn the_cited_value_picks_among_windows_then_the_method_breaks_ties() {
    let app = littles("fs-ties");
    record_statistics(
        &app,
        &[st(
            "d4",
            "littles_law_transient",
            0.12,
            TRANSIENT_METHOD,
            Some("common_cause"),
        )],
    )
    .unwrap();
    assert_eq!(
        sources(&app, "d4", "littles_law_transient", "x", 0.3601),
        set(&["special_cause"])
    );
    assert_eq!(
        sources(&app, "d4", "littles_law_transient", "x", 0.36),
        set(&["special_cause"]),
        "cited at the precision shown"
    );
    assert_eq!(
        sources(&app, "d4", "littles_law_transient", "x", 0.12),
        set(&["common_cause"])
    );
    // a value no window gave: every window's source, so the ops disagree
    assert_eq!(
        sources(&app, "d4", "littles_law_transient", "x", 0.5),
        set(&["common_cause", "special_cause"])
    );
    // two ops, same (dataset, name, value): the method (normalised) breaks the tie
    record_statistics(
        &app,
        &[st("d4", "littles_law_ratio", 1.005, "another op", Some("undetermined"))],
    )
    .unwrap();
    assert_eq!(
        sources(&app, "d4", "littles_law_ratio", "  ANOTHER   op ", 1.005),
        set(&["undetermined"])
    );
    assert_eq!(
        sources(&app, "d4", "littles_law_ratio", "check_littles_law", 1.005),
        set(&["measurement_system", "undetermined"])
    );
}

// source integrity (bead i6y5; principle 16, spec 5.4: undetermined is never upgraded) ---------

const SHIFT_METHOD: &str = "CUSUM changepoint (Kolmogorov null, AR(1) long-run sigma), 99% interval";
const DEPARTURE_METHOD: &str = "departure from zero (Poisson and clustered models)";

fn stat(name: &str, value: f64, iv: [f64; 2], method: &str, source: Option<&str>) -> Value {
    let mut m = json!({"kind": "statistic", "dataset": "d1", "name": name, "value": value,
                       "interval": iv, "method": method, "params": {}});
    if let Some(s) = source {
        m["source"] = json!(s);
    }
    m
}

fn shift() -> Value {
    stat("level_shift", 0.324, [0.29, 0.36], SHIFT_METHOD, Some("special_cause"))
}
fn departure() -> Value {
    stat(
        "departure_from_zero",
        0.05,
        [0.01, 0.09],
        DEPARTURE_METHOD,
        Some("undetermined"),
    )
}
fn sigma() -> Value {
    stat(
        "spc_sigma",
        0.004,
        [0.003, 0.005],
        "1.4826 MAD of baseline deviations",
        Some("common_cause"),
    )
}
fn level() -> Value {
    stat("mean", 0.31, [0.3, 0.32], "mean over the window", None) // an op's level: no source
}

fn relabel(v: &Value, source: Option<&str>) -> Value {
    let mut v = v.clone();
    v.as_object_mut().unwrap().remove("source");
    if let Some(s) = source {
        v["source"] = json!(s);
    }
    v
}

fn ops(name: &str, emitted: &[Value]) -> std::sync::Arc<App> {
    let app = open(name);
    let maps: Vec<Map<String, Value>> = emitted.iter().map(|v| v.as_object().unwrap().clone()).collect();
    record_statistics(&app, &maps).unwrap();
    app
}

fn derive(app: &App, ev: &[Value]) -> Result<(Vec<Value>, Vec<Value>), String> {
    let mut lookup = |st: &Value| {
        statistic_sources(
            app,
            &s(&st["dataset"]),
            &s(&st["name"]),
            st["method"].as_str().unwrap_or(""),
            st["value"].as_f64().unwrap(),
        )
        .unwrap()
    };
    derive_sources(ev, &mut lookup)
}

fn flags(f: &[Value]) -> Vec<(String, String)> {
    f.iter().map(|x| (s(&x["flag"]), s(&x["source"]))).collect()
}

#[test]
fn an_upgrade_of_the_ops_undetermined_is_refused() {
    let app = ops("si-upgrade", &[shift(), departure(), sigma(), level()]);
    let m = derive(&app, &[relabel(&departure(), Some("special_cause"))]).unwrap_err();
    assert!(m.contains("source_relabelled"), "{m}");
    assert!(
        m.contains("cited source special_cause") && m.contains("labelled it undetermined"),
        "{m}"
    );
    assert!(
        m.contains("departure from zero"),
        "the op's model, so the caller sees why: {m}"
    );
    assert!(
        m.contains("without source") && m.contains("source undetermined"),
        "the two ways out: {m}"
    );
}

#[test]
fn swapping_a_label_is_refused_too() {
    let app = ops("si-swap", &[shift(), departure(), sigma(), level()]);
    let m = derive(&app, &[relabel(&sigma(), Some("special_cause"))]).unwrap_err();
    assert!(m.contains("labelled it common_cause"), "{m}");
    let m = derive(&app, &[relabel(&shift(), Some("common_cause"))]).unwrap_err();
    assert!(m.contains("labelled it special_cause"), "{m}");
}

#[test]
fn the_ops_own_label_is_accepted_as_cited() {
    let app = ops("si-own", &[shift(), departure(), sigma(), level()]);
    let (ev, f) = derive(&app, &[shift(), departure()]).unwrap();
    assert_eq!(
        ev.iter().map(|e| s(&e["source"])).collect::<Vec<_>>(),
        ["special_cause", "undetermined"]
    );
    assert!(f.is_empty());
    // cited at the precision shown, with a shortened method: still the op's statistic
    let mut short = shift();
    short["value"] = json!(0.32);
    short["method"] = json!("analyze");
    assert!(derive(&app, &[short]).unwrap().1.is_empty());
}

#[test]
fn a_downgrade_to_undetermined_is_kept_and_flagged() {
    let app = ops("si-down", &[shift(), departure(), sigma(), level()]);
    let (ev, f) = derive(&app, &[relabel(&shift(), Some("undetermined"))]).unwrap();
    assert_eq!(ev[0]["source"], json!("undetermined"));
    assert_eq!(flags(&f), [("source_downgraded".into(), "undetermined".into())]);
    assert!(s(&f[0]["message"]).contains("labelled it special_cause"));
}

#[test]
fn a_label_no_op_stands_behind_is_flagged_unverified() {
    let app = ops("si-unverified", &[shift(), departure(), sigma(), level()]);
    let untraced = stat("error_share", 0.95, [0.9, 0.99], "by eye", Some("special_cause"));
    let (ev, f) = derive(&app, std::slice::from_ref(&untraced)).unwrap();
    assert_eq!(ev[0]["source"], json!("special_cause"));
    assert_eq!(flags(&f), [("source_unverified".into(), "special_cause".into())]);
    // an op that attributes no variation to a statistic (a level) backs no label either
    let (_, f) = derive(&app, &[relabel(&level(), Some("special_cause"))]).unwrap();
    assert_eq!(flags(&f).len(), 1);
    assert_eq!(flags(&f)[0].0, "source_unverified");
    // undetermined says nothing it could not back
    assert!(
        derive(&app, &[relabel(&untraced, Some("undetermined"))])
            .unwrap()
            .1
            .is_empty()
    );
    assert!(
        derive(&app, &[relabel(&level(), Some("undetermined"))])
            .unwrap()
            .1
            .is_empty()
    );
}

#[test]
fn ops_disagreeing_leave_undetermined_the_only_label() {
    let mut other = relabel(&shift(), Some("common_cause"));
    other["method"] = json!("another op");
    let app = ops("si-disagree", &[shift(), other]);
    let mut cited = shift();
    cited["method"] = json!("x");
    let m = derive(&app, std::slice::from_ref(&cited)).unwrap_err();
    assert!(m.contains("different sources"), "{m}");
    let mut und = relabel(&shift(), Some("undetermined"));
    und["method"] = json!("x");
    assert!(derive(&app, &[und]).unwrap().1.is_empty());
    // the method names the op: its label is the one checked
    assert!(derive(&app, &[shift()]).unwrap().1.is_empty());
    // no source cited, the ops disagree: undetermined, with the reason
    let littles = littles("si-disagree-littles");
    record_statistics(
        &littles,
        &[st(
            "d4",
            "littles_law_ratio",
            1.005,
            "another op",
            Some("special_cause"),
        )],
    )
    .unwrap();
    let cited = json!({"kind": "statistic", "dataset": "d4", "name": "littles_law_ratio", "value": 1.005,
                       "interval": null, "method": "check_littles_law", "params": {}});
    let (_, f) = derive(&littles, &[cited]).unwrap();
    assert_eq!(flags(&f)[0].0, "source_undetermined");
    let msg = s(&f[0]["message"]);
    assert!(
        msg.contains("different sources (measurement_system, special_cause)"),
        "{msg}"
    );
}

#[test]
fn an_uncited_source_is_derived_from_the_op() {
    let app = littles("si-derived");
    let cite = |name: &str, value: f64| {
        json!({"kind": "statistic", "dataset": "d4", "name": name, "value": value, "interval": null,
               "method": "check_littles_law", "params": {}})
    };
    let ev = vec![
        json!({"kind": "panel", "panel": "p3"}),
        cite("littles_law_backlog_growth", 393.0),
        cite("littles_law_transient", 0.3601),
    ];
    let (ev, f) = derive(&app, &ev).unwrap();
    assert_eq!(
        ev.iter().map(|e| e.get("source").cloned()).collect::<Vec<_>>(),
        [None, Some(json!("special_cause")), Some(json!("special_cause"))]
    );
    assert_eq!(
        f.iter()
            .map(|x| (x["evidence"].clone(), s(&x["flag"])))
            .collect::<Vec<_>>(),
        [
            (json!(1), "source_derived".to_string()),
            (json!(2), "source_derived".to_string())
        ]
    );
}

// finding_create end to end -----------------------------------------------------------------

fn scope(start_ms: i64, end_ms: i64, selector: &str) -> Value {
    json!({"source": "default", "selector": selector, "step": "1m", "aggregation": "avg",
           "time_range": {"start_ms": start_ms, "end_ms": end_ms}})
}

fn objects_and_events(app: &App, wid: &str) -> (i64, i64) {
    (rows(app, "objects", wid), rows(app, "events", wid))
}

#[test]
fn finding_create_derives_sources_and_refuses_a_relabel_writing_nothing() {
    let app = open("fc-sources");
    let wid = bound(&app);
    let d = series(&app, &[]);
    let mut op = shift();
    op["dataset"] = json!(d);
    record_statistics(&app, &[op.as_object().unwrap().clone()]).unwrap();
    let mut cited = relabel(&op, None);
    cited["method"] = json!("analyze");
    let f = app
        .finding_create(
            &wid,
            json!({"claim": "up shifted", "scope": scope(0, 11 * STEP, "up"), "evidence": [cited]}),
            "claude",
        )
        .unwrap();
    assert_eq!(f["evidence"][0]["source"], json!("special_cause"));
    assert_eq!(f["source_flags"][0]["flag"], json!("source_derived"));
    assert_eq!(crate::findings::sources(&f), ["special_cause"]);
    let stored = app
        .ws(&wid, |con| crate::objects::get(con, "finding", &s(&f["id"])))
        .unwrap();
    assert_eq!(stored["evidence"][0]["source"], json!("special_cause"));

    let before = objects_and_events(&app, &wid);
    let bad = relabel(&op, Some("common_cause"));
    let m = invalid(app.finding_create(
        &wid,
        json!({"claim": "up shifted", "scope": scope(0, 11 * STEP, "up"), "evidence": [bad]}),
        "claude",
    ));
    assert!(
        m.contains("source_relabelled") && m.contains("labelled it special_cause"),
        "{m}"
    );
    assert_eq!(
        objects_and_events(&app, &wid),
        before,
        "a refused finding writes nothing"
    );
    let edges = app.ws(&wid, crate::evidence::graph_view).unwrap()["edges"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(edges, 1, "only the first finding's evidence edge");
}

/// Series i0 and i1 of `up` (a dataset's series labels carry no `__name__`), 1m buckets over two hours, 4 samples a bucket; `hole(series, ts)`
/// drops a bucket.
fn holey(app: &App, hole: impl Fn(&str, i64) -> bool) -> String {
    holey_expr(app, "up", r#"{"instance":"i0"}"#, r#"{"instance":"i1"}"#, hole)
}

fn holey_expr(app: &App, expr: &str, l0: &str, l1: &str, hole: impl Fn(&str, i64) -> bool) -> String {
    let mut buckets = vec![];
    for sid in ["s0", "s1"] {
        for i in 0..120 {
            let ts = i * STEP;
            if hole(sid, ts) {
                continue;
            }
            buckets.push(Bucket {
                ts_ms: ts,
                series_id: sid.into(),
                avg: Some(1.0),
                min: Some(1.0),
                max: Some(1.0),
                count: Some(4),
            });
        }
    }
    let res = FetchResult {
        buckets,
        series: vec![
            SeriesRow {
                series_id: "s0".into(),
                labels: l0.into(),
            },
            SeriesRow {
                series_id: "s1".into(),
                labels: l1.into(),
            },
        ],
        ..FetchResult::default()
    };
    let rng = TimeRange::new(0, 120 * STEP).unwrap();
    dataset_store::put(app, "default", expr, rng, STEP, 15_000, &res, PutOptions::default())
        .unwrap()
        .id
}

/// The three 1m buckets 2-5 min past the hour.
fn in_hole(ts: i64) -> bool {
    (120_000..300_000).contains(&(ts % 3_600_000))
}

const HOLE: i64 = 3_600_000 + 120_000;

fn claim(app: &App, d: &str, start: i64, end: i64, selector: &str) -> crate::Result<Value> {
    let ev = json!([{"kind": "statistic", "dataset": d, "name": "n", "value": 1.0, "exact": true,
                     "method": "count"}]);
    app.finding_create(
        &bound(app),
        json!({"claim": "avg dropped", "scope": scope(start, end, selector), "evidence": ev, "caveats": []}),
        "claude",
    )
}

#[test]
fn a_claim_over_a_window_with_no_data_is_refused() {
    let app = open("fc-nodata");
    let d = holey(&app, |_, ts| in_hole(ts));
    let m = invalid(claim(&app, &d, HOLE - STEP, HOLE + 2 * STEP, "up"));
    assert!(m.contains("coverage"), "{m}");
    // panel evidence goes through the same check
    let wid = bound(&app);
    let p = panel(&app, &wid, "Holes?", &[&d]);
    let m = invalid(app.finding_create(
        &wid,
        json!({"claim": "avg dropped", "scope": scope(HOLE - STEP, HOLE + 2 * STEP, "up"),
               "evidence": [{"kind": "panel", "panel": p}], "caveats": []}),
        "claude",
    ));
    assert!(m.contains("coverage"), "{m}");
}

#[test]
fn claim_coverage_warns_and_follows_the_selector() {
    let app = open("fc-selector");
    let d = holey(&app, |sid, ts| sid == "s0" && in_hole(ts));
    let (a, b) = (HOLE - STEP, HOLE + 2 * STEP);
    let f = claim(&app, &d, a, b, "up").unwrap(); // partial: created with a warning
    let cav: Vec<String> = f["caveats"].as_array().unwrap().iter().map(s).collect();
    assert_eq!(cav.len(), 1, "{cav:?}");
    assert!(cav[0].starts_with(&format!("{d}: 1 of 2 series")), "{cav:?}");
    assert!(
        cav[0].contains(r#"no samples: {instance="i0"}"#),
        "the silent one, by name: {cav:?}"
    );
    let clean = claim(&app, &d, 10 * STEP, 20 * STEP, "up").unwrap();
    assert_eq!(clean["caveats"], json!([]));
    let m = invalid(claim(&app, &d, a, b, r#"up{instance="i0"}"#));
    assert!(m.contains(r#"instance="i0"} has no samples"#), "{m}");
    assert_eq!(
        claim(&app, &d, a, b, r#"up{instance="i1"}"#).unwrap()["caveats"],
        json!([])
    );
    let m = invalid(claim(&app, &d, a, b, r#"up{instance="i9"}"#));
    assert!(m.contains("does not contain"), "{m}");
    let m = invalid(claim(&app, &d, a, b, r#"down{instance="i1"}"#));
    assert!(m.contains("does not contain") && m.contains("metric 'up'"), "{m}");
}

fn count_of(d: &str) -> Value {
    json!({"kind": "statistic", "dataset": d, "name": "n", "value": 1.0, "exact": true, "method": "count"})
}

fn claim_with(app: &App, ev: Vec<Value>, start: i64, end: i64, selector: &str) -> crate::Result<Value> {
    app.finding_create(
        &bound(app),
        json!({"claim": "avg dropped", "scope": scope(start, end, selector), "evidence": ev, "caveats": []}),
        "claude",
    )
}

#[test]
fn claim_coverage_across_evidence_of_several_metrics() {
    let app = open("fc-metrics");
    let up = holey(&app, |sid, ts| sid == "s0" && in_hole(ts));
    let errs = holey_expr(
        &app,
        "errors_total",
        r#"{"instance":"i0"}"#,
        r#"{"instance":"i1"}"#,
        |_, _| false,
    );
    let (a, b) = (HOLE - STEP, HOLE + 2 * STEP);
    // evidence of another metric is skipped with a note, not blocking
    let f = claim_with(&app, vec![count_of(&up), count_of(&errs)], a, b, r#"up{instance="i1"}"#).unwrap();
    let cav: Vec<String> = f["caveats"].as_array().unwrap().iter().map(s).collect();
    assert_eq!(cav.len(), 1, "{cav:?}");
    assert!(
        cav[0].starts_with(&format!("{errs}: The claim names series")),
        "{cav:?}"
    );
    assert!(cav[0].contains("Not checked"), "{cav:?}");
    // no evidence dataset matches: block
    let m = invalid(claim_with(
        &app,
        vec![count_of(&up), count_of(&errs)],
        a,
        b,
        r#"other{instance="i1"}"#,
    ));
    assert!(m.contains("does not contain"), "{m}");
    let m = invalid(claim_with(
        &app,
        vec![count_of(&up), count_of(&errs)],
        a,
        b,
        r#"up{instance="x"}"#,
    ));
    assert!(m.contains("does not contain"), "up has no instance=\"x\": {m}");
    // a pooled series with no label the selector names: nothing checked the claimed series
    let total = holey_expr(&app, "sum(errors_total)", "{}", r#"{"x":"1"}"#, |sid, _| sid == "s1");
    let m = invalid(claim_with(
        &app,
        vec![count_of(&total)],
        a,
        b,
        r#"errors_total{pod="x"}"#,
    ));
    assert!(m.contains("nothing checked the claimed series"), "{m}");
}

#[test]
fn a_finding_cannot_cite_data_the_caller_typed_in() {
    let app = open("fc-inline");
    let wid = bound(&app);
    let rng = TimeRange::new(0, 11 * STEP).unwrap();
    let res = FetchResult {
        buckets: vec![Bucket {
            ts_ms: STEP,
            series_id: "s0".into(),
            avg: Some(1.0),
            min: Some(1.0),
            max: Some(1.0),
            count: Some(1),
        }],
        series: vec![SeriesRow {
            series_id: "s0".into(),
            labels: r#"{"__name__":"a"}"#.into(),
        }],
        ..FetchResult::default()
    };
    let d = dataset_store::put(&app, "inline", "a", rng, STEP, STEP, &res, PutOptions::default())
        .unwrap()
        .id;
    let p = panel(&app, &wid, "typed?", &[&d]);
    let stat = json!({"kind": "statistic", "dataset": d, "name": "n", "value": 1.0, "exact": true,
                      "method": "count"});
    for ev in [json!({"kind": "panel", "panel": p}), stat] {
        let m = invalid(app.finding_create(
            &wid,
            json!({"claim": "c", "scope": scope(0, 11 * STEP, "a"), "evidence": [ev]}),
            "claude",
        ));
        assert!(m.contains("supplied by the caller"), "{m}");
    }
    assert_eq!(rows(&app, "objects", &wid), 0);
}

// cause_hint ---------------------------------------------------------------------------------

fn finding(source: &str, named: &[&str], hyps: Value) -> Value {
    json!({
        "id": "f1", "author": "claude", "created_at_ms": 0,
        "claim": "payment charge errors rose at 10:07",
        "scope": {"source": "default", "selector": "traces_span_metrics_calls_total{service_name=\"payment\"}",
                  "time_range": {"start_ms": 0, "end_ms": 60_000}, "step": "30s",
                  "aggregation": "sum by (service_name) (rate(...[1m]))"},
        "evidence": [{"kind": "statistic", "dataset": "d1", "name": "level_shift", "value": 0.4,
                      "interval": [0.3, 0.5], "method": "analyze", "source": source}],
        "hypotheses": hyps,
        "scope_check": {"status": "covered", "named": named},
    })
}

fn hyp(statement: &str, status: &str) -> Value {
    json!({"id": "h1", "statement": statement, "status": status, "author": "claude"})
}

const PAYMENT: &[&str] = &["service_name=\"payment\""];

#[test]
fn a_hint_when_no_hypothesis_names_the_subject() {
    let h = cause_hint(
        &finding("special_cause", PAYMENT, json!([])),
        &[hyp("the cart cartFailure flag was switched on", "refuted")],
    )
    .unwrap();
    assert!(h.contains("payment") && h.contains("competing cause"), "{h}");
    assert!(h.contains("hypothesis_create"), "{h}");
    assert!(h.starts_with("f1 records a special-cause change (payment)"), "{h}");
}

#[test]
fn no_hint_when_a_live_hypothesis_names_it_or_the_finding_backs_one() {
    let f = finding("special_cause", PAYMENT, json!([]));
    assert_eq!(
        cause_hint(
            &f,
            &[hyp("Payment charge calls fail (paymentFailure flag)", "proposed")]
        ),
        None
    );
    let backs = finding("special_cause", PAYMENT, json!([{"id": "h1", "stance": "for"}]));
    assert_eq!(cause_hint(&backs, &[]), None);
    // against a hypothesis does not explain the change
    let against = finding("special_cause", PAYMENT, json!([{"id": "h1", "stance": "against"}]));
    assert!(cause_hint(&against, &[]).is_some());
    // a refuted hypothesis naming it does not count: the episode still needs a live cause
    assert!(cause_hint(&f, &[hyp("payment is overloaded", "refuted")]).is_some());
}

#[test]
fn no_hint_for_common_cause_or_without_subject_when_hypotheses_exist() {
    assert_eq!(cause_hint(&finding("common_cause", PAYMENT, json!([])), &[]), None);
    assert_eq!(
        cause_hint(
            &finding("special_cause", &[], json!([])),
            &[hyp("arrival surge drives the backlog", "proposed")]
        ),
        None
    );
    let h = cause_hint(&finding("special_cause", &[], json!([])), &[]).unwrap();
    assert!(h.contains("the episode"), "{h}");
}

#[test]
fn the_hint_names_up_to_three_label_values() {
    let named = ["service_name=\"payment\"", "pod=\"p-1\"", "zone=\"a\"", "node=\"n9\""];
    let h = cause_hint(&finding("special_cause", &named, json!([])), &[]).unwrap();
    assert!(h.contains("(payment, p-1, a)") && !h.contains("n9"), "{h}");
    assert!(h.contains("names them"), "{h}");
}

// cross-workspace citations (design section 9, ukbj.16) -----------------------------------

/// A finding in `wid` citing `cited` (`{workspace_id, id}`) beside a local statistic.
fn citing(app: &App, wid: &str, cited: Value) -> crate::Result<Value> {
    let d = series(app, &[]);
    let mut op = shift();
    op["dataset"] = json!(d);
    record_statistics(app, &[op.as_object().unwrap().clone()]).unwrap();
    let mut local = relabel(&op, None);
    local["method"] = json!("analyze");
    app.finding_create(
        wid,
        json!({"claim": "up shifted", "scope": scope(0, 11 * STEP, "up"), "evidence": [local, cited]}),
        "claude",
    )
}

#[test]
fn a_citation_of_another_workspace_is_recorded_and_named_by_its_delete() {
    let app = open("cite");
    let w1 = bound(&app);
    let p = panel(&app, &w1, "Level?", &[&series(&app, &[])]);
    let w2 = new_workspace(&app, "w2");
    let f = citing(&app, &w2, json!({"kind": "citation", "workspace_id": w1, "id": p})).unwrap();
    let fid = s(&f["id"]);
    let refs: Vec<(String, String, String)> = app
        .ws(&w2, |con| {
            let mut st = con.prepare("SELECT workspace, id, by FROM external_refs")?;
            let out = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(out)
        })
        .unwrap();
    assert_eq!(refs, vec![(w1.clone(), p.clone(), fid.clone())]);
    // no evidence edge leaves the workspace: the citation is context, not a graph link
    let edges = app.ws(&w2, crate::evidence::graph_view).unwrap()["edges"].to_string();
    assert!(!edges.contains(&p), "{edges}");

    put_away(&app, &w1);
    let m = invalid(app.workspace_delete(&w1, None, "user"));
    assert!(m.contains(&format!("{fid} in {w2} cites {p}")), "{m}");
    let res = app.workspace_delete(&w1, Some(&w1), "user").unwrap();
    assert_eq!(
        res["cited_by_total"],
        json!(1),
        "a citation does not stop a confirmed delete"
    );
    // the citing finding reads on, its citation marked as of a deleted workspace
    let snap = app.snapshot(&w2).unwrap();
    let cited = &snap["findings"][0]["evidence"][1];
    assert_eq!(cited["id"], json!(p));
    assert_eq!(cited["deleted_workspace"], json!(w1));
}

#[test]
fn a_citation_must_leave_the_workspace_and_name_an_object_there() {
    let app = open("cite-refused");
    let w1 = bound(&app);
    let p = panel(&app, &w1, "Level?", &[&series(&app, &[])]);
    let w2 = new_workspace(&app, "w2");
    let before = objects_and_events(&app, &w2);
    // its own workspace: cite the panel as evidence instead
    let m = invalid(citing(
        &app,
        &w1,
        json!({"kind": "citation", "workspace_id": w1, "id": p}),
    ));
    assert!(m.contains("cite it as evidence"), "{m}");
    // an object the named workspace does not hold
    let other = panel(&app, &w2, "Other?", &[&series(&app, &[])]);
    let r = citing(&app, &w2, json!({"kind": "citation", "workspace_id": w1, "id": other}));
    assert!(matches!(r, Err(crate::AppError::NotFound(_))), "{r:?}");
    let nobody = unknown_id("w");
    let r = citing(&app, &w2, json!({"kind": "citation", "workspace_id": nobody, "id": p}));
    assert!(matches!(r, Err(crate::AppError::NotFound(_))), "{r:?}");
    // a plain panel reference to another workspace stays refused (R4)
    let m = format!(
        "{:?}",
        citing(&app, &w2, json!({"kind": "panel", "panel": p})).unwrap_err()
    );
    assert!(m.contains("references stay inside one workspace"), "{m}");
    assert_eq!(objects_and_events(&app, &w2).0, before.0, "no finding was made");
}
