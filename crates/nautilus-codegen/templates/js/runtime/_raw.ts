import { PROTOCOL_VERSION } from './_protocol.js';
import { Interval } from './_interval.js';

/** The type the engine binds a raw parameter as; `null` binds it by its JSON shape. */
type RawParamType = 'BigInt' | 'Bytes' | 'DateTimeTz' | 'Interval';

/**
 * A statement in pieces: `strings` around each of `values`, one string more
 * than there are values. A value that is itself a `Sql` is spliced in, so
 * statements compose; any other value is bound as a parameter, never written
 * into the text.
 */
export class Sql {
  declare readonly strings: readonly string[];
  declare readonly values: readonly unknown[];

  constructor(strings: readonly string[], values: readonly unknown[]) {
    if (strings.length !== values.length + 1) {
      throw new TypeError(
        `a statement of ${values.length} values has ${values.length + 1} strings around them, not ${strings.length}`,
      );
    }
    const pieces = [strings[0]!];
    const params: unknown[] = [];
    values.forEach((value, index) => {
      const after = strings[index + 1]!;
      if (value instanceof Sql) {
        pieces[pieces.length - 1] += value.strings[0]!;
        pieces.push(...value.strings.slice(1));
        params.push(...value.values);
        pieces[pieces.length - 1] += after;
      } else {
        params.push(value);
        pieces.push(after);
      }
    });
    this.strings = Object.freeze(pieces);
    this.values = Object.freeze(params);
    Object.freeze(this);
  }
}

/** Tag a template literal as a statement: `` sql`WHERE id = ${id}` ``. */
export function sql(strings: readonly string[], ...values: unknown[]): Sql {
  return new Sql(strings, values);
}

/** The values as parameters separated by `separator`, as in `IN (${join(ids)})`; `Sql` values join as statements. */
export function join(values: readonly unknown[], separator = ', '): Sql {
  if (values.length === 0) {
    throw new TypeError('join() takes at least one value: `IN ()` is not valid SQL');
  }
  return new Sql(['', ...values.slice(1).map(() => separator), ''], values);
}

/** `text` written into the statement as it is, such as a table name. Never pass it a value that comes from a user. */
export function raw(text: string): Sql {
  return new Sql([text], []);
}

function param(value: unknown): [unknown, RawParamType | null] {
  if (value === undefined || value === null) return [null, null];
  if (typeof value === 'bigint') return [value.toString(), 'BigInt'];
  if (value instanceof Date) {
    if (Number.isNaN(value.getTime())) throw new TypeError('an Invalid Date cannot be bound as a parameter');
    return [value.toISOString(), 'DateTimeTz'];
  }
  if (value instanceof Uint8Array) {
    return [Buffer.from(value.buffer, value.byteOffset, value.byteLength).toString('base64'), 'Bytes'];
  }
  if (value instanceof Interval) return [value.toJSON(), 'Interval'];
  if (Array.isArray(value)) {
    const items = value.map(param);
    const types = new Set(items.map(([, type]) => type).filter((type) => type !== null));
    if (types.size > 1) {
      throw new TypeError(`a list parameter holds values of more than one type (${[...types].sort().join(', ')})`);
    }
    return [items.map(([wire]) => wire), types.size ? [...types][0]! : null];
  }
  return [value, null];
}

function isTemplate(query: unknown): query is TemplateStringsArray {
  return Array.isArray(query) && Array.isArray((query as unknown as { raw?: unknown }).raw);
}

/**
 * The parameters of `query.queryRaw` and `query.executeRaw`: a template
 * literal or a `Sql` goes in pieces, which the engine joins with its own
 * placeholders; a string carries the database's placeholders itself.
 */
export function rawRequest(
  method: string,
  query: unknown,
  values: readonly unknown[],
  unsafe: boolean,
): Record<string, unknown> {
  let sqlText: string | readonly string[];
  let params: readonly unknown[];
  if (unsafe) {
    if (typeof query !== 'string') throw new TypeError(`${method} takes the statement as a string`);
    sqlText = query;
    params = values;
  } else if (query instanceof Sql || isTemplate(query)) {
    const statement = query instanceof Sql ? query : new Sql(query, values);
    if (query instanceof Sql && values.length) {
      throw new TypeError(`the values of a Sql are inside it: pass ${method} no other parameters`);
    }
    sqlText = statement.strings;
    params = statement.values;
  } else {
    throw new TypeError(
      `${method} takes a template literal or a Sql; a statement built as a string goes to ${method}Unsafe`,
    );
  }
  const encoded = params.map(param);
  const request: Record<string, unknown> = {
    protocolVersion: PROTOCOL_VERSION,
    sql: sqlText,
    params: encoded.map(([wire]) => wire),
  };
  if (encoded.some(([, type]) => type !== null)) request['paramTypes'] = encoded.map(([, type]) => type);
  return request;
}

/** What a client sends raw statements through. */
export interface RawCaller {
  _rpc(method: string, params: Record<string, unknown>): Promise<unknown>;
}

/** Run a raw statement and return its rows, as objects keyed by column. */
export async function queryRaw<T>(caller: RawCaller, request: Record<string, unknown>): Promise<T[]> {
  const result = await caller._rpc('query.queryRaw', request) as Record<string, unknown> | undefined;
  return (result?.['data'] ?? []) as T[];
}

/** Run a raw statement and return how many rows it affected. */
export async function executeRaw(caller: RawCaller, request: Record<string, unknown>): Promise<number> {
  const result = await caller._rpc('query.executeRaw', request) as Record<string, unknown> | undefined;
  return Number(result?.['count'] ?? 0);
}
