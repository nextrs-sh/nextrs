// Cache Components ("use cache", cacheLife, cacheTag) compared between
// `next start` and NextRS, on fixtures/next-cache-components.
//
//   node tests/compat/cache-components.mjs --baseline URL --candidate URL \
//        --upstream URL --project DIR [--isolates N] [--phase run|prepare|verify]
//        [--prepared FILE] [--json FILE] [--only a,b]
//
// The cached functions (app/data.ts) make one upstream request per
// execution, keyed by their argument; every scenario uses arguments unique
// to the server and run, so upstream hit counts are each server's own
// executions. `at` (Date.now() inside the cached function) identifies one
// cached result; it is only compared within a server.
//
// --phase prepare/verify: an entry created before a restart, read after it
// (reported: next start's default handler keeps entries in memory only).
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { randomBytes } from "node:crypto";

const args = Object.fromEntries(
  process.argv.slice(2).reduce((pairs, arg, i, all) => {
    if (arg.startsWith("--")) pairs.push([arg.slice(2), all[i + 1]]);
    return pairs;
  }, []),
);
const { baseline, candidate, upstream, project } = args;
const isolates = Number(args.isolates ?? 1);
const phase = args.phase ?? "run";
const only = args.only ? new Set(args.only.split(",")) : null;
const run = args.ns ?? `${Date.now().toString(36)}${randomBytes(2).toString("hex")}`;
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const manifest = JSON.parse(readFileSync(join(project, ".next/server/server-reference-manifest.json"), "utf8"));
const invalidateId = Object.entries(manifest.node).find(([, v]) => v.exportedName === "invalidateBooks")?.[0];

async function read(base, path) {
  const response = await fetch(`${base}${path}`);
  const body = await response.text();
  // The streamed value appears in HTML and in the Flight data; take the
  // last occurrence (the resolved one).
  const all = [...body.matchAll(/(?:shelf|key)=([\w-]+) hit=(\d+) at=(\d+)/g)];
  const m = all.at(-1);
  return { status: response.status, hit: m ? Number(m[2]) : null, at: m?.[3] ?? null };
}
const books = (base, shelf) => read(base, `/cached?shelf=${shelf}`);
const short = (base, key) => read(base, `/profile?key=${key}`);
const hits = async (key) => (await (await fetch(`${upstream}/hits?key=${encodeURIComponent(key)}`)).json()).hits;
function generations(values) {
  const seen = [];
  return values.map((v) => {
    if (!seen.includes(v)) seen.push(v);
    return seen.indexOf(v);
  });
}
async function invalidate(base, how, tag) {
  const form = new FormData();
  form.append("_1_how", how);
  form.append("_1_tag", tag);
  form.append("0", '["$K1"]');
  const r = await fetch(`${base}/action`, { method: "POST", body: form, headers: { origin: base, "next-action": invalidateId, accept: "text/x-component" } });
  await r.text();
  return { status: r.status, revalidated: r.headers.get("x-action-revalidated") };
}

const scenarios = {};
const compare = (name, fn) => (scenarios[name] = { kind: "compare", fn });
const candidateOnly = (name, fn) => (scenarios[name] = { kind: "candidate", fn });

compare("first-call-then-cached", async (base, tag) => {
  const shelf = `${run}-${tag}-a`;
  const r = [await books(base, shelf), await books(base, shelf), await books(base, shelf)];
  return { statuses: r.map((x) => x.status), generations: generations(r.map((x) => x.at)), executions: await hits(`cc-books-${shelf}`) };
});

compare("arguments-are-keys", async (base, tag) => {
  const a = await books(base, `${run}-${tag}-k1`);
  const b = await books(base, `${run}-${tag}-k2`);
  const a2 = await books(base, `${run}-${tag}-k1`);
  return { distinct: a.at !== b.at, aCached: a.at === a2.at, executions: (await hits(`cc-books-${run}-${tag}-k1`)) + (await hits(`cc-books-${run}-${tag}-k2`)) };
});

compare("cache-life-expiry", async (base, tag) => {
  const key = `${run}-${tag}-s`;
  const a = await short(base, key);
  const b = await short(base, key);
  await sleep(2400); // past revalidate (2 s): production drops the entry
  const c = await short(base, key);
  const d = await short(base, key);
  return { generations: generations([a.at, b.at, c.at, d.at]), executions: await hits(`cc-short-${key}`) };
});

compare("updateTag-from-action", async (base, tag) => {
  const shelf = `${run}-${tag}-u`;
  const a = await books(base, shelf);
  const action = await invalidate(base, "updateTag", `shelf-${shelf}`);
  const b = await books(base, shelf);
  const c = await books(base, shelf);
  return { action, generations: generations([a.at, b.at, c.at]), executions: await hits(`cc-books-${shelf}`) };
});

