// Next's legacy i18n config in an application with App Router and Pages
// Router routes (fixtures/next-i18n-app). Next accepts the build with a
// warning ("i18n configuration ... is unsupported in App Router") and
// next start then serves App Router routes only without a locale prefix or
// under the default locale: a static App route is skipped under another
// locale, a dynamic one whenever the URL named a locale, even the default.
// Pages Router routes are localized as usual, the proxy sees every locale,
// and /api paths are not routed under a locale. Compared with next start
// and asserted (expected values recorded from next start 16.4.6).
//
//   node tests/compat/i18n-app.mjs --baseline URL --candidate URL [--variant default|domains|base-path-slash|single-locale] [--json out.json] [--only a,b]
import http from "node:http";
import { observe, parseArgs, runScenarios } from "./routing-lib.mjs";

const args = parseArgs();
const only = args.only ? new Set(args.only.split(",")) : null;
const variant = args.variant ?? "default";

const is = (cond, message) => (cond ? null : message);
const all = (...checks) => checks.find((c) => c !== null) ?? null;
const status = (o, code) => is(o.status === code, `status ${o.status}, expected ${code}`);
const title = (o, t) => is(o.body?.title === t, `title ${o.body?.title}, expected ${t}`);
const notFound = (o) => all(status(o, 404), title(o, "app-not-found"));
const located = (o, url) => all(is([307, 308].includes(o.status), `status ${o.status}`), is(o.headers.location === url, `location ${o.headers.location}, expected ${url}`));
const proxied = (o, locale, path) =>
  all(is(o.headers["x-proxy-locale"] === locale, `proxy locale ${o.headers["x-proxy-locale"]}, expected ${locale}`), is(o.headers["x-proxy-path"] === path, `proxy path ${o.headers["x-proxy-path"]}, expected ${path}`));
const json = (o) => (typeof o.body === "string" ? (() => { try { return JSON.parse(o.body); } catch { return null; } })() : o.body);

const scenarios = {};
const add = (name, request, expect) => {
  scenarios[name] = { kind: "compare", run: (base) => observe(base, typeof request === "string" ? { path: request } : request), expect };
};
const lang = (accept, extra = {}) => ({ "accept-language": accept, ...extra });

