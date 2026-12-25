"""PromQL-ish expression corpus: string literals of the unit tests plus seeded random ones."""

import ast
import pathlib
import random

ROOT = pathlib.Path(__file__).resolve().parents[4]
TESTS = [
    "test_exprkind.py",
    "test_merge_kind.py",
    "test_merge_kind_threading.py",
    "test_mergeability.py",
    "test_nonmergeable_uses.py",
    "test_observed.py",
    "test_histogram.py",
    "test_quantile_counts.py",
    "test_claim_scope.py",
    "test_family_query.py",
    "test_member_gaps.py",
    "test_query_series_interval.py",
    "test_outcome.py",
    "test_ycontext.py",
    "test_service_quantile.py",
]


def test_strings() -> list[str]:
    out = []
    for name in TESTS:
        p = ROOT / "tests/unit" / name
        if not p.exists():
            continue
        for node in ast.walk(ast.parse(p.read_text())):
            if (
                isinstance(node, ast.Constant)
                and isinstance(node.value, str)
                and len(node.value) < 400
            ):
                out.append(node.value)
    return list(dict.fromkeys(out))


METRICS = [
    "x",
    "x_bucket",
    "http_requests_total",
    "app_latency_p99",
    "req_duration_seconds_bucket",
    "req_duration_seconds_count",
    "req_duration_seconds_sum",
    "up",
    "node_cpu_seconds_total",
    "a:b:rate5m",
    "sum_x",
    "rate_total",
    "le",
    "by",
    "inf",
    "nan",
    "offset",
    "foo_p95",
    "_x",
    "x_total_bucket",
    "Ab9",
]
LABELS = [
    "job",
    "le",
    "vmrange",
    "instance",
    "pod",
    "status_code",
    "quantile",
    "service_name",
    "__name__",
    "region",
]
VALUES = [
    "a",
    "0.99",
    "a(b",
    "x)y",
    "q#1",
    "it's",
    'say "hi"',
    "a,b",
    "5..",
    "{}",
    "é",
    "a|b",
    ".*",
    "a.+",
    "[0-9]+",
    "\\d",
    "",
    " ",
    "x/y",
    "rate(",
    "[:alpha:]",
    "\\p{L}",
    "(?=a)",
    "a{2}",
]
WINDOWS = [
    "5m",
    "1m",
    "30s",
    "1h",
    "$__rate_interval",
    "1h30m",
    "250ms",
    "1h:1m",
    "5m:",
    "2d",
    "1w",
    "1y",
    "0s",
]
FUNCS_RANGE = [
    "rate",
    "increase",
    "irate",
    "delta",
    "deriv",
    "changes",
    "resets",
    "avg_over_time",
    "max_over_time",
    "min_over_time",
    "sum_over_time",
    "count_over_time",
    "last_over_time",
    "stddev_over_time",
    "present_over_time",
    "mad_over_time",
    "RATE",
    "Increase",
]
FUNCS_INSTANT = [
    "abs",
    "ceil",
    "sqrt",
    "exp",
    "histogram_count",
    "histogram_sum",
    "sgn",
    "ln",
    "vector",
    "label_replace",
    "absent",
    "scalar",
    "sort",
    "timestamp",
    "unknown_fn",
]
AGGS = [
    "sum",
    "avg",
    "max",
    "min",
    "count",
    "group",
    "stddev",
    "topk",
    "quantile",
    "count_values",
    "SUM",
    "median",
    "bottomk",
]
SPACES = [" ", "", "  ", "\n", "\t", "\xa0", "\x1c", " \n "]


def sp(r):
    return r.choice(SPACES) if r.random() < 0.3 else (" " if r.random() < 0.5 else "")


def quote(r, v):
    q = r.choice(['"', '"', "'", "`"])
    if q == "`":
        v = v.replace("`", "")
    elif q == '"':
        v = v.replace("\\", "\\\\").replace('"', '\\"')
    else:
        v = v.replace("\\", "\\\\").replace("'", "\\'")
    return f"{q}{v}{q}"


def selector(r, depth=0):
    name = r.choice(METRICS) if r.random() < 0.9 else ""
    if r.random() < 0.55 or not name:
        ms = []
        for _ in range(r.randint(0 if name else 1, 3)):
            if r.random() < 0.08:
                ms.append(quote(r, r.choice(["metric.name", "x"])))
                continue
            op = r.choice(["=", "=", "!=", "=~", "!~"])
            ms.append(f"{r.choice(LABELS)}{sp(r)}{op}{sp(r)}{quote(r, r.choice(VALUES))}")
        body = ("," + sp(r)).join(ms)
        if r.random() < 0.1:
            body += ","
        name = f"{name}{sp(r)}{{{body}}}"
    return name