compare("revalidateTag-max-from-action", async (base, tag) => {
  const shelf = `${run}-${tag}-r`;
  const a = await books(base, shelf);
  const action = await invalidate(base, "revalidateTag", `shelf-${shelf}`);
  const b = await books(base, shelf);
  await sleep(500);
  const c = await books(base, shelf);
  const d = await books(base, shelf);
  return { action, generations: generations([a.at, b.at, c.at, d.at]), executions: await hits(`cc-books-${shelf}`) };
});

compare("unrelated-tag-untouched", async (base, tag) => {
  const shelf = `${run}-${tag}-n`;
  const a = await books(base, shelf);
  await invalidate(base, "updateTag", `shelf-${run}-${tag}-other`);
  const b = await books(base, shelf);
  return { same: a.at === b.at, executions: await hits(`cc-books-${shelf}`) };
});

compare("concurrent-first-calls-agree-afterwards", async (base, tag) => {
  const shelf = `${run}-${tag}-c`;
  const all = await Promise.all(Array.from({ length: 24 }, () => books(base, shelf)));
  await sleep(300);
  const after = await Promise.all(Array.from({ length: 8 }, () => books(base, shelf)));
  return {
    allOk: all.every((r) => r.status === 200 && r.at !== null),
    afterwardOneValue: new Set(after.map((r) => r.at)).size === 1,
  };
});

// HTML-limited bots (Next's htmlLimitedBots, here Twitterbot): their
// document must carry the page's metadata in <head>. For a fully static
// route of a Cache Components build next start renders on demand for them;
// NextRS serves the prerender (the same <head> metadata; only Cache-Control
// and the Flight data's layout differ, which this does not compare). The
// Partial Prerendering shell is completed by Next's handler for both.
compare("html-limited-bot-metadata-in-head", async (base) => {
  const out = {};
  for (const path of ["/meta-static", "/meta-shell"]) {
    for (const [who, ua] of [["browser", "Mozilla/5.0 (X11; Linux x86_64)"], ["bot", "Twitterbot/1.0"]]) {
      const response = await fetch(`${base}${path}`, { headers: { "user-agent": ua } });
      const html = await response.text();
      const head = html.slice(0, Math.max(0, html.indexOf("</head>")));
      const name = path.slice(1);
      out[`${name}-${who}`] = {
        status: response.status,
        title: /<title>([^<]*)<\/title>/.exec(head)?.[1] ?? null,
        description: /<meta name="description" content="([^"]*)"/.exec(head)?.[1] ?? null,
      };
    }
  }
  return out;
});

// Segment-path RSC requests (`<page>.segments/<segment>.segment.rsc`):
// next start rewrites them to segment prefetches only in minimal mode, so
// they are ordinary paths there: both servers answer 404 and serve no
// segment. Status is compared with and without the RSC request headers,
// the content type with them. Without them next start labels its 404
// text/x-component and NextRS sends its HTML 404 page (a known
// difference, not compared).
compare("segment-path-requests", async (base) => {
  const out = {};
  const paths = ["/index.segments/_tree.segment.rsc", "/cached.segments/_tree.segment.rsc", "/cached.segments/_full.segment.rsc"];
  for (const path of paths) {
    for (const [label, headers] of [["plain", {}], ["rsc", { rsc: "1", "next-router-prefetch": "1", "next-router-segment-prefetch": "/_tree" }]]) {
      const response = await fetch(`${base}${path}`, { redirect: "manual", headers });
      await response.arrayBuffer();
      const type = (response.headers.get("content-type") ?? "").split(";")[0];
      out[`${path} ${label}`] = label === "rsc" ? { status: response.status, type } : { status: response.status };
    }
  }
  return out;
});

candidateOnly("shared-by-isolates", async (base, tag) => {
  const shelf = `${run}-${tag}-x`;
  const first = await books(base, shelf);
  const all = await Promise.all(Array.from({ length: 48 }, () => books(base, shelf)));
  const executions = await hits(`cc-books-${shelf}`);
  return { pass: all.every((r) => r.at === first.at) && executions === 1, executions };
});

candidateOnly("tag-revalidation-reaches-every-isolate", async (base, tag) => {
  const shelf = `${run}-${tag}-y`;
  await books(base, shelf);
  await invalidate(base, "updateTag", `shelf-${shelf}`);
  const fresh = await books(base, shelf);
  const all = await Promise.all(Array.from({ length: 48 }, () => books(base, shelf)));
  return { pass: all.every((r) => r.at === fresh.at), distinct: new Set(all.map((r) => r.at)).size };
});

if (phase !== "run") {
  const shelf = (which) => `${run}-${which}-restart`;
  const observed = {};
  for (const [which, base] of [["b", baseline], ["c", candidate]]) observed[which] = await books(base, shelf(which));
  if (phase === "prepare") {
    if (args.json) writeFileSync(args.json, JSON.stringify(observed));
    console.log(JSON.stringify(observed));
    process.exit(0);
  }
  const prepared = JSON.parse(readFileSync(args.prepared, "utf8"));
  const kept = (w) => observed[w].at === prepared[w].at;
  console.log(`REPORT use-cache entry across restart: next start kept=${kept("b")} nextrs kept=${kept("c")} (next start's default handler is memory-only; NextRS keeps it with --cache-dir)`);
  if (args.json) writeFileSync(args.json, JSON.stringify({ prepared, observed, next: kept("b"), nextrs: kept("c") }, null, 2));
  process.exit(0);
}

