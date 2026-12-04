// Redis client operations for tests/compat/redis-clients.mjs, one per
// request (/api/clients/<lib>/<step>), for node-redis and ioredis. Every
// connection carries a CLIENT SETNAME name made of REDIS_CLIENT_NAME, the
// library and the step, so that the suite can count what a step leaves
// open. A step answers {"ok": true, "value": …} or {"ok": false, "error":
// {name, code, message}}; the suite compares them with next start's.
/* eslint-disable @typescript-eslint/no-explicit-any */
import { createClient, createClientPool } from "redis";
import Redis from "ioredis";

const E = process.env;
const name = (lib: string, step: string) => `${E.REDIS_CLIENT_NAME ?? "fixture"}-c-${lib}-${step}`;
const key = (suffix: string) => `${E.REDIS_KEY_PREFIX ?? "fixture"}:c:${suffix}`;
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const HELD = Symbol.for("nextrs-fixture.held-clients");

export function describe(error: any) {
  return {
    name: error?.name ?? error?.constructor?.name ?? typeof error,
    code: error?.code ?? null,
    message: String(error?.message ?? error),
    cause: error?.cause ? { name: error.cause.name ?? null, code: error.cause.code ?? null, message: String(error.cause.message ?? error.cause) } : null,
  };
}

function timebox<T>(promise: Promise<T>, ms: number, what: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  return Promise.race([
    promise.finally(() => clearTimeout(timer)),
    new Promise<T>((_, reject) => {
      timer = setTimeout(() => reject(Object.assign(new Error(`${what}: no answer in ${ms} ms`), { code: "STEP_TIMEOUT" })), ms);
    }),
  ]);
}

const runId = (info: string) => /run_id:(\w+)/.exec(info)?.[1] ?? null;

// ------------------------------------------------------------ node-redis

type NodeRedisOptions = { url?: string; tls?: Record<string, unknown>; password?: string; username?: string; retry?: boolean };
function nodeRedis(step: string, { url = E.REDIS_URL, tls, password, username, retry = false }: NodeRedisOptions = {}) {
  const client: any = createClient({
    url,
    name: name("node-redis", step),
    password,
    username,
    socket: { connectTimeout: 5000, reconnectStrategy: retry ? (n: number) => Math.min(50 * 2 ** n, 500) : false, ...(tls ? { tls: true, ...tls } : {}) } as any,
  });
  const errors: string[] = [];
  client.on("error", (e: Error) => errors.push(e.message));
  return { client, errors };
}

async function withNodeRedis<T>(step: string, options: NodeRedisOptions, fn: (client: any) => Promise<T>): Promise<T> {
  const { client } = nodeRedis(step, options);
  try {
    await client.connect();
    return await fn(client);
  } finally {
    // close() after a failed connect may throw "The client is closed".
    await client.close().catch(() => client.destroy?.());
  }
}

const tlsUrl = () => E.REDIS_TLS_URL;
const verifiedTls = () => ({ ca: E.REDIS_TLS_CA });

