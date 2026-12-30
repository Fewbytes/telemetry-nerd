//! The HTTP API, websockets, MCP endpoint and static UI of the daemon (`tn-api`).
//!
//! Routes (design-docs/workspace-scoping.md section 6): what acts in a workspace lives under
//! `/api/w/{wid}/...` and names it in the URL; nothing reads a daemon-wide "current workspace".
//! An object route checks that the object belongs to `{wid}` and answers 409 `WrongWorkspace`
//! (naming the object's `workspace_id`) when it does not, so a stale tab cannot act in the wrong
//! place. The registry (`/api/workspaces`), the catalog, proposals, sources and the channel stay
//! global. `/ws` is one socket per tab: the global stream plus at most one subscribed workspace
//! stream ([`sockets`]).

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::{FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::{Map, Value, json};
use tn_app::{App, AppError};
use tn_mcp::TnServer;

mod catalog_routes;
mod compute_routes;
mod group_routes;
mod panel_data;
mod panel_routes;
mod retro_routes;
mod sockets;
mod statics;
mod thread_routes;

pub use statics::Ui;

/// Every route the daemon serves: (method, path). Golden coverage reads this table.
pub const ROUTES: &[(&str, &str)] = &[
    ("GET", "/api/health"),
    ("GET", "/api/workspaces"),
    ("POST", "/api/workspaces"),
    ("POST", "/api/workspaces/{id}/update"),
    ("POST", "/api/workspaces/{id}/delete"),
    ("POST", "/api/workspaces/{id}/close"),
    ("POST", "/api/workspaces/{id}/reopen"),
    ("GET", "/api/objects/{id}"),
    ("GET", "/api/sources"),
    ("POST", "/api/channel/claim"),
    ("GET", "/api/channel/status"),
    ("GET", "/api/channel/sessions"),
    ("GET", "/api/catalog"),
    ("GET", "/api/catalog/{source}/families/{template}/members"),
    ("GET", "/api/catalog/{source}/{metric}"),
    ("GET", "/api/proposals"),
    ("GET", "/api/proposals/summary"),
    ("GET", "/api/w/{wid}/snapshot"),
    ("GET", "/api/w/{wid}/events"),
    ("GET", "/api/w/{wid}/panels"),
    ("GET", "/api/w/{wid}/code"),
    ("GET", "/api/w/{wid}/code/{id}"),
    ("POST", "/api/w/{wid}/code/{id}/rerun"),
    ("POST", "/api/w/{wid}/annotations"),
    ("POST", "/api/w/{wid}/annotations/{id}/delete"),
    ("POST", "/api/w/{wid}/hypotheses/{id}/status"),
    ("POST", "/api/w/{wid}/hypotheses/{id}/hidden"),
    ("POST", "/api/w/{wid}/findings/{id}/verdict"),
    ("POST", "/api/w/{wid}/threads"),
    ("POST", "/api/w/{wid}/threads/{id}/messages"),
    ("POST", "/api/w/{wid}/focus"),
    ("POST", "/api/w/{wid}/highlights"),
    ("POST", "/api/w/{wid}/highlights/{id}/clear"),
    ("POST", "/api/w/{wid}/panels/{id}/close"),
    ("POST", "/api/w/{wid}/panels/{id}/reopen"),
    ("POST", "/api/w/{wid}/panels/{id}/promote"),
    ("GET", "/api/w/{wid}/panels/{id}/data"),
    ("GET", "/api/w/{wid}/panels/{id}/card"),
    ("POST", "/api/w/{wid}/panels/{id}/y-view"),
    ("POST", "/api/w/{wid}/panels/{id}/y-context"),
    ("POST", "/api/w/{wid}/panels/{id}/reframe"),
    ("POST", "/api/w/{wid}/panels/{id}/preview"),
    ("POST", "/api/w/{wid}/panels/{id}/rescope"),
    ("POST", "/api/w/{wid}/panels/{id}/split-outcome"),
    ("POST", "/api/w/{wid}/panels/{id}/overlays"),
    ("POST", "/api/w/{wid}/panels/{id}/marginal"),
    ("POST", "/api/w/{wid}/panels/{id}/data-view"),
    ("POST", "/api/w/{wid}/panels/{id}/point-size"),
    ("POST", "/api/w/{wid}/panels/{id}/distribution"),
    ("POST", "/api/w/{wid}/groups/{id}/close"),
    ("POST", "/api/w/{wid}/groups/{id}/reopen"),
    ("POST", "/api/w/{wid}/groups/{id}/reframe"),
    ("GET", "/api/w/{wid}/default-range"),
    ("POST", "/api/w/{wid}/default-range"),
    ("POST", "/api/w/{wid}/query"),
    ("POST", "/api/w/{wid}/query-distribution"),
    ("POST", "/api/w/{wid}/compare-seasonal"),
    ("POST", "/api/w/{wid}/show"),
    ("POST", "/api/w/{wid}/render-report"),
    ("POST", "/api/w/{wid}/catalog/claims"),
    ("POST", "/api/w/{wid}/catalog/families"),
    ("POST", "/api/w/{wid}/proposals/{id}/decide"),
    ("POST", "/api/w/{wid}/lessons/{id}/refute"),
    ("WS", "/ws"),
    ("WS", "/ws/bridge"),
];

pub const UI_CONSUMER: &str = "claude";

#[derive(Clone)]
pub struct Api {
    pub app: Arc<App>,
    /// Hostnames accepted in `Host` and `Origin` (DNS-rebinding guard).
    pub allowed_hosts: Arc<Vec<String>>,
}

impl Api {
    pub fn origin_allowed(&self, origin: &str) -> bool {
        // urlsplit(origin).hostname, lowercased
        let rest = origin.split_once("://").map_or(origin, |(_, r)| r);
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = if let Some(r) = authority.strip_prefix('[') {
            r.split(']').next().unwrap_or("").to_string()
        } else {
            authority.split(':').next().unwrap_or("").to_string()
        };
        !host.is_empty()
            && self
                .allowed_hosts
                .iter()
                .any(|a| a.trim_matches(['[', ']']).eq_ignore_ascii_case(&host))
    }
}

/// An API error as the Python `_error`: `{"error": message, ...extra}`.
pub struct ApiError(StatusCode, Value);

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        ApiError(status, json!({"error": message.into()}))
    }

    fn with(status: StatusCode, message: impl Into<String>, extra: Value) -> Self {
        let mut v = json!({"error": message.into()});
        if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
            o.extend(e);
        }
        ApiError(status, v)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, axum::Json(self.1)).into_response()
    }
}

