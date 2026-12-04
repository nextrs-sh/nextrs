// Small helpers every handler uses: a time bound on Redis commands (a
// cache must not hold a page for an unreachable Redis) and rate-limited
// error logging.
const settings = require("./settings.cjs");

function bounded(promise, ms = settings.commandTimeoutMs) {
  let timer;
  return Promise.race([
    promise,
    new Promise((_, reject) => {
      timer = setTimeout(() => reject(Object.assign(new Error(`redis command timed out after ${ms} ms`), { code: "CACHE_TIMEOUT" })), ms);
    }),
  ]).finally(() => clearTimeout(timer));
}

function logger(role) {
  let last = 0;
  let suppressed = 0;
  return (error) => {
    const now = Date.now();
    if (now - last < 5000) {
      suppressed++;
      return;
    }
    console.error(`[cache:${role}] ${error?.code ?? error?.name ?? "Error"}: ${error?.message ?? error}${suppressed ? ` (${suppressed} more)` : ""}`);
    last = now;
    suppressed = 0;
  };
}

// The fixture's fault injection: a "use cache" key holds the cached
// function's arguments, so a call with this marker makes the handler throw.
const fault = (cacheKey, op) => typeof cacheKey === "string" && cacheKey.includes(`handler-throws-${op}`);

module.exports = { bounded, logger, fault };
