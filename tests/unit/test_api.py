import json
import time

import pytest
from starlette.testclient import TestClient
from starlette.websockets import WebSocketDisconnect

from telemetry_nerd.api.app import create_app
from tests.unit.fakes import FakeSource, NonFiniteSource, make_service


def _app(service, **kw):
    """TestClient's Host is `testserver`; it is not an allowed host by default."""
    kw.setdefault("allowed_hosts", ["testserver", "127.0.0.1", "localhost", "[::1]"])
    return create_app(service, **kw)


@pytest.fixture
def client(tmp_path):
    with TestClient(_app(make_service(tmp_path))) as c:
        yield c


JSON = {"content-type": "application/json"}


def _until(predicate, timeout_s: float = 10.0) -> bool:
    """Poll a condition the server thread sets: a deadline, not a fixed number of sleeps."""
    deadline = time.monotonic() + timeout_s
    while not predicate():
        if time.monotonic() > deadline:
            return False
        time.sleep(0.01)
    return True


def make_panel(client, question="Is it stable?"):
    ds = client.post("/api/query", json={"expr": "up", "start": "now-2h", "end": "now-1h"}).json()
    return client.post("/api/show", json={"dataset": ds["dataset"], "question": question})


def test_query_show_list_data(client):
    assert [s["name"] for s in client.get("/api/sources").json()["sources"]] == ["default"]
    resp = make_panel(client)
    assert resp.status_code == 200
    panel = resp.json()["panel"]
    assert [p["id"] for p in client.get("/api/panels").json()] == [panel["id"]]
    data = client.get(f"/api/panels/{panel['id']}/data?width=200").json()
    assert len(data["series"]) == 2


def test_service_errors_map_to_status_codes(client):
    assert make_panel(client, question="").status_code == 400
    assert client.post("/api/show", json={"dataset": "nope", "question": "q?"}).status_code == 404
    assert client.get("/api/panels/p99/data").status_code == 404
    resp = client.post("/api/query", json={"expr": "up", "source": "nope"})
    assert resp.status_code == 400
    assert resp.json()["hint"]


def test_rejected_chart_is_422(tmp_path):
    # percentiles over the line budget cannot be summarised (14y): still refused
    src = FakeSource(n_series=9, values={"histogram_count": 250.0, "histogram_quantile": 0.4})
    with TestClient(_app(make_service(tmp_path, src))) as c:
        q = "histogram_quantile(0.9, sum by (le, instance) (rate(lat_bucket[5m])))"
        ds = c.post("/api/query", json={"expr": q, "start": "now-2h", "end": "now-1h"}).json()
        resp = c.post("/api/show", json={"dataset": ds["dataset"], "question": "Slow?"})
        assert resp.status_code == 422
        assert resp.json()["issues"][0]["rule"] == "series_budget"


