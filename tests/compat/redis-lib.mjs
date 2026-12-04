// Shared helpers for the Redis suites (tests/compat/redis-clients.mjs,
// tests/compat/redis-cache-handlers.mjs): a minimal RESP client for the
// suites' own administrative commands (CLIENT LIST, ACL, FLUSHDB), the
// Redis endpoints the fixture uses, and starting and stopping next start
// and nextrs on fixtures/next-ecosystem-redis.
//
// Endpoints come from the environment, so that CI (docker) and local runs
// (any container runtime) can use their own ports:
//
//   REDIS_URL           plain Redis for the client suites
//   REDIS_AUTH_URL      a Redis with requirepass; REDIS_AUTH_PASSWORD is its
//                       password, REDIS_ACL_PASSWORD the password the suite
//                       gives the ACL user it creates ("fixture")
//   REDIS_TLS_URL       a TLS-only Redis (rediss://127.0.0.1:PORT) whose
//                       certificate names IP 127.0.0.1, issued by the CA in
//                       REDIS_TLS_CA (PEM); REDIS_WRONG_CA is another CA
//   REDIS_RESTART_URL   a plain Redis the suites restart (REDIS_RESTART_CMD)
//   REDIS_CACHE_URL     the cache handlers' Redis (restarted with
//                       REDIS_CACHE_RESTART_CMD)
//   REDIS_UNLISTED_URL  a running Redis that nextrs is NOT allowed to reach
//   REDIS_CLOSED_URL    a port nothing listens on
import { spawn } from "node:child_process";
import net from "node:net";
import tls from "node:tls";

export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export function parseArgs(argv = process.argv.slice(2)) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    if (!argv[i].startsWith("--")) continue;
    const next = argv[i + 1];
    out[argv[i].slice(2)] = next === undefined || next.startsWith("--") ? true : next;
    if (next !== undefined && !next.startsWith("--")) i++;
  }
  return out;
}

export function endpoints(env = process.env) {
  const need = ["REDIS_URL", "REDIS_AUTH_URL", "REDIS_AUTH_PASSWORD", "REDIS_ACL_PASSWORD", "REDIS_TLS_URL", "REDIS_TLS_CA", "REDIS_WRONG_CA", "REDIS_RESTART_URL", "REDIS_CACHE_URL", "REDIS_UNLISTED_URL", "REDIS_CLOSED_URL"];
  const missing = need.filter((n) => !env[n]);
  if (missing.length) throw new Error(`missing environment: ${missing.join(", ")}`);
  return Object.fromEntries(need.map((n) => [n, env[n]]));
}

// The --net-allow rules nextrs needs for the fixture: every Redis the
// fixture may reach except REDIS_UNLISTED_URL (the policy's negative
// control), and the upstream.
export function netAllow(upstream, env = process.env) {
  const tcp = ["REDIS_URL", "REDIS_AUTH_URL", "REDIS_TLS_URL", "REDIS_RESTART_URL", "REDIS_CACHE_URL", "REDIS_CLOSED_URL"].map((n) => {
    const u = new URL(env[n]);
    return `tcp://${u.hostname}:${u.port}`;
  });
  return [...new Set(tcp)].flatMap((rule) => ["--net-allow", rule]).concat(["--net-allow", upstream, "--net-allow-addr", "127.0.0.0/8"]);
}

// Variables the fixture reads (passed to nextrs with --js-env; next start
// inherits the environment).
export const JS_ENV = [
  "REDIS_URL", "REDIS_AUTH_URL", "REDIS_AUTH_PASSWORD", "REDIS_ACL_PASSWORD", "REDIS_TLS_URL", "REDIS_TLS_CA", "REDIS_WRONG_CA",
  "REDIS_RESTART_URL", "REDIS_CACHE_URL", "REDIS_UNLISTED_URL", "REDIS_CLOSED_URL", "REDIS_KEY_PREFIX", "REDIS_CLIENT_NAME",
  "NEXTRS_UPSTREAM", "FIXTURE_OUTSIDE_DIR", "FIXTURE_DIST",
];

