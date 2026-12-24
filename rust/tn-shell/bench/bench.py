"""Shell vs Python front: startup to first tools/list, per-request overhead, RSS (69ix.9).

    uv run python rust/tn-shell/bench/bench.py --shell rust/tn-shell/target/release/tn-shell

Starts the e2e fixture source, then `tn-shell serve` (which runs `telemetry-nerd serve` as its
child on a private port, so "python" below is the very same daemon, reached directly). Prints
one JSON object. Runs from the repo root.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import socket
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import httpx

H = {"content-type": "application/json", "accept": "application/json, text/event-stream"}
INIT = {
    "jsonrpc": "2.0",
    "id": 1,
    "method": "initialize",
    "params": {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": {"name": "bench", "version": "1"},
    },
}


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def rss_mb(pid: int) -> float:
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        if line.startswith("VmRSS:"):
            return int(line.split()[1]) / 1024
    return float("nan")


def tree_rss_mb(pid: int) -> float:
    out = subprocess.run(
        ["ps", "-o", "pid=", "--ppid", str(pid)], capture_output=True, text=True, check=False
    )
    kids = [int(p) for p in out.stdout.split()]
    return rss_mb(pid) + sum(tree_rss_mb(k) for k in kids)


def sse_result(text: str) -> dict:
    for line in text.splitlines():
        if line.startswith("data:") and line[5:].strip():
            return json.loads(line[5:])
    return json.loads(text)


class HttpMcp:
    def __init__(self, client: httpx.Client, url: str) -> None:
        self.c, self.url = client, f"{url}/mcp"
        r = client.post(self.url, json=INIT, headers=H)
        r.raise_for_status()
        self.h = {**H, "mcp-session-id": r.headers["mcp-session-id"]}
        client.post(
            self.url, json={"jsonrpc": "2.0", "method": "notifications/initialized"}, headers=self.h
        )
        self.i = 1

    def call(self, method: str, params: dict) -> dict:
        self.i += 1
        r = self.c.post(
            self.url,
            json={"jsonrpc": "2.0", "id": self.i, "method": method, "params": params},
            headers=self.h,
        )
        r.raise_for_status()
        return sse_result(r.text)


class StdioMcp:
    def __init__(self, argv: list[str], env: dict[str, str]) -> None:
        self.t0 = time.perf_counter()
        self.p = subprocess.Popen(
            argv,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=env,
            text=True,
        )
        self.i = 0
        self.request("initialize", INIT["params"])
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def send(self, m: dict) -> None:
        assert self.p.stdin
        self.p.stdin.write(json.dumps(m) + "\n")
        self.p.stdin.flush()

    def request(self, method: str, params: dict) -> dict:
        self.i += 1
        self.send({"jsonrpc": "2.0", "id": self.i, "method": method, "params": params})
        assert self.p.stdout
        while True:
            m = json.loads(self.p.stdout.readline())
            if m.get("id") == self.i:
                return m

    def close(self) -> None:
        assert self.p.stdin
        self.p.stdin.close()
        self.p.wait(timeout=10)


def timed(fn, n: int) -> dict:
    for _ in range(min(20, n)):
        fn()
    xs = []
    for _ in range(n):
        t = time.perf_counter()
        fn()
        xs.append((time.perf_counter() - t) * 1000)
    xs.sort()
    return {
        "median_ms": round(statistics.median(xs), 3),
        "p95_ms": round(xs[int(0.95 * len(xs))], 3),
    }


def bridge_startup(argv: list[str], env: dict[str, str], runs: int) -> dict:
    xs, rss = [], []
    for _ in range(runs):
        t = time.perf_counter()
        b = StdioMcp(argv, env)
        tools = b.request("tools/list", {})["result"]["tools"]
        xs.append((time.perf_counter() - t) * 1000)
        assert tools
        rss.append(rss_mb(b.p.pid))
        b.close()
    return {
        "first_tools_list_ms": round(statistics.median(xs), 1),
        "rss_mb": round(statistics.median(rss), 1),
        "tools": len(tools),
    }


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--shell", required=True)
    ap.add_argument("-n", type=int, default=300)
    ap.add_argument("--bridge-runs", type=int, default=5)
    args = ap.parse_args()
    shell = str(Path(args.shell).resolve())
    out: dict = {"binary_mb": round(Path(shell).stat().st_size / 2**20, 2)}
    fport, sport = free_port(), free_port()
    fixture = subprocess.Popen(
        [sys.executable, "-m", "telemetry_nerd.devtools.promfixture", "--port", str(fport)],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    data = tempfile.mkdtemp()
    log = Path(data) / "shell.log"
    try:
        time.sleep(2)
        t0 = time.perf_counter()
        with log.open("w") as lf:
            sh = subprocess.Popen(
                [
                    shell,
                    "serve",
                    "--port",
                    str(sport),
                    "--python",
                    "uv run telemetry-nerd",
                    "--",
                    "--data-dir",
                    data,
                    "--source-url",
                    f"http://127.0.0.1:{fport}",
                    "--source-flavor",
                    "prometheus",
                ],
                stdout=lf,
                stderr=lf,
                env={**os.environ, "NO_COLOR": "1", "RUST_LOG": "info"},
            )
        shell_url = f"http://127.0.0.1:{sport}"
        client = httpx.Client(timeout=30)
        while True:
            try:
                m = HttpMcp(client, shell_url)
                m.call("tools/list", {})
                break
            except (httpx.HTTPError, KeyError):
                time.sleep(0.02)
        out["serve_start_to_first_tools_list_ms"] = round((time.perf_counter() - t0) * 1000, 1)
        inner = re.search(r"compute server healthy at (http://\S+)", log.read_text())
        assert inner, log.read_text()
        py_url = inner.group(1)
        mcps = {"python": HttpMcp(client, py_url), "shell": HttpMcp(client, shell_url)}
        for name, m in mcps.items():
            out[f"http_mcp_workspace_list_{name}"] = timed(
                lambda m=m: m.call("tools/call", {"name": "workspace_list", "arguments": {}}),
                args.n,
            )
            out[f"http_mcp_tools_list_{name}"] = timed(lambda m=m: m.call("tools/list", {}), args.n)
        for name, base in (("python", py_url), ("shell", shell_url)):
            out[f"http_api_health_{name}"] = timed(
                lambda b=base: client.get(f"{b}/api/health").raise_for_status(), args.n
            )
            out[f"http_api_panels_{name}"] = timed(
                lambda b=base: client.get(f"{b}/api/panels").raise_for_status(), args.n
            )
        out["shell_rss_mb"] = round(rss_mb(sh.pid), 1)
        out["shell_plus_python_rss_mb"] = round(tree_rss_mb(sh.pid), 1)
        env = {**os.environ, "RUST_LOG": "warn"}
        out["bridge_python"] = bridge_startup(
            ["uv", "run", "telemetry-nerd", "bridge", "--daemon-url", shell_url],
            env,
            args.bridge_runs,
        )
        venv_cli = Path(sys.executable).parent / "telemetry-nerd"
        out["bridge_python_venv"] = bridge_startup(
            [str(venv_cli), "bridge", "--daemon-url", shell_url], env, args.bridge_runs
        )
        out["bridge_rust"] = bridge_startup(
            [shell, "bridge", "--daemon-url", shell_url], env, args.bridge_runs
        )
        for name, argv in (
            ("python", [str(venv_cli), "bridge", "--daemon-url", shell_url]),
            ("rust", [shell, "bridge", "--daemon-url", shell_url]),
        ):
            b = StdioMcp(argv, env)
            out[f"stdio_bridge_workspace_list_{name}"] = timed(
                lambda b=b: b.request("tools/call", {"name": "workspace_list", "arguments": {}}),
                args.n,
            )
            b.close()
        sh.terminate()
        sh.wait(timeout=15)
    finally:
        fixture.terminate()
    print(json.dumps(out, indent=2))


if __name__ == "__main__":
    main()
