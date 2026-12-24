//! Ports of the key Python unit tests (tests/unit/test_chart_spec.py, test_yview.py,
//! test_indexed.py, test_series_cut.py, test_unit_check.py, test_cautious.py,
//! test_context_lines.py, test_derived_bounds.py, test_mergeability.py).

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};
use tn_charts::cautious::{
    POSSIBLY_COUNTER, TYPE_UNDETERMINED, caution_messages, only_rises, type_caution,
};
use tn_charts::context_lines::{
    line_expr, line_matchers, parse_matchers, percent_of_limit, swap_metric,
};
use tn_charts::derived_bounds::derive_bounds;
use tn_charts::indexed::{check_index, shifted, window_baselines};
use tn_charts::mergeability::{HARTMANN_CAVEAT, Mergeability, check_aggregation, mergeability};
use tn_charts::name_facts::facts_from_name;
use tn_charts::series_cut::{OTHERS_ID, fold, member_label, rank, split};
use tn_charts::spec::*;
use tn_charts::unit_check::check_unit;
use tn_charts::units::{infer_unit, unit_from_metric_name};
use tn_charts::yview::{YView, check_view, value_stats};
use tn_model::series::{Bucket, Labels};

fn counts(pairs: &[(&str, i64)]) -> HashMap<String, i64> {
    pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

fn reps(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn auto(id: &str) -> ChartSpec {
    auto_spec(id, None, None, None, "bucket_agg", &facts_from_name)
}

fn rules(issues: &[ValidationIssue], sev: Severity) -> Vec<String> {
    issues
        .iter()
        .filter(|i| i.severity == sev)
        .map(|i| i.rule.clone())
        .collect()
}

#[test]
fn auto_spec_is_line_envelope_and_budget_rules() {
    let spec = auto("d3");
    assert_eq!(spec.layers, vec![Layer::new(Mark::LineEnvelope, "d3")]);
    assert_eq!(spec.y.range_mode, RangeMode::Data);
    assert!(spec.y.unit.is_none() && spec.y.unit_provenance.is_none());
    let issues = validate(&auto("d1"), &counts(&[("d1", 6)]), None);
    assert_eq!(rules(&issues, Severity::Error), ["series_budget"]);
    assert!(issues[0].message.contains("aggregate"));
    let issues = validate(&auto("d1"), &counts(&[("d1", 5)]), None);
    assert_eq!(issues.len(), 1);
    assert_eq!(
        (issues[0].rule.as_str(), issues[0].severity),
        ("units", Severity::Warning)
    );
    let mut spec = auto("d1");
    spec.y.unit = Some("s".into());
    assert!(validate(&spec, &counts(&[("d1", 2)]), None).is_empty());
    let two = ChartSpec::new(vec![
        Layer::new(Mark::LineEnvelope, "a"),
        Layer::new(Mark::LineEnvelope, "b"),
    ]);
    assert_eq!(
        rules(
            &validate(&two, &counts(&[("a", 3), ("b", 3)]), None),
            Severity::Error
        ),
        ["series_budget"]
    );
    let same = ChartSpec::new(vec![
        Layer::new(Mark::LineEnvelope, "a"),
        Layer::new(Mark::LineEnvelope, "a"),
    ]);
    assert!(
        rules(
            &validate(&same, &counts(&[("a", 3)]), None),
            Severity::Error
        )
        .is_empty()
    );
    let issues = validate(&auto("nope"), &HashMap::new(), None);
    assert_eq!(rules(&issues, Severity::Error), ["unknown_dataset"]);
    assert!(issues[0].message.contains("nope"));
}

#[test]
fn spec_requires_a_layer_and_known_marks() {
    let e = ChartSpec::model_validate(&json!({"layers": []})).unwrap_err();
    assert_eq!(
        e.issues(),
        "layers: List should have at least 1 item after validation, not 0"
    );
    assert!(Layer::model_validate(&json!({"mark": "pie", "data": "d1"})).is_err());
    let spec =
        ChartSpec::model_validate(&json!({"layers": [{"mark": "line+envelope", "data": "d1"}]}))
            .unwrap();
    assert!(spec.y.views.is_empty() && spec.y.selected.is_none());
}

#[test]
fn units_from_names_and_expressions() {
    for (n, u) in [
        ("tn_demo_latency_seconds", Some("s")),
        ("node_memory_MemAvailable_bytes", Some("B")),
        ("error_rate_ratio", Some("ratio")),
        ("cpu_usage_percent", Some("%")),
        ("http_requests_total", Some("count")),
        ("histogram_query_seconds_total", Some("s")),
        ("tn_demo_latency_seconds_bucket", Some("s")),
        ("tn_demo_latency_seconds_count", Some("count")),
        ("up", None),
    ] {
        assert_eq!(unit_from_metric_name(n).as_deref(), u, "{n}");
    }
    let iu = |e: &str| infer_unit(e, &facts_from_name);
    assert_eq!(
        iu("rate(tn_demo_latency_seconds_sum[5m])").as_deref(),
        Some("s")
    );
    assert_eq!(iu("x_bytes / y_seconds"), None);
    assert_eq!(iu("rate(tn_calls_total[5m])").as_deref(), Some("count/s"));
    assert_eq!(
        iu("rate(tn_latency_seconds_total[5m])").as_deref(),
        Some("s/s")
    );
    assert_eq!(
        iu("sum(rate(tn_calls_total[5m])) / sum(rate(tn_total[5m]))").as_deref(),
        Some("count/s")
    );
    assert_eq!(iu("increase(tn_calls_total[1h])").as_deref(), Some("count"));
    assert_eq!(
        iu("histogram_quantile(0.9, sum by (le) (rate(tn_latency_seconds_bucket[5m])))").as_deref(),
        Some("s")
    );
    assert_eq!(iu("rate(tn_calls_total[5m]) / tn_calls_total"), None);
    let spec = auto_spec(
        "d1",
        Some("rate(tn_demo_latency_seconds[5m])"),
        None,
        None,
        "bucket_agg",
        &facts_from_name,
    );
    assert_eq!(spec.y.unit.as_deref(), Some("s"));
    assert_eq!(
        spec.y.unit_provenance.as_deref(),
        Some("inferred from metric name")
    );
    let spec = auto_spec(
        "d1",
        Some("latency_seconds"),
        Some("ms"),
        None,
        "bucket_agg",
        &facts_from_name,
    );
    assert_eq!(spec.y.unit.as_deref(), Some("ms"));
    assert!(spec.y.unit_provenance.is_none());
}

fn errors(spec: &ChartSpec, rep: &str, n: i64) -> Vec<String> {
    let mut r = rules(
        &validate(spec, &counts(&[("d", n)]), Some(&reps(&[("d", rep)]))),
        Severity::Error,
    );
    r.sort();
    r.dedup();
    r
}

fn layer(mark: Mark, f: impl FnOnce(&mut Layer)) -> ChartSpec {
    let mut l = Layer::new(mark, "d");
    f(&mut l);
    ChartSpec::new(vec![l])
}

#[test]
fn marks_quantiles_windows_and_cut_layers() {
    let lines = validate(
        &auto("d1"),
        &counts(&[("d1", 1)]),
        Some(&reps(&[("d1", "distribution")])),
    );
    assert!(rules(&lines, Severity::Error).contains(&"mark_representation".to_string()));
    let heat = auto_spec("d", None, None, None, "distribution", &facts_from_name);
    assert!(errors(&heat, "distribution", 12).is_empty());
    assert_eq!(errors(&heat, "distribution", 13), ["series_budget"]);
    assert!(
        errors(
            &layer(Mark::Percentiles, |l| l.quantiles = vec![0.5, 0.99]),
            "distribution",
            2
        )
        .is_empty()
    );
    assert_eq!(
        errors(
            &layer(Mark::Percentiles, |l| l.quantiles = vec![0.97]),
            "distribution",
            2
        ),
        ["quantiles"]
    );
    assert_eq!(
        errors(
            &layer(Mark::Percentiles, |l| l.quantiles = vec![]),
            "distribution",
            2
        ),
        ["quantiles"]
    );
    let w = |n: usize| vec![Window::new(0, 60_000, "a"); n];
    for m in [Mark::QuantileCurve, Mark::Ccdf] {
        assert_eq!(errors(&layer(m, |_| {}), "distribution", 2), ["windows"]);
        assert!(errors(&layer(m, |l| l.windows = w(1)), "distribution", 2).is_empty());
    }
    assert_eq!(
        errors(&layer(Mark::Qq, |l| l.windows = w(1)), "distribution", 2),
        ["windows"]
    );
    assert!(errors(&layer(Mark::Qq, |l| l.windows = w(2)), "distribution", 2).is_empty());
    let cut = |keep: &[&str]| {
        layer(Mark::LineEnvelope, |l| {
            l.top = json!({"keep": keep, "total": 9}).as_object().cloned()
        })
    };
    assert!(errors(&cut(&["a", "b", "c", "d"]), "bucket_agg", 9).is_empty());
    assert_eq!(
        errors(&cut(&["a", "b", "c", "d", "e"]), "bucket_agg", 9),
        ["series_budget"]
    );
}

#[test]
fn bar_axis_rules() {
    let bar = |b: Value| {
        ChartSpec::model_validate(&json!({"layers": [{"mark": "bar", "data": "d1", "bar": b}]}))
    };
    let spec = bar(json!({})).unwrap();
    assert_eq!(spec.layers[0].bar.order, BarOrder::Descending);
    assert!(
        rules(
            &validate(&spec, &counts(&[("d1", 1)]), None),
            Severity::Error
        )
        .is_empty()
    );
    for b in [
        json!({"baseline": 10.0}),
        json!({"scale": "log"}),
        json!({"baseline": -1.0}),
    ] {
        let issues = validate(&bar(b).unwrap(), &counts(&[("d1", 1)]), None);
        let errs: Vec<&ValidationIssue> = issues
            .iter()
            .filter(|i| i.severity == Severity::Error)
            .collect();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].rule, "bar_axis");
        assert!(errs[0].message.contains("baseline is always zero"));
    }
    assert_eq!(
        bar(json!({"order": "given"})).unwrap().layers[0].bar.order,
        BarOrder::Given
    );
    assert!(bar(json!({"order": "ascending"})).is_err());
    assert!(BarSpec::ratio_bars().ratio());
}

