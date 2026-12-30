"""Replay a spec trace (tests/conformance/traces, scripts/conformance_traces.py) against the daemon
binary and check, after every step, that the daemon's observable state is the spec's
(design-docs/workspace-scoping.md section 11, "Conformance").

The spec's actors become real ones: an agent is an MCP session with its own `X-TN-Agent`, a tab
is a `/ws` socket plus snapshot fetches that does what the UI does (section 8.1), and the user is
HTTP calls. A call in flight is real too: a create is a `query` held at the source (a gated
PromQL server) from its begin step to its commit step, then a `show` in the scope the query
answered with. An agent is online while its hook-mode `/ws/bridge` socket is open, as tn-shell
holds one (`connect`/`disconnect`). `crash` kills the daemon (SIGKILL) and starts it again on the
same data dir: every socket goes, the agents' bridges too (the spec's `online` empties).

The spec's socket and HTTP scheduling steps (serve, serverPush, tabRecv, ...) are not replayed:
the tab drains its socket after every step, so it is always as far as the daemon lets it be,
which makes `quiescentConverged` checkable after every step. Spec workspace names map to real ids
(`w1` is the daemon's first investigation, `charts` its Charts, `w2`/`w3` are created by the
trace), spec panel numbers to the panel ids the daemon hands out.

Checked after each step (spec invariant in brackets):
- every workspace's state (live/closed/deleted) is the spec's, and so is each agent's binding
  [bindingOnlyByAgent]; the sessions the daemon sees connected are the spec's online agents;
- every spec panel is in its workspace's snapshot, open or closed as in the spec, and each
  snapshot holds no other panel and only objects of its workspace [ownerFixed, tabShowsViewed];
- a create's answer names the scope its call began with, and its panel lands there
  [createdInScope]; a refused call is refused by the daemon too, and the other way round;
- a closed workspace's log does not grow [closedReadOnly]; a deleted one has no snapshot, no
  objects, and a tab viewing it is told `gone` [deleteComplete];
- a tab's frames after `subscribed(W)` are W's only, in seq order, and once drained its board
  is the daemon's open panels of W and the spec's [noForeignApply, quiescentConverged];
- a link (`/api/objects/{id}`) opens the panel's own workspace [linksResolve];
- an agent's claimed batches each name one workspace and deliver each user message once
  [deliverySane, deliveredOnce]; a message reaches every online agent bound to its workspace when
  it was sent, unless that agent left or went offline first [ownersGetIt]; one sent while no
  online agent was bound there reaches exactly one agent [unownedOnce]; no agent gets a message
  of a workspace bound to other online agents only [noForeignDelivery]; at the end every message
  of a workspace that still exists reached someone, whoever went offline [noStuck]. Who a
  workspace's messages go to is the daemon's (`bound` of /api/channel/status: bound and online),
  which the binding and session checks hold to the spec's while the workspace exists (after a
  delete the daemon rebinds an agent at its next call, the spec does not); a reference to
  another workspace's panel is refused [refsLocal];
- a promote copies a Charts panel into a workspace at most once [promotedOnce].
"""

from __future__ import annotations

import asyncio
import signal
import subprocess
import threading
import time
from contextlib import asynccontextmanager
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import parse_qs, urlparse

import httpx
import orjson
import websockets

from tests.blackbox import harness

MAXP, MAXLOG = 5, 7  # the spec's bounds (specs/workspaces.qnt)
DRAIN_S = 5.0


class Divergence(AssertionError):
    pass


def check(ok: bool, what: str) -> None:
    if not ok:
        raise Divergence(what)


# --- the source: range queries of an agent wait for that agent's commit step ----------------


