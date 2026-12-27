"""A fixture Elasticsearch for the golden corpus (69ix.34, 69ix.47), mounted by promfixture at
`/es` (and behind its Grafana front door's `es` datasource proxy).

Serves the subset of the Elasticsearch API the daemon's ES source calls, over a fixed list of
seeded request-log documents anchored at the server's "now" (TN_TEST_NOW_MS freezes it):

* GET /                                   (version: 8.13.0)
* GET /<pattern>/_field_caps?fields=...   (the mapping below)
* POST /<pattern>/_search, POST /_msearch (size 0 searches with the aggregations the daemon
  builds: a date_histogram over terms/composite over one metric aggregation)

Query DSL: match_all, term, terms, range and bool (filter/must/must_not). Aggregations:
date_histogram (fixed_interval, offset, min_doc_count 0), terms, composite (terms sources),
value_count, sum, avg, min, max, stats, percentiles (linear interpolation, not ES's t-digest),
histogram and range. Anything else is a 400 the way Elasticsearch words a parsing error, so a
step that strays outside the subset fails loudly rather than reading as "no data".
"""

from __future__ import annotations

import fnmatch
import math
import operator
import random
import re
from collections.abc import Callable
from typing import Any

import orjson
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route

INDEX = "logs-golden"
TIME_FIELD = "@timestamp"
#: field -> Elasticsearch type (one index, so no mapping conflicts)
MAPPING = {
    TIME_FIELD: "date",
    "service": "keyword",
    "status": "long",
    "duration_ms": "double",
    "bytes": "long",
    "message": "text",
}
STEP_MS = 15_000
HOURS = 3
SERVICES = ("checkout", "cart")
Doc = dict[str, Any]


def documents(anchor_ms: int, hours: int = HOURS) -> list[Doc]:
    """One request per service every 15s over `hours` before `anchor_ms` (a whole minute): a
    seeded latency, a 500 roughly one request in 25 (more in the last half hour of checkout)."""
    rng = random.Random(7)
    anchor = anchor_ms // 60_000 * 60_000
    out: list[Doc] = []
    for t in range(anchor - hours * 3_600_000, anchor, STEP_MS):
        for i, svc in enumerate(SERVICES):
            late = svc == "checkout" and t >= anchor - 1_800_000
            fail = rng.random() < (0.2 if late else 0.04)
            dur = rng.lognormvariate(math.log(80 + 40 * i), 0.4) * (3 if fail else 1)
            out.append(
                {
                    TIME_FIELD: t,
                    "service": svc,
                    "status": 500 if fail else 200,
                    "duration_ms": round(dur, 3),
                    "bytes": 200 + rng.randrange(1800),
                    "message": f"{svc} request",
                }
            )
    return out


class EsError(Exception):
    def __init__(self, kind: str, reason: str, status: int = 400):
        super().__init__(reason)
        self.kind, self.reason, self.status = kind, reason, status

    def body(self) -> dict:
        cause = {"type": self.kind, "reason": self.reason}
        return {"error": {"root_cause": [cause], **cause}, "status": self.status}


def _interval_ms(text: str) -> int:
    m = re.fullmatch(r"(\d+)(ms|s|m|h|d)", str(text))
    if not m:
        raise EsError("illegal_argument_exception", f"failed to parse interval [{text}]")
    return (
        int(m.group(1))
        * {"ms": 1, "s": 1000, "m": 60_000, "h": 3_600_000, "d": 86_400_000}[m.group(2)]
    )


def _offset_ms(text: Any) -> int:
    if text in (None, ""):
        return 0
    s = str(text)
    sign = -1 if s.startswith("-") else 1
    return sign * _interval_ms(s.lstrip("+-"))


def _value(doc: Doc, field: str) -> Any:
    return doc.get(field.removesuffix(".keyword"))


def _matches(doc: Doc, q: dict) -> bool:
    if len(q) != 1:
        raise EsError("parsing_exception", f"query must hold one clause, got {sorted(q)}")
    ((kind, body),) = q.items()
    if kind == "match_all":
        return True
    if kind == "bool":

        def clauses(key: str) -> list[dict]:
            c = body.get(key) or []
            return c if isinstance(c, list) else [c]

        return (
            all(_matches(doc, c) for c in clauses("filter"))
            and all(_matches(doc, c) for c in clauses("must"))
            and not any(_matches(doc, c) for c in clauses("must_not"))
        )
    if kind in ("term", "terms"):
        ((field, want),) = body.items()
        if isinstance(want, dict):
            want = want.get("value")
        wants = want if kind == "terms" else [want]
        v = _value(doc, field)
        return any(v == w or str(v) == str(w) for w in wants)
    if kind == "range":
        ((field, r),) = body.items()
        v = _value(doc, field)
        if v is None:
            return False
        ops = {"gte": operator.ge, "gt": operator.gt, "lte": operator.le, "lt": operator.lt}
        return all(cmp(float(v), float(r[op])) for op, cmp in ops.items() if op in r)
    raise EsError("parsing_exception", f"unknown query [{kind}]")


