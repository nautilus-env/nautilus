import type { NautilusClient } from './_client.js';
import { Sql, executeRaw, queryRaw, rawRequest } from './_raw.js';

export enum IsolationLevel {
  ReadUncommitted = 'readUncommitted',
  ReadCommitted   = 'readCommitted',
  RepeatableRead  = 'repeatableRead',
  Serializable    = 'serializable',
}

export class TransactionClient {
  declare _delegates: Record<string, unknown>;
  /** @internal */
  declare private parent: NautilusClient;
  /** @internal */
  declare private transactionId: string;

  constructor(parent: NautilusClient, transactionId: string) {
    this._delegates = {};
    this.parent = parent;
    this.transactionId = transactionId;
    for (const [name, delegate] of Object.entries(parent._delegates)) {
      const proto  = Object.getPrototypeOf(delegate);
      const clone  = Object.create(proto);
      Object.assign(clone, delegate);
      clone['client'] = this;
      (this as unknown as Record<string, unknown>)[name] = clone;
      this._delegates[name] = clone;
    }
  }

  async _rpc(method: string, params: Record<string, unknown>): Promise<unknown> {
    return this.parent._rpc(method, { ...params, transactionId: this.transactionId });
  }

  _streamRpc(method: string, params: Record<string, unknown>): AsyncIterable<unknown> {
    return this.parent._streamRpc(method, { ...params, transactionId: this.transactionId });
  }

  /** `NautilusClient.$queryRaw` inside this transaction. */
  async $queryRaw<T = Record<string, unknown>>(query: TemplateStringsArray | Sql, ...values: unknown[]): Promise<T[]> {
    return queryRaw<T>(this, rawRequest('$queryRaw', query, values, false));
  }

  /** `NautilusClient.$executeRaw` inside this transaction. */
  async $executeRaw(query: TemplateStringsArray | Sql, ...values: unknown[]): Promise<number> {
    return executeRaw(this, rawRequest('$executeRaw', query, values, false));
  }

  /** `NautilusClient.$queryRawUnsafe` inside this transaction. */
  async $queryRawUnsafe<T = Record<string, unknown>>(query: string, ...values: unknown[]): Promise<T[]> {
    return queryRaw<T>(this, rawRequest('$queryRawUnsafe', query, values, true));
  }

  /** `NautilusClient.$executeRawUnsafe` inside this transaction. */
  async $executeRawUnsafe(query: string, ...values: unknown[]): Promise<number> {
    return executeRaw(this, rawRequest('$executeRawUnsafe', query, values, true));
  }
}
