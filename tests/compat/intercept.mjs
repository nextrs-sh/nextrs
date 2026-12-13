// Interception routes (fixtures/next-intercept): (.), (..), (..)(..) and
// (...) segments, a parallel @modal slot with a default page, a nested
// @panel slot, dynamic and catch-all params, prerendered and on-demand
// intercepting pages, route groups around and inside intercepting
// segments, and a Server Action that revalidates an intercepted page.
// Compared with next start and asserted.
//
// Which page answers depends on the Next-Url header the client router sends
// on a soft navigation (routes-manifest `beforeFiles` rewrites with a
// `next-url` condition): a document request or an RSC request without
// Next-Url renders the full page, one from a matching page renders the
// intercepting route. An observation records which of the fixture's marked
// elements the HTML or RSC payload contains, the status and the routing and
// caching headers (`KEPT`). Normalized: `Accept-Encoding` in Vary, the
// content-type parameters, and next start's repeated `x-nextjs-prerender`.
//
//   node tests/compat/intercept.mjs --baseline URL --candidate URL [--base-path /base] [--json out.json] [--only a,b]
//
// --base-path prefixes every request path (the basePath build); Next-URL
// is sent as the client router sends it, without the basePath.
import { parseArgs, runScenarios } from "./routing-lib.mjs";

const args = parseArgs();
const only = args.only ? new Set(args.only.split(",")) : null;
const basePath = args["base-path"] ?? "";

const MARKERS = [
  "gallery", "feed", "shop", "deep",
  "photo-page", "photo-modal", "feed-photo", "shop-photo", "deep-photo",
  "docs-page", "docs-modal", "item-page", "panel-item", "panel-default", "liked",
  "team", "member-page", "member-modal",
  "gallery-group", "album", "art-page", "art-modal", "sketch-page", "sketch-modal", "sketch-frame",
];
const KEPT = [
  "location", "vary", "cache-control", "content-type", "x-nextjs-postponed", "x-nextrs-unsupported",
  "x-nextjs-rewritten-path", "x-nextjs-rewritten-query", "x-nextjs-cache", "x-nextjs-prerender", "x-nextjs-stale-time",
  "x-proxy-next-url",
];

// RSC payloads write attributes as `"id":"x"`, HTML as `id="x"`.
function markers(text) {
  const found = MARKERS.filter((m) => text.includes(`id="${m}"`) || text.includes(`"id":"${m}"`));
  const ids = [...text.matchAll(/data-id="([^"]*)"|"data-id":"([^"]*)"/g)].map((m) => m[1] ?? m[2]);
  const slugs = [...text.matchAll(/data-slug="([^"]*)"|"data-slug":"([^"]*)"/g)].map((m) => m[1] ?? m[2]);
  // The Next-URL header the page itself saw (next start removes it before
  // rendering a path that cannot be intercepted).
  const nextUrls = [...text.matchAll(/data-nexturl="([^"]*)"|"data-nexturl":"([^"]*)"/g)].map((m) => m[1] ?? m[2]);
  return { found, ids: [...new Set(ids)].sort(), slugs: [...new Set(slugs)].sort(), nextUrls: [...new Set(nextUrls)].sort() };
}

async function once(base, { method = "GET", path, headers = {}, body }) {
  const target = !basePath || path === basePath || path.startsWith(`${basePath}/`) || path.startsWith(`${basePath}?`) ? path : path === "/" ? basePath : `${basePath}${path}`;
  const r = await fetch(`${base}${target}`, { method, headers, body, redirect: "manual" });
  const text = await r.text();
  const h = {};
  for (const name of KEPT) {
    let v = r.headers.get(name);
    if (v === null) continue;
    if (name === "vary") v = v.split(/,\s*/).filter((t) => t.toLowerCase() !== "accept-encoding").join(", ");
    if (name === "content-type") v = v.split(";")[0];
    // next start repeats it (as routing-lib.mjs normalizes).
    if (name === "x-nextjs-prerender") v = [...new Set(v.split(/,\s*/))].join(", ");
    if (name === "location") v = v.replace(/^https?:\/\/[^/]+/, "");
    h[name] = v;
  }
  return { status: r.status, headers: h, setCookie: r.headers.getSetCookie().map((c) => c.split(";")[0]), body: markers(text), text };
}

