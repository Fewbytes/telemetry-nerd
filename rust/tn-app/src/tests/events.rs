//! The event log (was tests/unit/test_event_log.py and the event half of
//! test_workspace_isolation.py): classify, append, since/tail per workspace (each workspace's
//! file has its own log and seqs), the channel cursors per (consumer, workspace) (peek / ack /
//! seed_consumer), fan-out after COMMIT only.

use serde_json::{Value, json};

use super::kit::*;
use crate::App;
use crate::events::{Event, classify};

fn append(app: &App, wid: &str, actor: &str, kind: &str, obj: Option<&str>, payload: Value) -> Event {
    app.ws_tx(wid, |tx| app.log.append(tx, actor, kind, obj, payload))
        .unwrap()
}

/// A fresh App and two workspaces.
fn two(name: &str) -> (std::sync::Arc<App>, String, String) {
    let app = open(name);
    let w1 = bound(&app);
    let w2 = new_workspace(&app, "two");
    (app, w1, w2)
}

fn user(app: &App, wid: &str, kind: &str) -> Event {
    append(app, wid, "user", kind, None, json!({}))
}

/// The seqs `wid`'s own bookkeeping events take (its creation).
fn base(app: &App, wid: &str) -> i64 {
    app.ws(wid, |con| app.log.last_seq(con)).unwrap()
}

fn seqs(evs: &[Event]) -> Vec<i64> {
    evs.iter().map(|e| e.seq).collect()
}

fn peek(app: &App, wid: &str, consumer: &str) -> (Vec<i64>, Vec<i64>, i64) {
    let (i, a, up) = app.ws(wid, |con| app.log.peek(con, wid, consumer)).unwrap();
    (seqs(&i), seqs(&a), up)
}

fn ack(app: &App, wid: &str, consumer: &str, up_to: i64) {
    app.ws_tx_bookkeeping(wid, |tx| app.log.ack(tx, consumer, up_to))
        .unwrap()
}

fn cursor(app: &App, wid: &str, consumer: &str) -> i64 {
    app.ws(wid, |con| app.log.cursor(con, consumer)).unwrap()
}

/// `claim`: peek, then ack what was delivered.
fn claim(app: &App, wid: &str, consumer: &str) -> (Vec<i64>, Vec<i64>) {
    let (i, a, up) = peek(app, wid, consumer);
    if !i.is_empty() {
        ack(app, wid, consumer, up);
    }
    (i, a)
}

#[test]
fn classify_reads_actor_and_kind() {
    let none = json!({});
    assert_eq!(classify("user", "thread.message", &none), "intentional");
    assert_eq!(classify("user", "panel.created", &none), "ambient");
    assert_eq!(classify("claude", "thread.message", &none), "internal");
    assert_eq!(classify("user", "render.budget_exceeded", &none), "internal");
    assert_eq!(classify("system", "annotation.created", &none), "internal");
    assert_eq!(classify("user", "workspace.deleted", &none), "ambient");
    assert_eq!(classify("user", "workspace.closed", &none), "ambient");
    assert_eq!(classify("claude", "workspace.bound", &none), "internal");
}

#[test]
fn a_user_highlight_is_intentional_only_with_a_note() {
    assert_eq!(
        classify("user", "object.highlighted", &json!({"note": "why?"})),
        "intentional"
    );
    assert_eq!(
        classify("user", "object.highlighted", &json!({"note": null})),
        "ambient"
    );
    assert_eq!(
        classify("user", "object.highlighted", &json!({"note": "  "})),
        "ambient"
    );
    assert_eq!(classify("user", "object.highlighted", &json!({})), "ambient");
    assert_eq!(
        classify("claude", "object.highlighted", &json!({"note": "x"})),
        "internal"
    );
    assert_eq!(classify("user", "object.unhighlighted", &json!({})), "internal");
}

