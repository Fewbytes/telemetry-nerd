//! binding_suggest and binding_accept (port of the matching tools of `mcp/server.py`).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};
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
        "binding_suggest" => ported!(BindingSuggest, |app: &App, a: BindingSuggest| app.binding_suggest(
            &a.source,
            a.kind.as_deref(),
            a.key.as_deref(),
            a.limit,
            "catalog"
        )),
        "binding_accept" => ported!(BindingAccept, writes binding_accept),
        _ => return None,
    })
}

fn default_source() -> String {
    "default".into()
}

fn ten() -> i64 {
    10
}

// argument structs (`//` comments only: see tools.rs)

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BindingSuggest {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default = "ten")]
    limit: i64,
    #[serde(default = "default_source")]
    source: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BindingAccept {
    id: String,
    basis: String,
    #[serde(default)]
    key: Option<String>,
    // the role order is kept; the schema is pydantic's dict
    #[serde(default)]
    #[schemars(with = "Option<BTreeMap<String, Option<String>>>")]
    overrides: Option<Map<String, Value>>,
    #[serde(default)]
    join_on: Option<Vec<String>>,
    #[serde(default)]
    confidence: Option<f64>,
    #[serde(default = "default_source")]
    source: String,
}

fn binding_accept(app: &App, cx: &Cx, a: BindingAccept) -> Result<Value, AppError> {
    if let Some(o) = &a.overrides {
        for (r, m) in o {
            if !(m.is_null() || m.is_string()) {
                return Err(AppError::tool(format!(
                    "invalid arguments: overrides.{r}.str: Input should be a valid string (hint: fix the listed fields)"
                )));
            }
        }
    }
    app.binding_accept(
        cx.wid(),
        &a.source,
        &a.id,
        Some(&a.basis),
        a.key.as_deref(),
        a.overrides.as_ref(),
        a.join_on.as_deref(),
        a.confidence,
    )
}
