"""JSON-RPC protocol types and utilities."""

from __future__ import annotations

from dataclasses import dataclass
from itertools import repeat
from typing import Any, Callable, Dict, List, Optional, Union

PROTOCOL_VERSION = {{ protocol_version }}

_RowExpander = Callable[[List[List[Any]]], List[Dict[str, Any]]]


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


def keyed_rows(result: Any) -> Any:
    """Give a result the rows of protocol version 1.

    From version 2 the engine names a result's columns once and sends each row
    as a list in that order (``columns`` and ``rows``). This turns them into
    ``data``, one dict per row keyed by column name, with each include's
    children as dicts too. Any other result is returned as it is.
    """
    if not isinstance(result, dict) or "rows" not in result or "columns" not in result:
        return result
    keyed = {key: value for key, value in result.items() if key != "columns" and key != "rows"}
    keyed["data"] = _row_expander(result["columns"])(result["rows"])
    return keyed


@dataclass
class JsonRpcRequest:
    """JSON-RPC 2.0 request."""

    jsonrpc: str = "2.0"
    id: Optional[Union[int, str]] = None
    method: str = ""
    params: Optional[Dict[str, Any]] = None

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
            result=keyed_rows(d.get("result")),
            error=error,
            partial=d.get("partial"),
        )

    def unwrap(self) -> Any:
        """Extract result or raise error."""
        from ..errors.errors import error_from_code

        if self.error:
            raise error_from_code(self.error.code, self.error.message, self.error.data)
        return self.result
