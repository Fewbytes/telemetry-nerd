//! Deleting an archived workspace with the reference sweep (was tests/unit/test_workspace_delete.py;
//! bead m8fh, spec "Delete"). Delete is delete: once the user confirms, everything the
//! workspace owns goes, whoever cites it.

use serde_json::{Value, json};

use super::kit::*;
use crate::App;

fn scope() -> Value {
    json!({
        "source": "default", "selector": "up", "step": "1m", "aggregation": "mean",
        "time_range": {"start_ms": 0, "end_ms": 11 * STEP},
    })
}

fn finding_on_panel(app: &App, wid: &str, claim: &str, panel: &str) -> String {
    let f = app
        .finding_create(
            wid,
            json!({"claim": claim, "scope": scope(), "evidence": [{"kind": "panel", "panel": panel}]}),
            "claude",
        )
        .unwrap();
    s(&f["id"])
}

fn catalog_finding(app: &App, metric: &str, kind: &str) -> Option<String> {
    app.with(|con| Ok(tn_catalog::sample_store::finding(con, "default", metric, kind)?))
        .unwrap()
}

#[test]
fn delete_sweeps_datasets_catalog_pointers_run_dirs_and_rows() {
    let app = open("del-sweep");
    let w1 = app.active();
    let shared = series(&app, &[]);
    let private = series(&app, &[]);
    let p_shared = panel(&app, &w1, "Shared level?", &[&shared]);
    let p_private = panel(&app, &w1, "Private level?", &[&private]);
    let f = finding_on_panel(&app, &w1, "level", &p_private);
    let gap = app
        .gap_create(&w1, &json!({"missing_signal": "x", "needed_for": "y"}), "claude")
        .unwrap();
    let node = code_node(&app, &w1, &[], &[]);
    let run_dir = app.run_dir(&node).unwrap();
    assert!(run_dir.is_dir());
    app.with(|con| {
        tn_catalog::sample_store::set_finding(con, "default", "up", "negative", &f)?;
        tn_catalog::relation_store::set_binding_gap(con, "catalog", "default", "red", "checkout", "rate", &gap)?;
        Ok(())
    })
    .unwrap();

    let w2 = new_workspace(&app, "w2");
    let other = panel(&app, &w2, "Same data here?", &[&shared]);
    let other_h = app.hypothesis_create(&w2, "w2's own", "claude", Value::Null).unwrap();
    let other_h = s(&other_h["id"]);
    app.with(|con| {
        Ok(tn_catalog::sample_store::set_finding(
            con,
            "default",
            "up",
            "decreasing",
            &other_h,
        )?)
    })
    .unwrap();
    app.workspace_update(&w1, None, None, Some(true), "claude").unwrap();

    let res = app.workspace_delete(&w1, Some(&w1), "user").unwrap();

    assert_eq!(res["deleted"], json!(w1));
    assert_eq!(res["datasets_kept"], json!([shared]));
    assert!(dataset_exists(&app, &shared) && !dataset_exists(&app, &private));
    assert_eq!(res["removed"]["datasets"], json!(1));
    assert_eq!(res["removed"]["run_dirs"], json!(1));
    assert_eq!(res["removed"]["catalog_pointers"], json!(2));
    assert_eq!(catalog_finding(&app, "up", "negative"), None);
    let gaps = app
        .with(|con| {
            Ok(tn_catalog::relation_store::binding_gaps(
                con, "catalog", "default", "red", "checkout",
            )?)
        })
        .unwrap();
    assert!(gaps.is_empty(), "{gaps:?}");
    assert_eq!(catalog_finding(&app, "up", "decreasing"), Some(other_h));
    assert!(!run_dir.exists());
    not_found(info(&app, &w1));
    for table in ["panels", "objects", "events", "node", "edge"] {
        assert_eq!(rows(&app, table, &w1), 0, "{table}");
    }
    not_found(app.with(|con| crate::panels::get(con, &p_shared)));
    assert_eq!(
        app.with(|con| crate::panels::get(con, &other)).unwrap().dataset_ids,
        vec![shared.clone()]
    );
    let (_, listed, _) = app.workspace_list(true, None).unwrap();
    assert!(!listed.iter().any(|w| w.id == w1));
    // logged where the user is now, ambient for a user delete
    let events = app.with(|con| app.log.since(con, &w2, 0, 1000)).unwrap();
    let deleted: Vec<_> = events.iter().filter(|e| e.kind == "workspace.deleted").collect();
    assert_eq!(deleted.len(), 1);
    let e = deleted[0];
    assert_eq!(
        (e.object_id.as_deref(), e.klass.as_str(), &e.payload["title"]),
        (Some(w1.as_str()), "ambient", &json!("Workspace 1"))
    );
    not_found(app.workspace_delete(&w1, Some(&w1), "user"));
}

