import asyncio
import sqlite3
from pathlib import Path

from pyclient import Nautilus


async def main() -> None:
    sqlite3.connect(Path(__file__).parent / "relation_counts.sqlite").close()
    db = Nautilus()
    await db.connect()
    try:
        await db.author.raw_query(
            "CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL, "
            "invited_by_id INTEGER REFERENCES authors(id))"
        )
        await db.post.raw_query(
            "CREATE TABLE posts (id INTEGER PRIMARY KEY, title TEXT NOT NULL, "
            "author_id INTEGER NOT NULL REFERENCES authors(id))"
        )
        await db.comment.raw_query(
            "CREATE TABLE comments (id INTEGER PRIMARY KEY, body TEXT NOT NULL, "
            "post_id INTEGER NOT NULL REFERENCES posts(id))"
        )
        await db.author.create({"id": 1, "name": "ada"})
        await db.author.create({"id": 2, "name": "bob", "invitedById": 1})
        await db.author.create({"id": 3, "name": "cy", "invitedById": 1})
        await db.post.create({"id": 10, "title": "a1", "authorId": 1})
        await db.post.create({"id": 11, "title": "a2", "authorId": 1})
        await db.post.create({"id": 20, "title": "b1", "authorId": 2})
        for comment_id, post_id, body in [(100, 10, "nice"), (101, 10, "again"), (102, 20, "ok")]:
            await db.comment.create({"id": comment_id, "postId": post_id, "body": body})

        authors = await db.author.find_many(include={"_count": True}, order_by={"id": "asc"})
        counts = [(a.relation_count.posts, a.relation_count.invited_authors) for a in authors]
        assert counts == [(2, 2), (1, 0), (0, 0)], counts
        assert authors[0].relation_count.model_fields_set == {"posts", "invited_authors"}

        authors = await db.author.find_many(
            include={"_count": {"select": {"invited_authors": {"where": {"name": {"startswith": "b"}}}}}},
            order_by={"id": "asc"},
        )
        assert [a.relation_count.invited_authors for a in authors] == [1, 0, 0], authors
        assert authors[0].relation_count.posts is None
        assert authors[0].relation_count.model_fields_set == {"invited_authors"}

        authors = await db.author.find_many(
            include={"posts": {"include": {"_count": True}, "order_by": {"id": "asc"}}},
            where={"id": 1},
        )
        assert [p.relation_count.comments for p in authors[0].posts] == [2, 0], authors

        rows = await db.author.find_many(
            select={"name": True, "_count": {"select": {"posts": True}}},
            order_by=[{"posts": {"_count": "desc"}}, {"id": "asc"}],
        )
        assert [(row["name"], row["relation_count"].posts) for row in rows] == [
            ("ada", 2), ("bob", 1), ("cy", 0)
        ], rows

        ordered = await db.post.find_many(order_by=[{"comments": {"_count": "desc"}}, {"id": "asc"}])
        assert [p.id for p in ordered] == [10, 20, 11], ordered
        assert ordered[0].relation_count is None

        first = await db.author.find_first(
            where={"name": "bob"}, include={"_count": {"select": {"posts": True}}}
        )
        assert first is not None and first.relation_count.posts == 1, first
        unique = await db.author.find_unique(where={"id": 1}, include={"_count": True})
        assert unique is not None and unique.relation_count.invited_authors == 2, unique

        streamed = []
        async for author in db.author.stream_many(
            include={"_count": {"select": {"posts": True}}}, order_by={"id": "asc"}, chunk_size=1
        ):
            streamed.append(author.relation_count.posts)
        assert streamed == [2, 1, 0], streamed
        print("relation_counts=ok")
    finally:
        await db.disconnect()


asyncio.run(main())
