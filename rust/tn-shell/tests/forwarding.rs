//! The front MCP server over a stub daemon (69ix.13): a client's cancellation reaches the daemon,
//! a change of the daemon's tools reaches the client as `tools/list_changed`, and a daemon that
//! is gone is revived for the next call.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientConfig, ContentBlock, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ClientHandler, ErrorData as McpError, RoleClient, RoleServer, ServerHandler, ServiceExt};
use tn_shell::mcp::ShellHandler;
use tn_shell::upstream::{Revive, Upstream};
use tokio::sync::{Notify, mpsc};

const WAIT: Duration = Duration::from_secs(10);

fn tool(name: &'static str) -> Tool {
    Tool::new(name, "a stub tool", Arc::new(serde_json::Map::new()))
}

/// The daemon's MCP endpoint: `wait` runs until cancelled, `echo` answers at once.
#[derive(Clone)]
struct Stub {
    tools: Arc<Mutex<Vec<Tool>>>,
    started: mpsc::UnboundedSender<()>,
    cancelled: Arc<Notify>,
}

impl ServerHandler for Stub {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(self.tools.lock().unwrap().clone()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        if request.name == "wait" {
            let _ = self.started.send(());
            tokio::select! {
                () = context.ct.cancelled() => self.cancelled.notify_one(),
                () = tokio::time::sleep(Duration::from_secs(60)) => {}
            }
        }
        Ok(CallToolResult::success(vec![ContentBlock::text(format!("{} done", request.name))]).into())
    }
}

struct Daemon {
    url: String,
    stub: Stub,
    started: mpsc::UnboundedReceiver<()>,
}

async fn daemon() -> Daemon {
    let (tx, started) = mpsc::unbounded_channel();
    let stub = Stub {
        tools: Arc::new(Mutex::new(vec![tool("wait"), tool("echo")])),
        started: tx,
        cancelled: Arc::new(Notify::new()),
    };
    let service = {
        let stub = stub.clone();
        StreamableHttpService::new(
            move || Ok(stub.clone()),
            Arc::new(LocalSessionManager::default()),
            StreamableHttpServerConfig::default(),
        )
    };
    let app = axum::Router::new().nest_service("/mcp", service);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    Daemon { url, stub, started }
}

/// Claude Code's side of the bridge: counts `tools/list_changed`.
#[derive(Clone, Default)]
struct Client {
    list_changed: Arc<Notify>,
}

impl ClientHandler for Client {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::default()
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        self.list_changed.notify_one();
    }
}

/// A client session on the front (as `tn-shell bridge` serves it on stdio).
async fn front(upstream: Arc<Upstream>, client: Client) -> rmcp::service::RunningService<RoleClient, Client> {
    let (a, b) = tokio::io::duplex(1 << 16);
    let handler = ShellHandler::new(upstream, None, "test-front");
    tokio::spawn(async move {
        let server = handler.serve(a).await.unwrap();
        let _ = server.waiting().await;
    });
    client.serve(b).await.unwrap()
}

fn call(name: &'static str) -> CallToolRequestParams {
    CallToolRequestParams::new(name)
}

fn text(r: &CallToolResult) -> String {
    serde_json::to_value(&r.content).unwrap()[0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn a_cancelled_call_is_cancelled_on_the_daemon() {
    let mut d = daemon().await;
    let up = Upstream::new(&d.url);
    let session = front(up, Client::default()).await;
    let peer = session.peer().clone();
    // the client gives up on its call: rmcp sends notifications/cancelled for it
    let pending = tokio::spawn(async move { peer.call_tool(call("wait")).await });
    tokio::time::timeout(WAIT, d.started.recv()).await.unwrap();
    pending.abort();
    tokio::time::timeout(WAIT, d.stub.cancelled.notified())
        .await
        .expect("the daemon never saw the cancellation");
    // and the session still works
    let r = session.peer().call_tool(call("echo")).await.unwrap();
    assert_eq!(text(&r), "echo done");
}

#[tokio::test]
async fn a_changed_tool_list_is_announced() {
    let d = daemon().await;
    let up = Upstream::new(&d.url);
    assert_eq!(up.refresh().await.len(), 2);
    let client = Client::default();
    let session = front(up.clone(), client.clone()).await;
    assert_eq!(session.peer().list_all_tools().await.unwrap().len(), 2);
    // the same list again: nothing to announce
    up.refresh().await;
    d.stub.tools.lock().unwrap().push(tool("new"));
    up.refresh().await;
    tokio::time::timeout(WAIT, client.list_changed.notified())
        .await
        .expect("no tools/list_changed");
    let names: Vec<String> = session
        .peer()
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert_eq!(names, ["wait", "echo", "new"]);
}

#[tokio::test]
async fn a_daemon_that_is_down_is_revived_for_the_next_call() {
    let revivals = Arc::new(AtomicUsize::new(0));
    let daemons = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let revive: Revive = {
        let (revivals, daemons) = (revivals.clone(), daemons.clone());
        Box::new(move || {
            let (revivals, daemons) = (revivals.clone(), daemons.clone());
            Box::pin(async move {
                revivals.fetch_add(1, Ordering::SeqCst);
                let d = daemon().await;
                let url = d.url.clone();
                daemons.lock().await.push(d); // keep it serving
                Ok(url)
            })
        })
    };
    // nothing listens on the discard port
    let up = Upstream::with_revive("http://127.0.0.1:9", Some(revive));
    let session = front(up.clone(), Client::default()).await;
    let r = session.peer().call_tool(call("echo")).await.unwrap();
    assert_eq!(text(&r), "echo done");
    assert_eq!(revivals.load(Ordering::SeqCst), 1);
    assert_ne!(up.daemon_url(), "http://127.0.0.1:9");
    // up now: no second revival
    session.peer().call_tool(call("echo")).await.unwrap();
    assert_eq!(revivals.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn without_revive_a_daemon_that_is_down_is_an_error_result() {
    let up = Upstream::new("http://127.0.0.1:9");
    let session = front(up, Client::default()).await;
    let r = session.peer().call_tool(call("echo")).await.unwrap();
    assert_eq!(r.is_error, Some(true));
    assert!(text(&r).starts_with("daemon unreachable"), "{}", text(&r));
}
