import assert from 'node:assert/strict';
import { once } from 'node:events';
import { Nautilus, sql } from './jsclient/index.js';
import { HandshakeError, ProtocolError } from './jsclient/_internal/_errors.js';
import { rawRequest } from './jsclient/_internal/_raw.js';

async function startupChecks() {
  const db = new Nautilus({ connectTimeoutMs: 100, rpcTimeoutMs: null });
  await assert.rejects(db.connect(), (error) => error instanceof HandshakeError && /timed out/.test(error.message));
  assert.equal(db.engine.proc, null);

  const canceled = new Nautilus({ connectTimeoutMs: null });
  const rejected = assert.rejects(canceled.connect(), HandshakeError);
  while (!canceled.engine.proc) await new Promise(setImmediate);
  await canceled.disconnect();
  await rejected;
  await assert.rejects(canceled.$queryRaw(sql`SELECT 1`), ProtocolError);
}

async function restartChecks() {
  const db = new Nautilus({ rpcTimeoutMs: null, connectTimeoutMs: 5000 });
  const events = [];
  db.$on('query', (event) => events.push(event));
  await Promise.all([db.connect(), db.connect()]);
  try {
    const engine = db.engine.proc;
    const slow = sql`WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<1000000000) SELECT sum(x) FROM n`;
    const pending = db.$queryRaw(slow);
    const stream = db._streamRpc('query.queryRaw', rawRequest('$queryRaw', slow, [], false));
    const rejected = Promise.all([assert.rejects(pending, ProtocolError), assert.rejects(stream.next(), ProtocolError)]);
    while (db.pending.size === 0 || db.streams.size === 0) await new Promise(setImmediate);
    engine.kill('SIGKILL');
    await rejected;
    assert.equal(db.engine.proc, engine);
    const results = await Promise.all(Array.from({ length: 8 }, () => db.$queryRaw(sql`SELECT 42 AS value`)));
    assert.deepEqual(results, Array.from({ length: 8 }, () => [{ value: 42 }]));
    assert.notEqual(db.engine.proc, engine);
    assert.equal(events.length, 8);
  } finally {
    await db.disconnect();
  }
  await assert.rejects(db.$queryRaw(sql`SELECT 1`), ProtocolError);

  const noRestart = new Nautilus({ autoRestart: false });
  await noRestart.connect();
  try {
    const engine = noRestart.engine.proc;
    const exited = once(engine, 'exit');
    engine.kill('SIGKILL');
    await exited;
    await assert.rejects(noRestart.$queryRaw(sql`SELECT 1`), ProtocolError);
    assert.equal(noRestart.engine.proc, engine);
    await noRestart.connect();
    assert.deepEqual(await noRestart.$queryRaw(sql`SELECT 42 AS value`), [{ value: 42 }]);
  } finally {
    await noRestart.disconnect();
  }
}

if (process.env.NAUTILUS_TEST_STARTUP_TIMEOUT === '1') await startupChecks();
else await restartChecks();
console.log('engine_restart=ok');
