"""Daemon side of tier-2 execution: one kernel subprocess per workspace (spec §5.2).

`KernelManager.execute(workspace_id, code, env=..., cwd=..., timeout_s=...)` runs code in the
workspace's kernel (started lazily) and always returns an `ExecResult`; a runaway, crashing or
memory-hungry run never raises into the daemon.

The kernel is the compute package's exec loop (`telemetry-nerd-compute kernel`, `kernels.loop`;
spec 2026-12-24 section 7.3, decision 5), started with this daemon's interpreter as
`python -m telemetry_nerd.compute kernel`, spoken to over a socketpair (JSON-RPC, one message per
line, msgspec). The Rust daemon starts the same kernel the same way (`tn-compute`'s `kernel`).

Guarantees:
- One run at a time per kernel. Concurrent `execute` calls for the same workspace queue (FIFO
  on an asyncio lock); the timeout clock starts when a run gets the kernel, not while queued.
  Different workspaces run in parallel.
- Timeout: SIGINT to the kernel's process group, then `interrupt_grace_s` for the cell to
  stop. If it stops, the kernel and its state survive (`status="timeout"`,
  `restarted=False`); otherwise the kernel is killed and restarted (`restarted=True`).
- Crash (os._exit, segfault, OOM kill): `status="crashed"`, kernel restarted, daemon unaffected.
- Memory (Linux only; neither mechanism is enforced on macOS): a cgroup v2 `memory.max`
  (covers this kernel's whole subtree and real charged memory; harder to evade, but a breach
  is an OOM kill -- `status="crashed"`) layered with RLIMIT_AS at the same budget (checked at
  `mmap()` time, so a single oversized allocation fails first with a clean, catchable
  `MemoryError` -- `status="error"`, kernel survives). See `kernels.cgroups` and
  `kernels.launch.set_memory_limit`.
- Idle kernels are shut down after `idle_timeout_s`, and starting a kernel shuts down the
  least recently used idle ones beyond `max_live` (hopping workspaces does not pile up
  kernels); `aclose()` kills all kernels (process groups, so user subprocesses too).
  Parent-death handling: see `kernels.launch`.
- stdout/stderr are bounded (head + tail kept, `truncated=True`).
"""

from __future__ import annotations

import asyncio
import atexit
import contextlib
import logging
import os
import signal
import socket
import subprocess
import sys
import time
import weakref
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import TYPE_CHECKING, Any, Literal, Self

import msgspec

from telemetry_nerd.compute import protocol as P
from telemetry_nerd.kernels import cgroups

if TYPE_CHECKING:
    from telemetry_nerd.config import Settings

log = logging.getLogger(__name__)

ExecStatus = Literal["ok", "error", "timeout", "crashed"]

_SAFE_CHARS = frozenset("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_.-")


@dataclass(frozen=True)
class ExecResult:
    status: ExecStatus
    stdout: str = ""
    stderr: str = ""
    #: repr of the cell's last expression (like a notebook's Out[]), if any
    result: str | None = None
    #: one-line reason for a non-ok status ("ZeroDivisionError: division by zero", ...)
    error: str | None = None
    traceback: str | None = None
    duration_s: float = 0.0
    #: the kernel was restarted, so in-memory state (variables, imports) is gone
    restarted: bool = False
    #: stdout or stderr was cut to `output_limit`
    truncated: bool = False

    @property
    def ok(self) -> bool:
        return self.status == "ok"


