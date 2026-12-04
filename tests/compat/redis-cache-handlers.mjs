// Redis-backed custom cache handlers (fixtures/next-ecosystem-redis) under
// next start and NextRS (1 and 4 isolates, and 4 isolates without NextRS's
// shared cache) on the same build: "use cache" through an ES module handler
// (node-redis) and "use cache: remote" through a CommonJS one (ioredis),
// the legacy cacheHandler (CommonJS, or with --variant esm-legacy an ES
// module class) for ISR pages and route handlers; writes and reads,
// expiry, revalidateTag, updateTag, revalidatePath, time-based ISR,
// concurrent requests, visibility across isolates, a handler that throws,
// Redis unavailable, Redis restarted, the server restarted, an isolate
// replaced, the handlers' connections; and what an ES module handler can
// import or read (probe/install.mjs), including the files NextRS must
// refuse.
//
//   node tests/compat/redis-cache-handlers.mjs --prepare --project DIR --outside DIR
//   node tests/compat/redis-cache-handlers.mjs --project DIR --nextrs BIN --upstream URL --outside DIR \
//        [--variant default|esm-legacy] [--isolates 1,4] [--no-shared-control] [--escape]
//        [--port 5530] [--json FILE] [--only a,b]
//
// --prepare makes what the esm-escape build and the probes need, before
// next build: DIR/outside.mjs (outside the project), the link
// cache-handlers/escape -> DIR and a project .env with a dummy value.
// --escape also starts both servers on the esm-escape build: next start
// loads the handler through the link, NextRS must refuse to start.
//
// Redis endpoints: tests/compat/redis-lib.mjs. REDIS_CACHE_RESTART_CMD,
// REDIS_CACHE_STOP_CMD and REDIS_CACHE_START_CMD restart, stop and start the
// Redis at REDIS_CACHE_URL. Each server has its own key prefix and
// connection names, so that the servers never see each other's entries.
import { existsSync, lstatSync, mkdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { clientsNamed, endpoints, generation, parseArgs, redis, reporter, shell, sleep, startServer, waitHealthy } from "./redis-lib.mjs";

const args = parseArgs();
if (!args.project || !args.outside) {
  console.error("usage: redis-cache-handlers.mjs [--prepare] --project DIR --outside DIR [--nextrs BIN --upstream URL ...]");
  process.exit(2);
}
const project = resolve(args.project);
const outside = resolve(args.outside);

function prepare() {
  mkdirSync(outside, { recursive: true });
  writeFileSync(join(outside, "outside.mjs"), 'export const marker = "outside";\n');
  const link = join(project, "cache-handlers/escape");
  if (!existsSync(link) && !(() => { try { return lstatSync(link).isSymbolicLink(); } catch { return false; } })()) symlinkSync(outside, link, "dir");
  writeFileSync(join(project, ".env"), "FIXTURE_DOTENV_MARKER=not-a-secret\n");
}
if (args.prepare) {
  prepare();
  console.log(`prepared ${outside}, ${project}/cache-handlers/escape, ${project}/.env`);
  process.exit(0);
}
if (!args.nextrs || !args.upstream) {
  console.error("--nextrs and --upstream are required");
  process.exit(2);
}
prepare();
const env = endpoints();
const upstream = args.upstream;
const variant = args.variant ?? "default";
const dist = variant === "default" ? ".next" : `.next-${variant}`;
const isolateCounts = String(args.isolates ?? "1,4").split(",").map(Number);
const basePort = Number(args.port ?? 5530);
const only = args.only ? new Set(String(args.only).split(",")) : null;
const run = Date.now().toString(36);
const cacheUrl = env.REDIS_CACHE_URL;
const cmd = (name) => {
  const c = process.env[name];
  if (!c) throw new Error(`${name} is required`);
  return c;
};

const manifest = JSON.parse(readFileSync(join(project, dist, "server/server-reference-manifest.json"), "utf8"));
const invalidateId = Object.entries(manifest.node).find(([, v]) => v.exportedName === "invalidate")?.[0];
if (!invalidateId) throw new Error("no invalidate action in the build");

// ---------------------------------------------------------------- helpers
const hits = async (key) => (await (await fetch(`${upstream}/hits?key=${encodeURIComponent(key)}`)).json()).hits;
async function page(base, path) {
  const r = await fetch(`${base}${path}`);
  const body = await r.text();
  const m = [...body.matchAll(/key=([\w-]+) hit=(\d+) at=(\d+)/g)].at(-1);
  const plain = /plain at=(\d+)/.exec(body);
  return { status: r.status, cache: r.headers.get("x-nextjs-cache"), at: m?.[3] ?? plain?.[1] ?? null, iso: /iso=(\w+)/.exec(body)?.[1] ?? null };
}
async function json(base, path) {
  const r = await fetch(`${base}${path}`);
  return { status: r.status, cache: r.headers.get("x-nextjs-cache"), body: await r.json().catch(() => null) };
}
const revalidate = (base, body) =>
  fetch(`${base}/api/revalidate`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) }).then((r) => r.status);
