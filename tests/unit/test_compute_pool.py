"""The compute worker pool (spec 2.2-2.5): handshake, version checks, crash, timeout, cancel,
crash loop and concurrency, against real worker processes (`compute_testworker.py`)."""

from __future__ import annotations

import os
import signal
import sys
import threading
import time
from pathlib import Path

import pytest

from telemetry_nerd.compute import pool as pool_mod
from telemetry_nerd.compute.pool import Cancelled, ComputePool, PoolConfig
from telemetry_nerd.core.panel_compute import ComputeUnavailable

WORKER = Path(__file__).with_name("compute_testworker.py")


def make_pool(tmp_path, env=None, **kw) -> ComputePool:
    cfg = PoolConfig(
        command=[sys.executable, str(WORKER)], log_path=tmp_path / "compute.log",
        extra_env=env or {}, **kw,
    )  # fmt: skip
    return ComputePool(cfg)


@pytest.fixture
def pool(tmp_path):
    p = make_pool(tmp_path)
    yield p
    p.close()


def call(p, method, deadline_s=None, cancel=None, **args):
    params = {"inputs": {}, "args": args}
    return p.call(method, params, deadline_s=deadline_s, cancel=cancel, feature=method).value


def test_hello_then_calls_reuse_one_warm_worker(pool):
    a = call(pool, "test.pid")["pid"]
    b = call(pool, "test.pid")["pid"]
    assert a == b and pool.spawned == 1
    st = pool.status()
    assert st.state == "ready" and st.workers == 1 and st.version and st.python


def test_unknown_method_and_bad_args_are_errors_not_crashes(pool):
    with pytest.raises(pool_mod.ComputeInternalError):
        call(pool, "no.such")
    with pytest.raises(pool_mod.ComputeInternalError, match="seconds"):
        call(pool, "test.sleep", seconds="soon")
    assert call(pool, "test.pid")["pid"] and pool.spawned == 1


def test_a_refusal_comes_back_as_the_value_error_it_was(pool):
    # spectrum on a dataset id with no export: the worker's NotFound comes back as NotFound
    from telemetry_nerd.model.errors import NotFound

    with pytest.raises(NotFound):
        pool.call("spectrum.summary", {"inputs": {}, "args": {"dataset": "d9"}})


def test_crash_fails_the_call_with_crashed_and_the_next_call_respawns(pool):
    first = call(pool, "test.pid")["pid"]
    with pytest.raises(ComputeUnavailable) as e:
        call(pool, "test.crash")
    assert e.value.reason == "crashed" and "compute_unavailable" in str(e.value)
    assert e.value.payload()["reason"] == "crashed"
    assert call(pool, "test.pid")["pid"] != first and pool.spawned == 2


def test_a_worker_killed_from_outside_mid_call(pool):
    out: dict = {}

    def run():
        try:
            call(pool, "test.sleep", seconds=30)
        except ComputeUnavailable as e:
            out["e"] = e

    t = threading.Thread(target=run)
    t.start()
    for _ in range(200):
        if pool.pids() and pool._busy:
            break
        time.sleep(0.02)
    time.sleep(0.2)
    pool.kill_all()
    t.join(10)
    assert out["e"].reason == "crashed"
    assert call(pool, "test.pid")["pid"]


def test_deadline_kills_and_respawns(pool):
    first = call(pool, "test.pid")["pid"]
    t0 = time.monotonic()
    with pytest.raises(ComputeUnavailable) as e:
        call(pool, "test.sleep", deadline_s=0.5, seconds=30)
    assert e.value.reason == "timeout" and time.monotonic() - t0 < 5
    with pytest.raises(ProcessLookupError):
        os.kill(first, 0)
    assert call(pool, "test.pid")["pid"] != first


def test_cancel_interrupts_the_handler_and_keeps_the_worker(pool):
    first = call(pool, "test.pid")["pid"]
    ev = threading.Event()
    threading.Timer(0.3, ev.set).start()
    t0 = time.monotonic()
    with pytest.raises(Cancelled):
        call(pool, "test.sleep", cancel=ev, seconds=30)
    assert time.monotonic() - t0 < 2  # answered by the worker, not killed after the grace
    assert call(pool, "test.pid")["pid"] == first  # the same worker, still warm


def test_three_crashes_in_a_minute_is_a_crash_loop(pool):
    for _ in range(pool_mod.CRASHES):
        with pytest.raises(ComputeUnavailable):
            call(pool, "test.crash")
    with pytest.raises(ComputeUnavailable) as e:
        call(pool, "test.pid")
    assert e.value.reason == "crash_loop" and pool.status().state == "crash_loop"
    pool._loop_until = 0.0  # the pause is over
    assert call(pool, "test.pid")["pid"]


