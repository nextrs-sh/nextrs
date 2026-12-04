//! Node.js's ES module resolution (`ESM_RESOLVE` and `PACKAGE_RESOLVE` of
//! Node 22, `lib/internal/modules/esm/resolve.js`), reading only through the
//! runtime's read policy.
//!
//! What it implements, as Node does: relative, absolute and `file:`
//! specifiers (exact files, no extension probing, directories refused);
//! bare package specifiers (the `node_modules` walk, self-reference by the
//! package's own name, `package.json` `exports` with subpath patterns,
//! conditions and fallbacks, and the legacy `main` when a package has no
//! `exports`); package `imports` (`#…`), including bare package targets;
//! built-ins by name and by `node:` URL; real-path identity (symlinks
//! resolved, query and fragment kept); and the format of a resolved file
//! (`.mjs`, `.cjs`, `.json`, and `.js` or no extension by the nearest
//! `package.json` `type`).
//!
//! What it does differently, on purpose:
//!
//! - Every file-system access goes through [`FsPolicy`]: the build output
//!   and the installed packages only. A path outside the read roots is
//!   refused before it is touched, so a missing file outside and an
//!   existing one look the same; a link inside the roots whose target lies
//!   outside is refused with `ERR_ACCESS_DENIED`.
//! - Only `file:` and `node:` URLs resolve. Node also accepts `data:`; the
//!   runtime refuses it with every other scheme
//!   (`ERR_UNSUPPORTED_ESM_URL_SCHEME`).
//! - A built-in NextRS does not provide is `ERR_UNKNOWN_BUILTIN_MODULE`,
//!   with a message that says so.
//!
//! The caches (file kinds, `package.json` files, module formats) belong to
//! one isolate and are never invalidated: the build does not change while
//! the runtime runs (the CommonJS loader in `02_node.js` makes the same
//! assumption). They are bounded: past a fixed number of entries the
//! negative entries are dropped first, then everything.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use deno_core::ModuleSpecifier;
use deno_error::{AdditionalProperties, JsErrorClass, PropertyValue};
use serde_json::Value;

use super::builtin_exports;
use crate::sandbox::{FsDenied, FsPolicy};

/// Entries a cache may hold before it is trimmed.
const CACHE_LIMIT: usize = 50_000;
/// The largest module source or `package.json` read: V8's longest string
/// on 64-bit platforms, in bytes (a UTF-8 file at least this long cannot
/// become one string anyway).
pub(crate) const MAX_SOURCE_BYTES: u64 = (1 << 29) - 24;
/// The largest `package.json` read (parsed on the Rust heap, outside V8's
/// heap limit). Real ones are kilobytes; a larger one is
/// `ERR_INVALID_PACKAGE_CONFIG`.
const MAX_PACKAGE_JSON_BYTES: u64 = 8 * 1024 * 1024;

/// The JavaScript class of a resolution or load error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorClass {
    Error,
    TypeError,
}

/// A coded error, as Node's (`error.code`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModuleError {
    pub code: &'static str,
    pub class: ErrorClass,
    pub message: String,
}

impl std::fmt::Display for ModuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ModuleError {}

impl JsErrorClass for ModuleError {
    fn get_class(&self) -> Cow<'static, str> {
        match self.class {
            ErrorClass::Error => "Error".into(),
            ErrorClass::TypeError => "TypeError".into(),
        }
    }
    fn get_message(&self) -> Cow<'static, str> {
        self.message.clone().into()
    }
    fn get_additional_properties(&self) -> AdditionalProperties {
        Box::new(std::iter::once((
            Cow::Borrowed("code"),
            PropertyValue::String(Cow::Borrowed(self.code)),
        )))
    }
    fn get_ref(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
        self
    }
}

/// Node's class for each code this module raises.
pub(crate) fn error(code: &'static str, message: impl Into<String>) -> ModuleError {
    let class = match code {
        "ERR_INVALID_MODULE_SPECIFIER"
        | "ERR_INVALID_FILE_URL_HOST"
        | "ERR_PACKAGE_IMPORT_NOT_DEFINED"
        | "ERR_UNKNOWN_FILE_EXTENSION"
        | "ERR_IMPORT_ATTRIBUTE_MISSING"
        | "ERR_IMPORT_ATTRIBUTE_TYPE_INCOMPATIBLE"
        | "ERR_IMPORT_ATTRIBUTE_UNSUPPORTED" => ErrorClass::TypeError,
        _ => ErrorClass::Error,
    };
    ModuleError {
        code,
        class,
        message: message.into(),
    }
}

/// Which `require` or `import` the resolution is for: it selects the
/// export conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Import,
    Require,
}

impl Mode {
    /// Node 22.20's default conditions (with `require(esm)` enabled, so
    /// `module-sync` in both). `default` always matches.
    fn matches(self, condition: &str) -> bool {
        match condition {
            "default" | "node" | "module-sync" | "node-addons" => true,
            "import" => self == Mode::Import,
            "require" => self == Mode::Require,
            _ => false,
        }
    }
}

/// How a resolved file is loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Format {
    Module,
    CommonJs,
    Json,
    /// `.js` or no extension, in a package scope without a `type`: Node
    /// 22 detects the syntax (`--experimental-detect-module`, on by
    /// default). Until detected, CommonJS.
    Ambiguous,
    /// `.wasm`: not an ES module without Node's experimental flag.
    Wasm,
    /// `.node`: a native addon, which the runtime cannot load.
    Addon,
    /// Any other extension (`ERR_UNKNOWN_FILE_EXTENSION`).
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    /// With the canonical (real) path.
    File(PathBuf),
    Dir,
    Missing,
    /// Lexically outside every read root (never touched).
    Outside,
    /// Lexically inside a root, but a link leads outside.
    Escapes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PackageType {
    Module,
    CommonJs,
    None,
}

/// The fields of a `package.json` that resolution reads.
#[derive(Debug)]
struct PackageJson {
    /// The `package.json` URL (targets resolve against it).
    url: ModuleSpecifier,
    name: Option<String>,
    main: Option<String>,
    kind: PackageType,
    /// `exports`, unless absent or `null`.
    exports: Option<Value>,
    /// `imports`, when an object.
    imports: Option<serde_json::Map<String, Value>>,
    /// `imports` is present and not `null`, whatever its type (require()
    /// then resolves `#…` through it, and fails if it is not an object).
    has_imports: bool,
}

/// `PACKAGE_TARGET_RESOLVE`'s three outcomes: no match (`undefined`, the
/// next condition is tried), excluded (`null`), or a URL.
enum Target {
    Undefined,
    Null,
    Found(ModuleSpecifier),
}

/// A cached `package.json` read: absent, parsed, or invalid.
type PackageLookup = Result<Option<Rc<PackageJson>>, ModuleError>;

pub(crate) struct Resolver {
    policy: FsPolicy,
    /// The project directory: the base of `import()` from code that is not
    /// a file (bootstrap scripts, `eval`), as Node uses the working
    /// directory.
    project_dir: PathBuf,
    /// The built-ins the runtime registers (02_node.js), sent once at the
    /// end of bootstrap. Empty until then.
    builtins: RefCell<HashSet<String>>,
    kinds: RefCell<HashMap<PathBuf, Kind>>,
    packages: RefCell<HashMap<PathBuf, PackageLookup>>,
    /// Formats found by syntax detection, by real path.
    detected: RefCell<HashMap<PathBuf, Format>>,
    /// Named exports of CommonJS files (cjs-module-lexer), by real path.
    cjs_names: RefCell<HashMap<PathBuf, Rc<[String]>>>,
    pub(crate) counters: Counters,
}

/// For tests and the resource measurements.
#[derive(Debug, Default)]
pub(crate) struct Counters {
    pub resolutions: Cell<u64>,
    pub stats: Cell<u64>,
    pub package_json_reads: Cell<u64>,
    pub source_reads: Cell<u64>,
    pub source_bytes: Cell<u64>,
}

impl Resolver {
    pub(crate) fn new(policy: FsPolicy, project_dir: PathBuf) -> Self {
        Self {
            policy,
            project_dir,
            builtins: RefCell::default(),
            kinds: RefCell::default(),
            packages: RefCell::default(),
            detected: RefCell::default(),
            cjs_names: RefCell::default(),
            counters: Counters::default(),
        }
    }

