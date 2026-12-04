//! The build's custom cache handlers (`cacheHandlers` and the legacy
//! `cacheHandler` of next.config, recorded in `required-server-files.json`)
//! and the files they need. Next's compiled handlers load them with a
//! dynamic `import()` of their file URL (route-module.js
//! `dynamicImportEsmDefault`); the module loader (`esm::loader`) serves a
//! CommonJS handler as a one-line module whose default export is the
//! runtime's cache handler hook's value for it (03_server.js), so that the
//! legacy handler's revalidations also reach the shared store.

use std::path::{Component, Path, PathBuf};

use deno_core::ModuleSpecifier;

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
/// `require` resolves them (the path, then `.js`, `.json`; not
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
            && !system_path(&real)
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
        // require() probes extensions; an ES module import names the exact
        // file (Node's ESM resolution).
        let requires = local_requires(&source)
            .into_iter()
            .filter_map(|specifier| resolve_local(&normalize(&dir.join(specifier))));
        let imports = local_imports(&source)
            .into_iter()
            .map(|specifier| normalize(&dir.join(specifier)))
            .filter(|path| std::fs::metadata(path).is_ok_and(|m| m.is_file()));
        for found in requires.chain(imports).collect::<Vec<_>>() {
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
/// `require` tries files (Node's: the path, then `.js`, `.json`; native
/// addons are refused). Directories are not
/// resolved: the runtime's `require` stats a directory before reading its
/// `package.json` `main` or `index`, and the read policy grants single
/// files, so a handler's `require("./dir")` fails at startup whatever is
/// granted here (require the file instead).
fn resolve_local(base: &Path) -> Option<PathBuf> {
    const EXTENSIONS: [&str; 2] = [".js", ".json"];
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
    let mut local = traced_local_paths(dist);
    // Every route's trace repeats the same handler closure: canonicalize
    // each distinct path once.
    let real: Vec<PathBuf> = local.iter().filter_map(|p| p.canonicalize().ok()).collect();
    local.extend(real);
    local
}

/// The project-local paths (outside the dist directory and every
/// `node_modules`) that the build's output file traces list, lexically
/// normalized as the traces name them: `next-server.js.nft.json` and every
/// `*.nft.json` under `server/`. Bounded; empty when the build has no
/// traces.
fn traced_local_paths(dist: &Path) -> std::collections::HashSet<PathBuf> {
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
    local
}

/// A project file `--allow-traced-files` grants: its path as the traces
/// name it and the real path vetted with it. The read policy grants
/// exactly these two paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TracedFile {
    /// Absolute, lexically normalized.
    pub path: PathBuf,
    /// Canonical.
    pub real: PathBuf,
}

/// The project files `--allow-traced-files` grants, and those it refuses.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TracedGrants {
    pub files: Vec<TracedFile>,
    /// Traced paths not granted, with the reason.
    pub refused: Vec<(PathBuf, &'static str)>,
    /// Traced paths not examined because [`MAX_TRACED_GRANTS`] files were
    /// already granted.
    pub over_limit: usize,
}

/// Most files granted; the rest are not examined.
pub const MAX_TRACED_GRANTS: usize = 10_000;

/// File types `--allow-traced-files` grants: fonts, images, documents and
/// data a route reads, certificates (CA bundles) and WebAssembly. Anything
/// else (code, configuration formats that commonly hold secrets, files
/// without an extension) is refused.
const DATA_EXTENSIONS: [&str; 27] = [
    "ttf", "otf", "woff", "woff2", "png", "jpg", "jpeg", "gif", "webp", "avif", "svg", "ico",
    "bmp", "json", "md", "mdx", "txt", "csv", "tsv", "xml", "html", "htm", "css", "wasm", "pdf",
    "pem", "crt",
];

