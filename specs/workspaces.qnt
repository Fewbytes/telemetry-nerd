// -*- mode: Bluespec; -*-
// Workspaces, agent bindings and UI sync: the model of design-docs/workspace-scoping.md.
//
// Actors: agent sessions (MCP), UI tabs, the daemon. The daemon's durable state survives a
// crash; calls in flight, sockets (the agents' bridges too: who is online), HTTP requests and
// delivery batches do not.
//
// BUG switches on one old behaviour (each must give a counterexample; `just spec` checks it):
//   "none"             the design
//   "global_active"    UI navigation sets every agent's workspace (the daemon-wide active one)
//   "late_scope"       a call reads the agent's binding when it commits, not when it began
//   "ui_no_filter"     the UI applies socket events of a workspace it is not viewing
//   "snap_no_check"    the UI applies a snapshot of a workspace it is not viewing
//   "unscoped_refs"    a reference to another workspace's object is accepted
//   "no_resync_on_sub" the UI does not refetch when a (re)subscription's head is past it
//   "keep_board"       navigating keeps showing the old board until the new snapshot lands
//   "gc_no_pins"       the dataset GC ignores datasets a call in flight made (a grace period
//                      that a slow call outlives)
//   "promote_dup"      a retried promote copies the panel again
//   "write_closed"     a call that began before its workspace was closed still writes into it
//   "cite_unrecorded"  a cross-workspace citation is not recorded in the citing workspace's
//                      external_refs (a delete of the cited one would not name it)
//   "seed_furthest"    the old delivery: one cursor per (session, workspace) past which it gets
//                      everything, made at its first claim there at the furthest cursor of any
//                      session (seed_consumer): a second session bound to the workspace misses
//                      what the first claimed meanwhile
//   "late_recipients"  a message's recipients are the sessions bound when it is delivered, not
//                      when it was sent: a session binding later also gets what another took
//   "no_route"         every session gets every workspace's messages (no ownership)
//   "pool_race"        a pool message in flight to one session is offered to another too
//   "no_fallback"      a message whose recipients all left or went offline before receiving it
//                      stays theirs: nobody can get it
//   "dead_owner"       recipients and holders ignore liveness (the first ukbj.23 cut): a
//                      session that ended stays its workspace's recipient, and what is sent
//                      there waits for it while live sessions could take it
module workspaces {
  const BUG: str

  type WsId = str
  type Panel = { ws: WsId, closed: bool, version: int, ds: int, from: int }
  type Ev = { seq: int, kind: str, panel: int }
  type Call = { kind: str, scope: WsId, target: int, ds: int }
  type Frame =
    | FEv({ ws: WsId, seq: int })
    | FSub({ ws: WsId, head: int })
    | FGone(WsId)
  type Sub = { ws: WsId, since: int }
  type Tab = {
    viewed: WsId,      // the URL's workspace (NONE: the workspace list)
    shownWs: WsId,     // whose board is on screen
    shown: Set[int],   // panels on screen
    applied: int,      // seq of the snapshot on screen
    seen: int,         // highest event seq received for `viewed`
    chan: List[Frame], // daemon -> tab socket frames (FIFO)
    up: List[Sub],     // tab -> daemon subscribe messages (FIFO)
    subWs: WsId,       // the daemon side of the socket: the subscribed workspace
    sent: int,         // ... and the last seq it sent
  }
  type Req = { tab: str, ws: WsId }
  type Snap = { tab: str, ws: WsId, panels: Set[int], seq: int, gone: bool, n: int }
  // a delivery: messages of one workspace, the agent's own and the pool's, up to `upTo`. It is
  // decided when sent: the ack takes what it holds, and while in flight its pool messages are
  // offered to nobody else (a batch lost with its bridge or a crash frees them)
  type Batch = { ws: WsId, own: Set[int], pool: Set[int], upTo: int }

  type Daemon = {
    status: WsId -> str, // none | live | archived (closed) | deleting | gone
    panels: int -> Panel,
    logs: WsId -> List[Ev],
    binding: str -> WsId,
    // section 9: a message's recipients are fixed when it is sent: a pending row per agent bound
    // to its workspace and online then, else one for the pool (POOL); `done` rows are the
    // delivered ones
    pend: Set[(str, WsId, int)],
    done: Set[(str, WsId, int)],
    // per (agent, workspace): how far its context (ambient events) went; a missing key: no row
    cursors: str -> (WsId -> int),
    nextP: int,
    datasets: Set[int], // series.duckdb
    nextD: int,
    ext: Set[(WsId, WsId, int)], // external_refs: (citing, cited, panel), in the citing file
  }
  type Net = { reqs: Set[Req], resps: Set[Snap], n: int }
  // online: the agents whose session has a bridge connected to the daemon (in memory: a crash
  // drops every socket, and each reconnects)
  type Agents = { inflight: str -> List[Call], batch: str -> List[Batch], pins: Set[int], online: Set[str] }
  type Ghost = {
    createdWs: int -> WsId, // where each panel was inserted
    callScope: int -> WsId, // the scope its call began with
    refs: Set[(WsId, WsId)],   // references (annotations): must stay local
    cites: Set[(WsId, WsId, int)], // explicit citations: may cross workspaces (section 9)
    bindByUi: bool,
    foreign: bool,
    closedHead: WsId -> int, // a closed workspace's log length when it was closed
    // delivery (section 9): who each message is owed to, who got it
    owed: Set[(str, WsId, int)], // (agent, ws, seq): a recipient, and neither left nor offline since
    sentTo: Set[(str, WsId, int)], // its recipients when it was sent
    unowned: Set[(WsId, int)],   // messages sent while no live agent was bound to their workspace
    got: Set[(str, WsId, int)],  // acked deliveries
    dup: bool,                   // an agent got a message twice
    foreignGot: bool,            // an agent got a message of a workspace bound to others only
  }

