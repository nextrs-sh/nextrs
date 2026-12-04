// Settings shared by every handler (CommonJS: required by the CommonJS
// handlers, imported by the ES module ones).
//
// REDIS_CACHE_URL: the Redis; without it the handlers store nothing (as
// during next build). REDIS_KEY_PREFIX: the key namespace (one per
// deployment). REDIS_CLIENT_NAME: the prefix of each connection's CLIENT
// SETNAME name, so that connections can be counted.
const env = process.env;

module.exports = {
  url: env.REDIS_CACHE_URL || null,
  prefix: env.REDIS_KEY_PREFIX || "next",
  clientName: (role) => `${env.REDIS_CLIENT_NAME || "next"}-h-${role}`,
  // A cache must not make a page wait for an unreachable Redis: every
  // command is bounded, and a failed read is a miss.
  commandTimeoutMs: 1000,
  connectTimeoutMs: 2000,
  // Redis TTLs: at most 30 days.
  maxTtlSeconds: 30 * 24 * 3600,
};
