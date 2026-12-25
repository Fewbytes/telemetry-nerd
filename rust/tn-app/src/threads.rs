//! Annotations, user threads and the focus (port of `WorkspaceService.annotate`,
//! `delete_annotation`, `ask`, `post_message`, `_message_event` and `set_focus`, with the
//! `AnnotationIn` and `TimeSpan` models of `workspace/models.py`).

use serde_json::{Map, Value, json};
use tn_charts::pyd::{self, Cx, ValidationError};

use crate::app::App;
use crate::error::{AppError, Result};
use crate::objects;
use crate::panels;

const ANNOTATION_KINDS: &[&str] = &["event", "region", "threshold", "band", "note"];
const ANNOTATION_FIELDS: &[&str] = &[
    "kind",
    "panel",
    "t_start_ms",
    "t_end_ms",
    "value",
    "value_hi",
    "label",
    "links",
];

/// `AnnotationIn.model_validate`: the fields as the model dumps them (in field order).
pub fn annotation_in(v: &Value) -> std::result::Result<Map<String, Value>, ValidationError> {
    pyd::run("AnnotationIn", |cx| validate_annotation(cx, v))
}

fn validate_annotation(cx: &mut Cx, v: &Value) -> Option<Map<String, Value>> {
    let m = pyd::model(cx, v, "AnnotationIn")?;
    let before = cx.n_errors();
    let kind = pyd::req(cx, m, "kind", |cx, v| pyd::literal(cx, v, ANNOTATION_KINDS));
    let panel = pyd::opt(cx, m, "panel", || None, |cx, v| pyd::nullable(cx, v, pyd::string));
    let start = pyd::opt(cx, m, "t_start_ms", || None, |cx, v| pyd::nullable(cx, v, pyd::int));
    let end = pyd::opt(cx, m, "t_end_ms", || None, |cx, v| pyd::nullable(cx, v, pyd::int));
    let value = pyd::opt(cx, m, "value", || None, |cx, v| pyd::nullable(cx, v, pyd::finite_float));
    let value_hi = pyd::opt(
        cx,
        m,
        "value_hi",
        || None,
        |cx, v| pyd::nullable(cx, v, pyd::finite_float),
    );
    let label = pyd::opt(cx, m, "label", String::new, pyd::string);
    let links = pyd::opt(cx, m, "links", Vec::new, |cx, v| {
        pyd::list(cx, v, None, None, pyd::string)
    });
    pyd::forbid_extra(cx, m, ANNOTATION_FIELDS);
    if cx.n_errors() > before {
        return None;
    }
    let (kind, panel, start, end, value, value_hi, label, links) =
        (kind?, panel?, start?, end?, value?, value_hi?, label?, links?);
    let rule = match kind {
        "event" if start.is_none() => Some("event annotations need t_start_ms"),
        "region" if !matches!((start, end), (Some(s), Some(e)) if e > s) => {
            Some("region annotations need t_start_ms < t_end_ms")
        }
        "threshold" if value.is_none() => Some("threshold annotations need value"),
        "band" if !matches!((value, value_hi), (Some(lo), Some(hi)) if hi > lo) => {
            Some("band annotations need value < value_hi")
        }
        "note" if panel.is_none() || pyd::py_strip(&label).is_empty() => {
            Some("note annotations need a panel and a label")
        }
        _ => None,
    };
    if let Some(r) = rule {
        cx.err("value_error", format!("Value error, {r}"));
        return None;
    }
    let mut out = Map::new();
    out.insert("kind".into(), json!(kind));
    out.insert("panel".into(), json!(panel));
    out.insert("t_start_ms".into(), json!(start));
    out.insert("t_end_ms".into(), json!(end));
    out.insert("value".into(), pyd::ofv(value));
    out.insert("value_hi".into(), pyd::ofv(value_hi));
    out.insert("label".into(), json!(label));
    out.insert("links".into(), json!(links));
    Some(out)
}

/// `TimeSpan.model_validate`: `(start_ms, end_ms)`, end after start.
pub fn time_span(v: &Value) -> std::result::Result<(i64, i64), ValidationError> {
    pyd::run("TimeSpan", |cx| {
        let m = pyd::model(cx, v, "TimeSpan")?;
        let before = cx.n_errors();
        let start = pyd::req(cx, m, "start_ms", pyd::int);
        let end = pyd::req(cx, m, "end_ms", pyd::int);
        pyd::forbid_extra(cx, m, &["start_ms", "end_ms"]);
        if cx.n_errors() > before {
            return None;
        }
        let (start, end) = (start?, end?);
        if end <= start {
            cx.err("value_error", "Value error, end_ms must be after start_ms");
            return None;
        }
        Some((start, end))
    })
}

fn span_json(sel: Option<(i64, i64)>) -> Value {
    sel.map_or(Value::Null, |(s, e)| json!({"start_ms": s, "end_ms": e}))
}

impl App {
    /// `annotate`: `data` is a validated [`annotation_in`].
    pub fn annotate(&self, wid: &str, data: Map<String, Value>, actor: &str) -> Result<Value> {
        self.tx(|tx| {
            let panel = data["panel"].as_str().map(str::to_string);
            if let Some(p) = &panel {
                panels::get(tx, p)?;
            }
            let id = tn_store::workspace_db::next_id(tx, "a")?;
            let mut a = data.clone();
            a.insert("id".into(), json!(id));
            a.insert("author".into(), json!(actor));
            a.insert("created_at_ms".into(), json!(self.now_ms()));
            a.insert("deleted".into(), json!(false));
            let a = Value::Object(a);
            objects::insert(tx, wid, "annotation", &a, panel.as_deref())?;
            self.log.append(
                tx,
                wid,
                actor,
                "annotation.created",
                Some(&id),
                json!({"kind": a["kind"], "panel": a["panel"], "label": a["label"]}),
            )?;
            Ok(a)
        })
    }