// An RSC request is first redirected to its `_rsc` cache-busting URL
// (computed from the router headers); the observation records the
// redirect and then follows it once with the same headers.
async function observe(base, request) {
  const first = await once(base, request);
  delete first.text;
  if (first.status === 307 && /[?&]_rsc(?:=|&|$)/.test(first.headers.location ?? "")) {
    const second = await once(base, { ...request, path: first.headers.location });
    delete second.text;
    return { redirect: { status: first.status, location: first.headers.location }, ...second };
  }
  return first;
}

const is = (cond, message) => (cond ? null : message);
const all = (...checks) => checks.find((c) => c !== null) ?? null;
const status = (o, code) => is(o.status === code, `status ${o.status}, expected ${code}`);
const shows = (o, ...ms) => is(ms.every((m) => o.body.found.includes(m)), `shows ${o.body.found}, expected ${ms}`);
const hides = (o, ...ms) => is(ms.every((m) => !o.body.found.includes(m)), `shows ${o.body.found}, must not show ${ms}`);
const ids = (o, id) => is(o.body.ids.includes(id), `data-id ${o.body.ids}, expected ${id}`);
const rsc = (o) => is(o.headers["content-type"] === "text/x-component", `content-type ${o.headers["content-type"]}`);
// With a basePath, next start tests the interception rewrites' prefixed
// sources against the path without it, so only the intercepting route's
// own response varies on Next-URL (reproduced by NextRS).
const varyNextUrl = (o, canonical = true) =>
  canonical && basePath
    ? is(!/\bnext-url\b/i.test(o.headers.vary ?? ""), `vary ${o.headers.vary} has next-url`)
    : is(/\bnext-url\b/i.test(o.headers.vary ?? ""), `vary ${o.headers.vary} lacks next-url`);

const scenarios = {};
const add = (name, request, expect) => {
  scenarios[name] = { kind: "compare", run: (base) => observe(base, typeof request === "string" ? { path: request } : request), expect };
};
const soft = (path, nextUrl, extra = {}) => ({ path, headers: { rsc: "1", ...(nextUrl ? { "next-url": nextUrl } : {}), ...extra } });

// Hard navigation and direct URL access: the full page, never a modal.
add("hard-photo-prerendered", "/photo/1", (o) => all(status(o, 200), shows(o, "photo-page"), hides(o, "photo-modal", "feed-photo"), ids(o, "1"), varyNextUrl(o)));
add("hard-photo-dynamic", "/photo/3", (o) => all(status(o, 200), shows(o, "photo-page"), hides(o, "photo-modal"), ids(o, "3")));
add("hard-photo-missing", "/photo/99", (o) => all(status(o, 404), hides(o, "photo-page", "photo-modal")));
// Internal query keys (nxtP*, nxtI*) sent by a client are not params of
// the full page or of the intercepting route (basePath in the base-path
// build).
const onlyId = (o, id) => is(o.body.ids.length > 0 && o.body.ids.every((x) => x === id), `data-id ${o.body.ids}, expected only ${id}`);
add("internal-param-hard-photo", "/photo/3?nxtPid=1&nxtIid=1", (o) => all(status(o, 200), shows(o, "photo-page"), onlyId(o, "3")));
add("internal-param-soft-photo", soft("/photo/3?nxtPid=1&nxtIid=1", "/"), (o) => all(rsc(o), shows(o, "photo-modal"), onlyId(o, "3")));
add("internal-param-soft-panel", soft("/feed/item/2?nxtPid=1&nxtIid=1", "/feed"), (o) => all(rsc(o), onlyId(o, "2")));
add("internal-param-catch-all", "/docs/a/b?nxtPslug=evil&nxtIslug=evil", (o) => all(status(o, 200), shows(o, "docs-page"), is(!o.body.slugs.some((x) => x.includes("evil")), `slugs ${o.body.slugs}`)));
add("hard-docs-catch-all", "/docs/a/b/c", (o) => all(status(o, 200), shows(o, "docs-page"), hides(o, "docs-modal")));
add("hard-feed-item", "/feed/item/2", (o) => all(status(o, 200), shows(o, "item-page", "panel-default"), hides(o, "panel-item")));
add("hard-feed", { path: "/feed", headers: { "x-feed-user": "u-hard" } }, (o) => all(status(o, 200), shows(o, "feed", "panel-default")));
// A document request with Next-Url (a browser never sends one on a hard
// navigation): next start applies the rewrite anyway.
add("document-with-next-url", { path: "/photo/1", headers: { "next-url": "/" } }, (o) => status(o, 200));
// The intercepting routes' own paths, requested directly.
add("direct-intercepting-root", "/(.)photo/1", () => null);
add("direct-intercepting-feed", "/feed/(..)photo/1", () => null);

