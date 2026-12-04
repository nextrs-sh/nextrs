import { cacheLife, cacheTag } from "next/cache";

// Counts executions at the test upstream (tests/compat/upstream.mjs).
async function upstreamHit(key: string): Promise<number> {
  const base = process.env.NEXTRS_UPSTREAM;
  if (!base) return 0;
  const res = await fetch(`${base}/data?key=${encodeURIComponent(key)}`);
  return ((await res.json()) as { hit: number }).hit;
}

// cacheHandlers.default (redis-default.mjs).
export async function getDefault(key: string) {
  "use cache";
  cacheLife("minutes");
  cacheTag("default-tag", `default-${key}`);
  return { key, hit: await upstreamHit(`default-${key}`), at: Date.now() };
}

// cacheHandlers.remote (redis-remote.js).
export async function getRemote(key: string) {
  "use cache: remote";
  cacheLife("minutes");
  cacheTag("remote-tag", `remote-${key}`);
  return { key, hit: await upstreamHit(`remote-${key}`), at: Date.now() };
}

// A short life: revalidate after 2 s, gone after 4 s (Redis TTL 4 s).
export async function getShort(key: string) {
  "use cache";
  cacheLife({ stale: 0, revalidate: 2, expire: 4 });
  cacheTag(`short-${key}`);
  return { key, hit: await upstreamHit(`short-${key}`), at: Date.now() };
}

// The prerendered ISR page's data: regenerated in the background 3 s after
// it was made (the page entry goes through the legacy cacheHandler).
export async function getIsr() {
  "use cache";
  cacheLife({ stale: 300, revalidate: 3, expire: 3600 });
  cacheTag("isr-tag");
  return { key: "isr", hit: await upstreamHit("isr-page"), at: Date.now() };
}

// The cached route handler's data (an APP_ROUTE entry).
export async function getRouteData() {
  "use cache";
  cacheLife("hours");
  cacheTag("route-tag");
  return { key: "route", hit: await upstreamHit("route-cached"), at: Date.now() };
}
