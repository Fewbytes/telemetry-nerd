"""Fixture generator for evidence_discipline (run from the repo root:
uv run python rust/tn-model/tests/gen/gen_evidence.py)."""

import pathlib
import random
import sys

sys.path.insert(0, str(pathlib.Path(__file__).parent))
from common import enc, run, write

from telemetry_nerd.core import evidence_discipline as ED

r = random.Random(7)

VALUES = ["checkout", "quote", "payment", "product-catalog", "cart", "ad", "web-1", "frontend",
          "email", "default", "12", "a", "valkey-cart", "Checkout", "shipping", "api", "pod-7",
          "currency", "image-provider", "10.0.0.1:9090", "flagd", "kafka"]  # fmt: skip
TEXTS = [
    "errors on checkout rose",
    "PaymentService is slow",
    "the product catalog is slow",
    "productcatalog latency rose",
    "product_catalog p99 doubled",
    "get-quote failed",
    "the /api/checkout route fails",
    "see http://x/checkout",
    "unlike checkout, cart is slow",
    "rather than a slow shipping service, the quote service is slow",
    "a price quote was slow",
    "the quote service is slow",
    "service quote is slow",
    'service_name="quote" is slow',
    "service_name=~'quote' is slow",
    "'quote' is slow",
    "`email` drops",
    "email notifications lag",
    "the email service lags",
    "emails' service lags",
    "checkout's own latency was not checked",
    "checkout's own latency was not yet checked; cart is fine",
    "valkey-cart is down",
    "cart-service is down",
    "cart_service is down",
    "cart-services are down",
    "QuoteService is slow",
    "an ad is shown",
    "the ad service is slow",
    "ad-service slow",
    "pod web-1 restarts",
    "web-1 restarts",
    "web-12 restarts",
    "not on checkout",
    "was not seen on checkout",
    "not checkout",
    "Checkout errors",
    "CHECKOUT errors",
    "frontend->checkout calls fail",
    "(checkout) fails",
    '"checkout" fails',
    "checkout.",
    "checkout-",
    "checkout-x",
    "x-checkout",
    "the default source",
    "12 pods",
    "image provider is slow",
    "image-provider service slow",
    "the api gateway",
    "api service down",
    "pod-7 OOM",
    "10.0.0.1:9090 is down",
    "instance 10.0.0.1:9090 down",
    "kafka lag; currency fine",
    "flagd's pods restart",
    "the checkout\nservice",
    "service\ncheckout",
    "except for the checkout and cart services",
    "other than checkout",
    "instead of the checkout service",
    "checkout was not measured",
    "checkout is not checked",
]


def mentions_cases():
    out = []
    for t in TEXTS:
        for v in VALUES:
            out.append({"text": t, "value": v, "want": ED.mentions(t, v)})
    for _ in range(400):
        words = [
            r.choice(
                VALUES
                + [
                    "the",
                    "service",
                    "pod",
                    "not",
                    "unlike",
                    "-",
                    "/api/",
                    "'",
                    "`",
                    "was not checked",
                    "on",
                    ",",
                    "services",
                    "Service",
                    "_",
                    "rate",
                    "x",
                ]
            )
            for _ in range(r.randint(1, 7))
        ]
        sep = r.choice([" ", "", " ", "-"])
        t = sep.join(words)
        v = r.choice(VALUES)
        out.append({"text": t, "value": v, "want": ED.mentions(t, v)})
    return out


EXPRS = [
    'sum by (code) (rate(x{service="checkout"}[1m]))',
    "sum(rate(x[1m]))",
    'x{service=~"check.*"}',
    'sum(rate(a{service="checkout"}[1m])) / sum(rate(b[1m]))',
    'a{service="checkout"} or a{service="cart"}',
    'a{service="checkout"} / on (pod) b{service="checkout"}',
    'a{service="checkout"} / ignoring (service) b',
    "x",
    "rate(x[5m",
    'x{pod="web-1"} unless y',
    "1 + x",
    "count by (pod) (up)",
]
SERIES = [[], [{"service": "checkout"}], [{"service": "checkout"}, {"service": "cart"}],
          [{"pod": "web-1", "job": "api"}], [{"service": "quote", "pod": "q-1"}]]  # fmt: skip


