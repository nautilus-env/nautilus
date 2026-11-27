import { Nautilus } from './jsclient/index.js';
import type { QueryEvent, QueryListener } from './jsclient/index.js';

const db = new Nautilus();

const log: QueryListener = (event: QueryEvent) => {
  const took: number = event.durationMs;
  const text: string = event.sql;
  const values: unknown[] = event.params;
  const started: Date = event.startedAt;
  const failed: boolean = !event.success;
  const request: number | string | null = event.requestId;
  const transaction: string | undefined = event.transactionId;
  return [took, text, values, started, failed, request, transaction];
};
const off: () => void = db.$on('query', log);
db.$on('query', async (event) => {
  const operation: string = event.operation;
  return operation;
});
off();

// @ts-expect-error the client emits only query events
db.$on('info', log);
// @ts-expect-error a listener takes a QueryEvent
db.$on('query', (event: string) => event);
// @ts-expect-error the fields of an event are read-only
db.$on('query', (event) => { event.sql = ''; });

export { log };
