import asyncio
import copy
import pickle
import sqlite3
import sys
from pathlib import Path

if sys.argv[1] == "json":
    sys.modules["orjson"] = None

from datetime import date, datetime, time, timezone
from decimal import Decimal
from uuid import UUID

from pyclient import Nautilus
from pyclient._internal import protocol

DECODER = "orjson" if protocol.parse_message.__module__ == "orjson" else "json"
assert DECODER == sys.argv[1], (DECODER, sys.argv[1])

ACCOUNT_SCALARS = {
    "id", "name", "nickname", "big", "small", "ratio", "narrow", "price", "active",
    "created_at", "starts_at", "day", "opens", "avatar", "settings", "token", "role",
    "roles", "tags", "scores",
}
ENTRY_SCALARS = {"id", "title", "account_id"}


def types_of(value):
    if hasattr(value, "__pydantic_fields_set__"):
        return (type(value), {key: types_of(item) for key, item in value.__dict__.items()})
    if isinstance(value, list):
        return [types_of(item) for item in value]
    if isinstance(value, dict):
        return {key: types_of(item) for key, item in value.items()}
    return type(value)


def check(model, fields_set):
    validated = type(model).model_validate(model.model_dump())
    assert model == validated, (model, validated)
    assert types_of(model) == types_of(validated), (types_of(model), types_of(validated))
    assert repr(model) == repr(validated)
    assert model.model_dump_json() == validated.model_dump_json()
    assert model.model_fields_set == fields_set, (model.model_fields_set, fields_set)
    assert pickle.loads(pickle.dumps(model)) == model
    assert copy.deepcopy(model) == model
    assert model.model_copy(update={"id": -1}).id == -1 and model.id != -1
    for value in model.__dict__.values():
        for child in value if isinstance(value, list) else [value]:
            if hasattr(child, "__pydantic_fields_set__"):
                own = ACCOUNT_SCALARS if type(child).__name__ == "Account" else ENTRY_SCALARS
                check(child, own | {k for k in ("account", "entries") if k in child.model_fields_set})


def account(i, full):
    data = {
        "id": i,
        "name": f"Account {i}",
        "big": 9_007_199_254_740_993 + i,
        "small": -i,
        "ratio": 2.0 + i,
        "narrow": 0.5,
        "price": Decimal("12.50"),
        "active": i % 2 == 0,
        "createdAt": datetime(2026, 1, 2, 3, 4, 5, 123456),
        "startsAt": datetime(2026, 1, 2, 3, 4, 5, tzinfo=timezone.utc),
        "day": date(2026, 2, 3),
        "opens": time(8, 30, 15, 250000),
        "token": UUID(int=i),
        "role": "ADMIN" if i % 2 else "MEMBER",
        "roles": ["ADMIN", "MEMBER"] if full else [],
        "tags": ["a", "b"] if full else [],
        "scores": [1.0, 2.5] if full else [],
    }
    if full:
        data.update(nickname=f"nick {i}", avatar=b"\x00\x01ok", settings={"theme": "dark", "sizes": [1, 2.5]})
    return data


async def main():
    sqlite3.connect(Path(__file__).parent / "unvalidated.sqlite").close()
    db = Nautilus(migrate=True)
    await db.connect()
    try:
        await db.entry.delete_many()
        await db.account.delete_many()
        created = await db.account.create(account(1, True))
        check(created, ACCOUNT_SCALARS)
        many = await db.account.create_many([account(2, False), account(3, False)])
        for model in many:
            check(model, ACCOUNT_SCALARS)
            assert model.nickname is None and model.roles == [] and model.avatar is None
        await db.entry.create_many(
            [{"id": n, "title": f"Entry {n}", "accountId": 1 + n % 2} for n in range(1, 7)]
            + [{"id": 7, "title": "Orphan", "accountId": None}],
            return_data=False,
        )

        reads = {
            "find_many": (await db.account.find_many(order_by={"id": "asc"}), set()),
            "include to-many": (
                await db.account.find_many(order_by={"id": "asc"}, include={"entries": {"order_by": {"id": "asc"}}}),
                {"entries"},
            ),
            "include nested": (
                await db.account.find_many(
                    order_by={"id": "asc"}, include={"entries": {"include": {"account": True}}}
                ),
                {"entries"},
            ),
            "chunked": (
                await db.account.find_many(order_by={"id": "asc"}, chunk_size=2, include={"entries": True}),
                {"entries"},
            ),
            "stream": ([record async for record in db.account.stream_many(order_by={"id": "asc"}, chunk_size=2)], set()),
            "find_first": ([await db.account.find_first(where={"id": 2})], set()),
            "find_unique": ([await db.account.find_unique(where={"id": 1})], set()),
            "update": (await db.account.update(where={"id": 3}, data={"nickname": "late"}), set()),
            "upsert": (
                [await db.account.upsert(where={"id": 4}, data={"create": account(4, True), "update": {"name": "x"}})],
                set(),
            ),
            "delete": ([await db.account.delete(where={"id": 4})], set()),
        }
        for label, (models, relations) in reads.items():
            assert models and all(model is not None for model in models), label
            for model in models:
                check(model, ACCOUNT_SCALARS | relations)
        entries = await db.entry.find_many(order_by={"id": "asc"}, include={"account": True})
        assert entries[-1].account is None and entries[0].account is not None
        for entry in entries:
            check(entry, ENTRY_SCALARS | {"account"})

        first = reads["find_many"][0][0]
        assert first.nickname == "nick 1" and first.avatar == b"\x00\x01ok"
        assert first.settings == {"theme": "dark", "sizes": [1, 2.5]}
        assert isinstance(first.ratio, float) and first.scores == [1.0, 2.5]
        assert reads["find_many"][0][1].entries == [] and "entries" not in reads["find_many"][0][1].model_fields_set
        assert [len(a.entries) for a in reads["chunked"][0]] == [3, 3, 0]
        first.name = "changed"
        assert "name" in first.model_fields_set and first.name == "changed"
    finally:
        await db.disconnect()
    print(f"unvalidated_models_{DECODER}=ok")


asyncio.run(main())