def cover_json(c):
    return {"kind": c.kind, "values": sorted(c.values), "matchers": [str(m) for m in c.matchers],
            "via": list(c.via), "parts": [cover_json(p) for p in c.parts], "why": c.why}  # fmt: skip


def cover_cases():
    out = []
    for e in [*EXPRS, None]:
        for s in SERIES:
            for readable in (True, False):
                covers = ED.evidence_cover(e, s, readable)
                out.append({"expr": e, "series": s, "readable": readable,
                            "want": {lb: {"c": cover_json(c), "d": c.describe(lb),
                                          "checkout": c.covers("checkout"),
                                          "cart": c.covers("cart")}
                                     for lb, c in covers.items()}})  # fmt: skip
    return out


def fetched(d):
    return ED.Fetched(d["id"], d["expr"], d["source"], d["start_ms"], d["end_ms"], d["series"],
                      d["step_ms"])  # fmt: skip


def single_cases():
    base = {"id": "d1", "expr": "x", "source": "s", "start_ms": 1000, "end_ms": 5000,
            "series": [], "step_ms": 100}  # fmt: skip
    wit = [
        {**base, "id": "d2", "series": [{"service": "checkout"}]},
        {**base, "id": "d3", "expr": 'x{job="a"}', "series": [{"service": "checkout"}]},
        {**base, "id": "d4", "series": [{"service": "checkout"}, {"service": "cart"}]},
        {**base, "id": "d5", "start_ms": 1200, "series": [{"service": "checkout"}]},
        {**base, "id": "d6", "start_ms": 1050, "series": [{"service": "checkout", "pod": "p"}]},
        {**base, "id": "d7", "source": "t", "series": [{"service": "checkout"}]},
        {**base, "id": "d8", "expr": "y", "series": [{"service": "checkout"}]},
        {**base, "id": "d9", "series": [{"service": "checkout"}, {"pod": "x"}]},
    ]
    lis = [
        {"source": "s", "label": "service", "values": ["checkout"], "truncated": False,
         "start_ms": 0, "end_ms": 9000, "metric": None, "via": "entities(service)"},
        {"source": "s", "label": "pod", "values": ["p1", "p2"], "truncated": False,
         "start_ms": 0, "end_ms": 9000, "metric": "x_bucket", "via": "entities(pod)"},
        {"source": "s", "label": "job", "values": ["a"], "truncated": True,
         "start_ms": 0, "end_ms": 9000, "metric": None, "via": "entities(job)"},
        {"source": "s", "label": "namespace", "values": ["ns"], "truncated": False,
         "start_ms": 0, "end_ms": 9000, "metric": "y", "via": "entities(ns)"},
        {"source": "s", "label": "cluster", "values": ["c1"], "truncated": False,
         "start_ms": 2000, "end_ms": 9000, "metric": None, "via": "entities(cluster)"},
    ]  # fmt: skip
    out = []
    for pooled_expr in [
        "x",
        'x{job="a"}',
        "sum(x)",
        'x{service="checkout"}',
        "x_count",
        '{__name__=~"x"}',
    ]:
        for k in range(1, len(wit) + 1):
            for _ in range(3):
                ws = r.sample(wit, k)
                ls = r.sample(lis, r.randint(0, len(lis)))
                p = {**base, "expr": pooled_expr}
                got = ED.single_values(fetched(p), [fetched(w) for w in ws],
                                       [ED.Listing(**{**li, "values": tuple(li["values"])})
                                        for li in ls])  # fmt: skip
                out.append({"pooled": p, "others": ws, "listings": ls,
                            "want": {k2: [v[0], v[1]] for k2, v in got.items()}})  # fmt: skip
    return out


