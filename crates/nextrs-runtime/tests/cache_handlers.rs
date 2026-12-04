//! Custom cache handlers loaded with `import()`: Next's compiled handlers
//! import the build's `cacheHandlers` and `cacheHandler` modules by file
//! URL. The runtime resolves only those files (to the CommonJS module) and
//! refuses every other `import()`; a handler that cannot load as CommonJS
//! fails the isolate's start with its error. A small project in a temporary
//! directory stands in for a build.
mod common;

use std::path::{Path, PathBuf};

use common::*;
use nextrs_runtime::{Executor, Limits};
use serde_json::Value;

struct Project(PathBuf);
impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `handlers/default.js` as the default `cacheHandlers` entry and
/// `handlers/legacy.js` as `cacheHandler` (`handlers/helper.js` is
/// required by the default one), and `dist/import.js`, a handler that
/// imports the file URL its query names, or with `?probe=1` tries what
/// application code must not reach.
fn project(label: &str, default_handler: &str) -> Project {
    let dir = std::env::temp_dir().join(format!(
        "nextrs-cache-handlers-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("dist")).unwrap();
    std::fs::create_dir_all(dir.join("handlers")).unwrap();
    std::fs::write(
        dir.join("dist/required-server-files.json"),
        serde_json::to_vec(&serde_json::json!({ "config": {
            "cacheHandlers": { "default": "../handlers/default.js" },
            "cacheHandler": "../handlers/legacy.js",
        }}))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(dir.join("handlers/default.js"), default_handler).unwrap();

    std::fs::write(
        dir.join("handlers/helper.js"),
        "module.exports = { marker: 'helper' };\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("handlers/legacy.js"),
        "module.exports = class Legacy { async revalidateTag() { return 'legacy'; } };\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("handlers/other.js"),
        "module.exports = { marker: 'other' };\n",
    )
    .unwrap();
    std::fs::write(dir.join("secret.txt"), "not for JavaScript\n").unwrap();
    // A route's output file trace, as Turbopack writes it: the handler
    // closure (the runtime grants a handler's local modules only when the
    // build traced them).
    std::fs::create_dir_all(dir.join("dist/server/app")).unwrap();
    std::fs::write(
        dir.join("dist/server/app/page.js.nft.json"),
        serde_json::to_vec(&serde_json::json!({ "version": 1, "files": [
            "../../../handlers/default.js",
            "../../../handlers/helper.js",
            "../../../handlers/legacy.js",
        ]}))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("dist/import.js"),
        r#"exports.handler = async (req, res) => {
  const params = new URL(req.url, "http://x").searchParams;
  const target = params.get("url");
  const out = {};
  if (params.get("probe")) {
    const hook = globalThis[Symbol.for("nextrs.cacheHandlerModule")];
    try { hook(params.get("probe")); out.hook = "loaded"; } catch (error) { out.hook = error.name; }
    try { require(params.get("probe")); out.require = "loaded"; } catch (error) { out.require = error.code ?? error.name; }
    try { require("node:fs").readFileSync(params.get("probe")); out.read = "read"; } catch (error) { out.read = error.code ?? error.name; }
    res.setHeader("content-type", "application/json");
    return res.end(JSON.stringify(out));
  }
  try {
    const mod = await import(target);
    const value = mod.default || mod;
    out.ok = true;
    out.marker = value.marker ?? null;
    out.name = typeof value === "function" ? value.name : null;
    if (typeof value === "function") out.revalidated = await new value({}).revalidateTag(["t"]);
  } catch (error) {
    out.ok = false;
    out.error = String(error?.message ?? error);
  }
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(out));
};
"#,
    )
    .unwrap();
    Project(dir)
}

fn start(project: &Path) -> Result<std::sync::Arc<Executor>, String> {
    let mut config = config(Limits {
        isolates: 1,
        ..small_limits()
    });
    config.project_dir = project.to_path_buf();
    config.dist_dir = project.join("dist");
    config.cache = Some(nextrs_runtime::CacheConfig::default());
    Executor::start(config).map_err(|e| e.to_string())
}

async fn import(executor: &Executor, project: &Path, url: &str) -> Value {
    let mut request = request("import.js", &[]);
    request.entry = project.join("dist/import.js");
    request.url = format!("/import?url={}", encode(url));
    let out = collect(executor, request).await;
    assert_eq!(out.status, 200, "{}", out.text());
    serde_json::from_slice(&out.body).unwrap()
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn file_url(path: &Path) -> String {
    format!("file://{}", path.display())
}

#[tokio::test]
async fn the_builds_handlers_load_and_nothing_else_does() {
    let p = project(
        "load",
        "const h = require('./helper');\nmodule.exports = { marker: h.marker };\n",
    );
    let executor = start(&p.0).expect("starts");
    // The default handler, as Next names it (`<dist>/../handlers/…`), and
    // its own module (required from it, outside dist and node_modules).
    let out = import(
        &executor,
        &p.0,
        &format!("file://{}/dist/../handlers/default.js", p.0.display()),
    )
    .await;
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["marker"], "helper", "{out}");
    // The legacy handler: its class, wrapped so that revalidations also
    // reach the shared store, keeps its name and result.
    let out = import(&executor, &p.0, &file_url(&p.0.join("handlers/legacy.js"))).await;
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["name"], "Legacy", "{out}");
    assert_eq!(out["revalidated"], "legacy", "{out}");
    // …and the shared store recorded that revalidation.
    assert!(executor.tags_revalidated_since(&["t".to_owned()], 0));
    // A project file that is not a handler module (`other.js` is beside
    // them but required by none): not through the hook, require or fs.
    let mut probe_request = request("import.js", &[]);
    probe_request.entry = p.0.join("dist/import.js");
    probe_request.url = format!(
        "/import?probe={}",
        encode(&p.0.join("handlers/other.js").display().to_string())
    );
    let out = collect(&executor, probe_request).await;
    let out: Value = serde_json::from_slice(&out.body).unwrap();
    assert_eq!(out["hook"], "TypeError", "{out}");
    assert_ne!(out["require"], "loaded", "{out}");
    assert_ne!(out["read"], "read", "{out}");
    // Anything the read policy does not allow is refused: another file
    // beside them, a file outside, other schemes, a file that does not
    // exist. (Modules inside the read roots, such as node: built-ins,
    // import as ES modules; tests/esm.rs.)
    for url in [
        file_url(&p.0.join("handlers/other.js")),
        file_url(&p.0.join("secret.txt")),
        "file:///etc/passwd".to_owned(),
        "https://example.com/x.js".to_owned(),
        "./default.js".to_owned(),
    ] {
        let out = import(&executor, &p.0, &url).await;
        assert_eq!(out["ok"], false, "{url}: {out}");
    }
    executor.shutdown();
}

