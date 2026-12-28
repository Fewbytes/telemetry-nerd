"""The golden comparer's normalisation and field-level tolerances (69ix.22)."""

from __future__ import annotations

from tests.blackbox.golden import Context, Tolerance, diff, normalize

CTX = Context("http://127.0.0.1:4567", "http://127.0.0.1:9999", "/tmp/tn-golden-x/data")


def test_normalize_strips_run_facts_and_rounds_float_noise():
    raw = {
        "url": "http://127.0.0.1:4567/#/panel/p1",
        "source": "http://127.0.0.1:9999/api/v1/query",
        "path": "/tmp/tn-golden-x/data/runs/c1/out.parquet",
        "duration_ms": 12.5,
        "id": "op-6f1e2d3c-1111-2222-3333-444455556666",
        "mean": 0.1 + 0.2,
        "nan": float("nan"),
        "text": '{"panel": "p1", "elapsed_ms": 3}',
    }
    out = normalize(raw, CTX)
    assert out["url"] == "<daemon>/#/panel/p1"
    assert out["source"] == "<source>/api/v1/query"
    assert out["path"] == "<data_dir>/runs/c1/out.parquet"
    assert out["duration_ms"] == "<volatile>"
    assert out["id"] == "op-<uuid>"
    assert out["mean"] == 0.3
    assert out["nan"] == "NaN"
    assert out["text"] == {"$json": {"panel": "p1", "elapsed_ms": "<volatile>"}}


def test_diff_is_exact_for_non_numbers_and_tolerant_for_floats():
    want = {"verdict": "stable", "n": 3, "mean": 1.0, "xs": [1.0, 2.0]}
    assert diff("main/a", want, dict(want), []) == []
    assert diff("main/a", want, {**want, "verdict": "noisy"}, []) == [
        '$.verdict: "noisy" != "stable"'
    ]
    assert diff("main/a", want, {**want, "n": 4}, []) == ["$.n: 4 != 3"]
    assert diff("main/a", want, {**want, "mean": 1.0 + 1e-12}, []) == []
    assert diff("main/a", want, {**want, "mean": 1.001}, [])  # beyond the default rel 1e-9
    loose = [Tolerance("main/*", "$.mean", rel=1e-2, why="summation order")]
    assert diff("main/a", want, {**want, "mean": 1.001}, loose) == []
    assert diff("main/b", want, {"verdict": "stable", "n": 3, "mean": 1.0}, []) == [
        "$.xs: missing (want [1.0, 2.0])"
    ]
    ignore = [Tolerance("main/b", "$.xs", ignore=True, why="not reproduced yet")]
    assert diff("main/b", want, {"verdict": "stable", "n": 3, "mean": 1.0}, ignore) == []
    assert diff("main/a", want, {**want, "xs": [1.0]}, [])[0] == "$.xs: length 1 != 2"
    assert diff("main/a", {"k": 1}, {"k": True}, [])  # a bool is not a number


def test_canonical_ids_accept_a_consistent_renaming_only():
    d73, d74, p9 = "d_06drpx0r019n3v0a", "d_06drpx0r019n3v0b", "p_06drpx0r019n3v0c"
    want = {"roles": {"duration": {"dataset": d73}, "errors": {"dataset": d74}},
            "url": f"<daemon>/#/panel/{p9}"}  # fmt: skip
    swapped = {"roles": {"duration": {"dataset": d74}, "errors": {"dataset": d73}},
               "url": f"<daemon>/#/panel/{p9}"}  # fmt: skip
    rule = [Tolerance("main/binding_verdict", "$", canonical_ids=True, why="concurrent fetches")]
    assert diff("main/binding_verdict", want, swapped, []) != []
    assert diff("main/binding_verdict", want, swapped, rule) == []
    same_id_twice = {"roles": {"duration": {"dataset": d74}, "errors": {"dataset": d74}},
                     "url": f"<daemon>/#/panel/{p9}"}  # fmt: skip
    assert diff("main/binding_verdict", want, same_id_twice, rule) != []


def test_tolerance_paths_match_brackets_literally():
    """69ix.58: `[0]` in a rule's path is item 0, not an fnmatch character class."""
    rule = Tolerance("main/*", "$.content[0].series[*].mean", rel=1e-3, why="t")
    want = {"content": [{"series": [{"mean": 1.0}, {"mean": 2.0}]}, {"series": [{"mean": 1.0}]}]}
    got = {
        "content": [
            {"series": [{"mean": 1.0001}, {"mean": 2.0002}]},
            {"series": [{"mean": 1.0001}]},
        ]
    }
    assert diff("main/a", want, got, [rule]) == [
        "$.content[1].series[0].mean: 1.0001 != 1.0 (rel 1e-09, abs 1e-12)"
    ]
    ignore = Tolerance("main/*", "$.content[0]", ignore=True, why="t")
    assert (
        diff("main/a", [0], [1], [])
        and diff("main/a", {"content": [0]}, {"content": [1]}, [ignore]) == []
    )
