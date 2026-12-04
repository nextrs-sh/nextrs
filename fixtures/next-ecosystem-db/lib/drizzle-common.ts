// Scenarios shared by drizzle-orm over postgres.js and over pg: the same
// query-builder calls, each driver supplying its client and raw-row shape.
import { eq, sql } from "drizzle-orm";
import { items } from "./drizzle-schema";
import { type Ctx, failure, type Scenario, serr } from "./harness";

// The subset of both drivers' drizzle databases used here.
export type Db = {
  select: (...a: any[]) => any;
  insert: (...a: any[]) => any;
  delete: (...a: any[]) => any;
  execute: (...a: any[]) => Promise<any>;
  transaction: (...a: any[]) => Promise<any>;
};

export type Driver = {
  /** A fresh database with its own client; `end` closes it. */
  open(ctx: Ctx, max: number): { db: Db; end: () => Promise<void> };
  rows(result: any): any[];
  terminateWhenRunning(ctx: Ctx, pid: number): Promise<void>;
};

export function drizzleScenarios(driver: Driver, warm: (ctx: Ctx) => Promise<unknown>): Record<string, Scenario> {
  const use = async <T>(ctx: Ctx, max: number, fn: (db: Db) => Promise<T>) => {
    const { db, end } = driver.open(ctx, max);
    try {
      return await fn(db);
    } finally {
      await end();
    }
  };
  return {
    cold: (ctx) =>
      use(ctx, 1, async (db) => {
        await db.delete(items).where(eq(items.key, ctx.key));
        await db.insert(items).values([{ key: ctx.key, n: 1 }, { key: ctx.key, n: 2 }]);
        const selected = await db.select().from(items).where(eq(items.key, ctx.key)).orderBy(items.n);
        const raw = driver.rows(await db.execute(sql`select 1 + ${1}::int as n`));
        await db.delete(items).where(eq(items.key, ctx.key));
        return { selected, raw };
      }),

    warm,

    concurrent: (ctx) =>
      use(ctx, 4, async (db) => {
        const all = await Promise.all(Array.from({ length: 16 }, (_, i) => db.execute(sql`select ${i}::int * 2 as v, pg_sleep(0.02)::text as s`)));
        return { values: all.map((r) => driver.rows(r)[0].v) };
      }),

    transaction: (ctx) =>
      use(ctx, 1, async (db) => {
        await db.delete(items).where(eq(items.key, ctx.key));
        await db.transaction(async (tx: Db) => { await tx.insert(items).values({ key: ctx.key, n: 1 }); });
        const rollback = await failure(() =>
          db.transaction(async (tx: Db & { rollback: () => never }) => {
            await tx.insert(items).values({ key: ctx.key, n: 2 });
            tx.rollback();
          }),
        );
        const nested = await db.transaction(async (tx: Db) => {
          await tx.insert(items).values({ key: ctx.key, n: 3 });
          return failure(() =>
            tx.transaction(async (sp: Db) => {
              await sp.insert(items).values({ key: ctx.key, n: 4 });
              throw new Error("savepoint rollback");
            }),
          );
        });
        const rows = await db.select({ n: items.n }).from(items).where(eq(items.key, ctx.key)).orderBy(items.n);
        await db.delete(items).where(eq(items.key, ctx.key));
        return { committed: rows.map((r: { n: number }) => r.n), rollback, nested };
      }),

    "constraint-error": (ctx) =>
      use(ctx, 1, async (db) => {
        await db.delete(items).where(eq(items.key, ctx.key));
        await db.insert(items).values({ key: ctx.key, n: 1 });
        const error = await failure(() => db.insert(items).values({ key: ctx.key, n: 1 }));
        const after = await db.select().from(items).where(eq(items.key, ctx.key));
        await db.delete(items).where(eq(items.key, ctx.key));
        return { error, rowsAfter: after.length };
      }),

    "server-terminate": (ctx) =>
      use(ctx, 1, async (db) => {
        const pid = driver.rows(await db.execute(sql`select pg_backend_pid() as pid`))[0].pid;
        const running = db.execute(sql`select pg_sleep(10)::text as s`).then(() => null, serr);
        await driver.terminateWhenRunning(ctx, pid);
        const inflightError = await running;
        const after = driver.rows(await db.execute(sql`select pg_backend_pid() as pid, 1 as one`))[0];
        return { inflightError, recovered: after.one === 1, newBackend: after.pid !== pid };
      }),
  };
}
