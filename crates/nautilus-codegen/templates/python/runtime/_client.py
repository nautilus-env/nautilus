"""Main Nautilus client with JSON-RPC communication."""

from __future__ import annotations

import asyncio
import atexit
import inspect
import json
import logging
import os
import threading
from datetime import datetime
from decimal import Decimal
from enum import Enum
from types import TracebackType
from typing import Any, AsyncIterator, Awaitable, Callable, Dict, Generic, List, Optional, Set, TypeVar, cast, overload
from uuid import UUID

C = TypeVar("C")
T = TypeVar("T")
ClientT = TypeVar("ClientT", bound="NautilusClient")

_RPC_TIMEOUT_S: float = 30.0
_STDERR_DRAIN_TIMEOUT_S: float = 1.0
_CONNECT_TIMEOUT_S: float = 30.0
_SYNC_LOOP_JOIN_TIMEOUT_S: int = 10
_STREAM_END = object()
_logger = logging.getLogger("nautilus")

from .engine import EnginePoolOptions, EngineProcess
from .observability import (
    QueryEvent,
    QueryListener,
    process_listeners,
    trace_context,
    track_client,
    untrack_client,
)
from .codec import Interval, serialize_wire_value
from ..errors.errors import HandshakeError, ProtocolError, TransactionError, TransactionTimeoutError
from .protocol import (
    PROTOCOL_VERSION,
    JsonRpcRequest,
    JsonRpcResponse,
    keyed_rows,
    merge_row_sets,
    parse_message,
)
from .transaction import IsolationLevel, TransactionClient


def _build_engine_error(stderr: str, schema_path: str) -> str:
    """Build a human-readable error message when the engine process exits unexpectedly."""
    if stderr:
        stderr_lower = stderr.lower()
        if "database_url" in stderr_lower or "environment variable" in stderr_lower:
            return (
                "Engine failed to start: DATABASE_URL is not set or invalid.\n"
                "Add DATABASE_URL to your .env file or set it as an environment variable.\n"
                f"Details: {stderr}"
            )
        if "connection refused" in stderr_lower or "could not connect" in stderr_lower:
            return (
                "Engine could not connect to the database.\n"
                "Make sure your database is running and DATABASE_URL is correct.\n"
                f"Details: {stderr}"
            )
        if "no such file" in stderr_lower or "not found" in stderr_lower:
            return (
                "Engine failed to start: a required file was not found.\n"
                f"Details: {stderr}"
            )
        return f"Engine process exited unexpectedly.\nDetails: {stderr}"

    if not os.path.isfile(schema_path):
        return (
            f"Engine failed to start: schema file not found at:\n"
            f"  {schema_path}\n"
            "Re-run 'nautilus generate' from the directory containing your schema file."
        )
    if not os.environ.get("DATABASE_URL"):
        return (
            "Engine failed to start: DATABASE_URL is not set.\n"
            "Add DATABASE_URL to your .env file or set it as an environment variable."
        )
    return "Engine process exited unexpectedly (no output on stderr)."


def _json_default(obj: Any) -> Any:
    """JSON serializer for types not handled by the stdlib encoder."""
    if isinstance(obj, UUID):
        return str(obj)
    if isinstance(obj, datetime):
        return obj.isoformat()
    if isinstance(obj, Decimal):
        return str(obj)
    if isinstance(obj, Enum):
        return obj.value
    if isinstance(obj, Interval):
        return str(obj)
    if isinstance(obj, (bytes, bytearray, memoryview)):
        return serialize_wire_value(obj)
    serialized = serialize_wire_value(obj)
    if serialized is not obj:
        return serialized
    raise TypeError(f"Object of type {type(obj).__name__} is not JSON serializable")


async def _read_message(stdout: asyncio.StreamReader) -> bytes:
    """Read one newline-terminated engine message, however long it is.

    ``readline`` raises on a line longer than the reader's buffer limit, after
    dropping what it had buffered, so one large result would cut the stream.
    Here the limit only bounds each read: a longer message is taken in pieces
    until its newline. Returns ``b""`` at end of file, as ``readline`` does.
    """
    pieces: list[bytes] = []
    while True:
        try:
            pieces.append(await stdout.readuntil(b"\n"))
        except asyncio.LimitOverrunError as overrun:
            pieces.append(await stdout.readexactly(overrun.consumed))
            continue
        except asyncio.IncompleteReadError as eof:
            pieces.append(eof.partial)
        return b"".join(pieces)


