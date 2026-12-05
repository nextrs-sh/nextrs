// Database drivers and ORMs against next start: fixtures/next-ecosystem-db
// served by next start and by NextRS (1 and 4 isolates by default), every
// scenario of every package run on each, the outcomes normalized and
// compared with next start's.
//
//   node tests/compat/ecosystem-db.mjs --nextrs target/release/nextrs \
//     --fixture fixtures/next-ecosystem-db \
//     --pg postgres://eco:eco@127.0.0.1:5432/eco \
//     --mysql mysql://eco:eco@127.0.0.1:3306/eco --mysql-admin mysql://root:root@127.0.0.1:3306/eco \
//     --mongo 'mongodb://eco:eco@127.0.0.1:27017/?directConnection=true&authSource=admin' \
//     --mongo-admin 'mongodb://127.0.0.1:27017/?directConnection=true' \
//     --ca certs/ca.pem --wrong-ca certs/wrong-ca.pem \
//     [--containers postgres=NAME,mysql=NAME,mongo=NAME --container-cli docker] \
//     [--servers next,nextrs-1,nextrs-4] [--only pkg,pkg] [--port 5401] [--out DIR]
//
// The fixture must be built (npm ci && npm run build). The databases must
// be running: PostgreSQL with TLS (a certificate for the host connected to,
// issued by --ca), MySQL 8.4 with TLS the same way, MongoDB without access
// control (the runner creates the user `eco`, password `eco`, from
// --mongo-admin); tests/compat/ecosystem-db-services.sh starts all three in
// Docker. Every client the fixture opens names itself (PostgreSQL
// application_name, MySQL program_name, MongoDB appName)
// `ecodb.<package>.<scenario>.<isolate>`, which is how server-side
// connection counts are attributed.
//
// Per server, in order:
//   1. every scenario of every package (fixtures/next-ecosystem-db/lib), each
//      followed by a check that the scenario's connections are closed on the
//      database server (`leftover`, polled for up to 15 s);
//   2. sustained use of each package's module-scope client (`warm`, 24
//      requests, 6 at a time): all succeed, the server-side connections of
//      each isolate stay within its pool size;
//   3. with --containers: the three database containers are restarted
//      while those clients are open; each package's client must then work
//      again (the first attempt's outcome is recorded);
//   4. NextRS only: isolate replacement. A CPU-bound request
//      (/api/spin) runs past --js-stall-timeout; the replaced isolate's
//      database connections must close, the other isolates' must stay, and
//      the new isolate must serve every package;
//   5. graceful shutdown: SIGTERM with every module-scope client open; the
//      process must exit and every connection close on the servers.
//
// Outcomes are compared as JSON (no timings, process or backend ids; error
// messages with connection numbers and durations masked). A difference
// fails the run unless it is listed in KNOWN_DIFFERENCES below with its
// reason; a listed difference that did not occur is reported. Exits
// non-zero on an unexplained difference, on a scenario that fails on
// next start (the fixture or the environment is wrong), or on an oracle
// failure (both servers agreeing on a wrong outcome, e.g. a rolled-back
// row present).
import { spawn, execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import { createRequire } from "node:module";
import net from "node:net";
import path from "node:path";
import { sameConnectionCounts } from "./ecosystem-db-lib.mjs";
import { parseArgs, sleep } from "./routing-lib.mjs";

const args = parseArgs();
const need = ["nextrs", "fixture", "pg", "mysql", "mysql-admin", "mongo", "mongo-admin", "ca", "wrong-ca"];
const missing = need.filter((k) => !args[k]);
if (missing.length) {
  console.error(`missing --${missing.join(", --")} (see the header of ${path.basename(import.meta.url)})`);
  process.exit(2);
}
const fixture = path.resolve(args.fixture);
const out = path.resolve(args.out ?? "ecosystem-db-out");
fs.mkdirSync(out, { recursive: true });
const basePort = Number(args.port ?? 5401);
const ports = { hang: basePort + 10, closed: basePort + 11, sqlHttp: basePort + 12 };
const servers = (args.servers ?? "next,nextrs-1,nextrs-4").split(",");
const only = args.only ? new Set(args.only.split(",")) : null;
const containerCli = (args["container-cli"] ?? "docker").split(" ");
const containers = args.containers ? Object.fromEntries(args.containers.split(",").map((kv) => kv.split("="))) : null;
// NextRS's default. The isolate replacement phase spins the CPU past it; a
// lower value also shortens the wall-clock limit for turns blocked off the
// CPU (6 x this), which a slow disk on a loaded host can reach.
const stallTimeout = 10;
const fixtureRequire = createRequire(path.join(fixture, "package.json"));
const pg = fixtureRequire("pg");
const mysql = fixtureRequire("mysql2/promise");
const { MongoClient } = fixtureRequire("mongodb");

// --- What runs ------------------------------------------------------------------------------

const PLAN = {
  postgres: ["cold", "warm", "concurrent", "pool", "transaction", "constraint-error", "server-terminate", "connect-timeout", "refused", "auth-failure", "tls", "pool-exhaustion"],
  pg: ["cold", "warm", "concurrent", "pool", "transaction", "constraint-error", "server-terminate", "connect-timeout", "refused", "auth-failure", "tls", "pool-exhaustion"],
  "drizzle-postgres": ["cold", "warm", "concurrent", "transaction", "constraint-error", "server-terminate"],
  "drizzle-pg": ["cold", "warm", "concurrent", "transaction", "constraint-error", "server-terminate"],
  "prisma-pg": ["cold", "warm", "concurrent", "pool", "transaction", "raw", "constraint-error", "query-error", "tx-timeout", "server-terminate", "connect-timeout", "refused", "auth-failure", "pool-exhaustion"],
  "prisma-fetch": ["cold", "warm", "concurrent", "transaction", "raw", "constraint-error", "query-error", "tx-timeout", "refused"],
  mongodb: ["cold", "warm", "crud", "concurrent", "pool", "constraint-error", "server-terminate", "connect-timeout", "refused", "auth-failure", "pool-exhaustion"],
  mysql2: ["cold", "warm", "concurrent", "pool", "transaction", "constraint-error", "server-terminate", "connect-timeout", "refused", "auth-failure", "tls", "pool-exhaustion", "plaintext"],
};
// Which database a package's connections are counted on, and how many
// connections one isolate's module-scope client may hold there (pool of 2;
// MongoDB adds its two monitoring connections).
const DB = { postgres: "pg", pg: "pg", "drizzle-postgres": "pg", "drizzle-pg": "pg", "prisma-pg": "pg", "prisma-fetch": null, mongodb: "mongo", mysql2: "mysql" };
const WARM_LIMIT = { pg: 2, mysql: 2, mongo: 4 };
const packages = Object.keys(PLAN).filter((p) => !only || only.has(p));

// Differences from next start that are expected, with the reason. `match`
// is tested against the flattened outcome path (package/scenario/field...);
// `servers` are the servers it applies to.
const NEXTRS = ["nextrs-1", "nextrs-4"];
const KNOWN_DIFFERENCES = [
  {
    match: /^mysql2\/plaintext\//,
    servers: NEXTRS,
    reason:
      "mysql2 without TLS: a first login (empty authentication cache) encrypts the password with the server's RSA key, " +
      "crypto.publicEncrypt, which NextRS does not implement (NextRSUnsupportedError). Use TLS to the database.",
  },
  {
    match: /^(postgres|pg|mysql2)\/tls\/result\/(wrongCa|defaultTrust)\/(code|message)$/,
    servers: NEXTRS,
    reason:
      "A certificate from an untrusted CA is refused by both servers, with another reason: Node (OpenSSL) reports " +
      "UNABLE_TO_VERIFY_LEAF_SIGNATURE (or SELF_SIGNED_CERT_IN_CHAIN when the server sends its CA), NextRS's verifier " +
      "UNABLE_TO_GET_ISSUER_CERT_LOCALLY. The error class and the refusal are the same.",
  },
  {
    match: /^prisma-fetch\/refused\/result\/error\/cause\/(errno|message)$/,
    servers: NEXTRS,
    reason:
      "fetch to a closed port: both reject with TypeError 'fetch failed' and a cause whose code is ECONNREFUSED; " +
      "undici's cause is a Node system error (errno -111, message 'connect ECONNREFUSED host:port'), NextRS's has no " +
      "errno and the message 'connection refused'.",
  },
  {
    match: /\/warm\/second\/result\/reused$/,
    servers: ["nextrs-4"],
    reason:
      "Module scope is per isolate: with 4 isolates the second request may run on another isolate, whose client " +
      "is new. Reuse within one isolate is checked by the 1-isolate run and the sustained phase.",
  },
];

// --- Small helpers ----------------------------------------------------------------------------

const log = (...a) => console.log(...a);
const sha256 = (file) => createHash("sha256").update(fs.readFileSync(file)).digest("hex");
const mongoHost = (url) => new URL(url).host;
const hostPort = (url, defPort) => {
  const u = new URL(url);
  return `${u.hostname}:${u.port || defPort}`;
};
// One connection per request (agent: false): a pooled keep-alive
// connection can be closed by the server just as it is reused (Node's
// 5 s keepAliveTimeout), which would show up as a failed scenario.
function getJson(port, p, timeoutMs = 180_000) {
  return new Promise((resolve) => {
    const req = http.get({ host: "127.0.0.1", port, path: p, agent: false, timeout: timeoutMs }, (res) => {
      const chunks = [];
      res.on("data", (c) => chunks.push(c));
      res.on("error", (e) => resolve({ status: res.statusCode, body: { ok: false, error: { name: "ResponseFailed", message: String(e.code ?? e.message) } } }));
      res.on("end", () => {
        const text = Buffer.concat(chunks).toString();
        try {
          resolve({ status: res.statusCode, body: JSON.parse(text) });
        } catch {
          resolve({ status: res.statusCode, body: { ok: false, error: { name: "NonJsonResponse", message: text.slice(0, 300) } } });
        }
      });
    });
    req.on("timeout", () => req.destroy(Object.assign(new Error("request timed out"), { code: "TIMEOUT" })));
    req.on("error", (e) => resolve({ status: 0, body: { ok: false, error: { name: "RequestFailed", message: String(e.code ?? e.message) } } }));
  });
}
async function pool(n, items, fn) {
  const results = new Array(items.length);
  let next = 0;
  await Promise.all(Array.from({ length: n }, async () => {
    while (next < items.length) {
      const i = next++;
      results[i] = await fn(items[i], i);
    }
  }));
  return results;
}

// --- Local helpers the fixture talks to -------------------------------------------------------

// A TCP server that accepts connections and never answers (connect and
// handshake timeouts).
const hangSockets = new Set();
const hang = net.createServer((s) => {
  hangSockets.add(s);
  s.on("error", () => {});
  s.on("close", () => hangSockets.delete(s));
});
await new Promise((r) => hang.listen(ports.hang, "127.0.0.1", r));

// SQL over HTTP for the fetch-based Prisma adapter: /query, /begin,
// /commit, /rollback; transactions hold a pooled connection.
const helperPool = new pg.Pool({ connectionString: args.pg, max: 4, application_name: "ecodb-helper" });
helperPool.on("error", () => {});
const txs = new Map();
let txSeq = 0;
const readBody = (req) => new Promise((res) => { const c = []; req.on("data", (d) => c.push(d)); req.on("end", () => res(Buffer.concat(c).toString())); });
const sqlHttp = http.createServer(async (req, res) => {
  const send = (status, o) => res.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(o));
  try {
    const b = JSON.parse((await readBody(req)) || "{}");
    if (req.url === "/begin") {
      const c = await helperPool.connect();
      await c.query("BEGIN");
      if (b.isolationLevel) await c.query(`SET TRANSACTION ISOLATION LEVEL ${String(b.isolationLevel).replace(/[^A-Z ]/g, "")}`);
      const id = String(++txSeq);
      txs.set(id, c);
      return send(200, { tx: id });
    }
    if (req.url === "/commit" || req.url === "/rollback") {
      const c = txs.get(b.tx);
      txs.delete(b.tx);
      try {
        await c.query(req.url === "/commit" ? "COMMIT" : "ROLLBACK");
      } finally {
        c.release();
      }
      return send(200, {});
    }
    const runner = b.tx ? txs.get(b.tx) : helperPool;
    if (!runner) return send(400, { message: `unknown transaction ${b.tx}` });
    const r = await runner.query({ text: b.sql, values: b.args, rowMode: "array" });
    send(200, { fields: r.fields.map((f) => ({ name: f.name, oid: f.dataTypeID })), rows: r.rows, rowCount: r.rowCount });
  } catch (e) {
    send(500, { message: e.message, code: e.code });
  }
});
await new Promise((r) => sqlHttp.listen(ports.sqlHttp, "127.0.0.1", r));

