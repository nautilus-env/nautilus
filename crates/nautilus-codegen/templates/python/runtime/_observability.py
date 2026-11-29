"""Query events and the trace context sent with each request."""

from __future__ import annotations

import importlib
import threading
import weakref
from dataclasses import dataclass
from datetime import datetime
from typing import Any, Awaitable, Callable, Dict, List, Optional, Tuple, Union


@dataclass(frozen=True)
class QueryEvent:
    """One statement the engine ran, as :func:`on_query` and
    :meth:`Nautilus.on_query` listeners get it.

    Attributes:
        sql: The statement as the database got it, placeholders included.
        params: The values bound to the placeholders, in order, in the JSON
            shape results use: a ``Decimal`` as a string, ``bytes`` as base64,
            a date or an instant as ISO 8601 text.
        duration_ms: Milliseconds from sending the statement to having read
            its result.
        started_at: When the statement started, in UTC.
        success: Whether the statement succeeded.
        operation: What the engine was doing: ``Query``, ``Count``,
            ``Insert``, ``queryRaw``, ...
        request_id: Id of the client request that ran the statement.
        transaction_id: The transaction the statement ran in, if any.
        client: The client whose engine ran the statement.
    """

    sql: str
    params: List[Any]
    duration_ms: float
    started_at: datetime
    success: bool
    operation: str
    request_id: Optional[Union[int, str]]
    transaction_id: Optional[str]
    client: Any

    @classmethod
    def from_wire(cls, params: Dict[str, Any], client: Any) -> QueryEvent:
        """Read the ``params`` of an ``engine.queryEvent`` notification ``client`` got."""
        return cls(
            sql=params["sql"],
            params=list(params.get("params") or []),
            duration_ms=float(params["durationMs"]),
            started_at=datetime.fromisoformat(params["startedAt"].replace("Z", "+00:00")),
            success=bool(params["success"]),
            operation=params["operation"],
            request_id=params.get("requestId"),
            transaction_id=params.get("transactionId"),
            client=client,
        )


QueryListener = Callable[[QueryEvent], Optional[Awaitable[None]]]
"""A listener of :func:`on_query` or :meth:`Nautilus.on_query`: a function or
a coroutine function."""

_LISTENERS: List[QueryListener] = []
_CLIENTS: weakref.WeakSet[Any] = weakref.WeakSet()
_LOCK = threading.Lock()


def on_query(listener: QueryListener) -> QueryListener:
    """Call ``listener`` with a :class:`QueryEvent` for each statement the
    engine of any client in the process runs, connected now or later.

    :meth:`Nautilus.on_query` for every client, kept by the process like the
    CRUD event handlers: while such a listener is registered each client has
    its engine report its statements, and :attr:`QueryEvent.client` says
    which client ran one. Removing the last one with :func:`off_query` turns
    the reports off where the client has no listener of its own. Listeners
    run as those of :meth:`Nautilus.on_query` do, on the loop of the client
    that ran the statement. Returns ``listener``, so it also works as a
    decorator::

        @on_query
        def log_query(event: QueryEvent) -> None:
            print(f"{event.duration_ms:.2f} ms  {event.sql}")
    """
    with _LOCK:
        _LISTENERS.append(listener)
        clients = list(_CLIENTS)
    for client in clients:
        client._update_query_events()
    return listener


def off_query(listener: QueryListener) -> None:
    """Stop calling a listener :func:`on_query` registered."""
    with _LOCK:
        try:
            _LISTENERS.remove(listener)
        except ValueError:
            return
        clients = list(_CLIENTS)
    for client in clients:
        client._update_query_events()


def process_listeners() -> Tuple[QueryListener, ...]:
    """The listeners :func:`on_query` registered, in order."""
    with _LOCK:
        return tuple(_LISTENERS)


def track_client(client: Any) -> None:
    """Have :func:`on_query` and :func:`off_query` switch the reports of a
    connected client, until :func:`untrack_client` or its collection."""
    with _LOCK:
        _CLIENTS.add(client)


def untrack_client(client: Any) -> None:
    with _LOCK:
        _CLIENTS.discard(client)

_UNLOADED = object()
_inject: Any = _UNLOADED


def trace_context() -> Optional[Dict[str, str]]:
    """The context of the active OpenTelemetry span, as the configured
    propagator writes it (``traceparent``, ``tracestate``, ...), or ``None``
    without ``opentelemetry-api`` or an active span.

    The engine's spans for the request then continue the caller's trace.
    """
    global _inject
    if _inject is _UNLOADED:
        try:
            _inject = getattr(importlib.import_module("opentelemetry.propagate"), "inject", None)
        except ImportError:
            _inject = None
    if _inject is None:
        return None
    carrier: Dict[str, str] = {}
    try:
        _inject(carrier)
    except Exception:
        return None
    return carrier or None
