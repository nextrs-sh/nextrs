// Native memory across isolate replacements (issue #82): how much RSS each
// replacement leaves behind, whether it levels off, and what the allocator
// options and memory reclamation return, side by side on one host.
//
//   node benchmarks/replacement_retention.mjs --out DIR \
//     [--app fixtures/next-app/.next] [--minutes 10] [--idle 150] [--inject-every 20] \
//     [--port 5470] [--scope] \
//     --server 'NAME=BIN|ISOLATES|MEMORY_MAX|extra args...' [--server ...]
//
// Every server serves the same build with --js-runtime embedded-v8 and
// --js-stall-timeout 1, under benchmarks/soak.mjs (concurrency 4, a 3 s CPU
// stall injected every --inject-every seconds, so each injection replaces an
// isolate), then idles. All servers run at once, so they share the host's
// conditions; compare variants within one run. MEMORY_MAX is `-` or a size
// for systemd's MemoryMax (needs --scope).
//
// --scope runs each server in its own systemd user scope (systemd-run
// --user --scope), which adds cgroup memory (memory.current, memory.peak,
// memory.stat) to every sample and allows MEMORY_MAX; without it only
// process figures are sampled.
//
// Samples every 5 s: RSS, PSS and anonymous memory (smaps_rollup), threads,
// fds and sockets, replacements, V8 heap, glibc malloc figures, reclamation
// and trim counters. A probe (2 sequential clients on /api/health) records
// every request's latency, so requests that start within 2 s after a
// replacement can be compared with the rest. Writes DIR/samples.jsonl,
// DIR/summary.json (one object per server) and DIR/latency.json.
//
// Build the fixture first (cd fixtures/next-app && npm ci && npx next build).
// Linux only (/proc).
import { spawn } from "node:child_process";
import { readFileSync, appendFileSync, mkdirSync, writeFileSync, readdirSync, readlinkSync } from "node:fs";
import { join } from "node:path";

const argv = process.argv.slice(2);
const opt = (name, def) => (argv.includes(`--${name}`) ? argv[argv.indexOf(`--${name}`) + 1] : def);
const out = opt("out");
const minutes = Number(opt("minutes", "10"));
const idleS = Number(opt("idle", "90"));
const here = new URL(".", import.meta.url).pathname;
const app = opt("app", join(here, "../fixtures/next-app/.next"));
const soak = opt("soak", join(here, "soak.mjs"));
const useScope = argv.includes("--scope");
const injectEvery = opt("inject-every", "20");
const basePort = Number(opt("port", "5470"));
const specs = argv.flatMap((a, i) => (a === "--server" ? [argv[i + 1]] : []));
mkdirSync(out, { recursive: true });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const t0 = Date.now();
const rel = () => Date.now() - t0;
let phase = "start";

const servers = specs.map((s, i) => {
  const [name, rest] = s.split(/=(.*)/s);
  const [bin, isolates, memMax, ...extra] = rest.split("|");
  const port = basePort + i * 2;
  const met = port + 1;
  const serve = [bin, "start", app, "--port", String(port), "--js-runtime", "embedded-v8",
    "--isolates", isolates, "--js-stall-timeout", "1", "--metrics-addr", `127.0.0.1:${met}`, ...extra.filter(Boolean)];
  let args = serve;
  let cmd = bin;
  if (useScope) {
    const scope = ["--user", "--scope", "--quiet", `--unit=nextrs-retention-${name}-${process.pid}`];
    if (memMax && memMax !== "-") scope.push("-p", `MemoryMax=${memMax}`, "-p", "MemorySwapMax=0");
    cmd = "systemd-run";
    args = [...scope, ...serve];
  } else if (memMax && memMax !== "-") {
    throw new Error(`${name}: a memory limit needs --scope`);
  }
  const log = join(out, `server-${name}.log`);
  const p = spawn(cmd, cmd === bin ? args.slice(1) : args, { stdio: ["ignore", "ignore", "pipe"] });
  p.stderr.on("data", (d) => appendFileSync(log, d));
  writeFileSync(join(out, `cmd-${name}.txt`), [cmd, ...args].join(" ") + "\n");
  return { name, port, met, p, isolates: Number(isolates), events: [], lastRestarts: 0, lat: [] };
});
const stopAll = () => servers.forEach((s) => { try { s.p.kill("SIGTERM"); } catch {} });
process.on("exit", stopAll);