fn bk(
    ts: i64,
    sid: &str,
    avg: Option<f64>,
    lo: Option<f64>,
    hi: Option<f64>,
    count: Option<i64>,
) -> Bucket {
    Bucket {
        ts_ms: ts,
        series_id: sid.into(),
        avg,
        min: lo,
        max: hi,
        count,
    }
}

fn p8() -> Vec<Bucket> {
    [
        (0.4, Some(300)),
        (1.3, Some(250)),
        (34.0, Some(13)),
        (0.9, Some(400)),
    ]
    .iter()
    .enumerate()
    .map(|(i, (a, c))| bk(i as i64, "s", Some(*a), Some(*a), Some(*a), *c))
    .chain([bk(4, "s", None, None, None, None)])
    .collect()
}

fn view(v: Value) -> YView {
    YView::model_validate(&v).unwrap()
}

#[test]
fn y_views() {
    let st = value_stats(&p8(), "quantile", Some(200));
    assert_eq!((st.lo, st.hi), (Some(0.4), Some(34.0)));
    assert_eq!((st.meaningful_lo, st.meaningful_hi), (Some(0.4), Some(1.3)));
    assert!(st.quantile && st.low_n == 1);
    let env = vec![
        bk(0, "s", Some(1.0), Some(0.5), Some(1.5), Some(4)),
        bk(1, "s", Some(2.0), Some(1.5), Some(2.5), Some(4)),
    ];
    let st2 = value_stats(&env, "bucket_agg", None);
    assert_eq!((st2.lo, st2.hi), (Some(0.5), Some(2.5)));
    for (bad, needle) in [
        (
            json!({"mode": "data", "label": "  "}),
            "at least 1 character",
        ),
        (
            json!({"mode": "band", "label": "b", "lo": 2, "hi": 1}),
            "finite lo < hi",
        ),
        (
            json!({"mode": "data", "label": "d", "lo": 1, "hi": 2}),
            "only for band",
        ),
        (
            json!({"mode": "meaningful", "label": "m", "author": "claude"}),
            "reason",
        ),
        (
            json!({"mode": "meaningful", "label": "m", "reason": "a\nb", "author": "claude"}),
            "one line",
        ),
        (json!({"mode": "indexed", "label": "i"}), "baseline"),
        (
            json!({"mode": "log", "label": "l", "baseline": "week"}),
            "baseline",
        ),
    ] {
        let e = YView::model_validate(&bad).unwrap_err();
        assert!(e.issues().contains(needle), "{}", e.issues());
    }
    let flat = value_stats(
        &[
            bk(0, "s", Some(0.0), Some(0.0), Some(0.0), Some(4)),
            bk(1, "s", Some(5.0), Some(5.0), Some(5.0), Some(4)),
        ],
        "bucket_agg",
        None,
    );
    assert!(
        check_view(&view(json!({"mode": "log", "label": "log"})), &flat, None)
            .unwrap_err()
            .0
            .contains("log")
    );
    assert_eq!(
        check_view(&view(json!({"mode": "log", "label": "log"})), &st, None).unwrap(),
        Vec::<String>::new()
    );
    let e = check_view(
        &view(json!({"mode": "band", "label": "b", "lo": 50, "hi": 60})),
        &st,
        None,
    )
    .unwrap_err();
    assert!(e.0.contains("no data"));
    assert_eq!(
        check_view(
            &view(json!({"mode": "band", "label": "b", "lo": 0.3, "hi": 1.5})),
            &st,
            None
        )
        .unwrap(),
        ["band extends below the data (min 0.4)"]
    );
}

