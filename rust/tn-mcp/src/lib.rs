//! The MCP tool registry (spec section 4.1, `tn-mcp`).
//!
//! Every tool the Python daemon lists is listed here, in its order, with its description from
//! `tools/<name>.md` (the one place a tool's text lives). A ported tool has an argument struct
//! (serde, `deny_unknown_fields`) whose schemars schema is its input schema, and a handler that
//! runs on a blocking thread. A tool not yet ported keeps the seeded schema of
//! `tools/schemas/<name>.json` and fails loudly when called: it never answers differently from
//! the Python daemon.

use std::sync::{Arc, OnceLock};

use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool};
use serde_json::{Map, Value, json};
use tn_app::scope::Scope;
use tn_app::{App, AppError};

mod arguments;
pub mod schema;
pub mod server;
mod tools;

pub use server::TnServer;

pub struct ToolText {
    pub name: &'static str,
    pub description: &'static str,
    pub seeded_schema: Option<&'static str>,
}

include!(concat!(env!("OUT_DIR"), "/tools_gen.rs"));

/// The server instructions (initialize result).
pub const INSTRUCTIONS: &str = include_str!("../tools/instructions.md");

pub type BoxFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, AppError>> + Send>>;

/// One tool call's context, resolved when the call arrives (design section 5, R1): who calls,
/// the workspace the session is bound to, and the workspace the call acts in. Nothing reads a
/// binding later: a `workspace_switch` meanwhile does not move a call already running.
#[derive(Clone, Debug)]
pub struct Cx {
    /// the agent (`X-TN-Agent`, else the MCP session id)
    pub agent: String,
    /// the session's binding when the call arrived
    pub bound: String,
    /// the call's workspace: its explicit `workspace`, else `bound`
    pub scope: Scope,
    /// the workspaces [`Cx::home`] resolved (R3): the answer names the one it acted in
    acted: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Cx {
    /// The workspace the call acts in (R2: what it creates goes there).
    pub fn wid(&self) -> &str {
        &self.scope.wid
    }

    /// R3: the workspace to act on existing object `id` in (its own).
    pub fn home(&self, app: &App, id: &str, what: &str) -> Result<String, AppError> {
        let w = tn_app::scope::home(app, &self.scope, id, what)?;
        self.note(&w);
        Ok(w)
    }

    /// [`Cx::home`] from async code (the lookup reads stores: a blocking thread).
    pub async fn home_of(&self, app: &Arc<App>, id: &str, what: &'static str) -> Result<String, AppError> {
        let (scope, id) = (self.scope.clone(), id.to_string());
        let w = app
            .blocking(move |app| tn_app::scope::home(app, &scope, &id, what))
            .await?;
        self.note(&w);
        Ok(w)
    }

    /// R2/R6: where a drawing call creates (`target="charts"`: the Charts workspace, else the
    /// scope); the answer names it.
    pub fn target(&self, app: &App, target: Option<&str>) -> Result<String, AppError> {
        let w = tn_app::plot::target_workspace(app, self.wid(), target)?;
        self.note(&w);
        Ok(w)
    }

    pub(crate) fn note(&self, wid: &str) {
        let mut acted = self.acted.lock().unwrap_or_else(|e| e.into_inner());
        if !acted.iter().any(|w| w == wid) {
            acted.push(wid.to_string());
        }
    }

    /// The workspace the call acted in: the one home it resolved, else its scope; None when
    /// it acted in several.
    fn acted_in(&self) -> Option<String> {
        let acted = self.acted.lock().unwrap_or_else(|e| e.into_inner());
        match acted.as_slice() {
            [] => Some(self.scope.wid.clone()),
            [w] => Some(w.clone()),
            _ => None,
        }
    }
}

/// A tool's handler: synchronous (stores only: runs on a blocking thread) or asynchronous (it
/// waits on a source; its store work goes through `App::blocking`, never across an await).
/// A synchronous tool body.
pub type SyncFn = fn(&App, &Cx, Map<String, Value>) -> Result<Value, AppError>;

#[derive(Clone, Copy)]
pub enum Handler {
    Sync(SyncFn),
    Async(fn(Arc<App>, Cx, Map<String, Value>) -> BoxFuture),
}

/// How a tool relates to workspaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scoping {
    /// acts on global state only (sources, the catalog): no `workspace` argument
    Global,
    /// reads a workspace: takes an optional `workspace`; a closed one answers
    Reads,
    /// writes a workspace: takes an optional `workspace`; a closed one refuses
    Writes,
    /// a workspace_* tool naming its workspace itself (`id`)
    Own,
}

pub struct Ported {
    pub schema: fn(&str) -> Map<String, Value>,
    pub handler: Handler,
    pub scoping: Scoping,
}

/// A tool's description: its md file without the trailing newline the file ends with.
fn description(t: &ToolText) -> &'static str {
    t.description.strip_suffix('\n').unwrap_or(t.description)
}

pub struct Registry {
    pub tools: Vec<Tool>,
}

