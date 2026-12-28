//! The text of a pending-events delivery (card ecef; the Python test_channel_format.py dropped in
//! 69ix.27.4): `describe_event` lines, the meta, the ambient digest and the `[wN]` prefix of
//! lines from another workspace than the batch's current one.

use serde_json::{Value, json};
use tn_app::describe::{describe_event, format_channel};
use tn_app::events::Event;

fn event(seq: i64, kind: &str, object_id: &str, payload: Value, klass: &str, workspace: &str) -> Event {
    Event {
        seq,
        ts_ms: 1_000 + seq,
        actor: "user".into(),
        kind: kind.into(),
        object_id: Some(object_id.into()),
        klass: klass.into(),
        payload,
        workspace: workspace.into(),
    }
}

fn ev(seq: i64, kind: &str, object_id: &str, payload: Value) -> Event {
    event(seq, kind, object_id, payload, "intentional", "w1")
}

fn ambient(seq: i64, kind: &str, object_id: &str, payload: Value) -> Event {
    event(seq, kind, object_id, payload, "ambient", "w1")
}

#[test]
fn thread_message_with_selection() {
    let e = ev(
        3,
        "thread.message",
        "t1",
        json!({"thread": "t1", "text": "why the dip?", "anchor": "p3",
               "selection": {"start_ms": 0, "end_ms": 300_000}}),
    );
    assert_eq!(
        describe_event(&e),
        "user asked in t1 about p3 [1970-01-01T00:00:00Z–1970-01-01T00:05:00Z]: \"why the dip?\""
    );
}

#[test]
fn verdict_and_status() {
    let v = ev(
        4,
        "finding.verdict",
        "f2",
        json!({"verdict": "rejected", "comment": "wrong window", "claim": "p99 doubled"}),
    );
    assert_eq!(describe_event(&v), "user rejected f2 (\"p99 doubled\"): wrong window");
    let s = ev(
        5,
        "hypothesis.status_changed",
        "h1",
        json!({"from": "proposed", "to": "refuted", "note": null}),
    );
    assert_eq!(describe_event(&s), "user set h1 proposed → refuted");
}

#[test]
fn hypothesis_hidden_carries_its_reason() {
    let hid = ev(
        6,
        "hypothesis.hidden",
        "h3",
        json!({"hidden": true, "reason": "duplicate of h1"}),
    );
    assert_eq!(describe_event(&hid), "user hid h3: duplicate of h1");
    let unhid = ev(7, "hypothesis.hidden", "h3", json!({"hidden": false}));
    assert_eq!(describe_event(&unhid), "user unhid h3");
}

/// A panel id: only a well-formed one is read as the message's panel.
const P3: &str = "p_00000000000000p3";

#[test]
fn meta_and_ambient_digest() {
    let (content, meta) = format_channel(
        &[ev(
            7,
            "thread.message",
            "t9",
            json!({"thread": "t9", "text": "look here", "anchor": P3, "selection": null}),
        )],
        &[
            ambient(5, "panel.created", "p4", json!({"question": "by pod?"})),
            ambient(6, "panel.closed", "p2", json!({})),
        ],
    );
    assert_eq!(
        meta,
        json!({"workspace": "w1", "event": "thread.message", "seqs": "7", "panel": P3, "thread": "t9"})
    );
    assert_eq!(
        content.lines().next(),
        Some(format!("user asked in t9 about {P3}: \"look here\"").as_str())
    );
    assert!(
        content.contains("ambient: user opened p4 (by pod?); user closed p2"),
        "{content}"
    );
    // meta keys are identifiers (a channel's attribute names)
    for k in meta.as_object().unwrap().keys() {
        assert!(k.replace('_', "").chars().all(char::is_alphanumeric), "{k}");
    }
}

#[test]
fn meta_panel_only_for_a_panel_anchor() {
    let (_, meta) = format_channel(
        &[ev(
            1,
            "thread.message",
            "t1",
            json!({"thread": "t1", "text": "x", "anchor": "f2", "selection": null}),
        )],
        &[],
    );
    assert!(meta.get("panel").is_none(), "{meta}");
}

