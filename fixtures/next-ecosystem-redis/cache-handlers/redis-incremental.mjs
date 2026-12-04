// The legacy incremental cache handler as an ES module class (the
// esm-legacy build's next.config cacheHandler), backed by Redis through
// node-redis: the same design as redis-incremental.js (see there).
import { createHash } from "node:crypto";
import { createClient } from "redis";
import settings from "./lib/settings.cjs";
import common from "./lib/common.cjs";
import codec from "./lib/codec.cjs";
import tagStore from "./lib/tags.cjs";

const role = "legacy";
const warn = common.logger(role);
let client = null;
let connecting = null;

async function redis() {
  if (!settings.url) return null;
  if (!client) {
    client = createClient({
      url: settings.url,
      name: settings.clientName(role),
      disableOfflineQueue: true,
      socket: { connectTimeout: settings.connectTimeoutMs, reconnectStrategy: (retries) => Math.min(100 * 2 ** retries, 2000) },
    });
    client.on("error", warn);
  }
  if (!client.isOpen) connecting ??= client.connect().finally(() => (connecting = null));
  if (connecting) await common.bounded(connecting, settings.connectTimeoutMs);
  return client;
}

const key = (cacheKey) => `${settings.prefix}:${role}:${createHash("sha256").update(cacheKey).digest("base64url")}`;
const tags = tagStore(settings.prefix, {
  hmget: async (k, fields) => (await redis()).hmGet(k, fields),
  hset: async (k, values) => (await redis()).hSet(k, values),
});
const headerTags = (value) => String(value?.headers?.["x-next-cache-tags"] ?? "").split(",").filter(Boolean);

export default class RedisIncrementalCache {
  constructor(options) {
    this.options = options;
  }

  async get(cacheKey, ctx) {
    try {
      const r = await redis();
      if (!r) return null;
      const raw = await common.bounded(r.get(key(cacheKey)));
      if (!raw) return null;
      const entry = codec.parse(raw);
      const states = await common.bounded(tags.read([...new Set([...entry.tags, ...(ctx?.tags ?? []), ...(ctx?.softTags ?? [])])]));
      if (tags.expired(states, entry.lastModified) || tags.stale(states, entry.lastModified)) return null;
      return { value: entry.value, lastModified: entry.lastModified, cacheControl: entry.cacheControl };
    } catch (error) {
      warn(error);
      return null;
    }
  }

  async set(cacheKey, data, ctx) {
    try {
      const r = await redis();
      if (!r) return;
      if (!data) {
        await common.bounded(r.del(key(cacheKey)));
        return;
      }
      const expire = ctx?.cacheControl?.expire;
      const ttl = typeof expire === "number" && expire > 0 ? Math.min(Math.ceil(expire), settings.maxTtlSeconds) : settings.maxTtlSeconds;
      const entry = { value: data, lastModified: Date.now(), tags: [...new Set([...(ctx?.tags ?? []), ...headerTags(data)])], cacheControl: ctx?.cacheControl };
      await common.bounded(r.set(key(cacheKey), codec.stringify(entry), { EX: ttl }));
    } catch (error) {
      warn(error);
    }
  }

  async revalidateTag(tagList, durations) {
    try {
      if (!(await redis())) return;
      await common.bounded(tags.update(tagList, durations));
    } catch (error) {
      warn(error);
    }
  }

  resetRequestCache() {}
}
