"""Daemon side of every compute call (spec 2.6, 2.7): prefetch is done by the caller; here the
inputs are exported (`InputCache`), the lookups the sync half used to make are resolved into the
request's `ctx` (catalog facts, live siblings, ratio parts, earlier history, the operating
profile and its hourly history, the ancestors' metas), the request goes to the pool, and the
answer is post-processed: recorded statistics are stored, outputs are read back.

`RemotePanelCompute` is the panel seam (`core.panel_compute.PanelCompute`) over this client."""

from __future__ import annotations

import copy
import hashlib
import re
import threading
from collections import OrderedDict
from collections.abc import Callable, Iterable
from pathlib import Path
from typing import TYPE_CHECKING, Any

from telemetry_nerd.charts.spec import ChartSpec
from telemetry_nerd.compute import protocol as P
from telemetry_nerd.compute.inputs import InputCache
from telemetry_nerd.compute.pool import ComputePool
from telemetry_nerd.compute.view import read_frame_output, table_path
from telemetry_nerd.core.profiles import OperatingProfile, counts_apply, seasonal_wanted
from telemetry_nerd.datasets.store import DatasetMeta
from telemetry_nerd.exchange.tables import read_ipc
from telemetry_nerd.model.errors import NotFound
from telemetry_nerd.model.series import FetchResult
from telemetry_nerd.model.time import format_duration

if TYPE_CHECKING:
    from telemetry_nerd.core.service import TelemetryService
    from telemetry_nerd.workspace.store import Panel

_STRING = re.compile(r'"(?:[^"\\]|\\.)*"|\'(?:[^\'\\]|\\.)*\'|`[^`]*`')
_TOKEN = re.compile(r"[A-Za-z_:][A-Za-z0-9_:.]*")

#: tools with a longer deadline (spec 2.2)
LONG_DEADLINE_S = 600.0
#: answers kept per service (spec 1.3: compute keeps no state, so the daemon remembers): a panel
#: refresh or a repeated tool call on the same immutable inputs answers without a compute call
MEMO_ENTRIES = 256


class _Memo:
    """Answers by request: the method, its input ids, args, ctx and now_ms (inputs are immutable
    datasets, ctx names immutable handles). The value is kept encoded so every hit hands out a
    fresh copy; outputs are frames nobody mutates. Entries naming a deleted dataset are dropped."""

    def __init__(self, size: int = MEMO_ENTRIES) -> None:
        self.size = size
        self._lock = threading.Lock()
        self._d: OrderedDict[bytes, tuple[bytes, dict, list, frozenset[str]]] = OrderedDict()
        self.hits = 0

    def get(self, key: bytes):
        with self._lock:
            got = self._d.get(key)
            if got is None:
                return None
            self._d.move_to_end(key)
            self.hits += 1
        value, outputs, stats, _ = got
        return (
            P.decode_any(value),
            {k: (fr, copy.deepcopy(x)) for k, (fr, x) in outputs.items()},
            stats,
        )

    def put(self, key: bytes, value: Any, outputs: dict, stats: list, ids) -> None:
        with self._lock:
            self._d[key] = (P.encode(value), dict(outputs), stats, frozenset(ids))
            while len(self._d) > self.size:
                self._d.popitem(last=False)

    def off(self) -> None:
        """Remember nothing from now on (tests that patch a model in this process)."""
        with self._lock:
            self.size = 0
            self._d.clear()

    def forget(self, ids) -> None:
        gone = set(ids)
        with self._lock:
            for k in [k for k, v in self._d.items() if v[3] & gone]:
                del self._d[k]


def expr_tokens(expr: str) -> set[str]:
    """Every name an expression could look a metric up by (string literals removed): its
    identifiers, and the parts of a dotted field path."""
    out: set[str] = set()
    for t in _TOKEN.findall(_STRING.sub(" ", expr)):
        out.add(t)
        if "." in t:
            out.update(p for p in t.split(".") if p)
    return out


