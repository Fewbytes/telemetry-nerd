"""Generate the conformance traces (tests/conformance/traces): random runs of the spec's correct
model (`scripts/spec itf`, quint run --mbt --out-itf), cut down to what the replay needs and
picked for coverage (design-docs/workspace-scoping.md section 11, "Conformance").

    uv run python scripts/conformance_traces.py [--pool N] [--steps S] [--keep K] [--seed X]

Each kept trace is a list of steps: the action the simulator took, its nondet picks, and the
projection of the spec state after it that tests/conformance/replay.py compares with the daemon.
A trace is kept for the actions it covers that the traces kept before it do not (and with at most
--max-crashes daemon restarts, which cost the replay most of its time).
"""

from __future__ import annotations

import argparse
import subprocess
import sys
import tempfile
from pathlib import Path

import orjson

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "tests" / "conformance" / "traces"
#: steps the replay maps to a daemon call (the rest are the model's socket and HTTP scheduling,
#: which the replay's tab does in its own order and drains after every step)
DRIVEN = {
    "agentBeginCreate",
    "agentBeginCite",
    "agentBeginClose",
    "agentBeginAnnotate",
    "agentBeginPromote",
    "agentCommit",
    "agentSwitch",
    "agentCreateWs",
    "deliver",
    "ack",
    "userNavigate",
    "userOpenLink",
    "userClose",
    "userMessage",
    "closeWs",
    "reopenWs",
    "deleteStart",
    "crash",
    "connect",
    "disconnect",
    "reconnect",
}


def decode(v):
    """An ITF value as plain JSON: maps -> dicts (keys as strings), sets -> sorted lists."""
    if isinstance(v, dict):
        if "#bigint" in v:
            return int(v["#bigint"])
        if "#map" in v:
            return {str(decode(k)): decode(x) for k, x in v["#map"]}
        if "#set" in v:
            return sorted((decode(x) for x in v["#set"]), key=orjson.dumps)
        if "#tup" in v:
            return [decode(x) for x in v["#tup"]]
        if set(v) == {"tag", "value"}:
            return {"tag": v["tag"], "value": decode(v["value"])}
        return {k: decode(x) for k, x in v.items()}
    if isinstance(v, list):
        return [decode(x) for x in v]
    return v


def project(state: dict) -> dict:
    """The part of a spec state the replay compares (or needs to drive the next step)."""
    var = {k.rsplit("::", 1)[-1]: decode(x) for k, x in state.items()}
    d, ag, tabs = var["d"], var["ag"], var["tabs"]
    picks = {k: p["value"] for k, p in var["nondetPicks"].items() if p["tag"] == "Some"}
    return {
        "action": var["actionTaken"],
        "picks": picks,
        "status": d["status"],
        "panels": {
            p: {"ws": x["ws"], "closed": x["closed"], "from": x["from"]}
            for p, x in d["panels"].items()
        },
        "binding": d["binding"],
        "nextP": d["nextP"],
        "logs": {w: [e["kind"] for e in log] for w, log in d["logs"].items()},
        "inflight": {a: c[0] if c else None for a, c in ag["inflight"].items()},
        "batch": {a: b[0] if b else None for a, b in ag["batch"].items()},
        "pend": d["pend"],
        "online": sorted(ag["online"]),
        "viewed": {t: tab["viewed"] for t, tab in tabs.items()},
    }


def generate(pool: int, steps: int, seed: int) -> list[list[dict]]:
    with tempfile.TemporaryDirectory(dir=Path.home() / ".cache") as tmp:
        subprocess.run(
            [ROOT / "scripts" / "spec", "itf", tmp, str(pool), str(steps), str(seed)], check=True
        )
        files = sorted(Path(tmp).glob("t_*.itf.json"), key=lambda f: int(f.stem[2:-4]))
        return [[project(s) for s in orjson.loads(f.read_bytes())["states"]] for f in files]