    /// The runtime's built-in modules (the names `require` accepts without
    /// `node:`; prefix-only ones are added by [`builtin_exports`]).
    pub(crate) fn set_builtins(&self, names: impl IntoIterator<Item = String>) {
        let mut builtins = self.builtins.borrow_mut();
        builtins.clear();
        builtins.extend(names);
    }

    /// Whether `name` (without `node:`) is a built-in the runtime provides.
    fn provides(&self, name: &str) -> bool {
        self.builtins.borrow().contains(name)
    }

    /// Resolves `specifier` imported from `referrer` (a module URL, or any
    /// other string for code that is not a file).
    pub(crate) fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        mode: Mode,
    ) -> Result<ModuleSpecifier, ModuleError> {
        bump(&self.counters.resolutions);
        let base = self.base(referrer);
        let resolved = self.module_resolve(specifier, &base, mode)?;
        if resolved.scheme() == "file" {
            self.finalize(&resolved, &base)
        } else {
            Ok(resolved)
        }
    }

    /// `import.meta.resolve`: as [`Self::resolve`], except that a file
    /// inside the read roots that does not exist, or is a directory,
    /// resolves to its URL, as Node's `import.meta.resolve` returns
    /// `error.url` for `ERR_MODULE_NOT_FOUND` and
    /// `ERR_UNSUPPORTED_DIR_IMPORT` (a missing package still fails).
    pub(crate) fn resolve_for_meta(
        &self,
        specifier: &str,
        referrer: &str,
    ) -> Result<ModuleSpecifier, ModuleError> {
        bump(&self.counters.resolutions);
        let base = self.base(referrer);
        let resolved = self.module_resolve(specifier, &base, Mode::Import)?;
        if resolved.scheme() != "file" {
            return Ok(resolved);
        }
        match self.finalize(&resolved, &base) {
            Err(e)
                if matches!(
                    e.code,
                    "ERR_MODULE_NOT_FOUND" | "ERR_UNSUPPORTED_DIR_IMPORT"
                ) =>
            {
                Ok(resolved)
            }
            other => other,
        }
    }

    /// The referrer as a file URL; code that is not a file resolves from
    /// the project directory.
    fn base(&self, referrer: &str) -> ModuleSpecifier {
        ModuleSpecifier::parse(referrer)
            .ok()
            .filter(|url| url.scheme() == "file")
            .or_else(|| ModuleSpecifier::from_directory_path(&self.project_dir).ok())
            .unwrap_or_else(|| ModuleSpecifier::parse("file:///").expect("a valid URL"))
    }

    fn module_resolve(
        &self,
        specifier: &str,
        base: &ModuleSpecifier,
        mode: Mode,
    ) -> Result<ModuleSpecifier, ModuleError> {
        if specifier.is_empty() {
            // Node walks it as a package named "" and finds none.
            return Err(not_found_package(specifier, base));
        }
        if specifier.starts_with('/') || is_relative(specifier) {
            return base
                .join(specifier)
                .map_err(|_| invalid_specifier(specifier, "is not a valid relative URL", base));
        }
        if specifier.starts_with('#') {
            return self.imports_resolve(specifier, base, mode);
        }
        if let Ok(url) = ModuleSpecifier::parse(specifier) {
            return match url.scheme() {
                "file"
                    if url
                        .host_str()
                        .is_some_and(|h| !h.is_empty() && h != "localhost") =>
                {
                    Err(error(
                        "ERR_INVALID_FILE_URL_HOST",
                        "File URL host must be \"localhost\" or empty on linux",
                    ))
                }
                "file" => Ok(url),
                "node" => self.builtin(url.path(), specifier),
                scheme => Err(error(
                    "ERR_UNSUPPORTED_ESM_URL_SCHEME",
                    format!(
                        "Only URLs with a scheme in: file and node are supported by the \
                         NextRS module loader. Received protocol '{scheme}:'"
                    ),
                )),
            };
        }
        self.package_resolve(specifier, base, mode)
    }

    fn builtin(&self, name: &str, specifier: &str) -> Result<ModuleSpecifier, ModuleError> {
        if self.provides(name) {
            return Ok(ModuleSpecifier::parse(&format!("node:{name}")).expect("a valid URL"));
        }
        let node_has = builtin_exports::EXPORTS.iter().any(|(n, _)| *n == name);
        Err(error(
            "ERR_UNKNOWN_BUILTIN_MODULE",
            if node_has {
                format!(
                    "No such built-in module: {specifier} (a Node.js built-in module \
                     NextRS does not provide)"
                )
            } else {
                format!("No such built-in module: {specifier}")
            },
        ))
    }

    /// `PACKAGE_RESOLVE`.
    fn package_resolve(
        &self,
        specifier: &str,
        base: &ModuleSpecifier,
        mode: Mode,
    ) -> Result<ModuleSpecifier, ModuleError> {
        if self.provides(specifier) && !builtin_exports::PREFIX_ONLY.contains(&specifier) {
            return Ok(ModuleSpecifier::parse(&format!("node:{specifier}")).expect("a valid URL"));
        }
        let (name, subpath) = parse_package_name(specifier, base)?;
        // Node joins the name into a URL, where `?` or `#` starts a query
        // or fragment: no package directory has such a name.
        if name.contains(['?', '#']) {
            return Err(not_found_package(name, base));
        }
        // Self-reference by the enclosing package's own name.
        if let Some(scope) = self.package_scope(base)?
            && scope.exports.is_some()
            && scope.name.as_deref() == Some(name)
        {
            return self.exports_resolve(&scope, &subpath, base, mode);
        }
        let relative = format!("node_modules/{name}/");
        let mut dir = base.join(".").map_err(|_| not_found_package(name, base))?;
        loop {
            let package_dir = dir
                .join(&relative)
                .map_err(|_| invalid_specifier(specifier, "is not a valid package name", base))?;
            match self.kind_of_url(&package_dir) {
                Kind::Dir => {
                    let package = self.package_json(&package_dir)?;
                    if let Some(package) = &package
                        && package.exports.is_some()
                    {
                        return self.exports_resolve(package, &subpath, base, mode);
                    }
                    if subpath == "." {
                        return self.legacy_main(&package_dir, package.as_deref(), base);
                    }
                    return package_dir
                        .join(&subpath)
                        .map_err(|_| invalid_specifier(specifier, "is not a valid URL", base));
                }
                Kind::Escapes => {
                    return Err(access_denied(
                        specifier,
                        &url_path(&package_dir),
                        base,
                        "the package directory links outside the runtime's read roots",
                    ));
                }
                _ => {}
            }
            let parent = dir.join("..").map_err(|_| not_found_package(name, base))?;
            if parent == dir {
                return Err(not_found_package(name, base));
            }
            dir = parent;
        }
    }

    /// Node's `legacyMainResolve`: `main`, with extensions and as a
    /// directory, then `index.*`.
    fn legacy_main(
        &self,
        package_dir: &ModuleSpecifier,
        package: Option<&PackageJson>,
        base: &ModuleSpecifier,
    ) -> Result<ModuleSpecifier, ModuleError> {
        let mut candidates = Vec::new();
        if let Some(main) = package.and_then(|p| p.main.as_deref()) {
            for suffix in [
                "",
                ".js",
                ".json",
                ".node",
                "/index.js",
                "/index.json",
                "/index.node",
            ] {
                candidates.push(format!("./{main}{suffix}"));
            }
        }
        for index in ["./index.js", "./index.json", "./index.node"] {
            candidates.push(index.to_owned());
        }
        for candidate in candidates {
            let Ok(url) = package_dir.join(&candidate) else {
                continue;
            };
            if matches!(self.kind_of_url(&url), Kind::File(_)) {
                return Ok(url);
            }
        }
        Err(error(
            "ERR_MODULE_NOT_FOUND",
            format!(
                "Cannot find package '{}' imported from {}",
                url_path(package_dir).display(),
                display_base(base)
            ),
        ))
    }

    /// `PACKAGE_EXPORTS_RESOLVE`.
    fn exports_resolve(
        &self,
        package: &PackageJson,
        subpath: &str,
        base: &ModuleSpecifier,
        mode: Mode,
    ) -> Result<ModuleSpecifier, ModuleError> {
        let exports = package.exports.as_ref().expect("checked by the caller");
        let not_exported = || exports_not_found(subpath, package, base);
        // The sugar form (a string, an array, or conditions) is the "."
        // entry: only "." matches it, and never a pattern.
        if conditional_sugar(exports, package, base)? {
            if subpath != "." {
                return Err(not_exported());
            }
            return match self.target_resolve(package, exports, "", ".", base, false, false, mode)? {
                Target::Found(url) => Ok(url),
                _ => Err(not_exported()),
            };
        }
        let Some(map) = exports.as_object() else {
            return Err(not_exported());
        };
        if let Some(target) = map.get(subpath)
            && !subpath.contains('*')
            && !subpath.ends_with('/')
        {
            return match self
                .target_resolve(package, target, "", subpath, base, false, false, mode)?
            {
                Target::Found(url) => Ok(url),
                _ => Err(not_exported()),
            };
        }
        match best_pattern(map, subpath) {
            Some((key, matched)) => {
                match self
                    .target_resolve(package, &map[key], &matched, key, base, true, false, mode)?
                {
                    Target::Found(url) => Ok(url),
                    _ => Err(not_exported()),
                }
            }
            None => Err(not_exported()),
        }
    }

    /// `PACKAGE_IMPORTS_RESOLVE`.
    fn imports_resolve(
        &self,
        specifier: &str,
        base: &ModuleSpecifier,
        mode: Mode,
    ) -> Result<ModuleSpecifier, ModuleError> {
        if specifier == "#" || specifier.starts_with("#/") || specifier.ends_with('/') {
            return Err(invalid_specifier(
                specifier,
                "is not a valid internal imports specifier name",
                base,
            ));
        }
        let scope = self.package_scope(base)?;
        if let Some(scope) = &scope
            && let Some(imports) = &scope.imports
        {
            if let Some(target) = imports.get(specifier)
                && !specifier.contains('*')
            {
                if let Target::Found(url) =
                    self.target_resolve(scope, target, "", specifier, base, false, true, mode)?
                {
                    return Ok(url);
                }
            } else if let Some((key, matched)) = best_pattern(imports, specifier)
                && let Target::Found(url) = self.target_resolve(
                    scope,
                    &imports[key],
                    &matched,
                    key,
                    base,
                    true,
                    true,
                    mode,
                )?
            {
                return Ok(url);
            }
        }
        Err(error(
            "ERR_PACKAGE_IMPORT_NOT_DEFINED",
            match &scope {
                Some(scope) => format!(
                    "Package import specifier \"{specifier}\" is not defined in package {} \
                     imported from {}",
                    url_path(&scope.url).display(),
                    display_base(base)
                ),
                None => format!(
                    "Package import specifier \"{specifier}\" is not defined imported from {}",
                    display_base(base)
                ),
            },
        ))
    }

    /// `PACKAGE_TARGET_RESOLVE`.
    #[allow(clippy::too_many_arguments)]
    fn target_resolve(
        &self,
        package: &PackageJson,
        target: &Value,
        subpath: &str,
        key: &str,
        base: &ModuleSpecifier,
        pattern: bool,
        internal: bool,
        mode: Mode,
    ) -> Result<Target, ModuleError> {
        match target {
            Value::String(target) => self
                .target_string(package, target, subpath, key, base, pattern, internal, mode)
                .map(Target::Found),
            Value::Array(items) => {
                if items.is_empty() {
                    return Ok(Target::Null);
                }
                // Node: an invalid target is skipped (the last such error
                // is thrown if nothing matches); `null` resets it.
                let mut last: Option<Option<ModuleError>> = None;
                for item in items {
                    match self
                        .target_resolve(package, item, subpath, key, base, pattern, internal, mode)
                    {
                        Err(e) if e.code == "ERR_INVALID_PACKAGE_TARGET" => last = Some(Some(e)),
                        Err(e) => return Err(e),
                        Ok(Target::Undefined) => {}
                        Ok(Target::Null) => last = Some(None),
                        Ok(found) => return Ok(found),
                    }
                }
                match last {
                    None => Ok(Target::Undefined),
                    Some(None) => Ok(Target::Null),
                    Some(Some(e)) => Err(e),
                }
            }
            Value::Object(conditions) => {
                if conditions.keys().any(|k| is_array_index(k)) {
                    return Err(error(
                        "ERR_INVALID_PACKAGE_CONFIG",
                        format!(
                            "Invalid package config {}. \"exports\" cannot contain numeric \
                             property keys.",
                            url_path(&package.url).display()
                        ),
                    ));
                }
                for (condition, value) in conditions {
                    if mode.matches(condition) {
                        match self.target_resolve(
                            package, value, subpath, key, base, pattern, internal, mode,
                        )? {
                            Target::Undefined => continue,
                            other => return Ok(other),
                        }
                    }
                }
                Ok(Target::Undefined)
            }
            Value::Null => Ok(Target::Null),
            other => Err(invalid_target(
                package,
                key,
                &other.to_string(),
                internal,
                base,
            )),
        }
    }

    /// `PACKAGE_TARGET_RESOLVE` for a string target.
    #[allow(clippy::too_many_arguments)]
    fn target_string(
        &self,
        package: &PackageJson,
        target: &str,
        subpath: &str,
        key: &str,
        base: &ModuleSpecifier,
        pattern: bool,
        internal: bool,
        mode: Mode,
    ) -> Result<ModuleSpecifier, ModuleError> {
        let invalid = || invalid_target(package, key, target, internal, base);
        if !subpath.is_empty() && !pattern && !target.ends_with('/') {
            return Err(invalid());
        }
        if !target.starts_with("./") {
            if internal
                && !target.starts_with("../")
                && !target.starts_with('/')
                && ModuleSpecifier::parse(target).is_err()
            {
                let request = if pattern {
                    target.replace('*', subpath)
                } else {
                    format!("{target}{subpath}")
                };
                // A bare target resolves from the package.json, as a package.
                return self.package_resolve(&request, &package.url, mode);
            }
            return Err(invalid());
        }
        if has_invalid_segment(&target[2..]) {
            return Err(invalid());
        }
        let resolved = package.url.join(target).map_err(|_| invalid())?;
        let package_path = package.url.join(".").map_err(|_| invalid())?;
        if !resolved.path().starts_with(package_path.path()) {
            return Err(invalid());
        }
        if subpath.is_empty() {
            return Ok(resolved);
        }
        if has_invalid_segment(subpath) {
            let request = if pattern {
                key.replacen('*', subpath, 1)
            } else {
                format!("{key}{subpath}")
            };
            return Err(invalid_specifier(
                &request,
                &format!(
                    "request is not a valid match in pattern \"{key}\" for the \"{}\" \
                     resolution of {}",
                    if internal { "imports" } else { "exports" },
                    url_path(&package.url).display()
                ),
                base,
            ));
        }
        if pattern {
            ModuleSpecifier::parse(&resolved.as_str().replace('*', subpath)).map_err(|_| invalid())
        } else {
            resolved.join(subpath).map_err(|_| invalid())
        }
    }

    /// The `package.json` that governs `url` (Node's
    /// `getPackageScopeConfig`): the nearest one in an ancestor directory,
    /// stopping at a `node_modules` directory.
    fn package_scope(&self, url: &ModuleSpecifier) -> Result<Option<Rc<PackageJson>>, ModuleError> {
        let Ok(mut dir) = url.join(".") else {
            return Ok(None);
        };
        loop {
            if dir.path().ends_with("node_modules/") {
                return Ok(None);
            }
            if let Some(package) = self.package_json(&dir)? {
                return Ok(Some(package));
            }
            let Ok(parent) = dir.join("..") else {
                return Ok(None);
            };
            if parent == dir {
                return Ok(None);
            }
            dir = parent;
        }
    }

    /// The `package.json` in the directory `dir` (a URL ending in `/`), if
    /// any; an unreadable one (outside the roots) counts as absent, an
    /// invalid one is `ERR_INVALID_PACKAGE_CONFIG`.
    fn package_json(&self, dir: &ModuleSpecifier) -> PackageLookup {
        let Ok(url) = dir.join("package.json") else {
            return Ok(None);
        };
        let path = url_path(&url);
        if let Some(cached) = self.packages.borrow().get(&path) {
            return cached.clone();
        }
        let result = match self.kind(&path) {
            Kind::File(real) => {
                bump(&self.counters.package_json_reads);
                self.read_limited(&real, MAX_PACKAGE_JSON_BYTES)
                    .map_err(|e| invalid_config(&path, &e.message))
                    .and_then(|bytes| {
                        serde_json::from_slice::<Value>(&bytes)
                            .map_err(|e| invalid_config(&path, &e.to_string()))
                    })
                    .map(|value| Some(Rc::new(parse_package(url, &value))))
            }
            _ => Ok(None),
        };
        let mut packages = self.packages.borrow_mut();
        if packages.len() >= CACHE_LIMIT {
            packages.clear();
        }
        packages.insert(path, result.clone());
        result
    }

    /// Node's `finalizeResolution`: the URL names an existing file inside
    /// the read roots; the result is its real path (query and fragment
    /// kept).
    fn finalize(
        &self,
        resolved: &ModuleSpecifier,
        base: &ModuleSpecifier,
    ) -> Result<ModuleSpecifier, ModuleError> {
        let path = resolved.path().to_ascii_lowercase();
        if path.contains("%2f") || path.contains("%5c") {
            return Err(invalid_specifier(
                resolved.path(),
                "must not include encoded \"/\" or \"\\\" characters",
                base,
            ));
        }
        let file = url_path(resolved);
        match self.kind(&file) {
            Kind::File(real) => {
                let mut url = ModuleSpecifier::from_file_path(&real).map_err(|_| {
                    invalid_specifier(resolved.as_str(), "is not a valid file URL", base)
                })?;
                // Node reassigns search and hash: an empty one is dropped.
                url.set_query(resolved.query().filter(|q| !q.is_empty()));
                url.set_fragment(resolved.fragment().filter(|f| !f.is_empty()));
                Ok(url)
            }
            Kind::Dir => Err(error(
                "ERR_UNSUPPORTED_DIR_IMPORT",
                format!(
                    "Directory import '{}' is not supported resolving ES modules imported \
                     from {}",
                    file.display(),
                    display_base(base)
                ),
            )),
            Kind::Missing => Err(error(
                "ERR_MODULE_NOT_FOUND",
                format!(
                    "Cannot find module '{}' imported from {}",
                    file.display(),
                    display_base(base)
                ),
            )),
            Kind::Outside | Kind::Escapes => Err(access_denied(
                resolved.as_str(),
                &file,
                base,
                "it is outside the runtime's read roots",
            )),
        }
    }

    /// The format of a resolved file (its real path).
    pub(crate) fn format(&self, path: &Path) -> Result<Format, ModuleError> {
        if let Some(format) = self.detected.borrow().get(path) {
            return Ok(format.clone());
        }
        let extension = path.extension().map(|e| e.to_string_lossy().into_owned());
        Ok(match extension.as_deref() {
            Some("mjs") => Format::Module,
            Some("cjs") => Format::CommonJs,
            Some("json") => Format::Json,
            Some("wasm") => Format::Wasm,
            Some("node") => Format::Addon,
            Some("js") | None => {
                let url = ModuleSpecifier::from_file_path(path)
                    .map_err(|_| error("ERR_INVALID_MODULE_SPECIFIER", "not a file URL"))?;
                match self
                    .package_scope(&url)?
                    .map_or(PackageType::None, |p| p.kind)
                {
                    PackageType::Module => Format::Module,
                    PackageType::CommonJs => Format::CommonJs,
                    PackageType::None => Format::Ambiguous,
                }
            }
            Some(other) => Format::Unknown(format!(".{other}")),
        })
    }

    /// Records the format syntax detection found for an ambiguous file.
    pub(crate) fn set_detected(&self, path: PathBuf, module: bool) {
        let mut detected = self.detected.borrow_mut();
        if detected.len() >= CACHE_LIMIT {
            detected.clear();
        }
        detected.insert(
            path,
            if module {
                Format::Module
            } else {
                Format::CommonJs
            },
        );
    }

    pub(crate) fn is_detected(&self, path: &Path) -> bool {
        self.detected.borrow().contains_key(path)
    }

    pub(crate) fn cjs_names(&self, path: &Path) -> Option<Rc<[String]>> {
        self.cjs_names.borrow().get(path).cloned()
    }

    pub(crate) fn set_cjs_names(&self, path: PathBuf, names: Vec<String>) {
        let mut cache = self.cjs_names.borrow_mut();
        if cache.len() >= CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(path, names.into());
    }

    /// A module's source, read through the policy (a module URL reaching
    /// the loader was resolved through it; this checks again). UTF-8, a
    /// byte-order mark removed, invalid sequences replaced as Node does.
    pub(crate) fn read_source(&self, path: &Path) -> Result<String, ModuleError> {
        let real = match self.kind(path) {
            Kind::File(real) => real,
            Kind::Missing | Kind::Dir => {
                return Err(error(
                    "ERR_MODULE_NOT_FOUND",
                    format!("Cannot find module '{}'", path.display()),
                ));
            }
            Kind::Outside | Kind::Escapes => {
                return Err(error(
                    "ERR_ACCESS_DENIED",
                    format!(
                        "Cannot load '{}': it is outside the runtime's read roots",
                        path.display()
                    ),
                ));
            }
        };
        let bytes = self.read_bytes(&real)?;
        bump(&self.counters.source_reads);
        self.counters
            .source_bytes
            .set(self.counters.source_bytes.get() + bytes.len() as u64);
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        };
        Ok(match text.strip_prefix('\u{feff}') {
            Some(rest) => rest.to_owned(),
            None => text,
        })
    }

    fn read_bytes(&self, real: &Path) -> Result<Vec<u8>, ModuleError> {
        self.read_limited(real, MAX_SOURCE_BYTES)
    }

    fn read_limited(&self, real: &Path, limit: u64) -> Result<Vec<u8>, ModuleError> {
        let io = |e: std::io::Error| {
            error(
                "ERR_MODULE_NOT_FOUND",
                format!("Cannot read '{}': {e}", real.display()),
            )
        };
        let length = std::fs::metadata(real).map_err(io)?.len();
        if length > limit {
            return Err(error(
                "ERR_NEXTRS_MODULE_TOO_LARGE",
                format!(
                    "'{}' is {length} bytes, more than the {limit} bytes NextRS reads for it",
                    real.display()
                ),
            ));
        }
        // The cap holds even if the file grew since its metadata was read.
        let mut bytes = Vec::with_capacity(length as usize);
        std::io::Read::read_to_end(
            &mut std::io::Read::take(std::fs::File::open(real).map_err(io)?, limit + 1),
            &mut bytes,
        )
        .map_err(io)?;
        if bytes.len() as u64 > limit {
            return Err(error(
                "ERR_NEXTRS_MODULE_TOO_LARGE",
                format!(
                    "'{}' is more than the {limit} bytes NextRS reads for it",
                    real.display()
                ),
            ));
        }
        Ok(bytes)
    }

    fn kind_of_url(&self, url: &ModuleSpecifier) -> Kind {
        self.kind(&url_path(url))
    }

    /// What `path` is, through the read policy; cached.
    fn kind(&self, path: &Path) -> Kind {
        if let Some(kind) = self.kinds.borrow().get(path) {
            return kind.clone();
        }
        bump(&self.counters.stats);
        let kind = match path.to_str() {
            None => Kind::Outside,
            Some(text) => match self.policy.resolve_read(text) {
                Ok(real) => match std::fs::metadata(&real) {
                    Ok(meta) if meta.is_file() => Kind::File(real),
                    Ok(meta) if meta.is_dir() => Kind::Dir,
                    _ => Kind::Missing,
                },
                Err(FsDenied::NotFound) => Kind::Missing,
                Err(FsDenied::OutsideRoots) if self.policy.lexically_inside(text) => Kind::Escapes,
                Err(FsDenied::OutsideRoots) => Kind::Outside,
            },
        };
        let mut kinds = self.kinds.borrow_mut();
        if kinds.len() >= CACHE_LIMIT {
            kinds.retain(|_, k| matches!(k, Kind::File(_) | Kind::Dir));
            if kinds.len() >= CACHE_LIMIT {
                kinds.clear();
            }
        }
        kinds.insert(path.to_path_buf(), kind.clone());
        kind
    }
}