class RemoteCompute:
    def __init__(
        self, svc: TelemetryService, pool: ComputePool, cache: Callable[[], InputCache]
    ) -> None:
        self.svc = svc
        self.pool = pool
        self._make_cache = cache
        self._cache: InputCache | None = None
        self._lock = threading.Lock()
        self.memo = _Memo()

    @property
    def cache(self) -> InputCache:
        """Made on the first compute call: a daemon that never computes writes no scratch."""
        if self._cache is None:
            with self._lock:
                if self._cache is None:
                    self._cache = self._make_cache()
        return self._cache

    def forget(self, dataset_ids) -> None:
        self.memo.forget(dataset_ids)
        if self._cache is not None:
            self._cache.forget(dataset_ids)

    # --- context ---------------------------------------------------------------------------------
    def _names(self, meta: DatasetMeta, directory: Path) -> set[str]:
        names = set() if meta.code_node else expr_tokens(meta.expr)
        series = table_path(directory, meta.id, "series")
        if series.exists():
            import orjson

            for lab in read_ipc(series)["labels"].to_list():
                if (n := orjson.loads(lab).get("__name__")) is not None:
                    names.add(n)
        return names

    def _facts(self, metas: list[tuple[DatasetMeta, Path]]) -> dict:
        out: dict[str, dict[str, dict]] = {}
        for meta, d in metas:
            per = out.setdefault(meta.source, {})
            for name in self._names(meta, d):
                if name not in per:
                    f = self.svc.ws.catalog_facts(meta.source, name)
                    per[name] = {"unit": f.unit, "type": f.type,
                                 "unit_provenance": f.unit_provenance, "statistic": f.statistic}  # fmt: skip
        return out

    def _ancestors(self, metas: list[DatasetMeta], have: set[str]) -> dict[str, dict]:
        out: dict[str, dict] = {}
        todo = [p for m in metas for p in m.parents]
        while todo:
            pid = todo.pop()
            if pid in have or pid in out:
                continue
            try:
                pm = self.svc.datasets.meta(pid)
            except NotFound:
                continue
            out[pid] = pm.to_dict()
            todo += pm.parents
        return out

    def profile_wire(self, meta: DatasetMeta, *, hourly: bool = True) -> dict | None:
        """The cached operating profile of a dataset's expression, and its hourly history when a
        model reads it (seasonal shapes, profile counts), as `ctx.profile`."""
        p = self.svc.profiles.cached(meta.source, meta.expr)
        return None if p is None else self._profile_wire(p, hourly=hourly)

    def _profile_wire(self, p: OperatingProfile, *, hourly: bool) -> dict:
        handle = None
        if hourly and (seasonal_wanted(p) or counts_apply(p)):
            got = self.svc.profiles.hourly_result(p)
            if got is not None and got.buckets.height:
                handle = f"h-{p.id}-{p.computed_at_ms}"
                self.cache.ensure_frame(handle, got)
        return {"id": p.id, "json": p.model_dump(mode="json"), "hourly": handle}

    def diagnostics_ctx(self, dataset_id: str, ref: dict | None) -> tuple[list[str], dict]:
        """What SeriesDiagnostics.run looks up in the daemon's store, resolved (spec 1.3)."""
        diag = self.svc.diagnostics
        ref_ds = [r["dataset"] for r in ref["refs"]] if ref else []
        hist = None if ref else diag.history_of(dataset_id)
        sib_keys = [dataset_id, *ref_ds, *([hist] if hist else [])]
        siblings = {d: diag.sibling_of(d) for d in sib_keys}
        ratios = {d: diag.ratio_of(d) for d in [dataset_id, *ref_ds]}
        inputs = [*sib_keys, *(s for s in siblings.values() if s)]
        inputs += [x for r in ratios.values() if r for x in r]
        ctx = {
            "siblings": siblings,
            "ratios": {d: list(r) if r else None for d, r in ratios.items()},
            "history": {dataset_id: hist},
            "profile": self.profile_wire(self.svc.datasets.meta(dataset_id)),
        }
        return inputs, ctx

    # --- the call --------------------------------------------------------------------------------
    def call(
        self,
        method: str,
        inputs: Iterable[str],
        args: dict,
        *,
        ctx: dict | None = None,
        feature: str | None = None,
        deadline_s: float | None = None,
        frames: dict[str, FetchResult] | None = None,
        now_ms: int | None = None,
        parents: bool = False,
    ) -> tuple[Any, dict[str, tuple[FetchResult, dict]]]:
        """One compute call: returns its value and its outputs (read back, request dir gone)."""
        ids = list(dict.fromkeys(i for i in inputs if i))
        if parents:  # the judge reads a ratio's parts through its parents (verdict error_ratio)
            for did in list(ids):
                ids += [p for p in self.svc.datasets.meta(did).parents if p not in ids]
        dirs = {did: self.cache.ensure(did) for did in ids}
        metas = [(self.svc.datasets.meta(did), d) for did, d in dirs.items()]
        c = dict(ctx or {})
        c["facts"] = self._facts(metas)
        c["metas"] = self._ancestors([m for m, _ in metas], set(dirs))
        prof = c.get("profile")
        if prof and prof.get("hourly"):
            dirs[prof["hourly"]] = self.cache.path(prof["hourly"])
        key = None
        if not frames:
            key = hashlib.sha256(P.encode([method, sorted(dirs), args, c, now_ms])).digest()
            if (hit := self.memo.get(key)) is not None:
                value, outputs, stats = hit
                if stats:
                    self.svc.datasets.record_statistics(stats)
                return value, outputs
        req = self.cache.request_dir()
        try:
            for handle, fr in (frames or {}).items():
                dirs[handle] = self.cache.request_frame(req, handle, fr)
            params = {
                "inputs": {h: {"dir": str(d)} for h, d in dirs.items()},
                "out_dir": str(req / "out"),
                "now_ms": now_ms,
                "ctx": {k: v for k, v in c.items() if v is not None},
                "args": args,
            }
            res = self.pool.call(method, params, deadline_s=deadline_s, feature=feature)
            if res.statistics:
                self.svc.datasets.record_statistics(res.statistics)
            for n in res.notes:
                if n.startswith("facts_missed:"):
                    import logging

                    logging.getLogger(__name__).warning("compute %s: %s", method, n)
            outputs = {o.name: read_frame_output(Path(o.dir), o.name) for o in res.outputs}
        finally:
            self.cache.done(req)
        if key is not None:
            self.memo.put(key, res.value, outputs, res.statistics, dirs)
        return res.value, outputs

    # --- the ops ---------------------------------------------------------------------------------
    def spectrum_summary(self, dataset_id, top, min_period_ms, max_period_ms) -> dict:
        v, _ = self.call("spectrum.summary", [dataset_id], {
            "dataset": dataset_id, "top": top, "min_period_ms": min_period_ms,
            "max_period_ms": max_period_ms,
        }, feature="spectrum")  # fmt: skip
        return v

    def diagnostics_summary(self, dataset_id, start_ms=None, end_ms=None, ref=None, now_ms=None):
        inputs, ctx = self.diagnostics_ctx(dataset_id, ref)
        v, _ = self.call("diagnostics.summary", inputs, {
            "dataset": dataset_id, "start_ms": start_ms, "end_ms": end_ms, "ref": ref,
        }, ctx=ctx, feature="analyze", now_ms=now_ms)  # fmt: skip
        return v

    def seasonal_summary(self, dataset_id: str, cfg: dict) -> dict:
        meta = self.svc.datasets.meta(dataset_id)
        refs = [r["dataset"] for rs in cfg["refs"].values() for r in rs]
        v, _ = self.call("seasonal.summary", [dataset_id, *refs], {"dataset": dataset_id, "cfg": cfg},
                         ctx={"profile_period": self.svc._profile_periods(meta.source, meta.expr)},
                         feature="compare_seasonal")  # fmt: skip
        return v

    def seasonal_dist_judge(self, dataset_id: str, plan: dict, threshold) -> tuple[dict, dict]:
        ops = self.svc.seasonal_dist
        v, _ = self.call("seasonal_dist.compare", [dataset_id, *ops.datasets_of(plan)],
                         {"dataset": dataset_id, "plan": plan, "threshold": threshold},
                         feature="compare_seasonal")  # fmt: skip
        return v["out"], v["last"]

    def fleet_summary(self, dataset_id, by=None, scale="auto", normalise="none", band_window=None):
        v, _ = self.call("fleet.summary", [dataset_id], {
            "dataset": dataset_id, "by": by, "scale": scale, "normalise": normalise,
            "band_window": band_window,
        }, feature="fleet")  # fmt: skip
        return v

    def signal_filter(self, dataset_id: str, spec, reason: str):
        v, outs = self.call("signal.filter", [dataset_id], {
            "dataset": dataset_id, "kind": spec.kind, "period_ms": spec.period_ms,
            "period_hi_ms": spec.period_hi_ms, "reason": reason,
        }, feature="filter")  # fmt: skip
        result, _ = outs["filtered"]
        return self.svc.datasets.meta(dataset_id), result, {k: v[k] for k in ("derived", "summary")}

    def littles_summary(self, cfg: dict) -> dict:
        v, _ = self.call("littles.summary", list(cfg["datasets"].values()), {"cfg": cfg},
                         feature="check_littles_law", deadline_s=LONG_DEADLINE_S)  # fmt: skip
        return v

    def verdict_judge(self, job: dict) -> dict:
        from telemetry_nerd.core.verdict_ops import VerdictOps

        v, _ = self.call("verdict.judge", VerdictOps.job_datasets(job), {"job": job},
                         feature="binding_verdict", deadline_s=LONG_DEADLINE_S, parents=True)  # fmt: skip
        return v

    def profile_stats(self, result: FetchResult, **kw):
        from telemetry_nerd.analysis.profile import ProfileStats

        v, _ = self.call("profile.compute", [], {"history": "history", **kw},
                         frames={"history": result}, feature="operating_profile")  # fmt: skip
        return ProfileStats.model_validate(v)

    def profile_reference(self, meta: DatasetMeta, profile: OperatingProfile):
        prof = self._profile_wire(profile, hourly=False)
        got = self.svc.profiles.hourly_result(profile)
        if got is not None and got.buckets.height:
            prof["hourly"] = f"h-{profile.id}-{profile.computed_at_ms}"
            self.cache.ensure_frame(prof["hourly"], got)
        v, outs = self.call("profile.reference", [meta.id], {"dataset": meta.id},
                            ctx={"profile": prof}, feature="show_marginal")  # fmt: skip
        result, _ = outs["reference"]
        return result, v["label"]

    # --- panels ----------------------------------------------------------------------------------
    def panel_analysis(self, dataset_id: str, layer0: dict, width_px: int = 800) -> dict:
        mark = layer0["mark"]
        inputs, ctx = [dataset_id], None
        if mark == "spc":
            inputs, ctx = self.diagnostics_ctx(dataset_id, layer0.get("spc"))
        elif mark == "seasonal":
            cfg = layer0["seasonal"]
            inputs += [r["dataset"] for rs in cfg["refs"].values() for r in rs]
        elif mark == "littles":
            inputs += list(layer0["littles"]["datasets"].values())
        v, _ = self.call("panel.analysis", inputs,
                         {"dataset": dataset_id, "layer": layer0, "width_px": width_px},
                         ctx=ctx, feature=mark)  # fmt: skip
        return v


