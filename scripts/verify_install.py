#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.12"
# dependencies = ["httpx"]
# ///
"""Clean-machine install check (bead ijg.3, 69ix.27.4): the daemon binary and the compute wheel.

Builds the compute wheel (or takes --wheel) and asserts it is the compute worker only (its
protocol schema, no dev-only or daemon dependencies, no devtools/evals/data files, no UI);
installs it with `uv tool install` into throwaway tool dirs and runs `telemetry-nerd-compute
--version --json`. Then starts the binary (--binary, default rust/target/release/telemetry-nerd)
with that tool dir on PATH: /api/health must report it and find the compute worker, the
embedded UI and an API route must answer, and the binary's stdio `bridge` must list the tools.
"""

from __future__ import annotations

import argparse
import json
import os
import select
import socket
import subprocess
import sys
import tempfile
import time
import tomllib
import zipfile
from email.parser import Parser
from pathlib import Path

import httpx

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "rust" / "target" / "release" / "telemetry-nerd"
DEV_ONLY = {"pytest", "hypothesis", "ruff", "testcontainers", "pytest-asyncio", "promql-parser"}
# the daemon is the binary now: none of its old Python dependencies belong in compute
DAEMON_ONLY = {"mcp", "starlette", "uvicorn", "httpx", "botocore", "pyyaml", "duckdb", "websockets"}
NOT_IN_WHEEL = (
    "telemetry_nerd/devtools/",
    "telemetry_nerd/evals/",
    "telemetry_nerd/sources/",
    "telemetry_nerd/catalog/",
    "telemetry_nerd/ui_dist/",
)


