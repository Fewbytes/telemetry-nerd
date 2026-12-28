//! The learning loop's tools (port of lesson_propose, lesson_refute, lessons_for and
//! proposals_list of `mcp/server.py`); catalog_propose lives with the catalog tools.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tn_app::retro::Scope;
use tn_app::{App, AppError};

use super::{args, schema_of};
use crate::{Cx, Handler, Ported};

macro_rules! ported {
    ($ty:ty, $f:expr) => {
        Ported {
            scoping: crate::Scoping::Global,
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, _cx, raw| {
                let a: $ty = args(raw)?;
                $f(app, a)
            }),
        }
    };
    ($ty:ty, reads $f:expr) => {
        Ported {
            scoping: crate::Scoping::Reads,
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, cx, raw| {
                let a: $ty = args(raw)?;
                $f(app, cx, a)
            }),
        }
    };
    ($ty:ty, writes $f:expr) => {
        Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, cx, raw| {
                let a: $ty = args(raw)?;
                $f(app, cx, a)
            }),
        }
    };
}

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "lesson_propose" => ported!(LessonPropose, writes lesson_propose),
        "lesson_refute" => ported!(LessonRefute, writes |app: &App, cx: &Cx, a: LessonRefute| {
            let out = app.refute_lesson(cx.wid(), &a.lesson, &a.evidence, &a.reason, "claude")?;
            Ok(json!({"lesson": out.id, "status": out.status}))
        }),
        "lessons_for" => ported!(LessonsFor, |app: &App, a: LessonsFor| app.lessons_for(
            &a.source,
            &a.services.unwrap_or_default(),
            &a.metric_families.unwrap_or_default(),
            &a.labels.unwrap_or_default()
        )),
        "proposals_list" => ported!(ProposalsList, proposals_list),
        _ => return None,
    })
}

// argument structs (`//` comments only: see tools.rs)

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LessonPropose {
    text: String,
    scope: Map<String, Value>,
    evidence: Vec<String>,
    #[serde(default)]
    expires: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LessonRefute {
    lesson: tn_model::ids::LessonId,
    evidence: Vec<String>,
    reason: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LessonsFor {
    source: String,
    #[serde(default)]
    services: Option<Vec<String>>,
    #[serde(default)]
    metric_families: Option<Vec<String>>,
    #[serde(default)]
    labels: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposalsList {
    #[serde(default)]
    status: Option<String>,
}

// handlers ---------------------------------------------------------------------------------

fn lesson_propose(app: &App, cx: &Cx, a: LessonPropose) -> Result<Value, AppError> {
    let scope = Scope::validate(&Value::Object(a.scope)).map_err(|issues| {
        AppError::tool(format!(
            "invalid arguments: {} (hint: fix the listed fields)",
            issues.join("; ")
        ))
    })?;
    let lesson = app.lesson_propose(cx.wid(), &a.text, scope, &a.evidence, a.expires.as_deref(), "claude")?;
    Ok(json!({
        "lesson": lesson.id, "status": lesson.status, "scope_check": lesson.scope_check,
        "expires": tn_model::time::iso(lesson.expires_at_ms),
    }))
}

fn proposals_list(app: &App, a: ProposalsList) -> Result<Value, AppError> {
    let out = app.proposals_listing(a.status.as_deref())?;
    let empty = vec![];
    let list = |k: &str| out[k].as_array().unwrap_or(&empty).iter().take(30);
    let catalog: Vec<Value> = list("catalog")
        .map(|p| {
            let mut o = Map::new();
            for k in ["id", "status", "metric", "field", "value"] {
                o.insert(k.into(), p.get(k).cloned().unwrap_or(Value::Null));
            }
            Value::Object(o)
        })
        .collect();
    let lessons: Vec<Value> = list("lessons")
        .map(|x| {
            let scope = serde_json::from_value::<Scope>(x["scope"].clone())
                .map(|s| s.describe())
                .unwrap_or_default();
            let text: String = x["text"].as_str().unwrap_or_default().chars().take(120).collect();
            json!({"id": x["id"], "state": x["state"], "text": text, "scope": scope})
        })
        .collect();
    Ok(json!({"pending": out["pending"], "catalog": catalog, "lessons": lessons}))
}
