import asyncio
import sqlite3
from pathlib import Path

from pyclient import Nautilus


async def main() -> None:
    sqlite3.connect(Path(__file__).parent / "omit.sqlite").close()
    db = Nautilus()
    await db.connect()
    try:
        await db.execute_raw(
            "CREATE TABLE members (id INTEGER PRIMARY KEY, email TEXT NOT NULL, "
            "display_name TEXT NOT NULL, password_hash TEXT NOT NULL, api_token TEXT, tags TEXT)"
        )
        await db.execute_raw(
            "CREATE TABLE articles (id INTEGER PRIMARY KEY, title TEXT NOT NULL, "
            "body TEXT NOT NULL, member_id INTEGER NOT NULL REFERENCES members(id))"
        )

        created = await db.member.create(
            {"id": 1, "email": "ada@x.io", "display_name": "Ada", "password_hash": "h1",
             "api_token": "t1", "tags": ["a", "b"]}
        )
        assert created is not None
        assert created.password_hash is None and created.api_token is None, created
        assert created.tags is None, created
        assert created.model_fields_set == {"id", "email", "display_name"}, created.model_fields_set
        created = await db.member.create(
            {"id": 2, "email": "bob@x.io", "display_name": "Bob", "password_hash": "h2", "tags": []},
            omit={"password_hash": False, "tags": False},
        )
        assert created is not None and created.password_hash == "h2" and created.tags == [], created
        made = await db.member.create_many(
            [{"id": 3, "email": "cy@x.io", "display_name": "Cy", "password_hash": "h3"}],
            omit={"email": True},
        )
        assert made[0].email is None and made[0].password_hash is None, made
        assert "email" not in made[0].model_fields_set, made
        for article_id, member_id, title in [(10, 1, "a1"), (11, 1, "a2"), (20, 2, "b1")]:
            await db.article.create(
                {"id": article_id, "member_id": member_id, "title": title, "body": f"body {article_id}"},
                return_data=False,
            )

        members = await db.member.find_many(order_by={"id": "asc"})
        assert [m.display_name for m in members] == ["Ada", "Bob", "Cy"], members
        assert all(m.password_hash is None and m.tags is None for m in members), members
        members = await db.member.find_many(
            where={"password_hash": "h1"},
            omit={"password_hash": False, "api_token": False, "tags": False, "display_name": True},
        )
        assert len(members) == 1, members
        ada = members[0]
        assert (ada.password_hash, ada.api_token, ada.tags) == ("h1", "t1", ["a", "b"]), ada
        assert ada.display_name is None and "display_name" not in ada.model_fields_set, ada

        unique = await db.member.find_unique(where={"id": 2}, omit={"password_hash": False})
        assert unique is not None and unique.password_hash == "h2", unique
        unique = await db.member.find_unique_or_throw(where={"id": 2})
        assert unique.password_hash is None, unique
        first = await db.member.find_first_or_throw(where={"id": 1}, omit={"api_token": False})
        assert first.api_token == "t1" and first.password_hash is None, first
        projected = await db.member.find_first(where={"id": 1}, select={"password_hash": True})
        assert projected == {"id": 1, "password_hash": "h1"}, projected

        members = await db.member.find_many(
            where={"id": {"in": [1, 2]}}, order_by={"id": "asc"}, include={"posts": {"order_by": {"id": "asc"}}}
        )
        articles = [[(a.id, a.title, a.body, a.member_id) for a in m.posts] for m in members]
        assert articles == [[(10, "a1", None, None), (11, "a2", None, None)], [(20, "b1", None, None)]], articles
        members = await db.member.find_many(
            where={"id": 1},
            include={"posts": {"order_by": {"id": "asc"}, "omit": {"body": False, "member_id": False, "title": True}}},
        )
        articles = [(a.id, a.title, a.body, a.member_id) for a in members[0].posts]
        assert articles == [(10, None, "body 10", 1), (11, None, "body 11", 1)], articles
        assert members[0].posts[0].model_fields_set == {"id", "body", "member_id"}, members[0].posts[0]

        explanation = await db.member.explain(
            where={"id": 1},
            include={"posts": True, "_count": {"select": {"posts": {"where": {"id": 10}}}}},
            omit={"email": True, "password_hash": False},
        )
        assert '"_count"' in explanation["sql"], explanation
        assert '"members__password_hash"' in explanation["sql"], explanation
        assert '"members__email"' not in explanation["sql"], explanation
        assert 10 in explanation["params"] and explanation["plan"], explanation

        authored = await db.article.find_many(order_by={"id": "asc"}, include={"member": {"omit": {"password_hash": False}}})
        assert [(a.member_id, a.member.id, a.member.password_hash) for a in authored] == [
            (None, 1, "h1"), (None, 1, "h1"), (None, 2, "h2")
        ], authored

        streamed = []
        async for member in db.member.stream_many(order_by={"id": "asc"}, chunk_size=1, omit={"password_hash": False}):
            streamed.append(member.password_hash)
        assert streamed == ["h1", "h2", "h3"], streamed

        updated = await db.member.update(where={"id": 3}, data={"api_token": "t3"})
        assert isinstance(updated, list) and updated[0].api_token is None, updated
        updated = await db.member.update(where={"id": 3}, data={"api_token": "t3b"}, omit={"api_token": False})
        assert isinstance(updated, list) and updated[0].api_token == "t3b", updated
        upserted = await db.member.upsert(
            where={"id": 4},
            data={"create": {"id": 4, "email": "di@x.io", "display_name": "Di", "password_hash": "h4"},
                  "update": {"display_name": "Dee"}},
            omit={"password_hash": False},
        )
        assert upserted is not None and upserted.password_hash == "h4", upserted
        upserted = await db.member.upsert(
            where={"id": 4},
            data={"create": {"id": 4, "email": "di@x.io", "display_name": "Di", "password_hash": "h4"},
                  "update": {"display_name": "Dee"}},
            include={"posts": True},
            omit={"email": True},
        )
        assert upserted is not None and upserted.display_name == "Dee" and upserted.email is None, upserted
        deleted = await db.article.delete(where={"id": 20}, omit={"body": False})
        assert deleted is not None and deleted.body == "body 20" and deleted.member_id is None, deleted
        removed = await db.article.delete_many(where={"id": 11}, return_data=True, omit={"member_id": False})
        assert isinstance(removed, list) and removed[0].member_id == 1 and removed[0].body is None, removed
        assert await db.article.delete_many(where={"id": 10}, omit={"member_id": False}) == 1

        try:
            await db.member.find_many(omit={"id": True})  # type: ignore[typeddict-unknown-key]
        except Exception as error:
            assert "cannot leave out 'id'" in str(error), error
        else:
            raise AssertionError("an omit of the primary key was accepted")
        print("omit=ok")
    finally:
        await db.disconnect()


asyncio.run(main())
