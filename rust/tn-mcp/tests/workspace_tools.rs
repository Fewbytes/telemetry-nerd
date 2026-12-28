//! The workspace and close/reopen MCP tools end to end (was tests/unit/test_mcp_workspaces.py
//! and test_mcp_close.py; mtew): compact answers, list caps with `more`, the switch answer's
//! byte budget, close is not delete, and the scoping rules as a session sees them (design
//! workspace-scoping section 5: per-session bindings, the `workspace` argument, R3, R6, R7).

mod scenario;

use std::sync::Arc;

use serde_json::{Map, Value, json};
use tn_app::App;

use scenario::{NOW, open, text, tmp};

fn call(app: &Arc<App>, name: &str, args: Value) -> (bool, String) {
    let args: Map<String, Value> = args.as_object().cloned().unwrap_or_default();
    let r = tn_mcp::call_sync(app, name, args);
    (r.is_error == Some(true), text(&r))
}

fn ok(app: &Arc<App>, name: &str, args: Value) -> Value {
    let (err, t) = call(app, name, args);
    assert!(!err, "{name}: {t}");
    serde_json::from_str(&t).unwrap_or(Value::String(t))
}

fn refused(app: &Arc<App>, name: &str, args: Value) -> String {
    let (err, t) = call(app, name, args);
    assert!(err, "{name} should be refused: {t}");
    t
}

fn call_as(app: &Arc<App>, agent: &str, name: &str, args: Value) -> (bool, Value) {
    let args: Map<String, Value> = args.as_object().cloned().unwrap_or_default();
    let r = tn_mcp::call_as(app, agent, name, args);
    let t = text(&r);
    (
        r.is_error == Some(true),
        serde_json::from_str(&t).unwrap_or(Value::String(t)),
    )
}

/// The workspace the test session (`call_sync`'s agent) is bound to.
fn bound(app: &App) -> String {
    tn_app::workspaces::binding(app, tn_mcp::LOCAL_AGENT).unwrap()
}

fn charts(app: &App) -> String {
    tn_app::workspaces::charts_id(app).unwrap()
}

/// `f` on the file of the workspace holding `id`.
fn at<R>(app: &App, id: &str, f: impl FnOnce(&rusqlite::Connection) -> tn_app::Result<R>) -> R {
    let w = tn_app::scope::locate(app, id, None).unwrap().expect("somewhere");
    app.ws(&w, f).unwrap()
}

fn closed(app: &App, p: &str) -> bool {
    at(app, p, |con| tn_app::panels::get(con, p)).closed
}

fn actors(app: &App, wid: &str, kind: &str) -> Vec<String> {
    app.ws(wid, |con| app.log.tail(con, wid, 500))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.actor)
        .collect()
}

fn plot(app: &Arc<App>, target: &str) -> String {
    let mut args = json!({"question": "Cats?",
                          "series": [{"label": "cats", "ts": [NOW - 60_000, NOW], "values": [1, 4]}]});
    if target == "charts" {
        args["target"] = json!("charts");
    }
    ok(app, "plot_data", args)["panel"].as_str().unwrap().to_string()
}

fn group(app: &Arc<App>, target: &str) -> Value {
    let mut args = json!({"question": "Set?", "set": [
        {"name": "a", "data": {"ts": [NOW - 60_000, NOW], "v": [1, 2]}},
        {"name": "b", "data": {"ts": [NOW - 60_000, NOW], "v": [3, 4]}},
    ]});
    if target == "charts" {
        args["target"] = json!("charts");
    }
    ok(app, "plot_data", args)
}

