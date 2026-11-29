import asyncio
import sqlite3
from pathlib import Path

from pyclient import Nautilus


def assert_generated(ticket) -> None:
    assert len(ticket.id) == 25 and ticket.id.startswith("c"), ticket.id
    assert len(ticket.code) == 8, ticket.code
    assert ticket.stamp is not None and len(ticket.stamp) == 26, ticket.stamp
    assert ticket.label == "draft", ticket.label


async def main() -> None:
    db_path = Path(__file__).parent / "generated_ids.sqlite"
    with sqlite3.connect(db_path) as connection:
        connection.execute(
            "CREATE TABLE tickets (id TEXT NOT NULL PRIMARY KEY, code TEXT NOT NULL, stamp TEXT, "
            "label TEXT NOT NULL DEFAULT ('draft'), name TEXT NOT NULL)"
        )
        connection.execute(
            "CREATE TABLE notes (id TEXT NOT NULL PRIMARY KEY, "
            "ticket_id TEXT NOT NULL REFERENCES tickets (id), body TEXT NOT NULL)"
        )

    db = Nautilus()
    await db.connect()
    try:
        first = await db.ticket.create({"name": "a"})
        second = await db.ticket.create({"name": "b", "stamp": None})
        assert_generated(first)
        assert_generated(second)
        assert first.id != second.id

        kept = await db.ticket.create({"id": "mine", "code": "given", "name": "c"})
        assert (kept.id, kept.code) == ("mine", "given")

        many = await db.ticket.create_many([{"name": "d"}, {"name": "e", "id": "chosen"}])
        assert [ticket.name for ticket in many] == ["d", "e"]
        assert_generated(many[0])
        assert many[1].id == "chosen"

        parent = await db.ticket.create({"name": "f", "notes": {"create": [{"body": "x"}, {"body": "y"}]}})
        notes = await db.note.find_many(where={"ticketId": parent.id})
        assert len(notes) == 2 and all(len(note.id) == 21 for note in notes), notes
        assert notes[0].id != notes[1].id
        print("generated_ids=ok")
    finally:
        await db.disconnect()


asyncio.run(main())
