// Next's legacy i18n config with App Router and Pages Router routes in
// Chromium (fixtures/next-i18n-app), against next start (the baseline) and
// nextrs (the candidate): client navigation within the App Router, from
// it into the Pages Router, between Pages Router locales, from a Pages
// Router page under a locale to an App Router route, history and reload,
// and locale detection from the browser language and the NEXT_LOCALE
// cookie. Each scenario returns what a user sees (URL, title, info) and
// the two servers must agree; each also states the expected outcome.
//
//   node tests/browser/i18n-app.mjs --baseline URL --candidate URL [--json out.json] [--only a,b]
//
// Needs playwright-core (npm ci in tests/browser) and its Chromium build.
import { writeFileSync } from "node:fs";
import { chromium } from "playwright-core";

const args = Object.fromEntries(
  process.argv.slice(2).reduce((pairs, arg, i, all) => {
    if (arg.startsWith("--")) pairs.push([arg.slice(2), all[i + 1]]);
    return pairs;
  }, []),
);
const targets = { baseline: args.baseline, candidate: args.candidate };
if (!targets.baseline || !targets.candidate) {
  console.error("usage: i18n-app.mjs --baseline URL --candidate URL [--json FILE] [--only a,b]");
  process.exit(2);
}
const only = args.only ? new Set(args.only.split(",")) : null;
const TIMEOUT = 15_000;

const pathOf = (page) => {
  const url = new URL(page.url());
  return `${url.pathname}${url.search}`;
};
const text = async (page, selector) =>
  (await page.locator(selector).first().textContent({ timeout: TIMEOUT }).catch(() => null))?.trim() ?? null;

