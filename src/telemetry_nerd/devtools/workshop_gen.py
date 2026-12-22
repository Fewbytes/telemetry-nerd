"""workshop-gen: run the Nerd Shop world (workshop_world) as a lab data source.

  backfill  import the 14 days before now into VictoriaMetrics (and access logs into Elasticsearch)
  serve     expose the live world on /metrics (also /truth, /healthz) for VM to scrape every 15 s
  ship-logs keep Elasticsearch's access logs current: the last --logs-days, then each new minute
  truth     write truth.json, the planted lies and their windows

All three take the same --seed and --anchor, so a restarted generator continues the same world.
"""

from __future__ import annotations

import argparse
import json
import time
from collections.abc import Callable, Iterable
from datetime import UTC, datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from itertools import batched
from pathlib import Path

import httpx

from telemetry_nerd.devtools.synthetic import exposition, push
from telemetry_nerd.devtools.workshop_world import (
    DAY_MS,
    DEPLOY_INDEX,
    METRIC_ACTIVE,
    METRIC_BUILD,
    METRIC_CPU,
    METRIC_DURATION,
    METRIC_LIMITS,
    METRIC_MEMORY,
    METRIC_REQUESTS,
    METRIC_UP,
    SLOT_MS,
    WorldConfig,
    WorldModel,
)

DEFAULT_PORT = 9301
BACKFILL_STEP_SLOTS = 4  # imported at 60 s (15 s over 14 days is ~50M samples), plus
# 15 s around short faults (WorldModel.fault_slots) so a 40 s saturation still reaches its limit
IMPORT_CHUNK_BYTES = 8_000_000
ES_BULK_DOCS = 5_000

# family -> (TYPE, HELP, UNIT or None)
FAMILIES = {
    METRIC_REQUESTS: ("counter", "Requests served, by status code.", None),
    METRIC_DURATION: ("histogram", "Request latency.", "seconds"),
    METRIC_ACTIVE: ("gauge", "Requests in flight.", None),
    METRIC_CPU: ("counter", "Cumulative CPU time consumed.", "seconds"),
    METRIC_MEMORY: ("gauge", "Working-set memory.", "bytes"),
    METRIC_LIMITS: ("gauge", "Resource limits of the container.", None),
    METRIC_UP: ("gauge", "1 if the last scrape of the pod succeeded.", None),
    METRIC_BUILD: ("gauge", "Always 1; the version label is the build the pod runs.", None),
}


def render_live(world: WorldModel, t_ms: int) -> str:
    """Prometheus text for the slot containing `t_ms`: the same values the backfill imports for it."""
    slot = world.slot_at(t_ms)
    lines: dict[str, list[str]] = {family: [] for family in FAMILIES}
    for s in world.series(slot, slot):
        if len(s.values):
            labels = ",".join(f'{k}="{v}"' for k, v in sorted(s.labels.items()))
            lines[s.family].append(f"{s.metric}{{{labels}}} {float(s.values[0])!r}\n")
    out = []
    for family, (kind, help_text, unit) in FAMILIES.items():
        out.append(f"# HELP {family} {help_text}\n# TYPE {family} {kind}\n")
        if unit:
            out.append(f"# UNIT {family} {unit}\n")
        out.extend(lines[family])
    return "".join(out)


def exporter_response(world: WorldModel, path: str, t_ms: int) -> tuple[int, str, bytes]:
    if path.startswith("/metrics"):
        return 200, "text/plain; version=0.0.4", render_live(world, t_ms).encode()
    if path.startswith("/truth"):
        return 200, "application/json", json.dumps(world.truth()).encode()
    if path.startswith("/healthz"):
        return 200, "text/plain", b"ok\n"
    return 404, "text/plain", b"not found\n"


def serve(world: WorldModel, port: int, host: str, now_ms: Callable[[], int]) -> None:
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            status, ctype, body = exporter_response(world, self.path, now_ms())
            self.send_response(status)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *a: object) -> None:
            pass

    print(f"workshop-gen on http://{host}:{port}/metrics", flush=True)
    ThreadingHTTPServer((host, port), Handler).serve_forever()


def backfill_metrics(world: WorldModel, vm_url: str, now_ms: int) -> None:
    """Import slots from the world's epoch to the slot before `now_ms`; the live exporter serves
    the slot containing it, so the two meet with neither a gap nor a duplicate."""
    last = world.slot_at(now_ms) - 1
    buffered: list[str] = []
    size = 0
    extra = world.fault_slots(world.first_slot, last)
    for s in world.series(world.first_slot, last, BACKFILL_STEP_SLOTS, extra):
        text = exposition(s.metric, s.labels, zip(s.ts_ms.tolist(), s.values.tolist(), strict=True))
        buffered.append(text)
        size += len(text)
        if size >= IMPORT_CHUNK_BYTES:
            push(vm_url, "".join(buffered))
            buffered, size = [], 0
    if buffered:
        push(vm_url, "".join(buffered))


