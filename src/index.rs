//! Project symbol index: every project file's Goto Symbol entries, for Goto Symbol in Project
//! and Goto Definition.

use crate::findinfiles::{Generation, is_binary};
use crate::project::Roots;
use crate::symbols;
use std::{fs, path::Path};

/// Files bigger than this are not indexed.
pub const MAX_FILE: u64 = 2 << 20;
/// Most symbols the whole index holds.
pub const MAX_SYMBOLS: usize = 200_000;
/// Most files the walk looks at.
const MAX_FILES: usize = 50_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// '/'-separated, relative to the indexed folder.
    pub path: String,
    /// 0-based line.
    pub line: usize,
    /// As Goto Symbol shows it, e.g. "fn open".
    pub name: String,
}

#[derive(Default)]
pub struct Index {
    pub entries: Vec<Entry>,
}

/// The symbols of `text`, the contents of the file at relative path `rel`.
pub fn file_entries(rel: &str, text: &str) -> Vec<Entry> {
    let ext = Path::new(rel).extension().unwrap_or_default();
    let lines = text.lines().map(str::to_string).enumerate();
    symbols::symbols(lines, &ext.to_string_lossy())
        .into_iter()
        .map(|s| Entry {
            path: rel.to_string(),
            line: s.line,
            name: s.name,
        })
        .collect()
}

impl Index {
    /// Index the project files under `roots` (paths as `Roots` labels); `None` once
    /// generation `n` is superseded.
    pub fn build(roots: &Roots, generation: &Generation, n: u64) -> Option<Index> {
        crate::timings::mark("symbol index: scan started");
        let mut entries = vec![];
        for rel in roots.list(MAX_FILES, false) {
            if !generation.is_current(n) {
                return None;
            }
            let ext = Path::new(&rel).extension().unwrap_or_default();
            if !symbols::supported(&ext.to_string_lossy()) {
                continue;
            }
            let path = roots.resolve(&rel);
            if fs::metadata(&path).map_or(true, |m| m.len() > MAX_FILE) {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else { continue };
            if is_binary(&bytes) {
                continue;
            }
            entries.extend(file_entries(&rel, &String::from_utf8_lossy(&bytes)));
            if entries.len() >= MAX_SYMBOLS {
                entries.truncate(MAX_SYMBOLS);
                break;
            }
        }
        crate::timings::mark(&format!("symbol index: {} entries", entries.len()));
        Some(Index { entries })
    }

    /// Replace the entries of file `rel` with those of its new `text`.
    pub fn replace_file(&mut self, rel: &str, text: &str) {
        self.replace_entries(rel, file_entries(rel, text));
    }

    /// Replace the entries of file `rel` with `entries` (from `file_entries`).
    pub fn replace_entries(&mut self, rel: &str, entries: Vec<Entry>) {
        self.entries.retain(|e| e.path != rel);
        self.entries.extend(entries);
    }

    /// Entries that define exactly `word`.
    pub fn exact(&self, word: &str) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|e| symbols::ident(&e.name) == Some(word))
            .collect()
    }
}

