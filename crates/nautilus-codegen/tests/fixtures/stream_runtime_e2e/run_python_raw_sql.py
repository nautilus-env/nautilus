import asyncio
import sqlite3
import sys
from datetime import date, datetime, timedelta, timezone
from decimal import Decimal
from pathlib import Path
from uuid import UUID

from pyclient import Nautilus, Sql, join, raw

PROVIDER = "__PROVIDER__"
TABLE = "__TABLE__"
LAUNCH = UUID("0190c5a4-7b1e-7c3a-9d4e-1f2a3b4c5d6e")
LANDING = UUID("0190c5a4-7b1e-7c3a-9d4e-1f2a3b4c5d6f")
BIG = 2**53 + 1
DDL = {
    "sqlite": (
        f'CREATE TABLE "{TABLE}" (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, '
        "at DATETIME NOT NULL, day DATE NOT NULL, amount DECIMAL(10, 2) NOT NULL, "
        "payload BLOB NOT NULL, ref TEXT NOT NULL, big BIGINT NOT NULL)"
    ),
    "postgresql": (
        f'CREATE TABLE "{TABLE}" (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, '
        "at TIMESTAMP(3) NOT NULL, day DATE NOT NULL, amount DECIMAL(10, 2) NOT NULL, "
        "payload BYTEA NOT NULL, ref UUID NOT NULL, big BIGINT NOT NULL)"
    ),
}


def placeholder(n: int) -> str:
    return f"${n}" if PROVIDER == "postgresql" else "?"


class Rollback(Exception):
    pass


async def expect_type_error(call, fragment: str) -> None:
    try:
        await call()
    except TypeError as error:
        assert fragment in str(error), error
    else:
        raise AssertionError(f"expected a TypeError about {fragment!r}")


async def checks(db: Nautilus) -> None:
    for id, name, reference in [(1, "launch", LAUNCH), (2, "landing", LANDING)]:
        await db.event.create(
            {
                "id": id,
                "name": name,
                "at": datetime(2026, 1, 2, 3, 4, 5),
                "day": date(2026, 1, 2),
                "amount": Decimal("12.50"),
                "payload": b"hi",
                "ref": reference,
                "big": BIG,
            }
        )

    # The database's own placeholders, each value bound as its own type.
    columns = ["at", "day", "amount", "payload", "ref", "big"]
    where = " AND ".join(f"{column} = {placeholder(n)}" for n, column in enumerate(columns, 1))
    rows = await db.query_raw(
        f'SELECT id, name FROM "{TABLE}" WHERE {where} AND name = {placeholder(7)}',
        datetime(2026, 1, 2, 3, 4, 5),
        date(2026, 1, 2),
        Decimal("12.50"),
        b"hi",
        LAUNCH,
        BIG,
        "launch",
    )
    assert rows == [{"id": 1, "name": "launch"}], rows

    # An aware datetime is an instant: 05:04:05+02:00 is 03:04:05 UTC.
    rows = await db.query_raw(
        Sql(
            [f'SELECT id FROM "{TABLE}" WHERE at = ', " AND ref IN (", ") ORDER BY id"],
            [datetime(2026, 1, 2, 5, 4, 5, tzinfo=timezone(timedelta(hours=2))), join([LAUNCH, LANDING])],
        )
    )
    assert rows == [{"id": 1}, {"id": 2}], rows

    # Statements compose, and raw() writes text into the statement.
    condition = Sql(["name = ", ""], ["landing"])
    rows = await db.query_raw(Sql(["SELECT id FROM ", " WHERE ", ""], [raw(f'"{TABLE}"'), condition]))
    assert rows == [{"id": 2}], rows

    count = await db.execute_raw(
        Sql(
            [f'UPDATE "{TABLE}" SET at = ', ", amount = ", ", big = ", " WHERE ref = ", ""],
            [datetime(2027, 5, 6, 7, 8, 9), Decimal("99.95"), -42, LANDING],
        )
    )
    assert count == 1, count
    landing = await db.event.find_unique(where={"id": 2})
    assert landing is not None
    assert (landing.at.replace(tzinfo=None), landing.amount, landing.big) == (
        datetime(2027, 5, 6, 7, 8, 9),
        Decimal("99.95"),
        -42,
    ), landing

    assert await db.execute_raw(f'UPDATE "{TABLE}" SET name = name') == 2

    try:
        async with db.transaction() as tx:
            assert await tx.execute_raw(Sql([f'UPDATE "{TABLE}" SET name = ', " WHERE id = ", ""], ["renamed", 1])) == 1
            assert await tx.query_raw(Sql([f'SELECT id FROM "{TABLE}" WHERE name = ', ""], ["renamed"])) == [
                {"id": 1}
            ]
            raise Rollback()
    except Rollback:
        pass
    rows = await db.query_raw(Sql([f'SELECT name FROM "{TABLE}" WHERE id = ', ""], [1]))
    assert rows == [{"name": "launch"}], rows

    if sys.version_info >= (3, 14):
        name = "landing"
        template = eval("t'SELECT id FROM {table} WHERE name = {name}'", {"table": raw(f'"{TABLE}"'), "name": name})
        assert await db.query_raw(template) == [{"id": 2}]
        spec = eval("t'SELECT {name!r}'", {"name": name})
        await expect_type_error(lambda: db.query_raw(spec), "takes no conversion or format spec")
        print("templates=ran")

    await expect_type_error(lambda: db.query_raw(Sql(["SELECT ", ""], [1]), 2), "pass no other parameters")
    await expect_type_error(lambda: db.query_raw(7), "a raw statement is a str, a Sql or a t-string")
    await expect_type_error(
        lambda: db.query_raw(Sql(["SELECT ", ""], [[date(2026, 1, 2), LAUNCH]])), "more than one type"
    )
    try:
        await db.execute_raw(Sql([f'UPDATE "{TABLE}" SET name = ', ""], ["same"]))
    except Exception as error:
        assert "nique" in str(error), error
    else:
        raise AssertionError("a duplicate name was written")


async def main() -> None:
    if PROVIDER == "sqlite":
        sqlite3.connect(Path(__file__).parent / "raw_sql.sqlite").close()
    async with Nautilus() as db:
        await db.execute_raw(DDL[PROVIDER])
        try:
            await checks(db)
        finally:
            if PROVIDER != "sqlite":
                await db.execute_raw(f'DROP TABLE "{TABLE}"')
    print("raw_sql=ok")


asyncio.run(main())
