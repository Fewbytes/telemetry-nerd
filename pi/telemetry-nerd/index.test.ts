import { afterEach, describe, expect, it, vi } from "vitest";
import telemetryNerd, { MCP_SERVER } from "./index.ts";

class FakeWebSocket {
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: (() => void) | null = null;
  constructor(readonly url: string) {}
  send(): void {}
  close(): void {}
}

function fakePi(ensureStdout: string, code = 0) {
  const handlers = new Map<string, (...args: unknown[]) => Promise<unknown>>();
  const registered: [string, unknown][] = [];
  const pi = {
    on: (event: string, handler: (...args: unknown[]) => Promise<unknown>) => void handlers.set(event, handler),
    exec: async () => ({ stdout: ensureStdout, code }),
    registerMcpServer: (name: string, config: unknown) => void registered.push([name, config]),
    sendMessage: () => undefined,
  };
  telemetryNerd(pi as never);
  const ctx = { sessionManager: { getSessionId: () => "s1" } };
  return { start: () => handlers.get("session_start")?.({}, ctx), registered, stop: handlers.get("session_shutdown") };
}

describe("session_start", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("registers the daemon's MCP server with the session's X-TN-Agent", async () => {
    vi.stubGlobal("WebSocket", FakeWebSocket);
    const pi = fakePi("Telemetry Nerd workspace: http://127.0.0.1:7777\n");
    await pi.start();
    expect(pi.registered).toEqual([
      [MCP_SERVER, { url: "http://127.0.0.1:7777/mcp", headers: { "X-TN-Agent": "pi-s1" } }],
    ]);
    await pi.stop?.();
  });

  it("registers nothing when the daemon is unavailable", async () => {
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const pi = fakePi("no daemon", 1);
    await pi.start();
    expect(pi.registered).toEqual([]);
  });
});
