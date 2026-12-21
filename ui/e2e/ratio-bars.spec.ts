import { mkdirSync } from "node:fs";
import { expect, test } from "./fixtures.js";
import { mcpTool } from "./helpers.js";

// hdy7: ratios the caller declares (scale="ratio") sit on a log axis centred on x1, with a marked
// no-change line, ticks, and a value on every bar; grouped bars get the value axis too.
const SHOTS = "e2e-shots";
const UNITS = ["North", "South", "East", "West", "Harbour", "Airport", "Old City", "Hills", "Valley", "Coast", "Centre", "Lakes"];

test("a grouped ratio bar chart of 12 categories shows the x1 line, ticks and every value", async ({ page, request }) => {
  const res = await mcpTool(request, "plot_data", {
    question: "How did reports per unit change against 2021?",
    kind: "bar_grouped",
    scale: "ratio",
    labels: UNITS,
    data: {
      "2024 / 2021": [1.8, 0.62, 1.05, 2.4, 0.9, 1.3, 0.45, 1.0, 1.15, 0.8, 1.6, 0.7],
      "2023 / 2021": [1.4, 0.8, 1.1, 1.9, 0.95, 1.2, 0.6, 0.98, 1.05, 0.85, 1.3, 0.75],
    },
    intervals: { "2024 / 2021": [[1.5, 2.1], null, null, [2.0, 2.9], null, null, null, null, null, null, null, null] },
    unit: "count / 2021 count",
  });
  await page.goto("/");
  await page.getByLabel("Theme").selectOption("light");
  const el = page.locator(`[data-panel-id="${res.panel}"]`);
  const plot = el.locator("[data-bar-plot]");
  await expect(plot).toHaveAttribute("data-bar-scale", "ratio");
  await expect(plot.locator("[data-bar-no-change]")).toHaveText("no change");
  await expect(plot.locator('[data-bar-tick="×1"]')).toHaveCount(1);
  expect(await plot.locator("[data-bar-tick]").count()).toBeGreaterThanOrEqual(3);
  await expect(plot.locator("[data-bar-axis-title]")).toContainText("log scale");
  await expect(plot.locator("[data-bar-value]")).toHaveCount(24);
  await expect(plot.locator('[data-bar-value="West"]').first()).toHaveText("×2.4");
  await expect(plot.locator('[data-bar-value="Old City"]').first()).toHaveText("×0.45");
  // a ratio below 1 grows down from the no-change line, above 1 up
  await expect(plot.locator('rect[data-bar="Old City"]').first()).toHaveAttribute("data-bar-direction", "down");
  await expect(plot.locator('rect[data-bar="West"]').first()).toHaveAttribute("data-bar-direction", "up");
  await expect(plot.locator("[data-bar-whisker]")).toHaveCount(2);
  mkdirSync(SHOTS, { recursive: true });
  await el.screenshot({ path: `${SHOTS}/ratio-bars-grouped-light.png` });
});

test("plain amount bars keep a zero baseline and gain a labelled value axis", async ({ page, request }) => {
  const res = await mcpTool(request, "plot_data", {
    question: "Which service errs most?", kind: "bar", labels: ["api", "db", "web"], data: [412, 90, 7], unit: "errors",
  });
  await page.goto("/");
  const plot = page.locator(`[data-panel-id="${res.panel}"] [data-bar-plot]`);
  await expect(plot).toHaveAttribute("data-bar-scale", "linear");
  await expect(plot.locator('[data-bar-tick="0"]')).toHaveCount(1);
  await expect(plot.locator("[data-bar-axis-title]")).toHaveText("errors");
  await expect(plot.locator("[data-bar-no-change]")).toHaveCount(0);
  await expect(plot.locator('[data-bar-value="api"]')).toHaveText("412");
});
