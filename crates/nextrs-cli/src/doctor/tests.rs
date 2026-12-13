//! Doctor against the redacted `next build` snapshots in `tests/data`
//! (Next.js 16.4.3 and 16.4.6), copied and altered per scenario.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use clap::Parser;

use super::report::{Level, Report, Status};
use super::{DoctorArgs, EnvVar, diagnose, render};

fn snapshot(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/data")
        .join(name)
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A fresh, writable directory (a copy of `snapshot` when given).
fn scratch(snapshot_name: Option<&str>) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nextrs-doctor-unit-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    match snapshot_name {
        Some(name) => copy_dir(&snapshot(name), &dir),
        None => std::fs::create_dir_all(&dir).unwrap(),
    }
    dir
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A project as a developer has it: package.json and node_modules/next.
fn installed(dir: &Path, version: &str) {
    write(
        &dir.join("package.json"),
        &format!(r#"{{"name":"app","dependencies":{{"next":"{version}"}}}}"#),
    );
    write(
        &dir.join("node_modules/next/package.json"),
        &format!(r#"{{"name":"next","version":"{version}"}}"#),
    );
}

fn set_build_version(dir: &Path, version: &str) {
    write(
        &dir.join(".next/diagnostics/framework.json"),
        &format!(r#"{{"name":"Next.js","version":"{version}"}}"#),
    );
}

fn args(dir: &Path, extra: &[&str]) -> DoctorArgs {
    let mut argv = vec!["nextrs", "doctor", dir.to_str().unwrap()];
    argv.extend_from_slice(extra);
    match crate::Cli::try_parse_from(argv).unwrap().command {
        crate::Command::Doctor(args) => args,
        _ => unreachable!(),
    }
}

/// A machine with 16 GiB and no container limit, whatever the test runs
/// on; `--container-memory` sets a limit.
fn run(dir: &Path, extra: &[&str]) -> Report {
    let args = args(dir, extra);
    let probe = if args.runtime.container_memory.is_some() {
        super::memory::Probe::detect(&args)
    } else {
        super::memory::Probe {
            container: None,
            physical: Some(16 << 30),
        }
    };
    super::diagnose_with(&args, &|_| EnvVar::Unset, &probe).unwrap()
}

fn level(report: &Report, code: &str) -> Option<Level> {
    report
        .findings
        .iter()
        .find(|f| f.code == code)
        .map(|f| f.level)
}

fn errors(report: &Report) -> Vec<String> {
    report
        .findings
        .iter()
        .filter(|f| f.level == Level::Error)
        .map(|f| format!("{} {}: {}", f.code, f.title, f.message))
        .collect()
}

#[test]
fn a_supported_build_has_no_blockers() {
    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.4.6");
    let report = run(&dir, &[]);
    assert_eq!(errors(&report), Vec::<String>::new());
    assert_eq!(report.exit_code, 0);
    assert!(report.complete);
    // Off the release platform (a developer's macOS), the only warnings are
    // the platform's own.
    if cfg!(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_env = "gnu"
    )) {
        assert_eq!(report.status, Status::Ok, "{:#?}", report.findings);
    } else {
        let warnings: Vec<&str> = report
            .findings
            .iter()
            .filter(|f| f.level == Level::Warning)
            .map(|f| f.code)
            .collect();
        assert!(
            warnings
                .iter()
                .all(|c| ["NEXTRS-DOC-001", "NEXTRS-DOC-002"].contains(c)),
            "{warnings:?}"
        );
    }
    for code in [
        "NEXTRS-DOC-004",
        "NEXTRS-DOC-005",
        "NEXTRS-DOC-103",
        "NEXTRS-DOC-104",
        "NEXTRS-DOC-107",
        "NEXTRS-DOC-200",
        "NEXTRS-DOC-201",
    ] {
        assert_eq!(level(&report, code), Some(Level::Pass), "{code}");
    }
    // Static analysis never claims full compatibility.
    assert_eq!(level(&report, "NEXTRS-DOC-307"), Some(Level::Unknown));
    assert_eq!(report.project.app_router, Some(true));
    assert_eq!(report.environment.next_build.as_deref(), Some("16.4.6"));
}

#[test]
fn a_missing_build_is_an_incomplete_assessment() {
    let dir = scratch(None);
    write(
        &dir.join("package.json"),
        r#"{"name":"app","dependencies":{"next":"^16.4.6"}}"#,
    );
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-101"), Some(Level::Warning));
    assert_eq!(level(&report, "NEXTRS-DOC-004"), Some(Level::Pass));
    assert_eq!(level(&report, "NEXTRS-DOC-005"), Some(Level::Unknown));
    assert_eq!(report.status, Status::Incomplete);
    assert!(!report.complete);
    assert_eq!(report.exit_code, 0);
    // Environment checks still ran.
    assert!(level(&report, "NEXTRS-DOC-001").is_some());
    assert_eq!(run(&dir, &["--strict"]).exit_code, 1);
}

#[test]
fn an_unsupported_installed_major_without_a_build_is_a_blocker() {
    let dir = scratch(None);
    installed(&dir, "15.5.12");
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-005"), Some(Level::Error));
    assert_eq!(report.status, Status::Blocked);
    assert_eq!(report.exit_code, 1);
}

#[test]
fn corrupted_build_metadata_is_a_blocker() {
    let dir = scratch(Some("next-16.4.3-default"));
    write(&dir.join(".next/routes-manifest.json"), "{ not json");
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-102"), Some(Level::Error));
    assert_eq!(report.status, Status::Blocked);
    assert!(!report.complete);
    assert_eq!(report.exit_code, 1);

    // Incomplete: a manifest next build always writes is gone.
    let dir = scratch(Some("next-16.4.3-default"));
    std::fs::remove_file(dir.join(".next/prerender-manifest.json")).unwrap();
    let report = run(&dir, &[]);
    assert_eq!(report.exit_code, 1, "{:#?}", report.findings);
}

#[test]
fn version_policy_is_the_adapters() {
    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "15.5.12");
    set_build_version(&dir, "15.5.12");
    let report = run(&dir, &[]);
    let finding = report
        .findings
        .iter()
        .find(|f| f.code == "NEXTRS-DOC-104")
        .unwrap();
    assert_eq!(finding.level, Level::Error);
    assert_eq!(
        finding.inspect_code,
        Some(nextrs_adapter::UNSUPPORTED_VERSION_CODE)
    );
    // The installed version only informs when a build exists.
    assert_eq!(level(&report, "NEXTRS-DOC-005"), Some(Level::Info));
    assert_eq!(report.exit_code, 1);

    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.5.0");
    set_build_version(&dir, "16.5.0");
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-104"), Some(Level::Warning));
    assert_eq!(report.exit_code, 0);
    assert_eq!(run(&dir, &["--strict"]).exit_code, 1);

    // 16.4.3: tested line, published advisories.
    let report = run(&snapshot("next-16.4.3-default"), &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-104"), Some(Level::Pass));
    assert_eq!(level(&report, "NEXTRS-DOC-006"), Some(Level::Warning));
}

#[test]
fn installed_and_build_versions_must_match() {
    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.4.7");
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-106"), Some(Level::Warning));
}

#[test]
fn unsupported_framework_features_are_blockers() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    write(
        &dir.join(".next/server/middleware-manifest.json"),
        r#"{"version":3,"middleware":{"/":{"name":"middleware"}},"sortedMiddleware":["/"],"functions":{}}"#,
    );
    write(
        &dir.join(".next/server/server-reference-manifest.json"),
        r#"{"node":{},"edge":{"7f00":{"workers":{}}}}"#,
    );
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-212"), Some(Level::Error));
    assert_eq!(level(&report, "NEXTRS-DOC-207"), Some(Level::Error));
    assert_eq!(level(&report, "NEXTRS-DOC-200"), None);
    assert_eq!(report.exit_code, 1);
}

#[test]
fn app_and_pages_routers_are_detected() {
    let app = run(&snapshot("next-16.4.6-static-params"), &[]);
    assert_eq!(level(&app, "NEXTRS-DOC-201"), Some(Level::Pass));
    assert_eq!(level(&app, "NEXTRS-DOC-202"), None);
    assert_eq!(level(&app, "NEXTRS-DOC-223"), Some(Level::Info));
    let pages = run(&snapshot("next-16.4.6-pages-optimized-dynamic"), &[]);
    assert_eq!(level(&pages, "NEXTRS-DOC-202"), Some(Level::Info));
    assert_eq!(pages.project.pages_router, Some(true));
}

#[test]
fn dynamic_routes_need_embedded_v8() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-203"), Some(Level::Info));
    assert_eq!(level(&report, "NEXTRS-DOC-204"), Some(Level::Info));
    assert_eq!(level(&report, "NEXTRS-DOC-401"), Some(Level::Info));
    let none = run(&dir, &["--js-runtime", "none"]);
    assert_eq!(level(&none, "NEXTRS-DOC-401"), Some(Level::Warning));
    let v8 = run(&dir, &["--js-runtime", "embedded-v8"]);
    assert_eq!(level(&v8, "NEXTRS-DOC-401"), Some(Level::Pass));

    // Server Actions: nextrs start refuses them without embedded V8.
    write(
        &dir.join(".next/server/server-reference-manifest.json"),
        r#"{"node":{"7f00":{"workers":{},"layer":{}}},"edge":{}}"#,
    );
    let actions = run(&dir, &["--js-runtime", "none"]);
    assert_eq!(level(&actions, "NEXTRS-DOC-206"), Some(Level::Info));
    assert_eq!(level(&actions, "NEXTRS-DOC-401"), Some(Level::Error));
    assert_eq!(run(&dir, &[]).exit_code, 0);

    // Without node_modules/next, the isolates cannot start.
    std::fs::remove_dir_all(dir.join("node_modules")).unwrap();
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-105"), Some(Level::Error));
    let report = run(&dir, &["--js-runtime", "none"]);
    assert_eq!(level(&report, "NEXTRS-DOC-105"), None);
}

#[test]
fn adapter_diagnostics_are_reported() {
    let dir = scratch(Some("next-16.4.3-adapter"));
    write(&dir.join(".next/BUILD_ID"), "another-build");
    std::fs::remove_dir_all(dir.join(".next/static")).unwrap();
    let report = run(&dir, &[]);
    let stale = report
        .findings
        .iter()
        .find(|f| f.code == "NEXTRS-DOC-110")
        .unwrap();
    assert_eq!(stale.level, Level::Warning);
    assert_eq!(stale.inspect_code, Some("stale-adapter-output"));
    assert_eq!(level(&report, "NEXTRS-DOC-111"), Some(Level::Warning));
    assert_eq!(report.project.metadata_source, Some("internal-manifests"));
    let fresh = run(&snapshot("next-16.4.3-adapter"), &[]);
    assert_eq!(fresh.project.metadata_source, Some("adapter-api"));
    assert_eq!(level(&fresh, "NEXTRS-DOC-110"), None);
}

#[test]
fn invalid_runtime_options_are_reported_as_start_would_refuse_them() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    let report = run(
        &dir,
        &[
            "--net-allow",
            "ftp://example.com",
            "--trusted-proxy",
            "not-an-address",
            "--cache-dir",
            dir.join(".next/cache-here").to_str().unwrap(),
            "--image-cache-dir",
            dir.join("images").to_str().unwrap(),
        ],
    );
    assert_eq!(level(&report, "NEXTRS-DOC-402"), Some(Level::Error));
    assert_eq!(level(&report, "NEXTRS-DOC-406"), Some(Level::Error));
    assert_eq!(level(&report, "NEXTRS-DOC-404"), Some(Level::Error));
    assert_eq!(level(&report, "NEXTRS-DOC-405"), Some(Level::Error));
    // Checked, not created.
    assert!(!dir.join(".next/cache-here").exists());
    assert!(!dir.join("images").exists());

    let outside = scratch(None);
    let report = run(
        &dir,
        &[
            "--net-allow",
            "api.example.com",
            "--trusted-proxy",
            "10.0.0.0/8",
            "--cache-dir",
            outside.join("data-cache").to_str().unwrap(),
        ],
    );
    assert_eq!(level(&report, "NEXTRS-DOC-404"), Some(Level::Pass));
    assert_eq!(level(&report, "NEXTRS-DOC-406"), Some(Level::Pass));
    assert_eq!(level(&report, "NEXTRS-DOC-415"), Some(Level::Pass));
    assert!(!outside.join("data-cache").exists());
    // A public bind address without a forwarded-header policy: the
    // headers are removed by default, so this is advice, not a warning.
    let report = run(&dir, &["--host", "0.0.0.0"]);
    assert_eq!(level(&report, "NEXTRS-DOC-406"), Some(Level::Info));
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-406"), Some(Level::Info));
    // Passing them through from everyone is an explicit choice, and warned
    // about on a public bind address.
    let report = run(&dir, &["--host", "0.0.0.0", "--pass-forwarded-headers"]);
    assert_eq!(level(&report, "NEXTRS-DOC-406"), Some(Level::Warning));
}

