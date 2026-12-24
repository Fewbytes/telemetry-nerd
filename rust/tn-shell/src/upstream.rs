//! The Python compute server's MCP endpoint (`<daemon>/mcp`), seen as an MCP client.
//!
//! One persistent streamable-HTTP session is shared by every front session (the Python
//! bridge opens a fresh one per call). The tool list is fetched from Python, so tool schemas
//! stay single-source; calls are forwarded verbatim. The session is lazy and reconnecting: a
//! daemon that is down at startup gives an empty tool list and typed errors, and the next
//! listing or call retries (mirrors the Python bridge's grd behaviour).

use std::sync::Arc;

use rmcp::model::{CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation, Tool};
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::{RoleClient, ServiceExt};
use tokio::sync::{Mutex, RwLock};

type Session = RunningService<RoleClient, ClientConfig>;

#[derive(Debug)]
pub enum UpstreamError {
    /// The daemon could not be reached (connect or transport failure).
    Unavailable(String),
}

impl std::error::Error for UpstreamError {}

impl std::fmt::Display for UpstreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpstreamError::Unavailable(m) => write!(f, "{m}"),
        }
    }
}

pub struct Upstream {
    mcp_url: String,
    session: Mutex<Option<Arc<Session>>>,
    tools: RwLock<Vec<Tool>>,
    instructions: RwLock<Option<String>>,
}

impl Upstream {
    pub fn new(daemon_url: &str) -> Arc<Self> {
        Arc::new(Self {
            mcp_url: format!("{}/mcp", daemon_url.trim_end_matches('/')),
            session: Mutex::new(None),
            tools: RwLock::new(Vec::new()),
            instructions: RwLock::new(None),
        })
    }

    async fn session(&self) -> Result<Arc<Session>, UpstreamError> {
        let mut slot = self.session.lock().await;
        if let Some(s) = slot.as_ref()
            && !s.is_closed()
        {
            return Ok(s.clone());
        }
        let transport = StreamableHttpClientTransport::from_uri(self.mcp_url.as_str());
        let config = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("tn-shell", env!("CARGO_PKG_VERSION")),
        );
        let running = config
            .serve(transport)
            .await
            .map_err(|e| UpstreamError::Unavailable(format!("could not connect to {}: {e}", self.mcp_url)))?;
        if let Some(info) = running.peer_info() {
            *self.instructions.write().await = info.instructions.clone();
        }
        let running = Arc::new(running);
        *slot = Some(running.clone());
        Ok(running)
    }

    async fn drop_session(&self) {
        self.session.lock().await.take();
    }

    /// Fetch the daemon's tool list, keeping the last-known list on failure.
    pub async fn refresh(&self) -> Vec<Tool> {
        match self.fetch_tools().await {
            Ok(tools) => {
                *self.tools.write().await = tools.clone();
                tools
            }
            Err(e) => {
                tracing::warn!("upstream: tool fetch failed ({e}); serving last-known tools");
                self.tools.read().await.clone()
            }
        }
    }

    async fn fetch_tools(&self) -> Result<Vec<Tool>, UpstreamError> {
        let s = self.session().await?;
        match s.peer().list_all_tools().await {
            Ok(t) => Ok(t),
            Err(e) => {
                self.drop_session().await;
                Err(UpstreamError::Unavailable(format!("tools/list failed: {e}")))
            }
        }
    }

    /// Cached tools; fetched on first use (and retried while empty).
    pub async fn tools(&self) -> Vec<Tool> {
        let cached = self.tools.read().await.clone();
        if cached.is_empty() {
            self.refresh().await
        } else {
            cached
        }
    }

    pub async fn instructions(&self) -> Option<String> {
        self.instructions.read().await.clone()
    }

    /// Forward one call. A transport failure drops the session and retries once on a new one
    /// (the daemon may have restarted); a tool error from Python comes back as its result.
    pub async fn call(&self, params: CallToolRequestParams) -> Result<CallToolResult, UpstreamError> {
        let mut last = String::new();
        for _attempt in 0..2 {
            let s = self.session().await?;
            match s.peer().call_tool(params.clone()).await {
                Ok(r) => return Ok(r),
                Err(rmcp::ServiceError::McpError(e)) => {
                    // JSON-RPC error from the daemon (unknown tool, bad arguments): not a transport
                    // failure, surface it as a tool error the way the Python bridge does.
                    let mut r = CallToolResult::error(vec![rmcp::model::ContentBlock::text(format!(
                        "{} (hint: the daemon rejected the call; check the arguments)",
                        e.message
                    ))]);
                    r.is_error = Some(true);
                    return Ok(r);
                }
                Err(e) => {
                    last = e.to_string();
                    self.drop_session().await;
                }
            }
        }
        Err(UpstreamError::Unavailable(last))
    }
}