  pure val AGENTS = Set("a1", "a2")
  pure val TABS = Set("u1", "u2")
  pure val INVESTIGATIONS = Set("w1", "w2", "w3")
  pure val CHARTS = "charts"
  pure val WSS = INVESTIGATIONS.union(Set(CHARTS))
  pure val NONE = ""
  pure val POOL = "*" // the unowned pool's pending rows
  pure val MAXP = 5
  pure val MAXLOG = 7
  pure val MAXCHAN = 6
  pure val MAXD = 5 // gc() picks its candidate from the panel id range 1..MAXP

  var d: Daemon
  var tabs: str -> Tab
  var net: Net
  var ag: Agents
  var g: Ghost

  // helpers -----------------------------------------------------------------------------

  def st(w: WsId): str = d.status.get(w)
  def alive(w: WsId): bool = w != NONE and (st(w) == "live" or st(w) == "archived")
  def live(w: WsId): bool = w != NONE and st(w) == "live"
  def headOf(w: WsId): int = d.logs.get(w).length()
  def hasPanel(p: int): bool = d.panels.keys().contains(p)
  def openIn(w: WsId): Set[int] =
    d.panels.keys().filter(p => d.panels.get(p).ws == w and not(d.panels.get(p).closed))
  def roomIn(w: WsId): bool = headOf(w) < MAXLOG
  def ev(w: WsId, kind: str, p: int): List[Ev] =
    d.logs.get(w).append({ seq: headOf(w) + 1, kind: kind, panel: p })
  def lastMsg(w: WsId): int =
    d.logs.get(w).foldl(0, (acc, e) => if (e.kind == "msg") e.seq else acc)
  def msgsIn(w: WsId, lo: int, hi: int): Set[int] =
    d.logs.get(w).foldl(Set(), (acc, e) => if (e.kind == "msg" and e.seq > lo and e.seq <= hi) acc.union(Set(e.seq)) else acc)
  pure def maxI(x: int, y: int): int = if (x > y) x else y

  def msgs(w: WsId): Set[int] = d.logs.get(w).foldl(Set(), (acc, e) => if (e.kind == "msg") acc.union(Set(e.seq)) else acc)
  def curIn(dd: Daemon, a: str, w: WsId): int =
    if (dd.cursors.get(a).keys().contains(w)) dd.cursors.get(a).get(w) else 0
  def cur(a: str, w: WsId): int = curIn(d, a, w)
  def ownersIn(dd: Daemon, w: WsId): Set[str] = AGENTS.filter(a => dd.binding.get(a) == w)
  def owners(w: WsId): Set[str] = ownersIn(d, w)
  def takenIn(dd: Daemon, w: WsId, s: int): bool = AGENTS.exists(a => dd.done.contains((a, w, s)))
  def taken(w: WsId, s: int): bool = takenIn(d, w, s)
  // bug_seed_furthest: the furthest cursor of any agent in `w` (where a new one started)
  def furthest(w: WsId): int = AGENTS.fold(0, (m, a) => maxI(m, cur(a, w)))
  def fromOf(a: str, w: WsId): int =
    if (d.cursors.get(a).keys().contains(w)) cur(a, w) else furthest(w)

  // may `a` get message `s` of `w` now: its own (it was bound to `w` when `s` was sent, and is
  // bound to it now), or the pool's (to an agent bound to `w`, or to any while nobody is): an
  // agent never gets a workspace's messages while others are bound to it and it is not
  def ownNow(a: str, w: WsId, s: int): bool = d.binding.get(a) == w and d.pend.contains((a, w, s))
  // the agents a message of `w` sent now goes to: bound to it and online (bug_dead_owner: bound)
  def online(a: str): bool = ag.online.contains(a)
  def liveOwners(w: WsId): Set[str] = owners(w).filter(a => online(a))
  def recipients(w: WsId): Set[str] = if (BUG == "dead_owner") owners(w) else liveOwners(w)
  // a pending recipient of `s` still bound to `w` and online: it holds the message
  def held(w: WsId, s: int): bool =
    AGENTS.exists(x => d.pend.contains((x, w, s)) and d.binding.get(x) == w and (online(x) or BUG == "dead_owner"))
  // a message is the pool's when it was sent to nobody (its POOL row), or when nobody got it and
  // no recipient holds it any more (each left or went offline): derived, so no write is needed
  // when a session ends, and a crash (every bridge gone) loses nothing
  def pooled(w: WsId, s: int): bool =
    d.pend.contains((POOL, w, s)) or (BUG != "no_fallback" and not(taken(w, s)) and not(held(w, s)))
  def poolNow(a: str, w: WsId, s: int): bool =
    pooled(w, s) and (d.binding.get(a) == w or recipients(w).size() == 0)
  // what `a` may get of `w` now (ignoring batches in flight), as its own and from the pool
  def ownOf(a: str, w: WsId): Set[int] =
    if (BUG == "seed_furthest") msgs(w).filter(s => s > fromOf(a, w))
    else if (BUG == "no_route") msgs(w).filter(s => not(d.done.contains((a, w, s))))
    else if (BUG == "late_recipients") msgs(w).filter(s => d.binding.get(a) == w and not(d.done.contains((a, w, s))))
    else msgs(w).filter(s => ownNow(a, w, s))
  def poolOf(a: str, w: WsId): Set[int] =
    if (BUG == "seed_furthest" or BUG == "no_route" or BUG == "late_recipients") Set()
    else msgs(w).filter(s => poolNow(a, w, s) and not(ownNow(a, w, s)))
  def canGet(a: str, w: WsId, s: int): bool = ownOf(a, w).contains(s) or poolOf(a, w).contains(s)
  def inFlightElsewhere(a: str, w: WsId, s: int): bool =
    AGENTS.exists(b => b != a and ag.batch.get(b).select(x => x.ws == w and x.pool.contains(s)).length() > 0)