def backfill_access_logs(
    world: WorldModel, es_url: str, now_ms: int, days: int, sample_rate: float
) -> None:
    ensure_deploy_index(es_url)
    first = max(world.first_slot, world.slot_at(now_ms - days * DAY_MS))
    index_access_logs(es_url, _logs(world, first, world.slot_at(now_ms) - 1, sample_rate))


def _logs(world: WorldModel, first: int, last: int, sample_rate: float) -> Iterable[dict]:
    """Access logs of slots first..last, then the deploy events that happened in them."""
    yield from world.access_log_docs(first, last, sample_rate)
    yield from world.deploy_events(first * SLOT_MS, (last + 1) * SLOT_MS)


def ship_access_logs(
    world: WorldModel,
    es_url: str,
    now_ms: Callable[[], int],
    days: int,
    sample_rate: float,
    period_s: float = 60,
    sleep: Callable[[float], None] = time.sleep,
    rounds: int | None = None,
) -> None:
    """Index the last `days` of access logs, then every `period_s` the slots completed since.
    Document ids are deterministic, so a restart re-indexes without duplicates; a failed round
    is retried from the same slot."""
    first = max(world.first_slot, world.slot_at(now_ms() - days * DAY_MS))
    done = 0
    created = False
    while rounds is None or done < rounds:
        last = world.slot_at(now_ms()) - 1
        if last >= first:
            try:
                if not created:
                    ensure_deploy_index(es_url)
                    created = True
                index_access_logs(es_url, _logs(world, first, last, sample_rate))
                first = last + 1
            except (httpx.HTTPError, RuntimeError) as e:
                print(f"ship-logs: {e}; retrying from slot {first}", flush=True)
        done += 1
        sleep(period_s)


DEPLOY_MAPPING = {
    "mappings": {
        "properties": {
            "@timestamp": {"type": "date"},
            "message": {"type": "text"},
            **{f: {"type": "keyword"} for f in ("event", "service", "pod", "version",
                                                 "previous_version")},
        }
    }
}  # fmt: skip


def ensure_deploy_index(es_url: str) -> None:
    """Create DEPLOY_INDEX with its mapping up front: Kibana's deploy markers need its
    @timestamp before the first deploy is logged."""
    with httpx.Client(timeout=30) as client:
        response = client.put(f"{es_url}/{DEPLOY_INDEX}", json=DEPLOY_MAPPING)
        if response.status_code == 400 and "already_exists" in response.text:
            return
        response.raise_for_status()


def index_access_logs(es_url: str, docs: Iterable[dict]) -> None:
    with httpx.Client(timeout=120) as client:
        for batch in batched(docs, ES_BULK_DOCS):
            response = client.post(
                f"{es_url}/_bulk",
                content=bulk_ndjson(batch),
                headers={"Content-Type": "application/x-ndjson"},
            )
            response.raise_for_status()
            if response.json()["errors"]:
                raise RuntimeError(
                    f"Elasticsearch rejected documents in a bulk request: {response.text[:500]}"
                )


def bulk_ndjson(docs: Iterable[dict]) -> bytes:
    lines = []
    for doc in docs:
        index = doc.get("_index") or "nerdshop-access-" + doc["@timestamp"][:10].replace("-", ".")
        lines.append(json.dumps({"index": {"_index": index, "_id": doc["_id"]}}))
        lines.append(json.dumps({k: v for k, v in doc.items() if k not in ("_id", "_index")}))
    return ("\n".join(lines) + "\n").encode()


def _anchor_ms(text: str) -> int:
    return int(datetime.fromisoformat(text).replace(tzinfo=UTC).timestamp() * 1000)


def main(argv: list[str] | None = None) -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument("command", choices=("backfill", "serve", "ship-logs", "truth"))
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--anchor", required=True, help="go-live date, YYYY-MM-DD (UTC midnight)")
    ap.add_argument("--vm", default="http://127.0.0.1:8428", help="backfill: VictoriaMetrics URL")
    ap.add_argument(
        "--es", help="backfill, ship-logs: Elasticsearch URL; backfill skips logs without it"
    )
    ap.add_argument("--logs-days", type=int, default=3)
    ap.add_argument("--log-sample-rate", type=float, default=0.005)
    ap.add_argument("--port", type=int, default=DEFAULT_PORT)
    ap.add_argument("--host", default="0.0.0.0")
    ap.add_argument("--out", type=Path, default=Path("build/workshop-gen/truth.json"))
    args = ap.parse_args(argv)
    world = WorldModel(WorldConfig(args.seed, _anchor_ms(args.anchor)))
    now_ms = lambda: int(time.time() * 1000)
    if args.command == "truth":
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(world.truth(), indent=2) + "\n")
    elif args.command == "serve":
        serve(world, args.port, args.host, now_ms)
    elif args.command == "ship-logs":
        if not args.es:
            ap.error("ship-logs needs --es")
        ship_access_logs(world, args.es, now_ms, args.logs_days, args.log_sample_rate)
    else:
        backfill_metrics(world, args.vm, now_ms())
        if args.es:
            backfill_access_logs(world, args.es, now_ms(), args.logs_days, args.log_sample_rate)


if __name__ == "__main__":
    main()
