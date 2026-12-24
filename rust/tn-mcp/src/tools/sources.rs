//! Source tools: public_sources, source_list, source_status, source_connect (url and public
//! registry names), source_disconnect. Not yet ported: source_connect through grafana+uid and
//! OAuth logins, Elasticsearch/OpenSearch sources (they refuse as unported), source_learn,
//! source_discover_grafana and source_discover_kibana.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tn_app::sources::{self, public_source, public_sources};
use tn_app::time::parse_duration;
use tn_app::{App, AppError, pyjson};
use tn_sources::spec::{self, issues_text};

use super::{args, schema_of};
use crate::{BoxFuture, Handler, Ported};

macro_rules! async_tool {
    ($ty:ty, $f:expr) => {
        Ported {
            schema: schema_of::<$ty>,
            handler: Handler::Async(|app, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: $ty = args(raw)?;
                    $f(app, a).await
                })
            }),
        }
    };
}

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "public_sources" => Ported {
            schema: schema_of::<super::NoArgs>,
            handler: Handler::Sync(|_app, raw| {
                let _: super::NoArgs = args(raw)?;
                let list: Vec<Value> = public_sources().iter().map(|p| p.describe()).collect();
                Ok(json!({"sources": list}))
            }),
        },
        "source_list" => Ported {
            schema: schema_of::<super::NoArgs>,
            handler: Handler::Sync(|app, raw| {
                let _: super::NoArgs = args(raw)?;
                Ok(json!({"sources": app.source_list()}))
            }),
        },
        "source_status" => async_tool!(SourceName, source_status),
        "source_disconnect" => async_tool!(SourceName, source_disconnect),
        "source_connect" => async_tool!(SourceConnect, source_connect),
        _ => return None,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceName {
    name: String,
}

async fn source_status(app: Arc<App>, a: SourceName) -> Result<Value, AppError> {
    sources::source_status(&app, &a.name).await
}

async fn source_disconnect(app: Arc<App>, a: SourceName) -> Result<Value, AppError> {
    sources::source_disconnect(&app, &a.name, "claude").await?;
    Ok(json!({"disconnected": a.name}))
}

