//! Tier-2 tools (`mcp/server.py`): run_code, rerun_code, code_get. Errors map as `_fail`
//! (NotFound and ValueError with their hints); a missing compute install is the structured
//! compute_unavailable refusal.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tn_app::{App, AppError};

use super::schema_of;
use crate::{Handler, Ported};

macro_rules! tool {
    ($ty:ty, $f:expr) => {
        Ported {
            schema: schema_of::<$ty>,
            handler: Handler::Sync(|app, raw| {
                let a: $ty = super::args(raw)?;
                $f(app, a)
            }),
        }
    };
}

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "run_code" => tool!(RunCode, run_code),
        "rerun_code" => tool!(RerunCode, rerun_code),
        "code_get" => tool!(CodeGet, code_get),
        _ => return None,
    })
}

fn run_code(app: &App, a: RunCode) -> Result<Value, AppError> {
    let node = app.code_run(&a.code, &a.inputs.unwrap_or_default(), a.timeout_s, "claude", None)?;
    app.code_result(&node)
}

fn rerun_code(app: &App, a: RerunCode) -> Result<Value, AppError> {
    let node = app.code_rerun(&a.code_node, a.timeout_s, "claude")?;
    app.code_result(&node)
}

fn code_get(app: &App, a: CodeGet) -> Result<Value, AppError> {
    app.code_text_page(&a.code_node, &a.part, a.offset, a.limit)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunCode {
    code: String,
    #[serde(default)]
    inputs: Option<Vec<String>>,
    #[serde(default)]
    timeout_s: Option<f64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RerunCode {
    code_node: String,
    #[serde(default)]
    timeout_s: Option<f64>,
}

fn all() -> String {
    "all".into()
}
fn zero() -> i64 {
    0
}
fn page() -> i64 {
    tn_app::code::PAGE_DEFAULT
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeGet {
    code_node: String,
    #[serde(default = "all")]
    part: String,
    #[serde(default = "zero")]
    offset: i64,
    #[serde(default = "page")]
    limit: i64,
}
