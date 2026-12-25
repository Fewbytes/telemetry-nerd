"""check_littles_law end to end over a simulated source (czt.2)."""

import asyncio

import numpy as np

from .littles_sim import ARRIVALS, CONCURRENCY, LATENCY

ROLES = {"arrival_rate": ARRIVALS, "latency": LATENCY, "concurrency": CONCURRENCY}


def _run(svc, **kw):
    return asyncio.run(
        svc.check_littles_law(start="now-1h", end="now", window="5m", **{**ROLES, **kw})
    )


def test_an_empty_scrape_tile_is_an_increase_of_zero_not_missing_data():
    from telemetry_nerd.core.littles_ops import _fill_empty_tiles

    v = np.array([np.nan, 3.0, np.nan, 7.0, np.nan, np.nan, 2.0])
    n = np.array([0, 1, 0, 2, 0, 0, 1.0])
    c, _ = _fill_empty_tiles(v, n, gauge=False)
    g, gn = _fill_empty_tiles(v, n, gauge=True)
    # isolated gaps only: a leading gap and a two-tile gap stay missing
    assert np.array_equal(c, [np.nan, 3, 0, 7, np.nan, np.nan, 2], equal_nan=True)
    assert np.array_equal(g, [np.nan, 3, 3, 7, np.nan, np.nan, 2], equal_nan=True)
    assert np.array_equal(gn, n)  # no sample was read there
