"""Golden corpus (69ix.22): record the Python daemon's answers to the corpus script, or check a
daemon against them.

    uv run python scripts/golden.py record            # re-record tests/golden/corpus (python)
    uv run python scripts/golden.py check             # replay against $TN_TEST_DAEMON (else python)
    uv run python scripts/golden.py check --daemon ./rust/target/release/tn
    uv run python scripts/golden.py stability         # record twice in memory, diff the two

See tests/golden/README.md.
"""

from __future__ import annotations

import argparse
import os
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from tests.blackbox import golden, harness
from tests.golden.script import SESSIONS


def python_routes() -> list[str]:
    """Every HTTP and websocket route of the Python app, as `METHOD template` (static mount
    excluded: the UI bundle is the e2e suite's)."""
    from starlette.routing import Route, WebSocketRoute

    from telemetry_nerd.api.app import create_app
    from tests.unit.fakes import make_service

    with tempfile.TemporaryDirectory() as tmp:
        app = create_app(make_service(Path(tmp)), None)
    out = []
    for r in app.routes:
        if isinstance(r, WebSocketRoute):
            out.append(f"WS {r.path}")
        elif isinstance(r, Route) and r.path.startswith("/api/"):
            out += [f"{m} {r.path}" for m in sorted((r.methods or set()) - {"HEAD"})]
    return sorted(out)


def _tools(sessions: dict[str, golden.Session]) -> list[str]:
    return [t["name"] for t in next(iter(sessions.values())).raw["tools_list"]]


def _steps(sessions: dict[str, golden.Session]) -> int:
    return sum(len(s.steps) for s in sessions.values())


def record(spec: str) -> int:
    sessions = golden.run_all(SESSIONS, spec)
    routes = python_routes()
    envs = {name: env for name, (_, env) in SESSIONS.items()}
    golden.write_corpus(sessions, envs, _tools(sessions), routes)
    print(f"recorded {_steps(sessions)} steps into {golden.CORPUS.relative_to(ROOT)}")
    _print_coverage(golden.coverage(sessions.values(), _tools(sessions), routes))
    return 0


def _print_coverage(cov: dict) -> None:
    for what in ("tools", "routes"):
        c = cov[what]
        print(
            f"  {what}: {c['covered']}/{c['total']} covered"
            + (f"; missing: {', '.join(c['missing'])}" if c["missing"] else "")
        )


def _report(diffs: list[str], steps: int, limit: int, what: str) -> int:
    for d in diffs[:limit]:
        print(d)
    if len(diffs) > limit:
        print(f"... {len(diffs) - limit} more")
    print(f"{steps} steps, {len(diffs)} differences {what}")
    return 1 if diffs else 0


def check(spec: str, limit: int) -> int:
    sessions = golden.run_all(SESSIONS, spec)
    return _report(golden.compare(sessions), _steps(sessions), limit, "from the corpus")


def stability(spec: str, limit: int) -> int:
    a = golden.run_all(SESSIONS, spec)
    b = golden.run_all(SESSIONS, spec)
    tols = golden.load_tolerances()
    diffs: list[str] = []
    for name in a:
        diffs += golden.compare_steps(name, a[name].steps, b[name].steps, tols)
    return _report(diffs, _steps(a), limit, "between two recordings")


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("command", choices=["record", "check", "stability"])
    p.add_argument(
        "--daemon",
        default=None,
        help="TN_TEST_DAEMON form: python (default), a command, or a URL (check only)",
    )
    p.add_argument("--limit", type=int, default=200, help="differences printed")
    args = p.parse_args(argv)
    spec = args.daemon or os.environ.get(harness.ENV) or "python"
    if args.command == "record":
        if spec != "python":
            print("golden: record from the Python daemon only (--daemon python)", file=sys.stderr)
            return 2
        return record(spec)
    if args.command == "check":
        return check(spec, args.limit)
    return stability(spec, args.limit)


if __name__ == "__main__":
    raise SystemExit(main())
