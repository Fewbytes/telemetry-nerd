from telemetry_nerd.model.series import labels_json, series_id


def test_series_id_is_stable_and_order_independent():
    a = series_id("vm", {"job": "api", "instance": "a"})
    b = series_id("vm", {"instance": "a", "job": "api"})
    assert a == b
    assert len(a) == 16
    int(a, 16)  # hex


def test_series_id_depends_on_source():
    assert series_id("vm", {"x": "1"}) != series_id("prom", {"x": "1"})


def test_labels_json_is_canonical():
    assert labels_json({"b": "2", "a": "1"}) == '{"a":"1","b":"2"}'