impl From<AppError> for ApiError {
    fn from(e: AppError) -> Self {
        match e {
            AppError::NotFound(m) => ApiError::new(StatusCode::NOT_FOUND, m),
            // the object's own workspace: a UI following a stale link redirects there
            AppError::WrongWorkspace { message, workspace } => ApiError::with(
                StatusCode::CONFLICT,
                message,
                json!({"workspace_id": workspace, "hint": format!("it is in workspace {workspace}: /api/w/{workspace}/...")}),
            ),
            AppError::Invalid(m) | AppError::Tool(m) => ApiError::new(StatusCode::BAD_REQUEST, m),
            AppError::NotPorted(m) => ApiError::new(StatusCode::NOT_IMPLEMENTED, m),
            AppError::Internal(m) => ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, m),
            // `_error(400, str(e), hint=e.hint)`: the hint key is there even when None
            AppError::Source(e) => ApiError::with(StatusCode::BAD_REQUEST, e.message, json!({"hint": e.hint})),
            // `_compute_unavailable`: 409 with the structured refusal (spec 5.1)
            e @ AppError::ComputeUnavailable { .. } => {
                let extra = e.compute_http_extra().unwrap_or_default();
                ApiError::with(StatusCode::CONFLICT, e.message().to_string(), extra)
            }
        }
    }
}

type ApiResult = Result<axum::Json<Value>, ApiError>;

fn bad(message: &str, hint: &str) -> ApiError {
    ApiError::with(StatusCode::BAD_REQUEST, message, json!({"hint": hint}))
}

/// `_body`: a JSON object body (Content-Type application/json, else 415).
fn body(headers: &HeaderMap, raw: &[u8], required: &[(&str, &str)]) -> Result<Map<String, Value>, ApiError> {
    let ctype = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if ctype != "application/json" {
        return Err(ApiError::with(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported content type",
            json!({"hint": "send the body with Content-Type: application/json"}),
        ));
    }
    let v: Value = serde_json::from_slice(raw)
        .map_err(|_| bad("invalid JSON body", "send a JSON object with Content-Type JSON"))?;
    let Value::Object(o) = v else {
        return Err(bad("body must be a JSON object", "send a JSON object, e.g. {...}"));
    };
    for (key, typ) in required {
        let ok = matches!(
            (*typ, o.get(*key)),
            ("str", Some(Value::String(_))) | ("bool", Some(Value::Bool(_)))
        ) || (*typ == "int" && o.get(*key).is_some_and(is_int));
        if !ok {
            return Err(bad(
                &format!("missing or invalid field '{key}'"),
                &format!("'{key}' is required and must be a {typ}"),
            ));
        }
    }
    Ok(o)
}

