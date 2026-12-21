"""One DuckDB connection serves every thread (kpa9): a call waits for another, never fails.

Sync MCP tools run on anyio worker threads while the HTTP API reads panel data on the event loop,
all through the daemon's one DuckDB connection. DuckDB 2.x refuses a second concurrent call
("connection is busy with another call"), and on any version a statement from another thread lands
inside an open transaction. The stores serialise their use of the connection so a second caller
waits for the first.
"""

from __future__ import annotations

import ast
import inspect
import itertools
import json
import threading
from collections.abc import Callable

import pyarrow as pa

from telemetry_nerd.datasets import cache as cache_mod
from telemetry_nerd.datasets import store as store_mod
from telemetry_nerd.datasets.cache import SeriesCache
from telemetry_nerd.datasets.db import open_duckdb
from telemetry_nerd.datasets.store import DatasetStore, Lineage
from telemetry_nerd.mcp.server import build_mcp
from telemetry_nerd.model.series import BUCKET_SCHEMA, SERIES_SCHEMA, FetchResult
from telemetry_nerd.model.time import TimeRange

from .fakes import NOW, make_service
from .test_mcp import call, text_of

MINUTE = 60_000


def _result(series_id: str) -> FetchResult:
    buckets = pa.table(
        {
            "ts_ms": [60_000, 120_000],
            "series_id": [series_id, series_id],
            "avg": [1.0, 2.0],
            "min": [1.0, 2.0],
            "max": [1.0, 2.0],
            "count": [1, 1],
        },
        schema=BUCKET_SCHEMA,
    )
    series = pa.table({"series_id": [series_id], "labels": ["{}"]}, schema=SERIES_SCHEMA)
    return FetchResult(buckets, series)


def _second_users(store: DatasetStore, cache: SeriesCache) -> dict[str, Callable[[], object]]:
    """Calls another thread makes while the first holds a transaction open."""
    return {
        "put_samples": lambda: store.put_samples(
            source="inline",
            expr="x",
            columns={"a": [1.0, 2.0]},
            lineage=Lineage(producer={"code_node": "inline"}),
        ),
        "put": lambda: store.put(
            source="vm",
            expr="b",
            rng=TimeRange(60_000, 120_000),
            step_ms=60_000,
            resolution_ms=60_000,
            result=_result("s2"),
        ),
        "cache_store": lambda: cache._store("q", 0, 120_000, _result("s3"), 1, True, None),
    }


def test_a_second_thread_waits_for_an_open_transaction_instead_of_failing(tmp_path, monkeypatch):
    for second in ("put_samples", "put", "cache_store"):
        with monkeypatch.context() as mp:
            _second_waits(tmp_path / second, mp, second)


def _second_waits(tmp_path, monkeypatch, second):
    tmp_path.mkdir()
    con = open_duckdb(tmp_path / "s.duckdb")
    ids = itertools.count(1)
    store = DatasetStore(con, lambda p: f"{p}{next(ids)}", clock=lambda: 7)
    cache = SeriesCache(con, clock=lambda: 7)
    inside, release = threading.Event(), threading.Event()
    real_upsert = store_mod.upsert_series

    def paused_upsert(c, series):
        # the first writer stops here, its transaction open, until the test lets it go
        if threading.current_thread().name == "first":
            inside.set()
            assert release.wait(10)
        real_upsert(c, series)

    monkeypatch.setattr(store_mod, "upsert_series", paused_upsert)
    errors: dict[str, BaseException] = {}

    def run(name: str, fn: Callable[[], object]) -> None:
        try:
            fn()
        except BaseException as e:  # noqa: BLE001 - reported by the assertion below
            errors[name] = e

    first = threading.Thread(
        target=run,
        name="first",
        args=(
            "first",
            lambda: store.put(
                source="vm",
                expr="a",
                rng=TimeRange(60_000, 120_000),
                step_ms=60_000,
                resolution_ms=60_000,
                result=_result("s1"),
            ),
        ),
    )
    first.start()
    assert inside.wait(10)
    other = threading.Thread(
        target=run, name="second", args=(second, _second_users(store, cache)[second])
    )
    other.start()
    # the second caller cannot finish while the first holds the connection: it waits
    other.join(0.3)
    assert other.is_alive(), f"second call did not wait: {errors.get(second)!r}"
    release.set()
    first.join(10)
    other.join(10)
    assert not first.is_alive() and not other.is_alive()
    assert errors == {}
    assert store.exists("d1")


def _calls() -> list[tuple[str, dict]]:
    """One round of mixed plot_data kinds, metric set included."""
    ts = [NOW - 2 * MINUTE, NOW - MINUTE, NOW]
    return [
        ("line", {"series": [{"label": "a", "ts": ts, "values": [1, 2, 3]}]}),
        ("qq", {"kind": "qq", "data": {"x": [1, 2, 3, 4], "y": [2, 3, 5, 9]}}),
        ("ccdf", {"kind": "ccdf", "data": [1, 2, 3, 5, 8, 13]}),
        ("heatmap", {"kind": "heatmap", "data": [[1, 2], [3, 4]]}),
        ("bar", {"kind": "bar", "data": [3, 1, 2], "labels": ["x", "y", "z"]}),
        ("ecdf", {"kind": "ecdf", "data": [4, 1, 3]}),
        (
            "set",
            {
                "set": [
                    {"name": "rate", "series": [{"label": "r", "ts": ts, "values": [1, 2, 1]}]},
                    {"name": "p99", "series": [{"label": "p", "ts": ts, "values": [9, 8, 7]}]},
                ]
            },
        ),
    ]


async def test_back_to_back_plot_data_while_the_ui_reads_panels(tmp_path):
    """21 plot_data calls, every kind three times (worker threads) while a reader thread, standing in for the UI's
    panel-data requests, reads every dataset it can see: every call succeeds."""
    svc = make_service(tmp_path)
    mcp = build_mcp(svc, "http://x")
    stop = threading.Event()
    reader_errors: list[BaseException] = []

    def ui_reader() -> None:
        while not stop.is_set():
            try:
                for meta in svc.datasets.list_metas():
                    if meta.representation == "samples":
                        svc.datasets.get_samples(meta.id)
                    elif meta.representation == "bucket_agg":
                        svc.datasets.get(meta.id)
            except BaseException as e:  # noqa: BLE001 - asserted below
                reader_errors.append(e)
                return

    reader = threading.Thread(target=ui_reader, daemon=True)
    reader.start()
    failures = []
    try:
        for i, (kind, args) in enumerate(itertools.islice(itertools.cycle(_calls()), 21)):
            r = await call(mcp, "plot_data", {"question": f"Call {i} ({kind})?", **args})
            if r.is_error:
                failures.append((i, kind, text_of(r)))
    finally:
        stop.set()
        reader.join(10)
    assert failures == []
    assert reader_errors == []
    assert len(json.loads(json.dumps(svc.datasets.list_metas(), default=str))) >= 21


def test_every_method_using_the_connection_holds_its_lock():
    """A method that reaches `self._con` without `@serialised` would race again."""
    trees = [ast.parse(inspect.getsource(module)) for module in (store_mod, cache_mod)]
    unguarded = [
        f"{cls.name}.{fn.name}"
        for tree in trees
        for cls in tree.body
        if isinstance(cls, ast.ClassDef)
        for fn in cls.body
        if isinstance(fn, ast.FunctionDef | ast.AsyncFunctionDef)
        and fn.name != "__init__"
        and "self._con" in ast.unparse(fn)
        and not any(ast.unparse(d) == "serialised" for d in fn.decorator_list)
    ]
    assert unguarded == []
