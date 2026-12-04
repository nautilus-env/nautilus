"""Wire codec rules shared by every generated model.

Nothing here depends on a specific model: the parts that do — the extension
serializers of a field, the columns that hold object-like values, the
Python-to-column maps — are passed in by the model module that calls into it.
"""

from __future__ import annotations

import base64
import ipaddress
import re
from dataclasses import asdict, is_dataclass
from datetime import date, datetime, time, timedelta
from decimal import Decimal
from enum import Enum
from operator import itemgetter
from typing import Any, Callable, Dict, FrozenSet, List, Mapping, Optional, Sequence, Set, Tuple, Type, TypeVar, Union
from uuid import UUID

ModelT = TypeVar("ModelT")

_object_new = object.__new__
_object_setattr = object.__setattr__

JsonPrimitive = Union[str, int, float, bool, None]
JsonValue = Union[JsonPrimitive, Dict[str, Any], List[Any]]
JsonScalarOrArray = Union[JsonPrimitive, List[Any]]
HstoreValue = Dict[str, Optional[str]]

FILTER_OPERATOR_KEYS: frozenset[str] = frozenset({
    "contains",
    "endsWith",
    "endswith",
    "eq",
    "equals",
    "gt",
    "gte",
    "has",
    "hasEvery",
    "hasSome",
    "has_every",
    "has_some",
    "in",
    "in_",
    "isEmpty",
    "isNull",
    "isNotNull",
    "is_empty",
    "is_not_null",
    "is_null",
    "like",
    "lt",
    "lte",
    "mode",
    "not",
    "notIn",
    "not_",
    "not_in",
    "startsWith",
    "startswith",
})


FILTER_OPERATOR_PROTOCOL_NAMES: Dict[str, str] = {
    "equals": "eq",
    "eq": "eq",
    "in_": "in",
    "not_": "not",
    "notIn": "notIn",
    "not_in": "notIn",
    "startsWith": "startsWith",
    "startswith": "startsWith",
    "endsWith": "endsWith",
    "endswith": "endsWith",
    "isNull": "isNull",
    "isNotNull": "isNotNull",
    "is_not_null": "isNotNull",
    "is_null": "isNull",
    "has_every": "hasEvery",
    "has_some": "hasSome",
    "is_empty": "isEmpty",
}

MISSING = object()

AGGREGATE_KEYS: FrozenSet[str] = frozenset({"_count", "_avg", "_sum", "_min", "_max"})


_MICROS_PER_SECOND = 1_000_000
_MICROS_PER_MINUTE = 60 * _MICROS_PER_SECOND
_MICROS_PER_HOUR = 60 * _MICROS_PER_MINUTE
_INTERVAL_PART = re.compile(r"([+-]?)(\d+)(?:[.,](\d+))?([A-Za-z])")


def _truncating_divmod(value: int, divisor: int) -> "tuple[int, int]":
    """``divmod`` rounding toward zero, as PostgreSQL splits an interval."""
    quotient = abs(value) // divisor
    if value < 0:
        quotient = -quotient
    return quotient, value - quotient * divisor


