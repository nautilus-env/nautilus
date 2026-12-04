import assert from 'node:assert/strict';
import { Nautilus } from './jsclient/index.js';

const db = new Nautilus();
await db.connect();
try {
  await db.$executeRawUnsafe(
    'CREATE TABLE "__TABLE__" (id INTEGER PRIMARY KEY, ratio DOUBLE PRECISION, '
      + 'ratios DOUBLE PRECISION[] NOT NULL, weight REAL, amount NUMERIC, at TIMESTAMP, '
      + 'seen TIMESTAMPTZ, day DATE)',
  );
  try {
    await db.$executeRawUnsafe(
      'INSERT INTO "__TABLE__" (id, ratio, ratios, weight, amount, at, seen, day) VALUES '
        + "(1, 'NaN', '{NaN,Infinity,-Infinity,1.5}', '-Infinity', 'NaN', NULL, NULL, 'infinity'), "
        + "(2, NULL, '{}', NULL, NULL, NULL, NULL, NULL), "
        + "(3, NULL, '{}', NULL, '-Infinity', '10000-01-01 00:00:00', '0044-03-15 12:00:00+00 BC', '10000-01-01'), "
        + "(4, NULL, '{}', NULL, NULL, 'infinity', NULL, NULL), "
        + "(5, NULL, '{}', NULL, NULL, NULL, '-infinity', NULL)",
    );
    const first = await db.reading.findUnique({ where: { id: 1 } });
    assert.ok(Number.isNaN(first.ratio), `ratio ${first.ratio}`);
    assert.equal(first.weight, -Infinity);
    assert.deepEqual(first.ratios, [NaN, Infinity, -Infinity, 1.5]);
    assert.equal(first.amount, 'NaN');
    assert.equal(first.day, 'infinity');

    const second = await db.reading.findUnique({ where: { id: 2 } });
    assert.equal(second.ratio, null);
    assert.equal(second.weight, null);

    const third = await db.reading.findUnique({ where: { id: 3 } });
    assert.equal(third.amount, '-Infinity');
    assert.equal(third.at.toISOString(), '+010000-01-01T00:00:00.000Z');
    assert.equal(third.seen.toISOString(), '-000043-03-15T12:00:00.000Z');
    assert.equal(third.day, '+10000-01-01');

    const projected = await db.reading.findMany({
      where: { id: { in: [1, 2] } },
      select: { ratio: true },
      orderBy: { id: 'asc' },
    });
    assert.ok(Number.isNaN(projected[0].ratio));
    assert.equal(projected[1].ratio, null);

    await assert.rejects(db.reading.findUnique({ where: { id: 4 } }), (error) => {
      assert.ok(error instanceof RangeError);
      assert.match(error.message, /^Reading\.at: "infinity"/);
      return true;
    });
    await assert.rejects(db.reading.findUnique({ where: { id: 5 } }), /^RangeError: Reading\.seen: "-infinity"/);
  } finally {
    await db.$executeRawUnsafe('DROP TABLE "__TABLE__"');
  }
  console.log('postgres_special_values=ok');
} finally {
  await db.disconnect();
}