#[test]
fn a_parent_of_a_dataset_used_elsewhere_stays() {
    let app = open("del-parent");
    let w1 = app.active();
    let d1 = series(&app, &[]);
    panel(&app, &w1, "Raw?", &[&d1]);
    let child = series(&app, &[&d1]);
    code_node(&app, &w1, &[&d1], &[&child]);
    let w2 = new_workspace(&app, "w2");
    panel(&app, &w2, "Derived?", &[&child]);
    app.workspace_update(&w1, None, None, Some(true), "claude").unwrap();
    let res = app.workspace_delete(&w1, Some(&w1), "claude").unwrap();
    assert_eq!(res["datasets_kept"], json!([d1, child]));
    assert!(dataset_exists(&app, &d1) && dataset_exists(&app, &child));
}

#[test]
fn a_private_derived_dataset_goes_with_its_private_parent() {
    let app = open("del-derived");
    let w1 = app.active();
    let d1 = series(&app, &[]);
    panel(&app, &w1, "Raw?", &[&d1]);
    let child = series(&app, &[&d1]);
    code_node(&app, &w1, &[&d1], &[&child]);
    put_away(&app, &w1);
    let res = app.workspace_delete(&w1, Some(&w1), "user").unwrap();
    assert_eq!(res["datasets_kept"], json!([]));
    assert_eq!(res["removed"]["datasets"], json!(2));
    assert!(!dataset_exists(&app, &d1) && !dataset_exists(&app, &child));
}

#[test]
fn refusals_leave_everything() {
    let app = open("del-refuse");
    let w1 = app.active();
    let m = invalid(app.workspace_delete(&w1, Some(&w1), "user"));
    assert!(m.contains("active workspace"), "{m}");
    let w2 = new_workspace(&app, "w2");
    let m = invalid(app.workspace_delete(&w1, Some(&w1), "user"));
    assert!(m.contains("archive it first"), "{m}");
    app.workspace_update(&w1, None, None, Some(true), "user").unwrap();
    for confirm in [None, Some(""), Some(w2.as_str())] {
        let m = invalid(app.workspace_delete(&w1, confirm, "user"));
        assert!(m.contains("irreversible"), "{confirm:?}: {m}");
    }
    let charts = app
        .with(|con| crate::workspaces::ensure_charts(con, app.now_ms()))
        .unwrap()
        .id;
    let m = invalid(app.workspace_delete(&charts, Some(&charts), "user"));
    assert!(m.contains("Charts"), "{m}");
    not_found(app.workspace_delete("w99", Some("w99"), "user"));
    assert!(info(&app, &w1).unwrap().archived);
}

