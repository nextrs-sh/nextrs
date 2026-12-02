//! The one use of ES module loading in the runtime: Next's compiled
//! handlers load the build's custom cache handlers (`cacheHandlers` and the
//! legacy `cacheHandler` of next.config, recorded in
//! `required-server-files.json`) with a dynamic `import()` of their file
//! URL (route-module.js `dynamicImportEsmDefault`). Next's documentation
//! writes these modules in CommonJS (`module.exports = …`).
//!
//! This loader resolves only those files. Each becomes a one-line
//! synthetic module whose default export is the CommonJS module, loaded by
//! the runtime's `require` (the same file-system policy as every other
//! module): `export default globalThis[Symbol.for(…)](path)`. Any other
//! `import()` is refused, as before. Handlers written as ES modules are not
//! supported: their `require` fails with the syntax error, which the
//! runtime reports when it loads them at startup.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use deno_core::error::ModuleLoaderError;
use deno_core::{
    ModuleLoadOptions, ModuleLoadReferrer, ModuleLoadResponse, ModuleLoader, ModuleResolveResponse,
    ModuleSource, ModuleSourceCode, ModuleSpecifier, ModuleType, ResolutionKind,
};
use deno_error::JsErrorBox;

/// The global the synthetic modules call (installed by 03_server.js).
pub(crate) const REQUIRE_HOOK: &str = "nextrs.cacheHandlerModule";

/// A custom cache handler of the build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheHandlerFile {
    /// `cacheHandlers` kind (`default`, `remote`, …), or `None` for the
    /// legacy incremental `cacheHandler`.
    pub kind: Option<String>,
    /// Absolute, lexically normalized.
    pub path: PathBuf,
}

/// The build's custom cache handler files, resolved as Next's
/// `formatDynamicImportPath(<project>/<distDir>, handler)` resolves them:
/// a `file://` URL or an absolute path as given, a relative path against
/// the dist directory.
pub fn cache_handler_files(dist_dir: &Path) -> Vec<CacheHandlerFile> {
    let Ok(bytes) = std::fs::read(dist_dir.join("required-server-files.json")) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    let config = &value["config"];
    let mut files = Vec::new();
    let mut add = |kind: Option<String>, handler: &str| {
        if let Some(path) = handler_path(dist_dir, handler) {
            files.push(CacheHandlerFile { kind, path });
        }
    };
    if let Some(handlers) = config["cacheHandlers"].as_object() {
        for (kind, handler) in handlers {
            if let Some(handler) = handler.as_str().filter(|h| !h.is_empty()) {
                add(Some(kind.clone()), handler);
            }
        }
    }
    if let Some(handler) = config["cacheHandler"].as_str().filter(|h| !h.is_empty()) {
        add(None, handler);
    }
    files
}

/// The files a build's custom cache handlers need outside the dist
/// directory and `node_modules`, which the runtime's file-system policy
/// does not otherwise allow: the handler files and the local modules they
/// require.
///
/// Local modules are found through `require("./…")` / `require("../…")`
/// calls with a literal path, resolved in the order the runtime's own
/// `require` resolves them (the path, then `.js`, `.json`, `.cjs`; not
/// directories, see [`resolve_local`]). A module is granted only
/// when Next's output file tracing also lists it (`*.nft.json`: the build's
/// tracer parses the modules, so a `require` in a comment or a string is
/// not a dependency there), and only when its real path, symlinks
/// resolved, lies inside `roots` (the project and, in a monorepo, the
/// workspace root). A handler file outside `roots` is not granted at all:
/// loading it fails at startup with the read policy's error. Regular files
/// only; nothing else in the project becomes readable, and a build without
/// custom handlers keeps the policy as it was. A handler that requires a
/// local module by a computed path fails to load at startup, with its
/// error.
pub fn handler_read_files(
    dist_dir: &Path,
    roots: &[PathBuf],
    handlers: &[CacheHandlerFile],
) -> Vec<PathBuf> {
    const LIMIT: usize = 256;
    if handlers.is_empty() {
        return Vec::new();
    }
    let dist = normalize(dist_dir);
    let roots: Vec<PathBuf> = roots.iter().filter_map(|r| r.canonicalize().ok()).collect();
    // The real path of a regular file inside the roots, outside the dist
    // directory and every node_modules (those are readable anyway).
    let grantable = |path: &Path| -> Option<PathBuf> {
        let real = path.canonicalize().ok()?;
        let regular = std::fs::metadata(&real).is_ok_and(|m| m.is_file());
        let packages = |p: &Path| p.components().any(|c| c.as_os_str() == "node_modules");
        let inside = roots.iter().any(|root| real.starts_with(root));
        (regular
            && inside
            && !packages(path)
            && !packages(&real)
            && !real.starts_with(&dist)
            && !path.starts_with(&dist))
        .then_some(real)
    };
    let traced = traced_local_files(&dist);
    let mut files: Vec<PathBuf> = Vec::new();
    let mut queue: Vec<PathBuf> = Vec::new();
    for handler in handlers {
        match grantable(&handler.path) {
            Some(real) => queue.push(real),
            None => tracing::warn!(
                handler = %handler.path.display(),
                "custom cache handler is not a regular file inside the project \
                 (or the workspace root); it is not made readable and will fail to load"
            ),
        }
    }
    while let Some(path) = queue.pop() {
        if files.len() >= LIMIT || files.contains(&path) {
            continue;
        }
        files.push(path.clone());
        if path.extension().is_some_and(|e| e == "json") {
            continue;
        }
        let (Ok(source), Some(dir)) = (std::fs::read_to_string(&path), path.parent()) else {
            continue;
        };
        for specifier in local_requires(&source) {
            let Some(found) = resolve_local(&normalize(&dir.join(&specifier))) else {
                continue;
            };
            let Some(real) = grantable(&found) else {
                continue;
            };
            if traced.contains(&normalize(&found)) || traced.contains(&real) {
                queue.push(real);
            }
        }
    }
    files
}

