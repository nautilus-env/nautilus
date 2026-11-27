"""Query events and the trace context sent with each request."""

from __future__ import annotations

import importlib
from dataclasses import dataclass
from datetime import datetime
from typing import Any, Awaitable, Callable, Dict, List, Optional, Union


@dataclass(frozen=True)
class QueryEvent:
    """One statement the engine ran, as :meth:`Nautilus.on_query` listeners get it.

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
    """

    sql: str
    params: List[Any]
    duration_ms: float
    started_at: datetime
    success: bool
    operation: str
    request_id: Optional[Union[int, str]]
    transaction_id: Optional[str]

    @classmethod
    def from_wire(cls, params: Dict[str, Any]) -> QueryEvent:
        """Read the ``params`` of an ``engine.queryEvent`` notification."""
        return cls(
            sql=params["sql"],
            params=list(params.get("params") or []),
            duration_ms=float(params["durationMs"]),
            started_at=datetime.fromisoformat(params["startedAt"].replace("Z", "+00:00")),
            success=bool(params["success"]),
            operation=params["operation"],
            request_id=params.get("requestId"),
            transaction_id=params.get("transactionId"),
        )


QueryListener = Callable[[QueryEvent], Optional[Awaitable[None]]]
"""A listener of :meth:`Nautilus.on_query`: a function or a coroutine function."""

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