// Nothing may listen on the closed port.
await new Promise((resolve, reject) => {
  const s = net.connect(ports.closed, "127.0.0.1");
  s.on("connect", () => { s.destroy(); reject(new Error(`port ${ports.closed} must be closed`)); });
  s.on("error", () => resolve());
});

// --- Database administration (the runner's own connections) ------------------------------------

const admin = {
  async pg(fn) {
    const c = new pg.Client({ connectionString: args.pg, application_name: "ecodb-admin", connectionTimeoutMillis: 30_000 });
    c.on("error", () => {});
    await c.connect();
    try { return await fn(c); } finally { await c.end(); }
  },
  async mysql(fn) {
    const u = new URL(args["mysql-admin"]);
    const c = await mysql.createConnection({ host: u.hostname, port: Number(u.port || 3306), user: decodeURIComponent(u.username), password: decodeURIComponent(u.password), database: u.pathname.slice(1), ssl: { ca: fs.readFileSync(args.ca, "utf8") }, connectTimeout: 30_000 });
    c.on("error", () => {});
    try { return await fn(c); } finally { await c.end(); }
  },
  async mongo(fn) {
    const c = new MongoClient(args["mongo-admin"], { appName: "ecodb-admin", serverSelectionTimeoutMS: 30_000 });
    try { await c.connect(); return await fn(c); } finally { await c.close(); }
  },
};