#[test]
fn cited_from_another_workspace_is_named_then_deleted_on_confirm() {
    // a citation from elsewhere is named in the confirm prompt, does not stop a confirmed
    // delete, and the citing workspace still reads with the id dangling
    let app = open("del-cited");
    let w1 = app.active();
    let d = series(&app, &[]);
    let p = panel(&app, &w1, "Level?", &[&d]);
    let w2 = new_workspace(&app, "w2");
    let f = finding_on_panel(&app, &w2, "cites w1", &p);
    app.workspace_update(&w1, None, None, Some(true), "user").unwrap();
    let m = invalid(app.workspace_delete(&w1, None, "user"));
    assert!(m.contains("irreversible; "), "{m}");
    assert!(m.contains(&format!("{f} in {w2} cites {p}")), "{m}");
    assert!(info(&app, &w1).unwrap().archived);
    assert_eq!(rows(&app, "panels", &w1), 1);

    let res = app.workspace_delete(&w1, Some(&w1), "user").unwrap();
    assert_eq!(res["deleted"], json!(w1));
    assert!(res["cited_by_total"].as_i64().unwrap() >= 1);
    assert!(
        res["cited_by"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c.as_str().unwrap().contains(&f)),
        "{res}"
    );
    not_found(info(&app, &w1));
    let edges: i64 = app
        .with(|con| {
            Ok(con.query_row(
                "SELECT count(*) FROM edge WHERE from_id = ?1 OR to_id = ?1",
                [&p],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(edges, 0);
    // the citing finding stays, its evidence id dangling; w2 still renders
    let kept = app.with(|con| crate::objects::get(con, "finding", &f)).unwrap();
    assert_eq!(kept["id"], json!(f));
    let snap = app.snapshot(&w2).unwrap();
    assert!(snap.to_string().contains(&f));
}

#[test]
fn an_interrupted_delete_finishes_when_run_again() {
    let app = open("del-resume");
    let w1 = app.active();
    let d = series(&app, &[]);
    panel(&app, &w1, "Level?", &[&d]);
    let node = code_node(&app, &w1, &[], &[]);
    put_away(&app, &w1);
    // the daemon dies inside the row sweep: its transaction never commits
    app.with(|con| {
        con.execute_batch(
            "CREATE TRIGGER crash BEFORE DELETE ON objects BEGIN SELECT RAISE(ABORT, 'daemon killed'); END",
        )?;
        Ok(())
    })
    .unwrap();
    let e = app.workspace_delete(&w1, Some(&w1), "user").unwrap_err();
    assert!(format!("{e:?}").contains("daemon killed"), "{e:?}");
    // the files and datasets went first; the workspace is still there, archived, and whole
    assert!(!dataset_exists(&app, &d));
    assert!(!app.run_dir(&node).unwrap().exists());
    assert!(info(&app, &w1).unwrap().archived);
    assert_eq!(rows(&app, "panels", &w1), 1);
    assert!(
        app.deleting.lock().unwrap().is_empty(),
        "a failed delete is not left in flight"
    );
    app.with(|con| Ok(con.execute_batch("DROP TRIGGER crash")?)).unwrap();
    let res = app.workspace_delete(&w1, Some(&w1), "user").unwrap();
    assert_eq!(res["deleted"], json!(w1));
    assert_eq!(res["removed"]["panels"], json!(1));
    assert_eq!(res["removed"]["datasets"], json!(0), "already gone");
    not_found(info(&app, &w1));
}

#[test]
fn switching_to_or_updating_a_workspace_being_deleted_is_refused() {
    let app = open("del-inflight");
    let w1 = app.active();
    put_away(&app, &w1);
    app.deleting.lock().unwrap().push(w1.clone());
    let m = invalid(app.workspace_switch(&w1, "user", false));
    assert!(m.contains("being deleted"), "{m}");
    let m = invalid(app.workspace_update(&w1, None, None, Some(false), "user"));
    assert!(m.contains("being deleted"), "{m}");
    let m = invalid(app.workspace_delete(&w1, Some(&w1), "user"));
    assert!(m.contains("being deleted"), "{m}");
    assert!(info(&app, &w1).unwrap().archived);
}

#[test]
fn the_removed_counts_have_every_key_and_stay_small() {
    let app = open("del-shape");
    let w1 = app.active();
    put_away(&app, &w1);
    let out = app.workspace_delete(&w1, Some(&w1), "user").unwrap();
    let mut keys: Vec<&String> = out["removed"].as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "catalog_pointers",
            "datasets",
            "edges_elsewhere",
            "events",
            "objects",
            "panels",
            "run_dirs"
        ]
    );
    assert!(out.to_string().len() < 2048);
}
