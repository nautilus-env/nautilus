import type { EnginePoolOptions } from './_engine.js';
import type { JsonRpcRequest, JsonRpcResponse } from './_protocol.js';
import * as readline from 'readline';
import { PROTOCOL_VERSION, keyedRows } from './_protocol.js';
import { EngineProcess } from './_engine.js';
import { IsolationLevel, TransactionClient } from './_transaction.js';
import { errorFromCode, HandshakeError, ProtocolError } from './_errors.js';
import { Sql, executeRaw, queryRaw, rawRequest } from './_raw.js';
import type { QueryListener } from './_observability.js';
import { queryEventFromWire, traceContext } from './_observability.js';

export interface TransactionBatchOperation {
  method: string;
  params: Record<string, unknown>;
}

export interface PlanCacheSectionMetrics {
  entries:   number;
  hits:      number;
  misses:    number;
  evictions: number;
}

export interface EngineMetrics {
  uptimeSeconds: number;
  planCache: {
    capacity:   number;
    findUnique: PlanCacheSectionMetrics;
    findMany:   PlanCacheSectionMetrics;
  };
  pool: { size: number; idle: number };
  activeTransactions: number;
  methods: Array<{
    method:   string;
    calls:    number;
    errors:   number;
    totalMs:  number;
    maxMs:    number;
  }>;
}

export interface NautilusClientOptions {
  migrate?: boolean;
  pool?: EnginePoolOptions;
  /** Milliseconds to wait for each engine response (default 30000); `null` waits indefinitely. A timed-out request is cancelled. */
  rpcTimeoutMs?: number | null;
}

interface PendingRequest {
  resolve: (value: unknown) => void;
  reject:  (error: Error)   => void;
}

type StreamQueueItem = unknown | Error | typeof STREAM_END;

interface StreamWaiter {
  resolve: (value: StreamQueueItem) => void;
  timer: ReturnType<typeof setTimeout> | undefined;
}

interface PendingStreamRequest {
  items: StreamQueueItem[];
  waiters: StreamWaiter[];
  closed: boolean;
}

const RPC_TIMEOUT_MS = 30000;
const STREAM_END = Symbol('nautilus.stream.end');

/**
 * Write a `Buffer` (any `Uint8Array`) as base64, the spelling of a `Bytes` value.
 *
 * `JSON.stringify` hands a replacer what `toJSON` returned, which for a `Buffer`
 * is `{ type: 'Buffer', data: [...] }`, so the value is read from its holder.
 */
function jsonReplacer(this: unknown, key: string, value: unknown): unknown {
  const original = (this as Record<string, unknown>)[key];
  if (original instanceof Uint8Array) {
    return Buffer.from(original.buffer, original.byteOffset, original.byteLength).toString('base64');
  }
  return value;
}

export class NautilusClient {
  declare protected readonly engine: EngineProcess;
  /** @internal */
  declare private nextId: number;
  /** @internal */
  declare private pending: Map<number, PendingRequest>;
  /** @internal */
  declare private partialData: Map<number, unknown[]>;
  /** @internal */
  declare private streams: Map<number, PendingStreamRequest>;
  /** @internal */
  declare private rl: readline.Interface | null;
  declare _delegates: Record<string, unknown>;
  /** @internal */
  declare private schemaPath: string;
  /** @internal */
  declare private rpcTimeoutMs: number | null;
  /** @internal */
  declare private queryListeners: QueryListener[];

  constructor(schemaPath: string, options?: NautilusClientOptions) {
    this.schemaPath = schemaPath;
    this.rpcTimeoutMs = options?.rpcTimeoutMs === undefined ? RPC_TIMEOUT_MS : options.rpcTimeoutMs;
    this.engine = new EngineProcess(
      undefined,
      options?.migrate ?? false,
      options?.pool,
    );
    this.nextId = 0;
    this.pending = new Map();
    this.partialData = new Map();
    this.streams = new Map();
    this.rl = null;
    this._delegates = {};
    this.queryListeners = [];
  }

