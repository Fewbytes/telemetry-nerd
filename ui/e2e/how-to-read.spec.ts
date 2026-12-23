import { expect, test } from "./fixtures.js";
import { mcpTool } from "./helpers.js";

// The panel ? (bead ko3e): a non-modal popover in the panel's flow that explains the chart shown
// now. It follows a view switch inside the panel and closes on Esc or a click outside the panel.
test("? on a distribution panel explains the active view and follows a view switch", async ({ page, request }) => {
  const q = await request.post("/api/query-distribution", {
    data: { selector: "tn_demo_request_duration_seconds_bucket", by: ["instance"], start: "now-3h", end: "now-10m" },
  });
  expect(q.ok()).toBeTruthy();
  const { dataset } = await q.json();
  const now = Date.now();
  // two time ranges, so the Q-Q view is offered too
  const windows = [
    { start: String(now - 3 * 3600_000), end: String(now - 2 * 3600_000), label: "earlier" },
    { start: String(now - 3600_000), end: String(now - 600_000), label: "recent" },
  ];
  const shown = await mcpTool(request, "show", { dataset, question: "how to read: distribution", unit: "s", mark: "histogram", windows });
  await page.goto("/");
  const el = page.locator(`[data-panel-id="${shown.panel}"]`);
  const chart = el.locator("canvas.distribution").first();
  await expect(chart).toBeVisible();

  const help = el.locator("[data-how-to-read]");
  const pop = el.locator("[data-how-to-read-pop]");
  await expect(help).toHaveAttribute("title", "How to read this chart");
  await expect(pop).toHaveCount(0);
  await help.click();
  await expect(help).toHaveAttribute("aria-expanded", "true");
  await expect(pop).toHaveAttribute("data-how-to-read-keys", "histogram.histogram");
  await expect(pop).toContainText("Histogram.");

  // in the panel's flow above the chart: it covers no part of it
  const pb = await pop.boundingBox();
  const cb = await chart.boundingBox();
  expect(pb && cb && pb.y + pb.height <= cb.y).toBeTruthy();

  // a view switch keeps it open and swaps the text
  const facet = el.locator(".facet").first();
  await facet.getByRole("button", { name: "CCDF", exact: true }).click();
  await expect(pop).toHaveAttribute("data-how-to-read-keys", "histogram.ccdf");
  await expect(pop).toContainText("complementary cumulative distribution");
  await facet.getByRole("button", { name: "Q-Q", exact: true }).click();
  await expect(pop).toHaveAttribute("data-how-to-read-keys", "histogram.qq");
  await expect(pop).toContainText("quantile–quantile");

  // Esc closes it and gives the focus back to the ?
  await page.keyboard.press("Escape");
  await expect(pop).toHaveCount(0);
  await expect(help).toBeFocused();

  // ? toggles; a click outside the panel closes it
  await help.click();
  await expect(pop).toHaveAttribute("data-how-to-read-keys", "histogram.qq");
  await help.click();
  await expect(pop).toHaveCount(0);
  await help.click();
  await expect(pop).toBeVisible();
  await page.locator("body").dispatchEvent("mousedown");
  await expect(pop).toHaveCount(0);

  // simple mode keeps the ?
  await page.locator("[data-mode-toggle=simple]").click();
  await expect(help).toBeVisible();
  await help.click();
  await expect(pop).toHaveAttribute("data-how-to-read-keys", "histogram.qq");
});
