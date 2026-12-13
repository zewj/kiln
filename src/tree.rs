#![allow(dead_code)] // shortcut: wired into the workspace in the next step

use crate::files::skip;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Sidebar file tree: lazily lists `root`, expanding only directories the user opened.
pub struct FileTree {
    root: PathBuf,
    expanded: HashSet<PathBuf>,
    rows: Vec<Row>,
    selected: Option<usize>,
}

/// One visible line of the tree.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
}

impl FileTree {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let mut t = Self {
            root: root.into(),
            expanded: HashSet::new(),
            rows: Vec::new(),
            selected: None,
        };
        t.rebuild();
        t
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// Expands/collapses a dir row; for a file row returns its path to open.
    pub fn toggle(&mut self, i: usize) -> Option<PathBuf> {
        let row = self.rows.get(i)?;
        if !row.is_dir {
            return Some(row.path.clone());
        }
        let path = row.path.clone();
        if !self.expanded.remove(&path) {
            self.expanded.insert(path);
        }
        self.rebuild();
        None
    }

    /// Re-reads every expanded dir from disk.
    pub fn refresh(&mut self) {
        self.rebuild();
    }

    pub fn select(&mut self, i: usize) {
        if i < self.rows.len() {
            self.selected = Some(i);
        }
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn select_next(&mut self) {
        let next = self.selected.map_or(0, |i| i + 1);
        self.select(next.min(self.rows.len().saturating_sub(1)));
    }

    pub fn select_prev(&mut self) {
        self.select(self.selected.map_or(0, |i| i.saturating_sub(1)));
    }

    /// Expands the ancestors of `path` (under root) and selects it.
    pub fn reveal(&mut self, path: &Path) {
        let Ok(rel) = path.strip_prefix(&self.root) else {
            return;
        };
        let mut dir = self.root.clone();
        let parts: Vec<_> = rel.iter().collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            dir.push(part);
            self.expanded.insert(dir.clone());
        }
        self.rebuild();
        if let Some(i) = self.rows.iter().position(|r| r.path == path) {
            self.selected = Some(i);
        }
    }

    /// Regenerates visible rows from disk, keeping the selection on the same path.
    fn rebuild(&mut self) {
        let sel = self
            .selected
            .and_then(|i| self.rows.get(i))
            .map(|r| r.path.clone());
        self.rows.clear();
        let root = self.root.clone();
        self.push_children(&root, 0);
        self.selected = sel.and_then(|p| self.rows.iter().position(|r| r.path == p));
    }

