// node-postgres (pg 8.23) scenarios.
import pg from "pg";
import { cfg, type Ctx, distinct, failure, type Scenario, serr, warm, waitFor, withAddr, withPassword } from "./harness";

type PoolOptions = pg.PoolConfig;
/** A pool that records errors emitted for idle clients instead of crashing. */
export function pool(ctx: Ctx, opts: PoolOptions = {}, url = cfg.pgUrl) {
  const p = new pg.Pool({ connectionString: url, application_name: ctx.app, max: 1, connectionTimeoutMillis: 30_000, ...opts });
  const idleErrors: Record<string, unknown>[] = [];
  p.on("error", (e) => idleErrors.push(serr(e)));
  return Object.assign(p, { idleErrors });
}
export function client(ctx: Ctx, opts: pg.ClientConfig = {}, url = cfg.pgUrl) {
  const c = new pg.Client({ connectionString: url, application_name: ctx.app, connectionTimeoutMillis: 30_000, ...opts });
  c.on("error", () => {});
  return c;
}

export async function terminateWhenRunning(ctx: Ctx, pid: number) {
  const admin = client(ctx);
  await admin.connect();
  try {
    await waitFor(async () => (await admin.query("select 1 from pg_stat_activity where pid = $1 and state = 'active' and query like '%pg_sleep%'", [pid])).rowCount === 1);
    await admin.query("select pg_terminate_backend($1)", [pid]);
  } finally {
    await admin.end();
  }
}

export const scenarios: Record<string, Scenario> = {
  async cold(ctx) {
    const c = client(ctx);
    await c.connect();
    try {
      const r = await c.query("select 1 + $1::int as n, current_user as \"user\", (select ssl from pg_stat_ssl where pid = pg_backend_pid()) as ssl", [1]);
      return { rows: r.rows, fields: r.fields.map((f) => f.name) };
    } finally {
      await c.end();
    }
  },

  warm: (ctx) =>
    warm(ctx, "pg.warm", () => pool(ctx, { max: 2, idleTimeoutMillis: 0 }), async (p) => (await p.query("select 2 + $1::int as n", [2])).rows),

  async concurrent(ctx) {
    const p = pool(ctx, { max: 4 });
    try {
      const all = await Promise.all(Array.from({ length: 16 }, (_, i) => p.query("select $1::int * 2 as v, pg_sleep(0.02)::text as s", [i])));
      return { values: all.map((r) => r.rows[0].v) };
    } finally {
      await p.end();
    }
  },

  async pool(ctx) {
    const p = pool(ctx, { max: 3 });
    try {
      const all = await Promise.all(Array.from({ length: 9 }, () => p.query("select pg_backend_pid() as pid, pg_sleep(0.15)::text as s")));
      const counts = { total: p.totalCount, idle: p.idleCount, waiting: p.waitingCount };
      const n = (await p.query("select count(*)::int as n from pg_stat_activity where application_name = $1", [ctx.app])).rows[0].n;
      return { queries: all.length, distinctBackends: distinct(all.map((r) => r.rows[0].pid)), serverConnections: n, poolCounts: counts };
    } finally {
      await p.end();
    }
  },

  async transaction(ctx) {
    const p = pool(ctx);
    const c = await p.connect();
    try {
      const q = (text: string, values?: unknown[]) => c.query(text, values);
      await q("delete from ecodb_items where key = $1", [ctx.key]);
      await q("begin");
      await q("insert into ecodb_items (key, n) values ($1, 1)", [ctx.key]);
      await q("commit");
      await q("begin");
      await q("insert into ecodb_items (key, n) values ($1, 2)", [ctx.key]);
      await q("rollback");
      await q("begin");
      await q("insert into ecodb_items (key, n) values ($1, 3)", [ctx.key]);
      await q("savepoint s1");
      await q("insert into ecodb_items (key, n) values ($1, 4)", [ctx.key]);
      await q("rollback to savepoint s1");
      await q("commit");
      // An error inside a transaction aborts it until ROLLBACK.
      await q("begin");
      const inTx = await failure(() => q("select 1 / 0"));
      const aborted = await failure(() => q("select 1"));
      await q("rollback");
      const rows = (await q("select n from ecodb_items where key = $1 order by n", [ctx.key])).rows;
      await q("delete from ecodb_items where key = $1", [ctx.key]);
      return { committed: rows.map((r) => r.n), inTx, aborted };
    } finally {
      c.release();
      await p.end();
    }
  },

  async "constraint-error"(ctx) {
    const p = pool(ctx);
    try {
      await p.query("delete from ecodb_items where key = $1", [ctx.key]);
      await p.query("insert into ecodb_items (key, n) values ($1, 1)", [ctx.key]);
      const error = await failure(() => p.query("insert into ecodb_items (key, n) values ($1, 1)", [ctx.key]));
      const after = (await p.query("select count(*)::int as c from ecodb_items where key = $1", [ctx.key])).rows[0].c;
      await p.query("delete from ecodb_items where key = $1", [ctx.key]);
      return { error, rowsAfter: after };
    } finally {
      await p.end();
    }
  },

  async "server-terminate"(ctx) {
    const p = pool(ctx);
    try {
      const pid = (await p.query("select pg_backend_pid() as pid")).rows[0].pid;
      const running = p.query("select pg_sleep(10)::text as s").then(() => null, serr);
      await terminateWhenRunning(ctx, pid);
      const inflightError = await running;
      const after = (await p.query("select pg_backend_pid() as pid, 1 as one")).rows[0];
      return { inflightError, recovered: after.one === 1, newBackend: after.pid !== pid, idleErrors: p.idleErrors.length };
    } finally {
      await p.end();
    }
  },

  async "connect-timeout"(ctx) {
    const c = client(ctx, { connectionTimeoutMillis: 1000 }, withAddr(cfg.pgUrl, cfg.hang));
    return { error: await failure(() => c.connect()) };
  },

  async refused(ctx) {
    const c = client(ctx, {}, withAddr(cfg.pgUrl, cfg.closed));
    return { error: await failure(() => c.connect()) };
  },

  async "auth-failure"(ctx) {
    const c = client(ctx, {}, withPassword(cfg.pgUrl, "wrong-password"));
    return { error: await failure(() => c.connect()) };
  },

  async tls(ctx) {
    const ok = client(ctx, { ssl: { ca: cfg.ca } });
    await ok.connect();
    try {
      const rows = (await ok.query("select ssl, version from pg_stat_ssl where pid = pg_backend_pid()")).rows;
      const wrong = client(ctx, { ssl: { ca: cfg.wrongCa } });
      const roots = client(ctx, { ssl: true });
      return { verified: rows, wrongCa: await failure(() => wrong.connect()), defaultTrust: await failure(() => roots.connect()) };
    } finally {
      await ok.end();
    }
  },

  // The only connection checked out: the next query fails after
  // connectionTimeoutMillis, then works once the client is released.
  async "pool-exhaustion"(ctx) {
    const p = pool(ctx, { max: 1, connectionTimeoutMillis: 500 });
    try {
      const held = await p.connect();
      const error = await failure(() => p.query("select 1"));
      const queued = p.query("select 7 as n");
      held.release();
      return { error, afterRelease: (await queued).rows[0].n };
    } finally {
      await p.end();
    }
  },
};