/// Handlers written as ES modules load as Next loads them (`import()`):
/// a `.js` file with module syntax and no package `type` (Node 22 detects
/// it), its own modules imported by relative path (granted only when the
/// build traced them), and a legacy `cacheHandler` class whose
/// revalidations still reach the shared store.
#[tokio::test]
async fn es_module_handlers_load_as_next_loads_them() {
    let p = project(
        "esm",
        "import { marker } from './esm-helper.mjs';\nexport default { marker };\n",
    );
    std::fs::write(
        p.0.join("handlers/esm-helper.mjs"),
        "export const marker = 'esm-helper';\n",
    )
    .unwrap();
    std::fs::write(
        p.0.join("handlers/legacy.mjs"),
        "export default class LegacyEsm { async revalidateTag() { return 'legacy-esm'; } }\n",
    )
    .unwrap();
    std::fs::write(
        p.0.join("dist/required-server-files.json"),
        serde_json::to_vec(&serde_json::json!({ "config": {
            "cacheHandlers": { "default": "../handlers/default.js" },
            "cacheHandler": "../handlers/legacy.mjs",
        }}))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        p.0.join("dist/server/app/page.js.nft.json"),
        serde_json::to_vec(&serde_json::json!({ "version": 1, "files": [
            "../../../handlers/default.js",
            "../../../handlers/esm-helper.mjs",
            "../../../handlers/legacy.mjs",
        ]}))
        .unwrap(),
    )
    .unwrap();
    let executor = start(&p.0).expect("starts");
    let out = import(&executor, &p.0, &file_url(&p.0.join("handlers/default.js"))).await;
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["marker"], "esm-helper", "{out}");
    let out = import(&executor, &p.0, &file_url(&p.0.join("handlers/legacy.mjs"))).await;
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["name"], "LegacyEsm", "{out}");
    assert_eq!(out["revalidated"], "legacy-esm", "{out}");
    assert!(executor.tags_revalidated_since(&["t".to_owned()], 0));
    // Files beside them that the handlers do not import stay unreadable.
    let out = import(&executor, &p.0, &file_url(&p.0.join("handlers/other.js"))).await;
    assert_eq!(out["ok"], false, "{out}");
    executor.shutdown();
}

