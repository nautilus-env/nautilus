import { createRequire } from 'module';

/** One statement the engine ran, as `$on('query', ...)` listeners get it. */
export interface QueryEvent {
  /** The statement as the database got it, placeholders included. */
  readonly sql: string;
  /**
   * The values bound to the placeholders, in order, in the JSON shape results
   * use: a `Decimal` as a string, bytes as base64, a date or an instant as
   * ISO 8601 text.
   */
  readonly params: unknown[];
  /** Milliseconds from sending the statement to having read its result. */
  readonly durationMs: number;
  /** When the statement started. */
  readonly startedAt: Date;
  /** Whether the statement succeeded. */
  readonly success: boolean;
  /** What the engine was doing: `Query`, `Count`, `Insert`, `queryRaw`, ... */
  readonly operation: string;
  /** Id of the client request that ran the statement. */
  readonly requestId: number | string | null;
  /** The transaction the statement ran in, if any. */
  readonly transactionId?: string;
}

/** A listener of `$on('query', ...)`: when it returns a promise, a rejection is logged. */
export type QueryListener = (event: QueryEvent) => unknown;

/** Read the `params` of an `engine.queryEvent` notification. */
export function queryEventFromWire(params: Record<string, unknown>): QueryEvent {
  const event: QueryEvent = {
    sql:        params['sql'] as string,
    params:     (params['params'] as unknown[] | undefined) ?? [],
    durationMs: params['durationMs'] as number,
    startedAt:  new Date(params['startedAt'] as string),
    success:    params['success'] === true,
    operation:  params['operation'] as string,
    requestId:  (params['requestId'] as number | string | null | undefined) ?? null,
  };
  const transactionId = params['transactionId'];
  return typeof transactionId === 'string' ? { ...event, transactionId } : event;
}

interface OpenTelemetryApi {
  context: { active(): unknown };
  propagation: { inject(context: unknown, carrier: Record<string, string>): void };
}

let openTelemetry: OpenTelemetryApi | null | undefined;

/**
 * The context of the active OpenTelemetry span, as the registered propagator
 * writes it (`traceparent`, `tracestate`, ...), or `undefined` without
 * `@opentelemetry/api` or an active span. The engine's spans for the request
 * then continue the caller's trace.
 *
 * The API keeps its state on `globalThis`, so the copy found here is the one
 * the application set up, whichever module format it loaded.
 */
export function traceContext(): Record<string, string> | undefined {
  if (openTelemetry === undefined) {
    try {
      openTelemetry = createRequire(import.meta.url)('@opentelemetry/api') as OpenTelemetryApi;
    } catch {
      openTelemetry = null;
    }
  }
  if (!openTelemetry) return undefined;
  const carrier: Record<string, string> = {};
  try {
    openTelemetry.propagation.inject(openTelemetry.context.active(), carrier);
  } catch {
    return undefined;
  }
  return Object.keys(carrier).length > 0 ? carrier : undefined;
}
