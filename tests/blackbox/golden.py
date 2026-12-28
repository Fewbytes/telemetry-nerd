"""Golden corpus (69ix.22): record a scripted MCP + HTTP + websocket session against a daemon,
normalise it, store it under tests/golden/corpus, and compare any daemon's replay against it.

Determinism: the fixture source and the daemon run with a frozen wall clock (TN_TEST_NOW_MS, see
`model.time.now_ms`), fresh data dirs, and the fixture's seeded synthetic series, so ids
(minted from the frozen clock and TN_ID_SEED), timestamps and values are the same run to run. What still varies (the daemon's and
the source's URLs, the data dir, durations, pids, session ids) is normalised away here; float
noise is rounded on record and compared with tolerances (`tolerances.json`).
"""

from __future__ import annotations

import asyncio
import fnmatch
import functools
import hashlib
import json
import math
import re
import tempfile
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import httpx

from tests.blackbox.harness import Daemon, fixture_source, import_series, start_daemon

GOLDEN = Path(__file__).resolve().parents[1] / "golden"
CORPUS = GOLDEN / "corpus"
TOLERANCES = GOLDEN / "tolerances.json"

#: 2026-01-05T00:00:00Z, a whole hour: the fixture's anchor and the daemon's "now"
FROZEN_NOW_MS = 1_767_571_200_000
SIG_DIGITS = 12
DEFAULT_REL = 1e-9
DEFAULT_ABS = 1e-12

