import asyncio
import sqlite3
import typing
from pathlib import Path

from pyclient import Nautilus
from pyclient.types import Delivery


async def main() -> None:
    keys = set(typing.get_type_hints(Delivery))
    assert keys == {"etaMinutes", "weekendDelivery", "carrier"}, keys

    with sqlite3.connect(Path(__file__).parent / "composite.sqlite") as connection:
        connection.execute("CREATE TABLE shipments (id INTEGER PRIMARY KEY, delivery TEXT NOT NULL)")

    db = Nautilus()
    await db.connect()
    try:
        delivery: Delivery = {"etaMinutes": 45, "weekendDelivery": True, "carrier": "ups"}
        created = await db.shipment.create({"id": 1, "delivery": delivery})
        assert created.delivery == delivery, created.delivery

        stored = await db.query_raw("SELECT delivery FROM shipments WHERE id = 1")
        assert '"etaMinutes":45' in stored[0]["delivery"].replace(" ", ""), stored

        found = await db.shipment.find_unique(where={"id": 1})
        assert found.delivery["etaMinutes"] == 45, found.delivery
        assert found.delivery["weekendDelivery"] is True, found.delivery

        ordered = await db.shipment.find_many(order_by={"delivery.etaMinutes": "asc"})
        assert [row.id for row in ordered] == [1]
        print("composite_names=ok")
    finally:
        await db.disconnect()


asyncio.run(main())