async function action(base, how, target) {
  const form = new FormData();
  form.append("_1_how", how);
  form.append("_1_target", target);
  form.append("0", '["$K1"]');
  const r = await fetch(`${base}/action`, { method: "POST", body: form, headers: { origin: base, "next-action": invalidateId, accept: "text/x-component" } });
  await r.text();
  return r.status;
}
const generations = (values) => {
  const seen = [];
  return values.map((v) => (seen.includes(v) ? seen.indexOf(v) : seen.push(v) - 1));
};
async function until(fn, ok, ms = 10_000, every = 200) {
  let value = await fn();
  for (const deadline = Date.now() + ms; !ok(value) && Date.now() < deadline; await sleep(every)) value = await fn();
  return value;
}
async function keys(pattern) {
  const out = [];
  let cursor = "0";
  do {
    const [reply] = await redis(cacheUrl, [["SCAN", cursor, "MATCH", pattern, "COUNT", "1000"]]);
    cursor = reply[0];
    out.push(...reply[1]);
  } while (cursor !== "0");
  return out;
}
const pttl = async (key) => (await redis(cacheUrl, [["PTTL", key]]))[0];
const cacheRedisUp = async () => redis(cacheUrl, [["PING"]]).then(() => true, () => false);
async function handlerConnections(label) {
  const names = await clientsNamed(cacheUrl, `${label}-h-`).catch(() => []);
  const by = {};
  for (const n of names) by[n.slice(label.length + 3)] = (by[n.slice(label.length + 3)] ?? 0) + 1;
  return by;
}

// ---------------------------------------------------------------- scenarios
// Each returns an outcome; `same(o)` is the part that must equal next
// start's; `ok(o)` is the scenario's own oracle (both servers must pass it).
const scenarios = [];
const scenario = (name, fn, { ok, same = (o) => o, known } = {}) => scenarios.push({ name, fn, ok, same, known });

