//! claim_scope / series_interval against `core/claim_scope.py` and `core/series_interval.py`
//! (fixture: claim_scope.json). Invalid-regex messages are compared up to "is invalid (": the
//! detail is the regex engine's own text.

mod common;

use std::collections::BTreeMap;

use common::{check, finish, load};
use serde_json::{Value, json};
use tn_model::claim_scope::{self as cs, Matcher, Node};
use tn_model::series_interval as si;

fn m3(ms: &[Matcher]) -> Value {
    Value::Array(ms.iter().map(|m| json!([m.label, m.op, m.value])).collect())
}

fn node(n: &Node) -> Value {
    match n {
        Node::Leaf { expr, matchers } => json!({"leaf": expr, "m": m3(matchers)}),
        Node::Num => json!("num"),
        Node::Opaque { why } => json!({"opaque": why}),
        Node::BinOp {
            op,
            left,
            right,
            on,
            ignoring,
            group,
        } => {
            json!({"op": op, "l": node(left), "r": node(right), "on": on, "ignoring": ignoring, "group": group})
        }
    }
}

/// Cut every "... is invalid (detail)" after "is invalid (".
fn norm(v: &Value) -> Value {
    match v {
        Value::String(s) => match s.find("is invalid (") {
            Some(i) => json!(format!("{}…", &s[..i + 12])),
            None => v.clone(),
        },
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), norm(x))).collect()),
        other => other.clone(),
    }
}

#[test]
fn claim_scope_matches_python() {
    let fx = load("claim_scope");
    let mut bad = vec![];
    let chk = |what: &str, inp: &Value, got: Value, want: &Value, bad: &mut Vec<String>| {
        check(what, inp, &norm(&got), &norm(want), bad);
    };
    for c in fx["cases"].as_array().unwrap() {
        let e = c["e"].as_str().unwrap();
        let inp = &c["e"];
        let s = cs::read_selector(e);
        let got =
            json!({"ok": {"m": s.matchers.as_deref().map(m3), "why": s.why, "notes": s.notes}});
        chk("read_selector", inp, got, &c["sel"], &mut bad);
        let r = cs::read_expr(e);
        let alts = r
            .alternatives
            .as_ref()
            .map(|a| a.iter().map(|x| m3(x)).collect::<Vec<_>>());
        chk(
            "read_expr",
            inp,
            json!({"ok": {"alts": alts, "why": r.why, "notes": r.notes}}),
            &c["expr"],
            &mut bad,
        );
        let got = match cs::parse_expr(e) {
            Ok(n) => json!({"ok": node(&n)}),
            Err(u) => json!({"err": format!("Unreadable: {}", u.0)}),
        };
        chk("parse_expr", inp, got, &c["parse"], &mut bad);
        chk(
            "leaf_matchers",
            inp,
            m3(&cs::leaf_matchers(e)),
            &c["leaf"],
            &mut bad,
        );
        chk(
            "pinned_matchers",
            inp,
            m3(&cs::pinned_matchers(Some(e))),
            &c["pinned"],
            &mut bad,
        );
        let (names, why) = si::expr_metrics(e);
        chk(
            "expr_metrics",
            inp,
            json!([names, why]),
            &c["metrics"],
            &mut bad,
        );
    }
    for c in fx["claims"].as_array().unwrap() {
        let labels: cs::EvidenceLabels = c["labels"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(sid, lb)| {
                let m: BTreeMap<String, String> = lb
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                    .collect();
                (sid.clone(), m)
            })
            .collect();
        let pinned = cs::pinned_matchers(c["pinned_expr"].as_str());
        let o = cs::claim_series(c["sel"].as_str(), &labels, c["metric"].as_str(), &pinned);
        let notes: Vec<Value> = o.notes.iter().map(|(a, b)| json!([a, b])).collect();
        let got = json!({"ids": o.ids, "notes": notes, "mismatch": o.mismatch, "kind": o.mismatch_kind,
                         "unchecked": o.labels_unchecked, "undetermined": o.undetermined});
        chk("claim_series", c, got, &c["r"], &mut bad);
    }
    for c in fx["qsi"].as_array().unwrap() {
        let jobs: BTreeMap<String, i64> = c["jobs"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_i64().unwrap()))
            .collect();
        let spac: BTreeMap<String, si::MetricSpacing> = c["spac"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| {
                (
                    x[0].as_str().unwrap().to_string(),
                    si::MetricSpacing {
                        ms: x[1].as_i64(),
                        why: x[2].as_str().unwrap().into(),
                    },
                )
            })
            .collect();
        let cached: Vec<String> = c["cached"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().to_string())
            .collect();
        let is_mixed = si::mixed(c["origin"].as_str(), true, &jobs);
        let (ms, prov) = si::query_series_interval(
            c["source_ms"].as_i64().unwrap(),
            is_mixed,
            &jobs,
            c["e"].as_str().unwrap(),
            &|m: &str| cached.iter().any(|x| x == m),
            &mut |m: &str| {
                spac.get(m).cloned().unwrap_or(si::MetricSpacing {
                    ms: None,
                    why: "no series".into(),
                })
            },
        );
        let got = json!({"ms": ms, "prov": prov.as_ref().map(si::Provenance::to_json), "note": si::interval_note(prov.as_ref())});
        let want = json!({"ms": c["ms"], "prov": c["prov"], "note": c["note"]});
        chk("query_series_interval", c, got, &want, &mut bad);
    }
    finish(bad);
}

#[test]
fn unit_cases() {
    // tests/unit/test_claim_scope.py essentials
    let lb: cs::EvidenceLabels = [
        (
            "a".to_string(),
            [
                ("pod".to_string(), "x,y".to_string()),
                ("job".to_string(), "api".to_string()),
            ]
            .into(),
        ),
        (
            "b".to_string(),
            [
                ("pod".to_string(), "q\"z".to_string()),
                ("job".to_string(), "db".to_string()),
            ]
            .into(),
        ),
    ]
    .into();
    assert_eq!(
        cs::claim_series(Some(r#"up{pod="x,y"}"#), &lb, None, &[]).ids,
        vec!["a"]
    );
    assert_eq!(
        cs::claim_series(Some(r#"up{pod="q\"z"}"#), &lb, None, &[]).ids,
        vec!["b"]
    );
    assert_eq!(
        cs::claim_series(Some("up{job=~`a.i`}"), &lb, None, &[]).ids,
        vec!["a"]
    );
    assert!(
        cs::claim_series(
            Some(r#"label_replace(up{pod="z"}, "x", "$1", "pod", "(.*)")"#),
            &lb,
            None,
            &[]
        )
        .undetermined
    );
    // a lookahead is Python-only regex syntax: refused here as invalid
    assert!(
        cs::read_selector(r#"x{a=~"(?=a)"}"#)
            .why
            .unwrap()
            .contains("is invalid")
    );
}