def known_cases():
    sbd = {"d1": [{"service": "checkout", "pod": "web-1", "le": "0.1"}, {"service": "default"}],
           "d2": [{"service": "cart", "instance": "10.0.0.1:9090", "job": "12"}],
           "d3": [{"namespace": "shop", "service": "x"}]}  # fmt: skip
    exprs = {"d1": 'x{service="checkout"}', "d4": 'sum(rate(y{service="quote",pod!="a"}[1m]))',
             "d5": "", "d6": 'a{job="api"} / b{job=~"x"}'}  # fmt: skip
    mexprs = {**exprs, "d7": "x_bucket + y_count", "d8": None}
    return [{"series": sbd, "exprs": exprs, "want": enc(ED.known_entities(sbd, exprs)),
             "metric_exprs": mexprs,
             "metrics": {k: sorted(ED.expr_metrics(v)) for k, v in mexprs.items()}}]  # fmt: skip


def claim_cases():
    known = ED.known_entities(
        {"d1": [{"service": "checkout"}], "d2": [{"service": "cart"}], "d3": [{"pod": "web-1"}],
         "d9": [{"service": "quote"}]},
        {"d4": 'x{service="payment"}', "d5": 'y{service="cart"}'},
    )  # fmt: skip
    metrics_of = {"d1": {"x"}, "d2": {"x"}, "d3": {"up"}, "d4": {"x"}, "d5": {"y"}, "d9": {"z"}}
    cov_sets = {
        "d1": ED.evidence_cover("x", [{"service": "checkout"}]),
        "d2": ED.evidence_cover("x", [{"service": "cart"}]),
        "dp": ED.evidence_cover("sum(x)", []),
        "du": ED.evidence_cover("rate(x[5m", []),
        "dw": ED.evidence_cover("sum(x)", [], single={"service": ("checkout", ["d1", "entities(service)"])}),
        "dm": ED.evidence_cover('sum(x{service=~"c.*"})', []),
    }  # fmt: skip
    claims = ["checkout errors rose", "checkout and cart errors rose", "web-1 restarts",
              "payment is slow", "nothing named", "quote service slow; cart fine",
              "the cart service is slow"]  # fmt: skip
    out = []
    keys = list(cov_sets)
    for claim in claims:
        for _ in range(6):
            dids = r.sample(keys, r.randint(1, 3))
            covers = {d: cov_sets[d] for d in dids}
            for sel_und in (None, "scope undetermined: scope.selector could not be read (x)"):
                for mo in (None, metrics_of):
                    cs = ED.check_claim(claim, covers, known, sel_und, mo)
                    out.append({"claim": claim, "dids": dids, "sel": sel_und, "mo": mo is not None,
                                "want": {**cs.to_dict(), "hint": cs.hint}})  # fmt: skip
    return out


def subject_cases():
    known = ED.known_entities({"d1": [{"service": "checkout"}]}, {"d2": 'x{pod="web-1"}'})
    metrics = {"http_requests_total", "x"}
    is_metric = lambda t: t in ("node_cpu_seconds_total", "a:b")
    out = []
    for st in ["checkout is slow", "http_requests_total rose.", "node_cpu_seconds_total: high",
               "a:b up", "x is high", "nothing", "cart"]:  # fmt: skip
        for sel in (
            None,
            'rate(node_cpu_seconds_total{pod="web-1"}[1m])',
            'y{service="cart"}',
            "x",
        ):
            out.append({"statement": st, "selector": sel,
                        "want": ED.subjects(st, known, metrics, is_metric, sel)})  # fmt: skip
    return out