if (variant === "default") {
  // The root: locale detection redirects whatever router serves "/"; the
  // App Router home under another locale is a 404 (next start).
  add("root", "/", (o) => all(status(o, 200), title(o, "app-home")));
  add("root-default-prefix", "/en", (o) => all(status(o, 200), title(o, "app-home")));
  add("root-other-locale", "/fr", notFound);
  add("root-accept-language", { path: "/", headers: lang("fr-FR,fr;q=0.9") }, (o) => located(o, "/fr"));
  add("root-accept-language-default", { path: "/", headers: lang("en-US,en;q=0.9") }, (o) => all(status(o, 200), title(o, "app-home")));
  add("root-cookie", { path: "/", headers: { cookie: "NEXT_LOCALE=de" } }, (o) => located(o, "/de"));
  add("root-cookie-beats-header", { path: "/", headers: lang("fr", { cookie: "NEXT_LOCALE=de" }) }, (o) => located(o, "/de"));
  add("root-unknown-language", { path: "/", headers: lang("xx") }, (o) => all(status(o, 200), title(o, "app-home")));
  add("root-trailing-slash", "/de/", (o) => located(o, "/de"));
  // Static App Router routes: default locale only.
  add("app-static", "/about", (o) => all(status(o, 200), title(o, "app-about"), proxied(o, "en", "/about")));
  add("app-static-default-prefix", "/en/about", (o) => all(status(o, 200), title(o, "app-about")));
  add("app-static-other-locale", "/fr/about", (o) => all(notFound(o), proxied(o, "fr", "/about")));
  add("app-static-config-header", "/about", (o) => is(o.headers["x-config-about"] === "1", "config header"));
  add("app-static-rsc", { path: "/about", headers: { rsc: "1" } }, (o) => status(o, 307));
  add("app-static-rsc-other-locale", { path: "/fr/about", headers: { rsc: "1" } }, () => null);
  // A segment named like a locale is reachable only under the default
  // locale's prefix.
  add("locale-named-segment", "/en/fr", (o) => all(status(o, 200), title(o, "app-fr-segment")));
  // Dynamic App Router routes: only when the URL names no locale; the
  // scan then goes on to the Pages Router's /[section]/[slug].
  add("app-dynamic", { path: "/blog/x", headers: { "x-user": "u-1" } }, (o) => all(status(o, 200), title(o, "app-blog"), is(o.body.info === "x|u-1", `info ${o.body.info}`)));
  const section = (locale, slug) => (o) => all(status(o, 200), title(o, "pages-section"), is(o.body.info === `${locale}|blog|${slug}`, `info ${o.body.info}`));
  add("app-dynamic-default-prefix", "/en/blog/x", section("en", "x"));
  add("app-dynamic-other-locale", "/fr/blog/x", section("fr", "x"));
  add("pages-dynamic", "/fr/other/y", (o) => all(status(o, 200), is(o.body.info === "fr|other|y", `info ${o.body.info}`)));
  // An App Router dynamic route under a locale-named segment is never
  // reached: next start finds no page for it and stops the scan.
  add("locale-named-dynamic", "/de/x", notFound);
  add("locale-named-dynamic-prefixed", "/en/de/x", notFound);
  add("locale-named-dynamic-twice", "/de/de/x", notFound);
  // Encoded paths: an App Router route under another locale stays not
  // found (and uncached), under the default locale it is the encoded
  // 404 (cached).
  add("encoded-app-other-locale", "/fr/%61bout", (o) => all(notFound(o), is(/no-store/.test(o.headers["cache-control"] ?? ""), `cache-control ${o.headers["cache-control"]}`)));
  add("encoded-app-default-locale", "/en/%61bout", notFound);
  add("app-dynamic-rsc-other-locale", { path: "/fr/blog/x", headers: { rsc: "1" } }, () => null);
  // App Router route handlers.
  add("app-handler", "/app-api", (o) => all(status(o, 200), is(json(o)?.router === "app", "handler")));
  // Internal query keys (nxtP*, nxtI*) sent by a client are not params:
  // an App page, a localized Pages route and an App route handler. (Next
  // routes /<locale>/app-api/7 to the Pages catch-all, so the handler is
  // probed without a locale.)
  add("internal-param-app-page", { path: "/blog/x?nxtPslug=evil&nxtIslug=evil", headers: { "x-user": "u-1" } }, (o) => all(status(o, 200), is(o.body.info === "x|u-1", `info ${o.body.info}`)));
  add("internal-param-pages-locale", "/fr/blog/x?nxtPslug=evil&nxtPsection=evil", section("fr", "x"));
  add("internal-param-app-handler", "/app-api/7?nxtPid=999&nxtIid=998", (o) => all(status(o, 200), is(json(o)?.id === "7", `id ${json(o)?.id}`)));
  add("app-handler-default-prefix", "/en/app-api", (o) => all(status(o, 200), is(json(o)?.url === "/app-api", "url")));
  add("app-handler-other-locale", "/fr/app-api", notFound);
  add("app-static-handler", "/static-handler", (o) => status(o, 200));
  add("app-static-handler-other-locale", "/fr/static-handler", notFound);
  add("app-api-handler", "/api/app-hello", (o) => all(status(o, 200), is(json(o)?.api === true, "api")));
  add("app-api-handler-locale", "/fr/api/app-hello", notFound);
  add("app-api-handler-default-locale", "/en/api/app-hello", notFound);
  // Pages Router routes: every locale.
  add("pages-ssr", { path: "/pages-ssr", headers: { "x-user": "u-2" } }, (o) => all(status(o, 200), title(o, "pages-ssr"), is(o.body.info === "en|u-2", `info ${o.body.info}`)));
  add("pages-ssr-locale", "/fr/pages-ssr", (o) => all(status(o, 200), is(o.body.info === "fr|", `info ${o.body.info}`), proxied(o, "fr", "/pages-ssr")));
  add("pages-static", "/pages-static", (o) => all(status(o, 200), is(o.body.info === "en", `info ${o.body.info}`)));
  add("pages-static-locale", "/de/pages-static", (o) => all(status(o, 200), is(o.body.info === "de", `info ${o.body.info}`)));
  add("pages-api", "/api/pages-hello", (o) => all(status(o, 200), is(json(o)?.router === "pages", "api")));
  add("pages-api-locale", "/fr/api/pages-hello", notFound);
  // Not found: the App Router not-found page for every locale.
  add("unmatched", "/nope", notFound);
  add("unmatched-locale", "/fr/nope", (o) => all(notFound(o), proxied(o, "fr", "/nope")));
  // next.config rules.
  add("config-redirect", "/old-about", (o) => located(o, "/about"));
  add("config-redirect-locale", "/fr/old-about", () => null);
  add("rewrite-to-app-dynamic", "/rw-blog/y", (o) => all(status(o, 200), title(o, "app-blog")));
  add("rewrite-to-app-dynamic-locale", "/fr/rw-blog/y", section("fr", "y"));
  add("rewrite-to-pages", "/rw-pages", (o) => all(status(o, 200), title(o, "pages-ssr")));
  add("rewrite-to-pages-locale", "/fr/rw-pages", (o) => all(status(o, 200), is(o.body.info === "fr|", `info ${o.body.info}`)));
  // The proxy protects both routers' pages under every locale.
  add("proxy-app-anon", "/secret-app", (o) => all(located(o, "/about"), is(!JSON.stringify(o.body).includes("top-secret"), "no secret")));
  add("proxy-app-anon-locale", "/fr/secret-app", (o) => all(located(o, "/fr/about"), is(!JSON.stringify(o.body).includes("top-secret"), "no secret")));
  add("proxy-pages-anon", "/secret-pages", (o) => all(located(o, "/about"), is(!JSON.stringify(o.body).includes("top-secret"), "no secret")));
  add("proxy-pages-anon-locale", "/de/secret-pages", (o) => is(!JSON.stringify(o.body).includes("top-secret"), "no secret"));
  add("proxy-app-session", { path: "/secret-app", headers: { cookie: "session=1" } }, (o) => all(status(o, 200), title(o, "secret-app")));
  add("proxy-app-session-locale", { path: "/fr/secret-app", headers: { cookie: "session=1" } }, notFound);
  add("proxy-pages-session-locale", { path: "/de/secret-pages", headers: { cookie: "session=1" } }, (o) => all(status(o, 200), is(o.body.info === "top-secret|de", `info ${o.body.info}`)));
  // Locale prefixes in other spellings.
  add("locale-uppercase", "/FR/about", () => null);
  add("locale-encoded", "/%66r/about", () => null);
  add("locale-double", "/fr/en/about", () => null);
  // Pages Router data routes keep working beside the App Router.
  scenarios["pages-data-locale"] = {
    kind: "compare",
    run: async (base) => {
      const html = await (await fetch(`${base}/fr/pages-ssr`)).text();
      const buildId = /"buildId":"([^"]+)"/.exec(html)?.[1];
      return observe(base, { path: `/_next/data/${buildId}/fr/pages-ssr.json`, headers: { "x-nextjs-data": "1" } });
    },
    expect: (o) => all(status(o, 200), is(json(o)?.pageProps?.locale === "fr", "data locale")),
  };
}

