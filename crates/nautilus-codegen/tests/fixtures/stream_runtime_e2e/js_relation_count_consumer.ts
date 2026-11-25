import { Nautilus, type AuthorModel, type AuthorRelationCount } from './jsclient/index.js';

const db = new Nautilus();

const authors: AuthorModel[] = await db.author.findMany({
  include: {
    invitedAuthors: { include: { _count: { select: { invitedAuthors: true } } } },
    _count: { select: { invitedAuthors: { where: { name: { startsWith: 'b' } } } } },
  },
  orderBy: [{ invitedAuthors: { _count: 'desc' } }, { id: 'asc' }],
});
const counts: AuthorRelationCount | undefined = authors[0]?._count;
const invited: number | undefined = counts?.invitedAuthors;
await db.author.findMany({ include: { _count: true } });

const projected = await db.author.findMany({
  select: { name: true, _count: { select: { invitedAuthors: true } } },
});
const projectedCount: AuthorRelationCount = projected[0]._count;
const projectedName: string = projected[0].name;
const all = await db.author.findMany({ select: { _count: true } });
const allCount: AuthorRelationCount = all[0]._count;
const bare = await db.author.findMany({ select: { name: true } });
// @ts-expect-error a projection without _count has no counts
bare[0]._count;

// @ts-expect-error _count counts to-many relations only
await db.author.findMany({ include: { _count: { select: { invitedBy: true } } } });
// @ts-expect-error a count filter takes the counted model's fields
await db.author.findMany({ include: { _count: { select: { invitedAuthors: { where: { title: 'x' } } } } } });
// @ts-expect-error an ordering by a count takes a direction
await db.author.findMany({ orderBy: { invitedAuthors: { _count: 'up' } } });
// @ts-expect-error a to-one relation has no count to order by
await db.author.findMany({ orderBy: { invitedBy: { _count: 'asc' } } });

export { invited, projectedCount, projectedName, allCount };
