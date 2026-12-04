// drizzle-orm 0.45 over node-postgres.
import { sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/node-postgres";
import { drizzleScenarios } from "./drizzle-common";
import { warm } from "./harness";
import { pool, terminateWhenRunning } from "./pg";

export const scenarios = drizzleScenarios(
  {
    open(ctx, max) {
      const p = pool(ctx, { max });
      return { db: drizzle({ client: p }), end: () => p.end() };
    },
    rows: (r) => r.rows,
    terminateWhenRunning,
  },
  (ctx) => warm(ctx, "drizzle-pg.warm", () => drizzle({ client: pool(ctx, { max: 2, idleTimeoutMillis: 0 }) }), async (db) => (await db.execute(sql`select 2 + ${2}::int as n`)).rows),
);
