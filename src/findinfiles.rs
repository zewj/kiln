//! Find in Files: search every project file under the workspace root for a literal.

use crate::project::Roots;
use regex::Regex;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Most hits one search lists; past it the picker says "1000+ matches".
pub const MAX_HITS: usize = 1000;
/// Bigger files are skipped.
const MAX_FILE: u64 = 5 << 20;
/// Chars of a line shown in the list.
const MAX_TEXT: usize = 200;

/// One matching line: where the first match on it is, and the line's text to show.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    /// '/'-separated, relative to the searched root.
    pub path: String,
    /// 0-based line, counted the way the buffer counts them.
    pub line: usize,
    /// Char column and char length of the match within the line.
    pub col: usize,
    pub len: usize,
    /// The line trimmed and cut short, for the list.
    pub text: String,
}

impl Hit {
    /// "path:LINE: text", the line 1-based.
    pub fn label(&self) -> String {
        format!("{}:{}: {}", self.path, self.line + 1, self.text)
    }
}

/// True if a NUL byte is in the first 8 KB.
pub fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(8192)].contains(&0)
}

/// Up to `limit` hits in `text`, the first match per line.
pub fn search_text(path: &str, text: &str, re: &Regex, limit: usize) -> Vec<Hit> {
    // The line breaks ropey counts, CRLF being one.
    let text = text.replace("\r\n", "\n");
    let breaks = [
        '\n', '\r', '\u{0B}', '\u{0C}', '\u{85}', '\u{2028}', '\u{2029}',
    ];
    text.split(breaks)
        .enumerate()
        .filter_map(|(line, s)| {
            let m = re.find(s)?;
            Some(Hit {
                path: path.to_string(),
                line,
                col: s[..m.start()].chars().count(),
                len: m.as_str().chars().count(),
                text: s.trim().chars().take(MAX_TEXT).collect(),
            })
        })
        .take(limit)
        .collect()
}

/// Search generations: each new query takes the next one, and a search whose generation is no
/// longer current stops (between files) and its result is dropped.
#[derive(Clone, Default)]
pub struct Generation(Arc<AtomicU64>);

impl Generation {
    /// Start a new generation, superseding every earlier one.
    pub fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn is_current(&self, n: u64) -> bool {
        self.0.load(Ordering::SeqCst) == n
    }
}

/// Hits for `re` in the project files under `roots` (paths as `Roots` labels) and whether
/// there were more than `MAX_HITS`; `None` once generation `n` is superseded.
pub fn search(
    roots: &Roots,
    re: &Regex,
    generation: &Generation,
    n: u64,
) -> Option<(Vec<Hit>, bool)> {
    search_limited(roots, re, generation, n, MAX_HITS)
}

/// `search`, listing at most `max` hits.
pub fn search_limited(
    roots: &Roots,
    re: &Regex,
    generation: &Generation,
    n: u64,
    max: usize,
) -> Option<(Vec<Hit>, bool)> {
    let mut hits = vec![];
    // Listing a big tree takes a while; skip it once superseded.
    if !generation.is_current(n) {
        return None;
    }
    for rel in roots.list(50_000, true) {
        if !generation.is_current(n) {
            return None;
        }
        let path = roots.resolve(&rel);
        if fs::metadata(&path).map_or(true, |m| m.len() > MAX_FILE) {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else { continue };
        if is_binary(&bytes) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        hits.extend(search_text(&rel, &text, re, max + 1 - hits.len()));
        if hits.len() > max {
            hits.truncate(max);
            return Some((hits, true));
        }
    }
    Some((hits, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{Query, compile};
    use std::fs;

    fn re(text: &str) -> Regex {
        compile(&Query {
            text: text.into(),
            regex: false,
            case_sensitive: false,
            whole_word: false,
        })
        .unwrap()
    }

    #[test]
    fn finds_first_match_per_line_case_insensitively() {
        let hits = search_text("a.rs", "foo FOO\nbar\n  let Foo = 1;\n", &re("foo"), 10);
        let got: Vec<_> = hits.iter().map(|h| (h.line, h.col, h.len)).collect();
        assert_eq!(got, [(0, 0, 3), (2, 6, 3)]);
        assert_eq!(hits[1].text, "let Foo = 1;");
    }

    #[test]
    fn literal_query_is_not_a_regex() {
        assert!(search_text("a", "a.b\naxb", &re("a.b"), 10).len() == 1);
    }

    #[test]
    fn columns_count_chars_not_bytes() {
        let hits = search_text("a", "\u{e9}\u{e9}x", &re("x"), 10);
        assert_eq!((hits[0].col, hits[0].len), (2, 1));
    }

    #[test]
    fn lines_split_like_the_buffer() {
        // CRLF is one break; a lone CR is one too (ropey counts it).
        let hits = search_text("a", "a\r\nb\rx", &re("x"), 10);
        assert_eq!(hits[0].line, 2);
    }

    #[test]
    fn stops_at_limit() {
        assert_eq!(search_text("a", "x\nx\nx\n", &re("x"), 2).len(), 2);
    }

    #[test]
    fn long_lines_are_cut_for_display() {
        let line = format!("x{}", "\u{e9}".repeat(500));
        let hits = search_text("a", &line, &re("x"), 10);
        assert_eq!(hits[0].text.chars().count(), 200);
    }

    #[test]
    fn label_is_path_line_text() {
        let hits = search_text("src/a.rs", "\n  fn main() {}", &re("main"), 10);
        assert_eq!(hits[0].label(), "src/a.rs:2: fn main() {}");
    }

    #[test]
    fn binary_means_nul_in_first_8k() {
        assert!(!is_binary(b"plain text"));
        assert!(is_binary(b"ab\0cd"));
        let mut late = vec![b'a'; 9000];
        late[8500] = 0;
        assert!(!is_binary(&late));
    }

    #[test]
    fn newer_generation_supersedes_older() {
        let g = Generation::default();
        let a = g.next();
        assert!(g.is_current(a));
        let b = g.clone().next();
        assert!(!g.is_current(a));
        assert!(g.is_current(b));
    }

    #[test]
    fn search_skips_binary_and_ignored_files_and_stops_when_superseded() {
        let root = std::env::temp_dir().join(format!("kiln-fif-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (f, body) in [
            ("src/a.rs", &b"needle\n"[..]),
            ("bin.dat", b"needle\0"),
            ("target/x.rs", b"needle"),
            ("b.txt", b"\xffneedle"),
        ] {
            let p = root.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        }
        let g = Generation::default();
        let n = g.next();
        let ex = crate::project::Excludes::from_settings(&Default::default());
        let roots = Roots::single(root.clone(), ex);
        let got = search(&roots, &re("NEEDLE"), &g, n);
        g.next();
        let stale = search(&roots, &re("needle"), &g, n);
        fs::remove_dir_all(&root).unwrap();
        let (hits, capped) = got.unwrap();
        let paths: Vec<_> = hits.iter().map(|h| (h.path.as_str(), h.col)).collect();
        assert_eq!(paths, [("b.txt", 1), ("src/a.rs", 0)]);
        assert!(!capped);
        assert!(stale.is_none());
    }
}
