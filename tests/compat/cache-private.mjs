// "use cache: private" and "use cache: remote" (fixtures/next-cache-components,
// app/private and app/remote), compared between next start and NextRS and
// asserted. A private cached function may read cookies() and headers(); in
// production next start keeps its result in the request's resume data
// cache only, never in a cache handler, so it is executed for every request
// (and deduplicated within one) and no other user can receive it. NextRS's
// shared store must never hold such a result: --cache-dir DIR makes the
// suite scan NextRS's persisted cache for every identity it used (raw and
// base64-encoded), which must not appear.
//
//   node tests/compat/cache-private.mjs --baseline URL --candidate URL --upstream URL \
//        [--cache-dir DIR] [--json FILE] [--only a,b]
//
// Every scenario uses identities and tags unique to the server and run, so
// upstream hit counts (one per execution) are each server's own.
import { mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { randomBytes } from "node:crypto";

const args = Object.fromEntries(
  process.argv.slice(2).reduce((pairs, arg, i, all) => {
    if (arg.startsWith("--")) pairs.push([arg.slice(2), all[i + 1]]);
    return pairs;
  }, []),
);
const { baseline, candidate, upstream } = args;
const only = args.only ? new Set(args.only.split(",")) : null;
const run = `${Date.now().toString(36)}${randomBytes(2).toString("hex")}`;
const identities = new Set();
// Stored on purpose ("use cache: remote" values): the scan must find them,
// or it would not see the store's entries at all (a positive control).
const controls = new Set();
// An identity without the run and server parts, for comparison.
const role = (side) => (u) => u.replace(`-${run}-${side}`, "");

const hits = async (key) => (await (await fetch(`${upstream}/hits?key=${encodeURIComponent(key)}`)).json()).hits;

// One page view (or RSC request) as `user`: what the private function
// returned, from the last (resolved) occurrence in HTML or Flight data.
async function view(base, { user, via, tag, rsc, prefetch }) {
  if (user) identities.add(user);
  if (via) identities.add(via);
  const headers = {};
  if (user) headers.cookie = `user=${user}`;
  if (via) headers["x-user"] = via;
  if (rsc) headers.rsc = "1";
  if (prefetch) headers["next-router-prefetch"] = prefetch;
  let path = `/private?tag=${tag}`;
  let response = await fetch(`${base}${path}`, { headers, redirect: "manual" });
  if (response.status === 307) {
    path = response.headers.get("location");
    await response.text();
    response = await fetch(`${base}${path}`, { headers, redirect: "manual" });
  }
  const body = await response.text();
  const values = [...body.matchAll(/user=([\w-]+) via=([\w-]*) tag=([\w-]+) hit=(\d+) at=(\d+)/g)].map((m) => ({ user: m[1], via: m[2], tag: m[3] }));
  const users = [...new Set(values.map((v) => v.user))];
  const vias = [...new Set(values.map((v) => v.via))];
  const same = [...body.matchAll(/same=(true|false)/g)].map((m) => m[1]);
  return { status: response.status, users, vias, same: [...new Set(same)], type: (response.headers.get("content-type") ?? "").split(";")[0] };
}

const scenarios = {};
const compare = (name, fn, expect) => (scenarios[name] = { fn, expect });

compare(
  "private-runs-per-request",
  async (base, side) => {
    const user = `alice-${run}-${side}`;
    const tag = `seq-${run}-${side}`;
    const views = [];
    for (let i = 0; i < 3; i++) views.push(await view(base, { user, via: `h-${user}`, tag }));
    return {
      statuses: views.map((v) => v.status),
      own: views.every((v) => v.users.length === 1 && v.users[0] === user && v.vias[0] === `h-${user}`),
      dedupedInRequest: views.every((v) => v.same.length === 1 && v.same[0] === "true"),
      executions: await hits(`cc-private-${user}-${tag}`),
    };
  },
  (o) => o.own && o.dedupedInRequest && o.executions === 3 && o.statuses.every((s) => s === 200),
);

compare(
  "private-concurrent-users",
  async (base, side) => {
    const tag = `conc-${run}-${side}`;
    const jobs = [];
    for (let u = 0; u < 40; u++) {
      const user = `u${u}-${run}-${side}`;
      for (let r = 0; r < 4; r++) jobs.push(view(base, { user, via: `h-${user}`, tag }).then((v) => ({ v, user })));
    }
    const done = await Promise.all(jobs);
    let executions = 0;
    for (let u = 0; u < 40; u++) executions += await hits(`cc-private-u${u}-${run}-${side}-${tag}`);
    return {
      requests: done.length,
      allOwn: done.every(({ v, user }) => v.status === 200 && v.users.length === 1 && v.users[0] === user && v.vias[0] === `h-${user}`),
      executions,
    };
  },
  (o) => o.allOwn && o.executions === o.requests,
);

compare(
  "private-anonymous-after-user",
  async (base, side) => {
    const user = `carol-${run}-${side}`;
    const tag = `anon-${run}-${side}`;
    const first = await view(base, { user, tag });
    const anonymous = await view(base, { tag });
    return { first: first.users.map(role(side)), anonymous: anonymous.users };
  },
  (o) => o.anonymous.length === 1 && o.anonymous[0] === "anonymous",
);

// Soft navigation and runtime prefetches (next-router-prefetch: 2) render
// privately too and are never stored for another request.
for (const [name, extra] of [["rsc", {}], ["runtime-prefetch", { prefetch: "2" }]]) {
  compare(
    `private-${name}`,
    async (base, side) => {
      const tag = `${name}-${run}-${side}`;
      const a = `dave-${run}-${side}`;
      const b = `erin-${run}-${side}`;
      const va = await view(base, { user: a, tag, rsc: true, ...extra });
      const vb = await view(base, { user: b, tag, rsc: true, ...extra });
      const vn = await view(base, { tag, rsc: true, ...extra });
      return {
        types: [va.type, vb.type, vn.type],
        a: va.users.map(role(side)),
        b: vb.users.map(role(side)),
        none: vn.users.map(role(side)),
        executions: (await hits(`cc-private-${a}-${tag}`)) + (await hits(`cc-private-${b}-${tag}`)),
      };
    },
    (o) => o.a.join() === "dave" && o.b.join() === "erin" && o.none.join() === "anonymous" && o.executions === 2,
  );
}

compare(
  "remote-is-cached",
  async (base, side) => {
    const key = `rk-${run}-${side}`;
    if (side === "c") controls.add(key);
    const read = async () => /key=[\w-]+ hit=(\d+) at=(\d+)/.exec(await (await fetch(`${base}/remote?key=${key}`)).text())?.[2];
    const ats = [await read(), await read(), await read()];
    return { sameEntry: ats.every((a) => a && a === ats[0]), executions: await hits(`cc-remote-${key}`) };
  },
  (o) => o.sameEntry && o.executions === 1,
);

// Walks NextRS's cache directory for every identity the scenarios used.
function scan(dir, ids) {
  const needles = [];
  for (const id of ids) {
    needles.push(id);
    // The value inside a base64-encoded entry, at each byte alignment:
    // the characters whose six bits all come from the identity's bytes.
    for (let pad = 0; pad < 3; pad++) {
      const encoded = Buffer.from("x".repeat(pad) + id + "xxx").toString("base64");
      let needle = "";
      for (let k = 0; k < encoded.length; k++) {
        const first = Math.floor((6 * k) / 8);
        const last = Math.floor((6 * k + 5) / 8);
        if (first >= pad && last < pad + Buffer.byteLength(id)) needle += encoded[k];
      }
      needles.push(needle);
    }
  }
  const found = [];
  const walk = (d) => {
    for (const name of readdirSync(d)) {
      const p = join(d, name);
      if (statSync(p).isDirectory()) walk(p);
      else {
        const text = readFileSync(p).toString("latin1");
        for (const n of needles) if (n.length >= 8 && text.includes(n)) found.push(`${p}: ${n}`);
      }
    }
  };
  walk(dir);
  return found;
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
    const oracle = s.expect(a);
    const ok = s.expect(b);
    const same = JSON.stringify(a) === JSON.stringify(b);
    verdict = !oracle ? "ORACLE-FAIL" : !ok ? "FAIL" : same ? "MATCH" : "DIFF";
    detail = { baseline: a, candidate: b };
  } catch (error) {
    verdict = "ERROR";
    detail = String(error?.stack ?? error);
  }
  if (verdict !== "MATCH") failures++;
  results.push({ name, verdict, detail });
  console.log(`${verdict.padEnd(11)} ${name}`);
  if (verdict !== "MATCH") console.log(`    ${JSON.stringify(detail).slice(0, 1200)}`);
}
// The scan must find an identity stored raw or base64-encoded at any
// offset (checked on planted files before it is trusted).
function scanSelfTest() {
  const dir = mkdtempSync(join(tmpdir(), "nextrs-scan-"));
  try {
    const id = `planted-${run}`;
    writeFileSync(join(dir, "raw"), `{"v":"${id}"}`);
    for (let pad = 0; pad < 3; pad++) writeFileSync(join(dir, `b64-${pad}`), Buffer.from("y".repeat(pad) + `user=${id};`).toString("base64"));
    return scan(dir, [id]).length === 4;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

if (args["cache-dir"]) {
  // Give NextRS's write-behind a moment, then look for the identities.
  await new Promise((resolve) => setTimeout(resolve, 1500));
  const found = scan(args["cache-dir"], identities);
  const control = scan(args["cache-dir"], controls);
  const selfTest = scanSelfTest();
  const verdict = !selfTest || control.length === 0 ? "ERROR" : found.length === 0 ? "PASS" : "FAIL";
  if (verdict !== "PASS") failures++;
  results.push({ name: "no-private-data-in-the-shared-store", verdict, detail: { identities: identities.size, found, controlFound: control.length, selfTest } });
  console.log(`${verdict.padEnd(11)} no-private-data-in-the-shared-store (${identities.size} identities; control entries found: ${control.length})`);
  for (const f of found.slice(0, 10)) console.log(`    ${f}`);
}
console.log(`cache-private: ${results.filter((r) => ["MATCH", "PASS"].includes(r.verdict)).length}/${results.length}`);
if (args.json) writeFileSync(args.json, JSON.stringify({ results }, null, 2));
process.exit(failures ? 1 : 0);
