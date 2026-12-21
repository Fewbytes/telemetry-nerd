import { expect, test } from "./fixtures.js";
import { mcpTool } from "./helpers.js";

// t2e5.10: plot_data panels have no source semantics. Their coverage rug comes from what the caller
// stated: a step with no value is "no value supplied", never "no samples" or "series not seen yet".
const MIN = 60_000;
const T0 = Date.UTC(2026, 0, 5, 9, 0);

test("caller data with nulls draws a rug of exactly the steps without a value", async ({ page, request }) => {
  const ts = Array.from({ length: 12 }, (_, i) => T0 + i * MIN);
  const cats = ts.map((_, i) => (i < 3 || i === 7 ? null : 10 + i));
  const dogs = ts.map((_, i) => 20 + i);
  const res = await mcpTool(request, "plot_data", { question: "Which pets were counted when?", data: { ts, cats, dogs } });
  expect(res.series).toEqual(["cats: n=8, missing=4", "dogs: n=12, missing=0"]);
  await page.goto("/");
  const el = page.locator(`[data-panel-id="${res.panel}"]`);
  const rug = el.locator("[data-rug]");
  await expect(rug).toBeVisible();
  await expect(el.locator('[data-note^="missing_data:"]').filter({ hasText: "no value supplied at 4 of 12 steps" })).toBeVisible();
  // the first cell of the rug is a leading null: missing, not "not seen yet"
  const over = await el.locator(".u-over").first().boundingBox();
  const box = await rug.boundingBox();
  if (!over || !box) throw new Error("rug not laid out");
  await page.mouse.move(over.x + 3, box.y + 4);
  const tip = el.locator(".rug-tip");
  await expect(tip).toBeVisible();
  await expect(tip).toContainText("no value supplied");
  await expect(tip).not.toContainText(/samples|not seen/);
});
