//! The event log (was tests/unit/test_event_log.py and the event half of
//! test_workspace_isolation.py): classify, append, since/tail per workspace (each workspace's
//! file has its own log and seqs), delivery (design section 9: a message goes to the agents
//! bound to its workspace when it was sent, each once, else to the pool; context cursors per
//! (agent, workspace)), fan-out after COMMIT only.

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

/// `consumer`'s batch in `wid` (it is bound there; nobody is online, so every message is the
/// pool's): (intentional, ambient, up_to).
fn peek(app: &App, wid: &str, consumer: &str) -> (Vec<i64>, Vec<i64>, i64) {
    let p = app
        .ws(wid, |con| app.log.pending(con, wid, consumer, true, true, &[], &[]))
        .unwrap();
    (seqs(&p.intentional), seqs(&p.ambient), p.up_to)
}

fn cursor(app: &App, wid: &str, consumer: &str) -> i64 {
    app.ws(wid, |con| app.log.cursor(con, consumer)).unwrap()
}

/// Take `consumer`'s batch in `wid`.
fn claim(app: &App, wid: &str, consumer: &str) -> (Vec<i64>, Vec<i64>) {
    let p = app
        .ws(wid, |con| app.log.pending(con, wid, consumer, true, true, &[], &[]))
        .unwrap();
    if !p.intentional.is_empty() {
        app.ws_tx_bookkeeping(wid, |tx| app.log.take(tx, consumer, true, &p.own, &p.pool, p.up_to))
            .unwrap();
    }
    (seqs(&p.intentional), seqs(&p.ambient))
}

fn bind(app: &App, agent: &str, wid: &str) {
    crate::workspaces::bind(app, agent, wid).unwrap();
}

/// `agent`'s session connects a bridge (it is online until [`offline`]).
fn online(app: &App, agent: &str) -> u64 {
    app.presence.connect(agent, "hook")
}

fn offline(app: &App, conn: u64) {
    app.dropped(conn);
    app.presence.disconnect(conn);
}

fn msg(app: &App, wid: &str) -> i64 {
    user(app, wid, "thread.message").seq
}

/// What `app.claim(consumer)` delivered: `(wid, seq)`, oldest workspace first.
fn claimed(app: &App, consumer: &str) -> Vec<(String, i64)> {
    let out = app.claim(consumer).unwrap();
    out["seqs"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|s| {
                    let (w, n) = s.as_str().unwrap().split_once(':').unwrap();
                    (w.to_string(), n.parse().unwrap())
                })
                .collect()
        })
        .unwrap_or_default()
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
    bind(&app, c, &w); // its context starts at the head
    let b = base(&app, &w);
    assert_eq!(cursor(&app, &w, c), b);
    user(&app, &w, "panel.created"); // ambient
    append(&app, &w, "claude", "panel.created", None, json!({})); // internal
    assert_eq!(
        peek(&app, &w, c),
        (vec![], vec![], b),
        "no intentional event: nothing pending"
    );
    user(&app, &w, "thread.message");
    assert_eq!(peek(&app, &w, c), (vec![b + 3], vec![b + 1], b + 3));
    assert_eq!(peek(&app, &w, c).2, b + 3, "untaken: the same batch again");
    claim(&app, &w, c);
    assert_eq!(cursor(&app, &w, c), b + 3);
    assert_eq!(peek(&app, &w, c), (vec![], vec![], b + 3));
}