@dataclass(frozen=True)
class KernelConfig:
    #: kernel logs and the kernels' initial working directories
    root: Path
    idle_timeout_s: float = 30 * 60
    run_timeout_s: float = 120.0
    interrupt_grace_s: float = 5.0
    startup_timeout_s: float = 60.0
    #: RLIMIT_AS per kernel on Linux; 0 disables
    memory_limit_mb: int = 4096
    #: characters kept per stream (stdout, stderr)
    output_limit: int = 32_000
    #: extra environment for every kernel
    env: Mapping[str, str] = field(default_factory=dict)
    #: size cap of kernel-<ws>.log, enforced when a kernel starts: a larger log is rotated to
    #: kernel-<ws>.log.1 (one generation kept), so disk use per workspace is bounded by about
    #: two caps plus what one kernel lifetime writes
    log_max_bytes: int = 1_000_000
    #: live kernels kept, most recently used first (a running one is never stopped); 0: no cap
    max_live: int = 2

    @classmethod
    def from_settings(cls, settings: Settings) -> KernelConfig:
        return cls(
            root=settings.data_dir / "kernels",
            idle_timeout_s=settings.kernel_idle_timeout_s,
            run_timeout_s=settings.kernel_run_timeout_s,
            memory_limit_mb=settings.kernel_memory_limit_mb,
            max_live=settings.kernel_max_live,
        )


def rotate_log(path: Path, max_bytes: int) -> None:
    """Move `path` to `path`.1 (replacing the older generation) when it exceeds `max_bytes`."""
    try:
        if path.stat().st_size > max_bytes:
            path.replace(path.with_name(path.name + ".1"))
    except FileNotFoundError:
        pass


def safe_name(workspace_id: str) -> str:
    """A workspace id as a file name part (kernel-<name>.log, home/<name>)."""
    return "".join(c if c in _SAFE_CHARS else "_" for c in workspace_id)


class KernelStartError(RuntimeError):
    pass


class _Output:
    """Bounded capture of one stream: keeps the head and the tail."""

    def __init__(self, limit: int) -> None:
        self.limit = limit
        self.head: list[str] = []
        self.head_len = 0
        self.tail = ""
        self.dropped = 0

    def write(self, text: str) -> None:
        room = self.limit // 2 - self.head_len
        if room > 0:
            self.head.append(text[:room])
            self.head_len += min(room, len(text))
            text = text[room:]
        if not text:
            return
        self.tail += text
        keep = self.limit - self.limit // 2
        if len(self.tail) > keep:
            self.dropped += len(self.tail) - keep
            self.tail = self.tail[-keep:]

    def value(self) -> str:
        head = "".join(self.head)
        if not self.dropped:
            return head + self.tail
        return f"{head}\n... [{self.dropped} characters truncated] ...\n{self.tail}"


@dataclass
class _Capture:
    stdout: _Output
    stderr: _Output


class _OutputParams(msgspec.Struct):
    stream: str
    text: str


class _RunReply(msgspec.Struct):
    status: str
    result: str | None = None
    error: str | None = None
    traceback: str | None = None


