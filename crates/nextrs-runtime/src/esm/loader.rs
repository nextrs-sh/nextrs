//! The runtime's module loader: `import()` and static imports of ES
//! modules, CommonJS modules, JSON modules and `node:` built-ins, resolved
//! as Node 22 resolves them ([`Resolver`]) and read through the read
//! policy.
//!
//! What each resolved URL loads as:
//!
//! - an ES module file (`.mjs`, `.js` in a `"type": "module"` scope, or a
//!   `.js` file without a `type` whose syntax is a module's, as Node 22
//!   detects it): its source;
//! - a CommonJS file: a generated facade whose `default` export is
//!   `module.exports` as the runtime's `require` returns it (one module
//!   instance for both), and whose named exports are the names Node's
//!   `cjs-module-lexer` finds in the source, read at evaluation time;
//! - a JSON file, with `with { type: "json" }` only (Node 22);
//! - `node:<name>`: a generated facade whose `default` export is what
//!   `require(name)` returns and whose named exports are Node 22.20's
//!   (`builtin_exports.rs`), with the runtime's values;
//! - a build's custom cache handler written in CommonJS: the facade over
//!   the runtime's cache handler hook (03_server.js), as before.
//!
//! The facades call a frozen hook object the bootstrap installs
//! (`globalThis[Symbol.for("nextrs.esm")]`, 02_node.js). Facade source
//! contains only JSON-encoded paths and names.
//!
//! Finding a CommonJS file's names and detecting an ambiguous file's
//! syntax runs JavaScript (the vendored lexer, the compiler), so it
//! happens in [`ModuleLoader::resolve_with_scope`], which deno_core calls
//! for the root of every `import()` and for every static import of a newly
//! compiled module; the result is cached by real path. No application
//! module is evaluated during resolution (application code can still run
//! there through functions it patched, such as `Module._resolveFilename`,
//! which re-export lexing calls as Node does).
//!
//! Everything is per isolate: the loader, its caches and deno_core's module
//! map are dropped with the isolate, and a replacement starts empty.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use deno_core::error::ModuleLoaderError;
use deno_core::{
    ModuleLoadOptions, ModuleLoadReferrer, ModuleLoadResponse, ModuleLoader, ModuleResolveResponse,
    ModuleSource, ModuleSourceCode, ModuleSpecifier, ModuleType, RequestedModuleType,
    ResolutionKind, v8,
};
use deno_error::JsErrorBox;

use super::builtin_exports;
use super::resolve::{Format, Mode, ModuleError, Resolver, error};
use crate::modules::{CacheHandlerFile, REQUIRE_HOOK};

/// The hook object's global symbol (`Symbol.for(...)`).
pub(crate) const ESM_HOOK: &str = "nextrs.esm";

pub(crate) struct NodeModuleLoader {
    resolver: Rc<Resolver>,
    /// A cache handler's real and configured paths -> the configured path
    /// (the key of the runtime's cache handler hook).
    handlers: HashMap<PathBuf, PathBuf>,
}

impl NodeModuleLoader {
    pub(crate) fn new(resolver: Rc<Resolver>, handlers: &[CacheHandlerFile]) -> Self {
        let mut map = HashMap::new();
        for file in handlers {
            map.insert(file.path.clone(), file.path.clone());
            if let Ok(real) = file.path.canonicalize() {
                map.insert(real, file.path.clone());
            }
        }
        Self {
            resolver,
            handlers: map,
        }
    }

    /// Detects an ambiguous file's syntax and finds a CommonJS file's
    /// named exports, once per real path.
    fn prepare(&self, scope: &mut v8::PinScope, url: &ModuleSpecifier) -> Result<(), ModuleError> {
        if url.scheme() != "file" {
            return Ok(());
        }
        let Some(path) = file_path(url) else {
            return Ok(());
        };
        let Ok(mut format) = self.resolver.format(&path) else {
            return Ok(());
        };
        // A detection that fails (the hook threw, for example near the stack
        // limit) is not an answer: the import fails and nothing is
        // registered, so a later import detects again (the module map would
        // otherwise keep a CommonJS facade for an ES module).
        if format == Format::Ambiguous && !self.resolver.is_detected(&path) {
            let module = call_hook(scope, "detect", &path, |_, result| Some(result.is_true()))
                .map_err(|reason| {
                    error(
                        "ERR_NEXTRS_MODULE_FORMAT",
                        format!(
                            "Cannot determine whether {} is an ES module or CommonJS: {reason}",
                            path.display()
                        ),
                    )
                })?;
            self.resolver.set_detected(path.clone(), module);
            format = if module {
                Format::Module
            } else {
                Format::CommonJs
            };
        }
        // A CommonJS cache handler's module is the hook's facade (no names).
        if matches!(format, Format::CommonJs | Format::Ambiguous)
            && !self.handlers.contains_key(&path)
            && self.resolver.cjs_names(&path).is_none()
            && let Ok(names) = call_hook(scope, "names", &path, strings)
        {
            self.resolver.set_cjs_names(path, names);
        }
        Ok(())
    }

