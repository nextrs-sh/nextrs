// next/og (ImageResponse): NextRS against `next start` on fixtures/next-og.
//
// The reference (--baseline) is `next start` with `sharp` made unresolvable
// (tests/compat/og-no-sharp.mjs): @vercel/og then encodes PNGs with its
// WebAssembly renderer (resvg), as it does under NextRS, which does not load
// native addons. --sharp, when given, is `next start` on the same build with
// sharp: the same status, type, headers and image size are expected from it,
// not the same bytes (sharp encodes the PNG itself).
//
// Checked for every image: status, Content-Type, the response headers
// (transport headers aside), a PNG that parses (signature, every chunk's
// CRC, IHDR first, IEND last, IDAT inflating to exactly the rows IHDR
// describes) and the image size IHDR gives, against the size the route or
// the page's metadata declares. The PNG bytes must equal the reference's:
// the renderer is WebAssembly, deterministic for the same input, and both
// servers run the same build (the suite also checks that a route renders
// the same bytes twice on each server, and that sharp's bytes differ when
// sharp is installed, so the reference is known to run without it).
//
// Covered: route handler images (custom headers, status option, a font
// from node_modules, a data: URL image), dynamic icon and apple-icon,
// dynamic opengraph-image and twitter-image resolved from the page's
// metadata (also several images from generateImageMetadata), a prerendered
// opengraph-image, rendering failures (an error caught by the route, a
// metadata image function that throws, and one thrown while the body
// streams: next start then closes the connection without a response, NextRS
// answers 502 render-failed, an intended difference), concurrent renders,
// and with --metrics an isolate replacement (a request spinning past
// --js-stall-timeout, so --spin-ms must exceed it) followed by renders and
// a burst. The renders of concurrent requests in one isolate run one after
// another without yielding: NextRS's --js-stall-timeout must cover a whole
// burst (compat-suite.sh keeps the default, 10 s).
//
// The default read policy: /api/og-project-font reads a font from the
// project's own files (Next's documented pattern). next start renders it;
// NextRS must refuse the read (EACCES, outside its read roots) unless
// granted, and the suite asserts that refusal.
//
//   node tests/compat/og.mjs --baseline URL --candidate URL [--sharp URL]
//     [--metrics URL/metrics.json] [--spin-ms 15000] [--concurrency 16]
//     [--project DIR] [--json out]
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import http from "node:http";
import zlib from "node:zlib";
import { parseArgs, sleep } from "./routing-lib.mjs";

const args = parseArgs();
const baseline = args.baseline;
const candidate = args.candidate;
const withSharp = args.sharp ?? null;
const metrics = args.metrics ?? null;
const spinMs = Number(args["spin-ms"] ?? 15000);
const concurrency = Number(args.concurrency ?? 16);
const project = resolve(args.project ?? "fixtures/next-og");
if (!baseline || !candidate) {
  console.error("usage: og.mjs --baseline URL --candidate URL [--sharp URL] [--metrics URL] [--json out]");
  process.exit(2);
}

// --- HTTP ---------------------------------------------------------------

function request(base, path, { timeout = 60_000 } = {}) {
  return new Promise((done) => {
    const u = new URL(path, base);
    const started = performance.now();
    const req = http.get(
      { host: u.hostname, port: u.port, path: u.pathname + u.search, agent: false, headers: { accept: "*/*" } },
      (res) => {
        const chunks = [];
        let aborted = false;
        res.on("data", (c) => chunks.push(c));
        res.on("aborted", () => (aborted = true));
        res.on("error", () => (aborted = true));
        res.on("close", () =>
          done({
            status: res.statusCode,
            statusText: res.statusMessage,
            headers: res.headers,
            body: Buffer.concat(chunks),
            complete: res.complete && !aborted,
            ms: Math.round(performance.now() - started),
          }),
        );
      },
    );
    req.setTimeout(timeout, () => req.destroy(new Error("timeout")));
    req.on("error", (e) => done({ error: String(e.code ?? e.message), ms: Math.round(performance.now() - started) }));
  });
}

