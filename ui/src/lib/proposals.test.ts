import { describe, expect, it } from "vitest";
import { evidenceRefs, expiresText, nextFocus, parseEdit, scopeText, valueText } from "./proposals";

const id = (kind: string, n: number) => `${kind}_${String(n).padStart(16, "0")}`;
const F3 = id("f", 3);
const F9 = id("f", 9);
const P1 = id("p", 1);
const P7 = id("p", 7);
const W1 = id("w", 1);
const W2 = id("w", 2);

describe("scopeText", () => {
  it("names source first, then service, family and sorted labels", () => {
    expect(scopeText({ source: "prom" })).toBe("source prom");
    expect(scopeText({ source: "prom", service: "checkout", metric_family: "http_*", labels: { region: "eu", namespace: "prod" } }))
      .toBe("source prom · service checkout · metrics http_* · namespace=prod · region=eu");
  });
});

describe("evidenceRefs", () => {
  it("links evidence where it lives and names another workspace", () => {
    expect(evidenceRefs([F3, P7, F9, P1], { [F3]: W2, [P7]: W2, [F9]: W1, [P1]: null }, W2)).toEqual([
      { id: F3, href: `#/w/${W2}/f/${F3}`, note: null },
      { id: P7, href: `#/w/${W2}/p/${P7}`, note: null },
      { id: F9, href: `#/w/${W1}/f/${F9}`, note: `in ${W1}` },
      { id: P1, href: null, note: "missing" },
    ]);
  });
});

describe("parseEdit", () => {
  it("keeps text values as trimmed text and reads others as JSON", () => {
    expect(parseEdit("s", " ms ")).toBe("ms");
    expect(parseEdit(["a"], '["a","b"]')).toEqual(["a", "b"]);
    expect(() => parseEdit([{ value: 1 }], "nope")).toThrow(/as JSON/);
  });
  it("valueText shows strings bare and the rest as JSON", () => {
    expect(valueText("s")).toBe("s");
    expect(valueText({ lo: 1 })).toBe('{"lo":1}');
  });
});

describe("expiresText", () => {
  const day = 86_400_000;
  it("counts days and says expired", () => {
    expect(expiresText(10 * day, 0)).toBe("expires in 10 days");
    expect(expiresText(day / 2, 0)).toBe("expires within a day");
    expect(expiresText(0, 5)).toBe("expired");
  });
});

describe("nextFocus", () => {
  it("moves to the next pending item, else the previous, else none", () => {
    expect(nextFocus(["a", "b", "c"], "b")).toBe("c");
    expect(nextFocus(["a", "b", "c"], "c")).toBe("b");
    expect(nextFocus(["a"], "a")).toBeNull();
    expect(nextFocus(["a"], "x")).toBeNull();
  });
});
