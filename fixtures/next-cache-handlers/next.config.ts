import type { NextConfig } from "next";

// Custom cache handlers, written as Next's documentation writes them
// (CommonJS, `module.exports`): `cacheHandlers` for "use cache" and
// "use cache: remote", and the legacy `cacheHandler` for the incremental
// cache (ISR pages, route handlers, fetch). Each records its calls in a
// log the fixture's /api/log route reads (module state: per process in
// next start, per isolate in NextRS).
//
// NEXTRS_VARIANT (also given to `next start`): no-memory builds into
// .next-no-memory without custom handlers and with cacheMaxMemorySize: 0,
// which turns Next's built-in "use cache" handler off; legacy-only into
// .next-legacy-only with the legacy cacheHandler alone ("use cache" keeps
// the built-in handler).
const variant = process.env.NEXTRS_VARIANT ?? "default";

const nextConfig: NextConfig =
  variant === "no-memory"
    ? { distDir: ".next-no-memory", cacheComponents: true, cacheMaxMemorySize: 0 }
    : variant === "legacy-only"
    ? {
        distDir: ".next-legacy-only",
        cacheComponents: true,
        cacheHandler: require.resolve("./cache-handlers/incremental-handler.js"),
      }
    : {
        cacheComponents: true,
        cacheHandlers: {
          default: require.resolve("./cache-handlers/default-handler.js"),
          remote: require.resolve("./cache-handlers/remote-handler.js"),
        },
        cacheHandler: require.resolve("./cache-handlers/incremental-handler.js"),
        cacheMaxMemorySize: 0,
      };

export default nextConfig;
