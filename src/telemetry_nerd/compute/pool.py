"""Daemon side of the compute process (spec 2.2-2.5): a pool of single-threaded workers.

- Spawned on demand by the first call, or prewarmed (`prewarm`, after a session's first query).
- One request per worker; requests wait for an idle worker in one FIFO queue.
- Kept warm; an idle worker exits after `TN_COMPUTE_IDLE` (default 15 min).
- A worker that exits fails its in-flight request with `compute_unavailable` / `crashed` and the
  tail of compute.log; the next call spawns a new one. Three crashes in 60 s mark compute
  `crash_loop` for 60 s.
- Limits: RLIMIT_AS and a cgroup v2 cap (`TN_COMPUTE_MEM`, default 4 GiB, applied by the worker
  before it imports numpy: `kernels.launch.set_memory_limit`), PR_SET_PDEATHSIG and socket EOF,
  thread caps in the environment.
- A per-request deadline (default 120 s): on it the worker is killed (SIGKILL) and respawned.
  Cancel sends `$/cancelRequest`; a worker that does not answer within 2 s is killed.
- `hello` is checked (protocol; a release pins the version, a -dev build the schema hash).

Every spawn runs on one long-lived thread: PR_SET_PDEATHSIG fires when the *thread* that forked
the child exits, so a worker spawned from a pooled thread would die with that thread.

`TN_COMPUTE` is a command line (split on whitespace) or `off`; the default is this interpreter's
own compute package (`python -m telemetry_nerd.compute`), which matches by construction.
`TN_COMPUTE_ATTACH=unix:PATH` attaches to a worker started by hand (`serve --listen`)."""

from __future__ import annotations

import collections
import logging
import os
import shlex
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import msgspec

from telemetry_nerd.compute import protocol as P
from telemetry_nerd.compute import version
from telemetry_nerd.core.panel_compute import ComputeUnavailable

log = logging.getLogger(__name__)

DEFAULT_DEADLINE_S = 120.0
DEFAULT_IDLE_S = 15 * 60.0
DEFAULT_MEMORY_MB = 4096
CANCEL_GRACE_S = 2.0
CRASHES, CRASH_WINDOW_S, CRASH_LOOP_S = 3, 60.0, 60.0
PROBE_NEGATIVE_S = 10.0
THREAD_VARS = (
    "OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "MKL_NUM_THREADS", "POLARS_MAX_THREADS",
    "RAYON_NUM_THREADS", "NUMEXPR_NUM_THREADS",
)  # fmt: skip


class Cancelled(Exception):
    """A request was cancelled (spec 2.4): `{"error": {"code": -32800}}` or killed after 2 s."""


class ComputeInternalError(RuntimeError):
    """A handler crashed inside compute (spec 2.6 `internal`): its traceback is in compute.log."""


def _env_num(name: str, default: float) -> float:
    raw = os.environ.get(name, "").strip()
    return float(raw) if raw else default


def _memory_mb(raw: str) -> int:
    raw = raw.strip().lower()
    if not raw:
        return DEFAULT_MEMORY_MB
    mult = {"g": 1024, "m": 1, "k": 1 / 1024}.get(raw[-1])
    return int(float(raw[:-1]) * mult) if mult else int(raw)