    pub fn delete_annotation(&self, wid: &str, annotation_id: &str, actor: &str) -> Result<Value> {
        self.tx(|tx| {
            let mut a = objects::get(tx, "annotation", annotation_id)?;
            a["deleted"] = json!(true);
            objects::update(tx, wid, annotation_id, &a)?;
            self.log
                .append(tx, wid, actor, "annotation.deleted", Some(annotation_id), json!({}))?;
            Ok(a)
        })
    }

    fn add_message(
        &self,
        con: &rusqlite::Connection,
        wid: &str,
        thread_id: &str,
        text: &str,
        actor: &str,
    ) -> Result<Value> {
        objects::get(con, "thread", thread_id)?;
        // a message joins its thread's workspace
        if let Some(w) = objects::owner(con, thread_id)?
            && w != wid
        {
            return Err(panels::wrong_workspace(con, thread_id, &w));
        }
        let id = tn_store::workspace_db::next_id(con, "m")?;
        let m = json!({
            "id": id, "thread": thread_id, "author": actor, "text": pyd::py_strip(text),
            "created_at_ms": self.now_ms(),
        });
        objects::insert(con, wid, "message", &m, Some(thread_id))?;
        Ok(m)
    }

    #[allow(clippy::too_many_arguments)]
    fn message_event(
        &self,
        tx: &crate::events::Tx<'_>,
        wid: &str,
        thread_id: &str,
        m: &Value,
        actor: &str,
        anchor: Option<&str>,
        selection: &Value,
    ) -> Result<()> {
        self.log.append(
            tx,
            wid,
            actor,
            "thread.message",
            Some(thread_id),
            json!({"thread": thread_id, "message": m["id"], "text": m["text"], "anchor": anchor,
                   "selection": selection}),
        )?;
        Ok(())
    }

    /// `ask`: a new thread (anchored on an object, over a selection) with its first message.
    pub fn ask(
        &self,
        wid: &str,
        text: &str,
        actor: &str,
        anchor: Option<&str>,
        selection: Option<(i64, i64)>,
    ) -> Result<Value> {
        self.tx(|tx| {
            if pyd::py_strip(text).is_empty() {
                return Err(AppError::invalid("message text must not be empty"));
            }
            if let Some(a) = anchor {
                self.check_anchor(tx, wid, a)?;
            }
            let id = tn_store::workspace_db::next_id(tx, "t")?;
            let sel = span_json(selection);
            let t = json!({
                "id": id, "anchor": anchor, "selection": sel, "author": actor,
                "created_at_ms": self.now_ms(), "messages": [],
            });
            objects::insert(tx, wid, "thread", &t, anchor)?;
            let m = self.add_message(tx, wid, &id, text, actor)?;
            self.message_event(tx, wid, &id, &m, actor, anchor, &sel)?;
            objects::thread(tx, &id)
        })
    }

    /// `post_message`: a message on an existing thread (of workspace `wid`).
    pub fn post_message(&self, wid: &str, thread_id: &str, text: &str, actor: &str) -> Result<Value> {
        self.tx(|tx| {
            if pyd::py_strip(text).is_empty() {
                return Err(AppError::invalid("message text must not be empty"));
            }
            let t = objects::get(tx, "thread", thread_id)?;
            let m = self.add_message(tx, wid, thread_id, text, actor)?;
            let anchor = t["anchor"].as_str();
            self.message_event(tx, wid, thread_id, &m, actor, anchor, &t["selection"])?;
            Ok(m)
        })
    }

    /// `reply`: the answer joins its thread's own workspace (UI event delivery is global: the
    /// question may come from a workspace the user has since switched away from).
    pub fn reply(&self, thread_id: &str, text: &str, actor: &str) -> Result<Value> {
        let wid = self
            .with(|con| objects::owner(con, thread_id))?
            .unwrap_or_else(|| self.active());
        self.post_message(&wid, thread_id, text, actor)
    }

    pub fn set_focus(&self, wid: &str, start_ms: i64, end_ms: i64, actor: &str) -> Result<()> {
        self.tx(|tx| {
            self.log.append(
                tx,
                wid,
                actor,
                "focus.changed",
                None,
                json!({"start_ms": start_ms, "end_ms": end_ms}),
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotation_rules_are_root_value_errors() {
        let e = annotation_in(&json!({"kind": "event"})).unwrap_err();
        assert_eq!(e.issues(), "<root>: Value error, event annotations need t_start_ms");
        let e = annotation_in(&json!({"kind": "x", "foo": 1})).unwrap_err();
        assert_eq!(
            e.issues(),
            "kind: Input should be 'event', 'region', 'threshold', 'band' or 'note'; foo: Extra inputs are not permitted"
        );
        let ok = annotation_in(&json!({"kind": "threshold", "value": 3})).unwrap();
        assert_eq!(ok["value"], json!(3.0));
        assert_eq!(ok["links"], json!([]));
    }

    #[test]
    fn spans_are_ordered() {
        assert_eq!(time_span(&json!({"start_ms": 1, "end_ms": 2})).unwrap(), (1, 2));
        let e = time_span(&json!({"start_ms": 2, "end_ms": 2})).unwrap_err();
        assert_eq!(e.issues(), "<root>: Value error, end_ms must be after start_ms");
    }
}
