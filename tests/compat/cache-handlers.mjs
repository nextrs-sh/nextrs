// Custom cache handlers (fixtures/next-cache-handlers): next.config
// `cacheHandlers` (default and remote, for "use cache") and the legacy
// `cacheHandler` (the incremental cache), CommonJS modules as Next's
// documentation writes them. Each handler records its calls; a scenario
// clears the log, makes its requests and compares the calls (method,
// handler, hits, tags) and what the pages showed with next start's, and
// asserts the outcome. Both servers must have started fresh (handler
// state is in memory) and NextRS with one isolate (handler state is per
// isolate, as it is per process in next start).
//
//   node tests/compat/cache-handlers.mjs --baseline URL --candidate URL --upstream URL \
//        [--variant default|no-memory|legacy-only] [--json FILE] [--only a,b]
import { writeFileSync } from "node:fs";
import { createHash, randomBytes } from "node:crypto";

const args = Object.fromEntries(
  process.argv.slice(2).reduce((pairs, arg, i, all) => {
    if (arg.startsWith("--")) pairs.push([arg.slice(2), all[i + 1]]);
    return pairs;
  }, []),
);
const { baseline, candidate, upstream } = args;
const variant = args.variant ?? "default";
const only = args.only ? new Set(args.only.split(",")) : null;
const run = `${Date.now().toString(36)}${randomBytes(2).toString("hex")}`;

const hits = async (key) => (await (await fetch(`${upstream}/hits?key=${encodeURIComponent(key)}`)).json()).hits;
async function page(base, path) {
  const r = await fetch(`${base}${path}`);
  const body = await r.text();
  const at = [...body.matchAll(/(?:hit=\d+ )?at=(\d+)/g)].at(-1)?.[1] ?? null;
  return { status: r.status, cache: r.headers.get("x-nextjs-cache"), at };
}
async function log(base, unique) {
  const entries = await (await fetch(`${base}/api/log?clear=1`)).json();
  // Calls made for the log route itself are not part of a scenario.
  return entries.map((e) => JSON.parse(JSON.stringify(e).replaceAll(unique, "K")));
}
const revalidate = (base, body) =>
  fetch(`${base}/api/revalidate`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) }).then((r) => r.status);
const generations = (values) => {
  const seen = [];
  return values.map((v) => (seen.includes(v) ? seen.indexOf(v) : seen.push(v) - 1));
};

const scenarios = {};
const add = (name, fn, expect) => (scenarios[name] = { fn, expect });

// An interception route (app/gallery/@modal/(.)pic/[id]) in a build with
// custom cache handlers: a document request gets the page, a soft
// navigation from /gallery (an RSC request with Next-URL) the prerendered
// intercepting route; both are cached under their own keys, before and
// after revalidatePath of the page (every variant).
// Next's `_rsc` cache-busting value for an RSC request carrying only
// Next-URL (computeCacheBustingSearchParam).
const rscHash = (nextUrl) => createHash("sha256").update(`0,0,0,${nextUrl}`).digest().subarray(0, 12).toString("base64url");
async function view(base, soft) {
  const r = soft
    ? await fetch(`${base}/gallery/pic/1?_rsc=${rscHash("/gallery")}`, { headers: { rsc: "1", "next-url": "/gallery" }, redirect: "manual" })
    : await fetch(`${base}/gallery/pic/1`, { redirect: "manual" });
  const body = await r.text();
  const shown = ["pic-page", "pic-modal"].filter((id) => body.includes(`id="${id}"`) || body.includes(`"id":"${id}"`));
  return { status: r.status, cache: r.headers.get("x-nextjs-cache"), shown: shown.join() };
}
add(
  "interception-route",
  async (base) => {
    await log(base, "-");
    const before = [await view(base, false), await view(base, true), await view(base, false), await view(base, true)];
    const status = await revalidate(base, { path: "/gallery/pic/1" });
    const after = [await view(base, false), await view(base, true), await view(base, false), await view(base, true)];
    return { before, status, after, calls: await log(base, "-") };
  },
  (o) =>
    o.status === 200 &&
    [...o.before, ...o.after].every((v, i) => v.status === 200 && v.shown === (i % 2 ? "pic-modal" : "pic-page")),
);

