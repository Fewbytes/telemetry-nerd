//! The front MCP server: tools come from the Python daemon, calls are forwarded to it.
//!
//! Used for both transports: streamable HTTP at `/mcp` (`serve`) and stdio (`bridge`).

use std::sync::Arc;

use rmcp::model::CallToolResponse;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, Implementation, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};

use crate::upstream::Upstream;

/// Called with the session's peer once a client is initialized (bridge: channel delivery).
pub type OnSession = Arc<dyn Fn(rmcp::Peer<RoleServer>) + Send + Sync>;

#[derive(Clone)]
pub struct ShellHandler {
    upstream: Arc<Upstream>,
    instructions: Option<String>,
    experimental: Option<rmcp::model::ExperimentalCapabilities>,
    on_session: Option<OnSession>,
    name: &'static str,
}

impl ShellHandler {
    pub fn new(upstream: Arc<Upstream>, instructions: Option<String>, name: &'static str) -> Self {
        Self {
            upstream,
            instructions,
            experimental: None,
            on_session: None,
            name,
        }
    }

    pub fn with_experimental(mut self, caps: rmcp::model::ExperimentalCapabilities) -> Self {
        self.experimental = Some(caps);
        self
    }

    pub fn with_on_session(mut self, f: OnSession) -> Self {
        self.on_session = Some(f);
        self
    }
}

impl ServerHandler for ShellHandler {
    fn get_info(&self) -> ServerConfig {
        let mut caps = ServerCapabilities::builder().enable_tools().build();
        caps.experimental = self.experimental.clone();
        let mut info =
            ServerConfig::new(caps).with_server_info(Implementation::new(self.name, env!("CARGO_PKG_VERSION")));
        if let Some(i) = &self.instructions {
            info = info.with_instructions(i.clone());
        }
        info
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
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let result = match self.upstream.call(request).await {
            Ok(r) => r,
            Err(e) => CallToolResult::error(vec![ContentBlock::text(format!(
                "daemon unreachable: {e} (hint: is the daemon running? calls succeed once it is back, \
                 no restart needed)"
            ))]),
        };
        Ok(result.into())
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        if let Some(f) = &self.on_session {
            f(context.peer.clone());
        }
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
