//! Workspace isolation (was tests/unit/test_workspace_isolation.py; design workspace-scoping
//! R3, R4): each workspace is its own file, so an update addressed to the wrong workspace finds
//! nothing there; a call acts on an object in the object's own workspace, and an explicit
//! `workspace` naming another is WrongWorkspace (R3); references stay in one workspace (R4).

use serde_json::{Value, json};

use super::kit::*;
use crate::error::AppError;
use crate::scope::{self, Scope};
use crate::{App, objects, panels};

fn scope() -> Value {
    json!({
        "source": "default", "selector": "up", "step": "1m", "aggregation": "mean",
        "time_range": {"start_ms": 0, "end_ms": 11 * STEP},
    })
}

fn wrong_workspace<T: std::fmt::Debug>(what: &str, r: crate::Result<T>, owner: &str) -> String {
    match r {
        Err(AppError::WrongWorkspace { message, workspace }) => {
            assert_eq!(workspace, owner, "{what}: {message}");
            message
        }
        other => panic!("{what}: expected WrongWorkspace, got {other:?}"),
    }
}

struct W1 {
    wid: String,
    panel: String,
    closed: String,
    h: String,
    f: String,
    annotation: String,
    thread: String,
    group: String,
    code: String,
}

fn seed(app: &App) -> W1 {
    let wid = bound(app);
    let d = series(app, &[]);
    let p = panel(app, &wid, "Level?", &[&d]);
    let closed = panel(app, &wid, "Closed?", &[&d]);
    app.close_panel(&wid, &closed, "user").unwrap();
    let h = s(&app
        .hypothesis_create(&wid, "db is slow", "claude", Value::Null)
        .unwrap()["id"]);
    let f = app
        .finding_create(
            &wid,
            json!({"claim": "c", "scope": scope(), "evidence": [{"kind": "panel", "panel": p}]}),
            "claude",
        )
        .unwrap();
    let a = crate::threads::annotation_in(&json!({"kind": "note", "panel": p, "label": "x"})).unwrap();
    let a = app.annotate(&wid, a, "user").unwrap();
    let t = app.ask(&wid, "why?", "user", None, None).unwrap();
    let group = app
        .ws_tx(&wid, |tx| {
            let id = app.mint(tn_model::ids::Kind::Group);
            let g = json!({"id": id, "kind": "use", "closed": false, "roles": [{"role": "x", "panel": p}],
                           "created_at_ms": 0});
            objects::insert(tx, "panel_group", &g, None)?;
            Ok(id)
        })
        .unwrap();
    let code = code_node(app, &wid, &[], &[]);
    W1 {
        wid,
        panel: p,
        closed,
        h,
        f: s(&f["id"]),
        annotation: s(&a["id"]),
        thread: s(&t["id"]),
        group,
        code,
    }
}

fn snapshot_of(app: &App, w: &W1) -> Value {
    app.ws(&w.wid, |con| {
        let p = |id: &str| -> crate::Result<Value> { Ok(panels::get(con, id)?.to_json()) };
        Ok(json!({
            "panel": p(&w.panel)?, "closed": p(&w.closed)?,
            "h": objects::get(con, "hypothesis", &w.h)?,
            "f": objects::get(con, "finding", &w.f)?,
            "a": objects::get(con, "annotation", &w.annotation)?,
            "t": objects::thread(con, &w.thread)?,
            "g": objects::get(con, "panel_group", &w.group)?,
            "c": objects::get(con, "code", &w.code)?,
            "edges": crate::evidence::graph_view(con)?,
            "events": app.log.since(con, &w.wid, 0, 1000)?.len(),
        }))
    })
    .unwrap()
}

#[test]
fn an_update_addressed_to_another_workspace_finds_nothing_and_changes_nothing() {
    let app = open("iso-table");
    let w = seed(&app);
    let w2 = new_workspace(&app, "second");
    let before = snapshot_of(&app, &w);
    let events_w2 = app.ws(&w2, |con| app.log.since(con, &w2, 0, 1000)).unwrap().len();
    type Call<'a> = Box<dyn Fn() -> crate::Result<Value> + 'a>;
    let a = &app;
    let ok = |v: Value| -> crate::Result<Value> { Ok(v) };
    let calls: Vec<(&str, Call)> = vec![
        (
            "close_panel",
            Box::new(|| a.close_panel(&w2, &w.panel, "user").map(|p| p.to_json())),
        ),
        (
            "reopen_panel",
            Box::new(|| a.reopen_panel(&w2, &w.closed, "user").map(|p| p.to_json())),
        ),
        (
            "set_spec",
            Box::new(|| {
                a.ws_tx(&w2, |con| panels::set_spec(con, &w.panel, &json!({"x": 1})))
                    .map(|p| p.to_json())
            }),
        ),
        (
            "hypothesis_status",
            Box::new(|| a.hypothesis_status(&w2, &w.h, "supported", "user", None, None, None)),
        ),
        (
            "hypothesis_hide",
            Box::new(|| a.hypothesis_hide(&w2, &w.h, true, "user", Some("why"))),
        ),
        (
            "finding_verdict",
            Box::new(|| a.finding_verdict(&w2, &w.f, "accepted", "user", None)),
        ),
        (
            "delete_annotation",
            Box::new(|| a.delete_annotation(&w2, &w.annotation, "user")),
        ),
        (
            "post_message",
            Box::new(|| a.post_message(&w2, &w.thread, "hi", "user")),
        ),
        ("close_group", Box::new(|| a.close_group(&w2, &w.group, "user"))),
        (
            "objects::update (code)",
            Box::new(|| {
                a.ws_tx(&w2, |con| {
                    objects::update(con, &w.code, &json!({"id": w.code, "status": "failed"}))
                })
                .and_then(|_| ok(Value::Null))
            }),
        ),
    ];
    for (what, call) in &calls {
        match call() {
            Err(AppError::NotFound(_)) => {}
            other => panic!("{what}: expected NotFound, got {other:?}"),
        }
    }
    assert_eq!(snapshot_of(&app, &w), before, "nothing in w1 changed");
    let after = app.ws(&w2, |con| app.log.since(con, &w2, 0, 1000)).unwrap().len();
    assert_eq!(after, events_w2, "a refused update logs nothing in w2 either");
    // in its own workspace: allowed
    assert!(app.close_panel(&w.wid, &w.panel, "user").unwrap().closed);
}