class GatedSource:
    """A PromQL server whose `query_range` for `up{agent="<a>"}` waits until `release(a)`."""

    def __init__(self) -> None:
        self.gates: dict[str, threading.Event] = {}
        self.arrived: dict[str, threading.Event] = {}
        gates, arrived = self.gates, self.arrived

        class Handler(BaseHTTPRequestHandler):
            def _answer(self, params: dict) -> None:
                path = urlparse(self.path).path
                if path.endswith("/query_range"):
                    expr = params.get("query", [""])[0]
                    agent = expr.split('agent="', 1)[1].split('"', 1)[0] if "agent=" in expr else ""
                    # one request per query is held (its counts): the others answer, so a held
                    # call takes one of the source's 4 politeness slots, not all of them
                    if agent in gates and expr.startswith("count_over_time"):
                        arrived[agent].set()
                        gates[agent].wait(30)
                    start, end = float(params["start"][0]), float(params["end"][0])
                    step = max(float(params["step"][0].rstrip("s") or 60), 1.0)
                    n = int((end - start) // step) + 1
                    values = [[start + i * step, "1"] for i in range(n)]
                    data = {
                        "resultType": "matrix",
                        "result": [
                            {"metric": {"__name__": "up", "agent": agent}, "values": values}
                        ],
                    }
                else:
                    data = {"resultType": "vector", "result": [], "version": "0.0-conformance"}
                body = orjson.dumps({"status": "success", "data": data})
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                self._answer(parse_qs(urlparse(self.path).query))

            def do_POST(self):
                n = int(self.headers.get("Content-Length") or 0)
                params = parse_qs(self.rfile.read(n).decode())
                params.update(parse_qs(urlparse(self.path).query))
                self._answer(params)

            def log_message(self, *args):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"

    def hold(self, agent: str) -> None:
        self.gates[agent] = threading.Event()
        self.arrived[agent] = threading.Event()

    def release(self, agent: str) -> None:
        if gate := self.gates.pop(agent, None):
            gate.set()
        self.arrived.pop(agent, None)

    def release_all(self) -> None:
        for a in list(self.gates):
            self.release(a)

    def close(self) -> None:
        self.release_all()
        self.server.shutdown()
        self.server.server_close()


# --- the daemon process ------------------------------------------------------------------------


class DaemonProc:
    """The daemon under test on a fixed port and data dir; `crash()` kills and restarts it."""

    def __init__(self, data_dir: Path, source_url: str) -> None:
        self.data_dir, self.source_url = data_dir, source_url
        self.port = harness.free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.proc: subprocess.Popen | None = None
        data_dir.mkdir(parents=True, exist_ok=True)

    def start(self) -> None:
        values = {
            "port": str(self.port),
            "data_dir": str(self.data_dir),
            "source_url": self.source_url,
            "source_flavor": "prometheus",
        }
        log = open(self.data_dir / "daemon.log", "ab")  # noqa: SIM115
        env = harness._clean_env({"TN_COMPUTE": "off"}, self.data_dir)
        self.proc = subprocess.Popen(
            harness._argv(harness.daemon_spec(), values),
            cwd=harness.ROOT,
            env=env,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
        log.close()
        proc = self.proc
        harness.wait_healthy(self.url, lambda: proc.poll() is not None)

    def kill(self) -> None:
        if self.proc and self.proc.poll() is None:
            self.proc.send_signal(signal.SIGKILL)
            self.proc.wait(timeout=10)

    def stop(self) -> None:
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.kill()


# --- agents and tabs ---------------------------------------------------------------------------


@dataclass
class Agent:
    """An agent session: MCP over streamable HTTP with `X-TN-Agent: claude-<name>` (plain
    JSON-RPC posts, so a call held at the source and the agent's next calls run side by side)."""

    name: str  # the spec's a1 / a2
    http: httpx.AsyncClient | None = None
    task: asyncio.Task | None = None  # the create in flight (its query)
    claimed: dict[str, int] = field(default_factory=dict)  # wid -> highest seq claimed
    ids: int = 0
    bridge: Any = None  # its hook-mode /ws/bridge socket: online while open

    async def online(self, url: str) -> None:
        ws = url.replace("http", "ws", 1) + f"/ws/bridge?consumer={self.agent_id}"
        self.bridge = await websockets.connect(ws)
        await self.bridge.send(orjson.dumps({"type": "hello", "mode": "hook"}).decode())

    async def offline(self) -> None:
        if self.bridge:
            await self.bridge.close()
        self.bridge = None

    @property
    def agent_id(self) -> str:
        return f"claude-{self.name}"

    async def _rpc(self, method: str, params: dict) -> dict:
        self.ids += 1
        rid = self.ids
        r = await self.http.post(
            "/mcp", json={"jsonrpc": "2.0", "id": rid, "method": method, "params": params}
        )
        r.raise_for_status()
        if sid := r.headers.get("mcp-session-id"):
            self.http.headers["mcp-session-id"] = sid
        if r.headers.get("content-type", "").startswith("text/event-stream"):
            datas = [ln[5:].strip() for ln in r.text.splitlines() if ln.startswith("data:")]
            msg = next(m for m in map(orjson.loads, filter(None, datas)) if m.get("id") == rid)
        else:
            msg = r.json()
        if "error" in msg:
            raise RuntimeError(f"{method}: {msg['error']}")
        return msg["result"]

    async def connect(self, url: str) -> None:
        self.http = httpx.AsyncClient(
            base_url=url,
            timeout=60,
            headers={"X-TN-Agent": self.agent_id, "accept": "application/json, text/event-stream"},
        )
        await self._rpc(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "conformance", "version": "1"},
            },
        )
        await self.http.post("/mcp", json={"jsonrpc": "2.0", "method": "notifications/initialized"})

    async def drop(self) -> None:
        if self.task:
            self.task.cancel()
            await asyncio.gather(self.task, return_exceptions=True)
            self.task = None
        if self.http:
            await self.http.aclose()
        self.http = None

    async def call(self, tool: str, args: dict) -> tuple[bool, Any]:
        """(ok, answer): the answer JSON, or the error text."""
        r = await self._rpc("tools/call", {"name": tool, "arguments": args})
        text = r["content"][0]["text"] if r.get("content") else ""
        if r.get("isError"):
            return False, text
        return True, orjson.loads(text)


