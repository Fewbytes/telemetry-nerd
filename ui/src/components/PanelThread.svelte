<script lang="ts">
  import { getContext } from "svelte";
  import { postJSON, ws, type Presence, type Thread } from "../lib/api";
  import { composeHint } from "../lib/connection";
  import { fmtRange } from "../lib/format";
  import Composer from "./Composer.svelte";
  import MessageList from "./MessageList.svelte";
  import RefText from "./RefText.svelte";

  /** `about`: name the anchor in the header (a thread not shown next to its object, mtkf) */
  let { thread, about = false }: { thread: Thread; about?: boolean } = $props();
  const presence = getContext<(() => Presence | null) | undefined>("presence") ?? (() => null);
</script>

<section class="thread" id="thread-{thread.id}" aria-label="Thread {thread.id}{thread.anchor ? ` about ${thread.anchor}` : ""}">
  <header>
    <span class="thread-id">{thread.id}</span>
    {#if about && thread.anchor}<span class="about">about <RefText text={thread.anchor} /></span>{/if}
    {#if thread.selection}
      <span class="selection">
        selection {fmtRange(thread.selection.start_ms, thread.selection.end_ms)} UTC
      </span>
    {/if}
  </header>
  <MessageList {thread} />
  <Composer
    placeholder={composeHint(presence())}
    label="Reply to thread {thread.id}"
    onsend={(text) => postJSON(ws(`/threads/${thread.id}/messages`), { text })}
  />
</section>