// Server-side connections whose name starts with `ecodb.`, by name.
const counters = {
  pg: () => admin.pg(async (c) => Object.fromEntries((await c.query("select application_name a, count(*)::int n from pg_stat_activity where application_name like 'ecodb.%' group by 1")).rows.map((r) => [r.a, r.n]))),
  mysql: () => admin.mysql(async (c) => Object.fromEntries((await c.query("select attr_value a, count(*) n from performance_schema.session_connect_attrs where attr_name = 'program_name' and attr_value like 'ecodb.%' group by 1"))[0].map((r) => [r.a, Number(r.n)]))),
  mongo: () => admin.mongo(async (c) => {
    const ops = await c.db("admin").aggregate([{ $currentOp: { allUsers: true, idleConnections: true } }, { $match: { appName: { $regex: "^ecodb\\." } } }]).toArray();
    const by = {};
    for (const op of ops) by[op.appName] = (by[op.appName] ?? 0) + 1;
    return by;
  }),
};
const sumPrefix = (counts, prefix) => Object.entries(counts).filter(([k]) => k.startsWith(prefix)).reduce((a, [, n]) => a + n, 0);
async function allCounts() {
  const [p, m, g] = await Promise.all([counters.pg(), counters.mysql(), counters.mongo()]);
  return { pg: p, mysql: m, mongo: g };
}
/** Polls until the connections named `prefix` on `db` number `want` (or `ms` passes); returns the last count. */
async function settle(db, prefix, want = 0, ms = 15_000) {
  const until = Date.now() + ms;
  for (;;) {
    const n = sumPrefix(await counters[db](), prefix);
    if (n === want || Date.now() > until) return n;
    await sleep(100);
  }
}

