//! The reasoning-object operations (was tests/unit/test_workspace_service.py): what each logs,
//! NotFound refusals that log nothing, a failure after the first write rolling everything
//! back, anchors, highlights and the activity cursor.

use serde_json::{Value, json};

use super::kit::*;
use crate::App;
use crate::error::AppError;
use crate::events::Event;

fn last(app: &App, wid: &str) -> Event {
    app.ws(wid, |con| app.log.tail(con, wid, 1)).unwrap().pop().unwrap()
}

fn last_seq(app: &App, wid: &str) -> i64 {
    app.ws(wid, |con| app.log.last_seq(con)).unwrap()
}

fn since(app: &App, wid: &str, seq: i64) -> Vec<Event> {
    app.ws(wid, |con| app.log.since(con, wid, seq, 10_000)).unwrap()
}

fn objects_count(app: &App, wid: &str) -> i64 {
    app.ws(wid, |con| {
        Ok(con.query_row("SELECT COUNT(*) FROM objects", [], |r| r.get(0))?)
    })
    .unwrap()
}

fn finding_in(d: &str) -> Value {
    json!({"claim": "p99 doubled",
           "scope": {"source": "default", "selector": "up", "step": "1m", "aggregation": "avg",
                     "time_range": {"start_ms": 0, "end_ms": 11 * STEP}},
           "evidence": [{"kind": "statistic", "dataset": d, "name": "n", "value": 1.0, "exact": true,
                         "method": "count"}]})
}

