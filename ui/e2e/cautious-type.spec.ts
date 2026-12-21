import { mkdirSync } from "node:fs";
import { expect, test } from "./fixtures.js";
import { mcpTool } from "./helpers.js";

// t2e5.6: with no type, unit or bounds from anyone, a line is drawn under the cautious model: never
// merged (it may be a percentile), a rising series noted as possibly a counter, the axis marked
// "unit unknown", and no reference range.
const MIN = 60_000;
const T0 = Date.UTC(2026, 0, 5, 9, 0);
const SHOTS = "e2e-shots";

test("an untyped rising series is labelled undetermined, may need rate(), unit unknown", async ({ page, request }) => {
  const ts = Array.from({ length: 600 }, (_, i) => T0 + i * MIN);
  const res = await mcpTool(request, "plot_data", {
    question: "How does the hit total move?",
    series: [{ label: "hits", ts, values: ts.map((_, i) => i * 3 + (i % 2)) }],
  });
  const data = await (await request.get(`/api/panels/${res.panel}/data?width=300`)).json();
  expect(data.effective_step_ms).toBe(MIN); // 600 steps on 300 px: still its own step
  await page.goto("/");
  const el = page.locator(`[data-panel-id="${res.panel}"]`);
  await expect(el.locator(".plot canvas").first()).toBeVisible();
  await expect(el.locator('[data-note^="type_undetermined:"]')).toContainText("may be a percentile");
  await expect(el.locator('[data-note^="possibly_counter:"]')).toContainText("Type unknown, may need rate()");
  // the y-axis title ("unit unknown") is painted on the canvas: the screenshot shows it
  mkdirSync(SHOTS, { recursive: true });
  await el.screenshot({ path: `${SHOTS}/cautious-type-light.png` });
});

test("a caller-stated gauge carries no type note", async ({ page, request }) => {
  const ts = Array.from({ length: 30 }, (_, i) => T0 + i * MIN);
  const res = await mcpTool(request, "plot_data", {
    question: "How deep is the queue?", metric_type: "gauge", unit: "jobs",
    series: [{ label: "queue", ts, values: ts.map((_, i) => 5 + (i % 4)) }],
  });
  await page.goto("/");
  const el = page.locator(`[data-panel-id="${res.panel}"]`);
  await expect(el.locator(".plot canvas").first()).toBeVisible();
  await expect(el.locator('[data-note^="type_undetermined:"]')).toHaveCount(0);
  await expect(el.locator('[data-note^="possibly_counter:"]')).toHaveCount(0);
});
