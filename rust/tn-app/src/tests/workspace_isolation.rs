//! Workspace isolation (was tests/unit/test_workspace_isolation.py): lists are per workspace,
//! ids are global, and every update of an object from another workspace is refused with
//! WrongWorkspace, changing nothing.

use serde_json::{Value, json};

use super::kit::*;
use crate::error::AppError;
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
    let wid = app.active();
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
        .tx(|tx| {
            let id = tn_store::workspace_db::next_id(tx, "pg")?;
            let g = json!({"id": id, "kind": "use", "closed": false, "roles": [{"role": "x", "panel": p}],
                           "created_at_ms": 0});
            objects::insert(tx, &wid, "panel_group", &g, None)?;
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
    app.with(|con| {
        let p = |id: &str| -> crate::Result<Value> { Ok(panels::get(con, id)?.to_json()) };
        Ok(json!({
            "panel": p(&w.panel)?, "closed": p(&w.closed)?,
            "h": objects::get(con, "hypothesis", &w.h)?,
            "f": objects::get(con, "finding", &w.f)?,
            "a": objects::get(con, "annotation", &w.annotation)?,
            "t": objects::thread(con, &w.thread)?,
            "g": objects::get(con, "panel_group", &w.group)?,
            "c": objects::get(con, "code", &w.code)?,
            "edges": crate::evidence::graph_view(con, &w.wid)?,
            "events": app.log.since(con, &w.wid, 0, 1000)?.len(),
        }))
    })
    .unwrap()
}

#[test]
fn every_update_call_site_refuses_another_workspaces_object() {
    let app = open("iso-table");
    let w = seed(&app);
    let w1 = w.wid.clone();
    let w2 = new_workspace(&app, "second");
    let before = snapshot_of(&app, &w);
    let events_w2 = app.with(|con| app.log.since(con, &w2, 0, 1000)).unwrap().len();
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
                a.with(|con| panels::set_spec(con, &w2, &w.panel, &json!({"x": 1})))
                    .map(|p| p.to_json())
            }),
        ),
        (
            "finding_create answers_panel",
            Box::new(|| {
                a.finding_create(
                    &w2,
                    json!({"claim": "c", "scope": scope(), "answers_panel": w.panel,
                           "evidence": [{"kind": "panel", "panel": w.panel}]}),
                    "claude",
                )
            }),
        ),
        (
            "finding_create hypotheses",
            Box::new(|| {
                a.finding_create(
                    &w2,
                    json!({"claim": "c", "scope": scope(), "hypotheses": [{"id": w.h, "stance": "for"}],
                           "evidence": [{"kind": "panel", "panel": w.panel}]}),
                    "claude",
                )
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
            "hypothesis_link_finding",
            Box::new(|| a.hypothesis_link_finding(&w2, &w.h, &w.f, "for", "claude")),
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
                a.with(|con| objects::update(con, &w2, &w.code, &json!({"id": w.code, "status": "failed"})))
                    .and_then(|_| ok(Value::Null))
            }),
        ),
    ];
    for (what, call) in &calls {
        let m = wrong_workspace(what, call(), &w1);
        assert!(m.contains(&w1), "{what}: {m}");
    }
    assert_eq!(snapshot_of(&app, &w), before, "nothing in w1 changed");
    let after = app.with(|con| app.log.since(con, &w2, 0, 1000)).unwrap().len();
    assert_eq!(after, events_w2, "a refused update logs nothing in w2 either");
    // the hypothesis_link_finding with w2's own hypothesis still refuses: the finding is w1's
    let h2 = s(&app.hypothesis_create(&w2, "w2's", "claude", Value::Null).unwrap()["id"]);
    wrong_workspace(
        "hypothesis_link_finding (foreign finding)",
        app.hypothesis_link_finding(&w2, &h2, &w.f, "for", "claude"),
        &w1,
    );
    let g2 = app.with(|con| crate::evidence::graph_view(con, &w2)).unwrap();
    assert_eq!(g2["edges"], json!([]), "the refused link left no edge: {g2}");
    // same workspace: allowed
    assert!(app.close_panel(&w1, &w.panel, "user").unwrap().closed);
}

#[test]
fn wrong_workspace_message_names_object_workspace_title_and_remedy() {
    let app = open("iso-msg");
    let w1 = app.active();
    let p = panel(&app, &w1, "q1", &[]);
    let w2 = new_workspace(&app, "w2");
    let m = wrong_workspace("close", app.close_panel(&w2, &p, "user"), &w1);
    assert_eq!(
        m,
        format!("{p} belongs to workspace {w1} 'Workspace 1'; workspace_switch to it first")
    );
    // a workspace id not in the workspaces table: the id only
    let h = app
        .with(|con| {
            objects::insert(
                con,
                "w9",
                "hypothesis",
                &json!({"id": "h77", "status": "proposed"}),
                None,
            )?;
            Ok(())
        })
        .map(|_| "h77".to_string())
        .unwrap();
    let m = wrong_workspace("hide", app.hypothesis_hide(&w1, &h, true, "user", None), "w9");
    assert_eq!(m, format!("{h} belongs to workspace w9; workspace_switch to it first"));
}