if (variant === "domains") {
  const host = (h, extra = {}) => ({ raw: true, headers: { host: h, ...extra } });
  add("domain-en-app-static", { path: "/about", ...host("example.com") }, (o) => all(status(o, 200), title(o, "app-about")));
  // On a domain whose default locale is not the config's default, static
  // App Router routes are not found and dynamic ones are (next start).
  add("domain-fr-app-static", { path: "/about", ...host("example.fr") }, notFound);
  add("domain-fr-app-dynamic", { path: "/blog/z", ...host("example.fr") }, (o) => all(status(o, 200), title(o, "app-blog")));
  add("domain-fr-app-root", { path: "/", ...host("example.fr") }, () => null);
  add("domain-fr-pages", { path: "/pages-ssr", ...host("example.fr") }, (o) => all(status(o, 200), is(o.body.info === "fr|", `info ${o.body.info}`)));
  add("domain-fr-en-prefix-app", { path: "/en/about", ...host("example.fr") }, (o) => all(status(o, 200), title(o, "app-about")));
  add("domain-fr-handler", { path: "/app-api", ...host("example.fr") }, () => null);
  add("domain-en-root-fr-language", { path: "/", ...host("example.com", { "accept-language": "fr" }) }, () => null);
  add("domain-unknown-host", { path: "/about", ...host("elsewhere.test") }, (o) => all(status(o, 200), title(o, "app-about")));
}

