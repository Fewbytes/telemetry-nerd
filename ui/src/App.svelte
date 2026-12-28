<script lang="ts">
  import { createWorkspace } from "./lib/workspace.svelte";
  import { theme } from "./lib/theme.svelte";
  import { mode } from "./lib/mode.svelte";

  // runtime validation instead of a template cast
  const setTheme = (v: string): void => {
    if (v === "light" || v === "dark" || v === "system") theme.set(v);
  };
  import PanelView from "./Panel.svelte";
  import PanelGroupView from "./components/PanelGroup.svelte";
  import ClosedList from "./components/ClosedList.svelte";
  import { layoutItems } from "./lib/groups";
  import Sidebar from "./components/Sidebar.svelte";
  import ConnectionPill from "./components/ConnectionPill.svelte";
  import SettingsMenu from "./components/SettingsMenu.svelte";
  import WorkspaceSwitcher from "./components/WorkspaceSwitcher.svelte";
  import CatalogView from "./components/CatalogView.svelte";
  import ProposalsView from "./components/ProposalsView.svelte";
  import { fetchHealth, fetchProposals, fetchWorkspaces, locateObject, type Proposals } from "./lib/api";
  import { chartsWorkspaceId, defaultWorkspaceId, noticeText } from "./lib/workspaces";
  import { domIdOf, objectHref, parseHash, workspaceHref, type Page } from "./lib/route";
  import { setContext } from "svelte";
  import { refTargets } from "./lib/refs";
  import CodeView from "./components/CodeView.svelte";
  import HighlightStrip from "./components/HighlightStrip.svelte";
  import { scrollIfOffscreen, syncHighlightClasses } from "./lib/refHighlight";
  import type { Highlight } from "./lib/highlights";
  import { downloadWorkspacePdf } from "./lib/exportPdf";

  // The URL owns the workspace this tab shows (lib/route.ts): `#/w/<wid>[/catalog|/proposals|
  // /<kind>/<id>]`. A hash without one (an old link, or none) is resolved once and replaced.
  let hash = $state(location.hash);
  const go = (h: string, replace = false) => {
    if (replace) history.replaceState(null, "", h); // replaceState fires no hashchange
    else location.hash = h;
    hash = location.hash;
  };
  $effect(() => {
    const sync = () => (hash = location.hash);
    window.addEventListener("hashchange", sync);
    return () => window.removeEventListener("hashchange", sync);
  });
  const parsed = $derived(parseHash(hash));

  const ws = createWorkspace({ onGone: () => go("#/", true) });
  // threads read presence for per-message delivery state without prop drilling
  setContext("presence", () => ws.presence);
  // message text resolves object ids (p3, f2) to hover/click chips
  setContext("refs", () => (ws.snapshot ? refTargets(ws.snapshot) : new Map()));
  setContext("highlights", () => ws.highlights);
  setContext("catalogSeq", () => ws.catalogSeq);
  // links in the board name the workspace it is of
  setContext("viewed", () => ws.viewed);
  // the read-only code view (tier-2 nodes): opened from panel provenance, the run list and c-id chips
  let codeOpen = $state<string | null>(null);
  const openCode = (id: string): void => { codeOpen = id; };
  setContext("openCode", openCode);
  $effect(() => ws.start());

  // a hash without a workspace: the Charts page, one object (where it lives), or the most
  // recently used open investigation
  let routeError = $state<string | null>(null);
  let resolving = "";
  $effect(() => {
    const r = parsed;
    if (r.wid !== null || r.legacy === null || resolving === hash) return;
    const asked = (resolving = hash);
    const done = (h: string | null, why: string) => {
      if (location.hash !== asked && asked !== "") return; // navigated meanwhile
      if (h === null) { routeError = why; return; }
      routeError = null;
      go(h, true);
    };
    const legacy = r.legacy;
    if (legacy.kind === "object") {
      locateObject(legacy.id)
        .then((o) => done(objectHref(o.workspace_id, o.id), ""))
        .catch(() => fetchWorkspaces().then((l) => done(
          defaultWorkspaceId(l.workspaces) && workspaceHref(defaultWorkspaceId(l.workspaces)!),
          `no object ${legacy.id}`,
        )))
        .catch((e) => (routeError = String(e)));
    } else {
      fetchWorkspaces()
        .then((l) => {
          if (legacy.kind === "charts") {
            const c = chartsWorkspaceId(l.workspaces);
            done(c && (legacy.panel ? objectHref(c, legacy.panel) : workspaceHref(c)), "No charts yet. Ask Claude to graph something.");
          } else {
            const w = defaultWorkspaceId(l.workspaces);
            done(w && workspaceHref(w, r.page), "No open investigation: start one from the workspace menu.");
          }
        })
        .catch((e) => (routeError = String(e)));
    }
  });
  $effect(() => {
    if (parsed.wid !== null) {
      routeError = null;
      resolving = ""; // a later hash without a workspace resolves again
      ws.view(parsed.wid);
    }
  });

  // The Charts page is a workspace of kind "charts": panels only, no sidebar or investigation views.
  const isCharts = $derived(ws.snapshot?.workspace.kind === "charts");
  setContext("chartsPage", () => isCharts);
  const chartsId = $derived(chartsWorkspaceId(ws.workspaces));

  // the UI and the daemon are built/deployed separately (bead: "ui version and server/daemon
  // version... could be they don't match"): fetched once, shown next to the UI's own build sha
  // so a mismatch is visible instead of silently confusing a freshness check
  let daemonCommit = $state<string | null>(null);
  // t2e5.9: a daemon without a catalog (TN_CATALOG=off) has no Catalog or Proposals pages and no
  // metric card; an older daemon does not say, and has one
  let catalogOn = $state(true);
  setContext("catalogEnabled", () => catalogOn);
  $effect(() => {
    fetchHealth()
      .then((h) => {
        daemonCommit = h.commit;
        catalogOn = h.catalog !== false;
      })
      .catch(() => {}); // the connection pill already reports daemon reachability
  });

  // accent every highlighted target; re-runs on snapshot change so re-rendered DOM keeps it
  let seen = new Map<string, Highlight>();
  $effect(() => {
    const targets = ws.snapshot ? refTargets(ws.snapshot) : new Map();
    const current = ws.highlights;
    syncHighlightClasses(
      [...current.values()].map((h) => ({ domId: targets.get(h.id)?.domId ?? null, author: h.author })),
    );
    // bring a new Claude highlight into view once; the user's own pins are where they already are
    for (const h of current.values()) {
      if (seen.get(h.id) !== h && h.author === "claude") scrollIfOffscreen(targets.get(h.id)?.domId ?? null);
    }
    seen = new Map(current);
  });

  // three views in one page: panels (default), the catalog and the retrospective proposals;
  // evidence links (#/w/<wid>/p/<id>) go back to the panels
  const route = $derived<Page>(isCharts || !catalogOn ? "panels" : parsed.page);
  const viewedId = $derived(ws.viewed ?? "");

  // proposals are global (they outlive workspaces): fetched on start, on any proposal/lesson
  // event and on a workspace switch (evidence links depend on the workspace on screen)
  let proposals = $state.raw<Proposals | null>(null);
  let proposalsError = $state<string | null>(null);
  const loadProposals = (): Promise<void> =>
    fetchProposals()
      .then((p) => { proposals = p; proposalsError = null; })
      .catch((e) => { proposalsError = String(e); });
  $effect(() => {
    void ws.proposalsSeq;
    void ws.snapshot?.workspace.id;
    loadProposals();
  });
  const pending = $derived(proposals?.pending ?? 0);

  // workspace-to-PDF export (bead w7ht): every open panel's chart plus the question,
  // hypotheses and findings, in one document for sharing/archiving
  let exportBusy = $state(false);
  let exportError = $state<string | null>(null);
  const exportPdf = () => {
    if (!ws.snapshot || exportBusy) return;
    exportBusy = true;
    exportError = null;
    downloadWorkspacePdf(ws.snapshot)
      .catch((e) => (exportError = String(e)))
      .finally(() => (exportBusy = false));
  };

  const panels = $derived((ws.snapshot?.panels ?? []).filter((p) => !p.closed));
  const threads = $derived(ws.snapshot?.threads ?? []); // anchored ones render inside Panel
  // panels of one binding view (bead czt.3) render together as a group
  const items = $derived(layoutItems(panels, ws.snapshot?.groups ?? []));

  // a link to one object: scrolled to once the board shows it; one that is not on this
  // workspace's board (a link from elsewhere naming the wrong workspace) opens where it lives
  let located = "";
  $effect(() => {
    const { wid, target } = parsed;
    const snap = ws.snapshot;
    if (wid === null || target === null || snap === null || snap.workspace_id !== wid) return;
    const dom = domIdOf(target);
    const el = dom ? document.getElementById(dom) : null;
    if (el) { el.scrollIntoView(); return; }
    if (refTargets(snap).has(target) || snap.groups?.some((g) => g.id === target) || located === hash) return;
    located = hash;
    locateObject(target)
      .then((o) => { if (o.workspace_id !== wid && parsed.target === target) go(objectHref(o.workspace_id, o.id), true); })
      .catch(() => {}); // unknown: the board shows what there is
  });
