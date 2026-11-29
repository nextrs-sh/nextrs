// Resource-limit and fault checks for NextRS's image optimizer (Phase 2D):
//   node benchmarks/image_faults.mjs --server URL --metrics URL [--baseline URL] [--out file] [--pid PID]
// 1. 30 distinct 24 MP transformations at once: peak RSS, transformations
//    at a time (bounded by --image-concurrency), all answered.
// 2. 40 clients that disconnect after 30 ms: cancellations, then the
//    server still answers, RSS back near its level.
// 3. Public-image transformations never use an isolate: executor request
//    count unchanged; a route handler source does use one.
// 4. Memory admission: reservations and source bytes all return to zero;
//    the burst reserved memory, never above the budget (exit 1 otherwise).
// 5. With --exhaustion (RE-5.1D; start the server with small budgets, e.g.
//    --image-source-budget 16 --image-memory-budget 48 --image-cache-max-memory 0,
//    and --upstream URL of tests/compat/image-upstream.mjs, whose port the
//    fixture was built with): bursts of distinct remote large sources (the
//    source budget) and of distinct widths of the local 24 MP JPEG (the
//    work budget). Every answer is a valid WebP 200 or a 503 with
//    Retry-After, or (work larger than the whole work budget, which NextRS
//    serves unchanged, as next start does when sharp refuses) the source
//    JPEG itself, counted apart as "200-unchanged"; nothing else. Every
//    reservation is given back; then the server answers correctly again
//    (recovery). --exhaustion runs this section only (sections 1-4 assume
//    the default budgets).
// Every 200 is checked: Content-Type image/webp, RIFF....WEBP magic.
import http from "node:http";
import { execSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";

const args = Object.fromEntries(process.argv.slice(2).reduce((p, a, i, all) => (a.startsWith("--") && p.push([a.slice(2), all[i + 1]]), p), []));
// --pid PID names the server process where `ss` is not available.
const rss = (port) => {
  const pid = args.pid ?? /pid=(\d+)/.exec(execSync(`ss -ltnpH 'sport = :${port}'`).toString())[1];
  return Number(/VmRSS:\s+(\d+)/.exec(readFileSync(`/proc/${pid}/status`, "utf8"))[1]) / 1024;
};
// A 200 must be a WebP (Content-Type and magic bytes): a status alone would
// accept an error page or an unchanged source (RE-5.1D).
const invalid = [];
const get = (base, path, { abortMs, detail, unchanged } = {}) =>
  new Promise((resolve) => {
    const u = new URL(base);
    const req = http.get({ host: u.hostname, port: u.port, path, headers: { accept: "image/webp" } }, (res) => {
      const head = [];
      let got = 0;
      res.on("data", (c) => {
        if (got < 12) head.push(c.subarray(0, 12 - got));
        got += c.length;
      });
      res.on("end", () => {
        const magic = Buffer.concat(head);
        const type = res.headers["content-type"] ?? "";
        let status = res.statusCode;
        const webp = type.startsWith("image/webp") && magic.subarray(0, 4).toString("latin1") === "RIFF" && magic.subarray(8, 12).toString("latin1") === "WEBP";
        const jpeg = type.startsWith("image/jpeg") && magic.subarray(0, 3).toString("hex") === "ffd8ff";
        if (status === 200 && !webp && unchanged && jpeg) status = "200-unchanged";
        else if (status === 200 && !webp) {
          invalid.push({ path, type, magic: magic.toString("hex") });
          status = "invalid-200";
        }
        if (status === 503 && !res.headers["retry-after"]) status = "503-without-retry-after";
        resolve(detail ? { status, bytes: got } : status);
      });
    });
    req.on("error", () => resolve(timedOut ? "timeout" : "aborted"));
    if (abortMs) setTimeout(() => req.destroy(), abortMs);
    // A request that never ends (work waiting for memory that is never
    // returned) is a failure, not a hang.
    let timedOut = false;
    req.setTimeout(60_000, () => { timedOut = true; req.destroy(); });
  });
const metrics = async () => JSON.parse(await new Promise((r) => http.get(`${args.metrics}/metrics.json`, (res) => { let b = ""; res.on("data", (c) => (b += c)); res.on("end", () => r(b)); })));
const img = (w, q, extra = "large.jpg") => `/_next/image?url=%2Fphotos%2F${extra}&w=${w}&q=${q}`;
const keys = [640, 750, 828, 1080, 1200, 1920, 2048, 3840, 384, 256].flatMap((w) => [50, 75, 90].map((q) => img(w, q)));
const out = {};
async function burst(base, label) {
  const port = new URL(base).port;
  const before = rss(port);
  let peak = before;
  const t = setInterval(() => (peak = Math.max(peak, rss(port))), 50);
  const t0 = Date.now();
  const statuses = await Promise.all(keys.map((k) => get(base, k)));
  clearInterval(t);
  return { label, requests: keys.length, seconds: (Date.now() - t0) / 1000, statuses: [...new Set(statuses)], rssBeforeMiB: Math.round(before), peakRssMiB: Math.round(peak) };
}
if (!args.exhaustion) {
if (args.baseline) out.burstNextStart = await burst(args.baseline, "next start");
// Reservations seen while the burst runs (memory admission, Phase 2E).
let reservedPeak = 0, reservedSampling = true;
const reservedSampler = (async () => {
  while (reservedSampling) {
    const m = (await metrics()).images;
    reservedPeak = Math.max(reservedPeak, m.memory_reserved_bytes ?? 0);
    await new Promise((r) => setTimeout(r, 20));
  }
})();
out.burstNextrs = await burst(args.server, "nextrs");
reservedSampling = false;
await reservedSampler;
{
  const m = (await metrics()).images;
  out.burstNextrs.transforms = m.transforms;
  out.burstNextrs.fallbacks = m.fallbacks;
}
// 2. Aborting clients (bomb-free sources, distinct keys: odd.jpg / photo.webp).
const before = await metrics();
const port = new URL(args.server).port;
const rss0 = rss(port);
const aborts = await Promise.all(
  ["odd.jpg", "photo.webp", "alpha.png", "p3.jpg"].flatMap((f) => [640, 750, 828, 1080, 1200, 1920, 2048, 384, 256, 128].map((w) => get(args.server, img(w, 75, f), { abortMs: 30 }))),
);
await new Promise((r) => setTimeout(r, 3000));
const after = await metrics();
out.aborts = {
  clients: aborts.length,
  aborted: aborts.filter((s) => s === "aborted").length,
  cancelledTransforms: after.images.cancelled - before.images.cancelled,
  transformsStarted: after.images.transforms - before.images.transforms,
  inFlightAfter: after.images.in_flight,
  queuedAfter: after.images.queued,
  rssBeforeMiB: Math.round(rss0),
  rssAfterMiB: Math.round(rss(port)),
  answersAfter: await get(args.server, img(640, 75, "odd.jpg")),
};
// 3. Isolates: executor requests before/after public-image transformations.
const execBefore = (await metrics()).requests_admitted;
const publicStatuses = await Promise.all([32, 48, 64, 96].map((w) => get(args.server, img(w, 50, "photo.jpg"))));
const execAfterPublic = (await metrics()).requests_admitted;
await get(args.server, "/_next/image?url=%2Fapi%2Fimage%2Fdyn.png&w=128&q=50");
const execAfterRoute = (await metrics()).requests_admitted;
out.isolates = { publicStatuses, executorRequestsForPublicImages: execAfterPublic - execBefore, executorRequestsForRouteSource: execAfterRoute - execAfterPublic };
// 4. Admission accounting: everything reserved comes back once the work
// (aborted or finished) has ended; the burst reserved memory, within the budget.
{
  let m;
  for (let i = 0; i < 100; i++) {
    m = (await metrics()).images;
    if (!m.memory_reserved_bytes && !m.source_held_bytes && !m.in_flight) break;
    await new Promise((r) => setTimeout(r, 100));
  }
  const failures = [];
  if (out.burstNextrs.statuses.some((x) => x !== 200)) failures.push(`burst answers: ${JSON.stringify(out.burstNextrs.statuses)}`);
  if (m.memory_reserved_bytes) failures.push(`memory still reserved: ${m.memory_reserved_bytes}`);
  if (m.source_held_bytes) failures.push(`source bytes still held: ${m.source_held_bytes}`);
  if (!(reservedPeak > 1024 * 1024)) failures.push(`the burst's transformations reserved ${reservedPeak} bytes`);
  if (reservedPeak > m.memory_budget_bytes) failures.push(`reserved ${reservedPeak} above the budget ${m.memory_budget_bytes}`);
  out.admission = { ok: failures.length === 0, failures, reservedPeakMiB: Math.round(reservedPeak / 1048576), budgetMiB: Math.round(m.memory_budget_bytes / 1048576), memoryWaits: m.memory_waits, memoryRejected: m.memory_rejected };
}
}
// 5. Budget exhaustion and recovery (opt-in).
if (args.exhaustion) {
  const upstream = args.upstream;
  if (!upstream) throw new Error("--exhaustion needs --upstream URL (the image upstream the fixture was built for)");
  const settle = async () => {
    let m;
    for (let i = 0; i < 300; i++) {
      m = (await metrics()).images;
      if (!m.memory_reserved_bytes && !m.source_held_bytes && !m.in_flight && !m.queued) return { ok: true, m };
      await new Promise((r) => setTimeout(r, 100));
    }
    return { ok: false, m };
  };
  const tally = (xs) => xs.reduce((t, x) => ((t[x] = (t[x] ?? 0) + 1), t), {});
  const remote = (n) => `/_next/image?url=${encodeURIComponent(`${upstream}/img/large.jpg?exhaust=${n}`)}&w=1080&q=75`;
  const m0 = (await metrics()).images;
  const sourceBurst = await Promise.all(Array.from({ length: Number(args["source-burst"] ?? 24) }, (_, i) => get(args.server, remote(`${Date.now()}-${i}`), { unchanged: true })));
  const afterSource = await settle();
  // The fixture's allowed widths (next.config imageSizes and deviceSizes).
  const workBurst = await Promise.all([32, 48, 64, 96, 128, 256, 384, 640, 750, 828, 1080, 1200, 1920, 2048, 3840].map((w) => get(args.server, img(w, 75), { unchanged: true })));
  const afterWork = await settle();
  const m1 = afterWork.m;
  const recovery = await Promise.all([img(640, 75, "photo.jpg"), remote(`recover-${Date.now()}`)].map((p) => get(args.server, p)));
  const allowed = (x) => x === 200 || x === 503 || x === "200-unchanged";
  const failures = [];
  for (const [name, xs] of [["source burst", sourceBurst], ["work burst", workBurst]]) {
    const bad = xs.filter((x) => !allowed(x));
    if (bad.length) failures.push(`${name}: ${JSON.stringify(tally(bad))}`);
  }
  if (!afterSource.ok) failures.push(`after the source burst, still held: ${JSON.stringify({ reserved: afterSource.m.memory_reserved_bytes, source: afterSource.m.source_held_bytes, in_flight: afterSource.m.in_flight })}`);
  if (!afterWork.ok) failures.push(`after the work burst, still held: ${JSON.stringify({ reserved: m1.memory_reserved_bytes, source: m1.source_held_bytes, in_flight: m1.in_flight })}`);
  if (recovery.some((x) => x !== 200)) failures.push(`recovery: ${JSON.stringify(recovery)}`);
  out.exhaustion = {
    ok: failures.length === 0,
    failures,
    sourceBurst: tally(sourceBurst),
    workBurst: tally(workBurst),
    recovery,
    sourceRejected: (m1.source_rejected ?? 0) - (m0.source_rejected ?? 0),
    memoryRejected: (m1.memory_rejected ?? 0) - (m0.memory_rejected ?? 0),
    budgets: { sourceMiB: Math.round((m1.source_budget_bytes ?? 0) / 1048576), memoryMiB: Math.round((m1.memory_budget_bytes ?? 0) / 1048576) },
  };
}
out.invalid200 = invalid;
console.log(JSON.stringify(out, null, 1));
if (args.out) writeFileSync(args.out, JSON.stringify(out, null, 2));
if ((out.admission && !out.admission.ok) || invalid.length || (out.exhaustion && !out.exhaustion.ok)) process.exit(1);
