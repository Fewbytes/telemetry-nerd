# /// script
# requires-python = ">=3.12"
# ///
"""Write kibana/saved-objects.ndjson: the access-logs data view, the lie 5 dashboard (a Lens
line chart of *Average of duration_ms* for checkout, Auto interval: the panel people build by
hand; spec §4 "Lie 5") and the Lab 3 logs view (a Discover search of checkout and payment
requests on a dashboard). Import with es-setup/kibana-import.sh.

    uv run deploy/workshop/kibana/make_saved_objects.py
"""

import json
from pathlib import Path

OUT = Path(__file__).resolve().parent / "saved-objects.ndjson"
DV = "nerdshop-access"

data_view = {
    "type": "index-pattern",
    "id": DV,
    "attributes": {
        "title": "nerdshop-access-*",
        "timeFieldName": "@timestamp",
        "name": "Nerd Shop access logs",
    },
    "references": [],
}

lens = {
    "type": "lens",
    "id": "lie-5-avg-latency",
    "attributes": {
        "title": "Checkout latency (average duration_ms)",
        "description": "Wrong on purpose (DevOpsDays workshop): 3% of requests take a slow path; the average barely moves.",
        "visualizationType": "lnsXY",
        "state": {
            "datasourceStates": {
                "formBased": {
                    "layers": {
                        "l1": {
                            "columnOrder": ["x", "y"],
                            "columns": {
                                "x": {
                                    "label": "@timestamp",
                                    "dataType": "date",
                                    "operationType": "date_histogram",
                                    "sourceField": "@timestamp",
                                    "isBucketed": True,
                                    "scale": "interval",
                                    "params": {
                                        "interval": "auto",
                                        "includeEmptyRows": True,
                                        "dropPartials": False,
                                    },
                                },
                                "y": {
                                    "label": "Average of duration_ms",
                                    "dataType": "number",
                                    "operationType": "average",
                                    "sourceField": "duration_ms",
                                    "isBucketed": False,
                                    "scale": "ratio",
                                    "params": {"emptyAsNull": True},
                                },
                            },
                            "incompleteColumns": {},
                        }
                    }
                }
            },
            "visualization": {
                "legend": {"isVisible": True, "position": "right"},
                "valueLabels": "hide",
                "fittingFunction": "Linear",
                "preferredSeriesType": "line",
                "layers": [
                    {
                        "layerId": "l1",
                        "layerType": "data",
                        "seriesType": "line",
                        "xAccessor": "x",
                        "accessors": ["y"],
                        "position": "top",
                        "showGridlines": False,
                    }
                ],
            },
            "query": {"query": 'service : "checkout"', "language": "kuery"},
            "filters": [],
        },
    },
    "references": [{"type": "index-pattern", "id": DV, "name": "indexpattern-datasource-layer-l1"}],
}

dashboard = {
    "type": "dashboard",
    "id": "lie-5-average-hides-tail",
    "attributes": {
        "title": "Lie 5 · Checkout latency from access logs",
        "description": "Wrong on purpose (DevOpsDays workshop). See the lie 5 slide.",
        "timeRestore": True,
        "timeFrom": "now-3d",
        "timeTo": "now",
        "panelsJSON": json.dumps(
            [
                {
                    "type": "lens",
                    "panelIndex": "p1",
                    "gridData": {"x": 0, "y": 0, "w": 48, "h": 18, "i": "p1"},
                    "embeddableConfig": {},
                    "panelRefName": "panel_p1",
                }
            ]
        ),
        "optionsJSON": json.dumps({"useMargins": True, "hidePanelTitles": False}),
        "kibanaSavedObjectMeta": {
            "searchSourceJSON": json.dumps(
                {"query": {"query": "", "language": "kuery"}, "filter": []}
            )
        },
    },
    "references": [{"type": "lens", "id": "lie-5-avg-latency", "name": "p1:panel_p1"}],
}

lab3_search = {
    "type": "search",
    "id": "lab-3-checkout-payment-requests",
    "attributes": {
        "title": "Lab 3 · Checkout and payment requests",
        "description": "Access logs of the Lab 3 incident's services (DevOpsDays workshop).",
        "columns": ["service", "pod", "route", "status", "duration_ms", "in_flight"],
        "sort": [["@timestamp", "desc"]],
        "kibanaSavedObjectMeta": {
            "searchSourceJSON": json.dumps(
                {
                    "query": {
                        "query": 'service : ("checkout" or "payment")',
                        "language": "kuery",
                    },
                    "filter": [],
                    "indexRefName": "kibanaSavedObjectMeta.searchSourceJSON.index",
                }
            )
        },
    },
    "references": [
        {
            "type": "index-pattern",
            "id": DV,
            "name": "kibanaSavedObjectMeta.searchSourceJSON.index",
        }
    ],
}

lab3_dashboard = {
    "type": "dashboard",
    "id": "lab-3-logs",
    "attributes": {
        "title": "Lab 3 · Nerd Shop logs",
        "description": "Checkout and payment access logs for the Lab 3 incident (DevOpsDays workshop).",
        "timeRestore": True,
        "timeFrom": "now-1h",
        "timeTo": "now",
        "panelsJSON": json.dumps(
            [
                {
                    "type": "search",
                    "panelIndex": "p1",
                    "gridData": {"x": 0, "y": 0, "w": 48, "h": 24, "i": "p1"},
                    "embeddableConfig": {},
                    "panelRefName": "panel_p1",
                }
            ]
        ),
        "optionsJSON": json.dumps({"useMargins": True, "hidePanelTitles": False}),
        "kibanaSavedObjectMeta": {
            "searchSourceJSON": json.dumps(
                {"query": {"query": "", "language": "kuery"}, "filter": []}
            )
        },
    },
    "references": [
        {"type": "search", "id": "lab-3-checkout-payment-requests", "name": "p1:panel_p1"}
    ],
}

