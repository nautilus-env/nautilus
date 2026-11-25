import asyncio
import sqlite3
from pathlib import Path

from pyclient import Nautilus
from pyclient.enums import Role


async def main() -> None:
    sqlite3.connect(Path(__file__).parent / "list_filters.sqlite").close()
    db = Nautilus()
    await db.connect()
    try:
        await db.team.raw_query("CREATE TABLE teams (id INTEGER PRIMARY KEY, name TEXT NOT NULL)")
        await db.player.raw_query(
            "CREATE TABLE players (id INTEGER PRIMARY KEY, team_id INTEGER REFERENCES teams(id), "
            "tags TEXT, roles TEXT, scores TEXT)"
        )
        await db.team.create_many([{"id": 1, "name": "red"}, {"id": 2, "name": "blue"}])
        await db.player.create(
            {"id": 1, "teamId": 1, "tags": ["rust", "go"], "roles": [Role.ADMIN], "scores": [1, 2]}
        )
        await db.player.create(
            {"id": 2, "teamId": 1, "tags": ["python"], "roles": [Role.MEMBER, Role.ADMIN], "scores": [3]}
        )
        await db.player.create({"id": 3, "teamId": 2, "tags": [], "roles": [], "scores": []})
        await db.player.create({"id": 4, "teamId": 2})

        async def ids(where):
            rows = await db.player.find_many(where=where, order_by=[{"id": "asc"}])
            return [row.id for row in rows]

        cases = [
            ({"tags": {"has": "rust"}}, [1]),
            ({"NOT": {"tags": {"has": "rust"}}}, [2, 3, 4]),
            ({"tags": {"has_every": ["go", "rust"]}}, [1]),
            ({"tags": {"hasEvery": ["go", "rust"]}}, [1]),
            ({"tags": {"has_some": ["go", "python"]}}, [1, 2]),
            ({"tags": {"is_empty": True}}, [3, 4]),
            ({"tags": {"is_empty": False}}, [1, 2]),
            ({"roles": {"has": Role.MEMBER}}, [2]),
            ({"roles": {"has_every": [Role.ADMIN, Role.MEMBER]}}, [2]),
            ({"scores": {"has_some": [2, 3]}}, [1, 2]),
            ({"tags": {"has": "go", "is_empty": False}}, [1]),
        ]
        for where, expected in cases:
            found = await ids(where)
            assert found == expected, (where, found)

        teams = await db.team.find_many(where={"players": {"some": {"tags": {"has": "python"}}}})
        assert [team.id for team in teams] == [1], teams
        assert await db.player.count(where={"roles": {"is_empty": False}}) == 2

        async def update(player_id, data):
            rows = await db.player.update(where={"id": player_id}, data=data)
            assert isinstance(rows, list) and len(rows) == 1, rows
            return rows[0]

        row = await update(
            1, {"tags": {"push": "c"}, "roles": {"push": [Role.MEMBER]}, "scores": {"push": [7, 8]}}
        )
        assert row.tags == ["rust", "go", "c"], row.tags
        assert row.roles == [Role.ADMIN, Role.MEMBER], row.roles
        assert row.scores == [1, 2, 7, 8], row.scores
        row = await update(4, {"tags": {"push": "x"}})
        assert row.tags == ["x"], row.tags
        row = await update(3, {"tags": {"set": ["s"]}})
        assert row.tags == ["s"], row.tags
        assert await db.player.update_many(where={"tags": {"has": "x"}}, data={"tags": {"push": "many"}}) == 1
        upserted = await db.player.upsert(
            where={"id": 2},
            data={"create": {"id": 2}, "update": {"tags": {"push": ["a", "b"]}}},
        )
        assert upserted is not None
        assert upserted.tags == ["python", "a", "b"], upserted.tags
        assert await ids({"tags": {"has": "many"}}) == [4]
        print("list_filters=ok")
    finally:
        await db.disconnect()


asyncio.run(main())