/// The file a relative `require` names, in the order the runtime's
/// `require` tries files (`02_node.js` `resolvePath`: the path, then `.js`,
/// `.json`, `.cjs`; native addons are refused). Directories are not
/// resolved: the runtime's `require` stats a directory before reading its
/// `package.json` `main` or `index`, and the read policy grants single
/// files, so a handler's `require("./dir")` fails at startup whatever is
/// granted here (require the file instead).
fn resolve_local(base: &Path) -> Option<PathBuf> {
    const EXTENSIONS: [&str; 3] = [".js", ".json", ".cjs"];
    let is_file = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.is_file());
    if is_file(base) {
        return Some(base.to_path_buf());
    }
    EXTENSIONS
        .iter()
        .map(|ext| PathBuf::from(format!("{}{ext}", base.display())))
        .find(|p| is_file(p))
}

/// The project-local files (outside the dist directory and every
/// `node_modules`) that the build's output file traces list:
/// `next-server.js.nft.json` (webpack builds trace the cache handlers
/// there) and every `*.nft.json` under `server/` (Turbopack traces them
/// with each route). Bounded; empty when the build has no traces.
fn traced_local_files(dist: &Path) -> std::collections::HashSet<PathBuf> {
    const MAX_TRACES: usize = 20_000;
    const MAX_TRACE_BYTES: u64 = 16 * 1024 * 1024;
    let mut traces = vec![dist.join("next-server.js.nft.json")];
    let mut dirs = vec![dist.join("server")];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if traces.len() >= MAX_TRACES {
                break;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file() && path.to_string_lossy().ends_with(".nft.json") {
                traces.push(path);
            }
        }
    }
    let mut local = std::collections::HashSet::new();
    for trace in traces {
        if !std::fs::metadata(&trace).is_ok_and(|m| m.is_file() && m.len() <= MAX_TRACE_BYTES) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&trace) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let (Some(files), Some(base)) = (value["files"].as_array(), trace.parent()) else {
            continue;
        };
        for file in files.iter().filter_map(serde_json::Value::as_str) {
            let path = normalize(&base.join(file));
            let packages = path.components().any(|c| c.as_os_str() == "node_modules");
            if !packages && !path.starts_with(dist) {
                local.insert(path);
            }
        }
    }
    // Every route's trace repeats the same handler closure: canonicalize
    // each distinct path once.
    let real: Vec<PathBuf> = local.iter().filter_map(|p| p.canonicalize().ok()).collect();
    local.extend(real);
    local
}

/// The literal relative specifiers of `require(...)` calls in `source`.
fn local_requires(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find("require(") {
        rest = &rest[at + "require(".len()..];
        let trimmed = rest.trim_start();
        let Some(quote) = trimmed
            .chars()
            .next()
            .filter(|c| matches!(c, '"' | '\'' | '`'))
        else {
            continue;
        };
        let body = &trimmed[1..];
        let Some(end) = body.find(quote) else {
            continue;
        };
        let specifier = &body[..end];
        if (specifier.starts_with("./") || specifier.starts_with("../"))
            && !specifier.contains("${")
        {
            out.push(specifier.to_owned());
        }
    }
    out
}

