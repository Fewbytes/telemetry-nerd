//! The event log (was tests/unit/test_event_log.py and the event half of
//! test_workspace_isolation.py): classify, append, since/tail per workspace, the global channel
//! cursor (peek / ack / seed_consumer), fan-out after COMMIT only.

use serde_json::{Value, json};

use super::kit::*;
use crate::App;
use crate::events::{Event, classify};

fn append(app: &App, wid: &str, actor: &str, kind: &str, obj: Option<&str>, payload: Value) -> Event {
    app.tx(|tx| app.log.append(tx, wid, actor, kind, obj, payload)).unwrap()
}

fn user(app: &App, kind: &str) -> Event {
    append(app, "w1", "user", kind, None, json!({}))
}

/// The seqs a fresh data dir's own bookkeeping events take (the first workspace's opening).
fn base(app: &App) -> i64 {
    app.with(|con| app.log.last_seq(con)).unwrap()
}

fn seqs(evs: &[Event]) -> Vec<i64> {
    evs.iter().map(|e| e.seq).collect()
}

fn peek(app: &App, consumer: &str) -> (Vec<i64>, Vec<i64>, i64) {
    let (i, a, up) = app.with(|con| app.log.peek(con, consumer)).unwrap();
    (seqs(&i), seqs(&a), up)
}

fn ack(app: &App, consumer: &str, up_to: i64) {
    app.with(|con| app.log.ack(con, consumer, up_to)).unwrap()
}

fn cursor(app: &App, consumer: &str) -> i64 {
    app.with(|con| app.log.cursor(con, consumer)).unwrap()
}