/// CommonJS resolution: Node 22's `Module._resolveFilename` after its
/// built-in check (`lib/internal/modules/cjs/loader.js`). The JavaScript
/// side (02_node.js) keeps Node's patchable entry points
/// (`Module._resolveFilename`, `_resolveLookupPaths`, `_nodeModulePaths`)
/// and passes the lookup paths and registered extensions; this does the
/// rest: package `imports` (`#…`), self-reference, then `_findPath`
/// (`exports` of each `node_modules` candidate, the file, its extensions,
/// a directory's `package.json` `main` and `index`). Reads go through the
/// read policy like `import`: a path outside the read roots is absent.
impl Resolver {
    /// The real path `request` names, or `None` when nothing matches
    /// (the caller throws Node's `MODULE_NOT_FOUND` with the require
    /// stack). Coded errors (`ERR_PACKAGE_PATH_NOT_EXPORTED`, …) are
    /// Node's.
    /// With `find_only`, only `Module._findPath` (no imports, no
    /// self-reference), for `Module._findPath` itself.
    pub(crate) fn resolve_require(
        &self,
        request: &str,
        parent: Option<&Path>,
        paths: &[PathBuf],
        extensions: &[String],
        find_only: bool,
    ) -> Result<Option<PathBuf>, ModuleError> {
        bump(&self.counters.resolutions);
        if find_only {
            return self.find_path(request, paths, extensions);
        }
        let parent_url = parent.and_then(|p| ModuleSpecifier::from_file_path(p).ok());
        if request.starts_with('#')
            && let Some(base) = &parent_url
            && let Some(scope) = self.package_scope(base)?
            && scope.has_imports
        {
            let resolved = self
                .imports_resolve(request, base, Mode::Require)
                .map_err(|e| cjs_not_found(e, request))?;
            return self.finalize_require(&resolved, &scope.url, base).map(Some);
        }
        if let Some(base) = &parent_url
            && let Some(scope) = self.package_scope(base)?
            && scope.exports.is_some()
            && let Some(name) = scope.name.as_deref()
        {
            let expansion = if request == name {
                Some(".".to_owned())
            } else {
                request
                    .strip_prefix(name)
                    .filter(|rest| rest.starts_with('/'))
                    .map(|rest| format!(".{rest}"))
            };
            if let Some(expansion) = expansion {
                let resolved = self
                    .exports_resolve(&scope, &expansion, base, Mode::Require)
                    .map_err(|e| cjs_not_found(e, request))?;
                return self.finalize_require(&resolved, &scope.url, base).map(Some);
            }
        }
        self.find_path(request, paths, extensions)
    }

