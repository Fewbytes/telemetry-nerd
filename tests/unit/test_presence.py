import asyncio

from telemetry_nerd.core.presence import PresenceRegistry


def _registry() -> PresenceRegistry:
    return PresenceRegistry(clock=lambda: 5_000)


def test_offline_hook_terminal_and_consumers_are_independent():
    reg = _registry()
    assert reg.status("claude") == "offline"
    assert not reg.live("claude")
    assert reg.snapshot("claude") == {"status": "offline", "mode": None, "since_ms": None}
    reg.connect("claude", "hook")
    assert reg.status("claude") == "terminal"
    assert reg.snapshot("claude") == {"status": "terminal", "mode": "hook", "since_ms": 5_000}
    assert reg.status("b") == "offline"


async def test_channel_bridges_go_live_when_ready_and_subscribers_hear_every_change():
    reg = _registry()
    q = reg.subscribe()
    conn = reg.connect("claude", "channel")
    assert reg.status("claude") == "terminal"  # session not observed yet
    assert reg.deliverer("claude") is None
    reg.update(conn, ready=True)
    assert reg.status("claude") == "live"
    assert reg.live("claude")
    assert reg.deliverer("claude") == conn
    reg.changed("claude")  # e.g. the cursor moved
    reg.disconnect(conn)
    assert reg.status("claude") == "offline"
    got = [await asyncio.wait_for(q.get(), 1) for _ in range(4)]
    assert got == ["claude"] * 4
    reg.unsubscribe(q)
    reg.disconnect(conn)  # idempotent
    # mode upgrade after the handshake
    hook = reg.connect("claude", "hook")
    assert q.empty()
    reg.update(hook, ready=True)
    assert reg.status("claude") == "terminal"
    reg.update(hook, mode="channel")
    assert reg.status("claude") == "live"
    # the most live bridge wins and the deliverer is the earliest live one
    reg = _registry()
    hook = reg.connect("claude", "hook")
    first = reg.connect("claude", "channel")
    second = reg.connect("claude", "channel")
    reg.update(second, ready=True)
    reg.update(first, ready=True)
    assert reg.snapshot("claude")["mode"] == "channel"
    assert reg.deliverer("claude") == first
    reg.disconnect(first)
    assert reg.deliverer("claude") == second
    reg.disconnect(second)
    assert reg.status("claude") == "terminal"
    assert hook in reg.connections("claude")


def test_service_presence_uses_the_service_clock(tmp_path):
    from tests.unit.fakes import make_service

    svc = make_service(tmp_path, clock=lambda: 777)  # not the wall clock (zek0.3)
    svc.presence.connect("claude", "hook")
    assert svc.presence.snapshot("claude")["since_ms"] == 777
