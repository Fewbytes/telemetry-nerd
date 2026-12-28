import type { APIResponse, Route } from "@playwright/test";
import { expect, test } from "./fixtures.js";
import { mcpTool, seedPanel } from "./helpers.js";

test("workspace switcher: the URL names the workspace a tab shows; new, open, close, reopen, delete", async ({ page, request, workspace }, testInfo) => {
  const panel = await seedPanel(request, "Is checkout latency in the workspace switcher test elevated?");
  // hold the create response back: the popover is still open when the board changes, the
  // interleaving that made this test flaky under CPU throttle (telemetry-nerd-43z2)
  await page.route("**/api/workspaces", async (route) => {
    if (route.request().method() !== "POST") return route.continue();
    const res = await route.fetch();
    await new Promise((done) => setTimeout(done, 1000));
    await route.fulfill({ response: res });
  });
  await page.goto("/");
  await expect(page).toHaveURL(new RegExp(`#/w/${workspace.id}$`));
  const board = page.locator(`[data-panel-id="${panel.id}"]`);
  await expect(board).toBeVisible();
  const trigger = page.locator(".ws-trigger");
  await expect(trigger).toContainText(workspace.title);

  // a second tab on the same workspace
  const other = await page.context().newPage();
  await other.goto(`/#/w/${workspace.id}`);
  await expect(other.locator(`[data-panel-id="${panel.id}"]`)).toBeVisible();

  // opening the popover refetches the list (counts, "ago", rows missed while the daemon was down)
  const listed = page.waitForRequest((r) => new URL(r.url()).pathname === "/api/workspaces");
  await trigger.click();
  await listed;

  // New investigation "second": this tab opens it (its URL), the other tab stays where it is.
  // A double Enter creates one workspace, not two.
  // unique per attempt: the daemon is shared across retries, so a failed attempt leaves its rows behind
  const nonce = `${testInfo.retry}-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
  const secondTitle = `second ${nonce}`;
  await page.getByRole("button", { name: "New investigation" }).click();
  await page.getByLabel("New investigation title").fill(secondTitle);
  await page.getByLabel("New investigation title").press("Enter");
  await page.keyboard.press("Enter");
  await expect(trigger).toContainText("second");
  await expect(board).toHaveCount(0);
  await expect(page.locator(".empty")).toContainText("second");
  const all = await (await request.get("/api/workspaces")).json();
  const mine = all.workspaces.filter((w: { title: string }) => w.title === secondTitle);
  expect(mine).toHaveLength(1);
  const secondId: string = mine[0].id;
  await expect(page).toHaveURL(new RegExp(`#/w/${secondId}$`));
  // two tabs, two workspaces: nothing on the daemon says what a tab shows
  await expect(other.locator(`[data-panel-id="${panel.id}"]`)).toBeVisible();
  await expect(other.locator(".ws-trigger")).toContainText(workspace.title);

  // open the first from the list: its panel is back; Back returns to the second (the URL owns it)
  await expect(page.locator("#ws-popover")).toHaveCount(0);
  await trigger.click();
  await page.locator(`[data-workspace-id="${workspace.id}"]`).locator(".ws-open").click();
  await expect(board).toBeVisible();
  await expect(trigger).toContainText(workspace.title);
  await expect(page.locator("#ws-popover")).toHaveCount(0);
  await page.goBack();
  await expect(page.locator(".empty")).toContainText("second");
  await page.goForward();
  await expect(board).toBeVisible();

  // rename inline: Esc cancels, Enter saves (the row of the other workspace)
  await trigger.click();
  const row2 = page.locator(`[data-workspace-id="${secondId}"]`);
  await row2.getByRole("button", { name: /^rename/i }).click();
  await page.getByRole("textbox", { name: "Rename workspace" }).fill("discarded");
  await page.getByRole("textbox", { name: "Rename workspace" }).press("Escape");
  await expect(row2).toBeVisible();
  await row2.getByRole("button", { name: /^rename/i }).click();
  await page.getByRole("textbox", { name: "Rename workspace" }).fill(`${secondTitle} renamed`);
  await page.getByRole("textbox", { name: "Rename workspace" }).press("Enter");
  await expect(row2).toContainText(`${secondTitle} renamed`);
  await expect(board).toBeVisible(); // renaming another workspace leaves the board alone

  // close it: gone until "Show closed", where it can be reopened or deleted (only a closed one)
  await expect(row2.getByRole("button", { name: /^delete/i })).toHaveCount(0);
  await row2.getByRole("button", { name: /^close/i }).click();
  await expect(row2).toHaveCount(0);
  await page.getByLabel("Show closed").check();
  await expect(row2).toContainText(`${secondTitle} renamed`);
  await expect(row2).toContainText("closed");
  await row2.getByRole("button", { name: /^reopen/i }).click();
  await expect(row2.getByRole("button", { name: /^close/i })).toBeVisible();
  await row2.getByRole("button", { name: /^close/i }).click();
  await row2.getByRole("button", { name: /^delete/i }).click();
  await expect(row2.getByRole("button", { name: "Keep" + ` ${secondTitle} renamed` })).toBeFocused();
  await row2.getByRole("button", { name: /permanently/ }).click();
  await expect(row2).toHaveCount(0);
  const after = await (await request.get("/api/workspaces?closed=1")).json();
  expect(after.workspaces.some((w: { id: string }) => w.id === secondId)).toBe(false);
  await page.keyboard.press("Escape");
  await expect(page.getByRole("list", { name: "Investigations" })).toHaveCount(0);
  await other.close();
});

