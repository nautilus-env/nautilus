import asyncio
import sqlite3
import sys
from pathlib import Path

from pyclient import Nautilus, QueryEvent, off_query, on_query
from pyclient._internal import observability

SYNC = len(sys.argv) > 1 and sys.argv[1] == "sync"
DDL = (
    "CREATE TABLE accounts (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT NOT NULL UNIQUE, "
    "score INTEGER NOT NULL DEFAULT 7)"
)
seen: list = []


@on_query
def remember(event: QueryEvent) -> None:
    seen.append((event.client, event.operation))


def taken() -> list:
    events = list(seen)
    seen.clear()
    return events


async def run_async() -> None:
    a = Nautilus()
    b = Nautilus()
    await a.connect()
    await b.connect()
    try:
        await a.execute_raw(DDL)
        assert taken() == [(a, "executeRaw")], seen
        await b.account.count()
        assert taken() == [(b, "Count")], seen

        off_query(remember)
        await a.account.count()
        await b.account.count()
        assert taken() == [], seen

        own: list = []
        b.on_query(own.append)
        on_query(remember)
        await a.account.count()
        assert taken() == [(a, "Count")], seen

        operations = []

        async def later(event: QueryEvent) -> None:
            operations.append(event.operation)

        on_query(later)
        await b.account.find_many()
        await asyncio.sleep(0)
        assert taken() == [(b, "Query")] and operations == ["Query"], (seen, operations)
        off_query(later)

        off_query(remember)
        await a.account.count()
        own.clear()
        await b.account.count()
        assert taken() == [] and [e.operation for e in own] == ["Count"], (seen, own)
        b.off_query(own.append)

        await b.disconnect()
        assert set(observability._CLIENTS) == {a}, set(observability._CLIENTS)
        on_query(remember)
        await b.connect()
        await b.account.count()
        assert taken() == [(b, "Count")], seen
    finally:
        await a.disconnect()
        await b.disconnect()
    assert not set(observability._CLIENTS), set(observability._CLIENTS)


def run_sync() -> None:
    with Nautilus() as a:
        a.execute_raw(DDL)
        assert taken() == [(a, "executeRaw")], seen

        off_query(remember)
        a.account.count()
        assert taken() == [], seen

        on_query(remember)
        a.account.count()
        assert taken() == [(a, "Count")], seen


sqlite3.connect(Path(__file__).parent / "process_query_events.sqlite").close()
if SYNC:
    run_sync()
else:
    asyncio.run(run_async())
print("process_query_events=ok")
