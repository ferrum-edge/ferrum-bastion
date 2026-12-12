//! Repository bundles embedded at build time (see `build.rs`).

use crate::util::sha256_hex;

/// One embedded repository file.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddedFile {
    /// Path relative to the repository root, `/`-separated.
    pub path: &'static str,
    pub contents: &'static [u8],
    /// The source file had an executable bit.
    pub executable: bool,
}

include!(concat!(env!("OUT_DIR"), "/embedded.rs"));

/// All embedded files, sorted by path.
pub fn all() -> &'static [EmbeddedFile] {
    EMBEDDED_FILES
}

/// One embedded file by repository-relative path.
pub fn get(path: &str) -> Option<&'static EmbeddedFile> {
    EMBEDDED_FILES
        .binary_search_by(|f| f.path.cmp(path))
        .ok()
        .and_then(|i| EMBEDDED_FILES.get(i))
}

/// UTF-8 contents of one embedded file.
pub fn text(path: &str) -> Option<&'static str> {
    get(path).and_then(|f| std::str::from_utf8(f.contents).ok())
}

/// Embedded files below a directory prefix (`prefix` without trailing slash).
pub fn under(prefix: &str) -> impl Iterator<Item = &'static EmbeddedFile> {
    let p = format!("{}/", prefix.trim_end_matches('/'));
    EMBEDDED_FILES
        .iter()
        .filter(move |f| f.path.starts_with(&p))
}

/// Whether any file exists below a directory prefix.
pub fn has_dir(prefix: &str) -> bool {
    under(prefix).next().is_some()
}

/// Deterministic digest of a directory tree: sha256 over `"<path>\0<sha256(contents)>\n"`
/// lines sorted by path (paths relative to `prefix`). `None` when the tree is empty.
pub fn tree_sha256(prefix: &str) -> Option<String> {
    let p = format!("{}/", prefix.trim_end_matches('/'));
    let mut manifest = String::new();
    let mut any = false;
    for f in EMBEDDED_FILES.iter().filter(|f| f.path.starts_with(&p)) {
        any = true;
        let rel = &f.path[p.len()..];
        manifest.push_str(rel);
        manifest.push('\0');
        manifest.push_str(&sha256_hex(f.contents));
        manifest.push('\n');
    }
    any.then(|| sha256_hex(manifest.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_and_schema_are_embedded() {
        assert!(get("schemas/ferrum-stack.v1alpha1.schema.json").is_some());
        assert!(get("catalog/releases/2026.12.0.yaml").is_some());
        assert!(has_dir("profiles"));
    }

    #[test]
    fn files_are_sorted_for_binary_search() {
        let all = all();
        assert!(all.windows(2).all(|w| w[0].path < w[1].path));
    }

    #[test]
    fn tree_digest_is_stable() {
        let a = tree_sha256("catalog");
        assert!(a.is_some());
        assert_eq!(a, tree_sha256("catalog/"));
        assert_eq!(tree_sha256("does-not-exist"), None);
    }
}