def test_pool_runs_two_at_once_and_queues_the_third(tmp_path):
    p = make_pool(tmp_path, workers=2)
    try:
        call(p, "test.pid")
        pids: list[int] = []
        t0 = time.monotonic()
        ts = [
            threading.Thread(target=lambda: pids.append(call(p, "test.sleep", seconds=0.6)["pid"]))
            for _ in range(3)
        ]
        for t in ts:
            t.start()
        for t in ts:
            t.join(30)
        took = time.monotonic() - t0
        assert len(pids) == 3 and len(set(pids)) == 2 and p.spawned == 2
        assert 1.1 < took < 6  # two in parallel, then the third on a freed worker
    finally:
        p.close()


def test_a_queued_call_times_out_waiting_for_a_worker(tmp_path):
    p = make_pool(tmp_path, workers=1)
    try:
        t = threading.Thread(target=lambda: call(p, "test.sleep", seconds=1.5))
        t.start()
        time.sleep(0.5)
        with pytest.raises(ComputeUnavailable) as e:
            call(p, "test.pid", deadline_s=0.3)
        assert e.value.reason == "timeout" and "became free" in str(e.value)
        t.join(10)
    finally:
        p.close()


def test_prewarm_spawns_one_in_the_background(pool):
    pool.prewarm()
    for _ in range(300):
        if pool._idle:
            break
        time.sleep(0.02)
    assert pool.spawned == 1 and pool._idle
    call(pool, "test.pid")
    assert pool.spawned == 1


def test_idle_worker_exits(tmp_path):
    p = make_pool(tmp_path, idle_s=0.3)
    try:
        pid = call(p, "test.pid")["pid"]
        for _ in range(200):
            if not p.pids():
                break
            time.sleep(0.05)
        assert not p.pids()
        with pytest.raises(ProcessLookupError):
            os.kill(pid, 0)
        assert call(p, "test.pid")["pid"] != pid
    finally:
        p.close()


def test_disabled_and_not_installed(tmp_path):
    off = ComputePool(PoolConfig(enabled=False))
    with pytest.raises(ComputeUnavailable) as e:
        off.call("test.pid", {})
    assert e.value.reason == "disabled" and off.status().state == "disabled"
    missing = ComputePool(PoolConfig(command=[str(tmp_path / "nope")], log_path=tmp_path / "l"))
    assert missing.status(probe=True).state == "not_installed"
    with pytest.raises(ComputeUnavailable) as e:
        missing.call("test.pid", {})
    p = e.value.payload()
    assert p["reason"] == "not_installed" and "ask_user" in p and "install" in p["ask_user"]
    assert "query" in p["without_compute"]


@pytest.mark.parametrize(
    "env",
    [{"TN_TEST_HELLO_PROTOCOL": "99"}, {"TN_TEST_HELLO_SCHEMA": "sha256:" + "0" * 64}],
)
def test_version_mismatch_refuses_the_worker(tmp_path, env):
    p = make_pool(tmp_path, env=env)
    try:
        with pytest.raises(ComputeUnavailable) as e:
            call(p, "test.pid")
        assert e.value.reason == "version_mismatch"
        assert "reinstall" in e.value.payload()["ask_user"]
        # remembered for a few seconds: no respawn storm
        with pytest.raises(ComputeUnavailable) as e:
            call(p, "test.pid")
        assert e.value.reason == "version_mismatch" and p.spawned == 0
    finally:
        p.close()


def test_a_release_pins_the_exact_version(monkeypatch):
    from telemetry_nerd.compute import version

    h = version.info(heavy=False)
    assert version.mismatch(h) is None
    h.version = "1.2.3"
    assert version.mismatch(h, ours_version="1.2.4") and not version.mismatch(h, "1.2.3")
    h.schema = "sha256:other"
    assert version.mismatch(h, "1.2.3") is None  # a release matches on its version alone
    assert "schema" in version.mismatch(h, "1.2.4-dev")


def test_the_worker_dies_with_the_daemon(tmp_path):
    """PR_SET_PDEATHSIG (spec 2.2): a worker whose daemon is SIGKILLed exits by itself."""
    if not sys.platform.startswith("linux"):
        pytest.skip("PR_SET_PDEATHSIG is Linux; macOS relies on socket EOF")
    import subprocess

    root, tmp = str(Path(__file__).resolve().parents[2]), str(tmp_path)
    script = (
        f"import sys, time; sys.path.insert(0, {root!r})\n"
        "from tests.unit.test_compute_pool import make_pool, call\n"
        "from pathlib import Path\n"
        f"p = make_pool(Path({tmp!r})); print(call(p, 'test.pid')['pid'], flush=True)\n"
        "time.sleep(60)\n"
    )
    daemon = subprocess.Popen([sys.executable, "-c", script], stdout=subprocess.PIPE, text=True)
    try:
        pid = int(daemon.stdout.readline())
        os.kill(daemon.pid, signal.SIGKILL)
        daemon.wait(5)
        for _ in range(100):
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                break
            time.sleep(0.05)
        else:
            pytest.fail("the worker outlived its daemon")
    finally:
        daemon.kill()