class _Channel:
    """The daemon's end of one kernel's socketpair: requests out, `$/output` into the current
    run's capture, answers matched by id; `dead` is set on EOF."""

    def __init__(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        self.reader, self.writer = reader, writer
        self.pending: dict[int, asyncio.Future[P.Message]] = {}
        self.capture: _Capture | None = None
        self.hello: asyncio.Future[P.Message] = asyncio.get_running_loop().create_future()
        self.dead = asyncio.Event()
        self._seq = 0
        self._task = asyncio.get_running_loop().create_task(self._read())

    async def _read(self) -> None:
        try:
            while line := await self.reader.readline():
                if not line.strip():
                    continue
                try:
                    msg = P.decode_message(line)
                except (msgspec.DecodeError, msgspec.ValidationError):
                    log.warning("kernels: unreadable message from a kernel", exc_info=True)
                    continue
                if msg.method == "$/output":
                    if self.capture is not None:
                        out = P.decode_as(msg.params, _OutputParams)
                        stream = (
                            self.capture.stderr if out.stream == "stderr" else self.capture.stdout
                        )
                        stream.write(out.text)
                elif msg.method == "hello":
                    if not self.hello.done():
                        self.hello.set_result(msg)
                elif msg.method is None and isinstance(msg.id, int):
                    fut = self.pending.pop(msg.id, None)
                    if fut is not None and not fut.done():
                        fut.set_result(msg)
        except (OSError, ValueError, asyncio.LimitOverrunError):
            pass
        finally:
            self.dead.set()

    def request(self, method: str, params: Any) -> asyncio.Future[P.Message]:
        self._seq += 1
        fut: asyncio.Future[P.Message] = asyncio.get_running_loop().create_future()
        self.pending[self._seq] = fut
        self.writer.write(P.request(self._seq, method, params))
        return fut

    async def close(self) -> None:
        self._task.cancel()
        with contextlib.suppress(asyncio.CancelledError, Exception):
            await self._task
        with contextlib.suppress(Exception):
            self.writer.close()


@dataclass
class _Kernel:
    workspace_id: str
    proc: Any  # subprocess.Popen
    chan: _Channel | None
    pgid: int | None
    last_used: float
    cgroup: Path | None = None

    async def is_alive(self) -> bool:
        return self.proc.poll() is None


def _kill_group(pgid: int | None) -> None:
    if pgid is None:
        return
    with contextlib.suppress(OSError):
        os.killpg(pgid, signal.SIGKILL)


_live_managers: weakref.WeakSet[KernelManager] = weakref.WeakSet()


@atexit.register
def _kill_all_at_exit() -> None:
    """Last resort when the daemon exits without `aclose()` (not reached on SIGKILL)."""
    for mgr in list(_live_managers):
        mgr.kill_all_now()


class KernelManager:
    def __init__(
        self,
        config: KernelConfig,
        *,
        clock: Callable[[], float] = time.monotonic,
        python: str = sys.executable,
    ) -> None:
        self.config = config
        self._clock = clock
        self._python = python
        self._kernels: dict[str, _Kernel] = {}
        self._locks: dict[str, asyncio.Lock] = {}
        # runs started or queued per workspace: a released lock can still have a run about
        # to take it, so lock.locked() alone does not say a kernel is idle
        self._pending: dict[str, int] = {}
        self._reaper: asyncio.Task[None] | None = None
        self._closed = False

    # -- public API ---------------------------------------------------------------------------

    async def execute(
        self,
        workspace_id: str,
        code: str,
        *,
        env: Mapping[str, str] | None = None,
        cwd: str | os.PathLike[str] | None = None,
        timeout_s: float | None = None,
    ) -> ExecResult:
        """Run `code` in the workspace's kernel. `env` is this run's environment (e.g.
        `TN_RUN_DIR`), applied inside the kernel before the code runs; keys from the previous
        run that are not repeated are removed. `cwd` is the run's working directory (default:
        the kernel's home under `config.root`)."""
        if self._closed:
            raise RuntimeError("kernel manager is closed")
        timeout = self.config.run_timeout_s if timeout_s is None else timeout_s
        self._pending[workspace_id] = self._pending.get(workspace_id, 0) + 1
        try:
            return await self._execute(workspace_id, code, env, cwd, timeout)
        finally:
            if (n := self._pending[workspace_id] - 1) > 0:
                self._pending[workspace_id] = n
            else:
                del self._pending[workspace_id]

    async def _execute(
        self,
        workspace_id: str,
        code: str,
        env: Mapping[str, str] | None,
        cwd: str | os.PathLike[str] | None,
        timeout: float,
    ) -> ExecResult:
        async with self._lock(workspace_id):
            t0 = self._clock()
            restarted = False
            k = self._kernels.get(workspace_id)
            if k is not None and not await k.is_alive():
                await self._stop(workspace_id)  # died while idle (e.g. OOM-killed)
                k, restarted = None, True
            if k is None:
                try:
                    k = await self._start(workspace_id)
                except KernelStartError as e:
                    return ExecResult(
                        "crashed",
                        error=f"kernel failed to start: {e}",
                        duration_s=self._clock() - t0,
                        restarted=restarted,
                    )
                await self._evict(keep=workspace_id)
            deadline = time.monotonic() + timeout
            params = {"code": code, "env": dict(env or {}),
                      "cwd": None if cwd is None else os.fspath(cwd)}  # fmt: skip
            try:
                res = await self._run(k, params, timeout, deadline)
            except (
                Exception
            ) as e:  # a broken channel, a closed manager: fail the run, not the caller
                log.warning("kernels: run in %s failed", workspace_id, exc_info=True)
                res = await self._crashed(k, f"{type(e).__name__}: {e}")
            if self._kernels.get(workspace_id) is k:
                k.last_used = self._clock()
            return replace(res, duration_s=self._clock() - t0, restarted=res.restarted or restarted)

    async def ingest_plan(self, workspace_id: str, run_dir: Path, node: str) -> Any:
        """The workspace kernel's reading of a finished run's outputs (`kernel.ingest`); the
        Python daemon ingests in-process, so only tests call this."""
        async with self._lock(workspace_id):
            k = self._kernels.get(workspace_id)
            if k is None or k.chan is None:
                raise RuntimeError(f"no kernel for {workspace_id}")
            msg = await k.chan.request("kernel.ingest", {"run_dir": str(run_dir), "node": node})
            if msg.error is not None:
                raise RuntimeError(msg.error.message)
            return P.decode_any(msg.result)

    async def shutdown(self, workspace_id: str) -> None:
        """Kill the workspace's kernel (if any); the next `execute` starts a fresh one."""
        async with self._lock(workspace_id):
            await self._stop(workspace_id)

    async def reap_idle(self) -> list[str]:
        """Shut down kernels idle for `idle_timeout_s`; returns their workspace ids."""
        reaped = []
        for ws, k in list(self._kernels.items()):
            lock = self._lock(ws)
            busy = lock.locked() or self._pending.get(ws)
            if busy or self._clock() - k.last_used < self.config.idle_timeout_s:
                continue
            async with lock:
                if self._kernels.get(ws) is k:
                    await self._stop(ws)
                    reaped.append(ws)
        if reaped:
            log.info("kernels: shut down idle kernels for %s", ", ".join(reaped))
        return reaped

    async def _evict(self, keep: str) -> None:
        """Shut down the least recently used idle kernels beyond `max_live`."""
        cap = self.config.max_live
        if cap <= 0:
            return
        idle = sorted(
            (k for ws, k in self._kernels.items() if ws != keep), key=lambda k: k.last_used
        )
        evicted = []
        for k in idle:
            if len(self._kernels) <= cap:
                break
            ws, used = k.workspace_id, k.last_used
            if self._pending.get(ws) or self._lock(ws).locked():  # running or queued: it stays
                continue
            async with self._lock(ws):
                # used while this waited for the lock: no longer the least recently used
                if self._kernels.get(ws) is k and k.last_used == used and not self._pending.get(ws):
                    await self._stop(ws)
                    evicted.append(ws)
        if evicted:
            log.info("kernels: over %d live kernels; shut down %s", cap, ", ".join(evicted))

    def kernel_pid(self, workspace_id: str) -> int | None:
        k = self._kernels.get(workspace_id)
        return None if k is None else k.proc.pid

    @property
    def workspaces(self) -> list[str]:
        return list(self._kernels)

    async def aclose(self) -> None:
        """Kill every kernel. Idempotent; called from the daemon's shutdown path."""
        self._closed = True
        if self._reaper is not None:
            self._reaper.cancel()
            with contextlib.suppress(asyncio.CancelledError):
                await self._reaper
            self._reaper = None
        await asyncio.gather(*(self._stop(ws) for ws in list(self._kernels)))
        _live_managers.discard(self)

    def kill_all_now(self) -> None:
        """Synchronous SIGKILL of every kernel process group (atexit / emergency path)."""
        for k in list(self._kernels.values()):
            _kill_group(k.pgid)

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, *exc: object) -> None:
        await self.aclose()

    # -- kernel lifecycle ---------------------------------------------------------------------

    def _lock(self, workspace_id: str) -> asyncio.Lock:
        lock = self._locks.get(workspace_id)
        if lock is None:
            lock = self._locks[workspace_id] = asyncio.Lock()
        return lock

    def _kernel_env(self, workspace_id: str, fd: int) -> dict[str, str]:
        # Daemon settings (TN_*) are not the kernel's business; the run sets its own.
        env = {k: v for k, v in os.environ.items() if not k.startswith(("TN_", "JPY_"))}
        env.update(
            MPLBACKEND="Agg",
            PYTHONUNBUFFERED="1",
            TN_WORKSPACE=workspace_id,
        )
        env.update(self.config.env)
        env["TN_COMPUTE_FD"] = str(fd)
        return env

    def _argv(self) -> list[str]:
        return [
            self._python,
            "-m",
            "telemetry_nerd.compute",
            "kernel",
            "--parent-pid",
            str(os.getpid()),
            "--memory-mb",
            str(self.config.memory_limit_mb),
        ]

    async def _start(self, workspace_id: str) -> _Kernel:
        name = safe_name(workspace_id)
        home = self.config.root / "home" / name
        home.mkdir(parents=True, exist_ok=True)
        log_path = self.config.root / f"kernel-{name}.log"
        rotate_log(log_path, self.config.log_max_bytes)
        if self.config.memory_limit_mb > 0:
            # One-time (cached), before the first kernel ever spawns: relocates us into a
            # `daemon` leaf so a `kernels` sibling can be delegated the memory controller for
            # kernel subprocesses to subdivide further (see kernels.cgroups). A spawned kernel
            # inherits whatever cgroup we are in at that moment, so this must happen first.
            await asyncio.get_running_loop().run_in_executor(None, cgroups.ensure_kernels_base)
        ours, theirs = socket.socketpair()
        try:
            # forked from the event loop's thread: PR_SET_PDEATHSIG follows the forking thread,
            # and this one lives as long as the daemon
            with open(log_path, "ab") as logf:  # noqa: ASYNC230 - a local append, once per start
                proc = subprocess.Popen(  # noqa: ASYNC220 - see above: forked from this thread
                    self._argv(), stdin=subprocess.DEVNULL, stdout=logf, stderr=subprocess.STDOUT,
                    env=self._kernel_env(workspace_id, theirs.fileno()), cwd=str(home),
                    pass_fds=(theirs.fileno(),), start_new_session=True,
                )  # fmt: skip
        except OSError as e:
            ours.close()
            raise KernelStartError(str(e)) from e
        finally:
            theirs.close()
        reader, writer = await asyncio.open_unix_connection(sock=ours, limit=1 << 26)
        chan = _Channel(reader, writer)
        k = _Kernel(workspace_id, proc, chan, proc.pid, self._clock())
        base = cgroups.ensure_kernels_base() if self.config.memory_limit_mb > 0 else None
        if base is not None:
            k.cgroup = cgroups.kernel_dir(base, str(proc.pid))
        dead = asyncio.ensure_future(chan.dead.wait())
        try:
            await asyncio.wait(
                {chan.hello, dead},
                timeout=self.config.startup_timeout_s,
                return_when=asyncio.FIRST_COMPLETED,
            )
        finally:
            dead.cancel()
        if not chan.hello.done():
            chan.hello.cancel()
            await self._discard(k)
            why = (f"no hello within {self.config.startup_timeout_s:g}s" if proc.poll() is None
                   else f"the kernel exited ({_exit_reason(proc.poll())})")  # fmt: skip
            raise KernelStartError(f"{why} (see {log_path})")
        self._kernels[workspace_id] = k
        _live_managers.add(self)
        self._ensure_reaper()
        log.info("kernels: started kernel pid %s for %s", proc.pid, workspace_id)
        return k

    async def _discard(self, k: _Kernel) -> None:
        _kill_group(k.pgid)
        if k.chan is not None:
            await k.chan.close()
        loop = asyncio.get_running_loop()
        await loop.run_in_executor(None, _reap, k.proc)
        if k.cgroup is not None:
            await loop.run_in_executor(None, cgroups.remove, k.cgroup)

    async def _stop(self, workspace_id: str) -> None:
        k = self._kernels.pop(workspace_id, None)
        if k is None:
            return
        await self._discard(k)  # SIGKILL to the process group: user subprocesses too

    async def _restart(self, k: _Kernel) -> bool:
        await self._stop(k.workspace_id)
        if self._closed:
            return False
        try:
            await self._start(k.workspace_id)
        except KernelStartError:
            log.warning("kernels: restart of %s failed", k.workspace_id, exc_info=True)
            return False
        return True

    def _ensure_reaper(self) -> None:
        if self._reaper is None or self._reaper.done():
            self._reaper = asyncio.get_running_loop().create_task(self._reap_loop())

    async def _reap_loop(self) -> None:
        interval = min(60.0, max(0.05, self.config.idle_timeout_s / 4))
        while True:
            await asyncio.sleep(interval)
            try:
                await self.reap_idle()
            except Exception:
                log.warning("kernels: idle reaper failed", exc_info=True)

    # -- one execute request ------------------------------------------------------------------

    async def _run(
        self, k: _Kernel, params: dict[str, Any], timeout: float, deadline: float
    ) -> ExecResult:
        chan = k.chan
        if chan is None or chan.dead.is_set():
            return await self._crashed(k)
        cap = _Capture(_Output(self.config.output_limit), _Output(self.config.output_limit))
        chan.capture = cap
        work = chan.request("kernel.run", params)
        death = asyncio.ensure_future(chan.dead.wait())
        try:
            await asyncio.wait(
                {work, death},
                timeout=max(0.0, deadline - time.monotonic()),
                return_when=asyncio.FIRST_COMPLETED,
            )
            if (reply := _reply(work)) is not None:
                return _from_reply(reply, cap)
            if death.done():  # the kernel died, or its socket broke
                return _with_output(await self._crashed(k), cap)
            # Timed out: interrupt, give the cell a grace period, else kill + restart.
            timeout_msg = f"timed out after {timeout:g}s"
            with contextlib.suppress(OSError):
                os.killpg(k.pgid or k.proc.pid, signal.SIGINT)
            await asyncio.wait(
                {work, death},
                timeout=self.config.interrupt_grace_s,
                return_when=asyncio.FIRST_COMPLETED,
            )
            if (reply := _reply(work)) is not None:
                res = _from_reply(reply, cap)
                return replace(res, status="timeout", error=f"{timeout_msg}; interrupted")
            restarted = await self._restart(k)
            return _with_output(
                ExecResult(
                    "timeout",
                    error=f"{timeout_msg}; did not respond to interrupt, kernel "
                    + ("restarted" if restarted else "killed"),
                    restarted=restarted,
                ),
                cap,
            )
        finally:
            chan.capture = None
            death.cancel()
            if not work.done():
                work.cancel()

    async def _crashed(self, k: _Kernel, reason: str | None = None) -> ExecResult:
        if reason is None:
            # the socket closes as the process dies: give its exit status a moment to land
            for _ in range(50):
                if k.proc.poll() is not None:
                    break
                await asyncio.sleep(0.01)
            reason = _exit_reason(k.proc.poll())
        restarted = await self._restart(k)
        return ExecResult("crashed", error=f"kernel died ({reason})", restarted=restarted)


