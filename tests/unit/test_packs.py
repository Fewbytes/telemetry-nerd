import json
from pathlib import Path

import pytest

from telemetry_nerd.catalog.models import validate_value
from telemetry_nerd.catalog.packs import (
    PACK_CONFIDENCE,
    PackError,
    PackIndex,
    builtin_packs,
    parse_pack,
)
from telemetry_nerd.model.discovery import Discovery, MetricInfo

from .fakes import FakeSource, make_service

FIX = Path(__file__).resolve().parent.parent / "fixtures" / "packs"
HEADER = '[pack]\nname = "t"\nversion = "1"\ncitation = "c"\n'


def idx(body: str) -> PackIndex:
    return PackIndex((parse_pack(HEADER + body),))


def claims(index, metric):
    return {c.field: c.value for c in index.claims_for(metric)}


def test_pack_index_matching_and_precedence():
    ix = idx(
        '[[metric]]\nmatch = "m_.*"\nunit = "s"\nrole = "latency"\n'
        '[[metric]]\nname = "m_x"\nunit = "ms"\n'
        '[[metric]]\nnames = ["a", "b"]\ntype = "gauge"\n'
        '[[metric]]\nmatch = "c_[0-9]"\ntype = "counter"\n'
    )
    # exact beats regex on the same field
    assert claims(ix, "m_x") == {"unit": "ms", "role": "latency"}
    assert claims(ix, "m_y") == {"unit": "s", "role": "latency"}
    assert claims(ix, "other") == {}
    # a names list, and a regex matches the full name only
    assert claims(ix, "b") == {"type": "gauge"}
    assert claims(ix, "c_1") == {"type": "counter"}
    assert claims(ix, "c_12") == {} and claims(ix, "xc_1") == {}
    # claims are pack-origin, cited with the version
    (c,) = ix.claims_for("a")
    assert (c.origin, c.confidence) == ("pack", PACK_CONFIDENCE)
    assert c.citation == "pack t@1: c"
    # the first pack wins a field across packs
    a = parse_pack(HEADER + '[[metric]]\nname = "m"\nunit = "s"\n')
    b = parse_pack(
        HEADER.replace('"t"', '"u"') + '[[metric]]\nname = "m"\nunit = "ms"\nrole = "latency"\n'
    )
    assert claims(PackIndex((a, b)), "m") == {"unit": "s", "role": "latency"}


def test_invalid_packs_are_rejected():
    entries = [
        'name = "a"\nnames = ["b"]',  # more than one selector
        'type = "gauge"',  # no selector
        'name = "a"\nunit = "bytes"',  # not canonical
        'name = "a"\nrole = "vibes"',
        'name = "a"\nbounded_by = []',
        'match = "("',
        'name = "a"\nsurprise = 1',
    ]
    for entry in entries:
        with pytest.raises(PackError):
            parse_pack(HEADER + f"[[metric]]\n{entry}\n")
    with pytest.raises(PackError, match="duplicate"):
        parse_pack(HEADER + '[[metric]]\nname = "a"\n[[metric]]\nnames = ["a", "b"]\n')
    with pytest.raises(PackError):
        parse_pack("[[metric")  # malformed TOML
    with pytest.raises(PackError):
        parse_pack('[[metric]]\nname = "a"\n')  # no [pack] header


# the built-in packs, grounded in real metadata --------------------------------------------
def real(name):
    return json.loads((FIX / name).read_text())


NODE = real("wikimedia_node_metadata.json")
K8S = real("play_k8s_metadata.json")
# Grafana Play's live metadata, plus the OpenTelemetry demo's span-metrics names (grounding:
# the demo fixture's note); Play wins where both have a metric
OTEL = {
    n: e
    for n, e in json.loads((FIX.parent / "demo" / "otel-demo.json").read_text())["metadata"].items()
    if n.startswith("traces_span_metrics_")
} | real("play_otel_metadata.json")
PACKS = {lp.pack.name: lp for lp in builtin_packs().packs}
ALL_PACKS = [("node_exporter", NODE), ("kubernetes", K8S), ("otel_semconv", OTEL)]


def test_builtin_packs_agree_with_real_metadata():
    for pack, meta in ALL_PACKS:
        lp = PACKS[pack]
        # every name exists in real metadata
        assert lp.exact_names() <= meta.keys()
        for e in lp.entries:
            if e.match:
                assert any(e.matches(n) for n in meta), e.match
            for target in e.bounded_by or []:
                assert target in meta, f"{target} (bounded_by) is not a real metric"
        # never contradicts a declared type
        ix = PackIndex((lp,))
        for name, (e,) in meta.items():
            declared, claimed = e["type"], claims(ix, name).get("type")
            # node_exporter exports many cumulative counters as "unknown"; anything else must agree
            if claimed is not None and declared != "unknown":
                assert declared == claimed, f"{name}: declared {declared}, pack {claimed}"


def test_builtin_claims_are_valid_and_counters_additive():
    packs = builtin_packs()
    for name in [*NODE, *K8S, *OTEL]:
        cs = packs.claims_for(name)
        for c in cs:
            validate_value(c.field, c.value)
        c = {c.field: c.value for c in cs}
        if c.get("type") == "counter":
            assert c.get("additivity_time") == "additive", name
            assert c.get("bounds") == "≥0", name


def disc_from(*metas):
    infos = [
        MetricInfo(n, None if e["type"] == "unknown" else e["type"], e["help"], e["unit"] or None)
        for meta in metas
        for n, (e,) in meta.items()
    ]
    return Discovery(tuple(infos), (), {}, None, 1.0, (), False)


