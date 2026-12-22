import { describe, expect, it } from "vitest";
import type { Annotation, Snapshot, Thread } from "./api";
import { panelThreads, placeThreads } from "./threadHomes";

const thread = (id: string, anchor: string | null): Thread =>
  ({ id, anchor, selection: null, author: "claude", created_at_ms: 0, messages: [] });
const ann = (id: string, panel: string | null, deleted = false): Annotation =>
  ({ id, kind: "note", panel, t_start_ms: null, t_end_ms: null, value: null, value_hi: null,
    label: id, links: [], author: "claude", created_at_ms: 0, deleted });

const snap = (threads: Thread[]): Snapshot => ({
  panels: [{ id: "p1", closed: false }, { id: "p2", closed: true }],
  annotations: [ann("a1", "p1"), ann("a2", "p2"), ann("a3", null), ann("a4", "p2", true)],
  hypotheses: [
    { id: "h1", hidden: false }, { id: "h2", hidden: true }, { id: "h3", hidden: true },
  ],
  findings: [{ id: "f1", hypotheses: [{ id: "h3" }] }],
  gaps: [{ id: "g1" }],
  code: [{ id: "c1" }],
  threads,
  last_seq: 0,
} as unknown as Snapshot);

const ids = (ts: Thread[]) => ts.map((t) => t.id);

describe("placeThreads", () => {
  const all = [
    thread("t0", null), thread("t1", "p1"), thread("t2", "a1"), thread("t3", "h1"),
    thread("t4", "h2"), thread("t5", "h3"), thread("t6", "f1"), thread("t7", "g1"),
    thread("t8", "c1"), thread("t9", "a2"), thread("t10", "p2"), thread("t11", "a3"),
    thread("t12", "a4"), thread("t13", "x9"), thread("t14", "f1"),
  ];

  it("nerd mode: cards and rows are homes; panels, chat and homeless split off", () => {
    const { byAnchor, homeless } = placeThreads(snap(all), false);
    expect([...byAnchor.keys()].sort()).toEqual(["a2", "c1", "f1", "g1", "h1", "h3"]);
    expect(ids(byAnchor.get("f1")!)).toEqual(["t6", "t14"]);
    // closed panel, uncited hidden hypothesis, workspace-wide / deleted annotation, unknown id
    expect(ids(homeless)).toEqual(["t4", "t10", "t11", "t12", "t13"]);
  });

  it("simple mode: code runs and closed-panel annotations have no row, so their threads are homeless", () => {
    const { byAnchor, homeless } = placeThreads(snap(all), true);
    expect(byAnchor.has("c1")).toBe(false);
    expect(byAnchor.has("a2")).toBe(false);
    expect(ids(homeless)).toEqual(["t4", "t8", "t9", "t10", "t11", "t12", "t13"]);
  });

  it("every anchored thread renders exactly once (panel, card/row or chat list)", () => {
    for (const simple of [false, true]) {
      const s = snap(all);
      const { byAnchor, homeless } = placeThreads(s, simple);
      const onPanels = s.panels.filter((p) => !p.closed).flatMap((p) => ids(panelThreads(s.threads, p.id, s.annotations)));
      const placed = [...onPanels, ...[...byAnchor.values()].flatMap(ids), ...ids(homeless)].sort();
      expect(placed).toEqual(ids(all.filter((t) => t.anchor !== null)).sort());
    }
  });
});

describe("panelThreads", () => {
  it("takes threads on the panel and on annotations drawn only on it", () => {
    const s = snap([thread("t1", "p1"), thread("t2", "a1"), thread("t3", "a3"), thread("t4", null), thread("t5", "a2")]);
    expect(ids(panelThreads(s.threads, "p1", s.annotations))).toEqual(["t1", "t2"]);
  });
});