fn tbl(rows: &[(i64, &str, f64, i64)]) -> Vec<Bucket> {
    rows.iter()
        .map(|(t, s, a, c)| bk(*t, s, Some(*a), Some(*a), Some(*a), Some(*c)))
        .collect()
}

#[test]
fn indexed_views() {
    let b = window_baselines(&tbl(&[(1, "a", 1.0, 1), (2, "a", 4.0, 3)]));
    assert_eq!(b, BTreeMap::from([("a".to_string(), Some(3.25))]));
    let none = HashMap::new();
    let e = check_index(
        "window",
        "quantile",
        Some(200),
        &tbl(&[(1, "a", 1.0, 300)]),
        None,
        &none,
    )
    .unwrap_err();
    assert!(e.0.contains("average percentiles"));
    let names = HashMap::from([("a".to_string(), "instance=\"a\"".to_string())]);
    let t = tbl(&[(1, "a", 0.0, 4), (1, "b", 2.0, 4)]);
    assert_eq!(
        check_index("window", "bucket_agg", None, &t, None, &names).unwrap(),
        ["not indexed (baseline missing or ≤ 0): instance=\"a\""]
    );
    let e = check_index(
        "window",
        "bucket_agg",
        None,
        &tbl(&[(1, "a", -1.0, 4)]),
        None,
        &none,
    )
    .unwrap_err();
    assert!(e.0.contains("nothing to index"));
    let week = 7 * 86_400_000;
    let cur = tbl(&[(week + 1, "a", 2.0, 300), (week + 2, "a", 2.0, 300)]);
    let r = shifted(&tbl(&[(1, "a", 1.0, 300), (2, "a", 1.0, 50)]), week);
    assert_eq!(
        r.iter().map(|b| b.ts_ms).collect::<Vec<_>>(),
        [week + 1, week + 2]
    );
    assert_eq!(
        check_index("week", "quantile", Some(200), &cur, Some(&r), &none).unwrap(),
        ["1 step(s) without a usable baseline are not drawn"]
    );
    let e = check_index("week", "bucket_agg", None, &cur, None, &none).unwrap_err();
    assert_eq!(e.0, "no week reference fetched for this panel yet");
}