# Lie 8, the payment release: deploy events (index nerdshop-deploys) drawn as markers on payment
# latency from the access logs, and the deploy log itself.
DEPLOYS = "nerdshop-deploys"
deploys_view = {
    "type": "index-pattern",
    "id": DEPLOYS,
    "attributes": {"title": DEPLOYS, "timeFieldName": "@timestamp", "name": "Nerd Shop deploys"},
    "references": [],
}


def _pct(col_id, pct):
    return {
        "label": f"p{pct} duration_ms",
        "dataType": "number",
        "operationType": "percentile",
        "sourceField": "duration_ms",
        "isBucketed": False,
        "scale": "ratio",
        "params": {"percentile": pct},
    }


release_lens = {
    "type": "lens",
    "id": "lab-payment-release-latency",
    "attributes": {
        "title": "Payment latency from access logs, with deploys",
        "description": "Median and p99 of payment duration_ms; markers are the deploy events.",
        "visualizationType": "lnsXY",
        "state": {
            "datasourceStates": {
                "formBased": {
                    "layers": {
                        "l1": {
                            "columnOrder": ["x", "p50", "p99"],
                            "columns": {
                                "x": {
                                    "label": "@timestamp",
                                    "dataType": "date",
                                    "operationType": "date_histogram",
                                    "sourceField": "@timestamp",
                                    "isBucketed": True,
                                    "scale": "interval",
                                    "params": {"interval": "auto", "includeEmptyRows": True},
                                },
                                "p50": _pct("p50", 50),
                                "p99": _pct("p99", 99),
                            },
                            "incompleteColumns": {},
                        }
                    }
                }
            },
            "visualization": {
                "legend": {"isVisible": True, "position": "right"},
                "valueLabels": "hide",
                "preferredSeriesType": "line",
                "layers": [
                    {
                        "layerId": "l1",
                        "layerType": "data",
                        "seriesType": "line",
                        "xAccessor": "x",
                        "accessors": ["p50", "p99"],
                    },
                    {
                        "layerId": "ann",
                        "layerType": "annotations",
                        "indexPatternId": DEPLOYS,
                        "ignoreGlobalFilters": True,
                        "annotations": [
                            {
                                "type": "query",
                                "id": "deploys",
                                "label": "Deploy",
                                "key": {"type": "point_in_time"},
                                "timeField": "@timestamp",
                                "filter": {
                                    "type": "kibana_query",
                                    "query": 'event : "deployment"',
                                    "language": "kuery",
                                },
                                "textVisibility": True,
                                "textField": "version",
                                "extraFields": ["service", "pod", "version", "previous_version"],
                                "color": "#9170B8",
                                "icon": "triangle",
                            }
                        ],
                    },
                ],
            },
            "query": {"query": 'service : "payment"', "language": "kuery"},
            "filters": [],
        },
    },
    "references": [
        {"type": "index-pattern", "id": DV, "name": "indexpattern-datasource-layer-l1"},
        {"type": "index-pattern", "id": DEPLOYS, "name": "xy-visualization-layer-ann"},
    ],
}

deploy_search = {
    "type": "search",
    "id": "lab-deploy-log",
    "attributes": {
        "title": "Deploy log",
        "description": "Rolling updates, one event per pod (DevOpsDays workshop, lie 8).",
        "columns": ["service", "pod", "previous_version", "version", "message"],
        "sort": [["@timestamp", "desc"]],
        "kibanaSavedObjectMeta": {
            "searchSourceJSON": json.dumps(
                {
                    "query": {"query": "", "language": "kuery"},
                    "filter": [],
                    "indexRefName": "kibanaSavedObjectMeta.searchSourceJSON.index",
                }
            )
        },
    },
    "references": [
        {
            "type": "index-pattern",
            "id": DEPLOYS,
            "name": "kibanaSavedObjectMeta.searchSourceJSON.index",
        }
    ],
}

release_dashboard = {
    "type": "dashboard",
    "id": "lab-payment-release",
    "attributes": {
        "title": "Lab · Payment release",
        "description": "Payment latency from the access logs with the deploy markers, and the deploy log.",
        "timeRestore": True,
        "timeFrom": "now-2d",
        "timeTo": "now",
        "panelsJSON": json.dumps(
            [
                {
                    "type": "lens",
                    "panelIndex": "p1",
                    "gridData": {"x": 0, "y": 0, "w": 48, "h": 16, "i": "p1"},
                    "embeddableConfig": {},
                    "panelRefName": "panel_p1",
                },
                {
                    "type": "search",
                    "panelIndex": "p2",
                    "gridData": {"x": 0, "y": 16, "w": 48, "h": 12, "i": "p2"},
                    "embeddableConfig": {},
                    "panelRefName": "panel_p2",
                },
            ]
        ),
        "optionsJSON": json.dumps({"useMargins": True, "hidePanelTitles": False}),
        "kibanaSavedObjectMeta": {
            "searchSourceJSON": json.dumps(
                {"query": {"query": "", "language": "kuery"}, "filter": []}
            )
        },
    },
    "references": [
        {"type": "lens", "id": "lab-payment-release-latency", "name": "p1:panel_p1"},
        {"type": "search", "id": "lab-deploy-log", "name": "p2:panel_p2"},
    ],
}

if __name__ == "__main__":
    objects = (
        data_view, lens, dashboard, lab3_search, lab3_dashboard,
        deploys_view, release_lens, deploy_search, release_dashboard,
    )  # fmt: skip
    OUT.write_text("".join(json.dumps(o) + "\n" for o in objects))
    print("wrote", OUT)
