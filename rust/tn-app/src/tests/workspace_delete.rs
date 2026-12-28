//! Deleting a closed workspace (was tests/unit/test_workspace_delete.py; bead m8fh, design
//! workspace-scoping section 7): the directory goes, then the registry row and the bindings,
//! then the datasets no workspace references. Delete is delete: once the user confirms,
//! everything the workspace owns goes, whoever cites it.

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
    app.global(|con| Ok(tn_catalog::sample_store::finding(con, "default", metric, kind)?))
        .unwrap()
}

#[test]
fn delete_sweeps_datasets_catalog_pointers_run_dirs_and_the_file() {
    let app = open("del-sweep");
    let w1 = bound(&app);
    let shared = series(&app, &[]);
    let private = series(&app, &[]);
    let p_shared = panel(&app, &w1, "Shared level?", &[&shared]);
    let p_private = panel(&app, &w1, "Private level?", &[&private]);
    let f = finding_on_panel(&app, &w1, "level", &p_private);
    let gap = app
        .gap_create(&w1, &json!({"missing_signal": "x", "needed_for": "y"}), "claude")
        .unwrap();
    let node = code_node(&app, &w1, &[], &[]);
    let run_dir = app.run_dir(&w1, &node).unwrap();
    assert!(run_dir.is_dir());
    app.global(|con| {
        tn_catalog::sample_store::set_finding(con, "default", "up", "negative", &f)?;
        tn_catalog::relation_store::set_binding_gap(con, "catalog", "default", "red", "checkout", "rate", &gap)?;
        Ok(())
    })
    .unwrap();

    let w2 = new_workspace(&app, "w2");
    let other = panel(&app, &w2, "Same data here?", &[&shared]);
    let other_h = app.hypothesis_create(&w2, "w2's own", "claude", Value::Null).unwrap();
    let other_h = s(&other_h["id"]);
    app.global(|con| {
        Ok(tn_catalog::sample_store::set_finding(
            con,
            "default",
            "up",
            "decreasing",
            &other_h,
        )?)
    })
    .unwrap();
    put_away(&app, &w1);

    let res = app.workspace_delete(&w1, Some(&w1), "user").unwrap();

    assert_eq!(res["deleted"], json!(w1));
    assert_eq!(res["datasets_kept"], json!([shared]));
    assert!(dataset_exists(&app, &shared) && !dataset_exists(&app, &private));
    assert_eq!(res["removed"]["datasets"], json!(1));
    assert_eq!(res["removed"]["run_dirs"], json!(1));
    assert_eq!(res["removed"]["catalog_pointers"], json!(2));
    assert_eq!(catalog_finding(&app, "up", "negative"), None);
    let gaps = app
        .global(|con| {
            Ok(tn_catalog::relation_store::binding_gaps(
                con, "catalog", "default", "red", "checkout",
            )?)
        })
        .unwrap();
    assert!(gaps.is_empty(), "{gaps:?}");
    assert_eq!(catalog_finding(&app, "up", "decreasing"), Some(other_h));
    assert!(!run_dir.exists() && !app.workspace_dir(&w1).exists());
    not_found(info(&app, &w1));
    not_found(app.ws(&w1, |con| crate::panels::get(con, &p_shared)));
    assert_eq!(
        app.ws(&w2, |con| crate::panels::get(con, &other)).unwrap().datasets,
        vec![shared.clone()]
    );
    let (_, listed, _) = app.workspace_list(None, true, None).unwrap();
    assert!(!listed.iter().any(|w| w.id == w1));
    // logged in the global log (the workspace's own log went with it), ambient for a user delete
    let events = app.global(|con| app.log.since(con, "", 0, 1000)).unwrap();
    let deleted: Vec<_> = events.iter().filter(|e| e.kind == "workspace.deleted").collect();
    assert_eq!(deleted.len(), 1);
    let e = deleted[0];
    assert_eq!(
        (e.object_id.as_deref(), e.klass.as_str(), &e.payload["title"]),
        (Some(w1.as_str()), "ambient", &json!("Workspace 1"))
    );
    not_found(app.workspace_delete(&w1, Some(&w1), "user"));
    // the agent bound to it binds anew
    let w = bound(&app);
    assert_ne!(w, w1);
}

