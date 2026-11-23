import { Interval, Nautilus } from './jsclient/index.js';

const db = new Nautilus();
const created = (await db.host.create({
  data: {
    id: 1,
    day: '2026-01-02',
    clock: '03:04:05',
    at: new Date('2026-01-02T03:04:05Z'),
    address: '192.168.1.5/24',
    uptime: 'P1D',
    windows: [new Interval(0, 1), 'PT1H'],
    seats: 7,
    ratio: 0.25,
  },
}))!;
const day: string = created.day;
const clock: string | null = created.clock;
const at: Date = created.at;
const address: string = created.address;
const network: string | null = created.network;
const uptime: Interval = created.uptime;
const months: number = uptime.months;
const micros: bigint = uptime.microseconds;
const windows: Interval[] = created.windows;
const seats: number = created.seats;
const ratio: number = created.ratio;

await db.host.findMany({
  where: {
    day: { gte: '2026-01-01', lt: '2027-01-01' },
    clock: { in: ['03:04:05'], isNull: false },
    at: { lte: new Date() },
    uptime: { gt: Interval.parse('PT1H'), notIn: ['P1Y'] },
    address: { in: ['10.0.0.1'], not: '::1' },
    network: null,
    seats: { gte: 1 },
    ratio: 0.25,
  },
  orderBy: { uptime: 'desc', day: 'asc' },
});
await db.host.update({ where: { id: 1 }, data: { seats: { increment: 1 }, uptime: new Interval(1) } });
await db.host.aggregate({ min: { day: true, uptime: true }, max: { address: true }, sum: { seats: true, ratio: true } });
// @ts-expect-error A date is compared in order, not searched as text.
await db.host.findMany({ where: { day: { contains: '2026' } } });
// @ts-expect-error A network address is compared for equality only.
await db.host.findMany({ where: { address: { gt: '10.0.0.0' } } });
// @ts-expect-error An interval input is an Interval or its ISO 8601 text.
await db.host.create({ data: { id: 2, day: '2026-01-02', at: new Date(), address: '::1', uptime: 3600, windows: [], seats: 1, ratio: 1 } });
export { day, clock, at, address, network, months, micros, windows, seats, ratio };
