// Interception routes in Chromium (fixtures/next-intercept), run against
// next start (the baseline) and nextrs (the candidate): soft navigation
// into a modal, the same URL loaded directly and refreshed, back and
// forward through an interception, closing the modal, a nested slot, a
// catch-all, interception from nested layouts and a marker on a dynamic
// segment. Each scenario returns what a user observes (URL and the
// fixture's visible marked elements) and the two servers must agree; each
// also states the expected outcome, so two servers agreeing on a wrong
// answer fail too.
//
//   node tests/browser/intercept.mjs --baseline URL --candidate URL [--base-path /base] [--json out.json] [--only a,b]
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
  console.error("usage: intercept.mjs --baseline URL --candidate URL [--json FILE] [--only a,b]");
  process.exit(2);
}
const only = args.only ? new Set(args.only.split(",")) : null;
const basePath = args["base-path"] ?? "";
const TIMEOUT = 15_000;
const MARKERS = [
  "gallery", "feed", "shop", "deep", "team",
  "photo-page", "photo-modal", "feed-photo", "shop-photo", "deep-photo",
  "docs-page", "docs-modal", "item-page", "panel-item", "panel-default",
  "member-page", "member-modal",
];

// The URL without the basePath, so every build is observed alike.
const strip = (pathname) => (basePath && pathname.startsWith(basePath) ? pathname.slice(basePath.length) || "/" : pathname);
const pathOf = (page) => {
  const url = new URL(page.url());
  return `${strip(url.pathname)}${url.search}`;
};

// The marked elements on the page, with their data attributes.
const visible = (page) =>
  page.evaluate((markers) => {
    const out = [];
    for (const id of markers) {
      const el = document.getElementById(id);
      if (!el) continue;
      const extra = el.dataset.id ?? el.dataset.slug;
      out.push(extra === undefined ? id : `${id}:${extra}`);
    }
    return out;
  }, MARKERS);

async function waitFor(page, selector) {
  await page.locator(selector).first().waitFor({ state: "attached", timeout: TIMEOUT });
}
async function waitGone(page, selector) {
  await page.locator(selector).first().waitFor({ state: "detached", timeout: TIMEOUT });
}
// Clicks a link and waits for the URL and an element of the new view.
async function navigate(page, linkId, url, selector) {
  await waitFor(page, `#${linkId}`);
  await page.click(`#${linkId}`);
  await page.waitForURL((u) => `${strip(u.pathname)}${u.search}` === url, { timeout: TIMEOUT });
  await waitFor(page, selector);
}
async function snapshot(page) {
  // Let a late render (a slot updated after the URL) settle.
  await page.waitForTimeout(150);
  return { url: pathOf(page), visible: await visible(page) };
}

const has = (o, ...ms) => ms.every((m) => o.visible.includes(m));
const lacks = (o, ...ms) => ms.every((m) => !o.visible.some((v) => v === m || v.startsWith(`${m}:`)));
const expect = (cond, what) => (cond ? null : what);