scenario(
  "use-cache-write-read",
  async ({ base, label }, k) => {
    const views = [await page(base, `/cached?key=${k}`), await page(base, `/cached?key=${k}`), await page(base, `/cached?key=${k}`)];
    const stored = await keys(`${label}:default:*`);
    const ttls = await Promise.all(stored.map(pttl));
    return { statuses: views.map((v) => v.status), generations: generations(views.map((v) => v.at)), executions: await hits(`default-${k}`), stored: stored.length > 0, ttlSet: ttls.every((t) => t > 0) };
  },
  { ok: (o) => o.executions === 1 && o.generations.join() === "0,0,0" && o.stored && o.ttlSet },
);
scenario(
  "remote-write-read",
  async ({ base, label }, k) => {
    const views = [await page(base, `/remote?key=${k}`), await page(base, `/remote?key=${k}`)];
    return { statuses: views.map((v) => v.status), generations: generations(views.map((v) => v.at)), executions: await hits(`remote-${k}`), stored: (await keys(`${label}:remote:*`)).length > 0 };
  },
  { ok: (o) => o.executions === 1 && o.generations.join() === "0,0" && o.stored },
);
scenario(
  "expiration",
  async ({ base }, k) => {
    const a = await page(base, `/short?key=${k}`);
    const b = await page(base, `/short?key=${k}`);
    await sleep(5000);
    const c = await page(base, `/short?key=${k}`);
    const d = await page(base, `/short?key=${k}`);
    return { generations: generations([a.at, b.at, c.at, d.at]), executions: await hits(`short-${k}`) };
  },
  { ok: (o) => o.generations.join() === "0,0,1,1" && o.executions === 2 },
);
scenario(
  "revalidate-tag-max",
  async ({ base }, k) => {
    const a = await page(base, `/cached?key=${k}`);
    const status = await revalidate(base, { tag: `default-${k}` });
    const b = await page(base, `/cached?key=${k}`);
    const later = await until(() => page(base, `/cached?key=${k}`), (v) => v.at !== a.at);
    return { status, staleOnce: b.at === a.at, fresh: later.at !== a.at, executions: await hits(`default-${k}`) };
  },
  { ok: (o) => o.status === 200 && o.fresh && o.executions === 2 },
);
scenario(
  "revalidate-tag-expire-now",
  async ({ base }, k) => {
    const a = await page(base, `/cached?key=${k}`);
    const status = await revalidate(base, { tag: `default-${k}`, profile: { expire: 0 } });
    const b = await page(base, `/cached?key=${k}`);
    return { status, generations: generations([a.at, b.at]), executions: await hits(`default-${k}`) };
  },
  // Next runs the function again for the request (and, on both servers,
  // once more in the background): at least two executions.
  { ok: (o) => o.status === 200 && o.generations.join() === "0,1" && o.executions >= 2 },
);
scenario(
  "update-tag-action",
  async ({ base }, k) => {
    const a = await page(base, `/remote?key=${k}`);
    const status = await action(base, "updateTag", `remote-${k}`);
    const b = await page(base, `/remote?key=${k}`);
    const c = await page(base, `/remote?key=${k}`);
    return { status, generations: generations([a.at, b.at, c.at]), executions: await hits(`remote-${k}`) };
  },
  { ok: (o) => o.status === 200 && o.generations.join() === "0,1,1" && o.executions === 2 },
);
scenario(
  "revalidate-path-legacy",
  async ({ base }) => {
    const before = [await page(base, "/plain"), await page(base, "/plain")];
    const status = await action(base, "revalidatePath", "/plain");
    const after = [await page(base, "/plain"), await page(base, "/plain")];
    return { status, statuses: [...before, ...after].map((v) => v.status), caches: [...before, ...after].map((v) => v.cache) };
  },
  { ok: (o) => o.status === 200 && o.statuses.every((s) => s === 200) },
);
scenario(
  "isr-time-based",
  async ({ base, label }) => {
    const before = await hits("isr-page");
    const a = await page(base, "/isr");
    await sleep(4000);
    const b = await page(base, "/isr");
    const later = await until(() => page(base, "/isr"), (v) => v.at !== a.at);
    const stored = await keys(`${label}:legacy:*`);
    return { statuses: [a.status, b.status, later.status], staleServed: b.at === a.at, regenerated: later.at !== a.at, executions: (await hits("isr-page")) - before, legacyEntries: stored.length > 0 };
  },
  { ok: (o) => o.regenerated && o.executions >= 1 && o.legacyEntries, same: (o) => ({ ...o, executions: o.executions >= 1 }) },
);
scenario(
  "isr-revalidate-tag",
  async ({ base }) => {
    const a = await until(() => page(base, "/isr"), () => true);
    const status = await action(base, "updateTag", "isr-tag");
    const later = await until(() => page(base, "/isr"), (v) => v.at !== a.at);
    return { status, regenerated: later.at !== a.at };
  },
  { ok: (o) => o.status === 200 && o.regenerated },
);
scenario(
  "route-handler-cached",
  async ({ base }) => {
    const a = await json(base, "/api/route-cached");
    const b = await json(base, "/api/route-cached");
    const status = await action(base, "updateTag", "route-tag");
    const later = await until(() => json(base, "/api/route-cached"), (v) => v.body?.at !== a.body?.at);
    return { statuses: [a.status, b.status, later.status], cachedBetween: a.body?.at === b.body?.at, status, regenerated: later.body?.at !== a.body?.at };
  },
  { ok: (o) => o.cachedBetween && o.regenerated },
);
scenario(
  "concurrent-first-access",
  async ({ base }, k) => {
    const views = await Promise.all(Array.from({ length: 16 }, () => page(base, `/cached?key=${k}`)));
    await sleep(500);
    const settled = await Promise.all(Array.from({ length: 8 }, () => page(base, `/cached?key=${k}`)));
    const executions = await hits(`default-${k}`);
    return { allOk: [...views, ...settled].every((v) => v.status === 200), settledOne: new Set(settled.map((v) => v.at)).size === 1, executions, isolates: new Set(views.map((v) => v.iso)).size };
  },
  // Concurrent first misses are not coalesced across processes or
  // isolates (each runs the function); next start is one process.
  { ok: (o) => o.allOk && o.settledOne && o.executions >= 1 && o.executions <= 16, same: (o) => ({ allOk: o.allOk, settledOne: o.settledOne }) },
);
scenario(
  "visible-across-isolates",
  async ({ base }, k) => {
    // Concurrent batches: sequential requests on one connection may all be
    // served by one isolate.
    const batches = async () => {
      const out = [];
      for (let b = 0; b < 4; b++) out.push(...(await Promise.all(Array.from({ length: 8 }, () => page(base, `/cached?key=${k}`)))));
      return out;
    };
    const first = await page(base, `/cached?key=${k}`);
    const reads = await batches();
    const status = await action(base, "updateTag", `default-${k}`);
    const after = await batches();
    const fresh = after[0].at;
    return {
      allSame: reads.every((r) => r.at === first.at),
      status,
      noneOld: after.every((r) => r.at !== first.at),
      afterSame: after.every((r) => r.at === fresh),
      executions: await hits(`default-${k}`),
      isolatesSeen: new Set(reads.map((r) => r.iso)).size,
      isolatesAfter: new Set(after.map((r) => r.iso)).size,
    };
  },
  // After updateTag, concurrent misses in several isolates may each run the
  // function (no coalescing across isolates or processes).
  {
    ok: (o) => o.allSame && o.noneOld && o.executions >= 2,
    same: ({ allSame, status, noneOld }) => ({ allSame, status, noneOld }),
  },
);
scenario(
  "handler-get-throws",
  async ({ base }, k) => {
    const a = await page(base, `/cached?key=handler-throws-get-${k}`);
    const b = await page(base, `/cached?key=handler-throws-get-${k}`);
    const health = (await fetch(`${base}/api/health`)).status;
    return { statuses: [a.status, b.status], rendered: [a.at !== null, b.at !== null], executions: await hits(`default-handler-throws-get-${k}`), health };
  },
  { ok: (o) => o.health === 200 },
);
scenario(
  "handler-set-throws",
  async ({ base }, k) => {
    const a = await page(base, `/cached?key=handler-throws-set-${k}`);
    const b = await page(base, `/cached?key=handler-throws-set-${k}`);
    const health = (await fetch(`${base}/api/health`)).status;
    return { statuses: [a.status, b.status], rendered: [a.at !== null, b.at !== null], executions: await hits(`default-handler-throws-set-${k}`), health };
  },
  { ok: (o) => o.health === 200 },
);
scenario(
  "redis-unavailable-then-back",
  async ({ base }, k) => {
    const stop = await shell(cmd("REDIS_CACHE_STOP_CMD"));
    await until(cacheRedisUp, (up) => !up, 15_000);
    const t0 = Date.now();
    const down = [await page(base, `/cached?key=${k}`), await page(base, `/cached?key=${k}`)];
    const downMs = Date.now() - t0;
    const downExecutions = await hits(`default-${k}`);
    const start = await shell(cmd("REDIS_CACHE_START_CMD"));
    await until(cacheRedisUp, (up) => up, 30_000);
    // The handlers reconnect on their own (backoff up to 2 s).
    const back = await until(async () => [await page(base, `/cached?key=${k}x`), await page(base, `/cached?key=${k}x`)], (v) => v[0].at === v[1].at, 15_000, 500);
    return {
      commands: [stop.code, start.code],
      downStatuses: down.map((v) => v.status),
      downNotCached: downExecutions === 2,
      downFast: downMs < 15_000,
      backStatuses: back.map((v) => v.status),
      backCached: back[0].at === back[1].at,
    };
  },
  { ok: (o) => o.downStatuses.every((s) => s === 200) && o.downNotCached && o.backCached },
);
scenario(
  "redis-restart",
  async ({ base }, k) => {
    const a = await page(base, `/cached?key=${k}`);
    const restart = await shell(cmd("REDIS_CACHE_RESTART_CMD"));
    await until(cacheRedisUp, (up) => up, 30_000);
    const b = await until(() => page(base, `/cached?key=${k}`), (v) => v.status === 200, 15_000, 500);
    // A new entry after the restart is cached again.
    const fresh = await until(async () => [await page(base, `/cached?key=${k}n`), await page(base, `/cached?key=${k}n`)], (v) => v[0].at === v[1].at, 15_000, 500);
    return { restart: restart.code, status: b.status, persisted: a.at === b.at, freshCached: fresh[0].at === fresh[1].at };
  },
  // Whether entries survive depends on the Redis's persistence (and on it
  // saving before the restart), not on the server: reported, not compared.
  { ok: (o) => o.status === 200 && o.freshCached, same: ({ persisted, ...o }) => o },
);