#[test]
fn r3_an_object_is_acted_on_where_it_is_and_an_explicit_mismatch_is_refused() {
    let app = open("iso-home");
    let w = seed(&app);
    let w2 = new_workspace(&app, "second");
    for (id, what) in [
        (&w.panel, "panel"),
        (&w.h, "hypothesis"),
        (&w.thread, "thread"),
        (&w.code, "code"),
    ] {
        assert_eq!(
            scope::home(&app, &Scope::bound(&w2), id, what).unwrap(),
            w.wid,
            "{what}"
        );
        assert_eq!(scope::home(&app, &Scope::explicit(&w.wid), id, what).unwrap(), w.wid);
        let m = wrong_workspace(what, scope::home(&app, &Scope::explicit(&w2), id, what), &w.wid);
        assert_eq!(
            m,
            format!(
                "{id} belongs to workspace {} 'Workspace 1', not {w2} 'second' (the `workspace` passed): \
                 omit `workspace` to act on it where it is",
                w.wid
            )
        );
    }
    not_found(scope::home(&app, &Scope::bound(&w2), &unknown_id("h"), "hypothesis"));
    // reply joins the thread's own workspace, whichever the session is bound to
    let m = app.reply(&Scope::bound(&w2), &w.thread, "answer", "claude").unwrap();
    assert!(app.ws(&w.wid, |con| objects::get(con, "message", &s(&m["id"]))).is_ok());
    wrong_workspace(
        "reply",
        app.reply(&Scope::explicit(&w2), &w.thread, "x", "claude"),
        &w.wid,
    );
}

#[test]
fn r4_references_stay_in_one_workspace() {
    let app = open("iso-refs");
    let w = seed(&app);
    let w2 = new_workspace(&app, "second");
    let h2 = s(&app.hypothesis_create(&w2, "w2's", "claude", Value::Null).unwrap()["id"]);
    let d = series(&app, &[]);
    let events_w2 = app.ws(&w2, |con| app.log.since(con, &w2, 0, 1000)).unwrap().len();
    let a = crate::threads::annotation_in(&json!({"kind": "note", "panel": w.panel, "label": "x"})).unwrap();
    let refused: Vec<(&str, crate::Result<Value>)> = vec![
        (
            "finding_create evidence",
            app.finding_create(
                &w2,
                json!({"claim": "c", "scope": scope(), "evidence": [{"kind": "panel", "panel": w.panel}]}),
                "claude",
            ),
        ),
        (
            "finding_create hypotheses",
            app.finding_create(
                &w2,
                json!({"claim": "c", "scope": scope(), "hypotheses": [{"id": w.h, "stance": "for"}],
                       "evidence": [{"kind": "statistic", "dataset": d, "name": "n", "value": 1.0,
                                     "exact": true, "method": "count"}]}),
                "claude",
            ),
        ),
        (
            "hypothesis_link_finding (foreign finding)",
            app.hypothesis_link_finding(&w2, &h2, &w.f, "for", "claude"),
        ),
        ("annotate", app.annotate(&w2, a, "user")),
        ("ask anchor", app.ask(&w2, "why?", "user", Some(&w.panel), None)),
    ];
    for (what, r) in refused {
        let m = wrong_workspace(what, r, &w.wid);
        assert!(m.contains("references stay inside one workspace"), "{what}: {m}");
    }
    let g2 = app.ws(&w2, crate::evidence::graph_view).unwrap();
    assert_eq!(g2["edges"], json!([]), "the refused link left no edge: {g2}");
    let after = app.ws(&w2, |con| app.log.since(con, &w2, 0, 1000)).unwrap().len();
    assert_eq!(after, events_w2);
}

