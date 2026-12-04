//! `--allow-traced-files`: the single project files the build's output file
//! traces list become readable, and nothing else of the project. A small
//! project in a temporary directory stands in for a build: one route trace
//! lists data files, files that must never be granted, and files outside
//! the project.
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

const TRACED: [&str; 21] = [
    "assets/font.ttf",
    "content/post.md",
    "content/data.json",
    "certs/ca.pem",
    "linked/font.ttf",
    ".env",
    "config/prod.env",
    "keys/server.key",
    "keys/private.pem",
    "lib/util.js",
    ".secret/token.txt",
    "content",
    "escape.txt",
    "missing.ttf",
    "../outside.txt",
    "data/settings.txt",
    "bin/migrate",
    "lib/util.js ",
    "keys/backup.asc.txt",
    "/proc/self/environ",
    "docker-compose.yml",
];

fn project(label: &str) -> Project {
    let base = std::env::temp_dir().join(format!(
        "nextrs-traced-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let dir = base.join("project");
    for sub in [
        "dist/server/app/api/og",
        "assets",
        "content",
        "certs",
        "config",
        "keys",
        "lib",
        ".secret",
        "linked",
        "untraced",
        "data",
        "bin",
    ] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    let write = |path: &str, text: &str| std::fs::write(dir.join(path), text).unwrap();
    write("assets/font.ttf", "FONT");
    write("content/post.md", "# Post");
    write("content/data.json", "{\"traced\":true}");
    write(
        "certs/ca.pem",
        "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n",
    );
    write(".env", "SECRET=1");
    write("config/prod.env", "SECRET=2");
    write("keys/server.key", "KEY");
    write(
        "keys/private.pem",
        // Assembled here so that the repository holds no key-shaped text.
        &format!(
            "-----BEGIN {0} KEY-----\nMIIE\n-----END {0} KEY-----\n",
            "PRIVATE"
        ),
    );
    write("lib/util.js", "module.exports = 'code';");
    write(".secret/token.txt", "token");
    write("untraced/other.txt", "not traced");
    write("bin/migrate", "#!/usr/bin/env node\nconsole.log('code')\n");
    write("lib/util.js ", "module.exports = 'code';");
    write(
        "keys/backup.asc.txt",
        "-----BEGIN PGP PRIVATE KEY BLOCK-----\nxx\n-----END PGP PRIVATE KEY BLOCK-----\n",
    );
    write("docker-compose.yml", "password: hunter2\n");
    // A second name for .env: indistinguishable from a data file by name.
    std::fs::hard_link(dir.join(".env"), dir.join("data/settings.txt")).unwrap();
    std::fs::write(base.join("outside.txt"), "outside").unwrap();
    // A link inside the project to a traced file, and one that leads out.
    std::os::unix::fs::symlink(dir.join("assets/font.ttf"), dir.join("linked/font.ttf")).unwrap();
    std::os::unix::fs::symlink(base.join("outside.txt"), dir.join("escape.txt")).unwrap();
    let files: Vec<String> = TRACED
        .iter()
        .map(|f| {
            if f.starts_with('/') {
                (*f).to_owned()
            } else {
                format!("../../../../../{f}")
            }
        })
        .chain(["../../../../../node_modules/next/package.json".to_owned()])
        .collect();
    std::fs::write(
        dir.join("dist/server/app/api/og/route.js.nft.json"),
        serde_json::to_vec(&serde_json::json!({ "version": 1, "files": files })).unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("dist/read.js"),
        r#"exports.handler = async (req, res) => {
  const fs = require("node:fs");
  const path = require("node:path");
  const params = new URL(req.url, "http://x").searchParams;
  const target = path.join(process.cwd(), params.get("path"));
  const out = { cwd: process.cwd() };
  try { out.read = fs.readFileSync(target, "utf8"); } catch (error) { out.read = error.code ?? error.name; out.message = error.message; }
  try { out.stat = fs.statSync(target).isFile(); } catch (error) { out.stat = error.code ?? error.name; }
  try { out.list = fs.readdirSync(target); } catch (error) { out.list = error.code ?? error.name; }
  try { require(target); out.require = "loaded"; } catch (error) { out.require = error.code ?? error.name; }
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify(out));
};
"#,
    )
    .unwrap();
    Project(base)
}

