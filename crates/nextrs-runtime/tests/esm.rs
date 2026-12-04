//! ES modules through the runtime's module loader, in a real isolate: a
//! small project in a temporary directory, with packages in node_modules,
//! stands in for a build. The handler `dist/esm.js` runs the case its
//! query names and answers with JSON. Resolution itself is compared with
//! Node 22.20 in `src/esm/resolve.rs` (the corpus).
mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use nextrs_runtime::{Executor, Limits};
use serde_json::{Value, json};

struct Project(PathBuf);
impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const FILES: &[(&str, &str)] = &[
    // ---- the build's handler: one case per query --------------------
    (
        "dist/esm.js",
        r#"
const errorOf = (error) => ({ name: error?.name, code: error?.code, message: String(error?.message ?? error) });
async function settle(promise) {
  try { return { ok: await promise }; } catch (error) { return { error: errorOf(error) }; }
}
const project = require("node:path").resolve(__dirname, "..");
const CASES = {
  async esmOnly() {
    const m = await import("esm-pkg");
    return { x: m.x, def: m.default, joined: m.joined, osPlatform: m.osPlatform, meta: m.meta, fromCjs: m.fromCjs, keys: Object.keys(m).sort() };
  },
  async identity() {
    const a = await import("esm-pkg");
    const b = await import("esm-pkg/index.js").catch((e) => e.code);
    const viaLink = await import(require("node:url").pathToFileURL(project + "/node_modules/linked-esm/index.js").href);
    const viaReal = await import("esm-pkg");
    return { same: a === viaReal, subpathNotExported: b, linkSame: viaLink === a, evaluations: globalThis.__esmPkgEvaluations };
  },
  async commonjs() {
    const ns = await import("cjs-pkg");
    const required = require("cjs-pkg");
    return {
      keys: Object.keys(ns).sort(),
      defaultIsRequire: ns.default === required,
      a: ns.a, notIdent: ns["not-ident"], re1: ns.re1, getterSkipped: !("unsafe" in ns), late: ns.late,
      lateLater: await new Promise((resolve) => setTimeout(() => resolve([ns.late, required.late]), 20)),
    };
  },
  async builtins() {
    const os = await import("os");
    const nodeOs = await import("node:os");
    const fs = await import("node:fs");
    const m = await import("builtins-esm");
    return {
      same: os === nodeOs,
      defaultIsRequire: os.default === require("os"),
      platform: os.platform(),
      release: typeof os.release(),
      hasNodeNames: ["readFileSync", "promises", "constants"].every((k) => k in fs),
      unimplementedLinks: m.requestType,
      unimplementedThrows: m.callRequest(),
      fsSame: m.fsSame,
      readOwn: m.readOwn,
      processSame: (await import("node:process")).default === process,
      missingBuiltin: await settle(import("node:sea")),
    };
  },
  async mongodbPattern() {
    return { release: await require("mongo-like").osRelease() === require("os").release() };
  },
  async json() {
    return {
      withType: (await import("json-pkg/data.json", { with: { type: "json" } })).default,
      withoutType: await settle(import("json-pkg/data.json")),
      wrongType: await settle(import("esm-pkg", { with: { type: "json" } })),
    };
  },
  async cycles() {
    const a = await import("cycle/a.mjs");
    return { fromA: a.fromA(), seenFromB: a.seenFromB };
  },
  async topLevelAwait() {
    return { v: (await import("tla-pkg")).v };
  },
  async evaluationError() {
    const first = await settle(import("throws-pkg"));
    const second = await settle(import("throws-pkg"));
    return { first, second };
  },
  async concurrent() {
    const all = await Promise.all(Array.from({ length: 32 }, () => import("counter-pkg")));
    return { allSame: all.every((m) => m === all[0]), evaluations: globalThis.__counterEvaluations };
  },
  async requireEsm() {
    const required = require("esm-pkg");
    const imported = await import("esm-pkg");
    const tla = (() => { try { require("tla-pkg"); return "loaded"; } catch (e) { return e.code; } })();
    const cycle = (() => { try { require("self-require"); return "loaded"; } catch (e) { return e.code; } })();
    const thrown = (() => { try { require("throws-esm"); return "loaded"; } catch (e) { return { name: e.name, message: e.message, stackStarts: e.stack.startsWith("TypeError: thrown while required\n") }; } })();
    const sync = require("sync-pkg");
    return {
      same: required === imported || required.default === imported.default,
      esModule: required.__esModule,
      x: required.x,
      tla,
      cycle,
      thrown,
      syncCondition: sync.kind,
      mjs: require("mjs-pkg/index.mjs").kind,
      cacheEntry: Object.keys(require.cache).some((k) => k.endsWith("esm-pkg/index.js")),
      features: process.features.require_module,
    };
  },
  async detection() {
    const imported = await import("ambiguous-pkg");
    const required = require("ambiguous-pkg");
    const cjsTypeless = await import("typeless-cjs");
    return { imported: imported.detected, sameModule: required === imported || required.detected === imported.detected, cjsTypeless: cjsTypeless.default.kind };
  },
  async dualPackage() {
    const esm = await import("dual-pkg");
    const cjs = require("dual-pkg");
    return { esm: esm.kind, cjs: cjs.kind };
  },
  async refusals() {
    const outside = require("node:url").pathToFileURL(project + "/outside/secret.mjs").href;
    // Started one at a time: a rejection nobody handles yet would count as
    // unhandled (and replace the isolate).
    const checks = {
      data: () => import("data:text/javascript,export default 1"),
      https: () => import("https://example.com/x.mjs"),
      outside: () => import(outside),
      etc: () => import("file:///etc/passwd"),
      evil: () => import("evil/secret.mjs"),
      env: () => import(require("node:url").pathToFileURL(project + "/.env").href),
      addon: () => import("addon-pkg"),
      wasm: () => import("wasm-pkg/m.wasm"),
      notExported: () => import("esm-pkg/private.js"),
      missing: () => import("no-such-package"),
      unknownBuiltin: () => import("node:nope"),
      vm: () => require("node:vm").runInNewContext("import('node:fs')"),
      vmEval: () => require("node:vm").runInNewContext("eval(\"import('node:fs')\")"),
      vmFunction: () => require("node:vm").runInNewContext("this.constructor.constructor(\"return import('node:fs')\")()"),
      vmCompileFunction: () => require("node:vm").compileFunction("return import('node:fs')")(),
      extStatic: () => import("ext-import"),
      extDynamic: () => import("ext:deno_web/locks.js"),
      extCore: () => import("ext-core-import"),
    };
    const out = {};
    for (const [name, start] of Object.entries(checks)) out[name] = await settle(start());
    out.requireOutside = (() => { try { require(project + "/outside/secret.mjs"); return "loaded"; } catch (e) { return e.code ?? e.name; } })();
    out.requireAddon = (() => { try { require("addon-pkg"); return "loaded"; } catch (e) { return e.code ?? e.name; } })();
    return out;
  },
  // An application's patched Module._resolveFilename that require()s an
  // ES module while the loader lexes a re-export, inside a require(esm):
  // refused (it would nest deno_core's blocking executor), not an abort.
  async reentrant() {
    const Module = require("node:module");
    const original = Module._resolveFilename;
    let inner;
    Module._resolveFilename = function (request, ...rest) {
      if (request === "./b.cjs" && inner === undefined) {
        try { require("reentrant-target"); inner = "loaded"; } catch (e) { inner = e.code; }
      }
      return original.call(this, request, ...rest);
    };
    try {
      return { value: require("reentrant-pkg").value, inner, afterwards: require("reentrant-target").t };
    } finally {
      Module._resolveFilename = original;
    }
  },
  // A user Error.prepareStackTrace runs while deno_core formats a link
  // error inside op_import_sync's blocking executor; its require(esm) is
  // refused (nesting the executor would abort the process).
  async prepareStackTrace() {
    let inner;
    const original = Error.prepareStackTrace;
    Error.prepareStackTrace = (error, callsites) => {
      if (inner === undefined) {
        inner = "called";
        try { require("stack-target"); inner = "loaded"; } catch (e) { inner = e.code; }
      }
      return `${error.name}: ${error.message}`;
    };
    try {
      let outer;
      try { require("link-error"); outer = "loaded"; } catch (e) { outer = e.name; }
      return { outer, inner, afterwards: require("stack-target").t };
    } finally {
      Error.prepareStackTrace = original;
    }
  },
  async metaResolve() {
    return (await import("meta-resolve")).check();
  },
  async hashDirectory() {
    return { value: await require("hash-pkg/dir#1/index.js").load() };
  },
  async requireApis() {
    const Module = require("node:module");
    const base = require("node:path").resolve(__dirname, "../node_modules/rq");
    const rel = (p) => (typeof p === "string" ? require("node:path").relative(base, p) : p);
    const seen = [];
    const jsLoader = Module._extensions[".js"];
    Module._extensions[".js"] = function (module, filename) { seen.push(require("node:path").basename(filename)); return jsLoader(module, filename); };
    let mjs;
    try { mjs = require(base + "/m.mjs").kind; } finally { Module._extensions[".js"] = jsLoader; }
    return {
      dotdotWithPaths: rel(require.resolve("..", { paths: [base + "/sub/deep"] })),
      createRequireUrl: rel(Module.createRequire(new URL("file://" + base + "/sub/x.js")).resolve("./index.js")),
      createRequireDir: rel(Module.createRequire(base + "/sub/").resolve("./index.js")),
      createRequireRelative: (() => { try { Module.createRequire("relative.js"); return "accepted"; } catch (e) { return e.code; } })(),
      resolvePaths: require.resolve.paths("./x").map((p) => require("node:path").basename(p)),
      findPath: rel(Module._findPath("index", [base + "/sub"])),
      findPathMissing: Module._findPath("nope", [base]),
      mjsThroughJsLoader: { kind: mjs, seen },
    };
  },
  async relativeFromBuild() {
    return { value: (await import("./m/local.mjs")).value, viaUrl: (await import(require("node:url").pathToFileURL(__dirname + "/m/local.mjs").href)).value };
  },
  async counters() {
    return { evaluations: globalThis.__counterEvaluations ?? 0 };
  },
  async crash() {
    // Uncaught: the supervisor replaces the isolate.
    setTimeout(() => { throw new Error("crash after importing"); }, 0);
    return { crashing: true };
  },
};
exports.handler = async (req, res) => {
  const name = new URL(req.url, "http://x").searchParams.get("case");
  let out;
  try {
    out = await CASES[name]();
  } catch (error) {
    out = { threw: errorOf(error) };
  }
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(out));
};
"#,
    ),
    ("dist/m/local.mjs", "export const value = 'local';\n"),
    // ---- packages ----------------------------------------------------
    (
        "node_modules/esm-pkg/package.json",
        r#"{"name":"esm-pkg","type":"module","exports":{".":"./index.js"}}"#,
    ),
    (
        "node_modules/esm-pkg/index.js",
        r#"import { join } from "node:path";
import def, { a, "not-ident" as ni, re1 } from "cjs-pkg";
import * as os from "os";
import { createRequire } from "node:module";
const require = createRequire(import.meta.url);
export const x = 1;
export const meta = {
  url: import.meta.url.endsWith("/node_modules/esm-pkg/index.js"),
  filename: import.meta.filename.endsWith("/node_modules/esm-pkg/index.js"),
  dirname: import.meta.dirname.endsWith("/node_modules/esm-pkg"),
  resolved: import.meta.resolve("cjs-pkg").endsWith("/node_modules/cjs-pkg/index.js"),
};
export const fromCjs = { def: typeof def, a, ni, re1, same: def === require("cjs-pkg") };
export const joined = join("a", "b");
export const osPlatform = typeof os.platform;
export default "esm-default";
globalThis.__esmPkgEvaluations = (globalThis.__esmPkgEvaluations ?? 0) + 1;
"#,
    ),
    ("node_modules/esm-pkg/private.js", "export default 1;\n"),
    (
        "node_modules/cjs-pkg/package.json",
        r#"{"name":"cjs-pkg","main":"index.js"}"#,
    ),
    (
        "node_modules/cjs-pkg/index.js",
        r#""use strict";
var __exportStar = function (m, e) { for (var k in m) if (k !== "default" && !Object.prototype.hasOwnProperty.call(e, k)) e[k] = m[k]; };
Object.defineProperty(exports, "__esModule", { value: true });
exports.a = 1;
exports["not-ident"] = 2;
Object.defineProperty(exports, "unsafe", { enumerable: true, get() { return 3; } });
exports.late = undefined;
__exportStar(require("./re"), exports);
setTimeout(() => { exports.late = "set later"; }, 0);
"#,
    ),
    (
        "node_modules/cjs-pkg/re.js",
        "exports.re1 = 'reexported';\n",
    ),
    (
        "node_modules/builtins-esm/package.json",
        r#"{"name":"builtins-esm","type":"module","exports":"./index.js"}"#,
    ),
    (
        "node_modules/builtins-esm/index.js",
        r#"import { request } from "node:http";
import fsDefault, { readFileSync } from "fs";
import { createRequire } from "node:module";
const require = createRequire(import.meta.url);
export const requestType = typeof request;
export const callRequest = () => { try { request("http://x"); return "called"; } catch (e) { return e.code ?? e.name; } };
export const fsSame = fsDefault === require("fs") && readFileSync === require("fs").readFileSync;
export const readOwn = readFileSync(new URL("./package.json", import.meta.url), "utf8").includes("builtins-esm");
"#,
    ),
    (
        "node_modules/mongo-like/package.json",
        r#"{"name":"mongo-like","main":"lib/index.js"}"#,
    ),
    (
        "node_modules/mongo-like/lib/index.js",
        "exports.osRelease = async () => { const os = await import('os'); return os.release(); };\n",
    ),
    (
        "node_modules/json-pkg/package.json",
        r#"{"name":"json-pkg"}"#,
    ),
    ("node_modules/json-pkg/data.json", r#"{"answer":42}"#),
    (
        "node_modules/cycle/a.mjs",
        "import { fromB } from './b.mjs';\nexport const seenFromB = fromB();\nexport function fromA() { return 'A'; }\n",
    ),
    (
        "node_modules/cycle/b.mjs",
        "import { fromA } from './a.mjs';\nexport function fromB() { return typeof fromA; }\n",
    ),
    (
        "node_modules/tla-pkg/package.json",
        r#"{"name":"tla-pkg","type":"module","exports":"./index.js"}"#,
    ),
    (
        "node_modules/tla-pkg/index.js",
        "export const v = await Promise.resolve(42);\n",
    ),
    (
        "node_modules/throws-pkg/package.json",
        r#"{"name":"throws-pkg","exports":"./index.mjs"}"#,
    ),
    (
        "node_modules/throws-pkg/index.mjs",
        "globalThis.__throwsEvaluations = (globalThis.__throwsEvaluations ?? 0) + 1;\nthrow new Error('boom ' + globalThis.__throwsEvaluations);\n",
    ),
    (
        "node_modules/counter-pkg/package.json",
        r#"{"name":"counter-pkg","exports":"./index.mjs"}"#,
    ),
    (
        "node_modules/counter-pkg/index.mjs",
        "globalThis.__counterEvaluations = (globalThis.__counterEvaluations ?? 0) + 1;\nawait null;\nexport const n = globalThis.__counterEvaluations;\n",
    ),
    (
        "node_modules/self-require/package.json",
        r#"{"name":"self-require","type":"module","exports":"./index.js"}"#,
    ),
    (
        "node_modules/self-require/index.js",
        "import { createRequire } from 'node:module';\nconst require = createRequire(import.meta.url);\nrequire('self-require');\nexport const never = 1;\n",
    ),
    (
        "node_modules/throws-esm/package.json",
        r#"{"name":"throws-esm","exports":"./i.mjs"}"#,
    ),
    (
        "node_modules/throws-esm/i.mjs",
        "throw new TypeError('thrown while required');\n",
    ),
    (
        "node_modules/sync-pkg/package.json",
        r#"{"name":"sync-pkg","exports":{"module-sync":"./sync.mjs","default":"./d.cjs"}}"#,
    ),
    (
        "node_modules/sync-pkg/sync.mjs",
        "export const kind = 'module-sync';\n",
    ),
    ("node_modules/sync-pkg/d.cjs", "exports.kind = 'default';\n"),
    ("node_modules/mjs-pkg/package.json", r#"{"name":"mjs-pkg"}"#),
    (
        "node_modules/mjs-pkg/index.mjs",
        "export const kind = 'mjs';\n",
    ),
    (
        "node_modules/ambiguous-pkg/package.json",
        r#"{"name":"ambiguous-pkg","main":"index.js"}"#,
    ),
    (
        "node_modules/ambiguous-pkg/index.js",
        "export const detected = true;\n",
    ),
    (
        "node_modules/typeless-cjs/package.json",
        r#"{"name":"typeless-cjs"}"#,
    ),
    (
        "node_modules/typeless-cjs/index.js",
        "module.exports = { kind: 'cjs' };\n",
    ),
    (
        "node_modules/dual-pkg/package.json",
        r#"{"name":"dual-pkg","exports":{"import":"./esm.mjs","require":"./cjs.cjs"}}"#,
    ),
    (
        "node_modules/dual-pkg/esm.mjs",
        "export const kind = 'esm';\n",
    ),
    ("node_modules/dual-pkg/cjs.cjs", "exports.kind = 'cjs';\n"),
    (
        "node_modules/addon-pkg/package.json",
        r#"{"name":"addon-pkg","main":"build/addon.node"}"#,
    ),
    ("node_modules/addon-pkg/build/addon.node", "\u{7f}ELF"),
    (
        "node_modules/wasm-pkg/package.json",
        r#"{"name":"wasm-pkg"}"#,
    ),
    ("node_modules/wasm-pkg/m.wasm", "\0asm"),
    (
        "node_modules/reentrant-pkg/package.json",
        r#"{"name":"reentrant-pkg","type":"module","exports":"./index.js"}"#,
    ),
    (
        "node_modules/reentrant-pkg/index.js",
        "import c from './c.cjs';\nexport const value = c.b;\n",
    ),
    (
        "node_modules/reentrant-pkg/c.cjs",
        "module.exports = require('./b.cjs');\n",
    ),
    ("node_modules/reentrant-pkg/b.cjs", "exports.b = 'b';\n"),
    (
        "node_modules/reentrant-target/package.json",
        r#"{"name":"reentrant-target","type":"module","exports":"./index.js"}"#,
    ),
    (
        "node_modules/reentrant-target/index.js",
        "export const t = 1;\n",
    ),
    (
        "node_modules/ext-import/package.json",
        r#"{"name":"ext-import","exports":"./index.mjs"}"#,
    ),
    (
        "node_modules/ext-import/index.mjs",
        "import 'ext:deno_web/locks.js';\nexport default 1;\n",
    ),
    (
        "node_modules/ext-core-import/package.json",
        r#"{"name":"ext-core-import","exports":"./index.mjs"}"#,
    ),
    (
        "node_modules/ext-core-import/index.mjs",
        "import { core } from 'ext:core/mod.js';\nexport default typeof core;\n",
    ),
    (
        "node_modules/link-error/package.json",
        r#"{"name":"link-error","type":"module","exports":"./index.js"}"#,
    ),
    (
        "node_modules/link-error/index.js",
        "import { nope } from './empty.js';\nexport const x = nope;\n",
    ),
    (
        "node_modules/link-error/empty.js",
        "export const other = 1;\n",
    ),
    (
        "node_modules/stack-target/package.json",
        r#"{"name":"stack-target","type":"module","exports":"./index.js"}"#,
    ),
    (
        "node_modules/stack-target/index.js",
        "export const t = 2;\n",
    ),
    (
        "node_modules/meta-resolve/package.json",
        r#"{"name":"meta-resolve","exports":"./index.mjs"}"#,
    ),
    (
        "node_modules/meta-resolve/index.mjs",
        "export function check() {\n  const out = {};\n  for (const s of ['https://example.com/x.js', 'data:text/javascript,1', 'ext:deno_web/locks.js', 'cjs-pkg', './missing.mjs', 'no-such-pkg']) {\n    try { out[s] = import.meta.resolve(s).replace(/^.*\\/node_modules\\//, ''); } catch (e) { out[s] = e.name; }\n  }\n  return out;\n}\n",
    ),
    (
        "node_modules/hash-pkg/package.json",
        r#"{"name":"hash-pkg"}"#,
    ),
    (
        "node_modules/hash-pkg/dir#1/index.js",
        "exports.load = async () => (await import('./x.mjs')).value;\n",
    ),
    (
        "node_modules/hash-pkg/dir#1/x.mjs",
        "export const value = 'hash';\n",
    ),
    ("node_modules/rq/package.json", r#"{"name":"rq"}"#),
    ("node_modules/rq/sub/index.js", "module.exports = 'sub';\n"),
    ("node_modules/rq/sub/deep/.keep", ""),
    ("node_modules/rq/m.mjs", "export const kind = 'mjs';\n"),
    ("outside/secret.mjs", "export default 'secret';\n"),
    ("outside/package.json", r#"{"name":"outside"}"#),
    (".env", "SECRET=1\n"),
];

fn project(label: &str) -> Project {
    let dir = std::env::temp_dir().join(format!(
        "nextrs-esm-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    for (file, content) in FILES {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
    }
    // A package linked to another (pnpm), and one linked out of the roots.
    std::os::unix::fs::symlink("esm-pkg", dir.join("node_modules/linked-esm")).unwrap();
    std::os::unix::fs::symlink("../outside", dir.join("node_modules/evil")).unwrap();
    Project(dir.canonicalize().unwrap())
}

fn start(project: &Path, isolates: usize) -> Arc<Executor> {
    let mut config = config(Limits {
        isolates,
        ..small_limits()
    });
    config.project_dir = project.to_path_buf();
    config.dist_dir = project.join("dist");
    Executor::start(config).expect("starts")
}

async fn run(executor: &Executor, project: &Path, case: &str) -> Value {
    let mut request = request("esm.js", &[]);
    request.entry = project.join("dist/esm.js");
    request.url = format!("/esm?case={case}");
    let out = collect(executor, request).await;
    assert_eq!(out.status, 200, "{case}: {}", out.text());
    let value: Value = serde_json::from_slice(&out.body).unwrap();
    assert!(value.get("threw").is_none(), "{case}: {value}");
    value
}

#[tokio::test]
async fn es_modules_load_from_node_modules() {
    let p = project("esm-only");
    let executor = start(&p.0, 1);
    let out = run(&executor, &p.0, "esmOnly").await;
    assert_eq!(out["x"], 1, "{out}");
    assert_eq!(out["def"], "esm-default");
    assert_eq!(out["joined"], "a/b");
    assert_eq!(out["osPlatform"], "function");
    assert_eq!(
        out["meta"],
        json!({ "url": true, "filename": true, "dirname": true, "resolved": true })
    );
    assert_eq!(
        out["fromCjs"],
        json!({ "def": "object", "a": 1, "ni": 2, "re1": "reexported", "same": true })
    );
    // One instance per real path (a link to the package is the package).
    let out = run(&executor, &p.0, "identity").await;
    assert_eq!(out["same"], true, "{out}");
    assert_eq!(out["linkSame"], true, "{out}");
    assert_eq!(out["evaluations"], 1, "{out}");
    // L1 (ADR): every import() failure carries ERR_MODULE_NOT_FOUND.
    assert_eq!(out["subpathNotExported"], "ERR_MODULE_NOT_FOUND", "{out}");
    let out = run(&executor, &p.0, "relativeFromBuild").await;
    assert_eq!(out, json!({ "value": "local", "viaUrl": "local" }));
    executor.shutdown();
}

#[tokio::test]
async fn commonjs_modules_import_with_node_named_exports() {
    let p = project("cjs");
    let executor = start(&p.0, 1);
    let out = run(&executor, &p.0, "commonjs").await;
    // What Node 22.20 gives for the same file: the lexer's names (not the
    // unsafe getter), `default` = module.exports (one instance with
    // require), values as they were when the module was evaluated.
    assert_eq!(
        out["keys"],
        json!(["__esModule", "a", "default", "late", "not-ident", "re1"]),
        "{out}"
    );
    assert_eq!(out["defaultIsRequire"], true);
    assert_eq!(out["a"], 1);
    assert_eq!(out["notIdent"], 2);
    assert_eq!(out["re1"], "reexported");
    assert_eq!(out["getterSkipped"], true);
    assert_eq!(out["late"], Value::Null);
    // A snapshot: a later assignment to module.exports is not seen.
    assert_eq!(out["lateLater"], json!([null, "set later"]));
    executor.shutdown();
}

#[tokio::test]
async fn node_builtins_import_as_es_modules() {
    let p = project("builtins");
    let executor = start(&p.0, 1);
    let out = run(&executor, &p.0, "builtins").await;
    assert_eq!(out["same"], true, "{out}");
    assert_eq!(out["defaultIsRequire"], true, "{out}");
    assert_eq!(out["platform"], "linux");
    assert_eq!(out["release"], "string");
    assert_eq!(out["hasNodeNames"], true);
    // node:http is not implemented: its names link (Node's shape) and a
    // call fails loudly, as require("http") does.
    assert_eq!(out["unimplementedLinks"], "function");
    assert_eq!(
        out["unimplementedThrows"], "ERR_NEXTRS_UNSUPPORTED",
        "{out}"
    );
    assert_eq!(out["fsSame"], true);
    assert_eq!(out["readOwn"], true);
    assert_eq!(out["processSame"], true);
    assert!(
        out["missingBuiltin"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("NextRS does not provide"),
        "{out}"
    );
    // The MongoDB driver's pattern: import('os') from CommonJS.
    let out = run(&executor, &p.0, "mongodbPattern").await;
    assert_eq!(out["release"], true, "{out}");
    executor.shutdown();
}

#[tokio::test]
async fn json_cycles_top_level_await_and_errors() {
    let p = project("semantics");
    let executor = start(&p.0, 1);
    let out = run(&executor, &p.0, "json").await;
    assert_eq!(out["withType"], json!({ "answer": 42 }), "{out}");
    assert!(
        out["withoutType"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("needs an import attribute of \"type: json\""),
        "{out}"
    );
    assert!(
        out["wrongType"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("is not of type \"json\""),
        "{out}"
    );
    let out = run(&executor, &p.0, "cycles").await;
    assert_eq!(out, json!({ "fromA": "A", "seenFromB": "function" }));
    let out = run(&executor, &p.0, "topLevelAwait").await;
    assert_eq!(out["v"], 42);
    // A module that throws is errored: the same error again, evaluated once.
    let out = run(&executor, &p.0, "evaluationError").await;
    assert_eq!(out["first"]["error"]["message"], "boom 1", "{out}");
    assert_eq!(out["second"]["error"]["message"], "boom 1", "{out}");
    let out = run(&executor, &p.0, "concurrent").await;
    assert_eq!(out, json!({ "allSame": true, "evaluations": 1 }));
    executor.shutdown();
}

#[tokio::test]
async fn require_loads_es_modules() {
    let p = project("require-esm");
    let executor = start(&p.0, 1);
    let out = run(&executor, &p.0, "requireEsm").await;
    assert_eq!(out["same"], true, "{out}");
    assert_eq!(out["esModule"], true, "{out}");
    assert_eq!(out["x"], 1);
    assert_eq!(out["tla"], "ERR_REQUIRE_ASYNC_MODULE", "{out}");
    assert_eq!(out["cycle"], "ERR_REQUIRE_CYCLE_MODULE", "{out}");
    // L5: the class, message and stack of an error the module throws while
    // required (deno_core rethrows a copy; its own properties are lost).
    assert_eq!(
        out["thrown"],
        json!({ "name": "TypeError", "message": "thrown while required", "stackStarts": true }),
        "{out}"
    );
    assert_eq!(out["syncCondition"], "module-sync", "{out}");
    assert_eq!(out["mjs"], "mjs");
    assert_eq!(out["features"], true);
    let out = run(&executor, &p.0, "detection").await;
    assert_eq!(out["imported"], true, "{out}");
    assert_eq!(out["sameModule"], true, "{out}");
    assert_eq!(out["cjsTypeless"], "cjs", "{out}");
    let out = run(&executor, &p.0, "reentrant").await;
    assert_eq!(
        out,
        json!({ "value": "b", "inner": "ERR_NEXTRS_UNSUPPORTED", "afterwards": 1 }),
        "{out}"
    );
    let out = run(&executor, &p.0, "prepareStackTrace").await;
    assert_eq!(
        out,
        json!({ "outer": "SyntaxError", "inner": "ERR_NEXTRS_UNSUPPORTED", "afterwards": 2 }),
        "{out}"
    );
    // import.meta.resolve refuses what import() refuses (never an
    // internal URL).
    let out = run(&executor, &p.0, "metaResolve").await;
    assert_eq!(
        out,
        json!({
            "https://example.com/x.js": "TypeError",
            "data:text/javascript,1": "TypeError",
            "ext:deno_web/locks.js": "TypeError",
            "cjs-pkg": "cjs-pkg/index.js",
            // Node: a missing file is still a URL; a missing package fails.
            "./missing.mjs": "meta-resolve/missing.mjs",
            "no-such-pkg": "TypeError",
        }),
        "{out}"
    );
    // A CommonJS module's import() resolves from its own directory, even
    // when the directory's name has a `#`.
    let out = run(&executor, &p.0, "hashDirectory").await;
    assert_eq!(out, json!({ "value": "hash" }), "{out}");
    // require()'s Node APIs (each answer is Node 22.20's for the same tree).
    let out = run(&executor, &p.0, "requireApis").await;
    assert_eq!(
        out,
        json!({
            "dotdotWithPaths": "sub/index.js",
            "createRequireUrl": "sub/index.js",
            "createRequireDir": "sub/index.js",
            "createRequireRelative": "ERR_INVALID_ARG_VALUE",
            "resolvePaths": ["dist"],
            "findPath": "sub/index.js",
            "findPathMissing": false,
            "mjsThroughJsLoader": { "kind": "mjs", "seen": ["m.mjs"] },
        }),
        "{out}"
    );
    let out = run(&executor, &p.0, "dualPackage").await;
    assert_eq!(out, json!({ "esm": "esm", "cjs": "cjs" }));
    executor.shutdown();
}

#[tokio::test]
async fn imports_stay_inside_the_read_policy() {
    let p = project("refusals");
    let executor = start(&p.0, 1);
    let out = run(&executor, &p.0, "refusals").await;
    for name in [
        "data",
        "https",
        "outside",
        "etc",
        "evil",
        "env",
        "addon",
        "wasm",
        "notExported",
        "missing",
        "unknownBuiltin",
        "vm",
        "vmEval",
        "vmFunction",
        "vmCompileFunction",
        "extStatic",
        "extDynamic",
        "extCore",
    ] {
        assert!(out[name].get("error").is_some(), "{name}: {out}");
    }
    let message = |name: &str| out[name]["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message("data").contains("Received protocol 'data:'"),
        "{out}"
    );
    assert!(
        message("outside").contains("outside the runtime's read roots"),
        "{out}"
    );
    assert!(
        message("evil").contains("outside the runtime's read roots"),
        "{out}"
    );
    assert!(
        message("env").contains("outside the runtime's read roots"),
        "{out}"
    );
    assert!(
        message("addon").contains("native addons cannot be loaded"),
        "{out}"
    );
    assert!(message("wasm").contains("\".wasm\""), "{out}");
    // Every way to reach import() from vm code is refused, as in Node.
    for name in ["vm", "vmEval", "vmFunction", "vmCompileFunction"] {
        assert_eq!(
            out[name]["error"]["code"], "ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING",
            "{name}: {out}"
        );
    }
    // The runtime's own extension modules are not importable, statically
    // (deno_core's lazy-module fallback) or dynamically.
    for name in ["extStatic", "extDynamic", "extCore"] {
        assert!(
            message(name).contains("Received protocol 'ext:'"),
            "{name}: {out}"
        );
    }
    assert_ne!(out["requireOutside"], "loaded", "{out}");
    assert_eq!(out["requireAddon"], "ERR_NEXTRS_UNSUPPORTED", "{out}");
    executor.shutdown();
}

/// Four isolates each load their own module graph, once.
#[tokio::test]
async fn graphs_are_per_isolate() {
    let p = project("isolates");
    let executor = start(&p.0, 4);
    let runs = (0..32).map(|_| run(&executor, &p.0, "concurrent"));
    for out in futures_util::future::join_all(runs).await {
        assert_eq!(out["allSame"], true, "{out}");
        assert_eq!(out["evaluations"], 1, "{out}");
    }
    executor.shutdown();
}

/// A replaced isolate starts with an empty module graph.
#[tokio::test]
async fn a_replaced_isolate_starts_with_an_empty_graph() {
    let p = project("replaced");
    let executor = start(&p.0, 1);
    let out = run(&executor, &p.0, "concurrent").await;
    assert_eq!(out["evaluations"], 1, "{out}");
    run(&executor, &p.0, "crash").await;
    assert!(
        eventually(Duration::from_secs(5), async || executor
            .metrics()
            .executors[0]
            .restarts
            == 1
            && executor.metrics().ready_executors() == 1)
        .await,
        "{:?}",
        executor.metrics().executors
    );
    let out = run(&executor, &p.0, "counters").await;
    assert_eq!(out["evaluations"], 0, "{out}");
    let out = run(&executor, &p.0, "concurrent").await;
    assert_eq!(out["evaluations"], 1, "{out}");
    executor.shutdown();
}

/// require() resolves as Node 22.20 does: the corpus's `require` cases
/// (Node's answers, tests/fixtures/esm/resolution.expected.json) through
/// the runtime's own `createRequire(...).resolve`, end to end (the
/// JavaScript entry points and the Rust resolver). Before the CommonJS
/// loader used the shared resolver, 31 of them differed.
#[tokio::test]
async fn commonjs_resolution_matches_node() {
    let corpus: Value = serde_json::from_str(include_str!("fixtures/esm/tree.json")).unwrap();
    let expected: Value =
        serde_json::from_str(include_str!("fixtures/esm/resolution.expected.json")).unwrap();
    let dir = std::env::temp_dir().join(format!("nextrs-cjs-corpus-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (file, content) in corpus["files"].as_object().unwrap() {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content.as_str().unwrap()).unwrap();
    }
    for (link, target) in corpus["links"].as_object().unwrap() {
        std::os::unix::fs::symlink(target.as_str().unwrap(), dir.join(link)).unwrap();
    }
    let root = dir.canonicalize().unwrap();
    std::fs::write(
        root.join("app/resolve-corpus.js"),
        r#"exports.handler = async (req, res) => {
  const { createRequire } = require("node:module");
  const cases = JSON.parse(require("node:fs").readFileSync(__dirname + "/cases.json", "utf8"));
  const root = require("node:path").resolve(__dirname, "..");
  const out = cases.map(({ from, specifier }) => {
    try {
      const r = createRequire(root + "/" + from).resolve(specifier);
      return { resolved: r.startsWith("/") ? require("node:path").relative(root, r) : "node:" + r.replace(/^node:/, "") };
    } catch (e) { return { code: e.code ?? e.name }; }
  });
  res.end(JSON.stringify(out));
};
"#,
    )
    .unwrap();
    let cases: Vec<&Value> = expected["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["mode"] == "require")
        .collect();
    std::fs::write(
        root.join("app/cases.json"),
        serde_json::to_vec(&cases).unwrap(),
    )
    .unwrap();
    let mut config = config(Limits {
        isolates: 1,
        ..small_limits()
    });
    config.project_dir = root.clone();
    config.dist_dir = root.join("app");
    let executor = Executor::start(config).expect("starts");
    let mut request = request("resolve-corpus.js", &[]);
    request.entry = root.join("app/resolve-corpus.js");
    let out = collect(&executor, request).await;
    let got: Vec<Value> =
        serde_json::from_slice(&out.body).unwrap_or_else(|_| panic!("{}", out.text()));
    let mut divergent = 0;
    for (case, got) in cases.iter().zip(&got) {
        let want = json!({ "resolved": case["resolved"], "code": case["code"] });
        let want: serde_json::Map<String, Value> = want
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if Value::Object(want.clone()) != *got {
            divergent += 1;
            println!(
                "DIVERGES {:?} from {}: node {} nextrs {}",
                case["specifier"],
                case["from"],
                Value::Object(want),
                got
            );
        }
    }
    executor.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(divergent, 0, "of {} require cases", cases.len());
}
