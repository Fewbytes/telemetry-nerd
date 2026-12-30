import { execFileSync } from "node:child_process";
import { expect, test } from "./fixtures.js";
import { DAEMON, seedPanel, agent } from "./helpers.js";

/** A stand-in for the stdio bridge: holds /ws/bridge like `telemetry-nerd bridge` does. */
class FakeBridge {
  private ws: WebSocket;
  readonly deliveries: { workspace_id: string; up_to: number; content: string }[] = [];
  autoAck = true;

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.onmessage = (m) => {
      const frame = JSON.parse(String(m.data));
      if (frame.type !== "deliver") return;
      this.deliveries.push(frame);
      // seqs are per workspace: the ack names the delivery's
      if (this.autoAck) this.send({ type: "ack", workspace_id: frame.workspace_id, up_to: frame.up_to });
    };
  }

  static async open(): Promise<FakeBridge> {
    const ws = new WebSocket(`${DAEMON.replace("http", "ws")}/ws/bridge?consumer=claude`);
    await new Promise((resolve, reject) => {
      ws.onopen = resolve;
      ws.onerror = reject;
    });
    return new FakeBridge(ws);
  }

  send(frame: Record<string, unknown>): void {
    this.ws.send(JSON.stringify(frame));
  }

  close(): void {
    this.ws.close();
  }
}

test("pill follows the bridge: offline → connected → live (push) → offline", async ({ page }) => {
  await page.goto("/");
  const label = page.getByTestId("connection-label");
  await expect(label).toHaveText("Claude offline");

  await label.click();
  await expect(page.locator(".connection-detail")).not.toContainText("channel");

  const bridge = await FakeBridge.open();
  try {
    bridge.send({ type: "hello", mode: "hook" }); // what Claude Code's stdio bridge reports
    await expect(label).toHaveText("Claude connected");
    // push mode is the pi extension's; the daemon still distinguishes it
    bridge.send({ type: "mode", mode: "channel" });
    bridge.send({ type: "ready" });
    await expect(label).toHaveText(/^Claude live/); // plus the session id when one announces itself
  } finally {
    bridge.close();
  }
  await expect(label).toHaveText("Claude offline");
});

test("pill shows the daemon unreachable while the UI socket is down", async ({ page }) => {
  let refuse = false;
  const live: { close: () => Promise<void> }[] = [];
  await page.routeWebSocket(/\/ws(\?|$)/, (ws) => {
    if (refuse) {
      void ws.close();
      return;
    }
    ws.connectToServer();
    live.push(ws);
  });
  await page.goto("/");
  const label = page.getByTestId("connection-label");
  await expect(label).toHaveText("Claude offline");

  refuse = true;
  await Promise.all(live.map((ws) => ws.close())); // drop it; reconnects are refused
  await expect(label).toHaveText("Daemon unreachable");

  refuse = false; // the next 1 s reconnect gets through and presence comes back
  await expect(label).toHaveText("Claude offline", { timeout: 10_000 });
});

test("message status: queued → delivered → answered", async ({ page, request }) => {
  const panel = await seedPanel(request, "Does the message status track delivery?");
  const t = await (
    await request.post("/api/threads", { data: { text: "is this delivered?", anchor: panel.id } })
  ).json();
  const userMsg: string = t.messages[0].id;

  await page.goto("/");
  const status = page.getByTestId(`delivery-${userMsg}`);
  await expect(status).toHaveText("queued");

  // the UserPromptSubmit hook's claim (`telemetry-nerd pending`) is what delivers to Claude Code
  const bridge = await FakeBridge.open();
  try {
    bridge.send({ type: "hello", mode: "hook" });
    await expect(page.getByTestId("connection-label")).toHaveText("Claude connected");
    await expect(status).toHaveText("queued"); // a hook-mode bridge takes nothing by itself
    const claim = await (await request.post("/api/channel/claim", { data: { consumer: agent() } })).json();
    expect(claim.content).toContain("is this delivered?");
    await expect(status).toHaveText("processing");
    expect(bridge.deliveries).toEqual([]);
  } finally {
    bridge.close();
  }

  const args = JSON.stringify({ thread: t.id, text: "yes, it arrived" });
  execFileSync(
    "uv",
    ["run", "python", "scripts/mcp_call.py", "--url", `${DAEMON}/mcp`, "reply", args],
    { cwd: "..", encoding: "utf8" },
  );
  await expect(status).toHaveText("answered");
});