#: keys whose values are wall-clock or process facts, not behaviour
VOLATILE_KEYS = {
    "duration_ms",
    "elapsed_ms",
    "took_ms",
    "latency_ms",
    "wall_ms",
    "runtime_ms",
    "duration_s",
    "elapsed_s",
    "pid",
    "session_id",
    "mcp_session_id",
    "connection",
    "uptime_s",
    "started_at_monotonic",
}
_UUID = re.compile(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b")
_PORT_URL = re.compile(r"http://127\.0\.0\.1:\d+")


# --------------------------------------------------------------------------- normalisation


@dataclass
class Context:
    daemon_url: str
    source_url: str | None
    data_dir: str | None

    def text(self, s: str) -> str:
        if self.data_dir:
            s = s.replace(self.data_dir, "<data_dir>")
        s = s.replace(self.daemon_url, "<daemon>")
        if self.source_url:
            s = s.replace(self.source_url, "<source>")
        s = _PORT_URL.sub("<url>", s)
        s = re.sub(r"/tmp/[^\s\"']*", "<tmp>", s)
        return _UUID.sub("<uuid>", s)


def _round(x: float) -> float | str:
    if math.isnan(x):
        return "NaN"
    if math.isinf(x):
        return "+Inf" if x > 0 else "-Inf"
    if x == 0:
        return 0.0
    return float(f"{x:.{SIG_DIGITS}g}")


def normalize(obj: Any, ctx: Context) -> Any:
    if isinstance(obj, dict):
        return {
            k: ("<volatile>" if k in VOLATILE_KEYS and v is not None else normalize(v, ctx))
            for k, v in obj.items()
        }
    if isinstance(obj, list):
        return [normalize(v, ctx) for v in obj]
    if isinstance(obj, bool) or obj is None or isinstance(obj, int):
        return obj
    if isinstance(obj, float):
        return _round(obj)
    if isinstance(obj, str):
        out = ctx.text(obj)
        # JSON embedded in a string (tool texts, event payloads): normalise structurally
        if out[:1] in "{[" and out[-1:] in "}]":
            try:
                return {"$json": normalize(json.loads(out), ctx)}
            except ValueError:
                pass
        return out
    return obj


# --------------------------------------------------------------------------- comparison


@dataclass
class Tolerance:
    step: str
    path: str
    rel: float = DEFAULT_REL
    abs: float = DEFAULT_ABS
    ignore: bool = False
    #: path "$" only: daemon ids (d_…, p_…, pg_…) compare up to a consistent renaming within the
    #: step, numbered by first appearance. For steps whose fetches run concurrently, so which
    #: role's dataset gets the earlier id depends on which response lands first.
    canonical_ids: bool = False
    why: str = ""


_DAEMON_ID = re.compile(r"\b(pg|d|p)_[0-9a-hjkmnp-tv-z]{16}\b")


def canonical_ids(obj: Any) -> Any:
    """`obj` with every daemon id renamed `<d#1>`, `<p#2>`, ... by first appearance (dict keys
    in sorted order, lists in order)."""
    seen: dict[str, str] = {}
    counts: dict[str, int] = {}

    def sub(m: re.Match) -> str:
        key = m.group(0)
        if key not in seen:
            counts[m.group(1)] = counts.get(m.group(1), 0) + 1
            seen[key] = f"<{m.group(1)}#{counts[m.group(1)]}>"
        return seen[key]

    def walk(v: Any) -> Any:
        if isinstance(v, dict):
            return {_DAEMON_ID.sub(sub, k): walk(v[k]) for k in sorted(v)}
        if isinstance(v, list):
            return [walk(x) for x in v]
        if isinstance(v, str):
            return _DAEMON_ID.sub(sub, v)
        return v

    return walk(obj)


def load_tolerances() -> list[Tolerance]:
    if not TOLERANCES.exists():
        return []
    rules = [Tolerance(**t) for t in json.loads(TOLERANCES.read_text())["tolerances"]]
    unexplained = [f"{t.step} {t.path}" for t in rules if not t.why.strip()]
    if unexplained:
        raise ValueError(f"tolerances.json: every rule needs a why: {unexplained}")
    return rules


@functools.cache
def _path_glob(pattern: str) -> re.Pattern[str]:
    """`pattern` as a regex where only `*` is special (any run of characters, dots and brackets
    included): JSON paths carry literal brackets (`$.content[0]`), which fnmatch would read as a
    character class, so `$.content[0].series[*].mean` matches every series' mean of item 0."""
    return re.compile(".*".join(re.escape(part) for part in pattern.split("*")) + r"\Z", re.DOTALL)


def path_matches(path: str, pattern: str) -> bool:
    return _path_glob(pattern).match(path) is not None


def _tol(step: str, path: str, tols: list[Tolerance]) -> Tolerance | None:
    for t in tols:
        if fnmatch.fnmatchcase(step, t.step) and path_matches(path, t.path):
            return t
    return None


def diff(step: str, want: Any, got: Any, tols: list[Tolerance], path: str = "$") -> list[str]:
    t = _tol(step, path, tols)
    if t is not None and t.ignore:
        return []
    if path == "$" and t is not None and t.canonical_ids:
        want, got = canonical_ids(want), canonical_ids(got)
        t = None
    if isinstance(want, dict) and isinstance(got, dict):
        out: list[str] = []
        for k in sorted(set(want) | set(got)):
            sub = f"{path}.{k}"
            if k not in got:
                if not (_t := _tol(step, sub, tols)) or not _t.ignore:
                    out.append(f"{sub}: missing (want {_short(want[k])})")
            elif k not in want:
                if not (_t := _tol(step, sub, tols)) or not _t.ignore:
                    out.append(f"{sub}: unexpected {_short(got[k])}")
            else:
                out += diff(step, want[k], got[k], tols, sub)
        return out
    if isinstance(want, list) and isinstance(got, list):
        if len(want) != len(got):
            return [f"{path}: length {len(got)} != {len(want)}"] + [
                d
                for i, (a, b) in enumerate(zip(want, got, strict=False))
                for d in diff(step, a, b, tols, f"{path}[{i}]")
            ][:20]
        return [
            d
            for i, (a, b) in enumerate(zip(want, got, strict=True))
            for d in diff(step, a, b, tols, f"{path}[{i}]")
        ]
    num = (int, float)
    if (
        isinstance(want, num)
        and isinstance(got, num)
        and not isinstance(want, bool)
        and not isinstance(got, bool)
        and (isinstance(want, float) or isinstance(got, float))
    ):
        rel = t.rel if t else DEFAULT_REL
        ab = t.abs if t else DEFAULT_ABS
        if math.isclose(want, got, rel_tol=rel, abs_tol=ab):
            return []
        return [f"{path}: {got!r} != {want!r} (rel {rel:g}, abs {ab:g})"]
    if want != got or type(want) is not type(got):
        return [f"{path}: {_short(got)} != {_short(want)}"]
    return []


def _short(v: Any) -> str:
    s = json.dumps(v, sort_keys=True, default=str)
    return s if len(s) <= 160 else s[:157] + "..."


# --------------------------------------------------------------------------- the session


@dataclass
class Step:
    id: str
    kind: str  # mcp | http | ws | tools_list
    request: dict[str, Any]
    response: Any


@dataclass
class Session:
    """What the corpus script talks to. Every call records one normalised step."""

    daemon: Daemon
    source_url: str
    ctx: Context
    client: Any  # mcp.Client
    http: httpx.AsyncClient
    steps: list[Step] = field(default_factory=list)
    tools_called: set[str] = field(default_factory=set)
    routes_called: set[str] = field(default_factory=set)
    _ids: set[str] = field(default_factory=set)
    raw: dict[str, Any] = field(default_factory=dict)
    #: the workspace the session's UI tab shows (its URL's `#/w/<wid>`): workspace-scoped HTTP
    #: routes go to `/api/w/<view>/...`. It moves as a tab does: to what the UI created or
    #: promoted into, to what the agent created or switched to (the tab follows the agent's
    #: link), or when the script sets it.
    view: str = ""

    def scoped(self, path: str, route: str) -> tuple[str, str]:
        """`path` and `route` of a workspace-scoped route under `/api/w/<view>/` (the global
        ones, and paths already under `/api/w/`, unchanged)."""
        if not path.startswith("/api/") or path.startswith("/api/w/"):
            return path, route
        rest, rrest = path[len("/api/") :], route[len("/api/") :]
        first = rest.split("?", 1)[0].split("/", 1)[0]
        if first in ("health", "workspaces", "objects", "sources", "channel"):
            return path, route
        if first in ("catalog", "proposals") and not rest.endswith(
            ("/decide", "/claims", "/families")
        ):
            return path, route
        if rest == "workspace":
            rest = rrest = "snapshot"
        elif rest.startswith("workspace/"):
            rest, rrest = rest[len("workspace/") :], rrest[len("workspace/") :]
        return f"/api/w/{self.view}/{rest}", f"/api/w/{{wid}}/{rrest}"

    def _follow(self, answer: Any) -> None:
        ws = answer.get("workspace") if isinstance(answer, dict) else None
        if isinstance(ws, dict) and isinstance(ws.get("id"), str):
            self.view = ws["id"]

    def _id(self, want: str) -> str:
        sid, n = want, 1
        while sid in self._ids:
            n += 1
            sid = f"{want}-{n}"
        self._ids.add(sid)
        return sid

    def _record(self, sid: str, kind: str, request: dict, response: Any) -> None:
        self.steps.append(
            Step(sid, kind, normalize(request, self.ctx), normalize(response, self.ctx))
        )

    async def tool(self, name: str, args: dict[str, Any] | None = None, *, id: str = "") -> Any:
        """Call an MCP tool; returns the parsed JSON text (or the text), recorded."""
        args = args or {}
        self.tools_called.add(name)
        sid = self._id(id or name)
        result = await self.client.call_tool(name, args)
        content = []
        parsed: Any = None
        for block in result.content:
            text = getattr(block, "text", None)
            if text is None:
                content.append({"type": block.type})
                continue
            try:
                value: Any = json.loads(text)
            except ValueError:
                value = text
            content.append(value)
            if parsed is None:
                parsed = value
        if name in ("workspace_create", "workspace_switch") and not result.is_error:
            self._follow(parsed)
        response = {"is_error": bool(result.is_error), "content": content}
        structured = getattr(result, "structured_content", None)
        # FastMCP mirrors a str-returning tool's text as {"result": text}: drop the echo
        echo = (
            isinstance(structured, dict)
            and list(structured) == ["result"]
            and any(getattr(b, "text", None) == structured["result"] for b in result.content)
        )
        if structured is not None and not echo:
            response["structured"] = structured
        self._record(sid, "mcp", {"tool": name, "arguments": args}, response)
        self.raw[sid] = parsed
        return parsed

    async def http_call(
        self,
        method: str,
        path: str,
        route: str,
        *,
        json_body: Any = None,
        params: dict | None = None,
        id: str = "",
        headers: dict | None = None,
        content: bytes | None = None,
    ) -> Any:
        """One HTTP request; `route` is its route template (coverage). Returns parsed JSON."""
        path, route = self.scoped(path, route)
        self.routes_called.add(f"{method} {route}")
        sid = self._id(id or f"http {method} {route}")
        r = await self.http.request(
            method, path, json=json_body, params=params, headers=headers, content=content
        )
        ctype = r.headers.get("content-type", "").split(";")[0]
        body: Any
        if ctype == "application/json":
            body = r.json()
        elif ctype.startswith("text/") or ctype in ("application/javascript", ""):
            body = r.text
        else:
            body = {"sha256": hashlib.sha256(r.content).hexdigest(), "bytes": len(r.content)}
        req = {"method": method, "path": path}
        if json_body is not None:
            req["json"] = json_body
        if params:
            req["params"] = params
        self._record(
            sid, "http", req, {"status": r.status_code, "content_type": ctype, "body": body}
        )
        self.raw[sid] = body
        if (
            method == "POST"
            and r.status_code == 200
            and (route == "/api/workspaces" or route.endswith("/promote"))
        ):
            self._follow(body)
        return body

    async def get(self, path: str, route: str | None = None, **kw) -> Any:
        return await self.http_call("GET", path, route or path, **kw)

    async def post(self, path: str, route: str | None = None, body: Any = None, **kw) -> Any:
        return await self.http_call("POST", path, route or path, json_body=body, **kw)

    async def ws(
        self,
        path: str,
        route: str,
        send: list[dict] | None = None,
        *,
        until: Callable,
        id: str = "",
        max_frames: int = 200,
        timeout_s: float = 5.0,
    ) -> list[Any]:
        """Open a websocket, send `send`, read frames until `until(frame)` (inclusive)."""
        import websockets

        self.routes_called.add(f"WS {route}")
        sid = self._id(id or f"ws {route}")
        url = self.daemon.url.replace("http://", "ws://") + path
        frames: list[Any] = []
        async with websockets.connect(url) as sock:
            for frame in send or []:
                await sock.send(json.dumps(frame))
            for _ in range(max_frames):
                try:
                    raw = await asyncio.wait_for(sock.recv(), timeout=timeout_s)
                except TimeoutError:
                    frames.append({"$timeout": timeout_s})
                    break
                frame = json.loads(raw)
                frames.append(frame)
                if until(frame):
                    break
        self._record(sid, "ws", {"path": path, "send": send or []}, frames)
        return frames

    async def tools_list(self) -> list[dict]:
        tools = (await self.client.list_tools()).tools
        out = [
            {
                "name": t.name,
                "description": t.description,
                "input_schema": t.input_schema,
                **(
                    {"annotations": t.annotations.model_dump(exclude_none=True)}
                    if t.annotations
                    else {}
                ),
            }
            for t in tools
        ]
        return out

    def import_series(self, text: str) -> None:
        import_series(self.source_url, text)


Script = Callable[[Session], Awaitable[None]]


async def run_session(daemon: Daemon, source_url: str, script: Script) -> Session:
    from mcp import Client

    ctx = Context(daemon.url, source_url, str(daemon.data_dir) if daemon.data_dir else None)
    async with (
        httpx.AsyncClient(base_url=daemon.url, timeout=120) as http,
        Client(daemon.mcp_url, read_timeout_seconds=300) as client,
    ):
        session = Session(daemon, source_url, ctx, client, http)
        # a fresh data dir has one investigation: the tab opens it
        listed = (await http.get("/api/workspaces")).json()["workspaces"]
        session.view = next(w["id"] for w in listed if w["kind"] == "investigation")
        session.raw["tools_list"] = await session.tools_list()
        await script(session)
        return session


#: seeds the daemon's id generator: with the frozen clock, every run mints the same ids
ID_SEED = 69


def missing(prefix: str) -> str:
    """A well-formed id of `prefix`'s kind that names nothing (`p_zzzzzzzzzzzzzzzz`)."""
    return f"{prefix}_{'z' * 16}"


def env_frozen() -> dict[str, str]:
    return {"TN_TEST_NOW_MS": str(FROZEN_NOW_MS), "TN_ID_SEED": str(ID_SEED)}


#: a corpus session: the script and the daemon environment it runs under (TN_COMPUTE=off, ...)
SessionSpec = tuple[Script, dict[str, str]]


def run(
    script: Script,
    spec: str | None,
    env: dict[str, str] | None = None,
    workdir: Path | None = None,
) -> Session:
    """Start a fresh fixture source and daemon (`spec`: TN_TEST_DAEMON form), run `script`."""
    if spec is None or spec.startswith(("http://", "https://")):
        raise SystemExit(
            "golden: the corpus needs a daemon process it starts itself, on its own fixture source "
            "and with its clock frozen (TN_TEST_NOW_MS): pass the binary or a command, not a URL"
        )
    with tempfile.TemporaryDirectory(prefix="tn-golden-") as tmp:
        root = Path(workdir or tmp)
        frozen = env_frozen()
        with (
            fixture_source(root / "fixture", env=frozen) as source_url,
            start_daemon(
                root / "data", source_url, env={**frozen, **(env or {})}, spec=spec
            ) as daemon,
        ):
            return asyncio.run(run_session(daemon, source_url, script))


def run_all(sessions: dict[str, SessionSpec], spec: str | None) -> dict[str, Session]:
    return {name: run(script, spec, env) for name, (script, env) in sessions.items()}


# --------------------------------------------------------------------------- corpus files


def _dump(obj: Any) -> str:
    return json.dumps(obj, indent=1, sort_keys=True, ensure_ascii=False) + "\n"


def _fname(sid: str) -> str:
    return re.sub(r"[^A-Za-z0-9_.-]+", "_", sid).strip("_") + ".json"


def write_corpus(
    sessions: dict[str, Session],
    envs: dict[str, dict[str, str]],
    all_tools: list[str],
    all_routes: list[str],
    corpus: Path = CORPUS,
) -> None:
    import shutil

    corpus.mkdir(parents=True, exist_ok=True)
    for name, session in sessions.items():
        d = corpus / name
        if d.exists():
            shutil.rmtree(d)
        d.mkdir()
        for step in session.steps:
            (d / _fname(step.id)).write_text(
                _dump(
                    {
                        "id": step.id,
                        "kind": step.kind,
                        "request": step.request,
                        "response": step.response,
                    }
                )
            )
    main = next(iter(sessions.values()))
    (corpus / "tools_list.json").write_text(_dump(normalize(main.raw["tools_list"], main.ctx)))
    (corpus / "index.json").write_text(
        _dump(
            {
                "frozen_now_ms": FROZEN_NOW_MS,
                "sessions": {
                    name: {"env": envs[name], "steps": [st.id for st in s.steps]}
                    for name, s in sessions.items()
                },
                "coverage": coverage(sessions.values(), all_tools, all_routes),
            }
        )
    )


def coverage(sessions, all_tools: list[str], all_routes: list[str]) -> dict:
    tools = set().union(*(s.tools_called for s in sessions))
    routes = set().union(*(s.routes_called for s in sessions))
    return {
        "tools": {
            "covered": len(set(all_tools) & tools),
            "total": len(all_tools),
            "missing": sorted(set(all_tools) - tools),
        },
        "routes": {
            "covered": len(set(all_routes) & routes),
            "total": len(all_routes),
            "missing": sorted(set(all_routes) - routes),
        },
    }


def compare_steps(name: str, want: list[Step], got: list[Step], tols) -> list[str]:
    out: list[str] = []
    by_id = {st.id: st for st in got}
    for w in want:
        q = f"{name}/{w.id}"
        if w.id not in by_id:
            out.append(f"{q}: step not run")
            continue
        g = by_id[w.id]
        out += [f"{q} request {d}" for d in diff(q, w.request, g.request, tols)]
        out += [f"{q} {d}" for d in diff(q, w.response, g.response, tols)]
    out += [f"{name}/{sid}: step not in corpus" for sid in by_id.keys() - {w.id for w in want}]
    return out


def load_steps(name: str) -> list[Step]:
    index = json.loads((CORPUS / "index.json").read_text())
    out = []
    for sid in index["sessions"][name]["steps"]:
        raw = json.loads((CORPUS / name / _fname(sid)).read_text())
        out.append(Step(raw["id"], raw["kind"], raw["request"], raw["response"]))
    return out


def compare(sessions: dict[str, Session]) -> list[str]:
    """Differences of `sessions` from the stored corpus (empty: identical within tolerance)."""
    index = json.loads((CORPUS / "index.json").read_text())
    tols = load_tolerances()
    out: list[str] = []
    for name in index["sessions"]:
        if name not in sessions:
            out.append(f"{name}: session not run")
            continue
        out += compare_steps(name, load_steps(name), sessions[name].steps, tols)
    main = next(iter(sessions.values()))
    want_tools = json.loads((CORPUS / "tools_list.json").read_text())
    got_tools = normalize(main.raw["tools_list"], main.ctx)
    out += [f"tools_list {d}" for d in diff("tools_list", want_tools, got_tools, tols)]
    return out
