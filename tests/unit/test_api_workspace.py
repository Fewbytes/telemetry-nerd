import pytest
from starlette.testclient import TestClient
from starlette.websockets import WebSocketDisconnect

from telemetry_nerd.api.app import create_app
from telemetry_nerd.workspace.models import GroupRole
from tests.unit.fakes import NOW, make_service

HOSTS = ["testserver", "127.0.0.1", "localhost", "[::1]"]


@pytest.fixture
def service(tmp_path):
    return make_service(tmp_path)


@pytest.fixture
def client(service):
    with TestClient(create_app(service, allowed_hosts=HOSTS)) as c:
        yield c


def test_health(client, monkeypatch):
    from telemetry_nerd.api import app as app_module

    body = client.get("/api/health").json()
    assert body["ok"] is True
    assert body["version"]
    assert body["last_seq"] == 0
    # this repo is a git checkout in CI and in dev, so the real lookup succeeds there; only an
    # installed wheel / container without .git falls back to "unknown"
    assert body["commit"] and body["commit"] != "unknown"

    def no_git(*a, **k):
        raise FileNotFoundError("git not found")

    try:
        monkeypatch.setenv("TN_COMMIT", "abc1234")
        app_module._daemon_commit.cache_clear()
        assert client.get("/api/health").json()["commit"] == "abc1234"
        monkeypatch.delenv("TN_COMMIT")
        monkeypatch.setattr(app_module.subprocess, "run", no_git)
        app_module._daemon_commit.cache_clear()
        assert client.get("/api/health").json()["commit"] == "unknown"
    finally:
        app_module._daemon_commit.cache_clear()


def test_annotation_create_delete_and_snapshot(client):
    resp = client.post(
        "/api/annotations", json={"kind": "region", "t_start_ms": 5, "t_end_ms": 9, "label": "x"}
    )
    assert resp.status_code == 200
    ann = resp.json()
    snap = client.get("/api/workspace").json()
    assert [a["id"] for a in snap["annotations"]] == [ann["id"]]
    assert snap["last_seq"] >= 1
    assert client.post(f"/api/annotations/{ann['id']}/delete", json={}).status_code == 200
    events = client.get("/api/events?since=0").json()["events"]
    assert {e["actor"] for e in events} == {"user"}
    resp = client.post("/api/annotations", json={"kind": "region", "t_start_ms": 9, "t_end_ms": 5})
    assert resp.status_code == 422
    body = resp.json()
    assert body["issues"] and body["hint"] and body["error"]
    resp = client.post("/api/annotations", json={"kind": "point", "t_ms": 1, "bogus": 1})
    assert resp.status_code == 422


def test_hypothesis_status(client, service):
    h = service.ws.hypothesis_create("cpu saturation", "claude")
    resp = client.post(f"/api/hypotheses/{h.id}/status", json={"status": "refuted", "note": "n"})
    assert resp.status_code == 200
    assert resp.json()["status"] == "refuted"
    assert client.post("/api/hypotheses/h99/status", json={"status": "refuted"}).status_code == 404
    assert client.post(f"/api/hypotheses/{h.id}/status", json={"status": "x"}).status_code == 422


def _make_finding(client, service):
    ds = client.post("/api/query", json={"expr": "up", "start": "now-2h", "end": "now-1h"}).json()
    panel = client.post("/api/show", json={"dataset": ds["dataset"], "question": "q?"}).json()[
        "panel"
    ]
    scope = {
        "source": "default",
        "selector": "up",
        "time_range": {"start_ms": NOW - 7_200_000, "end_ms": NOW - 3_600_000},
        "step": "15s",
        "aggregation": "avg",
    }
    from telemetry_nerd.workspace.models import FindingIn

    f = service.ws.finding_create(
        FindingIn.model_validate(
            {"claim": "c", "scope": scope, "evidence": [{"kind": "panel", "panel": panel["id"]}]}
        ),
        "claude",
    )
    return f, panel


def test_finding_verdict(client, service):
    f, _ = _make_finding(client, service)
    assert (
        client.post(f"/api/findings/{f.id}/verdict", json={"verdict": "maybe"}).status_code == 422
    )
    resp = client.post(
        f"/api/findings/{f.id}/verdict", json={"verdict": "rejected", "comment": "no"}
    )
    assert resp.status_code == 200
    assert resp.json()["verdict"] == "rejected"


