import asyncio
import sqlite3
from datetime import date, datetime, time, timedelta, timezone
from pathlib import Path
from typing import Any

from pyclient import Nautilus


def same(actual: Any, expected: Any) -> bool:
    """Equal values of the same types, recursively."""
    if type(actual) is not type(expected):
        return False
    if isinstance(expected, dict):
        return actual.keys() == expected.keys() and all(
            same(actual[key], value) for key, value in expected.items()
        )
    if isinstance(expected, list):
        return len(actual) == len(expected) and all(
            same(item, value) for item, value in zip(actual, expected)
        )
    return actual == expected


async def main() -> None:
    db_path = Path(__file__).parent / "temporal_types.sqlite"
    with sqlite3.connect(db_path) as connection:
        connection.execute(
            "CREATE TABLE shifts (id INTEGER PRIMARY KEY, day DATE NOT NULL, starts TIME NOT NULL, "
            "starts_at TIMESTAMPTZ NOT NULL, seats SMALLINT NOT NULL, ratio FLOAT4 NOT NULL, "
            "holidays TEXT NOT NULL)"
        )

    plus_one = timezone(timedelta(hours=1))
    db = Nautilus()
    await db.connect()
    try:
        created = await db.shift.create(
            {
                "id": 1,
                "day": date(2026, 3, 1),
                "starts": time(9, 30),
                "startsAt": datetime(2026, 3, 1, 9, 30, tzinfo=plus_one),
                "seats": 3,
                "ratio": 0.1,
                "holidays": [date(2026, 12, 25), date(2027, 1, 1)],
            }
        )
        await db.shift.create(
            {
                "id": 2,
                "day": date(2026, 1, 15),
                "starts": time(18, 0, 0, 250000),
                "startsAt": datetime(2026, 1, 15, 18, 0, tzinfo=timezone.utc),
                "seats": 40,
                "ratio": 2.5,
                "holidays": [],
            }
        )

        expected = {
            "day": date(2026, 3, 1),
            "starts": time(9, 30),
            "starts_at": datetime(2026, 3, 1, 8, 30, tzinfo=timezone.utc),
            "seats": 3,
            "ratio": 0.1,
            "holidays": [date(2026, 12, 25), date(2027, 1, 1)],
        }
        read = {name: getattr(created, name) for name in expected}
        assert same(read, expected), read
        assert created.starts_at.utcoffset() == timedelta(0), created.starts_at

        row = await db.shift.find_unique(where={"id": 1})
        assert same({name: getattr(row, name) for name in expected}, expected), row

        projection = await db.shift.find_unique(
            where={"id": 1},
            select={"day": True, "starts": True, "startsAt": True, "ratio": True},
        )
        assert same(
            projection,
            {
                "id": 1,
                "day": expected["day"],
                "starts": expected["starts"],
                "starts_at": expected["starts_at"],
                "ratio": 0.1,
            },
        ), projection

        by_ratio = await db.shift.find_many(where={"ratio": 0.1})
        assert [shift.id for shift in by_ratio] == [1], by_ratio

        filtered = await db.shift.find_many(
            where={
                "day": {"gte": date(2026, 2, 1)},
                "starts": {"lt": time(10, 0)},
                "startsAt": {"lt": datetime(2026, 3, 1, 9, 0, tzinfo=timezone.utc)},
            }
        )
        assert [shift.id for shift in filtered] == [1], filtered

        updated = await db.shift.update(where={"id": 2}, data={"seats": {"increment": 2}})
        assert updated[0].seats == 42, updated

        totals = await db.shift.aggregate(
            min={"day": True, "starts": True},
            max={"startsAt": True, "ratio": True},
            sum={"seats": True},
        )
        assert same(
            totals,
            {
                "_min": {"day": date(2026, 1, 15), "starts": time(9, 30)},
                "_max": {"startsAt": expected["starts_at"], "ratio": 2.5},
                "_sum": {"seats": 45},
            },
        ), totals
        print("temporal_types=ok")
    finally:
        await db.disconnect()


asyncio.run(main())