/// An ES module handler's import that the build did not trace is not
/// granted, and a handler that cannot load fails the start with its error.
#[tokio::test]
async fn an_es_module_handler_that_cannot_load_fails_the_start() {
    let p = project(
        "esm-untraced",
        "import { marker } from './untraced.mjs';\nexport default { marker };\n",
    );
    std::fs::write(
        p.0.join("handlers/untraced.mjs"),
        "export const marker = 'never';\n",
    )
    .unwrap();
    let Err(error) = start(&p.0) else {
        panic!("a handler whose import is not readable must stop the start");
    };
    assert!(
        error.contains("handlers/default.js could not be loaded"),
        "{error}"
    );
    assert!(error.contains("untraced.mjs"), "{error}");
    assert!(
        error.contains("outside the runtime's read roots"),
        "{error}"
    );
}

#[tokio::test]
async fn a_build_without_handlers_imports_nothing() {
    let p = project("none", "module.exports = {};\n");
    std::fs::write(
        p.0.join("dist/required-server-files.json"),
        r#"{"config":{"cacheHandlers":{}}}"#,
    )
    .unwrap();
    let executor = start(&p.0).expect("starts");
    let out = import(&executor, &p.0, &file_url(&p.0.join("handlers/default.js"))).await;
    assert_eq!(out["ok"], false, "{out}");
    executor.shutdown();
}

/// A local module the build did not trace is not readable, even when a
/// handler requires it literally: the handler fails to load (the runtime
/// grants only what Next's output file tracing lists).
#[tokio::test]
async fn an_untraced_local_module_is_not_granted() {
    let p = project(
        "untraced",
        "const h = require('./other');\nmodule.exports = { marker: h.marker };\n",
    );
    let Err(error) = start(&p.0) else {
        panic!("a handler requiring an untraced module must stop the start");
    };
    assert!(
        error.contains("handlers/default.js could not be loaded"),
        "{error}"
    );
}