def derive_cases():
    lookups = {
        ("d1", "mean"): {"special_cause"},
        ("d1", "sd"): {""},
        ("d1", "both"): {"special_cause", "common_cause"},
        ("d1", "none"): None,
    }
    out = []
    stats = [
        {"kind": "statistic", "dataset": "d1", "name": "mean", "value": 1.0, "method": "m"},
        {"kind": "statistic", "dataset": "d1", "name": "mean", "value": 1.0, "method": "m",
         "source": "special_cause"},
        {"kind": "statistic", "dataset": "d1", "name": "mean", "value": 1.0, "method": "a  long\n" * 30,
         "source": "common_cause"},
        {"kind": "statistic", "dataset": "d1", "name": "mean", "value": 1.0, "method": "m",
         "source": "undetermined"},
        {"kind": "statistic", "dataset": "d1", "name": "sd", "value": 1.0, "method": "m"},
        {"kind": "statistic", "dataset": "d1", "name": "sd", "value": 1.0, "method": "m",
         "source": "common_cause"},
        {"kind": "statistic", "dataset": "d1", "name": "both", "value": 1.0, "method": "m"},
        {"kind": "statistic", "dataset": "d1", "name": "both", "value": 1.0, "method": "m",
         "source": "special_cause"},
        {"kind": "statistic", "dataset": "d1", "name": "both", "value": 1.0, "method": "m",
         "source": "undetermined"},
        {"kind": "statistic", "dataset": "d1", "name": "none", "value": 1.0, "method": "m"},
        {"kind": "statistic", "dataset": "d1", "name": "none", "value": 3, "method": "m",
         "exact": True},
        {"kind": "statistic", "dataset": "d1", "name": "none", "value": 1.0, "method": "m",
         "source": "special_cause"},
        {"kind": "panel", "panel": "p1"},
        {"kind": "annotation", "annotation": "a1"},
    ]  # fmt: skip
    for _ in range(300):
        ev = r.sample(stats, r.randint(1, 4))
        res = run(ED.derive_sources, ev, lambda st: lookups.get((st["dataset"], st["name"])))
        out.append({"evidence": ev, "want": res})
    return out


def citable_cases():
    labelled = [
        {"kind": "statistic", "dataset": "d1", "name": "mean", "value": 1.5, "interval": [1, 2],
         "method": "word " * 40, "source": "common_cause", "params": {"window": "1h", "x": 1}},
        {"kind": "statistic", "dataset": "d2", "name": "shift", "value": 2.0, "exact": True,
         "method": "m", "source": "special_cause", "params": {}},
        {"kind": "statistic", "dataset": "d1", "name": "mean", "value": 1.5, "interval": [1, 2],
         "method": "dup", "source": "special_cause", "params": {"at": 5, "p": 0.1}},
        {"kind": "statistic", "dataset": "d3", "name": "z", "value": 3, "uncertainty_unknown": True,
         "method": "m3", "source": "measurement_system", "params": {"group": "g", "phase": 1}},
        {"kind": "statistic", "dataset": "d3", "name": "u", "value": 4.0, "interval": [3, 5],
         "method": "m4", "source": "undetermined", "params": {}},
        {"kind": "statistic", "dataset": "d4", "name": "w", "value": 5.0, "interval": [3, 5],
         "method": "m5", "source": "odd", "params": {}},
    ]  # fmt: skip
    out = []
    for _ in range(60):
        lab = r.sample(labelled, r.randint(0, len(labelled)))
        cited = r.sample(labelled[:3], r.randint(0, 2)) + [{"kind": "panel", "panel": "p1"}]
        lim = r.choice([1, 2, 5])
        stats = ED.citable_statistics(lab, cited, lim)
        out.append({"labelled": lab, "cited": cited, "limit": lim, "want": stats,
                    "hint": [ED.citable_hint(stats, True), ED.citable_hint(stats, False)]
                    if stats else None})  # fmt: skip
    return out


def support_cases():
    out = []
    for subj in ([], ['service="x"']):
        for ef in ([], ["f1"], ["f1", "f2"]):
            for rej in (set(), {"f1"}, {"f1", "f2"}):
                for others in ({}, {"h2": "refuted"}, {"h2": "proposed"}):
                    for alt in (None, " ", "ruled out x"):
                        out.append({"subject": subj, "ef": ef, "rej": sorted(rej), "others": others,
                                    "alt": alt, "want": ED.support_problems(
                                        "h1", "s", subj, ef, rej, others, alt)})  # fmt: skip
    return out


write("evidence_discipline", {
    "mentions": mentions_cases(),
    "cover": cover_cases(),
    "single": single_cases(),
    "known": known_cases(),
    "claim": claim_cases(),
    "subjects": subject_cases(),
    "derive": derive_cases(),
    "citable": citable_cases(),
    "support": support_cases(),
})  # fmt: skip