def features(trace: list[dict]) -> set[str]:
    """What a trace exercises: driven actions, plus the situations the invariants are about."""
    out: set[str] = set()
    prev = trace[0]
    for s in trace[1:]:
        a = s["action"]
        out.add(a)
        if a == "agentCommit":
            agent = s["picks"]["a"]
            call = prev["inflight"][agent]
            grew = len(s["panels"]) > len(prev["panels"]) or s["logs"] != prev["logs"]
            out.add(f"commit:{call['kind']}:{'ok' if grew else 'refused'}")
            if call["kind"] == "create" and prev["binding"][agent] != call["scope"]:
                out.add("commit:create:binding-moved")
        if a in ("agentCreateWs", "agentSwitch"):
            # R1/R5: another session moves while this one's query is held at the source
            mover = s["picks"]["a"]
            if any(c and c["kind"] == "create" and b != mover for b, c in prev["inflight"].items()):
                out.add(f"{a}:while-other-in-flight")
        if a == "agentBeginCreate" and s["picks"].get("x") == "charts":
            out.add("create:charts")
        if a == "deleteStart":
            out.add("delete")
        if any(st == "archived" for st in s["status"].values()) and a == "userNavigate":
            out.add("navigate:any-closed")
        # delivery (section 9): a message for two agents, for the pool, one taken from the pool,
        # and an agent leaving a workspace where a message of its is still waiting
        if a == "userMessage":
            w = s["viewed"][s["picks"]["t"]]
            owners = [x for x, b in s["binding"].items() if b == w]
            out.add(f"msg:owners={min(len(owners), 2)}")
        if a == "userMessage":
            w = s["viewed"][s["picks"]["t"]]
            if any(b == w and x not in s["online"] for x, b in s["binding"].items()):
                out.add("msg:bound-offline")  # an agent bound there whose session ended
        if a == "disconnect":
            mover = s["picks"]["a"]
            if any(r[0] == mover for r in prev["pend"]):
                out.add("disconnect:pending")  # it ends with a message still for it
        if a == "ack" and (b := prev["batch"][s["picks"]["a"]]):
            out.add("ack:pool" if b["pool"] else "ack:own")
        if a in ("agentSwitch", "agentCreateWs"):
            mover = s["picks"]["a"]
            old = prev["binding"][mover]
            if old != s["binding"][mover] and any(
                r[0] == mover and r[1] == old for r in prev["pend"]
            ):
                out.add("leave:pending")
        prev = s
    return out


def main() -> None:
    ap = argparse.ArgumentParser()
    # quint keeps the whole pool in memory: 3000 traces of the model with delivery rows overran
    # node's heap
    ap.add_argument("--pool", type=int, default=1500)
    ap.add_argument("--steps", type=int, default=30)
    # nine: with the delivery features (ukbj.23, .26) eight leave out a successful annotate
    ap.add_argument("--keep", type=int, default=9)
    ap.add_argument("--seed", type=int, default=2)
    ap.add_argument("--max-crashes", type=int, default=1)
    ap.add_argument("--out", type=Path, default=OUT)
    a = ap.parse_args()
    traces = generate(a.pool, a.steps, a.seed)
    candidates = [
        (features(t), t) for t in traces if sum(s["action"] == "crash" for s in t) <= a.max_crashes
    ]
    kept: list[list[dict]] = []
    covered: set[str] = set()
    while len(kept) < a.keep and candidates:
        gain, best = max(((len(f - covered), t) for f, t in candidates), key=lambda x: x[0])
        if gain == 0:
            # full coverage: the rest of --keep (a longer set) are the longest traces left
            candidates.sort(key=lambda c: -len(c[1]))
            kept += [t for _, t in candidates[: a.keep - len(kept)]]
            break
        covered |= next(f for f, t in candidates if t is best)
        kept.append(best)
        candidates = [(f, t) for f, t in candidates if t is not best]
    a.out.mkdir(parents=True, exist_ok=True)
    for old in a.out.glob("*.json"):
        old.unlink()
    for i, t in enumerate(kept):
        # only driven steps (and the ones before a commit that the replay needs) are kept
        steps = [t[0]] + [s for s in t[1:] if s["action"] in DRIVEN]
        (a.out / f"trace_{i:02d}.json").write_bytes(orjson.dumps(steps, option=orjson.OPT_INDENT_2))
    print(
        f"kept {len(kept)} traces covering {len(covered)} features: {sorted(covered)}",
        file=sys.stderr,
    )


if __name__ == "__main__":
    main()
