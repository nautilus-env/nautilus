import assert from 'node:assert/strict';
import { Nautilus } from './jsclient/index.js';
import { PROTOCOL_VERSION } from './jsclient/_internal/_protocol.js';

const db = new Nautilus();
await db.connect();
try {
  await db.$executeRawUnsafe('CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT)');
  await db.$executeRawUnsafe(
    'CREATE TABLE posts (id INTEGER PRIMARY KEY, title TEXT NOT NULL, '
      + 'view_count INTEGER NOT NULL, author_id INTEGER REFERENCES authors(id))',
  );

  const authors = await db.author.createMany({
    data: [
      { id: 1, name: 'Alice', email: 'alice@example.com' },
      { id: 2, name: 'Bob', email: null },
      { id: 3, name: 'Carol', email: null },
    ],
  });
  assert.deepEqual(authors.map((a) => [a.id, a.name, a.email]), [
    [1, 'Alice', 'alice@example.com'],
    [2, 'Bob', null],
    [3, 'Carol', null],
  ]);

  const first = await db.post.create({ data: { id: 1, title: 'First', views: 10, authorId: 1 } });
  assert.deepEqual([first.id, first.title, first.views, first.authorId], [1, 'First', 10, 1]);
  for (const [id, title, views, authorId] of [
    [2, 'Second', 25, 1],
    [3, 'Third', 5, 2],
    [4, 'Orphan', 0, null],
  ]) {
    await db.post.create({ data: { id, title, views, authorId } });
  }

  const withPosts = await db.author.findMany({
    include: { posts: { orderBy: [{ id: 'asc' }] } },
    orderBy: [{ id: 'asc' }],
  });
  assert.deepEqual(withPosts.map((a) => [a.name, a.posts.map((p) => p.title)]), [
    ['Alice', ['First', 'Second']],
    ['Bob', ['Third']],
    ['Carol', []],
  ]);

  const nested = await db.post.findMany({
    include: { author: { include: { posts: { orderBy: [{ id: 'desc' }] } } } },
    orderBy: [{ id: 'asc' }],
  });
  assert.deepEqual(
    nested.map((p) => [p.title, p.author?.name ?? null, p.author?.posts.map((q) => q.id) ?? null]),
    [
      ['First', 'Alice', [2, 1]],
      ['Second', 'Alice', [2, 1]],
      ['Third', 'Bob', [3]],
      ['Orphan', null, null],
    ],
  );

  const chunked = await db.post.findMany({ orderBy: [{ id: 'asc' }], chunkSize: 3 });
  assert.deepEqual(chunked.map((p) => p.title), ['First', 'Second', 'Third', 'Orphan']);

  const projected = await db.post.findMany({ select: { title: true }, orderBy: [{ id: 'asc' }] });
  assert.deepEqual(projected.map((p) => p.title), ['First', 'Second', 'Third', 'Orphan']);

  const streamed = [];
  for await (const p of db.post.streamMany({ orderBy: [{ id: 'asc' }], chunkSize: 1 })) {
    streamed.push(p.title);
  }
  assert.deepEqual(streamed, ['First', 'Second', 'Third', 'Orphan']);

  const updated = await db.post.update({ where: { id: 3 }, data: { views: 6 } });
  assert.deepEqual(updated.map((p) => p.views), [6]);
  const deleted = await db.post.delete({ where: { id: 4 } });
  assert.equal(deleted.title, 'Orphan');

  assert.deepEqual(await db.post.findMany({ where: { views: { gt: 1000 } } }), []);

  assert.deepEqual(await db.$queryRawUnsafe('SELECT title, view_count FROM posts ORDER BY id'), [
    { title: 'First', view_count: 10 },
    { title: 'Second', view_count: 25 },
    { title: 'Third', view_count: 6 },
  ]);
  // A key JSON.parse keeps as its own, which a plain assignment would turn into the prototype.
  assert.deepEqual(await db.$queryRawUnsafe('SELECT 1 AS __proto__, 2 AS other'), [
    JSON.parse('{"__proto__":1,"other":2}'),
  ]);

  const results = await db.$transactionBatch([
    {
      method: 'query.create',
      params: {
        protocolVersion: PROTOCOL_VERSION,
        model: 'Post',
        data: { id: 5, title: 'Batched', views: 1, authorId: 3 },
      },
    },
    { method: 'query.count', params: { protocolVersion: PROTOCOL_VERSION, model: 'Post' } },
    {
      method: 'query.findMany',
      params: {
        protocolVersion: PROTOCOL_VERSION,
        model: 'Author',
        args: { where: { id: 3 }, include: { posts: true } },
      },
    },
  ]);
  assert.deepEqual(results, [
    {
      count: 1,
      data: [{ posts__id: 5, posts__title: 'Batched', posts__view_count: 1, posts__author_id: 3 }],
    },
    { count: 4 },
    {
      data: [
        {
          authors__id: 3,
          authors__name: 'Carol',
          authors__email: null,
          posts_json: [{ id: 5, title: 'Batched', views: 1, authorId: 3 }],
        },
      ],
    },
  ]);
  console.log('rows=ok');
} finally {
  await db.disconnect();
}
