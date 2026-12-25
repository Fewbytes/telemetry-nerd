"""The tier-2 kernel: a small exec loop, one per workspace (spec 2026-12-24 section 7.3, decision 5).

    telemetry-nerd-compute kernel --parent-pid PID [--memory-mb N]   # the socketpair is fd 3

It replaces ipykernel and ZMQ: the daemon (Python or Rust) speaks the compute protocol's framing
to it, JSON-RPC 2.0 one message per line over a Unix socketpair (`TN_COMPUTE_FD`), messages as
msgspec structs. One request at a time, run on the main thread:

- the kernel sends `hello` (the compute `Hello`, `methods` = KERNEL_METHODS) once it is ready;
- `kernel.run {code, env, cwd}` runs a cell in the persistent namespace and answers
  `{status: ok|error, result, error, traceback}`. While it runs, what the cell writes to
  `sys.stdout` / `sys.stderr` is sent as `$/output {stream, text}` notifications (a background
  thread sends them, so a cell interrupted by SIGINT never leaves half a message on the socket);
  every notification of a run precedes its answer;
- `kernel.ingest {run_dir, node}` reads a finished run's outputs back (`exchange.plan.plan_ingest`)
  and answers what the daemon stores (the Rust daemon: it has no polars);
- `shutdown` answers and exits.

Timeouts are the daemon's: SIGINT to the kernel's process group raises KeyboardInterrupt in the
running cell (status `error`; the daemon reports `timeout`), and a cell that does not stop is
killed. SIGINT between runs is ignored. EOF on the socket (the daemon is gone) exits at once.
The last expression of a cell is its `result` (its repr, like a notebook's Out[]) unless the cell
ends with `;`. Each run first applies its env and cwd and binds tn/pl/np (`kernels.runtime`).

stdout and stderr of the process itself (C extensions, subprocesses) go to the kernel log.
"""

from __future__ import annotations

import ast
import builtins
import linecache
import os
import signal
import socket
import sys
import threading
import traceback
from typing import Any, Literal

import msgspec

from telemetry_nerd.compute import protocol as P

#: what the kernel answers besides `shutdown` (the compute Hello's `methods`)
KERNEL_METHODS = ("kernel.ingest", "kernel.run")
#: characters kept per stream while nothing reads them (a thread printing between runs)
_IDLE_CAP = 4 << 20
_FLUSH_S = 0.05


class RunParams(P.Strict):
    code: str
    env: dict[str, str] = msgspec.field(default_factory=dict)
    cwd: str | None = None


class RunResult(msgspec.Struct, omit_defaults=True):
    status: Literal["ok", "error"]
    result: str | None = None
    error: str | None = None
    traceback: str | None = None


class IngestParams(P.Strict):
    run_dir: str
    node: str


class Output(msgspec.Struct):
    stream: Literal["stdout", "stderr"]
    text: str


class _Sender:
    """The socket's one writer side: whole lines, under a lock."""

    def __init__(self, sock: socket.socket) -> None:
        self.sock = sock
        self.lock = threading.Lock()

    def send(self, data: bytes) -> None:
        with self.lock:
            self.sock.sendall(data)


class _Stream:
    """sys.stdout / sys.stderr during the kernel's life: text is buffered here (the main thread
    never writes to the socket while a cell runs) and sent by the flusher thread."""

    encoding = "utf-8"
    errors = "replace"

    def __init__(self, name: Literal["stdout", "stderr"], out: _Pump) -> None:
        self.name = name
        self._out = out

    def write(self, text: str) -> int:
        if not isinstance(text, str):
            raise TypeError(f"write() argument must be str, not {type(text).__name__}")
        self._out.put(self.name, text)
        return len(text)

    def writelines(self, lines: Any) -> None:
        for line in lines:
            self.write(line)

    def flush(self) -> None:
        pass

    def isatty(self) -> bool:
        return False

    def readable(self) -> bool:
        return False

    def writable(self) -> bool:
        return True

    def seekable(self) -> bool:
        return False

    def fileno(self) -> int:
        import io

        raise io.UnsupportedOperation("the kernel's streams have no file descriptor")

    @property
    def closed(self) -> bool:
        return False