class Interval:
    """A PostgreSQL ``interval``: months, days and microseconds kept apart.

    The parts stay separate because a month has no fixed number of days, nor a
    day a fixed number of hours across a daylight-saving change: one month
    added to a date is not thirty days added to it. ``str()`` is the ISO 8601
    duration PostgreSQL prints (``P1Y2M3DT4H5M6.5S``), which :meth:`parse`
    reads back. Inputs also accept a :class:`datetime.timedelta`, which becomes
    an interval of microseconds only.
    """

    __slots__ = ("months", "days", "microseconds")
    months: int
    days: int
    microseconds: int

    def __init__(self, months: int = 0, days: int = 0, microseconds: int = 0) -> None:
        object.__setattr__(self, "months", int(months))
        object.__setattr__(self, "days", int(days))
        object.__setattr__(self, "microseconds", int(microseconds))

    def __setattr__(self, name: str, value: Any) -> None:
        raise AttributeError("Interval is immutable")

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, Interval):
            return NotImplemented
        return (self.months, self.days, self.microseconds) == (
            other.months,
            other.days,
            other.microseconds,
        )

    def __hash__(self) -> int:
        return hash((self.months, self.days, self.microseconds))

    def __repr__(self) -> str:
        return (
            f"Interval(months={self.months}, days={self.days}, "
            f"microseconds={self.microseconds})"
        )

    def __str__(self) -> str:
        if self.months == 0 and self.days == 0 and self.microseconds == 0:
            return "PT0S"
        years, months = _truncating_divmod(self.months, 12)
        out = ["P"]
        for value, unit in ((years, "Y"), (months, "M"), (self.days, "D")):
            if value:
                out.append(f"{value}{unit}")
        if self.microseconds:
            out.append("T")
            hours, rest = _truncating_divmod(self.microseconds, _MICROS_PER_HOUR)
            minutes, seconds = _truncating_divmod(rest, _MICROS_PER_MINUTE)
            for value, unit in ((hours, "H"), (minutes, "M")):
                if value:
                    out.append(f"{value}{unit}")
            if seconds:
                whole, fraction = divmod(abs(seconds), _MICROS_PER_SECOND)
                text = str(whole)
                if fraction:
                    text += "." + f"{fraction:06d}".rstrip("0")
                out.append(("-" if seconds < 0 else "") + text + "S")
        return "".join(out)

    def to_wire(self) -> str:
        return str(self)

    @classmethod
    def parse(cls, text: str) -> "Interval":
        """Read ``P[nY][nM][nW][nD][T[nH][nM][n[.f]S]]``, each number optionally signed."""
        if not isinstance(text, str) or text[:1] not in ("P", "p"):
            raise ValueError(f"{text!r} is not an ISO 8601 interval such as P1Y2M3DT4H5M6S")
        body = text[1:]
        index = max(body.find("T"), body.find("t"))
        date_part, time_part = (body, None) if index < 0 else (body[:index], body[index + 1:])
        if not date_part and not time_part:
            raise ValueError(f"{text!r} is not an ISO 8601 interval such as P1Y2M3DT4H5M6S")
        months = days = microseconds = 0
        for part, units in ((date_part, "YMWD"), (time_part, "HMS")):
            if part is None:
                continue
            position = 0
            last_rank = -1
            for match in _INTERVAL_PART.finditer(part):
                if match.start() != position:
                    break
                position = match.end()
                sign, whole, fraction, unit = match.groups()
                unit = unit.upper()
                rank = units.find(unit)
                if rank <= last_rank or (fraction is not None and unit != "S"):
                    break
                last_rank = rank
                value = int(whole)
                if units == "YMWD":
                    factor = {"Y": 12, "M": 1, "W": 7, "D": 1}[unit]
                    value *= factor
                    value = -value if sign == "-" else value
                    if unit in "YM":
                        months += value
                    else:
                        days += value
                else:
                    if fraction is not None and (not fraction or len(fraction) > 6):
                        break
                    factor = {"H": _MICROS_PER_HOUR, "M": _MICROS_PER_MINUTE, "S": _MICROS_PER_SECOND}[unit]
                    value = value * factor + (int(fraction.ljust(6, "0")) if fraction else 0)
                    microseconds += -value if sign == "-" else value
            if position != len(part) or (units == "HMS" and not part):
                raise ValueError(f"{text!r} is not an ISO 8601 interval such as P1Y2M3DT4H5M6S")
        return cls(months, days, microseconds)

    @classmethod
    def from_timedelta(cls, value: timedelta) -> "Interval":
        """The exact span of ``value``, in microseconds."""
        return cls(microseconds=(value.days * 86_400 + value.seconds) * _MICROS_PER_SECOND + value.microseconds)

    def to_timedelta(self) -> timedelta:
        """The span as a :class:`datetime.timedelta`; an interval with months has none."""
        if self.months:
            raise ValueError("an interval with months has no fixed length")
        return timedelta(days=self.days, microseconds=self.microseconds)

    @classmethod
    def _validate(cls, value: Any) -> "Interval":
        if isinstance(value, Interval):
            return value
        if isinstance(value, timedelta):
            return cls.from_timedelta(value)
        if isinstance(value, str):
            return cls.parse(value)
        raise ValueError(f"{value!r} is not an interval")

    @classmethod
    def __get_pydantic_core_schema__(cls, source: Any, handler: Any) -> Any:
        from pydantic_core import core_schema

        return core_schema.no_info_plain_validator_function(
            cls._validate,
            serialization=core_schema.to_string_ser_schema(),
        )