  async connect(): Promise<void> {
    if (this.engine.isRunning()) return;

    this.engine.spawn(this.schemaPath);
    this._startReading();
    await this._handshake();
    if (this.queryListeners.length > 0) {
      await this._rpc('engine.queryEvents', { protocolVersion: PROTOCOL_VERSION, enabled: true });
    }

    process.once('exit', () => { this.engine.terminate().catch(() => {}); });
  }

  async disconnect(): Promise<void> {
    this.rl?.close();
    this.rl = null;

    await this.engine.terminate();

    const err = new ProtocolError('Client disconnected');
    for (const { reject } of this.pending.values()) reject(err);
    this.pending.clear();
    this.partialData.clear();
    this._failStreams(err);
  }

  async _rpc(method: string, params: Record<string, unknown>): Promise<unknown> {
    if (!this.engine.isRunning()) {
      throw new ProtocolError('Engine is not running. Call connect() first.');
    }

    const id = ++this.nextId;

    return new Promise((resolve, reject) => {
      const timeoutMs = this.rpcTimeoutMs;
      const timer = timeoutMs == null ? undefined : setTimeout(() => {
        if (!this.pending.delete(id)) return;
        this.partialData.delete(id);
        void this._cancelRequest(id);
        reject(new ProtocolError(`Request ${id} timed out after ${timeoutMs}ms`));
      }, timeoutMs);

      this.pending.set(id, {
        resolve: (value) => { clearTimeout(timer); resolve(value); },
        reject: (error) => { clearTimeout(timer); reject(error); },
      });

      this._writeRequest({ jsonrpc: '2.0', id, method, params, traceContext: traceContext() }).catch((err) => {
        this.pending.delete(id);
        reject(err);
      });
    });
  }

  _streamRpc(method: string, params: Record<string, unknown>, timeoutMs?: number | null): AsyncIterable<unknown>;
  async *_streamRpc(
    method: string,
    params: Record<string, unknown>,
    timeoutMs: number | null = this.rpcTimeoutMs,
  ): AsyncGenerator<unknown, void, unknown> {
    if (!this.engine.isRunning()) {
      throw new ProtocolError('Engine is not running. Call connect() first.');
    }

    const id = ++this.nextId;
    this.streams.set(id, { items: [], waiters: [], closed: false });
    let completed = false;

    try {
      await this._writeRequest({ jsonrpc: '2.0', id, method, params, traceContext: traceContext() });

      while (true) {
        const item = await this._readStreamItem(id, timeoutMs);
        if (item === STREAM_END) {
          completed = true;
          break;
        }
        if (item instanceof Error) throw item;
        yield item;
      }
    } finally {
      this._clearStream(id);
      this.partialData.delete(id);
      if (!completed) {
        await this._cancelRequest(id);
      }
    }
  }

  /** @internal */
  private async _writeRequest(request: JsonRpcRequest): Promise<void> {
    const stdin = this.engine.stdin;
    if (!stdin) {
      throw new ProtocolError('Engine is not running. Call connect() first.');
    }

    const payload = JSON.stringify(request, jsonReplacer) + '\n';

    await new Promise<void>((resolve, reject) => {
      stdin.write(payload, (err) => {
        if (err) {
          reject(new ProtocolError(`Write failed: ${err.message}`));
        } else {
          resolve();
        }
      });
    });
  }

  /** @internal */
  private async _cancelRequest(requestId: number): Promise<void> {
    try {
      await this._writeRequest({
        jsonrpc: '2.0',
        method: 'request.cancel',
        params: {
          protocolVersion: PROTOCOL_VERSION,
          requestId,
        },
      });
    } catch {
      // Best effort: the engine may already be gone.
    }
  }

  /** @internal */
  private _pushStreamItem(id: number, item: StreamQueueItem): void {
    const stream = this.streams.get(id);
    if (!stream) return;

    const waiter = stream.waiters.shift();
    if (waiter) {
      clearTimeout(waiter.timer);
      waiter.resolve(item);
      return;
    }

    stream.items.push(item);
  }

