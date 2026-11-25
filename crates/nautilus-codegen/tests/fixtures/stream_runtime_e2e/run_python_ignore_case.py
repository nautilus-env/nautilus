import asyncio
import sqlite3
from pathlib import Path

from pyclient import Nautilus


async def main() -> None:
    sqlite3.connect(Path(__file__).parent / "ignore_case.sqlite").close()
    db = Nautilus()
    await db.connect()
    try:
        await db.author.raw_query(
            "CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT)"
        )
        await db.post.raw_query(
            "CREATE TABLE posts (id INTEGER PRIMARY KEY, title TEXT NOT NULL, "
            "view_count INTEGER NOT NULL, author_id INTEGER REFERENCES authors(id))"
        )
        await db.author.create_many(
            [
                {"id": 1, "name": "Alice", "email": "Alice@Example.COM"},
                {"id": 2, "name": "alice", "email": "alice@example.com"},
                {"id": 3, "name": "Bob", "email": None},
                {"id": 4, "name": "Carol_100%", "email": "carol@x.io"},
            ]
        )
        for post_id, title, author_id in [(1, "Rust Tips", 1), (2, "cooking", 2), (3, "RUSTY", 3)]:
            await db.post.create(
                {"id": post_id, "title": title, "views": 0, "authorId": author_id}
            )

        cases = [
            ({"email": {"equals": "ALICE@EXAMPLE.COM", "mode": "insensitive"}}, [1, 2]),
            ({"name": {"contains": "L_1", "mode": "insensitive"}}, [4]),
            ({"name": {"startswith": "AL", "mode": "insensitive"}}, [1, 2]),
            ({"name": {"endswith": "CE", "mode": "insensitive"}}, [1, 2]),
            ({"name": {"in_": ["ALICE", "BOB"], "mode": "insensitive"}}, [1, 2, 3]),
            ({"name": {"not_": "ALICE", "mode": "insensitive"}}, [3, 4]),
            ({"email": {"equals": "alice@example.com"}}, [2]),
            ({"email": {"equals": "alice@example.com", "mode": "default"}}, [2]),
            (
                {"posts": {"some": {"title": {"contains": "rust", "mode": "insensitive"}}}},
                [1, 3],
            ),
        ]
        for where, expected in cases:
            rows = await db.author.find_many(where=where, order_by=[{"id": "asc"}])
            found = [row.id for row in rows]
            assert found == expected, (where, found)

        count = await db.author.count(where={"email": {"endswith": ".IO", "mode": "insensitive"}})
        assert count == 1, count
        print("ignore_case=ok")
    finally:
        await db.disconnect()


asyncio.run(main())