// ---------------------------------------------------------------- RESP

function encode(args) {
  let out = `*${args.length}\r\n`;
  for (const a of args) {
    const s = Buffer.from(String(a));
    out += `$${s.length}\r\n${s}\r\n`;
  }
  return out;
}

// Parses one reply from buf at offset; returns [value, nextOffset] or null.
function parse(buf, at = 0) {
  if (at >= buf.length) return null;
  const end = buf.indexOf("\r\n", at);
  if (end < 0) return null;
  const type = String.fromCharCode(buf[at]);
  const line = buf.toString("utf8", at + 1, end);
  const next = end + 2;
  if (type === "+") return [line, next];
  if (type === "-") return [Object.assign(new Error(line), { redis: true }), next];
  if (type === ":") return [Number(line), next];
  if (type === "$") {
    const n = Number(line);
    if (n < 0) return [null, next];
    if (buf.length < next + n + 2) return null;
    return [buf.toString("utf8", next, next + n), next + n + 2];
  }
  if (type === "*") {
    const n = Number(line);
    if (n < 0) return [null, next];
    const items = [];
    let pos = next;
    for (let i = 0; i < n; i++) {
      const r = parse(buf, pos);
      if (!r) return null;
      items.push(r[0]);
      pos = r[1];
    }
    return [items, pos];
  }
  throw new Error(`unexpected RESP type ${type}`);
}

// Runs commands on one short-lived connection (AUTH first when the URL or
// options carry a password); returns the replies (errors as Error values).
export async function redis(url, commands, { password, ca, timeout = 20000 } = {}) {
  const u = new URL(url);
  const port = Number(u.port || 6379);
  const host = u.hostname;
  const pass = password ?? (u.password ? decodeURIComponent(u.password) : undefined);
  const all = pass ? [["AUTH", ...(u.username ? [decodeURIComponent(u.username)] : []), pass], ...commands] : commands;
  const socket = u.protocol === "rediss:" ? tls.connect({ host, port, ca, servername: net.isIP(host) ? undefined : host }) : net.connect({ host, port });
  return await new Promise((resolve, reject) => {
    let buf = Buffer.alloc(0);
    const replies = [];
    const timer = setTimeout(() => {
      socket.destroy();
      reject(new Error(`redis ${url}: timeout`));
    }, timeout);
    socket.on(u.protocol === "rediss:" ? "secureConnect" : "connect", () => socket.write(all.map(encode).join("")));
    socket.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      for (;;) {
        const r = parse(buf);
        if (!r) break;
        replies.push(r[0]);
        buf = buf.subarray(r[1]);
      }
      if (replies.length === all.length) {
        clearTimeout(timer);
        socket.end();
        resolve(pass ? replies.slice(1) : replies);
      }
    });
    socket.on("error", (e) => {
      clearTimeout(timer);
      reject(e);
    });
  });
}

// Connections whose CLIENT SETNAME name starts with prefix.
export async function clientsNamed(url, prefix, options) {
  const [list] = await redis(url, [["CLIENT", "LIST"]], options);
  if (list instanceof Error) throw list;
  return list
    .split("\n")
    .map((line) => /(?:^| )name=(\S*)/.exec(line)?.[1])
    .filter((name) => name && name.startsWith(prefix));
}

// Polls until no connection named with prefix is left (or the deadline).
export async function settleClients(url, prefix, options, ms = 3000) {
  let names = await clientsNamed(url, prefix, options);
  for (const deadline = Date.now() + ms; names.length && Date.now() < deadline; ) {
    await sleep(100);
    names = await clientsNamed(url, prefix, options);
  }
  return names;
}

// ---------------------------------------------------------------- servers

export function shell(command) {
  return new Promise((resolve) => {
    const child = spawn("sh", ["-c", command], { stdio: ["ignore", "pipe", "pipe"] });
    let out = "";
    child.stdout.on("data", (d) => (out += d));
    child.stderr.on("data", (d) => (out += d));
    child.on("exit", (code) => resolve({ code, out: out.trim() }));
  });
}

