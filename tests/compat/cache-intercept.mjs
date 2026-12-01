// Interception routes with Cache Components (fixtures/next-cache-components,
// app/album): /album/pic/[id] is a full page, and a soft navigation from
// /album (Next-URL: /album) renders the intercepting @modal/(.)pic/[id].
// Both render the same "use cache" entry (getPic); the modal also renders
// a "use cache: private" value for the request's user. Compared with next
// start and asserted:
//   * which page answers (hard, soft with and without Next-URL, prefetch),
//     in an interleaved order, so that no cached response of one kind is
//     served for the other (the Next-URL dimension of cache keys);
//   * Vary names next-url on the routes that can be intercepted;
//   * the full page and the modal share one cached entry, which later
//     requests keep serving;
//   * concurrent soft navigations of two users each see their own private
//     value.
// Ids are unique per run and server, so upstream hit counts are each
// server's own; observations replace the id with "ID".
//
//   node tests/compat/cache-intercept.mjs --baseline URL --candidate URL [--json FILE] [--only a,b]
import { writeFileSync } from "node:fs";
import { randomBytes } from "node:crypto";

const args = Object.fromEntries(
  process.argv.slice(2).reduce((pairs, arg, i, all) => {
    if (arg.startsWith("--")) pairs.push([arg.slice(2), all[i + 1]]);
    return pairs;
  }, []),
);
const only = args.only ? new Set(args.only.split(",")) : null;
const run = `${Date.now().toString(36)}${randomBytes(2).toString("hex")}`;
const servers = { baseline: args.baseline, candidate: args.candidate };

// One request; an RSC request answered with a redirect to its `_rsc`
// cache-busting URL is followed once with the same headers.
async function get(base, path, headers = {}) {
  let r = await fetch(`${base}${path}`, { headers, redirect: "manual" });
  let redirected = null;
  const loc = r.headers.get("location");
  if (r.status === 307 && loc && /[?&]_rsc(?:=|&|$)/.test(loc)) {
    redirected = loc.replace(/^https?:\/\/[^/]+/, "").replace(/_rsc=[^&]*/, "_rsc=X");
    r = await fetch(new URL(loc, base), { headers, redirect: "manual" });
  }
  const text = await r.text();
  return { status: r.status, vary: (r.headers.get("vary") ?? "").split(/,\s*/).filter((t) => t && t.toLowerCase() !== "accept-encoding").join(", "), type: (r.headers.get("content-type") ?? "").split(";")[0], redirected, text };
}
const has = (text, id) => text.includes(`id="${id}"`) || text.includes(`"id":"${id}"`);
const datum = (text, id) => new RegExp(`(?:id="${id}"|"id":"${id}")[^]*?pic=([^ ]+) hit=(\\d+) at=(\\d+)`).exec(text);
const userOf = (text) => /user=([A-Za-z0-9_-]+)/.exec(text)?.[1] ?? null;
const kind = (text) => (has(text, "pic-modal") ? (has(text, "pic-page") ? "both" : "modal") : has(text, "pic-page") ? "page" : "none");
const soft = (nextUrl, extra = {}) => ({ rsc: "1", ...(nextUrl ? { "next-url": nextUrl } : {}), ...extra });

const scenarios = {
  // Which page answers, in an order that would expose a response cached
  // under the wrong key.
  routing: async (base, id) => {
    const p = `/album/pic/${id}`;
    const seq = [
      ["soft-intercepted", soft("/album")],
      ["hard", {}],
      ["soft-plain", soft(null)],
      ["soft-intercepted-again", soft("/album")],
      ["prefetch-intercepted", soft("/album", { "next-router-prefetch": "1" })],
      ["soft-from-elsewhere", soft("/cached")],
      ["hard-again", {}],
    ];
    const out = {};
    for (const [name, headers] of seq) {
      const r = await get(base, p, headers);
      out[name] = { status: r.status, kind: kind(r.text), type: r.type, vary: r.vary, redirected: r.redirected?.replaceAll(id, "ID") ?? null };
    }
    return out;
  },
  // The page and the modal show one "use cache" entry: same hit and at.
  "shared-entry": async (base, id) => {
    const p = `/album/pic/${id}`;
    const page = datum((await get(base, p)).text, "pic-page");
    const modal = datum((await get(base, p, soft("/album"))).text, "pic-modal-data");
    const again = datum((await get(base, p)).text, "pic-page");
    return { page: !!page, modal: !!modal, hit: page?.[2] ?? null, same: !!page && !!modal && page[2] === modal[2] && page[3] === modal[3], stable: !!again && again[3] === page?.[3] };
  },
  // Concurrent soft navigations by two users: each sees its own private
  // value, never the other's.
  "private-per-user": async (base, id) => {
    const p = `/album/pic/${id}`;
    const reqs = Array.from({ length: 24 }, (_, i) => {
      const user = i % 2 ? `alice${run}` : `bob${run}`;
      return get(base, p, soft("/album", { cookie: `user=${user}` })).then((r) => ({ want: user, got: userOf(r.text), kind: kind(r.text) }));
    });
    const res = await Promise.all(reqs);
    return { modals: res.filter((r) => r.kind === "modal").length, wrongUser: res.filter((r) => r.got !== r.want).length };
  },
};

const EXPECT = {
  routing: (o) =>
    o["soft-intercepted"].kind === "modal" && o["soft-intercepted-again"].kind === "modal" &&
    o.hard.kind === "page" && o["hard-again"].kind === "page" && o["soft-plain"].kind === "page" &&
    o.hard.status === 200 && /\bnext-url\b/i.test(o.hard.vary),
  "shared-entry": (o) => o.page && o.modal && o.same && o.stable && o.hit === "1",
  "private-per-user": (o) => o.modals === 24 && o.wrongUser === 0,
};

let failures = 0;
const results = [];
for (const [name, fn] of Object.entries(scenarios)) {
  if (only && !only.has(name)) continue;
  let verdict, detail;
  try {
    const b = await fn(servers.baseline, `${run}b${name.length}`);
    const c = await fn(servers.candidate, `${run}c${name.length}`);
    const same = JSON.stringify(b) === JSON.stringify(c);
    verdict = !EXPECT[name](b) ? "ORACLE-FAIL" : !EXPECT[name](c) ? "FAIL" : same ? "MATCH" : "DIFF";
    detail = same ? b : { baseline: b, candidate: c };
  } catch (error) {
    verdict = "ERROR";
    detail = String(error?.stack ?? error);
  }
  if (verdict !== "MATCH") failures++;
  results.push({ name, verdict, detail });
  console.log(`${verdict.padEnd(11)} ${name}${verdict === "MATCH" ? "" : `\n    ${JSON.stringify(detail).slice(0, 1500)}`}`);
}
console.log(`cache-intercept: ${results.filter((r) => r.verdict === "MATCH").length}/${results.length} MATCH`);
if (args.json) writeFileSync(args.json, JSON.stringify({ results }, null, 2));
process.exit(failures ? 1 : 0);