// Next-URL reaches the page only where the path could be intercepted.
add("next-url-removed-for-other-pages", { path: "/feed", headers: { "next-url": "/shop/cat" } }, (o) => is(o.body.nextUrls.join() === "none", `page saw ${o.body.nextUrls}`));
add("next-url-kept-for-intercepting-route", { path: "/feed/(..)photo/1", headers: { "next-url": "/feed" } }, (o) => is(o.body.nextUrls.join() === "/feed", `page saw ${o.body.nextUrls}`));

// Soft navigations: RSC requests carrying the page the client is on.
add("soft-root-photo-prerendered", soft("/photo/1", "/"), (o) => all(rsc(o), shows(o, "photo-modal"), hides(o, "photo-page"), ids(o, "1"), varyNextUrl(o, false)));
add("soft-root-photo-dynamic", soft("/photo/3", "/"), (o) => all(rsc(o), shows(o, "photo-modal"), hides(o, "photo-page"), ids(o, "3")));
add("soft-feed-photo", soft("/photo/2", "/feed"), (o) => all(rsc(o), ids(o, "2")));
add("soft-feed-photo-user", soft("/photo/2", "/feed", { "x-feed-user": "u-soft" }), (o) => rsc(o));
add("soft-shop-photo", soft("/photo/3", "/shop/cat"), (o) => all(rsc(o), ids(o, "3")));
add("soft-deep-photo", soft("/photo/4", "/deep/nested"), (o) => all(rsc(o), ids(o, "4")));
add("soft-docs-catch-all", soft("/docs/x/y", "/"), (o) => all(rsc(o), shows(o, "docs-modal"), hides(o, "docs-page")));
add("soft-feed-panel-item", soft("/feed/item/1", "/feed"), (o) => all(rsc(o), ids(o, "1")));
add("soft-panel-from-root", soft("/feed/item/1", "/"), (o) => all(rsc(o), shows(o, "item-page")));
// A marker on a dynamic segment (destination `/team/(.):nxtImember`).
add("hard-team-member", "/team/alice", (o) => all(status(o, 200), shows(o, "member-page"), hides(o, "member-modal"), ids(o, "alice")));
add("soft-team-member", soft("/team/alice", "/team"), (o) => all(rsc(o), shows(o, "member-modal"), ids(o, "alice")));
add("soft-team-member-from-root", soft("/team/bob", "/"), (o) => all(rsc(o), shows(o, "member-page"), hides(o, "member-modal")));
add("direct-intercepting-dynamic-marker", "/team/(.)carol", () => null);
add("soft-without-next-url", soft("/photo/1", null), (o) => all(rsc(o), shows(o, "photo-page"), hides(o, "photo-modal")));
add("soft-unmatched-next-url", soft("/photo/1", "not-a-path"), (o) => all(rsc(o), shows(o, "photo-page"), hides(o, "photo-modal")));
add("soft-missing-photo", soft("/photo/99", "/"), () => null);
add("soft-not-found", soft("/no-such-page", "/"), (o) => status(o, 404));

