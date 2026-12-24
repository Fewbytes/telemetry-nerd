import polars as pl

from telemetry_nerd.analysis.histogram import from_matrix, histogram_expr
from telemetry_nerd.catalog.relation_store import RelationStore
from telemetry_nerd.catalog.sample_store import SampleStore
from telemetry_nerd.catalog.store import CatalogStore, FamilyStore
from telemetry_nerd.core.events import EventLog
from telemetry_nerd.core.service import TelemetryService
from telemetry_nerd.core.workspace_service import WorkspaceService
from telemetry_nerd.datasets.cache import SeriesCache
from telemetry_nerd.datasets.db import open_duckdb
from telemetry_nerd.datasets.store import DatasetStore
from telemetry_nerd.model.discovery import Discovery
from telemetry_nerd.model.distribution import COLUMN_SCHEMA, DIST_SCHEMA, BucketScheme, DistResult
from telemetry_nerd.model.series import (
    BUCKET_SCHEMA,
    SERIES_SCHEMA,
    FetchResult,
    labels_json,
    series_id,
)
from telemetry_nerd.model.time import TimeRange
from telemetry_nerd.sources.registry import SourceRegistry
from telemetry_nerd.sources.spec import SourceSpec
from telemetry_nerd.workspace.db import open_workspace_db
from telemetry_nerd.workspace.graph import GraphStore
from telemetry_nerd.workspace.objects import ObjectStore
from telemetry_nerd.workspace.registry import WorkspaceRegistry
from telemetry_nerd.workspace.scope import ActiveWorkspace
from telemetry_nerd.workspace.store import WorkspaceStore

NOW = 6_000_000_000


