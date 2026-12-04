import assert from 'node:assert/strict';
import { Nautilus, join, raw, sql } from './jsclient/index.js';

const PROVIDER = '__PROVIDER__';
const TABLE = '__TABLE__';
const LAUNCH = '0190c5a4-7b1e-7c3a-9d4e-1f2a3b4c5d6e';
const LANDING = '0190c5a4-7b1e-7c3a-9d4e-1f2a3b4c5d6f';
const DDL = {
  sqlite: `CREATE TABLE "${TABLE}" (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, `
    + 'at DATETIME NOT NULL, day DATE NOT NULL, amount DECIMAL(10, 2) NOT NULL, '
    + 'payload BLOB NOT NULL, ref TEXT NOT NULL, big BIGINT NOT NULL)',
  postgresql: `CREATE TABLE "${TABLE}" (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, `
    + 'at TIMESTAMP(3) NOT NULL, day DATE NOT NULL, amount DECIMAL(10, 2) NOT NULL, '
    + 'payload BYTEA NOT NULL, ref UUID NOT NULL, big BIGINT NOT NULL)',
};
const table = raw(`"${TABLE}"`);
const placeholder = (n) => (PROVIDER === 'postgresql' ? `$${n}` : '?');
const uuid = (value) => (PROVIDER === 'postgresql' ? sql`CAST(${value} AS uuid)` : value);

const db = new Nautilus();
await db.connect();
try {
  await db.$executeRawUnsafe(DDL[PROVIDER]);
  try {
    for (const [id, name, ref] of [[1, 'launch', LAUNCH], [2, 'landing', LANDING]]) {
      await db.event.create({
        data: {
          id, name, ref,
          at: new Date('2026-01-02T03:04:05Z'),
          day: '2026-01-02',
          amount: '12.50',
          payload: Buffer.from('hi'),
          big: 7,
        },
      });
    }

    // Each value is bound as a parameter, a Date, Buffer or bigint as its own type.
    assert.deepEqual(
      await db.$queryRaw`SELECT id, name FROM ${table} WHERE at = ${new Date('2026-01-02T03:04:05Z')}
        AND payload = ${Buffer.from('hi')} AND ref = ${uuid(LAUNCH)} AND big = ${7n} AND name = ${'launch'}`,
      [{ id: 1, name: 'launch' }],
    );
    assert.deepEqual(
      await db.$queryRaw`SELECT id FROM ${table} WHERE ref IN (${join([LAUNCH, LANDING].map(uuid))}) ORDER BY id`,
      [{ id: 1 }, { id: 2 }],
    );
    const landing = sql`name = ${'landing'}`;
    assert.deepEqual(await db.$queryRaw`SELECT id FROM ${table} WHERE ${landing}`, [{ id: 2 }]);
    assert.deepEqual(await db.$queryRaw(sql`SELECT id FROM ${table} WHERE ${landing}`), [{ id: 2 }]);

    assert.equal(
      await db.$executeRaw`UPDATE ${table} SET at = ${new Date('2027-05-06T07:08:09Z')}, big = ${-42n}
        WHERE ref = ${uuid(LANDING)}`,
      1,
    );
    const updated = await db.event.findUnique({ where: { id: 2 } });
    assert.equal(updated.at.toISOString(), '2027-05-06T07:08:09.000Z');
    assert.equal(updated.big, -42);
    assert.equal(await db.$executeRaw`UPDATE ${table} SET name = name`, 2);

    // A statement written as a string carries the database's placeholders.
    assert.deepEqual(
      await db.$queryRawUnsafe(
        `SELECT id FROM "${TABLE}" WHERE name = ${placeholder(1)} AND big = ${placeholder(2)}`,
        'launch',
        7,
      ),
      [{ id: 1 }],
    );
    assert.equal(
      await db.$executeRawUnsafe(`UPDATE "${TABLE}" SET name = name WHERE id > ${placeholder(1)}`, 1),
      1,
    );

    await assert.rejects(
      db.$transaction(async (tx) => {
        assert.equal(await tx.$executeRaw`UPDATE ${table} SET name = ${'renamed'} WHERE id = ${1}`, 1);
        assert.deepEqual(await tx.$queryRaw`SELECT id FROM ${table} WHERE name = ${'renamed'}`, [{ id: 1 }]);
        assert.deepEqual(
          await tx.$queryRawUnsafe(`SELECT id FROM "${TABLE}" WHERE name = ${placeholder(1)}`, 'renamed'),
          [{ id: 1 }],
        );
        throw new Error('rollback probe');
      }),
      /rollback probe/,
    );
    assert.deepEqual(await db.$queryRaw`SELECT name FROM ${table} WHERE id = ${1}`, [{ name: 'launch' }]);

    await assert.rejects(db.$queryRaw(`SELECT ${1}`), /goes to \$queryRawUnsafe/);
    await assert.rejects(db.$executeRaw(sql`SELECT ${1}`, 2), /no other parameters/);
    await assert.rejects(db.$queryRawUnsafe(sql`SELECT 1`), /takes the statement as a string/);
    await assert.rejects(db.$queryRaw`SELECT ${[new Date(), 5n]}`, /more than one type/);
    assert.throws(() => join([]), /at least one value/);
    await assert.rejects(db.$executeRaw`UPDATE ${table} SET name = ${'same'}`, /nique/);
  } finally {
    if (PROVIDER !== 'sqlite') await db.$executeRawUnsafe(`DROP TABLE "${TABLE}"`);
  }
  console.log('raw_sql=ok');
} finally {
  await db.disconnect();
}