const procOf = (pid) => {
  const r = {};
  try {
    const st = readFileSync(`/proc/${pid}/status`, "utf8");
    r.rss = Number(/VmRSS:\s+(\d+)/.exec(st)[1]) / 1024;
    r.threads = Number(/Threads:\s+(\d+)/.exec(st)[1]);
    const sm = readFileSync(`/proc/${pid}/smaps_rollup`, "utf8");
    r.pss = Number(/^Pss:\s+(\d+)/m.exec(sm)[1]) / 1024;
    r.anon = Number(/^Anonymous:\s+(\d+)/m.exec(sm)[1]) / 1024;
    const fds = readdirSync(`/proc/${pid}/fd`);
    r.fds = fds.length;
    r.sockets = fds.filter((f) => { try { return readlinkSync(`/proc/${pid}/fd/${f}`).startsWith("socket:"); } catch { return false; } }).length;
    if (useScope) {
      const cg = readFileSync(`/proc/${pid}/cgroup`, "utf8").trim().split(":").pop();
      const base = `/sys/fs/cgroup${cg}`;
      r.cg_current = Number(readFileSync(`${base}/memory.current`, "utf8")) / 2 ** 20;
      try { r.cg_peak = Number(readFileSync(`${base}/memory.peak`, "utf8")) / 2 ** 20; } catch {}
      const ms = Object.fromEntries(readFileSync(`${base}/memory.stat`, "utf8").trim().split("\n").map((l) => l.split(" ")));
      r.cg_anon = Number(ms.anon) / 2 ** 20;
      r.cg_file = Number(ms.file) / 2 ** 20;
    }
  } catch (e) { r.error = String(e.message); }
  for (const k of Object.keys(r)) if (typeof r[k] === "number") r[k] = Math.round(r[k] * 10) / 10;
  return r;
};
async function metrics(s) {
  try { return await (await fetch(`http://127.0.0.1:${s.met}/metrics.json`)).json(); } catch { return {}; }
}

for (const s of servers) {
  for (let i = 0; i < 600; i++) {
    try { if ((await fetch(`http://127.0.0.1:${s.met}/readyz`)).status === 200) break; } catch {}
    await sleep(250);
  }
}

async function sample() {
  for (const s of servers) {
    const m = await metrics(s);
    const ex = m.executors ?? [];
    const row = { t_s: Math.round(rel() / 1000), phase, name: s.name, ...procOf(s.p.pid),
      restarts: ex.reduce((a, e) => a + e.restarts, 0),
      heap_total: Math.round(ex.reduce((a, e) => a + (e.heap_total_bytes ?? 0), 0) / 2 ** 20),
      heap_used: Math.round(ex.reduce((a, e) => a + (e.heap_used_bytes ?? 0), 0) / 2 ** 20),
      malloc_in_use: Math.round((m.memory?.malloc?.in_use_bytes ?? 0) / 2 ** 20),
      malloc_free: Math.round((m.memory?.malloc?.free_bytes ?? 0) / 2 ** 20),
      malloc_arena: Math.round((m.memory?.malloc?.arena_bytes ?? 0) / 2 ** 20),
      reclaims_idle: m.memory_reclaims_idle ?? null, reclaims_pressure: m.memory_reclaims_pressure ?? null,
      trims_after_replacement: m.allocator_trims_after_replacement ?? null };
    appendFileSync(join(out, "samples.jsonl"), JSON.stringify(row) + "\n");
  }
}
// Replacement events: restarts polled every 500 ms.
const poll = setInterval(async () => {
  for (const s of servers) {
    const m = await metrics(s);
    const r = (m.executors ?? []).reduce((a, e) => a + e.restarts, 0);
    if (r > s.lastRestarts) { for (let k = s.lastRestarts; k < r; k++) s.events.push(rel()); s.lastRestarts = r; }
  }
}, 500);
let probing = true;
async function probe(s) {
  while (probing) {
    const start = rel();
    let status = 0;
    try { const res = await fetch(`http://127.0.0.1:${s.port}/api/health?probe=1`); status = res.status; await res.arrayBuffer(); } catch { status = -1; }
    s.lat.push([start, rel() - start, status, phase]);
    await sleep(20);
  }
}
const timer = setInterval(sample, 5000);
await sample();
phase = "load";
const probes = servers.flatMap((s) => [probe(s), probe(s)]);
const loads = servers.map((s) => new Promise((res) => {
  const p = spawn(process.execPath, [soak, "--target", `http://127.0.0.1:${s.port}`, "--minutes", String(minutes), "--concurrency", "4",
    "--inject-every", injectEvery, "--inject-ms", "3000", "--sample-every", "60", "--json", join(out, `soak-${s.name}.json`)], { stdio: ["ignore", "ignore", "pipe"] });
  p.stderr.on("data", (d) => appendFileSync(join(out, `soak-${s.name}.err`), d));
  p.on("close", (code) => res(code));
}));
const soakCodes = await Promise.all(loads);
phase = "idle";
probing = false;
await Promise.all(probes);
await sleep(idleS * 1000);
await sample();
clearInterval(timer);
clearInterval(poll);

