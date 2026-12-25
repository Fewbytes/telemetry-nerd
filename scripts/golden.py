"""Golden corpus (69ix.22): record the daemon binary's answers to the corpus script, or check a
daemon against them.

    uv run python scripts/golden.py check             # replay against $TN_TEST_DAEMON (else the
                                                      # release binary)
    uv run python scripts/golden.py check --daemon ./rust/target/release/telemetry-nerd
    uv run python scripts/golden.py record --out /tmp/corpus   # record into another directory
    uv run python scripts/golden.py record            # re-record tests/golden/corpus
    uv run python scripts/golden.py stability         # record twice in memory, diff the two
    uv run python scripts/golden.py check --session ui_layer --only 'plot_data-*'  # a subset

The corpus was recorded from the Python daemon (retired in 69ix.27.4); re-recording it from the
binary is a change to review like any other (`git diff tests/golden/corpus`). See
tests/golden/README.md.
"""

from __future__ import annotations

import argparse
import fnmatch
import os
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from tests.blackbox import golden, harness
from tests.golden.script import SESSIONS

RUST_ROUTES = ROOT / "rust" / "tn-api" / "src" / "lib.rs"


def daemon_routes() -> list[str]:
    """Every HTTP and websocket route the daemon serves, as `METHOD template`: tn-api's `ROUTES`
    table (the UI bundle's static files excluded: they are the e2e suite's)."""
    text = RUST_ROUTES.read_text()
    table = text[text.index("pub const ROUTES") :]
    table = table[: table.index("];")]
    out = [f"{m} {path}" for m, path in re.findall(r'\("([A-Z]+)",\s*"([^"]+)"\)', table)]
    return sorted(r for r in out if r.split(" ", 1)[1].startswith(("/api/", "/ws")))


def _tools(sessions: dict[str, golden.Session]) -> list[str]:
    return [t["name"] for t in next(iter(sessions.values())).raw["tools_list"]]


def _steps(sessions: dict[str, golden.Session]) -> int:
    return sum(len(s.steps) for s in sessions.values())


def record(spec: str, out: Path) -> int:
    sessions = golden.run_all(SESSIONS, spec)
    routes = daemon_routes()
    envs = {name: env for name, (_, env) in SESSIONS.items()}
    golden.write_corpus(sessions, envs, _tools(sessions), routes, out)
    print(f"recorded {_steps(sessions)} steps into {out}")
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


def _selected(sessions: list[str] | None) -> dict:
    if not sessions:
        return SESSIONS
    unknown = sorted(set(sessions) - set(SESSIONS))
    if unknown:
        raise SystemExit(f"golden: no session {', '.join(unknown)} (have {', '.join(SESSIONS)})")
    return {name: SESSIONS[name] for name in SESSIONS if name in sessions}


def _keep(diff: str, only: list[str] | None) -> bool:
    """A difference line is `<session>/<step> ...` or `tools_list ...`: kept when its step
    matches one of the `only` globs (fnmatch over `<step>` and over `<session>/<step>`)."""
    if not only:
        return True
    head = diff.split(" ", 1)[0].rstrip(":")
    step = head.split("/", 1)[-1]
    return any(fnmatch.fnmatch(step, g) or fnmatch.fnmatch(head, g) for g in only)


def check(spec: str, limit: int, sessions: list[str] | None = None, only=None) -> int:
    """Replay against `spec`. `sessions` narrows the sessions run (and compared); `only` the
    steps compared (fnmatch globs over step ids, or `tools_list`): a daemon that has ported a
    part of the tools checks that part, every other step is run but not compared."""
    chosen = _selected(sessions)
    ran = golden.run_all(chosen, spec)
    diffs = [
        d
        for d in golden.compare(ran)
        if _keep(d, only) and not (sessions and d.endswith(": session not run"))
    ]
    if only:
        steps = sum(
            1
            for name, sess in ran.items()
            for st in sess.steps
            if any(fnmatch.fnmatch(st.id, g) or fnmatch.fnmatch(f"{name}/{st.id}", g) for g in only)
        )
    else:
        steps = _steps(ran)
    return _report(diffs, steps, limit, "from the corpus")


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
        help="TN_TEST_DAEMON form: the binary's path or a command (default: "
        "rust/target/release/telemetry-nerd), or a URL (check only)",
    )
    p.add_argument(
        "--out",
        type=Path,
        default=golden.CORPUS,
        help="record into this directory (default: tests/golden/corpus)",
    )
    p.add_argument("--limit", type=int, default=200, help="differences printed")
    p.add_argument(
        "--session",
        action="append",
        help="check only this session (repeatable; default: every session)",
    )
    p.add_argument(
        "--only",
        action="append",
        help="compare only steps whose id matches this glob (repeatable; e.g. 'plot_data-*', "
        "'ui_layer/panel-data-*', 'tools_list')",
    )
    args = p.parse_args(argv)
    spec = args.daemon or os.environ.get(harness.ENV) or harness.daemon_spec()
    if why := harness.binary_missing(spec):
        print(f"golden: {why}", file=sys.stderr)
        return 2
    if args.command == "record":
        return record(spec, args.out)
    if args.command == "check":
        return check(spec, args.limit, args.session, args.only)
    return stability(spec, args.limit)


if __name__ == "__main__":
    raise SystemExit(main())
