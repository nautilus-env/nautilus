import asyncio
import sys
from pathlib import Path

from pyclient import Nautilus
from pyclient._internal.raw import raw_request
from pyclient.errors.errors import HandshakeError, ProtocolError


SLOW_SQL = "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<1000000000) SELECT sum(x) FROM n"


async def async_checks():
    events = []
    db = Nautilus(rpc_timeout=None, connect_timeout=5)
    db.on_query(events.append)
    await asyncio.gather(db.connect(), db.connect())
    try:
        pid = db.engine._pid
        request = asyncio.create_task(db.query_raw(SLOW_SQL))
        stream = db._stream_rpc("query.queryRaw", raw_request(SLOW_SQL, ()))
        chunk = asyncio.create_task(anext(stream))
        while not db._pending or not db._stream_queues:
            await asyncio.sleep(0)
        db.engine._process.kill()
        failures = await asyncio.wait_for(asyncio.gather(request, chunk, return_exceptions=True), timeout=5)
        assert all(isinstance(result, ProtocolError) for result in failures), failures
        assert db.engine._pid == pid
        results = await asyncio.gather(*(db.query_raw("SELECT 42 AS value") for _ in range(8)))
        assert results == [[{"value": 42}]] * 8
        assert db.engine._pid != pid
        assert len(events) == 8
    finally:
        await db.disconnect()

    try:
        await db.query_raw("SELECT 1")
    except ProtocolError:
        pass
    else:
        raise AssertionError("an explicitly disconnected client restarted")


def sync_checks():
    with Nautilus(connect_timeout=5) as db:
        process = db.engine._process
        process.kill()
        asyncio.run_coroutine_threadsafe(process.wait(), db._sync_loop).result(5)
        assert db.query_raw("SELECT 42 AS value") == [{"value": 42}]
        assert db.engine._process is not process

    with Nautilus(auto_restart=False) as db:
        process = db.engine._process
        process.kill()
        asyncio.run_coroutine_threadsafe(process.wait(), db._sync_loop).result(5)
        try:
            db.query_raw("SELECT 1")
        except ProtocolError:
            pass
        else:
            raise AssertionError("restart explicitly disabled")


async def startup_timeout():
    db = Nautilus(connect_timeout=0.1, rpc_timeout=None)
    try:
        await asyncio.wait_for(db.connect(), timeout=5)
    except HandshakeError as error:
        assert "timed out" in str(error), error
        assert db.engine._pid is None
    else:
        raise AssertionError("startup timeout was ignored")


if sys.argv[1] == "timeout":
    asyncio.run(startup_timeout())
else:
    Path(__file__).with_name("engine_restart.sqlite").touch()
    if sys.argv[1] == "sync":
        sync_checks()
    else:
        asyncio.run(async_checks())
print("engine_restart=ok")
