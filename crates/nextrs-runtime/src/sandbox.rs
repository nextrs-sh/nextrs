//! Filesystem capability for JavaScript running in the executor.
//!
//! Next.js handlers read manifests, route entries and chunks at request time,
//! so the engine needs a real `fs`. It gets read access to an explicit list
//! of roots and nothing else. There is no write capability: none of the
//! tested routes write, and adding one must be a deliberate decision.

use std::collections::HashSet;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone)]
pub struct FsPolicy {
    /// Canonical (symlink-resolved) roots.
    read_roots: Vec<PathBuf>,
    /// Single files granted besides the roots (`--allow-traced-files`):
    /// each file's path as granted and its canonical path. Exact matches
    /// only; nothing below or beside them.
    files: HashSet<PathBuf>,
    /// The project directory (canonical), to explain a refused read of a
    /// project file, and whether traced files were granted.
    project: Option<(PathBuf, bool)>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FsDenied {
    /// The path is outside every approved root, or is not a plain absolute
    /// path. Reported for nonexistent paths too, so that the policy cannot be
    /// used to probe for files elsewhere.
    OutsideRoots,
    NotFound,
}

impl fmt::Display for FsDenied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutsideRoots => f.write_str("EACCES"),
            Self::NotFound => f.write_str("ENOENT"),
        }
    }
}

impl FsPolicy {
    /// Roots that do not exist are skipped.
    pub fn new(read_roots: impl IntoIterator<Item = PathBuf>) -> Self {
        let read_roots = read_roots
            .into_iter()
            .filter_map(|root| std::fs::canonicalize(root).ok())
            .collect();
        Self {
            read_roots,
            files: HashSet::new(),
            project: None,
        }
    }

    /// Also grants exactly each of `paths` (absolute: a file's lexically
    /// normalized path and its canonical path, as the caller vetted them,
    /// `modules::traced_file_grants`), and nothing below or beside them.
    pub fn with_files(mut self, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        self.files.extend(paths);
        self
    }

    /// Names the project directory, so that a refused read of one of its
    /// files can say how project files become readable.
    pub fn with_project(mut self, project_dir: &Path, traced_files: bool) -> Self {
        self.project = std::fs::canonicalize(project_dir)
            .ok()
            .map(|dir| (dir, traced_files));
        self
    }

    /// Why a read of `path` that [`Self::resolve_read`] refused failed, when
    /// the path is a project file: project files are readable only when the
    /// build's traces list them and `--allow-traced-files` is on.
    pub fn refusal_hint(&self, path: &str) -> Option<&'static str> {
        let (project, traced) = self.project.as_ref()?;
        let lexical = lexical_absolute(path)?;
        // Inside a read root, a refusal means a link out of the roots: not
        // what the hint is about.
        if !lexical.starts_with(project) || self.read_roots.iter().any(|r| lexical.starts_with(r)) {
            return None;
        }
        Some(if *traced {
            "project files are readable only when the build's file traces list them \
             (--allow-traced-files); env files, dotfiles, key files and code are never granted"
        } else {
            "project files are not readable; --allow-traced-files grants the files the \
             build's file traces list"
        })
    }

    pub fn read_roots(&self) -> &[PathBuf] {
        &self.read_roots
    }

    /// Resolves `path` for reading. Returns the canonical path only if both
    /// the requested path (lexically) and its symlink-resolved target lie
    /// inside an approved root.
    pub fn resolve_read(&self, path: &str) -> Result<PathBuf, FsDenied> {
        let lexical = lexical_absolute(path).ok_or(FsDenied::OutsideRoots)?;
        if !self.inside(&lexical) {
            return Err(FsDenied::OutsideRoots);
        }
        let canonical = std::fs::canonicalize(&lexical).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => FsDenied::NotFound,
            _ => FsDenied::OutsideRoots,
        })?;
        if !self.inside(&canonical) {
            return Err(FsDenied::OutsideRoots);
        }
        Ok(canonical)
    }

    /// Whether `path`, normalized without touching the filesystem, lies
    /// inside a root. With [`Self::resolve_read`] refusing it, the path is
    /// a link inside the roots whose target lies outside them (the module
    /// resolver names that case). Grants nothing.
    pub fn lexically_inside(&self, path: &str) -> bool {
        lexical_absolute(path).is_some_and(|lexical| self.inside(&lexical))
    }

    fn inside(&self, path: &Path) -> bool {
        self.read_roots.iter().any(|root| path.starts_with(root)) || self.files.contains(path)
    }
}

