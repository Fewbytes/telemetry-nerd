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
use serde_json::{Map, Value};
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

/// A tool's handler: synchronous (stores only: runs on a blocking thread) or asynchronous (it
/// waits on a source; its store work goes through `App::blocking`, never across an await).
#[derive(Clone, Copy)]
pub enum Handler {
    Sync(fn(&App, Map<String, Value>) -> Result<Value, AppError>),
    Async(fn(Arc<App>, Map<String, Value>) -> BoxFuture),
}

pub struct Ported {
    pub schema: fn(&str) -> Map<String, Value>,
    pub handler: Handler,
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
                    Some(p) => (p.schema)(t.name),
                    None => serde_json::from_str(t.seeded_schema.unwrap_or("{}"))
                        .unwrap_or_else(|e| panic!("tools/schemas/{}.json: {e}", t.name)),
                };
                Tool::new(t.name, description(t), Arc::new(schema))
            })
            .collect();
        Registry { tools }
    })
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

/// Run tool `name` with `args`: a synchronous handler on a blocking thread, an asynchronous one
/// on the runtime.
pub async fn call(app: Arc<App>, name: &str, mut args: Map<String, Value>) -> CallToolResult {
    let Some(t) = TOOLS.iter().find(|t| t.name == name) else {
        return error(name, &format!("Unknown tool: {name}"));
    };
    let Some(p) = tools::ported(t.name) else {
        return error(
            name,
            &format!(
                "{name} is not yet ported to the Rust daemon (TN_DAEMON=rust): it would not answer as the \
                 Python daemon does, so it refuses (hint: unset TN_DAEMON to use the Python daemon for it)"
            ),
        );
    };
    let schema = (p.schema)(name);
    if let Err(msg) = tools::check_arguments(name, &schema, &mut args) {
        return error(name, &msg);
    }
    let out = match p.handler {
        Handler::Sync(f) => {
            let (app, name) = (app.clone(), name.to_string());
            // stores are per thread: the call runs on a blocking thread, never across an await
            let flag = tn_app::cancel::task_flag();
            tokio::task::spawn_blocking(move || {
                let _cancel = tn_app::cancel::enter(flag);
                f(&app, args)
            })
            .await
            .unwrap_or_else(|e| Err(AppError::Internal(format!("tool thread failed: {e} ({name})"))))
        }
        Handler::Async(f) => f(app, args).await,
    };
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

/// [`call`] from synchronous code (tests, tools): on a current-thread runtime of its own.
pub fn call_sync(app: &Arc<App>, name: &str, args: Map<String, Value>) -> CallToolResult {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a tokio runtime")
        .block_on(call(app.clone(), name, args))
}
