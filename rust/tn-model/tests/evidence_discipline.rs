//! evidence_discipline against `core/evidence_discipline.py` (fixture: evidence_discipline.json,
//! written by gen/gen_evidence.py).

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{check, finish, load};
use serde_json::{Map, Value, json};
use tn_model::evidence_discipline as ed;

fn maps(v: &Value) -> Vec<Map<String, Value>> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_object().unwrap().clone())
        .collect()
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect()
}

fn kind(k: ed::CoverKind) -> &'static str {
    use ed::CoverKind::*;
    match k {
        Values => "values",
        Matchers => "matchers",
        Pooled => "pooled",
        Undetermined => "undetermined",
        All => "all",
        Any => "any",
    }
}

fn cover_json(c: &ed::Cover) -> Value {
    json!({"kind": kind(c.kind), "values": c.values.iter().collect::<Vec<_>>(),
           "matchers": c.matchers.iter().map(|m| m.to_string()).collect::<Vec<_>>(),
           "via": c.via, "parts": c.parts.iter().map(cover_json).collect::<Vec<_>>(), "why": c.why})
}

fn fetched(d: &Value) -> ed::Fetched {
    ed::Fetched {
        id: d["id"].as_str().unwrap().into(),
        expr: d["expr"].as_str().unwrap().into(),
        source: d["source"].as_str().unwrap().into(),
        start_ms: d["start_ms"].as_i64().unwrap(),
        end_ms: d["end_ms"].as_i64().unwrap(),
        series: maps(&d["series"]),
        step_ms: d["step_ms"].as_i64().unwrap(),
    }
}

fn listing(d: &Value) -> ed::Listing {
    ed::Listing {
        source: d["source"].as_str().unwrap().into(),
        label: d["label"].as_str().unwrap().into(),
        values: strs(&d["values"]),
        truncated: d["truncated"].as_bool().unwrap(),
        start_ms: d["start_ms"].as_i64().unwrap(),
        end_ms: d["end_ms"].as_i64().unwrap(),
        metric: d["metric"].as_str().map(String::from),
        via: d["via"].as_str().unwrap().into(),
    }
}

fn single_json(s: &ed::Single) -> Value {
    Value::Object(s.iter().map(|(k, (v, via))| (k.clone(), json!([v, via]))).collect())
}

