//! Ported tools: argument structs and handlers. A handler gets validated arguments and returns
//! the JSON the tool answers with (as the Python tool's `_dump`) or an error worded as the Python
//! tool words it. Workspace scoping is explicit (design section 5): a tool acting in a workspace
//! gets the call's context ([`crate::Cx`], resolved when the call arrived) and acts in
//! `cx.wid()`, or, on an existing object, in the object's own workspace (`cx.home`).

use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tn_app::workspaces::{self, cut};
use tn_app::{App, AppError, pyjson};

use crate::schema::input_schema;
use crate::{Cx, Handler, Ported};

mod catalog;
mod catalog_bindings;
mod catalog_context;
mod code;
mod compute;
mod compute_analyze;
mod compute_seasonal;
mod entities;
mod evidence;
mod findings;
mod groups;
mod plot;
mod query;
mod retro;
mod show;
mod sources;
mod threads;

/// pydantic's checks before a call ([`crate::arguments::check`]): unknown arguments, then the
/// fields in order; plain fields are coerced as pydantic's lax mode does.
pub fn check_arguments(name: &str, schema: &Map<String, Value>, args: &mut Map<String, Value>) -> Result<(), String> {
    crate::arguments::check(name, schema, args)
}

/// Read the arguments into `T` (serde names the field and the expected type on a mismatch).
pub fn args<T: DeserializeOwned>(raw: Map<String, Value>) -> Result<T, AppError> {
    serde_json::from_value(Value::Object(raw))
        .map_err(|e| AppError::tool(format!("invalid arguments: {e} (hint: fix the listed fields)")))
}

fn schema_of<T: JsonSchema>(name: &str) -> Map<String, Value> {
    input_schema::<T>(name)
}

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
        "workspace_get" => ported!(NoArgs, reads |app: &App, cx: &Cx, _a: NoArgs| app.brief(cx.wid())),
        "workspace_activity" => ported!(WorkspaceActivity, reads |app: &App, cx: &Cx, a: WorkspaceActivity| app
            .activity(cx.wid(), a.since, 50)),
        "workspace_create" => own(ported!(WorkspaceCreate, reads workspace_create)),
        "workspace_list" => own(ported!(WorkspaceList, reads workspace_list)),
        "workspace_switch" => Ported {
            scoping: crate::Scoping::Own,
            schema: schema_of::<WorkspaceSwitch>,
            handler: Handler::Async(|app, cx, raw| -> crate::BoxFuture {
                Box::pin(async move {
                    let a: WorkspaceSwitch = args(raw)?;
                    workspace_switch(app, cx, a).await
                })
            }),
        },
        "workspace_promote" => own(ported!(WorkspacePromote, reads workspace_promote)),
        "panel_close" => ported!(PanelIds, writes |app: &App, cx: &Cx, a: PanelIds| panel_close_reopen(
            app, cx, a, true
        )),
        "panel_reopen" => ported!(PanelIds, writes |app: &App, cx: &Cx, a: PanelIds| panel_close_reopen(
            app, cx, a, false
        )),
        "charts_clear" => own(ported!(ChartsClear, charts_clear)),
        "workspace_update" => own(ported!(WorkspaceUpdate, workspace_update)),
        "workspace_close" => own(ported!(WorkspaceId, |app: &App,
                                                       a: WorkspaceId|
         -> Result<Value, AppError> {
            let info = app.workspace_close(&a.id, "claude")?;
            Ok(json!({"workspace": info.to_json(), "url": app.workspace_link(&info.id)}))
        })),
        "workspace_reopen" => own(ported!(WorkspaceId, |app: &App,
                                                        a: WorkspaceId|
         -> Result<Value, AppError> {
            let info = app.workspace_reopen(&a.id, "claude")?;
            Ok(json!({"workspace": info.to_json(), "url": app.workspace_link(&info.id)}))
        })),
        "workspace_delete" => own(ported!(WorkspaceDelete, workspace_delete)),
        other => {
            return plot::ported(other)
                .or_else(|| evidence::ported(other))
                .or_else(|| findings::ported(other))
                .or_else(|| sources::ported(other))
                .or_else(|| show::ported(other))
                .or_else(|| query::ported(other))
                .or_else(|| catalog::ported(other))
                .or_else(|| catalog_context::ported(other))
                .or_else(|| catalog_bindings::ported(other))
                .or_else(|| entities::ported(other))
                .or_else(|| retro::ported(other))
                .or_else(|| compute::ported(other))
                .or_else(|| compute_seasonal::ported(other))
                .or_else(|| compute_analyze::ported(other))
                .or_else(|| code::ported(other))
                .or_else(|| groups::ported(other))
                .or_else(|| threads::ported(other));
        }
    })
}