def coerce_boolean_value(value: Any) -> Any:
    """Read the shapes a driver may use for a boolean column."""
    if isinstance(value, bool):
        return value
    if isinstance(value, int) and value in (0, 1):
        return bool(value)
    if isinstance(value, str):
        lowered = value.lower()
        if lowered in ("true", "1"):
            return True
        if lowered in ("false", "0"):
            return False
    return value


def coerce_bytes_value(value: Any) -> Any:
    """Decode base64 Bytes fields, including elements of array fields."""
    if isinstance(value, str):
        return base64.b64decode(value, validate=True)
    if isinstance(value, list):
        return [coerce_bytes_value(item) for item in value]
    return value


def coerce_float_value(value: Any) -> Any:
    """Decode Float fields, including elements of array fields: NaN and the
    infinities, which JSON has no number for, are sent as ``"NaN"``,
    ``"Infinity"`` and ``"-Infinity"``."""
    if isinstance(value, str):
        return float(value)
    if isinstance(value, list):
        return [coerce_float_value(item) for item in value]
    return value


def named_decoder(decode: Callable[[Any], Any], field: str) -> Callable[[Any], Any]:
    """``decode``, naming ``field`` in the error of a value it cannot read."""

    def decode_field(value: Any) -> Any:
        try:
            return decode(value)
        except ValueError as error:
            raise ValueError(f"{field}: {error}") from None

    return decode_field


def coerce_datetime_value(value: Any) -> Any:
    """Decode DateTime and DateTimeTz fields, sent as ISO 8601 text with a
    ``T`` or a space before the time, including elements of array fields.

    PostgreSQL's ``infinity`` and ``-infinity``, sent as such, and years
    outside 1 to 9999 have no :class:`datetime`: they raise :class:`ValueError`.
    """
    if isinstance(value, str):
        text = value.replace(" ", "T")
        # `fromisoformat` reads a trailing `Z` only from Python 3.11.
        if text.endswith(("Z", "z")):
            text = text[:-1] + "+00:00"
        try:
            return datetime.fromisoformat(text)
        except ValueError:
            raise ValueError(f"{value!r} has no Python datetime") from None
    if isinstance(value, list):
        return [coerce_datetime_value(item) for item in value]
    return value


def coerce_date_value(value: Any) -> Any:
    """Decode Date fields, sent as ``YYYY-MM-DD``, including elements of array
    fields. As for :func:`coerce_datetime_value`, ``infinity``, ``-infinity``
    and years outside 1 to 9999 raise :class:`ValueError`."""
    if isinstance(value, str):
        try:
            return date.fromisoformat(value)
        except ValueError:
            raise ValueError(f"{value!r} has no Python date") from None
    if isinstance(value, list):
        return [coerce_date_value(item) for item in value]
    return value


def coerce_time_value(value: Any) -> Any:
    """Decode Time fields, sent as ``HH:MM:SS[.ffffff]``, including elements of array fields."""
    if isinstance(value, str):
        return time.fromisoformat(value)
    if isinstance(value, list):
        return [coerce_time_value(item) for item in value]
    return value


