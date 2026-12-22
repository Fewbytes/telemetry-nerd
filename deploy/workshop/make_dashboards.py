# /// script
# requires-python = ">=3.12"
# ///
"""Write the conventional Grafana dashboards, one per planted lie (spec §4, §5), into
grafana/provisioning/dashboards/json/. Built the way people usually build them: default
step, autoscaled axes, `avg by`, connect-nulls. Each panel description says it is wrong
on purpose.

    uv run deploy/workshop/make_dashboards.py
"""

import json
from pathlib import Path

OUT = Path(__file__).resolve().parent / "grafana/provisioning/dashboards/json"
DS = {"type": "prometheus", "uid": "nerdshop-vm"}


def panel(
    title, expr, desc, *, unit="short", legend="{{pod}}", span_nulls=False, minmax=None, calcs=None
):
    defaults = {
        "unit": unit,
        "custom": {
            "drawStyle": "line",
            "lineWidth": 1,
            "fillOpacity": 0,
            "showPoints": "never",
            "spanNulls": span_nulls,
        },
    }
    if minmax:
        defaults.update(minmax)
    return {
        "id": 1,
        "type": "timeseries",
        "title": title,
        "description": desc,
        "datasource": DS,
        "gridPos": {"x": 0, "y": 0, "w": 24, "h": 14},
        "targets": [
            {"refId": "A", "datasource": DS, "expr": expr, "legendFormat": legend, "range": True}
        ],
        "fieldConfig": {"defaults": defaults, "overrides": []},
        "options": {
            "legend": (
                {
                    "displayMode": "table",
                    "placement": "right",
                    "showLegend": True,
                    "calcs": calcs,
                    "sortBy": calcs[0].capitalize(),
                    "sortDesc": True,
                }
                if calcs
                else {"displayMode": "list", "placement": "bottom", "showLegend": True}
            ),
            "tooltip": {"mode": "multi", "sort": "desc"},
        },
    }


def dashboard(uid, title, p, time_from, tags):
    return {
        "uid": uid,
        "title": title,
        "tags": ["nerdshop", "wrong-on-purpose", *tags],
        "timezone": "utc",
        "schemaVersion": 41,
        "editable": False,
        "refresh": "",
        "time": {"from": time_from, "to": "now"},
        "panels": [p],
    }


WRONG = "This panel is wrong on purpose (DevOpsDays workshop). See the lie slide and Lab 3."

DASHBOARDS = [
    dashboard(
        "lie-1-cpu-rollup",
        "Lie 1 · Checkout CPU, 7 days",
        panel(
            "Checkout CPU, % of limit",
            'max by (pod) (rate(container_cpu_usage_seconds_total{container="checkout"}[$__rate_interval]))'
            ' / on (pod) max by (pod) (kube_pod_container_resource_limits{container="checkout",resource="cpu"})',
            WRONG
            + " Auto step over 7 days: each point averages ~10 min, so a 40 s saturation at 100% of the limit"
            " shows as ~31%, and the legend's Max agrees with the lie.",
            unit="percentunit",
            calcs=["max", "mean"],
        ),
        "now-7d",
        ["lie-1"],
    ),
    dashboard(
        "lie-2-dead-pod",
        "Lie 2 · Payment latency by service",
        panel(
            "Payment mean latency, avg by service",
            "avg by (service) ("
            '  rate(http_server_request_duration_seconds_sum{service="payment"}[$__rate_interval])'
            '/ rate(http_server_request_duration_seconds_count{service="payment"}[$__rate_interval]))',
            WRONG
            + " When a pod's exporter dies its series just ends; the average of the rest doesn't move, and connect-nulls hides the hole.",
            unit="s",
            legend="{{service}}",
            span_nulls=True,
        ),
        "now-2d",
        ["lie-2"],
    ),
    dashboard(
        "lie-3-autoscale",
        "Lie 3 · Frontend error ratio",
        panel(
            "Frontend error ratio",
            'sum(rate(http_server_requests_total{service="frontend",code=~"5.."}[1h]))'
            '/ sum(rate(http_server_requests_total{service="frontend"}[1h]))',
            WRONG
            + " The y-axis autoscales to the visible min and max, so a 0.20% to 0.21% step fills the panel.",
            unit="percentunit",
            legend="error ratio",
        ),
        "now-7d",
        ["lie-3"],
    ),  # 1h smoothing: the usual "make it less noisy" edit
    dashboard(
        "lie-4-p99-of-p99s",
        "Lie 4 · Checkout p99 latency",
        panel(
            "Checkout p99 latency",
            "avg by (service) (histogram_quantile(0.99, "
            'rate(http_server_request_duration_seconds_bucket{service="checkout"}[5m])))',
            WRONG
            + " A mean of per-pod p99s: every pod and every time step weighs the same, whatever its traffic. Nobody's p99.",
            unit="s",
            legend="{{service}} p99",
        ),
        "now-24h",
        ["lie-4"],
    ),
]