class RemotePanelCompute:
    """The compute features of a panel payload, through the compute process (t2e5.8, P1)."""

    def __init__(self, remote: RemoteCompute) -> None:
        self.remote = remote

    def analysis(self, panel: Panel, width_px: int) -> dict:
        return self.remote.panel_analysis(panel.dataset_ids[0], panel.spec["layers"][0], width_px)

    def filter(self, panel: Panel, meta, width_px: int, labels: dict) -> dict:
        sig = panel.spec.get("signal")
        if not sig or len(panel.dataset_ids) < 2 or not meta.derived:
            return {}  # signal_payload's own early return: no compute needed
        v, _ = self.remote.call("panel.filter", panel.dataset_ids[:2], {
            "panel": panel.to_dict(), "dataset": meta.id, "width_px": width_px, "labels": labels,
        }, feature="filter")  # fmt: skip
        return v

    def marginal(self, panel: Panel, meta) -> dict | None:
        spec = ChartSpec.model_validate(panel.spec)
        m = spec.marginal
        ref = spec.references.get(m.reference) if m else None
        if m is None or ref is None:
            return None
        inputs = [meta.id, ref.series, ref.dist, ref.dist_current]
        v, _ = self.remote.call("panel.marginal", inputs,
                                {"spec": panel.spec, "dataset": meta.id}, feature="marginal")  # fmt: skip
        return v

    def normal(self, meta, series: list[dict], step_ms: int, on: bool) -> dict:
        """The band when `on`; switched off, only whether it can be switched on (its profile is
        computed when it is, not before: computing it is itself compute)."""
        svc = self.remote.svc
        profile = svc.profiles.cached(meta.source, meta.expr)
        if not on and profile is None:
            return {"available": True, "label": "normal range (computed when switched on)"}
        window = format_duration(profile.window_ms) if profile else ""
        v, _ = self.remote.call("panel.normal", [], {
            "series": series, "step_ms": step_ms, "window": window,
            "profile": normal_wire(profile),
        }, feature="normal band")  # fmt: skip
        return v


def normal_wire(p) -> dict | None:
    """The part of an operating profile the normal band reads (`protocol.NormalProfile`)."""
    if p is None:
        return None
    return {
        "extremes": bool(p.extremes), "stale": bool(p.stale),
        "series": [{
            "labels": s.labels, "range": s.range.model_dump(mode="json"),
            "seasonal": None if s.seasonal is None else s.seasonal.model_dump(mode="json"),
        } for s in p.series],
    }  # fmt: skip