@dataclass
class Tab:
    """A scripted UI tab: what ui/src/lib/workspace.svelte.ts does with the socket and the
    snapshot (design section 8.1): fetch, then subscribe from the snapshot's seq; drop frames of
    another workspace; refetch when an event is past the snapshot; clear on `gone`."""

    name: str
    url: str = ""
    ws: Any = None
    reader: asyncio.Task | None = None
    frames: asyncio.Queue = field(default_factory=asyncio.Queue)
    viewed: str | None = None
    board: set[str] = field(default_factory=set)
    applied: int = -1
    seen: int = 0
    subscribed: str | None = None  # the workspace of the last `subscribed`/`reset` frame
    asked: str | None = None  # the workspace of the last subscribe sent on this socket
    last_seq: dict[str, int] = field(default_factory=dict)
    gone: set[str] = field(default_factory=set)

    async def connect(self, url: str) -> None:
        self.url = url
        self.ws = await websockets.connect(url.replace("http", "ws", 1) + "/ws")
        self.frames = asyncio.Queue()
        self.subscribed = self.asked = None
        self.reader = asyncio.create_task(self._read(self.ws, self.frames))

    @staticmethod
    async def _read(ws, q: asyncio.Queue) -> None:
        try:
            async for raw in ws:
                q.put_nowait(orjson.loads(raw))
        except websockets.ConnectionClosed:
            pass
        q.put_nowait(None)

    async def close(self) -> None:
        if self.ws:
            await self.ws.close()
        if self.reader:
            await asyncio.gather(self.reader, return_exceptions=True)
        self.ws = self.reader = None

    @property
    def connected(self) -> bool:
        return self.ws is not None and self.reader is not None and not self.reader.done()

    async def fetch(self, http: httpx.AsyncClient) -> None:
        """GET the viewed workspace's snapshot and apply it when it is still the viewed one."""
        w = self.viewed
        if w is None:
            return
        r = await http.get(f"/api/w/{w}/snapshot")
        if r.status_code in (404, 410):
            if self.viewed == w:
                self.clear()
            return
        r.raise_for_status()
        snap = r.json()
        check(
            snap["workspace_id"] == w, f"{self.name}: snapshot of {w} names {snap['workspace_id']}"
        )
        for key in ("panels", "closed_panels", "annotations", "threads"):
            for o in snap.get(key, []):
                check(
                    o.get("workspace_id") == w,
                    f"{self.name}: {key} {o.get('id')} of {w} names {o.get('workspace_id')}",
                )
        if self.viewed == w and snap["seq"] >= self.applied:
            self.board = {p["id"] for p in snap["panels"]}
            self.applied = snap["seq"]

    def clear(self) -> None:
        self.viewed, self.board, self.applied, self.seen = None, set(), -1, 0

    async def navigate(self, http: httpx.AsyncClient, w: str) -> None:
        if w != self.viewed:
            self.viewed, self.board, self.applied, self.seen = w, set(), -1, 0
        await self.fetch(http)
        await self.subscribe()

    async def subscribe(self) -> None:
        if self.connected and self.viewed is not None:
            since = max(self.applied, 0)
            await self.ws.send(
                orjson.dumps(
                    {"type": "subscribe", "workspace_id": self.viewed, "since": since}
                ).decode()
            )
            self.last_seq[self.viewed] = since
            self.asked = self.viewed

    def take(self, f: dict) -> bool:
        """Apply one frame; True when the board is now stale (refetch)."""
        kind = f.get("type")
        if f.get("stream") == "global" or f.get("kind") == "presence":
            return False
        w = f.get("workspace_id")
        if kind in ("subscribed", "reset"):
            self.subscribed = w
            return kind == "reset" or (w == self.viewed and f["head"] > self.applied)
        if kind == "gone":
            self.gone.add(w)
            if self.subscribed == w:
                self.subscribed = None
            if w == self.viewed:
                self.clear()
            return False
        if "seq" in f:  # a workspace event
            check(
                w == self.subscribed,
                f"{self.name}: event of {w} while subscribed to {self.subscribed}: {f}",
            )
            check(
                f["seq"] > self.last_seq.get(w, 0),
                f"{self.name}: seq of {w} went from {self.last_seq.get(w)} to {f['seq']}",
            )
            self.last_seq[w] = f["seq"]
            if w == self.viewed:
                self.seen = max(self.seen, f["seq"])
                return f["seq"] > self.applied
        return False

    async def drain(self, http: httpx.AsyncClient, head: int | None) -> None:
        """Take frames until the tab is where the daemon is: subscribed to the viewed workspace
        with its events up to `head` (None: it was deleted, so until `gone`), else until the
        socket is quiet. Then refetch if stale."""
        stale = False
        deadline = time.monotonic() + DRAIN_S
        while True:
            asked = self.connected and self.viewed is not None and self.asked == self.viewed
            if not asked:
                want = False
            elif head is None:
                want = True  # its `gone` is due
            else:
                want = self.subscribed != self.viewed or (
                    max(self.applied, 0) < head and self.seen < head
                )
            try:
                f = await asyncio.wait_for(self.frames.get(), timeout=0.2 if want else 0.02)
            except TimeoutError:
                if not want:
                    break
                check(
                    time.monotonic() < deadline,
                    f"{self.name}: stuck on {self.viewed} (head {head}, "
                    f"seen {self.seen}, applied {self.applied}, subscribed {self.subscribed})",
                )
                continue
            if f is None:
                break
            stale |= self.take(f)
        if stale:
            await self.fetch(http)


