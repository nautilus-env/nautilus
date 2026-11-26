import assert from 'node:assert/strict';
import { Interval, Nautilus } from './jsclient/index.js';

const db = new Nautilus();
await db.connect();
try {
  await db.$executeRawUnsafe(
    'CREATE TABLE "__TABLE__" (id INTEGER PRIMARY KEY, day DATE NOT NULL, clock TIME, '
      + 'at TIMESTAMPTZ NOT NULL, address INET NOT NULL, network CIDR, uptime INTERVAL NOT NULL, '
      + 'windows INTERVAL[] NOT NULL, seats SMALLINT NOT NULL, ratio REAL NOT NULL)',
  );
  try {
    const created = await db.host.create({
      data: {
        id: 1,
        day: '2026-01-02',
        clock: '03:04:05',
        at: new Date('2026-01-02T05:04:05+02:00'),
        address: '192.168.1.5/24',
        network: '10.0.0.0/8',
        uptime: new Interval(1, 2, 3n * 3_600_000_000n),
        windows: ['PT1H', new Interval(0, 1)],
        seats: 7,
        ratio: 0.1,
      },
    });
    for (const row of [created, await db.host.findUnique({ where: { id: 1 } })]) {
      assert.equal(row.day, '2026-01-02');
      assert.equal(row.clock, '03:04:05');
      assert.ok(row.at instanceof Date);
      assert.equal(row.at.toISOString(), '2026-01-02T03:04:05.000Z');
      assert.equal(row.address, '192.168.1.5/24');
      assert.equal(row.network, '10.0.0.0/8');
      assert.ok(row.uptime instanceof Interval, `uptime is ${row.uptime}`);
      assert.equal(row.uptime.toString(), 'P1M2DT3H');
      assert.deepEqual(row.windows.map(String), ['PT1H', 'P1D']);
      assert.equal(row.seats, 7);
      assert.equal(row.ratio, 0.1);
    }

    const projected = await db.host.findMany({ select: { uptime: true, day: true } });
    assert.ok(projected[0].uptime instanceof Interval);
    assert.equal(projected[0].day, '2026-01-02');

    const found = await db.host.findMany({
      where: {
        uptime: { gt: Interval.parse('PT2H') },
        address: { in: ['192.168.1.5/24'] },
        day: { gte: '2026-01-01' },
        ratio: 0.1,
      },
    });
    assert.deepEqual(found.map((row) => row.id), [1]);

    const updated = await db.host.update({
      where: { id: 1 },
      data: { seats: { increment: 1 }, uptime: 'P-1D' },
    });
    assert.equal(updated[0].seats, 8);
    assert.equal(updated[0].uptime.toString(), 'P-1D');
  } finally {
    await db.$executeRawUnsafe('DROP TABLE "__TABLE__"');
  }
  console.log('postgres_scalars=ok');
} finally {
  await db.disconnect();
}
