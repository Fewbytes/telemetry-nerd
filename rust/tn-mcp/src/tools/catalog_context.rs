//! `catalog_context` (port of the tool of `mcp/server.py`): code definitions, dashboards and
//! docs as catalog claims.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tn_app::App;

use super::{args, schema_of};
use crate::{Cx, Handler, Ported};

pub fn ported(name: &str) -> Option<Ported> {
    match name {
        "catalog_context" => Some(Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<CatalogContext>,
            handler: Handler::Sync(|app, cx, raw| {
                let a: CatalogContext = args(raw)?;
                catalog_context(app, cx, a)
            }),
        }),
        _ => None,
    }
}

fn default_source() -> String {
    "default".into()
}

// argument struct (`//` comments only: see tools.rs)

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogContext {
    // [{path, text}]
    files: Vec<BTreeMap<String, String>>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default = "default_source")]
    source: String,
}

fn catalog_context(app: &App, cx: &Cx, a: CatalogContext) -> Result<Value, tn_app::AppError> {
    let files: Vec<Value> = a
        .files
        .into_iter()
        .map(|f| Value::Object(f.into_iter().map(|(k, v)| (k, Value::String(v))).collect()))
        .collect();
    app.catalog_context(cx.wid(), &a.source, &files, a.dry_run, "claude")
}