# --- the replay ----------------------------------------------------------------------------------


class Replay:
    def __init__(self, data_dir: Path) -> None:
        self.data_dir = data_dir
        self.source = GatedSource()
        self.daemon = DaemonProc(data_dir / "daemon", self.source.url)
        self.agents = {a: Agent(a) for a in ("a1", "a2")}
        self.tabs = {t: Tab(t) for t in ("u1", "u2")}
        self.wid: dict[str, str] = {}  # spec workspace -> id
        self.pid: dict[str, str] = {}  # spec panel -> id
        self.copies: dict[tuple[str, str], str] = {}  # (charts pid, wid) -> the promoted copy
        self.closed_head: dict[str, int] = {}
        self.messages: dict[str, list[str]] = {}  # wid -> user message texts
        self.delivered: dict[tuple[str, str], list[str]] = {}  # (agent, wid) -> texts
        # (agent, wid) -> texts it is to get: bound there when they were sent, and not left since
        self.owed: dict[tuple[str, str], set[str]] = {}
        self.unowned: dict[str, set[str]] = {}  # wid -> texts sent while no online agent was bound
        self.online: set[str] = {"a1", "a2"}  # the spec's online agents now
        self.http: httpx.AsyncClient | None = None
        self.n = 0
        self.step_no = 0

    # lifecycle

    async def start(self) -> None:
        self.daemon.start()
        self.http = httpx.AsyncClient(base_url=self.daemon.url, timeout=30)
        for a in self.agents.values():
            await a.connect(self.daemon.url)
        ok, got = await self.agents["a1"].call("charts_clear", {})  # Charts is made on first use
        check(ok, f"charts_clear: {got}")
        listed = (await self.http.get("/api/workspaces")).json()["workspaces"]
        self.wid["w1"] = next(w["id"] for w in listed if w["kind"] == "investigation")
        self.wid["charts"] = next(w["id"] for w in listed if w["kind"] == "charts")
        for a in self.agents.values():
            ok, got = await a.call("workspace_get", {})  # first seen: bound to w1, like the spec
            check(ok and got["workspace"]["id"] == self.wid["w1"], f"{a.name} first bound to {got}")
            await a.online(self.daemon.url)  # every agent starts online, as in the spec
        await self.until_online({a.name for a in self.agents.values()})
        for t in self.tabs.values():
            await t.connect(self.daemon.url)

    async def close(self) -> None:
        for a in self.agents.values():
            await a.offline()
            await a.drop()
        for t in self.tabs.values():
            await t.close()
        if self.http:
            await self.http.aclose()
        self.source.close()
        self.daemon.stop()

    async def crash(self) -> None:
        self.daemon.kill()
        self.source.release_all()
        for a in self.agents.values():
            await a.offline()  # their bridges went with the daemon (none is online after)
            await a.drop()
        for t in self.tabs.values():
            await t.close()
        self.daemon.start()
        for a in self.agents.values():
            await a.connect(self.daemon.url)

    # helpers

    async def sessions(self) -> set[str]:
        """The spec agents the daemon sees connected (online)."""
        r = await self.http.get("/api/channel/sessions")
        ids = {s["consumer"] for s in r.json()["sessions"]}
        return {a.name for a in self.agents.values() if a.agent_id in ids}

    async def until_online(self, want: set[str]) -> None:
        """Presence lands asynchronously: wait until the daemon sees `want` online."""
        deadline = time.monotonic() + DRAIN_S
        while (got := await self.sessions()) != want:
            check(time.monotonic() < deadline, f"online {sorted(got)}, spec {sorted(want)}")
            await asyncio.sleep(0.02)

    def real(self, spec_ws: str) -> str:
        return self.wid[spec_ws]

    def spec_of(self, wid: str | None) -> str | None:
        return next((s for s, w in self.wid.items() if w == wid), None)

    async def recipients(self, wid: str, daemon: bool = False) -> set[str]:
        """The spec agents `wid`'s messages go to now: the daemon's `bound` (bound there and
        online), of them those online in the spec (`daemon`: as the daemon says)."""
        r = await self.http.get("/api/channel/status", params={"workspace": wid})
        if r.status_code != 200:
            return set()  # deleted
        ids = set(r.json()["bound"])
        names = {a.name for a in self.agents.values() if a.agent_id in ids}
        check(len(names) == len(ids), f"{wid} bound to agents the replay does not run: {ids}")
        return names if daemon else names & self.online

    async def leave(self) -> None:
        """An agent no longer bound to a workspace is owed nothing more there (it left first)."""
        for w in {w for _, w in self.owed}:
            bound = await self.recipients(w)
            for key in [k for k in self.owed if k[1] == w and k[0] not in bound]:
                del self.owed[key]

    async def claim(self, a: Agent) -> None:
        bound = {w: await self.recipients(w) for w in self.messages}
        r = await self.http.post("/api/channel/claim", json={"consumer": a.agent_id})
        r.raise_for_status()
        out = r.json()
        if out.get("content") is None:
            return
        for b in out["batches"]:
            w = b["workspace_id"]
            seqs = [int(s.split(":", 1)[1]) for s in out["seqs"] if s.split(":", 1)[0] == w]
            check(bool(seqs), f"{a.name}: batch of {w} with no seqs: {out}")
            check(
                min(seqs) > a.claimed.get(w, 0),
                f"{a.name}: {w} delivered again from {min(seqs)} (had {a.claimed.get(w)})",
            )
            a.claimed[w] = max(seqs)
        for s in out["seqs"]:
            check(
                s.split(":", 1)[0] in {b["workspace_id"] for b in out["batches"]},
                f"{a.name}: seq {s} of no batch",
            )
        content = out["content"]
        for w, texts in self.messages.items():
            for text in texts:
                if text in content:
                    got = self.delivered.setdefault((a.name, w), [])
                    check(text not in got, f"{a.name}: {text!r} delivered twice")
                    # noForeignDelivery: bound there, or nobody is
                    check(
                        a.name in bound[w] or not bound[w],
                        f"{a.name} got {text!r} of {self.spec_of(w)}, bound to {sorted(bound[w])}",
                    )
                    if text in self.unowned.get(w, set()):
                        others = [
                            b.name
                            for b in self.agents.values()
                            if b is not a and text in self.delivered.get((b.name, w), [])
                        ]
                        check(not others, f"unowned {text!r} reached {a.name} and {others}")
                    got.append(text)

    async def snapshot(self, wid: str) -> dict | None:
        r = await self.http.get(f"/api/w/{wid}/snapshot")
        if r.status_code in (404, 410):
            return None
        r.raise_for_status()
        return r.json()

    # steps

    async def run(self, trace: list[dict]) -> None:
        prev = trace[0]
        for self.step_no, s in enumerate(trace[1:], 1):
            self.online = set(s["online"])
            try:
                await self.step(prev, s)
                await self.compare(s)
                await self.leave()
            except Divergence as e:
                raise Divergence(f"step {self.step_no} {s['action']} {s['picks']}: {e}") from None
            prev = s
        await self.delivered_once(prev)

    async def delivered_once(self, last: dict) -> None:
        """At the end, every online agent claims what is left (a1 comes online first when none
        is: a session that ended claims nothing): each still owed its messages got them
        [ownersGetIt], and every message of a workspace that still exists reached someone
        [noStuck] (an unowned one exactly one: each claim checked it)."""
        online = list(last["online"])
        if not online:
            await self.agents["a1"].online(self.daemon.url)
            await self.until_online({"a1"})
            online = ["a1"]
            self.online = {"a1"}
        for name in online:
            await self.claim(self.agents[name])
        for name, w in self.wid.items():
            if last["status"][name] not in ("live", "archived"):
                continue
            for a in self.agents.values():
                owed = self.owed.get((a.name, w), set())
                got = set(self.delivered.get((a.name, w), []))
                check(owed <= got, f"{a.name} never got {sorted(owed - got)} of {name}")
            got = {t for a in self.agents.values() for t in self.delivered.get((a.name, w), [])}
            sent = set(self.messages.get(w, []))
            check(got == sent, f"of {name}'s messages {sorted(sent)} agents got {sorted(got)}")

    async def step(self, prev: dict, s: dict) -> None:
        act, k = s["action"], s["picks"]
        a = self.agents.get(k.get("a", ""))
        t = self.tabs.get(k.get("t", ""))
        if act == "agentBeginCreate":
            await self.begin_create(a, s["inflight"][a.name], k.get("x", ""))
        elif act == "agentCommit":
            await self.commit(a, prev, s)
        elif act in (
            "agentBeginClose",
            "agentBeginAnnotate",
            "agentBeginPromote",
            "agentBeginCite",
        ):
            pass  # these calls run at their commit step (nothing of theirs is slow)
        elif act == "agentSwitch":
            ok, got = await a.call("workspace_switch", {"id": self.real(k["w"])})
            check(ok, f"workspace_switch refused: {got}")
        elif act == "agentCreateWs":
            ok, got = await a.call("workspace_create", {"title": f"spec {k['w']}"})
            check(ok, f"workspace_create refused: {got}")
            self.wid[k["w"]] = got["workspace"]["id"]
        elif act == "ack":
            await self.claim(a)
        elif act == "deliver":
            pass  # the hook claim delivers and acks at once: replayed at `ack`
        elif act == "userNavigate":
            await t.navigate(self.http, self.real(k["w"]))
        elif act == "userOpenLink":
            pid = self.pid[str(k["p"])]
            r = await self.http.get(f"/api/objects/{pid}")
            check(r.status_code == 200, f"link {pid}: {r.status_code} {r.text}")
            w = r.json()["workspace_id"]
            check(w == self.real(s["panels"][str(k["p"])]["ws"]), f"link {pid} opens {w}")
            await t.navigate(self.http, w)
        elif act == "userClose":
            pid = self.pid[str(k["p"])]
            r = await self.http.post(f"/api/w/{t.viewed}/panels/{pid}/close", json={})
            check(r.status_code == 200, f"close {pid}: {r.status_code} {r.text}")
        elif act == "userMessage":
            self.n += 1
            text = f"conformance message {self.n}"
            bound = await self.recipients(t.viewed)
            r = await self.http.post(f"/api/w/{t.viewed}/threads", json={"text": text})
            check(r.status_code == 200, f"message: {r.status_code} {r.text}")
            self.messages.setdefault(t.viewed, []).append(text)
            for name in bound:
                self.owed.setdefault((name, t.viewed), set()).add(text)
            if not bound:
                self.unowned.setdefault(t.viewed, set()).add(text)
        elif act == "closeWs":
            r = await self.http.post(f"/api/workspaces/{self.real(k['w'])}/close", json={})
            check(r.status_code == 200, f"close {k['w']}: {r.status_code} {r.text}")
            self.closed_head[self.real(k["w"])] = (await self.snapshot(self.real(k["w"])))["seq"]
        elif act == "reopenWs":
            r = await self.http.post(f"/api/workspaces/{self.real(k['w'])}/reopen", json={})
            check(r.status_code == 200, f"reopen {k['w']}: {r.status_code} {r.text}")
            self.closed_head.pop(self.real(k["w"]), None)
        elif act == "deleteStart":
            await self.delete(self.real(k["w"]))
        elif act == "reconnect":
            await t.close()
            await t.connect(self.daemon.url)
            if t.viewed is not None:
                await t.fetch(self.http)
                await t.subscribe()
        elif act == "crash":
            await self.crash()
        elif act == "connect":
            await a.online(self.daemon.url)
            await self.until_online(set(s["online"]))
        elif act == "disconnect":
            await a.offline()
            await self.until_online(set(s["online"]))
        else:
            raise Divergence(f"no replay for {act}")

    async def delete(self, wid: str) -> None:
        url = f"/api/workspaces/{wid}/delete"
        first = await self.http.post(url, json={})
        check(
            first.status_code != 200 and f"confirm='{wid}'" in first.text,
            f"delete {wid} without confirm: {first.status_code} {first.text}",
        )
        r = await self.http.post(url, json={"confirm": wid})
        check(r.status_code == 200, f"delete {wid}: {r.status_code} {r.text}")
        self.closed_head.pop(wid, None)

    async def begin_create(self, a: Agent, call: dict, explicit: str) -> None:
        """`query` with the spec's explicit `workspace` (x), held at the source until commit."""
        self.n += 1  # a new expression each time: never answered from the series cache
        args = {"expr": f'up{{agent="{a.name}",n="{self.n}"}}', "start": "now-30m", "step": "60s"}
        if explicit:
            check(self.real(explicit) == self.real(call["scope"]), "explicit is the scope")
            args["workspace"] = self.real(explicit)
        self.source.hold(a.name)
        a.task = asyncio.create_task(a.call("query", args))
        # the call is in flight once the source has it (its scope is taken by then)
        arrived = self.source.arrived[a.name]
        deadline = time.monotonic() + 10
        while not arrived.is_set():
            if a.task.done():
                ok, got = a.task.result()
                raise Divergence(f"query finished before the source answered: {ok} {got}")
            check(time.monotonic() < deadline, "query never reached the source")
            await asyncio.sleep(0.01)

    async def commit(self, a: Agent, prev: dict, s: dict) -> None:
        call = prev["inflight"][a.name]
        kind = call["kind"]
        grew = len(s["panels"]) > len(prev["panels"])
        logged = s["logs"] != prev["logs"]
        if kind == "create":
            task, a.task = a.task, None
            self.source.release(a.name)
            check(task is not None, "commit without a call in flight")
            ok, got = await task
            if self.bounded(prev, call["scope"]):
                return  # refused by the model's bounds only: no panel either way
            if not grew:
                check(not ok, f"query committed where the spec refuses it: {got}")
                return

            check(ok, f"query refused: {got}")
            check(
                got["workspace_id"] == self.real(call["scope"]),
                f"query answered in {got['workspace_id']}, its call began in {call['scope']}",
            )
            ok, out = await self.show(a, got, call["scope"])
            check(ok, f"show refused: {out}")
            new = str(prev["nextP"])
            self.pid[new] = out["panel"] if isinstance(out.get("panel"), str) else out["id"]
            check(
                out.get("workspace_id") == self.real(call["scope"]),
                f"panel answered in {out.get('workspace_id')}, scope {call['scope']} "
                f"({self.real(call['scope'])}): {out}",
            )
        elif kind == "close":
            pid = self.pid[str(call["target"])]
            await a.call("panel_close", {"panel": pid})  # the state comparison judges it
        elif kind == "annotate":
            pid = self.pid[str(call["target"])]
            w = self.real(call["scope"])
            # refsLocal: the same panel from another live workspace is refused
            for other, st in prev["status"].items():
                if st == "live" and other != call["scope"] and other in self.wid:
                    ok, got = await a.call(
                        "annotate",
                        {
                            "workspace": self.wid[other],
                            "panel": pid,
                            "kind": "note",
                            "label": "foreign",
                        },
                    )
                    check(not ok, f"annotate in {other} of {call['scope']}'s panel: {got}")
                    break
            if self.bounded(prev, call["scope"], new_panel=False):
                return
            ok, got = await a.call(
                "annotate",
                {
                    "workspace": w,
                    "panel": pid,
                    "kind": "note",
                    "label": f"spec step {self.step_no}",
                },
            )
            check(ok == logged, f"annotate ok={ok}, spec logged={logged}: {got}")
        elif kind == "cite":
            # not replayed: a finding needs evidence of its own the model does not have; the
            # citation rules are tn-app's tests (tests/findings.rs). Its log entry changes no
            # state the replay compares.
            pass
        elif kind == "promote":
            src = self.pid[str(call["target"])]
            w = self.real(call["scope"])
            if self.bounded(prev, call["scope"]):
                return
            ok, got = await a.call("workspace_promote", {"panel": src, "workspace": w})
            if grew:
                check(ok, f"promote refused: {got}")
                copy = got["panel"]["id"] if isinstance(got.get("panel"), dict) else got["panel"]
                check((src, w) not in self.copies, f"promoted {src} into {w} twice")
                self.copies[(src, w)] = copy
                self.pid[str(prev["nextP"])] = copy
            elif ok:
                copy = got["panel"]["id"] if isinstance(got.get("panel"), dict) else got["panel"]
                check(self.copies.get((src, w)) == copy, f"promote made another copy {copy}")

    async def show(self, a: Agent, dataset_answer: dict, scope: str) -> tuple[bool, Any]:
        args = {"dataset": dataset_answer["dataset"], "question": "conformance"}
        if scope == "charts":
            args["target"] = "charts"
        else:
            args["workspace"] = self.real(scope)
        return await a.call("show", args)

    @staticmethod
    def bounded(prev: dict, scope: str, new_panel: bool = True) -> bool:
        """The spec refused only for its own bounds (panel ids, log length), not a rule."""
        return (new_panel and prev["nextP"] > MAXP) or len(prev["logs"][scope]) >= MAXLOG

    # the comparison

    async def compare(self, s: dict) -> None:
        got = await self.sessions()
        check(got == set(s["online"]), f"online {sorted(got)}, spec {sorted(s['online'])}")
        heads: dict[str, int] = {}
        listed = (await self.http.get("/api/workspaces", params={"closed": "1"})).json()[
            "workspaces"
        ]
        real = {w["id"]: w for w in listed}
        for name, st in s["status"].items():
            if name not in self.wid:
                check(st == "none", f"{name} is {st} in the spec, never created here")
                continue
            w = self.wid[name]
            if st in ("deleting", "gone"):
                check(w not in real, f"{name} ({w}) is deleted in the spec, listed here")
                check(await self.snapshot(w) is None, f"{name} ({w}) deleted, still has a snapshot")
                continue
            check(w in real, f"{name} ({w}) is {st} in the spec, not listed")
            check(
                real[w].get("closed", False) == (st == "archived"),
                f"{name} ({w}) closed={real[w].get('closed')}, spec {st}",
            )
            snap = await self.snapshot(w)
            check(snap is not None, f"{name} ({w}) has no snapshot")
            heads[w] = snap["seq"]
            if w in self.closed_head:
                check(
                    snap["seq"] == self.closed_head[w],
                    f"closed {name} ({w}) log grew {self.closed_head[w]} -> {snap['seq']}",
                )
            open_ids = {p["id"] for p in snap["panels"]}
            closed_ids = {p["id"] for p in snap.get("closed_panels", [])}
            want_open = {
                self.pid[p] for p, x in s["panels"].items() if x["ws"] == name and not x["closed"]
            }
            want_closed = {
                self.pid[p] for p, x in s["panels"].items() if x["ws"] == name and x["closed"]
            }
            check(
                open_ids == want_open,
                f"{name} open panels {sorted(open_ids)}, spec {sorted(want_open)}",
            )
            check(
                closed_ids == want_closed,
                f"{name} closed panels {sorted(closed_ids)}, spec {sorted(want_closed)}",
            )
        for p, x in s["panels"].items():
            if s["status"][x["ws"]] in ("deleting", "gone"):
                r = await self.http.get(f"/api/objects/{self.pid[p]}")
                check(r.status_code == 404, f"panel {p} of deleted {x['ws']}: {r.status_code}")
        for a in self.agents.values():
            bound = s["binding"][a.name]
            if s["status"].get(bound) in ("live", "archived"):
                ok, got = await a.call("workspace_get", {})
                check(
                    ok and got["workspace"]["id"] == self.real(bound),
                    f"{a.name} bound to {got['workspace']['id'] if ok else got}, spec {bound}",
                )
        # who each workspace's messages go to: the online agents bound there (an agent whose spec
        # binding is a deleted workspace is bound elsewhere by the daemon: not checked)
        for name, st in s["status"].items():
            if st not in ("live", "archived"):
                continue
            want = {a for a in s["online"] if s["binding"][a] == name}
            loose = {
                a
                for a in s["online"]
                if s["status"].get(s["binding"][a]) not in ("live", "archived")
            }
            got = await self.recipients(self.real(name), daemon=True)
            check(
                want <= got <= want | loose,
                f"{name}'s messages go to {sorted(got)}, spec {sorted(want)} (online, bound there)",
            )
        for t in self.tabs.values():
            await t.drain(self.http, heads.get(t.viewed) if t.viewed else None)
            if t.viewed in heads and t.connected and t.subscribed == t.viewed:
                spec_open = {
                    self.pid[p]
                    for p, x in s["panels"].items()
                    if self.wid.get(x["ws"]) == t.viewed and not x["closed"]
                }
                check(
                    t.board == spec_open,
                    f"{t.name} shows {sorted(t.board)} of "
                    f"{self.spec_of(t.viewed)}, spec {sorted(spec_open)}",
                )
                check(
                    t.applied == heads[t.viewed],
                    f"{t.name} applied {t.applied}, head {heads[t.viewed]}",
                )
            spec_viewed = s["viewed"][t.name]
            if s["status"].get(spec_viewed) in ("live", "archived"):
                check(
                    t.viewed == self.real(spec_viewed),
                    f"{t.name} views {t.viewed}, spec {spec_viewed}",
                )
            elif t.viewed is not None:
                check(
                    t.viewed in heads or not (t.connected and t.asked == t.viewed),
                    f"{t.name} still views deleted {t.viewed} (subscribed {t.subscribed}, gone {t.gone})",
                )


@asynccontextmanager
async def replaying(data_dir: Path):
    r = Replay(data_dir)
    try:
        await r.start()
        yield r
    finally:
        await r.close()


async def replay(trace: list[dict], data_dir: Path) -> None:
    async with replaying(data_dir) as r:
        await r.run(trace)