#[test]
fn load_env_is_checked_without_reporting_values() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    write(
        &dir.join(".env.production"),
        "DATABASE_URL=postgres://app:hunter2@db/app\n",
    );
    let report = run(&dir, &["--load-env"]);
    let finding = report
        .findings
        .iter()
        .find(|f| f.code == "NEXTRS-DOC-407")
        .unwrap();
    assert_eq!(finding.level, Level::Pass);
    assert!(
        finding.message.contains(".env.production"),
        "{}",
        finding.message
    );
    assert!(!render::json(&report).contains("hunter2"));
    // A file linked out of the project would stop nextrs start --load-env.
    let outside = scratch(None);
    write(&outside.join("secrets.env"), "TOKEN=s3cret\n");
    std::os::unix::fs::symlink(outside.join("secrets.env"), dir.join(".env")).unwrap();
    let report = run(&dir, &["--load-env"]);
    let finding = report
        .findings
        .iter()
        .find(|f| f.code == "NEXTRS-DOC-407")
        .unwrap();
    assert_eq!(finding.level, Level::Error);
    assert!(
        finding.message.contains("outside the project"),
        "{}",
        finding.message
    );
    assert!(!render::json(&report).contains("s3cret"));
}

#[test]
fn env_files_are_reported_by_name_only() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    write(
        &dir.join(".env.production"),
        "DATABASE_URL=postgres://app:hunter2@db/app\nNEXT_PUBLIC_SITE=https://x\n",
    );
    let report = run(&dir, &[]);
    let finding = report
        .findings
        .iter()
        .find(|f| f.code == "NEXTRS-DOC-407")
        .unwrap();
    assert_eq!(finding.level, Level::Warning);
    assert!(finding.message.contains("DATABASE_URL"));
    assert!(!finding.message.contains("NEXT_PUBLIC_SITE"));
    let json = render::json(&report);
    assert!(!json.contains("hunter2"));
    assert!(!json.contains("postgres://"));

    let passed = run(&dir, &["--js-env", "DATABASE_URL"]);
    assert_eq!(level(&passed, "NEXTRS-DOC-407"), Some(Level::Pass));
    // Not set where Doctor runs (the test environment sets nothing).
    assert_eq!(level(&passed, "NEXTRS-DOC-408"), Some(Level::Warning));
    let set = diagnose(&args(&dir, &["--js-env", "DATABASE_URL"]), &|_| EnvVar::Set).unwrap();
    assert_eq!(level(&set, "NEXTRS-DOC-408"), None);
    // Set to an empty string: nextrs start passes it without a warning
    // (found on Velasia Airways, whose optional tokens are empty).
    let empty = diagnose(&args(&dir, &["--js-env", "DATABASE_URL"]), &|_| {
        EnvVar::Empty
    })
    .unwrap();
    assert_eq!(level(&empty, "NEXTRS-DOC-408"), None);
}