if (variant === "base-path-slash") {
  // The same application under basePath "/base" with trailingSlash: the
  // locale prefix sits after the basePath, every path gains a slash (308
  // without it), and the i18n/App Router rules above must hold the same
  // way. Compared with next start; asserted only where the outcome is
  // certain (no server error, no protected content without a session).
  const ok = (o) => is(o.status < 500, `status ${o.status}`);
  const noSecret = (o) => all(ok(o), is(!JSON.stringify(o.body).includes("top-secret"), "no secret"));
  const paths = [
    "/base", "/base/", "/base/en/", "/base/fr/", "/base/fr", "/base/de/",
    "/base/about", "/base/about/", "/base/en/about/", "/base/fr/about/",
    "/base/blog/x/", "/base/en/blog/x/", "/base/fr/blog/x/", "/base/fr/other/y/",
    "/base/pages-ssr/", "/base/fr/pages-ssr/", "/base/de/pages-static/", "/base/pages-static",
    "/base/app-api/", "/base/fr/app-api/", "/base/static-handler/",
    "/base/api/app-hello", "/base/api/app-hello/", "/base/api/pages-hello/", "/base/fr/api/pages-hello/",
    "/base/nope/", "/base/fr/nope/", "/base/old-about/", "/base/fr/old-about/",
    "/base/rw-blog/y/", "/base/fr/rw-blog/y/", "/base/rw-pages/", "/base/fr/rw-pages/",
    "/about", "/about/", "/fr/about/", "/base/FR/about/", "/base/%66r/about/",
  ];
  for (const p of paths) add(`bps${p.replaceAll("/", "-").replaceAll("%", "pct")}`, p, ok);
  add("bps-root-accept-language", { path: "/base/", headers: lang("fr-FR,fr;q=0.9") }, ok);
  add("bps-root-cookie", { path: "/base/", headers: { cookie: "NEXT_LOCALE=de" } }, ok);
  add("bps-app-static-rsc", { path: "/base/about/", headers: { rsc: "1" } }, ok);
  add("bps-app-dynamic-rsc-other-locale", { path: "/base/fr/blog/x/", headers: { rsc: "1" } }, ok);
  add("bps-secret-app-anon", "/base/secret-app/", noSecret);
  add("bps-secret-app-anon-locale", "/base/fr/secret-app/", noSecret);
  add("bps-secret-pages-anon", "/base/secret-pages/", noSecret);
  // Recorded from next start 16.4.6: under another locale the proxy's
  // request.nextUrl.pathname keeps the basePath and the locale
  // ("/base/de/secret-pages/"), so the fixture's startsWith("/secret")
  // check does not fire and the page is served without a session. NextRS
  // must do exactly the same (compared); see docs/security.md.
  add("bps-secret-pages-anon-locale", "/base/de/secret-pages/", (o) => all(ok(o), is(o.headers["x-proxy-path"] === "/base/de/secret-pages/", `proxy path ${o.headers["x-proxy-path"]}`)));
  add("bps-secret-app-session", { path: "/base/secret-app/", headers: { cookie: "session=1" } }, ok);
  add("bps-secret-pages-session-locale", { path: "/base/de/secret-pages/", headers: { cookie: "session=1" } }, ok);
  scenarios["bps-pages-data-locale"] = {
    kind: "compare",
    run: async (base) => {
      const html = await (await fetch(`${base}/base/fr/pages-ssr/`)).text();
      const buildId = /"buildId":"([^"]+)"/.exec(html)?.[1];
      return observe(base, { path: `/base/_next/data/${buildId}/fr/pages-ssr.json`, headers: { "x-nextjs-data": "1" } });
    },
    expect: (o) => all(status(o, 200), is(json(o)?.pageProps?.locale === "fr", "data locale")),
  };
}

