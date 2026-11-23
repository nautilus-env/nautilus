const MICROS_PER_SECOND = 1_000_000n;
const MICROS_PER_MINUTE = 60n * MICROS_PER_SECOND;
const MICROS_PER_HOUR = 60n * MICROS_PER_MINUTE;
const PART = /([+-]?)(\d+)(?:[.,](\d+))?([A-Za-z])/y;

function invalid(text: unknown): Error {
  return new RangeError(`${JSON.stringify(text)} is not an ISO 8601 interval such as P1Y2M3DT4H5M6S`);
}

/**
 * A PostgreSQL `interval`: months, days and microseconds kept apart, as the
 * server stores them. A month has no fixed number of days and a day no fixed
 * number of hours across a daylight-saving change, so one month is not thirty
 * days. `toString()` writes the ISO 8601 duration PostgreSQL prints
 * (`P1Y2M3DT4H5M6.5S`) and `Interval.parse` reads it back. `microseconds` is a
 * `bigint` because a 64-bit count does not fit a `number`.
 */
export class Interval {
  declare readonly months: number;
  declare readonly days: number;
  declare readonly microseconds: bigint;

  constructor(months = 0, days = 0, microseconds: bigint | number = 0n) {
    this.months = months;
    this.days = days;
    this.microseconds = BigInt(microseconds);
    Object.freeze(this);
  }

  /** An interval of exactly `milliseconds`, held as microseconds. */
  static fromMilliseconds(milliseconds: number): Interval {
    return new Interval(0, 0, BigInt(Math.round(milliseconds * 1000)));
  }

  static parse(text: string): Interval {
    if (typeof text !== 'string' || !/^[Pp]/.test(text)) throw invalid(text);
    const body = text.slice(1);
    const index = Math.max(body.indexOf('T'), body.indexOf('t'));
    const datePart = index < 0 ? body : body.slice(0, index);
    const timePart = index < 0 ? null : body.slice(index + 1);
    if (datePart === '' && !timePart) throw invalid(text);
    let months = 0n;
    let days = 0n;
    let micros = 0n;
    for (const [part, units] of [[datePart, 'YMWD'], [timePart, 'HMS']] as const) {
      if (part === null) continue;
      if (units === 'HMS' && part === '') throw invalid(text);
      PART.lastIndex = 0;
      let lastRank = -1;
      while (PART.lastIndex < part.length) {
        const match = PART.exec(part);
        if (!match) throw invalid(text);
        const [, sign, whole, fraction, letter] = match;
        const unit = letter.toUpperCase();
        const rank = units.indexOf(unit);
        if (rank <= lastRank || (fraction !== undefined && unit !== 'S')) throw invalid(text);
        lastRank = rank;
        let value = BigInt(whole);
        if (units === 'YMWD') {
          value *= unit === 'Y' ? 12n : unit === 'W' ? 7n : 1n;
          if (sign === '-') value = -value;
          if (unit === 'Y' || unit === 'M') months += value;
          else days += value;
        } else {
          if (fraction !== undefined && fraction.length > 6) throw invalid(text);
          value *= unit === 'H' ? MICROS_PER_HOUR : unit === 'M' ? MICROS_PER_MINUTE : MICROS_PER_SECOND;
          if (fraction !== undefined) value += BigInt(fraction.padEnd(6, '0'));
          micros += sign === '-' ? -value : value;
        }
      }
    }
    const fits = (value: bigint) => value >= -2147483648n && value <= 2147483647n;
    if (!fits(months) || !fits(days)) throw invalid(text);
    return new Interval(Number(months), Number(days), micros);
  }

  toString(): string {
    const { months, days, microseconds } = this;
    if (months === 0 && days === 0 && microseconds === 0n) return 'PT0S';
    let out = 'P';
    const part = (value: number | bigint, unit: string) => {
      if (value !== 0 && value !== 0n) out += `${value}${unit}`;
    };
    part(Math.trunc(months / 12), 'Y');
    part(months % 12, 'M');
    part(days, 'D');
    if (microseconds !== 0n) {
      out += 'T';
      part(microseconds / MICROS_PER_HOUR, 'H');
      part((microseconds % MICROS_PER_HOUR) / MICROS_PER_MINUTE, 'M');
      const seconds = microseconds % MICROS_PER_MINUTE;
      if (seconds !== 0n) {
        const magnitude = seconds < 0n ? -seconds : seconds;
        let text = `${magnitude / MICROS_PER_SECOND}`;
        const fraction = magnitude % MICROS_PER_SECOND;
        if (fraction !== 0n) text += '.' + `${fraction}`.padStart(6, '0').replace(/0+$/, '');
        out += `${seconds < 0n ? '-' : ''}${text}S`;
      }
    }
    return out;
  }

  toWire(): string {
    return this.toString();
  }

  toJSON(): string {
    return this.toString();
  }
}