def _reap(proc: Any) -> None:
    with contextlib.suppress(Exception):
        proc.wait(timeout=10)


def _reply(work: asyncio.Future[P.Message]) -> _RunReply | None:
    """The run's answer if the kernel gave one."""
    if not work.done() or work.cancelled():
        return None
    msg = work.result()
    if msg.error is not None:
        return _RunReply("error", error=f"kernel protocol error: {msg.error.message}")
    return P.decode_as(msg.result, _RunReply)


def _with_output(res: ExecResult, cap: _Capture) -> ExecResult:
    return replace(
        res,
        stdout=cap.stdout.value(),
        stderr=cap.stderr.value(),
        truncated=bool(cap.stdout.dropped or cap.stderr.dropped),
    )


def _from_reply(reply: _RunReply, cap: _Capture) -> ExecResult:
    status: ExecStatus = "ok" if reply.status == "ok" else "error"
    return _with_output(
        ExecResult(status, result=reply.result, error=reply.error, traceback=reply.traceback), cap
    )


def _exit_reason(returncode: int | None) -> str:
    if returncode is None:
        return "exit status unknown"
    if returncode < 0:
        try:
            return f"killed by {signal.Signals(-returncode).name}"
        except ValueError:
            return f"killed by signal {-returncode}"
    return f"exit code {returncode}"
