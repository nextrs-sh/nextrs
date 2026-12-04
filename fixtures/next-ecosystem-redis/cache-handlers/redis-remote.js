// The "use cache: remote" handler (next.config cacheHandlers.remote) as a
// CommonJS module, backed by Redis through ioredis. The same design as
// redis-default.mjs (see there); one connection per module instance.
const crypto = require("node:crypto");
const Redis = require("ioredis");
const settings = require("./lib/settings.cjs");
const common = require("./lib/common.cjs");
const tagStore = require("./lib/tags.cjs");

const role = "remote";
const warn = common.logger(role);
let client = null;

function redis() {
  if (!settings.url) return null;
  client ??= new Redis(settings.url, {
    connectionName: settings.clientName(role),
    connectTimeout: settings.connectTimeoutMs,
    commandTimeout: settings.commandTimeoutMs,
    // Commands wait for a (re)connection at most commandTimeout; a failure
    // is a miss.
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
const pendingSets = new Map();
const streamOf = (bytes) =>
  new ReadableStream({
    start(controller) {
      controller.enqueue(bytes);
      controller.close();
    },
  });

module.exports = {
  async get(cacheKey) {
    if (common.fault(cacheKey, "get")) throw new Error("fixture: the cache handler's get failed");
    const pending = pendingSets.get(cacheKey);
    if (pending) await pending;
    try {
      const r = redis();
      if (!r) return undefined;
      const raw = await common.bounded(r.get(key(cacheKey)));
      if (!raw) return undefined;
      const { value, ...entry } = JSON.parse(raw);
      const states = await common.bounded(tags.read(entry.tags));
      if (tags.expired(states, entry.timestamp)) return undefined;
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
      const bytes = Buffer.from(await new Response(entry.value).arrayBuffer());
      if (common.fault(cacheKey, "set")) throw new Error("fixture: the cache handler's set failed");
      if (entry.expire === 0) return;
      const r = redis();
      if (!r) return;
      const { value, ...meta } = entry;
      const ttl = Math.max(1, Math.min(Math.ceil(entry.expire), settings.maxTtlSeconds));
      await common.bounded(r.set(key(cacheKey), JSON.stringify({ ...meta, value: bytes.toString("base64") }), "EX", ttl));
    } catch (error) {
      if (common.fault(cacheKey, "set")) throw error;
      warn(error);
    } finally {
      done();
      pendingSets.delete(cacheKey);
    }
  },
  async refreshTags() {},
  async getExpiration(softTags) {
    try {
      if (!redis()) return 0;
      return await common.bounded(tags.expiration(softTags));
    } catch (error) {
      warn(error);
      return 0;
    }
  },
  async updateTags(tagList, durations) {
    try {
      if (!redis()) return;
      await common.bounded(tags.update(tagList, durations));
    } catch (error) {
      warn(error);
    }
  },
};