// Prefetches: a full prefetch and a segment prefetch of the tree.
add("prefetch-root-photo", soft("/photo/1", "/", { "next-router-prefetch": "1" }), (o) => rsc(o));
add("prefetch-root-photo-dynamic", soft("/photo/3", "/", { "next-router-prefetch": "1" }), (o) => rsc(o));
add("prefetch-feed-photo", soft("/photo/1", "/feed", { "next-router-prefetch": "1" }), (o) => rsc(o));
add("prefetch-no-next-url", soft("/photo/1", null, { "next-router-prefetch": "1" }), (o) => rsc(o));
add("segment-prefetch-tree", soft("/photo/1", "/", { "next-router-prefetch": "1", "next-router-segment-prefetch": "/_tree" }), () => null);
add("segment-prefetch-tree-no-next-url", soft("/photo/1", null, { "next-router-prefetch": "1", "next-router-segment-prefetch": "/_tree" }), () => null);

// Route groups: (gallery)/album has a parallel @modal slot with an
// intercepting route (prerendered and on demand), and (.)sketch/[id] keeps
// its page in a route group nested inside the intercepting segment.
add("group-hard-album", "/album", (o) => all(status(o, 200), shows(o, "album", "gallery-group")));
add("group-hard-art", "/album/art/1", (o) => all(status(o, 200), shows(o, "art-page", "gallery-group"), hides(o, "art-modal"), ids(o, "1"), varyNextUrl(o)));
add("group-hard-art-dynamic", "/album/art/2", (o) => all(status(o, 200), shows(o, "art-page"), hides(o, "art-modal"), ids(o, "2")));
add("group-soft-art", soft("/album/art/1", "/album"), (o) => all(rsc(o), shows(o, "art-modal"), hides(o, "art-page"), ids(o, "1"), varyNextUrl(o, false)));
add("group-soft-art-dynamic", soft("/album/art/2", "/album"), (o) => all(rsc(o), shows(o, "art-modal"), hides(o, "art-page"), ids(o, "2")));
add("group-soft-art-from-root", soft("/album/art/1", "/"), (o) => rsc(o));
add("group-prefetch-art", soft("/album/art/1", "/album", { "next-router-prefetch": "1" }), (o) => rsc(o));
add("group-segment-prefetch-art", soft("/album/art/1", "/album", { "next-router-prefetch": "1", "next-router-segment-prefetch": "/_tree" }), () => null);
add("nested-group-hard-sketch", "/album/sketch/1", (o) => all(status(o, 200), shows(o, "sketch-page"), hides(o, "sketch-modal", "sketch-frame"), ids(o, "1")));
add("nested-group-soft-sketch", soft("/album/sketch/1", "/album"), (o) => all(rsc(o), shows(o, "sketch-modal", "sketch-frame"), hides(o, "sketch-page"), ids(o, "1")));

