import assert from 'node:assert/strict';
import { Nautilus } from './jsclient/index.js';

const db = new Nautilus();
await db.connect();
try {
  await db.$executeRawUnsafe('CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT)');
  await db.$executeRawUnsafe(
    'CREATE TABLE posts (id INTEGER PRIMARY KEY, title TEXT NOT NULL, '
      + 'view_count INTEGER NOT NULL, author_id INTEGER REFERENCES authors(id))',
  );
  await db.author.createMany({
    data: [
      { id: 1, name: 'Alice', email: 'Alice@Example.COM' },
      { id: 2, name: 'alice', email: 'alice@example.com' },
      { id: 3, name: 'Bob', email: null },
      { id: 4, name: 'Carol_100%', email: 'carol@x.io' },
    ],
  });
  for (const [id, title, authorId] of [[1, 'Rust Tips', 1], [2, 'cooking', 2], [3, 'RUSTY', 3]]) {
    await db.post.create({ data: { id, title, views: 0, authorId } });
  }

  const cases = [
    [{ email: { equals: 'ALICE@EXAMPLE.COM', mode: 'insensitive' } }, [1, 2]],
    [{ name: { contains: 'L_1', mode: 'insensitive' } }, [4]],
    [{ name: { startsWith: 'AL', mode: 'insensitive' } }, [1, 2]],
    [{ name: { endsWith: 'CE', mode: 'insensitive' } }, [1, 2]],
    [{ name: { in: ['ALICE', 'BOB'], mode: 'insensitive' } }, [1, 2, 3]],
    [{ name: { not: 'ALICE', mode: 'insensitive' } }, [3, 4]],
    [{ email: { equals: 'alice@example.com' } }, [2]],
    [{ email: { equals: 'alice@example.com', mode: 'default' } }, [2]],
    [{ posts: { some: { title: { contains: 'rust', mode: 'insensitive' } } } }, [1, 3]],
  ];
  for (const [where, expected] of cases) {
    const rows = await db.author.findMany({ where, orderBy: [{ id: 'asc' }] });
    assert.deepEqual(rows.map((row) => row.id), expected, JSON.stringify(where));
  }

  const count = await db.author.count({ where: { email: { endsWith: '.IO', mode: 'insensitive' } } });
  assert.equal(count, 1);
  console.log('ignore_case=ok');
} finally {
  await db.disconnect();
}