class _Pump:
    """Buffered output of both streams, sent as `$/output` by one background thread."""

    def __init__(self, sender: _Sender) -> None:
        self.sender = sender
        self.lock = threading.Lock()
        self.wake = threading.Condition(self.lock)
        self.parts: list[tuple[str, str]] = []
        self.size = 0
        self.dropped = 0
        self.idle = True
        #: one sender at a time, take-and-send as one step: output keeps its order, and a run's
        #: last output is on the socket before its answer
        self.flushing = threading.Lock()
        threading.Thread(target=self._loop, name="tn-kernel-output", daemon=True).start()

    def put(self, stream: str, text: str) -> None:
        if not text:
            return
        with self.lock:
            if self.idle and self.size > _IDLE_CAP:
                self.dropped += len(text)
                return
            if self.parts and self.parts[-1][0] == stream:
                self.parts[-1] = (stream, self.parts[-1][1] + text)
            else:
                self.parts.append((stream, text))
            self.size += len(text)

    def _take(self) -> list[tuple[str, str]]:
        with self.lock:
            parts, self.parts, self.size = self.parts, [], 0
        return parts

    def _send(self, parts: list[tuple[str, str]]) -> None:
        for stream, text in parts:
            self.sender.send(P.notification("$/output", Output(stream, text)))  # type: ignore[arg-type]

    def _loop(self) -> None:
        while True:
            with self.lock:
                self.wake.wait(_FLUSH_S)
            try:
                with self.flushing:
                    self._send(self._take())
            except OSError:
                os._exit(0)  # the daemon is gone

    def flush(self) -> None:
        """Send what is buffered now (the main thread, after a run, before its answer)."""
        with self.flushing:
            self._send(self._take())


class _Interrupts:
    """SIGINT raises KeyboardInterrupt only while a cell runs."""

    def __init__(self) -> None:
        self.running = False
        signal.signal(signal.SIGINT, self._on_sigint)

    def _on_sigint(self, signum: int, frame: Any) -> None:
        if self.running:
            raise KeyboardInterrupt