#[test]
fn node_api_evidence_comes_from_route_traces() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    write(
        &dir.join(".next/server/app/api/health/route.js.nft.json"),
        r#"{"version":1,"files":["../../../../../node_modules/pg/lib/index.js",
            "../../../../../node_modules/bcrypt/lib/binding/napi-v3/bcrypt_lib.node",
            "../../../../../node_modules/next/dist/server/next.js"]}"#,
    );
    // next start's own trace: not NextRS's concern.
    write(
        &dir.join(".next/next-server.js.nft.json"),
        r#"{"version":1,"files":["../node_modules/@img/sharp-linux-x64/lib/sharp.node","../node_modules/puppeteer/x.js"]}"#,
    );
    let report = run(&dir, &[]);
    let native = report
        .findings
        .iter()
        .find(|f| f.code == "NEXTRS-DOC-301")
        .unwrap();
    assert_eq!(native.level, Level::Warning);
    assert!(native.message.contains("bcrypt (app/api/health/route.js)"));
    assert!(!native.message.contains("sharp"));
    assert_eq!(level(&report, "NEXTRS-DOC-302"), Some(Level::Warning));
    assert_eq!(level(&report, "NEXTRS-DOC-303"), None);
    // Warnings, not blockers: an optional addon may be loaded in try/catch.
    assert_eq!(report.exit_code, 0);

    // A build with traces and nothing in them.
    write(
        &dir.join(".next/server/app/api/health/route.js.nft.json"),
        r#"{"version":1,"files":["../../../../../node_modules/next/dist/server/next.js"]}"#,
    );
    let clean = run(&dir, &[]);
    assert_eq!(level(&clean, "NEXTRS-DOC-306"), Some(Level::Pass));
}

