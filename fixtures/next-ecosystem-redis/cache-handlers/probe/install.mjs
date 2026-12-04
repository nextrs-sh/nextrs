// Fixture instrumentation, not part of a handler's job: lets the
// /api/esm-probe route ask the "use cache" handler's module graph to
// import or read a file, so that the suite can compare what an ES module
// cache handler can reach under next start and under NextRS.
//
// Every target is named here; the route only picks one. Literal
// `import("./…")` calls below are traced by next build (so NextRS grants
// them); the computed specifiers are not.
import { readFileSync } from "node:fs";
import { fileURLToPath, pathToFileURL } from "node:url";
import { marker as tracedMarker } from "./traced.mjs";

const here = (relative) => new URL(relative, import.meta.url);
const project = here("../../");
const outside = () => pathToFileURL(`${process.env.FIXTURE_OUTSIDE_DIR ?? "/nonexistent"}/outside.mjs`);
// "./" + name: the build traces the directory as a pattern.
const computed = (name) => ["./", name].join("");
// A specifier the build cannot follow at all.
const opaque = (specifier) => JSON.parse(JSON.stringify(specifier));

const imports = {
  // Positive controls.
  "traced-static": async () => ({ marker: tracedMarker }),
  "traced-literal": () => import("./traced.mjs"),
  "cjs-literal": () => import("./helper.cjs"),
  builtin: () => import("node:os"),
  "package-exports": () => import("lru-cache"),
  "package-cjs-named": () => import("redis"),
  // Failures both servers must report the same way.
  missing: () => import("./does-not-exist.mjs"),
  "throws-on-evaluation": () => import("./throws.mjs"),
  // Refused by NextRS (next start loads them).
  "computed-specifier": () => import(computed("computed.mjs")),
  untraced: () => import(opaque("../untraced.mjs")),
  "outside-project": () => import(outside().href),
  "symlink-escape": () => import(here("../escape/outside.mjs").href),
  dotenv: () => import(new URL(".env", project).href),
  "next-config": () => import(new URL("next.config.ts", project).href),
  "project-package-json": () => import(new URL("package.json", project).href, { with: { type: "json" } }),
  "etc-passwd": () => import("file:///etc/passwd"),
  "data-url": () => import("data:text/javascript,export default 42"),
};

const reads = {
  traced: () => here("./traced.mjs"),
  "computed-specifier": () => here(computed("computed.mjs")),
  untraced: () => here(opaque("../untraced.mjs")),
  dotenv: () => new URL(".env", project),
  "next-config": () => new URL("next.config.ts", project),
  "project-package-json": () => new URL("package.json", project),
  "outside-project": () => outside(),
  "symlink-escape": () => here("../escape/outside.mjs"),
  "etc-passwd": () => new URL("file:///etc/passwd"),
  "build-id": () => new URL(`${process.env.FIXTURE_DIST ?? ".next"}/BUILD_ID`, project),
};

function describe(error) {
  return { ok: false, name: error?.name ?? typeof error, code: error?.code ?? null, message: String(error?.message ?? error) };
}

async function probe(kind, name) {
  if (kind === "resolve") {
    try {
      return { ok: true, url: import.meta.resolve(name).replace(project.href, "<project>/") };
    } catch (error) {
      return describe(error);
    }
  }
  const table = kind === "read" ? reads : imports;
  if (!Object.hasOwn(table, name)) return { ok: false, name: "UnknownTarget", code: null, message: name };
  try {
    if (kind === "read") {
      const text = readFileSync(fileURLToPath(table[name]()), "utf8");
      return { ok: true, bytes: text.length };
    }
    const ns = await table[name]();
    return { ok: true, exports: Object.keys(ns).sort().slice(0, 12), marker: ns.marker ?? ns.default?.marker ?? null };
  } catch (error) {
    return describe(error);
  }
}

globalThis[Symbol.for("nextrs-fixture.esm-probe")] = probe;