    fn load_module(
        &self,
        specifier: &ModuleSpecifier,
        requested: &RequestedModuleType,
    ) -> Result<ModuleSource, ModuleError> {
        let javascript = |code: String| {
            ModuleSource::new(
                ModuleType::JavaScript,
                ModuleSourceCode::String(code.into()),
                specifier,
                None,
            )
        };
        match requested {
            RequestedModuleType::None | RequestedModuleType::Json => {}
            RequestedModuleType::Other(kind) => {
                return Err(error(
                    "ERR_IMPORT_ATTRIBUTE_UNSUPPORTED",
                    format!("Import attribute \"type\" with value \"{kind}\" is not supported"),
                ));
            }
            _ => {
                return Err(error(
                    "ERR_IMPORT_ATTRIBUTE_UNSUPPORTED",
                    "Import attribute \"type\" with this value is not supported",
                ));
            }
        }
        let json_requested = *requested == RequestedModuleType::Json;
        match specifier.scheme() {
            REFUSED_SCHEME => {
                let refused = specifier.query().unwrap_or_default();
                let scheme = refused.split(':').next().unwrap_or_default();
                Err(error(
                    "ERR_UNSUPPORTED_ESM_URL_SCHEME",
                    format!(
                        "Only URLs with a scheme in: file and node are supported by the NextRS \
                         module loader. Received protocol '{scheme}:'"
                    ),
                ))
            }
            "node" => {
                let name = specifier.path();
                if json_requested {
                    return Err(not_json(specifier));
                }
                // Resolution admitted it; the facade's call fails for a
                // name the runtime does not register.
                Ok(javascript(builtin_facade(name)))
            }
            "file" => {
                let path = file_path(specifier).ok_or_else(|| {
                    error(
                        "ERR_INVALID_MODULE_SPECIFIER",
                        format!("Invalid file URL {specifier}"),
                    )
                })?;
                let format = self.resolver.format(&path)?;
                if json_requested {
                    if format != Format::Json {
                        return Err(not_json(specifier));
                    }
                    return Ok(ModuleSource::new(
                        ModuleType::Json,
                        ModuleSourceCode::String(self.resolver.read_source(&path)?.into()),
                        specifier,
                        None,
                    ));
                }
                if let Some(configured) = self.handlers.get(&path)
                    && !matches!(format, Format::Module)
                {
                    return Ok(javascript(handler_facade(configured)));
                }
                match format {
                    Format::Module => Ok(javascript(self.resolver.read_source(&path)?)),
                    Format::CommonJs | Format::Ambiguous => {
                        // Existence and policy are checked by the resolver
                        // (and again by `require`).
                        let names = self.resolver.cjs_names(&path);
                        Ok(javascript(commonjs_facade(&path, names.as_deref())))
                    }
                    Format::Json => Err(error(
                        "ERR_IMPORT_ATTRIBUTE_MISSING",
                        format!(
                            "Module \"{specifier}\" needs an import attribute of \"type: json\""
                        ),
                    )),
                    Format::Wasm => Err(error(
                        "ERR_UNKNOWN_FILE_EXTENSION",
                        format!(
                            "Unknown file extension \".wasm\" for {} (WebAssembly ES module \
                             imports need a Node.js flag; compile the bytes with \
                             WebAssembly.compile instead)",
                            path.display()
                        ),
                    )),
                    Format::Addon => Err(error(
                        "ERR_UNKNOWN_FILE_EXTENSION",
                        format!(
                            "Unknown file extension \".node\" for {} (native addons cannot be \
                             loaded by NextRS)",
                            path.display()
                        ),
                    )),
                    Format::Unknown(extension) => Err(error(
                        "ERR_UNKNOWN_FILE_EXTENSION",
                        format!(
                            "Unknown file extension \"{extension}\" for {}",
                            path.display()
                        ),
                    )),
                }
            }
            scheme => Err(error(
                "ERR_UNSUPPORTED_ESM_URL_SCHEME",
                format!(
                    "Only URLs with a scheme in: file and node are supported by the NextRS \
                     module loader. Received protocol '{scheme}:'"
                ),
            )),
        }
    }
}

/// The scheme of a URL that stands for a refused import (see
/// [`NodeModuleLoader::resolve`]); `load` rejects it.
const REFUSED_SCHEME: &str = "nextrs-refused";

