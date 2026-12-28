import { describe, expect, it } from "vitest";
import type { CodeBrief } from "./api";
import { boundText, durationText, highlightPython, inputLinks, mustShowAll, newestFirst, runSummary, statusView } from "./codeView";

const id = (kind: string, n: number) => `${kind}_${String(n).padStart(16, "0")}`;
const C1 = id("c", 1);
const C2 = id("c", 2);
const C3 = id("c", 3);
const C10 = id("c", 10);
const C99 = id("c", 99);
const D1 = id("d", 1);
const D2 = id("d", 2);
const D9 = id("d", 9);
const P1 = id("p", 1);
const P2 = id("p", 2);

const brief = (o: Partial<CodeBrief> = {}): CodeBrief => ({
  id: C1, status: "ok", exec_status: "ok", inputs: [D1], outputs: [D2], author: "claude",
  created_at_ms: 0, finished_at_ms: 1, duration_s: 1.234, rerun_of: null, error: null, restarted: false, ...o,
});

describe("statusView", () => {
  it("pairs every status with a glyph and words", () => {
    expect(statusView(brief())).toEqual({ glyph: "✓", text: "ok", tone: "ok" });
    expect(statusView(brief({ status: "running", exec_status: null })).text).toBe("running");
    expect(statusView(brief({ status: "failed", exec_status: "timeout" }))).toMatchObject({ glyph: "✗", text: "failed: timed out", tone: "failed" });
    expect(statusView(brief({ status: "failed", exec_status: "weird" })).text).toBe("failed: weird");
    expect(statusView(brief({ status: "failed", exec_status: null })).text).toBe("failed");
  });
});

describe("durationText", () => {
  it("scales", () => {
    expect(durationText(null)).toBe("");
    expect(durationText(0.0456)).toBe("46 ms");
    expect(durationText(1.234)).toBe("1.23 s");
    expect(durationText(125)).toBe("2 min 5 s");
  });
});

describe("newestFirst / runSummary", () => {
  it("orders ids numerically", () => {
    expect(newestFirst([brief({ id: C2 }), brief({ id: C10 }), brief({ id: C1 })]).map((c) => c.id)).toEqual([C10, C2, C1]);
  });
  it("summarises a run in one line", () => {
    expect(runSummary(brief())).toBe(`✓ ok · 1.23 s · ${D1} → ${D2}`);
    expect(runSummary(brief({ status: "failed", exec_status: "error", inputs: [], outputs: [], duration_s: null }))).toBe("✗ failed: raised an exception");
  });
});

describe("boundText", () => {
  it("keeps the tail and says what was hidden", () => {
    const s = Array.from({ length: 10 }, (_, i) => `l${i}`).join("\n");
    expect(boundText(s, 3)).toEqual({ text: "l7\nl8\nl9", hiddenLines: 7 });
    expect(boundText("a\nb\n", 5)).toEqual({ text: "a\nb", hiddenLines: 0 });
  });
  it("bounds characters too", () => {
    const r = boundText("x".repeat(50) + "\n" + "y".repeat(50), 10, 60);
    expect(r.text).toBe("y".repeat(50));
    expect(r.hiddenLines).toBe(1);
  });
});

describe("inputLinks", () => {
  it("links an input to the open panel drawing it", () => {
    const panels = [
      { id: P1, datasets: [D1], closed: true },
      { id: P2, datasets: [D1], closed: false },
    ];
    expect(inputLinks({ inputs: [D1, D9] }, panels)).toEqual([{ dataset: D1, panel: P2 }, { dataset: D9, panel: null }]);
  });
});

describe("highlightPython", () => {
  const kinds = (src: string) => highlightPython(src).filter((t) => t.kind !== "plain").map((t) => [t.kind, t.text]);
  it("round-trips the source exactly", () => {
    const src = 'import numpy as np\n@deco.x\ndef f(x):\n    """doc # not comment"""\n    return x + 0x1F  # c\n\ns = f"a{1}" \'b\' "unterminated\n';
    expect(highlightPython(src).map((t) => t.text).join("")).toBe(src);
  });
  it("classifies keywords, builtins, strings, numbers, comments", () => {
    expect(kinds("for i in range(3): print('x') # hi")).toEqual([
      ["kw", "for"], ["kw", "in"], ["builtin", "range"], ["num", "3"], ["builtin", "print"], ["str", "'x'"], ["com", "# hi"],
    ]);
  });
  it("does not colour keywords inside strings or identifiers", () => {
    expect(kinds('x = "for if"\nformat = 1')).toEqual([["str", '"for if"'], ["num", "1"]]);
  });
  it("handles triple-quoted strings and decorators", () => {
    expect(kinds('@cache\n"""a\nb"""')).toEqual([["deco", "@cache"], ["str", '"""a\nb"""']]);
  });
});

describe("mustShowAll", () => {
  const runs = newestFirst(Array.from({ length: 10 }, (_, i) => brief({ id: id("c", i + 1) })));
  it("unfolds only for a wanted run past the newest `limit`", () => {
    expect(mustShowAll(runs, 8, [])).toBe(false);
    expect(mustShowAll(runs, 8, [C10, C3, P2])).toBe(false); // c3 is the 8th newest
    expect(mustShowAll(runs, 8, [P2, C2])).toBe(true);
    expect(mustShowAll(runs, 8, new Set([C1]))).toBe(true);
    expect(mustShowAll(runs, 8, [C99])).toBe(false);
    expect(mustShowAll(runs.slice(0, 8), 8, [C3])).toBe(false);
  });
});
