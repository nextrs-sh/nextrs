//! Maps URL paths onto files below a fixed root without escaping it.

use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;

/// Resolves the percent-encoded `url_path` (relative to the mount point)
/// to a regular file inside `root`, which must already be canonical.
///
/// Rejected: invalid UTF-8 after decoding, NUL, backslashes, `.`/`..`
/// segments (encoded or not), and anything whose canonical path (after
/// following symlinks) is outside `root`.
pub(crate) async fn resolve(root: &Path, url_path: &str) -> Option<PathBuf> {
    let decoded = percent_decode_str(url_path).decode_utf8().ok()?;
    if decoded.contains('\0') || decoded.contains('\\') {
        return None;
    }
    let mut path = root.to_path_buf();
    for segment in decoded.split('/') {
        match segment {
            "" => {}
            "." | ".." => return None,
            segment => path.push(segment),
        }
    }
    // Canonicalisation, the containment check and the file check in one
    // blocking task (not one hop to the blocking pool each).
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let canonical = std::fs::canonicalize(&path).ok()?;
        if !canonical.starts_with(&root) {
            return None;
        }
        std::fs::metadata(&canonical)
            .ok()?
            .is_file()
            .then_some(canonical)
    })
    .await
    .ok()?
}

/// The Content-Type `next start` sends for a file from `public/` or
/// `/_next/static`: the `send` package's lookup (mime 1.6 plus the types
/// Next.js adds; `crate::mime_types`, generated). As send's
/// `mime.lookup`, the key is what follows the last `.`, `/` or `\\`,
/// lowercased: a name without a dot is looked up whole.
pub(crate) fn content_type(path: &Path) -> &'static str {
    let text = path.to_string_lossy();
    let key = text
        .rsplit(['.', '/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    crate::mime_types::MIME_TYPES
        .binary_search_by(|(extension, _)| (*extension).cmp(key.as_str()))
        .map_or(crate::mime_types::DEFAULT_TYPE, |i| {
            crate::mime_types::MIME_TYPES[i].1
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("nextrs-static-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("static/chunks")).unwrap();
        std::fs::write(root.join("static/chunks/app.js"), "ok").unwrap();
        std::fs::write(root.join("secret.json"), "{}").unwrap();
        root.canonicalize().unwrap()
    }

    #[tokio::test]
    async fn serves_files_inside_root() {
        let root = temp_root("inside");
        let static_root = root.join("static");
        assert_eq!(
            resolve(&static_root, "chunks/app.js").await,
            Some(static_root.join("chunks/app.js"))
        );
        assert!(resolve(&static_root, "chunks//app.js").await.is_some());
        assert_eq!(
            resolve(&static_root, "chunks").await,
            None,
            "directories are not files"
        );
        assert_eq!(resolve(&static_root, "chunks/missing.js").await, None);
    }

    #[tokio::test]
    async fn rejects_traversal() {
        let root = temp_root("traversal");
        let static_root = root.join("static");
        for attempt in [
            "../secret.json",
            "chunks/../../secret.json",
            "%2e%2e/secret.json",
            "%2E%2E%2Fsecret.json",
            "chunks/%2e%2e/%2e%2e/secret.json",
            "..%5csecret.json",
            "chunks/app.js%00.png",
            "./chunks/app.js",
            "%ff",
        ] {
            assert_eq!(resolve(&static_root, attempt).await, None, "{attempt}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlinks_leaving_root() {
        let root = temp_root("symlink");
        let static_root = root.join("static");
        std::os::unix::fs::symlink(root.join("secret.json"), static_root.join("leak.json"))
            .unwrap();
        assert_eq!(resolve(&static_root, "leak.json").await, None);
    }

    #[test]
    fn content_types_match_next_start() {
        assert_eq!(
            content_type(Path::new("a/b.js")),
            "application/javascript; charset=UTF-8"
        );
        assert_eq!(content_type(Path::new("x.CSS")), "text/css; charset=UTF-8");
        assert_eq!(content_type(Path::new("font.woff2")), "font/woff2");
        assert_eq!(content_type(Path::new("noext")), "application/octet-stream");
        // Values send (Next.js 16.4.6) gives for these names.
        for (name, expected) in [
            ("doc.pdf", "application/pdf"),
            ("clip.MP4", "video/mp4"),
            ("site.webmanifest", "application/manifest+json"),
            ("data.csv", "text/csv; charset=UTF-8"),
            ("subs.vtt", "text/vtt; charset=UTF-8"),
            ("x.rsc", "application/octet-stream"),
            (".htaccess", "application/octet-stream"),
            ("dir/json", "application/json; charset=UTF-8"),
            ("feed.rss", "application/rss+xml"),
            ("a.zip", "application/zip"),
            ("img.apng", "image/apng"),
            ("model.glb", "model/gltf-binary"),
            ("page.htm", "text/html; charset=UTF-8"),
            ("photo.avif", "image/avif"),
            ("x.unknownext", "application/octet-stream"),
        ] {
            assert_eq!(content_type(Path::new(name)), expected, "{name}");
        }
    }

    #[test]
    fn the_mime_table_is_sorted_for_binary_search() {
        let table = crate::mime_types::MIME_TYPES;
        assert!(table.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(table.iter().all(|(e, _)| *e == e.to_ascii_lowercase()));
    }
}
