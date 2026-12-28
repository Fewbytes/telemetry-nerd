import { describe, expect, it } from "vitest";
import type { Snapshot } from "./api";
import { refTargets, splitRefs, chatThread } from "./refs";

const id = (kind: string, n: number) => `${kind}_${String(n).padStart(16, "0")}`;
const A1 = id("a", 1);
const A2 = id("a", 2);
const A3 = id("a", 3);
const C1 = id("c", 1);
const C3 = id("c", 3);
const C9 = id("c", 9);
const F2 = id("f", 2);
const F9 = id("f", 9);
const G1 = id("g", 1);
const H1 = id("h", 1);
const H3 = id("h", 3);
const P1 = id("p", 1);
const P3 = id("p", 3);
const P4 = id("p", 4);
const P10 = id("p", 10);
const T1 = id("t", 1);
const T2 = id("t", 2);

const snap = (over: Partial<Snapshot> = {}): Snapshot => ({
  panels: [
    { id: P3, question: "Why is checkout slow?", closed: false },
    { id: P10, question: "Old", closed: true },
  ],
  annotations: [
    { id: A1, panel: P3, label: "deploy", deleted: false },
    { id: A2, panel: P10, label: "orphan", deleted: false },
    { id: A3, panel: P3, label: "gone", deleted: true },
  ],
  hypotheses: [{ id: H1, statement: "Saturation" }],
  findings: [{ id: F2, claim: "p99 doubled" }],
  gaps: [{ id: G1, missing_signal: "queue depth" }],
  threads: [
    { id: T1, anchor: P3, messages: [] },
    { id: T2, anchor: null, messages: [] },
  ],
  last_seq: 0,
  ...over,
} as unknown as Snapshot);

describe("code node refs", () => {
  const targets = refTargets(snap({ code: [{ id: C3, status: "failed", rerun_of: C1 }] as unknown as Snapshot["code"] }));
  it("makes c-ids chips only for runs that exist", () => {
    expect(targets.get(C3)).toMatchObject({ kind: "code", domId: `code-${C3}`, label: `code run: failed, re-run of ${C1}` });
    const segs = splitRefs(`see ${C3} and ${C9}`, targets);
    expect(segs.filter((x) => "ref" in x).map((x) => ("ref" in x ? x.ref : ""))).toEqual([C3]);
  });
});

describe("refTargets", () => {
  const t = refTargets(snap());
  it("indexes every live object by id with a DOM target", () => {
    expect(t.get(P3)).toMatchObject({ kind: "panel", domId: `panel-${P3}`, closed: false });
    expect(t.get(F2)).toMatchObject({ kind: "finding", domId: `finding-${F2}`, label: "p99 doubled" });
    expect(t.get(H1)).toMatchObject({ domId: `hypothesis-${H1}` });
    expect(t.get(G1)).toMatchObject({ domId: `gap-${G1}` });
    expect(t.get(T1)).toMatchObject({ domId: `thread-${T1}` });
  });
  it("marks closed panels", () => {
    expect(t.get(P10)).toMatchObject({ closed: true });
  });
  it("points annotations at their open panel, or the sidebar when the panel is closed", () => {
    expect(t.get(A1)?.domId).toBe(`panel-${P3}`);
    expect(t.get(A2)?.domId).toBe(`annotation-${A2}`);
  });
  it("omits deleted annotations", () => {
    expect(t.has(A3)).toBe(false);
  });
});

describe("hidden hypotheses (fygk)", () => {
  it("points a hidden, uncited hypothesis nowhere, like a closed panel", () => {
    const t = refTargets(snap({ hypotheses: [{ id: H3, statement: "decoy", hidden: true }] } as never));
    expect(t.get(H3)).toMatchObject({ domId: null, closed: true });
  });
  it("still renders a hidden hypothesis a finding cites: hiding never breaks a citation", () => {
    const t = refTargets(
      snap({
        hypotheses: [{ id: H3, statement: "decoy", hidden: true }],
        findings: [{ id: F2, claim: "p99 doubled", hypotheses: [{ id: H3, stance: "against" }] }],
      } as never),
    );
    expect(t.get(H3)).toMatchObject({ domId: `hypothesis-${H3}`, closed: false });
  });
});

describe("splitRefs", () => {
  const t = refTargets(snap());
  const refs = (s: string) => splitRefs(s, t).flatMap((x) => ("ref" in x ? [x.ref] : []));
  it("finds known ids amid punctuation", () => {
    expect(refs(`see ${P3}, then (${F2}).`)).toEqual([P3, F2]);
  });
  it("leaves unknown ids as plain text", () => {
    expect(refs(`${P4} and ${F9}`)).toEqual([]);
  });
  it("matches whole ids only, not ids inside words or the old counter form", () => {
    expect(refs(`${P1} ${P10}`)).toEqual([P10]);
    expect(refs(`x${P3} ${P3}x ${P3}_ p3`)).toEqual([]);
  });
  it("preserves text order and content", () => {
    const segs = splitRefs(`a ${P3} b`, t);
    expect(segs.map((s) => ("ref" in s ? s.ref : s.text)).join("|")).toBe(`a |${P3}| b`);
  });
  it("returns one text segment when nothing matches", () => {
    expect(splitRefs("nothing", t)).toEqual([{ text: "nothing" }]);
  });
});

describe("chatThread", () => {
  it("returns the first anchor-less thread", () => {
    expect(chatThread(snap().threads)?.id).toBe(T2);
  });
  it("returns null when none", () => {
    expect(chatThread([])).toBeNull();
  });
});
