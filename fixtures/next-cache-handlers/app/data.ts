import { cacheLife, cacheTag } from "next/cache";

async function upstreamHit(key: string): Promise<number> {
  const base = process.env.NEXTRS_UPSTREAM;
  if (!base) return 0;
  const res = await fetch(`${base}/data?key=${encodeURIComponent(key)}`);
  return ((await res.json()) as { hit: number }).hit;
}

export async function getDefault(key: string) {
  "use cache";
  cacheLife("minutes");
  cacheTag("default-tag", `default-${key}`);
  return { key, hit: await upstreamHit(`ch-default-${key}`), at: Date.now() };
}

export async function getRemote(key: string) {
  "use cache: remote";
  cacheLife("minutes");
  cacheTag("remote-tag", `remote-${key}`);
  return { key, hit: await upstreamHit(`ch-remote-${key}`), at: Date.now() };
}