@dataclass
class PoolConfig:
    #: the worker command, without `serve` (None: this interpreter's compute package)
    command: list[str] | None = None
    enabled: bool = True
    attach: str | None = None
    workers: int = 2
    memory_mb: int = DEFAULT_MEMORY_MB
    threads: int = 1
    idle_s: float = DEFAULT_IDLE_S
    deadline_s: float = DEFAULT_DEADLINE_S
    startup_s: float = 60.0
    log_path: Path | None = None
    #: delegate a cgroup v2 memory cap (moves the daemon into a `daemon` leaf: the real daemon only)
    cgroup: bool = False
    extra_env: dict[str, str] = field(default_factory=dict)

    @classmethod
    def from_env(cls, log_path: Path | None = None, *, cgroup: bool = False) -> PoolConfig:
        raw = os.environ.get("TN_COMPUTE", "").strip()
        enabled, command = True, None
        if raw.lower() in ("off", "0", "false", "no"):
            enabled = False
        elif raw and raw.lower() not in ("on", "1", "true", "yes"):
            command = shlex.split(raw)
        cpus = os.cpu_count() or 2
        return cls(
            command=command,
            enabled=enabled,
            attach=os.environ.get("TN_COMPUTE_ATTACH") or None,
            workers=max(1, int(_env_num("TN_COMPUTE_WORKERS", min(2, max(1, cpus // 2))))),
            memory_mb=_memory_mb(os.environ.get("TN_COMPUTE_MEM", "")),
            threads=max(1, int(_env_num("TN_COMPUTE_THREADS", 1))),
            idle_s=_env_num("TN_COMPUTE_IDLE", DEFAULT_IDLE_S),
            deadline_s=_env_num("TN_COMPUTE_DEADLINE", DEFAULT_DEADLINE_S),
            log_path=log_path,
            cgroup=cgroup,
        )

    def argv(self) -> list[str]:
        return (
            list(self.command) if self.command else [sys.executable, "-m", "telemetry_nerd.compute"]
        )


# --- one worker ---------------------------------------------------------------------------------


class _Dead(Exception):
    """The worker's socket closed (it exited or was killed)."""


class Worker:
    def __init__(self, sock: socket.socket, proc: subprocess.Popen | None, log_path: Path | None):
        self.sock = sock
        self.proc = proc
        self.log_path = log_path
        self.buf = bytearray()
        self.wlock = threading.Lock()
        self.hello: P.Hello | None = None
        self.last_used = time.monotonic()
        self.cgroup: Path | None = None
        self.calls = 0

    @property
    def pid(self) -> int | None:
        return self.proc.pid if self.proc else (self.hello.pid if self.hello else None)

    def send(self, data: bytes) -> None:
        try:
            with self.wlock:
                self.sock.sendall(data)
        except OSError as e:
            raise _Dead(str(e)) from e

    def read(self, timeout: float | None) -> P.Message | None:
        """The next message, or None when `timeout` passed first."""
        end = None if timeout is None else time.monotonic() + max(0.0, timeout)
        while True:
            i = self.buf.find(b"\n")
            if i >= 0:
                line = bytes(self.buf[:i])
                del self.buf[: i + 1]
                if line.strip():
                    return P.decode_message(line)
                continue
            left = None if end is None else end - time.monotonic()
            if left is not None and left <= 0:
                return None
            self.sock.settimeout(left)
            try:
                chunk = self.sock.recv(1 << 20)
            except TimeoutError:
                return None
            except OSError as e:
                raise _Dead(str(e)) from e
            if not chunk:
                raise _Dead("the compute worker closed its socket")
            self.buf += chunk

    def kill(self) -> None:
        if self.proc is not None and self.proc.poll() is None:
            try:
                os.killpg(self.proc.pid, signal.SIGKILL)
            except OSError:
                self.proc.kill()
        try:
            self.sock.close()
        except OSError:
            pass
        if self.proc is not None:
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
        if self.cgroup is not None:
            from telemetry_nerd.kernels import cgroups

            cgroups.remove(self.cgroup)

    def alive(self) -> bool:
        return self.proc is None or self.proc.poll() is None


def log_tail(path: Path | None, lines: int = 12) -> str:
    if path is None:
        return ""
    try:
        with open(path, "rb") as f:
            f.seek(0, os.SEEK_END)
            f.seek(max(0, f.tell() - 16384))
            text = f.read().decode("utf-8", "replace")
    except OSError:
        return ""
    return "\n".join(text.splitlines()[-lines:])


# --- the pool -----------------------------------------------------------------------------------


class _Waiter:
    def __init__(self) -> None:
        self.ev = threading.Event()
        self.worker: Worker | None = None
        self.spawn = False


@dataclass
class Status:
    state: str  # ready | idle | disabled | not_installed | version_mismatch | crash_loop
    version: str | None = None
    python: str | None = None
    workers: int = 0
    busy: int = 0
    reason: str | None = None
    detail: str | None = None

    def to_dict(self) -> dict:
        return {k: v for k, v in self.__dict__.items()}


class ComputePool:
    def __init__(self, config: PoolConfig) -> None:
        self.config = config
        self._lock = threading.Lock()
        self._idle: list[Worker] = []
        self._busy: set[Worker] = set()
        self._count = 0  # live + spawning
        self._waiters: collections.deque[_Waiter] = collections.deque()
        self._crashes: collections.deque[float] = collections.deque()
        self._loop_until = 0.0
        self._refusal: tuple[float, str, str] | None = None  # (until, reason, detail)
        self._seq = 0
        self._spawn_q: collections.deque = collections.deque()
        self._spawn_cv = threading.Condition()
        self._spawner: threading.Thread | None = None
        self._reaper: threading.Thread | None = None
        self._closed = False
        self.spawned = 0
        self.calls = 0
        if config.log_path is None:
            config.log_path = Path(tempfile.gettempdir()) / f"tn-compute-{os.getpid()}.log"

    # --- status ----------------------------------------------------------------------------------
    def status(self, *, probe: bool = False) -> Status:
        c = self.config
        if not c.enabled:
            return Status("disabled", reason="disabled", detail="TN_COMPUTE=off")
        with self._lock:
            live, busy = len(self._idle) + len(self._busy), len(self._busy)
            hello = next((w.hello for w in [*self._idle, *self._busy] if w.hello), None)
            refusal = self._refusal
        if time.monotonic() < self._loop_until:
            return Status("crash_loop", workers=live, busy=busy, reason="crash_loop")
        if refusal and time.monotonic() < refusal[0]:
            return Status(refusal[1], reason=refusal[1], detail=refusal[2], workers=live)
        if hello is None and probe:
            got = self.probe()
            if isinstance(got, Status):
                return got
            hello = got
        return Status(
            "ready" if live else "idle",
            version=hello.version if hello else None,
            python=hello.python if hello else None,
            workers=live, busy=busy,
        )  # fmt: skip

    def probe(self) -> P.Hello | Status:
        """`--version --json` (spec 2.5): installed, missing or mismatched, without a spawn."""
        if self.config.attach:
            return Status("idle", detail=f"attach {self.config.attach}")
        argv = [*self.config.argv(), "--version", "--json"]
        try:
            out = subprocess.run(argv, capture_output=True, timeout=30, check=True)
            hello = P.decode_as(out.stdout.strip(), P.Hello)
        except FileNotFoundError:
            return self._refuse("not_installed", f"{argv[0]} not found")
        except (subprocess.SubprocessError, msgspec.DecodeError, msgspec.ValidationError) as e:
            return self._refuse("not_installed", f"{shlex.join(argv)} failed: {e}")
        if why := version.mismatch(hello):
            return self._refuse("version_mismatch", why)
        return hello

    def _refuse(self, reason: str, detail: str) -> Status:
        with self._lock:
            self._refusal = (time.monotonic() + PROBE_NEGATIVE_S, reason, detail)
        return Status(reason, reason=reason, detail=detail)

    # --- spawning --------------------------------------------------------------------------------
    def _spawn_thread(self) -> None:
        while True:
            with self._spawn_cv:
                while not self._spawn_q:
                    self._spawn_cv.wait()
                job = self._spawn_q.popleft()
            fn, box, done = job
            try:
                box.append(fn())
            except BaseException as e:  # noqa: BLE001 - handed to the caller
                box.append(e)
            done.set()

    def _on_spawner(self, fn: Callable[[], Worker]) -> Worker:
        with self._spawn_cv:
            if self._spawner is None or not self._spawner.is_alive():
                self._spawner = threading.Thread(
                    target=self._spawn_thread, name="tn-compute-spawner", daemon=True
                )
                self._spawner.start()
            box: list = []
            done = threading.Event()
            self._spawn_q.append((fn, box, done))
            self._spawn_cv.notify()
        done.wait()
        if isinstance(box[0], BaseException):
            raise box[0]
        return box[0]

    def _spawn(self) -> Worker:
        c = self.config
        if c.attach:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                s.connect(c.attach.removeprefix("unix:"))
            except OSError as e:
                s.close()
                raise ComputeUnavailable(
                    ["compute"], reason="crashed", detail=f"cannot attach to {c.attach}: {e}"
                ) from e
            w = Worker(s, None, c.log_path)
        else:
            w = self._on_spawner(self._popen)
        try:
            msg = w.read(c.startup_s)
        except (_Dead, msgspec.DecodeError) as e:
            w.kill()
            self._crashed()
            raise ComputeUnavailable(
                ["compute"], reason="crashed",
                detail=f"the compute worker exited before its hello ({e})",
                log=log_tail(c.log_path),
            ) from e  # fmt: skip
        if msg is None or msg.method != "hello":
            w.kill()
            raise ComputeUnavailable(
                ["compute"], reason="crashed",
                detail=f"no hello from the compute worker within {c.startup_s:g} s",
                log=log_tail(c.log_path),
            )  # fmt: skip
        w.hello = P.decode_as(msg.params or b"{}", P.Hello)
        if why := version.mismatch(w.hello):
            w.kill()
            self._refuse("version_mismatch", why)
            raise ComputeUnavailable(["compute"], reason="version_mismatch", detail=why)
        self.spawned += 1
        return w

    def _popen(self) -> Worker:
        c = self.config
        if c.cgroup and c.memory_mb > 0 and sys.platform.startswith("linux"):
            from telemetry_nerd.kernels import cgroups

            cgroups.ensure_kernels_base()  # once per daemon; the worker joins its own leaf
        a, b = socket.socketpair()
        n = str(c.threads)
        env = {**os.environ, **{v: n for v in THREAD_VARS}, **c.extra_env,
               "TN_COMPUTE_FD": str(b.fileno()), "PYTHONUNBUFFERED": "1"}  # fmt: skip
        env.pop("TN_COMPUTE_ATTACH", None)
        argv = [*c.argv(), "serve", "--parent-pid", str(os.getpid()),
                "--memory-mb", str(c.memory_mb)]  # fmt: skip
        assert c.log_path is not None
        c.log_path.parent.mkdir(parents=True, exist_ok=True)
        try:
            with open(c.log_path, "ab") as logf:
                proc = subprocess.Popen(
                    argv, stdin=subprocess.DEVNULL, stdout=logf, stderr=subprocess.STDOUT,
                    env=env, pass_fds=(b.fileno(),), start_new_session=True,
                )  # fmt: skip
        except FileNotFoundError as e:
            a.close()
            self._refuse("not_installed", f"{argv[0]} not found")
            raise ComputeUnavailable(
                ["compute"], reason="not_installed", detail=f"{argv[0]} not found"
            ) from e
        finally:
            b.close()
        w = Worker(a, proc, c.log_path)
        if c.cgroup:
            from telemetry_nerd.kernels import cgroups

            base = cgroups.ensure_kernels_base()
            w.cgroup = cgroups.kernel_dir(base, str(proc.pid)) if base else None
        return w

    def _crashed(self) -> None:
        now = time.monotonic()
        with self._lock:
            self._crashes.append(now)
            while self._crashes and now - self._crashes[0] > CRASH_WINDOW_S:
                self._crashes.popleft()
            if len(self._crashes) >= CRASHES:
                self._loop_until = now + CRASH_LOOP_S
                self._crashes.clear()

    # --- acquire / release -----------------------------------------------------------------------
    def _acquire(self, deadline: float) -> Worker:
        c = self.config
        size = 1 if c.attach else c.workers
        with self._lock:
            if self._closed:
                raise ComputeUnavailable(["compute"], reason="disabled", detail="shut down")
            if self._idle:
                w = self._idle.pop()
                self._busy.add(w)
                return w
            if self._count < size:
                self._count += 1
                waiter = None
            else:
                waiter = _Waiter()
                self._waiters.append(waiter)
        if waiter is not None:
            if not waiter.ev.wait(max(0.0, deadline - time.monotonic())):
                with self._lock:
                    if waiter in self._waiters:
                        self._waiters.remove(waiter)
                        raise ComputeUnavailable(
                            ["compute"], reason="timeout",
                            detail=f"no compute worker became free within {c.deadline_s:g} s",
                        )  # fmt: skip
                waiter.ev.wait()
            if waiter.worker is not None:
                return waiter.worker
            # a worker died: its slot passed to this waiter, which spawns
        try:
            w = self._spawn()
        except BaseException:
            self._slot_free()
            raise
        with self._lock:
            self._busy.add(w)
        self._start_reaper()
        return w

    def _slot_free(self) -> None:
        with self._lock:
            if self._waiters:
                waiter = self._waiters.popleft()
                waiter.spawn = True
                waiter.ev.set()  # the slot stays counted: the waiter spawns into it
            else:
                self._count -= 1

    def _release(self, w: Worker) -> None:
        w.last_used = time.monotonic()
        with self._lock:
            self._busy.discard(w)
            if self._closed:
                closing = True
            else:
                closing = False
                if self._waiters:
                    waiter = self._waiters.popleft()
                    waiter.worker = w
                    self._busy.add(w)
                    waiter.ev.set()
                    return
                self._idle.append(w)
        if closing:
            self._discard(w, busy=False)

    def _discard(self, w: Worker, busy: bool = True) -> None:
        w.kill()
        with self._lock:
            self._busy.discard(w)
            if w in self._idle:
                self._idle.remove(w)
        self._slot_free()

    def _start_reaper(self) -> None:
        with self._lock:
            if self._reaper is not None and self._reaper.is_alive():
                return
            self._reaper = threading.Thread(target=self._reap, name="tn-compute-idle", daemon=True)
            self._reaper.start()

    def _reap(self) -> None:
        while not self._closed:
            time.sleep(min(5.0, max(0.05, self.config.idle_s / 4)))
            now = time.monotonic()
            with self._lock:
                old = [w for w in self._idle if now - w.last_used >= self.config.idle_s]
                for w in old:
                    self._idle.remove(w)
                    self._busy.add(w)
            for w in old:
                self._shutdown_worker(w)
                with self._lock:
                    self._busy.discard(w)
                self._slot_free()

    @staticmethod
    def _shutdown_worker(w: Worker) -> None:
        try:
            w.send(P.request(0, "shutdown", None))
            if w.proc is not None:
                w.proc.wait(timeout=2)
        except (_Dead, subprocess.TimeoutExpired):
            pass
        w.kill()

    # --- calls -----------------------------------------------------------------------------------
    def prewarm(self) -> None:
        """Spawn one worker in the background when none is running (spec 2.2)."""
        c = self.config
        if not c.enabled:
            return
        with self._lock:
            if self._count or self._closed:
                return
            self._count += 1

        def run() -> None:
            try:
                w = self._spawn()
            except Exception as e:  # noqa: BLE001 - a later call reports it
                log.info("compute prewarm failed: %s", e)
                self._slot_free()
                return
            with self._lock:
                self._busy.add(w)
            self._start_reaper()
            self._release(w)

        threading.Thread(target=run, name="tn-compute-prewarm", daemon=True).start()

    def call(
        self,
        method: str,
        params: Any,
        *,
        deadline_s: float | None = None,
        cancel: threading.Event | None = None,
        feature: str | None = None,
    ) -> P.Result:
        """One request on an idle worker; raises what the worker's error means (spec 2.6):
        ValueError (refused, verbatim), NotFound, Cancelled, ComputeInternalError, and
        ComputeUnavailable for every reason compute could not answer (spec 5.1)."""
        c = self.config
        feat = [feature or method]
        if not c.enabled:
            raise ComputeUnavailable(feat, reason="disabled")
        now = time.monotonic()
        if now < self._loop_until:
            raise ComputeUnavailable(
                feat, reason="crash_loop", log=log_tail(c.log_path),
                detail=f"{CRASHES} compute crashes within {CRASH_WINDOW_S:g} s; compute is off "
                f"for {self._loop_until - now:.0f} s more",
            )  # fmt: skip
        with self._lock:
            refusal = self._refusal
        if refusal and now < refusal[0]:
            raise ComputeUnavailable(feat, reason=refusal[1], detail=refusal[2])
        budget = c.deadline_s if deadline_s is None else deadline_s
        deadline = now + budget
        try:
            w = self._acquire(deadline)
        except ComputeUnavailable as e:
            e.retarget(feat)
            raise
        with self._lock:
            self._seq += 1
            rid = self._seq
        self.calls += 1
        w.calls += 1
        try:
            msg = self._exchange(w, rid, method, params, deadline, budget, cancel, feat)
        except BaseException:
            self._discard(w)
            raise
        self._release(w)
        if msg.error is not None:
            raise _raise_error(msg.error)
        return P.decode_as(msg.result or b"null", P.Result)

    def _exchange(self, w, rid, method, params, deadline, budget, cancel, feat) -> P.Message:
        c = self.config
        try:
            w.send(P.request(rid, method, params))
            cancelled_at = None
            while True:
                left = deadline - time.monotonic()
                if cancelled_at is not None:
                    left = min(left, cancelled_at + CANCEL_GRACE_S - time.monotonic())
                slice_ = min(left, 0.05) if cancel is not None and cancelled_at is None else left
                msg = w.read(slice_)
                if msg is None:
                    now = time.monotonic()
                    if cancelled_at is not None and now >= cancelled_at + CANCEL_GRACE_S:
                        raise Cancelled(f"{method} cancelled (the worker was killed after 2 s)")
                    if now >= deadline:
                        raise ComputeUnavailable(
                            feat, reason="timeout",
                            detail=f"{method} ran past its {budget:g} s deadline",
                        )  # fmt: skip
                    if cancel is not None and cancel.is_set() and cancelled_at is None:
                        w.send(P.notification("$/cancelRequest", {"id": rid}))
                        cancelled_at = now
                    continue
                if msg.id is None and msg.method:
                    self._notification(msg)
                    continue
                if msg.id == rid:
                    return msg
        except (_Dead, msgspec.DecodeError) as e:
            self._crashed()
            looping = time.monotonic() < self._loop_until
            raise ComputeUnavailable(
                feat, reason="crash_loop" if looping else "crashed",
                detail=f"the compute worker died during {method} ({e})", log=log_tail(c.log_path),
            ) from e  # fmt: skip

    @staticmethod
    def _notification(msg: P.Message) -> None:
        if msg.method == "$/log":
            p = P.decode_any(msg.params) or {}
            log.log(logging.WARNING if p.get("level") == "warning" else logging.INFO,
                    "compute: %s", p.get("message"))  # fmt: skip

    def close(self) -> None:
        with self._lock:
            self._closed = True
            workers = [*self._idle, *self._busy]
            self._idle.clear()
        for w in workers:
            self._shutdown_worker(w)

    def kill_all(self) -> None:
        """Test hook: SIGKILL every live worker (the next call respawns)."""
        with self._lock:
            workers = [*self._idle, *self._busy]
        for w in workers:
            if w.proc is not None:
                os.killpg(w.proc.pid, signal.SIGKILL)

    def pids(self) -> list[int]:
        with self._lock:
            return [w.pid for w in [*self._idle, *self._busy] if w.pid]


def _raise_error(err: P.Error) -> BaseException:
    from telemetry_nerd.analysis.resample import NotApplicable
    from telemetry_nerd.model.errors import NotFound

    kind = err.data.kind if err.data else None
    if err.code == P.CANCELLED or kind == "cancelled":
        return Cancelled(err.message)
    if kind == "not_found":
        return NotFound(err.message)
    if kind == "refused":
        assert err.data is not None
        if err.data.type == "NotApplicable" and err.data.extra:
            return NotApplicable(err.message, err.data.extra.get("condition") or {})
        return ValueError(err.message)
    typ = err.data.type if err.data else "ComputeInternalError"
    cls = type(typ if typ.isidentifier() else "ComputeInternalError", (ComputeInternalError,), {})
    msg = err.message.split(": ", 1)[1] if err.message.startswith(f"{typ}: ") else err.message
    return cls(msg)


# --- the process-wide pool ----------------------------------------------------------------------

_SHARED: dict[tuple, ComputePool] = {}
_SHARED_LOCK = threading.Lock()


def shared_pool(config: PoolConfig | None = None) -> ComputePool:
    """One pool per configuration per process: every TelemetryService of a process (tests build
    hundreds) shares its workers; they are stateless and every request names its inputs."""
    cfg = config or PoolConfig.from_env()
    key = (tuple(cfg.argv()), cfg.enabled, cfg.attach, cfg.workers, cfg.memory_mb, cfg.threads,
           str(cfg.log_path) if config else None)  # fmt: skip
    with _SHARED_LOCK:
        pool = _SHARED.get(key)
        if pool is None:
            pool = _SHARED[key] = ComputePool(cfg)
        return pool
