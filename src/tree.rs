#![allow(dead_code)] // shortcut: wired into the workspace in the next step

use crate::project::{Excludes, Root, Roots};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Sidebar file tree: lazily lists its roots, expanding only directories the user opened. One
/// root lists its entries at the top; several are each a top-level row with their name.
pub struct FileTree {
    roots: Vec<Root>,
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
    /// One of several roots: no Rename or Delete.
    pub is_root: bool,
}

impl FileTree {
    /// One root with the default settings' excludes.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let ex = Excludes::from_settings(&crate::settings::Settings::default());
        Self::with_roots(Roots::single(root.into(), ex))
    }

    /// Lists `roots`, several of them open.
    pub fn with_roots(roots: Roots) -> Self {
        let mut t = Self {
            roots: vec![],
            expanded: HashSet::new(),
            rows: Vec::new(),
            selected: None,
        };
        t.set_roots(roots);
        t
    }

    /// Lists `roots` instead (new names or excludes), keeping open folders and the selection.
    /// With several roots, a root not shown before starts open.
    pub fn set_roots(&mut self, roots: Roots) {
        if roots.0.len() > 1 {
            // A lone root had no row of its own: it shows open once it gets one.
            let lone = self.roots.len() <= 1;
            for r in &roots.0 {
                if lone || !self.roots.iter().any(|o| o.path == r.path) {
                    self.expanded.insert(r.path.clone());
                }
            }
        }
        self.roots = roots.0;
        self.rebuild();
    }

    /// Every root folder.
    pub fn roots(&self) -> impl Iterator<Item = &Path> {
        self.roots.iter().map(|r| r.path.as_path())
    }

    /// The first root.
    pub fn root(&self) -> &Path {
        self.roots.first().map_or(Path::new(""), |r| &r.path)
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
        let sel = self
            .selected
            .and_then(|i| self.rows.get(i))
            .map(|r| r.path.clone());
        if !self.expanded.remove(&path) {
            self.expanded.insert(path);
        }
        self.rebuild();
        // Collapsing hid the selection: move it up to the nearest row still shown.
        if let (None, Some(p)) = (self.selected, sel) {
            self.selected = p
                .ancestors()
                .find_map(|a| self.rows.iter().position(|r| r.path == a));
        }
        None
    }

    /// Closes every folder; the selection moves up to its top-level row.
    pub fn collapse_all(&mut self) {
        let sel = self
            .selected
            .and_then(|i| self.rows.get(i))
            .map(|r| r.path.clone());
        self.expanded.clear();
        self.rebuild();
        self.selected = sel.and_then(|p| {
            p.ancestors()
                .find_map(|a| self.rows.iter().position(|r| r.path == a))
        });
    }

    /// Lists `root` instead, all folders closed and nothing selected.
    pub fn set_root(&mut self, root: impl Into<PathBuf>) {
        *self = Self::new(root);
    }

    /// Re-reads every expanded dir from disk.
    pub fn refresh(&mut self) {
        self.rebuild();
    }

    /// `from` was renamed to `to` on disk: re-reads, keeping its expanded folders open and the
    /// selection on the same entry.
    pub fn renamed(&mut self, from: &Path, to: &Path) {
        let moved = |p: &PathBuf| crate::files::retarget(p, from, to).unwrap_or_else(|| p.clone());
        self.expanded = self.expanded.iter().map(moved).collect();
        let sel = self
            .selected
            .and_then(|i| self.rows.get(i))
            .map(|r| moved(&r.path));
        self.rebuild();
        self.selected = sel.and_then(|p| self.index_of(&p));
    }

    pub fn select(&mut self, i: usize) {
        if i < self.rows.len() {
            self.selected = Some(i);
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    /// Current row index of `path` (exact match), so a stale index is never trusted.
    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.rows.iter().position(|r| r.path == path)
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

    /// Selects the row of `path`. A row already listed is selected without reading the disk.
    /// `expand`: open collapsed ancestors, re-reading the disk once if a row is missing (new
    /// file); if part of the way is not listed (skipped or hidden dir), selects the deepest
    /// row on the way. Without `expand`, a path not visible now just clears the selection.
    /// A path outside root clears the selection and leaves the rows as they were.
    pub fn reveal(&mut self, path: &Path, expand: bool) {
        self.selected = self.index_of(path);
        if self.selected.is_some() {
            return; // same form as the row's path: no canonicalize, no read_dir
        }
        let Some((root, parts)) = self
            .roots
            .iter()
            .find_map(|r| Some((r.path.clone(), rel_parts(&r.path, path)?)))
        else {
            return;
        };
        let mut fresh = false; // rows re-read from disk during this call
        if self.roots.len() > 1 && !self.expanded.contains(&root) {
            if !expand || parts.is_empty() {
                self.selected = parts.is_empty().then(|| self.index_of(&root)).flatten();
                return;
            }
            self.expanded.insert(root.clone());
            self.rebuild();
            fresh = true;
        }
        let mut dir = root;
        let mut k = 0;
        while k < parts.len() {
            let found = self
                .rows
                .iter()
                .find(|r| r.path.parent() == Some(dir.as_path()) && same_name(&r.name, &parts[k]))
                .map(|r| (r.path.clone(), r.is_dir && !r.expanded));
            let Some((row, collapsed)) = found else {
                if !expand {
                    return;
                }
                if fresh {
                    break;
                }
                self.rebuild(); // the file may be newer than the rows
                fresh = true;
                continue;
            };
            dir = row;
            k += 1;
            if k < parts.len() && collapsed {
                if !expand {
                    return;
                }
                self.expanded.insert(dir.clone());
                self.rebuild();
                fresh = true;
            }
        }
        self.selected = self.index_of(&dir);
    }

    /// Regenerates visible rows from disk, keeping the selection on the same path.
    fn rebuild(&mut self) {
        let sel = self
            .selected
            .and_then(|i| self.rows.get(i))
            .map(|r| r.path.clone());
        self.rows.clear();
        let many = self.roots.len() > 1;
        for r in self.roots.clone() {
            let mut seen = vec![fs::canonicalize(&r.path).unwrap_or_else(|_| r.path.clone())];
            if !many {
                self.push_children(&r.path, 0, &mut seen, &r.excludes);
                continue;
            }
            let expanded = self.expanded.contains(&r.path);
            self.rows.push(Row {
                path: r.path.clone(),
                name: r.name.clone(),
                depth: 0,
                is_dir: true,
                expanded,
                is_root: true,
            });
            if expanded {
                self.push_children(&r.path, 1, &mut seen, &r.excludes);
            }
        }
        self.selected = sel.and_then(|p| self.rows.iter().position(|r| r.path == p));
    }

    /// `seen`: canonical paths of `dir` and its ancestors, so a link back up is not expanded.
    fn push_children(&mut self, dir: &Path, depth: usize, seen: &mut Vec<PathBuf>, ex: &Excludes) {
        let mut kids: Vec<(bool, String, PathBuf)> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let ft = e.file_type().ok()?;
                // file_type does not follow symlinks / junctions; metadata does
                let is_dir = if ft.is_symlink() {
                    fs::metadata(e.path()).is_ok_and(|m| m.is_dir())
                } else {
                    ft.is_dir()
                };
                (!ex.skip(&name, is_dir, false)).then(|| (is_dir, name, e.path()))
            })
            .collect();
        kids.sort_by_cached_key(|(is_dir, name, _)| (!is_dir, name.to_lowercase(), name.clone()));
        for (is_dir, name, path) in kids {
            let fresh = if is_dir && self.expanded.contains(&path) {
                let c = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                (!seen.contains(&c)).then_some(c)
            } else {
                None
            };
            let expanded = fresh.is_some();
            self.rows.push(Row {
                path: path.clone(),
                name,
                depth,
                is_dir,
                expanded,
                is_root: false,
            });
            if let Some(c) = fresh {
                seen.push(c);
                self.push_children(&path, depth + 1, seen, ex);
                seen.pop();
            }
        }
    }
}

