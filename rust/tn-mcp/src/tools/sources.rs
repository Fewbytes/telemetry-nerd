//! Source tools: public_sources, source_list, source_status, source_connect (url and public
//! registry names, grafana+uid, OAuth), source_disconnect, source_discover_grafana and
//! source_discover_kibana.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tn_app::sources::{self, public_source, public_sources};
use tn_app::time::parse_duration;
use tn_app::{App, AppError, pyjson};
use tn_sources::spec::{self, issues_text};

use super::{args, schema_of};
use crate::{BoxFuture, Cx, Handler, Ported};

macro_rules! async_tool {
    ($ty:ty, $f:expr) => {
        Ported {
            scoping: crate::Scoping::Global,
            schema: schema_of::<$ty>,
            handler: Handler::Async(|app, _cx, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: $ty = args(raw)?;
                    $f(app, a).await
                })
            }),
        }
    };
    ($ty:ty, reads $f:expr) => {
        Ported {
            scoping: crate::Scoping::Reads,
            schema: schema_of::<$ty>,
            handler: Handler::Async(|app, cx, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: $ty = args(raw)?;
                    $f(app, &cx, a).await
                })
            }),
        }
    };
    ($ty:ty, writes $f:expr) => {
        Ported {
            scoping: crate::Scoping::Writes,
            schema: schema_of::<$ty>,
            handler: Handler::Async(|app, cx, raw| -> BoxFuture {
                Box::pin(async move {
                    let a: $ty = args(raw)?;
                    $f(app, &cx, a).await
                })
            }),
        }
    };
}