const nodeRedisSteps: Record<string, () => Promise<unknown>> = {
  "set-get": () =>
    withNodeRedis("set-get", {}, async (c) => {
      const k = key(`nr-sg-${Date.now()}`);
      const set = await c.set(k, "value-1");
      const get = await c.get(k);
      const missing = await c.get(key("nr-never-set"));
      const bytes = await c.set(`${k}:u`, "zäöü✓");
      const unicode = await c.get(`${k}:u`);
      const del = await c.del([k, `${k}:u`]);
      return { set, get, missing, bytes, unicode, del };
    }),
  "expire-ttl": () =>
    withNodeRedis("expire-ttl", {}, async (c) => {
      const k = key(`nr-ttl-${Date.now()}`);
      await c.set(k, "v", { EX: 30 });
      const ttl = await c.ttl(k);
      await c.set(`${k}:px`, "v", { PX: 300 });
      const before = await c.get(`${k}:px`);
      await sleep(700);
      const after = await c.get(`${k}:px`);
      const persisted = await c.persist(k);
      const ttlAfterPersist = await c.ttl(k);
      await c.del(k);
      return { ttlInRange: ttl > 25 && ttl <= 30, before, after, persisted, ttlAfterPersist, noKey: await c.ttl(k) };
    }),
  "multi-exec": () =>
    withNodeRedis("multi-exec", {}, async (c) => {
      const k = key(`nr-multi-${Date.now()}`);
      const replies = await c.multi().set(k, "1").incr(k).get(k).expire(k, 60).exec();
      const failing = await c.multi().set(`${k}:s`, "x").incr(`${k}:s`).get(`${k}:s`).exec().then(
        (r: unknown[]) => ({ replies: r.map((x: any) => (x instanceof Error ? { error: x.message } : x)) }),
        (e: any) => ({ thrown: describe(e).name }),
      );
      await c.del([k, `${k}:s`]);
      return { replies, failing };
    }),
  "watch-conflict": () =>
    withNodeRedis("watch-conflict", {}, async (c) => {
      const k = key(`nr-watch-${Date.now()}`);
      await c.set(k, "0");
      await c.watch(k);
      await withNodeRedis("watch-conflict-other", {}, (other) => other.set(k, "changed"));
      const outcome = await c.multi().set(k, "mine").exec().then(
        (r: unknown) => ({ committed: r }),
        (e: any) => ({ aborted: describe(e).name }),
      );
      const value = await c.get(k);
      await c.del(k);
      return { ...outcome, value };
    }),
  "reconnect-kill": async () => {
    const { client: victim, errors } = nodeRedis("reconnect-kill", { retry: true });
    let reconnecting = 0;
    victim.on("reconnecting", () => reconnecting++);
    try {
      await victim.connect();
      const id = await victim.clientId();
      const ready = new Promise<void>((resolve) => victim.once("ready", () => resolve()));
      const killed = await withNodeRedis("reconnect-killer", {}, (k) => k.sendCommand(["CLIENT", "KILL", "ID", String(id)]));
      await timebox(ready, 10_000, "reconnect");
      const newId = await victim.clientId();
      return { killed, changed: newId !== id, reconnected: reconnecting > 0, pong: await victim.ping(), sawError: errors.length > 0 };
    } finally {
      await victim.close().catch(() => victim.destroy?.());
    }
  },
  restart: async () => {
    const { client, errors } = nodeRedis("restart", { url: E.REDIS_RESTART_URL, retry: true });
    let reconnecting = 0;
    client.on("reconnecting", () => reconnecting++);
    try {
      await client.connect();
      const first = runId(await client.info("server"));
      // The suite restarts this Redis now; wait until a new server answers.
      for (const deadline = Date.now() + 100_000; Date.now() < deadline; await sleep(200)) {
        try {
          const id = runId(await timebox(client.info("server") as Promise<string>, 2000, "info"));
          if (id && id !== first) return { restarted: true, reconnected: reconnecting > 0, pong: await client.ping(), sawError: errors.length > 0 };
        } catch {}
      }
      return { restarted: false, reconnecting, errors: errors.slice(0, 3) };
    } finally {
      await client.close().catch(() => client.destroy?.());
    }
  },
  "auth-none": () => withNodeRedis("auth-none", { url: E.REDIS_AUTH_URL }, (c) => c.ping()),
  "auth-wrong-password": () => withNodeRedis("auth-wrong-password", { url: E.REDIS_AUTH_URL, password: "not-the-password" }, (c) => c.ping()),
  "auth-password": () =>
    withNodeRedis("auth-password", { url: E.REDIS_AUTH_URL, password: E.REDIS_AUTH_PASSWORD }, async (c) => ({ pong: await c.ping(), whoami: await c.sendCommand(["ACL", "WHOAMI"]) })),
  "acl-user": () =>
    withNodeRedis("acl-user", { url: E.REDIS_AUTH_URL, username: "fixture", password: E.REDIS_ACL_PASSWORD }, async (c) => ({ pong: await c.ping(), whoami: await c.sendCommand(["ACL", "WHOAMI"]) })),
  "acl-wrong-user": () => withNodeRedis("acl-wrong-user", { url: E.REDIS_AUTH_URL, username: "nobody", password: "nothing" }, (c) => c.ping()),
  "tls-verified": () =>
    withNodeRedis("tls-verified", { url: tlsUrl(), tls: verifiedTls() }, async (c) => {
      const k = key(`nr-tls-${Date.now()}`);
      await c.set(k, "over-tls", { EX: 30 });
      return { pong: await c.ping(), get: await c.get(k), del: await c.del(k) };
    }),
  "tls-wrong-ca": () => withNodeRedis("tls-wrong-ca", { url: tlsUrl(), tls: { ca: E.REDIS_WRONG_CA } }, (c) => c.ping()),
  "tls-default-roots": () => withNodeRedis("tls-default-roots", { url: tlsUrl(), tls: {} }, (c) => c.ping()),
  "tls-wrong-servername": () => withNodeRedis("tls-wrong-servername", { url: tlsUrl(), tls: { ...verifiedTls(), servername: "redis.invalid" } }, (c) => c.ping()),
  "tls-insecure": () => withNodeRedis("tls-insecure", { url: tlsUrl(), tls: { rejectUnauthorized: false } }, (c) => c.ping()),
  "tls-plain-to-tls-port": () => withNodeRedis("tls-plain-to-tls-port", { url: tlsUrl()!.replace("rediss:", "redis:") }, (c) => timebox(c.ping(), 5000, "ping")),
  unlisted: () => withNodeRedis("unlisted", { url: E.REDIS_UNLISTED_URL }, (c) => c.ping()),
  "closed-port": () => withNodeRedis("closed-port", { url: E.REDIS_CLOSED_URL }, (c) => c.ping()),
  pool: async () => {
    const pool: any = createClientPool({ url: E.REDIS_URL, name: name("node-redis", "pool") } as any, { minimum: 2, maximum: 4 });
    pool.on("error", () => {});
    try {
      await pool.connect();
      const k = key(`nr-pool-${Date.now()}`);
      const results = await Promise.all(Array.from({ length: 12 }, () => pool.incr(k)));
      const list: string = await pool.sendCommand(["CLIENT", "LIST"]);
      const open = list.split("\n").filter((l) => l.includes(`name=${name("node-redis", "pool")}`)).length;
      await pool.del(k);
      return { max: Math.max(...results), distinct: new Set(results).size, openWithinBounds: open >= 2 && open <= 4 };
    } finally {
      await pool.close().catch(() => pool.destroy?.());
    }
  },
  hold: async () => {
    const g = globalThis as any;
    g[HELD] ??= [];
    for (let i = 0; i < 2; i++) {
      const { client } = nodeRedis("hold", { retry: true });
      await client.connect();
      g[HELD].push(() => client.close());
    }
    return { held: g[HELD].length };
  },
  release: async () => {
    const g = globalThis as any;
    const held = g[HELD] ?? [];
    g[HELD] = [];
    await Promise.all(held.map((close: () => Promise<void>) => close().catch(() => {})));
    return { released: held.length };
  },
};

