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
/// require, followed through `require("./…")` / `require("../…")` calls
/// with a literal path (as `.js`, `.cjs`, `.json` or a directory's
/// `index.js`). Regular files only. Nothing else in the project becomes
/// readable, and a build without custom handlers keeps the policy as it
/// was. A handler that requires a local module by a computed path fails to
/// load at startup, with its error.
pub fn handler_read_files(dist_dir: &Path, handlers: &[CacheHandlerFile]) -> Vec<PathBuf> {
    const LIMIT: usize = 256;
    let dist = normalize(dist_dir);
    let mut files: Vec<PathBuf> = Vec::new();
    let mut queue: Vec<PathBuf> = handlers.iter().map(|h| h.path.clone()).collect();
    while let Some(path) = queue.pop() {
        if files.len() >= LIMIT || files.contains(&path) {
            continue;
        }
        let packages = path.components().any(|c| c.as_os_str() == "node_modules");
        let regular = std::fs::metadata(&path).is_ok_and(|m| m.is_file());
        if packages || path.starts_with(&dist) || !regular {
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
            let base = normalize(&dir.join(&specifier));
            let candidates = [
                base.clone(),
                base.with_extension("js"),
                PathBuf::from(format!("{}.js", base.display())),
                PathBuf::from(format!("{}.cjs", base.display())),
                PathBuf::from(format!("{}.json", base.display())),
                base.join("index.js"),
            ];
            if let Some(found) = candidates
                .into_iter()
                .find(|c| std::fs::metadata(c).is_ok_and(|m| m.is_file()))
            {
                queue.push(found);
            }
        }
    }
    files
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

    #[test]
    fn handler_modules_follow_literal_requires() {
        let dir =
            dist_with(serde_json::json!({ "cacheHandlers": { "default": "../h/default.js" } }));
        let root = normalize(dir.path());
        std::fs::create_dir_all(root.join("h/lib")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(
            root.join("h/default.js"),
            "const m = require('./memory');\nconst c = require(\"../config.json\");\nconst l = require('./lib');\nrequire('pkg');\nrequire(`./${'x'}`);\n",
        )
        .unwrap();
        std::fs::write(
            root.join("h/memory.js"),
            "module.exports = require('./log.cjs');\n",
        )
        .unwrap();
        std::fs::write(root.join("h/log.cjs"), "module.exports = 1;\n").unwrap();
        std::fs::write(root.join("h/lib/index.js"), "module.exports = 2;\n").unwrap();
        std::fs::write(root.join("config.json"), "{}").unwrap();
        std::fs::write(root.join(".env"), "SECRET=1\n").unwrap();
        std::fs::write(root.join("h/unused.js"), "module.exports = 3;\n").unwrap();
        let dist = root.join(".next");
        let handlers = cache_handler_files(&dist);
        let mut files = handler_read_files(&dist, &handlers);
        files.sort();
        assert_eq!(
            files,
            vec![
                root.join("config.json"),
                root.join("h/default.js"),
                root.join("h/lib/index.js"),
                root.join("h/log.cjs"),
                root.join("h/memory.js"),
            ]
        );
        assert!(handler_read_files(&dist, &[]).is_empty());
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