/// `isinstance(v, int)` in Python: an integer, or a bool (a Python int).
pub(crate) fn is_int(v: &Value) -> bool {
    v.is_i64() || v.is_u64() || v.is_boolean()
}

/// An `int` field as Python reads it (`True` is 1).
pub(crate) fn int_of(v: &Value) -> i64 {
    match v {
        Value::Bool(b) => i64::from(*b),
        _ => v.as_i64().unwrap_or_default(),
    }
}

/// `_optional`: `body[key]` when present and not null; it must then be a `typ`.
fn optional<'a>(b: &'a Map<String, Value>, key: &str, typ: &str) -> Result<Option<&'a Value>, ApiError> {
    match b.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let ok = match typ {
                "str" => v.is_string(),
                "bool" => v.is_boolean(),
                _ => true,
            };
            if ok {
                Ok(Some(v))
            } else {
                Err(bad(
                    &format!("invalid field '{key}'"),
                    &format!("'{key}' must be a {typ} or null"),
                ))
            }
        }
    }
}

fn opt_str<'a>(b: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, ApiError> {
    Ok(optional(b, key, "str")?.and_then(Value::as_str))
}

async fn run(api: &Api, f: impl FnOnce(&App) -> tn_app::Result<Value> + Send + 'static) -> ApiResult {
    Ok(axum::Json(api.app.blocking(f).await?))
}

/// A route's query string.
pub(crate) type Params = std::collections::HashMap<String, String>;

/// `{wid}` of a route under `/api/w/{wid}`: the workspace it acts in (the URL names it).
pub(crate) struct Wid(pub tn_model::ids::WorkspaceId);

/// `{id}` of an object route (the object it acts on).
pub(crate) struct Id(pub String);

async fn path_param<S: Send + Sync>(parts: &mut Parts, state: &S, name: &str) -> Result<String, ApiError> {
    let Path(params) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.body_text()))?;
    params
        .get(name)
        .cloned()
        .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("route without {{{name}}}")))
}

impl<S: Send + Sync> FromRequestParts<S> for Wid {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        // a {wid} that is not a workspace id names no workspace (as an unknown one: 404)
        let w = path_param(parts, state, "wid").await?;
        tn_model::ids::WorkspaceId::parse(&w)
            .map(Wid)
            .map_err(|_| AppError::not_found(format!("workspace {w} not found")).into())
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Id {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Ok(Id(path_param(parts, state, "id").await?))
    }
}

/// [`home_of`] from a route (the lookup reads stores: a blocking thread).
pub(crate) async fn home_async(api: &Api, wid: &str, id: &str, what: &'static str) -> Result<String, ApiError> {
    let (wid, id) = (wid.to_string(), id.to_string());
    Ok(api.app.blocking(move |app| home_of(app, &wid, &id, what)).await?)
}

/// The object-in-workspace check: `id` must be in `wid` (the route's). 404 when it is nowhere,
/// 409 WrongWorkspace (naming its workspace) when it is in another.
pub(crate) fn home_of(app: &App, wid: &str, id: &str, what: &str) -> tn_app::Result<String> {
    tn_app::scope::home(app, &tn_app::scope::Scope::explicit(wid), id, what)
}

