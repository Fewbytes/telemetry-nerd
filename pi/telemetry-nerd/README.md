# telemetry-nerd pi extension

Install as a pi package from this directory (`pi install ./pi/telemetry-nerd`). It needs
`telemetry-nerd` on PATH (or `TN_DAEMON_URL` pointing at a running daemon). It registers the
telemetry-nerd MCP server itself (`pi.registerMcpServer("telemetry-nerd", ...)`, the daemon's `/mcp`),
whose `reply` tool answers user threads; leave it out of `mcp.json` (an `mcp.json` server of that
name takes precedence and sends no agent header).

- `session_start`: runs `telemetry-nerd ensure`, then holds `/ws/bridge?consumer=pi-<session id>`.
  Delivered events enter the session as a `telemetry-nerd-ui-events` message (steering a running
  turn, or starting one when idle).
- `before_agent_start`: while the socket is not up, claims pending events over
  `/api/channel/claim` (hook mode) and adds them to the run.
- Consumers are `pi-<session id>` (override: `TN_CONSUMER`), so a pi and a Claude Code session on one
  workspace keep separate cursors and never take each other's events.
- Workspaces: the daemon binds each agent to its own workspace by the `X-TN-Agent` header its MCP
  client sends. The registered server sends `X-TN-Agent: <consumer>` (`pi-<session id>`), so a
  session keeps its workspace across MCP reconnects and daemon restarts, and a delivery is prefixed
  with its workspace only when that is not the session's.