#[test]
fn anchorless_chat_message_has_no_panel_meta() {
    let (content, meta) = format_channel(
        &[ev(
            3,
            "thread.message",
            "t2",
            json!({"thread": "t2", "text": "overall?", "anchor": null, "selection": null}),
        )],
        &[],
    );
    assert_eq!(content.lines().next(), Some("user asked in t2: \"overall?\""));
    assert!(meta.get("panel").is_none(), "{meta}");
    assert_eq!(meta["thread"], "t2");
}

#[test]
fn highlight_events() {
    let noted = ev(
        4,
        "object.highlighted",
        "p3",
        json!({"note": "why spiky?", "ttl_ms": null}),
    );
    assert_eq!(describe_event(&noted), "user highlighted p3: \"why spiky?\"");
    let bare = ev(5, "object.highlighted", "p3", json!({"note": null, "ttl_ms": null}));
    assert_eq!(describe_event(&bare), "user highlighted p3");
}

#[test]
fn meta_workspace_is_the_last_intentional_events() {
    let e = event(5, "panel.closed", "p1", json!({}), "intentional", "w3");
    let (_, meta) = format_channel(&[e], &[]);
    assert_eq!(meta["workspace"], "w3");
}

#[test]
fn mixed_batch_prefixes_other_workspace_lines() {
    let ask = event(
        5,
        "thread.message",
        "t1",
        json!({"thread": "t1", "text": "q?"}),
        "intentional",
        "w1",
    );
    let opened = event(
        6,
        "workspace.opened",
        "w3",
        json!({"title": "T", "question": null, "created": false, "from": "w1"}),
        "intentional",
        "w3",
    );
    let (text, meta) = format_channel(&[ask, opened], &[]);
    assert_eq!(meta["workspace"], "w3");
    let lines: Vec<&str> = text.split('\n').collect();
    assert!(lines[0].starts_with("[w1] user asked in t1"), "{text}");
    assert_eq!(lines[1], "user reopened workspace w3 \"T\"; previous w1");
}

#[test]
fn workspace_opened_new_and_updated() {
    let new = ev(
        1,
        "workspace.opened",
        "w4",
        json!({"title": "checkout p99", "question": "why did p99 double at 14:00?",
               "created": true, "from": "w1"}),
    );
    assert_eq!(
        describe_event(&new),
        "user opened a new workspace w4 \"checkout p99\" \
         (question: \"why did p99 double at 14:00?\"); previous w1"
    );
    let upd = |seq, p| describe_event(&ev(seq, "workspace.updated", "w1", p));
    assert_eq!(upd(2, json!({"title": "X"})), "user renamed w1 to \"X\"");
    assert_eq!(upd(3, json!({"archived": true})), "user archived w1");
    assert_eq!(upd(4, json!({"archived": false})), "user unarchived w1");
    assert_eq!(
        upd(5, json!({"question": "Q?"})),
        "user changed the question of w1 to \"Q?\""
    );
}

#[test]
fn workspace_updated_joins_several_changed_keys() {
    let e = ev(
        2,
        "workspace.updated",
        "w1",
        json!({"title": "X", "question": "Q?", "archived": true}),
    );
    assert_eq!(
        describe_event(&e),
        "user renamed w1 to \"X\"; changed the question of w1 to \"Q?\"; archived w1"
    );
}

#[test]
fn workspace_deleted_names_the_workspace() {
    let e = ev(
        2,
        "workspace.deleted",
        "w4",
        json!({"title": "old", "removed": {"panels": 3}}),
    );
    assert_eq!(describe_event(&e), "user deleted workspace w4 \"old\" for good");
}

#[test]
fn ambient_lines_from_another_workspace_are_prefixed() {
    let current = event(5, "panel.closed", "p1", json!({}), "intentional", "w3");
    let here = event(6, "panel.closed", "p2", json!({}), "ambient", "w3");
    let other = event(7, "panel.closed", "p9", json!({}), "ambient", "w1");
    let (content, _) = format_channel(&[current], &[here, other]);
    assert_eq!(
        content.lines().last(),
        Some("ambient: user closed p2; [w1] user closed p9")
    );
}