#[test]
fn plain_text_output_has_no_escape_codes() {
    let dir = scratch(Some("next-16.4.3-default"));
    let report = run(&dir, &["--js-runtime", "none"]);
    let text = render::text(&report, render::Style { color: false });
    assert!(!text.contains('\x1b'));
    for heading in [
        "NextRS Doctor",
        "\nEnvironment\n",
        "\nBuild\n",
        "\nCompatibility\n",
        "\nNode.js APIs\n",
        "\nRuntime configuration\n",
        "\nResult: No confirmed blockers\n",
        "\nNext steps:\n",
        "[NEXTRS-DOC-401]",
        "  ! ",
        "      → Run nextrs start with --js-runtime embedded-v8.",
    ] {
        assert!(text.contains(heading), "{heading:?} in\n{text}");
    }
    assert!(text.trim_end().ends_with("under NextRS."));
    let colored = render::text(&report, render::Style { color: true });
    assert!(colored.contains("\x1b[33m!\x1b[0m"));
}

#[test]
fn json_output_is_one_deterministic_document() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    let first = render::json(&run(&dir, &[]));
    let second = render::json(&run(&dir, &[]));
    assert_eq!(first, second);
    let value: serde_json::Value = serde_json::from_str(&first).unwrap();
    assert_eq!(value["schemaVersion"], 1);
    assert_eq!(value["cliVersion"], env!("CARGO_PKG_VERSION"));
    assert_eq!(value["status"], "warnings");
    assert_eq!(value["complete"], true);
    assert_eq!(value["exitCode"], 0);
    assert_eq!(value["project"]["buildFound"], true);
    assert_eq!(value["environment"]["os"], std::env::consts::OS);
    for key in ["passed", "info", "warnings", "errors", "unknown"] {
        assert!(value["summary"][key].is_u64(), "{key}");
    }
    let findings = value["findings"].as_array().unwrap();
    for f in findings {
        for key in ["code", "severity", "category", "title", "message"] {
            assert!(f[key].is_string(), "{key} in {f}");
        }
        assert!(f["code"].as_str().unwrap().starts_with("NEXTRS-DOC-"));
    }
    // Findings carry no absolute path of this machine.
    let canonical = dir.canonicalize().unwrap();
    let text = serde_json::to_string(findings).unwrap();
    assert!(!text.contains(canonical.to_str().unwrap()), "{text}");
}

#[test]
fn findings_are_grouped_by_section() {
    let report = run(&snapshot("next-16.4.3-default"), &[]);
    let categories: Vec<_> = report.findings.iter().map(|f| f.category).collect();
    let mut sorted = categories.clone();
    sorted.sort();
    assert_eq!(categories, sorted);
}

#[test]
fn a_dist_directory_is_accepted() {
    let report = run(&snapshot("next-16.4.6-static-params").join(".next"), &[]);
    assert!(report.project.build_found);
    assert_eq!(level(&report, "NEXTRS-DOC-103"), Some(Level::Pass));
}

