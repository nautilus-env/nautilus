import { Nautilus, Sql, join, raw, sql } from './jsclient/index.js';

const db = new Nautilus();

const rows: Record<string, unknown>[] = await db.$queryRaw`SELECT id FROM events WHERE id = ${1}`;
const typed: { id: number }[] = await db.$queryRaw<{ id: number }>`SELECT id FROM events`;
const changed: number = await db.$executeRaw`UPDATE events SET name = ${'a'} WHERE id IN (${join([1, 2])})`;
const fragment: Sql = sql`name = ${'a'}`;
await db.$queryRaw`SELECT * FROM ${raw('events')} WHERE ${fragment}`;
await db.$queryRaw(sql`SELECT ${new Date()}, ${10n}, ${Buffer.from('x')}`);
const unsafeRows: { n: number }[] = await db.$queryRawUnsafe<{ n: number }>('SELECT ? AS n', 1);
const unsafeCount: number = await db.$executeRawUnsafe('DELETE FROM events WHERE id = ?', 1);

await db.$transaction(async (tx) => {
  const inside: number = await tx.$executeRaw`DELETE FROM events WHERE id = ${1}`;
  await tx.$queryRaw<{ id: number }>`SELECT id FROM events`;
  await tx.$queryRawUnsafe('SELECT 1');
  return inside;
});

// @ts-expect-error a string is not a template: it goes to $queryRawUnsafe
await db.$queryRaw('SELECT 1');
// @ts-expect-error the Unsafe form takes the statement as a string
await db.$executeRawUnsafe(sql`SELECT 1`);
// @ts-expect-error a count is a number
const wrong: string = await db.$executeRaw`DELETE FROM events`;
// @ts-expect-error join takes a list of values
join(1);

export { changed, rows, typed, unsafeCount, unsafeRows, wrong };
