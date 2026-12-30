# Workspaces, IDs and UI sync: design

Status: accepted 2026-12-28 (user), for 0.3.0. Epic `telemetry-nerd-ukbj`; replaces its first
plan (typed counters plus a daemon-wide active workspace) after the ID audit of 2026-12-27.
Formal spec: `specs/workspaces.qnt` (Quint), section 11. Rules from `docs/principles.md` win
over this document on any conflict.

## 1. Problem

The audit of 2026-12-27 found the workspace bugs share one cause. The daemon keeps one mutable
"active workspace" (`App::active`, `rust/tn-app/src/app.rs`). Every agent session, every UI tab
and every request reads it, and some of them change it:

- **The UI changes the agent's context.** Following a Claude Charts draw, the UI calls
  `POST /api/workspaces/{charts}/open`, which sets `active`. Claude's next tool calls land in
  Charts.
- **The workspace is read late.** Reframe, rescope, `split_outcome`, source events and profile
  failures read `active` after an `.await`, so a switch in between puts their writes in another
  workspace (84 `active()` reads).
- **Four different rules pick the workspace:** active at entry, active at commit, the object's
  owner, and "Charts, else active".
- **Objects and messages don't name their workspace.** Panels, objects, view frames, MCP answers
  and bridge metadata carry no workspace ID, so the UI and the bridge can't drop stale ones.
- **The UI can't tell which workspace an event belongs to.** It ignores `event.workspace`, and
  the switch frame and events arrive on two unordered channels. The switch event is broadcast
  before `set_active`, so the socket's filter can drop it.
- **References cross workspaces silently.** `annotate`, `check_anchor`, finding evidence and the
  evidence graph accept objects from other workspaces.
- **IDs are recognised by their first letter.** A `pg3` passes a "starts with p" check.

The ID format was not the cause: counters are global, so IDs never collide. But they are
sequential, collide across installs (export and import, moving a workspace), and can only be
minted by the daemon.

## 2. Decisions

1. **No daemon-wide active workspace.** Every agent session has its own binding. The UI owns
   what it shows. Nothing else holds a "current workspace".
2. **The agent picks the workspace from its context.**
   - A call that creates something lands in the workspace named by its `workspace` argument,
     else the session's binding.
   - The binding is read once, when the call arrives, and carried through the call.
   - `workspace_switch` changes only the calling session's binding.
3. **The UI owns which workspace it shows,** in its URL (`#/w/<wid>`). Moving around the UI never
   changes an agent's binding, and an agent never moves the UI. A Claude draw elsewhere shows a
   notice with a link; auto-follow is a UI setting, off by default.
4. **Links name both IDs** (`#/w/<wid>/p/<pid>`), so they open the same panel from any UI state.
5. **Every object belongs to exactly one workspace, fixed at creation.**
   - Promoting a panel copies it under a new ID.
   - Every object and every outgoing message carries `workspace_id`.
6. **Acting on an existing object acts in the object's workspace.** References between objects
   (anchor, evidence, graph edge, citation) must stay inside one workspace, except an explicit
   cross-workspace citation (section 9).
7. **The daemon is the only writer.** Each workspace has its own SQLite file. A global database
   holds what spans workspaces.
8. **The UI syncs by snapshot plus one ordered event stream per workspace,** on one socket
   (section 8).
9. **Object IDs are random and time-ordered, with a kind prefix:** `p_01jh8k3m9q2rtx`. Content
   hashes (series, profiles) are unchanged.
10. **A Quint spec is the reference for these rules.** Its traces replay against the daemon as
    conformance tests (section 11).

## 3. Actors

| Actor | Identity | Holds |
|---|---|---|
| Agent session | `agent_id`: `X-TN-Agent` header (tn-shell sends `claude-<CLAUDE_CODE_SESSION_ID>`, the pi bridge `pi-<sid>`), else the MCP session ID | its binding (in the global DB), its tool calls in flight |
| UI tab | none (a browser tab) | viewed workspace (URL), the last snapshot, the highest applied seq |
| Daemon | n/a | everything durable |

A session's binding survives reconnects and daemon restarts, because it is keyed by `agent_id`,
not by the MCP session. A session seen for the first time is bound to the most recently used
investigation (`last_used_ms`: created, bound or written to by anyone), so one person working
alone continues where they were.

## 4. IDs