#[test]
fn invocation_errors_are_not_reports() {
    let missing = std::env::temp_dir().join("nextrs-doctor-does-not-exist");
    assert!(diagnose(&args(&missing, &[]), &|_| EnvVar::Unset).is_err());
    let file = scratch(None).join("file");
    write(&file, "x");
    assert!(diagnose(&args(&file, &[]), &|_| EnvVar::Unset).is_err());
}

/// An untrusted checkout cannot make the report print a file from outside
/// the project through a symlinked build file.
#[cfg(unix)]
#[test]
fn a_build_id_linked_outside_the_build_is_not_read() {
    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.4.6");
    let secret = scratch(None).join("credentials");
    write(&secret, "ghp_SECRETTOKEN");
    std::fs::remove_file(dir.join(".next/BUILD_ID")).unwrap();
    std::os::unix::fs::symlink(&secret, dir.join(".next/BUILD_ID")).unwrap();
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-108"), Some(Level::Warning));
    assert!(!report.complete);
    assert_eq!(report.status, Status::Incomplete);
    assert_eq!(report.exit_code, 0);
    assert_eq!(report.project.build_id, None);
    let json = render::json(&report);
    let text = render::text(&report, render::Style { color: false });
    assert!(!json.contains("SECRETTOKEN") && !text.contains("SECRETTOKEN"));
    // A manifest linked outside is refused the same way.
    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.4.6");
    let outside = scratch(None).join("routes-manifest.json");
    std::fs::rename(dir.join(".next/routes-manifest.json"), &outside).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join(".next/routes-manifest.json")).unwrap();
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-108"), Some(Level::Warning));
    // A link that stays inside the build is fine.
    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.4.6");
    std::fs::rename(dir.join(".next/BUILD_ID"), dir.join(".next/BUILD_ID.real")).unwrap();
    std::os::unix::fs::symlink("BUILD_ID.real", dir.join(".next/BUILD_ID")).unwrap();
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-108"), None);
    assert!(report.complete);
}

#[cfg(unix)]
#[test]
fn env_files_linked_outside_the_project_are_not_read() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    let key = scratch(None).join("id_ed25519");
    write(
        &key,
        "b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW=\n",
    );
    std::os::unix::fs::symlink(&key, dir.join(".env")).unwrap();
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-407"), None);
    assert!(!render::json(&report).contains("b3BlbnNzaC1rZXk"));
}

/// The startup checks read stored responses and list public/: Doctor does
/// not run them on a build that points them elsewhere or loops.
#[cfg(unix)]
#[test]
fn startup_checks_are_skipped_for_builds_that_point_outside() {
    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.4.6");
    let html = walk(&dir.join(".next/server/app"))
        .into_iter()
        .find(|p| p.extension().is_some_and(|e| e == "html"))
        .expect("the snapshot has a prerendered page");
    let outside = scratch(None).join("page.html");
    std::fs::rename(&html, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &html).unwrap();
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-107"), Some(Level::Unknown));
    let json = render::json(&report);
    assert!(!json.contains(outside.to_str().unwrap()));

    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.4.6");
    std::fs::create_dir_all(dir.join("public")).unwrap();
    std::os::unix::fs::symlink(".", dir.join("public/a")).unwrap();
    std::os::unix::fs::symlink(".", dir.join("public/b")).unwrap();
    let report = run(&dir, &[]);
    let finding = report
        .findings
        .iter()
        .find(|f| f.code == "NEXTRS-DOC-107")
        .unwrap();
    assert_eq!(finding.level, Level::Unknown);
    assert!(finding.message.contains("is a link to a directory"));
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        if entry.file_type().unwrap().is_dir() {
            out.extend(walk(&entry.path()));
        } else {
            out.push(entry.path());
        }
    }
    out.sort();
    out
}

#[test]
fn project_text_cannot_drive_the_terminal() {
    let dir = scratch(Some("next-16.4.6-static-params"));
    write(
        &dir.join("package.json"),
        "{\"name\":\"app\\u001b]52;c;ZXZpbA==\\u0007\\u001b[2K\",\"dependencies\":{\"next\":\"16.4.6\"}}",
    );
    write(
        &dir.join("node_modules/next/package.json"),
        r#"{"name":"next","version":"16.4.6"}"#,
    );
    let report = run(&dir, &[]);
    let text = render::text(&report, render::Style { color: false });
    assert!(
        !text.contains('\u{1b}') && !text.contains('\u{7}'),
        "{text}"
    );
    assert!(text.contains("app\\u{1b}]52;c;ZXZpbA=="));
}

#[test]
fn the_cache_directory_is_not_checked_without_the_executor() {
    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.4.6");
    // Inside the build: refused with the executor, ignored by nextrs start
    // without it.
    let inside = dir.join(".next/cache-dir");
    let inside = inside.to_str().unwrap();
    let with = run(&dir, &["--cache-dir", inside]);
    assert_eq!(level(&with, "NEXTRS-DOC-404"), Some(Level::Error));
    let without = run(&dir, &["--js-runtime", "none", "--cache-dir", inside]);
    assert_eq!(level(&without, "NEXTRS-DOC-404"), None);
}

