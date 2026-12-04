// mysql2 3.26 scenarios. Every connection uses TLS verified against the
// test CA, host name included (verifyIdentity), except `plaintext`.
// MySQL 8.4's caching_sha2_password sends the password in the clear over
// TLS; without TLS, a first login (cold authentication cache) encrypts it
// with the server's RSA key (crypto.publicEncrypt).
import mysql from "mysql2/promise";
import { cfg, type Ctx, distinct, failure, type Scenario, serr, warm, waitFor, within } from "./harness";

function base(ctx: Ctx, url = cfg.mysqlUrl): mysql.ConnectionOptions {
  const u = new URL(url);
  return {
    host: u.hostname,
    port: Number(u.port || 3306),
    user: decodeURIComponent(u.username),
    password: decodeURIComponent(u.password),
    database: u.pathname.slice(1),
    ssl: { ca: cfg.ca, verifyIdentity: true },
    connectTimeout: 30_000,
    connectAttributes: { program_name: ctx.app },
  };
}
const addr = (a: string) => ({ host: a.slice(0, a.lastIndexOf(":")), port: Number(a.slice(a.lastIndexOf(":") + 1)) });

const connect = async (ctx: Ctx, opts: mysql.ConnectionOptions = {}) => {
  const c = await mysql.createConnection({ ...base(ctx), ...opts });
  c.on("error", () => {});
  return c;
};
const pool = (ctx: Ctx, opts: mysql.PoolOptions = {}) => {
  const p = mysql.createPool({ ...base(ctx), connectionLimit: 1, ...opts });
  return p;
};

