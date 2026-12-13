//! With `NEXTRS_V8_REQUIRE_PINNED=1` (CI and release builds; set by
//! `scripts/v8-seeded/fetch.sh` in GitHub Actions), refuses to build unless
//! `RUSTY_V8_ARCHIVE` names the V8 library `scripts/v8-seeded/pin.env` pins,
//! by its SHA-256. Without the variable nothing is checked: a local build
//! may link rusty_v8's prebuilt library, which lacks V8's seeded
//! array-index hash (the `hash_seed` and `executor` tests then fail).
//!
//! The v8 crate's build script falls back to downloading its prebuilt
//! library whenever `RUSTY_V8_ARCHIVE` is unset, without a word; this makes
//! that a build error where the pinned library is required.

use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

fn main() {
    for var in [
        "NEXTRS_V8_REQUIRE_PINNED",
        "RUSTY_V8_ARCHIVE",
        "V8_FROM_SOURCE",
        "DENO_TRYBUILD",
        "DOCS_RS",
        "RUSTY_V8_MIRROR",
        "RUSTY_V8_SRC_BINDING_PATH",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo");
    let pin = Path::new(&manifest).join("../../scripts/v8-seeded/pin.env");
    println!("cargo:rerun-if-changed={}", pin.display());
    if std::env::var("NEXTRS_V8_REQUIRE_PINNED").as_deref() != Ok("1") {
        return;
    }
    let text = std::fs::read_to_string(&pin)
        .unwrap_or_else(|e| fail(&format!("cannot read {}: {e}", pin.display())));
    let pinned = text
        .lines()
        .find_map(|line| line.strip_prefix("ARCHIVE_SHA256="))
        .map(str::trim)
        .filter(|sha| sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or_else(|| fail("scripts/v8-seeded/pin.env pins no V8 library"));
    // The library is built for one v8 crate version: its bindings must be
    // the ones it is linked with.
    let lock = Path::new(&manifest).join("../../Cargo.lock");
    println!("cargo:rerun-if-changed={}", lock.display());
    let locked = std::fs::read_to_string(&lock)
        .ok()
        .and_then(|text| {
            let at = text.find("\nname = \"v8\"\n")?;
            let rest = &text[at..];
            let line = rest.lines().find(|l| l.starts_with("version = "))?;
            Some(
                line.trim_start_matches("version = ")
                    .trim_matches('"')
                    .to_owned(),
            )
        })
        .unwrap_or_else(|| fail("cannot find the v8 crate in Cargo.lock"));
    let pinned_version = text
        .lines()
        .find_map(|line| line.strip_prefix("V8_CRATE_VERSION="))
        .map(str::trim)
        .unwrap_or_default();
    if locked != pinned_version {
        fail(&format!(
            "Cargo.lock has v8 {locked}, but the pinned library is for {pinned_version}: \
             rebuild and pin it (scripts/v8-seeded/README.md)"
        ));
    }
    if std::env::var("V8_FROM_SOURCE").is_ok_and(|v| !v.is_empty() && v != "0") {
        fail("V8_FROM_SOURCE builds V8 here instead of linking the pinned library");
    }
    // Each makes the v8 crate's build script link something else, or with
    // other bindings, than the file checked below.
    for var in [
        "DENO_TRYBUILD",
        "DOCS_RS",
        "RUSTY_V8_MIRROR",
        "RUSTY_V8_SRC_BINDING_PATH",
    ] {
        if std::env::var_os(var).is_some() {
            fail(&format!(
                "{var} is set: unset it when the pinned library is required"
            ));
        }
    }
    let archive = std::env::var("RUSTY_V8_ARCHIVE").unwrap_or_else(|_| {
        fail(
            "RUSTY_V8_ARCHIVE is unset, so the v8 crate would link its prebuilt library \
             (no seeded hash): run scripts/v8-seeded/fetch.sh",
        )
    });
    // Absolute: a relative path resolves against another directory in the
    // v8 crate's build script than here. The v8 crate takes anything that
    // starts with http: or https: for a URL.
    if !Path::new(&archive).is_absolute()
        || archive.starts_with("http:")
        || archive.starts_with("https:")
    {
        fail(
            "RUSTY_V8_ARCHIVE must be the absolute path of a local file verified by \
             scripts/v8-seeded/fetch.sh",
        );
    }
    println!("cargo:rerun-if-changed={archive}");
    let mut file = std::fs::File::open(&archive)
        .unwrap_or_else(|e| fail(&format!("cannot open RUSTY_V8_ARCHIVE {archive}: {e}")));
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file
            .read(&mut buffer)
            .unwrap_or_else(|e| fail(&format!("cannot read {archive}: {e}")));
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let actual: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if !actual.eq_ignore_ascii_case(pinned) {
        fail(&format!(
            "RUSTY_V8_ARCHIVE {archive} has SHA-256 {actual}, not the pinned {pinned}"
        ));
    }
}

fn fail(message: &str) -> ! {
    eprintln!("error: {message}");
    panic!("the pinned V8 library is required (NEXTRS_V8_REQUIRE_PINNED=1): {message}");
}
