// The "use cache" handler (next.config cacheHandlers.default) as an ES
// module, backed by Redis through node-redis. It implements Next's
// CacheHandler interface (next/dist/server/lib/cache-handlers/types.d.ts):
// entries are JSON strings with their bytes in base64 and a TTL from the
// entry's `expire`; tags live in a Redis hash shared by every server
// (lib/tags.cjs), so a revalidation through one server reaches the others.
//
// One connection per module instance: per process in next start, per
// isolate in NextRS. A failed or slow Redis is a miss, never an error.
//
// It imports a CommonJS package by name (redis), a package through its
// `exports` conditions (lru-cache), CommonJS and ES modules of its own by
// relative path, and a node: built-in (in lib/keys.mjs).
import { createClient } from "redis";
import { LRUCache } from "lru-cache";
import settings from "./lib/settings.cjs";
import common from "./lib/common.cjs";
import tagStore from "./lib/tags.cjs";
import { entryKey } from "./lib/keys.mjs";
import "./probe/install.mjs";

const role = "default";
const warn = common.logger(role);
let client = null;
let connecting = null;

async function redis() {
  if (!settings.url) return null;
  if (!client) {
    client = createClient({
      url: settings.url,
      name: settings.clientName(role),
      // Fail fast while disconnected: the caller treats it as a miss.
      disableOfflineQueue: true,
      socket: { connectTimeout: settings.connectTimeoutMs, reconnectStrategy: (retries) => Math.min(100 * 2 ** retries, 2000) },
    });
    client.on("error", warn);
  }
  if (!client.isOpen) connecting ??= client.connect().finally(() => (connecting = null));
  if (connecting) await common.bounded(connecting, settings.connectTimeoutMs);
  return client;
}

const tags = tagStore(settings.prefix, {
  hmget: async (key, fields) => (await redis()).hmGet(key, fields),
  hset: async (key, values) => (await redis()).hSet(key, values),
});

// Gets for a key wait for its set in progress (the interface requires it).
const pendingSets = new LRUCache({ max: 10_000 });

const streamOf = (bytes) =>
  new ReadableStream({
    start(controller) {
      controller.enqueue(bytes);
      controller.close();
    },
  });

export default {
  async get(cacheKey, softTags) {
    if (common.fault(cacheKey, "get")) throw new Error("fixture: the cache handler's get failed");
    const pending = pendingSets.get(cacheKey);
    if (pending) await pending;
    try {
      const r = await redis();
      if (!r) return undefined;
      const raw = await common.bounded(r.get(entryKey(settings.prefix, role, cacheKey)));
      if (!raw) return undefined;
      const { value, ...entry } = JSON.parse(raw);
      const states = await common.bounded(tags.read(entry.tags));
      if (tags.expired(states, entry.timestamp)) return undefined;
      // A stale tag: served once more while Next regenerates it.
      const revalidate = tags.stale(states, entry.timestamp) ? -1 : entry.revalidate;
      return { ...entry, revalidate, value: streamOf(new Uint8Array(Buffer.from(value, "base64"))) };
    } catch (error) {
      warn(error);
      return undefined;
    }
  },

  async set(cacheKey, pendingEntry) {
    let done;
    pendingSets.set(cacheKey, new Promise((resolve) => (done = resolve)));
    try {
      const entry = await pendingEntry;
      // The handler owns the stream: read it whatever happens next.
      const bytes = Buffer.from(await new Response(entry.value).arrayBuffer());
      if (common.fault(cacheKey, "set")) throw new Error("fixture: the cache handler's set failed");
      // expire 0: a dynamic entry, never served from the cache.
      if (entry.expire === 0) return;
      const r = await redis();
      if (!r) return;
      const { value, ...meta } = entry;
      const ttl = Math.max(1, Math.min(Math.ceil(entry.expire), settings.maxTtlSeconds));
      await common.bounded(r.set(entryKey(settings.prefix, role, cacheKey), JSON.stringify({ ...meta, value: bytes.toString("base64") }), { EX: ttl }));
    } catch (error) {
      if (common.fault(cacheKey, "set")) throw error;
      warn(error);
    } finally {
      done();
      pendingSets.delete(cacheKey);
    }
  },

  // Tags are read from Redis on each get and getExpiration: nothing to
  // refresh.
  async refreshTags() {},

  async getExpiration(softTags) {
    try {
      if (!(await redis())) return 0;
      return await common.bounded(tags.expiration(softTags));
    } catch (error) {
      warn(error);
      return 0;
    }
  },

  async updateTags(tagList, durations) {
    try {
      if (!(await redis())) return;
      await common.bounded(tags.update(tagList, durations));
    } catch (error) {
      warn(error);
    }
  },
};