#[test]
fn trailing_ambient_stays_pending_for_the_next_intentional_event() {
    // spec section 7.2 / dql
    let (app, w, _) = two("ev-trailing");
    let c = "claude-t";
    bind(&app, c, &w);
    let b = base(&app, &w);
    user(&app, &w, "thread.message"); // b+1 intentional
    user(&app, &w, "panel.created"); // b+2 ambient, trailing
    assert_eq!(peek(&app, &w, c), (vec![b + 1], vec![], b + 1), "up_to stops before it");
    claim(&app, &w, c);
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
fn a_message_goes_to_every_agent_bound_when_it_was_sent_each_once() {
    // the old seed_consumer bug (ukbj.23): the second session to claim got nothing
    let (app, w1, w2) = two("ev-every");
    for a in [super::kit::AGENT, "claude-s1", "claude-s2", "claude-s3"] {
        online(&app, a);
    }
    bind(&app, super::kit::AGENT, &w1); // w2 is new: AGENT was bound to it
    bind(&app, "claude-s1", &w2);
    bind(&app, "claude-s2", &w2);
    let m = msg(&app, &w2);
    assert_eq!(claimed(&app, "claude-s1"), [(w2.clone(), m)]);
    assert_eq!(
        claimed(&app, "claude-s2"),
        [(w2.clone(), m)],
        "the second session gets it too"
    );
    assert_eq!(claimed(&app, "claude-s1"), [], "once each");
    // a session bound after a message was sent does not get it; one sent after, it does
    let early = msg(&app, &w2);
    bind(&app, "claude-s3", &w2);
    let late = msg(&app, &w2);
    assert_eq!(claimed(&app, "claude-s3"), [(w2.clone(), late)]);
    assert_eq!(claimed(&app, "claude-s1"), [(w2.clone(), early), (w2.clone(), late)]);
    // nobody gets a workspace's messages while others are bound to it and it is not: w1 is
    // AGENT's (the kit's agent), w2 the sessions'
    let other = msg(&app, &w1);
    assert_eq!(claimed(&app, "claude-s1"), []);
    assert_eq!(claimed(&app, "claude-free"), [], "an unbound session neither");
    assert_eq!(claimed(&app, super::kit::AGENT), [(w1.clone(), other)]);
}

#[test]
fn an_unowned_workspace_message_goes_to_whoever_claims_it_first() {
    let (app, w1, w2) = two("ev-pool");
    for a in [super::kit::AGENT, "claude-a", "claude-b", "mcp-x", "local"] {
        online(&app, a);
    }
    bind(&app, super::kit::AGENT, &w1); // w2 is new: AGENT was bound to it
    let m = msg(&app, &w2); // nobody is bound to w2: the pool's
    assert_eq!(claimed(&app, "claude-a"), [(w2.clone(), m)]);
    assert_eq!(claimed(&app, "claude-b"), [], "exactly one");
    // a session binding to it takes what is waiting there
    let n = msg(&app, &w2);
    bind(&app, "claude-b", &w2);
    assert_eq!(claimed(&app, "claude-a"), [], "bound to by another now");
    assert_eq!(claimed(&app, "claude-b"), [(w2.clone(), n)]);
    // unnamed MCP sessions and stdio never own a workspace: they cannot claim
    let w3 = super::kit::new_workspace(&app, "three");
    bind(&app, super::kit::AGENT, &w1);
    bind(&app, "mcp-x", &w3);
    bind(&app, "local", &w3);
    let p = msg(&app, &w3);
    assert_eq!(claimed(&app, "claude-a"), [(w3.clone(), p)]);
}

#[test]
fn a_message_whose_recipients_all_left_is_the_pools() {
    let (app, w1, w2) = two("ev-fallback");
    for a in [super::kit::AGENT, "claude-s1", "claude-s2", "claude-s3"] {
        online(&app, a);
    }
    bind(&app, super::kit::AGENT, &w1); // w2 is new: AGENT was bound to it
    bind(&app, "claude-s1", &w2);
    bind(&app, "claude-s2", &w2);
    let m = msg(&app, &w2);
    assert_eq!(claimed(&app, "claude-s1"), [(w2.clone(), m)]);
    let n = msg(&app, &w2);
    bind(&app, "claude-s1", &w1); // s1 leaves without n: s2 still is to get it
    bind(&app, "claude-s2", &w1); // s2 leaves without m or n: n reached nobody, m did
    super::kit::new_workspace(&app, "three"); // AGENT goes there: w1 is the sessions' now
    assert_eq!(claimed(&app, "claude-free"), [(w2.clone(), n)], "the pool's: n only");
    assert_eq!(claimed(&app, "claude-s1"), []);
    // coming back, an agent gets what it was sent while there, unless the pool's went first
    let o = msg(&app, &w2); // the pool's (nobody bound)
    bind(&app, "claude-s3", &w2);
    let q = msg(&app, &w2);
    bind(&app, "claude-s3", &w1);
    bind(&app, "claude-s3", &w2);
    assert_eq!(claimed(&app, "claude-s3"), [(w2.clone(), o), (w2.clone(), q)]);
}

#[test]
fn a_session_that_ended_holds_no_message_back() {
    // ukbj.26: restart Claude Code, then type in the UI before the new session's first MCP call
    let (app, w1, w2) = two("ev-ended");
    let a = online(&app, super::kit::AGENT);
    bind(&app, super::kit::AGENT, &w1);
    let old = online(&app, "claude-old");
    bind(&app, "claude-old", &w2);
    let m = msg(&app, &w2); // for the old session
    offline(&app, old); // it ends without it
    let n = msg(&app, &w2); // sent while nobody online is bound to w2: the pool's
    let new = online(&app, "claude-new"); // the new session: online, not bound anywhere yet
    assert_eq!(
        claimed(&app, "claude-new"),
        [(w2.clone(), m), (w2.clone(), n)],
        "the new session's first prompt gets both"
    );
    assert_eq!(
        claimed(&app, "claude-old"),
        [],
        "taken: the old one, back, gets nothing again"
    );
    // a session that comes back before anyone took its message gets it, and only it
    let back = online(&app, "claude-old");
    let p = msg(&app, &w2);
    offline(&app, back);
    let back = online(&app, "claude-old");
    bind(&app, "claude-new", &w1);
    assert_eq!(
        claimed(&app, "claude-new"),
        [],
        "w2 is the old session's again: it is online"
    );
    assert_eq!(claimed(&app, "claude-old"), [(w2.clone(), p)]);
    // nobody online at all (a daemon restart, before the bridges reconnect): nothing is lost
    for c in [a, new, back] {
        offline(&app, c);
    }
    let q = msg(&app, &w1);
    assert_eq!(claimed(&app, super::kit::AGENT), [(w1.clone(), q)]);
}

#[test]
fn the_delivery_state_is_per_message_and_delivered_once_one_session_has_it() {
    let (app, w1, w2) = two("ev-state");
    online(&app, super::kit::AGENT);
    online(&app, "claude-s1");
    let s2 = online(&app, "claude-s2");
    bind(&app, super::kit::AGENT, &w1); // w2 is new: AGENT was bound to it
    bind(&app, "claude-s1", &w2);
    bind(&app, "claude-s2", &w2);
    let m = msg(&app, &w2);
    let frame = |a: &App| a.presence_frame("claude", Some(&w2)).unwrap();
    assert_eq!(frame(&app)["delivered_up_to"], 0);
    assert_eq!(frame(&app)["bound"], json!(["claude-s1", "claude-s2"]));
    claimed(&app, "claude-s2");
    let n = msg(&app, &w2);
    let f = frame(&app);
    assert_eq!(
        (f["delivered_up_to"].clone(), f["undelivered"].clone()),
        (json!(m), json!([]))
    );
    claimed(&app, "claude-s1");
    assert_eq!(frame(&app)["delivered_up_to"], json!(n));
    // a session that ended is not among those a workspace's messages go to
    offline(&app, s2);
    assert_eq!(frame(&app)["bound"], json!(["claude-s1"]));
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
