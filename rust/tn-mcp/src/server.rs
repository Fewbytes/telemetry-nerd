//! The MCP server (rmcp): tools/list from the registry, tools/call on a blocking thread.

use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use tn_app::{App, cancel};

#[derive(Clone)]
pub struct TnServer {
    app: Arc<App>,
}

impl TnServer {
    pub fn new(app: Arc<App>) -> TnServer {
        TnServer { app }
    }
}

impl ServerHandler for TnServer {
    fn get_info(&self) -> ServerConfig {
        let caps = ServerCapabilities::builder().enable_tools().build();
        ServerConfig::new(caps)
            .with_server_info(Implementation::new("telemetry-nerd", self.app.settings.version.clone()))
            .with_instructions(crate::INSTRUCTIONS.to_string())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(crate::registry().tools.clone()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let app = self.app.clone();
        let name = request.name.to_string();
        let args = request.arguments.unwrap_or_default();
        // spec 2.4: notifications/cancelled (or the request dropped) cancels a compute call in
        // flight; the call itself notices within 50 ms and tells the worker
        let flag = cancel::CancelFlag::new();
        let guard = flag.on_drop();
        let run = cancel::scope(flag.clone(), crate::call(app, &name, args));
        let out = tokio::select! {
            out = run => out,
            () = context.ct.cancelled() => {
                flag.cancel();
                rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(format!(
                    "{name} was cancelled"
                ))])
            }
        };
        guard.disarm();
        Ok(out.into())
    }
}