#[test]
fn append_assigns_increasing_seqs_that_persist() {
    let (app, w1, _) = two("ev-append");
    let b = base(&app, &w1);
    let e1 = append(
        &app,
        &w1,
        "claude",
        "panel.created",
        Some("p1"),
        json!({"question": "q?"}),
    );
    let e2 = append(&app, &w1, "user", "thread.message", Some("t1"), json!({"text": "why?"}));
    assert_eq!((e1.seq, e2.seq), (b + 1, b + 2));
    assert_eq!(e2.klass, "intentional");
    assert_eq!(
        e1.to_json(),
        json!({
            "seq": b + 1, "ts_ms": NOW, "actor": "claude", "type": "panel.created", "object_id": "p1",
            "klass": "internal", "payload": {"question": "q?"}, "workspace_id": w1,
        })
    );
    // what is stored reads back the same, on another connection to the workspace's file
    let file = app.workspace_file(&w1);
    let w = w1.clone();
    let stored = std::thread::spawn(move || {
        let con = rusqlite::Connection::open(file).unwrap();
        crate::events::EventLog::new(crate::clock::Clock::frozen(NOW))
            .since(&con, &w, b, 10)
            .unwrap()
    })
    .join()
    .unwrap();
    assert_eq!(stored, vec![e1, e2]);
}

#[test]
fn each_workspace_has_its_own_log_and_seqs() {
    let (app, w1, w2) = two("ev-since");
    let (b1, b2) = (base(&app, &w1), base(&app, &w2));
    for i in 0..5 {
        append(&app, &w1, "system", "x", None, json!({"i": i}));
    }
    let e = append(&app, &w2, "system", "x", None, json!({}));
    assert_eq!(e.seq, b2 + 1, "w2's seqs do not count w1's events");
    app.ws(&w1, |con| {
        assert_eq!(seqs(&app.log.since(con, &w1, b1 + 3, 100)?), [b1 + 4, b1 + 5]);
        assert_eq!(seqs(&app.log.since(con, &w1, b1, 2)?), [b1 + 1, b1 + 2]);
        assert_eq!(app.log.last_seq(con)?, b1 + 5);
        Ok(())
    })
    .unwrap();
    let tail: Vec<Value> = app
        .ws(&w1, |con| app.log.tail(con, &w1, 2))
        .unwrap()
        .iter()
        .map(|e| e.payload["i"].clone())
        .collect();
    assert_eq!(tail, [json!(3), json!(4)]);
    let msgs = |w: &str, m: &str| {
        append(
            &app,
            w,
            "user",
            "thread.message",
            None,
            json!({"thread": "t", "text": "a", "message": m}),
        )
    };
    let m1 = msgs(&w1, "m1");
    msgs(&w2, "m2");
    assert_eq!(
        app.ws(&w1, |con| app.log.message_seqs(con)).unwrap(),
        [("m1".to_string(), m1.seq)]
    );
}

#[test]
fn peek_waits_for_intentional_then_returns_it_with_the_ambient_before_it() {
    let (app, w, _) = two("ev-peek");
    let c = "claude-peek";
    ack(&app, &w, c, base(&app, &w));
    let b = base(&app, &w);
    user(&app, &w, "panel.created"); // ambient
    append(&app, &w, "claude", "panel.created", None, json!({})); // internal
    assert_eq!(
        peek(&app, &w, c),
        (vec![], vec![], b),
        "no intentional event: nothing pending"
    );
    user(&app, &w, "thread.message");
    assert_eq!(cursor(&app, &w, c), b);
    assert_eq!(peek(&app, &w, c), (vec![b + 3], vec![b + 1], b + 3));
    assert_eq!(peek(&app, &w, c).2, b + 3, "unacked: the same batch again");
    ack(&app, &w, c, b + 3);
    assert_eq!(cursor(&app, &w, c), b + 3);
    assert_eq!(peek(&app, &w, c), (vec![], vec![], b + 3));
}

#[test]
fn cursors_are_per_consumer_and_workspace_and_ack_never_moves_back() {
    let (app, w1, w2) = two("ev-cursors");
    let b = base(&app, &w1);
    user(&app, &w1, "thread.message");
    user(&app, &w1, "thread.message");
    assert_eq!(claim(&app, &w1, "a").0.len(), 2);
    assert_eq!(claim(&app, &w1, "b").0.len(), 2, "b has its own cursor");
    ack(&app, &w1, "c", b + 2);
    ack(&app, &w1, "c", b + 1); // a stale ack
    assert_eq!(cursor(&app, &w1, "c"), b + 2);
    assert_eq!(cursor(&app, &w2, "c"), 0, "another workspace's cursor is its own");
}

