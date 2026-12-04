// Redis clients (node-redis and ioredis, fixtures/next-ecosystem-redis
// lib/redis-steps.ts) under next start and NextRS (1 and 4 isolates) on
// the same build: commands, expiry, transactions, reconnection after a
// server-side kill and after a Redis restart, authentication (requirepass
// and an ACL user), verified TLS against a TLS-only Redis and its negative
// controls, the outbound network policy, and connection cleanup (what each
// step leaves open, what a process leaves after SIGTERM, what an isolate
// leaves after it is replaced).
//
//   node tests/compat/redis-clients.mjs --project fixtures/next-ecosystem-redis \
//        --nextrs target/release/nextrs [--isolates 1,4] [--port 5510] [--json FILE] [--only step,step]
//
// The Redis endpoints come from the environment (tests/compat/redis-lib.mjs);
// REDIS_RESTART_CMD restarts the Redis at REDIS_RESTART_URL. Each step's
// outcome is reduced to what must match (values, or the class of error)
// and compared with next start's; the exact errors are kept in the JSON.
// Intended differences (NextRS's policy) are listed in KNOWN below.
import { writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { clientsNamed, endpoints, generation, parseArgs, redis, reporter, shell, sleep, startServer, waitHealthy } from "./redis-lib.mjs";

const args = parseArgs();
if (!args.project || !args.nextrs) {
  console.error("usage: redis-clients.mjs --project DIR --nextrs BIN [--isolates 1,4] [--port N] [--json FILE] [--only a,b]");
  process.exit(2);
}
const env = endpoints();
const project = resolve(args.project);
const isolateCounts = String(args.isolates ?? "1,4").split(",").map(Number);
const basePort = Number(args.port ?? 5510);
const only = args.only ? new Set(String(args.only).split(",")) : null;
const run = Date.now().toString(36);
const restartCmd = process.env.REDIS_RESTART_CMD;
if (!restartCmd) throw new Error("REDIS_RESTART_CMD is required (it restarts the Redis at REDIS_RESTART_URL)");

const STEPS = [
  "set-get", "expire-ttl", "multi-exec", "watch-conflict", "reconnect-kill", "restart",
  "auth-none", "auth-wrong-password", "auth-password", "acl-user", "acl-wrong-user",
  "tls-verified", "tls-wrong-ca", "tls-default-roots", "tls-wrong-servername", "tls-insecure", "tls-plain-to-tls-port",
  "unlisted", "closed-port", "pool",
];
const LIBS = ["node-redis", "ioredis"];
const applies = (lib, step) => !(lib === "ioredis" && step === "pool");

// The Redis a step talks to, and how the suite reaches it.
function target(step) {
  if (step.startsWith("auth") || step.startsWith("acl")) return { url: env.REDIS_AUTH_URL, options: { password: env.REDIS_AUTH_PASSWORD } };
  if (step.startsWith("tls-")) return { url: env.REDIS_TLS_URL, options: { ca: env.REDIS_TLS_CA } };
  if (step === "restart") return { url: env.REDIS_RESTART_URL, options: {} };
  if (step === "unlisted") return { url: env.REDIS_UNLISTED_URL, options: {} };
  if (step === "closed-port") return null;
  return { url: env.REDIS_URL, options: {} };
}

// Every connection except the suite's own CLIENT LIST.
async function connectionCount(t) {
  const [list] = await redis(t.url, [["CLIENT", "LIST"]], t.options);
  return list.split("\n").filter((l) => l.trim() && !/cmd=client\|list/.test(l)).length;
}

// The class of an error, which must match; the exact error is reported.
const VERIFY = new Set(["SELF_SIGNED_CERT_IN_CHAIN", "UNABLE_TO_GET_ISSUER_CERT_LOCALLY", "UNABLE_TO_VERIFY_LEAF_SIGNATURE", "DEPTH_ZERO_SELF_SIGNED_CERT", "CERT_SIGNATURE_FAILURE", "UNABLE_TO_GET_ISSUER_CERT"]);
function classify(error) {
  const code = error?.code ?? error?.cause?.code;
  const message = `${error?.message ?? ""} ${error?.cause?.message ?? ""}`;
  if (VERIFY.has(code)) return "tls-unverified";
  if (code === "ERR_TLS_CERT_ALTNAME_INVALID") return "tls-name-mismatch";
  if (code === "ERR_NEXTRS_TLS_VERIFY_REQUIRED") return "nextrs-verify-required";
  if (code === "ECONNREFUSED") return "connection-refused";
  if (/WRONGPASS/.test(message)) return "WRONGPASS";
  if (/NOAUTH/.test(message)) return "NOAUTH";
  if (code === "STEP_TIMEOUT" || /no answer in/.test(message)) return "timeout";
  if (/not allowed|--net-allow|ERR_NEXTRS_NET/.test(`${code} ${message}`)) return "nextrs-net-policy";
  if (/Socket closed unexpectedly|Connection is closed|ECONNRESET|socket hang up/i.test(message) || code === "ECONNRESET") return "connection-closed";
  return `${error?.name}:${code}`;
}
const normalize = (outcome) => (outcome.ok ? { ok: true, value: outcome.value } : { ok: false, class: classify(outcome.error) });

// Intended differences: NextRS's outbound policy (docs/security.md).
const KNOWN = {
  // rejectUnauthorized: false is refused unless --net-tls-insecure lists the destination.
  "tls-insecure": (base, cand) => base.ok && !cand.ok && cand.class === "nextrs-verify-required",
  // A destination --net-allow does not list cannot be reached.
  unlisted: (base, cand) => base.ok && !cand.ok && cand.class === "nextrs-net-policy",
};

async function runStep(server, lib, step) {
  const t = target(step);
  const before = t ? await connectionCount(t) : 0;
  const url = `${server.base}/api/clients/${lib}/${step}`;
  let outcome;
  if (step === "restart") {
    const pending = fetch(url).then((r) => r.json());
    const prefix = `${server.label}-c-${lib}-restart`;
    let seen = [];
    for (const deadline = Date.now() + 15_000; !seen.length && Date.now() < deadline; await sleep(100)) seen = await clientsNamed(t.url, prefix).catch(() => []);
    const restarted = await shell(restartCmd);
    outcome = await pending;
    outcome.restartCommand = { code: restarted.code, sawClient: seen.length > 0 };
    // The Redis must be back before the next step.
    for (let i = 0; i < 100; i++) {
      if (await redis(t.url, [["PING"]]).then(() => true, () => false)) break;
      await sleep(200);
    }
  } else {
    outcome = await (await fetch(url)).json();
  }
  // What the step left open (connections close asynchronously after QUIT).
  let leftover = 0;
  if (t) {
    leftover = (await connectionCount(t)) - before;
    for (const deadline = Date.now() + 3000; leftover > 0 && Date.now() < deadline; await sleep(100)) leftover = (await connectionCount(t)) - before;
  }
  return { outcome, leftover };
}

const servers = [{ name: "next-start", kind: "next" }, ...isolateCounts.map((n) => ({ name: `nextrs-${n}iso`, kind: "nextrs", isolates: n }))];
const results = {};
const lifecycle = {};
const report = reporter("redis-clients");

// The ACL user of the auth Redis (credentials made by the caller for the run).
const acl = await redis(env.REDIS_AUTH_URL, [["ACL", "SETUSER", "fixture", "reset", "on", `>${env.REDIS_ACL_PASSWORD}`, "~*", "+@all"]], { password: env.REDIS_AUTH_PASSWORD });
if (acl[0] instanceof Error) throw acl[0];

for (const [i, s] of servers.entries()) {
  const port = basePort + i;
  const metricsPort = basePort + 20 + i;
  const label = `rc${run}${s.kind === "next" ? "n" : `r${s.isolates}`}`;
  const server = startServer({
    kind: s.kind, project, port, nextrs: args.nextrs, isolates: s.isolates, label, upstream: "http://127.0.0.1:5559",
    extra: ["--js-stall-timeout", "2", "--metrics-addr", `127.0.0.1:${metricsPort}`],
  });
  if (!(await waitHealthy(port))) {
    console.error(server.log().slice(-3000));
    throw new Error(`${s.name} did not start`);
  }
  results[s.name] = {};
  for (const lib of LIBS) {
    results[s.name][lib] = {};
    for (const step of STEPS) {
      if (!applies(lib, step) || (only && !only.has(step))) continue;
      try {
        results[s.name][lib][step] = await runStep({ ...server, label }, lib, step);
      } catch (error) {
        results[s.name][lib][step] = { outcome: { ok: false, error: { name: "SuiteError", message: String(error?.stack ?? error) } }, leftover: null };
      }
    }
  }

  // Connections held by a request outlive it (module state); they must go
  // when the isolate that holds them is replaced (NextRS, 1 isolate) and
  // when the process stops.
  const held = `${label}-c-`;
  const life = (lifecycle[s.name] = {});
  for (const lib of LIBS) await fetch(`${server.base}/api/clients/${lib}/hold`).then((r) => r.json());
  life.heldBeforeStop = (await clientsNamed(env.REDIS_URL, held)).length;
  if (s.kind === "nextrs" && s.isolates === 1) {
    const gen0 = await generation(metricsPort);
    const spun = await fetch(`${server.base}/api/spin?ms=6000`).then((r) => r.status, (e) => String(e));
    let gen1 = gen0;
    for (const deadline = Date.now() + 30_000; JSON.stringify(gen1) === JSON.stringify(gen0) && Date.now() < deadline; await sleep(200)) gen1 = await generation(metricsPort);
    await waitHealthy(port, 30_000);
    let after = await clientsNamed(env.REDIS_URL, held);
    for (const deadline = Date.now() + 5000; after.length && Date.now() < deadline; await sleep(200)) after = await clientsNamed(env.REDIS_URL, held);
    Object.assign(life, { replacement: { gen0, gen1, spun, heldAfterReplacement: after.length } });
    for (const lib of LIBS) await fetch(`${server.base}/api/clients/${lib}/hold`).then((r) => r.json());
    life.heldBeforeStop = (await clientsNamed(env.REDIS_URL, held)).length;
  }
  const stopped = Date.now();
  life.exit = await server.stop("SIGTERM");
  life.exitMs = Date.now() - stopped;
  let left = await clientsNamed(env.REDIS_URL, held);
  for (const deadline = Date.now() + 5000; left.length && Date.now() < deadline; await sleep(200)) left = await clientsNamed(env.REDIS_URL, held);
  life.leftAfterStop = left.length;
  life.logTail = server.log().split("\n").filter((l) => /error|warn|panic/i.test(l)).slice(-15);
}

// ---------------------------------------------------------------- verdicts
const baseline = results["next-start"];
for (const s of servers) {
  for (const lib of LIBS) {
    for (const [step, r] of Object.entries(results[s.name][lib])) {
      const own = normalize(r.outcome);
      const detail = { outcome: r.outcome, leftover: r.leftover };
      if (r.leftover > 0) {
        report.add({ server: s.name, scenario: `${lib}/${step}`, verdict: "LEAK", detail });
        continue;
      }
      if (s.kind === "next") {
        report.add({ server: s.name, scenario: `${lib}/${step}`, verdict: "PASS", note: own.ok ? "ok" : own.class, detail });
        continue;
      }
      const base = normalize(baseline[lib][step].outcome);
      if (JSON.stringify(base) === JSON.stringify(own)) report.add({ server: s.name, scenario: `${lib}/${step}`, verdict: "MATCH", detail });
      else if (KNOWN[step]?.(base, own)) report.add({ server: s.name, scenario: `${lib}/${step}`, verdict: "KNOWN", note: `${base.ok ? "ok" : base.class} vs ${own.class}`, detail: { baseline: baseline[lib][step].outcome, candidate: r.outcome } });
      else report.add({ server: s.name, scenario: `${lib}/${step}`, verdict: "DIFF", detail: { baseline: base, candidate: own, raw: r.outcome, rawBaseline: baseline[lib][step].outcome } });
    }
  }
  const life = lifecycle[s.name];
  const lifeOk = life.leftAfterStop === 0 && life.heldBeforeStop >= 4 && (!life.replacement || (life.replacement.heldAfterReplacement === 0 && JSON.stringify(life.replacement.gen1) !== JSON.stringify(life.replacement.gen0)));
  report.add({ server: s.name, scenario: "lifecycle/cleanup", verdict: lifeOk ? "PASS" : "FAIL", note: JSON.stringify({ held: life.heldBeforeStop, afterStop: life.leftAfterStop, replacement: life.replacement?.heldAfterReplacement }), detail: life });
}
const unexpected = report.summary();
if (args.json) writeFileSync(args.json, JSON.stringify({ run, servers, results, lifecycle, verdicts: report.rows }, null, 2));
process.exit(unexpected ? 1 : 0);
