import { Interval, Nautilus } from './jsclient/index.js';
import { Role } from './jsclient/enums.js';

const db = new Nautilus();

await db.player.findMany({
  where: {
    tags: { has: 'rust', hasEvery: ['rust'], hasSome: [], isEmpty: false },
    roles: { has: Role.ADMIN, hasSome: [Role.MEMBER] },
    scores: { hasEvery: [1, 2] },
    windows: { has: 'PT1H', hasSome: [new Interval(0, 1)] },
    NOT: { tags: { isEmpty: true } },
  },
});
await db.player.count({ where: { scores: { has: 3 } } });
await db.player.update({
  where: { id: 1 },
  data: {
    tags: { push: 'go' },
    roles: { push: [Role.MEMBER] },
    scores: { set: [1] },
    windows: { push: new Interval(0, 2) },
  },
});
await db.player.update({ where: { id: 1 }, data: { tags: ['a'], files: [] } });

// @ts-expect-error an element of the list, not the list
await db.player.findMany({ where: { tags: { has: ['rust'] } } });
// @ts-expect-error hasEvery takes a list
await db.player.findMany({ where: { tags: { hasEvery: 'rust' } } });
// @ts-expect-error a list filter has no scalar operators
await db.player.findMany({ where: { tags: { contains: 'r' } } });
// @ts-expect-error a list is filtered by its operators, not by a value
await db.player.findMany({ where: { tags: ['rust'] } });
// @ts-expect-error the list filters cannot compare Bytes elements
await db.player.findMany({ where: { files: { isEmpty: true } } });
// @ts-expect-error push takes elements of the list
await db.player.update({ where: { id: 1 }, data: { scores: { push: 'one' } } });
// @ts-expect-error an enum list takes its enum
await db.player.update({ where: { id: 1 }, data: { roles: { push: 'OWNER' } } });
// @ts-expect-error a Bytes list has no update operators
await db.player.update({ where: { id: 1 }, data: { files: { push: [] } } });