#[test]
fn trailing_ambient_stays_pending_for_the_next_intentional_event() {
    // spec section 7.2 / dql
    let (app, w, _) = two("ev-trailing");
    let c = "claude-t";
    ack(&app, &w, c, base(&app, &w));
    let b = base(&app, &w);
    user(&app, &w, "thread.message"); // b+1 intentional
    user(&app, &w, "panel.created"); // b+2 ambient, trailing
    assert_eq!(peek(&app, &w, c), (vec![b + 1], vec![], b + 1), "up_to stops before it");
    ack(&app, &w, c, b + 1);
    assert_eq!(
        peek(&app, &w, c),
        (vec![], vec![], b + 1),
        "still pending, not consumed"
    );
    user(&app, &w, "thread.message"); // b+3
    assert_eq!(claim(&app, &w, c), (vec![b + 3], vec![b + 2]));
    assert_eq!(cursor(&app, &w, c), b + 3);
}

#[test]
fn seed_consumer_starts_a_new_session_where_its_kind_left_off() {
    // first-seen per-session consumers start at the kind's max cursor (dtk): no backlog flood
    let (app, w, _) = two("ev-seed");
    let b = base(&app, &w);
    let seed = |c: &str, kind: &str| {
        app.ws_tx_bookkeeping(&w, |tx| app.log.seed_consumer(tx, c, kind))
            .unwrap()
    };
    user(&app, &w, "thread.message"); // b+1
    claim(&app, &w, "claude"); // the legacy consumer: cursor b+1
    user(&app, &w, "thread.message"); // b+2
    seed("claude-s1", "claude");
    assert_eq!(cursor(&app, &w, "claude-s1"), b + 1);
    assert_eq!(claim(&app, &w, "claude-s1").0, [b + 2]);
    assert_eq!(cursor(&app, &w, "claude"), b + 1, "the legacy row is untouched");
    // idempotent: an existing row never regresses
    seed("claude-s1", "claude");
    assert_eq!(cursor(&app, &w, "claude-s1"), b + 2);
    // the max across the kind's peers, not just the legacy row
    user(&app, &w, "thread.message"); // b+3
    claim(&app, &w, "claude-s2");
    seed("claude-s3", "claude");
    assert_eq!(cursor(&app, &w, "claude-s3"), b + 3);
    // another kind's cursors do not count
    seed("other-s1", "other");
    assert_eq!(cursor(&app, &w, "other-s1"), 0);
}

#[test]
fn fan_out_happens_after_commit_only_and_carries_the_workspace() {
    let (app, _, w2) = two("ev-fanout");
    let mut rx = app.log.subscribe();
    append(&app, &w2, "user", "focus.changed", None, json!({}));
    app.ws_tx(&w2, |tx| {
        app.log.append(tx, "user", "focus.changed", None, json!({}))?;
        app.log.append(tx, "user", "panel.created", None, json!({}))?;
        assert!(rx.try_recv().is_ok(), "the first, committed event");
        assert!(rx.try_recv().is_err(), "nothing of this transaction before COMMIT");
        Ok(())
    })
    .unwrap();
    let got: Vec<Value> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|e| e["workspace_id"] == json!(w2)));
    assert_eq!(got[1]["klass"], json!("ambient"));
    // a rolled-back transaction fans nothing out and stores nothing
    let last = base(&app, &w2);
    let r: crate::Result<()> = app.ws_tx(&w2, |tx| {
        app.log.append(tx, "user", "focus.changed", None, json!({}))?;
        Err(crate::AppError::invalid("no"))
    });
    assert!(r.is_err());
    assert!(rx.try_recv().is_err());
    assert_eq!(base(&app, &w2), last);
    // the global log's events carry no workspace
    app.global_tx(|tx| {
        app.log
            .append(tx, "system", "source.connected", None, json!({}))
            .map(|_| ())
    })
    .unwrap();
    assert_eq!(rx.try_recv().unwrap()["workspace_id"], Value::Null);
}