def expr(r, depth=0):
    k = r.random()
    if depth > 3 or k < 0.18:
        s = selector(r)
        if r.random() < 0.1:
            s += f" offset {r.choice(['5m', '-1h', '1d'])}"
        if r.random() < 0.05:
            s += " @ start()"
        return s
    if k < 0.40:
        f = r.choice(FUNCS_RANGE)
        inner = selector(r) if r.random() < 0.85 else f"({expr(r, depth + 1)})"
        if f in ("quantile_over_time",):
            return f"{f}({r.choice(['0.9', '0.5'])}, {inner}[{r.choice(WINDOWS)}])"
        return f"{f}{sp(r)}({sp(r)}{inner}{sp(r)}[{r.choice(WINDOWS)}]{sp(r)})"
    if k < 0.58:
        a = r.choice(AGGS)
        mod = ""
        if r.random() < 0.6:
            ls = ", ".join(r.sample(LABELS, r.randint(0, 3)))
            mod = f"{r.choice(['by', 'without', 'BY', 'by'])}{sp(r)}({ls})"
        inner = expr(r, depth + 1)
        if a in ("topk", "bottomk", "quantile", "count_values"):
            inner = f"{r.choice(['5', '0.9', quote(r, 'v')])}, {inner}"
        if mod and r.random() < 0.35:
            return f"{a}{sp(r)}({inner}){sp(r)}{mod}"
        return f"{a}{sp(r)}{mod}{sp(r)}({inner})"
    if k < 0.68:
        q = r.choice(["0.9", "0.5", "0.99", "$q", "1", "0.95"])
        inner = expr(r, depth + 1)
        f = r.choice(
            ["histogram_quantile", "histogram_quantile", "quantile_over_time", "Histogram_Quantile"]
        )
        s = f"{f}({q},{sp(r)}{inner})"
        if r.random() < 0.2:
            s += f" {r.choice(['*', '/'])} {r.choice(['1000', '1e3', '2.5'])}"
        if r.random() < 0.1:
            s = f"1000 * {s}"
        return s
    if k < 0.80:
        op = r.choice(
            [
                "/",
                "*",
                "+",
                "-",
                "%",
                "^",
                "> ",
                "== ",
                "and",
                "or",
                "unless",
                "/ on(job)",
                "/ ignoring (le) group_left",
                "* bool",
                "atan2",
                ">= bool",
                "/ on (pod) group_right (x)",
            ]
        )
        left = (
            expr(r, depth + 1)
            if r.random() < 0.8
            else r.choice(["1", "2.5", "1e3", "-1", "0x1F", "Inf"])
        )
        right = (
            expr(r, depth + 1) if r.random() < 0.8 else r.choice(["1", "8", "1e-3", "1e+3", "100"])
        )
        return f"{left}{sp(r)}{op}{sp(r)}{right}"
    if k < 0.88:
        f = r.choice(FUNCS_INSTANT)
        inner = expr(r, depth + 1)
        if f == "label_replace":
            return f'label_replace({inner}, "dst", "$1", "src", "(.*)")'
        if f == "vector":
            return "vector(1)"
        return f"{f}({inner})"
    if k < 0.93:
        return f"({sp(r)}{expr(r, depth + 1)}{sp(r)})"
    if k < 0.96:
        return f"-{expr(r, depth + 1)}"
    return f"{expr(r, depth + 1)} # {r.choice(['note', 'a ( b', 'quote " x', ''])}\n"


def mutate(r, s):
    k = r.random()
    if not s:
        return s
    i = r.randrange(len(s))
    if k < 0.3:
        return s[:i] + s[i + 1 :]
    if k < 0.6:
        return s[:i] + r.choice("()[]{}\"'`#,/ *-+") + s[i:]
    return s[:i]


def corpus(n: int, seed: int = 7, mutated: float = 0.15) -> list[str]:
    r = random.Random(seed)
    out = test_strings()
    for _ in range(n):
        e = expr(r)
        if r.random() < mutated:
            e = mutate(r, e)
        out.append(e)
    return list(dict.fromkeys(out))


def shaped(n: int, seed: int = 5) -> list[str]:
    """Histogram/counter shapes the classifiers recognise (and near misses)."""
    r = random.Random(seed)
    out = []
    for _ in range(n):
        sel = selector(r)
        w = r.choice(["5m", "1m", "$__rate_interval", "1h", "5m:1m", "30s"])
        f = r.choice(["rate", "increase", "irate", "Rate"])
        core = f"{f}{sp(r)}({sel}[{w}])"
        for _ in range(r.randint(0, 3)):
            ls = ", ".join(r.sample(LABELS, r.randint(0, 3)))
            mod = r.choice(["by", "without", "by", "By"])
            if r.random() < 0.3:
                core = f"sum{sp(r)}({core}){sp(r)}{mod} ({ls})"
            elif r.random() < 0.8:
                core = f"sum {mod}{sp(r)}({ls}){sp(r)}({core})"
            else:
                core = f"sum({core})"
            if r.random() < 0.15:
                core = f"({core})"
        k = r.random()
        if k < 0.5:
            out.append(f"histogram_quantile({r.choice(['0.9', '0.99', '0.5'])}, {core})")
        elif k < 0.8:
            out.append(core)
        else:
            out.append(f"{core} / {r.choice(['2', core])}")
    return out
