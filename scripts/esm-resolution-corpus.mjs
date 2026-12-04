// Prints Node.js's own answers for the module resolution corpus in
// crates/nextrs-runtime/tests/fixtures/esm/tree.json, as
// crates/nextrs-runtime/tests/fixtures/esm/resolution.expected.json. The
// runtime's resolver tests (src/esm/resolve.rs) build the same tree and
// compare. Run with the Node.js version NextRS reports (22.20.0):
//
//   env -i node --no-warnings scripts/esm-resolution-corpus.mjs \
//     > crates/nextrs-runtime/tests/fixtures/esm/resolution.expected.json
//
// For each case: the resolved URL (a path relative to the tree, with any
// query and fragment, or a `node:`/`data:` URL) or the error code that
// `import()` or `require.resolve` raises.
//
// `import` cases call Node's own default resolver (`defaultResolve`, the
// function `import()` uses; it needs --expose-internals, which the script
// passes to itself), then the two checks Node makes when it loads the
// result: an unknown `node:` name (ERR_UNKNOWN_BUILTIN_MODULE) and a scheme
// other than file, data and node (ERR_UNSUPPORTED_ESM_URL_SCHEME).
// (`import.meta.resolve` is not used: it returns a URL instead of
// ERR_MODULE_NOT_FOUND and ERR_UNSUPPORTED_DIR_IMPORT.) `require` cases
// use `createRequire(referrer).resolve`.
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, writeFileSync, symlinkSync, realpathSync, rmSync, readFileSync } from "node:fs";
import { createRequire, isBuiltin } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, relative } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

if (!process.execArgv.includes("--expose-internals")) {
  process.stdout.write(
    execFileSync(process.execPath, ["--expose-internals", "--no-warnings", fileURLToPath(import.meta.url)], {
      maxBuffer: 1 << 26,
    }),
  );
  process.exit(0);
}
const { defaultResolve } = createRequire(import.meta.url)("internal/modules/esm/resolve");
const here = dirname(fileURLToPath(import.meta.url));
const corpus = JSON.parse(readFileSync(join(here, "../crates/nextrs-runtime/tests/fixtures/esm/tree.json"), "utf8"));
const root = realpathSync(mkdtempSync(join(tmpdir(), "nextrs-esm-corpus-")));
try {
  for (const [file, content] of Object.entries(corpus.files)) {
    mkdirSync(dirname(join(root, file)), { recursive: true });
    writeFileSync(join(root, file), content);
  }
  for (const [link, target] of Object.entries(corpus.links)) {
    mkdirSync(dirname(join(root, link)), { recursive: true });
    symlinkSync(target, join(root, link));
  }
  function importResolve(from, specifier) {
    const { url } = defaultResolve(specifier, { parentURL: pathToFileURL(join(root, from)).href });
    const scheme = url.slice(0, url.indexOf(":") + 1);
    if (scheme === "node:" && !isBuiltin(url)) throw Object.assign(new Error(url), { code: "ERR_UNKNOWN_BUILTIN_MODULE" });
    if (!["file:", "data:", "node:"].includes(scheme)) throw Object.assign(new Error(url), { code: "ERR_UNSUPPORTED_ESM_URL_SCHEME" });
    return url;
  }
  const show = (resolved) => {
    if (!resolved.startsWith("file:")) return resolved;
    const url = new URL(resolved);
    const suffix = url.search + url.hash;
    url.search = "";
    url.hash = "";
    return relative(root, fileURLToPath(url)) + suffix;
  };
  const results = [];
  for (const { from, specifier, mode } of corpus.cases) {
    let outcome;
    try {
      const resolved =
        mode === "import"
          ? importResolve(from, specifier)
          : createRequire(join(root, from)).resolve(specifier);
      outcome = { resolved: mode === "import" ? show(resolved) : resolved.startsWith("/") ? relative(root, resolved) : `node:${resolved.replace(/^node:/, "")}` };
    } catch (error) {
      outcome = { code: error.code ?? error.name };
    }
    results.push({ from, specifier, mode, ...outcome });
  }
  process.stdout.write(JSON.stringify({ node: process.version, results }, null, 1) + "\n");
} finally {
  rmSync(root, { recursive: true, force: true });
}
