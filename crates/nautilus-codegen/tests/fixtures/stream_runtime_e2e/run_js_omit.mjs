import assert from 'node:assert/strict';
import { Nautilus } from './jsclient/index.js';

const db = new Nautilus();
await db.connect();
try {
  await db.$executeRawUnsafe(
    'CREATE TABLE members (id INTEGER PRIMARY KEY, email TEXT NOT NULL, display_name TEXT NOT NULL, '
      + 'password_hash TEXT NOT NULL, api_token TEXT, tags TEXT)',
  );
  await db.$executeRawUnsafe(
    'CREATE TABLE articles (id INTEGER PRIMARY KEY, title TEXT NOT NULL, body TEXT NOT NULL, '
      + 'member_id INTEGER NOT NULL REFERENCES members(id))',
  );

  let created = await db.member.create({
    data: { id: 1, email: 'ada@x.io', displayName: 'Ada', passwordHash: 'h1', apiToken: 't1', tags: ['a', 'b'] },
  });
  assert.deepEqual(created, { id: 1, email: 'ada@x.io', displayName: 'Ada' });
  created = await db.member.create({
    data: { id: 2, email: 'bob@x.io', displayName: 'Bob', passwordHash: 'h2', tags: [] },
    omit: { passwordHash: false, tags: false },
  });
  assert.deepEqual(created, { id: 2, email: 'bob@x.io', displayName: 'Bob', passwordHash: 'h2', tags: [] });
  const made = await db.member.createMany({
    data: [{ id: 3, email: 'cy@x.io', displayName: 'Cy', passwordHash: 'h3' }],
    omit: { email: true },
  });
  assert.deepEqual(made, [{ id: 3, displayName: 'Cy' }]);
  for (const [id, memberId, title] of [[10, 1, 'a1'], [11, 1, 'a2'], [20, 2, 'b1']]) {
    await db.article.create({ data: { id, memberId, title, body: `body ${id}` }, returnData: false });
  }

  let members = await db.member.findMany({ orderBy: { id: 'asc' } });
  assert.deepEqual(members.map((m) => Object.keys(m).sort()), Array(3).fill(['displayName', 'email', 'id']));
  members = await db.member.findMany({
    where: { passwordHash: 'h1' },
    omit: { passwordHash: false, apiToken: false, tags: false, displayName: true },
  });
  assert.deepEqual(members, [{ id: 1, email: 'ada@x.io', passwordHash: 'h1', apiToken: 't1', tags: ['a', 'b'] }]);

  const unique = await db.member.findUnique({ where: { id: 2 }, omit: { passwordHash: false } });
  assert.equal(unique?.passwordHash, 'h2');
  assert.equal((await db.member.findUniqueOrThrow({ where: { id: 2 } })).passwordHash, undefined);
  const first = await db.member.findFirstOrThrow({ where: { id: 1 }, omit: { apiToken: false } });
  assert.deepEqual([first.apiToken, first.passwordHash], ['t1', undefined]);

  members = await db.member.findMany({
    where: { id: { in: [1, 2] } }, orderBy: { id: 'asc' }, include: { posts: { orderBy: { id: 'asc' } } },
  });
  assert.deepEqual(members.map((m) => m.posts), [
    [{ id: 10, title: 'a1' }, { id: 11, title: 'a2' }],
    [{ id: 20, title: 'b1' }],
  ]);
  members = await db.member.findMany({
    where: { id: 1 },
    include: { posts: { orderBy: { id: 'asc' }, omit: { body: false, memberId: false, title: true } } },
  });
  assert.deepEqual(members[0].posts, [{ id: 10, body: 'body 10', memberId: 1 }, { id: 11, body: 'body 11', memberId: 1 }]);

  const authored = await db.article.findMany({
    orderBy: { id: 'asc' }, include: { member: { omit: { passwordHash: false } } },
  });
  assert.deepEqual(authored.map((a) => [a.memberId, a.member.id, a.member.passwordHash]), [
    [undefined, 1, 'h1'], [undefined, 1, 'h1'], [undefined, 2, 'h2'],
  ]);

  const streamed = [];
  for await (const member of db.member.streamMany({ orderBy: { id: 'asc' }, chunkSize: 1, omit: { passwordHash: false } })) {
    streamed.push(member.passwordHash);
  }
  assert.deepEqual(streamed, ['h1', 'h2', 'h3']);

  let updated = await db.member.update({ where: { id: 3 }, data: { apiToken: 't3' } });
  assert.equal(updated[0].apiToken, undefined);
  updated = await db.member.update({ where: { id: 3 }, data: { apiToken: 't3b' }, omit: { apiToken: false } });
  assert.equal(updated[0].apiToken, 't3b');
  let upserted = await db.member.upsert({
    where: { id: 4 },
    data: { create: { id: 4, email: 'di@x.io', displayName: 'Di', passwordHash: 'h4' }, update: { displayName: 'Dee' } },
    omit: { passwordHash: false },
  });
  assert.equal(upserted?.passwordHash, 'h4');
  upserted = await db.member.upsert({
    where: { id: 4 },
    data: { create: { id: 4, email: 'di@x.io', displayName: 'Di', passwordHash: 'h4' }, update: { displayName: 'Dee' } },
    include: { posts: true },
    omit: { email: true },
  });
  assert.deepEqual([upserted?.displayName, upserted?.email], ['Dee', undefined]);
  const deleted = await db.article.delete({ where: { id: 20 }, omit: { body: false } });
  assert.deepEqual(deleted, { id: 20, title: 'b1', body: 'body 20' });
  const removed = await db.article.deleteMany({ where: { id: 11 }, returnData: true, omit: { memberId: false } });
  assert.deepEqual(removed, [{ id: 11, title: 'a2', memberId: 1 }]);
  assert.equal(await db.article.deleteMany({ where: { id: 10 }, omit: { memberId: false } }), 1);

  await assert.rejects(db.member.findMany({ omit: { id: true } }), /cannot leave out 'id'/);
  console.log('omit=ok');
} finally {
  await db.disconnect();
}