    fn push_children(&mut self, dir: &Path, depth: usize) {
        let mut kids: Vec<(bool, String, PathBuf)> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let is_dir = e.file_type().ok()?.is_dir();
                (!skip(&name, is_dir)).then(|| (is_dir, name, e.path()))
            })
            .collect();
        kids.sort_by_cached_key(|(is_dir, name, _)| (!is_dir, name.to_lowercase(), name.clone()));
        for (is_dir, name, path) in kids {
            let expanded = is_dir && self.expanded.contains(&path);
            self.rows.push(Row {
                path: path.clone(),
                name,
                depth,
                is_dir,
                expanded,
            });
            if expanded {
                self.push_children(&path, depth + 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Temp dir removed on drop, so a failed assert does not leak it.
    struct Tmp(PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn tmp(test: &str, files: &[&str]) -> Tmp {
        let root = std::env::temp_dir().join(format!("kiln-tree-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for f in files {
            let p = root.join(f);
            if f.ends_with('/') {
                fs::create_dir_all(&p).unwrap();
            } else {
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, "").unwrap();
            }
        }
        Tmp(root)
    }

    fn names(t: &FileTree) -> Vec<String> {
        t.rows()
            .iter()
            .map(|r| format!("{}{}", "  ".repeat(r.depth), r.name))
            .collect()
    }

    fn index(t: &FileTree, name: &str) -> usize {
        t.rows().iter().position(|r| r.name == name).unwrap()
    }

    #[test]
    fn dirs_first_then_files_case_insensitive() {
        let d = tmp("order", &["Zed/", "alpha/", "B.txt", "a.txt", "c.rs"]);
        let t = FileTree::new(&d.0);
        assert_eq!(names(&t), ["alpha", "Zed", "a.txt", "B.txt", "c.rs"]);
        assert!(t.rows()[0].is_dir && !t.rows()[2].is_dir);
        assert_eq!(t.rows()[2].path, d.0.join("a.txt"));
    }

    #[test]
    fn lists_only_root_children_until_expanded() {
        let d = tmp("lazy", &["src/main.rs", "src/a/b.rs", "x.txt"]);
        let mut t = FileTree::new(&d.0);
        assert_eq!(names(&t), ["src", "x.txt"]);
        assert!(t.rows().iter().all(|r| r.depth == 0));
        // written after `new`: shows up only because expansion reads the dir now
        fs::write(d.0.join("src/late.rs"), "").unwrap();
        assert_eq!(t.toggle(0), None);
        assert!(t.rows()[0].expanded);
        assert_eq!(names(&t), ["src", "  a", "  late.rs", "  main.rs", "x.txt"]);
        assert!(!t.rows()[1].expanded);
    }

    #[test]
    fn toggle_file_returns_its_path() {
        let d = tmp("open", &["x.txt"]);
        let mut t = FileTree::new(&d.0);
        assert_eq!(t.toggle(0), Some(d.0.join("x.txt")));
        assert_eq!(t.toggle(9), None);
    }

    #[test]
    fn collapse_then_reexpand_restores_nested_state() {
        let d = tmp("nested", &["src/a/b.rs", "src/main.rs", "z.txt"]);
        let mut t = FileTree::new(&d.0);
        t.toggle(0);
        t.toggle(1);
        assert_eq!(names(&t), ["src", "  a", "    b.rs", "  main.rs", "z.txt"]);
        t.toggle(0);
        assert_eq!(names(&t), ["src", "z.txt"]);
        t.toggle(0);
        assert_eq!(names(&t), ["src", "  a", "    b.rs", "  main.rs", "z.txt"]);
    }

    #[test]
    fn skips_dot_entries_and_build_dirs_but_not_files_named_target() {
        let d = tmp(
            "skip",
            &[
                ".git/config",
                ".hidden",
                "target/x",
                "node_modules/y.js",
                "src/target",
                "main.rs",
            ],
        );
        let mut t = FileTree::new(&d.0);
        assert_eq!(names(&t), ["src", "main.rs"]);
        t.toggle(0);
        assert_eq!(names(&t), ["src", "  target", "main.rs"]);
    }

    #[test]
    fn refresh_picks_up_changes_and_keeps_selection() {
        let d = tmp("refresh", &["src/b.rs", "src/old.rs", "z.txt"]);
        let mut t = FileTree::new(&d.0);
        t.toggle(0);
        t.select(index(&t, "b.rs"));
        fs::write(d.0.join("src/a.rs"), "").unwrap();
        fs::remove_file(d.0.join("src/old.rs")).unwrap();
        t.refresh();
        assert_eq!(names(&t), ["src", "  a.rs", "  b.rs", "z.txt"]);
        assert_eq!(t.selected(), Some(2));
        // selected path deleted: selection dropped
        fs::remove_file(d.0.join("src/b.rs")).unwrap();
        t.refresh();
        assert_eq!(t.selected(), None);
    }

    #[test]
    fn refresh_survives_deleted_expanded_dir() {
        let d = tmp("gone", &["src/a/b.rs", "z.txt"]);
        let mut t = FileTree::new(&d.0);
        t.toggle(0);
        t.toggle(1);
        fs::remove_dir_all(d.0.join("src")).unwrap();
        t.refresh();
        assert_eq!(names(&t), ["z.txt"]);
    }

    #[test]
    fn missing_root_is_empty() {
        let mut t = FileTree::new(std::env::temp_dir().join("kiln-tree-does-not-exist-xyz"));
        assert!(t.rows().is_empty());
        t.select_next();
        assert_eq!(t.selected(), None);
        assert_eq!(t.toggle(0), None);
    }

    #[test]
    fn selection_moves_clamped_and_follows_path() {
        let d = tmp("select", &["src/main.rs", "a.txt", "b.txt"]);
        let mut t = FileTree::new(&d.0);
        t.select_prev();
        assert_eq!(t.selected(), Some(0));
        t.select_next();
        t.select_next();
        t.select_next();
        assert_eq!(t.selected(), Some(2));
        t.select(99);
        assert_eq!(t.selected(), Some(2));
        // expanding above the selection keeps it on the same row
        t.toggle(0);
        assert_eq!(t.rows()[t.selected().unwrap()].name, "b.txt");
        // collapsing a dir that hides the selection drops it
        t.select(1);
        t.toggle(0);
        assert_eq!(t.selected(), None);
    }

    #[test]
    fn reveal_expands_ancestors_and_selects() {
        let d = tmp("reveal", &["src/a/b.rs", "src/main.rs", "z.txt"]);
        let mut t = FileTree::new(&d.0);
        t.reveal(&d.0.join("src/a/b.rs"));
        assert_eq!(names(&t), ["src", "  a", "    b.rs", "  main.rs", "z.txt"]);
        assert_eq!(t.selected(), Some(2));
        t.reveal(Path::new("/elsewhere/x.rs"));
        assert_eq!(t.selected(), Some(2));
    }
}
