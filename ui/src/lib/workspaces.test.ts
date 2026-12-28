import { describe, expect, it } from "vitest";
import type { AgentNotice, Panel, WorkspaceInfo } from "./api";
import {
  MAX_NOTICES, chartsWorkspaceId, defaultTitle, defaultWorkspaceId, noticeText, reconcilePanels, sortForSwitcher,
  withNotice, withWorkspace, withoutWorkspace,
} from "./workspaces";

const info = (id: string, last_activity_ms = 0): WorkspaceInfo => ({
  id, title: id, question: null, closed: false, kind: "investigation", created_at_ms: 0, last_activity_ms,
  counts: { panels: 0, hypotheses: 0, findings: 0, open_threads: 0 },
});

const panel = (id: string, question = "q"): Panel => ({
  id, question, status: "open", datasets: ["d1"], created_at_ms: 0, answered_by: null, closed: false,
  spec: { layers: [{ mark: "line", data: "d1" }], y: { range_mode: "data", unit: null, label: null } },
});

describe("defaultTitle", () => {
  it("formats local time as Investigation YYYY-MM-DD HH:MM", () => {
    expect(defaultTitle(new Date(2026, 9, 3, 14, 5))).toBe("Investigation 2026-10-03 14:05");
  });
});

describe("sortForSwitcher", () => {
  it("puts the active one first, then most recent activity", () => {
    const list = [info("a", 1), info("b", 5), info("c", 3)];
    expect(sortForSwitcher(list, "a").map((w) => w.id)).toEqual(["a", "b", "c"]);
    expect(list.map((w) => w.id)).toEqual(["a", "b", "c"]);
  });
});

describe("withWorkspace", () => {
  const list = [info("w1"), info("w2")];
  it("replaces a saved workspace in place and appends a new one, without mutating", () => {
    const renamed = { ...info("w2"), title: "renamed" };
    expect(withWorkspace(list, renamed).map((w) => w.title)).toEqual(["w1", "renamed"]);
    expect(withWorkspace(list, info("w3")).map((w) => w.id)).toEqual(["w1", "w2", "w3"]);
    expect(list.map((w) => w.title)).toEqual(["w1", "w2"]);
  });
  it("drops a closed one from a list of open ones, keeps it in a full one", () => {
    const closed = { ...info("w2"), closed: true };
    expect(withWorkspace(list, closed).map((w) => w.id)).toEqual(["w1"]);
    expect(withWorkspace(list, closed, true)[1].closed).toBe(true);
  });
});

describe("reconcilePanels", () => {
  it("reuses the old object for a panel that is byte-for-byte unchanged, by id", () => {
    const old1 = panel("p1");
    const old2 = panel("p2");
    // a fresh fetch re-parses every panel from JSON: p1 is identical content but a new object;
    // only p2 actually changed (its spec grew a window)
    const next1 = panel("p1");
    const next2 = { ...panel("p2"), spec: { ...panel("p2").spec, layers: [{ mark: "line", data: "d1", windows: [] }] } };
    const out = reconcilePanels([old1, old2], [next1, next2]);
    expect(out[0]).toBe(old1); // unchanged: kept the prior reference
    expect(out[1]).toBe(next2); // changed: the new object, so its component refetches
    expect(out[1]).not.toBe(old2);
  });

  it("does not reuse across ids, and passes new panels through untouched", () => {
    const old1 = panel("p1");
    const next = panel("p3");
    const out = reconcilePanels([old1], [next]);
    expect(out[0]).toBe(next);
  });

  it("returns `next` itself (no new array) when nothing could be reused", () => {
    const next = [panel("p9")];
    expect(reconcilePanels([], next)).toBe(next);
    expect(reconcilePanels([panel("p1")], next)).toBe(next);
  });

  it("does not mutate either input array", () => {
    const old = [panel("p1")];
    const next = [panel("p1")];
    reconcilePanels(old, next);
    expect(old[0]).not.toBe(next[0]); // originals untouched; only the returned array is new
  });
});

describe("the Charts page", () => {
  const of = (id: string, kind: WorkspaceInfo["kind"]): WorkspaceInfo => ({ ...info(id), kind });

  it("is found by kind, and absent before the first ad-hoc chart", () => {
    expect(chartsWorkspaceId([of("w1", "investigation"), of("w2", "charts")])).toBe("w2");
    expect(chartsWorkspaceId([of("w1", "investigation")])).toBeNull();
  });

});

describe("defaultWorkspaceId", () => {
  it("is the first (most recently used) open investigation: not Charts, not a closed one", () => {
    const list = [{ ...info("c"), kind: "charts" as const }, { ...info("x"), closed: true }, info("w2"), info("w1")];
    expect(defaultWorkspaceId(list)).toBe("w2");
    expect(defaultWorkspaceId([{ ...info("c"), kind: "charts" as const }])).toBeNull();
  });
});

describe("notices", () => {
  const notice = (wid: string, event = "panel.created", summary: string | null = "Why?"): AgentNotice => ({
    stream: "global", type: "agent.notice", workspace_id: wid, actor: "claude", event, object: "p_1", title: `T ${wid}`, summary,
  });
  it("keeps one per workspace, newest first, at most MAX_NOTICES", () => {
    let list: AgentNotice[] = [];
    for (const w of ["a", "b", "a", "c", "d"]) list = withNotice(list, notice(w));
    expect(list.map((n) => n.workspace_id)).toEqual(["d", "c", "a"].slice(0, MAX_NOTICES));
  });
  it("says what the agent did where", () => {
    expect(noticeText(notice("a"))).toBe("Claude opened a panel in “T a”: Why?");
    expect(noticeText(notice("a", "thread.message", null))).toBe("Claude answered in “T a”");
  });
});

describe("withoutWorkspace", () => {
  it("drops the deleted workspace and leaves the input alone", () => {
    const list = [info("w1"), info("w2"), info("w3")];
    expect(withoutWorkspace(list, "w2").map((w) => w.id)).toEqual(["w1", "w3"]);
    expect(list.map((w) => w.id)).toEqual(["w1", "w2", "w3"]);
  });
  it("returns the same list when the id is not in it", () => {
    const list = [info("w1")];
    expect(withoutWorkspace(list, "w9")).toBe(list);
  });
});
