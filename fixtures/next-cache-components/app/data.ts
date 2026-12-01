import { cacheLife, cacheTag } from "next/cache";

// Cached server functions ("use cache"), keyed by Next on their arguments.
// Each call that is not served from the cache makes one upstream request,
// so the upstream's hit count for the key is the number of executions.
async function upstreamHit(key: string): Promise<number> {
  const base = process.env.NEXTRS_UPSTREAM;
  if (!base) return 0;
  const res = await fetch(`${base}/data?key=${encodeURIComponent(key)}`);
  return ((await res.json()) as { hit: number }).hit;
}

export async function getBooks(shelf: string) {
  "use cache";
  cacheLife("minutes");
  cacheTag("books", `shelf-${shelf}`);
  return { shelf, hit: await upstreamHit(`cc-books-${shelf}`), at: Date.now() };
}

export async function getShort(key: string) {
  "use cache";
  cacheLife("short");
  cacheTag("short");
  return { key, hit: await upstreamHit(`cc-short-${key}`), at: Date.now() };
}

// "use cache: private": may read cookies() and headers(); in production
// the result lives only in the request's resume data cache (never in a
// cache handler), so another user never sees it. Called twice per render:
// the second call is served from the request's own cache.
export async function getPrivate(tag: string) {
  "use cache: private";
  cacheLife({ stale: 60, revalidate: 120, expire: 300 });
  cacheTag("private");
  const { cookies, headers } = await import("next/headers");
  const user = (await cookies()).get("user")?.value ?? "anonymous";
  const via = (await headers()).get("x-user") ?? "";
  return { tag, user, via, hit: await upstreamHit(`cc-private-${user}-${tag}`), at: Date.now() };
}

// "use cache: remote": the remote handler (the default one unless
// cacheHandlers.remote is configured).
export async function getRemote(key: string) {
  "use cache: remote";
  cacheLife("minutes");
  cacheTag("remote", `remote-${key}`);
  return { key, hit: await upstreamHit(`cc-remote-${key}`), at: Date.now() };
}

// Shared by a page and the route that intercepts it (app/album): both
// render the same cached entry for an id.
export async function getPic(id: string) {
  "use cache";
  cacheLife("minutes");
  cacheTag("pic", `pic-${id}`);
  return { id, hit: await upstreamHit(`cc-pic-${id}`), at: Date.now() };
}
