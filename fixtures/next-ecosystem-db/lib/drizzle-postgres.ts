// drizzle-orm 0.45 over postgres.js.
import { sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import { drizzleScenarios } from "./drizzle-common";
import { cfg, type Ctx, warm, waitFor } from "./harness";

const client = (ctx: Ctx, max: number) =>
  postgres(cfg.pgUrl, { max, connect_timeout: 30, onnotice: () => {}, connection: { application_name: ctx.app } });

export const scenarios = drizzleScenarios(
  {
    open(ctx, max) {
      const c = client(ctx, max);
      return { db: drizzle({ client: c }), end: () => c.end({ timeout: 5 }) };
    },
    rows: (r) => [...r],
    async terminateWhenRunning(ctx, pid) {
      const admin = client(ctx, 1);
      try {
        await waitFor(async () => (await admin`select 1 from pg_stat_activity where pid = ${pid} and state = 'active' and query like '%pg_sleep%'`).length === 1);
        await admin`select pg_terminate_backend(${pid})`;
      } finally {
        await admin.end({ timeout: 5 });
      }
    },
  },
  (ctx) => warm(ctx, "drizzle-postgres.warm", () => drizzle({ client: client(ctx, 2) }), async (db) => [...(await db.execute(sql`select 2 + ${2}::int as n`))]),
);