const scenarios = {
  "soft-nav-opens-modal": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/`);
      await waitFor(page, "#gallery");
      await navigate(page, "root-photo-1", "/photo/1", "#photo-modal");
      return snapshot(page);
    },
    expect: (o) => expect(o.url === "/photo/1" && has(o, "gallery", "photo-modal:1") && lacks(o, "photo-page"), "modal over the gallery"),
  },
  "soft-nav-modal-on-demand": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/`);
      await waitFor(page, "#gallery");
      await navigate(page, "root-photo-3", "/photo/3", "#photo-modal");
      return snapshot(page);
    },
    expect: (o) => expect(has(o, "gallery", "photo-modal:3") && lacks(o, "photo-page"), "modal 3 over the gallery"),
  },
  "direct-url-full-page": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/photo/2`);
      await waitFor(page, "#photo-page");
      return snapshot(page);
    },
    expect: (o) => expect(has(o, "photo-page:2") && lacks(o, "photo-modal", "gallery"), "full page"),
  },
  "refresh-after-modal": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/`);
      await waitFor(page, "#gallery");
      await navigate(page, "root-photo-1", "/photo/1", "#photo-modal");
      await page.reload();
      await waitFor(page, "#photo-page");
      return snapshot(page);
    },
    expect: (o) => expect(o.url === "/photo/1" && has(o, "photo-page:1") && lacks(o, "photo-modal", "gallery"), "full page after reload"),
  },
  "back-and-forward": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/`);
      await waitFor(page, "#gallery");
      await navigate(page, "root-photo-2", "/photo/2", "#photo-modal");
      await page.goBack();
      await page.waitForURL((u) => strip(u.pathname) === "/", { timeout: TIMEOUT });
      await waitGone(page, "#photo-modal");
      const back = await snapshot(page);
      await page.goForward();
      await page.waitForURL((u) => strip(u.pathname) === "/photo/2", { timeout: TIMEOUT });
      await waitFor(page, "#photo-modal");
      return { back, forward: await snapshot(page) };
    },
    expect: (o) =>
      expect(has(o.back, "gallery") && lacks(o.back, "photo-modal") && has(o.forward, "gallery", "photo-modal:2"), "history restores the interception"),
  },
  "close-modal": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/`);
      await waitFor(page, "#gallery");
      await navigate(page, "root-photo-1", "/photo/1", "#photo-modal");
      await page.click("#close");
      await page.waitForURL((u) => strip(u.pathname) === "/", { timeout: TIMEOUT });
      await waitGone(page, "#photo-modal");
      return snapshot(page);
    },
    expect: (o) => expect(o.url === "/" && has(o, "gallery") && lacks(o, "photo-modal"), "modal closed"),
  },
  "modal-then-other-route": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/`);
      await waitFor(page, "#gallery");
      await navigate(page, "root-photo-1", "/photo/1", "#photo-modal");
      await navigate(page, "nav-shop", "/shop/cat", "#shop");
      return snapshot(page);
    },
    // The modal slot keeps its last active state on soft navigation
    // (Next's parallel route behaviour); compared with next start.
    expect: (o) => expect(o.url === "/shop/cat" && has(o, "shop"), "shop page"),
  },
  "feed-intercepts-photo": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/feed`);
      await waitFor(page, "#feed");
      await page.click("#feed-photo-2");
      await page.waitForURL((u) => strip(u.pathname) === "/photo/2", { timeout: TIMEOUT });
      await page.waitForFunction(() => document.querySelector('[data-id="2"]'), null, { timeout: TIMEOUT });
      return snapshot(page);
    },
    expect: (o) => expect(o.url === "/photo/2" && lacks(o, "photo-page"), "intercepted from the feed"),
  },
  "nested-slot-panel": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/feed`);
      await waitFor(page, "#panel-default");
      await navigate(page, "feed-item-1", "/feed/item/1", "#panel-item");
      const soft = await snapshot(page);
      await page.reload();
      await waitFor(page, "#item-page");
      return { soft, reloaded: await snapshot(page) };
    },
    expect: (o) =>
      expect(
        has(o.soft, "feed", "panel-item:1") && lacks(o.soft, "item-page") && has(o.reloaded, "item-page:1", "panel-default"),
        "panel intercepted softly, full item page on reload",
      ),
  },
  "shop-intercepts-photo": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/shop/cat`);
      await waitFor(page, "#shop");
      await page.click("#shop-photo-3");
      await page.waitForURL((u) => strip(u.pathname) === "/photo/3", { timeout: TIMEOUT });
      await page.waitForFunction(() => document.querySelector('[data-id="3"]'), null, { timeout: TIMEOUT });
      return snapshot(page);
    },
    expect: (o) => expect(o.url === "/photo/3" && lacks(o, "photo-page"), "intercepted from the shop"),
  },
  "deep-intercepts-photo": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/deep/nested`);
      await waitFor(page, "#deep");
      await page.click("#deep-photo-4");
      await page.waitForURL((u) => strip(u.pathname) === "/photo/4", { timeout: TIMEOUT });
      await page.waitForFunction(() => document.querySelector('[data-id="4"]'), null, { timeout: TIMEOUT });
      return snapshot(page);
    },
    expect: (o) => expect(o.url === "/photo/4" && lacks(o, "photo-page"), "intercepted from deep"),
  },
  "catch-all-modal": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/`);
      await waitFor(page, "#gallery");
      await navigate(page, "root-docs", "/docs/guide/intro", "#docs-modal");
      const soft = await snapshot(page);
      await page.reload();
      await waitFor(page, "#docs-page");
      return { soft, reloaded: await snapshot(page) };
    },
    expect: (o) =>
      expect(has(o.soft, "gallery", "docs-modal:guide/intro") && has(o.reloaded, "docs-page:guide/intro") && lacks(o.reloaded, "docs-modal"), "catch-all modal"),
  },
  "dynamic-marker-modal": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/team`);
      await waitFor(page, "#team");
      await navigate(page, "team-alice", "/team/alice", "#member-modal");
      const soft = await snapshot(page);
      await page.reload();
      await waitFor(page, "#member-page");
      return { soft, reloaded: await snapshot(page) };
    },
    expect: (o) =>
      expect(has(o.soft, "team", "member-modal:alice") && lacks(o.soft, "member-page") && has(o.reloaded, "member-page:alice"), "member modal"),
  },
  "cross-layout-navigation": {
    async run(page, base) {
      await page.goto(`${base}${basePath}/feed`);
      await waitFor(page, "#feed");
      await navigate(page, "feed-item-2", "/feed/item/2", "#panel-item");
      await navigate(page, "nav-home", "/", "#gallery");
      await navigate(page, "root-photo-2", "/photo/2", "#photo-modal");
      return snapshot(page);
    },
    expect: (o) => expect(o.url === "/photo/2" && has(o, "gallery", "photo-modal:2"), "modal after crossing layouts"),
  },
};

async function runScenario(browser, name, base) {
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = [];
  const failedRsc = [];
  page.on("pageerror", (error) => errors.push(`pageerror: ${error.message}`));
  page.on("response", (response) => {
    if (response.request().headers().rsc === "1" && response.status() >= 400 && response.status() !== 404) {
      failedRsc.push(`${response.status()} ${new URL(response.url()).pathname}`);
    }
  });
  try {
    const observed = await scenarios[name].run(page, base);
    return { observed, errors, failedRsc };
  } catch (error) {
    return { failed: String(error?.message ?? error).split("\n")[0], errors, failedRsc, at: pathOf(page) };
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
