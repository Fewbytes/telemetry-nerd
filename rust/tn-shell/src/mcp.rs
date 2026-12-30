//! The front MCP server: tools come from the daemon, calls are forwarded to it.
//!
//! Used for both transports: streamable HTTP at `/mcp` (`serve`) and stdio (`bridge`).
//!
//! 69ix.13: a client's `notifications/cancelled` drops the forwarded call, which tells the daemon
//! in turn (rmcp sends `notifications/cancelled` for an abandoned request; the daemon stops the
//! compute call); a change of the daemon's tool list reaches the client as
//! `notifications/tools/list_changed`. Progress is not forwarded: the daemon sends none.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rmcp::model::CallToolResponse;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, Implementation, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};

use crate::upstream::Upstream;

#[derive(Clone)]
pub struct ShellHandler {
    upstream: Arc<Upstream>,
    instructions: Option<String>,
    name: &'static str,
    /// `serve`: an upstream per `X-TN-Agent` a client sends, so each client's calls reach the
    /// daemon as that agent (one shared upstream would speak for all of them as one)
    per_agent: Option<Arc<Mutex<PerAgent>>>,
}

/// `X-TN-Agent` -> the upstream speaking as it.
type PerAgent = HashMap<String, Arc<Upstream>>;

impl ShellHandler {
    pub fn new(upstream: Arc<Upstream>, instructions: Option<String>, name: &'static str) -> Self {
        Self {
            upstream,
            instructions,
            name,
            per_agent: None,
        }
    }

    /// The `serve` front's handler: a client's `X-TN-Agent` is passed on.
    pub fn front(upstream: Arc<Upstream>, instructions: Option<String>, name: &'static str) -> Self {
        Self {
            per_agent: Some(Default::default()),
            ..Self::new(upstream, instructions, name)
        }
    }

    fn upstream_for(&self, context: &RequestContext<RoleServer>) -> Arc<Upstream> {
        let Some(map) = &self.per_agent else {
            return self.upstream.clone();
        };
        let agent = context
            .extensions
            .get::<http::request::Parts>()
            .and_then(|p| p.headers.get("x-tn-agent"))
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let Some(agent) = agent else {
            return self.upstream.clone();
        };
        let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
        g.entry(agent.to_string())
            .or_insert_with(|| self.upstream.as_agent(agent))
            .clone()
    }
}

impl ServerHandler for ShellHandler {
    fn get_info(&self) -> ServerConfig {
        let caps = ServerCapabilities::builder()
            .enable_tools()
            .enable_tool_list_changed()
            .build();
        let mut info =
            ServerConfig::new(caps).with_server_info(Implementation::new(self.name, env!("CARGO_PKG_VERSION")));
        if let Some(i) = &self.instructions {
            info = info.with_instructions(i.clone());
        }
        info
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        let mut changes = self.upstream.subscribe();
        changes.mark_unchanged(); // the client lists the tools next anyway
        let peer = context.peer;
        tokio::spawn(async move {
            while changes.changed().await.is_ok() {
                if peer.is_transport_closed() || peer.notify_tool_list_changed().await.is_err() {
                    break;
                }
            }
        });
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(self.upstream.tools().await))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let name = request.name.to_string();
        let upstream = self.upstream_for(&context);
        let result = tokio::select! {
            r = upstream.call(request) => match r {
                Ok(r) => r,
                Err(e) => CallToolResult::error(vec![ContentBlock::text(format!(
                    "daemon unreachable: {e} (hint: is the daemon running? calls succeed once it is back, \
                     no restart needed)"
                ))]),
            },
            // dropping the forwarded call cancels it on the daemon
            () = context.ct.cancelled() => {
                CallToolResult::error(vec![ContentBlock::text(format!("{name} was cancelled"))])
            }
        };
        Ok(result.into())
    }
}

#[cfg(test)]
mod tests {
    use rmcp::model::CallToolRequestParams;

    #[test]
    fn forwarded_arguments_keep_their_key_order() {
        // plot_data's series order is the caller's: a sorted map would reorder "2024" after "2023"
        let raw = r#"{"name":"plot_data","arguments":{"data":{"2024 / 2021":[1],"2023 / 2021":[2]},"b":1,"a":2}}"#;
        let p: CallToolRequestParams = serde_json::from_str(raw).unwrap();
        assert_eq!(
            serde_json::to_string(&p.arguments).unwrap(),
            r#"{"data":{"2024 / 2021":[1],"2023 / 2021":[2]},"b":1,"a":2}"#
        );
    }
}