def coerce_interval_value(value: Any) -> Any:
    """Decode Interval fields, sent as ISO 8601 durations, including elements of array fields."""
    if isinstance(value, str):
        return Interval.parse(value)
    if isinstance(value, list):
        return [coerce_interval_value(item) for item in value]
    return value


def coerce_inet_value(value: Any) -> Any:
    """Decode Inet fields into :mod:`ipaddress` interfaces, including elements of array fields."""
    if isinstance(value, str):
        return ipaddress.ip_interface(value)
    if isinstance(value, list):
        return [coerce_inet_value(item) for item in value]
    return value


def coerce_cidr_value(value: Any) -> Any:
    """Decode Cidr fields into :mod:`ipaddress` networks, including elements of array fields."""
    if isinstance(value, str):
        return ipaddress.ip_network(value)
    if isinstance(value, list):
        return [coerce_cidr_value(item) for item in value]
    return value


def coerce_decimal_value(value: Any) -> Any:
    """Decode Decimal fields, sent as text or as JSON numbers, including
    elements of array fields."""
    if isinstance(value, str):
        return Decimal(value)
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return Decimal(str(value))
    if isinstance(value, list):
        return [coerce_decimal_value(item) for item in value]
    return value


def coerce_uuid_value(value: Any) -> Any:
    """Decode Uuid fields, sent as text, including elements of array fields."""
    if isinstance(value, str):
        return UUID(value)
    if isinstance(value, list):
        return [coerce_uuid_value(item) for item in value]
    return value


_IP_VALUE_TYPES = (
    ipaddress.IPv4Address,
    ipaddress.IPv6Address,
    ipaddress.IPv4Interface,
    ipaddress.IPv6Interface,
    ipaddress.IPv4Network,
    ipaddress.IPv6Network,
)


def serialize_wire_value(value: Any) -> Any:
    """Convert generated client values into JSON-RPC-safe payloads."""
    if isinstance(value, Enum):
        return value.value
    if isinstance(value, (bytes, bytearray, memoryview)):
        return base64.b64encode(value).decode("ascii")
    if isinstance(value, timedelta):
        return str(Interval.from_timedelta(value))
    if isinstance(value, _IP_VALUE_TYPES):
        return str(value)
    if isinstance(value, (date, time)) and not isinstance(value, datetime):
        return value.isoformat()
    to_wire = getattr(value, "to_wire", None)
    if callable(to_wire):
        return serialize_wire_value(to_wire())
    if is_dataclass(value) and not isinstance(value, type):
        return {k: serialize_wire_value(v) for k, v in asdict(value).items()}
    if isinstance(value, list):
        return [serialize_wire_value(item) for item in value]
    if isinstance(value, dict):
        return {k: serialize_wire_value(v) for k, v in value.items()}
    return value


LIST_UPDATE_OPERATORS: FrozenSet[str] = frozenset({"set", "push"})


def list_input_serializer(element: Callable[[Any], Any]) -> Callable[[Any], Any]:
    """The input serializer of a list field, from the one of its elements.

    It serializes each element of a list, each operand of an update operator
    (``set`` takes a list, ``push`` an element or a list), and an element on
    its own, as ``has`` takes it. Any other dict is an element: an extension
    value may be written as one.
    """

    def serialize(value: Any) -> Any:
        if isinstance(value, list):
            return [element(item) for item in value]
        if isinstance(value, dict) and value and value.keys() <= LIST_UPDATE_OPERATORS:
            return {operator: serialize(operand) for operator, operand in value.items()}
        return element(value)

    return serialize


def looks_like_filter_operator_dict(value: Dict[str, Any]) -> bool:
    """Tell a filter such as ``{"gt": 1}`` from a plain object value."""
    return bool(value) and all(key in FILTER_OPERATOR_KEYS for key in value)


