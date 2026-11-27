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
