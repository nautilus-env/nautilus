import assert from 'node:assert/strict';
import { Nautilus } from './jsclient/index.js';

const db = new Nautilus();
await db.connect();
try {
  await db.$executeRawUnsafe(
    'CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL, '
      + 'invited_by_id INTEGER REFERENCES authors(id))',
  );
  await db.$executeRawUnsafe(
    'CREATE TABLE posts (id INTEGER PRIMARY KEY, title TEXT NOT NULL, '
      + 'author_id INTEGER NOT NULL REFERENCES authors(id))',
  );
  await db.$executeRawUnsafe(
    'CREATE TABLE comments (id INTEGER PRIMARY KEY, body TEXT NOT NULL, '
      + 'post_id INTEGER NOT NULL REFERENCES posts(id))',
  );
  await db.author.create({ data: { id: 1, name: 'ada' } });
  await db.author.create({ data: { id: 2, name: 'bob', invitedById: 1 } });
  await db.author.create({ data: { id: 3, name: 'cy', invitedById: 1 } });
  await db.post.create({ data: { id: 10, title: 'a1', authorId: 1 } });
  await db.post.create({ data: { id: 11, title: 'a2', authorId: 1 } });
  await db.post.create({ data: { id: 20, title: 'b1', authorId: 2 } });
  for (const [id, postId, body] of [[100, 10, 'nice'], [101, 10, 'again'], [102, 20, 'ok']]) {
    await db.comment.create({ data: { id, postId, body } });
  }

  let authors = await db.author.findMany({ include: { _count: true }, orderBy: { id: 'asc' } });
  assert.deepEqual(authors.map((a) => a._count), [
    { posts: 2, invitedAuthors: 2 },
    { posts: 1, invitedAuthors: 0 },
    { posts: 0, invitedAuthors: 0 },
  ]);

  authors = await db.author.findMany({
    include: { _count: { select: { invitedAuthors: { where: { name: { startsWith: 'b' } } } } } },
    orderBy: { id: 'asc' },
  });
  assert.deepEqual(authors.map((a) => a._count), [
    { invitedAuthors: 1 },
    { invitedAuthors: 0 },
    { invitedAuthors: 0 },
  ]);

  authors = await db.author.findMany({
    include: { posts: { include: { _count: true }, orderBy: { id: 'asc' } } },
    where: { id: 1 },
  });
  assert.deepEqual(authors[0].posts.map((p) => p._count), [{ comments: 2 }, { comments: 0 }]);

  const rows = await db.author.findMany({
    select: { name: true, _count: { select: { posts: true } } },
    orderBy: [{ posts: { _count: 'desc' } }, { id: 'asc' }],
  });
  assert.deepEqual(rows.map((row) => [row.name, row._count.posts]), [['ada', 2], ['bob', 1], ['cy', 0]]);

  const ordered = await db.post.findMany({ orderBy: [{ comments: { _count: 'desc' } }, { id: 'asc' }] });
  assert.deepEqual(ordered.map((p) => p.id), [10, 20, 11]);
  assert.equal(ordered[0]._count, undefined);

  const first = await db.author.findFirst({ where: { name: 'bob' }, include: { _count: { select: { posts: true } } } });
  assert.deepEqual(first._count, { posts: 1 });
  const unique = await db.author.findUnique({ where: { id: 1 }, include: { _count: true } });
  assert.equal(unique._count.invitedAuthors, 2);

  const streamed = [];
  for await (const author of db.author.streamMany({
    include: { _count: { select: { posts: true } } },
    orderBy: { id: 'asc' },
    chunkSize: 1,
  })) {
    streamed.push(author._count.posts);
  }
  assert.deepEqual(streamed, [2, 1, 0]);
  console.log('relation_counts=ok');
} finally {
  await db.disconnect();
}
