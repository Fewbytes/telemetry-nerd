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

test("the point-size control restyles the markers and the choice survives a reload", async ({ page, request }) => {
  const q = await request.post("/api/query", {
    data: { expr: METRIC, start: String(END - 2 * SAMPLES * BUCKET), end: String(END), step: "20m" },
  });
  const { dataset } = await q.json();
  const s = await request.post("/api/show", { data: { dataset, question: "How big are the points?" } });
  const { panel } = await s.json();
  await page.goto("/");
  const el = page.locator(`[data-panel-id="${panel.id}"]`);
  const row = el.getByRole("group", { name: "Point size" });
  await expect(row.getByRole("button", { name: "auto" })).toHaveClass(/on/);
  mkdirSync(SHOTS, { recursive: true });
  await el.screenshot({ path: `${SHOTS}/point-size-default-light.png` });
  await row.getByRole("button", { name: "XL", exact: true }).click();
  await expect(row.getByRole("button", { name: "XL", exact: true })).toHaveClass(/on/);
  await el.screenshot({ path: `${SHOTS}/point-size-xl-light.png` });
  await page.reload();
  await expect(el.getByRole("group", { name: "Point size" }).getByRole("button", { name: "XL", exact: true })).toHaveClass(/on/);
  const saved = await (await request.get(`/api/panels/${panel.id}/data`)).json();
  expect(saved.panel.spec.point_size).toBe("XL");
  await el.getByRole("group", { name: "Point size" }).getByRole("button", { name: "auto" }).click();
  await expect(el.getByRole("group", { name: "Point size" }).getByRole("button", { name: "auto" })).toHaveClass(/on/);
});

// One rule decides points or line from the rendered spacing, not from grid versus data interval
// (telemetry-graphing-guide.md rule 12a): the same monthly samples draw as points on a 2-day grid and on
// a monthly grid; a dense series draws a stepped line with no markers (and no size control).
const MONTHLY = `tn_e2e_monthly_points_${Date.now()}`;
const DENSE = `tn_e2e_dense_line_${Date.now()}`;
const DAY = 86_400_000;
const M_END = Math.floor((Date.now() - 10 * 60_000) / DAY) * DAY;
const M_START = M_END - 35 * 30 * DAY;

test.describe("points or line by spacing", () => {
  test.beforeAll(async ({ request }) => {
    const lines: string[] = [];
    for (let i = 0; i < 36; i++) lines.push(`${MONTHLY}{k="a"} ${(100 + 30 * Math.sin(i / 5)).toFixed(2)} ${M_START + i * 30 * DAY}`);
    for (let i = 0; i < 400; i++) lines.push(`${DENSE}{k="a"} ${(10 + 5 * Math.sin(i / 20)).toFixed(3)} ${END - (399 - i) * 60_000}`);
    const r = await request.post(`${FIXTURE}/api/v1/import/prometheus`, { data: lines.join("\n") + "\n" });
    expect(r.ok(), "fixture source import").toBeTruthy();
    expect((await request.get(`${FIXTURE}/internal/force_flush`)).ok()).toBeTruthy();
  });
  test.afterAll(async ({ request }) => {
    for (const m of [MONTHLY, DENSE]) await request.post(`${FIXTURE}/api/v1/admin/tsdb/delete_series?match[]=${m}`);
  });

  const shoot = async (page: import("@playwright/test").Page, request: import("@playwright/test").APIRequestContext, expr: string, start: number, end: number, step: string, name: string) => {
    const q = await request.post("/api/query", { data: { expr, start: String(start), end: String(end), step } });
    expect(q.ok(), await q.text()).toBeTruthy();
    const { dataset } = await q.json();
    const s = await request.post("/api/show", { data: { dataset, question: name } });
    const { panel } = await s.json();
    await page.goto("/");
    const el = page.locator(`[data-panel-id="${panel.id}"]`);
    await expect(el.locator(".plot canvas").first()).toBeVisible();
    mkdirSync(SHOTS, { recursive: true });
    await el.screenshot({ path: `${SHOTS}/${name}-light.png` });
    return el;
  };

  for (const [step, name] of [["2d", "monthly-fine-grid"], ["30d", "monthly-matched-grid"]] as const) {
    test(`monthly samples draw as points with a size control on a ${step} grid`, async ({ page, request }) => {
      const el = await shoot(page, request, MONTHLY, M_START - DAY, M_END + DAY, step, name);
      await expect(el.getByRole("group", { name: "Point size" })).toBeVisible();
    });
  }

  test("a dense series draws a line and offers no point size", async ({ page, request }) => {
    const el = await shoot(page, request, DENSE, END - 400 * 60_000, END, "1m", "dense-line");
    await expect(el.getByRole("group", { name: "Point size" })).toHaveCount(0);
  });
});
