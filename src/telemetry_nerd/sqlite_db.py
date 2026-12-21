"""A SQLite database opened once per thread (telemetry-nerd-ix6r).

A sqlite3 connection is never shared between threads, with or without locks: sync MCP tools
run on anyio worker threads while HTTP handlers run on the event loop, and a statement from one
thread could otherwise land inside another thread's BEGIN IMMEDIATE transaction. Each thread
gets its own connection (sqlite3's default `check_same_thread=True` stays on), and SQLite's own
file locking serialises writers: WAL lets readers run beside one writer, and `busy_timeout`
makes a second writer wait instead of failing with "database is locked".

A connection closes when its thread ends (thread-local storage is released in that thread) or
when that thread calls `close()`. `close()` also refuses further use from any thread.

`:memory:` becomes a named shared-cache in-memory database so every thread sees the same data;
the opening thread's connection keeps it alive until `close()`.
"""

from __future__ import annotations

import itertools
import sqlite3
import threading
import weakref
from collections.abc import Callable, Iterable, Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Any

BUSY_TIMEOUT_MS = 30_000
_memory_ids = itertools.count(1)


class _Holder:
    """Owns one thread's connection and closes it in that thread when the thread ends."""

    __slots__ = ("__weakref__", "con", "owner")

    def __init__(self, con: sqlite3.Connection) -> None:
        self.con = con
        self.owner = threading.get_ident()

    def close(self) -> None:
        if self.con is not None and threading.get_ident() == self.owner:
            self.con.close()
            self.con = None  # type: ignore[assignment]

    def __del__(self) -> None:
        self.close()


class SqliteDB:
    """Connection-like facade: `execute`, `executemany`, `executescript` and `total_changes`
    go to the calling thread's own connection. `setup(con)` runs once, on the first one."""

    def __init__(
        self,
        path: str | Path,
        setup: Callable[[sqlite3.Connection], None] | None = None,
        busy_timeout_ms: int = BUSY_TIMEOUT_MS,
    ) -> None:
        self.path = str(path)
        if self.path == ":memory:":
            self._target = (
                f"file:telemetry-nerd-mem-{id(self)}-{next(_memory_ids)}?mode=memory&cache=shared"
            )
            self._uri = True
        else:
            self._target = self.path
            self._uri = False
        self._busy_timeout_ms = busy_timeout_ms
        self._local = threading.local()
        self._holders: weakref.WeakSet[_Holder] = weakref.WeakSet()
        self._holders_lock = threading.Lock()
        self._closed = False
        con = self.connection()  # the opening thread's connection; keeps :memory: alive
        if setup is not None:
            setup(con)

    def _open(self) -> sqlite3.Connection:
        con = sqlite3.connect(self._target, uri=self._uri, isolation_level=None)
        con.execute(f"PRAGMA busy_timeout={int(self._busy_timeout_ms)}")
        if not self._uri:
            con.execute("PRAGMA journal_mode=WAL")
        return con

    def connection(self) -> sqlite3.Connection:
        """The calling thread's connection, opened on first use."""
        if self._closed:
            raise sqlite3.ProgrammingError(f"database {self.path} is closed")
        holder = getattr(self._local, "holder", None)
        if holder is None or holder.con is None:
            holder = _Holder(self._open())
            self._local.holder = holder
            with self._holders_lock:
                self._holders.add(holder)
        return holder.con

    def execute(self, sql: str, parameters: Any = (), /) -> sqlite3.Cursor:
        return self.connection().execute(sql, parameters)

    def executemany(self, sql: str, parameters: Iterable[Any], /) -> sqlite3.Cursor:
        return self.connection().executemany(sql, parameters)

    def executescript(self, sql: str, /) -> sqlite3.Cursor:
        return self.connection().executescript(sql)

    @property
    def total_changes(self) -> int:
        return self.connection().total_changes

    @property
    def in_transaction(self) -> bool:
        return self.connection().in_transaction

    @contextmanager
    def transaction(self) -> Iterator[sqlite3.Connection]:
        """BEGIN IMMEDIATE on this thread's connection; COMMIT, or ROLLBACK on any error."""
        con = self.connection()
        con.execute("BEGIN IMMEDIATE")
        try:
            yield con
            con.execute("COMMIT")
        except BaseException:
            con.execute("ROLLBACK")
            raise

    def close(self) -> None:
        """Close the calling thread's connection and refuse further use. Other threads'
        connections close as those threads end (their owner must close them: sqlite3 refuses a
        close from another thread)."""
        self._closed = True
        holder = getattr(self._local, "holder", None)
        if holder is not None:
            holder.close()
            self._local.holder = None

    @property
    def open_connections(self) -> int:
        """How many threads hold an open connection (tests check nothing leaks)."""
        with self._holders_lock:
            holders = list(self._holders)
        return sum(1 for h in holders if h.con is not None)

    @property
    def closed(self) -> bool:
        return self._closed
