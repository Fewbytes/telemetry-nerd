//! Workspace create/switch/update/list and the reads (was tests/unit/test_workspace_ops.py,
//! test_workspace_registry.py and the panel/brief half of test_workspace_service.py): the
//! switch and update event rules, list caps, title/question limits, counts, close/reopen
//! no-ops, and the brief's byte budget.

use serde_json::{Value, json};

use super::kit::*;
use crate::App;
use crate::events::Event;
use crate::workspaces::{BRIEF_BUDGET_BYTES, QUESTION_MAX, TITLE_MAX};

fn events_of(app: &App, wid: &str, kind: &str) -> Vec<Event> {
    app.with(|con| app.log.since(con, wid, 0, 10_000))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .collect()
}

fn last_seq(app: &App) -> i64 {
    app.with(|con| app.log.last_seq(con)).unwrap()
}

fn scope() -> Value {
    json!({"source": "default", "selector": "up", "step": "1m", "aggregation": "avg",
           "time_range": {"start_ms": 0, "end_ms": 11 * STEP}})
}

fn count_finding(app: &App, wid: &str, d: &str, claim: &str, hyps: Value) -> Value {
    app.finding_create(
        wid,
        json!({"claim": claim, "scope": scope(), "hypotheses": hyps,
               "evidence": [{"kind": "statistic", "dataset": d, "name": "n", "value": 1.0,
                             "exact": true, "method": "count"}]}),
        "claude",
    )
    .unwrap()
}