# the metrics the learned-pack test reads, and their bounded_by targets
LEARNED = {
    "node_filesystem_avail_bytes", "node_filesystem_size_bytes", "node_memory_MemAvailable_bytes",
    "node_memory_MemTotal_bytes", "node_vmstat_oom_kill", "node_network_speed_bytes",
    "node_boot_time_seconds", "kube_pod_created", "container_last_seen", "container_memory_rss",
    "container_memory_cache", "kube_pod_status_phase", "node_load1",
    "http_server_request_duration_seconds", "process_runtime_cpython_gc_count_bytes_total",
    "k6_checks_total", "k6_vus", "k6_vus_max", "process_runtime_go_gc_pause_ns",
    "jvm_memory_used_bytes", "jvm_memory_limit_bytes",
}  # fmt: skip


async def test_learning_real_metadata_applies_the_builtin_packs(tmp_path):
    metas = [{n: e for n, e in m.items() if n in LEARNED} for m in (NODE, K8S, OTEL)]
    svc = make_service(tmp_path, FakeSource(name="default", discovery=disc_from(*metas)))
    await svc.learn("default")
    learned = svc.ws
    # wikimedia node_exporter metrics get descriptions and bounded_by
    e = learned.catalog_entry("default", "node_filesystem_avail_bytes")
    (rel,) = learned.catalog_relations("default", "node_filesystem_avail_bytes", "bounded_by")[
        "relations"
    ]
    assert (rel.subject, rel.object, rel.winner.origin) == (
        "node_filesystem_avail_bytes",
        "node_filesystem_size_bytes",
        "pack",
    )
    assert "bounded_by" not in e.fields  # a relation, not a field
    assert "available to non-root" in e.fields["description"].value
    assert e.fields["description"].origin == "pack"  # outranks the declared HELP
    mem = learned.catalog_relations("default", "node_memory_MemAvailable_bytes", "bounded_by")
    assert [r.object for r in mem["relations"]] == ["node_memory_MemTotal_bytes"]
    (rel,) = learned.catalog_relations("default", "k6_vus", "bounded_by")["relations"]
    assert (rel.subject, rel.object) == ("k6_vus", "k6_vus_max")
    rel = learned.catalog_relations("default", "jvm_memory_used_bytes", "bounded_by")["relations"]
    assert [r.object for r in rel] == ["jvm_memory_limit_bytes"]

    # the pack corrects untyped counters
    e = learned.catalog_entry("default", "node_vmstat_oom_kill")
    assert e.fields["type"].value == "counter" and e.fields["type"].origin == "pack"
    assert learned.catalog_facts("default", "node_vmstat_oom_kill").type == "counter"
    # a pack unit beats a misleading name, and the conflict is kept
    e = learned.catalog_entry("default", "node_network_speed_bytes")
    assert e.fields["unit"].value == "B/s" and e.fields["unit"].origin == "pack"
    assert [(c.origin, c.value) for c in e.conflicts()["unit"]] == [("rule", "B")]
    for name in ("node_boot_time_seconds", "kube_pod_created", "container_last_seen"):
        assert learned.catalog_entry("default", name).fields["role"].value == "timestamp"
    # container metrics without a unit suffix get bytes
    for name in ("container_memory_rss", "container_memory_cache"):
        assert learned.catalog_entry("default", name).fields["unit"].value == "B"
    assert learned.catalog_facts("default", "container_memory_rss").unit == "B"
    e = learned.catalog_entry("default", "kube_pod_status_phase")
    assert (e.fields["bounds"].value, e.fields["additivity_series"].value) == ("[0,1]", "additive")

    # otel: the Prometheus-exposed names, not dotted semconv
    e = learned.catalog_entry("default", "http_server_request_duration_seconds")
    assert e.fields["type"].value == "histogram" and e.fields["unit"].value == "s"
    assert e.fields["type"].origin == "pack"
    # otel overrides a declared unit mislabel: the source declares/derives "bytes" for a count
    e = learned.catalog_entry("default", "process_runtime_cpython_gc_count_bytes_total")
    assert e.fields["unit"].value == "count" and e.fields["unit"].origin == "pack"
    assert {(c.origin, c.value) for c in e.conflicts()["unit"]} == {
        ("metadata", "B"),
        ("rule", "B"),
    }
    e = learned.catalog_entry("default", "k6_checks_total")  # a ratio, not a counter
    assert e.fields["type"].value == "gauge" and e.fields["bounds"].value == "[0,1]"
    e = learned.catalog_entry("default", "process_runtime_go_gc_pause_ns")
    assert e.fields["unit"].value == "ns"

    # a user claim beats the pack
    learned.catalog_claim("default", "node_load1", "role", "mine", "user", "user")
    assert learned.catalog_entry("default", "node_load1").fields["role"].value == "mine"


async def test_pack_relations_only_link_metrics_the_source_has(tmp_path):
    only_avail = Discovery(
        (MetricInfo("node_filesystem_avail_bytes", "gauge", "h", None),),
        (),
        {},
        None,
        1.0,
        (),
        False,
    )
    svc = make_service(tmp_path, FakeSource(name="default", discovery=only_avail))
    out = await svc.learn("default")
    assert out["relations_changed"] == 0  # the size metric is not in this source: no dangling edge
    assert svc.ws.catalog_relations("default")["relations"] == []


async def test_relearning_does_not_rewrite_unchanged_relations(tmp_path):
    node = {n: e for n, e in NODE.items() if n.startswith("node_filesystem_")}
    svc = make_service(tmp_path, FakeSource(name="default", discovery=disc_from(node)))
    first = await svc.learn("default")
    again = await svc.learn("default")
    assert first["relations_changed"] > 0 and again["relations_changed"] == 0