    /// Node's `Module._findPath`.
    fn find_path(
        &self,
        request: &str,
        paths: &[PathBuf],
        extensions: &[String],
    ) -> Result<Option<PathBuf>, ModuleError> {
        let absolute = request.starts_with('/');
        let root = [PathBuf::new()];
        let paths = if absolute { &root[..] } else { paths };
        let trailing_slash = request.ends_with('/')
            || request == "."
            || request == ".."
            || request.ends_with("/.")
            || request.ends_with("/..");
        // A relative request that leaves its directory may name a path
        // through one that does not exist (`./missing/../x`).
        let inside_path = !(is_relative(request) && normalize_relative(request).starts_with(".."));
        for current in paths {
            // Node skips a lookup path that is not a directory. One outside
            // the read roots is not known to be absent: a directory holding
            // single granted files (a custom cache handler's) is outside
            // them. Its files are still probed one by one through the
            // policy, so nothing ungranted becomes visible.
            if inside_path
                && !current.as_os_str().is_empty()
                && !matches!(self.kind(current), Kind::Dir | Kind::Outside)
            {
                continue;
            }
            if !absolute && let Some(found) = self.require_exports(current, request)? {
                return Ok(Some(found));
            }
            let base = resolve_path(current, request);
            let kind = self.kind(&base);
            let mut found = None;
            if !trailing_slash {
                if let Kind::File(real) = &kind {
                    found = Some(real.clone());
                }
                if found.is_none() {
                    found = self.try_extensions(&base, extensions);
                }
            }
            if found.is_none() && kind == Kind::Dir {
                found = self.try_package(&base, extensions, request)?;
            }
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// Node's `resolveExports`: a `node_modules` candidate whose package
    /// has `exports` resolves through them only.
    fn require_exports(&self, dir: &Path, request: &str) -> Result<Option<PathBuf>, ModuleError> {
        let Some((name, expansion)) = exports_pattern(request) else {
            return Ok(None);
        };
        let package_dir = resolve_path(dir, name);
        let Ok(dir_url) = ModuleSpecifier::from_directory_path(&package_dir) else {
            return Ok(None);
        };
        let Some(package) = self.package_json(&dir_url)? else {
            return Ok(None);
        };
        if package.exports.is_none() {
            return Ok(None);
        }
        let resolved = self
            .exports_resolve(
                &package,
                &format!(".{expansion}"),
                &package.url,
                Mode::Require,
            )
            .map_err(|e| cjs_not_found(e, request))?;
        self.finalize_require(&resolved, &package.url, &package.url)
            .map(Some)
    }

    /// Node's `finalizeEsmResolution` for `require`: the target must be an
    /// existing file (its real path).
    fn finalize_require(
        &self,
        resolved: &ModuleSpecifier,
        package: &ModuleSpecifier,
        base: &ModuleSpecifier,
    ) -> Result<PathBuf, ModuleError> {
        let lower = resolved.path().to_ascii_lowercase();
        if lower.contains("%2f") || lower.contains("%5c") {
            return Err(invalid_specifier(
                resolved.as_str(),
                "must not include encoded \"/\" or \"\\\" characters",
                base,
            ));
        }
        if resolved.scheme() != "file" {
            return Err(error(
                "ERR_INVALID_URL_SCHEME",
                "The URL must be of scheme file",
            ));
        }
        let file = url_path(resolved);
        match self.kind(&file) {
            Kind::File(real) => Ok(real),
            _ => Err(error(
                "MODULE_NOT_FOUND",
                format!(
                    "Cannot find module '{}' imported from {}",
                    file.display(),
                    url_path(package).display()
                ),
            )),
        }
    }

    /// Node's `tryPackage`: a directory's `main`, then its `index`.
    fn try_package(
        &self,
        dir: &Path,
        extensions: &[String],
        request: &str,
    ) -> Result<Option<PathBuf>, ModuleError> {
        let main = match ModuleSpecifier::from_directory_path(dir) {
            Ok(url) => self
                .package_json(&url)?
                .and_then(|p| p.main.clone())
                .filter(|m| !m.is_empty()),
            Err(_) => None,
        };
        let index = |this: &Self| this.try_extensions(&dir.join("index"), extensions);
        let Some(main) = main else {
            return Ok(index(self));
        };
        let file = resolve_path(dir, &main);
        let found = self
            .try_file(&file)
            .or_else(|| self.try_extensions(&file, extensions))
            .or_else(|| self.try_extensions(&file.join("index"), extensions))
            .or_else(|| index(self));
        match found {
            Some(found) => Ok(Some(found)),
            None => Err(error(
                "MODULE_NOT_FOUND",
                format!(
                    "Cannot find module '{}'. Please verify that the package.json has a valid \
                     \"main\" entry (requiring '{request}')",
                    file.display()
                ),
            )),
        }
    }

    fn try_file(&self, path: &Path) -> Option<PathBuf> {
        match self.kind(path) {
            Kind::File(real) => Some(real),
            _ => None,
        }
    }

    fn try_extensions(&self, base: &Path, extensions: &[String]) -> Option<PathBuf> {
        extensions.iter().find_map(|extension| {
            let mut name = base.as_os_str().to_owned();
            name.push(extension);
            self.try_file(Path::new(&name))
        })
    }
}

/// An `exports` resolution error as `require` reports it: Node turns a
/// missing target into `MODULE_NOT_FOUND` naming the request.
fn cjs_not_found(error: ModuleError, request: &str) -> ModuleError {
    if error.code == "ERR_MODULE_NOT_FOUND" {
        return self::error(
            "MODULE_NOT_FOUND",
            format!("Cannot find module '{request}'"),
        );
    }
    error
}

/// Node's `EXPORTS_PATTERN`
/// (`/^((?:@[^/\\%]+\/)?[^./\\%][^/\\%]*)(\/.*)?$/`): a package name and
/// the rest of the request.
fn exports_pattern(request: &str) -> Option<(&str, &str)> {
    let bad = |c: char| c == '/' || c == '\\' || c == '%';
    let mut name_end = 0;
    let rest = if let Some(scoped) = request.strip_prefix('@') {
        let slash = scoped.find('/')?;
        if slash == 0 || scoped[..slash].contains(['\\', '%']) {
            return None;
        }
        name_end = 1 + slash + 1;
        &request[name_end..]
    } else {
        request
    };
    let first = rest.chars().next()?;
    if first == '.' || bad(first) {
        return None;
    }
    let length = rest.find(bad).unwrap_or(rest.len());
    let name_end = name_end + length;
    let expansion = &request[name_end..];
    if !expansion.is_empty() && !expansion.starts_with('/') {
        return None;
    }
    Some((&request[..name_end], expansion))
}

/// Node's `path.resolve(dir, request)` for an absolute `dir` (or none):
/// joined and normalized lexically, without a trailing slash.
fn resolve_path(dir: &Path, request: &str) -> PathBuf {
    let joined = if request.starts_with('/') || dir.as_os_str().is_empty() {
        PathBuf::from(request)
    } else {
        dir.join(request)
    };
    let mut out = PathBuf::from("/");
    for component in joined.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(part) => out.push(part),
            _ => {}
        }
    }
    out
}