  // bind `a` to `w` (binding to the workspace it is bound to changes nothing): its context
  // cursor in `w` starts at the head, so what it gets there is what is sent from now on, plus
  // the pool's. Its messages in the old workspace that nobody got stay its own (should it come
  // back), and those no other live recipient there holds are the pool's (`pooled`).
  def bindTo(dd: Daemon, a: str, w: WsId): Daemon = {
    val old = dd.binding.get(a)
    if (old == w) dd
    else {
      val cursors = if (BUG == "seed_furthest") dd.cursors
                    else dd.cursors.set(a, dd.cursors.get(a).put(w, maxI(curIn(dd, a, w), dd.logs.get(w).length())))
      { ...dd, binding: dd.binding.set(a, w), cursors: cursors }
    }
  }
  // the ghost side: what `a` was owed in its old workspace it is no longer (it unbound first)
  def bindG(gg: Ghost, a: str, w: WsId): Ghost = {
    val old = d.binding.get(a)
    if (old == w) gg else { ...gg, owed: gg.owed.filter(o => not(o._1 == a and o._2 == old)) }
  }

  def tabReqs(t: str): bool = net.reqs.exists(r => r.tab == t)
  def tabResps(t: str): bool = net.resps.exists(s => s.tab == t)
  pure def emptyTab: Tab = {
    viewed: NONE, shownWs: NONE, shown: Set(), applied: 0, seen: 0,
    chan: List(), up: List(), subWs: NONE, sent: 0,
  }

  action keepNet = net' = net
  action keepAg = ag' = ag
  action keepG = g' = g
  action keepTabs = tabs' = tabs
  action keepD = d' = d

  // init ----------------------------------------------------------------------------------

