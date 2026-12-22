"""The bar chart of a windowless sample dataset: caller columns, one value per row label.

One column is a plain bar chart (sorted descending); several columns are a grouped chart, one bar
series per column in the caller's label order so the same label sits at the same place in each."""

from __future__ import annotations


def sample_bar_payload(
    panel, meta, columns: dict[str, list[float | None]], row_labels: list[str]
) -> dict:
    """A `kind: "bar"` payload: per column its (label, value) rows, None = missing (no value)."""
    layer = panel.spec["layers"][0]
    bar = layer.get("bar") or {}
    intervals = bar.get("intervals") or {}

    def row(name: str, i: int, lab: str, v: float | None) -> dict:
        out: dict = {"label": lab, "value": v}
        iv = (intervals.get(name) or [None] * (i + 1))[i]
        if iv is not None:
            out["lo"], out["hi"] = iv
        return out

    series = [
        {
            "label": name,
            "rows": [
                row(name, i, lab, v) for i, (lab, v) in enumerate(zip(row_labels, columns[name]))
            ],
        }
        for name in layer["columns"]
    ]
    ratio = bar.get("baseline") == 1 and bar.get("scale") == "log"
    return {
        "kind": "bar",
        "panel": panel.to_dict(),
        "dataset": meta.to_dict(),
        "caveats": ["ratio_on_zero_baseline"] if bar.get("suspected_ratio") else [],
        "effective_step_ms": meta.step_ms,  # 0: no time axis
        "order": "descending" if len(series) == 1 else "given",
        "series": series,
        # "ratio": the caller declared the values ratios (graphing guide 3 'Ratio vs baseline')
        "scale": "ratio" if ratio else "linear",
    }