pub fn router(api: Api, ui: Ui) -> Router {
    let mut mcp_config = StreamableHttpServerConfig::default();
    // The UI's e2e helper and Claude Code speak 2025-06-18 with Mcp-Session-Id: keep sessions.
    // (rmcp negotiates the protocol revision; nothing here pins one, card dovc.)
    mcp_config.legacy_session_mode = true;
    // no SSE priming event before the result: clients read the response from the first `data:`
    mcp_config.sse_retry = None;
    mcp_config.allowed_hosts = api.allowed_hosts.iter().cloned().collect();
    mcp_config.allowed_origins = api
        .allowed_hosts
        .iter()
        .map(|h| h.trim_matches(['[', ']']))
        .map(|h| {
            if h.contains(':') {
                format!("[{h}]")
            } else {
                h.to_string()
            }
        })
        .flat_map(|h| [format!("http://{h}:*"), format!("https://{h}:*")])
        .collect();
    let mut sessions = LocalSessionManager::default();
    sessions.session_config.sse_retry = None;
    let server = TnServer::new(api.app.clone());
    let mcp = StreamableHttpService::new(move || Ok(server.clone()), Arc::new(sessions), mcp_config);

    let scoped = Router::new()
        .route("/snapshot", get(snapshot))
        .route("/events", get(list_events))
        .route("/panels", get(list_panels))
        .route("/code", get(code_list))
        .route("/code/{id}", get(code_get))
        .route("/code/{id}/rerun", post(code_rerun))
        .route("/panels/{id}/close", post(panel_close))
        .route("/panels/{id}/reopen", post(panel_reopen))
        .route("/panels/{id}/promote", post(panel_promote))
        .route("/hypotheses/{id}/status", post(hypothesis_status))
        .route("/hypotheses/{id}/hidden", post(hypothesis_hidden))
        .route("/findings/{id}/verdict", post(finding_verdict))
        .route("/highlights", post(highlight_create))
        .route("/highlights/{id}/clear", post(highlight_clear))
        .route("/query", post(query))
        .route("/render-report", post(render_report))
        .route("/query-distribution", post(query_distribution))
        .merge(panel_data::routes())
        .merge(panel_routes::routes())
        .merge(compute_routes::routes())
        .merge(catalog_routes::scoped())
        .merge(retro_routes::scoped())
        .merge(group_routes::routes())
        .merge(thread_routes::routes());
    let routes = Router::new()
        .route("/api/health", get(health))
        .route("/api/workspaces", get(workspaces_list).post(workspaces_create))
        .route("/api/workspaces/{id}/update", post(workspaces_update))
        .route("/api/workspaces/{id}/delete", post(workspaces_delete))
        .route("/api/workspaces/{id}/close", post(workspaces_close))
        .route("/api/workspaces/{id}/reopen", post(workspaces_reopen))
        .route("/api/objects/{id}", get(object_locate))
        .route("/api/sources", get(list_sources))
        .route("/api/channel/claim", post(channel_claim))
        .route("/api/channel/status", get(channel_status))
        .route("/api/channel/sessions", get(channel_sessions))
        .route("/ws", any(sockets::events))
        .route("/ws/bridge", any(sockets::bridge))
        .merge(catalog_routes::routes())
        .merge(retro_routes::routes())
        .nest("/api/w/{wid}", scoped)
        .route("/api/{*rest}", any(unknown_route))
        .nest_service("/mcp", mcp)
        .with_state(api.clone());
    let routes = routes.fallback(statics::serve).layer(axum::Extension(Arc::new(ui)));
    routes
        .layer(middleware::from_fn(cancel_scope))
        .layer(middleware::from_fn_with_state(api, host_guard))
}

/// Spec 2.4: a closed HTTP request (its future dropped) cancels the compute call it waits on.
async fn cancel_scope(req: Request, next: Next) -> Response {
    let flag = tn_app::cancel::CancelFlag::new();
    let guard = flag.on_drop();
    let out = tn_app::cancel::scope(flag, next.run(req)).await;
    guard.disarm();
    out
}

fn host_name(authority: &str) -> String {
    let a = authority.trim().to_ascii_lowercase();
    if let Some(rest) = a.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("").to_string();
    }
    a.rsplit_once(':').map(|(h, _)| h.to_string()).unwrap_or(a)
}

/// TrustedHostMiddleware: a `Host` outside the allowed names is refused (DNS rebinding).
async fn host_guard(State(api): State<Api>, req: Request, next: Next) -> Response {
    let ok = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(|h| {
            let name = host_name(h);
            api.allowed_hosts
                .iter()
                .any(|a| a.trim_matches(['[', ']']).eq_ignore_ascii_case(&name))
        })
        .unwrap_or(false);
    if ok {
        next.run(req).await
    } else {
        (StatusCode::BAD_REQUEST, "Invalid host header").into_response()
    }
}

/// An `/api/` path no route serves: a JSON 404 (the UI's fallback serves only its own files).
async fn unknown_route() -> Response {
    ApiError::new(StatusCode::NOT_FOUND, "Not Found").into_response()
}

