"""Every run finds tn, pl and np bound (1w7), without a kernel."""

from telemetry_nerd.kernels import runtime


def test_provide_binds_tn_pl_np_unless_rebound():
    ns: dict = {"np": "mine"}
    runtime.provide(ns)
    assert ns["tn"].__name__ == "telemetry_nerd.tn"
    assert ns["pl"].__name__ == "polars"
    assert ns["np"] == "mine"  # the code's own binding wins


def test_provide_skips_modules_that_do_not_import(monkeypatch):
    monkeypatch.setattr(runtime, "PROVIDED", {"nope": "no_such_module_xyz", "np": "numpy"})
    ns: dict = {}
    runtime.provide(ns)
    assert "nope" not in ns and ns["np"].__name__ == "numpy"
