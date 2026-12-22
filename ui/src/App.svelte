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
  import { fetchHealth, fetchProposals, openWorkspace, type Proposals } from "./lib/api";
  import { chartsHashPanel, chartsWorkspaceId } from "./lib/workspaces";
  import { setContext } from "svelte";
  import { refTargets } from "./lib/refs";
  import CodeView from "./components/CodeView.svelte";
  import HighlightStrip from "./components/HighlightStrip.svelte";
  import { scrollIfOffscreen, syncHighlightClasses } from "./lib/refHighlight";
  import type { Highlight } from "./lib/highlights";
  import { downloadWorkspacePdf } from "./lib/exportPdf";

  const ws = createWorkspace();
  // threads read presence for per-message delivery state without prop drilling
  setContext("presence", () => ws.presence);
  // message text resolves object ids (p3, f2) to hover/click chips
  setContext("refs", () => (ws.snapshot ? refTargets(ws.snapshot) : new Map()));
  setContext("highlights", () => ws.highlights);
  setContext("catalogSeq", () => ws.catalogSeq);
  // the read-only code view (tier-2 nodes): opened from panel provenance, the run list and c-id chips
  let codeOpen = $state<string | null>(null);
  const openCode = (id: string): void => { codeOpen = id; };
  setContext("openCode", openCode);
  $effect(() => ws.start());

  // The Charts page is a workspace of kind "charts": panels only, no sidebar or investigation views.
  const isCharts = $derived(ws.snapshot?.workspace.kind === "charts");
  setContext("chartsPage", () => isCharts);
  const chartsId = $derived(chartsWorkspaceId(ws.workspaces));
  let chartsError = $state<string | null>(null);
  // `#/charts` and `#/charts/p3` (the url ad-hoc tools return) open the Charts workspace; the list
  // is refetched once per visit because the page may have been created since it was last loaded;
  // the hash is rewritten once opened so a later switch away is not undone by this effect
  let listedFor = "";
  // reactive copy of the hash: a chart drawn while another workspace is open moves it to #/charts/..
  let hash = $state(location.hash);
  $effect(() => {
    const sync = () => (hash = location.hash);
    window.addEventListener("hashchange", sync);
    return () => window.removeEventListener("hashchange", sync);
  });
  $effect(() => {
    if (!hash.startsWith("#/charts") || !ws.snapshot || isCharts) return;
    if (chartsId) {
      openWorkspace(chartsId)
        .then((r) => {
          chartsError = null;
          const panel = chartsHashPanel(hash);
          history.replaceState(null, "", panel ? `#/panel/${panel}` : "#/panels");
          hash = location.hash; // replaceState fires no hashchange
          ws.applyWorkspace(r.workspace);
        })
        .catch((e) => (chartsError = String(e)));
    } else if (listedFor !== hash) {
      listedFor = hash;
      ws.refreshWorkspaces();
    }
  });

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
  // evidence links (#/panel/p3, #/finding/f2) go back to the panels
  type Route = "panels" | "catalog" | "proposals";
  const routeOf = (h: string): Route => {
    if (isCharts || !catalogOn) return "panels";
    if (h.startsWith("#/catalog")) return "catalog";
    if (h.startsWith("#/proposals")) return "proposals";
    return "panels";
  };
  let route = $state<Route>(routeOf(location.hash));
  $effect(() => {
    route = routeOf(location.hash); // again once health says whether there is a catalog
    const sync = () => (route = routeOf(location.hash));
    window.addEventListener("hashchange", sync);
    return () => window.removeEventListener("hashchange", sync);
  });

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

  $effect(() => {
    const scrollToHash = () => {
      const match = location.hash.match(/^#\/(panel|group|finding|charts)\/(\w+)$/);
      if (match && panels.length > 0) {
        document.getElementById(`${match[1] === "charts" ? "panel" : match[1]}-${match[2]}`)?.scrollIntoView();
      }
    };
    scrollToHash();
    // evidence-ref links (#/panel/pN) only change the hash; listen for that too
    window.addEventListener("hashchange", scrollToHash);
    return () => window.removeEventListener("hashchange", scrollToHash);
  });
</script>

<main>
  <div class="app-header">
    <h1 class="brand"><img src="/icon.svg" alt="" width="32" height="32" />Telemetry Nerd</h1>
    <nav class="views" aria-label="Views">
      {#if !isCharts}
        <a href="#/panels" aria-current={route === "panels" ? "page" : undefined}>Panels</a>
        {#if catalogOn}
          <a href="#/catalog" aria-current={route === "catalog" ? "page" : undefined} data-catalog-link>Catalog</a>
          <a href="#/proposals" aria-current={route === "proposals" ? "page" : undefined} data-proposals-link>
            Proposals{#if pending > 0}<span class="count-badge" data-pending={pending}><span class="sr-only">, </span>{pending}<span class="sr-only"> awaiting review</span></span>{/if}
          </a>
        {/if}
      {/if}
      {#if chartsId}<a href="#/charts" data-charts-link aria-current={isCharts ? "page" : undefined}>Charts</a>{/if}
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
  {#if chartsError}<div class="error" data-charts-error role="alert">Could not open Charts: {chartsError}</div>{/if}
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