fn handler_path(dist_dir: &Path, handler: &str) -> Option<PathBuf> {
    let path = if handler.starts_with("file://") {
        ModuleSpecifier::parse(handler).ok()?.to_file_path().ok()?
    } else {
        let path = Path::new(handler);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            dist_dir.join(path)
        }
    };
    Some(normalize(&path))
}

/// `path.join`'s normalization: `.` and `..` removed lexically.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolves `import()` of the build's cache handler files only.
pub(crate) struct CacheHandlerLoader {
    /// Normalized path -> the path given to the require hook.
    allowed: HashMap<PathBuf, PathBuf>,
}

impl CacheHandlerLoader {
    pub(crate) fn new(files: &[CacheHandlerFile]) -> Self {
        let mut allowed = HashMap::new();
        for file in files {
            allowed.insert(file.path.clone(), file.path.clone());
            // A handler reached through a symlink is the same file.
            if let Ok(real) = file.path.canonicalize() {
                allowed.insert(real, file.path.clone());
            }
        }
        Self { allowed }
    }

    fn lookup(&self, specifier: &ModuleSpecifier) -> Option<&PathBuf> {
        if specifier.scheme() != "file" {
            return None;
        }
        let path = normalize(&specifier.to_file_path().ok()?);
        self.allowed.get(&path).or_else(|| {
            let real = path.canonicalize().ok()?;
            self.allowed.get(&real)
        })
    }
}

fn refused(specifier: &str) -> ModuleLoaderError {
    JsErrorBox::generic(format!(
        "NextRS loads no ES modules except the build's custom cache handlers \
         (cacheHandlers, cacheHandler): import(\"{specifier}\") is not supported"
    ))
}

impl ModuleLoader for CacheHandlerLoader {
    fn resolve(
        &self,
        specifier: &str,
        _referrer: &str,
        kind: ResolutionKind,
    ) -> ModuleResolveResponse {
        if !matches!(kind, ResolutionKind::DynamicImport) {
            return Err(refused(specifier));
        }
        let url = ModuleSpecifier::parse(specifier).map_err(|_| refused(specifier))?;
        match self.lookup(&url) {
            Some(_) => Ok(url),
            None => Err(refused(specifier)),
        }
    }