export async function waitHealthy(port, ms = 60_000) {
  for (const deadline = Date.now() + ms; Date.now() < deadline; ) {
    try {
      if ((await fetch(`http://127.0.0.1:${port}/api/health`)).ok) return true;
    } catch {}
    await sleep(150);
  }
  return false;
}

// Starts a server on dist (a build directory of the project). kind is
// "next" (next start) or "nextrs"; label names its connections and keys.
export function startServer({ kind, project, dist = ".next", variant, port, nextrs, isolates = 1, extra = [], upstream, label, env = {} }) {
  const childEnv = {
    ...process.env,
    NEXTRS_VARIANT: variant ?? "default",
    NEXT_TELEMETRY_DISABLED: "1",
    REDIS_KEY_PREFIX: label,
    REDIS_CLIENT_NAME: label,
    NEXTRS_UPSTREAM: upstream,
    ...env,
  };
  let child;
  if (kind === "next") {
    const bin = `${project}/node_modules/next/dist/bin/next`;
    child = spawn(process.execPath, [bin, "start", "-H", "127.0.0.1", "-p", String(port)], { cwd: project, env: childEnv, stdio: ["ignore", "pipe", "pipe"], detached: true });
  } else {
    const args = [
      "start", `${project}/${dist}`, "--port", String(port), "--js-runtime", "embedded-v8", "--isolates", String(isolates),
      ...JS_ENV.flatMap((n) => ["--js-env", n]), ...netAllow(upstream, childEnv), ...extra,
    ];
    child = spawn(nextrs, args, { env: childEnv, stdio: ["ignore", "pipe", "pipe"] });
  }
  let log = "";
  child.stdout.on("data", (d) => (log += d));
  child.stderr.on("data", (d) => (log += d));
  const exited = new Promise((resolve) => child.on("exit", (code, signal) => resolve({ code, signal })));
  return {
    kind, port, label, child, exited,
    base: `http://127.0.0.1:${port}`,
    log: () => log,
    async stop(signal = "SIGTERM") {
      if (child.exitCode !== null || child.signalCode !== null) return exited;
      try {
        if (kind === "next") process.kill(-child.pid, signal);
        else child.kill(signal);
      } catch {}
      const timer = setTimeout(() => {
        try {
          if (kind === "next") process.kill(-child.pid, "SIGKILL");
          else child.kill("SIGKILL");
        } catch {}
      }, 20_000);
      const result = await exited;
      clearTimeout(timer);
      return result;
    },
  };
}

// The NextRS isolate generation (from --metrics-addr).
export async function generation(metricsPort) {
  try {
    const j = await (await fetch(`http://127.0.0.1:${metricsPort}/metrics.json`)).json();
    return j.executors.map((e) => e.generation);
  } catch {
    return null;
  }
}

// Comparison bookkeeping shared by the suites.
export function reporter(name) {
  const rows = [];
  let unexpected = 0;
  return {
    rows,
    // verdict: MATCH, KNOWN (an intended, documented difference), DIFF,
    // FAIL (an outcome the scenario's oracle rejects), ERROR.
    add(row) {
      rows.push(row);
      if (!["MATCH", "KNOWN", "PASS"].includes(row.verdict)) unexpected++;
      const extra = row.verdict === "MATCH" || row.verdict === "PASS" ? "" : `  ${JSON.stringify(row.detail ?? {}).slice(0, 900)}`;
      console.log(`${row.verdict.padEnd(6)} ${row.server.padEnd(14)} ${row.scenario}${row.note ? ` (${row.note})` : ""}${extra}`);
    },
    summary() {
      const by = {};
      for (const r of rows) by[r.verdict] = (by[r.verdict] ?? 0) + 1;
      console.log(`${name}: ${JSON.stringify(by)}; unexpected ${unexpected}`);
      return unexpected;
    },
  };
}
