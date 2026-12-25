//! Ported tools: argument structs and handlers. A handler gets validated arguments and returns
//! the JSON the tool answers with (as the Python tool's `_dump`) or an error worded as the Python
//! tool words it. Workspace scoping is explicit: a handler reads `app.active()` once.

use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tn_app::workspaces::{self, cut};
use tn_app::{App, AppError, pyjson};

use crate::schema::input_schema;
use crate::{Handler, Ported};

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

/// pydantic's checks before a call: unknown arguments (the strict argument model), then the
/// required ones; the types are checked by serde when the struct is read.
pub fn check_arguments(name: &str, schema: &Map<String, Value>, args: &Map<String, Value>) -> Result<(), String> {
    let props = schema
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let unknown: Vec<String> = args
        .keys()
        .filter(|k| !props.contains_key(*k))
        .map(|k| pyjson::repr_str(k))
        .collect();
    if !unknown.is_empty() {
        return Err(format!(
            "invalid arguments: <root>: Value error, {name} takes no argument {}; its arguments are {} \
             (hint: fix the listed fields)",
            unknown.join(", "),
            props.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let missing: Vec<String> = required
        .iter()
        .filter_map(Value::as_str)
        .filter(|r| !args.contains_key(*r))
        .map(|r| format!("{r}: Field required"))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "invalid arguments: {} (hint: fix the listed fields)",
            missing.join("; ")
        ));
    }
    Ok(())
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
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, raw| {
                let a: $ty = args(raw)?;
                $f(app, a)
            }),
        }
    };
}

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "workspace_get" => ported!(NoArgs, |app: &App, _a: NoArgs| app.brief(&app.active())),
        "workspace_activity" => ported!(WorkspaceActivity, |app: &App, a: WorkspaceActivity| app.activity(
            &app.active(),
            a.since,
            50
        )),
        "workspace_create" => ported!(WorkspaceCreate, workspace_create),
        "workspace_list" => ported!(WorkspaceList, workspace_list),
        "workspace_switch" => ported!(WorkspaceSwitch, workspace_switch),
        "workspace_promote" => ported!(WorkspacePromote, workspace_promote),
        "panel_close" => ported!(PanelIds, |app: &App, a: PanelIds| panel_close_reopen(app, a, true)),
        "panel_reopen" => ported!(PanelIds, |app: &App, a: PanelIds| panel_close_reopen(app, a, false)),
        "charts_clear" => ported!(ChartsClear, charts_clear),
        "workspace_update" => ported!(WorkspaceUpdate, workspace_update),
        "workspace_delete" => ported!(WorkspaceDelete, workspace_delete),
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
    include_archived: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSwitch {
    id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspacePromote {
    panel: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PanelIds {
    #[serde(default)]
    panel: Option<String>,
    #[serde(default)]
    panels: Option<Vec<String>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChartsClear {
    #[serde(default)]
    workspace: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceUpdate {
    id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    question: Option<String>,
    #[serde(default)]
    archived: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceDelete {
    id: String,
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
    if w.archived {
        row.insert("archived".into(), json!(true));
    }
    row.insert("last_activity".into(), json!(w.last_activity_ms));
    for (k, n) in &w.counts {
        if *n != 0 {
            row.insert((*k).into(), json!(n));
        }
    }
    Value::Object(row)
}

fn workspace_create(app: &App, a: WorkspaceCreate) -> Result<Value, AppError> {
    let mut out = app.workspace_create(&a.title, a.question.as_deref(), "claude")?;
    out.insert("url".into(), json!(ui(app)));
    Ok(Value::Object(out))
}

fn workspace_list(app: &App, a: WorkspaceList) -> Result<Value, AppError> {
    let (active, rows, more) = app.workspace_list(a.include_archived, Some(20))?;
    let total = rows.len() + more;
    let head =
        |kept: &[Value]| json!({"active": active, "url": ui(app), "workspaces": kept, "more": total - kept.len()});
    let (rows, _) = trim_to_fit(rows.iter().map(workspace_row).collect(), head);
    Ok(head(&rows))
}

fn workspace_switch(app: &App, a: WorkspaceSwitch) -> Result<Value, AppError> {
    let mut out = app.workspace_switch(&a.id, "claude", false)?;
    out.insert("url".into(), json!(ui(app)));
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

fn workspace_promote(app: &App, a: WorkspacePromote) -> Result<Value, AppError> {
    let (out, panel) = app.workspace_promote(&a.panel, "claude")?;
    Ok(json!({
        "workspace": out.get("workspace").cloned().unwrap_or(Value::Null),
        "panel": panel,
        "url": format!("{}/#/panel/{panel}", ui(app)),
    }))
}

fn panel_close_reopen(app: &App, a: PanelIds, close: bool) -> Result<Value, AppError> {
    let mut ids: Vec<String> = a.panel.filter(|p| !p.is_empty()).into_iter().collect();
    ids.extend(a.panels.unwrap_or_default());
    if ids.is_empty() {
        return Err(AppError::tool(if close {
            "panel_close needs `panel` or `panels` (hint: ids from workspace_get)"
        } else {
            "panel_reopen needs `panel` or `panels` (hint: closed_panels in workspace_get)"
        }));
    }
    // check every id first: all or nothing
    for pid in &ids {
        app.with(|con| tn_app::panels::get(con, pid))?;
    }
    for pid in &ids {
        let wid = app.with(|con| app.owner_pin(con, pid))?;
        if close {
            app.close_panel(&wid, pid, "claude")?;
        } else {
            app.reopen_panel(&wid, pid, "claude")?;
        }
    }
    Ok(if close {
        json!({"closed": ids})
    } else {
        json!({"reopened": ids})
    })
}

fn charts_clear(app: &App, a: ChartsClear) -> Result<Value, AppError> {
    let charts = app.with(|con| workspaces::ensure_charts(con, app.now_ms()))?;
    if let Some(w) = a.workspace.filter(|w| *w != charts.id) {
        let kind = app.with(|con| workspaces::get(con, &w))?.kind;
        return Err(AppError::tool(format!(
            "charts_clear refused: {w} is an {kind}, its panels are evidence and are never bulk-closed \
             (hint: omit `workspace` to clear the Charts page {}, or panel_close specific panels)",
            charts.id
        )));
    }
    app.close_all(&charts.id, "claude")
}

fn workspace_update(app: &App, a: WorkspaceUpdate) -> Result<Value, AppError> {
    let info = app.workspace_update(&a.id, a.title.as_deref(), a.question.as_deref(), a.archived, "claude")?;
    Ok(json!({"workspace": info.to_json(), "url": ui(app)}))
}

fn workspace_delete(app: &App, a: WorkspaceDelete) -> Result<Value, AppError> {
    app.workspace_delete(&a.id, Some(&a.confirm), "claude")
}