- **Format:** `<kind>_<body>`.
  - `body` is 16 characters of Crockford base32 (lowercase, no `i l o u`): 48 bits of creation
    milliseconds, then 32 random bits.
  - IDs sort by creation time. Two IDs minted in the same millisecond collide with probability
    2^-32.
  - About 8 tokens, against about 20 for a UUID.
- **Kinds:**

  | Prefix | Kind | Prefix | Kind |
  |---|---|---|---|
  | `w` | workspace | `p` | panel |
  | `d` | dataset | `h` | hypothesis |
  | `f` | finding | `a` | annotation |
  | `g` | gap | `t` | thread |
  | `m` | message | `c` | code run |
  | `pg` | panel group | `n` | graph node (symptom, assumption, evidence) |
  | `ls` | lesson | `cp` | catalog proposal |

- **Rust:** `tn-model/src/ids.rs` has one newtype per kind (`PanelId`, ...). Each has a strict
  parser (`^(kind)_([0-9a-hjkmnp-tv-z]{16})$`), serde as a string, and `Ord` by body.
  - `ObjRef::parse` replaces every first-letter dispatch.
  - Graph nodes the caller names (symptom, assumption, evidence) get minted `n_` IDs; the
    caller's text becomes their label.
- **Determinism:** the random part comes from the App's RNG. `TN_ID_SEED` seeds it, and the time
  part comes from the mocked clock, so golden runs mint the same IDs every run.
- **Wire:** `id` is the object's own ID. A bare noun (`panel`, `dataset`, `thread`) is a reference
  to another object, and `workspace_id` names the workspace. Lists are plural nouns: `datasets`,
  not `dataset_ids`.

## 5. Agent sessions and tools

- **R1. Scope at entry.**
  - Every MCP call resolves its `Scope` before any work: the `workspace` argument if given, else
    the session's binding.
  - The `Scope` is a value passed down; nothing re-reads the binding.
  - A refusal (closed, being deleted, unknown) happens at entry, and again when the call
    commits: a workspace closed or deleted while the call ran refuses the write. Spec finding
    (`bug_write_closed`): a check at entry alone lets a slow call write into a workspace closed
    meanwhile.
- **R2. Creating something** (`query`, `show`, `plot`, `annotate`, `hypothesis_create`, ...)
  writes into the call's scope. `plot(target="charts")` writes into the Charts workspace and
  leaves the binding alone.
- **R3. Acting on an object by ID** (close, reopen, set_overlays, verdict, reply, ...) acts in the
  object's workspace, whatever the scope. The answer names that workspace.
  - If the call passed an explicit `workspace` that differs, it is refused with `WrongWorkspace`
    (the caller said one thing and meant another).
  - Lists of IDs are all-or-nothing: every ID is resolved before any write.