test("a closed workspace stays on screen, read-only, and reopens", async ({ page, request, workspace }) => {
  const panel = await seedPanel(request, "Does a closed investigation keep its board?");
  await page.goto("/");
  await expect(page.locator(`[data-panel-id="${panel.id}"]`)).toBeVisible();
  await page.locator(".ws-trigger").click();
  await page.locator(`[data-workspace-id="${workspace.id}"]`).getByRole("button", { name: /^close/i }).click();
  await expect(page.locator("[data-closed-note]")).toBeVisible();
  await expect(page.locator(`[data-panel-id="${panel.id}"]`)).toBeVisible();
  expect((await request.post(`/api/workspaces/${workspace.id}/reopen`, { data: {} })).ok()).toBeTruthy();
  await expect(page.locator("[data-closed-note]")).toHaveCount(0);
});

test("a link to an object opens its own workspace; the agent's work elsewhere is a notice", async ({ page, request, workspace }, testInfo) => {
  const panel = await seedPanel(request, "Where does an old panel link go?");
  const elsewhere = await (await request.post("/api/workspaces", { data: { title: `elsewhere ${testInfo.retry}-${Date.now()}` } })).json();
  const otherId: string = elsewhere.workspace.id;
  // an old link (no workspace in it) and a link naming the wrong workspace both land where it lives
  await page.goto(`/#/panel/${panel.id}`);
  await expect(page).toHaveURL(new RegExp(`#/w/${workspace.id}/p/${panel.id}$`));
  await expect(page.locator(`[data-panel-id="${panel.id}"]`)).toBeVisible();
  await page.goto(`/#/w/${otherId}/p/${panel.id}`);
  await expect(page).toHaveURL(new RegExp(`#/w/${workspace.id}/p/${panel.id}$`));
  await expect(page.locator(`[data-panel-id="${panel.id}"]`)).toBeVisible();

  // the agent (bound to this test's workspace) moves to the other one and opens a panel there:
  // this tab keeps showing what it shows and offers a notice that opens it
  await mcpTool(request, "workspace_switch", { id: otherId });
  const q = await mcpTool(request, "query", { expr: "tn_demo_latency_seconds", start: "now-3h", end: "now-10m", step: "1m" });
  const shown = await mcpTool(request, "show", { dataset: q.dataset, question: "What did the agent open elsewhere?" });
  const notice = page.locator(`[data-notice-workspace="${otherId}"]`);
  await expect(notice).toContainText("opened a panel");
  await expect(page).toHaveURL(new RegExp(`#/w/${workspace.id}/`));
  await notice.getByRole("link").click();
  await expect(page).toHaveURL(new RegExp(`#/w/${otherId}/p/${shown.panel}$`));
  await expect(page.locator(`[data-panel-id="${shown.panel}"]`)).toBeVisible();
  await expect(page.locator(`[data-panel-id="${panel.id}"]`)).toHaveCount(0);
  await expect(notice).toHaveCount(0);
});