fn start(project: &Path, allow: bool) -> std::sync::Arc<Executor> {
    let mut config = config(Limits {
        isolates: 1,
        ..small_limits()
    });
    config.project_dir = project.join("project");
    config.dist_dir = project.join("project/dist");
    if allow {
        config.traced_files = Some(config.traced_file_grants(&[]));
    }
    Executor::start(config).expect("starts")
}

async fn read(executor: &Executor, project: &Path, path: &str) -> Value {
    let mut request = request("read.js", &[]);
    request.entry = project.join("project/dist/read.js");
    request.url = format!("/read?path={}", path.replace('/', "%2F"));
    let out = collect(executor, request).await;
    assert_eq!(out.status, 200, "{}", out.text());
    serde_json::from_slice(&out.body).unwrap()
}

#[tokio::test]
async fn traced_project_files_are_unreadable_by_default_with_a_hint() {
    let p = project("default");
    let executor = start(&p.0, false);
    let out = read(&executor, &p.0, "assets/font.ttf").await;
    assert_eq!(out["read"], "EACCES", "{out}");
    let message = out["message"].as_str().unwrap();
    assert!(message.contains("--allow-traced-files"), "{message}");
    assert_eq!(out["stat"], "EACCES", "{out}");
}

#[tokio::test]
async fn traced_data_files_are_readable_with_the_flag_and_nothing_else() {
    let p = project("allow");
    let executor = start(&p.0, true);
    // process.cwd() is the project directory, as under next start.
    let out = read(&executor, &p.0, "assets/font.ttf").await;
    assert_eq!(out["read"], "FONT", "{out}");
    assert_eq!(out["stat"], true, "{out}");
    assert_eq!(out["list"], "ENOTDIR", "{out}");
    assert!(
        Path::new(out["cwd"].as_str().unwrap()).ends_with("project"),
        "{out}"
    );
    for (path, text) in [
        ("content/post.md", "# Post"),
        ("content/data.json", "{\"traced\":true}"),
        ("linked/font.ttf", "FONT"),
    ] {
        let out = read(&executor, &p.0, path).await;
        assert_eq!(out["read"], text, "{path}: {out}");
    }
    let out = read(&executor, &p.0, "certs/ca.pem").await;
    assert!(
        out["read"].as_str().unwrap().contains("CERTIFICATE"),
        "{out}"
    );
    // Never granted, though traced: env files, dotfiles, key material,
    // code, directories, links out of the project, files outside it. And
    // what is not traced stays unreadable.
    for path in [
        ".env",
        "config/prod.env",
        "keys/server.key",
        "keys/private.pem",
        "lib/util.js",
        ".secret/token.txt",
        "escape.txt",
        "data/settings.txt",
        "bin/migrate",
        "keys/backup.asc.txt",
        "docker-compose.yml",
        "../outside.txt",
        "untraced/other.txt",
        "next.config.js",
    ] {
        let out = read(&executor, &p.0, path).await;
        assert!(
            out["read"] == "EACCES" || out["read"] == "ENOENT",
            "{path}: {out}"
        );
        assert_ne!(out["require"], "loaded", "{path}: {out}");
    }
    // A traced directory: neither listed nor anything below it beyond the
    // traced files themselves.
    let out = read(&executor, &p.0, "content").await;
    assert_eq!(out["list"], "EACCES", "{out}");
    // The hint names the rule when the flag is on.
    let out = read(&executor, &p.0, ".env").await;
    let message = out["message"].as_str().unwrap();
    assert!(message.contains("traces list them"), "{message}");
    assert!(!message.contains("SECRET"), "{message}");
}

