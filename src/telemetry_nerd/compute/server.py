"""The compute worker (spec 2.1-2.6): one request at a time on the main thread.

    telemetry-nerd-compute serve                     # the daemon passes the socketpair as fd 3
    telemetry-nerd-compute serve --listen unix:PATH  # by hand, for a debugger (TN_COMPUTE_ATTACH)
    telemetry-nerd-compute --version --json          # the cheap probe: no numpy

The worker sends `hello` before anything else. A reader thread reads the socket: requests go to
the main thread in order; `$/cancelRequest` for the running request interrupts it at the next
Python bytecode (a signal to the main thread raises `Cancelled` there; numpy's C loops finish
first, and the daemon kills a worker that does not answer within 2 s). EOF on the socket (the
daemon died) exits the process at once, from the reader thread.

stdout and stderr go to compute.log (the daemon redirects them): library warnings never reach
the protocol stream."""

from __future__ import annotations

import os
import queue
import signal
import socket
import sys
import threading
import traceback
from typing import Any

import msgspec

from telemetry_nerd.compute import protocol as P

CANCEL_SIGNAL = signal.SIGUSR1


class Cancelled(Exception):
    """The daemon cancelled the running request (spec 2.4)."""


class _State:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.running: int | str | None = None
        self.cancel: int | str | None = None


class Worker:
    def __init__(self, sock: socket.socket) -> None:
        self.sock = sock
        self.wlock = threading.Lock()
        self.inbox: queue.Queue[P.Message | None] = queue.Queue()
        self.state = _State()
        self.main = threading.main_thread().ident

    # --- io --------------------------------------------------------------------------------------
    def send(self, data: bytes) -> None:
        with self.wlock:
            self.sock.sendall(data)

    def notify(self, method: str, params: Any) -> None:
        self.send(P.notification(method, params))

    def _reader(self, exit_on_eof: bool) -> None:
        f = self.sock.makefile("rb")
        try:
            for line in f:
                if not line.strip():
                    continue
                try:
                    msg = P.decode_message(line)
                except (msgspec.DecodeError, msgspec.ValidationError) as e:
                    self.send(P.encode(P.Response(id=None, error=P.Error(P.PARSE_ERROR, str(e)))))
                    continue
                if msg.method == "$/cancelRequest":
                    self._cancel(msg)
                    continue
                self.inbox.put(msg)
        except OSError:
            pass
        if exit_on_eof:
            os._exit(0)  # the daemon is gone: nothing to answer to (spec 2.2)
        self.inbox.put(None)

    def _cancel(self, msg: P.Message) -> None:
        try:
            rid = P.decode_any(msg.params or b"{}").get("id")
        except (msgspec.DecodeError, AttributeError):
            return
        with self.state.lock:
            if rid is None or rid != self.state.running:
                return
            self.state.cancel = rid
        signal.pthread_kill(self.main, CANCEL_SIGNAL)

    def _on_signal(self, signum, frame) -> None:
        with self.state.lock:
            hit = self.state.cancel is not None and self.state.cancel == self.state.running
            if hit:
                self.state.cancel = None
        if hit:
            raise Cancelled()

    # --- loop ------------------------------------------------------------------------------------
    def run(self, *, exit_on_eof: bool = True) -> None:
        from telemetry_nerd.compute import handlers, version  # noqa: F401 - imported before hello

        signal.signal(CANCEL_SIGNAL, self._on_signal)
        threading.Thread(target=self._reader, args=(exit_on_eof,), daemon=True).start()
        self.notify("hello", version.info(heavy=True))
        while True:
            msg = self.inbox.get()
            if msg is None:
                return
            if msg.id is None:
                continue  # a notification the worker does not act on
            if msg.method == "shutdown":
                self.send(P.encode(P.Response(id=msg.id, result=None)))
                return
            self.send(P.encode(self._answer(msg)))

    def _answer(self, msg: P.Message) -> P.Response:
        rid = msg.id
        if msg.method == "ping":
            return P.Response(id=rid, result="pong")
        if msg.method not in P.METHODS:
            return P.Response(
                id=rid, error=P.Error(P.METHOD_NOT_FOUND, f"unknown method {msg.method!r}")
            )
        try:
            params = P.decode_as(msg.params or b"{}", P.Params)
        except (msgspec.DecodeError, msgspec.ValidationError) as e:
            return P.Response(id=rid, error=P.Error(P.INVALID_PARAMS, str(e)))
        with self.state.lock:
            self.state.running, self.state.cancel = rid, None
        try:
            from telemetry_nerd.compute.handlers import handle

            result = handle(msg.method, params)
            with self.state.lock:
                self.state.running = None
            return P.Response(id=rid, result=result)
        except Cancelled:
            return P.Response(id=rid, error=P.Error(
                P.CANCELLED, "cancelled", P.ErrorData(kind="cancelled", type="Cancelled"),
            ))  # fmt: skip
        except msgspec.ValidationError as e:
            return P.Response(id=rid, error=P.Error(P.INVALID_PARAMS, str(e)))
        except Exception as e:  # noqa: BLE001 - every failure answers the request
            return P.Response(id=rid, error=_error(msg.method, e))
        finally:
            with self.state.lock:
                self.state.running = self.state.cancel = None


def _error(method: str, e: Exception) -> P.Error:
    from telemetry_nerd.analysis.resample import NotApplicable
    from telemetry_nerd.model.errors import NotFound

    if isinstance(e, NotFound):
        return P.Error(P.HANDLER_ERROR, str(e), P.ErrorData(kind="not_found", type="NotFound"))
    if isinstance(e, ValueError):
        extra = {"condition": e.condition} if isinstance(e, NotApplicable) else None
        return P.Error(
            P.HANDLER_ERROR, str(e),
            P.ErrorData(kind="refused", type=type(e).__name__, extra=extra),
        )  # fmt: skip
    print(f"compute: {method} failed", file=sys.stderr)
    traceback.print_exc(file=sys.stderr)
    sys.stderr.flush()
    return P.Error(
        P.HANDLER_ERROR, f"{type(e).__name__}: {e}",
        P.ErrorData(kind="internal", type=type(e).__name__),
    )  # fmt: skip


def serve_fd(fd: int) -> None:
    Worker(socket.socket(fileno=fd)).run()


def serve_listen(address: str) -> None:
    """Debug mode (spec 2.1): accept connections one at a time on a Unix socket."""
    path = address.removeprefix("unix:")
    if os.path.exists(path):
        os.unlink(path)
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(path)
    srv.listen(1)
    print(f"telemetry-nerd-compute: listening on unix:{path}", file=sys.stderr, flush=True)
    while True:
        conn, _ = srv.accept()
        Worker(conn).run(exit_on_eof=False)
        conn.close()