#[test]
fn lists_are_disjoint_ids_global_and_owner_reports_the_workspace() {
    let app = open("iso-lists");
    let w1 = app.active();
    let p1 = panel(&app, &w1, "q1", &[]);
    let w2 = new_workspace(&app, "w2");
    let p2 = panel(&app, &w2, "q2", &[]);
    let h = s(&app.hypothesis_create(&w2, "db is slow", "claude", Value::Null).unwrap()["id"]);
    assert_ne!(p1, p2);
    app.with(|con| {
        let ids = |wid: &str| -> crate::Result<Vec<String>> {
            Ok(panels::list(con, wid, true)?.into_iter().map(|p| p.id).collect())
        };
        assert_eq!(ids(&w2)?, std::slice::from_ref(&p2));
        assert_eq!(ids(&w1)?, std::slice::from_ref(&p1));
        assert!(objects::hypotheses(con, &w1)?.is_empty());
        assert_eq!(
            objects::get(con, "hypothesis", &h)?["id"],
            json!(h),
            "get by id is global"
        );
        assert_eq!(panels::get(con, &p2)?.id, p2);
        assert_eq!(panels::owner(con, &p2)?.as_deref(), Some(w2.as_str()));
        assert_eq!(objects::owner(con, &h)?.as_deref(), Some(w2.as_str()));
        assert_eq!(panels::owner(con, "p999")?, None);
        assert_eq!(objects::owner(con, "h999")?, None);
        Ok(())
    })
    .unwrap();
}

#[test]
fn every_object_kind_is_inserted_into_its_workspace() {
    let app = open("iso-kinds");
    let w1 = app.active();
    let p = panel(&app, &w1, "q", &[]);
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
    // an annotation in w2 on w1's panel is w2's
    let a = crate::threads::annotation_in(&json!({"kind": "note", "panel": p, "label": "x"})).unwrap();
    app.annotate(&w2, a, "user").unwrap();
    let t = app.ask(&w2, "why?", "user", None, None).unwrap();
    app.post_message(&w2, &s(&t["id"]), "more", "user").unwrap();
    code_node(&app, &w2, &[], &[]);
    app.set_focus(&w2, 1, 2, "user").unwrap();
    let kinds: Vec<(String, String)> = app
        .with(|con| {
            let mut st = con.prepare("SELECT kind, workspace FROM objects ORDER BY rowid")?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .unwrap();
    let mut seen: Vec<&str> = kinds.iter().map(|(k, _)| k.as_str()).collect();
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
    assert!(kinds.iter().all(|(_, w)| *w == w2), "{kinds:?}");
    let panel_ws: Vec<String> = app
        .with(|con| {
            let mut st = con.prepare("SELECT workspace FROM panels WHERE id = ?1")?;
            Ok(st.query_map([&p2], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
        })
        .unwrap();
    assert_eq!(panel_ws, std::slice::from_ref(&w2));
    // every event of these is w2's (the workspace.opened of w2 included); w1 has only its own
    app.with(|con| {
        let evs = app.log.since(con, &w2, 0, 1000)?;
        assert!(evs.iter().all(|e| e.workspace == w2));
        assert!(evs.iter().any(|e| e.kind == "focus.changed"));
        assert!(
            app.log
                .since(con, &w1, 0, 1000)?
                .iter()
                .all(|e| e.kind != "focus.changed")
        );
        Ok(())
    })
    .unwrap();
}

#[test]
fn threads_are_scoped_and_get_by_id_keeps_its_messages() {
    let app = open("iso-threads");
    let w1 = app.active();
    let t1 = s(&app.ask(&w1, "hello", "user", None, None).unwrap()["id"]);
    let w2 = new_workspace(&app, "w2");
    let t2 = s(&app.ask(&w2, "other", "user", None, None).unwrap()["id"]);
    app.with(|con| {
        let ids = |wid: &str| -> crate::Result<Vec<Value>> {
            Ok(objects::threads(con, wid)?
                .into_iter()
                .map(|t| t["id"].clone())
                .collect())
        };
        assert_eq!(ids(&w2)?, [json!(t2)]);
        assert_eq!(ids(&w1)?, [json!(t1)]);
        let texts: Vec<Value> = objects::thread(con, &t1)?["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["text"].clone())
            .collect();
        assert_eq!(texts, [json!("hello")]);
        Ok(())
    })
    .unwrap();
    // reply joins the thread's own workspace, whichever is active
    let m = app.reply(&t1, "answer", "claude").unwrap();
    let owner = app.with(|con| objects::owner(con, &s(&m["id"]))).unwrap();
    assert_eq!(owner.as_deref(), Some(w1.as_str()));
}

#[test]
fn settings_are_per_workspace() {
    let app = open("iso-settings");
    let w1 = app.active();
    crate::panel_ops::set_default_range(&app, "now-3h").unwrap();
    let w2 = new_workspace(&app, "w2");
    let get = |app: &App| crate::panel_ops::get_default_range(app).unwrap();
    assert_eq!(get(&app), json!("now-1h"));
    crate::panel_ops::set_default_range(&app, "now-6h").unwrap();
    app.workspace_switch(&w1, "user", false).unwrap();
    assert_eq!(get(&app), json!("now-3h"));
    app.workspace_switch(&w2, "user", false).unwrap();
    assert_eq!(get(&app), json!("now-6h"));
}
