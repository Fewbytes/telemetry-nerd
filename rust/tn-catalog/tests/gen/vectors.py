"""Parity vectors for tn-catalog: rules, name facts, families, packs, search (orjson only).

Regenerate from the repository root:
    uv run python rust/tn-catalog/tests/gen/vectors.py . rust/tn-catalog/tests/fixtures/vectors.json
"""

import sys
from pathlib import Path

import orjson

from telemetry_nerd.catalog.families import detect
from telemetry_nerd.catalog.models import CatalogEntry, resolve
from telemetry_nerd.catalog.packs import builtin_packs
from telemetry_nerd.catalog.rules import derive_claims, facts_from_claims
from telemetry_nerd.catalog.search import overview, search
from telemetry_nerd.charts.name_facts import facts_from_name
from telemetry_nerd.model.discovery import MetricInfo

ROOT = Path(sys.argv[1])
OUT = Path(sys.argv[2])
FIX = ROOT / "tests" / "fixtures"

meta = {}
for f in ("play_k8s_metadata.json", "play_otel_metadata.json", "wikimedia_node_metadata.json"):
    meta |= orjson.loads((FIX / "packs" / f).read_bytes())
names = sorted(orjson.loads((FIX / "families" / "wikimedia_names_sample.json").read_bytes()))


def facts(f):
    return {
        "unit": f.unit,
        "type": f.type,
        "unit_provenance": f.unit_provenance,
        "statistic": f.statistic,
    }


def spec(c):
    return {
        "field": c.field,
        "value": c.value,
        "origin": c.origin,
        "confidence": c.confidence,
        "citation": c.citation,
    }


hist = {n[: -len("_bucket")]: "classic" for n in meta if n.endswith("_bucket")}
rules = []
for n, e in meta.items():
    info = MetricInfo(n, e[0]["type"] or None, e[0]["help"] or None, e[0]["unit"] or None)
    cs = derive_claims(n, info, hist)
    rules.append(
        {
            "name": n,
            "type": info.type,
            "help": info.help,
            "unit": info.unit,
            "claims": [spec(c) for c in cs],
            "facts": facts(facts_from_claims([c.to_claim(0) for c in cs])),
            "pack": [spec(c) for c in builtin_packs().claims_for(n)],
        }
    )
name_rules = []
for n in names[::37]:
    cs = derive_claims(n, None, {})
    name_rules.append(
        {
            "name": n,
            "claims": [spec(c) for c in cs],
            "facts": facts(facts_from_name(n)),
            "pack": [spec(c) for c in builtin_packs().claims_for(n)],
        }
    )

det = detect(names)
import hashlib

lines = "".join(f"{k}\t{t}\t{d}\n" for k, (t, d) in det.assignment.items())
families = {
    "families": [{"template": f.template, "members": f.members} for f in det.families],
    "assigned": len(det.assignment),
    "assignment_sha256": hashlib.sha256(lines.encode()).hexdigest(),
    "assignment_head": {k: list(v) for k, v in list(det.assignment.items())[:200]},
}
# entries for search: learned claims from the metadata
entries = []
for i, (n, e) in enumerate(meta.items()):
    info = MetricInfo(n, e[0]["type"] or None, e[0]["help"] or None, e[0]["unit"] or None)
    claims = [c.to_claim(i) for c in derive_claims(n, info, hist) + builtin_packs().claims_for(n)]
    by = {}
    for c in claims:
        by.setdefault(c.field, []).append(c)
    fields = {f: resolve(cs) for f, cs in by.items()}
    entries.append(
        CatalogEntry(
            source="s",
            metric=n,
            present=True,
            first_seen_ms=0,
            last_seen_ms=0,
            fields={f: w for f, w in fields.items() if w},
            claims=by,
        )
    )
hot = {e.metric for e in entries[::5]}
queries = [
    None,
    "cpu",
    "memory usage",
    "latency of requests",
    "errors",
    "disk io",
    "network bytes",
    "throttled",
    "gc pause",
    "http server duration",
    "nonexistent zebra",
]
searches = []
for q in queries:
    for prefix, nr, lim in ((None, False, 50), ("container_", False, 10), (None, True, 20)):
        searches.append(
            {
                "query": q,
                "prefix": prefix,
                "needs_review": nr,
                "limit": lim,
                "out": search(
                    entries, hot, query=q, prefix=prefix, needs_review=nr, limit=lim, source="s"
                ),
            }
        )
out = {
    "rules": rules,
    "name_rules": name_rules,
    "families": families,
    "hot": sorted(hot),
    "searches": searches,
    "overview": overview(entries, 30),
}
OUT.write_bytes(orjson.dumps(out))