def test_panel_and_group_close_reopen(client, service):
    assert client.post("/api/panels/p99/close", json={}).status_code == 404
    pid = _seed_panel(client)
    assert [p["id"] for p in client.get("/api/panels").json()] == [pid]
    assert client.post(f"/api/panels/{pid}/close", json={}).status_code == 200
    assert client.get("/api/panels").json() == []
    snap = client.get("/api/workspace").json()
    assert [p["id"] for p in snap["closed_panels"]] == [pid]
    r = client.post(f"/api/panels/{pid}/reopen", json={})
    assert r.status_code == 200 and r.json()["closed"] is False
    assert [p["id"] for p in client.get("/api/panels").json()] == [pid]
    assert client.post(f"/api/panels/{pid}/reopen", json={}).status_code == 200  # no-op
    assert client.post("/api/panels/p99/reopen", json={}).status_code == 404

    g = service.ws.group_create(
        "claude",
        kind="metric_set",
        key="k",
        source="s",
        start_ms=1,
        end_ms=2,
        step_ms=1,
        basis="supplied",
        roles=[GroupRole(role="a", panel=pid, view="lines")],
    )
    assert client.post(f"/api/groups/{g.id}/close", json={}).status_code == 200
    assert client.get("/api/panels").json() == []
    r = client.post(f"/api/groups/{g.id}/reopen", json={})
    assert r.status_code == 200 and r.json()["closed"] is False
    assert [p["id"] for p in client.get("/api/panels").json()] == [pid]
    assert client.post("/api/groups/pg99/reopen", json={}).status_code == 404


def test_thread_message_focus(client):
    resp = client.post(
        "/api/threads",
        json={"text": "why?", "selection": {"start_ms": 1, "end_ms": 5}},
    )
    assert resp.status_code == 200
    tid = resp.json()["id"]
    msg = client.post(f"/api/threads/{tid}/messages", json={"text": "more"})
    assert msg.status_code == 200
    assert msg.json()["text"] == "more"
    assert client.post("/api/threads/t99/messages", json={"text": "x"}).status_code == 404
    assert client.post(f"/api/threads/{tid}/messages", json={"text": " "}).status_code == 400
    assert client.post("/api/focus", json={"start_ms": 1, "end_ms": 5}).json() == {"ok": True}
    assert client.post("/api/focus", json={"start_ms": 5, "end_ms": 1}).status_code == 422


def test_thread_then_claim_and_events_replay(client):
    client.post("/api/threads", json={"text": "what happened at noon?"})
    body = client.get("/api/events?since=0&limit=10").json()
    assert body["events"][0]["seq"] == 1
    assert body["last_seq"] == body["events"][-1]["seq"]
    assert client.get("/api/events?since=abc").status_code == 400
    claim = client.post("/api/channel/claim", json={"consumer": "claude"}).json()
    assert "what happened at noon?" in claim["content"]
    assert claim["meta"]["thread"] == "t1"
    assert claim["seqs"]
    assert client.post("/api/channel/claim", json={"consumer": "claude"}).json() == {
        "content": None
    }


def _status(client) -> dict:
    return client.get("/api/channel/status?consumer=claude").json()


def test_bridge_presence_and_delivery_ack(client):
    """Presence and dispatch logic: test_presence, test_channel_dispatch; here the socket."""
    assert _status(client) == {
        "channel_active": False,
        "status": "offline",
        "mode": None,
        "delivered_up_to": 0,
    }
    assert client.post("/api/channel/heartbeat", json={"consumer": "claude"}).status_code in (
        404,
        405,
    )
    client.post("/api/threads", json={"text": "asked before the handshake"})
    with client.websocket_connect("/ws/bridge?consumer=claude") as br:
        br.send_json({"type": "hello", "mode": "channel"})
        # Connected but not ready: terminal, and the hook may still deliver.
        assert _status(client)["status"] == "terminal"
        br.send_json({"type": "ready"})
        frame = br.receive_json()
        assert frame["type"] == "deliver"
        assert "asked before the handshake" in frame["content"]
        assert frame["meta"]["thread"] == "t1"
        status = _status(client)
        assert status["status"] == "live" and status["channel_active"]
        assert status["delivered_up_to"] == 0  # not acked yet
        # The hook is refused while a channel bridge is live.
        claim = client.post("/api/channel/claim", json={"consumer": "claude"}).json()
        assert claim == {"content": None, "live": True}
        br.send_json({"type": "ack", "up_to": frame["up_to"]})
        client.post("/api/threads/t1/messages", json={"text": "follow-up"})
        frame = br.receive_json()
        assert "follow-up" in frame["content"]
        assert _status(client)["delivered_up_to"] >= 1
    assert _status(client)["status"] == "offline"
    # a hook-mode bridge is terminal; upgrading to channel after the handshake makes it live
    with client.websocket_connect("/ws/bridge") as br:
        br.send_json({"type": "hello", "mode": "hook"})
        br.send_json({"type": "ready"})
        assert _status(client)["status"] == "terminal"
        br.send_json({"type": "mode", "mode": "channel"})
        assert _status(client)["status"] == "live"
    # frames before hello are refused
    with client.websocket_connect("/ws/bridge") as br:
        br.send_json({"type": "ready"})
        with pytest.raises(WebSocketDisconnect) as e:
            br.receive_json()
    assert e.value.code == 1003