const pct = (a, q) => { if (!a.length) return null; const s = [...a].sort((x, y) => x - y); return s[Math.min(s.length - 1, Math.floor(q * s.length))]; };
const rows = readFileSync(join(out, "samples.jsonl"), "utf8").trim().split("\n").map((l) => JSON.parse(l));
const summary = servers.map((s, i) => {
  const r = rows.filter((x) => x.name === s.name);
  const load = r.filter((x) => x.phase === "load");
  const first = load.find((x) => x.t_s > 0) ?? load[0];
  const endLoad = load.at(-1);
  const end = r.at(-1);
  const third = Math.floor(load.length / 3);
  const med = (a, k) => pct(a.map((x) => x[k]).filter((v) => typeof v === "number"), 0.5);
  const near = (t) => s.events.some((e) => t >= e && t < e + 2000);
  const loadLat = s.lat.filter((x) => x[3] === "load");
  const after = loadLat.filter((x) => near(x[0])).map((x) => x[1]);
  const other = loadLat.filter((x) => !near(x[0])).map((x) => x[1]);
  const statuses = {};
  for (const x of loadLat) statuses[x[2]] = (statuses[x[2]] ?? 0) + 1;
  return {
    name: s.name, isolates: s.isolates, soak_exit: soakCodes[i], replacements: endLoad?.restarts,
    rss_start: first?.rss, rss_end_load: endLoad?.rss, rss_max: Math.max(...r.map((x) => x.rss ?? 0)), rss_after_idle: end?.rss,
    pss_end_load: endLoad?.pss, pss_after_idle: end?.pss, cg_end_load: endLoad?.cg_current, cg_after_idle: end?.cg_current, cg_peak: end?.cg_peak,
    rss_median_mid_third: med(load.slice(third, 2 * third), "rss"), rss_median_last_third: med(load.slice(2 * third), "rss"),
    malloc_free_start: first?.malloc_free, malloc_free_end_load: endLoad?.malloc_free, malloc_free_after_idle: end?.malloc_free,
    malloc_arena_end_load: endLoad?.malloc_arena, malloc_arena_after_idle: end?.malloc_arena,
    heap_total_after_idle: end?.heap_total,
    threads: [first?.threads, endLoad?.threads, end?.threads], fds: [first?.fds, endLoad?.fds, end?.fds], sockets: [first?.sockets, endLoad?.sockets, end?.sockets],
    mib_per_replacement: endLoad?.restarts ? Math.round(((endLoad.rss - first.rss) / endLoad.restarts) * 10) / 10 : null,
    reclaims_idle: end?.reclaims_idle, reclaims_pressure: end?.reclaims_pressure, trims_after_replacement: end?.trims_after_replacement,
    probe: { statuses, n_after_replacement: after.length, n_other: other.length,
      after_p50: pct(after, 0.5), after_p95: pct(after, 0.95), after_p99: pct(after, 0.99),
      other_p50: pct(other, 0.5), other_p95: pct(other, 0.95), other_p99: pct(other, 0.99) },
  };
});
writeFileSync(join(out, "summary.json"), JSON.stringify(summary, null, 2));
writeFileSync(join(out, "latency.json"), JSON.stringify(servers.map((s) => ({ name: s.name, events: s.events, lat: s.lat }))));
console.log(JSON.stringify(summary, null, 1));
stopAll();
process.exit(0);
