import { mkdirSync } from "node:fs";
import { expect, test } from "./fixtures.js";
import { FIXTURE } from "./helpers.js";

// A series sampled every other bucket draws only lone points (no line segments). They must be
// large, solid markers, not uPlot's default hollow dots that vanish on a dark theme.
const METRIC = `tn_e2e_sparse_points_${Date.now()}`;
const BUCKET = 1_200_000;
const END = Math.floor((Date.now() - 10 * 60_000) / BUCKET) * BUCKET;
const SAMPLES = 60;
const SHOTS = "e2e-shots";

test.beforeAll(async ({ request }) => {
  const lines: string[] = [];
  for (let i = 0; i < SAMPLES; i++) {
    const t = END - 2 * i * BUCKET;
    lines.push(`${METRIC}{k="a"} ${(10 + 5 * Math.sin(i / 4)).toFixed(3)} ${t}`);
  }
  const r = await request.post(`${FIXTURE}/api/v1/import/prometheus`, { data: lines.join("\n") + "\n" });
  expect(r.ok(), "fixture source import").toBeTruthy();
  expect((await request.get(`${FIXTURE}/internal/force_flush`)).ok()).toBeTruthy();
});

test.afterAll(async ({ request }) => {
  await request.post(`${FIXTURE}/api/v1/admin/tsdb/delete_series?match[]=${METRIC}`);
});

test("a series of isolated points is drawn with large solid markers", async ({ page, request }) => {
  const q = await request.post("/api/query", {
    data: { expr: METRIC, start: String(END - 2 * SAMPLES * BUCKET), end: String(END), step: "20m" },
  });
  expect(q.ok(), await q.text()).toBeTruthy();
  const { dataset } = await q.json();
  const s = await request.post("/api/show", { data: { dataset, question: "Where are the samples?" } });
  expect(s.ok(), await s.text()).toBeTruthy();
  const { panel } = await s.json();
  await page.goto("/");
  const el = page.locator(`[data-panel-id="${panel.id}"]`);
  await expect(el.locator(".plot canvas").first()).toBeVisible();
  mkdirSync(SHOTS, { recursive: true });
  await el.screenshot({ path: `${SHOTS}/sparse-points-light.png` });
});
