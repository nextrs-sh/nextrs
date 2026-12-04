//! ES modules from `node_modules` and the build: Node 22's resolution
//! ([`resolve`]) and the runtime's module loader ([`loader`]). Design:
//! nextrs-labs RC5-ESM-MODULE-ARCHITECTURE-DECISION.

pub(crate) mod builtin_exports;
pub(crate) mod loader;
pub(crate) mod resolve;

/// The vendored cjs-module-lexer 2.1.0 (the JavaScript lexer Node 22.20
/// bundles; js/vendor/cjs-module-lexer), compiled by the bootstrap on the
/// first import of a CommonJS module.
pub(crate) const CJS_LEXER: &str = include_str!("../../js/vendor/cjs-module-lexer/lexer.js");