- **R4. References** (an anchor, evidence, a graph link, a finding's `answers_panel`, an
  annotation's panel) must be in the same workspace as the object being created or changed.
  Otherwise `WrongWorkspace`, naming both workspaces.
- **R5. `workspace_switch`** changes this session's binding only, and is logged as an event in the
  target workspace (`workspace.bound`, actor `claude`). `workspace_create` creates the workspace
  and binds the session to it.
- **R7. Closing and reopening.** `workspace_close` (the UI's "Close workspace") and
  `workspace_reopen` change a workspace's state; any session or the user may do either.
  - A closed workspace is read-only. It is hidden from the default list
    (`workspace_list(include_closed=true)` shows it), its kernel is stopped, and its connections
    are dropped.
  - Sessions bound to it stay bound. Their writes are refused with "w_… is closed:
    workspace_reopen it or workspace_switch to another".
  - A tier-2 run in flight when its workspace is closed (the close stops its kernel) still
    records how it ended: its result is bookkeeping, written like a delivery cursor
    (`ws_tx_bookkeeping`), so its node never stays `running` (ukbj.17).
  - Tabs can still view it, read-only, with a Reopen button.
  - Delete takes a closed workspace only: close, then delete with confirm.
  - Charts can't be closed.
  - Viewing a closed workspace no longer reopens it, as `open` used to; only `workspace_reopen`
    does.
  - `workspace_update` loses its `archived` argument, and the wire field is `closed: bool`.
- **R6. Answers** carry `workspace_id` on every object they return. A call whose scope differs
  from the session's binding also returns `workspace: {id, title}` at the top, so Claude sees
  where it wrote.

## 6. UI state, routes and links

- **URL:** `#/w/<wid>` for a workspace, `#/w/<wid>/p/<pid>` for a panel, and `#/charts` as an
  alias for Charts' `wid`. The URL is the viewed workspace; there is no other copy.
- **Workspace menu:** Close workspace (any open investigation), Reopen (a closed one, shown
  read-only with a banner), and Delete (closed only, with the confirm step).
- **Opening a link** whose `pid` is not in `wid` (copied wrongly or promoted) redirects to the
  panel's real workspace when it exists, else shows "not found".
- **The UI changes nothing on the daemon by navigating.** `POST /api/workspaces/{id}/open` is
  gone. "Recently used" is recorded when the user writes something, not when they look.
- **HTTP routes:**
  - Workspace-scoped routes live under `/api/w/{wid}/...`.
  - Object routes are `/api/w/{wid}/panels/{pid}/...`. The daemon checks that `pid` belongs to
    `wid` and answers 409 `WrongWorkspace` if not, so a stale tab cannot act in the wrong place.
  - Registry routes stay global: `GET/POST /api/workspaces`, and `POST /api/workspaces/{id}/update`,
    `/close`, `/reopen` and `/delete`.
- **Agent notices:** a draw, panel or message by an agent in a workspace the tab is not showing
  arrives as a global `agent.notice {workspace_id, object, actor, title}`. The UI shows it as a
  notice with a link.

## 7. Storage

```
<data_dir>/
  daemon.db                 global: workspace registry, agent bindings, sources, lessons,
                            proposals, label listings, operating profiles, the global event log
  catalog.db                as today (ATTACHed to daemon.db connections)
  series.duckdb             datasets and the series cache (per-thread connections)
  workspaces/<wid>/
    workspace.db            panels, panel_data, objects, graph, events, deliveries and
                            context cursors, dataset_refs, external_refs, settings,
                            recorded sources
    runs/                   tier-2 code run directories
```

- **Isolation by construction.** A workspace's rows have no `workspace` column. A connection
  opened on one workspace file cannot read or write another. Cross-workspace reads go through
  the registry and open the other file explicitly (section 9).
- **Connections.** Per thread, as the SQLite guide says and as the project rule requires. Each
  thread keeps an LRU cache (16 entries) of path to connection, and a closed workspace's
  connections are dropped. No connection is shared, held across an `.await`, or locked.
- **No cross-file transaction.** SQLite does not make a transaction atomic across attached WAL
  databases, so no operation relies on one. Every operation that touches two files is ordered so
  a crash at any point leaves a state the startup recovery completes or undoes:
  - **Create a workspace:** create the file and schema, then insert the registry row. Startup
    removes `workspaces/<wid>/` directories with no registry row and older than a minute.
  - **Delete a workspace:**
    1. Mark the registry row `deleting`. Every operation on the workspace is now refused.
    2. Stop its kernel.
    3. Remove its directory.
    4. Run the dataset GC (it skips a `deleting` workspace).
    5. Delete the registry row and the bindings to it.

    Startup resumes any `deleting` row from step 2. The registry row goes only after the
    directory, and with it the delivery cursors, is gone. Spec finding: a first model let the
    delete finish while another table still held rows of the workspace. Implementation
    finding: with the GC last, a crash between the row delete and the GC left unreferenced
    datasets that nothing collects (startup cannot tell them from a 0.2 cache's), so the GC
    runs while the `deleting` row still marks the delete as unfinished.
  - **Promote a panel** (Charts to an investigation): write the copy in the target with
    `promoted_from = (charts wid, pid)`, unique, so a retry finds it instead of copying twice.
    Then log `panel.promoted` in Charts.
- **Datasets** stay in `series.duckdb` with an informational `origin_workspace_id`. Each
  workspace's `dataset_refs(dataset, by)` table names the datasets its objects use, and is
  written in the same transaction as the object.
  - A call that makes a dataset pins it in memory (`App::pins`) until the call ends, committed
    or refused. The dataset GC deletes a dataset that no workspace references and no call in
    flight pins. A restart drops the pins together with the calls that held them.
  - Spec finding (`gc_no_pins`): the first draft used a 10-minute grace period instead of pins.
    A call slower than that (a long query, a compute run) loses its dataset before it commits
    the panel that uses it.
  - This replaces `sweep_plan`'s scan of every JSON string for ID-looking values.

## 8. Sync protocol

- **Snapshot:** `GET /api/w/{wid}/snapshot` returns
  `{workspace, panels, objects, threads, highlights, seq}`. `seq` is the workspace's last event
  seq, read in the same read transaction as the rows.
- **Socket:** one websocket per tab, `/ws`. It carries the global stream plus at most one
  workspace stream.
  - Tab to daemon: `{"type": "subscribe", "workspace_id": W, "since": n}`. This replaces any
    previous workspace subscription.
  - Daemon to tab:
    - `{"type": "subscribed", "workspace_id": W, "head": h}`;
    - then W's events with `seq > n` in order, each tagged `workspace_id: W`;
    - `{"type": "reset", "workspace_id": W}` when `n > h` (a wiped or replaced workspace);
    - `{"type": "gone", "workspace_id": W}` when W is deleted;
    - global frames `{"stream": "global", ...}`: registry changes, catalog, lessons, proposals,
      presence, agent notices.
- **Events:** `{workspace_id, seq, ts_ms, actor, type, object_id, klass, payload}`. `seq` is per
  workspace (each file's own `AUTOINCREMENT`). The global log has its own seq, and its frames
  carry `stream: "global"`.
- **What the UI does:**
  - Navigating to W sets `viewed := W` and sends `subscribe(W, since = applied[W] or 0)`. It then
    fetches the snapshot unless it holds one for W at least as new as the stream.
  - It drops every workspace frame whose `workspace_id != viewed`. Frames already on the wire
    from the previous subscription arrive after the switch, and this is where they die.
  - On an event for `viewed` with `seq > appliedSeq` it marks the view dirty. Highlights are
    folded in directly; otherwise it refetches the snapshot, debounced.
  - It applies a snapshot only if `snapshot.workspace.id == viewed` at the time it arrives, and
    `snapshot.seq >= appliedSeq`. Responses may arrive in any order.
  - On `reset` it drops its state for W and refetches. On `gone` it shows "deleted" and goes to
    the workspace list.
  - On reconnect it re-sends `subscribe(viewed, appliedSeq)`.
- **Panel data:** `GET /api/w/{wid}/panels/{pid}/data?version=v`. A panel row carries `version`,
  bumped on every change to its spec or data, so the UI keeps a panel's data while its version
  is unchanged.

This replaces `workspace.svelte.ts`'s frame counting, `target` and resync heuristics. The
socket also stops filtering by the daemon's `active()`.

### 8.1 As built (phase 3, ukbj.4/11/12)

Where the implementation differs from sections 6 and 8:

- **Snapshot:** the existing arrays (`panels`, `annotations`, `hypotheses`, `findings`, `gaps`,
  `threads`, `code`, `groups`, `closed_panels`, `closed_groups`) plus `seq` and a top-level
  `workspace_id`; every object in it carries `workspace_id`. Highlights are not in it: they stay
  transient, folded from the stream.
- **The UI fetches first, then subscribes.** On a navigation it clears the board, fetches W's
  snapshot, and sends `subscribe(W, since = snapshot.seq)` once it lands (a reconnect resends
  `subscribe(W, lastSeq)` and refetches). Events between the snapshot's read and the subscribe
  are replayed, so nothing falls between; the guards are as specified (a snapshot applies only
  for `viewed` and when not older than the applied one; frames of another workspace are dropped).
- **Frames:** `reset` carries `head`; a tab may send `{"type": "unsubscribe"}`; a malformed tab
  frame closes the socket (1003). Presence is not a global frame: `{kind: "presence",
  workspace_id, delivered_up_to, undelivered, bound, ...}` names the subscribed workspace and
  its delivery state (section 9; `workspace_id: null` before a subscribe).
- **Notices** are computed per socket: `{stream: "global", type: "agent.notice", workspace_id,
  actor, event, object, title (the workspace's), summary}` for the agent's `panel.created`,
  `panel_group.created`, `thread.message`, `finding.created` and `workspace.created`, not sent
  to a tab subscribed to that workspace. The UI keeps the newest per workspace (at most 3).
- **Routes:** catalog claims and families, proposal decisions and lesson refutes are
  workspace-scoped (`/api/w/{wid}/...`: they record the workspace they were made from); catalog
  and proposal reads stay global. `GET /api/objects/{id}` answers `{id, workspace_id}`: the UI
  uses it to redirect a link naming the wrong workspace and the old hash forms (`#/panel/<id>`,
  `#/group/<id>`, `#/finding/<id>`). `#/charts` resolves to the Charts workspace's `#/w/<wid>`
  in the UI; an empty hash opens the most recently used open investigation. WrongWorkspace is
  409 `{error, workspace_id, hint}`. Answers other than the snapshot, events and that 409 are not
  stamped with `workspace_id`: the URL names it.
- **Links** are `#/w/<wid>/<kind>/<id>` for every object kind (`p`, `pg`, `f`, ...), the same
  form the daemon hands out (`App::link`).
- **Acks:** the bridge's `ack {workspace_id, up_to}` acks only the in-flight delivery it names
  (a stale or mismatched ack is ignored); an ack without `workspace_id` closes the bridge (1003).
- **Not done:** panel data `?version=` (the UI keeps unchanged panels' identity across reloads
  instead, `reconcilePanels`); a closed workspace shows a one-line note rather than a banner.

## 9. Delivery to agents, and cross-workspace references

- **Deliveries** (the hook claim and the bridge push) stay global: the user can talk to Claude
  from any workspace.
  - A batch holds one workspace's events. The oldest pending workspace goes first.
  - Its `meta` names that workspace, and its text starts with `[<title> (<wid>)]` when that is
    not the session's binding.
  - `ack {workspace_id, up_to}` acks one workspace's batch. This removes the mixed-workspace
    batch and its inconsistent `meta`.
- **Who gets a message** (ukbj.23 and ukbj.26, decided 2026-12-30). A message is a user's
  intentional event (a thread message, a verdict, a highlight with a note, ...). A session is
  *online* while its bridge is connected to `/ws/bridge` (tn-shell holds one in hook mode for
  each Claude Code session, the pi extension one in channel mode); presence is in memory.
  - **Every online session bound to its workspace gets it, each once.** Its recipients are fixed
    when it is sent: the online agents bound to the workspace then. Two Claude sessions bound to
    one workspace both get it. A session bound later does not get it; one bound elsewhere does
    not either.
  - **With no online session bound to the workspace, it is the pool's:** the first session to
    claim it gets it (one bound there by then, or any while no online one is), and no other
    session does.
  - **A session never gets a workspace's messages while other online sessions are bound to it
    and it is not.**
  - **A session that ended holds nothing back** (ukbj.26). A message nobody got whose recipients
    have all left the workspace or gone offline is the pool's. This is derived when a batch is
    decided, not written when a session goes, so a daemon restart (every bridge gone until it
    reconnects) loses nothing. The common case: restart Claude Code, then type in the UI before
    the new session's first MCP call. The old session's bridge is gone, so the message, and any
    it had not read, go to the new session's first prompt.
  - **Binding** (switch, create, promote, a first call): a session gets what is sent to its
    workspace from then on, plus the pool's messages waiting there. Its context cursor there
    (how far the ambient events it was shown go) starts at the log's head, so a batch does not
    replay the workspace's history.
  - **Leaving or coming back:** what a session was sent and did not get stays its own. Coming
    back online, or bound to that workspace again, it gets it, unless someone took it from the
    pool meanwhile. A message someone got is never the pool's.
  - **Who is a recipient:** a session that names itself (`X-TN-Agent`). tn-shell sends
    `claude-<session>` (from `CLAUDE_CODE_SESSION_ID`, the variable Claude Code exports, whose
    value is the hook's stdin `session_id`; `CLAUDE_SESSION_ID` as a fallback) or `TN_CONSUMER`:
    the same id as its hook's and bridge's consumer. The pi extension sends `pi-<session>`. An
    unnamed MCP session (`mcp-<id>`) and stdio (`local`) can never claim, so their bindings own
    no workspace's messages.
  - **A shell without a session id** would bind as an unnamed agent while its hook claims as
    `claude-<session>`: per-session delivery is then off for it, and it gets only the pool's
    messages. This is not silent. The daemon logs a warning when a bridge connects as the bare
    `claude`, and when a hook claims as `claude-<session>` while no bridge of that name is
    connected but a bare `claude` one is.
  - **Storage:** a `deliveries(seq, agent, delivered_ms)` row per recipient in the workspace's
    file, written in the message's own transaction (agent `*` when it had none). `delivered_ms` is
    set when that agent gets it, and a pool message taken becomes the taker's row (the other
    pending rows go). Context cursors stay in `consumers`, per `(agent, workspace)`. Bindings
    change under the delivery lock that claims take, so a claim never sees half a binding
    change.
  - **A batch is decided when it is sent.** One batch is in flight per consumer on the push path.
    While it is in flight, its pool messages are offered to no other session (not even to a
    recipient that came back online); its ack takes what it held, even if the session's binding
    changed meanwhile. A bridge that drops without an ack frees them (they may then reach
    another session: push is at least once). The hook claim takes at once. A hook claim is
    refused while a push bridge of the same kind is live.
  - **Status in the UI:** a message is *delivered* once one session has it, *processing* until a
    reply, *answered* after. With several sessions bound, the first to take it marks it, so a
    session that never claims does not hold the status back. Until then it is *queued*. It waits
    for a running session, never for one that ended: that one is no recipient. The presence frame
    carries, for the viewed workspace:
    - `delivered_up_to`: the last message any session got;
    - `undelivered`: the messages up to it that none did;
    - `bound`: the online sessions its messages go to.

    The connection pill lists them, or says the messages go to the first session that reads them.
  - **Rejected alternatives,** each a `bug_*` variant of the spec:
    - one cursor per session, made at its first claim at the furthest cursor of its kind (the old
      `seed_consumer`): of two sessions only the first to claim got a message;
    - recipients read at delivery instead of at send: a session that binds later also gets what
      another took;
    - no fallback: a message whose recipients all left is stuck;
    - recipients and holders blind to liveness (`dead_owner`, the first cut of ukbj.23): a
      message sent while only an ended session is bound waits for it forever, while a live one
      could take it.

    Cursor-only designs (a pool cursor plus per-session cursors seeded at bind) failed the model
    in corners: two sessions binding in turn both got an unowned message, or a fallback
    redelivered a message to a session that had left with it. A fallback written on leave and on
    disconnect would lose messages to a daemon crash (no disconnect runs), hence the derived pool.
  - **Bindings still outlive sessions** (section 3), and that is fine now. An ended session's
    binding owns nothing while it is offline. Addressing a thread to one session is `ukbj.25`.
- **Cross-workspace citations.** A finding may cite an object in another workspace with an
  explicit `{workspace_id, id}` reference (as built: the evidence item
  `{kind: "citation", workspace_id, id}`, or the short form `{workspace_id, id}`; context, not
  evidence: no flag, coverage or graph edge; a thread anchor stays local).
  - The citing workspace stores it in `external_refs(wid, id, by)`, in the finding's
    transaction. The model checks this as `citationsRecorded` (bug variant `cite_unrecorded`).
  - Reading resolves it by opening the other file. A deleted target reads as
    `{"deleted_workspace": wid}`.
  - Deleting a workspace scans the other workspaces' `external_refs` to name its citers in the
    confirm prompt (as today).
- **Global objects** (lessons, proposals, catalog claims) record `origin_workspace_id` as data.
  They are not scoped.

## 10. What goes away

- **Daemon:**
  - `App::active`, `set_active`, `notify_workspace`, `owner_pin`, `show.rs`'s owner rule,
    `POST /api/workspaces/{id}/open` and `GET /api/workspace`;
  - the `workspace` columns and the `counters` table;
  - `sweep_plan`'s JSON scan;
  - the `view` frame's auto-switch.
- **UI:** the frame-count and `target` logic in `workspace.svelte.ts`.
- **Tests:** tests of the removed behaviour, and the tests that only checked `WrongWorkspace`
  per call site. The separate files make most of those unnecessary; a few remain that check the
  rule at the routing layer. The spec's conformance traces replace the hand-written
  interleaving tests (see the implementation cards).
- **Data:** a 0.2.x `workspace.db` is not migrated (no backwards compatibility in 0.3.0; no
  importer, decided 2026-12-28). Its workspaces, panels, findings, lessons and recorded sources
  stay behind. The daemon leaves the file in place and logs one line. `catalog.db` and
  `series.duckdb` carry over as before. `docs/upgrading-0.3.md` says so.

## 11. Formal spec

`specs/workspaces.qnt` models:

- **Actors:** two agent sessions, two UI tabs and the daemon.
- **State:**
  - the registry (live, archived, deleting, gone);
  - panels with owner and version;
  - per-workspace event logs;
  - agent bindings and tool calls in flight, as begin and commit steps with the scope taken at
    begin;
  - per-tab viewed workspace, applied snapshot and applied seq;
  - the daemon-to-tab socket as a FIFO, reset on reconnect;
  - HTTP snapshot responses as an unordered bag;
  - the server side of each socket subscription;
  - the delete steps, with a crash and recovery between any two of them;
  - deliveries: pending and delivered rows per (agent or pool, message), context cursors, one
    batch in flight per agent, and who is online: an agent's bridge connects and goes
    (`connect`, `disconnect`), and a crash takes every bridge (section 9).
- **Invariants:**
  1. A panel's workspace never changes (`ownerFixed`).
  2. A created object lands in the scope its call began with, or the call was refused
     (`createdInScope`).
  3. Only the agent itself changes its binding (`bindingOnlyByAgent`).
  4. A tab shows only panels of the workspace it views (`tabShowsViewed`).
  5. A tab never applies an event or snapshot of another workspace (`noForeignApply`).
  6. Once nothing is in flight, a tab shows exactly the open panels of its viewed workspace
     (`quiescentConverged`).
  7. Nothing of a deleted workspace survives, in the daemon or in a tab, once its delete
     finished (`deleteComplete`).
  8. A link opens its panel in the panel's workspace from any tab state (`linksResolve`).
  9. A delivery batch is from one workspace, and cursors never move back (`deliverySane`).
  10. A reference never crosses workspaces unless it is a citation (`refsLocal`), and a
      citation is recorded where it was made while that workspace exists (`citationsRecorded`).
  11. Every panel's dataset exists (`datasetsExist`).
  12. A panel is promoted into a workspace at most once (`promotedOnce`).
  13. Nothing is written to a closed workspace (`closedReadOnly`).
  14. A message reaches every online agent bound to its workspace when it was sent, unless that
      agent unbound or went offline first: it got it or can still get it (`ownersGetIt`), ...
  15. ... once each (`deliveredOnce`).
  16. A message sent while no online agent was bound to its workspace reaches one agent at most
      (`unownedOnce`), and no message is stuck: while any agent is online, each was got by
      someone or an online agent can get it now (`noStuck`; so an unowned one reaches exactly
      one, and a session that ended holds nothing back).
  17. No agent gets a message of a workspace bound to other online agents but not to it
      (`noForeignDelivery`).

  Invariant 8 (links) holds by construction in the model: a link opens the panel's workspace.
  The conformance replay checks it against the daemon.
- **Running it:**
  - `quint run` (random simulation, many seeds) runs in the line image (node);
  - `quint verify` (Apalache, bounded model checking) needs a JRE. With this many actions it is
    slow (more than 15 minutes at 6 steps), so it is a manual check, not a gate;
  - `just spec` runs the simulation of the correct model and every buggy variant, and CI runs it
    on any change under `specs/`.
- **Teeth:** the `BUG` constant turns on one old or rejected behaviour at a time (modules
  `bug_*` in the same file):
  - a global active workspace;
  - late scope reads;
  - a UI without the workspace filter;
  - snapshots applied without the workspace check;
  - unscoped references;
  - no refetch on resubscribe;
  - keeping the old board on navigation;
  - GC by grace period;
  - a duplicate promote;
  - a write into a workspace closed while the call ran;
  - an unrecorded cross-workspace citation;
  - delivery (section 9): the old per-kind seeding at the first claim (`seed_furthest`),
    recipients read at delivery (`late_recipients`), no ownership (`no_route`), a pool message
    in flight offered to a second session (`pool_race`), no fallback (`no_fallback`), and
    recipients blind to liveness (`dead_owner`: the first cut of ukbj.23, where a message sent
    while only an ended session was bound waited for it). These run on `stepDelivery`, the
    delivery actions alone.

  Each must produce a counterexample, and `just spec` fails if one does not.
- **Coverage:** witnesses (`--witnesses`) count how often traces reach converged tabs, two tabs
  on different workspaces, a deleted workspace still on screen, a promote and a collected
  dataset, so a passing run is known to have reached them.
- **Promote** is modelled too: `promoted_from` is unique per target, so a retry finds the copy
  (`bug_promote_dup`).
- **Conformance:** `quint run --out-itf` writes traces. `tests/conformance/` replays them against
  the daemon: the agent and UI steps become MCP and HTTP calls, and the invariants are checked
  on the daemon's answers and the socket frames of a scripted tab.

### 11.1 Conformance as built (ukbj.13)

- **Traces:** `just conformance-traces` (`scripts/conformance_traces.py`) runs `scripts/spec itf`
  (`quint run --mbt --out-itf` on `correct`, 30 steps), cuts each state down to what the replay
  compares, and keeps a few traces for the actions and outcomes they cover (with at most one
  crash each). They are checked in (`tests/conformance/traces`), so the replay runs offline in
  `just ci`: nine traces, about eight seconds at `-n 4`.
- **Replay** (`tests/conformance/replay.py`, against `TN_TEST_DAEMON`): an agent is an MCP
  session with its own `X-TN-Agent`; a create is a real call in flight, a `query` held at a gated
  PromQL source from its begin step to its commit step, then a `show` where the query answered;
  close, annotate and promote run at their commit step; a tab is a `/ws` socket plus snapshot
  fetches doing what the UI does; `crash` is SIGKILL and a restart on the same data dir; the
  delete steps are one delete call (the daemon's delete is not interruptible from outside, so
  `deleting` and `gone` read the same). The model's socket and HTTP scheduling steps are not
  replayed: the tab drains its socket after every step, so convergence is checked after every
  step, not only at quiescent ones. After each step the registry, every workspace's open and
  closed panels, the bindings, the tabs' boards and frames, the closed workspaces' log heads and
  the claimed batches are compared with the spec state.
- **Delivery** (ukbj.23, ukbj.26) is checked in full:
  - a message reaches every online agent bound to its workspace when it was sent, unless it left
    or went offline first, once each;
  - an unowned one reaches exactly one agent;
  - no agent gets a message of a workspace bound to other online agents only;
  - at the end, the online agents claim what is left, and every message of a workspace that
    still exists reached someone.

  An agent is online while its hook-mode `/ws/bridge` socket is open. After every step the
  replay checks that the daemon's sessions are the spec's online agents. It also checks that each
  workspace's `bound` (of `/api/channel/status`) is the online agents bound there. Its oracle is
  the daemon's `bound` restricted to the spec's online agents. After a delete the daemon rebinds
  an agent at its next call, the spec does not, so such an agent is not checked.

  Against the daemon before ukbj.23, five of the eight traces of that time fail: a second
  session never got a message, and an agent got another workspace's. Against the first cut of
  ukbj.23, eight of the nine current traces fail. Most fail on `bound`, which still named
  sessions that had ended. With that check off, the delivery checks alone fail one: a message
  for an ended session was never got.

  The traces come from a pool of 1500 runs, seed 2. (3000 runs of the model with delivery rows
  overran node's heap.) They are picked also for delivery coverage:
  - a message for two agents, and one for none;
  - a batch taken from the pool;
  - a leave with a message still waiting;
  - a message sent while an agent bound there was offline;
  - a disconnect with a message still for that agent.
- **Found:** a draw into Charts answered with the session's binding as its `workspace_id` (R6);
  the series cache held one lock across every fetch, so one session's slow query held up every
  other session's queries (now one lock per query key); a `target="charts"` draw was refused
  when the session's binding was closed (it is scoped to Charts at entry now). The model lacked
  one daemon behaviour: `workspace_promote` binds the session to the investigation, as
  `workspace_create` does (added to `agentCommit`).

## 12. Implementation order

Each step is a card under `ukbj`, gated by `just ci` and the spec.

1. Spec and its buggy variants. Fix the design where the model checker finds holes, and update
   this document.
2. IDs: `tn-model/src/ids.rs`, the seeded generator, `ObjRef`, wire names.
3. Storage: `daemon.db` plus per-workspace files, the connection cache, create, delete and
   recovery, `dataset_refs` and the GC, promote.
4. Scope: agent identity (`X-TN-Agent` in tn-shell and the pi bridge), bindings, `Scope` at
   entry, R1–R6 in every tool; remove `App::active`.
5. HTTP and socket: `/api/w/{wid}/...`, the snapshot with seq, the subscribe protocol, global
   frames, agent notices.
6. UI: URL-owned workspace, the subscribe protocol, filtering, notices; remove the old
   reconciliation logic.
7. Delivery: per-workspace batches and cursors.
8. Conformance replay of spec traces; re-record the golden corpus; refactor, remove the
   remnants of the old code, and prune redundant tests.