#[test]
fn the_grant_list_names_each_refusal() {
    let p = project("grants");
    let dir = p.0.join("project");
    let grants =
        nextrs_runtime::traced_file_grants(&dir.join("dist"), std::slice::from_ref(&dir), &[]);
    let rel = |path: &Path| {
        path.strip_prefix(&dir)
            .unwrap_or(path)
            .display()
            .to_string()
    };
    let granted: Vec<String> = grants.files.iter().map(|f| rel(&f.path)).collect();
    assert_eq!(
        granted,
        [
            "assets/font.ttf",
            "certs/ca.pem",
            "content/data.json",
            "content/post.md",
            "linked/font.ttf"
        ],
        "{grants:?}"
    );
    // The real path vetted with each, which the policy grants as is.
    let linked = grants
        .files
        .iter()
        .find(|f| f.path.ends_with("linked/font.ttf"))
        .unwrap();
    assert_eq!(
        linked.real,
        dir.join("assets/font.ttf").canonicalize().unwrap()
    );
    let refused: std::collections::BTreeMap<String, &str> = grants
        .refused
        .iter()
        .map(|(f, reason)| (rel(f), *reason))
        .collect();
    let not_data = "not a data file type (fonts, images, documents, data)";
    assert_eq!(refused[".env"], "a dotfile or inside a hidden directory");
    assert_eq!(
        refused[".secret/token.txt"],
        "a dotfile or inside a hidden directory"
    );
    assert_eq!(refused["config/prod.env"], "an env file");
    assert_eq!(refused["keys/server.key"], not_data);
    assert_eq!(refused["keys/private.pem"], "contains a private key");
    assert_eq!(refused["keys/backup.asc.txt"], "contains a private key");
    assert_eq!(refused["lib/util.js"], not_data);
    assert_eq!(refused["lib/util.js "], not_data);
    assert_eq!(refused["bin/migrate"], not_data);
    assert_eq!(refused["docker-compose.yml"], not_data);
    assert_eq!(
        refused["data/settings.txt"],
        "a file with more than one hard link"
    );
    assert_eq!(refused["content"], "not a regular file");
    assert_eq!(
        refused["escape.txt"],
        "outside the project (or a link out of it)"
    );
    assert!(
        refused.keys().any(|k| k.ends_with("outside.txt")),
        "{refused:?}"
    );
    assert_eq!(refused["/proc/self/environ"], "a system file");
    // Missing files and node_modules entries are not reported.
    assert!(!refused.contains_key("missing.ttf"), "{refused:?}");
    assert!(
        !refused.keys().any(|k| k.contains("node_modules")),
        "{refused:?}"
    );
    // A cache directory is never granted from.
    let grants = nextrs_runtime::traced_file_grants(
        &dir.join("dist"),
        std::slice::from_ref(&dir),
        &[dir.join("content")],
    );
    assert!(
        grants
            .refused
            .iter()
            .any(|(f, reason)| f.ends_with("content/post.md") && *reason == "in a cache directory"),
        "{grants:?}"
    );
}

/// The workspace root comes from the build: one that is `/` (or holds no
/// package.json or lockfile) is not a root for grants, so nothing outside
/// the project, and nothing under /proc, becomes grantable through it.
#[test]
fn a_build_cannot_make_the_filesystem_root_a_grant_root() {
    let p = project("root");
    let mut config = config(Limits::default());
    config.project_dir = p.0.join("project");
    config.dist_dir = p.0.join("project/dist");
    config.workspace_dir = Some(PathBuf::from("/"));
    let grants = config.traced_file_grants(&[]);
    assert!(
        grants.files.iter().all(|f| f
            .real
            .starts_with(p.0.join("project").canonicalize().unwrap())),
        "{grants:?}"
    );
    assert!(
        grants
            .refused
            .iter()
            .any(|(f, _)| f.ends_with("proc/self/environ")),
        "{grants:?}"
    );
    // Even with `/` passed as a root directly, system files are refused.
    let grants =
        nextrs_runtime::traced_file_grants(&p.0.join("project/dist"), &[PathBuf::from("/")], &[]);
    assert!(
        grants
            .refused
            .iter()
            .any(|(f, reason)| f.ends_with("proc/self/environ") && *reason == "a system file"),
        "{grants:?}"
    );
    assert!(!grants.files.iter().any(|f| f.real.starts_with("/proc")));
}
