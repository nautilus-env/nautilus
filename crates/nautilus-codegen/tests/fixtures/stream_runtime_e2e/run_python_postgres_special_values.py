import asyncio
import math
from decimal import Decimal

from pyclient import Nautilus

ROWS = (
    "(1, 'NaN', '{NaN,Infinity,-Infinity,1.5}', '-Infinity', NULL, NULL, NULL, NULL), "
    "(2, NULL, '{}', NULL, NULL, NULL, NULL, NULL), "
    "(3, 'Infinity', '{}', 'NaN', 'NaN', NULL, NULL, NULL), "
    "(4, NULL, '{}', NULL, '-Infinity', NULL, NULL, NULL), "
    "(5, NULL, '{}', NULL, NULL, 'infinity', NULL, NULL), "
    "(6, NULL, '{}', NULL, NULL, NULL, '-infinity', NULL), "
    "(7, NULL, '{}', NULL, NULL, NULL, NULL, '10000-01-01')"
)


async def failure(read) -> str:
    try:
        await read
    except ValueError as error:
        return str(error)
    raise AssertionError("the read should fail")


async def main() -> None:
    async with Nautilus() as db:
        await db.execute_raw(
            'CREATE TABLE "__TABLE__" (id INTEGER PRIMARY KEY, ratio DOUBLE PRECISION, '
            "ratios DOUBLE PRECISION[] NOT NULL, weight REAL, amount NUMERIC, at TIMESTAMP, "
            "seen TIMESTAMPTZ, day DATE)"
        )
        try:
            await db.execute_raw(
                'INSERT INTO "__TABLE__" (id, ratio, ratios, weight, amount, at, seen, day) VALUES '
                + ROWS
            )
            first = await db.reading.find_unique(where={"id": 1})
            assert math.isnan(first.ratio), first.ratio
            assert first.weight == -math.inf, first.weight
            assert [str(value) for value in first.ratios] == ["nan", "inf", "-inf", "1.5"], first.ratios

            second = await db.reading.find_unique(where={"id": 2})
            assert second.ratio is None and second.weight is None, second

            third = await db.reading.find_unique(where={"id": 3})
            assert third.ratio == math.inf and math.isnan(third.weight), third
            assert third.amount.is_nan(), third.amount
            fourth = await db.reading.find_unique(where={"id": 4})
            assert fourth.amount == Decimal("-Infinity"), fourth.amount

            projections = await db.reading.find_many(
                where={"id": {"in": [1, 2, 3]}}, select={"ratio": True}, order_by={"id": "asc"}
            )
            ratios = [projection["ratio"] for projection in projections]
            assert math.isnan(ratios[0]) and ratios[1] is None and ratios[2] == math.inf, ratios

            assert "Reading.at: 'infinity'" in await failure(db.reading.find_unique(where={"id": 5}))
            assert "Reading.seen: '-infinity'" in await failure(
                db.reading.find_unique(where={"id": 6})
            )
            assert "Reading.day: '+10000-01-01'" in await failure(
                db.reading.find_unique(where={"id": 7})
            )
        finally:
            await db.execute_raw('DROP TABLE "__TABLE__"')
    print("postgres_special_values=ok")


asyncio.run(main())
