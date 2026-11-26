import { Nautilus, type MemberModel } from './jsclient/index.js';

const db = new Nautilus();

const members = await db.member.findMany();
const hidden: string | undefined = members[0].passwordHash;
// @ts-expect-error an @omit field is missing unless the read brings it back
const leaked: string = members[0].passwordHash;
const plain: MemberModel[] = await db.member.findMany({ include: { invitees: { omit: { bio: false } } } });

const restored = await db.member.findMany({ omit: { passwordHash: false } });
const hash: string = restored[0].passwordHash;
const narrowed = await db.member.findFirst({ omit: { name: true } });
// @ts-expect-error a field the read leaves out is not on its result
narrowed?.name;
const unique = await db.member.findUniqueOrThrow({ where: { id: 1 }, omit: { bio: false } });
const bio: string | null = unique.bio;
for await (const member of db.member.streamMany({ omit: { passwordHash: false } })) {
  const streamed: string = member.passwordHash;
}

const created = await db.member.create({ data: { id: 1, name: 'a', passwordHash: 'h' }, omit: { passwordHash: false } });
const skipped = await db.member.createMany({
  data: [{ id: 2, name: 'b', passwordHash: 'h' }, { id: 3, name: 'c', passwordHash: 'h', bio: 'x' }],
  skipDuplicates: true,
  omit: { passwordHash: false },
});
const skippedHash: string = skipped[0].passwordHash;
// @ts-expect-error skipDuplicates is a boolean
await db.member.createMany({ data: [], skipDuplicates: 'yes' });
const createdHash: string | undefined = created?.passwordHash;
const updated = await db.member.update({ where: { id: 1 }, data: { name: 'b' }, omit: { name: true } });
if (typeof updated !== 'number') {
  // @ts-expect-error an update that leaves a field out returns rows without it
  updated[0].name;
}

// @ts-expect-error the primary key is part of every result
await db.member.findMany({ omit: { id: true } });
// @ts-expect-error omit takes the model's fields
await db.member.findMany({ omit: { nope: true } });
// @ts-expect-error an include's omit takes the included model's fields
await db.member.findMany({ include: { invitees: { omit: { nope: true } } } });

export { hidden, leaked, plain, hash, bio, createdHash };
