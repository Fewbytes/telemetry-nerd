//! show_binding, binding_verdict, group_close and group_reopen (port of the matching tools of
//! `mcp/server.py`): a binding drawn as one panel group (tn-app `binding_show`), judged against
//! reference windows (tn-app `binding_verdict`), and the group's close/reopen.

use std::collections::BTreeMap;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tn_app::binding_show::{self, BindingArgs, group_panels};
use tn_app::binding_verdict::VerdictArgs;
use tn_app::compute_ops::with_cite;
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
        "binding_verdict" => Ported {
            schema: schema_of::<BindingVerdict>,
            handler: Handler::Async(|app, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: BindingVerdict = args(raw)?;
                    binding_verdict(app, a).await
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

fn utc() -> String {
    "UTC".into()
}

fn alpha() -> f64 {
    0.05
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
pub struct BindingVerdict {
    #[serde(default = "default_source")]
    source: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    group: Option<String>,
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
    #[serde(default = "auto")]
    reference: String,
    #[serde(default = "utc")]
    tz: String,
    // the order given is kept; the schema is pydantic's dict[str, str]
    #[serde(default)]
    #[schemars(with = "Option<BTreeMap<String, String>>")]
    matchers: Option<Map<String, Value>>,
    #[serde(default)]
    error_matcher: Option<String>,
    #[serde(default = "alpha")]
    alpha: f64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupId {
    group: String,
}

/// The matchers as given (a value that is not a string refuses as pydantic does).
fn matcher_pairs(m: &Option<Map<String, Value>>) -> Result<Vec<(String, String)>, AppError> {
    let mut matchers = vec![];
    for (k, v) in m.iter().flatten() {
        let Some(v) = v.as_str() else {
            return Err(AppError::tool(format!(
                "invalid arguments: matchers.{k}: Input should be a valid string (hint: fix the listed fields)"
            )));
        };
        matchers.push((k.clone(), v.to_string()));
    }
    Ok(matchers)
}

fn start_end(range: &Option<String>, start: String, end: String) -> (String, String) {
    match range {
        Some(r) => (format!("now-{}", tn_model::pytext::strip(r)), "now".to_string()),
        None => (start, end),
    }
}

async fn binding_verdict(app: Arc<App>, a: BindingVerdict) -> Result<Value, AppError> {
    let matchers = matcher_pairs(&a.matchers)?;
    let (start, end) = start_end(&a.range, a.start, a.end);
    let out = tn_app::binding_verdict::binding_verdict(
        &app,
        VerdictArgs {
            source: a.source,
            kind: a.kind,
            key: a.key,
            group: a.group,
            suggestion: a.suggestion,
            start,
            end,
            step: a.step,
            reference: a.reference,
            tz: a.tz,
            matchers,
            error_matcher: a.error_matcher,
            alpha: a.alpha,
            actor: "claude".into(),
        },
    )
    .await?;
    Ok(with_cite(out))
}

async fn show_binding(app: Arc<App>, a: ShowBinding) -> Result<Value, AppError> {
    let matchers = matcher_pairs(&a.matchers)?;
    let (start, end) = start_end(&a.range, a.start, a.end);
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
