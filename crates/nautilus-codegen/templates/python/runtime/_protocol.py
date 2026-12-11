"""JSON-RPC protocol types and utilities."""

from __future__ import annotations

import importlib
import json
from dataclasses import dataclass
from itertools import repeat
from typing import Any, Callable, Dict, Generic, List, Optional, TypeVar, Union, cast

PROTOCOL_VERSION = {{ protocol_version }}

_RowExpander = Callable[[List[List[Any]]], List[Dict[str, Any]]]

M = TypeVar("M")


class FunctionSource(Generic[M]):
    """A call of a function, not run, that a read takes its rows from.

    ``.args(...)`` of a function in ``client.functions`` that returns a
    model's rows builds one; pass it as the ``source`` of a read of that model,
    and ``where``, ordering, pagination, ``include`` and ``select`` apply to the
    rows the function returns.
    """

    __slots__ = ("wire",)

    def __init__(self, wire: Dict[str, Any]) -> None:
        self.wire = wire

    def __repr__(self) -> str:
        return f"FunctionSource({self.wire['name']!r})"


def _message_parser() -> Callable[[bytes], Any]:
    try:
        return cast(Callable[[bytes], Any], importlib.import_module("orjson").loads)
    except ImportError:
        return json.loads


parse_message = _message_parser()
"""Parse one engine message: with ``orjson`` when it is installed, else ``json``.

Both read the engine's JSON the same way, ``orjson`` faster on a large
result. A malformed message raises :class:`json.JSONDecodeError` either way.
"""


def _row_expander(columns: List[Any]) -> _RowExpander:
    """Build the function that keys the rows of a row set with ``columns``."""
    names = [column if isinstance(column, str) else column["name"] for column in columns]
    includes = [
        (column["name"], bool(column.get("many")), _row_expander(column["columns"]))
        for column in columns
        if not isinstance(column, str)
    ]

    def expand(rows: List[List[Any]]) -> List[Dict[str, Any]]:
        keyed = list(map(dict, map(zip, repeat(names), rows)))
        for name, many, children in includes:
            for row in keyed:
                value = row[name]
                if value is not None:
                    row[name] = children(value) if many else children([value])[0]
        return keyed

    return expand


def _is_row_set(result: Any) -> bool:
    return isinstance(result, dict) and "rows" in result and "columns" in result


def keyed_rows(result: Any) -> Any:
    """Give a result the rows of protocol version 1.

    From version 2 the engine names a result's columns once and sends each row
    as a list in that order (``columns`` and ``rows``). This turns them into
    ``data``, one dict per row keyed by column name, with each include's
    children as dicts too. Any other result is returned as it is.
    """
    if not _is_row_set(result):
        return result
    keyed = {key: value for key, value in result.items() if key != "columns" and key != "rows"}
    keyed["data"] = _row_expander(result["columns"])(result["rows"])
    return keyed


def result_rows(result: Any) -> List[Dict[str, Any]]:
    """The rows of a result as dicts keyed by column name, none if it has no rows.

    Model reads take the rows as the engine sends them instead (each model's
    ``_reader``); this is for the rows a caller gets as dicts, and for those of
    ``select``, ``group_by`` and ``aggregate``.
    """
    if not _is_row_set(result):
        return []
    return _row_expander(result["columns"])(result["rows"])


def merge_row_sets(results: List[Any]) -> Any:
    """One result holding the rows of ``results``, the chunks of one reply.

    Every chunk of a reply names the same columns; a chunk without rows names
    none. The other keys come from the last chunk, the one that ends the reply.
    """
    columns: Optional[List[Any]] = None
    rows: List[Any] = []
    for chunk in results:
        if not _is_row_set(chunk) or not chunk["columns"]:
            continue
        if columns is None:
            columns = chunk["columns"]
        elif chunk["columns"] != columns:
            from ..errors.errors import ProtocolError

            raise ProtocolError("the chunks of one reply name different columns")
        rows.extend(chunk["rows"])
    last = results[-1]
    if columns is None or not isinstance(last, dict):
        return last
    return {**last, "columns": columns, "rows": rows}


@dataclass
class JsonRpcRequest:
    """JSON-RPC 2.0 request."""

    jsonrpc: str = "2.0"
    id: Optional[Union[int, str]] = None
    method: str = ""
    params: Optional[Dict[str, Any]] = None
    trace_context: Optional[Dict[str, str]] = None

    def to_dict(self) -> Dict[str, Any]:
        """Convert to dictionary for JSON serialization."""
        result: Dict[str, Any] = {
            "jsonrpc": self.jsonrpc,
            "method": self.method,
        }
        if self.id is not None:
            result["id"] = self.id
        if self.params is not None:
            result["params"] = self.params
        if self.trace_context is not None:
            result["traceContext"] = self.trace_context
        return result


@dataclass
class JsonRpcError:
    """JSON-RPC 2.0 error object."""

    code: int
    message: str
    data: Optional[Any] = None

    @classmethod
    def from_dict(cls, d: Dict[str, Any]) -> JsonRpcError:
        """Parse from dictionary."""
        return cls(
            code=d["code"],
            message=d["message"],
            data=d.get("data"),
        )


@dataclass
class JsonRpcResponse:
    """JSON-RPC 2.0 response."""

    jsonrpc: str
    id: Optional[Union[int, str]]
    result: Optional[Any] = None
    error: Optional[JsonRpcError] = None
    partial: Optional[bool] = None

    @classmethod
    def from_dict(cls, d: Dict[str, Any]) -> JsonRpcResponse:
        """Parse from dictionary."""
        error = None
        if "error" in d:
            error = JsonRpcError.from_dict(d["error"])

        return cls(
            jsonrpc=d["jsonrpc"],
            id=d.get("id"),
            result=d.get("result"),
            error=error,
            partial=d.get("partial"),
        )

    def unwrap(self) -> Any:
        """Extract result or raise error."""
        from ..errors.errors import error_from_code

        if self.error:
            raise error_from_code(self.error.code, self.error.message, self.error.data)
        return self.result