async function setup() {
  await admin.pg(async (c) => {
    await c.query("create table if not exists ecodb_items (key text not null, n int not null, primary key (key, n))");
    await c.query("create table if not exists ecodb_prisma_items (id serial primary key, key text not null, n int not null, unique (key, n))");
    await c.query("truncate ecodb_items, ecodb_prisma_items");
  });
  await admin.mysql(async (c) => {
    await c.query("create table if not exists ecodb_items (k varchar(64) not null, n int not null, primary key (k, n))");
    await c.query("truncate ecodb_items");
  });
  await admin.mongo(async (c) => {
    const u = new URL(args.mongo);
    const users = await c.db("admin").command({ usersInfo: decodeURIComponent(u.username) });
    if (!users.users.length) await c.db("admin").command({ createUser: decodeURIComponent(u.username), pwd: decodeURIComponent(u.password), roles: ["root"] });
    await c.db("ecodb").collection("items").createIndex({ key: 1, n: 1 }, { unique: true });
    await c.db("ecodb").collection("items").deleteMany({});
    // One document: the scenarios' slow operations run a $where per document.
    await c.db("ecodb").collection("sleep").deleteMany({});
    await c.db("ecodb").collection("sleep").insertOne({ _id: 1 });
  });
}
async function versions() {
  const lock = JSON.parse(fs.readFileSync(path.join(fixture, "package-lock.json"), "utf8")).packages;
  const pkgs = ["next", "react", "postgres", "pg", "drizzle-orm", "@prisma/client", "@prisma/adapter-pg", "prisma", "mongodb", "mysql2"];
  return {
    node: process.version,
    packages: Object.fromEntries(pkgs.map((p) => [p, lock[`node_modules/${p}`]?.version])),
    nextrs: execFileSync(args.nextrs, ["--version"]).toString().trim(),
    nextrsSha256: sha256(args.nextrs),
    postgres: await admin.pg(async (c) => (await c.query("select version() v")).rows[0].v),
    mysql: await admin.mysql(async (c) => (await c.query("select version() v"))[0][0].v),
    mongodb: await admin.mongo(async (c) => (await c.db("admin").command({ buildInfo: 1 })).version),
  };
}
async function restartContainers() {
  const names = ["postgres", "mysql", "mongo"].map((k) => containers[k]);
  execFileSync(containerCli[0], [...containerCli.slice(1), "restart", "-t", "30", ...names], { stdio: "ignore" });
  await databasesReady();
}
/** Waits (up to 5 min) until the runner can query all three databases. */
async function databasesReady() {
  const until = Date.now() + 300_000;
  for (const check of [counters.pg, counters.mysql, counters.mongo]) {
    for (;;) {
      try { await check(); break; } catch (e) {
        if (Date.now() > until) throw new Error(`database not reachable: ${e.message}`);
        await sleep(1000);
      }
    }
  }
}

// --- Servers ----------------------------------------------------------------------------------

const caPem = fs.readFileSync(args.ca, "utf8");
const appEnv = {
  ECODB_PG_URL: args.pg,
  ECODB_MYSQL_URL: args.mysql,
  ECODB_MONGO_URL: args.mongo,
  ECODB_CA_PEM: caPem,
  ECODB_WRONG_CA_PEM: fs.readFileSync(args["wrong-ca"], "utf8"),
  ECODB_HANG_ADDR: `127.0.0.1:${ports.hang}`,
  ECODB_CLOSED_ADDR: `127.0.0.1:${ports.closed}`,
  ECODB_SQL_HTTP_URL: `http://127.0.0.1:${ports.sqlHttp}`,
};

