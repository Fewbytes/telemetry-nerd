//! entities (port of the `entities` tool of `mcp/server.py`).

use schemars::JsonSchema;
use serde::Deserialize;
use tn_app::entities::{self, EntitiesArgs};

use super::{args, schema_of};
use crate::{BoxFuture, Handler, Ported};

pub fn ported(name: &str) -> Option<Ported> {
    match name {
        "entities" => Some(Ported {
            scoping: crate::Scoping::Global,
            schema: schema_of::<Entities>,
            handler: Handler::Async(|app, _cx, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: Entities = args(raw)?;
                    let e = EntitiesArgs {
                        source: a.source,
                        kind: a.kind,
                        label: a.label,
                        metric: a.metric,
                        window: a.window,
                        recent: a.recent,
                        end: a.end,
                        limit: a.limit,
                    };
                    entities::entities(&app, e).await
                })
            }),
        }),
        _ => None,
    }
}

fn service() -> String {
    "service".into()
}

fn hour() -> String {
    "1h".into()
}

fn five_minutes() -> String {
    "5m".into()
}

fn now() -> String {
    "now".into()
}

fn fifty() -> i64 {
    entities::MAX_VALUES
}

fn default_source() -> String {
    "default".into()
}

// argument structs (`//` comments only: see tools.rs)

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Entities {
    #[serde(default = "service")]
    kind: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    metric: Option<String>,
    #[serde(default = "hour")]
    window: String,
    #[serde(default = "five_minutes")]
    recent: String,
    #[serde(default = "now")]
    end: String,
    #[serde(default = "fifty")]
    limit: i64,
    #[serde(default = "default_source")]
    source: String,
}
