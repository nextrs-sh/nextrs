// The legacy incremental cache handler (next.config cacheHandler: ISR
// pages, route handler output, fetch and unstable_cache entries) as a
// CommonJS class, backed by Redis through ioredis. Its interface is Next's
// CacheHandler class (next/dist/server/lib/incremental-cache): get, set,
// revalidateTag, resetRequestCache.
//
// Entries hold the value (lib/codec.cjs keeps its Buffers and Maps), the
// time it was written and the cache control it was written with, with a
// TTL from that cache control's `expire`. Tags are in the hash every server
// shares (lib/tags.cjs): an entry whose tag was revalidated after it was
// written is a miss in every server. (Next's own in-process manifest would
// serve it stale once after revalidateTag(tag, profile); a shared store
// cannot tell which server served it, so this handler regenerates.)
const crypto = require("node:crypto");
const Redis = require("ioredis");
const settings = require("./lib/settings.cjs");
const common = require("./lib/common.cjs");
const codec = require("./lib/codec.cjs");
const tagStore = require("./lib/tags.cjs");

const role = "legacy";
const warn = common.logger(role);
let client = null;

function redis() {
  if (!settings.url) return null;
  client ??= new Redis(settings.url, {
    connectionName: settings.clientName(role),
    connectTimeout: settings.connectTimeoutMs,
    commandTimeout: settings.commandTimeoutMs,
    maxRetriesPerRequest: 1,
    retryStrategy: (times) => Math.min(100 * 2 ** times, 2000),
  }).on("error", warn);
  return client;
}

const key = (cacheKey) => `${settings.prefix}:${role}:${crypto.createHash("sha256").update(cacheKey).digest("base64url")}`;
const tags = tagStore(settings.prefix, {
  hmget: (k, fields) => redis().hmget(k, ...fields),
  hset: (k, values) => redis().hset(k, values),
});
const headerTags = (value) => String(value?.headers?.["x-next-cache-tags"] ?? "").split(",").filter(Boolean);

module.exports = class RedisIncrementalCache {
  constructor(options) {
    this.options = options;
  }

  async get(cacheKey, ctx) {
    try {
      const r = redis();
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
      const r = redis();
      if (!r) return;
      if (!data) {
        await common.bounded(r.del(key(cacheKey)));
        return;
      }
      const expire = ctx?.cacheControl?.expire;
      const ttl = typeof expire === "number" && expire > 0 ? Math.min(Math.ceil(expire), settings.maxTtlSeconds) : settings.maxTtlSeconds;
      const entry = { value: data, lastModified: Date.now(), tags: [...new Set([...(ctx?.tags ?? []), ...headerTags(data)])], cacheControl: ctx?.cacheControl };
      await common.bounded(r.set(key(cacheKey), codec.stringify(entry), "EX", ttl));
    } catch (error) {
      warn(error);
    }
  }

  async revalidateTag(tagList, durations) {
    try {
      if (!redis()) return;
      await common.bounded(tags.update(tagList, durations));
    } catch (error) {
      warn(error);
    }
  }

  resetRequestCache() {}
};