_GLOBAL_INSTANCE: Optional[NautilusClient] = None
_auto_register_lock = threading.Lock()


class NautilusClient:
    """Nautilus database client.

    Manages engine process lifecycle, multiplexes JSON-RPC requests,
    and provides the base RPC layer for generated model delegates.
    """

    def __init__(
        self,
        schema_path: str,
        engine_path: Optional[str] = None,
        migrate: bool = False,
        auto_register: bool = False,
        pool_options: Optional[EnginePoolOptions] = None,
        rpc_timeout: Optional[float] = _RPC_TIMEOUT_S,
        connect_timeout: Optional[float] = _CONNECT_TIMEOUT_S,
        auto_restart: bool = True,
    ) -> None:
        """Initialize the Nautilus client.

        Args:
            schema_path: Path to the Nautilus schema file.
            engine_path: Optional path to the nautilus binary.
            migrate: If True, run DDL migrations on engine startup.
            auto_register: If True, register this instance globally for model.nautilus access.
            pool_options: Optional engine-level pool overrides for the subprocess.
            rpc_timeout: Seconds to wait for each engine response, or None to
                wait indefinitely. A request that times out is cancelled.
            connect_timeout: Seconds to wait for startup and handshake, or None
                to wait indefinitely.
            auto_restart: Start a new engine on the next operation after a crash.
        """
        self.schema_path = schema_path
        self.engine = EngineProcess(engine_path, migrate=migrate, pool_options=pool_options)
        self._rpc_timeout = rpc_timeout
        self._connect_timeout = connect_timeout
        self._auto_restart = auto_restart

        self._request_id = 0
        self._pending: Dict[int, asyncio.Future[Any]] = {}
        self._partial_data: Dict[int, list[Any]] = {}
        self._stream_queues: Dict[int, asyncio.Queue[Any]] = {}
        self._reader_task: Optional[asyncio.Task[None]] = None
        self._writer_lock = asyncio.Lock()
        self._connection_lock = asyncio.Lock()
        self._connected = False
        self._handshake_done = False
        self._delegates: Dict[str, Any] = {}
        self._query_listeners: List[QueryListener] = []
        self._query_events_on = False
        self._query_events_lock = threading.Lock()
        self._listener_tasks: Set[asyncio.Future[Any]] = set()
        self._auto_registered = False
        self._atexit_handler: Optional[Callable[[], None]] = None
        self._loop: Optional[asyncio.AbstractEventLoop] = None
        self._loop_close_original: Optional[Callable[[], None]] = None
        self._loop_close_patch: Optional[Callable[[], None]] = None

        self._sync_loop: Optional[asyncio.AbstractEventLoop] = None
        self._sync_thread: Optional[threading.Thread] = None
        self._sync_loop_lock = threading.Lock()

        if auto_register:
            self._set_as_global_instance()

    async def __aenter__(self: ClientT) -> ClientT:
        """Async context manager entry."""
        await self.connect()
        return self

    async def __aexit__(self, exc_type: type[BaseException] | None, exc_val: BaseException | None, exc_tb: TracebackType | None) -> None:
        """Async context manager exit."""
        await self.disconnect()
        if self._auto_registered:
            self._clear_global_instance()

    async def connect(self) -> None:
        """Connect to the engine and perform handshake."""
        async with self._connection_lock:
            await self._connect_engine()

    def _engine_ready(self) -> bool:
        return (
            self._handshake_done and self.engine.is_running()
            and self._reader_task is not None and not self._reader_task.done()
        )

    async def _connect_engine(self) -> None:
        if self._connected and self._engine_ready():
            return
        await self._stop_engine(ProtocolError("Engine process exited unexpectedly"), force=True)
        try:
            await asyncio.wait_for(self._start_engine(), timeout=self._connect_timeout)
        except asyncio.TimeoutError as e:
            await self._stop_engine(ProtocolError("Engine startup timed out"), force=True)
            raise HandshakeError(f"Engine startup timed out after {self._connect_timeout}s") from e
        except BaseException:
            await self._stop_engine(ProtocolError("Engine startup failed"), force=True)
            raise
        self._connected = True
        loop = asyncio.get_running_loop()
        self._loop = loop
        with self._query_events_lock:
            self._query_events_on = False
        track_client(self)
        self._update_query_events()
        if self._atexit_handler is not None:
            return
        self._loop_close_original = loop.close

        def _ensure_disconnected_then_close() -> None:



            original_close = self._loop_close_original
            if original_close is None:
                return
            setattr(loop, "close", original_close)
            if self._reader_task is not None:
                try:
                    loop.run_until_complete(self.disconnect())
                except Exception:

                    pid = self.engine._pid
                    if pid is not None:
                        import signal as _signal
                        try:
                            os.kill(pid, _signal.SIGTERM)
                        except OSError:
                            pass
            original_close()

        self._loop_close_patch = _ensure_disconnected_then_close
        setattr(loop, "close", _ensure_disconnected_then_close)




        def _atexit_cleanup() -> None:
            pid = self.engine._pid
            if pid is not None:
                import signal as _signal
                try:
                    os.kill(pid, _signal.SIGTERM)
                except OSError:
                    pass

        self._atexit_handler = _atexit_cleanup
        atexit.register(self._atexit_handler)

    async def disconnect(self) -> None:
        """Disconnect from the engine."""
        async with self._connection_lock:
            self._connected = False
            await self._stop_engine(ProtocolError("Client disconnected"))


        if (
            self._loop is not None
            and self._loop_close_original is not None
            and self._loop_close_patch is not None
            and getattr(self._loop, "close", None) is self._loop_close_patch
        ):
            setattr(self._loop, "close", self._loop_close_original)
        self._loop_close_patch = None
        self._loop_close_original = None


        if self._atexit_handler is not None:
            atexit.unregister(self._atexit_handler)
            self._atexit_handler = None

        untrack_client(self)

        if self._auto_registered:
            self._clear_global_instance()

    async def _stop_engine(self, error: ProtocolError, *, force: bool = False) -> None:
        self._handshake_done = False
        self._fail_requests(error)
        reader = self._reader_task
        self._reader_task = None
        if reader:
            reader.cancel()
            try:
                await reader
            except asyncio.CancelledError:
                pass
        await self.engine.terminate(force=force)

    def _fail_requests(self, error: ProtocolError) -> None:
        for future in self._pending.values():
            if not future.done():
                future.set_exception(error)
        self._pending.clear()
        self._partial_data.clear()
        self._fail_streams(error)

    async def _start_engine(self) -> None:
        await self.engine.spawn(self.schema_path)
        self._reader_task = asyncio.create_task(self._read_responses())
        await self._handshake()
        self._handshake_done = True

    async def _handshake(self) -> None:
        """Perform protocol handshake with engine."""
        try:
            response = await self._request("engine.handshake", {
                "protocolVersion": PROTOCOL_VERSION,
                "clientName": "nautilus-py",
                "clientVersion": "0.1.0",
            }, self.engine.stdin, None)

            protocol_version = response.get("protocolVersion")
            if protocol_version != PROTOCOL_VERSION:
                raise HandshakeError(
                    f"Protocol version mismatch: engine uses {protocol_version}, "
                    f"client expects {PROTOCOL_VERSION}"
                )

        except Exception as e:
            raise HandshakeError(f"Handshake failed: {e}") from e

    async def _connection_for(self, method: str, params: Dict[str, Any]) -> asyncio.StreamWriter:
        if self._connection_lock.locked() or not self._connected or not self._engine_ready():
            async with self._connection_lock:
                if not self._connected:
                    raise ProtocolError("Engine is not running. Call connect() first.")
                if not self._engine_ready():
                    if "transactionId" in params or method in ("transaction.commit", "transaction.rollback"):
                        raise TransactionError("The engine connection for this transaction was lost")
                    if not self._auto_restart:
                        raise ProtocolError("Engine is not running. Call connect() first.")
                    await self._connect_engine()
        stdin = self.engine.stdin
        if stdin is None:
            raise ProtocolError("Engine is not running. Call connect() first.")
        return stdin

    async def _rpc(self, method: str, params: Dict[str, Any]) -> Any:
        """Execute a JSON-RPC call."""
        stdin = await self._connection_for(method, params)
        return await self._request(method, params, stdin, self._rpc_timeout)

    async def _request(
        self, method: str, params: Dict[str, Any], stdin: Optional[asyncio.StreamWriter],
        timeout: Optional[float],
    ) -> Any:
        request_id = self._next_request_id()

        request = JsonRpcRequest(
            id=request_id,
            method=method,
            params=params,
            trace_context=trace_context(),
        )

        future: asyncio.Future[Any] = asyncio.Future()
        self._pending[request_id] = future

        try:
            await self._write_request(request, stdin)
            return await asyncio.wait_for(future, timeout=timeout)

        except asyncio.TimeoutError:
            await self._cancel_request(request_id, stdin)
            raise ProtocolError(f"Request {request_id} timed out after {timeout}s")
        finally:
            self._pending.pop(request_id, None)
            self._partial_data.pop(request_id, None)
            if future.done() and not future.cancelled():
                future.exception()

    def _next_request_id(self) -> int:
        """Allocate a fresh JSON-RPC request id."""
        self._request_id += 1
        return self._request_id

    def _fail_streams(self, error: Exception) -> None:
        """Wake all active streaming iterators with the same terminal error."""
        for queue in self._stream_queues.values():
            queue.put_nowait(error)
            queue.put_nowait(_STREAM_END)
        self._stream_queues.clear()

    async def _cancel_request(self, request_id: int, stdin: Optional[asyncio.StreamWriter]) -> None:
        """Best-effort cancellation for an in-flight request."""
        try:
            await self._write_request(
                JsonRpcRequest(
                    method="request.cancel",
                    params={
                        "protocolVersion": PROTOCOL_VERSION,
                        "requestId": request_id,
                    },
                ), stdin,
            )
        except Exception:
            pass

    async def _stream_rpc(
        self,
        method: str,
        params: Dict[str, Any],
    ) -> AsyncIterator[Any]:
        """Execute a JSON-RPC call and yield chunked results as they arrive."""
        stdin = await self._connection_for(method, params)
        request_id = self._next_request_id()
        request = JsonRpcRequest(
            id=request_id,
            method=method,
            params=params,
            trace_context=trace_context(),
        )
        queue: asyncio.Queue[Any] = asyncio.Queue()
        self._stream_queues[request_id] = queue
        completed = False

        try:
            await self._write_request(request, stdin)

            while True:
                try:
                    item = await asyncio.wait_for(queue.get(), timeout=self._rpc_timeout)
                except asyncio.TimeoutError as exc:
                    raise ProtocolError(f"Request {request_id} timed out") from exc

                if item is _STREAM_END:
                    completed = True
                    break
                if isinstance(item, Exception):
                    raise item

                yield item
        finally:
            self._stream_queues.pop(request_id, None)
            self._partial_data.pop(request_id, None)
            if not completed:
                await self._cancel_request(request_id, stdin)

    async def _write_request(self, request: JsonRpcRequest, stdin: Optional[asyncio.StreamWriter]) -> None:
        """Write a JSON-RPC request to engine stdin."""
        if stdin is None or stdin.is_closing():
            raise ProtocolError("Engine process not running")

        request_json = json.dumps(request.to_dict(), default=_json_default, allow_nan=False)
        line = (request_json + "\n").encode("utf-8")

        try:
            async with self._writer_lock:
                stdin.write(line)
                await stdin.drain()
        except (ConnectionError, OSError) as e:
            raise ProtocolError(f"Write to engine failed: {e}") from e

    async def _read_responses(self) -> None:
        """Background task that reads responses from engine stdout."""
        stdout = self.engine.stdout
        if not stdout:
            return

        try:
            while True:
                line_bytes = await _read_message(stdout)

                if not line_bytes:
                    drain_task = self.engine._stderr_drain_task
                    if drain_task and not drain_task.done():
                        try:
                            await asyncio.wait_for(asyncio.shield(drain_task), timeout=_STDERR_DRAIN_TIMEOUT_S)
                        except (asyncio.TimeoutError, Exception):
                            pass
                    stderr_output = self.engine.get_stderr_output().strip()
                    error_msg = _build_engine_error(stderr_output, self.schema_path)
                    self._fail_requests(ProtocolError(error_msg))
                    break

                if line_bytes.isspace():
                    continue

                try:
                    response_dict = parse_message(line_bytes)
                    if "method" in response_dict:
                        self._on_notification(response_dict)
                        continue
                    response = JsonRpcResponse.from_dict(response_dict)

                    if isinstance(response.id, int):
                        req_id = response.id
                        stream_queue = self._stream_queues.get(req_id)
                        if stream_queue is not None:
                            try:
                                result = response.unwrap()
                                await stream_queue.put(result)
                            except Exception as e:
                                self._stream_queues.pop(req_id, None)
                                await stream_queue.put(e)
                                await stream_queue.put(_STREAM_END)
                                continue

                            if response.partial is not True:
                                self._stream_queues.pop(req_id, None)
                                await stream_queue.put(_STREAM_END)
                            continue

                        pending_future = self._pending.get(req_id)
                        if pending_future and not pending_future.done():
                            if response.partial is True:
                                self._partial_data.setdefault(req_id, []).append(response.result)
                            else:
                                try:
                                    result = response.unwrap()
                                    if req_id in self._partial_data:
                                        chunks = self._partial_data.pop(req_id)
                                        result = merge_row_sets(chunks + [result])
                                    pending_future.set_result(result)
                                except Exception as e:
                                    self._partial_data.pop(req_id, None)
                                    pending_future.set_exception(e)

                except json.JSONDecodeError as e:
                    _logger.error("Failed to parse a %d-byte engine response: %s", len(line_bytes), e)
                except Exception as e:
                    _logger.error("Error processing engine response: %s", e)

        except asyncio.CancelledError:
            raise
        except Exception as e:
            _logger.error("Engine reader task failed: %s", e)
            self._fail_requests(ProtocolError(f"Reader task failed: {e}"))

    def on_query(self, listener: QueryListener) -> QueryListener:
        """Call ``listener`` with a :class:`QueryEvent` for each statement the engine runs.

        The engine reports its statements while a listener is registered,
        here or with the module-level :func:`on_query`: the first one turns
        the reports on, removing the last one with :meth:`off_query` turns
        them off, so without listeners they cost nothing. A statement is
        reported before the reply of the call that ran it, so a listener has
        seen it by the time the call returns.

        Listeners run on the loop that reads the engine's replies (with the
        sync interface, its background thread) and must not block it; a
        coroutine function is scheduled there as a task. An exception a
        listener raises is logged and the others still run. Returns
        ``listener``, so the method also works as a decorator.
        """
        self._query_listeners.append(listener)
        self._update_query_events()
        return listener

    def off_query(self, listener: QueryListener) -> None:
        """Stop calling a listener :meth:`on_query` registered."""
        try:
            self._query_listeners.remove(listener)
        except ValueError:
            return
        self._update_query_events()

    def _update_query_events(self) -> None:
        """Switch the engine's reports on while this client or the process
        has a query listener, and off otherwise."""
        with self._query_events_lock:
            wanted = bool(self._query_listeners) or bool(process_listeners())
            if wanted != self._query_events_on and self._send_query_events(wanted):
                self._query_events_on = wanted

    def _send_query_events(self, enabled: bool) -> bool:
        """Write the switch of the query events now, without waiting.

        The engine applies it before it reads the next line, so a call made
        after this one runs under the new setting. The write happens on the
        loop that owns the pipe, before anything that loop is asked to do
        later. Before :meth:`connect` there is nothing to write, and the
        result is ``False``: connecting turns the events on when a listener
        is registered.
        """
        stdin = self.engine.stdin
        loop = self._loop
        if stdin is None or loop is None or not self._connected or not self._engine_ready():
            return False
        message = JsonRpcRequest(
            method="engine.queryEvents",
            params={"protocolVersion": PROTOCOL_VERSION, "enabled": enabled},
        )
        line = (json.dumps(message.to_dict()) + "\n").encode("utf-8")
        try:
            running: Optional[asyncio.AbstractEventLoop] = asyncio.get_running_loop()
        except RuntimeError:
            running = None
        if running is loop:
            stdin.write(line)
        else:
            loop.call_soon_threadsafe(stdin.write, line)
        return True

    def _on_notification(self, message: Dict[str, Any]) -> None:
        """Hand a query event to the client's listeners, then the process's."""
        if message.get("method") != "engine.queryEvent":
            return
        listeners = (*self._query_listeners, *process_listeners())
        if not listeners:
            return
        event = QueryEvent.from_wire(message["params"], self)
        for listener in listeners:
            try:
                outcome = listener(event)
            except Exception:
                _logger.exception("A query listener raised")
                continue
            if inspect.isawaitable(outcome):
                task = asyncio.ensure_future(outcome)
                self._listener_tasks.add(task)
                task.add_done_callback(self._listener_finished)

    def _listener_finished(self, task: asyncio.Future[Any]) -> None:
        self._listener_tasks.discard(task)
        if not task.cancelled() and task.exception() is not None:
            _logger.error("A query listener raised", exc_info=task.exception())

    @overload
    def transaction(
        self,
        callback: None = None,
        *,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> _AsyncTransactionContext[Any]: ...

    @overload
    def transaction(
        self,
        callback: Callable[[Any], Awaitable[T]],
        *,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> Awaitable[T]: ...

    def transaction(
        self,
        callback: Optional[Callable[[Any], Awaitable[Any]]] = None,
        *,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> _AsyncTransactionContext[Any] | Awaitable[Any]:
        """Run operations inside a database transaction.

        Can be used as an **async context manager** *or* as a **callback-style
        transaction**.

        Context-manager (interactive) usage::

            async with client.transaction() as tx:
                user = await tx.user.create({"name": "Alice"})
                await tx.post.create({"title": "Hello", "authorId": user.id})

        Callback usage::

            async def work(tx):
                user = await tx.user.create({"name": "Bob"})
                return user

            user = await client.transaction(work, timeout_ms=10000)

        Args:
            callback: Optional async callable receiving a ``TransactionClient``.
                      If provided the transaction is committed on success and
                      rolled back on error; the return value of *callback* is
                      returned.
            timeout_ms: Server-side transaction timeout (default 5 000 ms).
            isolation_level: Optional SQL isolation level.

        Returns:
            When used with *callback*: an awaitable coroutine.
            When used as a context manager: an ``_AsyncTransactionContext``.
        """
        if callback is not None:
            return self._run_transaction_callback(
                callback, timeout_ms=timeout_ms, isolation_level=isolation_level
            )
        return _AsyncTransactionContext(
            self, timeout_ms=timeout_ms, isolation_level=isolation_level
        )

    async def _start_transaction(
        self,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> str:
        """Begin a server-side transaction and return its id."""
        params: Dict[str, Any] = {"protocolVersion": PROTOCOL_VERSION, "timeoutMs": timeout_ms}
        if isolation_level is not None:
            params["isolationLevel"] = isolation_level.value
        result = await self._rpc("transaction.start", params)
        return cast(str, result["id"])

    async def _commit_transaction(self, tx_id: str) -> None:
        await self._rpc("transaction.commit", {"protocolVersion": PROTOCOL_VERSION, "id": tx_id})

    async def _rollback_transaction(self, tx_id: str) -> None:
        try:
            await self._rpc(
                "transaction.rollback",
                {"protocolVersion": PROTOCOL_VERSION, "id": tx_id},
            )
        except Exception:
            pass

    async def _run_transaction_callback(
        self,
        callback: Callable[[Any], Awaitable[T]],
        *,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> T:
        tx_id = await self._start_transaction(
            timeout_ms=timeout_ms, isolation_level=isolation_level
        )
        tx = TransactionClient(self, tx_id)
        try:
            result = await callback(tx)
        except BaseException:
            await self._rollback_transaction(tx_id)
            raise
        await self._commit_transaction(tx_id)
        return result

    async def transaction_batch(
        self,
        operations: list[Dict[str, Any]],
        *,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> list[Any]:
        """Execute a list of operations atomically (batch transaction).

        Each element in *operations* is a dict ``{"method": "...", "params": {...}}``.

        Example::

            results = await client.transaction_batch([
                {"method": "query.create", "params": {
                    "protocolVersion": PROTOCOL_VERSION, "model": "User",
                    "data": {"name": "Alice"}}},
                {"method": "query.create", "params": {
                    "protocolVersion": PROTOCOL_VERSION, "model": "Post",
                    "data": {"title": "Hello"}}},
            ])

        Args:
            operations: List of RPC operations.
            timeout_ms: Server-side timeout.
            isolation_level: Optional isolation level.

        Returns:
            A list of result dicts, one per operation.
        """
        params: Dict[str, Any] = {
            "protocolVersion": PROTOCOL_VERSION,
            "operations": operations,
            "timeoutMs": timeout_ms,
        }
        if isolation_level is not None:
            params["isolationLevel"] = isolation_level.value
        result = await self._rpc("transaction.batch", params)
        return [keyed_rows(each) for each in result.get("results", [])]

    async def metrics(self, *, reset: bool = False) -> Dict[str, Any]:
        """Snapshot the engine's runtime counters.

        Covers the read-plan cache (entries, hits, misses, evictions per
        section), the connection pool, the number of open interactive
        transactions, and per-method call, error and latency totals.

        Args:
            reset: Zero the cumulative counters after reading them, so
                successive samples measure the interval between calls rather
                than the whole uptime.

        Returns:
            The metrics snapshot as a dict.
        """
        return cast(Dict[str, Any], await self._rpc(
            "engine.metrics", {"protocolVersion": PROTOCOL_VERSION, "reset": reset}
        ))

    def sync_metrics(self, *, reset: bool = False) -> Dict[str, Any]:
        """Synchronous counterpart of :meth:`metrics`."""
        return cast(Dict[str, Any], self._sync_rpc(
            "engine.metrics", {"protocolVersion": PROTOCOL_VERSION, "reset": reset}
        ))












    def _ensure_sync_loop(self) -> asyncio.AbstractEventLoop:
        """Return the background event loop, starting it if necessary."""
        with self._sync_loop_lock:
            if self._sync_loop is None or not self._sync_loop.is_running():
                loop = asyncio.new_event_loop()
                thread = threading.Thread(
                    target=loop.run_forever,
                    daemon=True,
                    name="nautilus-sync-loop",
                )
                thread.start()
                self._sync_loop = loop
                self._sync_thread = thread
            return self._sync_loop

    def _sync_rpc(self, method: str, params: Dict[str, Any]) -> Any:
        """Synchronous RPC call — safe to call from any calling context.

        Submits the async ``_rpc`` coroutine to the background event loop and
        blocks the calling thread until the result is ready.
        """
        loop = self._ensure_sync_loop()
        future = asyncio.run_coroutine_threadsafe(self._rpc(method, params), loop)
        return future.result()

    def _sync_connect(self) -> None:
        """Synchronous connect — starts the background loop then connects."""
        loop = self._ensure_sync_loop()
        future = asyncio.run_coroutine_threadsafe(NautilusClient.connect(self), loop)
        future.result()

    def _sync_disconnect(self) -> None:
        """Synchronous disconnect — disconnects and shuts down the background loop."""
        if self._sync_loop is None:
            return
        loop = self._sync_loop
        future = asyncio.run_coroutine_threadsafe(NautilusClient.disconnect(self), loop)
        future.result()
        loop.call_soon_threadsafe(loop.stop)
        if self._sync_thread is not None:
            self._sync_thread.join(timeout=_SYNC_LOOP_JOIN_TIMEOUT_S)
        self._sync_loop = None
        self._sync_thread = None

    @overload
    def sync_transaction(
        self,
        callback: None = None,
        *,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> _SyncTransactionContext[Any]: ...

    @overload
    def sync_transaction(
        self,
        callback: Callable[[Any], T],
        *,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> T: ...

    def sync_transaction(
        self,
        callback: Optional[Callable[[Any], Any]] = None,
        *,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> _SyncTransactionContext[Any] | Any:
        """Synchronous transaction — context-manager or callback style.

        Context-manager usage::

            with client.sync_transaction() as tx:
                user = tx.user.create({"name": "Alice"})
                tx.post.create({"title": "Hello", "authorId": user.id})

        Callback usage::

            def work(tx):
                return tx.user.create({"name": "Bob"})

            user = client.sync_transaction(work)
        """
        if callback is not None:
            return self._sync_run_transaction_callback(
                callback, timeout_ms=timeout_ms, isolation_level=isolation_level
            )
        return _SyncTransactionContext(
            self, timeout_ms=timeout_ms, isolation_level=isolation_level
        )

    def _sync_start_transaction(
        self,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> str:
        loop = self._ensure_sync_loop()
        future = asyncio.run_coroutine_threadsafe(
            self._start_transaction(timeout_ms, isolation_level), loop
        )
        return future.result()

    def _sync_commit_transaction(self, tx_id: str) -> None:
        loop = self._ensure_sync_loop()
        future = asyncio.run_coroutine_threadsafe(
            self._commit_transaction(tx_id), loop
        )
        future.result()

    def _sync_rollback_transaction(self, tx_id: str) -> None:
        loop = self._ensure_sync_loop()
        future = asyncio.run_coroutine_threadsafe(
            self._rollback_transaction(tx_id), loop
        )
        try:
            future.result()
        except Exception:
            pass

    def _sync_run_transaction_callback(
        self,
        callback: Callable[[Any], T],
        *,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> T:
        tx_id = self._sync_start_transaction(timeout_ms, isolation_level)
        tx = TransactionClient(self, tx_id)
        try:
            result = callback(tx)
        except BaseException:
            self._sync_rollback_transaction(tx_id)
            raise
        self._sync_commit_transaction(tx_id)
        return result

    def sync_transaction_batch(
        self,
        operations: list[Dict[str, Any]],
        *,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> list[Any]:
        """Synchronous batch transaction."""
        loop = self._ensure_sync_loop()
        future = asyncio.run_coroutine_threadsafe(
            self.transaction_batch(
                operations,
                timeout_ms=timeout_ms,
                isolation_level=isolation_level,
            ),
            loop,
        )
        return future.result()

    def register_delegate(self, name: str, delegate: Any) -> None:
        """Register a model delegate.

        Args:
            name: The model name (snake_case).
            delegate: The delegate instance.
        """
        self._delegates[name] = delegate

    def get_delegate(self, name: str) -> Any:
        """Get a registered model delegate.

        Args:
            name: The model name (snake_case).

        Returns:
            The delegate instance.

        Raises:
            KeyError: If the delegate is not registered.
        """
        return self._delegates[name]

    def _set_as_global_instance(self) -> None:
        """Register this instance as the global Nautilus instance."""
        global _GLOBAL_INSTANCE
        with _auto_register_lock:
            if _GLOBAL_INSTANCE is not None:
                raise RuntimeError(
                    "A Nautilus instance with auto_register=True already exists. "
                    "Only one auto-registered instance is allowed at a time."
                )
            _GLOBAL_INSTANCE = self
            self._auto_registered = True

    def _clear_global_instance(self) -> None:
        """Clear the global instance if this is it."""
        global _GLOBAL_INSTANCE
        with _auto_register_lock:
            if _GLOBAL_INSTANCE is self:
                _GLOBAL_INSTANCE = None
                self._auto_registered = False

    @staticmethod
    def get_global_instance() -> Optional[NautilusClient]:
        """Get the globally registered Nautilus instance.

        Returns:
            The global instance, or None if no instance is registered.
        """
        return _GLOBAL_INSTANCE


class _AsyncTransactionContext(Generic[C]):
    """Async context manager returned by ``client.transaction()``."""

    def __init__(
        self,
        client: NautilusClient,
        *,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> None:
        self._client = client
        self._timeout_ms = timeout_ms
        self._isolation_level = isolation_level
        self._tx_id: Optional[str] = None
        self._tx: Optional[TransactionClient] = None

    async def __aenter__(self) -> C:
        self._tx_id = await self._client._start_transaction(
            self._timeout_ms, self._isolation_level
        )
        self._tx = TransactionClient(self._client, self._tx_id)
        return cast(C, self._tx)

    async def __aexit__(self, exc_type: type[BaseException] | None, exc_val: BaseException | None, exc_tb: TracebackType | None) -> None:
        if self._tx_id is None:
            return
        if exc_type is not None:
            await self._client._rollback_transaction(self._tx_id)
        else:
            await self._client._commit_transaction(self._tx_id)
        self._tx_id = None


class _SyncTransactionContext(Generic[C]):
    """Sync context manager returned by ``client.sync_transaction()``."""

    def __init__(
        self,
        client: NautilusClient,
        *,
        timeout_ms: int = 5000,
        isolation_level: Optional[IsolationLevel] = None,
    ) -> None:
        self._client = client
        self._timeout_ms = timeout_ms
        self._isolation_level = isolation_level
        self._tx_id: Optional[str] = None
        self._tx: Optional[TransactionClient] = None

    def __enter__(self) -> C:
        self._tx_id = self._client._sync_start_transaction(
            self._timeout_ms, self._isolation_level
        )
        self._tx = TransactionClient(self._client, self._tx_id)
        return cast(C, self._tx)

    def __exit__(self, exc_type: type[BaseException] | None, exc_val: BaseException | None, exc_tb: TracebackType | None) -> None:
        if self._tx_id is None:
            return
        if exc_type is not None:
            self._client._sync_rollback_transaction(self._tx_id)
        else:
            self._client._sync_commit_transaction(self._tx_id)
        self._tx_id = None