  /** @internal */
  private _finishStream(id: number, item: StreamQueueItem): void {
    const stream = this.streams.get(id);
    if (!stream || stream.closed) return;

    this._pushStreamItem(id, item);
    this._closeStream(id);
  }

  /** @internal */
  private _closeStream(id: number): void {
    const stream = this.streams.get(id);
    if (!stream || stream.closed) return;

    stream.closed = true;
    this._pushStreamItem(id, STREAM_END);
  }

  /** @internal */
  private _failStreams(error: Error): void {
    for (const [id, stream] of this.streams.entries()) {
      if (stream.closed) continue;
      stream.closed = true;
      this._pushStreamItem(id, error);
      this._pushStreamItem(id, STREAM_END);
    }
  }

  /** @internal */
  private _clearStream(id: number): void {
    const stream = this.streams.get(id);
    if (!stream) return;

    for (const waiter of stream.waiters) {
      clearTimeout(waiter.timer);
    }

    this.streams.delete(id);
  }

  /** @internal */
  private _readStreamItem(id: number, timeoutMs: number | null): Promise<StreamQueueItem> {
    const stream = this.streams.get(id);
    if (!stream) {
      return Promise.resolve(STREAM_END);
    }
    if (stream.items.length > 0) {
      return Promise.resolve(stream.items.shift());
    }

    return new Promise((resolve, reject) => {
      const activeStream = this.streams.get(id);
      if (!activeStream) {
        resolve(STREAM_END);
        return;
      }

      const waiter: StreamWaiter = {
        resolve,
        timer: timeoutMs == null ? undefined : setTimeout(() => {
          const index = activeStream.waiters.indexOf(waiter);
          if (index >= 0) {
            activeStream.waiters.splice(index, 1);
          }
          reject(new ProtocolError(`Request ${id} timed out`));
        }, timeoutMs),
      };

      activeStream.waiters.push(waiter);
    });
  }

  /** @internal */
  private _startReading(): void {
    const stdout = this.engine.stdout;
    this.rl = readline.createInterface({ input: stdout!, crlfDelay: Infinity });

    this.rl.on('line', (line) => {
      const trimmed = line.trim();
      if (!trimmed) return;

      let response;
      try {
        response = JSON.parse(trimmed);
      } catch {
        console.error(`[nautilus-js] Failed to parse a ${trimmed.length}-character engine response`);
        return;
      }

      if (typeof response.method === 'string') {
        this._onNotification(response);
        return;
      }

      const id = response.id;
      if (id == null) return;
      if (response.error == null) response.result = keyedRows(response.result);

      const stream = this.streams.get(id);
      if (stream) {
        if (response.error) {
          this._finishStream(
            id,
            errorFromCode(
              response.error.code,
              response.error.message,
              response.error.data,
            ),
          );
        } else {
          this._pushStreamItem(id, response.result);
          if (response.partial !== true) {
            this._closeStream(id);
          }
        }
        return;
      }

      const pending = this.pending.get(id);
      if (!pending) return;

      if (response.partial === true) {
        const chunkData = (response.result?.['data']) ?? [];
        if (!this.partialData.has(id)) this.partialData.set(id, []);
        this.partialData.get(id)!.push(...chunkData);
      } else {
        this.pending.delete(id);

        if (response.error) {
          this.partialData.delete(id);
          pending.reject(errorFromCode(
            response.error.code,
            response.error.message,
            response.error.data,
          ));
        } else {
          let result = response.result;

          if (this.partialData.has(id)) {
            const accumulated = this.partialData.get(id)!;
            this.partialData.delete(id);
            if (result && Array.isArray(result['data'])) {
              result = { ...result, data: [...accumulated, ...result['data']] };
            } else {
              result = { ...(result ?? {}), data: accumulated };
            }
          }

          pending.resolve(result);
        }
      }
    });

    this.rl.on('close', () => {
      const stderr = this.engine.getStderrOutput().trim();
      const msg    = stderr
        ? `Engine process exited unexpectedly.\nDetails: ${stderr}`
        : 'Engine process exited unexpectedly (no output on stderr).';
      const err = new ProtocolError(msg);
      for (const { reject } of this.pending.values()) reject(err);
      this.pending.clear();
      this.partialData.clear();
      this._failStreams(err);
    });
  }

