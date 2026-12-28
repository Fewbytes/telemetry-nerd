//! Workspace create/switch/update/close/list and the reads (was tests/unit/test_workspace_ops.py,
//! test_workspace_registry.py and the panel/brief half of test_workspace_service.py): bindings
//! (R5), the update event rules, closing (R7), list caps, title/question limits, counts, panel
//! close/reopen no-ops, and the brief's byte budget.

use serde_json::{Value, json};

use super::kit::*;
use crate::App;
use crate::events::Event;
use crate::workspaces::{BRIEF_BUDGET_BYTES, QUESTION_MAX, TITLE_MAX};

fn events_of(app: &App, wid: &str, kind: &str) -> Vec<Event> {
    app.ws(wid, |con| app.log.since(con, wid, 0, 10_000))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .collect()
}

fn last_seq(app: &App, wid: &str) -> i64 {
    app.ws(wid, |con| app.log.last_seq(con)).unwrap()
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
    let w1 = bound(&app);
    let d = series(&app, &[]);
    let p = panel(&app, &w1, "q1", &[&d]);
    app.hypothesis_create(&w1, "db is slow", "claude", Value::Null).unwrap();
    count_finding(&app, &w1, &d, "c", json!([]));
    let t = app.ask(&w1, "why?", "user", Some(&p), None).unwrap();
    crate::panel_ops::set_default_range(&app, &w1, "now-6h").unwrap();
    let before = app.snapshot(&w1).unwrap();

    let out = app
        .workspace_create(Some(AGENT), "checkout p99", Some("why?"), "claude")
        .unwrap();
    let w2 = s(&out["workspace"]["id"]);
    assert_eq!(out["created"], json!(true));
    assert_eq!(out["previous"], json!(w1));
    assert!(bound(&app) == w2 && w2 != w1);
    let snap = app.snapshot(&w2).unwrap();
    for key in ["panels", "findings", "hypotheses", "threads"] {
        assert_eq!(snap[key], json!([]), "{key}");
    }
    assert_eq!(crate::panel_ops::get_default_range(&app, &w2).unwrap(), json!("now-1h"));

    let back = switch(&app, &w1, "claude").unwrap();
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
    assert_eq!(crate::panel_ops::get_default_range(&app, &w1).unwrap(), json!("now-6h"));
}

#[test]
fn switch_rebinds_only_this_agent_and_logs_workspace_bound() {
    let app = open("ops-switch");
    let w1 = bound(&app);
    let w2 = new_workspace(&app, "two");
    let created = events_of(&app, &w2, "workspace.created");
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].payload, json!({"title": "two", "question": null}));
    // another agent keeps its own binding (R5): it was bound to w1 before the create
    let other = crate::workspaces::binding(&app, "other").unwrap();
    assert_eq!(other, w2, "a new agent binds to the most recently used investigation");
    crate::workspaces::bind(&app, "other", &w1).unwrap();
    switch(&app, &w1, "claude").unwrap();
    assert_eq!(bound(&app), w1);
    switch(&app, &w2, "claude").unwrap();
    assert_eq!(
        crate::workspaces::binding(&app, "other").unwrap(),
        w1,
        "a switch moves only its agent"
    );
    let e = events_of(&app, &w2, "workspace.bound").pop().unwrap();
    assert_eq!(
        (e.klass.as_str(), e.workspace.as_deref(), e.actor.as_str()),
        ("internal", Some(w2.as_str()), "claude")
    );
    assert_eq!(e.payload, json!({"agent": AGENT, "from": w1}));

    // switching to the bound workspace: no event
    let n = events_of(&app, &w2, "workspace.bound").len();
    let out = switch(&app, &w2, "claude").unwrap();
    assert_eq!((&out["workspace"]["id"], &out["previous"]), (&json!(w2), &json!(w2)));
    assert_eq!(events_of(&app, &w2, "workspace.bound").len(), n);
    not_found(switch(&app, &unknown_id("w"), "claude"));
    // a closed workspace and Charts are not bound to
    put_away(&app, &w1);
    let m = invalid(switch(&app, &w1, "claude"));
    assert!(m.contains("workspace_reopen"), "{m}");
    let charts = crate::workspaces::charts_id(&app).unwrap();
    invalid(switch(&app, &charts, "claude"));
    assert_eq!(bound(&app), w2);
}