def object_equality_requires_explicit_equals(field_name: str) -> None:
    """Refuse an ambiguous object filter on a JSON or HSTORE field."""
    raise TypeError(
        f"Field '{field_name}' stores object-like JSON/HSTORE values. "
        "Use {'equals': ...} for object equality filters."
    )


_Reader = Callable[[List[Any]], Callable[[List[Any]], ModelT]]


def column_positions(columns: List[Any]) -> Dict[str, int]:
    """Where each column of a row set sits in its rows, by name."""
    return {
        (column if isinstance(column, str) else column["name"]): position
        for position, column in enumerate(columns)
    }


def scalar_cells(
    positions: Mapping[str, int], wire_columns: Sequence[Tuple[str, str, str]]
) -> Tuple[Callable[[List[Any]], Tuple[Any, ...]], Set[str]]:
    """The function that takes a model's scalar cells out of a row, in field order.

    ``wire_columns`` names each field and the columns that may carry it: its
    ``table__column`` name, as in the model's own rows, then its logical name,
    as in the rows of an include. A field the rows do not carry reads as
    ``None``. Also returns the fields the rows carry.
    """
    found = [positions.get(wire, positions.get(logical)) for _, wire, logical in wire_columns]
    carried = {name for (name, _, _), position in zip(wire_columns, found) if position is not None}
    if len(carried) < len(found):
        return (lambda row: tuple(None if p is None else row[p] for p in found)), carried
    if len(found) == 1:
        only = found[0]
        return (lambda row: (row[only],)), carried
    return itemgetter(*found), carried


def built_model(cls: Type[ModelT], values: Dict[str, Any], fields_set: Set[str]) -> ModelT:
    """A ``cls`` that holds ``values`` as they are, without validating them.

    What Pydantic's ``model_construct`` does, without its walk over every
    field to find the missing ones: ``values`` has every field, in the order
    the model declares them, so the instance compares, prints and dumps as a
    validated one would.
    """
    model = _object_new(cls)
    _object_setattr(model, "__dict__", values)
    _object_setattr(model, "__pydantic_fields_set__", fields_set)
    _object_setattr(model, "__pydantic_extra__", None)
    _object_setattr(model, "__pydantic_private__", None)
    return model


def models_of(result: Any, reader: _Reader[ModelT]) -> List[ModelT]:
    """The models of a row set result, each row read by ``reader(columns)``."""
    columns = result.get("columns") if isinstance(result, dict) else None
    if not columns:
        return []
    return list(map(reader(columns), result["rows"]))


def first_model_of(result: Any, reader: _Reader[ModelT]) -> Optional[ModelT]:
    """The first model of a row set result, or ``None`` when it has no rows."""
    columns = result.get("columns") if isinstance(result, dict) else None
    if not columns or not result["rows"]:
        return None
    return reader(columns)(result["rows"][0])


def get_wire_value(row: Dict[str, Any], *keys: str) -> Any:
    """Read the first key a row carries, or ``MISSING`` when it carries none."""
    for key in keys:
        if key in row:
            return row[key]
    return MISSING


def logical_field_keys(spec: Any, py_to_logical: Mapping[str, str]) -> Any:
    """Name the fields of a ``count``/``avg``/``sum``/``min``/``max`` input
    as the schema does; ``True`` and ``_all`` pass unchanged."""
    if not isinstance(spec, dict):
        return spec
    return {py_to_logical.get(key, key): value for key, value in spec.items()}


def logical_aggregate_keys(
    spec: Mapping[Any, Any], py_to_logical: Mapping[str, str]
) -> Dict[str, Any]:
    """Name the fields of a ``having`` filter or a ``group_by`` order item as
    the schema does: its own keys, and those inside ``_count``, ``_min``, …"""
    result: Dict[str, Any] = {}
    for key, value in spec.items():
        if key in AGGREGATE_KEYS:
            result[key] = logical_field_keys(value, py_to_logical)
        else:
            result[py_to_logical.get(key, key)] = value
    return result


