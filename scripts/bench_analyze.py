"""Bench the analyze tool (69ix.53): a fresh fixture source and daemon, four datasets (a gauge,
a counter rate, a born counter and a ratio over it), N analyze calls with varied baseline windows
(mostly worker calls) and N repeats of the plain call (answer-memo hits). Prints median/p90 ms.

usage: uv run python scripts/bench_analyze.py DAEMON_BIN [N]
"""

from __future__ import annotations

import asyncio
import statistics
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import orjson

from tests.blackbox.harness import fixture_source, import_series, process_daemon

NOW_MS = 1_767_600_000_000


def counter_text(now_ms: int) -> str:
    lines = ["# TYPE tn_bench_http_requests_total counter"]
    for code, inc in (("200", 900), ("500", 7)):
        total = 0
        for i in range(6 * 60 * 4):
            ts = now_ms - 6 * 3_600_000 + i * 15_000
            total += inc
            lines.append(f'tn_bench_http_requests_total{{code="{code}"}} {total} {ts}')
    return "\n".join(lines) + "\n"


async def session(url: str, n: int) -> dict[str, list[float]]:
    from mcp import Client

    async with Client(f"{url}/mcp", read_timeout_seconds=300) as c:

        async def call(name: str, args: dict) -> dict:
            r = await c.call_tool(name, args)
            text = r.content[0].text
            if r.is_error:
                raise RuntimeError(f"{name} {args}: {text}")
            return orjson.loads(text)

        exprs = [
            ("tn_demo_latency_seconds", "now-2h", "now-1h"),
            ("rate(tn_demo_requests_total[5m])", "now-3h", "now-10m"),
            ('sum(rate(tn_bench_http_requests_total{code="500"}[5m]))', "now-3h", "now-10m"),
            (
                (
                    'sum(rate(tn_bench_http_requests_total{code="500"}[5m])) / '
                    "sum(rate(tn_bench_http_requests_total[5m]))"
                ),
                "now-3h",
                "now-10m",
            ),
        ]
        ds = []
        for e, s, en in exprs:
            out = await call("query", {"expr": e, "start": s, "end": en, "step": "1m"})
            ds.append(out["dataset"])
        # warm: one analyze each (fetches sibling/ratio/history, the profile)
        for d in ds:
            await call("analyze", {"dataset": d})
        res: dict[str, list[float]] = {"varied": [], "memo": []}
        for i in range(n):
            d = ds[i % len(ds)]
            args = {"dataset": d, "baseline_start": f"now-{170 - i}m", "baseline_end": "now-60m"}
            if d == ds[0]:
                args = {
                    "dataset": d,
                    "baseline_start": f"now-{119 - i % 20}m",
                    "baseline_end": "now-90m",
                }
            t = time.perf_counter()
            await call("analyze", args)
            res["varied"].append((time.perf_counter() - t) * 1000)
        for i in range(n):
            d = ds[i % len(ds)]
            t = time.perf_counter()
            await call("analyze", {"dataset": d})
            res["memo"].append((time.perf_counter() - t) * 1000)
        return res


def main() -> None:
    spec = sys.argv[1]
    n = int(sys.argv[2]) if len(sys.argv) > 2 else 20
    env = {"TN_TEST_NOW_MS": str(NOW_MS)}
    with tempfile.TemporaryDirectory(prefix="tn-bench-") as tmp:
        root = Path(tmp)
        with fixture_source(root / "fx", env=env) as src:
            import_series(src, counter_text(NOW_MS))
            with process_daemon(spec, root / "data", src, env=env) as d:
                res = asyncio.run(session(d.url, n))
    for k, v in res.items():
        v2 = sorted(v)
        p90 = v2[int(0.9 * (len(v2) - 1))]
        print(
            f"{k:7s} n={len(v)} median={statistics.median(v):6.1f} ms p90={p90:6.1f} ms min={v2[0]:6.1f}"
        )


if __name__ == "__main__":
    main()