def test_ui_socket_gets_presence_frames(client):
    with client.websocket_connect("/ws?since=0") as ui:
        first = ui.receive_json()
        assert first == {
            "kind": "presence",
            "status": "offline",
            "mode": None,
            "since_ms": None,
            "delivered_up_to": 0,
            "sessions": [],
        }
        with client.websocket_connect("/ws/bridge") as br:
            br.send_json({"type": "hello", "mode": "hook"})
            frame = ui.receive_json()
            assert frame["kind"] == "presence" and frame["status"] == "terminal"
            # the bridge's hello changed the session list the UI carries (dtk)
            sessions = frame["sessions"]
            assert [(s["consumer"], s["kind"], s["status"], s["mode"]) for s in sessions] == [
                ("claude", "claude", "terminal", "hook")
            ]
        frame = ui.receive_json()
        assert frame["kind"] == "presence" and frame["status"] == "offline"


def test_highlight_routes(client, service):
    pid = _seed_panel(client)
    r = client.post("/api/highlights", json={"object": pid, "note": "see this"})
    assert r.status_code == 200
    e = [x for x in service.ws.log.since(0) if x.type == "object.highlighted"][-1]
    assert e.actor == "user" and e.klass == "intentional"
    assert e.payload == {"note": "see this", "ttl_ms": None}
    client.post("/api/highlights", json={"object": pid})
    e = [x for x in service.ws.log.since(0) if x.type == "object.highlighted"][-1]
    assert e.klass == "ambient"
    assert client.post(f"/api/highlights/{pid}/clear", json={}).status_code == 200
    assert service.ws.log.since(0)[-1].type == "object.unhighlighted"
    assert client.post("/api/highlights", json={"object": "p99"}).status_code == 404
    assert client.post("/api/highlights", json={}).status_code == 400


def _seed_panel(client, expr="up"):
    ds = client.post("/api/query", json={"expr": expr, "start": "now-2h", "end": "now-1h"}).json()[
        "dataset"
    ]
    return client.post("/api/show", json={"dataset": ds, "question": "Up?"}).json()["panel"]["id"]


def test_panel_view_routes(client):
    """point size, y view, marginal, y context: each persists, validates, 404s."""
    pid = _seed_panel(client)
    r = client.post(f"/api/panels/{pid}/point-size", json={"size": "XL"})
    assert r.status_code == 200 and r.json()["spec"]["point_size"] == "XL"
    assert client.get(f"/api/panels/{pid}/data").json()["panel"]["spec"]["point_size"] == "XL"
    r = client.post(f"/api/panels/{pid}/point-size", json={"size": None})
    assert r.status_code == 200 and r.json()["spec"]["point_size"] is None
    assert client.post(f"/api/panels/{pid}/point-size", json={"size": "huge"}).status_code == 400
    assert client.post("/api/panels/p99/point-size", json={"size": "S"}).status_code == 404

    r = client.post(f"/api/panels/{pid}/y-view", json={"mode": "band", "lo": 1.0, "hi": 2.0})
    assert r.status_code == 200 and r.json()["spec"]["y"]["selected"]["mode"] == "band"
    assert client.post(f"/api/panels/{pid}/y-view", json={"mode": "meaningful"}).status_code == 400
    assert client.post(f"/api/panels/{pid}/y-view", json={"mode": 3}).status_code == 400
    assert client.post("/api/panels/p99/y-view", json={"mode": "zero"}).status_code == 404

    r = client.post(f"/api/panels/{pid}/marginal", json={"reference": "previous"})
    assert r.status_code == 200 and r.json()["spec"]["marginal"]["reference"] == "previous"
    assert (
        client.post(f"/api/panels/{pid}/marginal", json={"reference": "yesterday"}).status_code
        == 400
    )
    assert (
        client.post(f"/api/panels/{pid}/marginal", json={"reference": None}).json()["spec"][
            "marginal"
        ]
        is None
    )
    assert client.post("/api/panels/p99/marginal", json={"reference": "week"}).status_code == 404

    # show records the y context and it can be refreshed
    pid = _seed_panel(client, "tn_demo_latency_seconds")
    shown = client.get(f"/api/panels/{pid}/data").json()["panel"]
    ctx = shown["spec"]["y"]["context"]
    assert ctx is not None and ctx["natural_lo"] == 0.0 and ctx["bounds_origin"] == "rule"
    again = client.post(f"/api/panels/{pid}/y-context", json={})
    assert again.status_code == 200 and again.json()["spec"]["y"]["context"] is not None
    assert client.post("/api/panels/p99/y-context", json={}).status_code == 404


def test_health_says_whether_there_is_a_catalog(client, service):
    """t2e5.9: the UI hides the catalog pages and the metric card without one."""
    assert client.get("/api/health").json()["catalog"] is True
    service.catalog_enabled = False
    assert client.get("/api/health").json()["catalog"] is False