#[test]
fn a_parent_of_a_dataset_used_elsewhere_stays() {
    let app = open("del-parent");
    let w1 = bound(&app);
    let d1 = series(&app, &[]);
    panel(&app, &w1, "Raw?", &[&d1]);
    let child = series(&app, &[&d1]);
    code_node(&app, &w1, &[&d1], &[&child]);
    let w2 = new_workspace(&app, "w2");
    panel(&app, &w2, "Derived?", &[&child]);
    put_away(&app, &w1);
    let res = app.workspace_delete(&w1, Some(&w1), "claude").unwrap();
    assert_eq!(res["datasets_kept"], json!([d1, child]));
    assert!(dataset_exists(&app, &d1) && dataset_exists(&app, &child));
}

#[test]
fn a_private_derived_dataset_goes_with_its_private_parent() {
    let app = open("del-derived");
    let w1 = bound(&app);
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
    let w1 = bound(&app);
    let w2 = new_workspace(&app, "w2");
    let m = invalid(app.workspace_delete(&w1, Some(&w1), "user"));
    assert!(m.contains("close it first"), "{m}");
    put_away(&app, &w1);
    for confirm in [None, Some(""), Some(w2.as_str())] {
        let m = invalid(app.workspace_delete(&w1, confirm, "user"));
        assert!(m.contains("irreversible"), "{confirm:?}: {m}");
    }
    let charts = crate::workspaces::charts_id(&app).unwrap();
    let m = invalid(app.workspace_delete(&charts, Some(&charts), "user"));
    assert!(m.contains("Charts"), "{m}");
    let nobody = unknown_id("w");
    not_found(app.workspace_delete(&nobody, Some(&nobody), "user"));
    assert!(info(&app, &w1).unwrap().closed);
}

#[test]
fn a_citation_from_another_workspace_is_named_then_deleted_on_confirm() {
    // an explicit citation from elsewhere (`external_refs`) is named in the confirm prompt and
    // does not stop a confirmed delete; the citing workspace still reads
    let app = open("del-cited");
    let w1 = bound(&app);
    let d = series(&app, &[]);
    let p = panel(&app, &w1, "Level?", &[&d]);
    let w2 = new_workspace(&app, "w2");
    let f = s(&app.hypothesis_create(&w2, "cites w1", "claude", Value::Null).unwrap()["id"]);
    app.ws_tx(&w2, |tx| {
        tx.execute(
            "INSERT INTO external_refs (workspace, id, by) VALUES (?1, ?2, ?3)",
            [&w1, &p, &f],
        )?;
        Ok(())
    })
    .unwrap();
    put_away(&app, &w1);
    let m = invalid(app.workspace_delete(&w1, None, "user"));
    assert!(m.contains("irreversible; "), "{m}");
    assert!(m.contains(&format!("{f} in {w2} cites {p}")), "{m}");
    assert_eq!(rows(&app, "panels", &w1), 1);

    let res = app.workspace_delete(&w1, Some(&w1), "user").unwrap();
    assert_eq!(res["deleted"], json!(w1));
    assert_eq!(res["cited_by_total"], json!(1));
    not_found(info(&app, &w1));
    let snap = app.snapshot(&w2).unwrap();
    assert!(snap.to_string().contains(&f));
}

#[test]
fn reopening_a_workspace_being_deleted_is_refused() {
    let app = open("del-inflight");
    let w1 = bound(&app);
    new_workspace(&app, "w2");
    put_away(&app, &w1);
    app.global(|con| Ok(con.execute("UPDATE workspaces SET state = 'deleting' WHERE id = ?1", [&w1])?))
        .unwrap();
    let m = invalid(app.ws(&w1, |_| Ok(())));
    assert!(m.contains("being deleted"), "{m}");
    let m = invalid(app.ws_tx_bookkeeping(&w1, |_| Ok(())));
    assert!(m.contains("being deleted"), "{m}");
    not_found(switch(&app, &w1, "claude"));
    not_found(app.workspace_reopen(&w1, "user"));
    not_found(app.workspace_delete(&w1, Some(&w1), "user"));
}

#[test]
fn the_removed_counts_have_every_key_and_stay_small() {
    let app = open("del-shape");
    let w1 = bound(&app);
    new_workspace(&app, "w2");
    put_away(&app, &w1);
    let out = app.workspace_delete(&w1, Some(&w1), "user").unwrap();
    let mut keys: Vec<&String> = out["removed"].as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "catalog_pointers",
            "datasets",
            "events",
            "objects",
            "panels",
            "run_dirs"
        ]
    );
    assert!(out.to_string().len() < 2048);
}