fn with(mut v: Value, extra: Value) -> Value {
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

fn ws(name: &str) -> (std::sync::Arc<App>, String, String, String) {
    let app = open(name);
    let w = bound(&app);
    let d = series(&app, &[]);
    let p = panel(&app, &w, "why?", &[&d]);
    (app, w, d, p)
}

#[test]
fn annotation_create_delete_and_the_snapshot() {
    let (app, w, d, p) = ws("svc-annotation");
    let a = crate::threads::annotation_in(&json!({"kind": "note", "panel": p, "label": "hi"})).unwrap();
    let a = app.annotate(&w, a, "user").unwrap();
    let e = last(&app, &w);
    assert_eq!(
        (
            e.kind.as_str(),
            e.object_id.as_ref(),
            e.klass.as_str(),
            e.actor.as_str()
        ),
        (
            "annotation.created",
            a["id"].as_str().map(String::from).as_ref(),
            "intentional",
            "user"
        )
    );
    assert_eq!(e.payload, json!({"kind": "note", "panel": p, "label": "hi"}));
    let before = last_seq(&app, &w);
    let bad = crate::threads::annotation_in(&json!({"kind": "note", "panel": "p99", "label": "x"})).unwrap();
    match app.annotate(&w, bad, "user") {
        Err(AppError::NotFound(m)) => assert!(m.contains("p99"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(last_seq(&app, &w), before);
    assert_eq!(
        app.delete_annotation(&w, &s(&a["id"]), "user").unwrap()["deleted"],
        json!(true)
    );
    let e = last(&app, &w);
    assert_eq!((e.kind.as_str(), &e.payload), ("annotation.deleted", &json!({})));
    let p2 = panel(&app, &w, "second?", &[&d]);
    app.close_panel(&w, &p2, "user").unwrap();
    let snap = app.snapshot(&w).unwrap();
    let mut keys: Vec<&String> = snap.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "annotations",
            "closed_groups",
            "closed_panels",
            "code",
            "findings",
            "gaps",
            "groups",
            "hypotheses",
            "last_seq",
            "panels",
            "threads",
            "workspace"
        ],
        "the Python snapshot's keys plus the workspace block its /api/workspace route added"
    );
    let ids = |k: &str| -> Vec<Value> { snap[k].as_array().unwrap().iter().map(|x| x["id"].clone()).collect() };
    assert_eq!(ids("panels"), [json!(p)]);
    assert_eq!(ids("closed_panels"), [json!(p2)]);
    assert_eq!(snap["annotations"], json!([]));
    assert_eq!(snap["last_seq"], json!(last_seq(&app, &w)));
}

#[test]
fn finding_refs_answers_panel_hypothesis_and_verdict() {
    let (app, w, d, p) = ws("svc-refs");
    let before = last_seq(&app, &w);
    let nf = |r: crate::Result<Value>, what: &str| match r {
        Err(AppError::NotFound(m)) => assert!(m.contains(what), "{m}"),
        other => panic!("{what}: {other:?}"),
    };
    nf(app.finding_create(&w, finding_in("d9"), "claude"), "dataset d9");
    nf(
        app.finding_create(&w, with(finding_in(&d), json!({"answers_panel": "p99"})), "claude"),
        "p99",
    );
    for (bad, what) in [
        (json!({"evidence": [{"kind": "panel", "panel": "p99"}]}), "p99"),
        (
            json!({"evidence": [{"kind": "annotation", "annotation": "a99"}]}),
            "a99",
        ),
        (json!({"hypotheses": [{"id": "h99", "stance": "for"}]}), "h99"),
    ] {
        nf(app.finding_create(&w, with(finding_in(&d), bad), "claude"), what);
    }
    assert_eq!(last_seq(&app, &w), before, "refusals log nothing");

    let f = app
        .finding_create(&w, with(finding_in(&d), json!({"answers_panel": p})), "claude")
        .unwrap();
    let fid = s(&f["id"]);
    let pp = app.ws(&w, |con| crate::panels::get(con, &p)).unwrap();
    assert_eq!(
        (pp.status.as_str(), pp.answered_by.as_deref()),
        ("answered", Some(fid.as_str()))
    );
    let evs = since(&app, &w, before);
    let kinds: Vec<(&str, &str)> = evs.iter().map(|e| (e.kind.as_str(), e.klass.as_str())).collect();
    assert_eq!(kinds, [("finding.created", "internal"), ("panel.answered", "internal")]);
    assert_eq!(
        (evs[1].object_id.as_deref(), &evs[1].payload),
        (Some(p.as_str()), &json!({"finding": fid}))
    );
    assert_eq!(
        evs[0].payload,
        json!({"claim": "p99 doubled", "hypotheses": null, "answers_panel": p})
    );

    let h = s(&app.hypothesis_create(&w, "cache cold", "claude", Value::Null).unwrap()["id"]);
    let f2 = app
        .finding_create(
            &w,
            with(finding_in(&d), json!({"hypotheses": [{"id": h, "stance": "against"}]})),
            "claude",
        )
        .unwrap();
    let hyp = app
        .ws(&w, |con| {
            crate::objects::with_evidence(con, crate::objects::get(con, "hypothesis", &h)?)
        })
        .unwrap();
    assert_eq!(hyp["evidence_against"], json!([f2["id"]]));
    assert_eq!(hyp["evidence_for"], json!([]));

    let out = app
        .finding_verdict(&w, &fid, "rejected", "user", Some("wrong window"))
        .unwrap();
    assert_eq!(out["verdict"], json!("rejected"));
    let e = last(&app, &w);
    assert_eq!(
        (e.klass.as_str(), e.kind.as_str(), e.object_id.as_deref()),
        ("intentional", "finding.verdict", Some(fid.as_str()))
    );
    assert_eq!(
        e.payload,
        json!({"verdict": "rejected", "comment": "wrong window", "claim": "p99 doubled"})
    );
}

#[test]
fn hypothesis_update_and_hide() {
    let app = open("svc-hyp");
    let w = bound(&app);
    let h = s(&app.hypothesis_create(&w, "cache cold", "claude", Value::Null).unwrap()["id"]);
    let e = last(&app, &w);
    assert_eq!(
        (e.kind.as_str(), &e.payload),
        ("hypothesis.created", &json!({"statement": "cache cold"}))
    );
    app.hypothesis_status(&w, &h, "refuted", "user", Some("nope"), None, None)
        .unwrap();
    let e = last(&app, &w);
    assert_eq!(
        (e.kind.as_str(), e.klass.as_str()),
        ("hypothesis.status_changed", "intentional")
    );
    assert_eq!(e.payload, json!({"from": "proposed", "to": "refuted", "note": "nope"}));
    let snap = app.snapshot(&w).unwrap();
    assert_eq!(snap["hypotheses"][0]["status"], json!("refuted"));
    not_found(app.hypothesis_status(&w, "h99", "refuted", "user", None, None, None));

    let hidden = app
        .hypothesis_hide(&w, &h, true, "user", Some("duplicate of h4"))
        .unwrap();
    assert_eq!(
        (&hidden["hidden"], &hidden["hidden_reason"], &hidden["status"]),
        (&json!(true), &json!("duplicate of h4"), &json!("refuted"))
    );
    let e = last(&app, &w);
    assert_eq!(
        (
            e.kind.as_str(),
            e.object_id.as_deref(),
            e.klass.as_str(),
            e.actor.as_str()
        ),
        ("hypothesis.hidden", Some(h.as_str()), "intentional", "user")
    );
    assert_eq!(e.payload, json!({"hidden": true, "reason": "duplicate of h4"}));
    // a reason passed while unhiding is neither stored nor logged
    let shown = app.hypothesis_hide(&w, &h, false, "user", Some("ignored")).unwrap();
    assert_eq!(
        (&shown["hidden"], &shown["hidden_reason"]),
        (&json!(false), &Value::Null)
    );
    assert_eq!(last(&app, &w).payload, json!({"hidden": false}));
    not_found(app.hypothesis_hide(&w, "h99", true, "user", None));
    let m = invalid(app.hypothesis_hide(&w, &h, true, "user", Some("  ")));
    assert!(m.contains("reason"), "{m}");
    // re-hiding without a new reason keeps the old one
    app.hypothesis_hide(&w, &h, true, "user", Some("first")).unwrap();
    let again = app.hypothesis_hide(&w, &h, true, "user", None).unwrap();
    assert_eq!(again["hidden_reason"], json!("first"));
}

#[test]
fn threads_ask_post_and_the_snapshot_seq() {
    let (app, w, _, p) = ws("svc-threads");
    let t = app
        .ask(&w, "why the dip?", "user", Some(&p), Some((0, 300_000)))
        .unwrap();
    let tid = s(&t["id"]);
    assert!(tid.starts_with('t'));
    assert_eq!(t["messages"][0]["text"], json!("why the dip?"));
    let e = last(&app, &w);
    assert_eq!(
        (e.kind.as_str(), e.klass.as_str(), e.object_id.as_deref()),
        ("thread.message", "intentional", Some(tid.as_str()))
    );
    assert_eq!(e.payload["anchor"], json!(p));
    assert_eq!(e.payload["selection"], json!({"start_ms": 0, "end_ms": 300_000}));
    assert_eq!(
        (&e.payload["text"], &e.payload["thread"]),
        (&json!("why the dip?"), &json!(tid))
    );
    let m = app.post_message(&w, &tid, "checking", "claude").unwrap();
    let e2 = last(&app, &w);
    assert_eq!((e2.klass.as_str(), e2.actor.as_str()), ("internal", "claude"));
    assert_eq!((&e2.payload["message"], &e2.payload["anchor"]), (&m["id"], &json!(p)));
    let texts: Vec<Value> = app.ws(&w, |con| crate::objects::thread(con, &tid)).unwrap()["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["text"].clone())
        .collect();
    assert_eq!(texts, [json!("why the dip?"), json!("checking")]);
    not_found(app.post_message(&w, "t99", "x", "claude"));
    invalid(app.post_message(&w, &tid, "  ", "claude"));
    let snap = app.snapshot(&w).unwrap();
    let msgs = snap["threads"][0]["messages"].as_array().unwrap();
    let mut by_seq: Vec<(i64, Value)> = since(&app, &w, 0)
        .into_iter()
        .filter(|e| e.kind == "thread.message")
        .map(|e| (e.seq, e.payload["message"].clone()))
        .collect();
    by_seq.sort_by_key(|x| x.0);
    assert_eq!(
        msgs.iter().map(|m| m["seq"].as_i64().unwrap()).collect::<Vec<_>>(),
        by_seq.iter().map(|x| x.0).collect::<Vec<_>>()
    );
    assert_eq!(
        msgs.iter().map(|m| m["id"].clone()).collect::<Vec<_>>(),
        by_seq.iter().map(|x| x.1.clone()).collect::<Vec<_>>()
    );
}

#[test]
fn ask_anchors_are_validated_and_a_gap_is_logged() {
    let (app, w, d, p) = ws("svc-anchors");
    let a = crate::threads::annotation_in(&json!({"kind": "note", "panel": p, "label": "n"})).unwrap();
    let a = s(&app.annotate(&w, a, "user").unwrap()["id"]);
    let h = s(&app.hypothesis_create(&w, "h", "claude", Value::Null).unwrap()["id"]);
    let f = s(&app.finding_create(&w, finding_in(&d), "claude").unwrap()["id"]);
    let g = app
        .gap_create(
            &w,
            &json!({"missing_signal": "queue depth", "needed_for": "saturation",
                    "suggestion": {"name": "queue_depth", "type": "gauge"}}),
            "claude",
        )
        .unwrap();
    let e = last(&app, &w);
    assert_eq!(
        (e.kind.as_str(), e.object_id.as_deref(), e.klass.as_str()),
        ("gap.created", Some(g.as_str()), "internal")
    );
    assert_eq!(
        e.payload,
        json!({"missing_signal": "queue depth", "needed_for": "saturation"})
    );
    let c = code_node(&app, &w, &[], &[]);
    for anchor in [&a, &h, &f, &g, &p, &c] {
        assert_eq!(
            app.ask(&w, "q", "user", Some(anchor), None).unwrap()["anchor"],
            json!(anchor)
        );
    }
    let seq = last_seq(&app, &w);
    for bad in ["nonsense", "x1", "", "p1", "p", &unknown_id("t"), &unknown_id("d")] {
        invalid(app.ask(&w, "q", "user", Some(bad), None));
    }
    for missing in ["a", "h", "f", "g", "p", "c"].map(unknown_id) {
        not_found(app.ask(&w, "q", "user", Some(&missing), None));
    }
    assert_eq!(last_seq(&app, &w), seq);
}

#[test]
fn activity_since_cursor_and_truncation() {
    let (app, w, _, _) = ws("svc-activity");
    let start = last_seq(&app, &w);
    app.hypothesis_create(&w, "h", "claude", Value::Null).unwrap();
    app.ask(&w, "hey", "user", None, None).unwrap();
    let out = app.activity(&w, Some(start), 50).unwrap();
    assert_eq!(out["last_seq"], json!(last_seq(&app, &w)));
    let types: Vec<&Value> = out["events"].as_array().unwrap().iter().map(|e| &e["type"]).collect();
    assert_eq!(types, [&json!("hypothesis.created"), &json!("thread.message")]);
    for (row, e) in out["events"].as_array().unwrap().iter().zip(since(&app, &w, start)) {
        let mut keys: Vec<&String> = row.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["actor", "object_id", "seq", "summary", "type"]);
        assert_eq!(row["summary"], json!(crate::describe::describe_event(&e)));
    }
    assert_eq!(
        app.activity(&w, None, 1).unwrap()["events"].as_array().unwrap().len(),
        1
    );
    for i in 0..3 {
        app.hypothesis_create(&w, &format!("h{i}"), "claude", Value::Null)
            .unwrap();
    }
    let out = app.activity(&w, Some(start), 2).unwrap();
    assert_eq!(out["events"].as_array().unwrap().len(), 2);
    assert_eq!(out["truncated"], json!(true));
    assert_eq!(out["next_since"], out["events"][1]["seq"]);
    assert_eq!(out["next_since"], json!(start + 2));
    let out2 = app.activity(&w, out["next_since"].as_i64(), 50).unwrap();
    let seqs: Vec<i64> = out2["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(seqs, [start + 3, start + 4, start + 5]);
    assert_eq!(out2["truncated"], json!(false));
    assert_eq!(out2["next_since"], out2["last_seq"]);
    let empty = app.activity(&w, out2["last_seq"].as_i64(), 50).unwrap();
    assert_eq!(empty["events"], json!([]));
    assert_eq!(empty["next_since"], out2["last_seq"]);
    assert_eq!(empty["truncated"], json!(false));
}

#[test]
fn a_failure_after_the_first_write_rolls_back_everything() {
    let (app, w, d, p) = ws("svc-rollback");
    app.finding_create(&w, finding_in(&d), "claude").unwrap();
    let (objects_before, seq_before) = (objects_count(&app, &w), last_seq(&app, &w));
    let mut rx = app.log.subscribe();
    let boom = |table: &str, op: &str| {
        app.ws(&w, |con| {
            Ok(con.execute_batch(&format!(
                "CREATE TRIGGER boom BEFORE {op} ON {table} BEGIN SELECT RAISE(ABORT, 'boom'); END"
            ))?)
        })
        .unwrap()
    };
    let unboom = || app.ws(&w, |con| Ok(con.execute_batch("DROP TRIGGER boom")?)).unwrap();
    // the panel's answered mark fails after the finding row and its event were written
    boom("panels", "UPDATE");
    let e = app
        .finding_create(&w, with(finding_in(&d), json!({"answers_panel": p})), "claude")
        .unwrap_err();
    assert!(format!("{e:?}").contains("boom"), "{e:?}");
    unboom();
    assert_eq!(objects_count(&app, &w), objects_before);
    assert_eq!(last_seq(&app, &w), seq_before);
    assert!(rx.try_recv().is_err(), "nothing fanned out");
    assert_eq!(app.ws(&w, |con| crate::panels::get(con, &p)).unwrap().status, "open");
    // the hypothesis link fails
    let h = s(&app.hypothesis_create(&w, "h", "claude", Value::Null).unwrap()["id"]);
    rx.try_recv().unwrap();
    let (seq, rows) = (last_seq(&app, &w), objects_count(&app, &w));
    boom("edge", "INSERT");
    app.finding_create(
        &w,
        with(finding_in(&d), json!({"hypotheses": [{"id": h, "stance": "for"}]})),
        "claude",
    )
    .unwrap_err();
    unboom();
    assert_eq!((last_seq(&app, &w), objects_count(&app, &w)), (seq, rows));
    assert!(rx.try_recv().is_err());
}

#[test]
fn highlight_and_unhighlight() {
    let app = open("svc-highlight");
    let w = bound(&app);
    not_found(app.highlight(&w, &unknown_id("p"), "claude", None, None));
    invalid(app.highlight(&w, "zz", "claude", None, None));
    let h = s(&app.hypothesis_create(&w, "saturation", "claude", Value::Null).unwrap()["id"]);
    app.highlight(&w, &h, "claude", Some("look"), Some(1000)).unwrap();
    let e = last(&app, &w);
    assert_eq!(
        (e.kind.as_str(), e.object_id.as_deref(), e.klass.as_str()),
        ("object.highlighted", Some(h.as_str()), "internal")
    );
    assert_eq!(e.payload, json!({"note": "look", "ttl_ms": 1000}));
    app.highlight(&w, &h, "user", Some("why?"), None).unwrap();
    let u = last(&app, &w);
    assert_eq!((u.klass.as_str(), &u.payload["ttl_ms"]), ("intentional", &Value::Null));
    app.unhighlight(&w, &h, "user").unwrap();
    let c = last(&app, &w);
    assert_eq!(
        (c.kind.as_str(), c.object_id.as_deref(), c.klass.as_str()),
        ("object.unhighlighted", Some(h.as_str()), "internal")
    );
    not_found(app.highlight(&w, &unknown_id("c"), "claude", None, None));
    invalid(app.highlight(&w, &h, "claude", None, Some(0)));
    let node = code_node(&app, &w, &[], &[]);
    app.highlight(&w, &node, "claude", Some("see the code"), None).unwrap();
    assert_eq!(last(&app, &w).object_id.as_deref(), Some(node.as_str()));
    app.unhighlight(&w, &node, "claude").unwrap();
    assert_eq!(last(&app, &w).object_id.as_deref(), Some(node.as_str()));
}

#[test]
fn annotation_kind_rules() {
    // was test_models.py's AnnotationIn cases
    for (data, ok) in [
        (json!({"kind": "event", "t_start_ms": 5}), true),
        (json!({"kind": "event"}), false),
        (json!({"kind": "region", "t_start_ms": 5, "t_end_ms": 9}), true),
        (json!({"kind": "region", "t_start_ms": 9, "t_end_ms": 5}), false),
        (json!({"kind": "threshold", "value": 0.5}), true),
        (json!({"kind": "threshold"}), false),
        (json!({"kind": "band", "value": 1, "value_hi": 2}), true),
        (json!({"kind": "band", "value": 2, "value_hi": 1}), false),
        (json!({"kind": "note", "panel": "p1", "label": "odd dip"}), true),
        (json!({"kind": "note", "label": "odd dip"}), false),
        (json!({"kind": "note", "panel": "p1"}), false),
        // server fields are not inputs
        (json!({"kind": "event", "t_start_ms": 1, "id": "a9"}), false),
        (json!({"kind": "event", "t_start_ms": 1, "deleted": true}), false),
    ] {
        assert_eq!(crate::threads::annotation_in(&data).is_ok(), ok, "{data}");
    }
}