function startServer(name, port) {
  const env = { ...process.env, ...appEnv, NEXT_TELEMETRY_DISABLED: "1" };
  let child;
  if (name === "next") {
    child = spawn(process.execPath, [path.join(fixture, "node_modules/next/dist/bin/next"), "start", "-H", "127.0.0.1", "-p", String(port)], { cwd: fixture, env, stdio: ["ignore", "pipe", "pipe"] });
  } else {
    const isolates = name.split("-")[1];
    const sockets = [hostPort(args.pg, 5432), hostPort(args.mysql, 3306), mongoHost(args.mongo), appEnv.ECODB_HANG_ADDR, appEnv.ECODB_CLOSED_ADDR];
    const netArgs = [
      ...sockets.flatMap((a) => ["--net-allow", `tcp://${a}`]),
      "--net-allow", appEnv.ECODB_SQL_HTTP_URL, "--net-allow", `http://${appEnv.ECODB_CLOSED_ADDR}`,
      "--net-allow-addr", "127.0.0.1",
    ];
    child = spawn(args.nextrs, [
      "start", fixture, "--port", String(port), "--js-runtime", "embedded-v8", "--isolates", isolates,
      // Loading Next's bundles can take over the default 60 s on a loaded
      // host, and so can a commit on a slow disk: next start has no request
      // deadline, NextRS's default is 60 s.
      "--js-stall-timeout", String(stallTimeout), "--js-bootstrap-timeout", "300", "--request-timeout", "300", "--shutdown-grace", "5",
      ...Object.keys(appEnv).flatMap((k) => ["--js-env", k]), ...netArgs,
    ], { env, stdio: ["ignore", "pipe", "pipe"] });
  }
  const logFile = fs.createWriteStream(path.join(out, `${name}.log`));
  child.stdout.pipe(logFile);
  child.stderr.pipe(logFile);
  const exited = new Promise((resolve) => child.on("exit", (code, signal) => resolve({ code, signal })));
  return { child, exited };
}
// Generous: on a loaded host next start alone can take minutes to load
// next.config.ts.
async function ready(port, server) {
  const until = Date.now() + 600_000;
  while (Date.now() < until) {
    if (server.child.exitCode !== null || server.child.signalCode !== null) throw new Error(`server on ${port} exited before it was ready (see its log)`);
    const r = await getJson(port, "/api/health", 5000);
    if (r.status === 200) return r.body.iso;
    await sleep(250);
  }
  throw new Error(`server on ${port} did not become ready within 10 minutes`);
}

// --- One server's run -------------------------------------------------------------------------

async function runServer(name, port) {
  const server = startServer(name, port);
  try {
    return await exercise(name, port, server);
  } finally {
    if (server.child.exitCode === null && server.child.signalCode === null) server.child.kill("SIGKILL");
  }
}

