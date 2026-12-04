// postgres.js 4.2 scenarios.
import postgres from "postgres";
import { cfg, type Ctx, distinct, failure, type Scenario, serr, warm, waitFor, within, withAddr, withPassword } from "./harness";

type Options = postgres.Options<Record<string, postgres.PostgresType>>;
const client = (ctx: Ctx, opts: Options = {}, url = cfg.pgUrl) =>
  postgres(url, { max: 1, connect_timeout: 30, onnotice: () => {}, connection: { application_name: ctx.app }, ...opts });
const end = (sql: postgres.Sql) => sql.end({ timeout: 5 });

async function terminateWhenRunning(admin: postgres.Sql, pid: number) {
  await waitFor(async () => (await admin`select 1 from pg_stat_activity where pid = ${pid} and state = 'active' and query like '%pg_sleep%'`).length === 1);
  await admin`select pg_terminate_backend(${pid})`;
}

export const scenarios: Record<string, Scenario> = {
  async cold(ctx) {
    const sql = client(ctx);
    try {
      const rows = await sql`select 1 + ${1}::int as n, current_user as "user", (select ssl from pg_stat_ssl where pid = pg_backend_pid()) as ssl`;
      return { rows: [...rows] };
    } finally {
      await end(sql);
    }
  },

  warm: (ctx) =>
    warm(ctx, "postgres.warm", () => client(ctx, { max: 2 }), async (sql) => [...(await sql`select 2 + ${2}::int as n`)]),

  async concurrent(ctx) {
    const sql = client(ctx, { max: 4 });
    try {
      const all = await Promise.all(Array.from({ length: 16 }, (_, i) => sql`select ${i}::int * 2 as v, pg_sleep(0.02)::text as s`));
      return { values: all.map((r) => r[0].v) };
    } finally {
      await end(sql);
    }
  },

  async pool(ctx) {
    const sql = client(ctx, { max: 3 });
    try {
      const all = await Promise.all(Array.from({ length: 9 }, () => sql`select pg_backend_pid() as pid, pg_sleep(0.15)::text as s`));
      const [{ n }] = await sql`select count(*)::int as n from pg_stat_activity where application_name = ${ctx.app}`;
      return { queries: all.length, distinctBackends: distinct(all.map((r) => r[0].pid)), serverConnections: n };
    } finally {
      await end(sql);
    }
  },

  async transaction(ctx) {
    const sql = client(ctx);
    try {
      await sql`delete from ecodb_items where key = ${ctx.key}`;
      await sql.begin(async (tx) => { await tx`insert into ecodb_items (key, n) values (${ctx.key}, 1)`; });
      const rollback = await failure(() => sql.begin(async (tx) => {
        await tx`insert into ecodb_items (key, n) values (${ctx.key}, 2)`;
        throw new Error("rollback requested");
      }));
      const savepoint = await sql.begin(async (tx) => {
        await tx`insert into ecodb_items (key, n) values (${ctx.key}, 3)`;
        const inner = await failure(() => tx.savepoint(async (sp) => {
          await sp`insert into ecodb_items (key, n) values (${ctx.key}, 4)`;
          throw new Error("savepoint rollback");
        }));
        return inner;
      });
      const rows = await sql`select n from ecodb_items where key = ${ctx.key} order by n`;
      await sql`delete from ecodb_items where key = ${ctx.key}`;
      return { committed: rows.map((r) => r.n), rollback, savepoint };
    } finally {
      await end(sql);
    }
  },

  async "constraint-error"(ctx) {
    const sql = client(ctx);
    try {
      await sql`delete from ecodb_items where key = ${ctx.key}`;
      await sql`insert into ecodb_items (key, n) values (${ctx.key}, 1)`;
      const error = await failure(() => sql`insert into ecodb_items (key, n) values (${ctx.key}, 1)`);
      const after = await sql`select count(*)::int as c from ecodb_items where key = ${ctx.key}`;
      await sql`delete from ecodb_items where key = ${ctx.key}`;
      return { error, rowsAfter: after[0].c };
    } finally {
      await end(sql);
    }
  },

  // pg_terminate_backend while a query runs, then the same client again.
  async "server-terminate"(ctx) {
    const sql = client(ctx);
    const admin = client(ctx);
    try {
      const [{ pid }] = await sql`select pg_backend_pid() as pid`;
      const running = sql`select pg_sleep(10)::text as s`.then(() => null, serr);
      await terminateWhenRunning(admin, pid);
      const inflightError = await running;
      const after = await sql`select pg_backend_pid() as pid, 1 as one`;
      return { inflightError, recovered: after[0].one === 1, newBackend: after[0].pid !== pid };
    } finally {
      await Promise.all([end(sql), end(admin)]);
    }
  },

  async "connect-timeout"(ctx) {
    const sql = client(ctx, { connect_timeout: 1 }, withAddr(cfg.pgUrl, cfg.hang));
    try {
      return { error: await failure(() => sql`select 1`) };
    } finally {
      await sql.end({ timeout: 0 });
    }
  },

  async refused(ctx) {
    const sql = client(ctx, {}, withAddr(cfg.pgUrl, cfg.closed));
    try {
      return { error: await failure(() => sql`select 1`) };
    } finally {
      await sql.end({ timeout: 0 });
    }
  },

  async "auth-failure"(ctx) {
    const sql = client(ctx, {}, withPassword(cfg.pgUrl, "wrong-password"));
    try {
      return { error: await failure(() => sql`select 1`) };
    } finally {
      await sql.end({ timeout: 0 });
    }
  },

  // STARTTLS (SSLRequest) with full verification against the test CA, then
  // the negative controls: an unrelated CA, and the default trust store.
  async tls(ctx) {
    const ok = client(ctx, { ssl: { ca: cfg.ca } });
    const wrong = client(ctx, { ssl: { ca: cfg.wrongCa } });
    const roots = client(ctx, { ssl: true });
    try {
      const rows = await ok`select ssl, version from pg_stat_ssl where pid = pg_backend_pid()`;
      return {
        verified: [...rows],
        wrongCa: await failure(() => wrong`select 1`),
        defaultTrust: await failure(() => roots`select 1`),
      };
    } finally {
      await Promise.all([end(ok), wrong.end({ timeout: 0 }), roots.end({ timeout: 0 })]);
    }
  },

  // postgres.js has no acquire timeout: with its only connection reserved,
  // a query waits in the queue and runs once the connection is released.
  async "pool-exhaustion"(ctx) {
    const sql = client(ctx, { max: 1 });
    try {
      const reserved = await sql.reserve();
      const queued = sql`select 7 as n`;
      const whileHeld = await within(500, queued.then((r) => r[0].n));
      reserved.release();
      const n = (await queued)[0].n;
      return { settledWhileHeld: whileHeld.settled, afterRelease: n };
    } finally {
      await end(sql);
    }
  },
};
