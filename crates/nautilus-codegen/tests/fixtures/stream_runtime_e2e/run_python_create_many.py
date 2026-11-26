import asyncio
import sqlite3
from pathlib import Path

from pyclient import Nautilus


async def main() -> None:
    sqlite3.connect(Path(__file__).parent / "create_many.sqlite").close()
    db = Nautilus()
    await db.connect()
    try:
        await db.account.raw_query(
            "CREATE TABLE accounts (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT NOT NULL UNIQUE, "
            "nickname TEXT, score INTEGER NOT NULL DEFAULT 7)"
        )

        made = await db.account.create_many(
            [{"email": "a@x"}, {"email": "b@x", "nickname": "bee"}, {"email": "c@x", "score": 3}]
        )
        assert [(a.id, a.email, a.nickname, a.score) for a in made] == [
            (1, "a@x", None, 7),
            (2, "b@x", "bee", 7),
            (3, "c@x", None, 3),
        ], made

        made = await db.account.create_many(
            [{"email": "a@x"}, {"email": "d@x"}, {"email": "d@x", "nickname": "again"}],
            skip_duplicates=True,
        )
        assert [(a.email, a.nickname) for a in made] == [("d@x", None)], made
        made = await db.account.create_many(
            [{"email": "b@x"}, {"email": "e@x", "score": 1}], skip_duplicates=True, return_data=False
        )
        assert made == [], made
        assert await db.account.count() == 5

        try:
            await db.account.create_many([{"email": "f@x"}, {"email": "a@x"}])
        except Exception as error:
            assert "nique" in str(error), error
        else:
            raise AssertionError("a duplicate was written without skip_duplicates")
        assert await db.account.count() == 5
        print("create_many=ok")
    finally:
        await db.disconnect()


asyncio.run(main())