impl ModuleLoader for NodeModuleLoader {
    /// When an application module's static import is refused, deno_core
    /// falls back to its registered lazily loaded extension modules
    /// (`ext:deno_web/…`) if the specifier names one. Those are the
    /// runtime's internals, which application code must not reach. So a
    /// refused URL with a scheme (`ext:`, `data:`, …) imported by anything
    /// but an extension module resolves to a `nextrs-refused:` URL instead,
    /// which `load` rejects with the resolver's error. Extension modules
    /// (`ext:` referrers) keep deno_core's fallback for their own imports.
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        _kind: ResolutionKind,
    ) -> ModuleResolveResponse {
        match self.resolver.resolve(specifier, referrer, Mode::Import) {
            Ok(url) => Ok(url),
            Err(error)
                if error.code == "ERR_UNSUPPORTED_ESM_URL_SCHEME"
                    && !referrer.starts_with("ext:") =>
            {
                let mut url = ModuleSpecifier::parse(&format!("{REFUSED_SCHEME}:refused"))
                    .expect("a valid URL");
                url.set_query(Some(specifier));
                Ok(url)
            }
            Err(error) => Err(loader_error(error)),
        }
    }

    fn resolve_with_scope(
        &self,
        scope: &mut v8::PinScope,
        specifier: &str,
        referrer: &str,
        kind: ResolutionKind,
        _attributes: &HashMap<String, String>,
    ) -> ModuleResolveResponse {
        let url = self.resolve(specifier, referrer, kind)?;
        self.prepare(scope, &url).map_err(loader_error)?;
        Ok(url)
    }

    /// `import.meta.resolve()`: the resolver's answer, or its error (never
    /// the internal `nextrs-refused:` URL that `resolve` uses to keep
    /// deno_core's extension-module fallback out of reach).
    fn import_meta_resolve(
        &self,
        specifier: &str,
        referrer: &str,
    ) -> Result<ModuleSpecifier, ModuleLoaderError> {
        self.resolver
            .resolve_for_meta(specifier, referrer)
            .map_err(loader_error)
    }

    fn load(
        &self,
        specifier: &ModuleSpecifier,
        _referrer: Option<&ModuleLoadReferrer>,
        options: ModuleLoadOptions,
    ) -> ModuleLoadResponse {
        ModuleLoadResponse::Sync(
            self.load_module(specifier, &options.requested_module_type)
                .map_err(loader_error),
        )
    }
}

fn loader_error(error: ModuleError) -> ModuleLoaderError {
    JsErrorBox::from_err(error)
}

fn not_json(specifier: &ModuleSpecifier) -> ModuleError {
    error(
        "ERR_IMPORT_ATTRIBUTE_TYPE_INCOMPATIBLE",
        format!("Module \"{specifier}\" is not of type \"json\""),
    )
}

fn file_path(url: &ModuleSpecifier) -> Option<PathBuf> {
    let mut plain = url.clone();
    plain.set_query(None);
    plain.set_fragment(None);
    plain.to_file_path().ok()
}

fn json(text: &str) -> String {
    serde_json::to_string(text).expect("a string serializes")
}

/// `export { e0 as "name" }` lines: names are JSON string literals (valid
/// module export names when well-formed, which the hook guarantees).
fn exports_from(values: &str, names: &[&str]) -> String {
    let mut code = String::new();
    for (index, name) in names.iter().enumerate() {
        code.push_str(&format!(
            "const e{index} = {values}[{index}];\nexport {{ e{index} as {} }};\n",
            json(name)
        ));
    }
    code
}

fn hook() -> String {
    format!("globalThis[Symbol.for({})]", json(ESM_HOOK))
}

pub(crate) fn builtin_facade(name: &str) -> String {
    let names: Vec<&str> = builtin_exports::EXPORTS
        .iter()
        .find(|(module, _)| *module == name)
        .map(|(_, names)| names.to_vec())
        .unwrap_or_default();
    let list = serde_json::to_string(&names).expect("strings serialize");
    format!(
        "const [m, v] = {}.builtin({}, {list});\nexport default m;\n{}",
        hook(),
        json(name),
        exports_from("v", &names)
    )
}

pub(crate) fn commonjs_facade(path: &Path, names: Option<&[String]>) -> String {
    let names: Vec<&str> = names
        .unwrap_or_default()
        .iter()
        .map(String::as_str)
        .filter(|name| *name != "default")
        .collect();
    let list = serde_json::to_string(&names).expect("strings serialize");
    format!(
        "const [m, v] = {}.commonjs({}, {list});\nexport default m;\n{}",
        hook(),
        json(&path.to_string_lossy()),
        exports_from("v", &names)
    )
}