// Headers that differ for reasons unrelated to next/og: transport, the
// clock and validators, and `Accept-Encoding` in `Vary` (compression, as
// tests/compat/compare.mjs and routing-lib.mjs normalize it: next start's
// compression middleware adds it to some responses, NextRS to every
// compressible one).
const TRANSPORT = new Set(["date", "connection", "keep-alive", "transfer-encoding", "content-length", "etag", "last-modified"]);
const headerSet = (headers) =>
  Object.fromEntries(
    Object.entries(headers ?? {})
      .filter(([k]) => !TRANSPORT.has(k))
      .map(([k, v]) => [k, k === "vary" ? String(v).split(/,\s*/).filter((t) => t.toLowerCase() !== "accept-encoding").join(", ") : v])
      .filter(([, v]) => v !== "")
      .sort(([a], [b]) => a.localeCompare(b)),
  );

// --- PNG ----------------------------------------------------------------

const CRC = new Int32Array(256).map((_, n) => {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c;
});
function crc32(buf) {
  let c = -1;
  for (let i = 0; i < buf.length; i++) c = CRC[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  return (c ^ -1) >>> 0;
}

const CHANNELS = { 0: 1, 2: 3, 3: 1, 4: 2, 6: 4 };
// Parses and checks a PNG; returns its size and format, or { error }.
export function inspectPng(body) {
  if (body.length < 8 || body.subarray(0, 8).toString("hex") !== "89504e470d0a1a0a") return { error: "no PNG signature" };
  let offset = 8;
  const types = [];
  const idat = [];
  let ihdr = null;
  while (offset < body.length) {
    if (offset + 12 > body.length) return { error: `truncated chunk at ${offset}` };
    const length = body.readUInt32BE(offset);
    const type = body.subarray(offset + 4, offset + 8).toString("latin1");
    if (offset + 12 + length > body.length) return { error: `truncated ${type} chunk` };
    const data = body.subarray(offset + 8, offset + 8 + length);
    const crc = body.readUInt32BE(offset + 8 + length);
    if (crc32(body.subarray(offset + 4, offset + 8 + length)) !== crc) return { error: `bad CRC in ${type}` };
    types.push(type);
    if (type === "IHDR") {
      ihdr = { width: data.readUInt32BE(0), height: data.readUInt32BE(4), bitDepth: data[8], colorType: data[9], interlace: data[12] };
    }
    if (type === "IDAT") idat.push(data);
    offset += 12 + length;
    if (type === "IEND") break;
  }
  if (types[0] !== "IHDR" || !ihdr) return { error: "IHDR is not the first chunk" };
  if (types.at(-1) !== "IEND" || offset !== body.length) return { error: "no IEND at the end" };
  if (!idat.length) return { error: "no IDAT" };
  const channels = CHANNELS[ihdr.colorType];
  if (!channels) return { error: `colour type ${ihdr.colorType}` };
  let pixels;
  try {
    pixels = zlib.inflateSync(Buffer.concat(idat));
  } catch (e) {
    return { error: `IDAT does not inflate: ${e.message}` };
  }
  if (ihdr.interlace === 0) {
    const stride = 1 + Math.ceil((ihdr.width * channels * ihdr.bitDepth) / 8);
    if (pixels.length !== stride * ihdr.height) return { error: `IDAT has ${pixels.length} bytes, IHDR implies ${stride * ihdr.height}` };
    for (let row = 0; row < ihdr.height; row++) {
      if (pixels[row * stride] > 4) return { error: `row ${row} has filter ${pixels[row * stride]}` };
    }
  }
  return { ...ihdr, chunks: [...new Set(types)].join(",") };
}

const sha = (body) => createHash("sha256").update(body).digest("hex");

// What the suite compares of one response.
function describe(r) {
  if (r.error) return { error: r.error };
  const type = r.headers["content-type"] ?? null;
  const out = { status: r.status, type, complete: r.complete, headers: headerSet(r.headers) };
  if (String(type).startsWith("image/png") || r.body.subarray(0, 4).toString("latin1") === "\x89PNG") {
    out.png = inspectPng(r.body);
    out.sha256 = sha(r.body);
    out.bytes = r.body.length;
  } else {
    out.body = r.body.toString("utf8").slice(0, 400);
  }
  return out;
}

// --- Metadata -----------------------------------------------------------

const decode = (s) => s.replace(/&amp;/g, "&").replace(/&quot;/g, '"').replace(/&#x27;/g, "'").replace(/&lt;/g, "<").replace(/&gt;/g, ">");
function attrs(tag) {
  return Object.fromEntries([...tag.matchAll(/([a-zA-Z:-]+)="([^"]*)"/g)].map((m) => [m[1].toLowerCase(), decode(m[2])]));
}
// The image entries of a page's metadata: og:image (with its width,
// height, type and alt), twitter:image, icon and apple-touch-icon links.
export function metadataImages(html) {
  const metas = [...html.matchAll(/<meta\s[^>]*>/g)].map((m) => attrs(m[0]));
  const out = [];
  for (const kind of ["og:image", "twitter:image"]) {
    let current = null;
    for (const m of metas) {
      const key = m.property ?? m.name;
      if (key === kind) {
        current = { kind, url: m.content };
        out.push(current);
      } else if (current && key?.startsWith(`${kind}:`)) {
        current[key.slice(kind.length + 1)] = m.content;
      }
    }
  }
  for (const link of [...html.matchAll(/<link\s[^>]*>/g)].map((m) => attrs(m[0]))) {
    if (link.rel === "icon" || link.rel === "apple-touch-icon") out.push({ kind: link.rel, url: link.href, sizes: link.sizes, type: link.type });
  }
  return out;
}
const declaredSize = (m) => {
  if (m.width && m.height) return { width: Number(m.width), height: Number(m.height) };
  const s = m.sizes?.match(/^(\d+)x(\d+)$/);
  return s ? { width: Number(s[1]), height: Number(s[2]) } : null;
};
const pathOf = (url) => {
  const u = new URL(url, "http://x");
  return u.pathname + u.search;
};

// --- Results ------------------------------------------------------------

const results = [];
let failures = 0;
function record(name, verdict, detail) {
  results.push({ name, verdict, detail });
  if (verdict !== "PASS" && verdict !== "MATCH" && verdict !== "INFO") failures++;
  console.log(`${verdict.padEnd(11)} ${name}`);
  if (verdict !== "PASS" && verdict !== "MATCH") console.log(`    ${JSON.stringify(detail).slice(0, 1500)}`);
}
const json = (v) => JSON.stringify(v);

// A PNG of the expected size with the expected status and type, or why not.
function imageProblem(o, size, status = 200) {
  if (o.error) return `request failed: ${o.error}`;
  if (o.status !== status) return `status ${o.status}`;
  if (!String(o.type).startsWith("image/png")) return `content-type ${o.type}`;
  if (!o.complete) return "body incomplete";
  if (!o.png || o.png.error) return `invalid PNG: ${o.png?.error ?? "none"}`;
  if (size && (o.png.width !== size.width || o.png.height !== size.height)) return `size ${o.png.width}x${o.png.height}, expected ${size.width}x${size.height}`;
  return null;
}

// Compares one image path on every server. bytes: "reference" (NextRS's
// bytes equal next start without sharp's; sharp's may differ) or "all"
// (prerendered by next build: every server serves the same file).
async function compareImage(name, path, size, { status = 200, bytes = "reference" } = {}) {
  const [a, b, s] = await Promise.all([
    request(baseline, path).then(describe),
    request(candidate, path).then(describe),
    withSharp ? request(withSharp, path).then(describe) : null,
  ]);
  const wrongA = imageProblem(a, size, status);
  const wrongB = imageProblem(b, size, status);
  const wrongS = s && imageProblem(s, size, status);
  const diffs = [];
  if (!wrongA && !wrongB) {
    if (json(a.headers) !== json(b.headers)) diffs.push({ headers: { baseline: a.headers, candidate: b.headers } });
    if (a.sha256 !== b.sha256) diffs.push({ bytes: { baseline: [a.bytes, a.sha256], candidate: [b.bytes, b.sha256] } });
  }
  if (s && !wrongS && !wrongA) {
    if (json(s.headers) !== json(a.headers)) diffs.push({ sharpHeaders: { baseline: a.headers, sharp: s.headers } });
    if (bytes === "all" && s.sha256 !== a.sha256) diffs.push({ sharpBytes: [s.sha256, a.sha256] });
  }
  const verdict = wrongA || wrongS ? "ORACLE-FAIL" : wrongB ? "FAIL" : diffs.length ? "DIFF" : "MATCH";
  record(name, verdict, { path, wrongA, wrongB, wrongS, diffs, baseline: a, candidate: b, sharp: s });
  return { a, b, s };
}

// The same response (not an image) on every server: status, type, headers
// and body, with expect() as the oracle.
async function compareResponse(name, path, expect) {
  const shape = (r) => (r.error ? { error: r.error } : { status: r.status, type: r.headers["content-type"] ?? null, headers: headerSet(r.headers), complete: r.complete, png: r.body.length ? inspectPng(r.body).error ?? "valid" : "empty", body: r.body.toString("utf8").slice(0, 400) });
  const [a, b, s] = await Promise.all([
    request(baseline, path).then(shape),
    request(candidate, path).then(shape),
    withSharp ? request(withSharp, path).then(shape) : null,
  ]);
  const wrongA = expect(a);
  const wrongB = expect(b);
  const wrongS = s && expect(s);
  const same = json(a) === json(b) && (!s || json(s) === json(a));
  record(name, wrongA || wrongS ? "ORACLE-FAIL" : wrongB ? "FAIL" : same ? "MATCH" : "DIFF", { path, wrongA, wrongB, wrongS, baseline: a, candidate: b, sharp: s });
}

// Fires `paths` at once at one server.
async function burst(base, paths) {
  const t = performance.now();
  const out = await Promise.all(paths.map((p) => request(base, p).then(describe)));
  return { ms: Math.round(performance.now() - t), out };
}

// NextRS's isolate generations (one per executor), from /metrics.json.
async function executors() {
  const r = await fetch(metrics).then((res) => res.json());
  return r.executors ?? [];
}
const generations = async () => (await executors()).map((e) => e.generation);
const stalls = async () => (await executors()).map((e) => Object.fromEntries(e.failures ?? []).cpu_stall ?? 0);

async function main() {
  // Positive control for the reference: when sharp loads here, the --sharp
  // server uses it and its bytes must differ from the reference's.
  let sharpInstalled = false;
  try {
    createRequire(join(project, "package.json"))("sharp");
    sharpInstalled = true;
  } catch {}

  // Route handlers.
  await compareImage("route handler 600x300", "/api/og", { width: 600, height: 300 });
  const title = await compareImage("route handler 1200x630 (params, gradient, data: image)", "/api/og/Hello%20World", { width: 1200, height: 630 });
  {
    const h = (o) => o && !o.error && { cacheControl: o.headers["cache-control"], xOg: o.headers["x-og"] };
    const want = { cacheControl: "public, max-age=60", xOg: "dynamic" };
    const [a, b, s] = [h(title.a), h(title.b), h(title.s)];
    const ok = (o) => json(o) === json(want);
    record("custom headers (ImageResponse options.headers)", !ok(a) || (s && !ok(s)) ? "ORACLE-FAIL" : ok(b) ? "PASS" : "FAIL", { baseline: a, candidate: b, sharp: s });
  }
  const status = await compareImage("status option 201 and Content-Disposition", "/api/og-status", { width: 400, height: 200 }, { status: 201 });
  {
    const pick = (o) => o && !o.error && { disposition: o.headers["content-disposition"] };
    const [a, b] = [pick(status.a), pick(status.b)];
    record("Content-Disposition kept", a?.disposition === 'inline; filename="card.png"' ? (json(a) === json(b) ? "PASS" : "FAIL") : "ORACLE-FAIL", { baseline: a, candidate: b });
  }
  await compareImage("font from node_modules", "/api/og-font", { width: 600, height: 300 });

  // Metadata image routes, resolved from each page's metadata.
  const pages = { "/og/hello-world": 4, "/og": 3, "/gallery": 4, "/broken": 3 };
  const resolved = {};
  for (const [page, minimum] of Object.entries(pages)) {
    const [pa, pb, ps] = await Promise.all([request(baseline, page), request(candidate, page), withSharp ? request(withSharp, page) : null]);
    const ma = pa.error ? null : metadataImages(pa.body.toString());
    const mb = pb.error ? null : metadataImages(pb.body.toString());
    const ms = ps && !ps.error ? metadataImages(ps.body.toString()) : null;
    resolved[page] = ma;
    const wrong = (r, m) => (r.error || r.status !== 200 ? `status ${r.status ?? r.error}` : m.length < minimum ? `${m.length} image entries` : null);
    record(
      `metadata image URLs of ${page}`,
      wrong(pa, ma) || (ps && wrong(ps, ms)) ? "ORACLE-FAIL" : wrong(pb, mb) ? "FAIL" : json(ma) === json(mb) && (!ms || json(ms) === json(ma)) ? "MATCH" : "DIFF",
      { baseline: ma, candidate: mb, sharp: ms },
    );
  }
  const seen = new Set();
  for (const [page, images] of Object.entries(resolved)) {
    for (const m of images ?? []) {
      const path = pathOf(m.url);
      if (seen.has(path)) continue; // the root icons appear on every page
      seen.add(path);
      if (page === "/broken" && m.kind === "og:image") {
        await compareResponse(`metadata image function throws (${path})`, path, (o) => (o.error ? o.error : o.status !== 500 ? `status ${o.status}` : null));
        continue;
      }
      // /og/opengraph-image has no dynamic API: next build prerenders it.
      const prerendered = page === "/og" && m.kind === "og:image";
      const size = declaredSize(m);
      if (!size) {
        record(`${m.kind} ${path} declares its size`, "ORACLE-FAIL", m);
        continue;
      }
      await compareImage(`${m.kind}${prerendered ? " (prerendered)" : ""} ${path}`, path, size, { bytes: prerendered ? "all" : "reference" });
    }
  }
  for (const kind of ["og:image", "twitter:image", "icon", "apple-touch-icon"]) {
    record(`metadata covers ${kind}`, Object.values(resolved).flat().some((m) => m?.kind === kind) ? "PASS" : "ORACLE-FAIL", null);
  }

  // Rendering failures.
  await compareResponse("satori error caught by the route", "/api/og-error", (o) => {
    if (o.error) return o.error;
    if (o.status !== 500 || !String(o.type).startsWith("application/json")) return `status ${o.status} ${o.type}`;
    const body = JSON.parse(o.body);
    return body.rendered === false && /display/.test(body.message) ? null : o.body;
  });
  // ImageResponse renders while its body streams, and here fails before the
  // first byte. next start then closes the connection without a response;
  // NextRS answers 502 with its fixed error text (x-nextrs-error:
  // render-failed), as for any response that fails before its status line.
  // Neither delivers an image. An intended difference, checked as such.
  {
    const path = "/api/og-error-stream";
    const [a, b, s] = await Promise.all([request(baseline, path), request(candidate, path), withSharp ? request(withSharp, path) : null]);
    const dropped = (r) => (r.error ? null : `status ${r.status} (expected no response)`);
    const shape = (r) => (r.error ? { error: r.error } : { status: r.status, headers: headerSet(r.headers), body: r.body.toString("utf8").slice(0, 200) });
    const wrongA = dropped(a);
    const wrongS = s && dropped(s);
    const ok = !b.error && b.status === 502 && b.headers["x-nextrs-error"] === "render-failed" && inspectPng(b.body).error;
    record(
      "satori error while the body streams (next start: no response; NextRS: 502 render-failed)",
      wrongA || wrongS ? "ORACLE-FAIL" : ok ? "PASS" : "FAIL",
      { wrongA, wrongS, baseline: shape(a), candidate: shape(b), sharp: s && shape(s) },
    );
  }

  // The default read policy: a font from the project's own files.
  {
    const path = "/api/og-project-font";
    const [a, b, s] = await Promise.all([request(baseline, path), request(candidate, path), withSharp ? request(withSharp, path) : null]);
    const da = describe(a);
    const ds = s && describe(s);
    const wrongA = imageProblem(da, { width: 600, height: 300 });
    const wrongS = ds && imageProblem(ds, { width: 600, height: 300 });
    let body = null;
    try {
      body = JSON.parse(b.body.toString());
    } catch {}
    const refused = b.status === 500 && body?.rendered === false && body.code === "EACCES";
    record(
      "project font refused by NextRS's default read policy (next start renders it)",
      wrongA || wrongS ? "ORACLE-FAIL" : refused ? "PASS" : "FAIL",
      { wrongA, wrongS, candidate: { status: b.status, body: body ?? b.body?.toString().slice(0, 300) } },
    );
  }

  // Determinism on each server: the same route twice, the same bytes.
  {
    const path = "/api/og/Determinism";
    const twice = async (base) => [describe(await request(base, path)).sha256, describe(await request(base, path)).sha256];
    const [a, b] = [await twice(baseline), await twice(candidate)];
    const ok = (p) => p[0] && p[0] === p[1];
    record("the same render twice gives the same bytes", !ok(a) ? "ORACLE-FAIL" : ok(b) && a[0] === b[0] ? "PASS" : "FAIL", { baseline: a, candidate: b });
  }
  // The reference really runs without sharp.
  if (withSharp) {
    const differs = title.s && title.a && !title.s.error && title.s.sha256 !== title.a.sha256;
    if (sharpInstalled) record("sharp in effect on --sharp only (its PNG bytes differ)", differs ? "PASS" : "ORACLE-FAIL", { sharp: title.s?.sha256, baseline: title.a?.sha256 });
    else record("sharp is not installed: --sharp renders with resvg too", "INFO", { differs });
  }

  // Concurrent renders: distinct titles at once on each server, each image
  // valid, equal to the reference's and distinct from the others.
  const burstPaths = (tag) => Array.from({ length: concurrency }, (_, i) => `/api/og/${tag}%20${i}`);
  async function checkBurst(name, tag) {
    const paths = burstPaths(tag);
    const [a, b] = [await burst(baseline, paths), await burst(candidate, paths)];
    const size = { width: 1200, height: 630 };
    const wrongA = a.out.map((o) => imageProblem(o, size)).filter(Boolean);
    const wrongB = b.out.map((o) => imageProblem(o, size)).filter(Boolean);
    const unequal = paths.filter((_, i) => a.out[i].sha256 !== b.out[i].sha256);
    const distinct = new Set(b.out.map((o) => o.sha256)).size;
    record(
      name,
      wrongA.length || new Set(a.out.map((o) => o.sha256)).size !== concurrency ? "ORACLE-FAIL" : wrongB.length || unequal.length || distinct !== concurrency ? "FAIL" : "PASS",
      { n: concurrency, baselineMs: a.ms, candidateMs: b.ms, wrongA, wrongB, unequal, distinct },
    );
  }
  await checkBurst(`${concurrency} concurrent renders`, "Burst");

  // Isolate replacement (NextRS only): a request spinning past
  // --js-stall-timeout terminates its isolate; the replacement must load
  // @vercel/og and its WebAssembly again and render the same images.
  if (metrics) {
    const before = await generations();
    const stallsBefore = await stalls();
    const spun = await request(candidate, `/api/spin?ms=${spinMs}`, { timeout: spinMs * 6 });
    let after = before;
    const sum = (g) => g.reduce((x, y) => x + y, 0);
    for (let i = 0; i < 240 && sum(after) <= sum(before); i++) {
      await sleep(250);
      after = await generations().catch(() => before);
    }
    // Once the new generation is up, it must answer.
    for (let i = 0; i < 120 && (await request(candidate, "/api/health")).status !== 200; i++) await sleep(250);
    const stallsAfter = await stalls();
    const replaced = sum(after) === sum(before) + 1 && sum(stallsAfter) === sum(stallsBefore) + 1;
    record("isolate replaced after a CPU stall", replaced ? "PASS" : "FAIL", { before, after, stallsBefore, stallsAfter, spun: spun.error ?? spun.status });
    if (replaced) {
      // A burst over every isolate, the new one included, then each kind
      // of route again.
      await checkBurst(`${concurrency} concurrent renders after the replacement`, "Replaced");
      await compareImage("route handler after the replacement", "/api/og/After%20replacement", { width: 1200, height: 630 });
      await compareImage("icon after the replacement", pathOf(resolved["/og/hello-world"]?.find((m) => m.kind === "icon")?.url ?? "/icon"), { width: 32, height: 32 });
      await compareImage("font from node_modules after the replacement", "/api/og-font", { width: 600, height: 300 });
      const final = await generations();
      record("no further replacement", sum(final) === sum(after) ? "PASS" : "FAIL", { after, final });
    }
  }

  const count = (v) => results.filter((r) => r.verdict === v).length;
  const summary = { title: "og", total: results.length, match: count("MATCH"), pass: count("PASS"), diff: count("DIFF"), fail: count("FAIL"), oracleFail: count("ORACLE-FAIL"), error: count("ERROR"), sharpInstalled };
  console.log(`og: ${summary.match} MATCH, ${summary.pass} PASS, ${summary.diff} DIFF, ${summary.fail} FAIL, ${summary.oracleFail} ORACLE-FAIL, ${summary.error} ERROR`);
  if (args.json) writeFileSync(args.json, JSON.stringify({ summary, results }, null, 2));
  process.exit(failures ? 1 : 0);
}

main().catch((e) => {
  record("suite", "ERROR", String(e?.stack ?? e));
  if (args.json) writeFileSync(args.json, JSON.stringify({ results }, null, 2));
  process.exit(1);
});