def check_wheel(wheel: Path) -> None:
    with zipfile.ZipFile(wheel) as z:
        names = z.namelist()
        meta = next(n for n in names if n.endswith(".dist-info/METADATA"))
        parsed = Parser().parsestr(z.read(meta).decode())
    assert parsed["Name"] == "telemetry-nerd-compute", parsed["Name"]
    assert "telemetry_nerd/compute/compute.schema.json" in names, "wheel lacks the protocol schema"
    assert "telemetry_nerd/compute/__main__.py" in names, "wheel lacks the compute entry point"
    stray = sorted({n for n in names for p in NOT_IN_WHEEL if n.startswith(p)})
    assert not stray, f"wheel ships dev-only or daemon files: {stray[:10]}"
    requires = parsed.get_all("Requires-Dist") or []
    runtime = {
        r.split(";")[0].split()[0].split(">")[0].split("=")[0].split("<")[0].lower()
        for r in requires
        if "extra ==" not in r
    }
    bad = runtime & (DEV_ONLY | DAEMON_ONLY)
    assert not bad, f"dev-only or daemon deps leak into the compute requirements: {bad}"
    print(f"wheel ok: {wheel.name} ({len(names)} files; requires {', '.join(sorted(runtime))})")


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def mcp_handshake(binary: Path, env: dict[str, str], url: str) -> int:
    """The binary's stdio `bridge` (what the plugin's .mcp.json runs) to a running daemon:
    initialize + tools/list. Returns the tool count."""
    proc = subprocess.Popen(
        [str(binary), "bridge", "--daemon-url", url, "--no-autostart"],
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    assert proc.stdin and proc.stdout

    def send(msg: dict) -> None:
        proc.stdin.write(json.dumps(msg) + "\n")
        proc.stdin.flush()

    def recv(want_id: int, timeout: float = 60) -> dict:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            ready, _, _ = select.select([proc.stdout], [], [], 1.0)
            if ready:
                line = proc.stdout.readline()
                if not line:
                    break
                msg = json.loads(line)
                if msg.get("id") == want_id:
                    return msg
        raise SystemExit(f"bridge: no reply to id {want_id}; stderr: {_drain(proc)}")

    try:
        send(
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "verify-install", "version": "0"},
                },
            }
        )
        recv(1)
        send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        send({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
        tools = recv(2)["result"]["tools"]
    finally:
        proc.terminate()
        proc.wait(10)
    assert tools, "bridge: tools/list was empty"
    print(f"bridge handshake ok: {len(tools)} tools")
    return len(tools)


def _drain(proc: subprocess.Popen) -> str:
    proc.terminate()
    try:
        return (proc.communicate(timeout=10)[1] or "")[-800:]
    except subprocess.TimeoutExpired:
        return "<timeout>"


def check_binary(binary: Path, env: dict[str, str], data_dir: Path) -> None:
    version = subprocess.run(
        [str(binary), "--version"], check=True, env=env, capture_output=True, text=True
    ).stdout.strip()
    print(f"binary ok: {version}")
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    proc = subprocess.Popen(
        [str(binary), "serve", "--port", str(port), "--data-dir", str(data_dir)],
        env=env,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        for _ in range(60):
            try:
                health = httpx.get(f"{base}/api/health")
                if health.status_code == 200:
                    break
            except httpx.TransportError:
                pass
            time.sleep(0.5)
        else:
            raise SystemExit(f"daemon did not become healthy; stderr: {_drain(proc)}")
        compute = health.json().get("compute", {})
        assert compute.get("state") not in ("not_installed", "broken", None), compute
        idx = httpx.get(f"{base}/")
        assert idx.status_code == 200 and "<div id=" in idx.text, "embedded UI index not served"
        api = httpx.get(f"{base}/api/workspaces")
        assert api.status_code == 200, f"/api/workspaces -> {api.status_code}"
        print(f"serve ok: compute {compute.get('state')}, / -> 200, /api/workspaces -> 200")
        mcp_handshake(binary, env, base)
    finally:
        proc.terminate()
        proc.wait(10)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--wheel", type=Path, help="the compute wheel (default: build one)")
    ap.add_argument("--binary", type=Path, default=BINARY, help="the daemon binary")
    ap.add_argument("--skip-install", action="store_true", help="only check wheel contents")
    args = ap.parse_args()
    with tempfile.TemporaryDirectory(prefix="tn-verify-") as tmp:
        tmp_p = Path(tmp)
        wheel = args.wheel
        if wheel is None:
            out = tmp_p / "dist"
            subprocess.run(["uv", "build", "--wheel", "--out-dir", str(out), str(ROOT)], check=True)
            wheel = next(out.glob("*.whl"))
        check_wheel(wheel)
        if args.skip_install:
            return
        env = {
            **os.environ,
            "UV_TOOL_DIR": str(tmp_p / "tools"),
            "UV_TOOL_BIN_DIR": str(tmp_p / "bin"),
        }
        env.pop("VIRTUAL_ENV", None)
        env.pop("TN_COMPUTE", None)
        constraints = str(ROOT / "constraints.txt")
        subprocess.run(
            ["uv", "tool", "install", "-c", constraints, "--from", str(wheel),
             "telemetry-nerd-compute"],
            check=True,
            env=env,
        )  # fmt: skip
        exe = tmp_p / "bin" / "telemetry-nerd-compute"
        info = subprocess.run(
            [str(exe), "--version", "--json"], check=True, env=env, capture_output=True, text=True
        ).stdout
        hello = json.loads(info)
        want = tomllib.loads((ROOT / "pyproject.toml").read_text())["project"]["version"]
        got = (hello.get("package"), hello.get("version"))
        if got != ("telemetry-nerd-compute", want):
            sys.exit(f"compute reports {got}, want telemetry-nerd-compute {want}")
        print(f"compute ok: {info.strip()}")
        # only the installed tool on PATH: the binary must find the worker there
        env["PATH"] = f"{tmp_p / 'bin'}{os.pathsep}/usr/bin{os.pathsep}/bin"
        check_binary(args.binary, env, tmp_p / "data")
    print("install verification passed")


if __name__ == "__main__":
    sys.exit(main())