/// `path.normalize` of a relative request (only whether it starts with
/// `..` matters).
fn normalize_relative(request: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let mut up = 0;
    for part in request.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    up += 1;
                }
            }
            other => parts.push(other),
        }
    }
    let mut out = "../".repeat(up);
    out.push_str(&parts.join("/"));
    out
}

fn bump(counter: &Cell<u64>) {
    counter.set(counter.get() + 1);
}

/// `./`, `../`, `.` or `..` (Node's `isRelativeSpecifier`).
fn is_relative(specifier: &str) -> bool {
    let bytes = specifier.as_bytes();
    if bytes.first() != Some(&b'.') {
        return false;
    }
    match bytes.get(1) {
        None | Some(b'/') => true,
        Some(b'.') => matches!(bytes.get(2), None | Some(b'/')),
        _ => false,
    }
}

/// Node's `parsePackageName`: the name and the subpath (`.` or `./…`).
fn parse_package_name<'a>(
    specifier: &'a str,
    base: &ModuleSpecifier,
) -> Result<(&'a str, String), ModuleError> {
    let mut separator = specifier.find('/');
    let mut valid = true;
    if specifier.starts_with('@') {
        match separator {
            None => valid = false,
            Some(first) => separator = specifier[first + 1..].find('/').map(|i| i + first + 1),
        }
    }
    let name = match separator {
        Some(at) => &specifier[..at],
        None => specifier,
    };
    if name.starts_with('.') || name.contains('%') || name.contains('\\') {
        valid = false;
    }
    if !valid {
        return Err(invalid_specifier(
            specifier,
            "is not a valid package name",
            base,
        ));
    }
    let subpath = match separator {
        Some(at) => format!(".{}", &specifier[at..]),
        None => ".".to_owned(),
    };
    Ok((name, subpath))
}