def logical_aggregate_args(
    args: Dict[str, Any], py_to_logical: Mapping[str, str]
) -> Dict[str, Dict[str, str]]:
    """Name the fields of a ``group_by`` or ``aggregate`` request as the schema
    does, in place.

    Returns, for each aggregate whose fields the request names, the key each
    field gets in the result: the spelling the request used, so
    ``sum={"unitPrice": True}`` reads back as ``row["_sum"]["unitPrice"]``.
    """
    if "by" in args:
        args["by"] = [py_to_logical.get(field, field) for field in args["by"]]
    if "having" in args:
        args["having"] = logical_aggregate_keys(args["having"], py_to_logical)
    if "orderBy" in args:
        args["orderBy"] = [
            logical_aggregate_keys(item, py_to_logical) for item in args["orderBy"]
        ]
    requested: Dict[str, Dict[str, str]] = {}
    for key in ("count", "avg", "sum", "min", "max"):
        spec = args.get(key)
        if isinstance(spec, dict):
            requested["_" + key] = {py_to_logical.get(field, field): field for field in spec}
            args[key] = logical_field_keys(spec, py_to_logical)
    return requested


def aggregate_row_from_wire(
    row: Dict[str, Any],
    logical_to_py: Mapping[str, str],
    coerce: Callable[[str, Any], Any],
    requested: Mapping[str, Mapping[str, str]],
) -> Dict[str, Any]:
    """Name the keys of a ``group_by`` or ``aggregate`` row for Python.

    The engine names grouped columns, and the fields inside ``_count``,
    ``_min`` and the other aggregates, as the schema does. Grouped columns get
    their Python names, as the result types declare. A field inside an
    aggregate gets the spelling the request used (``requested``, from
    :func:`logical_aggregate_args`), or its Python name when the request asked
    for every field with ``True``. Grouped values and aggregate values other
    than counts use the same field codecs as a ``select`` projection.
    """
    result: Dict[str, Any] = {}
    for key, value in row.items():
        if key in AGGREGATE_KEYS and isinstance(value, dict):
            names = requested.get(key, {})
            decode = key != "_count"
            fields: Dict[str, Any] = {}
            for field, field_value in value.items():
                py_field = logical_to_py.get(field, field)
                if decode and field_value is not None:
                    field_value = coerce(py_field, field_value)
                fields[names.get(field, py_field)] = field_value
            result[key] = fields
        else:
            py_key = logical_to_py.get(key, key)
            result[py_key] = None if value is None else coerce(py_key, value)
    return result


def process_select_fields(
    select: Mapping[str, Any], py_to_logical: Mapping[str, str]
) -> Dict[str, bool]:
    """Convert Python field names to logical field names for query projection."""
    result = {}
    for key, value in select.items():
        logical_key = py_to_logical.get(key, key)
        result[logical_key] = value
    return result


def serialize_include_args(
    spec: Any,
    where_filters: Callable[[Mapping[str, Any], Mapping[str, str]], Dict[str, Any]],
    py_to_db: Mapping[str, str],
    serialize_include: Callable[[Any], Any],
) -> Any:
    """Prepare one include node against the model it loads.

    The node has the shape of a read's arguments and gets the same
    preparation: its ``where`` goes through the serializers of the included
    model rather than the parent's, and ``order_by`` becomes the ``orderBy``
    list the engine expects.
    """
    if spec is None or isinstance(spec, bool):
        return spec
    if not isinstance(spec, dict):
        return spec
    node: Dict[str, Any] = {}
    for key, value in spec.items():
        if value is None:


            continue
        if key in ("order_by", "orderBy"):
            if isinstance(value, dict):
                node["orderBy"] = [{fk: fv} for fk, fv in value.items()]
            else:
                node["orderBy"] = value
        elif key == "where":
            node["where"] = (
                where_filters(value, py_to_db) if isinstance(value, dict) else value
            )
        elif key == "include":
            node["include"] = serialize_include(value)
        elif key == "omit":
            node["omit"] = process_select_fields(value, py_to_db) if isinstance(value, dict) else value
        else:
            node[key] = value
    return node


