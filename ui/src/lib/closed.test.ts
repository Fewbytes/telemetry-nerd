import { describe, expect, it } from "vitest";
import type { Panel } from "./api";
import { closedEntries } from "./closed";

const panel = (id: string, question: string) => ({ id, question, closed: true }) as unknown as Panel;

describe("closedEntries", () => {
  it("is empty without a snapshot or closed items", () => {
    expect(closedEntries(null)).toEqual([]);
    expect(closedEntries({})).toEqual([]);
  });
  it("lists groups first and hides panels that come back with their closed group", () => {
    const e = closedEntries({
      closed_panels: [panel("p1", "solo?"), panel("p2", "member"), panel("p3", "member 2")],
      closed_groups: [{ id: "pg1", kind: "RED", key: "checkout", panels: ["p2", "p3"] }],
    });
    expect(e).toEqual([
      { kind: "group", id: "pg1", label: "RED checkout (2 panels)" },
      { kind: "panel", id: "p1", label: "solo?" },
    ]);
  });
  it("truncates long questions and singularises one panel", () => {
    const e = closedEntries({
      closed_panels: [panel("p1", "x".repeat(100))],
      closed_groups: [{ id: "pg1", kind: "metric_set", key: "k", panels: ["p9"] }],
    });
    expect(e[0].label).toBe("Metric set k (1 panel)");
    expect(e[1].label).toHaveLength(60);
  });
});