#[test]
fn intercepting_paths_outside_the_proxy_matcher_are_warned_about() {
    let dir = scratch(Some("next-16.4.6-intercept"));
    installed(&dir, "16.4.6");
    assert_eq!(level(&run(&dir, &[]), "NEXTRS-DOC-224"), None, "no proxy");
    let proxy = |regexp: &str, source: &str| {
        write(&dir.join(".next/server/middleware.js"), "");
        write(
            &dir.join(".next/server/functions-config-manifest.json"),
            &serde_json::json!({
                "version": 1,
                "functions": { "/_middleware": { "runtime": "nodejs", "matchers": [
                    { "regexp": regexp, "originalSource": source }
                ] } }
            })
            .to_string(),
        );
    };
    // A matcher for the photo pages only: their four intercepting routes
    // can be requested directly without the proxy.
    proxy(
        r"^(?:\/(_next\/data\/[^/]{1,}))?\/photo(?:\/((?:[^\/#\?]+?)(?:\/(?:[^\/#\?]+?))*))?(\.json|\.rsc|\.segments\/.+\.segment\.rsc)?[\/#\?]?$",
        "/photo/:path*",
    );
    let report = run(&dir, &[]);
    assert_eq!(level(&report, "NEXTRS-DOC-224"), Some(Level::Warning));
    let finding = report
        .findings
        .iter()
        .find(|f| f.code == "NEXTRS-DOC-224")
        .unwrap();
    assert!(finding.title.starts_with("4 "), "{}", finding.title);
    for path in [
        "/(.)photo/",
        "/feed/(..)photo/",
        "/deep/nested/(...)photo/",
        "/shop/cat/(..)(..)photo/",
    ] {
        assert!(
            finding.message.contains(path),
            "{path}: {}",
            finding.message
        );
    }
    assert!(!finding.message.contains("(.)docs"), "{}", finding.message);
    // A matcher that covers every path covers them too.
    proxy("^.*$", "/:path*");
    assert_eq!(level(&run(&dir, &[]), "NEXTRS-DOC-224"), None);
    // A matcher that covers neither the pages nor their interceptors.
    proxy(r"^\/via-proxy(?:\/.*)?$", "/via-proxy/:path*");
    assert_eq!(level(&run(&dir, &[]), "NEXTRS-DOC-224"), None);
}

#[test]
fn next_og_routes_are_reported_with_their_limits() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    assert_eq!(level(&run(&dir, &[]), "NEXTRS-DOC-225"), None);
    // A page whose trace lists next/og (through its metadata image route)
    // renders normally: not reported.
    write(
        &dir.join(".next/server/app/dynamic/page.js.nft.json"),
        r#"{"version":1,"files":["../../../../node_modules/next/dist/compiled/@vercel/og/index.node.js"]}"#,
    );
    assert_eq!(level(&run(&dir, &[]), "NEXTRS-DOC-225"), None);
    // A request-time route handler whose trace lists next/og's runtime, as
    // next build writes it for an ImageResponse route.
    write(
        &dir.join(".next/server/app/api/health/route.js.nft.json"),
        r#"{"version":1,"files":["../../../../node_modules/next/dist/compiled/@vercel/og/index.node.js"]}"#,
    );
    let report = run(&dir, &[]);
    assert_eq!(
        level(&report, "NEXTRS-DOC-225"),
        Some(Level::Warning),
        "{:#?}",
        report
            .findings
            .iter()
            .map(|f| (f.code, f.level, f.title.clone(), f.message.clone()))
            .collect::<Vec<_>>()
    );
    let finding = report
        .findings
        .iter()
        .find(|f| f.code == "NEXTRS-DOC-225")
        .unwrap();
    assert!(
        finding.message.contains("/api/health"),
        "{}",
        finding.message
    );
    assert!(!finding.message.contains("/dynamic"), "{}", finding.message);
    assert!(finding.message.contains("sharp"), "{}", finding.message);
    // These routes run (experimental): they are not an unsupported feature.
    assert!(
        level(&report, "NEXTRS-DOC-200").is_some(),
        "'no known unsupported' expected"
    );
}

fn finding<'a>(report: &'a Report, code: &str) -> Vec<&'a super::report::Finding> {
    report.findings.iter().filter(|f| f.code == code).collect()
}

