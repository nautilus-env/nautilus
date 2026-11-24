import asyncio
import ipaddress
from datetime import date, datetime, time, timedelta, timezone

from pyclient import Interval, Nautilus

HOUR = 3_600_000_000


def types_of(value):
    if isinstance(value, list):
        return [types_of(item) for item in value]
    return type(value)


def same_as_validated(model):
    validated = type(model).model_validate(model.model_dump())
    assert model == validated and repr(model) == repr(validated), (model, validated)
    assert {key: types_of(value) for key, value in model.__dict__.items()} == {
        key: types_of(value) for key, value in validated.__dict__.items()
    }, (model, validated)


async def main() -> None:
    async with Nautilus() as db:
        await db.host.raw_query(
            'CREATE TABLE "__TABLE__" (id INTEGER PRIMARY KEY, date DATE NOT NULL, time TIME, '
            "at TIMESTAMPTZ NOT NULL, address INET NOT NULL, network CIDR, uptime INTERVAL NOT NULL, "
            "windows INTERVAL[] NOT NULL, seats SMALLINT NOT NULL, ratio REAL NOT NULL)"
        )
        try:
            row = await db.host.create(
                {
                    "id": 1,
                    "date": date(2026, 1, 2),
                    "time": time(3, 4, 5),
                    "at": datetime(2026, 1, 2, 5, 4, 5, tzinfo=timezone(timedelta(hours=2))),
                    "address": ipaddress.ip_interface("192.168.1.5/24"),
                    "network": "10.0.0.0/8",
                    "uptime": Interval(1, 2, 3 * HOUR),
                    "windows": [timedelta(hours=1), Interval.parse("P1D")],
                    "seats": 7,
                    "ratio": 0.25,
                }
            )
            await db.host.create(
                {
                    "id": 2,
                    "date": date(2025, 12, 31),
                    "at": datetime(2026, 1, 1, tzinfo=timezone.utc),
                    "address": "::1",
                    "uptime": timedelta(minutes=90),
                    "windows": [],
                    "seats": -3,
                    "ratio": 0.1,
                }
            )

            for found in [row, await db.host.find_unique(where={"id": 1})]:
                same_as_validated(found)
                assert type(found.date) is date and found.date == date(2026, 1, 2), found.date
                assert found.time == time(3, 4, 5), found.time
                assert found.at == datetime(2026, 1, 2, 3, 4, 5, tzinfo=timezone.utc), found.at
                assert found.address == ipaddress.ip_interface("192.168.1.5/24"), found.address
                assert found.network == ipaddress.ip_network("10.0.0.0/8"), found.network
                assert found.uptime == Interval(1, 2, 3 * HOUR), found.uptime
                assert str(found.uptime) == "P1M2DT3H", str(found.uptime)
                assert found.windows == [Interval(microseconds=HOUR), Interval(days=1)], found.windows
                assert found.seats == 7 and found.ratio == 0.25, (found.seats, found.ratio)

            second = await db.host.find_unique(where={"id": 2})
            same_as_validated(second)
            assert second.address == ipaddress.ip_interface("::1/128"), second.address
            assert second.network is None and second.time is None, second
            assert second.uptime.to_timedelta() == timedelta(minutes=90), second.uptime

            projection = await db.host.find_unique(
                where={"id": 1}, select={"address": True, "uptime": True, "date": True}
            )
            assert projection == {
                "id": 1,
                "address": ipaddress.ip_interface("192.168.1.5/24"),
                "uptime": Interval(1, 2, 3 * HOUR),
                "date": date(2026, 1, 2),
            }, projection

            rows = await db.host.find_many(
                where={
                    "address": ipaddress.ip_interface("192.168.1.5/24"),
                    "uptime": {"gt": timedelta(hours=2)},
                    "date": {"gte": date(2026, 1, 1)},
                    "ratio": 0.25,
                }
            )
            assert [found.id for found in rows] == [1], rows
            rows = await db.host.find_many(
                where={"network": {"in": [ipaddress.ip_network("10.0.0.0/8")]}}
            )
            assert [found.id for found in rows] == [1], rows

            updated = await db.host.update(
                where={"id": 2}, data={"seats": {"increment": 10}, "uptime": Interval(months=-1)}
            )
            assert updated[0].seats == 7 and updated[0].uptime == Interval(months=-1), updated
            same_as_validated(updated[0])

            try:
                Interval(months=1).to_timedelta()
            except ValueError:
                pass
            else:
                raise AssertionError("an interval with months has no timedelta")
        finally:
            await db.host.raw_query('DROP TABLE "__TABLE__"')
    print("postgres_scalars=ok")


asyncio.run(main())
