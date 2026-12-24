"""Each thread has its own DuckDB connection; none is shared across threads (kpa9, jesb).

Sync MCP tools run on anyio worker threads while the HTTP API reads panel data on the event loop.
Every store hands each thread its own cursor on the daemon's database (DuckDB's per-thread
connection), so a transaction, a registered view or a pending result never meets another thread's
statements. Writers do not wait for each other; two that touch the same rows conflict and the
later one retries its whole write.
"""

from __future__ import annotations

import ast
import inspect
import itertools
import json
import re
import threading
from collections.abc import Callable

import polars as pl
import pytest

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
    buckets = pl.DataFrame(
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
    series = pl.DataFrame({"series_id": [series_id], "labels": ["{}"]}, schema=SERIES_SCHEMA)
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


def _put(store: DatasetStore, expr: str, series_id: str) -> Callable[[], object]:
    return lambda: store.put(
        source="vm",
        expr=expr,
        rng=TimeRange(60_000, 120_000),
        step_ms=60_000,
        resolution_ms=60_000,
        result=_result(series_id),
    )


def test_each_thread_gets_its_own_connection(tmp_path):
    store = DatasetStore(open_duckdb(tmp_path / "s.duckdb"), lambda p: p, clock=lambda: 7)
    here = store._con
    assert store._con is here
    there: list[object] = []
    t = threading.Thread(target=lambda: there.append(store._con))
    t.start()
    t.join(10)
    assert there and there[0] is not here


def _while_first_holds_a_transaction(
    tmp_path, monkeypatch, second: Callable[[DatasetStore, SeriesCache], Callable[[], object]]
) -> tuple[DatasetStore, dict[str, BaseException], bool]:
    """Run `second` on another thread while a first thread's `put` (series s1) stops inside its
    open transaction. Returns the store, any errors, and whether `second` finished before the
    first was let go."""
    con = open_duckdb(tmp_path / "s.duckdb")
    ids = itertools.count(1)
    store = DatasetStore(con, lambda p: f"{p}{next(ids)}", clock=lambda: 7)
    cache = SeriesCache(con, clock=lambda: 7)
    inside, release = threading.Event(), threading.Event()
    real_upsert = store_mod.upsert_series

    def paused_upsert(c, series):
        # the first writer stops here once, its transaction open, until the test lets it go
        if threading.current_thread().name == "first" and not inside.is_set():
            inside.set()
            assert release.wait(10)
        real_upsert(c, series)

    monkeypatch.setattr(store_mod, "upsert_series", paused_upsert)
    errors: dict[str, BaseException] = {}

    def run(name: str, fn: Callable[[], object]) -> None:
        try:
            fn()
        except BaseException as e:  # noqa: BLE001 - reported by the assertions
            errors[name] = e

    first = threading.Thread(target=run, name="first", args=("first", _put(store, "a", "s1")))
    first.start()
    assert inside.wait(10)
    other = threading.Thread(target=run, name="second", args=("second", second(store, cache)))
    other.start()
    other.join(10)
    finished_first = not other.is_alive()
    release.set()
    first.join(10)
    other.join(10)
    assert not first.is_alive() and not other.is_alive()
    return store, errors, finished_first


SECOND_WRITERS: dict[str, Callable[[DatasetStore, SeriesCache], Callable[[], object]]] = {
    "put_samples": lambda store, _: (
        lambda: store.put_samples(
            source="inline",
            expr="x",
            columns={"a": [1.0, 2.0]},
            lineage=Lineage(producer={"code_node": "inline"}),
        )
    ),
    "put": lambda store, _: _put(store, "b", "s2"),
    "cache_store": lambda _, cache: (
        lambda: cache._store("q", 0, 120_000, _result("s3"), 1, True, None)
    ),
}


@pytest.mark.parametrize("second", sorted(SECOND_WRITERS))
def test_a_second_writer_does_not_wait_for_an_open_transaction(tmp_path, monkeypatch, second):
    store, errors, finished_first = _while_first_holds_a_transaction(
        tmp_path, monkeypatch, SECOND_WRITERS[second]
    )
    assert errors == {}
    assert finished_first, "the second writer waited for the first thread's transaction"
    assert store.exists("d1")


def test_writers_of_the_same_series_conflict_and_the_later_one_retries(tmp_path, monkeypatch):
    """Both insert series s1: the second commits first, so the first's commit conflicts on the
    key, and its whole put runs again instead of failing."""
    store, errors, finished_first = _while_first_holds_a_transaction(
        tmp_path, monkeypatch, lambda store, _: _put(store, "b", "s1")
    )
    assert errors == {}
    assert finished_first
    metas = store.list_metas()
    assert sorted(m.expr for m in metas) == ["a", "b"]
    assert store.series_count(metas[0].id) == 1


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


_WRITES = re.compile(r"\b(INSERT|UPDATE|DELETE)\b|upsert_series|transaction\(")


@pytest.mark.parametrize("module", [store_mod, cache_mod])
def test_every_method_that_writes_retries_on_conflict(module):
    """A write without `@write` would fail outright when another thread's write conflicts."""
    tree = ast.parse(inspect.getsource(module))
    unguarded = [
        f"{cls.name}.{fn.name}"
        for cls in tree.body
        if isinstance(cls, ast.ClassDef)
        for fn in cls.body
        if isinstance(fn, ast.FunctionDef | ast.AsyncFunctionDef)
        and _WRITES.search(ast.unparse(fn))
        and not any(ast.unparse(d) == "write" for d in fn.decorator_list)
    ]
    # _insert_meta only runs inside a caller's transaction, which retries as a whole
    assert unguarded == [] or unguarded == ["DatasetStore._insert_meta"]


def test_an_arrow_read_after_an_unfinished_result_on_the_same_thread(tmp_path):
    """duckdb 2.x refuses a relation while an `execute()` result is unfinished; a `fetchone()`
    leaves one so. `fetch_frame` finishes it first."""
    store = DatasetStore(open_duckdb(tmp_path / "s.duckdb"), lambda p: f"{p}1", clock=lambda: 7)
    _put(store, "a", "s1")()
    store._con.execute("SELECT * FROM range(10)").fetchone()
    _, result = store.get("d1")
    assert result.buckets.height == 2