pub fn registry() -> &'static Registry {
    static R: OnceLock<Registry> = OnceLock::new();
    R.get_or_init(|| {
        let tools = TOOLS
            .iter()
            .map(|t| {
                let schema: JsonObject = match tools::ported(t.name) {
                    Some(p) => schema_of(&p, t.name),
                    None => serde_json::from_str(t.seeded_schema.unwrap_or("{}"))
                        .unwrap_or_else(|e| panic!("tools/schemas/{}.json: {e}", t.name)),
                };
                Tool::new(t.name, description(t), Arc::new(schema))
            })
            .collect();
        Registry { tools }
    })
}

/// The tool's input schema: its argument struct's, plus the optional `workspace` every tool
/// acting in a workspace takes (design section 5).
fn schema_of(p: &Ported, name: &str) -> Map<String, Value> {
    let mut schema = (p.schema)(name);
    if matches!(p.scoping, Scoping::Reads | Scoping::Writes)
        && let Some(Value::Object(props)) = schema.get_mut("properties")
        && !props.contains_key("workspace")
    {
        props.insert(
            "workspace".into(),
            json!({"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "title": "Workspace"}),
        );
    }
    schema
}

/// Whether `name` is ported to the Rust daemon.
pub fn is_ported(name: &str) -> bool {
    tools::ported(name).is_some()
}

pub fn ported_names() -> Vec<&'static str> {
    TOOLS.iter().map(|t| t.name).filter(|n| is_ported(n)).collect()
}

fn text(s: String) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(s)])
}

fn error(name: &str, msg: &str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(format!("Error executing tool {name}: {msg}"))])
}

/// Resolve the call's context (R1): `agent`'s binding (a new agent is bound to the most recently
/// used open investigation), and the call's scope: its `workspace` argument, else the binding.
/// A writing tool refuses a closed workspace here, before it does any work (the write itself
/// re-checks at commit). A call on an object elsewhere acts where the object is (R3), so a
/// closed binding does not refuse it: `named` are the object ids its arguments carry.
fn resolve(
    app: &App,
    agent: &str,
    scoping: Scoping,
    explicit: Option<String>,
    charts: bool,
    named: &[String],
) -> Result<Cx, AppError> {
    let bound = tn_app::workspaces::binding(app, agent)?;
    let scope = match explicit {
        None if charts => Scope {
            wid: tn_app::workspaces::charts_id(app)?,
            explicit: false,
        },
        Some(w) => {
            let state = app.state(&w)?;
            if state == "deleting" {
                return Err(AppError::not_found(format!("workspace {w} not found")));
            }
            Scope::explicit(w)
        }
        None => Scope::bound(bound.clone()),
    };
    if scoping == Scoping::Writes && app.state(&scope.wid)? == "closed" && !acts_elsewhere(app, &scope, named)? {
        return Err(AppError::invalid(format!(
            "workspace {} is closed (read-only): workspace_reopen it, or workspace_switch to another",
            tn_app::scope::named(app, &scope.wid)
        )));
    }
    Ok(Cx {
        agent: agent.to_string(),
        bound,
        scope,
        acted: Default::default(),
    })
}

/// The workspace object ids (typed, not workspaces or datasets) among `args`' strings and string
/// lists: the objects a call addresses (R3).
fn named_objects(args: &Map<String, Value>) -> Vec<String> {
    use tn_model::ids::{Kind, ObjRef};
    let strings = args
        .iter()
        .filter(|(k, _)| k.as_str() != "workspace")
        .flat_map(|(_, v)| match v {
            Value::String(s) => vec![s.as_str()],
            Value::Array(xs) => xs.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        });
    strings
        .filter(|s| ObjRef::parse(s).is_ok_and(|r| !matches!(r.kind(), Kind::Workspace | Kind::Dataset)))
        .map(String::from)
        .collect()
}

