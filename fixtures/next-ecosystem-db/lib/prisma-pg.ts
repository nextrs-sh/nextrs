// Prisma 7 with @prisma/adapter-pg (node-postgres pool).
import { PrismaPg } from "@prisma/adapter-pg";
import { PrismaClient } from "../generated/prisma/client";
import { cfg, type Ctx, failure, type Scenario, serr, sleep, warm, withAddr, withPassword } from "./harness";
import { terminateWhenRunning } from "./pg";
import { backendPid, distinct, type Open, prismaScenarios } from "./prisma-common";

const open: Open = (ctx: Ctx, opts = {}) =>
  new PrismaClient({
    adapter: new PrismaPg(
      { connectionString: opts.url ?? cfg.pgUrl, application_name: ctx.app, max: opts.max ?? 1, connectionTimeoutMillis: opts.connectionTimeoutMillis ?? 30_000, idleTimeoutMillis: 0 },
      { onPoolError: () => {}, onConnectionError: () => {} },
    ),
  });

const use = async <T>(ctx: Ctx, opts: Parameters<Open>[1], fn: (p: PrismaClient) => Promise<T>) => {
  const prisma = open(ctx, opts);
  try {
    return await fn(prisma);
  } finally {
    await prisma.$disconnect();
  }
};

// The long-lived client: one per isolate (or process), pool of 2.
const warmScenario = (ctx: Ctx) =>
  warm(ctx, "prisma-pg.warm", () => open(ctx, { max: 2 }), async (prisma) => {
    const [row] = await prisma.$queryRaw<{ n: number }[]>`select 2 + ${2}::int as n`;
    const count = await prisma.item.count({ where: { key: "warm-none" } });
    return [{ n: row.n, count }];
  });

export const scenarios: Record<string, Scenario> = {
  ...prismaScenarios(open, warmScenario),

  pool: (ctx) =>
    use(ctx, { max: 3 }, async (prisma) => {
      const all = await Promise.all(Array.from({ length: 9 }, () => prisma.$queryRaw<{ pid: number }[]>`select pg_backend_pid() as pid, pg_sleep(0.15)::text as s`));
      const [{ n }] = await prisma.$queryRaw<{ n: number }[]>`select count(*)::int as n from pg_stat_activity where application_name = ${ctx.app}`;
      return { queries: all.length, distinctBackends: distinct(all.map((r) => r[0].pid)), serverConnections: n };
    }),

  "server-terminate": (ctx) =>
    use(ctx, {}, async (prisma) => {
      const pid = await backendPid(prisma);
      const running = prisma.$queryRaw`select pg_sleep(10)::text as s`.then(() => null, serr);
      await terminateWhenRunning(ctx, pid);
      const inflightError = await running;
      const after = await backendPid(prisma);
      return { inflightError, recovered: true, newBackend: after !== pid };
    }),

  "connect-timeout": (ctx) => use(ctx, { url: withAddr(cfg.pgUrl, cfg.hang), connectionTimeoutMillis: 1000 }, async (prisma) => ({ error: await failure(() => prisma.item.count()) })),
  refused: (ctx) => use(ctx, { url: withAddr(cfg.pgUrl, cfg.closed) }, async (prisma) => ({ error: await failure(() => prisma.item.count()) })),
  "auth-failure": (ctx) => use(ctx, { url: withPassword(cfg.pgUrl, "wrong-password") }, async (prisma) => ({ error: await failure(() => prisma.item.count()) })),

  // One connection, held by an interactive transaction: a second
  // transaction cannot start within maxWait, and a plain query waits for
  // the pool past connectionTimeoutMillis.
  "pool-exhaustion": (ctx) =>
    use(ctx, { max: 1, connectionTimeoutMillis: 500 }, async (prisma) => {
      const holder = prisma.$transaction(async (tx) => { await tx.$queryRaw`select pg_sleep(1.5)::text`; return "held"; }, { timeout: 5000 });
      await sleep(200);
      const secondTransaction = await failure(() => prisma.$transaction(async (tx) => tx.item.count(), { maxWait: 300 }));
      const plainQuery = await failure(() => prisma.item.count());
      const held = await holder;
      const after = await prisma.item.count({ where: { key: ctx.key } });
      return { secondTransaction, plainQuery, held, usableAfter: after === 0 };
    }),
};