/// Node's `isConditionalExportsMainSugar`.
fn conditional_sugar(
    exports: &Value,
    package: &PackageJson,
    base: &ModuleSpecifier,
) -> Result<bool, ModuleError> {
    match exports {
        Value::String(_) | Value::Array(_) => Ok(true),
        Value::Object(map) => {
            let mut sugar = None;
            for key in map.keys() {
                let conditional = key.is_empty() || !key.starts_with('.');
                match sugar {
                    None => sugar = Some(conditional),
                    Some(previous) if previous != conditional => {
                        return Err(error(
                            "ERR_INVALID_PACKAGE_CONFIG",
                            format!(
                                "Invalid package config {} while importing {}. \"exports\" \
                                 cannot contain some keys starting with '.' and some not. The \
                                 exports object must either be an object of package subpath \
                                 keys or an object of main entry condition name keys only.",
                                url_path(&package.url).display(),
                                display_base(base)
                            ),
                        ));
                    }
                    Some(_) => {}
                }
            }
            Ok(sugar.unwrap_or(false))
        }
        _ => Ok(false),
    }
}

/// The best `*` pattern key matching `key` (Node's `patternKeyCompare`),
/// and the part the `*` matches.
fn best_pattern<'m>(
    map: &'m serde_json::Map<String, Value>,
    key: &str,
) -> Option<(&'m str, String)> {
    let mut best: Option<&'m str> = None;
    let mut matched = String::new();
    for candidate in map.keys() {
        let Some(star) = candidate.find('*') else {
            continue;
        };
        if !key.starts_with(&candidate[..star]) {
            continue;
        }
        let trailer = &candidate[star + 1..];
        if key.len() >= candidate.len()
            && key.ends_with(trailer)
            && pattern_key_compare(best.unwrap_or(""), candidate) == std::cmp::Ordering::Greater
            && candidate.rfind('*') == Some(star)
        {
            best = Some(candidate);
            matched = key[star..key.len() - trailer.len()].to_owned();
        }
    }
    best.map(|b| (b, matched))
}

/// Node's `patternKeyCompare`: `Less` if `a` sorts first (is more
/// specific), `Greater` if `b` does.
fn pattern_key_compare(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    let a_star = a.find('*');
    let b_star = b.find('*');
    let base_a = a_star.map_or(a.len(), |i| i + 1);
    let base_b = b_star.map_or(b.len(), |i| i + 1);
    if base_a > base_b {
        return Less;
    }
    if base_b > base_a {
        return Greater;
    }
    if a_star.is_none() {
        return Greater;
    }
    if b_star.is_none() {
        return Less;
    }
    if a.len() > b.len() {
        return Less;
    }
    if b.len() > a.len() {
        return Greater;
    }
    Equal
}

/// Node's `deprecatedInvalidSegmentRegEx`, where Node throws: a segment
/// (between `/` or `\`) that is `.`, `..` or `node_modules`,
/// case-insensitively, percent-encoded or not. (Node's wider
/// `invalidSegmentRegEx` also matches empty segments, for which it only
/// prints a deprecation warning.)
fn has_invalid_segment(text: &str) -> bool {
    text.split(['/', '\\']).any(|segment| {
        let decoded = percent_decode_ascii(segment).to_ascii_lowercase();
        matches!(decoded.as_str(), "." | ".." | "node_modules")
    })
}

fn percent_decode_ascii(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|d| d as u8)
}

fn is_array_index(key: &str) -> bool {
    !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_digit())
        && (key == "0" || !key.starts_with('0'))
        && key.parse::<u32>().is_ok_and(|n| n != u32::MAX)
}

fn parse_package(url: ModuleSpecifier, value: &Value) -> PackageJson {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    PackageJson {
        name: text("name"),
        main: text("main"),
        kind: match value.get("type").and_then(Value::as_str) {
            Some("module") => PackageType::Module,
            Some("commonjs") => PackageType::CommonJs,
            _ => PackageType::None,
        },
        exports: value.get("exports").filter(|v| !v.is_null()).cloned(),
        imports: value.get("imports").and_then(Value::as_object).cloned(),
        has_imports: value.get("imports").is_some_and(|v| !v.is_null()),
        url,
    }
}

/// The file path of a URL, without its query and fragment.
fn url_path(url: &ModuleSpecifier) -> PathBuf {
    let mut plain = url.clone();
    plain.set_query(None);
    plain.set_fragment(None);
    plain
        .to_file_path()
        .unwrap_or_else(|_| PathBuf::from(plain.path()))
}

fn display_base(base: &ModuleSpecifier) -> String {
    url_path(base).display().to_string()
}

fn invalid_specifier(specifier: &str, reason: &str, base: &ModuleSpecifier) -> ModuleError {
    error(
        "ERR_INVALID_MODULE_SPECIFIER",
        format!(
            "Invalid module \"{specifier}\" {reason} imported from {}",
            display_base(base)
        ),
    )
}