pub fn ported(name: &str) -> Option<Ported> {
    Some(match name {
        "public_sources" => Ported {
            scoping: crate::Scoping::Global,
            schema: schema_of::<super::NoArgs>,
            handler: Handler::Sync(|_app, _cx, raw| {
                let _: super::NoArgs = args(raw)?;
                let list: Vec<Value> = public_sources().iter().map(|p| p.describe()).collect();
                Ok(json!({"sources": list}))
            }),
        },
        "source_list" => Ported {
            scoping: crate::Scoping::Global,
            schema: schema_of::<super::NoArgs>,
            handler: Handler::Sync(|app, _cx, raw| {
                let _: super::NoArgs = args(raw)?;
                Ok(json!({"sources": app.source_list()}))
            }),
        },
        "source_status" => async_tool!(SourceName, source_status),
        "source_disconnect" => async_tool!(SourceName, source_disconnect),
        "source_connect" => async_tool!(SourceConnect, source_connect),
        "source_learn" => async_tool!(SourceLearn, writes source_learn),
        "source_discover_grafana" => async_tool!(Discover, source_discover_grafana),
        "source_discover_kibana" => async_tool!(Discover, source_discover_kibana),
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

fn default_source() -> String {
    "default".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceLearn {
    #[serde(default = "default_source")]
    source: String,
}

/// `TelemetryService.learn` + the tool's answer: discover, learn the catalog, then the
/// resolution from the scrape spacing.
async fn source_learn(app: Arc<App>, cx: &Cx, a: SourceLearn) -> Result<Value, AppError> {
    let src = app.source(&a.source)?;
    let discovery = src.discover().await?;
    let name = a.source.clone();
    let wid = cx.wid().to_string();
    let summary = app
        .blocking(move |x| x.catalog_learn(&wid, &name, &discovery, "claude"))
        .await?;
    let res = sources::learn_resolution(&app, &a.source, false).await?;
    let name = a.source.clone();
    app.blocking(move |x| x.source_learn_answer(&name, summary, res)).await
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Discover {
    url: String,
    #[serde(default)]
    auth_env: Option<String>,
    #[serde(default)]
    auth_file: Option<String>,
    #[serde(default = "bearer")]
    auth_scheme: String,
}

impl Discover {
    fn auth(&self) -> Result<Option<spec::AuthRef>, AppError> {
        let raw = auth_ref(&self.auth_env, &self.auth_file, &self.auth_scheme, &None);
        if raw.is_null() {
            return Ok(None);
        }
        spec::validate_auth(&raw).map(Some).map_err(|i| {
            AppError::tool(format!(
                "invalid arguments: {} (hint: fix the listed fields)",
                issues_text(&i)
            ))
        })
    }
}

async fn source_discover_grafana(_app: Arc<App>, a: Discover) -> Result<Value, AppError> {
    let auth = a.auth()?;
    let found = tn_sources::grafana::discover_datasources(&a.url, auth.as_ref(), None, &spec::environ()).await?;
    let list: Vec<Value> = found.iter().map(|d| d.describe()).collect();
    Ok(json!({"grafana_url": a.url.trim_end_matches('/'), "datasources": list}))
}

async fn source_discover_kibana(_app: Arc<App>, a: Discover) -> Result<Value, AppError> {
    let auth = a.auth()?;
    let found = tn_sources::kibana::discover_index_patterns(&a.url, auth.as_ref(), &spec::environ()).await?;
    let list: Vec<Value> = found.iter().map(|p| p.describe()).collect();
    Ok(json!({"kibana_url": a.url.trim_end_matches('/'), "index_patterns": list}))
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
    #[serde(default)]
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
    // a bad duration is the caller's argument, not a crash (the Python tool parsed these
    // before its try and reported a telemetry-nerd bug)
    let bad = |field: &'static str| move |e: tn_model::ValueError| AppError::tool(format!("{field}: {e}"));
    let politeness = json!({
        "max_concurrency": a.max_concurrency,
        "min_interval_ms": parse_duration(&a.min_interval).map_err(bad("min_interval"))?,
        "timeout_s": parse_duration(&a.timeout).map_err(bad("timeout"))? as f64 / 1000.0,
    });
    // inside the try: ToolError(str(e))
    let resolution_ms = if a.resolution == "auto" {
        Value::Null
    } else {
        json!(parse_duration(&a.resolution).map_err(value_error)?)
    };
    let invalid = |i: Vec<spec::Issue>| {
        AppError::tool(format!(
            "invalid arguments: {} (hint: fix the listed fields)",
            issues_text(&i)
        ))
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
        spec::validate(&raw).map_err(invalid)
    };
    if let Some(grafana) = &a.grafana {
        if let Some(preset) = public_source(&a.name)
            && a.url.is_none()
            && a.uid.is_none()
            && preset.grafana_url().is_some()
        {
            // a registry source at another Grafana (e.g. a local copy)
            let spec = preset.to_spec(Some(grafana))?;
            return sources::source_connect(&app, spec, a.replace, "claude").await;
        }
        if a.url.is_some() {
            return Err(AppError::tool("pass either grafana+uid or url, not both"));
        }
        let Some(uid) = &a.uid else {
            return Err(AppError::tool(
                "grafana needs uid: see source_discover_grafana(url=...) for datasource uids",
            ));
        };
        if uid != uid.trim() || uid.contains('/') {
            return Err(AppError::tool(format!(
                "uid {} looks malformed: no leading/trailing whitespace or '/' (see \
                 source_discover_grafana(url=...) for datasource uids)",
                pyjson::repr_str(uid)
            )));
        }
        let environ = spec::environ();
        let datasource_url = tn_sources::grafana::proxy_url(grafana, uid);
        let mut oauth_headers: Option<Vec<(String, String)>> = None;
        let mut static_auth: Option<spec::AuthRef> = None;
        if a.oauth_authorize_url.is_some() {
            app.check_connectable(&a.name, a.replace)?;
            let oauth_ref = spec::validate_oauth(&auth).map_err(invalid)?;
            sources::ensure_oauth_login(&app, &oauth_ref, &a.name, &datasource_url, "claude").await?;
            let provider = tn_sources::oauth::TokenProvider::new(
                &oauth_ref,
                &a.name,
                &datasource_url,
                &app.settings.data_dir,
                environ.clone(),
            );
            use tn_sources::TokenSource;
            let h = provider.headers().await;
            provider.close().await;
            oauth_headers = Some(h.map_err(AppError::from)?);
        } else if !auth.is_null() {
            static_auth = Some(spec::validate_auth(&auth).map_err(invalid)?);
        }
        // best effort: an Elasticsearch/OpenSearch datasource takes the _msearch path; a listing
        // failure falls back to the Prometheus-compatible path, as probe_backend does
        let listed = tn_sources::grafana::discover_datasources(
            grafana,
            static_auth.as_ref(),
            oauth_headers.as_deref(),
            &environ,
        )
        .await;
        let es_ds = listed
            .ok()
            .and_then(|l| l.into_iter().find(|d| &d.uid == uid && d.is_es()));
        if let Some(ds) = es_ds {
            let (Some(index_pattern), Some(time_field)) = (&ds.index_pattern, &ds.time_field) else {
                return Err(AppError::tool(format!(
                    "Grafana datasource {} is Elasticsearch/OpenSearch but its jsonData has no \
                     database/timeField configured; connect directly instead: source_connect(url=..., \
                     flavor='elasticsearch', index_pattern=..., time_field=...)",
                    pyjson::repr_str(uid)
                )));
            };
            let es_flavor = if ds.kind == "grafana-opensearch-datasource" {
                "opensearch"
            } else {
                "elasticsearch"
            };
            let raw = json!({
                "name": a.name,
                "url": datasource_url,
                "flavor": es_flavor,
                "resolution_ms": resolution_ms,
                "auth": auth,
                "politeness": politeness,
                "profile_source": a.profile_source,
                "timezone": a.timezone,
                "index_pattern": index_pattern,
                "time_field": time_field,
                "grafana_proxy": true,
            });
            let spec = spec::validate(&raw).map_err(invalid)?;
            let mut out = sources::source_connect(&app, spec, a.replace, "claude").await?;
            if let Value::Object(o) = &mut out {
                o.insert("backend".into(), json!(es_flavor));
            }
            return Ok(out);
        }
        let timeout_s = politeness["timeout_s"].as_f64().unwrap_or(30.0);
        let (backend, flavor) = tn_sources::grafana::probe_backend(
            &datasource_url,
            static_auth.as_ref(),
            oauth_headers.as_deref(),
            &environ,
            timeout_s,
        )
        .await?;
        let spec = spec_of(&datasource_url, flavor)?;
        let mut out = sources::source_connect(&app, spec, a.replace, "claude").await?;
        if let Value::Object(o) = &mut out {
            o.insert("backend".into(), json!(backend));
        }
        return Ok(out);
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