async function exercise(name, port, server) {
  const record = { server: name, scenarios: {}, sustained: {}, restart: null, replacement: null, shutdown: null };
  await ready(port, server);
  const isolates = name === "next" ? 1 : Number(name.split("-")[1]);

  // 1. Scenarios.
  for (const pkg of packages) {
    for (const scenario of PLAN[pkg]) {
      if (pkg === "mysql2" && scenario === "plaintext") await admin.mysql((c) => c.query("flush privileges"));
      const key = `${pkg}-${scenario}`;
      const first = await getJson(port, `/api/${pkg}/${scenario}?key=${key}`);
      const entry = { status: first.status, ...first.body };
      if (scenario === "warm") {
        const second = await getJson(port, `/api/${pkg}/${scenario}?key=${key}`);
        entry.second = { status: second.status, ...second.body };
      } else if (DB[pkg]) {
        entry.leftover = await settle(DB[pkg], `ecodb.${pkg}.${scenario}.`);
      }
      record.scenarios[`${pkg}/${scenario}`] = entry;
      log(`  ${name} ${pkg}/${scenario}: ${entry.ok ? "ok" : `FAILED ${entry.error?.name}: ${String(entry.error?.message).slice(0, 160)}`}`);
    }
  }

  // 2. Sustained use of the module-scope clients.
  for (const pkg of packages) {
    const results = await pool(6, Array.from({ length: 24 }), () => getJson(port, `/api/${pkg}/warm?key=${pkg}-warm`));
    const entry = { requests: results.length, failed: results.filter((r) => !r.body.ok).map((r) => r.body.error), isolatesSeen: new Set(results.map((r) => r.body.iso)).size };
    if (DB[pkg]) {
      const counts = await counters[DB[pkg]]();
      const per = Object.entries(counts).filter(([k]) => k.startsWith(`ecodb.${pkg}.warm.`)).map(([, n]) => n);
      entry.withinPoolLimit = per.every((n) => n <= WARM_LIMIT[DB[pkg]]);
      entry.perIsolate = per;
    }
    record.sustained[pkg] = entry;
  }

  // 3. Database restart with the clients open.
  if (containers) {
    log(`  ${name}: restarting the database containers`);
    await restartContainers();
    record.restart = {};
    for (const pkg of packages) {
      const r = await getJson(port, `/api/${pkg}/warm?key=${pkg}-warm&retry=1`, 60_000);
      const entry = { status: r.status, ...r.body };
      if (DB[pkg]) {
        const counts = await counters[DB[pkg]]();
        entry.withinPoolLimit = Object.entries(counts).filter(([k]) => k.startsWith(`ecodb.${pkg}.warm.`)).every(([, n]) => n <= WARM_LIMIT[DB[pkg]]);
      }
      record.restart[pkg] = entry;
      log(`  ${name} restart ${pkg}: ${entry.ok ? `ok (first attempt ${entry.result?.firstAttempt === "ok" ? "ok" : entry.result?.firstAttempt?.name})` : `FAILED ${entry.error?.message}`}`);
    }
  }

  // 4. Isolate replacement (NextRS).
  if (name !== "next") record.replacement = await replacement(port, isolates);

  // 5. Graceful shutdown with every module-scope client open.
  for (const pkg of packages) await getJson(port, `/api/${pkg}/warm?key=${pkg}-warm`);
  const before = await allCounts();
  const beforeWarm = Object.fromEntries(["pg", "mysql", "mongo"].map((db) => [db, sumPrefix(before[db], "ecodb.")]));
  server.child.kill("SIGTERM");
  const exit = await Promise.race([server.exited, sleep(30_000).then(() => ({ timeout: true }))]);
  if (exit.timeout) server.child.kill("SIGKILL");
  const after = {};
  for (const db of ["pg", "mysql", "mongo"]) after[db] = await settle(db, "ecodb.", 0, 10_000);
  if (name !== "next") {
    // Every isolate the supervisor replaced, from NextRS's log.
    await sleep(200);
    const logText = fs.readFileSync(path.join(out, `${name}.log`), "utf8").replace(/\x1b\[[0-9;]*m/g, "");
    record.isolateFailures = [...logText.matchAll(/isolate failed: .*?slot=(\d+).*?reason="([^"]+)"/g)].map((m) => ({ slot: Number(m[1]), reason: m[2] }));
  }
  record.shutdown = { exitedWithin30s: !exit.timeout, openBefore: Object.fromEntries(Object.entries(beforeWarm).map(([k, v]) => [k, v > 0])), openAfter: after, countsBefore: beforeWarm, exit };
  log(`  ${name} shutdown: before ${JSON.stringify(beforeWarm)} after ${JSON.stringify(after)} exit ${JSON.stringify(exit)}`);
  return record;
}

// The isolate that answers sequential requests is the one the spin lands
// on (NextRS gives an idle pool's request to its first ready isolate); its
// connections are identified by the isolate id in their names.
async function replacement(port, isolates) {
  const sqlPkgs = packages.filter((p) => DB[p]);
  // Module-scope clients in every isolate: concurrent waves, then one
  // sequential request per package (the isolate the spin will hit).
  for (let wave = 0; wave < 3; wave++) {
    await Promise.all(packages.flatMap((pkg) => Array.from({ length: isolates * 2 }, () => getJson(port, `/api/${pkg}/warm?key=${pkg}-warm`))));
  }
  for (const pkg of packages) await getJson(port, `/api/${pkg}/warm?key=${pkg}-warm`);
  const target = (await getJson(port, "/api/health")).body.iso;
  const before = await allCounts();
  const owned = (counts, iso) => Object.fromEntries(Object.entries(counts).filter(([k]) => k.endsWith(`.${iso}`)));
  const targetBefore = Object.fromEntries(["pg", "mysql", "mongo"].map((db) => [db, sumPrefix(owned(before[db], target), "ecodb.")]));
  const spin = await getJson(port, "/api/spin?ms=180000", 300_000);
  // The replacement isolate: the first answer from an isolate id not seen
  // before (with several isolates, a surviving one may answer while the
  // replaced one starts).
  const knownIsos = new Set(["pg", "mysql", "mongo"].flatMap((db) => Object.keys(before[db]).map((k) => k.split(".").pop())));
  knownIsos.add(target);
  let replacedBy = null;
  for (const until = Date.now() + 300_000; Date.now() < until; await sleep(250)) {
    const iso = (await getJson(port, "/api/health", 10_000)).body.iso;
    if (iso && !knownIsos.has(iso)) { replacedBy = iso; break; }
  }
  // The replaced isolate's connections close; the others' stay.
  const targetAfter = {};
  for (const db of ["pg", "mysql", "mongo"]) {
    const until = Date.now() + 10_000;
    for (;;) {
      targetAfter[db] = sumPrefix(owned(await counters[db](), target), "ecodb.");
      if (targetAfter[db] === 0 || Date.now() > until) break;
      await sleep(200);
    }
  }
  const after = await allCounts();
  const others = (counts) => Object.fromEntries(Object.entries(counts).filter(([k]) => !k.endsWith(`.${target}`)));
  // The SQL pools here never close idle connections (idleTimeoutMillis: 0,
  // a long idleTimeout), so the surviving isolates' PostgreSQL and MySQL
  // connections must be exactly as before: the same names with the same
  // counts, in whatever order the database lists them. The MongoDB driver opens and
  // recycles its own monitoring connections on its schedule, which
  // $currentOp counts too: each surviving isolate that had MongoDB
  // connections must still have some, not the same number.
  const survivorsUnchanged =
    ["pg", "mysql"].every((db) => sameConnectionCounts(others(before[db]), others(after[db]))) &&
    Object.entries(others(before.mongo)).every(([app, n]) => n === 0 || (others(after.mongo)[app] ?? 0) > 0);
  const survivors = Object.fromEntries(["pg", "mysql", "mongo"].map((db) => [db, { before: others(before[db]), after: others(after[db]) }]));
  const serves = {};
  for (const pkg of packages) {
    const r = await getJson(port, `/api/${pkg}/warm?key=${pkg}-warm`);
    serves[pkg] = { ok: r.body.ok, onNewIsolate: r.body.iso === replacedBy, reused: r.body.result?.reused, error: r.body.error };
  }
  const newIso = await allCounts();
  const newIsolateConnections = Object.fromEntries(["pg", "mysql", "mongo"].map((db) => [db, sumPrefix(owned(newIso[db], replacedBy), "ecodb.")]));
  const result = {
    spinStatus: spin.status,
    replaced: replacedBy !== null,
    targetHadConnections: Object.fromEntries(Object.entries(targetBefore).map(([k, v]) => [k, v > 0])),
    targetConnectionsAfter: targetAfter,
    survivorsUnchanged,
    serves,
    newIsolateHasConnections: Object.fromEntries(Object.entries(newIsolateConnections).map(([k, v]) => [k, v > 0])),
    detail: { target, replacedBy, targetBefore, sqlPkgs },
  };
  log(`  replacement: ${JSON.stringify({ replaced: result.replaced, targetBefore, targetAfter, survivorsUnchanged })}`);
  if (!survivorsUnchanged) log(`  replacement survivors: ${JSON.stringify(survivors)}`);
  return result;
}

// --- Normalization and comparison -------------------------------------------------------------

// Masks values that legitimately differ between runs: connection numbers,
// durations, object ids.
function maskMessage(s) {
  return s
    .replace(/\bconnection \d+\b/g, "connection N")
    .replace(/\b\d+(\.\d+)? ?ms\b/g, "N ms")
    .replace(/\b[0-9a-f]{24}\b/g, "OBJECTID");
}
function normalize(v, key = "") {
  if (Array.isArray(v)) return v.map((x) => normalize(x));
  if (v && typeof v === "object") {
    const o = {};
    for (const [k, x] of Object.entries(v)) {
      if (["iso", "attempts", "stack", "detail", "perIsolate", "countsBefore", "exit", "isolatesSeen", "timeTaken", "isolateFailures"].includes(k)) continue;
      o[k] = normalize(x, k);
    }
    return o;
  }
  if (typeof v === "string" && key === "message") return maskMessage(v);
  return v;
}
function flatten(v, prefix, outMap) {
  if (v && typeof v === "object" && !Array.isArray(v)) {
    const keys = Object.keys(v);
    if (!keys.length) outMap[prefix] = "{}";
    for (const k of keys) flatten(v[k], `${prefix}${k}/`, outMap);
  } else {
    // Key order inside arrays of objects is not compared (MongoDB builds an
    // upserted document's fields in an order of its own).
    outMap[prefix.replace(/\/$/, "")] = JSON.stringify(v, (_k, x) => (x && typeof x === "object" && !Array.isArray(x) ? Object.fromEntries(Object.entries(x).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))) : x));
  }
  return outMap;
}
function comparable(record) {
  const r = normalize({ scenarios: record.scenarios, sustained: record.sustained, restart: record.restart, shutdown: record.shutdown });
  const m = {};
  for (const [k, v] of Object.entries(r.scenarios)) flatten(v, `${k}/`, m);
  for (const [k, v] of Object.entries(r.sustained)) flatten(v, `sustained/${k}/`, m);
  if (r.restart) for (const [k, v] of Object.entries(r.restart)) flatten(v, `restart/${k}/`, m);
  flatten(r.shutdown, "shutdown/", m);
  return m;
}

