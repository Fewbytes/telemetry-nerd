import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError, fetchSnapshot, fetchWorkspaces, openSocket, viewedWorkspace, type Panel, type Snapshot, type WorkspaceEvent, type WorkspaceInfo } from "./api";
import { createWorkspace, needsReload } from "./workspace.svelte";

vi.mock("./api", async (orig) => ({ ...(await orig<typeof import("./api")>()), fetchSnapshot: vi.fn(), fetchWorkspaces: vi.fn() }));

const ev = (type: string, klass: WorkspaceEvent["klass"]): WorkspaceEvent => ({
  seq: 1, ts_ms: 0, actor: "claude", type, object_id: null, klass, payload: {}, workspace_id: "w1",
});

describe("needsReload", () => {
  it("reloads for any non-internal event", () => {
    expect(needsReload(ev("whatever", "ambient"))).toBe(true);
    expect(needsReload(ev("whatever", "intentional"))).toBe(true);
  });
  it("ignores unknown internal events", () => {
    expect(needsReload(ev("cache.warm", "internal"))).toBe(false);
  });
  it("never reloads for highlight events, whatever their class", () => {
    expect(needsReload(ev("object.highlighted", "intentional"))).toBe(false);
    expect(needsReload(ev("object.unhighlighted", "ambient"))).toBe(false);
  });
  it("reloads for listed types even when internal", () => {
    for (const t of ["panel.created", "panel.answered", "finding.created", "finding.verdict",
      "annotation.created", "annotation.deleted", "hypothesis.created",
      "hypothesis.status_changed", "gap.created", "thread.message", "panel.closed", "panel.reopened", "panel_group.reopened", "panel.y_context", "panel.overlays_set", "panel.unit_refreshed",
      "workspace.closed", "workspace.reopened"]) {
      expect(needsReload(ev(t, "internal"))).toBe(true);
    }
  });
});