/// A workspace_* tool: it names its workspace itself (no generic `workspace` argument).
fn own(p: Ported) -> Ported {
    Ported {
        scoping: crate::Scoping::Own,
        ..p
    }
}

// argument structs: field comments are `//`, never `///`: the Python schemas carry no per-field
// descriptions, the tool text (tools/<name>.md) says what each argument means

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoArgs {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceActivity {
    #[serde(default)]
    since: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceCreate {
    title: String,
    #[serde(default)]
    question: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceList {
    #[serde(default)]
    include_closed: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceId {
    id: tn_model::ids::WorkspaceId,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSwitch {
    id: tn_model::ids::WorkspaceId,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspacePromote {
    panel: tn_model::ids::PanelId,
    // an open investigation to copy it into (default: a new one)
    #[serde(default)]
    workspace: Option<tn_model::ids::WorkspaceId>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PanelIds {
    #[serde(default)]
    panel: Option<tn_model::ids::PanelId>,
    #[serde(default)]
    panels: Option<Vec<tn_model::ids::PanelId>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChartsClear {
    #[serde(default)]
    workspace: Option<tn_model::ids::WorkspaceId>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceUpdate {
    id: tn_model::ids::WorkspaceId,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    question: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceDelete {
    id: tn_model::ids::WorkspaceId,
    confirm: String,
}

// handlers ---------------------------------------------------------------------------------

/// `_fail` maps ValueError/NotFound to "(hint: ...)"; other errors pass through.
fn ui(app: &App) -> String {
    app.settings.ui_url.clone()
}

pub(crate) const WORKSPACE_LIST_BYTES: usize = 1900;

/// Drop items from the end until `render(items)` dumps within WORKSPACE_LIST_BYTES.
fn trim_to_fit(mut items: Vec<Value>, render: impl Fn(&[Value]) -> Value) -> (Vec<Value>, usize) {
    let mut cut = 0;
    while !items.is_empty() && pyjson::dumps_compact(&render(&items)).len() > WORKSPACE_LIST_BYTES {
        items.pop();
        cut += 1;
    }
    (items, cut)
}

fn workspace_row(w: &workspaces::WorkspaceInfo) -> Value {
    let mut row = Map::new();
    row.insert("id".into(), json!(w.id));
    row.insert("title".into(), json!(cut(&w.title, 60)));
    if let Some(q) = w.question.as_deref().filter(|q| !q.is_empty()) {
        row.insert("question".into(), json!(cut(q, 80)));
    }
    if w.closed {
        row.insert("closed".into(), json!(true));
    }
    row.insert("last_activity".into(), json!(w.last_activity_ms));
    for (k, n) in &w.counts {
        if *n != 0 {
            row.insert((*k).into(), json!(n));
        }
    }
    Value::Object(row)
}

fn workspace_create(app: &App, cx: &Cx, a: WorkspaceCreate) -> Result<Value, AppError> {
    let mut out = app.workspace_create(Some(&cx.agent), &a.title, a.question.as_deref(), "claude")?;
    let wid = out["workspace"]["id"].as_str().unwrap_or_default().to_string();
    out.insert("url".into(), json!(app.workspace_link(&wid)));
    Ok(Value::Object(out))
}

fn workspace_list(app: &App, cx: &Cx, a: WorkspaceList) -> Result<Value, AppError> {
    let (bound, rows, more) = app.workspace_list(Some(&cx.bound), a.include_closed, Some(20))?;
    let total = rows.len() + more;
    let head = |kept: &[Value]| json!({"bound": bound, "url": ui(app), "workspaces": kept, "more": total - kept.len()});
    let (rows, _) = trim_to_fit(rows.iter().map(workspace_row).collect(), head);
    Ok(head(&rows))
}

/// Async: the switch restores the sources the workspace recorded (each one probed).
async fn workspace_switch(app: std::sync::Arc<App>, cx: Cx, a: WorkspaceSwitch) -> Result<Value, AppError> {
    let mut out = workspaces::workspace_switch(&app, &cx.agent, &a.id, "claude").await?;
    let app = &*app;
    out.insert("url".into(), json!(app.workspace_link(&a.id)));
    out.insert("hint".into(), json!("workspace_get for the brief"));
    let threads: Vec<Value> = out
        .get("open_threads")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut t| {
            let last = t.get("last").and_then(Value::as_str).unwrap_or("").to_string();
            t["last"] = json!(cut(&last, 60));
            t
        })
        .collect();
    let base = out.clone();
    let (threads, cutn) = trim_to_fit(threads, |kept| {
        let mut o = base.clone();
        o.insert("open_threads".into(), json!(kept));
        Value::Object(o)
    });
    out.insert("open_threads".into(), json!(threads));
    if cutn > 0 {
        out.insert("more_open_threads".into(), json!(cutn));
    }
    Ok(Value::Object(out))
}

fn workspace_promote(app: &App, cx: &Cx, a: WorkspacePromote) -> Result<Value, AppError> {
    let into = a.workspace.as_deref().filter(|w| !w.is_empty());
    let (out, panel) = app.workspace_promote(Some(&cx.agent), &a.panel, into, "claude")?;
    let workspace = out.get("workspace").cloned().unwrap_or(Value::Null);
    let target = workspace["id"].as_str().unwrap_or_default().to_string();
    Ok(json!({
        "workspace": workspace,
        "panel": panel,
        "url": app.link(&target, &panel),
    }))
}

fn panel_close_reopen(app: &App, cx: &Cx, a: PanelIds, close: bool) -> Result<Value, AppError> {
    let mut ids: Vec<String> = a.panel.into_iter().map(String::from).collect();
    ids.extend(a.panels.unwrap_or_default().into_iter().map(String::from));
    if ids.is_empty() {
        return Err(AppError::tool(if close {
            "panel_close needs `panel` or `panels` (hint: ids from workspace_get)"
        } else {
            "panel_reopen needs `panel` or `panels` (hint: closed_panels in workspace_get)"
        }));
    }
    // R3: each panel changes in its own workspace. Resolve every id first: all or nothing (an
    // unknown id, or one that `workspace` does not hold, refuses before any panel changed)
    let homes: Vec<String> = ids
        .iter()
        .map(|pid| cx.home(app, pid, "panel"))
        .collect::<Result<_, _>>()?;
    for (pid, wid) in ids.iter().zip(&homes) {
        if close {
            app.close_panel(wid, pid, "claude")?;
        } else {
            app.reopen_panel(wid, pid, "claude")?;
        }
    }
    // R6: stamped with the one workspace the panels are in (none when they are in several)
    Ok(if close {
        json!({"closed": ids})
    } else {
        json!({"reopened": ids})
    })
}

fn charts_clear(app: &App, a: ChartsClear) -> Result<Value, AppError> {
    let charts = workspaces::ensure_charts(app)?;
    if let Some(w) = a.workspace.filter(|w| *w != charts.id) {
        let kind = app.global(|con| workspaces::row(con, &w))?.kind;
        return Err(AppError::tool(format!(
            "charts_clear refused: {w} is an {kind}, its panels are evidence and are never bulk-closed \
             (hint: omit `workspace` to clear the Charts page {}, or panel_close specific panels)",
            charts.id
        )));
    }
    app.close_all(&charts.id, "claude")
}

fn workspace_update(app: &App, a: WorkspaceUpdate) -> Result<Value, AppError> {
    let info = app.workspace_update(&a.id, a.title.as_deref(), a.question.as_deref(), "claude")?;
    Ok(json!({"workspace": info.to_json(), "url": app.workspace_link(&info.id)}))
}

fn workspace_delete(app: &App, a: WorkspaceDelete) -> Result<Value, AppError> {
    app.workspace_delete(&a.id, Some(&a.confirm), "claude")
}