fn invalid_target(
    package: &PackageJson,
    key: &str,
    target: &str,
    internal: bool,
    base: &ModuleSpecifier,
) -> ModuleError {
    let dir = url_path(
        &package
            .url
            .join(".")
            .unwrap_or_else(|_| package.url.clone()),
    );
    let field = if internal { "imports" } else { "exports" };
    let relative = !internal && !target.starts_with("./");
    error(
        "ERR_INVALID_PACKAGE_TARGET",
        format!(
            "Invalid \"{field}\" target \"{target}\" defined for '{key}' in the package config \
             {}/package.json imported from {}{}",
            dir.display(),
            display_base(base),
            if relative {
                "; targets must start with \"./\""
            } else {
                ""
            }
        ),
    )
}

fn invalid_config(path: &Path, reason: &str) -> ModuleError {
    error(
        "ERR_INVALID_PACKAGE_CONFIG",
        format!("Invalid package config {}: {reason}", path.display()),
    )
}

fn exports_not_found(subpath: &str, package: &PackageJson, base: &ModuleSpecifier) -> ModuleError {
    let file = url_path(&package.url);
    error(
        "ERR_PACKAGE_PATH_NOT_EXPORTED",
        if subpath == "." {
            format!(
                "No \"exports\" main defined in {} imported from {}",
                file.display(),
                display_base(base)
            )
        } else {
            format!(
                "Package subpath '{subpath}' is not defined by \"exports\" in {} imported from {}",
                file.display(),
                display_base(base)
            )
        },
    )
}

fn not_found_package(name: &str, base: &ModuleSpecifier) -> ModuleError {
    error(
        "ERR_MODULE_NOT_FOUND",
        format!(
            "Cannot find package '{name}' imported from {}",
            display_base(base)
        ),
    )
}

