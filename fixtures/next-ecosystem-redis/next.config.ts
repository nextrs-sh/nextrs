import type { NextConfig } from "next";

// Redis-backed custom cache handlers, as an application would write them:
//
// * cacheHandlers.default ("use cache"): an ES module using node-redis
//   (cache-handlers/redis-default.mjs);
// * cacheHandlers.remote ("use cache: remote"): CommonJS using ioredis
//   (cache-handlers/redis-remote.js);
// * cacheHandler (the legacy incremental cache: ISR pages, route handlers,
//   fetch): CommonJS using ioredis (cache-handlers/redis-incremental.js),
//   or in the esm-legacy build an ES module class using node-redis
//   (cache-handlers/redis-incremental.mjs).
//
// The handlers read their Redis from REDIS_CACHE_URL and do nothing
// without it (next build runs without Redis). NEXTRS_VARIANT (also given
// to next start) selects the build:
//
// * default: the handlers above, in .next;
// * esm-legacy: the ES module legacy handler, in .next-esm-legacy;
// * esm-escape: a "use cache" handler that statically imports a module
//   through a symbolic link leading out of the project
//   (cache-handlers/escape, made by tests/compat/redis-cache-handlers.mjs
//   before the build), in .next-esm-escape. NextRS must refuse to start.
const variant = process.env.NEXTRS_VARIANT ?? "default";

const handlers = {
  default: require.resolve("./cache-handlers/redis-default.mjs"),
  remote: require.resolve("./cache-handlers/redis-remote.js"),
};

const nextConfig: NextConfig =
  variant === "esm-legacy"
    ? {
        distDir: ".next-esm-legacy",
        cacheComponents: true,
        cacheHandlers: handlers,
        cacheHandler: require.resolve("./cache-handlers/redis-incremental.mjs"),
        cacheMaxMemorySize: 0,
      }
    : variant === "esm-escape"
    ? {
        distDir: ".next-esm-escape",
        cacheComponents: true,
        cacheHandlers: { ...handlers, default: require.resolve("./cache-handlers/escape-handler.mjs") },
        cacheMaxMemorySize: 0,
      }
    : {
        cacheComponents: true,
        cacheHandlers: handlers,
        cacheHandler: require.resolve("./cache-handlers/redis-incremental.js"),
        cacheMaxMemorySize: 0,
      };

export default nextConfig;