    fn load(
        &self,
        specifier: &ModuleSpecifier,
        _maybe_referrer: Option<&ModuleLoadReferrer>,
        _options: ModuleLoadOptions,
    ) -> ModuleLoadResponse {
        let Some(path) = self.lookup(specifier) else {
            return ModuleLoadResponse::Sync(Err(refused(specifier.as_str())));
        };
        let path = serde_json::to_string(&path.to_string_lossy()).expect("a string serializes");
        let hook = serde_json::to_string(REQUIRE_HOOK).expect("a string serializes");
        let code = format!("export default globalThis[Symbol.for({hook})]({path});\n");
        ModuleLoadResponse::Sync(Ok(ModuleSource::new(
            ModuleType::JavaScript,
            ModuleSourceCode::String(code.into()),
            specifier,
            None,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn dist_with(config: serde_json::Value) -> Dir {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = Dir(std::env::temp_dir().join(format!(
            "nextrs-modules-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )));
        let dist = dir.path().join(".next");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(
            dist.join("required-server-files.json"),
            serde_json::to_vec(&serde_json::json!({ "config": config })).unwrap(),
        )
        .unwrap();
        dir
    }

    #[test]
    fn handler_files_resolve_as_next_resolves_them() {
        let dir = dist_with(serde_json::json!({
            "cacheHandlers": { "default": "../cache-handlers/default.js", "remote": "/abs/remote.js", "empty": "" },
            "cacheHandler": "file:///abs/legacy.js",
        }));
        let dist = dir.path().join(".next");
        let mut files = cache_handler_files(&dist);
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let mut expected = vec![
            CacheHandlerFile {
                kind: None,
                path: PathBuf::from("/abs/legacy.js"),
            },
            CacheHandlerFile {
                kind: Some("remote".into()),
                path: PathBuf::from("/abs/remote.js"),
            },
            CacheHandlerFile {
                kind: Some("default".into()),
                path: normalize(&dir.path().join("cache-handlers/default.js")),
            },
        ];
        expected.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(files, expected);
    }

    /// A trace file as Next writes it: paths relative to the trace.
    fn trace(dist: &Path, at: &str, files: &[&Path]) {
        let trace = dist.join(at);
        std::fs::create_dir_all(trace.parent().unwrap()).unwrap();
        let base = trace.parent().unwrap();
        let rel: Vec<String> = files
            .iter()
            .map(|f| {
                let depth = base
                    .strip_prefix(dist.parent().unwrap())
                    .unwrap()
                    .components()
                    .count();
                format!(
                    "{}{}",
                    "../".repeat(depth),
                    f.strip_prefix(dist.parent().unwrap()).unwrap().display()
                )
            })
            .collect();
        std::fs::write(
            &trace,
            serde_json::to_vec(&serde_json::json!({ "version": 1, "files": rel })).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn handler_modules_follow_literal_requires_the_build_traced() {
        let dir =
            dist_with(serde_json::json!({ "cacheHandlers": { "default": "../h/default.js" } }));
        let root = normalize(&dir.path().canonicalize().unwrap());
        std::fs::create_dir_all(root.join("h/lib")).unwrap();
        std::fs::create_dir_all(root.join("h/pkgdir/dist")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(
            root.join("h/default.js"),
            "const m = require('./memory');\nconst c = require(\"../config.json\");\n\
             const l = require('./lib');\nconst p = require('./pkgdir');\nrequire('pkg');\n\
             require(`./${'x'}`);\n// require('./commented')\nconst v = require('./data.v1');\n",
        )
        .unwrap();
        std::fs::write(
            root.join("h/memory.js"),
            "module.exports = require('./log.cjs');\n",
        )
        .unwrap();
        std::fs::write(root.join("h/log.cjs"), "module.exports = 1;\n").unwrap();
        std::fs::write(root.join("h/lib/index.js"), "module.exports = 2;\n").unwrap();
        std::fs::write(
            root.join("h/pkgdir/package.json"),
            r#"{"main":"dist/main"}"#,
        )
        .unwrap();
        std::fs::write(root.join("h/pkgdir/dist/main.js"), "module.exports = 4;\n").unwrap();
        std::fs::write(root.join("h/commented.js"), "module.exports = 5;\n").unwrap();
        // `./data.v1` is data.v1, data.v1.js, …: never data.js.
        std::fs::write(root.join("h/data.js"), "module.exports = 6;\n").unwrap();
        std::fs::write(root.join("config.json"), "{}").unwrap();
        std::fs::write(root.join(".env"), "SECRET=1\n").unwrap();
        std::fs::write(root.join("h/unused.js"), "module.exports = 3;\n").unwrap();
        let dist = root.join(".next");
        let traced: Vec<PathBuf> = [
            "h/default.js",
            "h/memory.js",
            "h/log.cjs",
            "h/lib/index.js",
            "h/pkgdir/dist/main.js",
            "h/data.js",
            "config.json",
        ]
        .iter()
        .map(|f| root.join(f))
        .collect();
        let traced_refs: Vec<&Path> = traced.iter().map(PathBuf::as_path).collect();
        trace(&dist, "server/app/page.js.nft.json", &traced_refs);
        let handlers = cache_handler_files(&dist);
        let mut files = handler_read_files(&dist, std::slice::from_ref(&root), &handlers);
        files.sort();
        assert_eq!(
            files,
            vec![
                root.join("config.json"),
                root.join("h/default.js"),
                root.join("h/log.cjs"),
                root.join("h/memory.js"),
            ]
        );
        // Directory requires (`./lib` → index.js, `./pkgdir` → its main)
        // are not granted: the runtime's require cannot stat a directory
        // under single-file grants, so they would fail to load anyway.
        assert!(handler_read_files(&dist, std::slice::from_ref(&root), &[]).is_empty());

        // A module the walk finds but the build did not trace (here: a
        // trace that lists the handler only) is not granted.
        std::fs::remove_dir_all(dist.join("server")).unwrap();
        trace(
            &dist,
            "next-server.js.nft.json",
            &[&root.join("h/default.js")],
        );
        assert_eq!(
            handler_read_files(&dist, std::slice::from_ref(&root), &handlers),
            vec![root.join("h/default.js")]
        );
        // No traces at all: the handler file only.
        std::fs::remove_file(dist.join("next-server.js.nft.json")).unwrap();
        assert_eq!(
            handler_read_files(&dist, std::slice::from_ref(&root), &handlers),
            vec![root.join("h/default.js")]
        );
    }

    #[test]
    fn handler_files_outside_the_roots_are_not_granted() {
        let dir = dist_with(serde_json::json!({ "cacheHandlers": { "default": "../app/h.js" } }));
        let base = normalize(&dir.path().canonicalize().unwrap());
        let root = base.join("app");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(base.join("elsewhere")).unwrap();
        std::fs::write(base.join("elsewhere/secret.js"), "module.exports = 1;\n").unwrap();
        std::fs::write(base.join("elsewhere/handler.js"), "module.exports = 2;\n").unwrap();
        // The handler requires a link that leads out of the project.
        std::os::unix::fs::symlink(base.join("elsewhere/secret.js"), root.join("link.js")).unwrap();
        std::fs::write(root.join("h.js"), "module.exports = require('./link');\n").unwrap();
        let dist = base.join(".next");
        trace(
            &dist,
            "server/app/page.js.nft.json",
            &[&root.join("h.js"), &root.join("link.js")],
        );
        let handlers = cache_handler_files(&dist);
        assert_eq!(
            handler_read_files(&dist, std::slice::from_ref(&root), &handlers),
            vec![root.join("h.js")]
        );
        // A handler file outside the roots (an absolute path, or one
        // reached through a link) is not granted at all.
        let outside = [CacheHandlerFile {
            kind: Some("default".into()),
            path: base.join("elsewhere/handler.js"),
        }];
        assert!(handler_read_files(&dist, std::slice::from_ref(&root), &outside).is_empty());
        std::os::unix::fs::symlink(base.join("elsewhere/handler.js"), root.join("h2.js")).unwrap();
        let linked = [CacheHandlerFile {
            kind: Some("default".into()),
            path: root.join("h2.js"),
        }];
        assert!(handler_read_files(&dist, std::slice::from_ref(&root), &linked).is_empty());
        // The workspace root, when given, is a root too.
        assert_eq!(
            handler_read_files(&dist, &[root, base.join("elsewhere")], &outside),
            vec![base.join("elsewhere/handler.js")]
        );
    }

    #[test]
    fn literal_requires_only() {
        assert_eq!(
            local_requires(
                "require('./a'); require( \"../b.js\" ); require(x); require('c'); require(`./${y}`);"
            ),
            vec!["./a".to_owned(), "../b.js".to_owned()]
        );
    }

    #[test]
    fn no_config_no_handlers() {
        let dir = dist_with(serde_json::json!({ "cacheHandlers": {} }));
        assert!(cache_handler_files(&dir.path().join(".next")).is_empty());
        assert!(cache_handler_files(Path::new("/nonexistent/.next")).is_empty());
    }

    #[test]
    fn only_the_handlers_resolve() {
        let loader = CacheHandlerLoader::new(&[CacheHandlerFile {
            kind: Some("default".into()),
            path: PathBuf::from("/proj/cache-handlers/default.js"),
        }]);
        let ok = loader.resolve(
            "file:///proj/.next/../cache-handlers/default.js",
            "",
            ResolutionKind::DynamicImport,
        );
        assert!(ok.is_ok(), "{ok:?}");
        for (specifier, kind) in [
            (
                "file:///proj/cache-handlers/other.js",
                ResolutionKind::DynamicImport,
            ),
            ("file:///etc/passwd", ResolutionKind::DynamicImport),
            ("https://example.com/x.js", ResolutionKind::DynamicImport),
            ("node:fs", ResolutionKind::DynamicImport),
            (
                "file:///proj/cache-handlers/default.js",
                ResolutionKind::Import,
            ),
        ] {
            assert!(loader.resolve(specifier, "", kind).is_err(), "{specifier}");
        }
    }

    #[test]
    fn the_module_defaults_to_the_commonjs_export() {
        let loader = CacheHandlerLoader::new(&[CacheHandlerFile {
            kind: None,
            path: PathBuf::from("/proj/h\"andler.js"),
        }]);
        let url = ModuleSpecifier::from_file_path("/proj/h\"andler.js").unwrap();
        let ModuleLoadResponse::Sync(Ok(source)) = loader.load(
            &url,
            None,
            ModuleLoadOptions {
                is_dynamic_import: true,
                is_synchronous: false,
                requested_module_type: deno_core::RequestedModuleType::None,
            },
        ) else {
            panic!("not loaded");
        };
        let ModuleSourceCode::String(code) = &source.code else {
            panic!("not a string");
        };
        assert_eq!(
            code.as_str(),
            "export default globalThis[Symbol.for(\"nextrs.cacheHandlerModule\")](\"/proj/h\\\"andler.js\");\n"
        );
    }
}