test("workspace switcher: focus return, plain-list a11y, closed toggle", async ({ page, request }) => {
  await seedPanel(request, "Is checkout latency in the switcher a11y test elevated?");
  await page.goto("/");
  const trigger = page.locator(".ws-trigger");
  await expect(trigger).toHaveAttribute("aria-expanded", "false");
  await trigger.click();
  await expect(trigger).toHaveAttribute("aria-expanded", "true");
  const popover = page.locator("#ws-popover");
  await expect(trigger).toHaveAttribute("aria-controls", "ws-popover");

  // valid pattern: a plain list, no option roles, no buttons nested in options
  await expect(popover.getByRole("list", { name: "Investigations" })).toBeVisible();
  await expect(popover.getByRole("option")).toHaveCount(0);
  // the open action's name carries the activity and finding text
  await expect(popover.locator(".ws-open").first()).toHaveAccessibleName(/ago|just now/);
  await expect(popover.locator(".ws-open").first()).toHaveAccessibleName(/\d+ findings?/);

  // Esc in the create input returns focus to New investigation; a second Esc closes and focuses the trigger
  await page.getByRole("button", { name: "New investigation" }).click();
  await expect(page.getByLabel("New investigation title")).toHaveAttribute("maxlength", "120"); // the daemon's cap
  await page.getByLabel("New investigation title").press("Escape");
  await expect(page.getByRole("button", { name: "New investigation" })).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(popover).toHaveCount(0);
  await expect(trigger).toBeFocused();

  // Esc in the rename input returns focus to that row's Rename button
  await trigger.click();
  const row = page.locator(".ws-row").first();
  await row.getByRole("button", { name: /^rename/i }).click();
  await expect(page.getByRole("textbox", { name: "Rename workspace" })).toHaveAttribute("maxlength", "120");
  await page.getByRole("textbox", { name: "Rename workspace" }).press("Escape");
  await expect(row.getByRole("button", { name: /^rename/i })).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(popover).toHaveCount(0);
  await expect(trigger).toBeFocused();

  // outside click closes and returns focus to the trigger; "Show closed" resets on close
  await trigger.click();
  await page.getByLabel("Show closed").check();
  await page.locator("body").click({ position: { x: 1, y: 1 } });
  await expect(popover).toHaveCount(0);
  await trigger.click();
  await expect(page.getByLabel("Show closed")).not.toBeChecked();
  // toggling on keeps the current rows visible (no empty flash)
  const rows = page.locator(".ws-row");
  const before = await rows.count();
  await page.getByLabel("Show closed").check();
  await expect(rows).not.toHaveCount(0);
  expect(await rows.count()).toBeGreaterThanOrEqual(before);
});

test("workspace switcher: a slow list response from before a rename cannot revert it (8ubh)", async ({ page, request, workspace }, testInfo) => {
  await seedPanel(request, "Is checkout latency in the stale-list test elevated?");
  const title = `stale ${testInfo.retry}-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
  const created = await request.post("/api/workspaces", { data: { title } });
  expect(created.ok()).toBeTruthy();
  const otherId: string = (await created.json()).workspace.id;
  await page.goto("/");
  await expect(page.locator(".ws-trigger")).toBeVisible();

  // hold the popover's list refetch (the pre-rename state) until the rename has landed
  let release!: () => void;
  const released = new Promise<void>((r) => (release = r));
  let held = false;
  await page.route((u) => u.pathname === "/api/workspaces" && !u.search, async (route) => {
    if (held) return route.continue();
    held = true;
    const stale = await route.fetch();
    await released;
    await route.fulfill({ response: stale });
  });
  await page.locator(".ws-trigger").click();
  await expect.poll(() => held).toBe(true);

  const row = page.locator(`[data-workspace-id="${otherId}"]`);
  await row.getByRole("button", { name: /^rename/i }).click();
  await page.getByRole("textbox", { name: "Rename workspace" }).fill(`${title} renamed`);
  await page.getByRole("textbox", { name: "Rename workspace" }).press("Enter");
  await expect(row).toContainText(`${title} renamed`);
  release();
  // the stale response lands now; the renamed row must stay
  await page.waitForTimeout(500);
  await expect(row).toContainText(`${title} renamed`);
});

test("workspace switcher: a rename and a close show once saved, whatever the list refetches do (rhe2)", async ({ page, request, workspace }, testInfo) => {
  await seedPanel(request, "Is checkout latency in the saved-mutation test elevated?");
  const title = `saved ${testInfo.retry}-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
  const created = await request.post("/api/workspaces", { data: { title } });
  expect(created.ok()).toBeTruthy();
  const otherId: string = (await created.json()).workspace.id;
  await page.goto("/");
  await expect(page.locator(".ws-trigger")).toBeVisible();

  // A loaded daemon (CI: a board of many panels refetching at once) answers list refetches
  // late. Each one is answered by the daemon when issued, but held here until the end.
  const held: { route: Route; response: APIResponse }[] = [];
  let issued = 0;
  await page.route((u) => u.pathname === "/api/workspaces" && !u.search, async (route) => {
    const n = issued++;
    held[n] = { route, response: await route.fetch() };
  });
  await page.locator(".ws-trigger").click();
  await expect.poll(() => held.filter(Boolean).length).toBe(1); // the popover's refetch: pre-rename

  const row = page.locator(`[data-workspace-id="${otherId}"]`);
  await row.getByRole("button", { name: /^rename/i }).click();
  await page.getByRole("textbox", { name: "Rename workspace" }).fill(`${title} renamed`);
  await page.getByRole("textbox", { name: "Rename workspace" }).press("Enter");
  await expect(row).toContainText(`${title} renamed`);
  await row.getByRole("button", { name: /^close/i }).click();
  await expect(row).toHaveCount(0);

  // the refetches land, the one from before the rename last: the list must not regress
  await expect.poll(() => held.filter(Boolean).length).toBe(issued);
  for (const h of held.slice(1)) await h.route.fulfill({ response: h.response });
  await held[0].route.fulfill({ response: held[0].response });
  await page.waitForTimeout(500);
  await expect(row).toHaveCount(0);
  await page.getByLabel("Show closed").check();
  await expect(row).toContainText(`${title} renamed`);
});