/// Whether `path` matches route pattern `pattern` (`{x}` = one segment).
pub fn matches(pattern: &str, path: &str) -> bool {
    let a: Vec<&str> = pattern.split('/').collect();
    let b: Vec<&str> = path.split('/').collect();
    a.len() == b.len() && a.iter().zip(&b).all(|(p, s)| p.starts_with('{') || p == s)
}

// handlers ---------------------------------------------------------------------------------

async fn health(State(api): State<Api>) -> ApiResult {
    run(&api, |app| app.health()).await
}

/// A body field passed through as the Python route passes it (`body[k] if k in body`): a
/// string, or null for the optional ones; any other type crashed the Python call.
fn passed_str(b: &Map<String, Value>, key: &str, nullable: bool) -> Result<Option<String>, ApiError> {
    match b.get(key) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(Value::Null) if nullable => Ok(None),
        Some(_) => Err(AppError::Internal(format!("{key} must be a string")).into()),
    }
}

/// `render_report`: whether a panel's draw went over the render budget (logged when it did).
async fn render_report(State(api): State<Api>, Wid(wid): Wid, headers: HeaderMap, raw: axum::body::Bytes) -> ApiResult {
    const RENDER_BUDGET_MS: f64 = 100.0;
    const RENDER_POINTS_PER_PX: f64 = 2.0;
    let b = body(&headers, &raw, &[])?;
    // a Python number (bool is an int there)
    let num = |k: &str| match b.get(k) {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::Bool(x)) => Some(f64::from(u8::from(*x))),
        _ => None,
    };
    let invalid = || {
        bad(
            "render_ms, points and width_px are required numbers",
            "send numeric render_ms, points and width_px",
        )
    };
    let width = num("width_px").ok_or_else(invalid)?;
    let limit = match num("height_px") {
        Some(h) if h > 0.0 => width * h / tn_model::distlod::PX_PER_CELL as f64,
        _ => RENDER_POINTS_PER_PX * width,
    };
    let render_ms = num("render_ms").ok_or_else(invalid)?;
    let exceeded = render_ms > RENDER_BUDGET_MS || num("points").ok_or_else(invalid)? > limit;
    if exceeded {
        let shown = serde_json::Value::Object(b.clone());
        tracing::warn!("render budget exceeded: {shown}");
        let object_id = b.get("panel").and_then(Value::as_str).map(str::to_string);
        let report = Value::Object(b);
        api.app
            .blocking(move |app| {
                // logged in the workspace the tab shows (the URL's)
                app.ws_tx_bookkeeping(&wid, |tx| {
                    app.log.append(
                        tx,
                        "user",
                        "render.budget_exceeded",
                        object_id.as_deref(),
                        json!({"report": report}),
                    )?;
                    Ok(())
                })
            })
            .await?;
    }
    Ok(axum::Json(json!({"budget_exceeded": exceeded})))
}

async fn query(State(api): State<Api>, Wid(wid): Wid, headers: HeaderMap, raw: axum::body::Bytes) -> ApiResult {
    let b = body(&headers, &raw, &[("expr", "str")])?;
    let mut q = tn_app::query::QueryArgs::new(b["expr"].as_str().unwrap_or_default());
    q.start = passed_str(&b, "start", true)?;
    q.end = passed_str(&b, "end", true)?;
    if let Some(s) = passed_str(&b, "step", false)? {
        q.step = s;
    }
    if let Some(s) = passed_str(&b, "source", false)? {
        q.source = s;
    }
    q.actor = "user".into();
    let out = tn_app::query::query(&api.app, &wid, q).await.map_err(|e| match e {
        AppError::NotFound(m) => AppError::Internal(m),
        other => other,
    })?;
    Ok(axum::Json(out))
}

