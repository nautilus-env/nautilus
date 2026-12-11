export interface JsonRpcRequest {
  jsonrpc: '2.0';
  id?: number;
  method: string;
  params?: Record<string, unknown>;
  /** The caller's trace context, as an OpenTelemetry propagator writes it. */
  traceContext?: Record<string, string>;
}

export interface JsonRpcError {
  code: number;
  message: string;
  data?: unknown;
}

export interface JsonRpcResponse {
  jsonrpc: string;
  id?: number | null;
  result?: unknown;
  error?: JsonRpcError;
  /** True when this response is a partial chunk of a larger streamed result. */
  partial?: boolean;
}

/** Rust generation replaces this placeholder with nautilus_protocol::PROTOCOL_VERSION. */
export const PROTOCOL_VERSION: 0 = 0;

const JSON_TOKENS = /"[^"\\]*(?:\\[\s\S][^"\\]*)*"|-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/g;
const INTEGER_MARKER = '\\u0000';

/** Read unsafe JSON integer tokens as bigint on Node versions with or without a JSON reviver source. */
export function decodeEngineJson(text: string): ReturnType<typeof JSON.parse> {
  if (!/\d{16}/.test(text)) return JSON.parse(text);

  const integers: bigint[] = [];
  const encoded = text.replace(JSON_TOKENS, (token: string, offset: number) => {
    if (token[0] === '"') {
      // Protect a real string beginning with the marker, without changing object keys.
      return token.startsWith(`"${INTEGER_MARKER}`) && !/^\s*:/.test(text.slice(offset + token.length))
        ? `"${INTEGER_MARKER}${token.slice(1)}` : token;
    }
    if (token.length < 16 || /[.eE]/.test(token) || Number.isSafeInteger(Number(token))) return token;
    const index = integers.push(BigInt(token)) - 1;
    return `"${INTEGER_MARKER}${index}"`;
  });
  return JSON.parse(encoded, (_key, value: unknown) => {
    if (typeof value !== 'string' || value[0] !== '\0') return value;
    return value[1] === '\0' ? value.slice(1) : integers[Number(value.slice(1))];
  });
}

/** Write bigint as an exact JSON integer and Bytes as base64. */
export function encodeEngineRequest(request: JsonRpcRequest): string {
  const integers: string[] = [];
  let hasEscapedStrings = false;
  const json = JSON.stringify(request, function (this: Record<string, unknown>, key, value: unknown) {
    if (typeof value === 'number' && !Number.isFinite(value)) {
      throw new TypeError('JSON-RPC numbers must be finite');
    }
    const original = this[key];
    // Buffer.toJSON runs before the replacer, so inspect the original value.
    if (original instanceof Uint8Array) {
      return Buffer.from(original.buffer, original.byteOffset, original.byteLength).toString('base64');
    }
    if (typeof value === 'bigint') {
      const index = integers.push(value.toString()) - 1;
      return `\0${index}`;
    }
    if (typeof value === 'string' && value[0] === '\0') {
      hasEscapedStrings = true;
      return `\0${value}`;
    }
    return value;
  });
  if (integers.length === 0 && !hasEscapedStrings) return json;

  return json.replace(JSON_TOKENS, (token: string, offset: number) => {
    if (!token.startsWith(`"${INTEGER_MARKER}`) || json[offset + token.length] === ':') return token;
    const body = token.slice(1 + INTEGER_MARKER.length);
    return body.startsWith(INTEGER_MARKER) ? `"${body}` : integers[Number(body.slice(0, -1))]!;
  });
}

declare const sourceModel: unique symbol;

/**
 * The rows of a PostgreSQL function, read in place of a model's table: the
 * `.args(...)` of a function in `client.$functions` that returns rows of `M`.
 */
export class FunctionSource<M> {
  /** The function and its arguments, as the engine reads them. */
  declare readonly wire: Readonly<Record<string, unknown>>;
  declare readonly [sourceModel]?: (model: M) => M;

  constructor(wire: Record<string, unknown>) {
    this.wire = Object.freeze(wire);
    Object.freeze(this);
  }
}

/** The wire form of a read's `source`, which only `.args(...)` makes. */
export function sourceWire(source: unknown): Readonly<Record<string, unknown>> {
  if (!(source instanceof FunctionSource)) {
    throw new TypeError('source takes the .args(...) of a function in client.$functions');
  }
  return source.wire;
}

/** A column of a row set: its name, or the layout of a relation include. */
export type RowColumn = string | IncludeColumn;

/** The column of a relation include and the layout of its child rows. */
export interface IncludeColumn {
  name: string;
  /** A to-many include holds an array of child rows, a to-one one a child row or null. */
  many: boolean;
  columns: RowColumn[];
}

type RowExpander = (rows: unknown[][]) => Record<string, unknown>[];

function rowExpander(columns: RowColumn[]): RowExpander {
  const names = columns.map((column) => (typeof column === 'string' ? column : column.name));
  const includes: [number, boolean, RowExpander][] = [];
  columns.forEach((column, index) => {
    if (typeof column !== 'string') {
      includes.push([index, column.many === true, rowExpander(column.columns)]);
    }
  });
  // An assignment to `__proto__` would set the prototype instead of a key, as JSON.parse never does.
  const assign = names.includes('__proto__')
    ? (row: Record<string, unknown>, name: string, value: unknown) => {
        Object.defineProperty(row, name, { value, enumerable: true, writable: true, configurable: true });
      }
    : (row: Record<string, unknown>, name: string, value: unknown) => {
        row[name] = value;
      };

  return (rows) =>
    rows.map((cells) => {
      const row: Record<string, unknown> = {};
      for (let index = 0; index < names.length; index++) {
        assign(row, names[index]!, cells[index]);
      }
      for (const [index, many, children] of includes) {
        const value = cells[index];
        if (value !== null && value !== undefined) {
          row[names[index]!] = many
            ? children(value as unknown[][])
            : children([value as unknown[]])[0];
        }
      }
      return row;
    });
}

/**
 * Give a result the rows of protocol version 1.
 *
 * From version 2 the engine names a result's columns once and sends each row
 * as an array in that order (`columns` and `rows`). This turns them into
 * `data`, one object per row keyed by column name, with each include's
 * children as objects too. Any other result is returned as it is.
 */
export function keyedRows(result: unknown): unknown {
  if (typeof result !== 'object' || result === null || Array.isArray(result)) return result;
  const { columns, rows, ...rest } = result as Record<string, unknown>;
  if (!Array.isArray(columns) || !Array.isArray(rows)) return result;
  return { ...rest, data: rowExpander(columns as RowColumn[])(rows as unknown[][]) };
}