fn lb(pairs: &[(&str, &str)]) -> Labels {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn series_cut_member_rank_split_fold() {
    let pods: Vec<Labels> = (0..6)
        .map(|k| lb(&[("pod", &format!("p{k}")), ("service", "checkout")]))
        .collect();
    assert_eq!(member_label(&pods), Some("pod"));
    let services: Vec<Labels> = ["checkout", "payment"]
        .iter()
        .map(|s| lb(&[("service_name", s)]))
        .collect();
    assert_eq!(member_label(&services), None);
    assert_eq!(
        member_label(&[
            lb(&[("pod", "a"), ("code", "500")]),
            lb(&[("pod", "b"), ("code", "200")])
        ]),
        None
    );
    let mut rows = vec![];
    for t in 1..=3 {
        for (s, v) in [("a", 1.0), ("b", 1.1), ("c", 9.0)] {
            rows.push(bk(t, s, Some(v), None, None, None));
        }
    }
    rows.push(bk(1, "d", Some(f64::NAN), None, None, None));
    let ids: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
    assert_eq!(rank(&rows, &ids), ["c", "a", "b", "d"]);
    let mk = |i: &str, vals: Value| json!({"id": i, "labels": {}, "ts": [1, 2], "avg": vals, "min": vals, "max": vals, "count": [1, 1]});
    let series = vec![
        mk("a", json!([5.0, 6.0])),
        mk("b", json!([1.0, null])),
        mk("c", json!([3.0, 2.0])),
        mk("d", json!([2.0, 4.0])),
    ];
    let others: Vec<String> = ["b", "c", "d"].iter().map(|s| s.to_string()).collect();
    let out = split(&series, &["a".to_string()], &others);
    assert_eq!(
        out.iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["a", OTHERS_ID]
    );
    let o = &out[1];
    assert_eq!(o["avg"], json!([2.0, 3.0]));
    assert_eq!(o["min"], json!([1.0, 2.0]));
    assert_eq!(o["max"], json!([3.0, 4.0]));
    assert_eq!(o["reporting"], json!([3, 2]));
    assert_eq!(o["summary"]["members"], json!(3));
    let raw = [
        (1, "a", 5.0, 1),
        (1, "b", 1.0, 2),
        (1, "c", 3.0, 1),
        (1, "d", 2.0, 1),
        (2, "a", 6.0, 1),
        (2, "b", f64::NAN, 0),
        (2, "c", 2.0, 1),
        (2, "d", 4.0, 3),
    ];
    let t: Vec<Bucket> = raw
        .iter()
        .map(|(ts, s, a, c)| bk(*ts, s, Some(*a), Some(a - 1.0), Some(a + 1.0), Some(*c)))
        .collect();
    let out = fold(&t, &["a".to_string()]);
    let o: Vec<&Bucket> = out.iter().filter(|b| b.series_id == OTHERS_ID).collect();
    assert_eq!((o[0].avg, o[1].avg), (Some(2.0), Some(3.0)));
    assert_eq!((o[0].min, o[1].max), (Some(0.0), Some(5.0)));
    assert_eq!((o[0].count, o[1].count), (Some(4), Some(4)));
    let all: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
    assert_eq!(fold(&t, &all).len(), t.len());
}

#[test]
fn unit_check_rules() {
    for (provided, expected, factor) in [
        ("%", "s/s", "100"),
        ("s", "ms", "1/1000"),
        ("b/s", "B/s", "8"),
        ("MiB", "B", "1/1.04858e+06"),
    ] {
        let c = check_unit(provided, Some(expected), Some("rule x"), None);
        let p = c.problem.unwrap();
        assert!(
            p.contains(&format!("multiplied by {factor};")) && p.contains("catalog_write"),
            "{p}"
        );
    }
    let p = check_unit("%", Some("ratio"), Some("rule: 1 - X"), Some((0.1, 0.9)))
        .problem
        .unwrap();
    assert!(p.contains("100 * (...)") && p.contains("unit='ratio'"));
    assert!(
        check_unit("B", Some("s"), Some("declared UNIT"), None)
            .problem
            .unwrap()
            .contains("one of the two is wrong")
    );
    for (provided, expected) in [("ratio", "s/s"), ("req/s", "count/s"), ("bytes", "B")] {
        let c = check_unit(provided, Some(expected), Some("name rule"), None);
        assert!(c.problem.is_none() && c.warning.is_none());
        assert_eq!(
            c.provenance_note.unwrap(),
            format!("agrees with {expected} (name rule)")
        );
    }
    let c = check_unit("%", None, None, Some((0.02, 0.97)));
    assert!(
        c.problem.is_none()
            && c.warning.unwrap().contains("unit='ratio'")
            && c.provenance_note.is_none()
    );
    assert!(
        check_unit("%", None, None, Some((2.0, 97.0)))
            .warning
            .is_none()
    );
    assert!(
        check_unit("ratio", None, None, Some((0.0, 42.0)))
            .warning
            .unwrap()
            .contains("unit='%'")
    );
    assert!(
        check_unit("widgets", Some("B"), Some("declared UNIT"), None)
            .warning
            .unwrap()
            .contains("could not be checked")
    );
}

#[test]
fn cautious_model() {
    let judge = |e: Option<&str>, merge: &str, asserted: Option<&str>, rep: &str| {
        type_caution(asserted, rep, e, merge, Some(&facts_from_name))
    };
    let c = judge(Some("queue_depth"), "sample_mean", None, "bucket_agg");
    assert!(c.undetermined && !c.mergeable);
    for (e, m, a, r) in [
        ("queue_depth", "sample_mean", Some("gauge"), "bucket_agg"),
        ("http_requests_total", "sample_mean", None, "bucket_agg"),
        (
            "rate(http_requests_total[5m])",
            "time_mean",
            None,
            "bucket_agg",
        ),
        ("histogram_quantile(0.9, x)", "quantile", None, "bucket_agg"),
        ("x", "sample_mean", None, "quantile"),
    ] {
        assert!(!judge(Some(e), m, a, r).undetermined, "{e}");
    }
    let p = judge(Some("api_latency_p99"), "sample_mean", None, "bucket_agg");
    assert!(!p.undetermined && !p.mergeable);
    assert!(judge(None, "sample_mean", Some("gauge"), "bucket_agg").mergeable);
    let s = |v: &[Option<f64>]| v.to_vec();
    assert!(only_rises([
        s(&[Some(1.0), Some(2.0), Some(2.0), Some(5.0)]),
        s(&[Some(0.0), None, Some(3.0), Some(4.0)])
    ]));
    assert!(!only_rises([s(&[
        Some(1.0),
        Some(2.0),
        Some(1.0),
        Some(5.0)
    ])]));
    assert!(!only_rises([s(&[Some(3.0), Some(3.0), Some(3.0)])]));
    assert!(!only_rises(Vec::<Vec<Option<f64>>>::new()));
    let codes: Vec<String> = caution_messages(&c, false, false)
        .into_iter()
        .map(|m| m.0)
        .collect();
    assert_eq!(codes, [TYPE_UNDETERMINED]);
    let notes: HashMap<String, String> = caution_messages(&c, true, false).into_iter().collect();
    assert!(notes[POSSIBLY_COUNTER].contains("rate(...[$__rate_interval])"));
}

#[test]
fn context_lines_text() {
    let ms = parse_matchers(r#"{namespace="a",pod=~"b.*",id="/x,y"}"#);
    let t = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
    assert_eq!(
        ms,
        [
            t("namespace", "=", "\"a\""),
            t("pod", "=~", "\"b.*\""),
            t("id", "=", "\"/x,y\"")
        ]
    );
    assert!(parse_matchers("").is_empty() && parse_matchers("{broken").is_empty());
    let p = json!({"join_on": ["namespace", "pod"], "matchers": {"resource": "memory"}});
    assert_eq!(
        line_matchers(
            r#"{namespace="a",pod=~"b.*",id="/x"}"#,
            p.as_object().unwrap()
        ),
        r#"{namespace="a",pod=~"b.*",resource="memory"}"#
    );
    let empty = serde_json::Map::new();
    assert_eq!(line_matchers(r#"{a="1"}"#, &empty), r#"{a="1"}"#);
    assert_eq!(line_expr("size", &empty, r#"{m="/"}"#), r#"size{m="/"}"#);
    let p = json!({"expr": "q / p", "zero_is_unlimited": true, "join_on": ["pod"]});
    assert_eq!(
        line_expr("q", p.as_object().unwrap(), r#"{pod="x",id="y"}"#),
        r#"(q{pod="x"} / p{pod="x"}) > 0"#
    );
    assert_eq!(percent_of_limit("m", "t", None), "100 * (m) / (t)");
    assert_eq!(
        percent_of_limit("m", "t", Some(&["pod".to_string()])),
        "100 * (m) / on(pod) group_left() (t)"
    );
    assert_eq!(
        swap_metric(r#"a{x="1"}"#, "a", "b").as_deref(),
        Some(r#"b{x="1"}"#)
    );
    assert_eq!(swap_metric("abc{x='1'}", "a", "b"), None);
    // a context stored with one limit still loads as a line
    let ctx = YContext::model_validate(&json!({"natural_lo": 0.0, "limit": {"metric": "size", "dataset": "d1", "hi": 9.0, "basis": "bounded_by"}, "notes": []})).unwrap();
    assert_eq!(ctx.lines.len(), 1);
    assert_eq!(ctx.limit(), Some(&ctx.lines[0]));
    assert_eq!(ctx.model_dump()["limit"]["hi"], json!(9.0));
    assert!(YContext::default().limit().is_none());
}

#[test]
fn derived_bounds_examples() {
    let nonneg = [
        "node_cpu_seconds_total",
        "app_errors_total",
        "app_requests_total",
        "mem_used_bytes",
        "mem_limit_bytes",
        "a_total",
    ];
    let d = |e: &str| {
        derive_bounds(
            e,
            &|m| (m == "app_cache_hit_ratio").then(|| "[0,1]".to_string()),
            &|m| nonneg.contains(&m),
            &|m| match m {
                "node_cpu_seconds_total" => Some("s".into()),
                "mem_used_bytes" | "mem_limit_bytes" => Some("B".into()),
                "a_total" => Some("count".into()),
                _ => None,
            },
            &|a, b| a == "mem_used_bytes" && b == "mem_limit_bytes",
        )
    };
    let r = d(r#"1 - rate(node_cpu_seconds_total{mode="idle"}[5m])"#).unwrap();
    assert_eq!(
        (r.lo, r.hi, r.bounds.as_str(), r.unit.as_str()),
        (0.0, 1.0, "[0,1]", "ratio")
    );
    assert!(d(r#"1 - sum(rate(node_cpu_seconds_total{mode="idle"}[5m]))"#).is_none());
    assert_eq!(
        d("sum(rate(app_errors_total[5m])) / sum(rate(app_requests_total[5m]))")
            .unwrap()
            .bounds,
        "[0,1]"
    );
    assert_eq!(
        d(r#"sum(rate(a_total{code=~"5.."}[5m])) / sum(rate(a_total[5m]))"#)
            .unwrap()
            .bounds,
        "[0,1]"
    );
    assert_eq!(
        d("mem_used_bytes / mem_limit_bytes").unwrap().bounds,
        "[0,1]"
    );
    assert!(d("mem_limit_bytes / mem_used_bytes").is_none());
    let r = d(r#"100 * (1 - rate(node_cpu_seconds_total{mode="idle"}[5m]))"#).unwrap();
    assert_eq!(
        (r.hi, r.bounds.as_str(), r.unit.as_str()),
        (100.0, "[0,100]", "%")
    );
    assert_eq!(d("app_cache_hit_ratio * 100").unwrap().bounds, "[0,100]");
    for e in [
        "rate(a_total[5m])",
        "1 + app_cache_hit_ratio",
        "2 * app_cache_hit_ratio",
        "1 -",
        "",
    ] {
        assert!(d(e).is_none(), "{e}");
    }
}

#[test]
fn mergeability_examples() {
    assert_eq!(
        mergeability("percentile").unwrap(),
        Mergeability::NonMergeable
    );
    assert_eq!(mergeability("mean").unwrap(), Mergeability::NeedsCounts);
    assert!(mergeability("not-a-statistic").is_err());
    assert!(!check_aggregation("count", "sum", false).unwrap().forbidden);
    assert!(
        !check_aggregation("max", "max_over_time", false)
            .unwrap()
            .forbidden
    );
    let c = check_aggregation("percentile", "avg", true).unwrap();
    assert!(c.forbidden && c.caveat.as_deref() == Some(HARTMANN_CAVEAT));
    assert!(
        check_aggregation("percentile", "avg", false)
            .unwrap()
            .caveat
            .is_none()
    );
}

#[test]
fn serde_round_trip_is_model_validate_and_dump() {
    let spec = auto("d1");
    let text = serde_json::to_string(&spec).unwrap();
    let back: ChartSpec = serde_json::from_str(&text).unwrap();
    assert_eq!(back, spec);
    assert_eq!(
        tn_model::pyjson::dumps(&spec.model_dump()),
        spec.dump_json()
    );
    let bad: Result<ChartSpec, _> = serde_json::from_str(r#"{"layers": []}"#);
    assert!(
        bad.unwrap_err()
            .to_string()
            .contains("1 validation error for ChartSpec")
    );
}
