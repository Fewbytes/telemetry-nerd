//! member_gaps and family_query against the Python modules
//! (fixtures: member_gaps.json, family_query.json).

mod common;

use common::{check, finish, load, res};
use serde_json::{Value, json};
use tn_model::series::{Bucket, FetchResult, SeriesRow};
use tn_model::{family_query as fq, member_gaps as mg};

#[test]
fn member_gaps_match_python() {
    let fx = load("member_gaps");
    let mut bad = vec![];
    for c in fx["gaps"].as_array().unwrap() {
        let buckets = c["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| Bucket {
                ts_ms: b[0].as_i64().unwrap(),
                series_id: b[1].as_str().unwrap().into(),
                avg: Some(1.0),
                min: Some(1.0),
                max: Some(1.0),
                count: Some(1),
            })
            .collect();
        let series = c["series"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| SeriesRow {
                series_id: s[0].as_str().unwrap().into(),
                labels: s[1].as_str().unwrap().into(),
            })
            .collect();
        let fr = FetchResult {
            buckets,
            series,
            ..FetchResult::default()
        };
        let out = mg::member_gaps(&fr, c["step"].as_i64().unwrap());
        let rows: Vec<Value> = out
            .iter()
            .map(|g| json!([g.member, g.start_ms, g.end_ms, g.reporting, g.total]))
            .collect();
        check("member_gaps", &c["step"], &json!(rows), &c["r"], &mut bad);
        let msgs: Vec<String> = out.iter().map(mg::gap_caveat_message).collect();
        check("gap_caveat", &c["step"], &json!(msgs), &c["msg"], &mut bad);
    }
    for c in fx["presence"].as_array().unwrap() {
        check(
            "presence_expr",
            &c["e"],
            &json!(mg::presence_expr(c["e"].as_str().unwrap())),
            &c["r"],
            &mut bad,
        );
    }
    finish(bad);
}

#[test]
fn family_query_matches_python() {
    let fx = load("family_query");
    let fams = [
        "airflow_ti_finish_*_removed",
        "a_*",
        "x_*_y",
        "b*c",
        "two_*_*",
    ];
    let is_family = |t: &str| fams.contains(&t);
    let mut bad = vec![];
    for c in fx["rewrite"].as_array().unwrap() {
        let got = res(
            fq::rewrite(
                c["e"].as_str().unwrap(),
                &is_family,
                c["kn"].as_bool().unwrap(),
            ),
            |(s, u)| json!([s, u]),
        );
        // Python raises FamilyQueryRefused (a ValueError subclass)
        let got = match got.get("err") {
            Some(e) => {
                json!({"err": e.as_str().unwrap().replace("ValueError:", "FamilyQueryRefused:")})
            }
            None => got,
        };
        check("rewrite", c, &got, &c["r"], &mut bad);
    }
    for c in fx["name_regex"].as_array().unwrap() {
        let got = res(fq::name_regex(c["t"].as_str().unwrap()), |(a, b)| {
            json!([a, b])
        });
        let got = match got.get("err") {
            Some(e) => {
                json!({"err": e.as_str().unwrap().replace("ValueError:", "FamilyQueryRefused:")})
            }
            None => got,
        };
        check("name_regex", c, &got, &c["r"], &mut bad);
    }
    finish(bad);
}