// Independent expectations (Phase 3A audit: these were compared only). Both
// servers could agree on a cache that never hits or never revalidates.
// NEXTRS_NEGATIVE_CONTROL=cc-defects injects each scenario's failure into
// both observations; every asserted scenario must then be ORACLE-FAIL.
const why = (ok, o) => (ok ? null : JSON.stringify(o));
const EXPECT = {
  "first-call-then-cached": (o) => why(o.statuses?.every((x) => x === 200) && o.generations?.every((g) => g === 0) && o.executions === 1, o),
  "arguments-are-keys": (o) => why(o.distinct === true && o.aCached === true && o.executions === 2, o),
  "cache-life-expiry": (o) => why(JSON.stringify(o.generations) === "[0,0,1,1]" && o.executions === 2, o),
  "updateTag-from-action": (o) => why(o.action?.status === 200 && JSON.stringify(o.generations) === "[0,1,1]" && o.executions === 2, o),
  "revalidateTag-max-from-action": (o) => why(o.action?.status === 200 && o.generations?.at(-1) === 1 && o.executions === 2, o),
  "unrelated-tag-untouched": (o) => why(o.same === true && o.executions === 1, o),
  "concurrent-first-calls-agree-afterwards": (o) => why(o.allOk === true && o.afterwardOneValue === true, o),
  "html-limited-bot-metadata-in-head": (o) =>
    why(
      Object.entries(o).every(([k, v]) => v.status === 200 && v.title === `${k.split("-").slice(0, 2).join("-")} title` && v.description === `${k.split("-").slice(0, 2).join("-")} description`),
      o,
    ),
};
const DEFECTS = {
  "first-call-then-cached": (o) => ({ ...o, executions: 3 }),
  "arguments-are-keys": (o) => ({ ...o, distinct: false }),
  "cache-life-expiry": (o) => ({ ...o, generations: [0, 0, 0, 0] }),
  "updateTag-from-action": (o) => ({ ...o, generations: [0, 0, 0] }),
  "revalidateTag-max-from-action": (o) => ({ ...o, generations: [0, 0, 0, 0] }),
  "unrelated-tag-untouched": (o) => ({ ...o, same: false }),
  "concurrent-first-calls-agree-afterwards": (o) => ({ ...o, afterwardOneValue: false }),
  "html-limited-bot-metadata-in-head": (o) => ({ ...o, "meta-static-bot": { ...o["meta-static-bot"], title: null } }),
};
for (const name of Object.keys(EXPECT)) if (!scenarios[name]) throw new Error(`no scenario ${name}`);
const control = process.env.NEXTRS_NEGATIVE_CONTROL === "cc-defects";

const results = [];
let failures = 0;
for (const [name, { kind, fn }] of Object.entries(scenarios)) {
  if (only && !only.has(name)) continue;
  let verdict;
  let detail;
  try {
    if (kind === "candidate") {
      detail = await fn(candidate, "c");
      verdict = detail.pass ? "PASS" : "FAIL";
    } else {
      let b = await fn(baseline, "b");
      let c = await fn(candidate, "c");
      if (control && DEFECTS[name]) [b, c] = [DEFECTS[name](b), DEFECTS[name](c)];
      verdict = JSON.stringify(b) === JSON.stringify(c) ? "MATCH" : "DIFF";
      detail = verdict === "MATCH" ? b : { baseline: b, candidate: c };
      const wrong = verdict === "MATCH" && EXPECT[name] ? EXPECT[name](b) : null;
      if (wrong) {
        verdict = "ORACLE-FAIL";
        detail = { observed: b, wrong };
      } else if (verdict === "MATCH" && EXPECT[name]) {
        detail = { observed: b, asserted: true };
      }
    }
  } catch (error) {
    verdict = "ERROR";
    detail = String(error?.stack ?? error);
  }
  if (!["MATCH", "PASS"].includes(verdict)) failures++;
  results.push({ name, verdict, detail });
  console.log(`${verdict.padEnd(6)} ${name.padEnd(42)} ${JSON.stringify(detail)}`);
}
console.log(`${results.length - failures}/${results.length} pass (${results.filter((r) => r.detail?.asserted).length} asserted), ${results.filter((r) => r.verdict === "ORACLE-FAIL").length} ORACLE-FAIL, ${failures} failing (isolates=${isolates})${control ? " [negative control cc-defects]" : ""}`);
if (args.json) writeFileSync(args.json, JSON.stringify({ run, isolates, results }, null, 2));
process.exit(failures ? 1 : 0);