// Outcomes that must hold on every server, whatever next start does.
function oracle(record) {
  const problems = [];
  const s = record.scenarios;
  const expect = (cond, what) => { if (!cond) problems.push(what); };
  for (const [k, e] of Object.entries(s)) {
    if (e.leftover !== undefined) expect(e.leftover === 0, `${k}: ${e.leftover} connection(s) still open on the database after the scenario`);
    const pkg = k.split("/")[0];
    if (k.endsWith("/warm") && e.ok) expect(e.second?.result?.reused === true || record.server === "nextrs-4", `${k}: the module-scope client was not reused`);
    if (!e.ok || !e.result) continue;
    const r = e.result;
    if (k.endsWith("/transaction") && r.committed) expect(JSON.stringify(r.committed) === "[1,3]", `${k}: committed rows ${JSON.stringify(r.committed)}, expected [1,3]`);
    if (k.endsWith("/transaction") && r.rows) expect(JSON.stringify(r.rows.map((x) => x.n)) === "[1]", `${k}: rows ${JSON.stringify(r.rows)}, expected only n=1`);
    if (k.endsWith("/server-terminate")) expect(r.inflightError && r.recovered, `${k}: no in-flight error or no recovery`);
    if (k.endsWith("/pool") && r.distinctBackends !== undefined) expect(r.distinctBackends <= 3, `${k}: ${r.distinctBackends} backends for a pool of 3`);
    // MongoDB's ordered insertMany keeps the documents before the duplicate.
    if (k.endsWith("/constraint-error")) expect(r.rowsAfter === (pkg === "mongodb" ? 2 : 1), `${k}: ${r.rowsAfter} rows after a rejected duplicate`);
    if (k.endsWith("/tls") && r.verified) expect(r.wrongCa && r.defaultTrust, `${k}: an untrusted certificate was accepted`);
    if (pkg === "mongodb" && k.endsWith("/pool")) expect(r.connectionsCreated <= 3, `${k}: ${r.connectionsCreated} connections for maxPoolSize 3`);
  }
  for (const [pkg, e] of Object.entries(record.sustained)) {
    expect(e.failed.length === 0, `sustained/${pkg}: ${e.failed.length} failed request(s)`);
    if (e.withinPoolLimit !== undefined) expect(e.withinPoolLimit, `sustained/${pkg}: more server-side connections per isolate than the pool allows (${e.perIsolate})`);
  }
  if (record.restart) for (const [pkg, e] of Object.entries(record.restart)) expect(e.ok, `restart/${pkg}: the client did not recover after the database restart`);
  if (record.replacement) {
    const r = record.replacement;
    expect(r.replaced, "replacement: the spin did not replace the isolate");
    for (const db of ["pg", "mysql", "mongo"]) {
      expect(r.targetHadConnections[db], `replacement: the replaced isolate had no ${db} connections before (test setup)`);
      expect(r.targetConnectionsAfter[db] === 0, `replacement: ${r.targetConnectionsAfter[db]} ${db} connection(s) of the replaced isolate still open`);
    }
    expect(r.survivorsUnchanged, "replacement: other isolates' connections changed");
    for (const [pkg, v] of Object.entries(r.serves)) {
      expect(v.ok, `replacement: ${pkg} failed on the new isolate: ${JSON.stringify(v.error)}`);
      expect(v.onNewIsolate, `replacement: ${pkg} was not served by the new isolate`);
    }
    for (const db of ["pg", "mysql", "mongo"]) expect(r.newIsolateHasConnections[db], `replacement: the new isolate opened no ${db} connection`);
  }
  const sh = record.shutdown;
  expect(sh.exitedWithin30s, "shutdown: the server did not exit within 30 s of SIGTERM");
  for (const db of ["pg", "mysql", "mongo"]) {
    expect(sh.openBefore[db], `shutdown: no ${db} connection open before SIGTERM (the module-scope clients were lost)`);
    expect(sh.openAfter[db] === 0, `shutdown: ${sh.openAfter[db]} ${db} connection(s) still open after the server exited`);
  }
  if (record.isolateFailures) {
    const unplanned = record.isolateFailures.length - (record.replacement ? 1 : 0);
    expect(unplanned === 0, `isolates: ${unplanned} replacement(s) besides the planned one: ${JSON.stringify(record.isolateFailures)}`);
  }
  return problems;
}

