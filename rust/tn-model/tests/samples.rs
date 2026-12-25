//! analysis/samples.py parity: scan_series, pool, the verdict properties and the
//! characteristic range against Python vectors (gen/gen_samples.py, removed with the Python daemon in 69ix.27.4).

mod common;

use common::{check, f, finish, load, of, onum};
use serde_json::{Value, json};
use tn_model::samples::{CharacteristicRange, SampleStats, SeriesStats, characteristic_range, pool, scan_series};

fn series_json(s: &SeriesStats) -> Value {
    json!({"n": s.n, "min": of(s.min), "max": of(s.max), "negatives": s.negatives, "increases": s.increases,
           "decreases": s.decreases, "resets": s.resets, "small_decreases": s.small_decreases,
           "integral": s.integral, "constant": s.constant})
}

fn pool_json(s: &SampleStats) -> Value {
    json!({"series": s.series, "voting": s.voting, "n": s.n, "min": of(s.min), "max": of(s.max),
           "negatives": s.negatives, "increases": s.increases, "decreases": s.decreases, "resets": s.resets,
           "small_decreases": s.small_decreases, "gauge_voters": s.gauge_voters, "integral": s.integral,
           "constant": s.constant})
}

fn range_json(r: &CharacteristicRange) -> Value {
    json!({"lo": f(r.lo), "hi": f(r.hi), "median": f(r.median), "min": f(r.min), "max": f(r.max), "n": r.n,
           "lo_ci": [f(r.lo_ci.0), f(r.lo_ci.1)], "hi_ci": [f(r.hi_ci.0), f(r.hi_ci.1)]})
}

#[test]
fn samples_match_python() {
    let mut failures = vec![];
    for case in load("samples").as_array().expect("cases") {
        let groups: Vec<Vec<Option<f64>>> = case["groups"]
            .as_array()
            .expect("groups")
            .iter()
            .map(|g| g.as_array().expect("group").iter().map(onum).collect())
            .collect();
        let per: Vec<SeriesStats> = groups.iter().map(|g| scan_series(g.iter().copied())).collect();
        let got: Vec<Value> = per.iter().map(series_json).collect();
        check("scan_series", &case["groups"], &json!(got), &case["per"], &mut failures);
        let st = pool(&per);
        check("pool", &case["groups"], &pool_json(&st), &case["pool"], &mut failures);
        let props = json!([
            st.counter_like(),
            st.gauge_like(),
            st.grows_only(),
            st.nonnegative(),
            st.verdict()
        ]);
        check("props", &case["groups"], &props, &case["props"], &mut failures);
        let cr = characteristic_range(groups.iter().flatten().copied());
        check(
            "range",
            &case["groups"],
            &cr.as_ref().map_or(Value::Null, range_json),
            &case["range"],
            &mut failures,
        );
        let claim = cr.map_or(Value::Null, |r| r.claim_value("30m", st.series));
        check("claim", &case["groups"], &claim, &case["claim"], &mut failures);
    }
    finish(failures);
}