/// Names of `path` below `root`, or None if it is not under it. Both are canonicalized
/// (raw if that fails) and compared without the Windows `\\?\` prefix and case.
fn rel_parts(root: &Path, path: &Path) -> Option<Vec<String>> {
    let (root, path) = (norm(root), norm(path));
    let mut rest = path.components();
    for r in root.components() {
        if !same_name(
            &rest.next()?.as_os_str().to_string_lossy(),
            &r.as_os_str().to_string_lossy(),
        ) {
            return None;
        }
    }
    Some(
        rest.map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect(),
    )
}

fn norm(p: &Path) -> PathBuf {
    let p = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(s) if !s.starts_with(r"UNC\") => PathBuf::from(s),
        _ => p,
    }
}

fn same_name(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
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
    fn collapse_all_keeps_selection_on_top_level_ancestor() {
        let d = tmp("collapse_all", &["src/a/b.rs", "src/main.rs", "z.txt"]);
        let mut t = FileTree::new(&d.0);
        t.reveal(&d.0.join("src/a/b.rs"), true);
        assert_eq!(names(&t), ["src", "  a", "    b.rs", "  main.rs", "z.txt"]);
        t.collapse_all();
        assert_eq!(names(&t), ["src", "z.txt"]);
        assert_eq!(t.selected(), Some(0));
        // Nothing stays remembered as open underneath.
        t.toggle(0);
        assert_eq!(names(&t), ["src", "  a", "  main.rs", "z.txt"]);
    }

    #[test]
    fn set_root_lists_the_new_folder() {
        let d = tmp("reroot", &["one/x.txt", "two/y.txt"]);
        let mut t = FileTree::new(d.0.join("one"));
        t.select(0);
        t.set_root(d.0.join("two"));
        assert_eq!(names(&t), ["y.txt"]);
        assert_eq!(t.selected(), None);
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
    fn skips_excluded_dirs_but_not_files_named_target() {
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
        assert_eq!(names(&t), ["src", ".hidden", "main.rs"]);
        t.toggle(0);
        assert_eq!(names(&t), ["src", "  target", ".hidden", "main.rs"]);
    }

    fn root(path: PathBuf, name: &str, files: &[&str]) -> Root {
        let excludes = Excludes {
            files: files.iter().map(|f| f.to_string()).collect(),
            ..Excludes::default()
        };
        Root {
            path,
            name: name.into(),
            excludes,
        }
    }

    #[test]
    fn several_roots_are_named_top_rows_with_their_own_excludes() {
        let d = tmp("multi", &["one/a.rs", "one/x.tmp", "two/b.rs", "two/x.tmp"]);
        let roots = Roots(vec![
            root(d.0.join("one"), "First", &["*.tmp"]),
            root(d.0.join("two"), "Second", &[]),
        ]);
        let mut t = FileTree::with_roots(roots);
        assert_eq!(
            names(&t),
            ["First", "  a.rs", "Second", "  b.rs", "  x.tmp"]
        );
        assert!(t.rows()[0].is_root && !t.rows()[1].is_root);
        t.toggle(0);
        assert_eq!(names(&t), ["First", "Second", "  b.rs", "  x.tmp"]);
        // Revealing a file under a closed root opens it.
        t.reveal(&d.0.join("one/a.rs"), true);
        assert_eq!(t.selected(), Some(1));
        t.reveal(&d.0.join("two/x.tmp"), false);
        assert_eq!(t.selected(), Some(4));
        // New excludes keep what is open.
        let roots = Roots(vec![
            root(d.0.join("one"), "First", &[]),
            root(d.0.join("two"), "Second", &["*.tmp"]),
        ]);
        t.set_roots(roots);
        assert_eq!(
            names(&t),
            ["First", "  a.rs", "  x.tmp", "Second", "  b.rs"]
        );
        // Adding a second folder to a lone one shows both open.
        let mut t = FileTree::with_roots(Roots(vec![root(d.0.join("one"), "First", &[])]));
        t.set_roots(Roots(vec![
            root(d.0.join("one"), "First", &[]),
            root(d.0.join("two"), "Second", &[]),
        ]));
        assert!(t.rows()[0].expanded, "{:?}", names(&t));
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
    fn renamed_keeps_expansion_and_selection() {
        let d = tmp("renamed", &["src/a/b.rs", "z.txt"]);
        let mut t = FileTree::new(&d.0);
        t.toggle(0);
        t.toggle(1);
        t.select(index(&t, "b.rs"));
        fs::rename(d.0.join("src"), d.0.join("lib")).unwrap();
        t.renamed(&d.0.join("src"), &d.0.join("lib"));
        assert_eq!(names(&t), ["lib", "  a", "    b.rs", "z.txt"]);
        assert_eq!(t.selected(), Some(2));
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
        // collapsing a dir that hides the selection moves it to that dir
        t.select(1);
        t.toggle(0);
        assert_eq!(t.selected(), Some(0));
    }

    #[test]
    fn collapse_selects_nearest_visible_ancestor() {
        let d = tmp("collapse", &["src/a/b.rs", "z.txt"]);
        let mut t = FileTree::new(&d.0);
        t.reveal(&d.0.join("src/a/b.rs"), true);
        assert_eq!(t.selected(), Some(2));
        t.toggle(1); // collapse a
        assert_eq!(t.rows()[t.selected().unwrap()].name, "a");
        t.toggle(1); // expand a again: selection stays on a
        assert_eq!(t.rows()[t.selected().unwrap()].name, "a");
        t.select(2);
        t.toggle(0); // collapse src while b.rs is selected
        assert_eq!(t.selected(), Some(0));
    }

    /// Directory link at `link` pointing to `target`; false if the OS refuses.
    fn link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(target, link).is_ok()
                || std::process::Command::new("cmd")
                    .arg("/C")
                    .arg("mklink")
                    .arg("/J")
                    .arg(link)
                    .arg(target)
                    .output()
                    .is_ok_and(|o| o.status.success())
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
    }

    #[test]
    fn linked_dirs_are_dirs_and_cycles_do_not_expand() {
        let d = tmp("link", &["real/inner.txt"]);
        if !link_dir(&d.0.join("real"), &d.0.join("link"))
            || !link_dir(&d.0, &d.0.join("real").join("loop"))
        {
            eprintln!("skipped: cannot create directory links here");
            return;
        }
        let mut t = FileTree::new(&d.0);
        assert_eq!(names(&t), ["link", "real"]);
        assert!(t.rows()[0].is_dir, "link shows as a file");
        t.toggle(0);
        assert_eq!(names(&t), ["link", "  loop", "  inner.txt", "real"]);
        let lp = index(&t, "loop");
        assert!(t.rows()[lp].is_dir);
        t.toggle(lp); // loop points back at the root: must not expand
        assert_eq!(names(&t), ["link", "  loop", "  inner.txt", "real"]);
        assert!(!t.rows()[lp].expanded);
    }

    #[test]
    fn reveal_tolerates_root_and_path_in_other_forms() {
        let d = tmp("forms", &["src/a/b.rs", "z.txt"]);
        // canonical root (\\?\ prefix on Windows), raw path
        let mut t = FileTree::new(fs::canonicalize(&d.0).unwrap());
        t.reveal(&d.0.join("src/a/b.rs"), true);
        assert_eq!(
            t.rows().get(t.selected().unwrap_or(99)).map(|r| &*r.name),
            Some("b.rs")
        );
        // raw root, path through `..` and (on Windows) in another case
        let mut t = FileTree::new(&d.0);
        let p = d.0.join("src/a/../a/b.rs");
        #[cfg(windows)]
        let p = PathBuf::from(p.to_string_lossy().to_uppercase());
        t.reveal(&p, true);
        assert_eq!(
            t.rows().get(t.selected().unwrap_or(99)).map(|r| &*r.name),
            Some("b.rs")
        );
        assert_eq!(t.rows()[t.selected().unwrap()].path, d.0.join("src/a/b.rs"));
    }

    #[test]
    fn reveal_finds_files_created_since_last_rebuild() {
        let d = tmp("late", &["src/a.rs", "z.txt"]);
        let mut t = FileTree::new(&d.0);
        fs::write(d.0.join("new.txt"), "").unwrap();
        t.reveal(&d.0.join("new.txt"), true);
        assert_eq!(
            t.rows().get(t.selected().unwrap_or(99)).map(|r| &*r.name),
            Some("new.txt")
        );
        t.toggle(0);
        fs::write(d.0.join("src/b.rs"), "").unwrap();
        t.reveal(&d.0.join("src/b.rs"), true);
        assert_eq!(
            t.rows().get(t.selected().unwrap_or(99)).map(|r| &*r.name),
            Some("b.rs")
        );
    }

    #[test]
    fn reveal_with_relative_root() {
        // cargo runs tests from the package root
        let mut t = FileTree::new("src");
        t.reveal(
            &std::env::current_dir().unwrap().join("src").join("tree.rs"),
            true,
        );
        assert_eq!(
            t.rows()
                .get(t.selected().unwrap_or(usize::MAX))
                .map(|r| &*r.name),
            Some("tree.rs")
        );
    }

    #[test]
    fn reveal_under_skipped_dir_selects_visible_ancestor() {
        let d = tmp(
            "hidden",
            &["src/.hg/x.rs", "target/debug/y.rs", ".git/config", "z.txt"],
        );
        let mut t = FileTree::new(&d.0);
        t.select(index(&t, "z.txt"));
        t.reveal(&d.0.join("src/.hg/x.rs"), true);
        assert_eq!(t.rows()[t.selected().unwrap()].name, "src");
        assert!(t.rows()[0].expanded);
        t.reveal(&d.0.join("target/debug/y.rs"), true);
        assert_eq!(t.selected(), None);
        t.reveal(&d.0.join(".git/config"), true);
        assert_eq!(t.selected(), None);
        assert!(!t.expanded.iter().any(|p| p.ends_with("target")
            || p.ends_with("debug")
            || p.ends_with(".git")
            || p.ends_with(".hg")));
    }

    #[test]
    fn reveal_expands_ancestors_and_selects() {
        let d = tmp("reveal", &["src/a/b.rs", "src/main.rs", "z.txt"]);
        let mut t = FileTree::new(&d.0);
        t.reveal(&d.0.join("src/a/b.rs"), true);
        assert_eq!(names(&t), ["src", "  a", "    b.rs", "  main.rs", "z.txt"]);
        assert_eq!(t.selected(), Some(2));
        // outside root: rows untouched, but the old highlight must not stay
        t.reveal(Path::new("/elsewhere/x.rs"), true);
        assert_eq!(names(&t), ["src", "  a", "    b.rs", "  main.rs", "z.txt"]);
        assert_eq!(t.selected(), None);
    }

    #[test]
    fn reveal_of_visible_row_does_not_rebuild() {
        let d = tmp("cheap", &["src/a/b.rs", "z.txt"]);
        let mut t = FileTree::new(&d.0);
        t.reveal(&d.0.join("src/a/b.rs"), true);
        fs::remove_file(d.0.join("z.txt")).unwrap();
        fs::remove_file(d.0.join("src/a/b.rs")).unwrap();
        // both rows still listed: neither reveal re-read the disk
        t.reveal(&d.0.join("z.txt"), false);
        assert_eq!(t.rows()[t.selected().unwrap()].name, "z.txt");
        t.reveal(&d.0.join("src/a/b.rs"), true);
        assert_eq!(t.rows()[t.selected().unwrap()].name, "b.rs");
        assert_eq!(names(&t), ["src", "  a", "    b.rs", "z.txt"]);
        t.refresh();
        assert_eq!(names(&t), ["src", "  a"]);
        assert_eq!(t.selected(), None);
    }

    #[test]
    fn reveal_without_expand_respects_collapsed_folders() {
        let d = tmp("noexpand", &["src/a/b.rs", "z.txt"]);
        let mut t = FileTree::new(&d.0);
        t.reveal(&d.0.join("src/a/b.rs"), true);
        t.toggle(0); // user collapses src
        t.select(index(&t, "z.txt"));
        t.reveal(&d.0.join("src/a/b.rs"), false);
        assert_eq!(names(&t), ["src", "z.txt"]);
        assert_eq!(t.selected(), None);
        // expanded parent but row not listed yet: still no disk access
        t.toggle(0);
        fs::write(d.0.join("src/new.rs"), "").unwrap();
        t.select(0);
        t.reveal(&d.0.join("src/new.rs"), false);
        assert_eq!(names(&t), ["src", "  a", "    b.rs", "z.txt"]);
        assert_eq!(t.selected(), None);
        // expand=true re-expands and finds it
        t.toggle(0);
        t.reveal(&d.0.join("src/a/b.rs"), true);
        assert_eq!(t.rows()[t.selected().unwrap()].name, "b.rs");
    }

    #[test]
    fn index_of_follows_rows() {
        let d = tmp("indexof", &["src/main.rs", "z.txt"]);
        let mut t = FileTree::new(&d.0);
        let z = d.0.join("z.txt");
        assert_eq!(t.index_of(&z), Some(1));
        t.toggle(0);
        assert_eq!(t.index_of(&z), Some(2));
        assert_eq!(t.index_of(&d.0.join("src/main.rs")), Some(1));
        assert_eq!(t.index_of(&d.0.join("nope")), None);
    }

    #[test]
    fn clear_selection_drops_highlight() {
        let d = tmp("clear", &["z.txt"]);
        let mut t = FileTree::new(&d.0);
        t.select(0);
        t.clear_selection();
        assert_eq!(t.selected(), None);
        assert_eq!(names(&t), ["z.txt"]);
    }
}