// --- Main -------------------------------------------------------------------------------------

let exitCode = 0;
try {
  await databasesReady();
  await setup();
  const meta = { started: new Date().toISOString(), versions: await versions(), servers, packages, plan: PLAN, ports, stallTimeout, containers };
  fs.writeFileSync(path.join(out, "meta.json"), JSON.stringify(meta, null, 2));
  log(JSON.stringify(meta.versions));
  const records = {};
  for (const [i, name] of servers.entries()) {
    log(`== ${name}`);
    records[name] = await runServer(name, basePort + i);
    fs.writeFileSync(path.join(out, `${name}.json`), JSON.stringify(records[name], null, 2));
  }

  const report = { baseline: servers[0], differences: [], known: [], knownNotObserved: [], baselineFailures: [], oracle: {} };
  for (const name of servers) {
    report.oracle[name] = oracle(records[name]);
    if (report.oracle[name].length) exitCode = 1;
  }
  const base = records[servers[0]];
  for (const [k, e] of Object.entries(base.scenarios)) if (!e.ok) report.baselineFailures.push({ scenario: k, error: e.error });
  if (report.baselineFailures.length) exitCode = 1;
  const baseMap = comparable(base);
  const usedKnown = new Set();
  for (const name of servers.slice(1)) {
    const m = comparable(records[name]);
    for (const p of [...new Set([...Object.keys(baseMap), ...Object.keys(m)])].sort()) {
      if (baseMap[p] === m[p]) continue;
      const d = { server: name, path: p, baseline: baseMap[p], candidate: m[p] };
      const known = KNOWN_DIFFERENCES.find((kd) => kd.match.test(p) && kd.servers.includes(name));
      if (known) {
        usedKnown.add(known);
        report.known.push({ ...d, reason: known.reason });
      } else {
        report.differences.push(d);
      }
    }
  }
  report.knownNotObserved = KNOWN_DIFFERENCES.filter((k) => !usedKnown.has(k)).map((k) => String(k.match));
  if (report.differences.length) exitCode = 1;
  fs.writeFileSync(path.join(out, "comparison.json"), JSON.stringify(report, null, 2));

  log("\n== comparison with next start");
  for (const d of report.differences) log(`DIFF   ${d.server} ${d.path}\n         next start: ${d.baseline}\n         ${d.server}: ${d.candidate}`);
  for (const d of report.known) log(`KNOWN  ${d.server} ${d.path}`);
  for (const p of report.knownNotObserved) log(`NOTE   known difference not observed: ${p}`);
  for (const f of report.baselineFailures) log(`BASELINE-FAIL ${f.scenario}: ${JSON.stringify(f.error)}`);
  for (const [name, problems] of Object.entries(report.oracle)) for (const p of problems) log(`ORACLE-FAIL ${name} ${p}`);
  log(`\n${report.differences.length} unexplained difference(s), ${report.known.length} known, ${Object.values(report.oracle).flat().length} oracle failure(s), ${report.baselineFailures.length} baseline failure(s)`);
} catch (e) {
  console.error(e);
  exitCode = 1;
} finally {
  for (const s of hangSockets) s.destroy();
  hang.close();
  sqlHttp.close();
  for (const c of txs.values()) c.release();
  await helperPool.end().catch(() => {});
}
process.exit(exitCode);
