//! exprkind / mergekind / nonmergeable_uses against `analysis/exprkind.py` and friends
//! (fixture: tests/fixtures/exprkind.json, generated from the Python functions).

mod common;

use common::{check, f, finish, load, of, res};
use serde_json::{Value, json};
use tn_model::exprkind::{self as ek, ExprAnalysis};
use tn_model::mergekind::{self as mk, AggregationViolation};

fn analysis(a: ExprAnalysis) -> Value {
    json!({
        "quantile": a.quantile.map(|q| json!({"q": of(q.q), "func": q.func, "count_expr": q.count_expr})),
        "problem": a.problem,
    })
}

fn violations(v: Vec<AggregationViolation>) -> Value {
    Value::Array(
        v.into_iter()
            .map(|x| json!({"metric": x.metric, "op": x.op, "statistic": x.statistic, "reason": x.reason, "caveat": x.caveat}))
            .collect(),
    )
}

fn pair(p: Option<(String, Vec<String>)>) -> Value {
    p.map_or(Value::Null, |(s, by)| json!([s, by]))
}

#[test]
fn exprkind_matches_python() {
    let fx = load("exprkind");
    let mut bad = vec![];
    for c in fx["cases"].as_array().unwrap() {
        let e = c["expr"].as_str().unwrap();
        let (step, resol) = (c["step"].as_i64().unwrap(), c["res"].as_i64().unwrap());
        let inp = &c["expr"];
        check(
            "analyze",
            inp,
            &res(ek::analyze(e), analysis),
            &c["analyze"],
            &mut bad,
        );
        check(
            "range_windows_ms",
            inp,
            &res(ek::range_windows_ms(e), |v| json!(v)),
            &c["range_windows_ms"],
            &mut bad,
        );
        check(
            "expand",
            inp,
            &json!({"ok": ek::expand(e, step, resol)}),
            &c["expand"],
            &mut bad,
        );
        let hs = res(ek::histogram_source(e), |h| {
            h.map_or(Value::Null, |h| json!({"selector": h.selector, "by": h.by}))
        });
        check(
            "histogram_source",
            inp,
            &hs,
            &c["histogram_source"],
            &mut bad,
        );
        check(
            "looks_like_histogram",
            inp,
            &res(ek::looks_like_histogram(e), |v| json!(v)),
            &c["looks_like_histogram"],
            &mut bad,
        );
        check(
            "has_division",
            inp,
            &json!({"ok": ek::has_division(e)}),
            &c["has_division"],
            &mut bad,
        );
        let sr = res(ek::split_ratio(e), |p| {
            p.map_or(Value::Null, |(a, b)| json!([a, b]))
        });
        check("split_ratio", inp, &sr, &c["split_ratio"], &mut bad);
        check(
            "counter_rate_source",
            inp,
            &res(ek::counter_rate_source(e), pair),
            &c["counter_rate_source"],
            &mut bad,
        );
        check(
            "rate_functions",
            inp,
            &json!({"ok": ek::rate_functions(e)}),
            &c["rate_functions"],
            &mut bad,
        );
        check(
            "events_per_step",
            inp,
            &res(ek::events_per_step(e, step), |v| v.map_or(Value::Null, f)),
            &c["events_per_step"],
            &mut bad,
        );
        check(
            "strip_comments",
            inp,
            &json!({"ok": ek::strip_comments(e)}),
            &c["strip_comments"],
            &mut bad,
        );
        check(
            "peel_parens",
            inp,
            &res(ek::peel_parens(e), |v| json!(v)),
            &c["peel_parens"],
            &mut bad,
        );
        if let Some(want) = c.get("mask_strings") {
            check(
                "mask_strings",
                inp,
                &json!({"ok": ek::mask_strings(e)}),
                want,
                &mut bad,
            );
        }
        check(
            "merge_kind",
            inp,
            &res(mk::merge_kind(e, step, resol), |v| json!(v)),
            &c["merge_kind"],
            &mut bad,
        );
        check(
            "merge_kind_tile",
            inp,
            &res(mk::merge_kind(e, 60_000, 60_000), |v| json!(v)),
            &c["merge_kind_tile"],
            &mut bad,
        );
        let nm = res(
            mk::nonmergeable_uses(e, &mk::statistic_from_name, false),
            violations,
        );
        check("nonmergeable", inp, &nm, &c["nonmergeable"], &mut bad);
        let nm = res(
            mk::nonmergeable_uses(e, &mk::statistic_from_name, true),
            violations,
        );
        check(
            "nonmergeable_override",
            inp,
            &nm,
            &c["nonmergeable_override"],
            &mut bad,
        );
        if let Some(want) = c.get("nonmergeable_custom") {
            let stats = |n: &str| -> Option<String> {
                match n {
                    "x" => Some("percentile"),
                    "up" => Some("mean"),
                    "x_bucket" => Some("max"),
                    "http_requests_total" => Some("count"),
                    "a:b:rate5m" => Some("ratio"),
                    "foo_p95" => Some("bogus"),
                    _ => None,
                }
                .map(String::from)
            };
            check(
                "nonmergeable_custom",
                inp,
                &res(mk::nonmergeable_uses(e, &stats, false), violations),
                want,
                &mut bad,
            );
        }
    }
    for m in fx["min_samples"].as_array().unwrap() {
        let q = common::num(&m["q"]);
        check(
            "min_samples",
            &m["q"],
            &res(ek::min_samples(q), |v| json!(v)),
            &m["r"],
            &mut bad,
        );
    }
    for c in fx["checks"].as_array().unwrap() {
        let got = res(
            mk::check_aggregation(
                c["statistic"].as_str().unwrap(),
                c["op"].as_str().unwrap(),
                c["override"].as_bool().unwrap(),
            ),
            |a| json!({"forbidden": a.forbidden, "reason": a.reason, "caveat": a.caveat}),
        );
        check("check_aggregation", c, &got, &c["r"], &mut bad);
    }
    finish(bad);
}

#[test]
fn unit_cases() {
    // tests/unit/test_exprkind.py essentials
    let a = ek::analyze("histogram_quantile(0.95, sum by (le) (rate(x_bucket[5m])))").unwrap();
    assert_eq!(a.quantile.as_ref().unwrap().func, "histogram_quantile");
    assert_eq!(
        ek::analyze("sum(histogram_quantile(0.9, x))")
            .unwrap()
            .problem
            .as_deref(),
        Some(ek::AGGREGATED)
    );
    assert_eq!(
        ek::analyze("quantile(0.9, x)").unwrap().problem.as_deref(),
        Some(ek::UNSUPPORTED)
    );
    let s = ek::analyze(r#"x{quantile="0.99"}"#)
        .unwrap()
        .quantile
        .unwrap();
    assert_eq!(s.func, "summary");
    assert_eq!(
        ek::expand("rate(x[$__rate_interval])", 60_000, 15_000),
        "rate(x[75s])"
    );
    assert_eq!(
        ek::split_ratio("sum(rate(a[5m])) / sum(rate(b[5m]))").unwrap(),
        Some(("sum(rate(a[5m]))".into(), "sum(rate(b[5m]))".into()))
    );
    assert_eq!(
        ek::events_per_step("increase(x[5m])", 60_000).unwrap(),
        Some(0.2)
    );
    assert_eq!(
        mk::merge_kind("histogram_quantile(0.9, x)", 1, 1).unwrap(),
        "quantile"
    );
}
