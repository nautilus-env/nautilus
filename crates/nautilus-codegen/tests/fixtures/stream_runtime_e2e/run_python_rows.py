import asyncio
import sqlite3
from pathlib import Path

from pyclient import Nautilus
from pyclient._internal.protocol import PROTOCOL_VERSION


async def main() -> None:
    sqlite3.connect(Path(__file__).parent / "rows.sqlite").close()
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

        authors = await db.author.create_many(
            [
                {"id": 1, "name": "Alice", "email": "alice@example.com"},
                {"id": 2, "name": "Bob", "email": None},
                {"id": 3, "name": "Carol", "email": None},
            ]
        )
        assert [(a.id, a.name, a.email) for a in authors] == [
            (1, "Alice", "alice@example.com"),
            (2, "Bob", None),
            (3, "Carol", None),
        ], authors

        first = await db.post.create({"id": 1, "title": "First", "views": 10, "authorId": 1})
        assert (first.id, first.title, first.views, first.author_id) == (1, "First", 10, 1), first
        for post_id, title, views, author_id in [
            (2, "Second", 25, 1),
            (3, "Third", 5, 2),
            (4, "Orphan", 0, None),
        ]:
            await db.post.create(
                {"id": post_id, "title": title, "views": views, "authorId": author_id}
            )

        with_posts = await db.author.find_many(
            include={"posts": {"order_by": [{"id": "asc"}]}}, order_by=[{"id": "asc"}]
        )
        assert [(a.name, [p.title for p in a.posts]) for a in with_posts] == [
            ("Alice", ["First", "Second"]),
            ("Bob", ["Third"]),
            ("Carol", []),
        ], with_posts

        nested = await db.post.find_many(
            include={"author": {"include": {"posts": {"order_by": [{"id": "desc"}]}}}},
            order_by=[{"id": "asc"}],
        )
        assert [
            (
                p.title,
                p.author.name if p.author else None,
                [q.id for q in p.author.posts] if p.author else None,
            )
            for p in nested
        ] == [
            ("First", "Alice", [2, 1]),
            ("Second", "Alice", [2, 1]),
            ("Third", "Bob", [3]),
            ("Orphan", None, None),
        ], nested

        chunked = await db.post.find_many(order_by=[{"id": "asc"}], chunk_size=3)
        assert [p.title for p in chunked] == ["First", "Second", "Third", "Orphan"], chunked

        projected = await db.post.find_many(select={"title": True}, order_by=[{"id": "asc"}])
        assert [p["title"] for p in projected] == ["First", "Second", "Third", "Orphan"], projected

        streamed = [
            p.title async for p in db.post.stream_many(order_by=[{"id": "asc"}], chunk_size=1)
        ]
        assert streamed == ["First", "Second", "Third", "Orphan"], streamed

        updated = await db.post.update(where={"id": 3}, data={"views": 6})
        assert [p.views for p in updated] == [6], updated
        deleted = await db.post.delete(where={"id": 4})
        assert deleted is not None and deleted.title == "Orphan", deleted

        empty = await db.post.find_many(where={"views": {"gt": 1000}})
        assert empty == [], empty

        raw = await db.post.raw_query("SELECT title, view_count FROM posts ORDER BY id")
        assert raw == [
            {"title": "First", "view_count": 10},
            {"title": "Second", "view_count": 25},
            {"title": "Third", "view_count": 6},
        ], raw

        results = await db.transaction_batch(
            [
                {"method": "query.create", "params": {
                    "protocolVersion": PROTOCOL_VERSION, "model": "Post",
                    "data": {"id": 5, "title": "Batched", "views": 1, "authorId": 3}}},
                {"method": "query.count", "params": {
                    "protocolVersion": PROTOCOL_VERSION, "model": "Post"}},
                {"method": "query.findMany", "params": {
                    "protocolVersion": PROTOCOL_VERSION, "model": "Author",
                    "args": {"where": {"id": 3}, "include": {"posts": True}}}},
            ]
        )
        assert results == [
            {"count": 1, "data": [{
                "posts__id": 5, "posts__title": "Batched", "posts__view_count": 1,
                "posts__author_id": 3,
            }]},
            {"count": 4},
            {"data": [{
                "authors__id": 3, "authors__name": "Carol", "authors__email": None,
                "posts_json": [{"id": 5, "title": "Batched", "views": 1, "authorId": 3}],
            }]},
        ], results
        print("rows=ok")
    finally:
        await db.disconnect()


asyncio.run(main())