  action init = all {
    d' = {
      status: WSS.mapBy(w => if (w == "w1" or w == CHARTS) "live" else "none"),
      panels: Map(),
      logs: WSS.mapBy(w => List()),
      binding: AGENTS.mapBy(a => "w1"),
      cursors: AGENTS.mapBy(a => Map("w1" -> 0)), // seeded at their first binding
      pend: Set(),
      done: Set(),
      nextP: 1,
      datasets: Set(),
      nextD: 1,
      ext: Set(),
    },
    tabs' = TABS.mapBy(t => emptyTab),
    net' = { reqs: Set(), resps: Set(), n: 0 },
    ag' = { inflight: AGENTS.mapBy(a => List()), batch: AGENTS.mapBy(a => List()), pins: Set(), online: AGENTS },
    g' = {
      createdWs: Map(), callScope: Map(), refs: Set(), cites: Set(), bindByUi: false, foreign: false, closedHead: Map(),
      owed: Set(), sentTo: Set(), unowned: Set(), got: Set(), dup: false, foreignGot: false,
    },
  }

  // agent sessions ------------------------------------------------------------------------

  // R1: the scope is taken when the call arrives: an explicit `workspace`, else the binding
  def scopeOf(a: str, explicit: WsId): WsId = if (explicit != NONE) explicit else d.binding.get(a)

  action beginCall(a: str, c: Call): bool = all {
    ag.inflight.get(a).length() == 0,
    ag' = { ...ag, inflight: ag.inflight.set(a, List(c)) },
    keepD, keepTabs, keepNet, keepG,
  }

  // show/query/plot: a new panel (explicit CHARTS: plot(target="charts"))
  // its dataset is made during the call (pinned by it until the call ends: the GC skips it)
  action agentBeginCreate(a: str, explicit: WsId): bool = {
    val scope = scopeOf(a, explicit)
    all {
      live(scope), d.nextP <= MAXP, d.nextD <= MAXD, ag.inflight.get(a).length() == 0,
      d' = { ...d, datasets: d.datasets.union(Set(d.nextD)), nextD: d.nextD + 1 },
      ag' = {
        ...ag,
        inflight: ag.inflight.set(a, List({ kind: "create", scope: scope, target: 0, ds: d.nextD })),
        pins: ag.pins.union(Set(d.nextD)),
      },
      keepTabs, keepNet, keepG,
    }
  }

  // promote a Charts panel into an investigation: a copy, sharing its dataset
  action agentBeginPromote(a: str, p: int, w: WsId): bool = all {
    hasPanel(p), d.panels.get(p).ws == CHARTS, INVESTIGATIONS.contains(w), live(w),
    beginCall(a, { kind: "promote", scope: w, target: p, ds: 0 }),
  }

  // R3: acting on an object acts in the object's workspace
  action agentBeginClose(a: str, p: int): bool = all {
    hasPanel(p), not(d.panels.get(p).closed),
    beginCall(a, { kind: "close", scope: d.panels.get(p).ws, target: p, ds: 0 }),
  }

  // R4: annotate a panel: the panel must be in the call's scope
  action agentBeginAnnotate(a: str, explicit: WsId, p: int): bool = {
    val scope = scopeOf(a, explicit)
    all {
      live(scope), hasPanel(p),
      BUG == "unscoped_refs" or d.panels.get(p).ws == scope,
      beginCall(a, { kind: "annotate", scope: scope, target: p, ds: 0 }),
    }
  }

  // section 9: a finding cites a panel of another (existing) workspace explicitly
  action agentBeginCite(a: str, explicit: WsId, p: int): bool = {
    val scope = scopeOf(a, explicit)
    all {
      live(scope), hasPanel(p), d.panels.get(p).ws != scope, alive(d.panels.get(p).ws),
      beginCall(a, { kind: "cite", scope: scope, target: p, ds: 0 }),
    }
  }

  action agentCommit(a: str): bool = all {
    ag.inflight.get(a).length() > 0,
    val c = ag.inflight.get(a).head()
    val where = if (BUG == "late_scope" and c.kind != "close") d.binding.get(a) else c.scope
    val done = { ...ag, inflight: ag.inflight.set(a, List()), pins: ag.pins.exclude(Set(c.ds)) }
    // a call re-checks its workspace when it commits: closed or deleted meanwhile refuses
    def writable(x: WsId): bool = live(x) or (BUG == "write_closed" and st(x) == "archived")
    val copies = d.panels.keys().filter(q => d.panels.get(q).from == c.target and d.panels.get(q).ws == c.scope)
    if (c.kind == "create" and writable(where) and d.nextP <= MAXP and roomIn(where)) all {
      d' = {
        ...d,
        panels: d.panels.put(d.nextP, { ws: where, closed: false, version: 1, ds: c.ds, from: 0 }),
        logs: d.logs.set(where, ev(where, "panel.created", d.nextP)),
        nextP: d.nextP + 1,
      },
      g' = { ...g, createdWs: g.createdWs.put(d.nextP, where), callScope: g.callScope.put(d.nextP, c.scope) },
      ag' = done, keepTabs, keepNet,
    } else if (c.kind == "close" and hasPanel(c.target) and writable(d.panels.get(c.target).ws)
               and not(d.panels.get(c.target).closed) and roomIn(d.panels.get(c.target).ws)) {
      val p = c.target
      val o = d.panels.get(p).ws
      all {
        d' = {
          ...d,
          panels: d.panels.set(p, { ...d.panels.get(p), closed: true, version: d.panels.get(p).version + 1 }),
          logs: d.logs.set(o, ev(o, "panel.closed", p)),
        },
        ag' = done, keepTabs, keepNet, keepG,
      }
    } else if (c.kind == "promote" and writable(c.scope) and hasPanel(c.target) and d.nextP <= MAXP
               and roomIn(c.scope) and (copies.size() == 0 or BUG == "promote_dup")) all {
      // promoted_from is unique per target: a retry finds the copy instead of making another.
      // Like workspace_create, a promote binds the session to the investigation (R5)
      d' = bindTo({
        ...d,
        panels: d.panels.put(d.nextP, { ws: c.scope, closed: false, version: 1, ds: d.panels.get(c.target).ds, from: c.target }),
        logs: d.logs.set(c.scope, ev(c.scope, "panel.created", d.nextP)),
        nextP: d.nextP + 1,
      }, a, c.scope),
      g' = bindG({ ...g, createdWs: g.createdWs.put(d.nextP, c.scope), callScope: g.callScope.put(d.nextP, c.scope) }, a, c.scope),
      ag' = done, keepTabs, keepNet,
    } else if (c.kind == "annotate" and writable(where) and hasPanel(c.target) and roomIn(where)) all {
      d' = { ...d, logs: d.logs.set(where, ev(where, "annotation.created", c.target)) },
      g' = { ...g, refs: g.refs.union(Set((where, d.panels.get(c.target).ws))) },
      ag' = done, keepTabs, keepNet,
    } else if (c.kind == "cite" and writable(where) and hasPanel(c.target) and alive(d.panels.get(c.target).ws)
               and roomIn(where)) {
      val cited = (where, d.panels.get(c.target).ws, c.target)
      all {
        d' = {
          ...d,
          logs: d.logs.set(where, ev(where, "finding.created", c.target)),
          ext: if (BUG == "cite_unrecorded") d.ext else d.ext.union(Set(cited)),
        },
        g' = { ...g, cites: g.cites.union(Set(cited)) },
        ag' = done, keepTabs, keepNet,
      }
    } else all {
      // refused (the workspace was archived or deleted meanwhile, or the panel is gone)
      ag' = done, keepD, keepTabs, keepNet, keepG,
    }
  }

  // R5: workspace_switch changes only this session's binding
  action agentSwitch(a: str, w: WsId): bool = all {
    INVESTIGATIONS.contains(w), live(w),
    d' = bindTo(d, a, w),
    g' = bindG(g, a, w),
    keepTabs, keepNet, keepAg,
  }

  action agentCreateWs(a: str, w: WsId): bool = all {
    INVESTIGATIONS.contains(w), st(w) == "none",
    d' = bindTo({ ...d, status: d.status.set(w, "live") }, a, w),
    g' = bindG(g, a, w),
    keepTabs, keepNet, keepAg,
  }

  // deliveries (section 9): one workspace per batch, one batch in flight per agent; the agent's
  // own messages and the pool's it may take. bug_seed_furthest: everything past its cursor, the
  // cursor made at its first claim at the furthest one.
  action deliver(a: str, w: WsId): bool = {
    val seeded = BUG == "seed_furthest" and not(d.cursors.get(a).keys().contains(w))
    // a message in flight to another agent (from the pool: its recipient went offline, and has
    // come back) waits for that batch's ack or loss
    val own = ownOf(a, w).filter(s => BUG == "pool_race" or not(inFlightElsewhere(a, w, s)))
    val pool = poolOf(a, w).filter(s => BUG == "pool_race" or not(inFlightElsewhere(a, w, s)))
    val all_ = own.union(pool)
    all {
      online(a), ag.batch.get(a).length() == 0, alive(w),
      all_.size() > 0 or seeded,
      ag' = if (all_.size() > 0) { ...ag, batch: ag.batch.set(a, List({ ws: w, own: own, pool: pool, upTo: all_.fold(0, maxI) })) }
            else ag,
      d' = if (seeded) { ...d, cursors: d.cursors.set(a, d.cursors.get(a).put(w, furthest(w))) } else d,
      g' = if (all_.size() > 0 and not(d.binding.get(a) == w or liveOwners(w).size() == 0)) { ...g, foreignGot: true } else g,
      keepTabs, keepNet,
    }
  }

  // the agent acks its batch: it takes what the batch holds (its own row done and the pool's
  // dropped; one taken from the pool drops every pending row of it)
  action ack(a: str): bool = all {
    ag.batch.get(a).length() > 0,
    val b = ag.batch.get(a).head()
    val w = b.ws
    val own = if (alive(w)) b.own else Set()
    val pool = if (alive(w)) b.pool else Set()
    val mine = own.union(pool).map(s => (a, w, s))
    all {
      d' = {
        ...d,
        pend: d.pend.filter(r => not(r._2 == w and
          ((own.contains(r._3) and (r._1 == a or r._1 == POOL)) or pool.contains(r._3)))),
        done: d.done.union(mine),
        cursors: if (alive(w)) d.cursors.set(a, d.cursors.get(a).put(w, maxI(cur(a, w), b.upTo))) else d.cursors,
      },
      g' = { ...g, got: g.got.union(mine), dup: g.dup or mine.exists(m => g.got.contains(m)) },
      ag' = { ...ag, batch: ag.batch.set(a, List()) },
      keepTabs, keepNet,
    },
  }

    // the user ------------------------------------------------------------------------------

  // navigating changes the URL only; the board is cleared at once (a loading state)
  action userNavigate(t: str, w: WsId): bool = all {
    alive(w),
    val tab = tabs.get(t)
    val same = tab.shownWs == w
    val keep = same or BUG == "keep_board"
    all {
      tabs' = tabs.set(t, {
        ...tab,
        viewed: w,
        shownWs: if (keep) tab.shownWs else w,
        shown: if (keep) tab.shown else Set(),
        applied: if (keep) tab.applied else 0,
        seen: if (same) tab.seen else 0,
        up: tab.up.append({ ws: w, since: if (same) tab.applied else 0 }),
      }),
      net' = { ...net, reqs: net.reqs.union(Set({ tab: t, ws: w })) },
      d' = if (BUG == "global_active" and INVESTIGATIONS.contains(w)) { ...d, binding: AGENTS.mapBy(a => w) } else d,
      g' = if (BUG == "global_active" and INVESTIGATIONS.contains(w) and AGENTS.exists(a => d.binding.get(a) != w))
             { ...g, bindByUi: true } else g,
      keepAg,
    },
  }

  // a link names both ids: it opens the panel's own workspace (redirect when it moved)
  action userOpenLink(t: str, p: int): bool = all {
    hasPanel(p),
    userNavigate(t, d.panels.get(p).ws),
  }

  // POST /api/w/{viewed}/panels/{p}/close: the daemon checks p belongs to {viewed}
  action userClose(t: str, p: int): bool = {
    val tab = tabs.get(t)
    all {
      tab.shown.contains(p), hasPanel(p),
      d.panels.get(p).ws == tab.viewed, live(tab.viewed), not(d.panels.get(p).closed), roomIn(tab.viewed),
      d' = {
        ...d,
        panels: d.panels.set(p, { ...d.panels.get(p), closed: true, version: d.panels.get(p).version + 1 }),
        logs: d.logs.set(tab.viewed, ev(tab.viewed, "panel.closed", p)),
      },
      keepTabs, keepNet, keepAg, keepG,
    }
  }

  // a user message is owed to every live agent bound to its workspace; with none, to the pool
  action userMessage(t: str): bool = {
    val w = tabs.get(t).viewed
    val s = headOf(w) + 1
    val rcpt = recipients(w)
    val live_ = liveOwners(w)
    all {
      live(w), tabs.get(t).shownWs == w, roomIn(w),
      d' = {
        ...d,
        logs: d.logs.set(w, ev(w, "msg", 0)),
        pend: d.pend.union(if (rcpt.size() > 0) rcpt.map(a => (a, w, s)) else Set((POOL, w, s))),
      },
      g' = {
        ...g,
        owed: g.owed.union(live_.map(a => (a, w, s))),
        sentTo: g.sentTo.union(rcpt.map(a => (a, w, s))),
        unowned: if (live_.size() == 0) g.unowned.union(Set((w, s))) else g.unowned,
      },
      keepTabs, keepNet, keepAg,
    }
  }

  // close (archive) a workspace: read-only, hidden from the default list; any agent or the
  // user may close or reopen it, and bindings to it stay (writes are refused until reopened)
  action closeWs(w: WsId): bool = all {
    INVESTIGATIONS.contains(w), live(w),
    d' = { ...d, status: d.status.set(w, "archived") },
    g' = { ...g, closedHead: g.closedHead.put(w, headOf(w)) },
    keepTabs, keepNet, keepAg,
  }

  action reopenWs(w: WsId): bool = all {
    st(w) == "archived",
    d' = { ...d, status: d.status.set(w, "live") },
    keepTabs, keepNet, keepAg, keepG,
  }

  // delete, as separate durable steps (a crash may fall between any two)
  action deleteStart(w: WsId): bool = all {
    INVESTIGATIONS.contains(w), st(w) == "archived", // delete only a closed workspace
    d' = { ...d, status: d.status.set(w, "deleting") },
    keepTabs, keepNet, keepAg, keepG,
  }

  action deleteSweep(w: WsId): bool = all {
    st(w) == "deleting",
    d' = {
      ...d,
      panels: d.panels.keys().filter(p => d.panels.get(p).ws != w).mapBy(p => d.panels.get(p)),
      logs: d.logs.set(w, List()),
      cursors: AGENTS.mapBy(a => d.cursors.get(a).keys().exclude(Set(w)).mapBy(x => d.cursors.get(a).get(x))),
      pend: d.pend.filter(r => r._2 != w),
      done: d.done.filter(r => r._2 != w),
      ext: d.ext.filter(e => e._1 != w), // its file goes, with the citations it made
    },
    keepTabs, keepNet, keepAg, keepG,
  }

  action deleteFinish(w: WsId): bool = all {
    st(w) == "deleting", openIn(w).size() == 0, d.panels.keys().forall(p => d.panels.get(p).ws != w),
    d.logs.get(w).length() == 0, AGENTS.forall(a => not(d.cursors.get(a).keys().contains(w))),
    d' = { ...d, status: d.status.set(w, "gone") },
    keepTabs, keepNet, keepAg, keepG,
  }

  // the dataset GC: no panel uses it and no call in flight made it
  action gc(x: int): bool = all {
    d.datasets.contains(x),
    d.panels.keys().forall(p => d.panels.get(p).ds != x),
    BUG == "gc_no_pins" or not(ag.pins.contains(x)),
    d' = { ...d, datasets: d.datasets.exclude(Set(x)) },
    keepTabs, keepNet, keepAg, keepG,
  }

  // the daemon's socket side --------------------------------------------------------------

  action push(t: str, f: Frame, tab2: Tab): bool = all {
    tab2.chan.length() < MAXCHAN,
    tabs' = tabs.set(t, { ...tab2, chan: tab2.chan.append(f) }),
  }

  action serverSubscribe(t: str): bool = {
    val tab = tabs.get(t)
    all {
      tab.up.length() > 0,
      val u = tab.up.head()
      val rest = { ...tab, up: tab.up.tail() }
      if (alive(u.ws))
        push(t, FSub({ ws: u.ws, head: headOf(u.ws) }),
             { ...rest, subWs: u.ws, sent: if (u.since < headOf(u.ws)) u.since else headOf(u.ws) })
      else
        push(t, FGone(u.ws), { ...rest, subWs: NONE, sent: 0 }),
      keepD, keepNet, keepAg, keepG,
    }
  }

  action serverPush(t: str): bool = {
    val tab = tabs.get(t)
    all {
      alive(tab.subWs), tab.sent < headOf(tab.subWs),
      push(t, FEv({ ws: tab.subWs, seq: tab.sent + 1 }), { ...tab, sent: tab.sent + 1 }),
      keepD, keepNet, keepAg, keepG,
    }
  }

  action serverGone(t: str): bool = {
    val tab = tabs.get(t)
    all {
      tab.subWs != NONE, not(alive(tab.subWs)),
      push(t, FGone(tab.subWs), { ...tab, subWs: NONE, sent: 0 }),
      keepD, keepNet, keepAg, keepG,
    }
  }

  // GET /api/w/{ws}/snapshot: rows and seq from one read transaction
  action serve(r: Req): bool = all {
    net.reqs.contains(r),
    net' = {
      reqs: net.reqs.exclude(Set(r)),
      resps: net.resps.union(Set({
        tab: r.tab, ws: r.ws, panels: if (alive(r.ws)) openIn(r.ws) else Set(),
        seq: headOf(r.ws), gone: not(alive(r.ws)), n: net.n,
      })),
      n: net.n + 1,
    },
    keepD, keepTabs, keepAg, keepG,
  }

  // the tab -------------------------------------------------------------------------------

  def cleared(tab: Tab): Tab = { ...tab, viewed: NONE, shownWs: NONE, shown: Set(), applied: 0, seen: 0 }

  action tabRecv(t: str): bool = {
    val tab = tabs.get(t)
    all {
      tab.chan.length() > 0,
      val f = tab.chan.head()
      val rest = { ...tab, chan: tab.chan.tail() }
      match f {
        | FEv(e) =>
          val accept = e.ws == tab.viewed or BUG == "ui_no_filter"
          if (accept and e.seq > tab.seen) all {
            tabs' = tabs.set(t, { ...rest, seen: e.seq }),
            net' = { ...net, reqs: net.reqs.union(Set({ tab: t, ws: tab.viewed })) },
            g' = if (e.ws != tab.viewed) { ...g, foreign: true } else g,
          } else all { tabs' = tabs.set(t, rest), keepNet, keepG }
        | FSub(s) =>
          if (s.ws == tab.viewed and s.head > tab.applied and BUG != "no_resync_on_sub") all {
            tabs' = tabs.set(t, rest),
            net' = { ...net, reqs: net.reqs.union(Set({ tab: t, ws: tab.viewed })) },
            keepG,
          } else all { tabs' = tabs.set(t, rest), keepNet, keepG }
        | FGone(w) => all {
            tabs' = tabs.set(t, if (w == tab.viewed) cleared(rest) else rest),
            keepNet, keepG,
          }
      },
      keepD, keepAg,
    }
  }

  action tabApply(s: Snap): bool = {
    val tab = tabs.get(s.tab)
    val accept = (s.ws == tab.viewed or BUG == "snap_no_check") and s.seq >= tab.applied
    all {
      net.resps.contains(s),
      net' = { ...net, resps: net.resps.exclude(Set(s)) },
      tabs' = if (s.gone and s.ws == tab.viewed) tabs.set(s.tab, cleared(tab))
              else if (accept and not(s.gone))
                tabs.set(s.tab, { ...tab, shownWs: s.ws, shown: s.panels, applied: s.seq })
              else tabs,
      g' = if (accept and not(s.gone) and s.ws != tab.viewed) { ...g, foreign: true } else g,
      keepD, keepAg,
    }
  }

  // the socket drops (or the daemon restarted): resubscribe from what is on screen
  action reconnect(t: str): bool = {
    val tab = tabs.get(t)
    all {
      tabs' = tabs.set(t, {
        ...tab, chan: List(), subWs: NONE, sent: 0,
        up: if (tab.viewed != NONE) List({ ws: tab.viewed, since: tab.applied }) else List(),
      }),
      keepD, keepNet, keepAg, keepG,
    }
  }

  // the daemon restarts: durable state stays; calls, sockets, requests and batches are lost
  action crash: bool = all {
    tabs' = TABS.mapBy(t => { ...tabs.get(t), chan: List(), up: List(), subWs: NONE, sent: 0 }),
    net' = { ...net, reqs: Set(), resps: Set() },
    // every bridge goes with the daemon's sockets: nobody is online until it reconnects
    ag' = { inflight: AGENTS.mapBy(a => List()), batch: AGENTS.mapBy(a => List()), pins: Set(), online: Set() },
    g' = { ...g, owed: Set() },
    keepD,
  }

  // an agent's bridge connects (a session starts, or reconnects after a daemon restart)
  action connect(a: str): bool = all {
    not(online(a)),
    ag' = { ...ag, online: ag.online.union(Set(a)) },
    keepD, keepTabs, keepNet, keepG,
  }

  // ... or goes (the session ended): its batch in flight is lost, and what it was to get and did
  // not is no longer owed to it (it is the pool's when no other live recipient holds it)
  action disconnect(a: str): bool = all {
    online(a),
    ag' = { ...ag, online: ag.online.exclude(Set(a)), batch: ag.batch.set(a, List()) },
    g' = { ...g, owed: g.owed.filter(o => o._1 != a) },
    keepD, keepTabs, keepNet,
  }

  action step = {
    nondet a = AGENTS.oneOf()
    nondet t = TABS.oneOf()
    nondet w = WSS.oneOf()
    nondet x = WSS.union(Set(NONE)).oneOf()
    nondet p = 1.to(MAXP).oneOf()
    any {
      agentBeginCreate(a, x),
      agentBeginClose(a, p),
      agentBeginAnnotate(a, x, p),
      agentBeginPromote(a, p, w),
      agentBeginCite(a, x, p),
      gc(p),
      agentCommit(a),
      agentSwitch(a, w),
      agentCreateWs(a, w),
      deliver(a, w),
      ack(a),
      connect(a),
      disconnect(a),
      userNavigate(t, w),
      userOpenLink(t, p),
      userClose(t, p),
      userMessage(t),
      closeWs(w),
      reopenWs(w),
      deleteStart(w),
      deleteSweep(w),
      deleteFinish(w),
      serverSubscribe(t),
      serverPush(t),
      serverGone(t),
      tabRecv(t),
      reconnect(t),
      crash,
      all { net.reqs.size() > 0, nondet r = net.reqs.oneOf() serve(r) },
      all { net.resps.size() > 0, nondet s = net.resps.oneOf() tabApply(s) },
    }
  }

  // the UI-sync actions alone: a focused run for counterexamples the full mix makes rare
  action stepSync = {
    val a = "a1"
    val t = "u1"
    val w = "w1"
    nondet p = 1.to(MAXP).oneOf()
    any {
      agentBeginCreate(a, NONE), agentBeginClose(a, p), agentCommit(a),
      userNavigate(t, w), serverSubscribe(t), serverPush(t), tabRecv(t), reconnect(t), crash,
      all { net.reqs.size() > 0, nondet r = net.reqs.oneOf() serve(r) },
      all { net.resps.size() > 0, nondet s = net.resps.oneOf() tabApply(s) },
    }
  }

  // the delivery actions alone (two agents, two investigations and Charts, one tab)
  action stepDelivery = {
    nondet a = AGENTS.oneOf()
    nondet w = WSS.oneOf()
    val t = "u1"
    any {
      agentSwitch(a, w), agentCreateWs(a, w), deliver(a, w), ack(a), userMessage(t),
      connect(a), disconnect(a),
      userNavigate(t, w), crash, deleteStart(w), closeWs(w), deleteSweep(w), deleteFinish(w),
      all { net.reqs.size() > 0, nondet r = net.reqs.oneOf() serve(r) },
      all { net.resps.size() > 0, nondet s = net.resps.oneOf() tabApply(s) },
    }
  }

  // invariants ----------------------------------------------------------------------------

  // 1. a panel's workspace never changes
  val ownerFixed = d.panels.keys().forall(p => d.panels.get(p).ws == g.createdWs.get(p))
  // 2. a created panel lands in the scope its call began with
  val createdInScope = g.createdWs.keys().forall(p => g.createdWs.get(p) == g.callScope.get(p))
  // 3. only the agent changes its binding
  val bindingOnlyByAgent = not(g.bindByUi)
  // 4. a tab shows only (still existing) panels of the workspace it views
  val tabShowsViewed = TABS.forall(t => {
    val tab = tabs.get(t)
    tab.shown.forall(p => not(hasPanel(p)) or d.panels.get(p).ws == tab.viewed)
  })
  // 5. a tab never applies an event or snapshot of another workspace
  val noForeignApply = not(g.foreign)
  // 6. once nothing is in flight, a tab shows exactly its workspace's open panels
  def quiescent(t: str): bool = {
    val tab = tabs.get(t)
    and {
      alive(tab.viewed), tab.chan.length() == 0, tab.up.length() == 0,
      tab.subWs == tab.viewed, tab.sent == headOf(tab.viewed),
      not(tabReqs(t)), not(tabResps(t)),
    }
  }
  val quiescentConverged = TABS.forall(t => quiescent(t) implies {
    val tab = tabs.get(t)
    tab.shownWs == tab.viewed and tab.shown == openIn(tab.viewed) and tab.applied == headOf(tab.viewed)
  })
  // 7. nothing of a deleted workspace survives once its delete finished
  val deleteComplete = WSS.forall(w => st(w) == "gone" implies and {
    d.panels.keys().forall(p => d.panels.get(p).ws != w),
    d.logs.get(w).length() == 0,
    AGENTS.forall(a => not(d.cursors.get(a).keys().contains(w))),
    TABS.forall(t => quiescent(t) implies tabs.get(t).shownWs != w),
  })
  // 9. deliveries: one workspace per batch, cursors within the log
  val deliverySane = AGENTS.forall(a => ag.batch.get(a).length() <= 1 and
    d.cursors.get(a).keys().forall(w => d.cursors.get(a).get(w) <= headOf(w)))
  // 10. references stay inside a workspace; a citation may leave it, and is then recorded where
  // it was made, so deleting the cited workspace can name it (while the citing one exists)
  val refsLocal = g.refs.forall(r => r._1 == r._2)
  val citationsRecorded = g.cites.forall(c => not(alive(c._1)) or d.ext.contains(c))

  // witnesses (`--witnesses`): the simulator reaches the states the invariants are about
  val wConverged = TABS.exists(t => quiescent(t) and tabs.get(t).shown.size() > 0)
  val wTwoWorkspacesShown = tabs.get("u1").shown.size() > 0 and tabs.get("u2").shown.size() > 0
    and tabs.get("u1").shownWs != tabs.get("u2").shownWs
  val wDeletedWhileViewed = WSS.exists(w => st(w) == "gone" and TABS.exists(t => tabs.get(t).shownWs == w))
  val wSplitBindings = d.binding.get("a1") != d.binding.get("a2")
  val wCharts = d.panels.keys().exists(p => d.panels.get(p).ws == CHARTS)
  val wDelivered = AGENTS.exists(a => d.cursors.get(a).keys().exists(w => d.cursors.get(a).get(w) > 0))
  val wBothGot = g.got.exists(m => m._1 == "a1" and g.got.contains(("a2", m._2, m._3)))
  val wPoolGot = g.unowned.exists(m => AGENTS.exists(a => g.got.contains((a, m._1, m._2))))
  val wOwnedSkip = AGENTS.exists(a => g.got.exists(m => m._1 == a) and
    g.got.exists(m => m._1 != a and not(g.got.contains((a, m._2, m._3)))))
  // a message sent to some agents was got by another (its recipients left or went offline)
  val wFallback = g.got.exists(m => not(g.sentTo.contains(m)) and AGENTS.exists(b => g.sentTo.contains((b, m._2, m._3))))
  // ... after one of them went offline
  val wDeadOwner = g.got.exists(m => AGENTS.exists(b => g.sentTo.contains((b, m._2, m._3)) and not(online(b)) and d.binding.get(b) == m._2) and not(g.sentTo.contains(m)))

  // 11. every panel's dataset exists
  val datasetsExist = d.panels.keys().forall(p => d.datasets.contains(d.panels.get(p).ds))
  // 12. a panel is promoted into a workspace at most once
  val promotedOnce = d.panels.keys().forall(p => d.panels.get(p).from == 0 or
    d.panels.keys().filter(q => d.panels.get(q).from == d.panels.get(p).from and d.panels.get(q).ws == d.panels.get(p).ws).size() == 1)
  // 13. nothing is written to a closed workspace
  val closedReadOnly = WSS.forall(w => st(w) == "archived" implies headOf(w) == g.closedHead.get(w))
  val wClosedViewed = WSS.exists(w => st(w) == "archived" and TABS.exists(t => quiescent(t) and tabs.get(t).viewed == w))
  val wReopened = WSS.exists(w => live(w) and g.closedHead.keys().contains(w))
  val wPromoted = d.panels.keys().exists(p => d.panels.get(p).from > 0)
  val wCollected = d.nextD > 2 and d.datasets.size() < d.nextD - 1
  val wCited = d.ext.size() > 0

  // 14. a message reaches every live agent bound to its workspace when it was sent, unless that
  // agent unbound or went offline first: such an agent got it, or can still get it
  val ownersGetIt = g.owed.forall(o => not(alive(o._2)) or g.got.contains(o) or canGet(o._1, o._2, o._3))
  // 15. ... once each
  val deliveredOnce = not(g.dup)
  // 16. a message sent while no live agent was bound to its workspace reaches one agent at most ...
  val unownedOnce = g.unowned.forall(m => AGENTS.filter(a => g.got.contains((a, m._1, m._2))).size() <= 1)
  // ... and no message is stuck: while any agent is online, each was got by someone or an online
  // agent can get it now (so an unowned one reaches exactly one, and one whose recipients all
  // left or ended goes to a live session; a session that ended holds nothing back)
  val noStuck = WSS.forall(w => not(alive(w)) or msgs(w).forall(s => taken(w, s) or
    ag.online.size() == 0 or AGENTS.exists(a => online(a) and canGet(a, w, s))))
  // 17. no agent gets a message of a workspace bound to other live agents but not to it
  val noForeignDelivery = not(g.foreignGot)

  val safety = and {
    datasetsExist, promotedOnce, closedReadOnly,
    ownerFixed, createdInScope, bindingOnlyByAgent, tabShowsViewed, noForeignApply,
    quiescentConverged, deleteComplete, deliverySane, refsLocal, citationsRecorded,
    ownersGetIt, deliveredOnce, unownedOnce, noStuck, noForeignDelivery,
  }
}

