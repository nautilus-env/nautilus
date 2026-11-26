import assert from 'node:assert/strict';
import { Nautilus } from './jsclient/index.js';

const db = new Nautilus();
await db.connect();
try {
  await db.$executeRawUnsafe(
    'CREATE TABLE accounts (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT NOT NULL UNIQUE, '
      + 'nickname TEXT, score INTEGER NOT NULL DEFAULT 7)',
  );

  let made = await db.account.createMany({
    data: [{ email: 'a@x' }, { email: 'b@x', nickname: 'bee' }, { email: 'c@x', score: 3 }],
  });
  assert.deepEqual(made.map((a) => [a.id, a.email, a.nickname, a.score]), [
    [1, 'a@x', null, 7],
    [2, 'b@x', 'bee', 7],
    [3, 'c@x', null, 3],
  ]);

  made = await db.account.createMany({
    data: [{ email: 'a@x' }, { email: 'd@x' }, { email: 'd@x', nickname: 'again' }],
    skipDuplicates: true,
  });
  assert.deepEqual(made.map((a) => [a.email, a.nickname]), [['d@x', null]]);
  made = await db.account.createMany({
    data: [{ email: 'b@x' }, { email: 'e@x', score: 1 }],
    skipDuplicates: true,
    returnData: false,
  });
  assert.deepEqual(made, []);
  assert.equal(await db.account.count(), 5);

  await assert.rejects(db.account.createMany({ data: [{ email: 'f@x' }, { email: 'a@x' }] }), /nique/);
  assert.equal(await db.account.count(), 5);
  console.log('create_many=ok');
} finally {
  await db.disconnect();
}
