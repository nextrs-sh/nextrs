// The in-memory "use cache" handler from Next's cacheHandlers
// documentation, with each call recorded.
const record = require("./log");

module.exports = function createHandler(name) {
  const cache = new Map();
  const pendingSets = new Map();
  const tagTimestamps = new Map();

  const streamFromBytes = (bytes) =>
    new ReadableStream({
      start(controller) {
        controller.enqueue(bytes);
        controller.close();
      },
    });

  return {
    async get(cacheKey, softTags) {
      const pending = pendingSets.get(cacheKey);
      if (pending) await pending;
      const entry = cache.get(cacheKey);
      record(name, "get", { hit: Boolean(entry), softTags: softTags.length });
      if (!entry) return undefined;
      // Tags invalidated after the entry was written make it a miss.
      for (const tag of entry.tags) {
        const t = tagTimestamps.get(tag);
        if (t && t.expired > entry.timestamp) return undefined;
      }
      return { ...entry, value: streamFromBytes(entry.value) };
    },
    async set(cacheKey, pendingEntry) {
      let resolvePending;
      pendingSets.set(cacheKey, new Promise((resolve) => (resolvePending = resolve)));
      try {
        const entry = await pendingEntry;
        const reader = entry.value.getReader();
        const chunks = [];
        for (;;) {
          const { done, value } = await reader.read();
          if (done) break;
          chunks.push(value);
        }
        const value = new Uint8Array(chunks.reduce((n, c) => n + c.byteLength, 0));
        let offset = 0;
        for (const c of chunks) {
          value.set(c, offset);
          offset += c.byteLength;
        }
        cache.set(cacheKey, { ...entry, value });
        record(name, "set", { tags: [...entry.tags].sort() });
      } finally {
        resolvePending();
        pendingSets.delete(cacheKey);
      }
    },
    async refreshTags() {
      record(name, "refreshTags", {});
    },
    async getExpiration(tags) {
      record(name, "getExpiration", { tags: tags.length });
      return Math.max(...tags.map((tag) => tagTimestamps.get(tag)?.expired ?? 0), 0);
    },
    async updateTags(tags, durations) {
      record(name, "updateTags", { tags: [...tags].sort(), durations: durations ?? null });
      const now = Date.now();
      for (const tag of tags) tagTimestamps.set(tag, { stale: now, expired: durations?.expire === undefined ? now : now + durations.expire * 1000 });
    },
  };
};