/// Whether a call with the session's (closed) binding as its scope addresses an object held in
/// another workspace: it acts there, not in the binding.
fn acts_elsewhere(app: &App, scope: &Scope, named: &[String]) -> Result<bool, AppError> {
    if scope.explicit {
        return Ok(false);
    }
    for id in named {
        if let Some(w) = tn_app::scope::locate(app, id, Some(&scope.wid))?
            && w != scope.wid
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// R6: a scoped answer names its workspace (`workspace_id`), and its title too when that is not
/// the session's binding (the call named another with `workspace`, or acted on an object there).
/// An answer of a call that acted in several workspaces names none.
fn stamp(app: &App, cx: &Cx, out: &mut Value) {
    let Value::Object(o) = out else { return };
    let wid = match o.get("workspace_id").and_then(Value::as_str) {
        Some(w) => w.to_string(),
        None => {
            let Some(w) = cx.acted_in() else { return };
            o.insert("workspace_id".into(), json!(w));
            w
        }
    };
    if wid != cx.bound && !o.contains_key("workspace") {
        let title = app
            .global(|con| tn_app::workspaces::row(con, &wid))
            .map(|r| r.title)
            .unwrap_or_default();
        o.insert("workspace".into(), json!({"id": wid, "title": title}));
    }
}

/// Run tool `name` for `agent` with `args`: a synchronous handler on a blocking thread, an
/// asynchronous one on the runtime. The datasets the call makes or reads are pinned until it
/// ends (design section 7: the dataset GC spares them).
pub async fn call(app: Arc<App>, agent: &str, name: &str, args: Map<String, Value>) -> CallToolResult {
    let pins = tn_app::pins::CallPins::new(app.pins.clone());
    tn_app::pins::scope(pins, call_in(app, agent, name, args)).await
}

async fn call_in(app: Arc<App>, agent: &str, name: &str, mut args: Map<String, Value>) -> CallToolResult {
    let Some(t) = TOOLS.iter().find(|t| t.name == name) else {
        return error(name, &format!("Unknown tool: {name}"));
    };
    let Some(p) = tools::ported(t.name) else {
        return error(
            name,
            &format!(
                "{name} is not yet ported to the Rust daemon: it would not answer as the Python daemon did, \
                 so it refuses"
            ),
        );
    };
    let schema = schema_of(&p, name);
    if let Err(msg) = tools::check_arguments(name, &schema, &mut args) {
        return error(name, &msg);
    }
    let scoping = p.scoping;
    let explicit = if matches!(scoping, Scoping::Reads | Scoping::Writes) {
        // the generic argument: the tool's own struct does not name it
        let has_own = (p.schema)(name)
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|props| props.contains_key("workspace"));
        let w = if has_own {
            args.get("workspace").cloned()
        } else {
            args.remove("workspace")
        };
        w.and_then(|v| v.as_str().map(String::from)).filter(|w| !w.is_empty())
    } else {
        None
    };
    // R2: a draw with `target="charts"` writes into Charts whatever the binding is (closed
    // included), so its scope is Charts (found by the conformance replay)
    let charts = explicit.is_none() && args.get("target").and_then(Value::as_str) == Some("charts");
    let (a2, agent2) = (app.clone(), agent.to_string());
    let named = named_objects(&args);
    let cx = match tokio::task::spawn_blocking(move || resolve(&a2, &agent2, scoping, explicit, charts, &named)).await {
        Ok(Ok(cx)) => cx,
        Ok(Err(e)) => return answer(name, Err(e)),
        Err(e) => {
            return answer(
                name,
                Err(AppError::Internal(format!("tool thread failed: {e} ({name})"))),
            );
        }
    };
    let out = match p.handler {
        Handler::Sync(f) => {
            let (app, name, cx) = (app.clone(), name.to_string(), cx.clone());
            // stores are per thread: the call runs on a blocking thread, never across an await
            let flag = tn_app::cancel::task_flag();
            let pins = tn_app::pins::task_pins().unwrap_or_else(|| tn_app::pins::CallPins::new(app.pins.clone()));
            tokio::task::spawn_blocking(move || {
                let _cancel = tn_app::cancel::enter(flag);
                let _pins = tn_app::pins::enter(pins);
                f(&app, &cx, args)
            })
            .await
            .unwrap_or_else(|e| Err(AppError::Internal(format!("tool thread failed: {e} ({name})"))))
        }
        Handler::Async(f) => f(app.clone(), cx.clone(), args).await,
    };
    let out = match out {
        Ok(mut v) if matches!(scoping, Scoping::Reads | Scoping::Writes) => {
            let (a2, cx2) = (app.clone(), cx.clone());
            tokio::task::spawn_blocking(move || {
                stamp(&a2, &cx2, &mut v);
                v
            })
            .await
            .map_err(|e| AppError::Internal(format!("tool thread failed: {e} ({name})")))
        }
        other => other,
    };
    answer(name, out)
}

fn answer(name: &str, out: Result<Value, AppError>) -> CallToolResult {
    match out {
        Ok(Value::String(s)) => text(s),
        Ok(v) => text(tn_app::pyjson::dumps_compact(&v)),
        // raised by the server's call wrapper, outside the tool: no "Error executing tool" prefix
        Err(AppError::Internal(m)) => CallToolResult::error(vec![ContentBlock::text(format!(
            "internal error in {name}: {m} (a telemetry-nerd bug, not your arguments: retrying the same call \
                 will fail the same way; reach the data another way, e.g. query, and mention the error to the user)"
        ))]),
        // spec 5.1: the structured refusal, raised by the server's call wrapper (no prefix)
        Err(e @ AppError::ComputeUnavailable { .. }) => CallToolResult::error(vec![ContentBlock::text(
            tn_app::pyjson::dumps_compact(&e.compute_payload().unwrap_or_default()),
        )]),
        Err(e) => error(name, &e.tool_text()),
    }
}

/// The agent a call without one is made as (stdio, tests).
pub const LOCAL_AGENT: &str = "local";

/// [`call`] from synchronous code (tests, tools), as [`LOCAL_AGENT`].
pub fn call_sync(app: &Arc<App>, name: &str, args: Map<String, Value>) -> CallToolResult {
    call_as(app, LOCAL_AGENT, name, args)
}

/// [`call`] from synchronous code as `agent`, on a current-thread runtime of its own.
pub fn call_as(app: &Arc<App>, agent: &str, name: &str, args: Map<String, Value>) -> CallToolResult {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a tokio runtime")
        .block_on(call(app.clone(), agent, name, args))
}
