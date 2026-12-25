//! show_binding, group_close and group_reopen (port of the matching tools of `mcp/server.py`):
//! a binding drawn as one panel group (tn-app `binding_show`), and the group's close/reopen.

use std::collections::BTreeMap;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tn_app::binding_show::{self, BindingArgs, group_panels};
use tn_app::{App, AppError};

use super::{args, schema_of};
use crate::{BoxFuture, Handler, Ported};

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "show_binding" => Ported {
            schema: schema_of::<ShowBinding>,
            handler: Handler::Async(|app, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: ShowBinding = args(raw)?;
                    show_binding(app, a).await
                })
            }),
        },
        "group_close" => Ported {
            schema: schema_of::<GroupId>,
            handler: Handler::Sync(|app, raw| {
                let a: GroupId = args(raw)?;
                group_close(app, a)
            }),
        },
        "group_reopen" => Ported {
            schema: schema_of::<GroupId>,
            handler: Handler::Sync(|app, raw| {
                let a: GroupId = args(raw)?;
                group_reopen(app, a)
            }),
        },
        _ => return None,
    })
}

fn default_source() -> String {
    "default".into()
}

fn now_1h() -> String {
    "now-1h".into()
}

fn now() -> String {
    "now".into()
}

fn auto() -> String {
    "auto".into()
}

// argument structs (`//` comments only: see tools.rs)

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShowBinding {
    #[serde(default = "default_source")]
    source: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    suggestion: Option<String>,
    #[serde(default)]
    range: Option<String>,
    #[serde(default = "now_1h")]
    start: String,
    #[serde(default = "now")]
    end: String,
    #[serde(default = "auto")]
    step: String,
    // the order given is kept (the group stores it); the schema is pydantic's dict[str, str]
    #[serde(default)]
    #[schemars(with = "Option<BTreeMap<String, String>>")]
    matchers: Option<Map<String, Value>>,
    #[serde(default)]
    error_matcher: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupId {
    group: String,
}

async fn show_binding(app: Arc<App>, a: ShowBinding) -> Result<Value, AppError> {
    let mut matchers = vec![];
    for (k, v) in a.matchers.iter().flatten() {
        let Some(v) = v.as_str() else {
            return Err(AppError::tool(format!(
                "invalid arguments: matchers.{k}: Input should be a valid string (hint: fix the listed fields)"
            )));
        };
        matchers.push((k.clone(), v.to_string()));
    }
    let (start, end) = match &a.range {
        Some(r) => (format!("now-{}", tn_model::pytext::strip(r)), "now".to_string()),
        None => (a.start, a.end),
    };
    tn_app::sources::ensure_resolution(&app, &a.source).await?;
    let g = binding_show::show_binding(
        &app,
        BindingArgs {
            source: a.source,
            kind: a.kind,
            key: a.key,
            suggestion: a.suggestion,
            start,
            end,
            step: a.step,
            matchers,
            error_matcher: a.error_matcher,
            actor: "claude".into(),
            reframed_from: None,
        },
    )
    .await?;
    Ok(binding_show::group_summary(&g, &app.settings.ui_url))
}

fn group_close(app: &App, a: GroupId) -> Result<Value, AppError> {
    let wid = app.with(|con| app.owner_pin(con, &a.group))?;
    let g = app.group_get(&a.group)?;
    app.close_group(&wid, &a.group, "claude")?;
    Ok(json!({"closed": g["id"], "closed_panels": group_panels(&g)}))
}

fn group_reopen(app: &App, a: GroupId) -> Result<Value, AppError> {
    let wid = app.with(|con| app.owner_pin(con, &a.group))?;
    let g = app.reopen_group(&wid, &a.group, "claude")?;
    Ok(json!({"reopened": g["id"], "reopened_panels": group_panels(&g)}))
}