WRONG_LAB3 = (
    "Conventional on purpose (DevOpsDays workshop, Lab 3): averages and p99s of p99s, autoscaled"
    " axes, and a deploy marker that is easy to blame. Investigate with Telemetry Nerd instead."
)


def overview_panel(i, title, expr, *, unit, legend="{{service}}", desc=WRONG_LAB3):
    p = panel(title, expr, desc, unit=unit, legend=legend)
    p["id"] = i + 1
    p["gridPos"] = {"x": 12 * (i % 2), "y": 9 * (i // 2), "w": 12, "h": 9}
    return p


RATE = "[$__rate_interval]"
OVERVIEW_PANELS = [
    (
        "Requests / s by service",
        f"sum by (service) (rate(http_server_requests_total{RATE}))",
        "reqps",
    ),
    (
        "Error ratio by service",
        (
            f'sum by (service) (rate(http_server_requests_total{{code=~"5.."}}{RATE}))'
            f" / sum by (service) (rate(http_server_requests_total{RATE}))"
        ),
        "percentunit",
    ),
    (
        "p99 latency by service (avg of pod p99s)",
        (
            "avg by (service) (histogram_quantile(0.99, "
            f"rate(http_server_request_duration_seconds_bucket{RATE})))"
        ),
        "s",
    ),
    (
        "Mean latency by service",
        (
            f"avg by (service) (rate(http_server_request_duration_seconds_sum{RATE})"
            f" / rate(http_server_request_duration_seconds_count{RATE}))"
        ),
        "s",
    ),
    ("In-flight requests by service", "sum by (service) (http_server_active_requests)", "short"),
    (
        "CPU by service, % of limit (avg)",
        (
            f"avg by (service) (label_replace(rate(container_cpu_usage_seconds_total{RATE}),"
            ' "service", "$1", "container", "(.*)")'
            ' / on (pod) group_left max by (pod) (kube_pod_container_resource_limits{resource="cpu"}))'
        ),
        "percentunit",
    ),
]
# A real release (truth.json lie 8): the first time a (service, version) pair reports. Derived
# from nerdshop_build_info, so it marks every rollout the metrics saw, not a scripted minute.
RELEASES = {
    "name": "Releases",
    "datasource": DS,
    "enable": True,
    "iconColor": "purple",
    "expr": (
        "count by (service, version) (nerdshop_build_info)"
        " unless count by (service, version) (nerdshop_build_info offset 5m)"
    ),
    "step": "60s",
    "titleFormat": "Release {{service}} {{version}}",
    "textFormat": "first pod on {{version}}",
    "tagKeys": "service,version",
    "useValueForTime": False,
}

OVERVIEW = {
    **dashboard("nerdshop-overview", "Lab 3 · Nerd Shop overview", None, "now-3h", ["lab-3"]),
    "refresh": "1m",
    "panels": [
        overview_panel(i, title, expr, unit=unit)
        for i, (title, expr, unit) in enumerate(OVERVIEW_PANELS)
    ],
    "annotations": {
        "list": [
            {
                "name": "Deploys",
                "datasource": DS,
                "enable": True,
                "iconColor": "orange",
                # the red herring (truth.json lie 6): a cart rollout at :18 every hour
                "expr": 'label_set(minute() == 18, "service", "cart", "version", "v2.31.0")',
                "step": "60s",
                "titleFormat": "Deploy {{service}} {{version}}",
                "textFormat": "rolling update, 4/4 pods",
                "tagKeys": "service",
                "useValueForTime": False,
            },
            RELEASES,
        ]
    },
}
DASHBOARDS.append(OVERVIEW)

PAYMENT_Q = (
    "histogram_quantile({q}, sum by (le) (rate("
    'http_server_request_duration_seconds_bucket{{service="payment"}}[$__rate_interval])))'
)
release_panels = []
for i, (title, q) in enumerate((("Payment median latency", 0.5), ("Payment p99 latency", 0.99))):
    rp = panel(
        title,
        PAYMENT_Q.format(q=q),
        "Payment latency across all pods, with the release marker (DevOpsDays workshop, lie 8)."
        " Compare the distribution before and after the release with a q-q plot in Telemetry Nerd.",
        unit="s",
        legend=f"p{round(q * 100)}",
    )
    rp["id"] = i + 1
    rp["gridPos"] = {"x": 0, "y": 9 * i, "w": 24, "h": 9}
    release_panels.append(rp)
RELEASE_DASHBOARD = {
    **dashboard("payment-release", "Lab · Payment release", None, "now-2d", ["lie-8"]),
    "tags": ["nerdshop", "lie-8"],
    "panels": release_panels,
    "annotations": {"list": [RELEASES]},
}
DASHBOARDS.append(RELEASE_DASHBOARD)

if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    for d in DASHBOARDS:
        (OUT / f"{d['uid']}.json").write_text(json.dumps(d, indent=2) + "\n")
        print("wrote", d["uid"])
