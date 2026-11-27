import asyncio
import http.server
import os
import sqlite3
import sys
import threading
import types
from pathlib import Path

TRACE_ID = "4bf92f3577b34da6a3ce929d0e0e4736"
PARENT_SPAN_ID = "00f067aa0ba902b7"
SYNC = len(sys.argv) > 1 and sys.argv[1] == "sync"
received = []


class Collector(http.server.BaseHTTPRequestHandler):
    def do_POST(self) -> None:
        received.append((self.path, self.rfile.read(int(self.headers["Content-Length"]))))
        self.send_response(200)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *args) -> None:
        pass


collector = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Collector)
threading.Thread(target=collector.serve_forever, daemon=True).start()
for name in [
    "OTEL_SDK_DISABLED",
    "OTEL_TRACES_EXPORTER",
    "OTEL_EXPORTER_OTLP_PROTOCOL",
    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
]:
    os.environ.pop(name, None)
os.environ["OTEL_EXPORTER_OTLP_ENDPOINT"] = f"http://127.0.0.1:{collector.server_port}"

# Stands in for opentelemetry-api: its propagator writes the active span.
active = {}
propagate = types.ModuleType("opentelemetry.propagate")
propagate.inject = lambda carrier: carrier.update(active)
sys.modules.setdefault("opentelemetry", types.ModuleType("opentelemetry"))
sys.modules["opentelemetry.propagate"] = propagate

from pyclient import Nautilus, QueryEvent  # noqa: E402

DDL = (
    "CREATE TABLE accounts (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT NOT NULL UNIQUE, "
    "score INTEGER NOT NULL DEFAULT 7)"
)


def check_created(events: list) -> None:
    [event] = events
    assert isinstance(event, QueryEvent), event
    assert event.operation == "Insert", event
    assert event.sql.startswith('INSERT INTO "accounts"'), event.sql
    assert event.params == ["a@x"], event.params
    assert event.success and event.transaction_id is None, event
    assert isinstance(event.request_id, int), event
    assert event.started_at.utcoffset().total_seconds() == 0, event.started_at
    assert event.duration_ms >= 0, event


def check_exported() -> None:
    bodies = [body for path, body in received if path == "/v1/traces"]
    assert any(
        bytes.fromhex(TRACE_ID) in body and bytes.fromhex(PARENT_SPAN_ID) in body for body in bodies
    ), received
    collector.shutdown()


async def run_async() -> None:
    sqlite3.connect(Path(__file__).parent / "query_events.sqlite").close()
    events: list = []
    db = Nautilus()
    db.on_query(events.append)
    await db.connect()
    try:
        await db.execute_raw(DDL)
        assert [(e.operation, e.sql) for e in events] == [("executeRaw", DDL)], events
        events.clear()

        await db.account.create({"email": "a@x"})
        check_created(events)
        events.clear()

        seen = []

        async def remember(event: QueryEvent) -> None:
            seen.append(event.operation)

        def broken(event: QueryEvent) -> None:
            raise RuntimeError("a listener that fails")

        db.on_query(broken)
        db.on_query(remember)
        assert await db.account.count() == 1
        await asyncio.sleep(0)
        assert [e.operation for e in events] == ["Count"], events
        assert seen == ["Count"], seen
        db.off_query(broken)
        db.off_query(remember)
        events.clear()

        try:
            await db.query_raw("SELECT * FROM missing")
        except Exception:
            pass
        else:
            raise AssertionError("a missing table was read")
        [failed] = events
        assert (failed.operation, failed.success) == ("queryRaw", False), failed
        events.clear()

        async with db.transaction() as tx:
            await tx.account.create({"email": "b@x"})
        [inside] = events
        assert inside.transaction_id is not None and inside.operation == "Insert", inside
        events.clear()

        db.off_query(events.append)
        await db.account.count()
        assert events == [], events
        db.on_query(events.append)
        await db.account.find_many()
        assert [e.operation for e in events] == ["Query"], events

        active["traceparent"] = f"00-{TRACE_ID}-{PARENT_SPAN_ID}-01"
        await db.account.count()
        active.clear()
    finally:
        await db.disconnect()
    check_exported()


def run_sync() -> None:
    sqlite3.connect(Path(__file__).parent / "query_events.sqlite").close()
    events: list = []
    threads = set()

    def remember(event: QueryEvent) -> None:
        threads.add(threading.get_ident())
        events.append(event)

    with Nautilus() as db:
        db.execute_raw(DDL)
        db.on_query(remember)
        db.account.create({"email": "a@x"})
        check_created(events)
        assert threads and threading.get_ident() not in threads, threads
        events.clear()

        db.off_query(remember)
        db.account.count()
        assert events == [], events
        db.on_query(remember)
        db.account.count()
        assert [e.operation for e in events] == ["Count"], events

        active["traceparent"] = f"00-{TRACE_ID}-{PARENT_SPAN_ID}-01"
        db.account.count()
        active.clear()
    check_exported()


if SYNC:
    run_sync()
else:
    asyncio.run(run_async())
print("query_events=ok")