class Kernel:
    def __init__(self, sock: socket.socket) -> None:
        self.sock = sock
        self.sender = _Sender(sock)
        self.pump = _Pump(self.sender)
        self.ns: dict[str, Any] = {"__name__": "__main__", "__builtins__": builtins}
        self.ns["display"] = _display
        self.cells = 0
        self.interrupts = _Interrupts()

    def serve(self) -> None:
        sys.stdout = _Stream("stdout", self.pump)  # type: ignore[assignment]
        sys.stderr = _Stream("stderr", self.pump)  # type: ignore[assignment]
        from telemetry_nerd.compute import version

        hello = version.info(heavy=False)
        hello.methods = list(KERNEL_METHODS)
        self.sender.send(P.notification("hello", hello))
        f = self.sock.makefile("rb")
        while True:
            try:
                line = f.readline()
            except KeyboardInterrupt:  # pragma: no cover - SIGINT is ignored between runs
                continue
            except OSError:
                line = b""
            if not line:
                os._exit(0)  # the daemon closed the socket
            if not line.strip():
                continue
            try:
                msg = P.decode_message(line)
            except (msgspec.DecodeError, msgspec.ValidationError) as e:
                self.sender.send(P.encode(P.Response(None, error=P.Error(P.PARSE_ERROR, str(e)))))
                continue
            if msg.id is None:
                continue
            if msg.method == "shutdown":
                self.sender.send(P.encode(P.Response(msg.id, result=None)))
                os._exit(0)
            self.sender.send(P.encode(self.answer(msg)))

    def answer(self, msg: P.Message) -> P.Response:
        try:
            if msg.method == "kernel.run":
                params = P.decode_as(msg.params, RunParams)
                with self.pump.lock:
                    self.pump.idle = False
                try:
                    res = self.run(params)
                finally:
                    with self.pump.lock:
                        self.pump.idle = True
                    self.pump.flush()
                return P.Response(msg.id, result=res)
            if msg.method == "kernel.ingest":
                params = P.decode_as(msg.params, IngestParams)
                from telemetry_nerd.exchange.plan import plan_ingest

                return P.Response(msg.id, result=plan_ingest(params.run_dir, params.node))
            if msg.method == "ping":
                return P.Response(msg.id, result="pong")
        except (msgspec.DecodeError, msgspec.ValidationError) as e:
            return P.Response(msg.id, error=P.Error(P.INVALID_PARAMS, str(e)))
        except Exception as e:  # noqa: BLE001 - every request is answered
            traceback.print_exc(file=sys.__stderr__)
            return P.Response(
                msg.id,
                error=P.Error(P.HANDLER_ERROR, f"{type(e).__name__}: {e}",
                              P.ErrorData(kind="internal", type=type(e).__name__)),
            )  # fmt: skip
        return P.Response(
            msg.id, error=P.Error(P.METHOD_NOT_FOUND, f"unknown method {msg.method!r}")
        )

    # --- one cell ---------------------------------------------------------------------------

    def run(self, params: RunParams) -> RunResult:
        from telemetry_nerd.kernels import runtime

        self.cells += 1
        name = f"<cell {self.cells}>"
        self.interrupts.running = True
        try:
            try:
                runtime.begin_run(params.env, params.cwd)
                runtime.provide(self.ns)
                return self._execute(params.code, name)
            except BaseException as e:  # noqa: BLE001 - the cell's failure is its answer
                return _failed(e)
        finally:
            self.interrupts.running = False

    def _execute(self, code: str, name: str) -> RunResult:
        linecache.cache[name] = (len(code), None, code.splitlines(keepends=True), name)
        tree = ast.parse(code, name, "exec")
        last: ast.expr | None = None
        if tree.body and isinstance(tree.body[-1], ast.Expr) and not _silenced(code):
            last = tree.body.pop().value  # type: ignore[attr-defined]
        exec(compile(tree, name, "exec"), self.ns)  # noqa: S102 - running the cell is the point
        if last is None:
            return RunResult("ok")
        value = eval(compile(ast.Expression(last), name, "eval"), self.ns)
        if value is None:
            return RunResult("ok")
        self.ns["_"] = value
        return RunResult("ok", result=repr(value))


def _silenced(code: str) -> bool:
    """A cell whose last line ends with `;` shows no result (as in a notebook)."""
    lines = [ln for ln in code.rstrip().splitlines() if ln.strip()]
    return bool(lines) and lines[-1].split("#", 1)[0].rstrip().endswith(";")


def _display(*objs: Any, **_: Any) -> None:
    """`display(x)` as in a notebook: its text form on stdout."""
    for obj in objs:
        print(repr(obj))


def _failed(e: BaseException) -> RunResult:
    name = type(e).__name__
    text = str(e)
    if isinstance(e, SystemExit):
        text = "" if e.code is None else str(e.code)
    tb = e.__traceback__
    # the frames of this module are the kernel's, not the cell's
    while tb is not None and tb.tb_frame.f_code.co_filename == __file__:
        tb = tb.tb_next
    if isinstance(e, SyntaxError):
        lines = traceback.format_exception_only(type(e), e)
    else:
        lines = traceback.format_exception(type(e), e, tb)
    return RunResult(
        "error",
        error=f"{name}: {text}" if text else name,
        traceback="".join(lines).rstrip("\n") or None,
    )


def serve_fd(fd: int) -> None:
    Kernel(socket.socket(fileno=fd)).serve()