#[test]
fn lists_are_per_workspace_and_ids_unique_across_them() {
    let app = open("iso-lists");
    let w1 = bound(&app);
    let p1 = panel(&app, &w1, "q1", &[]);
    let w2 = new_workspace(&app, "w2");
    let p2 = panel(&app, &w2, "q2", &[]);
    let h = s(&app.hypothesis_create(&w2, "db is slow", "claude", Value::Null).unwrap()["id"]);
    assert_ne!(p1, p2);
    let ids = |wid: &str| -> Vec<String> {
        app.ws(wid, |con| {
            Ok(panels::list(con, true)?
                .into_iter()
                .map(|p| p.id.into_string())
                .collect())
        })
        .unwrap()
    };
    assert_eq!(ids(&w2), std::slice::from_ref(&p2));
    assert_eq!(ids(&w1), std::slice::from_ref(&p1));
    assert!(app.ws(&w1, objects::hypotheses).unwrap().is_empty());
    not_found(app.ws(&w1, |con| objects::get(con, "hypothesis", &h)));
    assert_eq!(scope::locate(&app, &h, None).unwrap().as_deref(), Some(w2.as_str()));
    assert_eq!(
        scope::locate(&app, &p1, Some(&w2)).unwrap().as_deref(),
        Some(w1.as_str())
    );
    assert_eq!(scope::locate(&app, &unknown_id("p"), None).unwrap(), None);
}

#[test]
fn every_object_kind_is_inserted_into_its_workspace() {
    let app = open("iso-kinds");
    let w1 = bound(&app);
    panel(&app, &w1, "q", &[]);
    let w2 = new_workspace(&app, "w2");
    let d = series(&app, &[]);
    let p2 = panel(&app, &w2, "q2", &[&d]);
    app.hypothesis_create(&w2, "h", "claude", Value::Null).unwrap();
    app.finding_create(
        &w2,
        json!({"claim": "c", "scope": scope(), "evidence": [{"kind": "panel", "panel": p2}]}),
        "claude",
    )
    .unwrap();
    app.gap_create(&w2, &json!({"missing_signal": "m", "needed_for": "n"}), "claude")
        .unwrap();
    let a = crate::threads::annotation_in(&json!({"kind": "note", "panel": p2, "label": "x"})).unwrap();
    app.annotate(&w2, a, "user").unwrap();
    let t = app.ask(&w2, "why?", "user", None, None).unwrap();
    app.post_message(&w2, &s(&t["id"]), "more", "user").unwrap();
    code_node(&app, &w2, &[], &[]);
    app.set_focus(&w2, 1, 2, "user").unwrap();
    let kinds = |wid: &str| -> Vec<String> {
        app.ws(wid, |con| {
            let mut st = con.prepare("SELECT kind FROM objects ORDER BY rowid")?;
            let rows = st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .unwrap()
    };
    assert!(kinds(&w1).is_empty(), "{:?}", kinds(&w1));
    let in_w2 = kinds(&w2);
    let mut seen: Vec<&str> = in_w2.iter().map(String::as_str).collect();
    seen.sort();
    seen.dedup();
    assert_eq!(
        seen,
        [
            "annotation",
            "code",
            "finding",
            "gap",
            "hypothesis",
            "message",
            "thread"
        ]
    );
    // every event of these is in w2's log; w1 has only its own
    let evs = app.ws(&w2, |con| app.log.since(con, &w2, 0, 1000)).unwrap();
    assert!(evs.iter().any(|e| e.kind == "focus.changed"));
    assert!(evs.iter().any(|e| e.kind == "workspace.created"));
    let evs1 = app.ws(&w1, |con| app.log.since(con, &w1, 0, 1000)).unwrap();
    assert!(evs1.iter().all(|e| e.kind != "focus.changed"));
}

#[test]
fn threads_are_scoped_and_get_by_id_keeps_its_messages() {
    let app = open("iso-threads");
    let w1 = bound(&app);
    let t1 = s(&app.ask(&w1, "hello", "user", None, None).unwrap()["id"]);
    let w2 = new_workspace(&app, "w2");
    let t2 = s(&app.ask(&w2, "other", "user", None, None).unwrap()["id"]);
    let ids = |wid: &str| -> Vec<Value> {
        app.ws(wid, |con| {
            Ok(objects::threads(con)?.into_iter().map(|t| t["id"].clone()).collect())
        })
        .unwrap()
    };
    assert_eq!(ids(&w2), [json!(t2)]);
    assert_eq!(ids(&w1), [json!(t1)]);
    let texts: Vec<Value> = app.ws(&w1, |con| objects::thread(con, &t1)).unwrap()["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["text"].clone())
        .collect();
    assert_eq!(texts, [json!("hello")]);
}

#[test]
fn settings_are_per_workspace() {
    let app = open("iso-settings");
    let w1 = bound(&app);
    crate::panel_ops::set_default_range(&app, &w1, "now-3h").unwrap();
    let w2 = new_workspace(&app, "w2");
    let get = |w: &str| crate::panel_ops::get_default_range(&app, w).unwrap();
    assert_eq!(get(&w2), json!("now-1h"));
    crate::panel_ops::set_default_range(&app, &w2, "now-6h").unwrap();
    assert_eq!(get(&w1), json!("now-3h"));
    assert_eq!(get(&w2), json!("now-6h"));
}
