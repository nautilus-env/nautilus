import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const TRACE_ID = '4bf92f3577b34da6a3ce929d0e0e4736';
const PARENT_SPAN_ID = '00f067aa0ba902b7';
const DDL = 'CREATE TABLE accounts (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT NOT NULL UNIQUE, '
  + 'score INTEGER NOT NULL DEFAULT 7)';

// Stands in for @opentelemetry/api: its propagator writes the active span.
const api = join(dirname(fileURLToPath(import.meta.url)), 'node_modules', '@opentelemetry', 'api');
mkdirSync(api, { recursive: true });
writeFileSync(join(api, 'package.json'), JSON.stringify({ name: '@opentelemetry/api', main: 'index.js' }));
writeFileSync(join(api, 'index.js'), `module.exports = {
  context: { active: () => globalThis.activeSpan },
  propagation: { inject: (context, carrier) => { if (context) Object.assign(carrier, context); } },
};
`);

const received = [];
const collector = createServer((request, response) => {
  const chunks = [];
  request.on('data', (chunk) => chunks.push(chunk));
  request.on('end', () => {
    received.push([request.url, Buffer.concat(chunks)]);
    response.writeHead(200, { 'content-length': '0' });
    response.end();
  });
});
await new Promise((resolve) => collector.listen(0, '127.0.0.1', resolve));
for (const name of [
  'OTEL_SDK_DISABLED',
  'OTEL_TRACES_EXPORTER',
  'OTEL_EXPORTER_OTLP_PROTOCOL',
  'OTEL_EXPORTER_OTLP_TRACES_ENDPOINT',
]) {
  delete process.env[name];
}
process.env.OTEL_EXPORTER_OTLP_ENDPOINT = `http://127.0.0.1:${collector.address().port}`;

const { Nautilus } = await import('./jsclient/index.js');
const db = new Nautilus();
const events = [];
let off = db.$on('query', (event) => events.push(event));
await db.connect();
try {
  await db.$executeRawUnsafe(DDL);
  assert.deepEqual(events.map((e) => [e.operation, e.sql]), [['executeRaw', DDL]]);
  events.length = 0;

  await db.account.create({ data: { email: 'a@x' } });
  assert.equal(events.length, 1, 'reported before the call settled');
  const [created] = events;
  assert.equal(created.operation, 'Insert');
  assert.ok(created.sql.startsWith('INSERT INTO "accounts"'), created.sql);
  assert.deepEqual(created.params, ['a@x']);
  assert.equal(created.success, true);
  assert.equal(typeof created.requestId, 'number');
  assert.equal(created.transactionId, undefined);
  assert.ok(created.startedAt instanceof Date && !Number.isNaN(created.startedAt.getTime()));
  assert.ok(created.durationMs >= 0);
  events.length = 0;

  const seen = [];
  const offBroken = db.$on('query', () => {
    throw new Error('a listener that fails');
  });
  const offAsync = db.$on('query', async (event) => {
    seen.push(event.operation);
    throw new Error('an async listener that fails');
  });
  assert.equal(await db.account.count(), 1);
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(events.map((e) => e.operation), ['Count']);
  assert.deepEqual(seen, ['Count']);
  offBroken();
  offAsync();
  offAsync();
  events.length = 0;

  await assert.rejects(db.$queryRawUnsafe('SELECT * FROM missing'));
  assert.deepEqual(events.map((e) => [e.operation, e.success]), [['queryRaw', false]]);
  events.length = 0;

  await db.$transaction(async (tx) => {
    await tx.account.create({ data: { email: 'b@x' } });
  });
  assert.equal(events.length, 1);
  assert.equal(typeof events[0].transactionId, 'string');
  events.length = 0;

  off();
  await db.account.count();
  assert.deepEqual(events, []);
  off = db.$on('query', (event) => events.push(event));
  await db.account.findMany();
  assert.deepEqual(events.map((e) => e.operation), ['Query']);

  assert.throws(() => db.$on('info', () => {}), TypeError);

  globalThis.activeSpan = { traceparent: `00-${TRACE_ID}-${PARENT_SPAN_ID}-01` };
  await db.account.count();
  globalThis.activeSpan = undefined;
} finally {
  await db.disconnect();
}

const traceId = Buffer.from(TRACE_ID, 'hex');
const parent = Buffer.from(PARENT_SPAN_ID, 'hex');
assert.ok(
  received.some(([url, body]) => url === '/v1/traces' && body.includes(traceId) && body.includes(parent)),
  `no exported span continues the trace: ${received.map(([url, body]) => `${url} ${body.length}`)}`,
);
collector.close();
console.log('query_events=ok');