fn role_panels(g: &Value) -> Vec<String> {
    g["roles"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| v["panel"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn create_binds_the_session_to_a_new_workspace_with_no_panels() {
    let app = open(tmp("ws-create"));
    let home = bound(&app);
    let question = "q".repeat(121);
    let out = ok(&app, "workspace_create", json!({"title": "p99", "question": question}));
    assert_eq!(
        (&out["workspace"]["title"], &out["previous"]),
        (&json!("p99"), &json!(home))
    );
    assert_eq!(
        out["workspace"]["question"],
        json!(question),
        "the whole question it stored"
    );
    // the link opens the new workspace in any tab (the tab does not follow by itself)
    assert_eq!(
        out["url"],
        json!(format!("http://x/#/w/{}", out["workspace"]["id"].as_str().unwrap()))
    );
    assert!(out.to_string().len() < 2048);
    let brief = ok(&app, "workspace_get", json!({}));
    assert_eq!(brief["workspace"]["id"], out["workspace"]["id"]);
    assert_ne!(brief["workspace"]["id"], json!(home));
    assert_eq!(brief["panels"], json!([]));
    assert_eq!(bound(&app), brief["workspace"]["id"].as_str().unwrap());
    assert!(refused(&app, "workspace_create", json!({"title": "t".repeat(121)})).contains("120"));
}

#[test]
fn list_hides_closed_and_caps_at_20_with_more() {
    let app = open(tmp("ws-list"));
    for i in 0..21 {
        app.workspace_create(None, &format!("t{i}"), None, "claude").unwrap();
    }
    let (_, raw) = call(&app, "workspace_list", json!({}));
    assert!(raw.len() < 2048, "{}", raw.len());
    let data: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(data["workspaces"].as_array().unwrap().len(), 20);
    assert_eq!(data["more"], json!(2));
    let first = data["workspaces"].as_array().unwrap().last().unwrap()["id"].clone();
    ok(&app, "workspace_close", json!({"id": first}));
    let data = ok(&app, "workspace_list", json!({}));
    assert!(!data["workspaces"].as_array().unwrap().iter().any(|w| w["id"] == first));
    assert_eq!(data["more"], json!(1));
    assert_eq!(data["bound"], json!(bound(&app)));
    let shown = ok(&app, "workspace_list", json!({"include_closed": true}));
    assert_eq!(shown["more"], json!(2));
}

#[test]
fn switch_and_update_answers_are_compact_and_the_next_call_sees_the_new_workspace() {
    let app = open(tmp("ws-switch"));
    let w1 = bound(&app);
    assert!(refused(&app, "workspace_switch", json!({"id": "w_zzzzzzzzzzzzzzzz"})).contains("hint"));
    ok(&app, "workspace_create", json!({"title": "second"}));
    let (_, raw) = call(&app, "workspace_switch", json!({"id": w1}));
    assert!(raw.len() < 2048);
    assert_eq!(
        serde_json::from_str::<Value>(&raw).unwrap()["url"],
        json!(format!("http://x/#/w/{w1}"))
    );
    assert_eq!(ok(&app, "workspace_get", json!({}))["workspace"]["id"], json!(w1));
    let upd = ok(
        &app,
        "workspace_update",
        json!({"id": w1, "title": "renamed", "question": "why?"}),
    );
    assert_eq!(upd["workspace"]["title"], json!("renamed"));
    let out = ok(&app, "workspace_update", json!({"id": w1, "question": ""}));
    assert_eq!(out["workspace"]["question"], Value::Null);
    let m = refused(&app, "workspace_update", json!({"id": w1, "archived": true}));
    assert!(m.contains("archived"), "{m}");
}

#[test]
fn activity_defaults_to_the_bound_workspaces_tail() {
    let app = open(tmp("ws-activity"));
    let w1 = bound(&app);
    for i in 0..60 {
        app.hypothesis_create(&w1, &format!("h{i} in w1"), "user", Value::Null)
            .unwrap();
    }
    ok(&app, "workspace_create", json!({"title": "second"}));
    let w2 = bound(&app);
    for i in 0..3 {
        app.hypothesis_create(&w2, &format!("h{i} in w2"), "user", Value::Null)
            .unwrap();
    }
    let out = ok(&app, "workspace_activity", json!({}));
    let types: Vec<&str> = out["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(types.iter().filter(|t| **t == "hypothesis.created").count(), 3);
    assert_eq!(types.len(), 4, "+ workspace.created: {types:?}");
    assert_eq!(out["truncated"], json!(false));
}

#[test]
fn the_switch_answer_stays_small_with_many_long_open_threads() {
    let app = open(tmp("ws-switch-budget"));
    let w1 = bound(&app);
    ok(&app, "workspace_create", json!({"title": "second"}));
    ok(&app, "workspace_switch", json!({"id": w1}));
    for _ in 0..12 {
        app.ask(&w1, &"x".repeat(300), "user", None, None).unwrap();
    }
    ok(&app, "workspace_create", json!({"title": "third"}));
    let (_, raw) = call(&app, "workspace_switch", json!({"id": w1}));
    assert!(raw.len() < 2048, "{}", raw.len());
    assert!(
        serde_json::from_str::<Value>(&raw)
            .unwrap()
            .get("more_open_threads")
            .is_none()
    );
    ok(
        &app,
        "workspace_update",
        json!({"id": w1, "title": "t".repeat(120), "question": "q".repeat(500)}),
    );
    ok(&app, "workspace_create", json!({"title": "fourth"}));
    let (_, raw) = call(&app, "workspace_switch", json!({"id": w1}));
    assert!(raw.len() < 2048, "{}", raw.len());
    let data: Value = serde_json::from_str(&raw).unwrap();
    let more = data["more_open_threads"].as_u64().unwrap();
    assert!(more > 0);
    assert_eq!(
        data["open_threads"].as_array().unwrap().len() as u64 + more,
        10,
        "capped at 10"
    );
}

#[test]
fn panel_close_keeps_the_panel_on_either_page() {
    let app = open(tmp("close-panel"));
    let ch = charts(&app);
    let (a, b, c) = (plot(&app, "charts"), plot(&app, "charts"), plot(&app, "charts"));
    assert_eq!(ok(&app, "panel_close", json!({"panel": a}))["closed"], json!([a]));
    assert!(closed(&app, &a), "kept, not deleted");
    assert!(!closed(&app, &b));
    let open_ids: Vec<Value> = app.snapshot(&ch).unwrap()["panels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].clone())
        .collect();
    assert_eq!(open_ids.len(), 2);
    assert!(open_ids.contains(&json!(b)) && open_ids.contains(&json!(c)));
    assert_eq!(actors(&app, &ch, "panel.closed"), ["claude"]);
    assert_eq!(
        ok(&app, "panel_close", json!({"panels": [b, c]}))["closed"],
        json!([b, c])
    );
    assert!(closed(&app, &b) && closed(&app, &c));
    assert!(refused(&app, "panel_close", json!({"panel": "p999"})).contains("p999"));
    assert!(refused(&app, "panel_close", json!({})).contains("panel"));
    // in the bound investigation
    let p = plot(&app, "active");
    ok(&app, "panel_close", json!({"panel": p}));
    assert!(closed(&app, &p));
}

#[test]
fn an_object_elsewhere_is_acted_on_while_the_binding_is_closed() {
    // R3: the call acts where the panel is, so a closed binding does not refuse it (found by the
    // conformance replay)
    let app = open(tmp("close-elsewhere"));
    let there = plot(&app, "active");
    let w1 = bound(&app);
    ok(&app, "workspace_create", json!({"title": "second"}));
    let w2 = bound(&app);
    ok(&app, "workspace_close", json!({"id": w2}));
    let out = ok(&app, "panel_close", json!({"panel": there}));
    assert!(closed(&app, &there));
    assert_eq!(out["workspace_id"], json!(w1));
    assert!(refused(&app, "hypothesis_create", json!({"statement": "x"})).contains("closed"));
}

#[test]
fn panel_close_acts_where_each_panel_is_and_an_explicit_workspace_must_hold_it() {
    let app = open(tmp("close-home"));
    let mine = plot(&app, "active");
    let w1 = bound(&app);
    ok(&app, "workspace_create", json!({"title": "second"}));
    let w2 = bound(&app);
    let here = plot(&app, "active");
    // R3: an id elsewhere is closed where it is; the answer names no single workspace
    let out = ok(&app, "panel_close", json!({"panels": [here, mine]}));
    assert!(closed(&app, &here) && closed(&app, &mine));
    assert!(
        out.get("workspace_id").is_none(),
        "acted in two workspaces: names none: {out}"
    );
    // an explicit workspace that does not hold an id refuses before anything changes
    let m = refused(&app, "panel_reopen", json!({"panels": [here, mine], "workspace": w2}));
    assert!(m.contains(&format!("{mine} belongs to workspace {w1}")), "{m}");
    assert!(closed(&app, &here), "nothing reopened");
    let out = ok(&app, "panel_reopen", json!({"panel": mine}));
    assert_eq!(
        (&out["workspace_id"], &out["workspace"]["id"]),
        (&json!(w1), &json!(w1))
    );
    assert_eq!(
        out["workspace"]["title"],
        json!("Workspace 1"),
        "R6: named when not the binding"
    );
}

#[test]
fn sessions_keep_their_own_bindings_and_the_workspace_argument_scopes_one_call() {
    let app = open(tmp("sessions"));
    let (e, a) = call_as(&app, "claude-a", "workspace_create", json!({"title": "a"}));
    assert!(!e, "{a}");
    let (e, b) = call_as(&app, "claude-b", "workspace_create", json!({"title": "b"}));
    assert!(!e, "{b}");
    let (wa, wb) = (a["workspace"]["id"].clone(), b["workspace"]["id"].clone());
    let (_, h) = call_as(&app, "claude-a", "hypothesis_create", json!({"statement": "in a"}));
    assert_eq!(h["workspace_id"], wa);
    assert!(h.get("workspace").is_none(), "the binding is not named");
    let (_, h) = call_as(&app, "claude-b", "hypothesis_create", json!({"statement": "in b"}));
    assert_eq!(h["workspace_id"], wb);
    // one call elsewhere: the binding stays
    let (_, h) = call_as(
        &app,
        "claude-a",
        "hypothesis_create",
        json!({"statement": "in b too", "workspace": wb}),
    );
    assert_eq!((&h["workspace_id"], &h["workspace"]["title"]), (&wb, &json!("b")));
    let (_, g) = call_as(&app, "claude-a", "workspace_get", json!({}));
    assert_eq!(g["workspace"]["id"], wa);
    // a switch rebinds only its session
    let (_, _) = call_as(&app, "claude-a", "workspace_switch", json!({"id": wb}));
    let (_, g) = call_as(&app, "claude-b", "workspace_get", json!({}));
    assert_eq!(g["workspace"]["id"], wb);
    let (_, l) = call_as(&app, "claude-b", "workspace_list", json!({}));
    assert_eq!(l["bound"], wb);
    let (e, m) = call_as(
        &app,
        "claude-a",
        "workspace_get",
        json!({"workspace": "w_zzzzzzzzzzzzzzzz"}),
    );
    assert!(e, "{m}");
}

#[test]
fn a_closed_workspace_is_read_only_and_reopen_undoes_it() {
    let app = open(tmp("ws-close"));
    let w1 = bound(&app);
    let p = plot(&app, "active");
    ok(&app, "workspace_create", json!({"title": "second"}));
    let out = ok(&app, "workspace_close", json!({"id": w1}));
    assert_eq!(out["workspace"]["closed"], json!(true));
    // reads answer; writes refuse at entry
    let brief = ok(&app, "workspace_get", json!({"workspace": w1}));
    assert_eq!(brief["panels"][0]["id"], json!(p));
    let m = refused(&app, "hypothesis_create", json!({"statement": "x", "workspace": w1}));
    assert!(m.contains("closed") && m.contains("workspace_reopen"), "{m}");
    let m = refused(&app, "workspace_switch", json!({"id": w1}));
    assert!(m.contains("workspace_reopen"), "{m}");
    let charts = charts(&app);
    assert!(refused(&app, "workspace_close", json!({"id": charts})).contains("Charts"));
    // delete only when closed: the open one is refused
    let w2 = bound(&app);
    let m = refused(&app, "workspace_delete", json!({"id": w2, "confirm": w2}));
    assert!(m.contains("close it first"), "{m}");
    let out = ok(&app, "workspace_reopen", json!({"id": w1}));
    assert_eq!(out["workspace"]["closed"], json!(false));
    ok(&app, "hypothesis_create", json!({"statement": "x", "workspace": w1}));
}

#[test]
fn group_close_and_reopen() {
    let app = open(tmp("close-group"));
    let ch = charts(&app);
    let g = group(&app, "charts");
    let gid = g["group"].as_str().unwrap().to_string();
    let panels = role_panels(&g);
    let out = ok(&app, "group_close", json!({"group": gid}));
    assert_eq!(app.group_get(&charts(&app), &gid).unwrap()["closed"], json!(true));
    assert!(panels.iter().all(|p| closed(&app, p)));
    assert_eq!(out["closed_panels"], json!(panels));
    assert_eq!(actors(&app, &ch, "panel_group.closed"), ["claude"]);
    let body = ok(&app, "group_reopen", json!({"group": gid}));
    assert_eq!(
        body,
        json!({"reopened": gid, "reopened_panels": panels, "workspace_id": ch, "workspace": {"id": ch, "title": "Charts"}})
    );
    assert_eq!(app.group_get(&charts(&app), &gid).unwrap()["closed"], json!(false));
    assert!(!panels.iter().any(|p| closed(&app, p)));
    assert_eq!(actors(&app, &ch, "panel_group.reopened"), ["claude"]);
    assert!(refused(&app, "group_reopen", json!({"group": "pg999"})).contains("pg999"));
}

#[test]
fn charts_clear_closes_every_open_panel_and_group_and_counts() {
    let app = open(tmp("charts-clear"));
    let ch = charts(&app);
    let solo = plot(&app, "charts");
    let g = group(&app, "charts");
    let mine = plot(&app, "active"); // an investigation panel: untouched
    assert_eq!(
        ok(&app, "charts_clear", json!({})),
        json!({"panels_closed": 3, "groups_closed": 1})
    );
    assert!(closed(&app, &solo));
    assert_eq!(
        app.group_get(&ch, g["group"].as_str().unwrap()).unwrap()["closed"],
        json!(true)
    );
    assert!(!closed(&app, &mine));
    let snap = app.snapshot(&ch).unwrap();
    assert_eq!((&snap["panels"], &snap["groups"]), (&json!([]), &json!([])));
    assert_eq!(
        ok(&app, "charts_clear", json!({})),
        json!({"panels_closed": 0, "groups_closed": 0})
    );
    // an investigation is refused
    let m = refused(&app, "charts_clear", json!({"workspace": bound(&app)}));
    assert!(m.contains("investigation") && m.contains("evidence"), "{m}");
    assert!(!closed(&app, &mine));
}

#[test]
fn workspace_get_lists_groups_and_closed_panels() {
    let app = open(tmp("ws-get-groups"));
    let g = group(&app, "active");
    let p = plot(&app, "active");
    let brief = ok(&app, "workspace_get", json!({}));
    let rows = brief["groups"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], g["group"]);
    assert!(rows[0].get("closed").is_none());
    assert_eq!(rows[0]["panels"].as_array().unwrap().len(), 2);
    ok(&app, "panel_close", json!({"panel": p}));
    ok(&app, "group_close", json!({"group": g["group"]}));
    let brief = ok(&app, "workspace_get", json!({}));
    assert_eq!(brief["panels"], json!([]));
    let mut got: Vec<String> = brief["closed_panels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    let mut want = role_panels(&g);
    want.push(p);
    got.sort();
    want.sort();
    assert_eq!(got, want);
    assert_eq!(brief["groups"][0]["closed"], json!(true));
}

#[test]
fn close_and_reopen_tool_descriptions_say_close_is_not_delete() {
    let tools: std::collections::HashMap<String, String> = tn_mcp::registry()
        .tools
        .iter()
        .map(|t| (t.name.to_string(), t.description.as_deref().unwrap_or("").to_string()))
        .collect();
    for name in ["panel_close", "group_close", "charts_clear"] {
        let d = tools[name].to_lowercase();
        assert!(d.contains("not delete"), "{name}");
        assert!(!d.contains("yet"), "{name}");
    }
    assert!(tools["panel_close"].contains("panel_reopen") && tools["group_close"].contains("group_reopen"));
    assert!(tools["panel_reopen"].to_lowercase().contains("reopen"));
    assert!(tools["group_reopen"].to_lowercase().contains("reopen"));
}

#[test]
fn panel_reopen() {
    let app = open(tmp("reopen"));
    let ch = charts(&app);
    let (a, b) = (plot(&app, "charts"), plot(&app, "charts"));
    let inv = plot(&app, "active");
    let before = at(&app, &a, |con| tn_app::panels::get(con, &a));
    assert_eq!(
        ok(&app, "panel_reopen", json!({"panel": a}))["reopened"],
        json!([a]),
        "already open: no-op"
    );
    assert!(actors(&app, &ch, "panel.reopened").is_empty());
    ok(&app, "panel_close", json!({"panels": [a, b, inv]}));
    assert!(refused(&app, "panel_reopen", json!({"panels": [b, "p999"]})).contains("p999"));
    assert!(closed(&app, &b), "all or nothing");
    assert!(refused(&app, "panel_reopen", json!({})).contains("panel"));
    // round trip with its data, on the Charts page and in the bound investigation at once
    let r = ok(&app, "panel_reopen", json!({"panels": [a, b, inv]}));
    assert_eq!(r["reopened"], json!([a, b, inv]));
    let after = at(&app, &a, |con| tn_app::panels::get(con, &a));
    assert!(!after.closed && after.datasets == before.datasets && after.spec == before.spec);
    assert!(!closed(&app, &inv));
    let open_ids: std::collections::BTreeSet<String> = app.snapshot(&ch).unwrap()["panels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(open_ids, [a, b].into_iter().collect());
    assert_eq!(actors(&app, &ch, "panel.reopened"), ["claude", "claude"]);
}

// argument shapes through the server (was test_mcp_shapes.py's MCP half; e0k) ----------------

fn up_dataset(app: &App) -> String {
    use tn_model::series::{Bucket, FetchResult, SeriesRow};
    let step = 60_000;
    let start = NOW - 2 * 3_600_000;
    let res = FetchResult {
        buckets: (1..=60)
            .map(|i| Bucket {
                ts_ms: start + i * step,
                series_id: "s0".into(),
                avg: Some(1.0),
                min: Some(1.0),
                max: Some(1.0),
                count: Some(4),
            })
            .collect(),
        series: vec![SeriesRow {
            series_id: "s0".into(),
            labels: r#"{"job":"api"}"#.into(),
        }],
        ..FetchResult::default()
    };
    let rng = tn_model::time::TimeRange::new(start, start + 3_600_000).unwrap();
    tn_app::dataset_store::put(app, "default", "up", rng, step, 15_000, &res, Default::default())
        .unwrap()
        .id
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

#[test]
fn finding_create_and_hypothesis_update_read_short_forms_and_refuse_with_an_example() {
    let app = open(tmp("shapes"));
    let wid = bound(&app);
    let d1 = up_dataset(&app);
    assert!(d1.starts_with("d_"), "{d1}");
    ok(&app, "show", json!({"dataset": d1, "question": "Is it up?"}));
    let p1 = app.ws(&bound(&app), |con| tn_app::panels::list(con, false)).unwrap()[0]
        .id
        .clone();
    ok(
        &app,
        "annotate",
        json!({"kind": "event", "at": "now-90m", "label": "x", "panel": p1}),
    );
    let a1 = s(&app
        .ws(&bound(&app), |con| tn_app::objects::list(con, "annotation", false))
        .unwrap()[0]["id"]);
    ok(&app, "hypothesis_create", json!({"statement": "up dropped"}));
    let h1 = s(&app
        .ws(&bound(&app), |con| tn_app::objects::list(con, "hypothesis", false))
        .unwrap()[0]["id"]);
    // short forms: bare ids, a scope range, no aggregation
    let out = ok(
        &app,
        "finding_create",
        json!({"claim": "up is flat", "evidence": [d1, a1],
               "scope": {"source": "default", "selector": "up", "range": ["now-2h", "now-1h"], "step": "15s"},
               "hypothesis": h1, "stance": "against"}),
    );
    let f1 = s(&out["finding"]);
    assert!(f1.starts_with("f_"), "{out}");
    let read_as: Vec<String> = out["read_as"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_string())
        .collect();
    assert!(
        read_as.iter().any(|n| n.contains(&format!("{d1} read as panel {p1}"))),
        "{read_as:?}"
    );
    assert!(read_as.iter().any(|n| n.contains("scope.aggregation")), "{read_as:?}");
    let f = app.ws(&wid, |con| tn_app::objects::get(con, "finding", &f1)).unwrap();
    assert_eq!(
        f["evidence"],
        json!([{"kind": "panel", "panel": p1}, {"kind": "annotation", "annotation": a1}])
    );
    // a flat scope reads as written: nothing to report
    let out = ok(
        &app,
        "finding_create",
        json!({"claim": "up is flat", "evidence": {"panel": p1}, "source": "default", "selector": "up",
               "start": "now-2h", "end": "now-1h", "step": "15s", "aggregation": "none"}),
    );
    assert!(out.get("read_as").is_none(), "{out}");
    // a refusal shows an example
    let d9 = "d_zzzzzzzzzzzzzzzz";
    let m = refused(
        &app,
        "finding_create",
        json!({"claim": "up is flat", "evidence": [{"kind": "dataset", "dataset": d9}],
               "scope": {"source": "default", "selector": "up", "range": ["now-2h", "now-1h"], "step": "15s"}}),
    );
    assert!(
        m.contains(&format!(
            "invalid arguments: evidence.0: dataset {d9} is not evidence by itself"
        )),
        "{m}"
    );
    assert!(m.contains(&format!("show(dataset=\"{d9}\"")), "{m}");
    // an old counter id is no evidence id
    let m = refused(
        &app,
        "finding_create",
        json!({"claim": "up is flat", "evidence": ["p1"],
               "scope": {"source": "default", "selector": "up", "range": ["now-2h", "now-1h"], "step": "15s"}}),
    );
    assert!(m.contains("'p1' is not an evidence id"), "{m}");
    // hypothesis_update takes `id` for `hypothesis`
    let r = ok(
        &app,
        "hypothesis_update",
        json!({"id": h1, "status": "refuted", "reason": format!("load was flat ({f1})")}),
    );
    assert_eq!(r, json!({"hypothesis": h1, "status": "refuted", "workspace_id": wid}));
    let m = refused(
        &app,
        "hypothesis_update",
        json!({"id": h1, "hypothesis": "h_zzzzzzzzzzzzzzzz", "status": "x"}),
    );
    assert!(m.contains("disagree"), "{m}");
    let m = refused(&app, "hypothesis_update", json!({"status": "refuted"}));
    assert!(m.contains("hypothesis_update(hypothesis=\"h_...\""), "{m}");
    let m = refused(&app, "hypothesis_update", json!({"hypothesis": h1, "status": "wrong"}));
    assert!(m.contains("status must be one of"), "{m}");
}

#[test]
fn gap_create_without_a_suggestion_and_an_unknown_argument() {
    let app = open(tmp("shapes-gap"));
    let fixture: Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/evals/refused_calls.live-sonnet.json"
        ))
        .unwrap(),
    )
    .unwrap();
    let c = fixture["calls"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "pf-gap-description-only")
        .unwrap();
    ok(&app, "gap_create", c["args"].clone());
    let gaps = app
        .ws(&bound(&app), |con| tn_app::objects::list(con, "gap", false))
        .unwrap();
    assert_eq!(gaps[0]["suggestion"], Value::Null);
    assert!(
        gaps[0]["missing_signal"]
            .as_str()
            .unwrap()
            .starts_with("Source holds samples")
    );
    let m = refused(&app, "hypothesis_create", json!({"statement": "s", "confidence": 0.5}));
    assert!(
        m.contains("hypothesis_create takes no argument 'confidence'; its arguments are statement"),
        "{m}"
    );
}

#[test]
fn finding_create_refuses_unknown_fields_empty_evidence_an_empty_range_and_server_fields() {
    // FindingIn's rules (was test_models.py), enforced where the arguments are read
    let app = open(tmp("shapes-models"));
    let d1 = up_dataset(&app);
    ok(&app, "show", json!({"dataset": d1, "question": "Is it up?"}));
    let p1 = app.ws(&bound(&app), |con| tn_app::panels::list(con, false)).unwrap()[0]
        .id
        .clone();
    let sc = json!({"source": "default", "selector": "up", "range": ["now-2h", "now-1h"], "step": "15s",
                    "aggregation": "avg"});
    let mut region = sc.clone();
    region["region"] = json!("eu");
    let m = refused(
        &app,
        "finding_create",
        json!({"claim": "c", "evidence": [p1], "scope": region}),
    );
    assert!(m.contains("unknown field(s) region"), "{m}");
    let m = refused(
        &app,
        "finding_create",
        json!({"claim": "c", "evidence": [], "scope": sc}),
    );
    assert!(m.contains("evidence: give a list of evidence items"), "{m}");
    let mut empty = sc.clone();
    empty["range"] = json!(["now-1h", "now-1h"]);
    let m = refused(
        &app,
        "finding_create",
        json!({"claim": "c", "evidence": [p1], "scope": empty}),
    );
    assert!(m.contains("end_ms must be after start_ms"), "{m}");
    let mut soon = sc.clone();
    soon["step"] = json!("soon");
    let m = refused(
        &app,
        "finding_create",
        json!({"claim": "c", "evidence": [p1], "scope": soon}),
    );
    assert!(m.contains("duration"), "{m}");
    for server in ["id", "deleted"] {
        let mut args = json!({"claim": "c", "evidence": [p1], "scope": sc});
        args[server] = json!("x");
        let m = refused(&app, "finding_create", args);
        assert!(m.contains(&format!("takes no argument '{server}'")), "{m}");
    }
    let m = refused(
        &app,
        "finding_create",
        json!({"claim": "c", "evidence": [{"kind": "vibes", "panel": p1}], "scope": sc}),
    );
    assert!(m.contains("evidence"), "{m}");
    let m = refused(
        &app,
        "finding_create",
        json!({"claim": "c", "evidence": [p1], "scope": sc, "hypothesis": "h_zzzzzzzzzzzzzzzz"}),
    );
    assert!(m.contains("stance"), "{m}");
    let objects = app
        .ws(&bound(&app), |con| tn_app::objects::list(con, "finding", true))
        .unwrap();
    assert!(objects.is_empty());
}

#[test]
fn a_gap_suggestion_has_a_known_type() {
    let app = open(tmp("shapes-gap-type"));
    ok(
        &app,
        "gap_create",
        json!({"missing_signal": "in-flight requests", "needed_for": "littles_law",
               "suggestion": {"name": "http_server_active_requests", "type": "gauge", "labels": ["service"]}}),
    );
    let m = refused(
        &app,
        "gap_create",
        json!({"missing_signal": "x", "needed_for": "y", "suggestion": {"name": "m", "type": "blob"}}),
    );
    assert!(m.contains("type"), "{m}");
}

#[test]
fn a_draw_into_charts_answers_with_the_charts_workspace() {
    // R6 (found by the conformance replay): the answer named the session's binding, the panel
    // went to Charts
    let app = open(tmp("charts-stamp"));
    let mut args = json!({"question": "Cats?", "target": "charts",
                          "series": [{"label": "cats", "ts": [NOW - 60_000, NOW], "values": [1, 4]}]});
    let out = ok(&app, "plot_data", args.clone());
    let ch = charts(&app);
    assert_eq!(out["workspace_id"], json!(ch));
    assert_eq!(
        out["workspace"]["id"],
        json!(ch),
        "not the binding: named with its title"
    );
    let mut here = args.clone();
    here.as_object_mut().unwrap().remove("target");
    assert_eq!(ok(&app, "plot_data", here.clone())["workspace_id"], json!(bound(&app)));
    // R2: a draw into Charts does not depend on the binding, a closed one included
    ok(&app, "workspace_close", json!({"id": bound(&app)}));
    assert!(refused(&app, "plot_data", here).contains("closed"));
    assert_eq!(ok(&app, "plot_data", args)["workspace_id"], json!(ch));
}

#[test]
fn an_id_of_the_wrong_kind_is_refused_when_the_arguments_parse() {
    // ukbj.14: tool arguments are typed ids, so a dataset id is never taken for a panel id
    let app = open(tmp("typed-args"));
    let m = refused(&app, "panel_close", json!({"panel": "d_0000000000000001"}));
    assert!(m.contains("is not a panel id"), "{m}");
    let m = refused(&app, "workspace_switch", json!({"id": "p_0000000000000001"}));
    assert!(m.contains("is not a workspace id"), "{m}");
    let m = refused(&app, "show", json!({"dataset": "p_0000000000000001", "question": "q?"}));
    assert!(m.contains("is not a dataset id"), "{m}");
}