/// `claim`: peek, then ack what was delivered.
fn claim(app: &App, consumer: &str) -> (Vec<i64>, Vec<i64>) {
    let (i, a, up) = peek(app, consumer);
    if !i.is_empty() {
        ack(app, consumer, up);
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
    let app = open("ev-append");
    let b = base(&app);
    let e1 = append(
        &app,
        "w1",
        "claude",
        "panel.created",
        Some("p1"),
        json!({"question": "q?"}),
    );
    let e2 = append(
        &app,
        "w1",
        "user",
        "thread.message",
        Some("t1"),
        json!({"text": "why?"}),
    );
    assert_eq!((e1.seq, e2.seq), (b + 1, b + 2));
    assert_eq!(e2.klass, "intentional");
    assert_eq!(
        e1.to_json(),
        json!({
            "seq": b + 1, "ts_ms": NOW, "actor": "claude", "type": "panel.created", "object_id": "p1",
            "klass": "internal", "payload": {"question": "q?"}, "workspace": "w1",
        })
    );
    // what is stored reads back the same, on another connection
    let dir = app.settings.data_dir.clone();
    let stored = std::thread::spawn(move || {
        let con = rusqlite::Connection::open(dir.join("workspace.db")).unwrap();
        crate::events::EventLog::new(crate::clock::Clock::frozen(NOW))
            .since(&con, "w1", b, 10)
            .unwrap()
    })
    .join()
    .unwrap();
    assert_eq!(stored, vec![e1, e2]);
}

#[test]
fn since_filters_by_seq_and_workspace_and_limits() {
    let app = open("ev-since");
    let b = base(&app);
    for i in 0..5 {
        append(&app, "w1", "system", "x", None, json!({"i": i}));
    }
    append(&app, "w2", "system", "x", None, json!({}));
    app.with(|con| {
        assert_eq!(seqs(&app.log.since(con, "w1", b + 3, 100)?), [b + 4, b + 5]);
        assert_eq!(seqs(&app.log.since(con, "w1", b, 2)?), [b + 1, b + 2]);
        assert_eq!(seqs(&app.log.since(con, "w2", 0, 100)?), [b + 6]);
        assert_eq!(app.log.last_seq(con)?, b + 6, "last_seq is global");
        Ok(())
    })
    .unwrap();
}

#[test]
fn tail_returns_the_last_events_of_the_workspace_in_order() {
    let app = open("ev-tail");
    let b = base(&app);
    for i in 0..3 {
        append(&app, "w1", "user", "focus.changed", None, json!({"i": i}));
    }
    append(&app, "w2", "user", "focus.changed", None, json!({"i": 99}));
    app.with(|con| {
        let i = |evs: Vec<Event>| evs.iter().map(|e| e.payload["i"].clone()).collect::<Vec<_>>();
        assert_eq!(i(app.log.tail(con, "w2", 5)?), [json!(99)]);
        assert_eq!(i(app.log.tail(con, "w1", 2)?), [json!(1), json!(2)]);
        let all: Vec<i64> = seqs(&app.log.tail(con, "w1", 10)?);
        assert_eq!(&all[all.len() - 3..], [b + 1, b + 2, b + 3]);
        Ok(())
    })
    .unwrap();
}

#[test]
fn message_seqs_are_scoped() {
    let app = open("ev-msgs");
    let b = base(&app);
    append(
        &app,
        "w1",
        "user",
        "thread.message",
        None,
        json!({"thread": "t1", "text": "a", "message": "m1"}),
    );
    append(
        &app,
        "w2",
        "user",
        "thread.message",
        None,
        json!({"thread": "t2", "text": "b", "message": "m2"}),
    );
    app.with(|con| {
        assert_eq!(app.log.message_seqs(con, "w2")?, [("m2".to_string(), b + 2)]);
        assert_eq!(app.log.message_seqs(con, "w1")?, [("m1".to_string(), b + 1)]);
        Ok(())
    })
    .unwrap();
}

#[test]
fn peek_waits_for_intentional_then_returns_it_with_the_ambient_before_it() {
    let app = open("ev-peek");
    let c = "claude-peek";
    ack(&app, c, base(&app));
    let b = base(&app);
    user(&app, "panel.created"); // ambient
    append(&app, "w1", "claude", "panel.created", None, json!({})); // internal
    assert_eq!(
        peek(&app, c),
        (vec![], vec![], b),
        "no intentional event: nothing pending"
    );
    user(&app, "thread.message");
    assert_eq!(cursor(&app, c), b);
    assert_eq!(peek(&app, c), (vec![b + 3], vec![b + 1], b + 3));
    assert_eq!(peek(&app, c).2, b + 3, "unacked: the same batch again");
    ack(&app, c, b + 3);
    assert_eq!(cursor(&app, c), b + 3);
    assert_eq!(peek(&app, c), (vec![], vec![], b + 3));
}

#[test]
fn cursors_are_per_consumer_and_ack_never_moves_back() {
    let app = open("ev-cursors");
    let b = base(&app);
    user(&app, "thread.message");
    user(&app, "thread.message");
    assert_eq!(claim(&app, "a").0.len(), 2);
    assert_eq!(claim(&app, "b").0.len(), 2, "b has its own cursor");
    ack(&app, "c", b + 2);
    ack(&app, "c", b + 1); // a stale ack
    assert_eq!(cursor(&app, "c"), b + 2);
}

#[test]
fn trailing_ambient_stays_pending_for_the_next_intentional_event() {
    // spec section 7.2 / dql
    let app = open("ev-trailing");
    let c = "claude-t";
    ack(&app, c, base(&app));
    let b = base(&app);
    user(&app, "thread.message"); // b+1 intentional
    user(&app, "panel.created"); // b+2 ambient, trailing
    assert_eq!(peek(&app, c), (vec![b + 1], vec![], b + 1), "up_to stops before it");
    ack(&app, c, b + 1);
    assert_eq!(peek(&app, c), (vec![], vec![], b + 1), "still pending, not consumed");
    user(&app, "thread.message"); // b+3
    assert_eq!(claim(&app, c), (vec![b + 3], vec![b + 2]));
    assert_eq!(cursor(&app, c), b + 3);
}

#[test]
fn the_channel_is_global_across_workspaces() {
    let app = open("ev-global");
    let c = "claude-g";
    ack(&app, c, base(&app));
    let b = base(&app);
    append(
        &app,
        "w1",
        "user",
        "thread.message",
        None,
        json!({"thread": "t1", "text": "a", "message": "m1"}),
    );
    append(
        &app,
        "w2",
        "user",
        "thread.message",
        None,
        json!({"thread": "t2", "text": "b", "message": "m2"}),
    );
    let (i, _, _) = app.with(|con| app.log.peek(con, c)).unwrap();
    assert_eq!(i.iter().map(|e| e.workspace.as_str()).collect::<Vec<_>>(), ["w1", "w2"]);
    assert_eq!(seqs(&i), [b + 1, b + 2]);
}

#[test]
fn seed_consumer_starts_a_new_session_where_its_kind_left_off() {
    // first-seen per-session consumers start at the kind's max cursor (dtk): no backlog flood
    let app = open("ev-seed");
    let b = base(&app);
    user(&app, "thread.message"); // b+1
    claim(&app, "claude"); // the legacy consumer: cursor b+1
    user(&app, "thread.message"); // b+2
    app.with(|con| app.log.seed_consumer(con, "claude-s1", "claude"))
        .unwrap();
    assert_eq!(cursor(&app, "claude-s1"), b + 1);
    assert_eq!(claim(&app, "claude-s1").0, [b + 2]);
    assert_eq!(cursor(&app, "claude"), b + 1, "the legacy row is untouched");
    // idempotent: an existing row never regresses
    app.with(|con| app.log.seed_consumer(con, "claude-s1", "claude"))
        .unwrap();
    assert_eq!(cursor(&app, "claude-s1"), b + 2);
    // the max across the kind's peers, not just the legacy row
    user(&app, "thread.message"); // b+3
    claim(&app, "claude-s2");
    app.with(|con| app.log.seed_consumer(con, "claude-s3", "claude"))
        .unwrap();
    assert_eq!(cursor(&app, "claude-s3"), b + 3);
    // another kind's cursors do not count
    app.with(|con| app.log.seed_consumer(con, "other-s1", "other")).unwrap();
    assert_eq!(cursor(&app, "other-s1"), 0);
}

#[test]
fn fan_out_happens_after_commit_only_and_carries_the_workspace() {
    let app = open("ev-fanout");
    let mut rx = app.log.subscribe();
    append(&app, "w2", "user", "focus.changed", None, json!({}));
    app.tx(|tx| {
        app.log.append(tx, "w2", "user", "focus.changed", None, json!({}))?;
        app.log.append(tx, "w2", "user", "panel.created", None, json!({}))?;
        assert!(rx.try_recv().is_ok(), "the first, committed event");
        assert!(rx.try_recv().is_err(), "nothing of this transaction before COMMIT");
        Ok(())
    })
    .unwrap();
    let got: Vec<Value> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|e| e["workspace"] == json!("w2")));
    assert_eq!(got[1]["klass"], json!("ambient"));
    // a rolled-back transaction fans nothing out and stores nothing
    let last = base(&app);
    let r: crate::Result<()> = app.tx(|tx| {
        app.log.append(tx, "w2", "user", "focus.changed", None, json!({}))?;
        Err(crate::AppError::invalid("no"))
    });
    assert!(r.is_err());
    assert!(rx.try_recv().is_err());
    assert_eq!(base(&app), last);
}