/// The identifier around char column `col` of `line`: the one the caret is in or just after.
pub fn word_at(line: &str, col: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let is_word = |i: usize| {
        chars
            .get(i)
            .is_some_and(|c| c.is_alphanumeric() || *c == '_')
    };
    let at = if is_word(col) {
        col
    } else if col > 0 && is_word(col - 1) {
        col - 1
    } else {
        return None;
    };
    let start = (0..at)
        .rev()
        .take_while(|&i| is_word(i))
        .last()
        .unwrap_or(at);
    let end = (at..chars.len()).take_while(|&i| is_word(i)).last()? + 1;
    Some(chars[start..end].iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, line: usize, name: &str) -> Entry {
        Entry {
            path: path.into(),
            line,
            name: name.into(),
        }
    }

    #[test]
    fn file_entries_use_the_extension() {
        let text = "use x;\r\npub fn open() {}\r\nstruct Tabs;\r\n";
        assert_eq!(
            file_entries("src/a.rs", text),
            [
                entry("src/a.rs", 1, "fn open"),
                entry("src/a.rs", 2, "struct Tabs")
            ]
        );
        assert!(file_entries("notes.txt", "fn open() {}").is_empty());
    }

    #[test]
    fn replace_file_swaps_only_that_file() {
        let mut ix = Index::default();
        ix.replace_file("a.rs", "fn one() {}");
        ix.replace_file("b.rs", "fn two() {}");
        ix.replace_file("a.rs", "\nfn three() {}");
        let mut got: Vec<_> = ix
            .entries
            .iter()
            .map(|e| (&*e.path, e.line, &*e.name))
            .collect();
        got.sort();
        assert_eq!(got, [("a.rs", 1, "fn three"), ("b.rs", 0, "fn two")]);
    }

    #[test]
    fn exact_matches_identifiers_not_names() {
        let mut ix = Index::default();
        ix.replace_file(
            "a.rs",
            "struct Tabs;\nimpl Tabs {}\nfn tabs() {}\nfn open() {}",
        );
        ix.replace_file("b.py", "def open():");
        let got: Vec<_> = ix.exact("open").iter().map(|e| e.path.as_str()).collect();
        assert_eq!(got, ["a.rs", "b.py"]);
        assert_eq!(ix.exact("Tabs"), [&entry("a.rs", 0, "struct Tabs")]);
        assert!(ix.exact("impl").is_empty());
    }

    #[test]
    fn build_walks_skips_and_caps() {
        let root = std::env::temp_dir().join(format!("kiln-index-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut big = b"fn big() {}\n".to_vec();
        big.resize(MAX_FILE as usize + 1, b' ');
        let files = [
            ("src/a.rs", b"fn a() {}".to_vec()),
            ("src/bin.rs", b"fn bin() {}\0".to_vec()),
            ("target/t.rs", b"fn t() {}".to_vec()),
            ("big.rs", big),
            ("b.py", b"def b():".to_vec()),
        ];
        for (f, bytes) in files {
            let p = root.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, bytes).unwrap();
        }
        let g = Generation::default();
        let n = g.next();
        let ex = crate::project::Excludes::from_settings(&Default::default());
        let roots = Roots::single(root.clone(), ex);
        let ix = Index::build(&roots, &g, n).unwrap();
        let superseded = Index::build(&roots, &g, n - 1).is_none();
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            ix.entries,
            [entry("b.py", 0, "def b"), entry("src/a.rs", 0, "fn a")]
        );
        assert!(superseded);
    }

    #[test]
    fn word_at_caret_inside_or_after() {
        assert_eq!(
            word_at("let x = open_file(a);", 10).as_deref(),
            Some("open_file")
        );
        assert_eq!(
            word_at("let x = open_file(a);", 8).as_deref(),
            Some("open_file")
        );
        assert_eq!(
            word_at("let x = open_file(a);", 17).as_deref(),
            Some("open_file")
        );
        assert_eq!(word_at("open", 4).as_deref(), Some("open"));
        assert_eq!(word_at("a  b", 2), None);
        assert_eq!(word_at("", 0), None);
        assert_eq!(word_at("ÿé_x y", 2).as_deref(), Some("ÿé_x"));
    }

    /// `cargo test --release -- --ignored perf --nocapture`
    #[test]
    #[ignore]
    fn perf_fuzzy_over_100k_symbols() {
        let words = [
            "open", "close", "handle", "request", "buffer", "parse", "render",
        ];
        let kinds = ["fn", "struct", "enum", "const"];
        let items: Vec<String> = (0..100_000)
            .map(|i| {
                let (a, b) = (words[i % 7], words[(i / 7) % 7]);
                format!("{} {a}_{b}_{i}", kinds[i % 4])
            })
            .collect();
        for q in ["o", "e", "hrq", "open_buf"] {
            crate::fuzzy::filter(q, &items);
            let t = std::time::Instant::now();
            let n = crate::fuzzy::filter(q, &items).len();
            println!("perf {q:>8}: {n:>6} matches in {:?}", t.elapsed());
        }
    }
}
