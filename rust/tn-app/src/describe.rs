//! Human-readable one-liners for events, and the delivery payload a session receives (port of
//! `channel/format.py`).

use serde_json::{Map, Value, json};

use crate::events::Event;
use crate::pyjson::{dumps_unicode, py_str, truthy};
use crate::time::iso_z;

fn get<'a>(p: &'a Value, k: &str) -> Option<&'a Value> {
    p.get(k)
}

/// `p[k]` in an f-string.
fn s(p: &Value, k: &str) -> String {
    get(p, k).map(py_str).unwrap_or_else(|| "None".into())
}

/// `p.get(k, "")` in an f-string.
fn s_or(p: &Value, k: &str, default: &str) -> String {
    match get(p, k) {
        Some(v) => py_str(v),
        None => default.into(),
    }
}

fn decided(p: &Value) -> String {
    if truthy(get(p, "edited")) {
        return "approved (edited)".into();
    }
    match get(p, "decision").and_then(Value::as_str) {
        Some("approve") => "approved".into(),
        Some("reject") => "rejected".into(),
        _ => s(p, "decision"),
    }
}

fn comment(p: &Value) -> String {
    if truthy(get(p, "comment")) {
        format!(": {}", s(p, "comment"))
    } else {
        String::new()
    }
}

fn selection(sel: Option<&Value>) -> String {
    match sel {
        Some(v) if truthy(Some(v)) => {
            let a = v.get("start_ms").and_then(Value::as_i64).unwrap_or(0);
            let b = v.get("end_ms").and_then(Value::as_i64).unwrap_or(0);
            format!(" [{}–{}]", iso_z(a), iso_z(b))
        }
        _ => String::new(),
    }
}

