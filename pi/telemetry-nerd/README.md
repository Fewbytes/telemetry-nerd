# telemetry-nerd pi extension

Install as a pi package from this directory (`pi install ./pi/telemetry-nerd`). It needs
`telemetry-nerd` on PATH (or `TN_DAEMON_URL` pointing at a running daemon) and the telemetry-nerd MCP
server configured for the agent, whose `reply` tool answers user threads.

- `session_start`: runs `telemetry-nerd ensure`, then holds `/ws/bridge?consumer=pi-<session id>`.
  Delivered events enter the session as a `telemetry-nerd-ui-events` message (steering a running
  turn, or starting one when idle).
- `before_agent_start`: while the socket is not up, claims pending events over
  `/api/channel/claim` (hook mode) and adds them to the run.
- Consumers are `pi-<session id>` (override: `TN_CONSUMER`), so a pi and a Claude Code session on one
  workspace keep separate cursors and never take each other's events.
- Workspaces: the daemon binds each agent to its own workspace by the `X-TN-Agent` header its MCP
  client sends, else by the MCP session id. Claude Code's `tn-shell` sends `claude-<session>`;
  this extension does not own pi's MCP client, so pi sessions are known by their MCP session id
  (deliveries to `pi-<session>` are then prefixed with the workspace they come from). Configure
  `X-TN-Agent: pi-<session id>` on the MCP server where pi allows per-session headers.