fn bearer() -> String {
    "bearer".into()
}
fn prometheus() -> String {
    "prometheus".into()
}
fn auto() -> String {
    "auto".into()
}
fn authorization_code() -> String {
    "authorization_code".into()
}
fn four() -> i64 {
    4
}
fn zero_s() -> String {
    "0s".into()
}
fn thirty_s() -> String {
    "30s".into()
}
fn utc() -> String {
    "UTC".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceConnect {
    name: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    grafana: Option<String>,
    // grafana+uid is not ported yet (refused)
    #[serde(default)]
    #[allow(dead_code)]
    uid: Option<String>,
    #[serde(default = "prometheus")]
    flavor: String,
    #[serde(default = "auto")]
    resolution: String,
    #[serde(default)]
    auth_env: Option<String>,
    #[serde(default)]
    auth_file: Option<String>,
    #[serde(default = "bearer")]
    auth_scheme: String,
    #[serde(default)]
    auth_region: Option<String>,
    #[serde(default)]
    oauth_authorize_url: Option<String>,
    #[serde(default)]
    oauth_token_url: Option<String>,
    #[serde(default)]
    oauth_client_id: Option<String>,
    #[serde(default)]
    oauth_client_secret_env: Option<String>,
    #[serde(default)]
    oauth_scopes: Option<Vec<String>>,
    #[serde(default = "authorization_code")]
    oauth_flow: String,
    #[serde(default = "four")]
    max_concurrency: i64,
    #[serde(default = "zero_s")]
    min_interval: String,
    #[serde(default = "thirty_s")]
    timeout: String,
    #[serde(default)]
    replace: bool,
    #[serde(default)]
    profile_source: Option<String>,
    #[serde(default = "utc")]
    timezone: String,
    #[serde(default)]
    index_pattern: Option<String>,
    #[serde(default)]
    time_field: Option<String>,
}

/// `_auth_ref`: the auth reference (never the secret) the auth_* arguments name.
pub fn auth_ref(env: &Option<String>, file: &Option<String>, scheme: &str, region: &Option<String>) -> Value {
    if scheme == "sigv4" {
        return json!({"scheme": "sigv4", "region": region});
    }
    if env.is_none() && file.is_none() {
        return Value::Null;
    }
    json!({"env": env, "file": file, "scheme": scheme})
}

fn value_error(e: impl std::fmt::Display) -> AppError {
    AppError::tool(e.to_string())
}

async fn source_connect(app: Arc<App>, a: SourceConnect) -> Result<Value, AppError> {
    if a.oauth_authorize_url.is_some() && (a.auth_env.is_some() || a.auth_file.is_some()) {
        return Err(AppError::tool("pass either oauth_* or auth_env/auth_file, not both"));
    }
    let others = [
        ("oauth_token_url", a.oauth_token_url.is_some()),
        ("oauth_client_id", a.oauth_client_id.is_some()),
        ("oauth_client_secret_env", a.oauth_client_secret_env.is_some()),
        ("oauth_scopes", a.oauth_scopes.is_some()),
    ];
    if a.oauth_authorize_url.is_none() && others.iter().any(|(_, s)| *s) {
        let given: Vec<&str> = others.iter().filter(|(_, s)| *s).map(|(k, _)| *k).collect();
        return Err(AppError::tool(format!(
            "{} given without oauth_authorize_url: pass all OAuth params",
            given.join(", ")
        )));
    }
    let auth = match &a.oauth_authorize_url {
        Some(url) => json!({
            "authorize_url": url,
            "token_url": a.oauth_token_url,
            "client_id": a.oauth_client_id,
            "client_secret_env": a.oauth_client_secret_env,
            "scopes": a.oauth_scopes.clone().unwrap_or_default(),
            "flow": a.oauth_flow,
        }),
        None => auth_ref(&a.auth_env, &a.auth_file, &a.auth_scheme, &a.auth_region),
    };
    // parsed before the Python tool's try: its ValueError is a crash there
    let crash = |e: tn_model::ValueError| AppError::Internal(format!("ValueError: {e}"));
    let politeness = json!({
        "max_concurrency": a.max_concurrency,
        "min_interval_ms": parse_duration(&a.min_interval).map_err(crash)?,
        "timeout_s": parse_duration(&a.timeout).map_err(crash)? as f64 / 1000.0,
    });
    // inside the try: ToolError(str(e))
    let resolution_ms = if a.resolution == "auto" {
        Value::Null
    } else {
        json!(parse_duration(&a.resolution).map_err(value_error)?)
    };
    let spec_of = |url: &str, flavor: &str| -> Result<spec::SourceSpec, AppError> {
        let raw = json!({
            "name": a.name,
            "url": url,
            "flavor": flavor,
            "resolution_ms": resolution_ms,
            "auth": auth,
            "politeness": politeness,
            "profile_source": a.profile_source,
            "timezone": a.timezone,
            "index_pattern": a.index_pattern,
            "time_field": a.time_field,
        });
        spec::validate(&raw).map_err(|i| {
            AppError::tool(format!(
                "invalid arguments: {} (hint: fix the listed fields)",
                issues_text(&i)
            ))
        })
    };
    if a.grafana.is_some() {
        return Err(AppError::NotPorted(
            "source_connect through grafana+uid is not yet ported to the Rust daemon (TN_DAEMON=rust): it would not \
             answer as the Python daemon does, so it refuses (hint: unset TN_DAEMON to use the Python daemon for it)"
                .into(),
        ));
    }
    let Some(url) = &a.url else {
        let Some(entry) = public_source(&a.name) else {
            let mut known: Vec<&str> = public_sources().iter().map(|p| p.name.as_str()).collect();
            known.sort();
            return Err(AppError::tool(format!(
                "no url given and {} is not a public source (known: {})",
                pyjson::repr_str(&a.name),
                known.join(", ")
            )));
        };
        let spec = entry.to_spec(None)?;
        return sources::source_connect(&app, spec, a.replace, "claude").await;
    };
    let spec = spec_of(url, &a.flavor)?;
    sources::source_connect(&app, spec, a.replace, "claude").await
}