/// `..` and `.` resolved without touching the filesystem. `None` for relative
/// paths, NUL bytes and `..` above the filesystem root.
fn lexical_absolute(path: &str) -> Option<PathBuf> {
    if path.contains('\0') || !path.starts_with('/') {
        return None;
    }
    let mut out = PathBuf::from("/");
    for component in Path::new(path).components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(part) => out.push(part),
            Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_tree() -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "nextrs-sandbox-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(base.join("project/.next/server")).unwrap();
        std::fs::write(base.join("project/.next/server/a.json"), "{}").unwrap();
        std::fs::write(base.join("project/.env"), "SECRET=1").unwrap();
        std::fs::write(base.join("outside.txt"), "x").unwrap();
        base
    }

    #[test]
    fn single_file_grants_are_exact() {
        let base = temp_tree();
        std::fs::create_dir_all(base.join("project/assets")).unwrap();
        std::fs::write(base.join("project/assets/font.ttf"), "F").unwrap();
        std::fs::write(base.join("project/assets/other.ttf"), "O").unwrap();
        let policy = FsPolicy::new([base.join("project/.next")])
            .with_files([
                base.join("project/assets/font.ttf"),
                std::fs::canonicalize(base.join("project/assets/font.ttf")).unwrap(),
            ])
            .with_project(&base.join("project"), true);
        let path = |p: &str| base.join(p).to_str().unwrap().to_owned();
        assert!(
            policy
                .resolve_read(&path("project/assets/font.ttf"))
                .is_ok()
        );
        assert!(
            policy
                .resolve_read(&path("project/assets/../assets/font.ttf"))
                .is_ok()
        );
        // A refusal inside a read root (a link out of it) gets no hint.
        assert_eq!(policy.refusal_hint(&path("project/.next/x")), None);
        for denied in [
            "project/assets/other.ttf",
            "project/assets",
            "project/assets/font.ttf/x",
            "project/.env",
        ] {
            assert_eq!(
                policy.resolve_read(&path(denied)),
                Err(FsDenied::OutsideRoots),
                "{denied}"
            );
            assert!(policy.refusal_hint(&path(denied)).is_some(), "{denied}");
        }
        assert_eq!(policy.refusal_hint("/etc/passwd"), None);
        // Without project information there is no hint.
        let plain = FsPolicy::new([base.join("project/.next")]);
        assert_eq!(plain.refusal_hint(&path("project/.env")), None);
    }

    #[test]
    fn allows_files_inside_roots() {
        let base = temp_tree();
        let policy = FsPolicy::new([base.join("project/.next")]);
        let file = base.join("project/.next/server/a.json");
        assert!(policy.resolve_read(file.to_str().unwrap()).is_ok());
    }

    #[test]
    fn rejects_traversal_siblings_and_relative_paths() {
        let base = temp_tree();
        let policy = FsPolicy::new([base.join("project/.next")]);
        let root = base.join("project/.next");
        let root = root.to_str().unwrap();
        for path in [
            format!("{root}/../.env"),
            format!("{root}/server/../../.env"),
            format!("{root}/../../outside.txt"),
            format!("{root}/server/a.json\0"),
            "project/.next/server/a.json".to_owned(),
            "/etc/passwd".to_owned(),
        ] {
            assert_eq!(
                policy.resolve_read(&path),
                Err(FsDenied::OutsideRoots),
                "{path}"
            );
        }
        // A root's name as a prefix of a sibling directory is not inside it.
        std::fs::create_dir_all(base.join("project/.next-evil")).unwrap();
        std::fs::write(base.join("project/.next-evil/x"), "x").unwrap();
        let sibling = base.join("project/.next-evil/x");
        assert_eq!(
            policy.resolve_read(sibling.to_str().unwrap()),
            Err(FsDenied::OutsideRoots)
        );
    }

    #[test]
    fn missing_files_inside_roots_are_not_found_but_outside_are_denied() {
        let base = temp_tree();
        let policy = FsPolicy::new([base.join("project/.next")]);
        let inside = base.join("project/.next/missing.json");
        let outside = base.join("missing.json");
        assert_eq!(
            policy.resolve_read(inside.to_str().unwrap()),
            Err(FsDenied::NotFound)
        );
        assert_eq!(
            policy.resolve_read(outside.to_str().unwrap()),
            Err(FsDenied::OutsideRoots)
        );
    }

    /// A pnpm workspace: `apps/web/node_modules/next` links into the
    /// workspace root's `node_modules/.pnpm`, as `pnpm install` and
    /// `output: 'standalone'` lay it out (Phase 3B, Velasia Airways).
    #[test]
    fn workspace_packages_are_readable_only_with_the_workspace_root() {
        use std::os::unix::fs::symlink;
        let base = temp_tree();
        let ws = base.join("ws");
        let store = ws.join("node_modules/.pnpm/next@1/node_modules/next");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("index.js"), "module.exports = 1").unwrap();
        std::fs::create_dir_all(ws.join("apps/web/.next/server")).unwrap();
        std::fs::create_dir_all(ws.join("apps/web/node_modules")).unwrap();
        symlink(
            "../../../node_modules/.pnpm/next@1/node_modules/next",
            ws.join("apps/web/node_modules/next"),
        )
        .unwrap();
        std::fs::write(ws.join(".env"), "SECRET=1").unwrap();
        std::fs::write(ws.join("apps/web/.env.local"), "SECRET=2").unwrap();
        std::fs::write(ws.join("package.json"), "{}").unwrap();
        symlink(ws.join(".env"), ws.join("node_modules/escape")).unwrap();

        let linked = ws.join("apps/web/node_modules/next/index.js");
        let linked = linked.to_str().unwrap();
        let mut config = crate::ExecutorConfig::new(ws.join("apps/web"), ws.join("apps/web/.next"));
        assert_eq!(
            config.fs_policy().resolve_read(linked),
            Err(FsDenied::OutsideRoots),
            "without a workspace root the linked package is outside the sandbox"
        );

        config.workspace_dir = Some(ws.clone());
        let policy = config.fs_policy();
        assert!(policy.resolve_read(linked).is_ok());
        for denied in [
            ws.join(".env"),
            ws.join("package.json"),
            ws.join("apps/web/.env.local"),
            ws.join("node_modules/escape"),
            ws.join("node_modules/../.env"),
        ] {
            assert_eq!(
                policy.resolve_read(denied.to_str().unwrap()),
                Err(FsDenied::OutsideRoots),
                "{}",
                denied.display()
            );
        }
    }

    #[test]
    fn rejects_symlinks_escaping_roots() {
        let base = temp_tree();
        let policy = FsPolicy::new([base.join("project/.next")]);
        let link = base.join("project/.next/server/escape");
        std::os::unix::fs::symlink(base.join("project/.env"), &link).unwrap();
        assert_eq!(
            policy.resolve_read(link.to_str().unwrap()),
            Err(FsDenied::OutsideRoots)
        );
    }
}
