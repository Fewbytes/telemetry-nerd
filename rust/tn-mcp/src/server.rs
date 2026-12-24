//! The MCP server (rmcp): tools/list from the registry, tools/call on a blocking thread.

use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use tn_app::App;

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
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let app = self.app.clone();
        let name = request.name.to_string();
        let args = request.arguments.unwrap_or_default();
        // stores are per thread: the call runs on a blocking thread, never across an await
        let result = tokio::task::spawn_blocking(move || crate::call(&app, &name, args))
            .await
            .map_err(|e| McpError::internal_error(format!("tool thread failed: {e}"), None))?;
        Ok(result.into())
    }
}