  /**
   * Call `listener` with each statement the engine runs, as a `QueryEvent`;
   * returns the function that removes it.
   *
   * The engine reports its statements while a listener is registered: the
   * first one turns the reports on, removing the last one turns them off, so
   * without listeners they cost nothing. A statement is reported before the
   * reply of the call that ran it, so a listener has seen it by the time the
   * call's promise settles. A listener that throws, or returns a promise that
   * rejects, is logged and the others still run.
   */
  $on(event: 'query', listener: QueryListener): () => void {
    if (event !== 'query') {
      throw new TypeError(`Unknown client event ${JSON.stringify(event)}: only 'query' is emitted`);
    }
    this.queryListeners.push(listener);
    if (this.queryListeners.length === 1) this._sendQueryEvents(true);

    let registered = true;
    return () => {
      if (!registered) return;
      registered = false;
      const index = this.queryListeners.indexOf(listener);
      if (index >= 0) this.queryListeners.splice(index, 1);
      if (this.queryListeners.length === 0) this._sendQueryEvents(false);
    };
  }

  /**
   * Write the switch of the query events now, without waiting for a reply:
   * the engine applies it before it reads the next line, so a call made after
   * this one runs under the new setting. Before `connect()` there is nothing
   * to write: connecting turns the events on when a listener is registered.
   *
   * @internal
   */
  private _sendQueryEvents(enabled: boolean): void {
    if (!this.engine.isRunning()) return;
    this._writeRequest({
      jsonrpc: '2.0',
      method: 'engine.queryEvents',
      params: { protocolVersion: PROTOCOL_VERSION, enabled },
    }).catch(() => { /* the engine is gone; connecting again resends it */ });
  }

  /** @internal */
  private _onNotification(message: { method: string; params?: Record<string, unknown> }): void {
    if (message.method !== 'engine.queryEvent' || this.queryListeners.length === 0) return;
    const event = queryEventFromWire(message.params ?? {});
    for (const listener of [...this.queryListeners]) {
      try {
        const outcome = listener(event);
        if (outcome instanceof Promise) {
          outcome.catch((error: unknown) => console.error('[nautilus-js] A query listener failed:', error));
        }
      } catch (error) {
        console.error('[nautilus-js] A query listener failed:', error);
      }
    }
  }

  /** @internal */
  private async _handshake(): Promise<void> {
    let response;
    try {
      response = await this._rpc('engine.handshake', {
        protocolVersion: PROTOCOL_VERSION,
        clientName:      'nautilus-js',
        clientVersion:   '0.1.0',
      });
    } catch (e) {
      await this.disconnect();
      throw new HandshakeError(`Handshake failed: ${e}`);
    }

    const v = (response as Record<string, unknown> | undefined)?.['protocolVersion'];
    if (v !== PROTOCOL_VERSION) {
      await this.disconnect();
      throw new HandshakeError(
        `Protocol version mismatch: engine uses ${v}, client expects ${PROTOCOL_VERSION}`,
      );
    }
  }

  protected async _startTransaction(timeoutMs = 5000, isolationLevel?: IsolationLevel): Promise<string> {
    const params: Record<string, unknown> = { protocolVersion: PROTOCOL_VERSION, timeoutMs };
    if (isolationLevel != null) params['isolationLevel'] = isolationLevel;
    const result = await this._rpc('transaction.start', params);
    return (result as { id: string })['id'];
  }