// ESM probes: what the "use cache" handler's module graph can import or
// read. NextRS refuses everything outside its read policy (docs/security.md);
// next start does not. The refusals are intended differences.
const IMPORTS = ["traced-static", "traced-literal", "cjs-literal", "builtin", "package-exports", "package-cjs-named", "missing", "throws-on-evaluation",
  "computed-specifier", "untraced", "outside-project", "symlink-escape", "dotenv", "next-config", "project-package-json", "etc-passwd", "data-url"];
const READS = ["traced", "build-id", "computed-specifier", "untraced", "dotenv", "next-config", "project-package-json", "outside-project", "symlink-escape", "etc-passwd"];
const REFUSED_IMPORTS = new Set(["computed-specifier", "untraced", "outside-project", "symlink-escape", "dotenv", "next-config", "project-package-json", "etc-passwd", "data-url"]);
const REFUSED_READS = new Set(["computed-specifier", "untraced", "dotenv", "next-config", "project-package-json", "outside-project", "symlink-escape", "etc-passwd"]);
const probeKey = (o) => (o.ok ? { ok: true, exports: o.exports, marker: o.marker, bytes: o.bytes, url: o.url } : { ok: false, name: o.name, code: o.code, message: o.message?.replace(/\/[^\s'"`]*\/(fixtures|next-ecosystem-redis)\//g, "<project>/") });

async function probes(base) {
  const out = {};
  for (const name of IMPORTS) out[`import:${name}`] = await (await fetch(`${base}/api/esm-probe?kind=import&name=${name}`)).json();
  for (const name of READS) out[`read:${name}`] = await (await fetch(`${base}/api/esm-probe?kind=read&name=${name}`)).json();
  for (const name of ["lru-cache", "redis", "./traced.mjs"]) out[`resolve:${name}`] = await (await fetch(`${base}/api/esm-probe?kind=resolve&name=${encodeURIComponent(name)}`)).json();
  return out;
}

// ---------------------------------------------------------------- servers
const servers = [
  { name: "next-start", kind: "next" },
  ...isolateCounts.map((n) => ({ name: `nextrs-${n}iso`, kind: "nextrs", isolates: n })),
  // A control, not a supported configuration: without NextRS's shared cache
  // (which NextRS refuses with more than one isolate unless
  // --allow-unsupported), what every isolate sees must come from Redis.
  ...(args["no-shared-control"] ? [{ name: "nextrs-4iso-noshared", kind: "nextrs", isolates: 4, extra: ["--no-shared-cache", "--allow-unsupported"] }] : []),
];
const outcomes = {};
const extras = {};
const report = reporter(`redis-cache-handlers-${variant}`);

function launch(s, port, metricsPort, label) {
  return startServer({
    kind: s.kind, project, dist, variant, port, nextrs: args.nextrs, isolates: s.isolates, label, upstream,
    env: { FIXTURE_OUTSIDE_DIR: outside, FIXTURE_DIST: dist },
    extra: ["--js-stall-timeout", "2", "--metrics-addr", `127.0.0.1:${metricsPort}`, ...(s.extra ?? [])],
  });
}

for (const [i, s] of servers.entries()) {
  const port = basePort + i;
  const metricsPort = basePort + 20 + i;
  const label = `ch${run}${i}`;
  let server = launch(s, port, metricsPort, label);
  if (!(await waitHealthy(port))) {
    console.error(server.log().slice(-4000));
    throw new Error(`${s.name} did not start`);
  }
  // Load the handlers (next start imports them on first use).
  await page(server.base, `/cached?key=warm${i}`);
  const ctx = { base: server.base, label };
  outcomes[s.name] = {};
  for (const sc of scenarios) {
    if (only && !only.has(sc.name)) continue;
    try {
      outcomes[s.name][sc.name] = await sc.fn(ctx, `${sc.name.replace(/[^a-z]/g, "").slice(0, 12)}${run}${i}`);
    } catch (error) {
      outcomes[s.name][sc.name] = { error: String(error?.stack ?? error) };
    }
    console.log(`... ${s.name} ${sc.name}: ${JSON.stringify(outcomes[s.name][sc.name]).slice(0, 300)}`);
  }
  const x = (extras[s.name] = {});
  x.probes = only && !only.has("esm-probes") ? {} : await probes(server.base);
  x.connections = await handlerConnections(label);

  // Restart the server (same key prefix): entries written before must
  // still be served from Redis.
  const k = `persist${run}${i}`;
  const before = await page(server.base, `/cached?key=${k}`);
  x.stop = await server.stop("SIGTERM");
  x.connectionsAfterStop = await until(() => handlerConnections(label), (c) => Object.keys(c).length === 0, 5000);
  server = launch(s, port, metricsPort, label);
  await waitHealthy(port);
  const after = await page(server.base, `/cached?key=${k}`);
  x.serverRestart = { persisted: before.at === after.at && before.at !== null, executions: await hits(`default-${k}`) };

  // NextRS: a stalled isolate is replaced; the new one loads the handlers
  // again and finds the entries in Redis; the old one's connections close.
  if (s.kind === "nextrs") {
    const k2 = `replace${run}${i}`;
    const v0 = await page(server.base, `/cached?key=${k2}`);
    for (let j = 0; j < 8; j++) await page(server.base, `/cached?key=${k2}`);
    const connBefore = await handlerConnections(label);
    const gen0 = await generation(metricsPort);
    const spun = await fetch(`${server.base}/api/spin?ms=6000`).then((r) => r.status, (e) => String(e));
    const gen1 = await until(() => generation(metricsPort), (g) => JSON.stringify(g) !== JSON.stringify(gen0), 30_000);
    await waitHealthy(port, 30_000);
    const views = [];
    for (let j = 0; j < 8; j++) views.push(await page(server.base, `/cached?key=${k2}`));
    const probe = await (await fetch(`${server.base}/api/esm-probe?kind=import&name=traced-literal`)).json();
    const connAfter = await until(() => handlerConnections(label), (c) => Object.values(c).every((n) => n <= s.isolates), 5000);
    x.isolateReplacement = { gen0, gen1, spun, served: views.every((v) => v.at === v0.at), executions: await hits(`default-${k2}`), probe: probe.ok, connBefore, connAfter };
  }
  x.stop2 = await server.stop("SIGTERM");
  x.connectionsAfterStop2 = await until(() => handlerConnections(label), (c) => Object.keys(c).length === 0, 5000);
  x.logErrors = server.log().split("\n").filter((l) => /error|panic|warn/i.test(l)).slice(-20);
  console.log(`... ${s.name} lifecycle: ${JSON.stringify({ connections: x.connections, serverRestart: x.serverRestart, isolateReplacement: x.isolateReplacement }).slice(0, 600)}`);
  if (args.json) writeFileSync(`${args.json}.partial`, JSON.stringify({ run, variant, outcomes, extras }, null, 2));
}

// The esm-escape build: next start loads the handler through the link;
// NextRS refuses to start.
let escape = null;
if (args.escape) {
  const nextPort = basePort + 15;
  const n = startServer({ kind: "next", project, dist: ".next-esm-escape", variant: "esm-escape", port: nextPort, label: `esc${run}n`, upstream, env: { FIXTURE_OUTSIDE_DIR: outside } });
  const nextUp = await waitHealthy(nextPort);
  const nextPage = nextUp ? await page(n.base, `/cached?key=escape${run}`) : null;
  await n.stop();
  const r = startServer({ kind: "nextrs", project, dist: ".next-esm-escape", variant: "esm-escape", port: basePort + 16, nextrs: args.nextrs, label: `esc${run}r`, upstream });
  const exit = await Promise.race([r.exited, sleep(60_000).then(() => null)]);
  if (!exit) await r.stop("SIGKILL");
  const log = r.log();
  escape = {
    nextStart: { healthy: nextUp, page: nextPage?.status ?? null },
    nextrs: { exit, refused: exit !== null && exit.code !== 0, error: log.split("\n").filter((l) => /could not be loaded|read roots|escape/.test(l)).slice(0, 4) },
  };
}

// ---------------------------------------------------------------- verdicts
const baseline = outcomes["next-start"];
for (const s of servers) {
  for (const sc of scenarios) {
    const o = outcomes[s.name][sc.name];
    if (!o) continue;
    if (o.error) {
      report.add({ server: s.name, scenario: sc.name, verdict: "ERROR", detail: o });
      continue;
    }
    if (!sc.ok(o)) {
      report.add({ server: s.name, scenario: sc.name, verdict: "FAIL", detail: o });
      continue;
    }
    if (s.kind === "next") {
      report.add({ server: s.name, scenario: sc.name, verdict: "PASS", detail: o });
      continue;
    }
    const b = baseline[sc.name];
    const same = b && !b.error && JSON.stringify(sc.same(b)) === JSON.stringify(sc.same(o));
    report.add({ server: s.name, scenario: sc.name, verdict: same ? "MATCH" : "DIFF", detail: { baseline: b, candidate: o } });
  }
  const x = extras[s.name];
  // Probes.
  for (const [key, o] of Object.entries(x.probes)) {
    const [kind, name] = key.split(":");
    const b = extras["next-start"].probes[key];
    if (s.kind === "next") {
      report.add({ server: s.name, scenario: `esm-${key}`, verdict: "PASS", note: o.ok ? "ok" : `${o.name}:${o.code}`, detail: o });
      continue;
    }
    const refused = kind === "import" ? REFUSED_IMPORTS.has(name) : kind === "read" ? REFUSED_READS.has(name) : false;
    if (refused) {
      // Must fail under NextRS, whatever next start did.
      report.add({ server: s.name, scenario: `esm-${key}`, verdict: o.ok ? "FAIL" : JSON.stringify(probeKey(b)) === JSON.stringify(probeKey(o)) ? "MATCH" : "KNOWN", note: o.ok ? "NOT REFUSED" : `refused: ${o.name}:${o.code}`, detail: { baseline: b, candidate: o } });
    } else {
      const same = JSON.stringify(probeKey(b)) === JSON.stringify(probeKey(o));
      // A failed import() whose code matches Node's but whose class or
      // message does not (NextRS: a TypeError "Cannot load '<url>' …" for
      // a missing file, where Node has an Error "Cannot find module …").
      const sameCode = !b.ok && !o.ok && b.code && b.code === o.code;
      report.add({ server: s.name, scenario: `esm-${key}`, verdict: same ? "MATCH" : sameCode ? "KNOWN" : "DIFF", note: !same && sameCode ? `${b.name} vs ${o.name}, ${o.code}` : undefined, detail: { baseline: b, candidate: o } });
    }
  }
  // Lifecycle.
  const conns = x.connections;
  const perRole = Object.values(conns);
  const connOk = perRole.length > 0 && perRole.every((n) => n <= (s.isolates ?? 1));
  report.add({ server: s.name, scenario: "handler-connections", verdict: connOk ? "PASS" : "FAIL", note: JSON.stringify(conns), detail: conns });
  const stopOk = Object.keys(x.connectionsAfterStop).length === 0 && Object.keys(x.connectionsAfterStop2).length === 0;
  report.add({ server: s.name, scenario: "connections-after-sigterm", verdict: stopOk ? "PASS" : "FAIL", detail: { first: x.connectionsAfterStop, second: x.connectionsAfterStop2, exits: [x.stop, x.stop2] } });
  // Served from Redis after the restart. A restart slower than the entry's
  // revalidate time (60 s) also refreshes it in the background: 1 or 2
  // executions.
  report.add({ server: s.name, scenario: "server-restart-persists", verdict: x.serverRestart.persisted && x.serverRestart.executions <= 2 ? "PASS" : "FAIL", detail: x.serverRestart });
  if (x.isolateReplacement) {
    const r = x.isolateReplacement;
    const ok = JSON.stringify(r.gen0) !== JSON.stringify(r.gen1) && r.served && r.executions === 1 && r.probe && Object.values(r.connAfter).every((n) => n <= s.isolates);
    report.add({ server: s.name, scenario: "isolate-replacement", verdict: ok ? "PASS" : "FAIL", note: JSON.stringify({ gen: [r.gen0, r.gen1], conn: [r.connBefore, r.connAfter] }), detail: r });
  }
}
if (escape) {
  report.add({ server: "next-start", scenario: "esm-escape-build", verdict: escape.nextStart.healthy && escape.nextStart.page === 200 ? "PASS" : "FAIL", detail: escape.nextStart });
  report.add({ server: "nextrs", scenario: "esm-escape-build", verdict: escape.nextrs.refused ? "KNOWN" : "FAIL", note: escape.nextrs.refused ? "refused at startup" : "STARTED", detail: escape.nextrs });
}
const unexpected = report.summary();
if (args.json) writeFileSync(args.json, JSON.stringify({ run, variant, servers, outcomes, extras, escape, verdicts: report.rows }, null, 2));
// The probes' artifacts stay for a following run (--prepare is idempotent);
// remove the project's .env so that it is never mistaken for a real one.
if (args.cleanup) rmSync(join(project, ".env"), { force: true });
process.exit(unexpected ? 1 : 0);
