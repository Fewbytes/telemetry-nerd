"""workspace.db is never shared across threads: each thread has its own connection
(telemetry-nerd-ix6r)."""

import sqlite3
import threading

import pytest

from telemetry_nerd.core.events import EventLog
from telemetry_nerd.workspace.db import open_workspace_db


def _rows(db) -> list[str]:
    return [r[0] for r in db.execute("SELECT key FROM workspace_settings ORDER BY key")]


def test_write_from_another_thread_waits_for_an_open_transaction(tmp_path):
    """Thread A holds BEGIN IMMEDIATE and rolls back; thread B's write must not land inside
    A's transaction (lost with A's rollback) but wait for it and then commit on its own."""
    db = open_workspace_db(tmp_path / "workspace.db")
    in_txn, release, b_done = threading.Event(), threading.Event(), threading.Event()
    errors: list[BaseException] = []

    def a() -> None:
        try:
            db.execute("BEGIN IMMEDIATE")
            db.execute("INSERT INTO workspace_settings VALUES ('a', '1')")
            in_txn.set()
            release.wait(10)
            db.execute("ROLLBACK")
        except sqlite3.Error as e:  # reported below
            errors.append(e)
            in_txn.set()

    def b() -> None:
        try:
            in_txn.wait(10)
            db.execute("INSERT INTO workspace_settings VALUES ('b', '1')")
        except sqlite3.Error as e:  # reported below
            errors.append(e)
        finally:
            b_done.set()

    ta, tb = threading.Thread(target=a), threading.Thread(target=b)
    ta.start()
    tb.start()
    # A shared connection lets B's insert run at once, inside A's transaction; with a
    # connection per thread B blocks on A's write lock until A rolls back.
    finished_early = b_done.wait(0.5)
    release.set()
    ta.join(10)
    tb.join(10)
    assert errors == []
    assert not finished_early, "B wrote while A held its transaction"
    assert _rows(db) == ["b"]
    db.close()


def _in_thread(fn):
    out: list = []
    t = threading.Thread(target=lambda: out.append(fn()))
    t.start()
    t.join(10)
    return out[0]


def test_each_thread_has_its_own_connection_and_it_closes_when_the_thread_ends(tmp_path):
    db = open_workspace_db(tmp_path / "workspace.db")
    mine = db.connection()
    started, finish = threading.Event(), threading.Event()
    seen: list = []

    def worker() -> None:
        seen.append(db.connection())
        started.set()
        finish.wait(10)

    t = threading.Thread(target=worker)
    t.start()
    started.wait(10)
    assert seen[0] is not mine
    assert db.open_connections == 2
    finish.set()
    t.join(10)
    # the worker's connection was closed in its own thread as it ended
    assert db.open_connections == 1
    assert db.connection() is mine
    db.close()
    assert db.open_connections == 0


def test_connections_wait_for_a_writer_and_use_wal(tmp_path):
    db = open_workspace_db(tmp_path / "workspace.db")
    assert db.execute("PRAGMA journal_mode").fetchone()[0] == "wal"
    assert _in_thread(lambda: db.execute("PRAGMA busy_timeout").fetchone()[0]) > 0
    db.close()


def test_close_refuses_further_use_from_every_thread(tmp_path):
    db = open_workspace_db(tmp_path / "workspace.db")
    con = db.connection()
    db.close()
    with pytest.raises(sqlite3.ProgrammingError):
        con.execute("SELECT 1")
    with pytest.raises(sqlite3.ProgrammingError, match="closed"):
        db.execute("SELECT 1")
    err = _in_thread(lambda: pytest.raises(sqlite3.ProgrammingError, db.connection))
    assert "closed" in str(err.value)


def test_memory_database_is_shared_by_every_thread():
    db = open_workspace_db(":memory:")
    _in_thread(lambda: db.execute("INSERT INTO workspace_settings VALUES ('t', '1')"))
    assert _rows(db) == ["t"]
    db.close()


def test_two_memory_databases_are_separate():
    one, two = open_workspace_db(":memory:"), open_workspace_db(":memory:")
    one.execute("INSERT INTO workspace_settings VALUES ('one', '1')")
    assert _rows(two) == []
    one.close()
    two.close()


def test_event_log_transaction_belongs_to_its_thread(tmp_path):
    """A second thread's append is not swallowed into another thread's open transaction."""
    db = open_workspace_db(tmp_path / "workspace.db")
    log = EventLog(db, clock=lambda: 1)
    in_txn, release = threading.Event(), threading.Event()

    def a() -> None:
        try:
            with log.transaction():
                log.append("user", "thread.message", payload={"by": "a"})
                in_txn.set()
                release.wait(10)
                raise RuntimeError("roll back")
        except RuntimeError:
            pass

    ta = threading.Thread(target=a)
    ta.start()
    in_txn.wait(10)
    tb = threading.Thread(target=lambda: log.append("user", "thread.message", payload={"by": "b"}))
    tb.start()
    tb.join(0.3)
    release.set()
    ta.join(10)
    tb.join(10)
    assert [e.payload["by"] for e in log.since(0)] == ["b"]
    db.close()