pub fn describe_event(e: &Event) -> String {
    let p = &e.payload;
    let who = e.actor.as_str();
    let obj = e.object_id.clone().unwrap_or_else(|| "None".into());
    match e.kind.as_str() {
        "thread.message" => {
            let anchor = if truthy(get(p, "anchor")) {
                format!(" about {}", s(p, "anchor"))
            } else {
                String::new()
            };
            format!(
                "{who} asked in {}{anchor}{}: \"{}\"",
                s(p, "thread"),
                selection(get(p, "selection")),
                s(p, "text")
            )
        }
        "finding.verdict" => format!(
            "{who} {} {obj} (\"{}\"){}",
            s(p, "verdict"),
            s_or(p, "claim", ""),
            comment(p)
        ),
        "hypothesis.status_changed" => {
            let mut out = format!("{who} set {obj} {} → {}", s(p, "from"), s(p, "to"));
            if truthy(get(p, "note")) {
                out += &format!(": {}", s(p, "note"));
            }
            if truthy(get(p, "reason")) {
                out += &format!(" (reason: {})", s(p, "reason"));
            }
            out
        }
        "hypothesis.hidden" => {
            let why = if truthy(get(p, "reason")) {
                format!(": {}", s(p, "reason"))
            } else {
                String::new()
            };
            let verb = if truthy(get(p, "hidden")) { "hid" } else { "unhid" };
            format!("{who} {verb} {obj}{why}")
        }
        "annotation.created" => {
            let on = if truthy(get(p, "panel")) {
                format!(" on {}", s(p, "panel"))
            } else {
                String::new()
            };
            let label = if truthy(get(p, "label")) {
                format!(" \"{}\"", s(p, "label"))
            } else {
                String::new()
            };
            format!("{who} added {} {obj}{on}{label}", s(p, "kind"))
        }
        "panel.created" => format!("{who} opened {obj} ({})", s_or(p, "question", "")),
        "panel.y_view_selected" => {
            let via = if truthy(get(p, "suggestion")) {
                format!(" (Claude's {}: {})", s(p, "suggestion"), s(p, "reason"))
            } else {
                String::new()
            };
            format!("{who} switched {obj} y-view to \"{}\"{via}", s(p, "label"))
        }
        "panel.y_view_suggested" => {
            let v = get(p, "view").cloned().unwrap_or(Value::Null);
            format!(
                "{who} suggested y-view {} \"{}\" on {obj}: {}",
                s(&v, "id"),
                s(&v, "label"),
                s_or(&v, "reason", "")
            )
        }
        "panel.marginal_set" => {
            if !truthy(get(p, "reference")) {
                return format!("{who} turned off the marginal histogram on {obj}");
            }
            let why = if truthy(get(p, "reason")) {
                format!(": {}", s(p, "reason"))
            } else {
                String::new()
            };
            format!("{who} showed {obj} marginal vs {}{why}", s(p, "label"))
        }
        "panel.data_view_selected" => format!(
            "{who} switched {obj} to \"{}\" (Claude's default: {}, {})",
            s(p, "view"),
            s(p, "default"),
            s(p, "filter")
        ),
        "panel.closed" => format!("{who} closed {obj}"),
        "panel.reopened" => format!("{who} reopened {obj}"),
        "panel.rescoped" => format!("{who} rescoped {} to {obj}", s(p, "from")),
        "catalog.claimed" => format!(
            "{who} set {} of {} on {} to {}",
            s(p, "field"),
            s(p, "metric"),
            s(p, "source"),
            dumps_unicode(get(p, "value").unwrap_or(&Value::Null))
        ),
        "catalog.family_confirmed" => {
            format!(
                "{who} confirmed the name family {} ({} metrics)",
                s(p, "template"),
                s(p, "members")
            )
        }
        "catalog.family_split" => format!(
            "{who} split the name family {}: {} metrics are ordinary again",
            s(p, "template"),
            s(p, "released")
        ),
        "relation.claimed" => {
            let verb = if truthy(get(p, "retracted")) {
                "retracted"
            } else {
                "asserted"
            };
            format!("{who} {verb} {} {} {}", s(p, "subject"), s(p, "kind"), s(p, "object"))
        }
        "binding.claimed" => {
            let verb = if truthy(get(p, "retracted")) {
                "retracted"
            } else {
                "set"
            };
            let roles = get(p, "roles")
                .and_then(Value::as_object)
                .map(|o| {
                    o.iter()
                        .map(|(r, m)| format!("{r}={}", if truthy(Some(m)) { py_str(m) } else { "?".into() }))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            format!("{who} {verb} {} binding {}: {roles}", s(p, "kind"), s(p, "key"))
        }
        "object.highlighted" => {
            let mut out = format!("{who} highlighted {obj}");
            if truthy(get(p, "note")) {
                out += &format!(": \"{}\"", s(p, "note"));
            }
            out
        }
        "code.started" => {
            let inputs = get(p, "inputs")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(py_str).collect::<Vec<_>>().join(", "))
                .filter(|x| !x.is_empty())
                .unwrap_or_else(|| "no inputs".into());
            let again = if truthy(get(p, "rerun_of")) {
                format!(" (re-run of {})", s(p, "rerun_of"))
            } else {
                String::new()
            };
            format!("{who} ran code {obj} on {inputs}{again}")
        }
        "code.finished" => {
            let outs = get(p, "outputs")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(py_str).collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            let tail = if outs.is_empty() {
                String::new()
            } else {
                format!(" → {outs}")
            };
            let err = if truthy(get(p, "error")) {
                format!(": {}", s(p, "error"))
            } else {
                String::new()
            };
            format!(
                "code {obj} {} in {} s{tail}{err}",
                s_or(p, "status", "None"),
                s_or(p, "duration_s", "None")
            )
        }
        "workspace.opened" => {
            let title = format!(" \"{}\"", s(p, "title"));
            let head = if truthy(get(p, "created")) {
                let q = if truthy(get(p, "question")) {
                    format!(" (question: \"{}\")", s(p, "question"))
                } else {
                    String::new()
                };
                format!("{who} opened a new workspace {obj}{title}{q}")
            } else {
                format!("{who} reopened workspace {obj}{title}")
            };
            if truthy(get(p, "from")) {
                format!("{head}; previous {}", s(p, "from"))
            } else {
                head
            }
        }
        "workspace.updated" => {
            let mut parts = Vec::new();
            if get(p, "title").is_some() {
                parts.push(format!("renamed {obj} to \"{}\"", s(p, "title")));
            }
            if get(p, "question").is_some() {
                parts.push(if truthy(get(p, "question")) {
                    format!("changed the question of {obj} to \"{}\"", s(p, "question"))
                } else {
                    format!("cleared the question of {obj}")
                });
            }
            if get(p, "archived").is_some() {
                let verb = if truthy(get(p, "archived")) {
                    "archived"
                } else {
                    "unarchived"
                };
                parts.push(format!("{verb} {obj}"));
            }
            if parts.is_empty() {
                format!("{who} updated {obj}")
            } else {
                format!("{who} {}", parts.join("; "))
            }
        }
        "workspace.deleted" => format!(
            "{who} deleted workspace {obj} \"{}\" for good",
            s_or(p, "title", "None")
        ),
        "proposal.decided" => {
            let what = format!(
                "{} of {} = {}",
                s(p, "field"),
                s(p, "metric"),
                dumps_unicode(get(p, "value").unwrap_or(&Value::Null))
            );
            format!("{who} {} catalog proposal {obj} ({what}){}", decided(p), comment(p))
        }
        "lesson.decided" => format!("{who} {} lesson {obj} (\"{}\"){}", decided(p), s(p, "text"), comment(p)),
        "lesson.refuted" => {
            let by = match get(p, "evidence").and_then(Value::as_array) {
                Some(a) if !a.is_empty() => {
                    format!(" citing {}", a.iter().map(py_str).collect::<Vec<_>>().join(", "))
                }
                _ => String::new(),
            };
            format!(
                "{who} refuted lesson {obj} (\"{}\"){by}: {}",
                s(p, "text"),
                s(p, "reason")
            )
        }
        "lesson.proposed" => format!("{who} proposed lesson {obj}: \"{}\"", s(p, "text")),
        "proposal.created" => format!(
            "{who} proposed {obj}: {} of {} = {}",
            s(p, "field"),
            s(p, "metric"),
            dumps_unicode(get(p, "value").unwrap_or(&Value::Null))
        ),
        "focus.changed" => format!("{who} focused {}", selection(Some(p)).trim()),
        other => format!("{who} {other} {}", e.object_id.clone().unwrap_or_default())
            .trim_end()
            .to_string(),
    }
}

/// The delivery payload (content, meta) for a batch of pending events.
pub fn format_channel(intentional: &[Event], ambient: &[Event]) -> (String, Value) {
    let first = &intentional[0];
    let current = intentional[intentional.len() - 1].workspace.clone();
    let line = |e: &Event| {
        let text = describe_event(e);
        if e.workspace == current {
            text
        } else {
            format!("[{}] {text}", e.workspace)
        }
    };
    let mut lines: Vec<String> = intentional.iter().map(line).collect();
    if !ambient.is_empty() {
        lines.push(format!(
            "ambient: {}",
            ambient.iter().map(line).collect::<Vec<_>>().join("; ")
        ));
    }
    let mut meta = Map::new();
    meta.insert("workspace".into(), json!(current));
    meta.insert("event".into(), json!(first.kind));
    meta.insert(
        "seqs".into(),
        json!(
            intentional
                .iter()
                .map(|e| e.seq.to_string())
                .collect::<Vec<_>>()
                .join(",")
        ),
    );
    let anchor = first
        .payload
        .get("anchor")
        .filter(|v| truthy(Some(v)))
        .or_else(|| first.payload.get("panel"))
        .and_then(Value::as_str);
    if let Some(a) = anchor
        && tn_model::ids::kind_of(a) == Some(tn_model::ids::Kind::Panel)
    {
        meta.insert("panel".into(), json!(a));
    }
    if first.kind == "thread.message" {
        meta.insert("thread".into(), json!(s(&first.payload, "thread")));
    }
    (lines.join("\n"), Value::Object(meta))
}