/// What an ES module handler can reach at run time: its literal imports
/// that the build traced, and nothing else, even files the build's traces
/// list. A computed `import()` of a traced handler file, the project's
/// `.env`, `next.config.js` and `package.json`, a link that leads out of
/// the project and a file outside it are refused, as imports and as reads
/// (next start would load or read each of them).
#[tokio::test]
async fn an_es_module_handler_reaches_only_its_literal_traced_imports() {
    let p = project(
        "esm-reach",
        r#"import { marker } from './esm-helper.mjs';
import { readFileSync } from 'node:fs';
globalThis[Symbol.for('nextrs-test.handler-probe')] = async (kind, specifier) => {
  try {
    if (kind === 'read') {
      readFileSync(new URL(specifier, import.meta.url));
      return 'read';
    }
    const ns = await import(specifier);
    return 'loaded:' + (ns.marker ?? ns.default?.marker ?? '');
  } catch (error) {
    return 'refused:' + error.name + ': ' + String(error.message);
  }
};
export default { marker };
"#,
    );
    let outside = p.0.with_file_name(format!(
        "{}-outside",
        p.0.file_name().unwrap().to_string_lossy()
    ));
    std::fs::create_dir_all(&outside).unwrap();
    let _outside = Project(outside.clone());
    std::fs::write(
        outside.join("outside.mjs"),
        "export const marker = 'outside';\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(outside.join("outside.mjs"), p.0.join("handlers/link.mjs")).unwrap();
    for (file, text) in [
        (
            "handlers/esm-helper.mjs",
            "export const marker = 'esm-helper';\n",
        ),
        (
            "handlers/computed.mjs",
            "export const marker = 'computed';\n",
        ),
        (".env", "SECRET=not-for-javascript\n"),
        (
            "next.config.js",
            "module.exports = { marker: 'next-config' };\n",
        ),
        ("package.json", "{\"name\":\"project\"}\n"),
    ] {
        std::fs::write(p.0.join(file), text).unwrap();
    }
    // The build's traces list every one of them (Turbopack traces a
    // computed `"./" + name` import as a pattern, and the project's
    // package.json): tracing alone grants nothing.
    std::fs::write(
        p.0.join("dist/server/app/page.js.nft.json"),
        serde_json::to_vec(&serde_json::json!({ "version": 1, "files": [
            "../../../handlers/default.js",
            "../../../handlers/esm-helper.mjs",
            "../../../handlers/computed.mjs",
            "../../../handlers/link.mjs",
            "../../../handlers/legacy.js",
            "../../../handlers/helper.js",
            "../../../.env",
            "../../../next.config.js",
            "../../../package.json",
        ]}))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        p.0.join("dist/handler-probe.js"),
        r#"exports.handler = async (req, res) => {
  const params = new URL(req.url, "http://x").searchParams;
  const probe = globalThis[Symbol.for("nextrs-test.handler-probe")];
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify({ out: await probe(params.get("kind"), params.get("specifier")) }));
};
"#,
    )
    .unwrap();
    let executor = start(&p.0).expect("starts");
    let probe = async |kind: &str, specifier: &str| -> String {
        let mut request = request("handler-probe.js", &[]);
        request.entry = p.0.join("dist/handler-probe.js");
        request.url = format!("/probe?kind={kind}&specifier={}", encode(specifier));
        let out = collect(&executor, request).await;
        assert_eq!(out.status, 200, "{}", out.text());
        let value: Value = serde_json::from_slice(&out.body).unwrap();
        value["out"].as_str().unwrap().to_owned()
    };
    // The positive control: a literal, traced import, imported again.
    assert_eq!(
        probe("import", "./esm-helper.mjs").await,
        "loaded:esm-helper"
    );
    assert_eq!(probe("read", "./esm-helper.mjs").await, "read");
    let outside_url = format!("file://{}", outside.join("outside.mjs").display());
    for specifier in [
        "./computed.mjs",
        "./link.mjs",
        "../.env",
        "../next.config.js",
        "../package.json",
        outside_url.as_str(),
        "file:///etc/passwd",
    ] {
        let imported = probe("import", specifier).await;
        assert!(
            imported.starts_with("refused:"),
            "import {specifier}: {imported}"
        );
        let read = probe("read", specifier).await;
        assert!(read.starts_with("refused:"), "read {specifier}: {read}");
    }
    // A refused import does not disturb the handler or its isolate.
    assert_eq!(
        probe("import", "./esm-helper.mjs").await,
        "loaded:esm-helper"
    );
    executor.shutdown();
}

/// An ES module handler whose static import goes through a link that leads
/// out of the project fails the start, even though the build traced the
/// link (next start would load it).
#[tokio::test]
async fn an_es_module_handler_importing_through_an_escaping_link_fails_the_start() {
    let p = project(
        "esm-escape",
        "import { marker } from './escape/outside.mjs';\nexport default { marker };\n",
    );
    let outside = p.0.with_file_name(format!(
        "{}-outside",
        p.0.file_name().unwrap().to_string_lossy()
    ));
    std::fs::create_dir_all(&outside).unwrap();
    let _outside = Project(outside.clone());
    std::fs::write(
        outside.join("outside.mjs"),
        "export const marker = 'outside';\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, p.0.join("handlers/escape")).unwrap();
    std::fs::write(
        p.0.join("dist/server/app/page.js.nft.json"),
        serde_json::to_vec(&serde_json::json!({ "version": 1, "files": [
            "../../../handlers/default.js",
            "../../../handlers/escape/outside.mjs",
            "../../../handlers/legacy.js",
        ]}))
        .unwrap(),
    )
    .unwrap();
    let Err(error) = start(&p.0) else {
        panic!("a handler importing through an escaping link must stop the start");
    };
    assert!(
        error.contains("handlers/default.js could not be loaded"),
        "{error}"
    );
    assert!(error.contains("outside.mjs"), "{error}");
}
