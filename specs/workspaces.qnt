// -*- mode: Bluespec; -*-
// Workspaces, agent bindings and UI sync: the model of design-docs/workspace-scoping.md.
//
// Actors: agent sessions (MCP), UI tabs, the daemon. The daemon's durable state survives a
// crash; calls in flight, sockets, HTTP requests and delivery batches do not.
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
  type Batch = { ws: WsId, upTo: int }

  type Daemon = {
    status: WsId -> str, // none | live | archived (closed) | deleting | gone
    panels: int -> Panel,
    logs: WsId -> List[Ev],
    binding: str -> WsId,
    cursors: str -> (WsId -> int),
    nextP: int,
    datasets: Set[int], // series.duckdb
    nextD: int,
    ext: Set[(WsId, WsId, int)], // external_refs: (citing, cited, panel), in the citing file
  }
  type Net = { reqs: Set[Req], resps: Set[Snap], n: int }
  type Agents = { inflight: str -> List[Call], batch: str -> List[Batch], pins: Set[int] }
  type Ghost = {
    createdWs: int -> WsId, // where each panel was inserted
    callScope: int -> WsId, // the scope its call began with
    refs: Set[(WsId, WsId)],   // references (annotations): must stay local
    cites: Set[(WsId, WsId, int)], // explicit citations: may cross workspaces (section 9)
    bindByUi: bool,
    foreign: bool,
    closedHead: WsId -> int, // a closed workspace's log length when it was closed
  }

  pure val AGENTS = Set("a1", "a2")
  pure val TABS = Set("u1", "u2")
  pure val INVESTIGATIONS = Set("w1", "w2", "w3")
  pure val CHARTS = "charts"
  pure val WSS = INVESTIGATIONS.union(Set(CHARTS))
  pure val NONE = ""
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
      cursors: AGENTS.mapBy(a => WSS.mapBy(w => 0)),
      nextP: 1,
      datasets: Set(),
      nextD: 1,
      ext: Set(),
    },
    tabs' = TABS.mapBy(t => emptyTab),
    net' = { reqs: Set(), resps: Set(), n: 0 },
    ag' = { inflight: AGENTS.mapBy(a => List()), batch: AGENTS.mapBy(a => List()), pins: Set() },
    g' = { createdWs: Map(), callScope: Map(), refs: Set(), cites: Set(), bindByUi: false, foreign: false, closedHead: Map() },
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
      d' = {
        ...d,
        panels: d.panels.put(d.nextP, { ws: c.scope, closed: false, version: 1, ds: d.panels.get(c.target).ds, from: c.target }),
        logs: d.logs.set(c.scope, ev(c.scope, "panel.created", d.nextP)),
        nextP: d.nextP + 1,
        binding: d.binding.set(a, c.scope),
      },
      g' = { ...g, createdWs: g.createdWs.put(d.nextP, c.scope), callScope: g.callScope.put(d.nextP, c.scope) },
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
    d' = { ...d, binding: d.binding.set(a, w) },
    keepTabs, keepNet, keepAg, keepG,
  }

  action agentCreateWs(a: str, w: WsId): bool = all {
    INVESTIGATIONS.contains(w), st(w) == "none",
    d' = { ...d, status: d.status.set(w, "live"), binding: d.binding.set(a, w) },
    keepTabs, keepNet, keepAg, keepG,
  }

  // deliveries: one workspace per batch; cursors per (agent, workspace) never move back
  action deliver(a: str, w: WsId): bool = all {
    ag.batch.get(a).length() == 0, alive(w),
    lastMsg(w) > d.cursors.get(a).get(w),
    ag' = { ...ag, batch: ag.batch.set(a, List({ ws: w, upTo: lastMsg(w) })) },
    keepD, keepTabs, keepNet, keepG,
  }

  action ack(a: str): bool = all {
    ag.batch.get(a).length() > 0,
    val b = ag.batch.get(a).head()
    val cur = d.cursors.get(a)
    all {
      d' = if (cur.keys().contains(b.ws))
             { ...d, cursors: d.cursors.set(a, cur.set(b.ws, if (b.upTo > cur.get(b.ws)) b.upTo else cur.get(b.ws))) }
           else d,
      ag' = { ...ag, batch: ag.batch.set(a, List()) },
      keepTabs, keepNet, keepG,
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

  action userMessage(t: str): bool = {
    val w = tabs.get(t).viewed
    all {
      live(w), tabs.get(t).shownWs == w, roomIn(w),
      d' = { ...d, logs: d.logs.set(w, ev(w, "msg", 0)) },
      keepTabs, keepNet, keepAg, keepG,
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
    ag' = { inflight: AGENTS.mapBy(a => List()), batch: AGENTS.mapBy(a => List()), pins: Set() },
    keepD, keepG,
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

  val safety = and {
    datasetsExist, promotedOnce, closedReadOnly,
    ownerFixed, createdInScope, bindingOnlyByAgent, tabShowsViewed, noForeignApply,
    quiescentConverged, deleteComplete, deliverySane, refsLocal, citationsRecorded,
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
