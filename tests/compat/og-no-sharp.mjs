// Preloaded into `next start` (NODE_OPTIONS="--import <this file>") to make
// the `sharp` package unresolvable, as in an installation without it.
// tests/compat/og.mjs compares NextRS's next/og images with this server:
// @vercel/og tries `import("sharp")` and, when that fails, encodes the PNG
// with its WebAssembly renderer (resvg), the path NextRS takes because it
// does not load native addons. The same installation and build serve both
// `next start` servers; only this resolution differs. Every other package
// resolves as usual.
import module from "node:module";

const refused = (specifier) => specifier === "sharp" || specifier.startsWith("sharp/");

function notFound(specifier, commonjs) {
  const error = new Error(`Cannot find package '${specifier}' (refused by tests/compat/og-no-sharp.mjs)`);
  error.code = commonjs ? "MODULE_NOT_FOUND" : "ERR_MODULE_NOT_FOUND";
  return error;
}

if (typeof module.registerHooks === "function") {
  // Synchronous hooks (Node 22.15+, 23.5+): cover import and require.
  module.registerHooks({
    resolve(specifier, context, next) {
      if (refused(specifier)) throw notFound(specifier, context.conditions?.includes("require"));
      return next(specifier, context);
    },
  });
} else {
  // Older Node: an asynchronous resolve hook (import(), which @vercel/og uses).
  const hook = `export async function resolve(specifier, context, next) {
    if (specifier === "sharp" || specifier.startsWith("sharp/")) {
      const error = new Error("Cannot find package '" + specifier + "' (refused by tests/compat/og-no-sharp.mjs)");
      error.code = "ERR_MODULE_NOT_FOUND";
      throw error;
    }
    return next(specifier, context);
  }`;
  module.register(`data:text/javascript,${encodeURIComponent(hook)}`);
}