</script>

<main>
  <div class="app-header">
    <h1 class="brand"><img src="/icon.svg" alt="" width="32" height="32" />Telemetry Nerd</h1>
    <nav class="views" aria-label="Views">
      {#if !isCharts}
        <a href={workspaceHref(viewedId)} aria-current={route === "panels" ? "page" : undefined}>Panels</a>
        {#if catalogOn}
          <a href={workspaceHref(viewedId, "catalog")} aria-current={route === "catalog" ? "page" : undefined} data-catalog-link>Catalog</a>
          <a href={workspaceHref(viewedId, "proposals")} aria-current={route === "proposals" ? "page" : undefined} data-proposals-link>
            Proposals{#if pending > 0}<span class="count-badge" data-pending={pending}><span class="sr-only">, </span>{pending}<span class="sr-only"> awaiting review</span></span>{/if}
          </a>
        {/if}
      {/if}
      {#if chartsId}<a href={workspaceHref(chartsId)} data-charts-link aria-current={isCharts ? "page" : undefined}>Charts</a>{/if}
    </nav>
    <div class="header-controls">
      <span class="mode-toggle" role="group" aria-label="Display mode">
        {#each ["simple", "nerd"] as const as m (m)}
          <button
            type="button" data-mode-toggle={m} aria-pressed={mode.effective === m}
            class:on={mode.effective === m} onclick={() => mode.setOverride(m)}
          >{m}</button>
        {/each}
      </span>
      <WorkspaceSwitcher active={ws.snapshot?.workspace ?? null} workspaces={ws.workspaces} onopen={ws.refreshWorkspaces} onsaved={ws.applyWorkspace} />
      <button
        type="button" class="export-pdf" data-export-pdf
        disabled={!ws.snapshot || exportBusy}
        aria-label="Export workspace to PDF"
        onclick={exportPdf}
      >{exportBusy ? "Exporting…" : "Export PDF"}</button>
      <ConnectionPill daemon={ws.daemon} presence={ws.presence} />
      <SettingsMenu />
      <span
        class="build-sha"
        class:mismatch={daemonCommit !== null && daemonCommit !== "unknown" && daemonCommit !== __GIT_SHA__}
        data-build-sha
        data-daemon-commit={daemonCommit}
        title="UI build {__GIT_SHA__} · daemon build {daemonCommit ?? '…'}{daemonCommit && daemonCommit !== __GIT_SHA__ ? ' — these differ' : ''}"
      >ui {__GIT_SHA__} · daemon {daemonCommit ?? "…"}</span>
      <select
        class="theme-toggle"
        value={theme.setting}
        aria-label="Theme"
        onchange={(e) => setTheme(e.currentTarget.value)}
      >
        <option value="system">system</option>
        <option value="light">light</option>
        <option value="dark">dark</option>
      </select>
    </div>
  </div>
  {#if ws.error}<div class="error">{ws.error}</div>{/if}
  {#if routeError}<div class="error" data-route-error role="alert">{routeError}</div>{/if}
  {#if ws.notices.length > 0}
    <ul class="notices" aria-label="Activity in other workspaces" data-notices>
      {#each ws.notices as n (n.workspace_id)}
        <li class="notice" data-notice-workspace={n.workspace_id}>
          <a href={n.object ? objectHref(n.workspace_id, n.object) : workspaceHref(n.workspace_id)} onclick={() => ws.dismissNotice(n.workspace_id)}>{noticeText(n)}</a>
          <button type="button" class="notice-dismiss" aria-label="Dismiss" onclick={() => ws.dismissNotice(n.workspace_id)}>×</button>
        </li>
      {/each}
    </ul>
  {/if}
  {#if ws.snapshot?.workspace.closed}<div class="closed-note" data-closed-note>This investigation is closed: read-only. Reopen it from the workspace menu to change it.</div>{/if}
  {#if exportError}<div class="error" data-export-error role="alert">Export failed: {exportError}</div>{/if}
  <HighlightStrip highlights={ws.highlights} />
  {#if route === "catalog"}<CatalogView />{/if}
  {#if route === "proposals"}
    <ProposalsView data={proposals} active={ws.snapshot?.workspace.id ?? null} error={proposalsError} onreload={loadProposals} />
  {/if}
  <div class="layout" class:charts-only={isCharts} hidden={route !== "panels"}>
    <div class="panels">
      {#if panels.length === 0}
        {#if isCharts}
          <p class="empty">No charts yet. Ask Claude to graph something.</p>
        {:else}
          <p class="empty">No panels yet in {ws.snapshot?.workspace.title ?? "this workspace"}. Ask Claude a question about your metrics.</p>
        {/if}
      {/if}
      {#each items as item (item.kind === "group" ? item.group.id : item.panel.id)}
        {#if item.kind === "group"}
          <PanelGroupView group={item.group} members={item.members} annotations={ws.snapshot?.annotations ?? []} {threads} />
        {:else}
          <PanelView panel={item.panel} annotations={ws.snapshot?.annotations ?? []} {threads} />
        {/if}
      {/each}
      <ClosedList snapshot={ws.snapshot} />
    </div>
    {#if !isCharts}<Sidebar snapshot={ws.snapshot} onopencode={openCode} highlighted={[...ws.highlights.keys()]} />{/if}
  </div>
  {#if codeOpen}
    <CodeView
      id={codeOpen} runs={ws.snapshot?.code ?? []} panels={ws.snapshot?.panels ?? []}
      onclose={() => (codeOpen = null)} onopen={openCode}
    />
  {/if}
</main>