fn access_denied(specifier: &str, path: &Path, base: &ModuleSpecifier, why: &str) -> ModuleError {
    error(
        "ERR_ACCESS_DENIED",
        format!(
            "Cannot load '{specifier}' imported from {}: {} — {why}",
            display_base(base),
            path.display()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A temporary tree, removed on drop.
    pub(crate) struct Tree(pub PathBuf);
    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Builds the corpus tree (tests/fixtures/esm/tree.json).
    pub(crate) fn corpus_tree(label: &str) -> (Tree, Value) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let corpus: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/esm/tree.json")).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "nextrs-esm-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.canonicalize().unwrap();
        for (file, content) in corpus["files"].as_object().unwrap() {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content.as_str().unwrap()).unwrap();
        }
        for (link, target) in corpus["links"].as_object().unwrap() {
            std::os::unix::fs::symlink(target.as_str().unwrap(), root.join(link)).unwrap();
        }
        (Tree(root), corpus)
    }

    fn node_builtins() -> Vec<String> {
        builtin_exports::EXPORTS
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect()
    }

    fn outcome(root: &Path, result: Result<ModuleSpecifier, ModuleError>) -> Value {
        match result {
            Ok(url) if url.scheme() == "file" => {
                let suffix = format!(
                    "{}{}",
                    url.query().map(|q| format!("?{q}")).unwrap_or_default(),
                    url.fragment().map(|f| format!("#{f}")).unwrap_or_default()
                );
                let path = url_path(&url);
                json!({ "resolved": format!("{}{suffix}", path.strip_prefix(root).unwrap().display()) })
            }
            Ok(url) => json!({ "resolved": url.as_str() }),
            Err(e) => json!({ "code": e.code }),
        }
    }

    /// The resolver gives Node 22.20's answer for every `import` case of
    /// the corpus (scripts/esm-resolution-corpus.mjs), except where the
    /// runtime refuses on purpose.
    #[test]
    fn import_resolution_matches_node() {
        let (tree, corpus) = corpus_tree("corpus");
        let root = &tree.0;
        let expected: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/esm/resolution.expected.json"
        ))
        .unwrap();
        assert_eq!(expected["node"], builtin_exports::NODE_VERSION);
        let resolver = Resolver::new(FsPolicy::new([root.clone()]), root.clone());
        resolver.set_builtins(node_builtins());
        let mut compared = 0;
        let mut mismatches = Vec::new();
        for case in expected["results"].as_array().unwrap() {
            if case["mode"] != "import" {
                continue;
            }
            let from = root.join(case["from"].as_str().unwrap());
            let specifier = case["specifier"].as_str().unwrap();
            let referrer = ModuleSpecifier::from_file_path(&from).unwrap();
            let got = outcome(
                root,
                resolver.resolve(specifier, referrer.as_str(), Mode::Import),
            );
            let mut want = case.clone();
            let want = want.as_object_mut().unwrap();
            want.retain(|k, _| k == "resolved" || k == "code");
            // Intentional: no data: URLs (D2 security model).
            if specifier.starts_with("data:") {
                assert_eq!(got, json!({ "code": "ERR_UNSUPPORTED_ESM_URL_SCHEME" }));
                continue;
            }
            compared += 1;
            if got != Value::Object(want.clone()) {
                mismatches.push(format!(
                    "{specifier:?} from {}: node {want:?}, nextrs {got}",
                    case["from"]
                ));
            }
        }
        assert!(compared > 100, "{compared}");
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
        let _ = corpus;
    }

    /// Node's `Module._nodeModulePaths` (the JavaScript side computes it).
    fn node_module_paths(from: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut dir = Some(from);
        while let Some(d) = dir {
            if d.file_name().is_some_and(|n| n != "node_modules") {
                out.push(d.join("node_modules"));
            }
            dir = d.parent();
        }
        out.push(PathBuf::from("/node_modules"));
        out
    }

    /// The resolver's require mode gives Node 22.20's answer for every
    /// `require` case of the corpus (built-ins and lookup paths as
    /// 02_node.js computes them, extensions `.js`, `.json`, `.node`).
    #[test]
    fn require_resolution_matches_node() {
        let (tree, _) = corpus_tree("corpus-require");
        let root = &tree.0;
        let expected: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/esm/resolution.expected.json"
        ))
        .unwrap();
        let resolver = Resolver::new(FsPolicy::new([root.clone()]), root.clone());
        resolver.set_builtins(node_builtins());
        let extensions = [".js".to_owned(), ".json".to_owned(), ".node".to_owned()];
        let builtin = |request: &str| -> Option<Value> {
            let (name, prefixed) = match request.strip_prefix("node:") {
                Some(name) => (name, true),
                None => (request, false),
            };
            let known = builtin_exports::EXPORTS.iter().any(|(n, _)| *n == name);
            match (known, prefixed) {
                (true, true) => Some(json!({ "resolved": format!("node:{name}") })),
                (true, false) if !builtin_exports::PREFIX_ONLY.contains(&name) => {
                    Some(json!({ "resolved": format!("node:{name}") }))
                }
                // require.resolve of an unknown `node:` name looks for a
                // file (require() itself refuses it first, in Module._load).
                _ => None,
            }
        };
        let mut compared = 0;
        let mut mismatches = Vec::new();
        for case in expected["results"].as_array().unwrap() {
            if case["mode"] != "require" {
                continue;
            }
            let from = root.join(case["from"].as_str().unwrap());
            let request = case["specifier"].as_str().unwrap();
            let dir = from.parent().unwrap();
            let got = builtin(request).unwrap_or_else(|| {
                let paths = if is_relative(request) {
                    vec![dir.to_path_buf()]
                } else {
                    node_module_paths(dir)
                };
                match resolver.resolve_require(request, Some(&from), &paths, &extensions, false) {
                    Ok(Some(path)) => json!({ "resolved": path.strip_prefix(root).unwrap().display().to_string() }),
                    Ok(None) => json!({ "code": "MODULE_NOT_FOUND" }),
                    Err(e) => json!({ "code": e.code }),
                }
            });
            let mut want = case.clone();
            let want = want.as_object_mut().unwrap();
            want.retain(|k, _| k == "resolved" || k == "code");
            compared += 1;
            if got != Value::Object(want.clone()) {
                mismatches.push(format!(
                    "{request:?} from {}: node {want:?}, nextrs {got}",
                    case["from"]
                ));
            }
        }
        assert!(compared > 100, "{compared}");
        assert!(
            mismatches.is_empty(),
            "{}\n{} mismatches",
            mismatches.join("\n"),
            mismatches.len()
        );
    }

    /// Read-policy cases Node has no equivalent for: the roots are the
    /// application output and its packages only.
    #[test]
    fn resolution_stays_inside_the_read_roots() {
        let (tree, _) = corpus_tree("policy");
        let root = &tree.0;
        let outside = root.join("outside");
        std::fs::create_dir_all(outside.join("pkg")).unwrap();
        std::fs::write(outside.join("secret.mjs"), "export default 1;\n").unwrap();
        std::fs::write(outside.join("pkg/package.json"), r#"{"name":"pkg"}"#).unwrap();
        std::fs::write(outside.join("pkg/index.js"), "").unwrap();
        std::fs::write(root.join(".env"), "SECRET=1\n").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("node_modules/evil")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.mjs"), root.join("app/escape.mjs"))
            .unwrap();
        let resolver = Resolver::new(
            FsPolicy::new([root.join("app"), root.join("node_modules")]),
            root.join("app"),
        );
        resolver.set_builtins(node_builtins());
        let referrer = ModuleSpecifier::from_file_path(root.join("app/a.mjs")).unwrap();
        let code =
            |specifier: &str| match resolver.resolve(specifier, referrer.as_str(), Mode::Import) {
                Ok(url) => url.to_string(),
                Err(e) => e.code.to_owned(),
            };
        let outside_url = ModuleSpecifier::from_file_path(outside.join("secret.mjs")).unwrap();
        for specifier in [
            "../outside/secret.mjs",
            "../.env",
            "./escape.mjs",
            "evil/secret.mjs",
            "evil",
            outside_url.as_str(),
            "file:///etc/passwd",
            "/etc/passwd",
            "../../../../../../../../etc/passwd",
            "./%2e%2e/.env",
        ] {
            assert_eq!(code(specifier), "ERR_ACCESS_DENIED", "{specifier}");
        }
        // A path outside the roots is refused before it is touched: a
        // missing file outside answers the same as an existing one.
        assert_eq!(code("file:///nonexistent/x.mjs"), "ERR_ACCESS_DENIED");
        assert_eq!(code("/etc/passwd"), code("/etc/definitely-missing"));
        // Packages above the roots are not found (the walk only looks).
        std::fs::create_dir_all(root.join("node_modules_outside")).unwrap();
        assert_eq!(code("pkg"), "ERR_MODULE_NOT_FOUND");
        // No scheme but file: and node:.
        for specifier in [
            "data:text/javascript,1",
            "http://example.com/x.mjs",
            "https://example.com/x.mjs",
            "blob:nodedata:1",
            "npm:jose",
            "jsr:@std/path",
        ] {
            assert_eq!(
                code(specifier),
                "ERR_UNSUPPORTED_ESM_URL_SCHEME",
                "{specifier}"
            );
        }
        // A built-in Node has but the runtime does not register.
        resolver.set_builtins(["fs".to_owned()]);
        let error = resolver
            .resolve("node:http2", referrer.as_str(), Mode::Import)
            .unwrap_err();
        assert_eq!(error.code, "ERR_UNKNOWN_BUILTIN_MODULE");
        assert!(
            error.message.contains("NextRS does not provide"),
            "{}",
            error.message
        );
        assert_eq!(code("node:fs"), "node:fs");
    }

    /// require() reads through the policy too: what lies outside the read
    /// roots is absent, through links, `..`, absolute paths, package
    /// `main` and `exports` alike.
    #[test]
    fn require_resolution_stays_inside_the_read_roots() {
        let (tree, _) = corpus_tree("policy-require");
        let root = &tree.0;
        let outside = root.join("outside");
        std::fs::create_dir_all(outside.join("lib")).unwrap();
        std::fs::write(outside.join("secret.js"), "module.exports = 1;\n").unwrap();
        std::fs::write(outside.join("lib/index.js"), "").unwrap();
        std::fs::write(
            outside.join("package.json"),
            r#"{"name":"evil","main":"secret.js"}"#,
        )
        .unwrap();
        std::fs::write(root.join(".env"), "SECRET=1\n").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("node_modules/evil")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/escaper")).unwrap();
        std::fs::write(
            root.join("node_modules/escaper/package.json"),
            r#"{"name":"escaper","main":"../../outside/secret.js"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("node_modules/exp")).unwrap();
        std::fs::write(
            root.join("node_modules/exp/package.json"),
            r#"{"name":"exp","exports":{"./*":"./*"}}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside.join("secret.js"),
            root.join("node_modules/exp/s.js"),
        )
        .unwrap();
        let resolver = Resolver::new(
            FsPolicy::new([root.join("app"), root.join("node_modules")]),
            root.join("app"),
        );
        let parent = root.join("app/a.mjs");
        let modules = node_module_paths(&root.join("app"));
        let extensions = [".js".to_owned(), ".json".to_owned(), ".node".to_owned()];
        for request in [
            "../outside/secret",
            "../.env",
            "evil",
            "evil/secret.js",
            "escaper",
            "/etc/passwd",
            "../../../../../../../etc/passwd",
        ] {
            let paths = if is_relative(request) {
                vec![root.join("app")]
            } else {
                modules.clone()
            };
            let got = resolver.resolve_require(request, Some(&parent), &paths, &extensions, false);
            assert!(
                matches!(got, Ok(None))
                    || got.as_ref().is_err_and(|e| e.code == "MODULE_NOT_FOUND"),
                "{request}: {got:?}"
            );
        }
        let got = resolver.resolve_require("exp/s.js", Some(&parent), &modules, &extensions, false);
        assert!(got.is_err(), "{got:?}");
        // A file inside resolves.
        assert!(matches!(
            resolver.resolve_require(
                "./b.mjs",
                Some(&parent),
                &[root.join("app")],
                &extensions,
                false
            ),
            Ok(Some(_))
        ));
    }

    #[test]
    fn formats_follow_extension_and_package_type() {
        let (tree, _) = corpus_tree("format");
        let root = &tree.0;
        let resolver = Resolver::new(FsPolicy::new([root.clone()]), root.clone());
        let format = |path: &str| resolver.format(&root.join(path)).unwrap();
        assert_eq!(format("node_modules/esm-only/index.js"), Format::Module);
        assert_eq!(format("app/cjs.js"), Format::CommonJs);
        assert_eq!(format("node_modules/nomain/index.js"), Format::Ambiguous);
        assert_eq!(format("node_modules/dual/esm/node.mjs"), Format::Module);
        assert_eq!(format("node_modules/dual/cjs/node.cjs"), Format::CommonJs);
        assert_eq!(format("app/data.json"), Format::Json);
        assert_eq!(format("node_modules/addon/build/addon.node"), Format::Addon);
        assert_eq!(format("x.wasm"), Format::Wasm);
        assert_eq!(format("x.ts"), Format::Unknown(".ts".into()));
        resolver.set_detected(root.join("node_modules/nomain/index.js"), true);
        assert_eq!(format("node_modules/nomain/index.js"), Format::Module);
    }

    #[test]
    fn pattern_keys_sort_as_node_sorts_them() {
        use std::cmp::Ordering::*;
        assert_eq!(pattern_key_compare("./a/*", "./a/b/*"), Greater);
        assert_eq!(pattern_key_compare("./a/b/*", "./a/*"), Less);
        assert_eq!(pattern_key_compare("./a/*.js", "./a/*"), Less);
        assert_eq!(pattern_key_compare("", "./a/*"), Greater);
        assert!(has_invalid_segment("a/%2E%2e/b"));
        assert!(has_invalid_segment("a\\NODE_modules"));
        assert!(has_invalid_segment("nod%65_modules/x"));
        assert!(!has_invalid_segment("a//b"));
        assert!(!has_invalid_segment("..a/b"));
        assert!(is_array_index("0") && is_array_index("12") && !is_array_index("01"));
    }

    #[test]
    fn caches_are_bounded() {
        let (tree, _) = corpus_tree("bounded");
        let root = &tree.0;
        let resolver = Resolver::new(FsPolicy::new([root.clone()]), root.clone());
        let referrer = ModuleSpecifier::from_file_path(root.join("app/a.mjs")).unwrap();
        for i in 0..(CACHE_LIMIT + 10) {
            let _ = resolver.resolve(
                &format!("./missing-{i}.mjs"),
                referrer.as_str(),
                Mode::Import,
            );
        }
        assert!(resolver.kinds.borrow().len() <= CACHE_LIMIT);
        assert!(
            resolver
                .resolve("./b.mjs", referrer.as_str(), Mode::Import)
                .is_ok()
        );
    }
}
