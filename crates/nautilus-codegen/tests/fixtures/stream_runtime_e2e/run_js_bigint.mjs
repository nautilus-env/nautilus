import assert from 'node:assert/strict';
import { Nautilus } from './jsclient/index.js';

const db = new Nautilus({ migrate: true });
const keys = [-(1n << 63n), 42, 9007199254740992n, 9007199254740993n, (1n << 63n) - 1n];
const payload = { '\0key': '\0' + '1', exact: keys[3], text: '9007199254740993', fraction: 1.5 };

await db.connect();
try {
  for (const id of keys) {
    const row = await db.ledger.create({ data: { id, label: String(id), samples: [-1, id], payload } });
    assert.equal(row.id, id);
    assert.deepEqual(row.samples, [-1, id]);
    assert.deepEqual(row.payload, payload);
  }
  const args = { orderBy: [{ id: 'asc' }] };
  const rows = await db.ledger.findMany(args);
  assert.deepEqual(rows.map(row => row.id), keys);
  const streamed = [];
  for await (const row of db.ledger.streamMany({ ...args, chunkSize: 1 })) streamed.push(row.id);
  assert.deepEqual(streamed, keys);

  const target = keys[3];
  const updated = await db.ledger.update({ where: { id: target }, data: { label: 'exact' } });
  assert.deepEqual(updated.map(row => row.id), [target]);
  assert.equal((await db.ledger.findUnique({ where: { id: target } })).label, 'exact');
  assert.equal((await db.ledger.findUnique({ where: { id: keys[2] } })).label, String(keys[2]));
  console.log('bigint_keys=ok');
} finally {
  await db.disconnect();
}
