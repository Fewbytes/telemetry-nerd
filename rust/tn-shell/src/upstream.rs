//! The daemon's MCP endpoint (`<daemon>/mcp`), seen as an MCP client.
//!
//! One persistent streamable-HTTP session is shared by every front session. The tool list is
//! fetched from the daemon, so tool schemas stay single-source; calls are forwarded verbatim. The
//! session is lazy and reconnecting: a daemon that is down at startup gives an empty tool list
//! and typed errors, and the next listing or call retries.
//!
//! 69ix.13: the tool list is re-fetched whenever a new session replaces a lost one (the daemon
//! restarted, maybe as another version) and on [`Upstream::refresh`]; a change bumps a watch
//! that the front's sessions turn into `notifications/tools/list_changed`. With a [`Revive`] (the
//! bridge when it autostarted the daemon), a call that cannot connect first brings the daemon
//! back (`ensure_daemon`), then connects to wherever it now listens.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::BoxFuture;
use rmcp::model::{CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation, Tool};
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::{RoleClient, ServiceExt};
use tokio::sync::{Mutex, RwLock, watch};

type Session = RunningService<RoleClient, ClientConfig>;

/// Brings the daemon back up and returns its URL (the bridge's `ensure_daemon`).
pub type Revive = Box<dyn Fn() -> BoxFuture<'static, Result<String, String>> + Send + Sync>;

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
    daemon_url: std::sync::Mutex<String>,
    session: Mutex<Option<Arc<Session>>>,
    /// A session was established before: the next new one is a reconnect.
    connected: AtomicBool,
    tools: RwLock<Vec<Tool>>,
    /// Bumped when the tool list changes.
    tools_changed: watch::Sender<u64>,
    instructions: RwLock<Option<String>>,
    revive: Option<Revive>,
    /// One revival at a time.
    reviving: Mutex<()>,
    /// The `X-TN-Agent` its calls carry: the session's (the stdio bridge), or none (the `serve`
    /// front, which serves several clients: its own environment's session id is none of theirs)
    agent: Option<String>,
}

impl Upstream {
    pub fn new(daemon_url: &str) -> Arc<Self> {
        Self::with_revive(daemon_url, None)
    }

    pub fn with_revive(daemon_url: &str, revive: Option<Revive>) -> Arc<Self> {
        Self::build(daemon_url, revive, None)
    }

    /// The stdio bridge's upstream: its calls carry this session's agent id ([`agent_id`]).
    pub fn for_session(daemon_url: &str, revive: Option<Revive>) -> Arc<Self> {
        Self::build(daemon_url, revive, agent_id())
    }

    /// Another upstream to the same daemon whose calls carry `agent` (the `serve` front, for one
    /// of its clients).
    pub fn as_agent(&self, agent: &str) -> Arc<Self> {
        Self::build(&self.daemon_url(), None, Some(agent.to_string()))
    }

