// The tags manifest shared by every server using the Redis: one hash per
// key prefix, tag -> {"stale": ms, "expired": ms}, with the semantics of
// Next's own (in-process) manifest, tags-manifest.external.js: an entry
// written before a tag's `expired` time, once that time has come, is gone;
// one written before its `stale` time is stale.
//
// `io` adapts the client: { hmget(key, fields) -> values, hset(key, object) }.
const now = () => Math.round(performance.timeOrigin + performance.now());

module.exports = function tagStore(prefix, io) {
  const key = `${prefix}:tags`;
  async function read(tags) {
    if (!tags.length) return [];
    const values = await io.hmget(key, tags);
    return values.map((v) => (v ? JSON.parse(v) : {}));
  }
  return {
    key,
    read,
    expired(states, timestamp) {
      const t = now();
      return states.some((s) => typeof s.expired === "number" && s.expired <= t && s.expired > timestamp);
    },
    stale(states, timestamp) {
      return states.some((s) => typeof s.stale === "number" && s.stale > timestamp);
    },
    // The latest time any of the tags expired (0: never).
    async expiration(tags) {
      return Math.max(0, ...(await read(tags)).map((s) => s.expired ?? 0));
    },
    // Next's updateTags/revalidateTag: with durations, stale now and
    // expired after durations.expire seconds; without, expired now.
    async update(tags, durations) {
      tags = [tags].flat();
      if (!tags.length) return;
      const t = now();
      const current = await read(tags);
      const fields = {};
      tags.forEach((tag, i) => {
        const next = { ...current[i] };
        if (durations) {
          next.stale = t;
          if (durations.expire !== undefined) next.expired = t + durations.expire * 1000;
        } else {
          next.expired = t;
        }
        fields[tag] = JSON.stringify(next);
      });
      await io.hset(key, fields);
    },
  };
};