def test_render_report_budget(client):
    def exceeded(**kw):
        body = {"panel_id": "p1", "render_ms": 20, "points": 400, "width_px": 400} | kw
        return client.post("/api/render-report", json=body).json()["budget_exceeded"]

    assert exceeded() is False
    assert exceeded(render_ms=250) is True
    assert exceeded(render_ms=5, points=5000) is True
    # a heatmap's budget is its area
    assert exceeded(points=2000, height_px=260) is False
    assert exceeded(points=400 * 260 // 8 + 1, height_px=260) is True


def test_budget_event_nests_report(tmp_path):
    service = make_service(tmp_path)
    queue = service.log.subscribe()
    with TestClient(_app(service)) as c:
        body = {"panel_id": "p1", "render_ms": 250, "points": 1, "width_px": 400, "type": "evil"}
        c.post("/api/render-report", json=body)
        # a non-string panel id is not a 500
        odd = {"panel_id": {"x": 1}, "render_ms": 250, "points": 1, "width_px": 400}
        assert c.post("/api/render-report", json=odd).status_code == 200
    ev = queue.get_nowait()
    assert (ev["type"], ev["object_id"], ev["actor"]) == ("render.budget_exceeded", "p1", "user")
    assert ev["payload"] == {"report": body}
    assert service.log.since(0)[-1].object_id is None


def test_websocket_receives_panel_created_and_unsubscribes(tmp_path):
    service = make_service(tmp_path)
    with TestClient(_app(service)) as c:
        with c.websocket_connect("/ws") as ws:
            make_panel(c)
            seen = []
            for _ in range(5):
                event = ws.receive_json()
                seen.append(event)
                if event.get("type") == "panel.created":
                    break
            assert _until(lambda: service.log.subscriber_count == 1)
        assert _until(lambda: service.log.subscriber_count == 0)
    assert any(e.get("type") == "panel.created" and e["object_id"] == "p1" for e in seen)


def test_bad_bodies_are_400_with_hint(client):
    for path, content in (
        ("/api/query", b"{not json"),
        ("/api/show", b"[1, 2]"),
        ("/api/render-report", b'"str"'),
    ):
        resp = client.post(path, content=content, headers=JSON)
        assert resp.status_code == 400 and resp.json()["hint"], path
    for path, body in (
        ("/api/query", {"expr": 5}),
        ("/api/show", {"dataset": "d1"}),
        ("/api/show", {"dataset": "x", "question": "q?", "mark": 3}),
    ):
        resp = client.post(path, json=body)
        assert resp.status_code == 400 and resp.json()["hint"], body


def _strict(resp):
    def boom(c):
        raise AssertionError(f"non-standard JSON constant {c}")

    return json.loads(resp.text, parse_constant=boom)


def test_non_finite_values_still_yield_valid_json(tmp_path):
    with TestClient(_app(make_service(tmp_path, NonFiniteSource()))) as c:
        resp = c.post("/api/query", json={"expr": "up", "start": "now-2h", "end": "now-1h"})
        assert resp.status_code == 200
        _strict(resp)
        panel = c.post("/api/show", json={"dataset": resp.json()["dataset"], "question": "q?"})
        pid = panel.json()["panel"]["id"]
        data = c.get(f"/api/panels/{pid}/data?width=200")
        assert data.status_code == 200
        body = _strict(data)
        assert body["series"][0]["avg"][0] is None
        assert "non_finite" in body["caveats"]


def test_serialization_error_is_not_reported_as_400(tmp_path):
    service = make_service(tmp_path)

    async def bad_query(*a, **k):
        return {"x": object()}  # not serializable: a server bug, not a client error

    service.query = bad_query  # type: ignore[method-assign]
    with TestClient(_app(service), raise_server_exceptions=False) as c:
        assert c.post("/api/query", json={"expr": "up"}).status_code == 500


def test_allowed_hosts_reject_foreign_and_rebinding_host_headers(tmp_path):
    service = make_service(tmp_path)
    with TestClient(create_app(service), base_url="http://evil.example") as c:
        assert c.get("/api/panels").status_code == 400
    for host in ("localhost:7070", "[::1]:7070"):
        with TestClient(create_app(service), base_url=f"http://{host}") as c:
            assert c.get("/api/panels").status_code == 200, host
    with TestClient(_app(service), base_url="http://rebind.evil:7070") as c:
        assert c.get("/api/panels").status_code == 400


def test_post_requires_json_content_type(client):
    for ctype in ("text/plain", None):
        headers = {"content-type": ctype} if ctype else {}
        resp = client.post("/api/query", content=b'{"expr": "up"}', headers=headers)
        assert resp.status_code == 415
        assert "application/json" in resp.json()["hint"]
    resp = client.post(
        "/api/query",
        content=b'{"expr": "up", "start": "now-2h", "end": "now-1h"}',
        headers={"content-type": "application/json; charset=utf-8"},
    )
    assert resp.status_code == 200


def test_websocket_origin_check(client):
    with (
        pytest.raises(WebSocketDisconnect) as exc,
        client.websocket_connect("/ws", headers={"origin": "http://evil.example"}),
    ):
        pass
    assert exc.value.code == 1008
    with client.websocket_connect("/ws", headers={"origin": "http://[::1]:7070"}):
        pass
    with client.websocket_connect("/ws"):
        pass


def test_websocket_since_replays_then_streams_live(tmp_path):
    service = make_service(tmp_path)
    service.log.append("system", "a", None, {})
    service.log.append("system", "b", None, {})
    with TestClient(_app(service)) as c:
        with c.websocket_connect("/ws?since=1") as ws:
            assert ws.receive_json()["seq"] == 2
            assert ws.receive_json()["kind"] == "presence"  # after the replay, before live events
            service.log.append("system", "c", None, {})
            assert ws.receive_json()["seq"] == 3
        with pytest.raises(WebSocketDisconnect), c.websocket_connect("/ws?since=abc"):
            pass


def test_websocket_replay_has_no_gap_beyond_one_batch(tmp_path, monkeypatch):
    service = make_service(tmp_path)
    log_type = type(service.log)
    since = log_type.since
    # replay reads in batches (the log's default limit); a tiny batch crosses several of them
    monkeypatch.setattr(log_type, "since", lambda self, seq, limit=4: since(self, seq, limit))
    for _ in range(13):
        service.log.append("system", "x", None, {})
    with TestClient(_app(service)) as c, c.websocket_connect("/ws?since=0") as ws:
        seqs = [ws.receive_json()["seq"] for _ in range(13)]
    assert seqs == list(range(1, 14))


async def test_mcp_over_streamable_http(live_daemon):
    import httpx
    from mcp import Client

    live_daemon.service.ws.ask("hello?", "user")
    async with Client(live_daemon.mcp_url) as client:
        r = await client.call_tool("workspace_get", {})
    assert not r.is_error
    brief = json.loads(r.content[0].text)  # type: ignore[union-attr]
    assert len(brief["open_threads"]) == 1
    async with httpx.AsyncClient() as http:
        r = await http.post(live_daemon.mcp_url, headers={"Host": "evil.example"}, json={})
    assert r.status_code in (400, 421)


def test_mcp_transport_security_allows_http_and_https_origins_for_each_host():
    from telemetry_nerd.api.app import mcp_transport_security

    sec = mcp_transport_security(["tn.example.com", "[::1]"])
    assert {"tn.example.com:*", "tn.example.com", "[::1]:*", "[::1]"} <= set(sec.allowed_hosts)
    for origin in (
        "http://tn.example.com",
        "https://tn.example.com",
        "https://tn.example.com:*",
        "https://[::1]",
        "http://[::1]:*",
    ):
        assert origin in sec.allowed_origins
    assert "https://evil.example" not in sec.allowed_origins


def test_distribution_routes(client):
    bad = client.post("/api/query-distribution", json={"selector": "x_bucket", "by": "instance"})
    assert bad.status_code == 400
    r = client.post(
        "/api/query-distribution",
        json={"selector": "x_bucket", "by": ["instance"], "start": "now-2h", "end": "now-1h"},
    )
    assert r.status_code == 200 and r.json()["summary"]["representation"] == "distribution"
    panel = client.post(
        "/api/show", json={"dataset": r.json()["dataset"], "question": "Distribution?"}
    ).json()["panel"]
    data = client.get(f"/api/panels/{panel['id']}/data?width=600").json()
    t = data["series"][0]["ts"][10]
    r = client.post(
        f"/api/panels/{panel['id']}/distribution", json={"start_ms": t - 120_000, "end_ms": t}
    )
    assert r.status_code == 200 and r.json()["panel"]["spec"]["layers"][0]["mark"] == "histogram"
    assert (
        client.post(f"/api/panels/{panel['id']}/distribution", json={"start_ms": "x"}).status_code
        == 400
    )


def test_compare_seasonal_route(client):
    assert client.post("/api/compare-seasonal", json={"dataset": "nope"}).status_code == 404
    ds = client.post("/api/query", json={"expr": "up", "start": "now-2h", "end": "now-1h"}).json()
    bad = client.post("/api/compare-seasonal", json={"dataset": ds["dataset"], "cycles": ["2d"]})
    assert bad.status_code == 400
    r = client.post("/api/compare-seasonal", json={"dataset": ds["dataset"], "cycles": ["1d"]})
    assert r.status_code == 200 and r.json()["schemes"] == {"1d": "7 cycles fetched"}


def test_panel_preview_and_rescope(client):
    pid = make_panel(client).json()["panel"]["id"]
    resp = client.post(
        f"/api/panels/{pid}/preview", json={"start": "now-3h", "end": "now", "width": 50}
    )
    assert resp.status_code == 200
    body = resp.json()
    assert "dataset" in body
    # bead geje: a renderable series payload, not just the aggregate summary — the preview
    # dataset is unattached to any panel, so this is the only way the UI can draw it.
    assert body["series"]
    assert body["effective_step_ms"] > 0
    assert body["start_ms"] < body["end_ms"]
    assert [p["id"] for p in client.get("/api/panels").json()] == [pid]  # nothing mutated
    resp = client.post(f"/api/panels/{pid}/rescope", json={"start": "now-3h", "end": "now"})
    assert resp.status_code == 200
    assert resp.json()["panel"]["id"] != pid
    resp = client.post("/api/panels/p999/preview", json={"start": "now-3h", "end": "now"})
    assert resp.status_code == 404