if (variant === "single-locale") {
  // Next.js advisory CVE-2026-64642 concerns the proxy in App Router builds
  // with a single locale. NextRS implements locale routing itself, so a
  // request battery is compared with next start here. No anonymous variant
  // of a /secret-* path may serve the secret, whatever the encoding,
  // prefix, data or RSC form; a variant may be redirected, not found, or
  // served by another (non-secret) route, as next start does. The whole
  // response body is searched, RSC payloads included (observe summarizes
  // those), and an RSC request's _rsc redirect is followed.
  const bodyText = (base, { path, headers = {} }) =>
    new Promise((resolve, reject) => {
      const url = new URL(base);
      const req = http.request({ host: url.hostname, port: url.port, path, headers, agent: false }, (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => resolve(Buffer.concat(chunks).toString("latin1")));
      });
      req.on("error", reject);
      req.end();
    });
  let buildId;
  const id = async (base) => {
    const html = await (await fetch(`${base}/pages-ssr`)).text();
    const found = /"buildId":"([^"]+)"/.exec(html)?.[1];
    if (!found) throw new Error("no buildId in /pages-ssr: the data-route probes would test nothing");
    return found;
  };
  const probe = (name, request, expect) => {
    scenarios[name] = {
      kind: "compare",
      run: async (base) => {
        buildId ??= await id(base);
        let r = typeof request === "function" ? request(buildId) : request;
        let o = await observe(base, { ...r, raw: true });
        // Next answers an RSC request without _rsc with a redirect to the
        // URL that has it: follow it once, with the same headers.
        if (r.headers?.rsc && o.status === 307 && /[?&]_rsc/.test(o.headers.location ?? "")) {
          r = { ...r, path: new URL(o.headers.location, base).pathname + new URL(o.headers.location, base).search };
          o = await observe(base, { ...r, raw: true });
          o.followedRsc = true;
        }
        const text = await bodyText(base, r);
        o.leaked = text.includes("top-secret");
        // Page props in a data (JSON) response; an HTML page embeds its own
        // in __NEXT_DATA__, which the leak check already covers.
        o.pageProps = /json/.test(o.headers["content-type"] ?? "") && text.includes('"pageProps"');
        return o;
      },
      expect,
    };
  };
  const protectedAnon = (o) =>
    all(
      is(o.leaked === false, "the secret was served"),
      is(o.pageProps === false || o.status !== 200, "a data route returned page props"),
      is([200, 307, 308, 404].includes(o.status), `status ${o.status}`),
      is(!(o.status === 200 && /^secret/.test(o.body?.title ?? "")), `secret page ${o.body?.title} rendered`),
    );
  const rsc = { rsc: "1" };
  const prefetch = { rsc: "1", "next-router-prefetch": "1", "next-router-segment-prefetch": "/_tree" };
  for (const [name, path, headers] of [
    ["sl-app", "/secret-app"],
    ["sl-app-default-prefix", "/en/secret-app"],
    ["sl-app-upper-locale", "/EN/secret-app"],
    ["sl-app-dot-segment", "/en/./secret-app"],
    ["sl-app-encoded-locale", "/%65n/secret-app"],
    ["sl-app-encoded-path", "/%73ecret-app"],
    ["sl-app-trailing-slash", "/en/secret-app/"],
    ["sl-app-item", "/secret-app/1"],
    ["sl-app-item-default-prefix", "/en/secret-app/1"],
    ["sl-app-item-encoded", "/en/%73ecret-app/1"],
    ["sl-app-item-param-injection", "/secret-app/1?nxtPid=2"],
    ["sl-app-rsc", "/secret-app", rsc],
    ["sl-app-rsc-default-prefix", "/en/secret-app", rsc],
    ["sl-app-item-rsc", "/en/secret-app/1", rsc],
    ["sl-app-prefetch-segment", "/secret-app", prefetch],
    ["sl-app-data-header", "/secret-app", { "x-nextjs-data": "1" }],
    ["sl-pages", "/secret-pages"],
    ["sl-pages-default-prefix", "/en/secret-pages"],
  ]) {
    probe(name, { path, headers }, protectedAnon);
  }
  probe("sl-pages-data", (b) => ({ path: `/_next/data/${b}/secret-pages.json`, headers: { "x-nextjs-data": "1" } }), protectedAnon);
  probe("sl-pages-data-locale", (b) => ({ path: `/_next/data/${b}/en/secret-pages.json`, headers: { "x-nextjs-data": "1" } }), protectedAnon);
  probe("sl-app-data-route", (b) => ({ path: `/_next/data/${b}/en/secret-app.json`, headers: { "x-nextjs-data": "1" } }), protectedAnon);
  // Controls: the routes exist and the session opens them.
  probe("sl-app-session", { path: "/secret-app", headers: { cookie: "session=1" } }, (o) => all(status(o, 200), title(o, "secret-app")));
  probe("sl-app-item-session", { path: "/secret-app/1", headers: { cookie: "session=1" } }, (o) => all(status(o, 200), title(o, "secret-app-item")));
  probe("sl-app-item-param-injection-session", { path: "/secret-app/1?nxtPid=2&nxtIid=2", headers: { cookie: "session=1" } }, (o) => all(status(o, 200), is(o.body?.info === "top-secret|1", `info ${o.body?.info}`)));
  probe("sl-app-rsc-session", { path: "/secret-app", headers: { rsc: "1", cookie: "session=1" } }, (o) => all(is(o.followedRsc === true, "no _rsc redirect followed"), is(o.leaked === true, "control: the RSC payload carries the secret")));
  probe("sl-pages-data-session", (b) => ({ path: `/_next/data/${b}/secret-pages.json`, headers: { "x-nextjs-data": "1", cookie: "session=1" } }), (o) => all(status(o, 200), is(o.pageProps === true, "control: the data route returns page props")));
  probe("sl-pages-session", { path: "/secret-pages", headers: { cookie: "session=1" } }, (o) => all(status(o, 200), is(o.leaked === true, "control: the secret page renders")));
  add("sl-root", "/", (o) => all(status(o, 200), title(o, "app-home")));
  add("sl-root-locale", "/en", (o) => all(status(o, 200), title(o, "app-home")));
}

const failures = await runScenarios(`i18n-app-${variant}`, scenarios, { baseline: args.baseline, candidate: args.candidate, json: args.json, only });
process.exit(failures ? 1 : 0);