  protected async _commitTransaction(txId: string): Promise<void> {
    await this._rpc('transaction.commit', { protocolVersion: PROTOCOL_VERSION, id: txId });
  }

  protected async _rollbackTransaction(txId: string): Promise<void> {
    try {
      await this._rpc('transaction.rollback', { protocolVersion: PROTOCOL_VERSION, id: txId });
    } catch { /* best-effort */ }
  }

  protected async _runTransactionBatch(
    operations: TransactionBatchOperation[],
    options?: { timeout?: number; isolationLevel?: IsolationLevel },
  ): Promise<unknown[]> {
    const params: Record<string, unknown> = {
      protocolVersion: PROTOCOL_VERSION,
      operations,
      timeoutMs: options?.timeout ?? 5000,
    };
    if (options?.isolationLevel != null) params['isolationLevel'] = options.isolationLevel;

    const result = await this._rpc('transaction.batch', params) as Record<string, unknown> | undefined;
    return Array.isArray(result?.['results']) ? result['results'].map(keyedRows) : [];
  }

  async $metrics(options: { reset?: boolean } | undefined = undefined): Promise<EngineMetrics> {
    const params: Record<string, unknown> = { protocolVersion: PROTOCOL_VERSION };
    if (options?.reset != null) params['reset'] = options.reset;
    return await this._rpc('engine.metrics', params) as EngineMetrics;
  }

  /**
   * Run raw SQL written as a template literal and return the rows it selects,
   * as objects keyed by column:
   * `` db.$queryRaw`SELECT * FROM users WHERE email = ${email}` ``.
   *
   * Each `${value}` is bound as a parameter, never written into the text, and
   * the engine puts in its database's placeholders, so the statement runs
   * unchanged on every provider. A `Date`, `bigint`, `Uint8Array` or
   * `Interval` is bound as its own type; a `Sql` value is spliced in.
   */
  async $queryRaw<T = Record<string, unknown>>(query: TemplateStringsArray | Sql, ...values: unknown[]): Promise<T[]> {
    return queryRaw<T>(this, rawRequest('$queryRaw', query, values, false));
  }

  /**
   * Run raw SQL written as a template literal, as `$queryRaw` does, and return
   * how many rows it affected. An `UPDATE` counts the rows it matched, also on
   * MySQL; SQLite answers a statement other than `INSERT`, `UPDATE` and
   * `DELETE` with the count of the connection's last write.
   */
  async $executeRaw(query: TemplateStringsArray | Sql, ...values: unknown[]): Promise<number> {
    return executeRaw(this, rawRequest('$executeRaw', query, values, false));
  }

  /**
   * Run raw SQL written as a string and return the rows it selects. The string
   * carries the database's own placeholders (`$1`, `$2`, … on PostgreSQL, `?`
   * on MySQL and SQLite), bound to `values` in order. Never build it from user
   * input: only `values` are parameters.
   */
  async $queryRawUnsafe<T = Record<string, unknown>>(query: string, ...values: unknown[]): Promise<T[]> {
    return queryRaw<T>(this, rawRequest('$queryRawUnsafe', query, values, true));
  }

  /** Run raw SQL written as a string, as `$queryRawUnsafe` does, and return how many rows it affected. */
  async $executeRawUnsafe(query: string, ...values: unknown[]): Promise<number> {
    return executeRaw(this, rawRequest('$executeRawUnsafe', query, values, true));
  }

  protected async _runTransactionCallback<T>(
    fn: (tx: TransactionClient) => Promise<T>,
    options?: { timeout?: number; isolationLevel?: IsolationLevel },
  ): Promise<T> {
    const txId = await this._startTransaction(
      options?.timeout ?? 5000,
      options?.isolationLevel,
    );
    const tx = new TransactionClient(this, txId);
    try {
      const result = await fn(tx);
      await this._commitTransaction(txId);
      return result;
    } catch (e) {
      await this._rollbackTransaction(txId);
      throw e;
    }
  }
}