fn handler_facade(configured: &Path) -> String {
    format!(
        "export default globalThis[Symbol.for({})]({});\n",
        json(REQUIRE_HOOK),
        json(&configured.to_string_lossy())
    )
}

/// Calls `hook[method](path)` with the hook object the bootstrap
/// installed, converting the result inside the call's scope. An error (no
/// hook in this context, the call threw, an unexpected result) carries
/// the reason; the caller decides what a failure means. A termination is
/// not caught: it continues once this returns.
fn call_hook<T>(
    scope: &mut v8::PinScope,
    method: &str,
    path: &Path,
    convert: impl FnOnce(&mut v8::PinScope, v8::Local<v8::Value>) -> Option<T>,
) -> Result<T, String> {
    let missing = || "the module loader's hook is not installed".to_owned();
    let context = scope.get_current_context();
    let global = context.global(scope);
    let description = v8::String::new(scope, ESM_HOOK).ok_or_else(missing)?;
    let symbol = v8::Symbol::for_key(scope, description);
    let hook = global.get(scope, symbol.into()).ok_or_else(missing)?;
    let hook = v8::Local::<v8::Object>::try_from(hook).map_err(|_| missing())?;
    let key = v8::String::new(scope, method).ok_or_else(missing)?;
    let function = hook.get(scope, key.into()).ok_or_else(missing)?;
    let function = v8::Local::<v8::Function>::try_from(function).map_err(|_| missing())?;
    let argument = v8::String::new(scope, &path.to_string_lossy())
        .ok_or_else(|| "path too long".to_owned())?;
    v8::tc_scope!(let tc, scope);
    let result = function.call(tc, hook.into(), &[argument.into()]);
    if tc.has_caught() {
        let reason = tc
            .exception()
            .map(|e| e.to_rust_string_lossy(tc))
            .unwrap_or_else(|| "the hook threw".to_owned());
        return Err(reason);
    }
    result
        .and_then(|value| convert(tc, value))
        .ok_or_else(|| "the hook returned an unexpected value".to_owned())
}

/// The most export names a CommonJS facade gets (Node has no limit; real
/// modules have hundreds at most). Bounds what a tampered array can make
/// Rust allocate.
const MAX_NAMES: u32 = 65_536;

/// A JavaScript array of strings as Rust strings (the hook returns only
/// well-formed strings).
fn strings(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> Option<Vec<String>> {
    let array = v8::Local::<v8::Array>::try_from(value).ok()?;
    let length = array.length().min(MAX_NAMES);
    let mut out = Vec::with_capacity(length as usize);
    for index in 0..length {
        let item = array.get_index(scope, index)?;
        if item.is_string() {
            out.push(item.to_rust_string_lossy(scope));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Paths and names reach facade source only as JSON string literals.
    #[test]
    fn facades_quote_paths_and_names() {
        let code = commonjs_facade(
            Path::new("/proj/node_modules/a\"b/x\\y.js"),
            Some(&[
                "plain".to_owned(),
                "not-ident".to_owned(),
                "q\"uote\n});globalThis.pwned=1;//".to_owned(),
                "default".to_owned(),
            ]),
        );
        assert!(
            code.contains(r#".commonjs("/proj/node_modules/a\"b/x\\y.js", ["#),
            "{code}"
        );
        assert!(code.contains(r#"export { e1 as "not-ident" };"#), "{code}");
        assert!(
            code.contains(r#"export { e2 as "q\"uote\n});globalThis.pwned=1;//" };"#),
            "{code}"
        );
        // `default` is module.exports, never a named export.
        assert_eq!(code.matches("export default m;").count(), 1);
        assert!(!code.contains(r#"as "default""#), "{code}");
        let handler = handler_facade(Path::new("/proj/h\"andler.js"));
        assert_eq!(
            handler,
            "export default globalThis[Symbol.for(\"nextrs.cacheHandlerModule\")](\"/proj/h\\\"andler.js\");\n"
        );
    }

    #[test]
    fn builtin_facades_export_node_names() {
        let code = builtin_facade("path");
        assert!(code.contains(r#".builtin("path", ["#), "{code}");
        for name in ["join", "resolve", "posix", "win32", "sep"] {
            assert!(
                code.contains(&format!("as \"{name}\" }};")),
                "{name}: {code}"
            );
        }
        // A name outside Node's table has only a default export.
        assert!(!builtin_facade("no-such-builtin").contains("export {"));
    }

    #[test]
    fn the_table_is_node_22_20s() {
        assert_eq!(
            builtin_exports::NODE_VERSION,
            format!("v{}", crate::REPORTED_NODE_VERSION)
        );
    }
}