class FakeSource:
    semantics = None
    query_language = "promql"

    def __init__(
        self,
        name="fake",
        n_series=2,
        resolution_ms=15_000,
        identity=None,
        values=None,
        cumulative=None,
        discovery=None,
    ):
        self.name = name
        self.identity = identity or f"fake|{name}|{resolution_ms}"
        self.n_series = n_series
        self.resolution_ms = resolution_ms
        self.calls = 0
        self.values = values or {}
        self.value_exprs: list[str] = []
        self.cumulative = cumulative or {"0.1": 90.0, "1": 99.0, "10": 100.0, "+Inf": 100.0}
        self.hist_selectors: list[str] = []
        self.discovery = discovery

    async def probe(self) -> dict:
        return {"reachable": True, "latency_ms": 0, "version": "fake"}

    async def discover(self) -> Discovery:
        return self.discovery or Discovery((), (), {}, None, 1.0, (), False)

    async def scrape_interval(self, selector: str, at_ms: int | None = None) -> int | None:
        return self.resolution_ms

    async def fetch(self, expr: str, rng: TimeRange, step_ms: int) -> FetchResult:
        self.calls += 1
        ts = list(range(rng.start_ms, rng.end_ms + 1, step_ms))
        labels = [{"instance": f"i{k}"} for k in range(self.n_series)]
        sids = [series_id(self.name, lb) for lb in labels]
        rows = [(t, sid, float(k + 1)) for k, sid in enumerate(sids) for t in ts]
        buckets = pl.DataFrame(
            {
                "ts_ms": [r[0] for r in rows],
                "series_id": [r[1] for r in rows],
                "avg": [r[2] for r in rows],
                "min": [r[2] - 0.5 for r in rows],
                "max": [r[2] + 0.5 for r in rows],
                "count": [max(1, step_ms // self.resolution_ms)] * len(rows),
            },
            schema=BUCKET_SCHEMA,
        )
        series = pl.DataFrame(
            {"series_id": sids, "labels": [labels_json(lb) for lb in labels]}, schema=SERIES_SCHEMA
        )
        return FetchResult(buckets, series)

    async def fetch_histogram(self, selector, by, rng, step_ms):
        self.calls += 1
        self.hist_selectors.append(selector)
        ts = range(rng.start_ms, rng.end_ms + 1, step_ms)
        result = [
            {
                "metric": {"instance": f"i{k}", "le": le},
                "values": [[t / 1000, str(c * (k + 1))] for t in ts],
            }
            for k in range(self.n_series)
            for le, c in self.cumulative.items()
        ]
        return from_matrix(self.name, result, expr=histogram_expr(selector, by, step_ms))

    async def fetch_values(self, expr: str, rng: TimeRange, step_ms: int) -> FetchResult:
        self.calls += 1
        self.value_exprs.append(expr)
        v = next((val for key, val in self.values.items() if key in expr), 1.0)
        ts = list(range(rng.start_ms, rng.end_ms + 1, step_ms))
        labels = [{"instance": f"i{k}"} for k in range(self.n_series)]
        sids = [series_id(self.name, lb) for lb in labels]
        rows = [(t, sid) for sid in sids for t in ts]
        buckets = pl.DataFrame(
            {
                "ts_ms": [r[0] for r in rows],
                "series_id": [r[1] for r in rows],
                "avg": [v] * len(rows),
                "min": [v] * len(rows),
                "max": [v] * len(rows),
                "count": [1] * len(rows),
            },
            schema=BUCKET_SCHEMA,
        )
        series = pl.DataFrame(
            {"series_id": sids, "labels": [labels_json(lb) for lb in labels]}, schema=SERIES_SCHEMA
        )
        return FetchResult(buckets, series)


class NonFiniteSource(FakeSource):
    """Emits NaN/Inf values (defense in depth: a source adapter that forgot to null them)."""

    async def fetch(self, expr: str, rng: TimeRange, step_ms: int) -> FetchResult:
        res = await super().fetch(expr, rng, step_ms)
        b = res.buckets
        n = b.height
        cols = {name: b[name].to_list() for name in b.columns}
        cols["avg"] = [float("nan")] * n
        cols["min"] = [float("-inf")] * n
        cols["max"] = [float("inf")] * n
        return FetchResult(pl.DataFrame(cols, schema=BUCKET_SCHEMA), res.series)


class PartialSource(FakeSource):
    async def fetch(self, expr: str, rng: TimeRange, step_ms: int) -> FetchResult:
        res = await super().fetch(expr, rng, step_ms)
        return FetchResult(res.buckets, res.series, partial=1)


def fake_factory(spec: SourceSpec) -> FakeSource:
    return FakeSource(name=spec.name, identity=f"fake|{spec.url}")


def make_service(
    tmp_path, source=None, clock=lambda: NOW, factory=fake_factory, kernels=None, runs_root=None
) -> TelemetryService:
    source = source or FakeSource()
    con = open_duckdb(":memory:")
    wcon = open_workspace_db(":memory:", clock)
    registry = WorkspaceRegistry(wcon, lambda prefix: workspace.next_id(prefix), clock)
    active = ActiveWorkspace(registry.active_id())
    workspace = WorkspaceStore(wcon, clock=clock, scope=active, registry=registry)
    datasets = DatasetStore(con, workspace.next_id, clock=clock)
    log = EventLog(wcon, clock=clock, scope=active)
    objects = ObjectStore(wcon, workspace.next_id, clock=clock, scope=active)
    sources = SourceRegistry(wcon, factory, clock=clock)
    if source.name == "fake":
        source.name = "default"  # dataset.source is looked up by registry name, as in production
    sources.attach("default", source)
    return TelemetryService(
        sources=sources,
        cache=SeriesCache(con, clock=clock),
        datasets=datasets,
        workspace=workspace,
        log=log,
        ws=WorkspaceService(
            workspace,
            objects,
            datasets,
            log,
            CatalogStore(wcon),
            RelationStore(wcon),
            SampleStore(wcon),
            FamilyStore(wcon),
            GraphStore(wcon, active),
            clock,
        ),
        active=active,
        registry=registry,
        data_dir=tmp_path,
        clock=clock,
        kernels=kernels,
        runs_root=runs_root,
    )


class FakeEsSource:
    """An Elasticsearch-like source (query_language es_dsl) serving fixed rows for service
    tests: fetch -> a varying documents-per-second line, fetch_values -> a percentile with n=40,
    fetch_histogram -> [0, 25) x30 and [25, 50) x10 per column (a linear scheme)."""

    semantics = None
    query_language = "es_dsl"

    def __init__(self, name: str = "es", resolution_ms: int = 15_000) -> None:
        self.name = name
        self.identity = f"fake-es|{name}|{resolution_ms}"
        self.resolution_ms = resolution_ms
        self.calls: list[tuple[str, str]] = []

    async def probe(self) -> dict:
        return {"reachable": True, "distribution": "elasticsearch", "version": "8.15.3"}

    async def discover(self) -> Discovery:
        return Discovery(
            (), (), {}, None, 1.0, ("cardinality_unavailable",), False, naming="fields"
        )

    async def scrape_interval(self, selector: str, at_ms: int | None = None) -> int | None:
        return None

    def _line(self, rng: TimeRange, step_ms: int, values, count: int) -> FetchResult:
        ts = list(range(rng.start_ms, rng.end_ms + 1, step_ms))
        vals = [values(i) for i in range(len(ts))]
        sid = series_id(self.name, {})
        buckets = pl.DataFrame(
            {"ts_ms": ts, "series_id": [sid] * len(ts), "avg": vals, "min": vals, "max": vals,
             "count": [count] * len(ts)},
            schema=BUCKET_SCHEMA,
        )  # fmt: skip
        series = pl.DataFrame(
            {"series_id": [sid], "labels": [labels_json({})]}, schema=SERIES_SCHEMA
        )
        return FetchResult(buckets, series)

    async def fetch(self, expr: str, rng: TimeRange, step_ms: int) -> FetchResult:
        self.calls.append(("fetch", expr))
        return self._line(rng, step_ms, lambda i: 2.0 + (i % 7) * 0.1, 1)

    async def fetch_values(self, expr: str, rng: TimeRange, step_ms: int) -> FetchResult:
        self.calls.append(("fetch_values", expr))
        return self._line(rng, step_ms, lambda i: 0.25, 40)

    async def fetch_histogram(self, selector, by, rng: TimeRange, step_ms: int) -> DistResult:
        self.calls.append(("fetch_histogram", selector))
        ts = list(range(rng.start_ms, rng.end_ms + 1, step_ms))
        sid = series_id(self.name, {})
        k = len(ts)
        rows = pl.DataFrame(
            {"ts_ms": ts * 2, "series_id": [sid] * (2 * k), "bucket_lo": [0.0] * k + [25.0] * k,
             "bucket_hi": [25.0] * k + [50.0] * k, "count": [30.0] * k + [10.0] * k},
            schema=DIST_SCHEMA,
        )  # fmt: skip
        cols = pl.DataFrame({"ts_ms": ts, "series_id": [sid] * k, "n": [40.0] * k},
                        schema=COLUMN_SCHEMA)  # fmt: skip
        series = pl.DataFrame(
            {"series_id": [sid], "labels": [labels_json({})]}, schema=SERIES_SCHEMA
        )
        return DistResult(rows, cols, series, BucketScheme("linear", width=25.0, offset=0.0),
                          selector, ("query_chosen_buckets",))  # fmt: skip