/// The roots single-file grants (custom cache handlers, traced files) may
/// lie in, canonical: the project, and the workspace root when it is
/// plausibly one: not the filesystem root, and holding a `package.json` or
/// a lockfile. The workspace root comes from the build
/// (`required-server-files.json`), so a build that names `/` must not make
/// the whole filesystem grantable.
pub(crate) fn grant_roots(project_dir: &Path, workspace_dir: Option<&Path>) -> Vec<PathBuf> {
    const MARKERS: [&str; 6] = [
        "package.json",
        "package-lock.json",
        "pnpm-lock.yaml",
        "pnpm-workspace.yaml",
        "yarn.lock",
        "bun.lock",
    ];
    let mut roots = Vec::new();
    if let Ok(project) = project_dir.canonicalize()
        && project.parent().is_some()
    {
        roots.push(project);
    }
    if let Some(workspace) = workspace_dir.and_then(|w| w.canonicalize().ok()) {
        let plausible = workspace.parent().is_some()
            && MARKERS
                .iter()
                .any(|m| std::fs::metadata(workspace.join(m)).is_ok_and(|meta| meta.is_file()));
        if plausible {
            roots.push(workspace);
        } else {
            tracing::warn!(
                workspace = %workspace.display(),
                "the build's workspace root is the filesystem root or holds no package.json or \
                 lockfile; files there are not granted"
            );
        }
    }
    roots
}

/// Pseudo and runtime filesystems: never granted, whatever the roots.
fn system_path(real: &Path) -> bool {
    ["/proc", "/sys", "/dev", "/run"]
        .iter()
        .any(|dir| real.starts_with(dir))
}

/// The single files `--allow-traced-files` makes readable: the project
/// files that Next's output file tracing (`*.nft.json`, written by `next
/// build` for each route) lists as read at runtime, such as a font a
/// `next/og` route reads through `process.cwd()` or a JSON or Markdown
/// content file. A file is granted only if:
///
/// - it is a regular file with a single hard link whose path, both as
///   traced and with symbolic links resolved, lies inside `roots`
///   ([`grant_roots`]), outside the dist directory, every `node_modules`,
///   the `excluded` directories (the data and image cache directories) and
///   `/proc`, `/sys`, `/dev`, `/run`;
/// - no component of its path below the root starts with `.` (no `.env*`,
///   `.git`, `.npmrc`, hidden directories), and its name is not an env file
///   (`*.env`, `*.env.*`) or an SSH key name (`id_rsa`, …);
/// - its extension is a data type ([`DATA_EXTENSIONS`]): fonts, images,
///   documents, data, certificates, WebAssembly; never code;
/// - it holds no PEM or PGP private key (certificate files are scanned
///   whole, up to 4 MiB, and refused above; other files up to 1 MiB).
///
/// Directories are never granted (no listing, nothing below them), and
/// nothing becomes readable because a package's metadata names it: only
/// the build's own traces count. At most [`MAX_TRACED_GRANTS`] files.
pub fn traced_file_grants(
    dist_dir: &Path,
    roots: &[PathBuf],
    excluded: &[PathBuf],
) -> TracedGrants {
    let dist = normalize(dist_dir);
    let excluded: Vec<PathBuf> = excluded
        .iter()
        .map(|dir| dir.canonicalize().unwrap_or_else(|_| normalize(dir)))
        .collect();
    let mut candidates: Vec<PathBuf> = traced_local_paths(&dist).into_iter().collect();
    candidates.sort();
    let mut out = TracedGrants::default();
    for path in candidates {
        if out.files.len() >= MAX_TRACED_GRANTS {
            out.over_limit += 1;
            continue;
        }
        match grant_traced(&path, &dist, roots, &excluded) {
            Ok(real) => out.files.push(TracedFile { path, real }),
            // A trace may name a file the build read and the deployment no
            // longer has; nothing to grant or report.
            Err(None) => {}
            Err(Some(reason)) => out.refused.push((path, reason)),
        }
    }
    out
}