module correct { import workspaces(BUG = "none").* }
module bug_global_active { import workspaces(BUG = "global_active").* }
module bug_late_scope { import workspaces(BUG = "late_scope").* }
module bug_ui_no_filter { import workspaces(BUG = "ui_no_filter").* }
module bug_snap_no_check { import workspaces(BUG = "snap_no_check").* }
module bug_unscoped_refs { import workspaces(BUG = "unscoped_refs").* }
module bug_no_resync_on_sub { import workspaces(BUG = "no_resync_on_sub").* } // step: stepSync
module bug_keep_board { import workspaces(BUG = "keep_board").* }
module bug_gc_no_pins { import workspaces(BUG = "gc_no_pins").* }
module bug_promote_dup { import workspaces(BUG = "promote_dup").* }
module bug_write_closed { import workspaces(BUG = "write_closed").* }
module bug_cite_unrecorded { import workspaces(BUG = "cite_unrecorded").* }
module bug_seed_furthest { import workspaces(BUG = "seed_furthest").* } // step: stepDelivery
module bug_late_recipients { import workspaces(BUG = "late_recipients").* } // step: stepDelivery
module bug_no_route { import workspaces(BUG = "no_route").* } // step: stepDelivery
module bug_pool_race { import workspaces(BUG = "pool_race").* } // step: stepDelivery
module bug_no_fallback { import workspaces(BUG = "no_fallback").* } // step: stepDelivery
module bug_dead_owner { import workspaces(BUG = "dead_owner").* } // step: stepDelivery
