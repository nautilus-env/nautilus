import assert from 'node:assert/strict';
import { Nautilus } from './jsclient/index.js';
import { Role } from './jsclient/enums.js';

const db = new Nautilus();
await db.connect();
try {
  await db.$executeRawUnsafe('CREATE TABLE teams (id INTEGER PRIMARY KEY, name TEXT NOT NULL)');
  await db.$executeRawUnsafe(
    'CREATE TABLE players (id INTEGER PRIMARY KEY, team_id INTEGER REFERENCES teams(id), '
      + 'tags TEXT, roles TEXT, scores TEXT, dates TEXT)',
  );
  await db.team.createMany({ data: [{ id: 1, name: 'red' }, { id: 2, name: 'blue' }] });
  await db.player.create({ data: { id: 1, teamId: 1, tags: ['rust', 'go'], roles: [Role.ADMIN], scores: [1, 2] } });
  await db.player.create({ data: { id: 2, teamId: 1, tags: ['python'], roles: [Role.MEMBER, Role.ADMIN], scores: [3] } });
  await db.player.create({ data: { id: 3, teamId: 2, tags: [], roles: [], scores: [] } });
  await db.player.create({ data: { id: 4, teamId: 2 } });

  const ids = async (where) => (await db.player.findMany({ where, orderBy: [{ id: 'asc' }] })).map((row) => row.id);
  const cases = [
    [{ tags: { has: 'rust' } }, [1]],
    [{ NOT: { tags: { has: 'rust' } } }, [2, 3, 4]],
    [{ tags: { hasEvery: ['go', 'rust'] } }, [1]],
    [{ tags: { hasSome: ['go', 'python'] } }, [1, 2]],
    [{ tags: { isEmpty: true } }, [3, 4]],
    [{ tags: { isEmpty: false } }, [1, 2]],
    [{ roles: { has: Role.MEMBER } }, [2]],
    [{ roles: { hasEvery: [Role.ADMIN, Role.MEMBER] } }, [2]],
    [{ scores: { hasSome: [2, 3] } }, [1, 2]],
    [{ tags: { has: 'go', isEmpty: false } }, [1]],
  ];
  for (const [where, expected] of cases) {
    assert.deepEqual(await ids(where), expected, JSON.stringify(where));
  }
  const teams = await db.team.findMany({ where: { players: { some: { tags: { has: 'python' } } } } });
  assert.deepEqual(teams.map((team) => team.id), [1]);
  assert.equal(await db.player.count({ where: { roles: { isEmpty: false } } }), 2);

  const update = async (id, data) => {
    const rows = await db.player.update({ where: { id }, data });
    assert.equal(rows.length, 1);
    return rows[0];
  };
  let row = await update(1, { tags: { push: 'c' }, roles: { push: [Role.MEMBER] }, scores: { push: [7, 8] } });
  assert.deepEqual(row.tags, ['rust', 'go', 'c']);
  assert.deepEqual(row.roles, [Role.ADMIN, Role.MEMBER]);
  assert.deepEqual(row.scores, [1, 2, 7, 8]);
  const date = new Date('2026-01-02T03:04:05.123Z');
  row = await update(1, { dates: { push: date } });
  assert.deepEqual(row.dates, [date]);
  const projected = await db.player.findUnique({ where: { id: 1 }, select: { dates: true } });
  assert.deepEqual(projected.dates, [date]);
  row = await update(4, { tags: { push: 'x' } });
  assert.deepEqual(row.tags, ['x']);
  row = await update(3, { tags: { set: ['s'] } });
  assert.deepEqual(row.tags, ['s']);
  const many = await db.player.updateMany({ where: { tags: { has: 'x' } }, data: { tags: { push: 'many' } } });
  assert.equal(many, 1);
  const upserted = await db.player.upsert({
    where: { id: 2 },
    data: { create: { id: 2 }, update: { tags: { push: ['a', 'b'] } } },
  });
  assert.deepEqual(upserted.tags, ['python', 'a', 'b']);
  assert.deepEqual(await ids({ tags: { has: 'many' } }), [4]);
  console.log('list_filters=ok');
} finally {
  await db.disconnect();
}