async fn query_distribution(
    State(api): State<Api>,
    Wid(wid): Wid,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(&headers, &raw, &[("selector", "str")])?;
    let by: Vec<String> = match b.get("by") {
        None => vec![],
        Some(Value::Array(a)) if a.iter().all(Value::is_string) => {
            a.iter().filter_map(Value::as_str).map(String::from).collect()
        }
        Some(_) => return Err(bad("by must be a list of label names", r#"e.g. ["cloud_region"]"#)),
    };
    let d = tn_app::query::DistributionArgs {
        selector: b["selector"].as_str().unwrap_or_default().to_string(),
        by,
        start: passed_str(&b, "start", false)?.unwrap_or_else(|| "now-1h".into()),
        end: passed_str(&b, "end", false)?.unwrap_or_else(|| "now".into()),
        step: passed_str(&b, "step", false)?.unwrap_or_else(|| "auto".into()),
        source: passed_str(&b, "source", false)?.unwrap_or_else(|| "default".into()),
        actor: "user".into(),
    };
    let out = tn_app::query::query_distribution(&api.app, &wid, d)
        .await
        .map_err(|e| match e {
            AppError::NotFound(m) => AppError::Internal(m),
            other => other,
        })?;
    Ok(axum::Json(out))
}

async fn list_sources(State(api): State<Api>) -> ApiResult {
    run(&api, |app| Ok(json!({"sources": app.source_list()}))).await
}

/// `GET /api/w/{wid}/snapshot` (design section 8): rows and `seq` of one read transaction.
async fn snapshot(State(api): State<Api>, Wid(wid): Wid) -> ApiResult {
    run(&api, move |app| app.snapshot(&wid)).await
}

/// `GET /api/objects/{id}`: which workspace holds object `id` (a link copied wrongly, or a
/// panel promoted, opens where the object is).
async fn object_locate(State(api): State<Api>, Id(id): Id) -> ApiResult {
    run(&api, move |app| match tn_app::scope::locate(app, &id, None)? {
        Some(w) => Ok(json!({"id": id, "workspace_id": w})),
        None => Err(AppError::not_found(format!("{id} not found in any workspace"))),
    })
    .await
}

async fn workspaces_list(State(api): State<Api>, Query(q): Query<Params>) -> ApiResult {
    let closed = matches!(q.get("closed").map(String::as_str), Some("1" | "true"));
    run(&api, move |app| {
        let (_, rows, more) = app.workspace_list(None, closed, None)?;
        Ok(json!({
            "workspaces": rows.iter().map(tn_app::workspaces::WorkspaceInfo::to_json).collect::<Vec<_>>(),
            "more": more,
        }))
    })
    .await
}

async fn workspaces_create(State(api): State<Api>, headers: HeaderMap, raw: axum::body::Bytes) -> ApiResult {
    let b = body(&headers, &raw, &[("title", "str")])?;
    let title = b["title"].as_str().unwrap_or_default().to_string();
    let question = opt_str(&b, "question")?.map(String::from);
    // made for no agent; the tab that asked navigates to it
    run(&api, move |app| {
        Ok(Value::Object(app.workspace_create(
            None,
            &title,
            question.as_deref(),
            "user",
        )?))
    })
    .await
}

async fn workspaces_update(
    State(api): State<Api>,
    Path(id): Path<String>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(&headers, &raw, &[])?;
    let title = opt_str(&b, "title")?.map(String::from);
    let question = opt_str(&b, "question")?.map(String::from);
    run(&api, move |app| {
        Ok(app
            .workspace_update(&id, title.as_deref(), question.as_deref(), "user")?
            .to_json())
    })
    .await
}

async fn workspaces_delete(
    State(api): State<Api>,
    Path(id): Path<String>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(&headers, &raw, &[])?;
    let confirm = opt_str(&b, "confirm")?.map(String::from);
    run(&api, move |app| app.workspace_delete(&id, confirm.as_deref(), "user")).await
}

async fn workspaces_close(
    State(api): State<Api>,
    Path(id): Path<String>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    body(&headers, &raw, &[])?;
    run(&api, move |app| Ok(app.workspace_close(&id, "user")?.to_json())).await
}

async fn workspaces_reopen(
    State(api): State<Api>,
    Path(id): Path<String>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    body(&headers, &raw, &[])?;
    run(&api, move |app| Ok(app.workspace_reopen(&id, "user")?.to_json())).await
}

fn int_param(q: &std::collections::HashMap<String, String>, name: &str, default: i64) -> Result<i64, ApiError> {
    match q.get(name) {
        None => Ok(default),
        Some(raw) => raw.trim().parse().map_err(|_| {
            bad(
                &format!("{name} must be an integer"),
                &format!("pass ?{name}=<integer>"),
            )
        }),
    }
}

/// One workspace's events after `since` (seqs are per workspace).
async fn list_events(State(api): State<Api>, Wid(wid): Wid, Query(q): Query<Params>) -> ApiResult {
    let since = int_param(&q, "since", 0)?;
    let limit = int_param(&q, "limit", 1000)?.clamp(1, 1000);
    run(&api, move |app| {
        let batch = app.ws(&wid, |con| app.log.since(con, &wid, since, limit))?;
        let last = batch.last().map_or(since, |e| e.seq);
        Ok(json!({
            "workspace_id": wid,
            "events": batch.iter().map(|e| e.to_json()).collect::<Vec<_>>(),
            "last_seq": last,
        }))
    })
    .await
}

async fn list_panels(State(api): State<Api>, Wid(wid): Wid) -> ApiResult {
    run(&api, move |app| {
        let ps = app.ws(&wid, |con| tn_app::panels::list(con, false))?;
        Ok(Value::Array(ps.iter().map(|p| p.to_json()).collect()))
    })
    .await
}

async fn code_list(State(api): State<Api>, Wid(wid): Wid) -> ApiResult {
    run(&api, move |app| {
        Ok(Value::Array(
            app.code_list(&wid)?
                .iter()
                .map(tn_app::workspaces::code_brief)
                .collect(),
        ))
    })
    .await
}

/// A code node in full (code, streams, traceback, outputs) for the UI; read-only.
async fn code_get(State(api): State<Api>, Wid(wid): Wid, Id(id): Id) -> ApiResult {
    run(&api, move |app| app.code_get(&home_of(app, &wid, &id, "code")?, &id)).await
}

/// A finished node's code again on the same inputs: a NEW node (rerun_of). Blocks until the run
/// ends; the answer is the full new node. No compute install: 409 compute_unavailable.
async fn code_rerun(
    State(api): State<Api>,
    Wid(wid): Wid,
    Id(id): Id,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    body(&headers, &raw, &[])?;
    run(&api, move |app| {
        app.code_rerun(&home_of(app, &wid, &id, "code")?, &id, None, "user")
    })
    .await
}

/// `_validated`: a body field pydantic refuses (422).
fn unprocessable() -> ApiError {
    ApiError::with(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid request body",
        json!({"hint": "fix the listed fields; unknown fields are rejected"}),
    )
}

/// pydantic's 422 for one field: `{error, hint, issues: [{loc, msg}]}`.
fn unprocessable_field(field: &str, msg: &str) -> ApiError {
    ApiError::with(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid request body",
        json!({"hint": "fix the listed fields; unknown fields are rejected",
               "issues": [{"loc": [field], "msg": msg}]}),
    )
}

/// `isinstance(body[key], str)` for an optional field that, when present and not null, must
/// be a string (Python's check: "invalid field 'k'", "'k' must be a string").
fn opt_text(b: &Map<String, Value>, key: &str) -> Result<Option<String>, ApiError> {
    match b.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(bad(
            &format!("invalid field '{key}'"),
            &format!("'{key}' must be a string"),
        )),
    }
}

async fn hypothesis_status(
    State(api): State<Api>,
    Wid(wid): Wid,
    Id(id): Id,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(&headers, &raw, &[("status", "str")])?;
    let note = opt_text(&b, "note")?;
    let status = b["status"].as_str().unwrap_or_default().to_string();
    if !tn_app::evidence::STATUSES.contains(&status.as_str()) {
        return Err(unprocessable());
    }
    run(&api, move |app| {
        app.hypothesis_status(
            &home_of(app, &wid, &id, "hypothesis")?,
            &id,
            &status,
            "user",
            note.as_deref(),
            None,
            None,
        )
    })
    .await
}

async fn hypothesis_hidden(
    State(api): State<Api>,
    Wid(wid): Wid,
    Id(id): Id,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(&headers, &raw, &[("hidden", "bool")])?;
    let reason = opt_text(&b, "reason")?;
    let hidden = b["hidden"].as_bool().unwrap_or_default();
    run(&api, move |app| {
        app.hypothesis_hide(
            &home_of(app, &wid, &id, "hypothesis")?,
            &id,
            hidden,
            "user",
            reason.as_deref(),
        )
    })
    .await
}

async fn finding_verdict(
    State(api): State<Api>,
    Wid(wid): Wid,
    Id(id): Id,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(&headers, &raw, &[("verdict", "str")])?;
    let comment = opt_text(&b, "comment")?;
    let verdict = b["verdict"].as_str().unwrap_or_default().to_string();
    if !["accepted", "rejected", "needs-more"].contains(&verdict.as_str()) {
        return Err(unprocessable_field(
            "verdict",
            "Input should be 'accepted', 'rejected' or 'needs-more'",
        ));
    }
    run(&api, move |app| {
        app.finding_verdict(
            &home_of(app, &wid, &id, "finding")?,
            &id,
            &verdict,
            "user",
            comment.as_deref(),
        )
    })
    .await
}

async fn highlight_create(
    State(api): State<Api>,
    Wid(wid): Wid,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    let b = body(&headers, &raw, &[("object", "str")])?;
    let note = opt_text(&b, "note")?;
    let object = b["object"].as_str().unwrap_or_default().to_string();
    run(&api, move |app| {
        // user pins stay until the user clears them
        app.highlight(
            &home_of(app, &wid, &object, "object")?,
            &object,
            "user",
            note.as_deref(),
            None,
        )?;
        Ok(json!({"ok": true}))
    })
    .await
}

async fn highlight_clear(
    State(api): State<Api>,
    Wid(wid): Wid,
    Id(id): Id,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    body(&headers, &raw, &[])?;
    run(&api, move |app| {
        app.unhighlight(&home_of(app, &wid, &id, "object")?, &id, "user")?;
        Ok(json!({"ok": true}))
    })
    .await
}

async fn panel_close(
    State(api): State<Api>,
    Wid(wid): Wid,
    Id(id): Id,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    body(&headers, &raw, &[])?;
    run(&api, move |app| {
        Ok(app
            .close_panel(&home_of(app, &wid, &id, "panel")?, &id, "user")?
            .to_json())
    })
    .await
}

async fn panel_reopen(
    State(api): State<Api>,
    Wid(wid): Wid,
    Id(id): Id,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    body(&headers, &raw, &[])?;
    run(&api, move |app| {
        Ok(app
            .reopen_panel(&home_of(app, &wid, &id, "panel")?, &id, "user")?
            .to_json())
    })
    .await
}

async fn panel_promote(
    State(api): State<Api>,
    Wid(wid): Wid,
    Id(id): Id,
    Query(q): Query<Params>,
    headers: HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult {
    body(&headers, &raw, &[])?;
    run(&api, move |app| {
        // a Charts panel (of {wid}) into a new investigation (or `?into=`): the tab then
        // navigates to the answer's workspace
        home_of(app, &wid, &id, "panel")?;
        let into = q.get("into").map(String::as_str).filter(|w| !w.is_empty());
        let (mut out, panel) = app.workspace_promote(None, &id, into, "user")?;
        out.insert("panel".into(), json!(panel));
        Ok(Value::Object(out))
    })
    .await
}

async fn channel_claim(State(api): State<Api>, headers: HeaderMap, raw: axum::body::Bytes) -> ApiResult {
    let b = body(&headers, &raw, &[("consumer", "str")])?;
    let consumer = b["consumer"].as_str().unwrap_or_default().to_string();
    run(&api, move |app| app.claim(&consumer)).await
}

/// A consumer's presence, and the delivery state of `?workspace=` (seqs are per workspace):
/// `bound` (who its messages go to), `delivered_up_to` (the last message any agent got; 0
/// without a workspace) and `undelivered` (the messages up to it none did).
async fn channel_status(State(api): State<Api>, Query(q): Query<Params>) -> ApiResult {
    let consumer = q.get("consumer").cloned().unwrap_or_else(|| UI_CONSUMER.to_string());
    let wid = q.get("workspace").filter(|w| !w.is_empty()).cloned();
    run(&api, move |app| {
        let frame = app.presence_frame(&consumer, wid.as_deref())?;
        Ok(json!({
            "channel_active": frame["status"] == "live",
            "status": frame["status"],
            "mode": frame["mode"],
            "workspace_id": frame["workspace_id"],
            "delivered_up_to": frame["delivered_up_to"],
            "undelivered": frame["undelivered"],
            "bound": frame["bound"],
        }))
    })
    .await
}

async fn channel_sessions(State(api): State<Api>) -> ApiResult {
    Ok(axum::Json(json!({"sessions": api.app.presence.sessions()})))
}

/// The presence frame of a UI tab subscribed to `wid` (None: to no workspace).
pub(crate) fn ui_presence_frame(app: &App, wid: Option<&str>) -> tn_app::Result<Value> {
    let mut frame = app.presence_frame(UI_CONSUMER, wid)?;
    frame["sessions"] = json!(app.presence.sessions());
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_patterns_match_one_segment() {
        assert!(matches("/api/panels/{id}/data", "/api/panels/p1/data"));
        assert!(!matches("/api/panels/{id}/data", "/api/panels/p1/x/data"));
    }
}
