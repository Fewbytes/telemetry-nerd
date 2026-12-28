//! The storage split's recovery and concurrency rules (design workspace-scoping sections 3, 5
//! and 7): bindings persist, a delete resumes after a crash at each step, an orphan directory is
//! collected, the dataset GC spares pinned datasets, promote is idempotent, a write begun
//! before a close refuses at commit, and two agents work in their own workspaces at once.

use std::sync::{Arc, Barrier};

use serde_json::{Value, json};

use super::kit::*;
use crate::App;
use crate::clock::Clock;

/// Open an App on a fresh data dir and run `f` on it, on a thread of its own: its per-thread
/// store connections go when the thread ends, so [`restart`] can open the files again (one
/// process never holds two instances of the series store).
fn before_restart<R: Send>(name: &str, f: impl FnOnce(&Arc<App>) -> R + Send) -> (Arc<App>, R) {
    std::thread::scope(|sc| {
        sc.spawn(|| {
            let app = open(name);
            let r = f(&app);
            (app, r)
        })
        .join()
        .unwrap()
    })
}

/// A new App on `app`'s data dir, `app` dropped first: what a daemon restart sees.
fn restart(app: Arc<App>) -> Arc<App> {
    let settings = app.settings.clone();
    assert_eq!(Arc::strong_count(&app), 1, "nothing else holds the old App");
    drop(app);
    App::open(settings, Clock::frozen(NOW + 1000)).unwrap()
}

fn state(app: &App, wid: &str) -> Option<String> {
    app.global(|con| {
        use rusqlite::OptionalExtension;
        Ok(con
            .query_row("SELECT state FROM workspaces WHERE id = ?1", [wid], |r| r.get(0))
            .optional()?)
    })
    .unwrap()
}

#[test]
fn a_binding_survives_a_restart() {
    let (app, (w2, w3)) = before_restart("st-restart", |app| {
        bound(app);
        let w2 = new_workspace(app, "two");
        let w3 = app.workspace_create(Some("other"), "three", None, "claude").unwrap();
        let w3 = s(&w3["workspace"]["id"]);
        (w2, w3)
    });
    let again = restart(app);
    assert_eq!(crate::workspaces::binding(&again, AGENT).unwrap(), w2);
    assert_eq!(crate::workspaces::binding(&again, "other").unwrap(), w3);
}

#[test]
fn two_agents_create_and_write_at_once_each_in_its_own_workspace() {
    let app = open("st-concurrent");
    bound(&app);
    let gate = Arc::new(Barrier::new(2));
    let run = |agent: &'static str| {
        let (app, gate) = (app.clone(), gate.clone());
        std::thread::spawn(move || {
            gate.wait();
            let out = app.workspace_create(Some(agent), agent, None, "claude").unwrap();
            let wid = s(&out["workspace"]["id"]);
            let mut made = Vec::new();
            for i in 0..5 {
                let w = crate::workspaces::binding(&app, agent).unwrap();
                made.push(panel(&app, &w, &format!("{agent} {i}"), &[]));
            }
            (wid, made)
        })
    };
    let (a, b) = (run("agent-a"), run("agent-b"));
    let (wa, pa) = a.join().unwrap();
    let (wb, pb) = b.join().unwrap();
    assert_ne!(wa, wb);
    for (w, ps, agent) in [(&wa, &pa, "agent-a"), (&wb, &pb, "agent-b")] {
        assert_eq!(&crate::workspaces::binding(&app, agent).unwrap(), w);
        let mut here: Vec<String> = app
            .ws(w, |con| crate::panels::list(con, false))
            .unwrap()
            .into_iter()
            .map(|p| p.id.into_string())
            .collect();
        here.sort();
        let mut ps = ps.clone();
        ps.sort();
        assert_eq!(here, ps, "{agent}'s panels are all in its workspace, and only they");
    }
}

#[test]
fn a_write_begun_before_a_close_refuses_at_commit() {
    let app = open("st-close-race");
    let w = bound(&app);
    // the call passed its entry check (the workspace was open), then the user closed it
    assert_eq!(app.state(&w).unwrap(), "open");
    app.workspace_close(&w, "user").unwrap();
    let m = invalid(app.hypothesis_create(&w, "late", "claude", Value::Null));
    assert!(m.contains("is closed"), "{m}");
    assert_eq!(rows(&app, "objects", &w), 0);

    // a close while a write transaction is open waits for its commit (one lock covers both)
    app.workspace_reopen(&w, "user").unwrap();
    let inside = Arc::new(Barrier::new(2));
    let writer = {
        let (app, w, inside) = (app.clone(), w.clone(), inside.clone());
        std::thread::spawn(move || {
            app.ws_tx(&w, |tx| {
                inside.wait();
                std::thread::sleep(std::time::Duration::from_millis(150));
                tx.execute("INSERT INTO settings (key, value) VALUES ('k', '1')", [])?;
                Ok(())
            })
        })
    };
    inside.wait();
    app.workspace_close(&w, "user").unwrap();
    writer.join().unwrap().unwrap();
    assert_eq!(rows(&app, "settings", &w), 1, "the write committed before the close");
    assert!(info(&app, &w).unwrap().closed);
}