    fn build(daemon_url: &str, revive: Option<Revive>, agent: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            daemon_url: std::sync::Mutex::new(daemon_url.trim_end_matches('/').to_string()),
            session: Mutex::new(None),
            connected: AtomicBool::new(false),
            tools: RwLock::new(Vec::new()),
            tools_changed: watch::Sender::new(0),
            instructions: RwLock::new(None),
            revive,
            reviving: Mutex::new(()),
            agent,
        })
    }

    /// The daemon's URL (it changes only when a revived daemon answers elsewhere).
    pub fn daemon_url(&self) -> String {
        self.daemon_url.lock().expect("daemon_url").clone()
    }

    fn mcp_url(&self) -> String {
        format!("{}/mcp", self.daemon_url())
    }

    /// Changes of the tool list (the value is a generation counter).
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.tools_changed.subscribe()
    }

    async fn session(&self) -> Result<Arc<Session>, UpstreamError> {
        let mut slot = self.session.lock().await;
        if let Some(s) = slot.as_ref()
            && !s.is_closed()
        {
            return Ok(s.clone());
        }
        let mcp_url = self.mcp_url();
        let mut config =
            rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig::with_uri(mcp_url.as_str());
        if let Some(agent) = self.agent.as_deref() {
            // the daemon binds this session's workspace to it (design section 5), so a restarted
            // shell or daemon session of the same Claude Code session keeps its workspace
            if let (Ok(v), name) = (
                http::HeaderValue::from_str(agent),
                http::HeaderName::from_static("x-tn-agent"),
            ) {
                config = config.custom_headers([(name, v)].into_iter().collect());
            }
        }
        let transport = StreamableHttpClientTransport::from_config(config);
        let config = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("tn-shell", env!("CARGO_PKG_VERSION")),
        );
        let running = config
            .serve(transport)
            .await
            .map_err(|e| UpstreamError::Unavailable(format!("could not connect to {mcp_url}: {e}")))?;
        if let Some(info) = running.peer_info() {
            *self.instructions.write().await = info.instructions.clone();
        }
        if self.connected.swap(true, Ordering::Relaxed) {
            // a reconnect: the daemon restarted, perhaps another version with other tools
            match running.peer().list_all_tools().await {
                Ok(tools) => self.store_tools(tools).await,
                Err(e) => tracing::warn!("upstream: tools/list after reconnect failed ({e})"),
            }
        }
        let running = Arc::new(running);
        *slot = Some(running.clone());
        Ok(running)
    }

    async fn drop_session(&self) {
        self.session.lock().await.take();
    }

    async fn store_tools(&self, tools: Vec<Tool>) {
        let mut cached = self.tools.write().await;
        if *cached != tools {
            *cached = tools;
            self.tools_changed.send_modify(|g| *g += 1);
        }
    }

    /// Fetch the daemon's tool list, keeping the last-known list on failure.
    pub async fn refresh(&self) -> Vec<Tool> {
        match self.fetch_tools().await {
            Ok(tools) => {
                self.store_tools(tools.clone()).await;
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

    /// Bring the daemon back (see [`Revive`]). Runs on its own task, so a caller that gives up
    /// (a cancelled tool call) does not abandon a daemon half started.
    async fn revive(&self, revive: &Revive) -> Result<(), UpstreamError> {
        let _one = self.reviving.lock().await;
        tracing::warn!(
            "upstream: daemon at {} unreachable; starting it again",
            self.daemon_url()
        );
        let url = tokio::spawn(revive())
            .await
            .map_err(|e| UpstreamError::Unavailable(format!("daemon restart failed: {e}")))?
            .map_err(|e| UpstreamError::Unavailable(format!("daemon restart failed: {e}")))?;
        let url = url.trim_end_matches('/').to_string();
        let moved = {
            let mut cur = self.daemon_url.lock().expect("daemon_url");
            let moved = *cur != url;
            *cur = url;
            moved
        };
        if moved {
            self.drop_session().await;
        }
        Ok(())
    }

    /// Forward one call. A transport failure drops the session and retries once on a new one
    /// (the daemon may have restarted); a tool error from the daemon comes back as its result.
    /// With a [`Revive`], a daemon that cannot be reached is started again first (once per call).
    pub async fn call(&self, params: CallToolRequestParams) -> Result<CallToolResult, UpstreamError> {
        let mut last = String::new();
        let mut revived = false;
        let mut sent = 0;
        while sent < 2 {
            let s = match self.session().await {
                Ok(s) => s,
                Err(e) => match &self.revive {
                    Some(revive) if !revived => {
                        revived = true;
                        self.revive(revive).await?;
                        continue;
                    }
                    _ => return Err(e),
                },
            };
            sent += 1;
            match s.peer().call_tool(params.clone()).await {
                Ok(r) => return Ok(r),
                Err(rmcp::ServiceError::McpError(e)) => {
                    // JSON-RPC error from the daemon (unknown tool, bad arguments): not a transport
                    // failure, surface it as a tool error.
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

/// The agent this shell speaks for: its delivery consumer (`TN_CONSUMER`, else
/// `claude-<CLAUDE_CODE_SESSION_ID>`, the id Claude Code gives the session), so the session its
/// messages are routed to by binding is the one that claims them (design-docs/
/// workspace-scoping.md section 9). None outside a Claude Code session (the bare `claude`
/// consumer): the daemon then goes by the MCP session id.
pub fn agent_id() -> Option<String> {
    Some(crate::consumer()).filter(|c| c != "claude")
}