#[test]
fn close_is_read_only_hidden_and_undone_only_by_reopen() {
    let app = open("ops-close-ws");
    let w1 = bound(&app);
    let d = series(&app, &[]);
    let p = panel(&app, &w1, "q", &[&d]);
    let i = app.workspace_close(&w1, "user").unwrap();
    assert!(i.closed && info(&app, &w1).unwrap().closed);
    // read-only: content writes refuse, reads still answer
    let m = invalid(app.hypothesis_create(&w1, "h", "claude", Value::Null));
    assert!(m.contains("closed"), "{m}");
    invalid(app.workspace_update(&w1, Some("x"), None, "user"));
    assert_eq!(app.snapshot(&w1).unwrap()["panels"][0]["id"], json!(p));
    // hidden by default; listed with include_closed
    let ids = |all| -> Vec<String> {
        app.workspace_list(None, all, None)
            .unwrap()
            .1
            .into_iter()
            .map(|w| w.id)
            .collect()
    };
    assert!(!ids(false).contains(&w1));
    assert!(ids(true).contains(&w1));
    // a new agent never binds to a closed workspace
    let fresh = crate::workspaces::binding(&app, "fresh").unwrap();
    assert_ne!(fresh, w1);
    // viewing never reopens
    app.ui_open(&w1).unwrap();
    assert!(info(&app, &w1).unwrap().closed);
    // closing twice is a no-op; reopen undoes it, logged
    let n = events_of(&app, &w1, "workspace.closed").len();
    app.workspace_close(&w1, "user").unwrap();
    assert_eq!(events_of(&app, &w1, "workspace.closed").len(), n);
    let e = events_of(&app, &w1, "workspace.closed").pop().unwrap();
    assert_eq!((e.klass.as_str(), e.actor.as_str()), ("ambient", "user"));
    assert!(!app.workspace_reopen(&w1, "claude").unwrap().closed);
    assert_eq!(events_of(&app, &w1, "workspace.reopened").len(), 1);
    app.hypothesis_create(&w1, "h", "claude", Value::Null).unwrap();
    let charts = crate::workspaces::charts_id(&app).unwrap();
    let m = invalid(app.workspace_close(&charts, "user"));
    assert!(m.contains("cannot be closed"), "{m}");
}

#[test]
fn update_logs_what_changed_and_list_caps_with_more() {
    let app = open("ops-update");
    let w1 = bound(&app);
    app.workspace_update(&w1, Some("renamed"), None, "user").unwrap();
    app.workspace_update(&w1, Some("renamed"), None, "user").unwrap(); // nothing changed
    let up = events_of(&app, &w1, "workspace.updated");
    assert_eq!(up.len(), 1);
    assert_eq!(
        (&up[0].payload, up[0].klass.as_str()),
        (&json!({"title": "renamed"}), "ambient")
    );
    invalid(app.workspace_update(&w1, Some(" "), None, "user"));

    let app = open("ops-question");
    let w1 = bound(&app);
    app.workspace_update(&w1, None, Some("why?"), "user").unwrap();
    let i = app.workspace_update(&w1, None, Some(""), "user").unwrap();
    assert_eq!(i.question, None);
    assert_eq!(info(&app, &w1).unwrap().question, None);
    let e = events_of(&app, &w1, "workspace.updated").pop().unwrap();
    assert_eq!(e.payload, json!({"question": null}));
    assert_eq!(
        crate::describe::describe_event(&e),
        format!("user cleared the question of {w1}")
    );
    app.workspace_update(&w1, Some("still"), None, "user").unwrap(); // None leaves it
    assert_eq!(info(&app, &w1).unwrap().question, None);

    let app = open("ops-list");
    bound(&app);
    for i in 0..3 {
        new_workspace(&app, &format!("w{i}"));
    }
    let (b, shown, more) = app.workspace_list(Some(&bound(&app)), false, Some(2)).unwrap();
    assert_eq!((shown.len(), more), (2, 2));
    assert_eq!(b, Some(bound(&app)));
    assert_eq!(
        shown[0].id,
        bound(&app),
        "the bound workspace is the most recently used"
    );

    // the UI hears of an update of the workspace it shows
    let app = open("ops-notify");
    let w2 = new_workspace(&app, "two");
    app.ui_open(&w2).unwrap();
    let mut ui = app.subscribe_ui();
    app.workspace_update(&w2, Some("three"), None, "user").unwrap();
    assert_eq!(ui.rx.try_recv().unwrap()["active"]["title"], json!("three"));
}