/// The heap decision under a container limit is nextrs start's own: the
/// default sizes the heaps from the limit, too many isolates get the
/// minimum heap (a warning), too little memory is refused (an error), and
/// an explicit limit that cannot fit is the operator's override (a warning).
#[test]
fn container_memory_sizing_follows_nextrs_start() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    let heap = |extra: &[&str]| {
        let mut argv = vec!["--js-runtime", "embedded-v8"];
        argv.extend_from_slice(extra);
        let report = run(&dir, &argv);
        let sizing = finding(&report, "NEXTRS-DOC-416")
            .into_iter()
            .find(|f| f.level != Level::Info || !f.title.starts_with("Container memory limit"))
            .cloned()
            .unwrap_or_else(|| panic!("no heap finding for {extra:?}"));
        (report, sizing)
    };
    // 2048 MiB, 2 isolates: 64 + 32 (compression) + 2 × 48 reserved; the
    // rest divided.
    let (report, sizing) = heap(&["--container-memory", "2048", "--isolates", "2"]);
    assert_eq!(sizing.level, Level::Info, "{sizing:?}");
    assert!(sizing.title.contains("2 × 928 MiB"), "{sizing:?}");
    assert!(sizing.message.contains("not the process"), "{sizing:?}");
    assert_eq!(errors(&report), Vec::<String>::new());
    // 512 MiB, 4 isolates: the minimum heaps fit, the reserve does not.
    let (_, sizing) = heap(&["--container-memory", "512", "--isolates", "4"]);
    assert_eq!(sizing.level, Level::Warning, "{sizing:?}");
    assert!(sizing.title.contains("minimum heap"), "{sizing:?}");
    // 256 MiB, 4 isolates: nextrs start refuses to start.
    let (report, sizing) = heap(&["--container-memory", "256", "--isolates", "4"]);
    assert_eq!(sizing.level, Level::Error, "{sizing:?}");
    assert!(
        sizing.message.contains("cannot hold 4 isolate(s)"),
        "{sizing:?}"
    );
    assert_eq!(report.exit_code, 1);
    // An explicit limit is applied as given, with a warning.
    let (report, sizing) = heap(&["--container-memory", "1024", "--js-heap-limit", "2048"]);
    assert_eq!(sizing.level, Level::Warning, "{sizing:?}");
    assert!(sizing.title.contains("--js-heap-limit"), "{sizing:?}");
    assert_eq!(report.exit_code, 0);
    // V8's own sizing under a container limit.
    let (_, sizing) = heap(&["--container-memory", "1024", "--profile", "performance"]);
    assert_eq!(sizing.level, Level::Warning, "{sizing:?}");
    assert!(sizing.title.contains("machine's memory"), "{sizing:?}");
    // No container: V8's own sizing is information only.
    let report = run(&dir, &["--js-runtime", "embedded-v8"]);
    assert!(
        finding(&report, "NEXTRS-DOC-416")
            .iter()
            .all(|f| f.level == Level::Info),
        "{:#?}",
        finding(&report, "NEXTRS-DOC-416")
    );
    // Invalid memory flags are refused as nextrs start refuses them.
    let report = run(&dir, &["--memory-reclaim-idle", "100000"]);
    assert!(
        errors(&report)
            .iter()
            .any(|e| e.contains("NEXTRS-DOC-416") && e.contains("--memory-reclaim-idle")),
        "{:?}",
        errors(&report)
    );
}

/// The memory budgets are summed and compared with the limit. Above it:
/// a warning that names the largest budgets. Within it: information that
/// says what the sum does not cover, never a pass.
#[test]
fn aggregate_memory_budgets_are_compared_with_the_limit_and_never_pass() {
    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.4.6");
    let common = ["--js-runtime", "embedded-v8", "--container-memory", "1024"];
    // The defaults: the image budgets and the data cache are outside the
    // heap reserve, so with images they exceed the container.
    let report = run(&dir, &common);
    let sum = finding(&report, "NEXTRS-DOC-417");
    assert_eq!(sum.len(), 1, "{sum:#?}");
    let images = report
        .findings
        .iter()
        .any(|f| f.message.contains("image transformations"));
    if images {
        assert_eq!(sum[0].level, Level::Warning, "{:#?}", sum[0]);
        assert!(
            sum[0].title.contains("above the 1024 MiB limit"),
            "{:#?}",
            sum[0]
        );
    }
    // Small explicit budgets fit: information, with what is not bounded.
    let mut small = common.to_vec();
    small.extend_from_slice(&[
        "--js-heap-limit",
        "256",
        "--cache-max-memory",
        "16",
        "--compression-cache",
        "8",
        "--image-memory-budget",
        "16",
        "--image-source-budget",
        "16",
        "--image-cache-max-memory",
        "8",
    ]);
    let report = run(&dir, &small);
    let sum = finding(&report, "NEXTRS-DOC-417");
    assert_eq!(sum[0].level, Level::Info, "{:#?}", sum[0]);
    assert!(
        sum[0]
            .message
            .contains("does not show that the application fits")
    );
    assert!(
        sum[0].message.contains("ArrayBuffer memory"),
        "{:#?}",
        sum[0]
    );
    for f in &report.findings {
        let text = format!("{} {}", f.title, f.message).to_lowercase();
        assert!(!text.contains("is safe"), "{f:#?}");
        if ["NEXTRS-DOC-416", "NEXTRS-DOC-417"].contains(&f.code) {
            assert_ne!(f.level, Level::Pass, "{f:#?}");
        }
    }
}

#[test]
fn v8_flags_are_checked_with_nextrs_starts_allowlist() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    let v8 = |extra: &[&str]| level(&run(&dir, extra), "NEXTRS-DOC-418");
    assert_eq!(v8(&[]), None);
    assert_eq!(v8(&["--v8-flags=--trace-gc"]), Some(Level::Info));
    assert_eq!(
        v8(&["--v8-flags=--max-old-space-size=256"]),
        Some(Level::Warning)
    );
    assert_eq!(
        v8(&["--v8-flags=--allow-natives-syntax"]),
        Some(Level::Error)
    );
    assert_eq!(
        v8(&["--v8-flags=--expose-gc", "--allow-unsafe-v8-flags"]),
        Some(Level::Error)
    );
    assert_eq!(v8(&["--v8-flags=--turbo-stats"]), Some(Level::Error));
    assert_eq!(
        v8(&["--v8-flags=--turbo-stats", "--allow-unsafe-v8-flags"]),
        Some(Level::Warning)
    );
}

