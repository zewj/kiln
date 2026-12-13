use std::path::Path;
use walkdir::WalkDir;

/// True for entries the editor hides: dot entries, and `target` / `node_modules` dirs.
pub fn skip(name: &str, is_dir: bool) -> bool {
    name.starts_with('.') || is_dir && (name == "target" || name == "node_modules")
}

/// Up to `limit` regular files under `root` as sorted '/'-separated relative paths,
/// skipping dot entries and `target` / `node_modules` directories.
pub fn list_files(root: &Path, limit: usize) -> Vec<String> {
    let mut out: Vec<String> = WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            e.depth() == 0 || !skip(&name, e.file_type().is_dir())
        })
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .take(limit)
        .filter_map(|e| {
            let rel = e.path().strip_prefix(root).ok()?;
            let parts: Vec<_> = rel.iter().map(|c| c.to_string_lossy()).collect();
            Some(parts.join("/"))
        })
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn tree(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("kiln-files-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for f in [
            "src/main.rs",
            "src/a/b.rs",
            ".git/config",
            "target/x",
            "node_modules/y.js",
            ".hidden",
        ] {
            let p = root.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "").unwrap();
        }
        root
    }

    #[test]
    fn lists_visible_files_sorted() {
        let root = tree("lists");
        let got = list_files(&root, 100);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(got, ["src/a/b.rs", "src/main.rs"]);
    }

    #[test]
    fn stops_at_limit() {
        let root = tree("limit");
        let got = list_files(&root, 1);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(got, ["src/a/b.rs"]);
    }
}
