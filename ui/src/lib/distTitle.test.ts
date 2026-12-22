import { describe, expect, it } from "vitest";
import { distMetric, distTitle, neutralDistTitle } from "./distTitle";

const at = (h: number, m: number) => Date.UTC(2026, 11, 22, h, m);

describe("distribution panel title", () => {
  it("names the metric without bucket suffix or matchers", () => {
    expect(distMetric('checkout_latency_seconds_bucket{job="a"}')).toBe("checkout_latency_seconds");
    expect(distMetric(null)).toBe("value");
  });

  it("is neutral over the time range(s) for a view without a question", () => {
    expect(neutralDistTitle("lat_bucket", [{ start_ms: at(8, 0), end_ms: at(14, 0) }])).toBe("lat distribution, 08:00–14:00 UTC");
    expect(neutralDistTitle("lat_bucket", [{ start_ms: 0, end_ms: 1 }, { start_ms: 2, end_ms: 3 }])).toBe("lat distribution, 2 time ranges");
  });

  it("follows the active view's question", () => {
    const base = { question: "How is latency distributed?", specMark: "histogram", neutral: "lat distribution" };
    const viewQuestions = { histogram: "How is latency distributed?", ccdf: "How heavy is the tail?" };
    expect(distTitle({ ...base, viewQuestions, view: "histogram" })).toBe("How is latency distributed?");
    expect(distTitle({ ...base, viewQuestions, view: "ccdf" })).toBe("How heavy is the tail?");
    expect(distTitle({ ...base, viewQuestions, view: "ecdf" })).toBe("lat distribution");
  });

  it("keeps an older panel's question on its opening view only", () => {
    const base = { question: "How is latency distributed?", specMark: "histogram", neutral: "lat distribution", viewQuestions: undefined };
    expect(distTitle({ ...base, view: "histogram" })).toBe("How is latency distributed?");
    expect(distTitle({ ...base, view: "ccdf" })).toBe("lat distribution");
  });
});
