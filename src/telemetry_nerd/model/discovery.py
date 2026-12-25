"""What a source can tell us about its metrics (spec §4.1).

Everything here is a claim from one origin, the source's own metadata/APIs. Other origins
(source code, collector docs, knowledge packs) feed the catalog separately and may disagree.
"""

from __future__ import annotations

from typing import Literal

MetricType = Literal[
    "counter", "gauge", "histogram", "summary", "gaugehistogram", "info", "stateset"
]
HistogramKind = Literal["classic", "native"]