/// The real path `--allow-traced-files` grants for `path` (see
/// [`traced_file_grants`]); `Err(None)` for a path that does not exist.
fn grant_traced(
    path: &Path,
    dist: &Path,
    roots: &[PathBuf],
    excluded: &[PathBuf],
) -> Result<PathBuf, Option<&'static str>> {
    use std::os::unix::fs::MetadataExt;
    const KEY_NAMES: [&str; 4] = ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];
    const SCAN_LIMIT: u64 = 1 << 20;
    const CERT_LIMIT: u64 = 4 << 20;
    let Ok(real) = path.canonicalize() else {
        return Err(None);
    };
    if system_path(path) || system_path(&real) {
        return Err(Some("a system file"));
    }
    let packages = |p: &Path| p.components().any(|c| c.as_os_str() == "node_modules");
    if packages(path) || packages(&real) || path.starts_with(dist) || real.starts_with(dist) {
        return Err(Some("in the build output or node_modules"));
    }
    if excluded
        .iter()
        .any(|dir| path.starts_with(dir) || real.starts_with(dir))
    {
        return Err(Some("in a cache directory"));
    }
    // Below which root, both as traced and as resolved.
    let below = |p: &Path| {
        roots
            .iter()
            .find_map(|root| p.strip_prefix(root).ok().map(Path::to_path_buf))
    };
    let (Some(traced_rel), Some(real_rel)) = (below(path), below(&real)) else {
        return Err(Some("outside the project (or a link out of it)"));
    };
    let meta = std::fs::metadata(&real).map_err(|_| None)?;
    if !meta.is_file() {
        return Err(Some("not a regular file"));
    }
    let mut certificate = false;
    for rel in [&traced_rel, &real_rel] {
        if rel
            .components()
            .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
        {
            return Err(Some("a dotfile or inside a hidden directory"));
        }
        let name = rel
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if name.ends_with(".env") || name.contains(".env.") || name.starts_with("env.") {
            return Err(Some("an env file"));
        }
        if KEY_NAMES.iter().any(|k| name.starts_with(k)) {
            return Err(Some("a private key or keystore file"));
        }
        // Exactly the bytes after the last dot: `util.js ` (with a space)
        // has the extension `js `, which is not a data type.
        let extension = name.rsplit_once('.').map(|(_, e)| e).unwrap_or_default();
        if !DATA_EXTENSIONS.contains(&extension) {
            return Err(Some(
                "not a data file type (fonts, images, documents, data)",
            ));
        }
        certificate |= matches!(extension, "pem" | "crt");
    }
    // A second name for the same file (a hard link to `.env`) could not
    // be told apart from a data file.
    if meta.nlink() > 1 {
        return Err(Some("a file with more than one hard link"));
    }
    if certificate && meta.len() > CERT_LIMIT {
        return Err(Some("a certificate file larger than 4 MiB"));
    }
    if meta.len() <= if certificate { CERT_LIMIT } else { SCAN_LIMIT } {
        const MARKERS: [&[u8]; 2] = [b"PRIVATE KEY-----", b"PRIVATE KEY BLOCK-----"];
        let bytes = std::fs::read(&real).map_err(|_| Some("cannot be read"))?;
        if MARKERS
            .iter()
            .any(|marker| bytes.windows(marker.len()).any(|w| w == *marker))
        {
            return Err(Some("contains a private key"));
        }
    }
    Ok(real)
}

/// The literal relative specifiers an ES module imports: `import … from
/// "./x"`, `export … from "./x"`, `import "./x"` and `import("./x")`. A
/// textual scan, like [`local_requires`]: a match inside a comment or a
/// string only matters if the build's traces also list the file.
fn local_imports(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for keyword in ["from", "import"] {
        let mut rest = source;
        while let Some(at) = rest.find(keyword) {
            let before = &source[..source.len() - rest.len() + at];
            rest = &rest[at + keyword.len()..];
            // A whole word only (not `imports`, `fromage`, `x.from`).
            if before
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$' || c == '.')
            {
                continue;
            }
            let mut tail = rest.trim_start();
            if keyword == "import" {
                if let Some(call) = tail.strip_prefix('(') {
                    tail = call.trim_start();
                } else if tail.len() == rest.len() {
                    // `import"./x"` needs no space; anything else is not a
                    // side-effect import.
                    if !tail.starts_with(['"', '\'']) {
                        continue;
                    }
                }
            }
            let Some(quote) = tail.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
                continue;
            };
            let body = &tail[1..];
            let Some(end) = body.find(quote) else {
                continue;
            };
            let specifier = &body[..end];
            if specifier.starts_with("./") || specifier.starts_with("../") {
                out.push(specifier.to_owned());
            }
        }
    }
    out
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
    fn literal_imports_only() {
        let mut found = local_imports(
            "import a from './a.mjs';\nimport { b } from\"../b.js\";\nexport * from './c.js';\n\
             import './d.mjs';\nconst e = await import( './e.mjs' );\nimport x from 'pkg';\n\
             const imports = './no.js'; fromage('./no2.js'); obj.from('./no3.js');\n\
             import(`./${t}.js`);",
        );
        found.sort();
        assert_eq!(
            found,
            ["../b.js", "./a.mjs", "./c.js", "./d.mjs", "./e.mjs"]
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
}