// A Server Action posted from the intercepting route (Next-URL /album) that
// expires a tag both the prerendered page and its prerendered intercepting
// route read: afterwards both views render the new value.
const stampIn = (text) => /data-stamp="([^"]*)"|"data-stamp":"([^"]*)"/.exec(text)?.slice(1).find(Boolean) ?? null;
async function softText(base, path, nextUrl) {
  const request = soft(path, nextUrl);
  const first = await once(base, request);
  const location = first.status === 307 ? first.headers.location : null;
  return location ? (await once(base, { ...request, path: location })).text : first.text;
}
scenarios["action-revalidates-intercepted-page"] = {
  kind: "compare",
  run: async (base) => {
    const html = (await once(base, { path: "/album/art/1" })).text;
    const action = /\$ACTION_ID_([0-9a-f]+)/.exec(html)?.[1];
    const page0 = stampIn(html);
    const modal0 = stampIn(await softText(base, "/album/art/1", "/album"));
    const r = await fetch(`${base}${basePath}/album/art/1`, {
      method: "POST",
      redirect: "manual",
      headers: { "next-action": action ?? "", "next-url": "/album", "content-type": "text/plain;charset=UTF-8", accept: "text/x-component", origin: base },
      body: "[]",
    });
    const actionText = await r.text();
    const page1 = stampIn((await once(base, { path: "/album/art/1" })).text);
    const modal1 = stampIn(await softText(base, "/album/art/1", "/album"));
    return {
      action: Boolean(action),
      actionStatus: r.status,
      actionType: (r.headers.get("content-type") ?? "").split(";")[0],
      actionRendersModal: markers(actionText).found.includes("art-modal"),
      stamps: Boolean(page0 && modal0 && page1 && modal1),
      pageChanged: page1 !== page0,
      modalChanged: modal1 !== modal0,
      viewsAgree: page1 === modal1,
    };
  },
  expect: (o) =>
    all(
      is(o.action && o.stamps, `action id ${o.action}, stamps ${o.stamps}`),
      is(o.actionStatus === 200 && o.actionType === "text/x-component", `action answered ${o.actionStatus} ${o.actionType}`),
      is(o.pageChanged && o.modalChanged, `page changed ${o.pageChanged}, modal changed ${o.modalChanged}`),
    ),
};

// Other executor routes of a build with interception routes.
add("route-handler", { path: "/api/ping", headers: { "x-feed-user": "u-api" } }, (o) => status(o, 200));
add("dynamic-page", { path: "/feed", headers: { "x-feed-user": "u-feed" } }, (o) => all(status(o, 200), shows(o, "feed")));
add("static-page", "/", (o) => all(status(o, 200), shows(o, "gallery")));
add("unmatched-document", "/no-such-page", (o) => status(o, 404));

// Many overlapping requests that differ only by Next-URL and an identity
// header: each must get the view and the identity it asked for (the
// routing decision and a dynamic intercepting route's request headers are
// per request).
scenarios["concurrent-mixed"] = {
  kind: "compare",
  run: async (base) => {
    const jobs = [];
    for (let i = 0; i < 240; i++) {
      const user = `u-${i}`;
      const id = String((i % 4) + 1);
      const kind = i % 4;
      const request =
        kind === 0 ? { path: `/photo/${id}` }
        : kind === 1 ? soft(`/photo/${id}`, "/")
        : kind === 2 ? { path: "/feed", headers: { "x-feed-user": user } }
        : soft(`/feed/item/${id}`, "/feed");
      const want = kind === 0 ? "photo-page" : kind === 1 ? "photo-modal" : kind === 2 ? "feed" : "panel-item";
      jobs.push(
        observe(base, request).then((o) => {
          const right = o.body.found.includes(want) && (kind === 2 ? true : o.body.ids.includes(id));
          const wrongView = kind === 0 ? o.body.found.includes("photo-modal") : kind === 1 ? o.body.found.includes("photo-page") : false;
          return right && !wrongView;
        }),
      );
      if (kind === 2) {
        jobs.push(
          fetch(`${base}${basePath}/api/ping`, { headers: { "x-feed-user": user } })
            .then((r) => r.json())
            .then((j) => j.user === user),
        );
      }
    }
    const outcomes = await Promise.all(jobs);
    return { total: outcomes.length, correct: outcomes.filter(Boolean).length };
  },
  expect: (o) => is(o.correct === o.total, `${o.total - o.correct} of ${o.total} wrong`),
};

// A Server Action without JavaScript: the form's hidden action fields from
// the page, posted back.
scenarios["server-action-form"] = {
  kind: "compare",
  run: async (base) => {
    const html = await (await fetch(`${base}${basePath}/actions`)).text();
    const form = new FormData();
    for (const [tag] of html.matchAll(/<input[^>]*>/g)) {
      const attr = (n) => new RegExp(`\\s${n}="([^"]*)"`).exec(tag)?.[1];
      if (attr("type") === "hidden" && attr("name")) form.append(attr("name"), attr("value") ?? "");
    }
    const r = await fetch(`${base}${basePath}/actions`, { method: "POST", body: form, redirect: "manual", headers: { origin: base } });
    return { status: r.status, setCookie: r.headers.getSetCookie().map((c) => c.split(";")[0]), body: markers(await r.text()) };
  },
  expect: (o) => all(is(o.status === 200 || o.status === 303, `status ${o.status}`), is(o.setCookie.includes("liked=7"), `cookies ${o.setCookie}`)),
};

// A proxy (proxy.ts, matcher /via-proxy/:path*) rewriting onto the
// interception routes: the rewritten request must be routed, intercepted
// or not, as next start routes it, with the Next-URL header reaching the
// proxy unchanged, and paths outside the matcher must not see the proxy.
//
// Soft navigations are sent as the client router sends them: to the
// requested path with the `_rsc` value the server expects (read from its
// cache-busting redirect). The redirect itself differs (known-diff below).
const proxied = (o) => is(o.headers["x-proxy-next-url"] !== undefined, "the proxy did not run");
const notProxied = (o) => is(o.headers["x-proxy-next-url"] === undefined, "the proxy ran outside its matcher");
const viaRouter = (path, nextUrl, extra = {}) => async (base) => {
  const request = soft(path, nextUrl, extra);
  const first = await once(base, request);
  const search = first.status === 307 && first.headers.location ? new URL(first.headers.location, "http://x").search : "";
  const second = await once(base, { ...request, path: `${path}${search}` });
  delete second.text;
  return { cacheBusting: first.status === 307 && /[?&]_rsc/.test(search), ...second };
};
const addRouter = (name, path, nextUrl, expect, extra) => (scenarios[name] = { kind: "compare", run: viaRouter(path, nextUrl, extra), expect });
add("proxy-hard-photo", "/via-proxy/photo/3", (o) => all(status(o, 200), proxied(o), shows(o, "photo-page"), hides(o, "photo-modal"), ids(o, "3")));
add("proxy-hard-photo-prerendered", "/via-proxy/photo/1", (o) => all(status(o, 200), proxied(o), shows(o, "photo-page"), ids(o, "1")));
addRouter("proxy-soft-photo-from-root", "/via-proxy/photo/3", "/", (o) => all(rsc(o), proxied(o), is(o.headers["x-proxy-next-url"] === "/", "next-url at the proxy")));
addRouter("proxy-soft-photo-from-feed", "/via-proxy/photo/2", "/feed", (o) => all(rsc(o), proxied(o)));
addRouter("proxy-soft-docs", "/via-proxy/docs/a/b", "/", (o) => all(rsc(o), proxied(o)));
addRouter("proxy-prefetch-photo", "/via-proxy/photo/2", "/", (o) => all(proxied(o), is(o.status < 500, `status ${o.status}`)), { "next-router-prefetch": "1" });
addRouter("proxy-to-intercepting-path", "/via-proxy/(.)photo/2", "/", (o) => all(proxied(o), is(o.status < 500, `status ${o.status}`)));
add("proxy-redirect", "/via-proxy/to-photo", (o) => all(is([307, 308].includes(o.status), `status ${o.status}`), is(o.headers.location === `${basePath}/photo/1`, `location ${o.headers.location}`)));
add("proxy-outside-matcher", soft("/photo/3", "/"), (o) => all(notProxied(o), shows(o, "photo-modal")));
// Known difference (not specific to interception routes; NextRS 0.1.0-rc.3
// does the same): an RSC request without the expected `_rsc` value is
// redirected by next start to the path the proxy rewrote it to, and by
// NextRS to the requested path (where the proxy runs again). The client
// router sends the expected value, so it does not follow this redirect.
scenarios["proxy-rsc-redirect-target"] = {
  kind: "known-diff",
  reason: "the _rsc cache-busting redirect after a proxy rewrite names the requested path in NextRS, the rewritten path in next start",
  run: async (base) => {
    const r = await once(base, soft("/via-proxy/photo/3", "/"));
    return { status: r.status, location: r.headers.location ?? null };
  },
  expectCandidate: (o) => all(status(o, 307), is(/^(\/base)?\/via-proxy\/photo\/3\?_rsc=/.test(o.location ?? ""), `location ${o.location}`)),
};
// The same difference with no router headers at all (an empty expected
// `_rsc`, which no client router sends): next start answers the requested
// path with `?_rsc` by redirecting to the rewritten path again; NextRS
// serves it through the proxy as the full page.
scenarios["proxy-rsc-empty-value"] = {
  kind: "known-diff",
  reason: "after a proxy rewrite, next start redirects an RSC request with an empty _rsc to the rewritten path; NextRS serves it",
  run: async (base) => {
    const r = await once(base, soft("/via-proxy/photo/3?_rsc", null));
    delete r.text;
    return r;
  },
  expectCandidate: (o) => all(status(o, 200), rsc(o), proxied(o), shows(o, "photo-page"), hides(o, "photo-modal")),
};

const failures = await runScenarios("intercept", scenarios, { baseline: args.baseline, candidate: args.candidate, json: args.json, only });
process.exit(failures ? 1 : 0);