// ------------------------------------------------------------ ioredis

type IoOptions = { url?: string; tls?: Record<string, unknown>; password?: string; username?: string; retry?: boolean };
function ioredis(step: string, { url = E.REDIS_URL, tls, password, username, retry = false }: IoOptions = {}) {
  const errors: string[] = [];
  const emitted: unknown[] = [];
  const client: any = new (Redis as any)(url, {
    connectionName: name("ioredis", step),
    lazyConnect: true,
    connectTimeout: 5000,
    password,
    username,
    maxRetriesPerRequest: retry ? 20 : 0,
    retryStrategy: retry ? (n: number) => Math.min(50 * 2 ** n, 500) : () => null,
    ...(tls ? { tls } : {}),
  });
  client.on("error", (e: Error) => {
    errors.push(e.message);
    emitted.push(e);
  });
  return { client, errors, emitted };
}

// ioredis rejects a failed connection with "Connection is closed." and
// reports why only through its "error" event: the first such error becomes
// the rejection's cause.
async function withIoredis<T>(step: string, options: IoOptions, fn: (client: any) => Promise<T>): Promise<T> {
  const { client, emitted } = ioredis(step, options);
  try {
    await client.connect();
    return await fn(client);
  } catch (error: any) {
    if (emitted.length && error && typeof error === "object" && !error.cause) error.cause = emitted[0];
    throw error;
  } finally {
    if (client.status === "ready") await client.quit().catch(() => client.disconnect());
    else client.disconnect();
  }
}