if (variant === "default") {
  add(
    "default-handler",
    async (base, side) => {
      const key = `d${run}${side}`;
      await log(base, key);
      const views = [await page(base, `/cached?key=${key}`), await page(base, `/cached?key=${key}`), await page(base, `/cached?key=${key}`)];
      return { statuses: views.map((v) => v.status), generations: generations(views.map((v) => v.at)), executions: await hits(`ch-default-${key}`), calls: await log(base, key) };
    },
    (o) => o.executions === 1 && o.generations.join() === "0,0,0" && o.calls.some((c) => c.handler === "default" && c.method === "set"),
  );
  add(
    "remote-handler",
    async (base, side) => {
      const key = `r${run}${side}`;
      await log(base, key);
      const views = [await page(base, `/remote?key=${key}`), await page(base, `/remote?key=${key}`)];
      return { generations: generations(views.map((v) => v.at)), executions: await hits(`ch-remote-${key}`), calls: await log(base, key) };
    },
    (o) => o.executions === 1 && o.calls.some((c) => c.handler === "remote" && c.method === "set") && !o.calls.some((c) => c.handler === "default" && c.method === "set"),
  );
  add(
    "revalidate-tag",
    async (base, side) => {
      const key = `t${run}${side}`;
      await page(base, `/cached?key=${key}`);
      await log(base, key);
      const status = await revalidate(base, { tag: `default-${key}` });
      const after = await page(base, `/cached?key=${key}`);
      return { status, executions: await hits(`ch-default-${key}`), calls: await log(base, key), afterStatus: after.status };
    },
    (o) =>
      o.executions === 2 &&
      o.calls.some((c) => c.handler === "default" && c.method === "updateTags" && c.tags.includes("default-K")) &&
      o.calls.some((c) => c.handler === "incremental" && c.method === "revalidateTag"),
  );
  add(
    "legacy-handler-static-page",
    async (base) => {
      await log(base, "-");
      const before = [await page(base, "/plain"), await page(base, "/plain")];
      const status = await revalidate(base, { path: "/plain" });
      const after = [await page(base, "/plain"), await page(base, "/plain")];
      return { caches: [...before, ...after].map((v) => v.cache), status, calls: await log(base, "-") };
    },
    (o) => o.caches.join() === "MISS,HIT,MISS,HIT",
  );
  add(
    "legacy-handler-isr-page",
    async (base) => {
      await log(base, "-");
      const views = [await page(base, "/static-page"), await page(base, "/static-page")];
      return { caches: views.map((v) => v.cache), same: views[0].at === views[1].at, calls: await log(base, "-") };
    },
    (o) => o.same,
  );
}

if (variant === "no-memory") {
  // cacheMaxMemorySize: 0 without custom handlers: Next's built-in
  // "use cache" handler stores nothing, so every call executes.
  add(
    "use-cache-off",
    async (base, side) => {
      const key = `n${run}${side}`;
      const views = [await page(base, `/cached?key=${key}`), await page(base, `/cached?key=${key}`), await page(base, `/cached?key=${key}`)];
      return { statuses: views.map((v) => v.status), executions: await hits(`ch-default-${key}`) };
    },
    (o) => o.executions === 3,
  );
}

if (variant === "legacy-only") {
  // A legacy cacheHandler alone: "use cache" keeps the built-in handler
  // (in NextRS the shared store), and a revalidateTag Next sends to the
  // legacy handler must still invalidate it.
  add(
    "revalidate-tag-reaches-use-cache",
    async (base, side) => {
      const key = `l${run}${side}`;
      const first = await page(base, `/cached?key=${key}`);
      const cached = await page(base, `/cached?key=${key}`);
      await log(base, key);
      const status = await revalidate(base, { tag: `default-${key}` });
      // revalidateTag(tag, "max"): the next read is served stale while the
      // entry regenerates; a later one sees the new entry.
      const after = await page(base, `/cached?key=${key}`);
      // Poll for the regenerated entry (up to 10 s).
      let later = await page(base, `/cached?key=${key}`);
      for (const deadline = Date.now() + 10_000; later.at === cached.at && Date.now() < deadline; ) {
        await new Promise((resolve) => setTimeout(resolve, 100));
        later = await page(base, `/cached?key=${key}`);
      }
      return {
        status,
        cachedBefore: first.at === cached.at,
        staleAfter: after.at === cached.at,
        freshLater: later.at !== cached.at,
        executions: await hits(`ch-default-${key}`),
        calls: (await log(base, key)).filter((c) => c.handler === "incremental" && c.method === "revalidateTag"),
      };
    },
    (o) => o.cachedBefore && o.freshLater && o.executions === 2 && o.calls.length === 1,
  );
}

const results = [];
let failures = 0;
for (const [name, s] of Object.entries(scenarios)) {
  if (only && !only.has(name)) continue;
  let verdict;
  let detail;
  try {
    const a = await s.fn(baseline, "b");
    const b = await s.fn(candidate, "c");
    const same = JSON.stringify(a) === JSON.stringify(b);
    verdict = !s.expect(a) ? "ORACLE-FAIL" : !s.expect(b) ? "FAIL" : same ? "MATCH" : "DIFF";
    detail = { baseline: a, candidate: b };
  } catch (error) {
    verdict = "ERROR";
    detail = String(error?.stack ?? error);
  }
  if (verdict !== "MATCH") failures++;
  results.push({ name, verdict, detail });
  console.log(`${verdict.padEnd(11)} ${name}`);
  if (verdict !== "MATCH") console.log(`    ${JSON.stringify(detail).slice(0, 1500)}`);
}
console.log(`cache-handlers-${variant}: ${results.filter((r) => r.verdict === "MATCH").length}/${results.length} MATCH`);
if (args.json) writeFileSync(args.json, JSON.stringify({ results }, null, 2));
process.exit(failures ? 1 : 0);
