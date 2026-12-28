<script lang="ts">
  import { postJSON, ws, type Annotation, type CodeBrief, type Finding, type Panel } from "../lib/api";
  import { evidenceViews, scopeFields, scopeNotice, verdictText } from "../lib/findings";
  import PinButton from "./PinButton.svelte";
  import ObjectLinks from "./ObjectLinks.svelte";
  import AnchoredThreads from "./AnchoredThreads.svelte";

  let {
    finding,
    annotations = [],
    panels = [],
    code = [],
  }: { finding: Finding; annotations?: Annotation[]; panels?: Panel[]; code?: CodeBrief[] } = $props();

  let comment = $state("");
  let busy = $state(false);
  let error = $state<string | null>(null);

  const evidence = $derived(evidenceViews(finding, { panels, code, annotations }));
  const scope = $derived(scopeFields(finding.scope));
  const notice = $derived(scopeNotice(finding));
  const flagged = $derived(evidence.filter((e) => e.flags.length > 0).length);

  const verdict = (v: "accepted" | "rejected" | "needs-more") => {
    busy = true;
    error = null;
    const body: Record<string, unknown> = { verdict: v };
    if (comment.trim()) body.comment = comment.trim();
    postJSON(ws(`/findings/${finding.id}/verdict`), body)
      .then(() => (comment = ""))
      .catch((e) => (error = String(e)))
      .finally(() => (busy = false));
  };
  const VERDICTS = [
    ["accepted", "Accept"],
    ["rejected", "Reject"],
    ["needs-more", "Needs more"],
  ] as const;
</script>

<article class="finding" id="finding-{finding.id}" data-verdict={finding.verdict ?? "none"} aria-labelledby="claim-{finding.id}">
  <h3 class="claim" id="claim-{finding.id}"><span class="obj-id">{finding.id}</span> {finding.claim} <PinButton object={finding.id} /></h3>

  <div class="verdict-state" data-verdict={finding.verdict ?? "none"}>
    <span class="chip verdict-chip"><span class="sr-only">Verdict: </span>{verdictText(finding.verdict)}</span>
    {#if flagged > 0}<span class="chip uncertainty-flag">{flagged} of {evidence.length} evidence flagged</span>{/if}
    {#if finding.verdict_comment}<span class="verdict-comment">“{finding.verdict_comment}”</span>{/if}
  </div>

  <dl class="scope" aria-label="Scope of {finding.id}">
    {#each scope as f (f.label)}
      <div><dt>{f.label}</dt><dd>{f.value}</dd></div>
    {/each}
  </dl>
  {#if notice}
    <p class="scope-notice" data-status={notice.status} role="note">
      {notice.text}{#if notice.note}<span class="basis"> (note: {notice.note})</span>{/if}
    </p>
  {/if}

  {#if evidence.length > 0}
    <h4 class="sub">Evidence</h4>
    <ul class="evidence" aria-label="Evidence for {finding.id}">
      {#each evidence as e (e.index)}
        <li data-kind={e.kind} data-uncertainty={e.stat?.uncertainty}>
          {#if e.stat}
            <span class="stat-name">{e.label}</span>
            <span class="stat-value">{e.stat.value}</span>
            <span class="stat-unc {e.stat.uncertainty}">{e.stat.uncertaintyText}</span>
            {#if e.stat.row}<span class="stat-row" title="the table row this cell is in">at {e.stat.row}</span>{/if}
            <span class="stat-method">{e.stat.method}</span>
          {:else}
            <span class="stat-name">{e.label}</span>
            {#if e.note}<span class="basis">{e.note}</span>{/if}
          {/if}
          {#if e.source}<span class="chip source" data-source={e.source.code} title="source of variation (spec §5.4)">{e.source.text}</span>{/if}
          {#if e.sourceFlag}<span class="chip source-flag" data-flag={e.sourceFlag.flag} title={e.sourceFlag.message}>{e.sourceFlag.label}</span>{/if}
          {#each e.flags as f (f.flag)}
            <span class="chip uncertainty-flag" data-flag={f.flag} title={f.message}>{f.label}</span>
          {/each}
          {#if e.links.length > 0}<span class="links"><ObjectLinks links={e.links} /></span>{/if}
        </li>
      {/each}
    </ul>
  {/if}

  {#if finding.caveats.length > 0}
    <div class="caveats">
      {#each finding.caveats as caveat, i (i)}<span class="chip caveat">{caveat}</span>{/each}
    </div>
  {/if}

  <div class="meta">
    <span class="badge author {finding.author}">{finding.author}</span>
    {#each finding.hypotheses ?? [] as link (link.id)}
      <a class="obj-link stance-{link.stance}" href="#hypothesis-{link.id}">{link.stance} {link.id}</a>
    {/each}
  </div>

  <div class="verdict-row" role="group" aria-label="Verdict for {finding.id}">
    {#each VERDICTS as [v, label] (v)}
      <button type="button" disabled={busy} aria-pressed={finding.verdict === v} onclick={() => verdict(v)}>{label}</button>
    {/each}
    <input bind:value={comment} placeholder="Optional comment" aria-label="Verdict comment for {finding.id}" />
  </div>
  {#if error}<div class="error" role="alert">{error}</div>{/if}
  <AnchoredThreads anchor={finding.id} />
</article>