class ModelInputCodec:
    """Applies one model's extension serializers to its inputs and filters."""

    def __init__(
        self,
        extension_input_serializers: Mapping[str, Any],
        object_value_db_fields: frozenset[str],
    ) -> None:
        """Bind the codec to the extension fields of a single model.

        Args:
            extension_input_serializers: Per-field serializer for extension
                scalars, keyed by both the logical and the Python field name.
            object_value_db_fields: Columns holding object-like JSON or HSTORE
                values, for which equality needs an explicit ``equals``.
        """
        self.extension_input_serializers = extension_input_serializers
        self.object_value_db_fields = object_value_db_fields

    def scalar_input(self, field_name: str, value: Any) -> Any:
        """Serialize one input value written to ``field_name``."""
        serializer = self.extension_input_serializers.get(field_name)
        if value is None or serializer is None:
            return serialize_wire_value(value)
        return serialize_wire_value(serializer(value))

    def filter_input(self, field_name: str, operator: str, value: Any) -> Any:
        """Serialize the operand of ``operator`` applied to ``field_name``."""
        if operator in ("isNull", "isNotNull", "isEmpty", "mode"):
            return serialize_wire_value(value)
        serializer = self.extension_input_serializers.get(field_name)
        if value is None or serializer is None:
            return serialize_wire_value(value)
        if operator in ("in", "notIn") and isinstance(value, list):
            return [
                serialize_wire_value(item if item is None else serializer(item))
                for item in value
            ]
        return serialize_wire_value(serializer(value))

    def nearest_input(self, nearest: Mapping[str, Any]) -> Dict[str, Any]:
        """Serialize the query vector of a nearest-neighbour search."""
        result = dict(nearest)
        field_name = result.get("field")
        if isinstance(field_name, str) and "query" in result:
            result["query"] = self.scalar_input(field_name, result["query"])
        return result

    def create_data(
        self, data: Mapping[str, Any], py_to_db: Mapping[str, str]
    ) -> Dict[str, Any]:
        """Convert CreateInput/UpdateInput dict to DB column names."""
        result = {}
        for key, value in data.items():
            db_key = py_to_db.get(key, key)
            result[db_key] = self.scalar_input(key, value)
        return result

    def where_filters(
        self, where: Mapping[str, Any], py_to_db: Mapping[str, str]
    ) -> Dict[str, Any]:
        """Convert WhereInput format to internal filter format."""
        result: Dict[str, Any] = {}
        for key, value in where.items():
            if key in ("AND", "OR", "NOT"):
                if isinstance(value, list):
                    result[key] = [self.where_filters(item, py_to_db) for item in value]
                else:
                    result[key] = self.where_filters(value, py_to_db)
            else:
                db_key = py_to_db.get(key, key)
                if isinstance(value, dict):
                    if (
                        key in self.extension_input_serializers
                        and db_key not in self.object_value_db_fields
                        and not looks_like_filter_operator_dict(value)
                    ):
                        result[db_key] = self.scalar_input(key, value)
                        continue
                    if (
                        db_key in self.object_value_db_fields
                        and not looks_like_filter_operator_dict(value)
                    ):
                        object_equality_requires_explicit_equals(key)


                    ops: Dict[str, Any] = {}
                    for op, op_value in value.items():
                        actual_op = FILTER_OPERATOR_PROTOCOL_NAMES[op] if op in FILTER_OPERATOR_PROTOCOL_NAMES else op
                        ops[actual_op] = self.filter_input(key, actual_op, op_value)
                    if ops:
                        result[db_key] = ops
                else:
                    result[db_key] = self.scalar_input(key, value)
        return result