#[test]
fn titles_and_questions_are_stripped_and_capped() {
    let app = open("ops-caps");
    let w1 = bound(&app);
    let t = |n| "t".repeat(n);
    let q = |n| "q".repeat(n);
    let m = invalid(app.workspace_create(None, &t(TITLE_MAX + 1), None, "claude"));
    assert!(m.contains("120"), "{m}");
    let m = invalid(app.workspace_create(None, "ok", Some(&q(QUESTION_MAX + 1)), "claude"));
    assert!(m.contains("500"), "{m}");
    let m = invalid(app.workspace_update(&w1, Some(&t(TITLE_MAX + 1)), None, "user"));
    assert!(m.contains("120"), "{m}");
    let m = invalid(app.workspace_update(&w1, None, Some(&q(QUESTION_MAX + 1)), "user"));
    assert!(m.contains("500"), "{m}");
    invalid(app.workspace_create(None, "   ", None, "claude"));
    let out = app
        .workspace_create(None, &t(TITLE_MAX), Some(&q(QUESTION_MAX)), "claude")
        .unwrap();
    assert_eq!(out["workspace"]["title"], json!(t(TITLE_MAX)));
    let w = s(&out["workspace"]["id"]);
    let out = app.workspace_create(None, "two", Some("  "), "claude").unwrap();
    assert_eq!(out["workspace"]["question"], Value::Null, "a blank question is None");
    let i = app.workspace_update(&w, Some("  New "), Some("q"), "user").unwrap();
    assert_eq!(i.title, "New");
    assert_eq!(
        app.workspace_update(&w, None, Some(" "), "user").unwrap().question,
        None
    );
    // a refused update changed nothing
    assert_eq!(info(&app, &w1).unwrap().title, "Workspace 1");
}

#[test]
fn counts_are_open_panels_live_objects_and_open_threads() {
    let app = open("ops-counts");
    let w1 = bound(&app);
    let w2 = new_workspace(&app, "two");
    let p1 = panel(&app, &w2, "q", &[]);
    let p2 = panel(&app, &w2, "q2", &[]);
    app.close_panel(&w2, &p2, "user").unwrap();
    app.hypothesis_create(&w2, "h1", "claude", Value::Null).unwrap();
    let h2 = s(&app.hypothesis_create(&w2, "h2", "claude", Value::Null).unwrap()["id"]);
    app.ws_tx(&w2, |con| {
        Ok(con.execute("UPDATE objects SET deleted = 1 WHERE id = ?1", [&h2])?)
    })
    .unwrap();
    let d = series(&app, &[]);
    count_finding(&app, &w2, &d, "f", json!([]));
    let a = crate::threads::annotation_in(&json!({"kind": "note", "panel": p1, "label": "x"})).unwrap();
    app.annotate(&w2, a, "user").unwrap();
    app.ask(&w2, "open?", "user", None, None).unwrap(); // the user spoke last: open
    let answered = s(&app.ask(&w2, "answered?", "user", None, None).unwrap()["id"]);
    app.reply(&crate::scope::Scope::bound(&w2), &answered, "yes", "claude")
        .unwrap();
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
    let listed = app.ws(&w2, |con| app.open_threads(con)).unwrap();
    assert_eq!(listed.len() as i64, counts(&w2)["open_threads"].as_i64().unwrap());
    // a soft-deleted thread is neither listed nor counted
    let gone = s(&listed[0]["id"]);
    app.ws_tx(&w2, |con| {
        Ok(con.execute("UPDATE objects SET deleted = 1 WHERE id = ?1", [&gone])?)
    })
    .unwrap();
    assert!(app.ws(&w2, |con| app.open_threads(con)).unwrap().is_empty());
    assert_eq!(counts(&w2)["open_threads"], json!(0));
}