/** A WebSocket double: what the store sent, and a way to deliver frames to it. */
class FakeWS {
  static all: FakeWS[] = [];
  static OPEN = 1;
  readyState = 0;
  sent: unknown[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((m: { data: string }) => void) | null = null;
  onclose: (() => void) | null = null;
  url: string;
  constructor(url: string) { this.url = url; FakeWS.all.push(this); }
  send(d: string) { this.sent.push(JSON.parse(d)); }
  close() {}
  open() { this.readyState = 1; this.onopen?.(); }
  drop() { this.readyState = 3; this.onclose?.(); }
  frame(f: unknown) { this.onmessage!({ data: JSON.stringify(f) }); }
}
const stubSocket = () => {
  FakeWS.all = [];
  vi.stubGlobal("WebSocket", FakeWS);
  vi.stubGlobal("location", { protocol: "http:", host: "h:1" });
};

describe("openSocket", () => {
  afterEach(() => { vi.unstubAllGlobals(); vi.useRealTimers(); });
  it("connects to /ws, subscribes once open, and again from since() on a reconnect", () => {
    vi.useFakeTimers();
    stubSocket();
    let seq = 12;
    const sock = openSocket({ onEvent: () => {} });
    expect(FakeWS.all[0].url).toBe("ws://h:1/ws");
    sock.subscribe("w_1", () => seq); // not open yet: sent on open
    expect(FakeWS.all[0].sent).toEqual([]);
    FakeWS.all[0].open();
    expect(FakeWS.all[0].sent).toEqual([{ type: "subscribe", workspace_id: "w_1", since: 12 }]);
    seq = 20;
    FakeWS.all[0].drop();
    vi.advanceTimersByTime(1000);
    FakeWS.all[1].open();
    expect(FakeWS.all[1].sent).toEqual([{ type: "subscribe", workspace_id: "w_1", since: 20 }]);
    sock.subscribe("w_2", () => 0); // a navigation: the open socket subscribes at once
    expect(FakeWS.all[1].sent.at(-1)).toEqual({ type: "subscribe", workspace_id: "w_2", since: 0 });
    sock.stop();
  });

  it("routes presence, global, subscription frames and events apart", () => {
    stubSocket();
    const got: [string, unknown][] = [];
    const sock = openSocket({
      onEvent: (e) => got.push(["event", e]),
      onPresence: (p) => got.push(["presence", p]),
      onGlobal: (f) => got.push(["global", f]),
      onSubscription: (f) => got.push(["sub", f]),
    });
    const ws = FakeWS.all[0];
    ws.frame({ kind: "presence", status: "live", workspace_id: null });
    ws.frame({ type: "subscribed", workspace_id: "w1", head: 4 });
    ws.frame({ seq: 3, type: "panel.created", workspace_id: "w1" });
    ws.frame({ stream: "global", type: "workspace.created", workspace_id: "w2" });
    ws.frame({ type: "gone", workspace_id: "w1" });
    expect(got.map(([k]) => k)).toEqual(["presence", "sub", "event", "global", "sub"]);
    sock.stop();
  });
});

const info = (id: string, title = id, closed = false) =>
  ({ id, title, closed, question: null, kind: "investigation", created_at_ms: 0, last_activity_ms: 0, counts: { panels: 0, hypotheses: 0, findings: 0, open_threads: 0 } }) as WorkspaceInfo;
const snap = (id: string, seq: number, panels: Panel[] = []) => ({
  panels, annotations: [], hypotheses: [], findings: [], gaps: [], threads: [], seq, workspace_id: id,
  workspace: { id, title: "t", question: null, closed: false, kind: "investigation", created_at_ms: 0 },
}) as Snapshot;
const event = (seq: number, workspace: string, type = "cache.warm", klass: WorkspaceEvent["klass"] = "internal", object_id: string | null = null) => ({
  seq, ts_ms: 0, actor: "claude", type, object_id, klass, payload: {}, workspace_id: workspace,
});
const highlight = (seq: number, workspace: string) => event(seq, workspace, "object.highlighted", "ambient", "p1");

describe("snapshot load retry", () => {
  afterEach(() => vi.useRealTimers());
  it("retries with backoff after a failed load and recovers", async () => {
    vi.useFakeTimers();
    const load = vi.mocked(fetchSnapshot);
    load.mockReset();
    load.mockRejectedValueOnce(new Error("down")).mockRejectedValueOnce(new Error("down"))
      .mockResolvedValue(snap("w1", 3));
    vi.mocked(fetchWorkspaces).mockResolvedValue({ workspaces: [], more: 0 });
    const ws = createWorkspace();
    ws.view("w1");
    await vi.advanceTimersByTimeAsync(0);
    expect(ws.error).toContain("down");
    await vi.advanceTimersByTimeAsync(1000); // 1st retry fails, next backoff doubles
    expect(load).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(1999);
    expect(load).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(1);
    expect(load).toHaveBeenCalledTimes(3);
    expect(ws.error).toBeNull();
    expect(ws.snapshot?.seq).toBe(3);
    await vi.advanceTimersByTimeAsync(60000); // success stops the retries
    expect(load).toHaveBeenCalledTimes(3);
  });

  it("a workspace that is not there (404) moves the tab away instead of retrying", async () => {
    vi.mocked(fetchSnapshot).mockReset();
    vi.mocked(fetchSnapshot).mockRejectedValue(new ApiError(404, "no workspace w9"));
    vi.mocked(fetchWorkspaces).mockResolvedValue({ workspaces: [], more: 0 });
    const gone: string[] = [];
    const ws = createWorkspace({ onGone: (w) => gone.push(w) });
    ws.view("w9");
    await vi.waitFor(() => expect(gone).toEqual(["w9"]));
  });
});

describe("the board of the workspace the URL names", () => {
  afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

  async function started(first: Snapshot, opts: Parameters<typeof createWorkspace>[0] = {}) {
    stubSocket();
    const load = vi.mocked(fetchSnapshot);
    load.mockReset();
    load.mockResolvedValue(first);
    vi.mocked(fetchWorkspaces).mockReset();
    vi.mocked(fetchWorkspaces).mockResolvedValue({ workspaces: [], more: 0 });
    const ws = createWorkspace(opts);
    const stop = ws.start();
    FakeWS.all[0].open();
    ws.view(first.workspace_id);
    await vi.waitFor(() => expect(ws.snapshot?.workspace_id).toBe(first.workspace_id));
    const sock = FakeWS.all[0];
    return { ws, load, stop, sock, send: (f: unknown) => sock.frame(f) };
  }
  const pending = (load: ReturnType<typeof vi.mocked<typeof fetchSnapshot>>) => {
    const resolvers: ((s: Snapshot) => void)[] = [];
    load.mockImplementation(() => new Promise((r) => resolvers.push(r)));
    return resolvers;
  };

  it("loads the snapshot, then subscribes after its seq; scoped calls name the workspace", async () => {
    const { ws, load, stop, sock } = await started(snap("w1", 7));
    expect(load).toHaveBeenCalledWith("w1");
    expect(viewedWorkspace()).toBe("w1");
    expect(sock.sent).toEqual([{ type: "subscribe", workspace_id: "w1", since: 7 }]);
    expect(ws.viewed).toBe("w1");
    stop();
  });

  it("drops events, presence and subscription frames of another workspace (noForeignApply)", async () => {
    const { ws, load, stop, send } = await started(snap("w1", 1));
    send(highlight(5, "w2"));
    send(event(6, "w2", "panel.created", "intentional"));
    send({ kind: "presence", status: "live", mode: "channel", since_ms: 0, delivered_up_to: 9, workspace_id: "w2" });
    send({ type: "gone", workspace_id: "w2" });
    await new Promise((r) => setTimeout(r, 150));
    expect(ws.highlights.size).toBe(0);
    expect(ws.presence).toBeNull();
    expect(ws.snapshot?.workspace_id).toBe("w1");
    expect(load).toHaveBeenCalledTimes(1);
    send(highlight(5, "w1"));
    expect(ws.highlights.size).toBe(1);
    stop();
  });

  it("a navigation clears the board and never applies the old workspace's late snapshot (tabShowsViewed)", async () => {
    const { ws, load, stop, send, sock } = await started(snap("w1", 1));
    send(highlight(5, "w1"));
    const resolvers = pending(load);
    void ws.reload(); // a reload of w1 in flight...
    ws.view("w2"); // ...when the tab navigates
    expect(ws.snapshot).toBeNull();
    expect(ws.highlights.size).toBe(0);
    resolvers[0](snap("w1", 9)); // w1's answer lands late: dropped
    await new Promise((r) => setTimeout(r, 0));
    expect(ws.snapshot).toBeNull();
    resolvers[1](snap("w2", 4));
    await vi.waitFor(() => expect(ws.snapshot?.workspace_id).toBe("w2"));
    expect(sock.sent.at(-1)).toEqual({ type: "subscribe", workspace_id: "w2", since: 4 });
    // w1's events (still streaming before the daemon has the new subscribe) are dropped
    send(highlight(10, "w1"));
    expect(ws.highlights.size).toBe(0);
    stop();
  });

  it("drops a stale snapshot that arrives after a newer one", async () => {
    const { ws, load, stop } = await started(snap("w1", 1));
    const resolvers = pending(load);
    const a = ws.reload();
    const b = ws.reload();
    resolvers[1](snap("w1", 9));
    await b;
    resolvers[0](snap("w1", 3));
    await a;
    expect(ws.snapshot?.seq).toBe(9);
    stop();
  });

  it("reloads for an event of its own workspace, debounced", async () => {
    vi.useFakeTimers();
    const { load, stop, send } = await started(snap("w1", 1));
    load.mockResolvedValue(snap("w1", 3));
    send(event(2, "w1", "panel.created", "intentional"));
    send(event(3, "w1", "thread.message", "intentional"));
    await vi.advanceTimersByTimeAsync(150);
    expect(load).toHaveBeenCalledTimes(2);
    stop();
  });

  it("a reconnect resubscribes after the last seq seen and resyncs the snapshot", async () => {
    vi.useFakeTimers();
    const { load, stop, send, sock } = await started(snap("w1", 1));
    send(event(5, "w1"));
    sock.drop();
    await vi.advanceTimersByTimeAsync(1000);
    const next = FakeWS.all[1];
    next.open();
    expect(next.sent).toEqual([{ type: "subscribe", workspace_id: "w1", since: 5 }]);
    await vi.advanceTimersByTimeAsync(150);
    expect(load).toHaveBeenCalledTimes(2);
    stop();
  });

  it("reset (the log is behind what the tab saw) starts over; gone moves the tab away", async () => {
    vi.useFakeTimers();
    const gone: string[] = [];
    const { ws, load, stop, send } = await started(snap("w1", 9), { onGone: (w) => gone.push(w) });
    load.mockResolvedValue(snap("w1", 2));
    send({ type: "reset", workspace_id: "w1", head: 2 });
    await vi.advanceTimersByTimeAsync(150);
    expect(ws.snapshot?.seq).toBe(2); // not "older than" the forgotten 9
    send({ type: "gone", workspace_id: "w1" });
    expect(gone).toEqual(["w1"]);
    expect(ws.snapshot).toBeNull();
    stop();
  });

  it("the agent's activity elsewhere is a notice, never a view change", async () => {
    const { ws, load, stop, send } = await started(snap("w1", 1));
    const notice = { stream: "global", type: "agent.notice", workspace_id: "w2", actor: "claude", event: "panel.created", object: "p_2", title: "other", summary: "Why?" };
    send(notice);
    send({ ...notice, workspace_id: "w1" }); // of the shown one: no notice (the board shows it)
    expect(ws.notices.map((n) => n.workspace_id)).toEqual(["w2"]);
    expect(ws.viewed).toBe("w1");
    expect(load).toHaveBeenCalledTimes(1);
    ws.view("w2"); // following it clears its notice
    expect(ws.notices).toEqual([]);
    stop();
  });

  it("a registry frame refreshes the list, and the shown workspace's own reloads it", async () => {
    vi.useFakeTimers();
    const { load, stop, send } = await started(snap("w1", 1));
    const lists = vi.mocked(fetchWorkspaces);
    const before = lists.mock.calls.length;
    send({ stream: "global", type: "workspace.updated", workspace_id: "w2", actor: "user" });
    await vi.advanceTimersByTimeAsync(150);
    expect(lists.mock.calls.length).toBe(before + 1);
    expect(load).toHaveBeenCalledTimes(1);
    send({ stream: "global", type: "workspace.closed", workspace_id: "w1", actor: "user" });
    await vi.advanceTimersByTimeAsync(150);
    expect(load).toHaveBeenCalledTimes(2);
    stop();
  });

  it("a list fetched before a rename cannot overwrite the one fetched after it", async () => {
    const { ws, stop } = await started(snap("w1", 1));
    const lists = vi.mocked(fetchWorkspaces);
    lists.mockReset();
    const resolvers: ((l: Awaited<ReturnType<typeof fetchWorkspaces>>) => void)[] = [];
    lists.mockImplementation(() => new Promise((r) => resolvers.push(r)));
    const list = (title: string) => ({ more: 0, workspaces: [{ id: "w2", title } as WorkspaceInfo] });
    ws.refreshWorkspaces(); // the popover opened: a slow request, answered before the rename
    ws.refreshWorkspaces(); // the rename's refetch: a newer request
    expect(resolvers.length).toBe(2);
    resolvers[1](list("renamed"));
    await vi.waitFor(() => expect(ws.workspaces[0]?.title).toBe("renamed"));
    resolvers[0](list("old")); // the stale response lands last
    await new Promise((r) => setTimeout(r, 0));
    expect(ws.workspaces[0].title).toBe("renamed");
    stop();
  });

  describe("a saved mutation (rhe2)", () => {
    const list = (...ws: WorkspaceInfo[]) => ({ more: 0, workspaces: ws });
    type L = Awaited<ReturnType<typeof fetchWorkspaces>>;
    async function withList(...ws: WorkspaceInfo[]) {
      const { ws: store, stop } = await started(snap("w1", 1));
      const lists = vi.mocked(fetchWorkspaces);
      lists.mockReset();
      lists.mockResolvedValue(list(...ws));
      await store.refreshWorkspaces();
      const resolvers: ((l: L) => void)[] = [];
      lists.mockReset();
      lists.mockImplementation(() => new Promise((r) => resolvers.push(r)));
      return { store, stop, lists, resolvers };
    }

    it("shows in the list at once, before any refetch answers", async () => {
      const { store, stop, resolvers } = await withList(info("w1", "one"), info("w2", "two"));
      store.applyWorkspace(info("w2", "renamed"));
      expect(store.workspaces.map((w) => w.title)).toEqual(["one", "renamed"]);
      expect(resolvers.length).toBe(1); // and a refetch issued after it
      store.applyWorkspace(info("w2", "renamed", true));
      expect(store.workspaces.map((w) => w.id)).toEqual(["w1"]); // closed: off the list of open ones
      store.applyWorkspace(info("w3", "new"));
      expect(store.workspaces.map((w) => w.id)).toEqual(["w1", "w3"]); // created
      stop();
    });

    it("a rename or close of the shown workspace patches its title and state in place", async () => {
      const { store, stop } = await withList(info("w1", "one"));
      const before = store.snapshot;
      store.applyWorkspace(info("w2", "other")); // another workspace: the snapshot is untouched
      expect(store.snapshot).toBe(before);
      store.applyWorkspace(info("w1", "renamed", true));
      expect(store.snapshot?.workspace.title).toBe("renamed");
      expect(store.snapshot?.workspace.closed).toBe(true);
      stop();
    });

    it("a list request issued before it cannot revert it, even when no later request was issued", async () => {
      const { store, stop, lists, resolvers } = await withList(info("w1", "one"), info("w2", "two"));
      void store.refreshWorkspaces(); // the popover opened before the rename was saved
      lists.mockImplementation(() => new Promise(() => {})); // later refetches never answer (a loaded daemon)
      store.applyWorkspace(info("w2", "renamed"));
      resolvers[0](list(info("w1", "one"), info("w2", "two"))); // the stale answer lands last
      await new Promise((r) => setTimeout(r, 0));
      expect(store.workspaces.find((w) => w.id === "w2")?.title).toBe("renamed");
      stop();
    });

    it("a list request issued after it applies", async () => {
      const { store, stop, resolvers } = await withList(info("w1", "one"), info("w2", "two"));
      store.applyWorkspace(info("w2", "renamed"));
      resolvers[0](list(info("w1", "one"), info("w2", "renamed again elsewhere")));
      await vi.waitFor(() => expect(store.workspaces.find((w) => w.id === "w2")?.title).toBe("renamed again elsewhere"));
      stop();
    });
  });

  it("keeps an unchanged panel's object identity across a reload, so only the changed one looks new (rhe2)", async () => {
    const panel = (id: string, question: string): Panel => ({
      id, question, status: "open", datasets: ["d1"], created_at_ms: 0, answered_by: null, closed: false,
      spec: { layers: [{ mark: "line", data: "d1" }], y: { range_mode: "data", unit: null, label: null } },
    });
    const unchanged = panel("p1", "same throughout");
    const changedBefore = panel("p2", "before");
    const { ws, load, stop } = await started(snap("w1", 1, [unchanged, changedBefore]));
    const beforePanels = ws.snapshot?.panels;
    // a new fetch re-parses both panels from JSON (new objects), but only p2's question moved
    load.mockResolvedValue(snap("w1", 6, [panel("p1", "same throughout"), panel("p2", "after")]));
    await ws.reload();
    const afterPanels = ws.snapshot?.panels;
    expect(afterPanels).not.toBe(beforePanels);
    expect(afterPanels?.find((p) => p.id === "p1")).toBe(beforePanels?.find((p) => p.id === "p1"));
    expect(afterPanels?.find((p) => p.id === "p2")).not.toBe(beforePanels?.find((p) => p.id === "p2"));
    expect(afterPanels?.find((p) => p.id === "p2")?.question).toBe("after");
    stop();
  });
});