#[test]
fn create_switches_and_the_old_workspace_is_untouched() {
    let app = open("ops-create");
    let w1 = app.active();
    let d = series(&app, &[]);
    let p = panel(&app, &w1, "q1", &[&d]);
    app.hypothesis_create(&w1, "db is slow", "claude", Value::Null).unwrap();
    count_finding(&app, &w1, &d, "c", json!([]));
    let t = app.ask(&w1, "why?", "user", Some(&p), None).unwrap();
    crate::panel_ops::set_default_range(&app, "now-6h").unwrap();
    let before = app.snapshot(&w1).unwrap();

    let out = app.workspace_create("checkout p99", Some("why?"), "claude").unwrap();
    let w2 = s(&out["workspace"]["id"]);
    assert_eq!(out["created"], json!(true));
    assert_eq!(out["previous"], json!(w1));
    assert!(app.active() == w2 && w2 != w1);
    let snap = app.snapshot(&w2).unwrap();
    for key in ["panels", "findings", "hypotheses", "threads"] {
        assert_eq!(snap[key], json!([]), "{key}");
    }
    assert_eq!(crate::panel_ops::get_default_range(&app).unwrap(), json!("now-1h"));

    let back = app.workspace_switch(&w1, "claude", false).unwrap();
    assert_eq!(back["previous"], json!(w2));
    assert!(!back.contains_key("created"));
    let after = app.snapshot(&w1).unwrap();
    for key in ["panels", "findings", "hypotheses", "threads"] {
        assert_eq!(after[key], before[key], "{key}");
        assert_ne!(after[key], json!([]), "{key}");
    }
    let ids: Vec<&Value> = back["open_threads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| &x["id"])
        .collect();
    assert_eq!(ids, [&t["id"]]);
    assert_eq!(crate::panel_ops::get_default_range(&app).unwrap(), json!("now-6h"));
}

#[test]
fn switch_events_noops_and_unknown_ids() {
    let app = open("ops-switch");
    let w1 = app.active();
    let out = app.workspace_create("two", None, "user").unwrap();
    let w2 = s(&out["workspace"]["id"]);
    let opened = events_of(&app, &w2, "workspace.opened");
    assert_eq!(opened.len(), 1);
    let e = &opened[0];
    assert_eq!(
        (e.klass.as_str(), e.workspace.as_str(), e.actor.as_str()),
        ("intentional", w2.as_str(), "user")
    );
    assert_eq!(
        e.payload,
        json!({"title": "two", "question": null, "created": true, "from": w1})
    );
    app.workspace_switch(&w1, "user", false).unwrap();
    let opened = events_of(&app, &w1, "workspace.opened");
    let e = opened.last().unwrap();
    assert_eq!(e.klass, "intentional");
    assert_eq!((&e.payload["from"], &e.payload["created"]), (&json!(w2), &json!(false)));

    let app = open("ops-switch-claude");
    let out = app.workspace_create("two", None, "claude").unwrap();
    let opened = events_of(&app, &s(&out["workspace"]["id"]), "workspace.opened");
    assert_eq!(opened[0].klass, "internal", "Claude's own switch never echoes back");

    // switching to the active workspace: no event, no UI frame
    let app = open("ops-switch-noop");
    let w1 = app.active();
    let mut ui = app.subscribe_ui();
    let n = events_of(&app, &w1, "workspace.opened").len();
    let out = app.workspace_switch(&w1, "user", false).unwrap();
    assert_eq!((&out["workspace"]["id"], &out["previous"]), (&json!(w1), &json!(w1)));
    assert_eq!(events_of(&app, &w1, "workspace.opened").len(), n);
    assert!(ui.rx.try_recv().is_err());
    not_found(app.workspace_switch("w99", "user", false));
}

#[test]
fn archive_is_refused_for_the_active_workspace_and_undone_by_switching() {
    let app = open("ops-archive");
    let w1 = app.active();
    let m = invalid(app.workspace_update(&w1, None, None, Some(true), "user"));
    assert!(m.contains("switch to another"), "{m}");
    assert!(!info(&app, &w1).unwrap().archived);
    new_workspace(&app, "two");
    app.workspace_update(&w1, None, None, Some(true), "user").unwrap();
    let ids = |all| -> Vec<String> {
        app.workspace_list(all, None)
            .unwrap()
            .1
            .into_iter()
            .map(|w| w.id)
            .collect()
    };
    assert!(!ids(false).contains(&w1));
    assert!(ids(true).contains(&w1));
    let updated = events_of(&app, &w1, "workspace.updated").len();
    let opened = events_of(&app, &w1, "workspace.opened").len();
    let out = app.workspace_switch(&w1, "user", false).unwrap();
    assert_eq!(out["workspace"]["archived"], json!(false));
    assert!(!info(&app, &w1).unwrap().archived);
    assert_eq!(app.active(), w1);
    assert_eq!(
        events_of(&app, &w1, "workspace.updated").len(),
        updated,
        "the switch logs no update"
    );
    assert_eq!(events_of(&app, &w1, "workspace.opened").len(), opened + 1);
    let charts = app
        .with(|con| crate::workspaces::ensure_charts(con, app.now_ms()))
        .unwrap()
        .id;
    let m = invalid(app.workspace_update(&charts, None, None, Some(true), "user"));
    assert!(m.contains("cannot be archived"), "{m}");
}

#[test]
fn update_logs_what_changed_and_list_caps_with_more() {
    let app = open("ops-update");
    let w1 = app.active();
    app.workspace_update(&w1, Some("renamed"), None, None, "user").unwrap();
    app.workspace_update(&w1, Some("renamed"), None, None, "user").unwrap(); // nothing changed
    let up = events_of(&app, &w1, "workspace.updated");
    assert_eq!(up.len(), 1);
    assert_eq!(
        (&up[0].payload, up[0].klass.as_str()),
        (&json!({"title": "renamed"}), "ambient")
    );
    invalid(app.workspace_update(&w1, Some(" "), None, None, "user"));

    let app = open("ops-question");
    let w1 = app.active();
    app.workspace_update(&w1, None, Some("why?"), None, "user").unwrap();
    let i = app.workspace_update(&w1, None, Some(""), None, "user").unwrap();
    assert_eq!(i.question, None);
    assert_eq!(info(&app, &w1).unwrap().question, None);
    let e = events_of(&app, &w1, "workspace.updated").pop().unwrap();
    assert_eq!(e.payload, json!({"question": null}));
    assert_eq!(crate::describe::describe_event(&e), "user cleared the question of w1");
    app.workspace_update(&w1, Some("still"), None, None, "user").unwrap(); // None leaves it
    assert_eq!(info(&app, &w1).unwrap().question, None);

    let app = open("ops-list");
    for i in 0..3 {
        app.workspace_create(&format!("w{i}"), None, "claude").unwrap();
    }
    let (active, shown, more) = app.workspace_list(false, Some(2)).unwrap();
    assert_eq!((shown.len(), more), (2, 2));
    assert_eq!(active, app.active());
    assert_eq!(
        shown[0].id,
        app.active(),
        "the active workspace is the most recently opened"
    );

    // the UI hears of create and update
    let app = open("ops-notify");
    let mut ui = app.subscribe_ui();
    let w2 = new_workspace(&app, "two");
    let f = ui.rx.try_recv().unwrap();
    assert_eq!((&f["kind"], &f["active"]["id"]), (&json!("workspace"), &json!(w2)));
    app.workspace_update(&w2, Some("three"), None, None, "user").unwrap();
    assert_eq!(ui.rx.try_recv().unwrap()["active"]["title"], json!("three"));
}

#[test]
fn titles_and_questions_are_stripped_and_capped() {
    let app = open("ops-caps");
    let w1 = app.active();
    let t = |n| "t".repeat(n);
    let q = |n| "q".repeat(n);
    let m = invalid(app.workspace_create(&t(TITLE_MAX + 1), None, "claude"));
    assert!(m.contains("120"), "{m}");
    let m = invalid(app.workspace_create("ok", Some(&q(QUESTION_MAX + 1)), "claude"));
    assert!(m.contains("500"), "{m}");
    let m = invalid(app.workspace_update(&w1, Some(&t(TITLE_MAX + 1)), None, None, "user"));
    assert!(m.contains("120"), "{m}");
    let m = invalid(app.workspace_update(&w1, None, Some(&q(QUESTION_MAX + 1)), None, "user"));
    assert!(m.contains("500"), "{m}");
    invalid(app.workspace_create("   ", None, "claude"));
    let out = app
        .workspace_create(&t(TITLE_MAX), Some(&q(QUESTION_MAX)), "claude")
        .unwrap();
    assert_eq!(out["workspace"]["title"], json!(t(TITLE_MAX)));
    let w = s(&out["workspace"]["id"]);
    let out = app.workspace_create("two", Some("  "), "claude").unwrap();
    assert_eq!(out["workspace"]["question"], Value::Null, "a blank question is None");
    let i = app
        .workspace_update(&w, Some("  New "), Some("q"), None, "user")
        .unwrap();
    assert_eq!(i.title, "New");
    assert_eq!(
        app.workspace_update(&w, None, Some(" "), None, "user")
            .unwrap()
            .question,
        None
    );
    // a refused update changed nothing
    assert_eq!(info(&app, &w1).unwrap().title, "Workspace 1");
}

#[test]
fn counts_are_open_panels_live_objects_and_open_threads() {
    let app = open("ops-counts");
    let w1 = app.active();
    let w2 = new_workspace(&app, "two");
    let p1 = panel(&app, &w2, "q", &[]);
    let p2 = panel(&app, &w2, "q2", &[]);
    app.close_panel(&w2, &p2, "user").unwrap();
    app.hypothesis_create(&w2, "h1", "claude", Value::Null).unwrap();
    let h2 = s(&app.hypothesis_create(&w2, "h2", "claude", Value::Null).unwrap()["id"]);
    app.with(|con| Ok(con.execute("UPDATE objects SET deleted = 1 WHERE id = ?1", [&h2])?))
        .unwrap();
    let d = series(&app, &[]);
    count_finding(&app, &w2, &d, "f", json!([]));
    let a = crate::threads::annotation_in(&json!({"kind": "note", "panel": p1, "label": "x"})).unwrap();
    app.annotate(&w2, a, "user").unwrap();
    app.ask(&w2, "open?", "user", None, None).unwrap(); // the user spoke last: open
    let answered = s(&app.ask(&w2, "answered?", "user", None, None).unwrap()["id"]);
    app.reply(&answered, "yes", "claude").unwrap();
    app.ask(&w1, "w1's", "user", None, None).unwrap();
    let counts = |w: &str| info(&app, w).unwrap().counts_json();
    assert_eq!(
        counts(&w2),
        json!({"panels": 1, "hypotheses": 1, "findings": 1, "open_threads": 1})
    );
    assert_eq!(
        counts(&w1),
        json!({"panels": 0, "hypotheses": 0, "findings": 0, "open_threads": 1})
    );
    assert_eq!(info(&app, &w2).unwrap().to_json()["counts"]["findings"], json!(1));
    // open_threads follows the same open definition as the count
    let listed = app.with(|con| app.open_threads(con, &w2)).unwrap();
    assert_eq!(listed.len() as i64, counts(&w2)["open_threads"].as_i64().unwrap());
    // a soft-deleted thread is neither listed nor counted
    let gone = s(&listed[0]["id"]);
    app.with(|con| Ok(con.execute("UPDATE objects SET deleted = 1 WHERE id = ?1", [&gone])?))
        .unwrap();
    assert!(app.with(|con| app.open_threads(con, &w2)).unwrap().is_empty());
    assert_eq!(counts(&w2)["open_threads"], json!(0));
}

#[test]
fn last_activity_is_the_newest_event_only() {
    let app = open("ops-activity");
    let w2 = app
        .with(|con| crate::workspaces::create_row(con, "two", None, 1))
        .unwrap()
        .id;
    assert_eq!(info(&app, &w2).unwrap().last_activity_ms, 0);
    app.with(|con| {
        con.execute("UPDATE workspaces SET opened_at_ms = 1", [])?;
        con.execute(
            "INSERT INTO panels (id, question, spec, dataset_ids, created_at_ms, workspace) \
             VALUES ('p77', 'q', '{}', '[]', 99999, ?1)",
            [&w2],
        )?;
        con.execute(
            "INSERT INTO events (ts_ms, actor, type, klass, payload, workspace) \
             VALUES (9000, 'user', 't', 'intentional', '{}', ?1)",
            [&w2],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(info(&app, &w2).unwrap().last_activity_ms, 9000);
    let (_, listed, _) = app.workspace_list(false, None).unwrap();
    assert_eq!(listed[0].id, w2, "9000 beats w1's opened_at_ms of 1");
}

#[test]
fn close_and_reopen_panels_and_groups_with_their_no_ops() {
    let app = open("ops-close");
    let w = app.active();
    let d = series(&app, &[]);
    let p = panel(&app, &w, "why?", &[&d]);
    app.close_panel(&w, &p, "user").unwrap();
    let e = app.with(|con| app.log.tail(con, &w, 1)).unwrap().pop().unwrap();
    assert_eq!(
        (e.kind.as_str(), e.object_id.as_deref(), e.klass.as_str(), &e.payload),
        ("panel.closed", Some(p.as_str()), "ambient", &json!({}))
    );
    assert!(app.with(|con| crate::panels::list(con, &w, false)).unwrap().is_empty());
    app.set_focus(&w, 1, 2, "user").unwrap();
    let e = app.with(|con| app.log.tail(con, &w, 1)).unwrap().pop().unwrap();
    assert_eq!(
        (e.kind.as_str(), e.object_id.as_deref(), &e.payload),
        ("focus.changed", None, &json!({"start_ms": 1, "end_ms": 2}))
    );
    let r = app.reopen_panel(&w, &p, "claude").unwrap();
    let e = app.with(|con| app.log.tail(con, &w, 1)).unwrap().pop().unwrap();
    assert_eq!(
        (
            e.kind.as_str(),
            e.object_id.as_deref(),
            e.klass.as_str(),
            e.actor.as_str()
        ),
        ("panel.reopened", Some(p.as_str()), "internal", "claude")
    );
    assert!(!r.closed && r.dataset_ids == vec![d.clone()] && r.question == "why?");
    let before = last_seq(&app);
    assert!(
        !app.reopen_panel(&w, &p, "user").unwrap().closed,
        "already open: a no-op"
    );
    assert_eq!(last_seq(&app), before);
    not_found(app.reopen_panel(&w, "p99", "user"));
    not_found(app.reopen_group(&w, "pg99", "user"));

    let p2 = panel(&app, &w, "second?", &[&d]);
    let gid = app
        .tx(|tx| {
            let id = tn_store::workspace_db::next_id(tx, "pg")?;
            let g = json!({"id": id, "kind": "use", "key": "k", "closed": false, "created_at_ms": 0,
                           "roles": [{"role": "a", "panel": p}, {"role": "b", "panel": p2}]});
            crate::objects::insert(tx, &w, "panel_group", &g, None)?;
            Ok(id)
        })
        .unwrap();
    app.close_group(&w, &gid, "user").unwrap();
    let snap = app.snapshot(&w).unwrap();
    assert_eq!((&snap["panels"], &snap["groups"]), (&json!([]), &json!([])));
    assert_eq!(snap["closed_groups"][0]["id"], json!(gid));
    assert_eq!(snap["closed_groups"][0]["panels"], json!([p, p2]));
    let out = app.reopen_group(&w, &gid, "claude").unwrap();
    assert_eq!(out["closed"], json!(false));
    assert_eq!(app.with(|con| crate::panels::list(con, &w, false)).unwrap().len(), 2);
    let kinds: Vec<(String, String)> = app
        .with(|con| app.log.tail(con, &w, 3))
        .unwrap()
        .into_iter()
        .map(|e| (e.kind, e.actor))
        .collect();
    assert!(
        kinds.contains(&("panel_group.reopened".into(), "claude".into())),
        "{kinds:?}"
    );
    let snap = app.snapshot(&w).unwrap();
    assert_eq!(snap["groups"][0]["id"], json!(gid));
    assert_eq!(snap["closed_groups"], json!([]));
    let again = last_seq(&app);
    app.reopen_group(&w, &gid, "claude").unwrap(); // already open: a no-op
    assert_eq!(last_seq(&app), again);

    // close_all closes every open group, then every open panel, and counts them
    let p3 = panel(&app, &w, "third?", &[&d]);
    let out = app.close_all(&w, "user").unwrap();
    assert_eq!(out, json!({"panels_closed": 3, "groups_closed": 1}));
    assert!(app.with(|con| crate::panels::list(con, &w, false)).unwrap().is_empty());
    assert!(app.with(|con| crate::panels::get(con, &p3)).unwrap().closed);
    assert_eq!(
        app.close_all(&w, "user").unwrap(),
        json!({"panels_closed": 0, "groups_closed": 0})
    );
}

#[test]
fn the_brief_of_a_small_workspace_keeps_a_cited_hidden_hypothesis() {
    let app = open("ops-brief-small");
    let w = app.active();
    let d = series(&app, &[]);
    let p = panel(&app, &w, "why?", &[&d]);
    let cited = s(&app.hypothesis_create(&w, "cache cold", "claude", Value::Null).unwrap()["id"]);
    count_finding(&app, &w, &d, "p99 doubled", json!([{"id": cited, "stance": "against"}]));
    let uncited = s(&app.hypothesis_create(&w, "GC pause", "claude", Value::Null).unwrap()["id"]);
    let third = s(&app.hypothesis_create(&w, "disk", "claude", Value::Null).unwrap()["id"]);
    for h in [&cited, &uncited] {
        app.hypothesis_hide(&w, h, true, "user", Some("duplicate")).unwrap();
    }
    app.ask(&w, "hello there", "user", Some(&p), None).unwrap();
    let b = app.brief(&w).unwrap();
    assert!(!b.as_object().unwrap().keys().any(|k| k.starts_with("more_")), "{b}");
    assert_eq!(b["open_threads"][0]["last"], json!("hello there"));
    assert_eq!(b["panels"][0]["id"], json!(p));
    // hiding never breaks a citation (fygk): a cited hypothesis stays, flagged; the hidden
    // count only covers the uncited rest
    let listed: Vec<(String, bool)> = b["hypotheses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| (s(&h["id"]), h["hidden"] == json!(true)))
        .collect();
    let mut ids: Vec<&String> = listed.iter().map(|(i, _)| i).collect();
    ids.sort();
    assert_eq!(ids, [&cited, &third]);
    assert!(listed.iter().any(|(i, hid)| *i == cited && *hid));
    assert_eq!(b["hypotheses_hidden"], json!(1));
    // still fully listed (citable) in the snapshot the UI reads
    let snap = app.snapshot(&w).unwrap();
    let all: Vec<String> = snap["hypotheses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| s(&h["id"]))
        .collect();
    assert_eq!(all, [cited, uncited, third]);
}

#[test]
fn the_brief_under_budget_truncates_and_keeps_open_threads() {
    let app = open("ops-brief-budget");
    let w = app.active();
    let d = series(&app, &[]);
    panel(&app, &w, "why?", &[&d]);
    for i in 0..15 {
        count_finding(&app, &w, &d, &format!("claim {i} {}", "x".repeat(80)), json!([]));
        app.ask(&w, &format!("question {i} {}", "y".repeat(150)), "user", None, None)
            .unwrap();
    }
    let t = s(&app.ask(&w, "answered one", "user", None, None).unwrap()["id"]);
    app.post_message(&w, &t, "done", "claude").unwrap();
    let b = app.brief(&w).unwrap();
    assert!(crate::pyjson::dumps(&b).len() <= BRIEF_BUDGET_BYTES);
    assert!(
        b.get("more_findings").is_some() || b.get("more_open_threads").is_some(),
        "{b}"
    );
    assert_eq!(b["last_seq"], json!(last_seq(&app)));
    let threads = b["open_threads"].as_array().unwrap();
    assert!(!threads.is_empty());
    assert!(
        threads.iter().all(|x| x["id"] != json!(t)),
        "an answered thread is not open"
    );
    assert!(s(&threads[0]["last"]).starts_with("question"));
}

#[test]
fn the_switch_answer_stays_small_with_many_open_threads() {
    let app = open("ops-switch-size");
    let w1 = app.active();
    for i in 0..30 {
        app.ask(&w1, &format!("question {i} {}", "y".repeat(150)), "user", None, None)
            .unwrap();
    }
    new_workspace(&app, "two");
    let out = app.workspace_switch(&w1, "user", false).unwrap();
    assert_eq!(
        out["open_threads"].as_array().unwrap().len(),
        crate::workspaces::OPEN_THREADS_SHOWN
    );
    assert_eq!(out["counts"]["open_threads"], json!(30));
}