/// A closed workspace `w1` with a private dataset, and the dataset.
fn doomed(app: &App) -> (String, String) {
    let w1 = bound(app);
    let d = series(app, &[]);
    panel(app, &w1, "q", &[&d]);
    new_workspace(app, "survivor");
    put_away(app, &w1);
    (w1, d)
}

#[test]
fn a_delete_resumes_after_a_crash_once_marked_deleting() {
    let (app, (w1, d)) = before_restart("st-resume-marked", |app| {
        let (w1, d) = doomed(app);
        // step 1 committed, then the daemon died
        app.global(|con| Ok(con.execute("UPDATE workspaces SET state = 'deleting' WHERE id = ?1", [&w1])?))
            .unwrap();
        (w1, d)
    });
    let again = restart(app);
    assert_eq!(state(&again, &w1), None);
    assert!(!again.workspace_dir(&w1).exists());
    assert!(!dataset_exists(&again, &d));
}

#[test]
fn a_delete_resumes_after_a_crash_once_the_directory_went() {
    let (app, (w1, d)) = before_restart("st-resume-dir", |app| {
        let (w1, d) = doomed(app);
        app.global(|con| Ok(con.execute("UPDATE workspaces SET state = 'deleting' WHERE id = ?1", [&w1])?))
            .unwrap();
        app.drop_connections(&w1);
        std::fs::remove_dir_all(app.workspace_dir(&w1)).unwrap();
        (w1, d)
    });
    let again = restart(app);
    assert_eq!(state(&again, &w1), None);
    assert!(!dataset_exists(&again, &d));
}

#[test]
fn a_delete_resumes_after_a_crash_once_its_datasets_were_collected() {
    let (app, (w1, d)) = before_restart("st-resume-gc", |app| {
        let (w1, d) = doomed(app);
        app.global(|con| Ok(con.execute("UPDATE workspaces SET state = 'deleting' WHERE id = ?1", [&w1])?))
            .unwrap();
        app.drop_connections(&w1);
        std::fs::remove_dir_all(app.workspace_dir(&w1)).unwrap();
        // the GC ran; the row was still there
        assert_eq!(crate::datasets::gc(app).unwrap(), vec![d.clone()]);
        (w1, d)
    });
    let again = restart(app);
    assert_eq!(state(&again, &w1), None);
    assert!(!dataset_exists(&again, &d));
}

#[test]
fn an_orphan_directory_is_removed_only_once_old() {
    let (app, (root, young, old)) = before_restart("st-orphan", |app| {
        bound(app);
        let root = app.settings.data_dir.join("workspaces");
        let (young, old) = (unknown_id("w"), "w_yyyyyyyyyyyyyyyy".to_string());
        for w in [&young, &old] {
            std::fs::create_dir_all(root.join(w)).unwrap();
            std::fs::write(root.join(w).join("workspace.db"), "").unwrap();
        }
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::open(root.join(&old))
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        (root, young, old)
    });
    let again = restart(app);
    assert!(root.join(&young).exists(), "a create may still be writing its row");
    assert!(!root.join(&old).exists());
    drop(again);
}

#[test]
fn the_dataset_gc_spares_a_dataset_pinned_by_a_call_in_flight() {
    let app = open("st-pins");
    let (w1, _) = doomed(&app);
    let call = crate::pins::CallPins::new(app.pins.clone());
    let fresh = {
        let _in_call = crate::pins::enter(call.clone());
        let d = series(&app, &[]);
        app.pin(&d);
        d
    };
    app.workspace_delete(&w1, Some(&w1), "user").unwrap();
    assert!(dataset_exists(&app, &fresh), "pinned while its call runs");
    drop(call);
    assert_eq!(crate::datasets::gc(&app).unwrap(), vec![fresh.clone()]);
    assert!(!dataset_exists(&app, &fresh));
}

#[test]
fn a_promote_retried_copies_once() {
    let app = open("st-promote");
    let w1 = bound(&app);
    let charts = crate::workspaces::charts_id(&app).unwrap();
    let d = series(&app, &[]);
    let p = panel(&app, &charts, "worth keeping?", &[&d]);
    let (_, a) = app.workspace_promote(Some(AGENT), &p, Some(&w1), "claude").unwrap();
    let (_, b) = app.workspace_promote(Some(AGENT), &p, Some(&w1), "claude").unwrap();
    assert_eq!(a, b);
    assert_eq!(rows(&app, "panels", &w1), 1);
    // into a new investigation: the retry finds the one the first made
    let q = panel(&app, &charts, "another?", &[&d]);
    let (out, c) = app.workspace_promote(Some(AGENT), &q, None, "claude").unwrap();
    let made = s(&out["workspace"]["id"]);
    let (again, c2) = app.workspace_promote(Some(AGENT), &q, None, "claude").unwrap();
    assert_eq!((s(&again["workspace"]["id"]), c2), (made.clone(), c));
    let investigations = app
        .workspace_list(None, true, None)
        .unwrap()
        .1
        .iter()
        .filter(|w| w.kind == "investigation")
        .count();
    assert_eq!(investigations, 2, "{}", json!(made));
    assert_eq!(bound(&app), made);
}
