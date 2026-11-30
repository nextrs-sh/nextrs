// The legacy incremental cache handler from Next's cacheHandler
// documentation (a class), with each call recorded.
const record = require("./log");

const cache = new Map();

module.exports = class CacheHandler {
  constructor(options) {
    this.options = options;
  }

  async get(key) {
    const entry = cache.get(key) ?? null;
    record("incremental", "get", { kind: entry?.value?.kind ?? null, hit: Boolean(entry) });
    return entry;
  }

  async set(key, data, ctx) {
    cache.set(key, { value: data, lastModified: Date.now(), tags: ctx.tags ?? [] });
    record("incremental", "set", { kind: data?.kind ?? null });
  }

  async revalidateTag(tags) {
    tags = [tags].flat();
    record("incremental", "revalidateTag", { tags: [...tags].sort() });
    for (const [key, entry] of cache) {
      const headerTags = String(entry.value?.headers?.["x-next-cache-tags"] ?? "").split(",");
      if (entry.tags.some((t) => tags.includes(t)) || headerTags.some((t) => tags.includes(t))) cache.delete(key);
    }
  }

  resetRequestCache() {}
};