#[test]
fn evidence_discipline_matches_python() {
    let fx = load("evidence_discipline");
    let mut fails = vec![];

    for c in fx["mentions"].as_array().unwrap() {
        let got = ed::mentions(c["text"].as_str().unwrap(), c["value"].as_str().unwrap());
        check("mentions", c, &json!(got), &c["want"], &mut fails);
    }

    for c in fx["cover"].as_array().unwrap() {
        let covers = ed::evidence_cover(
            c["expr"].as_str(),
            &maps(&c["series"]),
            c["readable"].as_bool().unwrap(),
            None,
        );
        let got: Map<String, Value> = covers
            .iter()
            .map(|(lb, cv)| {
                (
                    lb.clone(),
                    json!({"c": cover_json(cv), "d": cv.describe(lb), "checkout": cv.covers("checkout"), "cart": cv.covers("cart")}),
                )
            })
            .collect();
        check(
            "cover",
            &json!([c["expr"], c["series"], c["readable"]]),
            &Value::Object(got),
            &c["want"],
            &mut fails,
        );
    }

    for c in fx["single"].as_array().unwrap() {
        let others: Vec<ed::Fetched> = c["others"].as_array().unwrap().iter().map(fetched).collect();
        let lis: Vec<ed::Listing> = c["listings"].as_array().unwrap().iter().map(listing).collect();
        let got = ed::single_values(&fetched(&c["pooled"]), &others, &lis);
        check("single", c, &single_json(&got), &c["want"], &mut fails);
    }

    for c in fx["known"].as_array().unwrap() {
        let series: Vec<(String, Vec<Map<String, Value>>)> = c["series"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), maps(v)))
            .collect();
        let exprs: Vec<(String, Option<String>)> = c["exprs"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().map(String::from)))
            .collect();
        let got = ed::known_entities(&series, &exprs);
        check("known", c, &serde_json::to_value(&got).unwrap(), &c["want"], &mut fails);
        for (k, v) in c["metric_exprs"].as_object().unwrap() {
            let got: Vec<String> = ed::expr_metrics(v.as_str()).into_iter().collect();
            check("expr_metrics", &json!(k), &json!(got), &c["metrics"][k], &mut fails);
        }
    }

    // claim: the same known / covers the generator built
    let known = ed::known_entities(
        &[
            ("d1".into(), maps(&json!([{"service": "checkout"}]))),
            ("d2".into(), maps(&json!([{"service": "cart"}]))),
            ("d3".into(), maps(&json!([{"pod": "web-1"}]))),
            ("d9".into(), maps(&json!([{"service": "quote"}]))),
        ],
        &[
            ("d4".into(), Some("x{service=\"payment\"}".into())),
            ("d5".into(), Some("y{service=\"cart\"}".into())),
        ],
    );
    let mo: BTreeMap<String, BTreeSet<String>> = [
        ("d1", "x"),
        ("d2", "x"),
        ("d3", "up"),
        ("d4", "x"),
        ("d5", "y"),
        ("d9", "z"),
    ]
    .iter()
    .map(|(d, m)| (d.to_string(), BTreeSet::from([m.to_string()])))
    .collect();
    let single_dw = |_: &str| -> Option<ed::Single> {
        Some(BTreeMap::from([(
            "service".to_string(),
            (
                "checkout".to_string(),
                vec!["d1".to_string(), "entities(service)".to_string()],
            ),
        )]))
    };
    let mut sets: BTreeMap<&str, BTreeMap<String, ed::Cover>> = BTreeMap::new();
    sets.insert(
        "d1",
        ed::evidence_cover(Some("x"), &maps(&json!([{"service": "checkout"}])), true, None),
    );
    sets.insert(
        "d2",
        ed::evidence_cover(Some("x"), &maps(&json!([{"service": "cart"}])), true, None),
    );
    sets.insert("dp", ed::evidence_cover(Some("sum(x)"), &[], true, None));
    sets.insert("du", ed::evidence_cover(Some("rate(x[5m"), &[], true, None));
    sets.insert("dw", ed::evidence_cover(Some("sum(x)"), &[], true, Some(&single_dw)));
    sets.insert(
        "dm",
        ed::evidence_cover(Some("sum(x{service=~\"c.*\"})"), &[], true, None),
    );
    for c in fx["claim"].as_array().unwrap() {
        let covers: Vec<(String, BTreeMap<String, ed::Cover>)> = strs(&c["dids"])
            .into_iter()
            .map(|d| (d.clone(), sets[d.as_str()].clone()))
            .collect();
        let cs = ed::check_claim(
            c["claim"].as_str().unwrap(),
            &covers,
            &known,
            c["sel"].as_str(),
            if c["mo"].as_bool().unwrap() { Some(&mo) } else { None },
        );
        let mut got = cs.to_json();
        got["hint"] = json!(cs.hint);
        check("claim", c, &got, &c["want"], &mut fails);
    }

    let known_s = ed::known_entities(
        &[("d1".into(), maps(&json!([{"service": "checkout"}])))],
        &[("d2".into(), Some("x{pod=\"web-1\"}".into()))],
    );
    let metrics: BTreeSet<String> = ["http_requests_total", "x"].iter().map(|s| s.to_string()).collect();
    let is_metric = |t: &str| t == "node_cpu_seconds_total" || t == "a:b";
    for c in fx["subjects"].as_array().unwrap() {
        let got = ed::subjects(
            c["statement"].as_str().unwrap(),
            &known_s,
            &metrics,
            &is_metric,
            c["selector"].as_str(),
        );
        check("subjects", c, &json!(got), &c["want"], &mut fails);
    }

    for c in fx["derive"].as_array().unwrap() {
        let ev: Vec<Value> = c["evidence"].as_array().unwrap().clone();
        let mut lookup = |st: &Value| -> Option<BTreeSet<String>> {
            match st["name"].as_str().unwrap() {
                "mean" => Some(BTreeSet::from(["special_cause".to_string()])),
                "sd" => Some(BTreeSet::from([String::new()])),
                "both" => Some(BTreeSet::from([
                    "special_cause".to_string(),
                    "common_cause".to_string(),
                ])),
                _ => None,
            }
        };
        let got = match ed::derive_sources(&ev, &mut lookup) {
            Ok((e, f)) => json!({"ok": [e, f]}),
            Err(m) => json!({"err": format!("ValueError: {m}")}),
        };
        check("derive", c, &got, &c["want"], &mut fails);
    }

    for c in fx["citable"].as_array().unwrap() {
        let stats = ed::citable_statistics(
            c["labelled"].as_array().unwrap(),
            c["cited"].as_array().unwrap(),
            c["limit"].as_u64().unwrap() as usize,
        );
        check("citable", c, &json!(stats), &c["want"], &mut fails);
        if !stats.is_empty() {
            let hint = json!([ed::citable_hint(&stats, true), ed::citable_hint(&stats, false)]);
            check("citable_hint", c, &hint, &c["hint"], &mut fails);
        }
    }

    for c in fx["support"].as_array().unwrap() {
        let others: Vec<(String, String)> = c["others"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().into()))
            .collect();
        let rej: BTreeSet<String> = strs(&c["rej"]).into_iter().collect();
        let got = ed::support_problems(
            "h1",
            &strs(&c["subject"]),
            &strs(&c["ef"]),
            &rej,
            &others,
            c["alt"].as_str(),
        );
        check("support", c, &json!(got), &c["want"], &mut fails);
    }
    finish(fails);
}
