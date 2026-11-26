"""Raw SQL: a statement the caller writes, with its values bound as parameters.

A statement is either a string that carries the database's own placeholders
(``$1``, ``$2``, ... on PostgreSQL, ``?`` on MySQL and SQLite) followed by its
values, or the text around each value, which the engine joins with the
placeholders of its database: a t-string on Python 3.14 (``t"... {value}"``)
or a :class:`Sql`. Either way a value is never written into the text.
"""

from __future__ import annotations

import base64
import sys
from datetime import date, datetime, time, timedelta
from decimal import Decimal
from enum import Enum
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple, Union
from uuid import UUID

from .codec import Interval
from .protocol import PROTOCOL_VERSION

_I64_MIN = -(2**63)
_I64_MAX = 2**63 - 1


class Sql:
    """A statement in pieces: ``strings`` around each of ``values``.

    There is one string more than there are values. A value that is itself a
    :class:`Sql` (or a t-string) is spliced in, so statements compose; any
    other value is bound as a parameter.
    """

    __slots__ = ("strings", "values")

    def __init__(self, strings: Sequence[str], values: Sequence[Any] = ()) -> None:
        if len(strings) != len(values) + 1:
            raise ValueError(
                f"a statement of {len(values)} values has {len(values) + 1} strings around them, "
                f"not {len(strings)}"
            )
        self.strings: Tuple[str, ...] = tuple(strings)
        self.values: Tuple[Any, ...] = tuple(values)

    def __repr__(self) -> str:
        return f"Sql(strings={list(self.strings)!r}, values={list(self.values)!r})"


def join(values: Iterable[Any], separator: str = ", ") -> Sql:
    """The values as parameters separated by ``separator``, as in ``IN (...)``.

    ``join`` of :class:`Sql` pieces joins the statements instead.
    """
    items = list(values)
    if not items:
        raise ValueError("join() takes at least one value: `IN ()` is not valid SQL")
    return Sql([""] + [separator] * (len(items) - 1) + [""], items)


def raw(text: str) -> Sql:
    """``text`` written into the statement as it is, such as a table name.

    Never pass it a value that comes from a user: it is not a parameter.
    """
    return Sql([text])


if sys.version_info >= (3, 14):
    from string.templatelib import Template

    RawQuery = Union[str, Sql, Template]

    def _template_parts(query: object) -> Optional[Tuple[Sequence[str], List[Any]]]:
        if not isinstance(query, Template):
            return None
        values: List[Any] = []
        for interpolation in query.interpolations:
            if interpolation.conversion is not None or interpolation.format_spec:
                raise TypeError(
                    f"{{{interpolation.expression}}} is bound as a parameter, so it takes no "
                    "conversion or format spec"
                )
            values.append(interpolation.value)
        return query.strings, values

else:
    RawQuery = Union[str, Sql]

    def _template_parts(query: object) -> Optional[Tuple[Sequence[str], List[Any]]]:
        return None


def _parts(query: object) -> Optional[Tuple[Sequence[str], Sequence[Any]]]:
    if isinstance(query, Sql):
        return query.strings, query.values
    return _template_parts(query)


def _flatten(strings: Sequence[str], values: Sequence[Any]) -> Tuple[List[str], List[Any]]:
    pieces = [strings[0]]
    params: List[Any] = []
    for value, after in zip(values, strings[1:]):
        inner = _parts(value)
        if inner is None:
            params.append(value)
            pieces.append(after)
            continue
        inner_pieces, inner_params = _flatten(*inner)
        pieces[-1] += inner_pieces[0]
        pieces.extend(inner_pieces[1:])
        params.extend(inner_params)
        pieces[-1] += after
    return pieces, params


def _param(value: Any) -> Tuple[Any, Optional[str]]:
    """A value as the engine takes it, and the type it is bound as."""
    if isinstance(value, Enum):
        return _param(value.value)
    if value is None or isinstance(value, (bool, str, float)):
        return value, None
    if isinstance(value, int):
        if _I64_MIN <= value <= _I64_MAX:
            return value, None
        return str(value), "Decimal"
    if isinstance(value, Decimal):
        return str(value), "Decimal"
    if isinstance(value, datetime):
        return value.isoformat(), ("DateTime" if value.utcoffset() is None else "DateTimeTz")
    if isinstance(value, date):
        return value.isoformat(), "Date"
    if isinstance(value, time):
        return value.isoformat(), "Time"
    if isinstance(value, timedelta):
        return str(Interval.from_timedelta(value)), "Interval"
    if isinstance(value, Interval):
        return str(value), "Interval"
    if isinstance(value, UUID):
        return str(value), "Uuid"
    if isinstance(value, (bytes, bytearray, memoryview)):
        return base64.b64encode(value).decode("ascii"), "Bytes"
    if isinstance(value, (list, tuple)):
        items = [_param(item) for item in value]
        types = {param_type for _, param_type in items if param_type is not None}
        if len(types) > 1:
            raise TypeError(
                f"a list parameter holds values of more than one type ({', '.join(sorted(types))})"
            )
        return [wire for wire, _ in items], (types.pop() if types else None)
    return value, None


def raw_request(query: object, params: Sequence[Any]) -> Dict[str, Any]:
    """The parameters of ``query.queryRaw`` and ``query.executeRaw``."""
    sql: Union[str, List[str]]
    if isinstance(query, str):
        sql, values = query, list(params)
    else:
        parts = _parts(query)
        if parts is None:
            raise TypeError(
                f"a raw statement is a str, a Sql or a t-string, not {type(query).__name__}"
            )
        if params:
            raise TypeError(
                "the values of a Sql or a t-string are inside it: pass no other parameters"
            )
        sql, values = _flatten(*parts)
    encoded = [_param(value) for value in values]
    request: Dict[str, Any] = {
        "protocolVersion": PROTOCOL_VERSION,
        "sql": sql,
        "params": [wire for wire, _ in encoded],
    }
    types = [param_type for _, param_type in encoded]
    if any(param_type is not None for param_type in types):
        request["paramTypes"] = types
    return request


def affected_rows(result: Any) -> int:
    """The count of an ``executeRaw`` result."""
    return int(result["count"])