const ioredisSteps: Record<string, () => Promise<unknown>> = {
  "set-get": () =>
    withIoredis("set-get", {}, async (c) => {
      const k = key(`io-sg-${Date.now()}`);
      const set = await c.set(k, "value-1");
      const get = await c.get(k);
      const missing = await c.get(key("io-never-set"));
      const bytes = await c.set(`${k}:u`, "zäöü✓");
      const unicode = await c.get(`${k}:u`);
      const del = await c.del(k, `${k}:u`);
      return { set, get, missing, bytes, unicode, del };
    }),
  "expire-ttl": () =>
    withIoredis("expire-ttl", {}, async (c) => {
      const k = key(`io-ttl-${Date.now()}`);
      await c.set(k, "v", "EX", 30);
      const ttl = await c.ttl(k);
      await c.set(`${k}:px`, "v", "PX", 300);
      const before = await c.get(`${k}:px`);
      await sleep(700);
      const after = await c.get(`${k}:px`);
      const persisted = await c.persist(k);
      const ttlAfterPersist = await c.ttl(k);
      await c.del(k);
      return { ttlInRange: ttl > 25 && ttl <= 30, before, after, persisted, ttlAfterPersist, noKey: await c.ttl(k) };
    }),
  "multi-exec": () =>
    withIoredis("multi-exec", {}, async (c) => {
      const k = key(`io-multi-${Date.now()}`);
      const replies = (await c.multi().set(k, "1").incr(k).get(k).expire(k, 60).exec()).map(([e, v]: [Error | null, unknown]) => (e ? { error: e.message } : v));
      const failing = (await c.multi().set(`${k}:s`, "x").incr(`${k}:s`).get(`${k}:s`).exec()).map(([e, v]: [Error | null, unknown]) => (e ? { error: e.message } : v));
      await c.del(k, `${k}:s`);
      return { replies, failing: { replies: failing } };
    }),
  "watch-conflict": () =>
    withIoredis("watch-conflict", {}, async (c) => {
      const k = key(`io-watch-${Date.now()}`);
      await c.set(k, "0");
      await c.watch(k);
      await withIoredis("watch-conflict-other", {}, (other) => other.set(k, "changed"));
      const result = await c.multi().set(k, "mine").exec();
      const value = await c.get(k);
      await c.del(k);
      return { ...(result === null ? { aborted: "null" } : { committed: result }), value };
    }),
  "reconnect-kill": async () => {
    const { client: victim, errors } = ioredis("reconnect-kill", { retry: true });
    let reconnecting = 0;
    victim.on("reconnecting", () => reconnecting++);
    try {
      await victim.connect();
      const id = await victim.client("ID");
      const ready = new Promise<void>((resolve) => victim.once("ready", () => resolve()));
      const killed = await withIoredis("reconnect-killer", {}, (k) => k.client("KILL", "ID", String(id)));
      await timebox(ready, 10_000, "reconnect");
      const newId = await victim.client("ID");
      return { killed, changed: newId !== id, reconnected: reconnecting > 0, pong: await victim.ping(), sawError: errors.length > 0 };
    } finally {
      await victim.quit().catch(() => victim.disconnect());
    }
  },
  restart: async () => {
    const { client, errors } = ioredis("restart", { url: E.REDIS_RESTART_URL, retry: true });
    let reconnecting = 0;
    client.on("reconnecting", () => reconnecting++);
    try {
      await client.connect();
      const first = runId(await client.info("server"));
      for (const deadline = Date.now() + 100_000; Date.now() < deadline; await sleep(200)) {
        try {
          const id = runId(await timebox(client.info("server") as Promise<string>, 2000, "info"));
          if (id && id !== first) return { restarted: true, reconnected: reconnecting > 0, pong: await client.ping(), sawError: errors.length > 0 };
        } catch {}
      }
      return { restarted: false, reconnecting, errors: errors.slice(0, 3) };
    } finally {
      await client.quit().catch(() => client.disconnect());
    }
  },
  "auth-none": () => withIoredis("auth-none", { url: E.REDIS_AUTH_URL }, (c) => c.ping()),
  "auth-wrong-password": () => withIoredis("auth-wrong-password", { url: E.REDIS_AUTH_URL, password: "not-the-password" }, (c) => c.ping()),
  "auth-password": () =>
    withIoredis("auth-password", { url: E.REDIS_AUTH_URL, password: E.REDIS_AUTH_PASSWORD }, async (c) => ({ pong: await c.ping(), whoami: await c.call("ACL", "WHOAMI") })),
  "acl-user": () =>
    withIoredis("acl-user", { url: E.REDIS_AUTH_URL, username: "fixture", password: E.REDIS_ACL_PASSWORD }, async (c) => ({ pong: await c.ping(), whoami: await c.call("ACL", "WHOAMI") })),
  "acl-wrong-user": () => withIoredis("acl-wrong-user", { url: E.REDIS_AUTH_URL, username: "nobody", password: "nothing" }, (c) => c.ping()),
  "tls-verified": () =>
    withIoredis("tls-verified", { url: tlsUrl(), tls: verifiedTls() }, async (c) => {
      const k = key(`io-tls-${Date.now()}`);
      await c.set(k, "over-tls", "EX", 30);
      return { pong: await c.ping(), get: await c.get(k), del: await c.del(k) };
    }),
  "tls-wrong-ca": () => withIoredis("tls-wrong-ca", { url: tlsUrl(), tls: { ca: E.REDIS_WRONG_CA } }, (c) => c.ping()),
  "tls-default-roots": () => withIoredis("tls-default-roots", { url: tlsUrl(), tls: {} }, (c) => c.ping()),
  "tls-wrong-servername": () => withIoredis("tls-wrong-servername", { url: tlsUrl(), tls: { ...verifiedTls(), servername: "redis.invalid" } }, (c) => c.ping()),
  "tls-insecure": () => withIoredis("tls-insecure", { url: tlsUrl(), tls: { rejectUnauthorized: false } }, (c) => c.ping()),
  "tls-plain-to-tls-port": () => withIoredis("tls-plain-to-tls-port", { url: tlsUrl()!.replace("rediss:", "redis:") }, (c) => timebox(c.ping(), 5000, "ping")),
  unlisted: () => withIoredis("unlisted", { url: E.REDIS_UNLISTED_URL }, (c) => c.ping()),
  "closed-port": () => withIoredis("closed-port", { url: E.REDIS_CLOSED_URL }, (c) => c.ping()),
  hold: async () => {
    const g = globalThis as any;
    g[HELD] ??= [];
    for (let i = 0; i < 2; i++) {
      const { client } = ioredis("hold", { retry: true });
      await client.connect();
      g[HELD].push(() => client.quit());
    }
    return { held: g[HELD].length };
  },
  release: nodeRedisSteps.release,
};

export const steps: Record<string, Record<string, () => Promise<unknown>>> = { "node-redis": nodeRedisSteps, ioredis: ioredisSteps };

export async function runStep(lib: string, step: string) {
  const fn = steps[lib]?.[step];
  if (!fn) return { ok: false, error: { name: "UnknownStep", code: null, message: `${lib}/${step}`, cause: null } };
  try {
    return { ok: true, value: await timebox(fn(), step === "restart" ? 120_000 : 20_000, step) };
  } catch (error) {
    return { ok: false, error: describe(error) };
  }
}