async function waitTitle(page, title) {
  const deadline = Date.now() + TIMEOUT;
  for (;;) {
    const got = await text(page, "#title");
    if (got === title) return;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${title} at ${pathOf(page)} (saw ${got})`);
    await page.waitForTimeout(50);
  }
}
async function view(page) {
  await page.waitForTimeout(100);
  return { url: pathOf(page), title: await text(page, "#title"), info: await text(page, "#info"), lang: await page.evaluate(() => document.documentElement.lang) };
}
async function click(page, id, title) {
  await page.locator(`#${id}`).waitFor({ timeout: TIMEOUT });
  await page.click(`#${id}`);
  await waitTitle(page, title);
  return view(page);
}

const expect = (cond, what) => (cond ? null : what);

const scenarios = {
  "app-soft-navigation": {
    async run(page, base) {
      await page.goto(`${base}/`);
      await waitTitle(page, "app-home");
      const about = await click(page, "to-about", "app-about");
      await page.goBack();
      await waitTitle(page, "app-home");
      const blog = await click(page, "to-blog", "app-blog");
      return { about, blog };
    },
    expect: (o) => expect(o.about.url === "/about" && o.blog.url === "/blog/hello" && o.blog.info === "hello|", "App Router navigation"),
  },
  "app-to-pages": {
    async run(page, base) {
      await page.goto(`${base}/`);
      await waitTitle(page, "app-home");
      const en = await click(page, "to-pages", "pages-ssr");
      await page.goBack();
      await waitTitle(page, "app-home");
      const fr = await click(page, "to-fr-pages", "pages-ssr");
      return { en, fr };
    },
    expect: (o) => expect(o.en.info === "en|" && o.fr.url === "/fr/pages-ssr" && o.fr.info === "fr|", "into the Pages Router"),
  },
  "pages-locale-switch": {
    async run(page, base) {
      await page.goto(`${base}/fr/pages-ssr`);
      await waitTitle(page, "pages-ssr");
      const de = await click(page, "to-de-static", "pages-static");
      await page.goBack();
      await waitTitle(page, "pages-ssr");
      const back = await view(page);
      await page.goForward();
      await waitTitle(page, "pages-static");
      const forward = await view(page);
      await page.reload();
      await waitTitle(page, "pages-static");
      return { de, back, forward, reloaded: await view(page) };
    },
    expect: (o) =>
      expect(o.de.url === "/de/pages-static" && o.de.info === "de" && o.back.info === "fr|" && o.forward.info === "de" && o.reloaded.info === "de", "locale switch"),
  },
  "pages-same-locale": {
    async run(page, base) {
      await page.goto(`${base}/fr/pages-ssr`);
      await waitTitle(page, "pages-ssr");
      return click(page, "to-static", "pages-static");
    },
    expect: (o) => expect(o.url === "/fr/pages-static" && o.info === "fr", "keeps the locale"),
  },
  // A Pages Router link to an App Router route under a non-default locale
  // ends at the App Router not-found page (next start).
  "pages-locale-to-app": {
    async run(page, base) {
      await page.goto(`${base}/fr/pages-ssr`);
      await waitTitle(page, "pages-ssr");
      await page.click("#to-app-about");
      await page.waitForFunction(() => !location.pathname.endsWith("/pages-ssr"), null, { timeout: TIMEOUT });
      await page.waitForFunction(() => document.querySelector("#title")?.textContent !== "pages-ssr", null, { timeout: TIMEOUT });
      return view(page);
    },
    expect: (o) => expect(o.url === "/fr/about" && o.title === "app-not-found", "App Router route under fr is not found"),
  },
  // A locale: false link to an App Router route, written without a locale,
  // from a page under fr: Next's client resolves it under the current
  // locale, where next start skips the App Router route and the Pages
  // Router's /[section]/[slug] answers.
  "pages-to-app-without-locale": {
    async run(page, base) {
      await page.goto(`${base}/fr/pages-ssr`);
      await waitTitle(page, "pages-ssr");
      await page.click("#to-app-blog");
      await page.waitForFunction(() => document.querySelector("#title")?.textContent !== "pages-ssr", null, { timeout: TIMEOUT });
      return view(page);
    },
    expect: (o) => expect(o.url === "/fr/blog/from-pages" && o.title === "pages-section" && o.info === "fr|blog|from-pages", "the Pages Router route under fr"),
  },
  // Next matches the browser's language list against the locales as
  // sent: `fr` selects fr (a redirect to /fr, where the App Router home is
  // not found), a lone `fr-FR` (Chromium's whole list for that locale)
  // selects nothing (next start).
  "browser-language": {
    context: { locale: "fr" },
    async run(page, base) {
      await page.goto(`${base}/`);
      await page.waitForFunction(() => document.querySelector("#title"), null, { timeout: TIMEOUT });
      return view(page);
    },
    expect: (o) => expect(o.url === "/fr" && o.title === "app-not-found", "detected fr, App Router home not found under it"),
  },
  "browser-language-region-only": {
    context: { locale: "fr-FR" },
    async run(page, base) {
      await page.goto(`${base}/`);
      await waitTitle(page, "app-home");
      return view(page);
    },
    expect: (o) => expect(o.url === "/" && o.title === "app-home", "fr-FR alone selects no locale"),
  },
  "locale-cookie": {
    async run(page, base, context) {
      await context.addCookies([{ name: "NEXT_LOCALE", value: "de", url: base }]);
      await page.goto(`${base}/`);
      await page.waitForFunction(() => document.querySelector("#title"), null, { timeout: TIMEOUT });
      const root = await view(page);
      await page.goto(`${base}/pages-ssr`);
      await waitTitle(page, "pages-ssr");
      return { root, pages: await view(page) };
    },
    expect: (o) => expect(o.root.url === "/de" && o.pages.info === "en|", "cookie redirects the root only"),
  },
};

async function runScenario(browser, name, base) {
  const context = await browser.newContext(scenarios[name].context ?? {});
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(`pageerror: ${error.message}`));
  try {
    const observed = await scenarios[name].run(page, base, context);
    return { observed, errors };
  } catch (error) {
    return { failed: String(error?.message ?? error).split("\n")[0], errors, at: pathOf(page) };
  } finally {
    await context.close();
  }
}

const browser = await chromium.launch({ headless: true });
const results = [];
let failures = 0;
for (const name of Object.keys(scenarios)) {
  if (only && !only.has(name)) continue;
  const baseline = await runScenario(browser, name, targets.baseline);
  const candidate = await runScenario(browser, name, targets.candidate);
  const same = JSON.stringify(baseline) === JSON.stringify(candidate);
  const oracle = baseline.failed ? baseline.failed : scenarios[name].expect(baseline.observed);
  const verdict = baseline.failed ? "BASELINE-FAILED" : oracle ? "ORACLE-FAIL" : same ? "PASS" : "DIFF";
  if (verdict !== "PASS") failures++;
  results.push({ name, verdict, oracle, baseline, candidate });
  console.log(`${verdict.padEnd(15)} ${name}`);
  if (verdict !== "PASS") {
    if (oracle) console.log(`  expected: ${oracle}`);
    console.log(`  baseline:  ${JSON.stringify(baseline).slice(0, 1500)}`);
    console.log(`  candidate: ${JSON.stringify(candidate).slice(0, 1500)}`);
  }
}
await browser.close();
if (args.json) writeFileSync(args.json, JSON.stringify({ results }, null, 2));
console.log(`${results.length - failures}/${results.length} scenarios equal`);
process.exit(failures ? 1 : 0);
