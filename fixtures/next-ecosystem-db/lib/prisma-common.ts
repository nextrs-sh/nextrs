// Prisma 7 scenarios shared by the two driver adapters.
import { PrismaClient } from "../generated/prisma/client";
import { type Ctx, distinct, failure, type Scenario, serr, sleep } from "./harness";

export type Open = (ctx: Ctx, opts?: { max?: number; connectionTimeoutMillis?: number; url?: string }) => PrismaClient;

export function prismaScenarios(open: Open, warm: (ctx: Ctx) => Promise<unknown>): Record<string, Scenario> {
  const use = async <T>(ctx: Ctx, opts: Parameters<Open>[1], fn: (p: PrismaClient) => Promise<T>) => {
    const prisma = open(ctx, opts);
    try {
      return await fn(prisma);
    } finally {
      await prisma.$disconnect();
    }
  };
  const strip = (rows: { key: string; n: number }[]) => rows.map(({ key, n }) => ({ key, n }));
  return {
    cold: (ctx) =>
      use(ctx, {}, async (prisma) => {
        await prisma.item.deleteMany({ where: { key: ctx.key } });
        await prisma.item.createMany({ data: [{ key: ctx.key, n: 1 }, { key: ctx.key, n: 2 }] });
        const created = await prisma.item.create({ data: { key: ctx.key, n: 3 } });
        const found = await prisma.item.findMany({ where: { key: ctx.key }, orderBy: { n: "asc" } });
        const updated = await prisma.item.updateMany({ where: { key: ctx.key, n: { gte: 2 } }, data: { n: { increment: 10 } } });
        const count = await prisma.item.count({ where: { key: ctx.key } });
        const agg = await prisma.item.aggregate({ where: { key: ctx.key }, _sum: { n: true }, _max: { n: true } });
        const deleted = await prisma.item.deleteMany({ where: { key: ctx.key } });
        return { created: { key: created.key, n: created.n }, found: strip(found), updated: updated.count, count, agg, deleted: deleted.count };
      }),

    warm,

    concurrent: (ctx) =>
      use(ctx, { max: 4 }, async (prisma) => {
        const all = await Promise.all(Array.from({ length: 16 }, (_, i) => prisma.$queryRaw<{ v: number }[]>`select ${i}::int * 2 as v, pg_sleep(0.02)::text as s`));
        return { values: all.map((r) => r[0].v) };
      }),

    transaction: (ctx) =>
      use(ctx, {}, async (prisma) => {
        await prisma.item.deleteMany({ where: { key: ctx.key } });
        const committed = await prisma.$transaction(async (tx) => {
          await tx.item.create({ data: { key: ctx.key, n: 1 } });
          return tx.item.count({ where: { key: ctx.key } });
        });
        const rollback = await failure(() =>
          prisma.$transaction(async (tx) => {
            await tx.item.create({ data: { key: ctx.key, n: 2 } });
            throw new Error("rollback requested");
          }),
        );
        // A batch transaction whose second statement fails: none applies.
        const batch = await failure(() =>
          prisma.$transaction([prisma.item.create({ data: { key: ctx.key, n: 3 } }), prisma.item.create({ data: { key: ctx.key, n: 1 } })]),
        );
        const isolation = await prisma.$transaction(async (tx) => (await tx.$queryRaw<{ l: string }[]>`select current_setting('transaction_isolation') as l`)[0].l, { isolationLevel: "Serializable" });
        const rows = await prisma.item.findMany({ where: { key: ctx.key }, orderBy: { n: "asc" } });
        await prisma.item.deleteMany({ where: { key: ctx.key } });
        return { committedCount: committed, rollback, batch, isolation, rows: strip(rows) };
      }),

    raw: (ctx) =>
      use(ctx, {}, async (prisma) => {
        await prisma.item.deleteMany({ where: { key: ctx.key } });
        const inserted = await prisma.$executeRaw`insert into ecodb_prisma_items (key, n) values (${ctx.key}, 1), (${ctx.key}, 2)`;
        const typed = await prisma.$queryRaw`select 1::int as i, 9007199254740993::bigint as big, 1.5::numeric as num, 'x'::text as t, true as b, '2026-01-02'::date as d, '{"a":1}'::jsonb as j`;
        const unsafe = await prisma.$queryRawUnsafe<{ s: number }[]>("select $1::int + $2::int as s", 1, 2);
        const updated = await prisma.$executeRawUnsafe("update ecodb_prisma_items set n = n + 10 where key = $1", ctx.key);
        const rows = await prisma.$queryRaw<{ n: number }[]>`select n from ecodb_prisma_items where key = ${ctx.key} order by n`;
        await prisma.item.deleteMany({ where: { key: ctx.key } });
        return { inserted, typed, unsafe, updated, rows };
      }),

    "constraint-error": (ctx) =>
      use(ctx, {}, async (prisma) => {
        await prisma.item.deleteMany({ where: { key: ctx.key } });
        await prisma.item.create({ data: { key: ctx.key, n: 1 } });
        const error = await failure(() => prisma.item.create({ data: { key: ctx.key, n: 1 } }));
        const rowsAfter = await prisma.item.count({ where: { key: ctx.key } });
        await prisma.item.deleteMany({ where: { key: ctx.key } });
        return { error, rowsAfter };
      }),

    "query-error": (ctx) =>
      use(ctx, {}, async (prisma) => ({
        missingTable: await failure(() => prisma.$queryRaw`select * from ecodb_no_such_table`),
        syntax: await failure(() => prisma.$queryRawUnsafe("selec 1")),
        notFound: await failure(() => prisma.item.findUniqueOrThrow({ where: { id: -1 } })),
      })),

    // An interactive transaction that outlives its timeout.
    "tx-timeout": (ctx) =>
      use(ctx, {}, async (prisma) => {
        const error = await failure(() =>
          prisma.$transaction(async (tx) => {
            await tx.$queryRaw`select pg_sleep(1)::text`;
            return tx.item.count();
          }, { timeout: 300 }),
        );
        await sleep(1200);
        const after = await prisma.item.count({ where: { key: ctx.key } });
        return { error, usableAfter: after === 0 };
      }),
  };
}

export const backendPid = async (prisma: PrismaClient) => (await prisma.$queryRaw<{ pid: number }[]>`select pg_backend_pid() as pid`)[0].pid;

export { distinct, serr };
