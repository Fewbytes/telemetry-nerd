//! observed_count_query against `sources/observed.py` (fixture: tests/fixtures/observed.json).

mod common;

use common::{check, finish, load};
use serde_json::json;
use tn_model::observed::{counts_are_observed, observed_count_query};

#[test]
fn observed_matches_python() {
    let mut bad = vec![];
    for c in load("observed").as_array().unwrap() {
        let e = c["expr"].as_str().unwrap();
        let got = json!({"ok": observed_count_query(e, c["step"].as_str().unwrap())});
        check("observed_count_query", &c["expr"], &got, &c["r"], &mut bad);
        check(
            "counts_are_observed",
            &c["expr"],
            &json!({"ok": counts_are_observed(e)}),
            &c["obs"],
            &mut bad,
        );
    }
    finish(bad);
}
