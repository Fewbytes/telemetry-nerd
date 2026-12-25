//! Cases from tests/unit/test_companions.py and test_source_filled.py.

use std::collections::BTreeMap;

use serde_json::Map;
use tn_model::companions::{post_gap_buckets, previous_sample_windows, settle_unobserved, unobserved_values_hold};
use tn_model::series::{Bucket, FetchResult, SeriesRow};

#[test]
fn previous_sample_functions() {
    for (expr, hit) in [
        ("sum by (a) (delta(x[1m]))", true),
        ("idelta(x[1m])", true),
        ("increase_pure(x[1m])", true),
        ("rate(x[1m])", false),
        ("up{job=\"rate(\"}", false),
    ] {
        assert_eq!(!previous_sample_windows(expr).is_empty(), hit, "{expr}");
    }
}

#[test]
fn post_gap_bucket_count_follows_the_range() {
    for (expr, n) in [
        ("sum(delta(x[150s]))", 3),
        ("increase(x[1h30m])", 90),
        ("increase(x[$__range])", 1),
        ("IDelta(x[5m])", 1),
        ("rate(x[5m])", 0),
        ("rate(increase(x[5m])[10m:1m])", 15),
        ("increase(rate(x[1m])[5m:30s])", 5),
        ("sum(increase(x[2m])) / sum(increase(y[3m]))", 3),
    ] {
        assert_eq!(post_gap_buckets(expr, 60_000), n, "{expr}");
    }
}

#[test]
fn which_values_without_a_sample_are_the_expressions_own() {
    for (expr, holds) in [
        ("sum(increase(x[15s]))", true),
        ("sum by (i) (increase(x[5s]))", false),
        ("sum(rate(x[1m]))", true),
        ("sum(rate(x[15s]))", false),
        ("sum_over_time(x[15s])", false),
        ("x", false),
        ("rate(x[1m]) / y", false),
        (
            "sum by (job) (rate(x{job=\"a\"}[1m])) / on(job) group_left sum by (job) (up)",
            false,
        ),
        ("sum by (job) (rate(x{job=\"a\"}[1m]) offset 5m) * 2", true),
    ] {
        assert_eq!(unobserved_values_hold(expr, 15_000).unwrap(), holds, "{expr}");
    }
}

fn tiles(counts: &[i64], fill: f64) -> FetchResult {
    let buckets = counts
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let v = if c == 0 { fill } else { 150.0 * c as f64 };
            Bucket {
                ts_ms: i as i64 * 15_000,
                series_id: "a".into(),
                avg: Some(v),
                min: Some(v),
                max: Some(v),
                count: Some(c),
            }
        })
        .collect();
    FetchResult {
        buckets,
        series: vec![SeriesRow {
            series_id: "a".into(),
            labels: r#"{"i":"a"}"#.into(),
        }],
        ..Default::default()
    }
}

fn settle(expr: &str, counts: &[i64], fill: f64, res: i64) -> BTreeMap<i64, (i64, f64)> {
    let n = counts.len() as i64;
    let out = settle_unobserved(tiles(counts, fill), expr, 0, (n - 1) * 15_000, 15_000, res, &Map::new()).unwrap();
    out.buckets
        .iter()
        .map(|b| (b.ts_ms / 15_000, (b.count.unwrap(), b.avg.unwrap())))
        .collect()
}

fn spilled() -> Vec<i64> {
    let mut v = vec![];
    for _ in 0..4 {
        v.extend([1, 1, 1, 0, 2, 1, 1, 0, 2, 1]);
    }
    v.extend([0; 12]);
    v.extend([1; 20]);
    v
}

#[test]
fn a_spilled_scrape_tile_survives_and_a_gap_does_not() {
    let s = spilled();
    let got = settle("sum(increase(x[15s]))", &s, 0.0, 15_000);
    for (i, &c) in s[..40].iter().enumerate() {
        if c == 0 {
            assert_eq!(got[&(i as i64)], (0, 0.0), "{i}");
        }
    }
    for i in 40..52 {
        assert!(!got.contains_key(&i), "{i}");
    }
    for (i, &c) in s.iter().enumerate() {
        if c != 0 {
            assert_eq!(got[&(i as i64)], (c, 150.0 * c as f64));
        }
    }
    let got = settle("sum(rate(x[15s]))", &s, 0.0, 15_000);
    assert!(got.values().all(|(c, _)| *c != 0));
    assert_eq!(got.len(), s.iter().filter(|c| **c != 0).count());
}

fn slow() -> Vec<i64> {
    [1, 0, 0, 0].repeat(8)
}

#[test]
fn a_window_holding_no_sample_gives_no_value_on_a_slow_series() {
    let s = slow();
    let got = settle("sum(rate(x[16s]))", &s, 0.0, 15_000);
    assert!(got.values().all(|(c, _)| *c > 0));
    let got = settle("sum(rate(x[30s]))", &s, 0.0, 15_000);
    let kept: Vec<i64> = got.iter().filter(|(_, (c, _))| *c == 0).map(|(i, _)| *i).collect();
    let want: Vec<i64> = (1..s.len())
        .filter(|&i| s[i] == 0 && s[i - 1] == 1)
        .map(|i| i as i64)
        .collect();
    assert_eq!(kept, want);
    let got = settle("sum(rate(x[2m]))", &s, 5.0, 15_000);
    assert_eq!(
        got.values().filter(|(c, _)| *c == 0).count(),
        s.iter().filter(|c| **c == 0).count()
    );
}

#[test]
fn a_tile_after_the_last_sample_has_no_tile_carrying_its_change() {
    let base = [1, 1, 1, 0, 2, 1].repeat(6);
    let n = base.len() as i64;
    let got = settle(
        "sum(increase(x[15s]))",
        &[base.clone(), vec![1, 1, 0]].concat(),
        0.0,
        15_000,
    );
    assert!(!got.contains_key(&(n + 2)));
    let got = settle(
        "sum(increase(x[15s]))",
        &[base.clone(), vec![1, 2, 0]].concat(),
        0.0,
        15_000,
    );
    assert_eq!(got[&(n + 2)], (0, 0.0));
    let s = slow();
    let m = s.len() as i64;
    let got = settle(
        "sum(increase(x[15s]))",
        &[s.clone(), vec![1, 0, 0]].concat(),
        0.0,
        60_000,
    );
    assert!((0..m).all(|i| got.contains_key(&i)));
    assert!(!got.contains_key(&(m + 1)) && !got.contains_key(&(m + 2)));
}