def _numbers(docs: list[Doc], field: str) -> list[float]:
    return [float(v) for d in docs if isinstance(v := _value(d, field), int | float)]


def _percentile(xs: list[float], p: float) -> float | None:
    if not xs:
        return None
    xs = sorted(xs)
    k = (len(xs) - 1) * p / 100
    lo = math.floor(k)
    hi = min(lo + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def _metric(kind: str, params: dict, docs: list[Doc]) -> dict:
    field = params.get("field", "")
    xs = _numbers(docs, field)
    if kind == "value_count":
        return {"value": len([d for d in docs if _value(d, field) is not None])}
    if kind == "sum":
        return {"value": float(sum(xs))}
    if kind in ("avg", "min", "max"):
        if not xs:
            return {"value": None}
        return {"value": {"avg": sum(xs) / len(xs), "min": min(xs), "max": max(xs)}[kind]}
    if kind == "stats":
        if not xs:
            return {"count": 0, "min": None, "max": None, "avg": None, "sum": 0.0}
        return {
            "count": len(xs),
            "min": min(xs),
            "max": max(xs),
            "avg": sum(xs) / len(xs),
            "sum": float(sum(xs)),
        }
    if kind == "percentiles":
        return {"values": {f"{float(p)}": _percentile(xs, float(p)) for p in params["percents"]}}
    if kind == "histogram":
        width, off = float(params["interval"]), float(params.get("offset", 0))
        counts: dict[float, int] = {}
        for x in xs:
            k = math.floor((x - off) / width) * width + off
            counts[k] = counts.get(k, 0) + 1
        if not counts:
            return {"buckets": []}
        keys, k = [], min(counts)
        while k <= max(counts):
            keys.append(k)
            k += width
        return {"buckets": [{"key": k, "doc_count": counts.get(k, 0)} for k in keys]}
    if kind == "range":
        out = []
        for r in params["ranges"]:
            lo, hi = r.get("from", -math.inf), r.get("to", math.inf)
            b: dict[str, Any] = {"doc_count": sum(1 for x in xs if lo <= x < hi)}
            b.update({k: r[k] for k in ("from", "to") if k in r})
            out.append(b)
        return {"buckets": out}
    raise EsError("parsing_exception", f"Unknown aggregation type [{kind}]")


def _aggs(aggs: dict, docs: list[Doc]) -> dict:
    out = {}
    for name, body in aggs.items():
        sub = body.get("aggs") or body.get("aggregations") or {}
        kinds = [k for k in body if k not in ("aggs", "aggregations", "meta")]
        if len(kinds) != 1:
            raise EsError("parsing_exception", f"aggregation [{name}] must have one type")
        kind = kinds[0]
        params = body[kind]
        if kind == "date_histogram":
            out[name] = _date_histogram(params, sub, docs)
        elif kind == "terms":
            out[name] = _terms(params, sub, docs)
        elif kind == "composite":
            out[name] = _composite(params, sub, docs)
        else:
            if sub:
                raise EsError("aggregation_initialization_exception", f"[{kind}] takes no sub-aggs")
            out[name] = _metric(kind, params, docs)
    return out


def _date_histogram(params: dict, sub: dict, docs: list[Doc]) -> dict:
    width = _interval_ms(params.get("fixed_interval", ""))
    off = _offset_ms(params.get("offset"))
    groups: dict[int, list[Doc]] = {}
    for d in docs:
        t = int(_value(d, params["field"]))
        k = (t - off) // width * width + off
        groups.setdefault(k, []).append(d)
    if not groups:
        return {"buckets": []}
    buckets = []
    for k in range(min(groups), max(groups) + 1, width):
        members = groups.get(k, [])
        buckets.append({"key": k, "doc_count": len(members), **_aggs(sub, members)})
    return {"buckets": buckets}


def _terms(params: dict, sub: dict, docs: list[Doc]) -> dict:
    field, size = params["field"], int(params.get("size", 10))
    groups: dict[Any, list[Doc]] = {}
    for d in docs:
        if (v := _value(d, field)) is not None:
            groups.setdefault(v, []).append(d)
    order = sorted(groups.items(), key=lambda kv: (-len(kv[1]), str(kv[0])))
    top = order[:size]
    return {
        "doc_count_error_upper_bound": 0,
        "sum_other_doc_count": sum(len(m) for _, m in order[size:]),
        "buckets": [{"key": k, "doc_count": len(m), **_aggs(sub, m)} for k, m in top],
    }


def _composite(params: dict, sub: dict, docs: list[Doc]) -> dict:
    fields = []
    for src in params["sources"]:
        ((name, body),) = src.items()
        fields.append((name, body["terms"]["field"]))
    groups: dict[tuple, list[Doc]] = {}
    for d in docs:
        key = tuple(_value(d, f) for _, f in fields)
        if None not in key:
            groups.setdefault(key, []).append(d)
    size = int(params.get("size", 10))
    keys = sorted(groups, key=lambda k: tuple(str(x) for x in k))[:size]
    return {
        "buckets": [
            {
                "key": {n: k[i] for i, (n, _) in enumerate(fields)},
                "doc_count": len(groups[k]),
                **_aggs(sub, groups[k]),
            }
            for k in keys
        ]
    }


def search(docs: list[Doc], body: dict) -> dict:
    hits = [d for d in docs if _matches(d, body.get("query") or {"match_all": {}})]
    out: dict[str, Any] = {
        "took": 1,
        "timed_out": False,
        "_shards": {"total": 1, "successful": 1, "skipped": 0, "failed": 0},
        "hits": {"hits": []},
    }
    if aggs := body.get("aggs") or body.get("aggregations"):
        out["aggregations"] = _aggs(aggs, hits)
    return out


def field_caps(fields_param: str) -> dict:
    wanted = [f.strip() for f in fields_param.split(",") if f.strip()] or ["*"]
    out = {}
    for name, kind in MAPPING.items():
        if any(fnmatch.fnmatchcase(name, w) for w in wanted):
            out[name] = {
                kind: {
                    "type": kind,
                    "metadata_field": False,
                    "searchable": True,
                    "aggregatable": kind != "text",
                }
            }
    return {"indices": [INDEX], "fields": out}


def _known(pattern: str) -> bool:
    return any(fnmatch.fnmatchcase(INDEX, p.strip()) for p in pattern.split(","))


def create_app(docs: Callable[[], list[Doc]]) -> Starlette:
    def answer(handler):
        async def run(request: Request) -> Response:
            try:
                return JSONResponse(await handler(request))
            except EsError as e:
                return JSONResponse(e.body(), status_code=e.status)
            except (KeyError, TypeError, ValueError, orjson.JSONDecodeError) as e:
                err = EsError("parsing_exception", f"esfixture cannot read the request: {e!r}")
                return JSONResponse(err.body(), status_code=400)

        return run

    def index(request: Request) -> str:
        pattern = request.path_params["pattern"]
        if not _known(pattern):
            raise EsError("index_not_found_exception", f"no such index [{pattern}]", 404)
        return pattern

    async def root(request: Request) -> dict:
        return {
            "name": "esfixture",
            "cluster_name": "golden",
            "version": {"number": "8.13.0", "build_flavor": "default"},
            "tagline": "You Know, for Search",
        }

    async def caps(request: Request) -> dict:
        index(request)
        return field_caps(request.query_params.get("fields", "*"))

    async def one_search(request: Request) -> dict:
        index(request)
        return search(docs(), orjson.loads(await request.body() or b"{}"))

    async def msearch(request: Request) -> dict:
        lines = [ln for ln in (await request.body()).decode().splitlines() if ln.strip()]
        responses = []
        for head, body in zip(lines[::2], lines[1::2], strict=True):
            pattern = orjson.loads(head).get("index", "")
            if not _known(str(pattern)):
                err = EsError("index_not_found_exception", f"no such index [{pattern}]", 404)
                responses.append(err.body())
                continue
            try:
                responses.append({**search(docs(), orjson.loads(body)), "status": 200})
            except EsError as e:
                responses.append(e.body())
        return {"took": 1, "responses": responses}

    return Starlette(
        routes=[
            Route("/", answer(root), methods=["GET", "HEAD"]),
            Route("/_msearch", answer(msearch), methods=["POST"]),
            Route("/{pattern}/_field_caps", answer(caps), methods=["GET", "POST"]),
            Route("/{pattern}/_search", answer(one_search), methods=["GET", "POST"]),
        ]
    )