#[test]
fn the_metrics_address_is_classified_by_who_can_reach_it() {
    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.4.6");
    let metrics = |addr: &str| level(&run(&dir, &["--metrics-addr", addr]), "NEXTRS-DOC-419");
    assert_eq!(metrics("127.0.0.1:9100"), Some(Level::Pass));
    assert_eq!(metrics("[::1]:9100"), Some(Level::Pass));
    assert_eq!(metrics("10.0.0.5:9100"), Some(Level::Info));
    assert_eq!(metrics("0.0.0.0:9100"), Some(Level::Warning));
    assert_eq!(metrics("203.0.113.9:9100"), Some(Level::Warning));
    assert_eq!(level(&run(&dir, &[]), "NEXTRS-DOC-419"), None);
}

#[test]
fn network_exceptions_are_reported() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    let report = run(
        &dir,
        &[
            "--net-allow",
            "tcp://db.internal:5432",
            "--net-tls-insecure",
            "tcp://db.internal:5432",
        ],
    );
    let tls = finding(&report, "NEXTRS-DOC-420");
    assert!(
        tls.iter()
            .any(|f| f.level == Level::Warning && f.title.contains("db.internal")),
        "{tls:#?}"
    );
    let report = run(
        &dir,
        &[
            "--net-allow",
            "api.example.com",
            "--net-allow-addr",
            "169.254.0.0/16",
        ],
    );
    assert!(
        finding(&report, "NEXTRS-DOC-420")
            .iter()
            .any(|f| f.level == Level::Warning && f.title.contains("metadata")),
        "{:#?}",
        report.findings
    );
    assert_eq!(level(&run(&dir, &[]), "NEXTRS-DOC-420"), None);
}

/// Edge middleware and skipProxyUrlNormalize are blockers unless each is
/// acknowledged by name with --allow-unsupported; acknowledged, they are
/// warnings that say what does not run.
#[test]
fn unsupported_features_follow_their_acknowledgments() {
    let dir = scratch(Some("next-16.4.3-default"));
    installed(&dir, "16.4.3");
    write(
        &dir.join(".next/server/middleware-manifest.json"),
        r#"{"version":3,"middleware":{"/":{"name":"middleware"}},"sortedMiddleware":["/"],"functions":{}}"#,
    );
    let report = run(&dir, &["--allow-unsupported"]);
    assert_eq!(level(&report, "NEXTRS-DOC-212"), Some(Level::Error));
    let report = run(&dir, &["--allow-unsupported", "--skip-middleware"]);
    let middleware = &finding(&report, "NEXTRS-DOC-212")[0];
    assert_eq!(middleware.level, Level::Warning);
    assert!(
        middleware.message.contains("authorization"),
        "{middleware:#?}"
    );
    assert_eq!(level(&report, "NEXTRS-DOC-421"), Some(Level::Warning));
    assert_eq!(report.exit_code, 0);

    let clean = scratch(Some("next-16.4.6-static-params"));
    installed(&clean, "16.4.6");
    assert_eq!(
        level(&run(&clean, &["--allow-unsupported"]), "NEXTRS-DOC-421"),
        Some(Level::Info)
    );
    assert_eq!(level(&run(&clean, &[]), "NEXTRS-DOC-421"), None);
}

/// A trusted proxy range that a loopback listener never hears from: the
/// proxy's forwarded headers would be removed.
#[test]
fn trusted_proxies_a_loopback_listener_cannot_hear_are_reported() {
    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.4.6");
    let check = |extra: &[&str]| level(&run(&dir, extra), "NEXTRS-DOC-422");
    assert_eq!(
        check(&["--trusted-proxy", "10.0.0.0/8"]),
        Some(Level::Warning)
    );
    assert_eq!(
        check(&["--host", "127.0.0.1", "--trusted-proxy", "10.0.0.0/8"]),
        Some(Level::Warning)
    );
    assert_eq!(check(&["--trusted-proxy", "127.0.0.1"]), None);
    assert_eq!(
        check(&["--host", "0.0.0.0", "--trusted-proxy", "10.0.0.0/8"]),
        None
    );
    assert_eq!(check(&[]), None);
}

/// A nextrs start command line's options are accepted as they are.
#[test]
fn a_start_command_line_can_be_checked_as_it_is() {
    let dir = scratch(Some("next-16.4.6-static-params"));
    installed(&dir, "16.4.6");
    let report = run(
        &dir,
        &[
            "--port",
            "8080",
            "--host",
            "0.0.0.0",
            "--js-runtime",
            "embedded-v8",
            "--isolates",
            "2",
            "--max-concurrent",
            "64",
            "--request-timeout",
            "30",
            "--allow-traced-files",
            "--profile",
            "balanced",
            "--memory-admission",
            "--native-buffer-budget",
            "64",
            "--prerender-cache",
            "32",
            "--image-concurrency",
            "2",
            "--cache-max-memory",
            "32",
            "--trusted-proxy",
            "10.0.0.0/8",
        ],
    );
    assert_eq!(errors(&report), Vec::<String>::new());
}