export const scenarios: Record<string, Scenario> = {
  async cold(ctx) {
    const c = await connect(ctx);
    try {
      const [rows] = await c.query("select 1 + ? as n, current_user() as user", [1]);
      const [tls] = await c.query<mysql.RowDataPacket[]>("show session status where Variable_name in ('Ssl_version')");
      return { rows, tls };
    } finally {
      await c.end();
    }
  },

  warm: (ctx) =>
    warm(ctx, "mysql2.warm", () => pool(ctx, { connectionLimit: 2, idleTimeout: 3_600_000, maxIdle: 2 }), async (p) => (await p.query("select 2 + ? as n", [2]))[0]),

  async concurrent(ctx) {
    const p = pool(ctx, { connectionLimit: 4 });
    try {
      const all = await Promise.all(Array.from({ length: 16 }, (_, i) => p.query<mysql.RowDataPacket[]>("select ? * 2 as v, sleep(0.02) as s", [i])));
      return { values: all.map(([r]) => Number(r[0].v)) };
    } finally {
      await p.end();
    }
  },

  async pool(ctx) {
    const p = pool(ctx, { connectionLimit: 3 });
    try {
      const all = await Promise.all(Array.from({ length: 9 }, () => p.query<mysql.RowDataPacket[]>("select connection_id() as id, sleep(0.15) as s")));
      const [[{ n }]] = await p.query<mysql.RowDataPacket[]>(
        "select count(*) as n from performance_schema.session_account_connect_attrs where attr_name = 'program_name' and attr_value = ?",
        [ctx.app],
      );
      return { queries: all.length, distinctBackends: distinct(all.map(([r]) => r[0].id)), serverConnections: Number(n) };
    } finally {
      await p.end();
    }
  },

  async transaction(ctx) {
    const c = await connect(ctx);
    try {
      await c.query("delete from ecodb_items where k = ?", [ctx.key]);
      await c.beginTransaction();
      await c.execute("insert into ecodb_items (k, n) values (?, 1)", [ctx.key]);
      await c.commit();
      await c.beginTransaction();
      await c.execute("insert into ecodb_items (k, n) values (?, 2)", [ctx.key]);
      await c.rollback();
      await c.beginTransaction();
      await c.execute("insert into ecodb_items (k, n) values (?, 3)", [ctx.key]);
      await c.query("savepoint s1");
      await c.execute("insert into ecodb_items (k, n) values (?, 4)", [ctx.key]);
      await c.query("rollback to savepoint s1");
      await c.commit();
      const [rows] = await c.query<mysql.RowDataPacket[]>("select n from ecodb_items where k = ? order by n", [ctx.key]);
      await c.query("delete from ecodb_items where k = ?", [ctx.key]);
      return { committed: rows.map((r) => r.n) };
    } finally {
      await c.end();
    }
  },

  async "constraint-error"(ctx) {
    const c = await connect(ctx);
    try {
      await c.query("delete from ecodb_items where k = ?", [ctx.key]);
      await c.execute("insert into ecodb_items (k, n) values (?, 1)", [ctx.key]);
      const error = await failure(() => c.execute("insert into ecodb_items (k, n) values (?, 1)", [ctx.key]));
      const [[{ n }]] = await c.query<mysql.RowDataPacket[]>("select count(*) as n from ecodb_items where k = ?", [ctx.key]);
      await c.query("delete from ecodb_items where k = ?", [ctx.key]);
      return { error, rowsAfter: Number(n) };
    } finally {
      await c.end();
    }
  },

  // KILL (the connection) while a query runs, then the pool again.
  async "server-terminate"(ctx) {
    const p = pool(ctx);
    const admin = await connect(ctx);
    try {
      const [[{ id }]] = await p.query<mysql.RowDataPacket[]>("select connection_id() as id");
      const running = p.query("select sleep(10) as s").then(() => null, serr);
      await waitFor(async () => {
        const [r] = await admin.query<mysql.RowDataPacket[]>("select 1 from information_schema.processlist where id = ? and info like '%sleep(10)%'", [id]);
        return r.length === 1;
      });
      await admin.query(`kill ${Number(id)}`);
      const inflightError = await running;
      const [[after]] = await p.query<mysql.RowDataPacket[]>("select connection_id() as id, 1 as one");
      return { inflightError, recovered: after.one === 1, newBackend: after.id !== id };
    } finally {
      await Promise.all([p.end(), admin.end()]);
    }
  },

  async "connect-timeout"(ctx) {
    return { error: await failure(() => connect(ctx, { ...addr(cfg.hang), connectTimeout: 1000 })) };
  },
  async refused(ctx) {
    return { error: await failure(() => connect(ctx, addr(cfg.closed))) };
  },
  async "auth-failure"(ctx) {
    return { error: await failure(() => connect(ctx, { password: "wrong-password" })) };
  },

  async tls(ctx) {
    const c = await connect(ctx);
    try {
      const [status] = await c.query<mysql.RowDataPacket[]>("show session status where Variable_name in ('Ssl_version', 'Ssl_cipher')");
      return {
        verified: Object.fromEntries(status.map((r) => [r.Variable_name, r.Value])),
        wrongCa: await failure(() => connect(ctx, { ssl: { ca: cfg.wrongCa, verifyIdentity: true } })),
        defaultTrust: await failure(() => connect(ctx, { ssl: {} })),
      };
    } finally {
      await c.end();
    }
  },

  // connectionLimit 1: without waiting, a second query fails at once;
  // with waiting, it queues until the connection is released.
  async "pool-exhaustion"(ctx) {
    const noWait = pool(ctx, { waitForConnections: false });
    const queue = pool(ctx);
    try {
      const held = await noWait.getConnection();
      const error = await failure(() => noWait.query("select 1"));
      held.release();
      const heldQ = await queue.getConnection();
      const queued = queue.query<mysql.RowDataPacket[]>("select 7 as n");
      const whileHeld = await within(500, queued);
      heldQ.release();
      const [[{ n }]] = await queued;
      return { error, settledWhileHeld: whileHeld.settled, afterRelease: n };
    } finally {
      await Promise.all([noWait.end(), queue.end()]);
    }
  },

  // No TLS. The runner empties the server's authentication cache first, so
  // the login is a full caching_sha2_password exchange: mysql2 asks the
  // server for its RSA key (allowed only with allowPublicKeyRetrieval, as
  // anyone on the path could substitute the key) and encrypts the password
  // with it.
  async plaintext(ctx) {
    const c = await connect(ctx, { ssl: undefined, allowPublicKeyRetrieval: true });
    try {
      const [rows] = await c.query("select 1 + ? as n", [1]);
      const [tls] = await c.query<mysql.RowDataPacket[]>("show session status where Variable_name = 'Ssl_version'");
      return { rows, tls };
    } finally {
      await c.end();
    }
  },
};