#[test]
fn last_activity_is_the_newest_event_only() {
    let app = open("ops-activity");
    let w1 = bound(&app);
    let w2 = new_workspace(&app, "two");
    let created = info(&app, &w2).unwrap().last_activity_ms;
    app.ws_tx(&w2, |con| {
        con.execute(
            "INSERT INTO panels (id, question, spec, dataset_ids, created_at_ms) \
             VALUES ('p77', 'q', '{}', '[]', ?1)",
            [NOW + 99_999],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        info(&app, &w2).unwrap().last_activity_ms,
        created,
        "a panel row is no event"
    );
    app.ws_tx(&w1, |con| {
        con.execute(
            "INSERT INTO events (ts_ms, actor, type, klass, payload) \
             VALUES (?1, 'user', 't', 'intentional', '{}')",
            [NOW + 9000],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(info(&app, &w1).unwrap().last_activity_ms, NOW + 9000);
    let (_, listed, _) = app.workspace_list(None, false, None).unwrap();
    assert_eq!(listed[0].id, w1, "the newest event wins");
}

#[test]
fn close_and_reopen_panels_and_groups_with_their_no_ops() {
    let app = open("ops-close");
    let w = bound(&app);
    let d = series(&app, &[]);
    let p = panel(&app, &w, "why?", &[&d]);
    app.close_panel(&w, &p, "user").unwrap();
    let e = app.ws(&w, |con| app.log.tail(con, &w, 1)).unwrap().pop().unwrap();
    assert_eq!(
        (e.kind.as_str(), e.object_id.as_deref(), e.klass.as_str(), &e.payload),
        ("panel.closed", Some(p.as_str()), "ambient", &json!({}))
    );
    assert!(app.ws(&w, |con| crate::panels::list(con, false)).unwrap().is_empty());
    app.set_focus(&w, 1, 2, "user").unwrap();
    let e = app.ws(&w, |con| app.log.tail(con, &w, 1)).unwrap().pop().unwrap();
    assert_eq!(
        (e.kind.as_str(), e.object_id.as_deref(), &e.payload),
        ("focus.changed", None, &json!({"start_ms": 1, "end_ms": 2}))
    );
    let r = app.reopen_panel(&w, &p, "claude").unwrap();
    let e = app.ws(&w, |con| app.log.tail(con, &w, 1)).unwrap().pop().unwrap();
    assert_eq!(
        (
            e.kind.as_str(),
            e.object_id.as_deref(),
            e.klass.as_str(),
            e.actor.as_str()
        ),
        ("panel.reopened", Some(p.as_str()), "internal", "claude")
    );
    assert!(!r.closed && r.datasets == vec![d.clone()] && r.question == "why?");
    let before = last_seq(&app, &w);
    assert!(
        !app.reopen_panel(&w, &p, "user").unwrap().closed,
        "already open: a no-op"
    );
    assert_eq!(last_seq(&app, &w), before);
    not_found(app.reopen_panel(&w, &unknown_id("p"), "user"));
    not_found(app.reopen_group(&w, &unknown_id("pg"), "user"));

    let p2 = panel(&app, &w, "second?", &[&d]);
    let gid = app
        .ws_tx(&w, |tx| {
            let id = app.mint(tn_model::ids::Kind::Group);
            let g = json!({"id": id, "kind": "use", "key": "k", "closed": false, "created_at_ms": 0,
                           "roles": [{"role": "a", "panel": p}, {"role": "b", "panel": p2}]});
            crate::objects::insert(tx, "panel_group", &g, None)?;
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
    assert_eq!(app.ws(&w, |con| crate::panels::list(con, false)).unwrap().len(), 2);
    let kinds: Vec<(String, String)> = app
        .ws(&w, |con| app.log.tail(con, &w, 3))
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
    let again = last_seq(&app, &w);
    app.reopen_group(&w, &gid, "claude").unwrap(); // already open: a no-op
    assert_eq!(last_seq(&app, &w), again);

    // close_all closes every open group, then every open panel, and counts them
    let p3 = panel(&app, &w, "third?", &[&d]);
    let out = app.close_all(&w, "user").unwrap();
    assert_eq!(out, json!({"panels_closed": 3, "groups_closed": 1}));
    assert!(app.ws(&w, |con| crate::panels::list(con, false)).unwrap().is_empty());
    assert!(app.ws(&w, |con| crate::panels::get(con, &p3)).unwrap().closed);
    assert_eq!(
        app.close_all(&w, "user").unwrap(),
        json!({"panels_closed": 0, "groups_closed": 0})
    );
}

#[test]
fn the_brief_of_a_small_workspace_keeps_a_cited_hidden_hypothesis() {
    let app = open("ops-brief-small");
    let w = bound(&app);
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
    let w = bound(&app);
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
    assert_eq!(b["last_seq"], json!(last_seq(&app, &w)));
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
    let w1 = bound(&app);
    for i in 0..30 {
        app.ask(&w1, &format!("question {i} {}", "y".repeat(150)), "user", None, None)
            .unwrap();
    }
    new_workspace(&app, "two");
    let out = switch(&app, &w1, "claude").unwrap();
    assert_eq!(
        out["open_threads"].as_array().unwrap().len(),
        crate::workspaces::OPEN_THREADS_SHOWN
    );
    assert_eq!(out["counts"]["open_threads"], json!(30));
}
