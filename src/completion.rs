#![allow(dead_code)] // shortcut: the popup is wired into the editor in a later step

use std::cmp::Reverse;
use std::collections::HashMap;

use ropey::Rope;

use crate::fuzzy;

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

// Allocation-free case-insensitive subsequence check, to skip fuzzy::score's DP on misses.
fn is_subsequence(query: &str, word: &str) -> bool {
    let mut w = word.chars();
    query
        .chars()
        .all(|q| w.any(|c| c.to_lowercase().eq(q.to_lowercase())))
}

fn starts_with_ignore_case(word: &str, prefix: &str) -> bool {
    let mut w = word.chars();
    prefix.chars().all(|p| {
        w.next()
            .is_some_and(|c| c.to_lowercase().eq(p.to_lowercase()))
    })
}

/// Distinct words (runs of alphanumerics or `_`, at least 2 chars) with their counts.
#[derive(Default)]
pub struct WordIndex {
    counts: HashMap<String, u32>,
}

impl WordIndex {
    // Rebuilt whole per buffer: ~4.5 MB indexes in well under 100 ms, so no incremental update.
    pub fn from_str(text: &str) -> Self {
        let mut counts: HashMap<String, u32> = HashMap::new();
        for w in text.split(|c: char| !is_word(c)) {
            if w.chars().nth(1).is_none() {
                continue;
            }
            match counts.get_mut(w) {
                Some(n) => *n += 1,
                None => {
                    counts.insert(w.to_owned(), 1);
                }
            }
        }
        Self { counts }
    }

    pub fn from_rope(rope: &Rope) -> Self {
        Self::from_str(&rope.to_string())
    }

    pub fn len(&self) -> usize {
        self.counts.len()
    }

    pub fn count(&self, word: &str) -> u32 {
        self.counts.get(word).copied().unwrap_or(0)
    }
}

/// Completions for `prefix` from one buffer.
pub fn suggest(index: &WordIndex, prefix: &str, limit: usize) -> Vec<String> {
    suggest_all(&[index], prefix, limit)
}

/// Completions for `prefix` from several buffers, counts summed across them.
pub fn suggest_all(indexes: &[&WordIndex], prefix: &str, limit: usize) -> Vec<String> {
    if prefix.is_empty() || limit == 0 {
        return vec![];
    }
    let mut counts: HashMap<&str, u32> = HashMap::new();
    for index in indexes {
        for (w, &n) in &index.counts {
            *counts.entry(w.as_str()).or_default() += n;
        }
    }
    counts.remove(prefix);
    // Sort key: tier (0 exact-case prefix, 1 any-case prefix, 2 fuzzy), fuzzy score, count, length, word.
    fn key(tier: u8, score: i64, w: &str, n: u32) -> (u8, Reverse<i64>, Reverse<u32>, usize, &str) {
        (tier, Reverse(score), Reverse(n), w.chars().count(), w)
    }
    let mut hits: Vec<_> = counts
        .iter()
        .filter_map(|(&w, &n)| {
            let tier = if w.starts_with(prefix) {
                0
            } else if starts_with_ignore_case(w, prefix) {
                1
            } else {
                return None;
            };
            Some(key(tier, 0, w, n))
        })
        .collect();
    // fuzzy::score allocates a DP table per word, so only run it when prefix hits leave room.
    if hits.len() < limit {
        hits.extend(counts.iter().filter_map(|(&w, &n)| {
            if starts_with_ignore_case(w, prefix) || !is_subsequence(prefix, w) {
                return None;
            }
            fuzzy::score(prefix, w).map(|(s, _)| key(2, s, w, n))
        }));
    }
    hits.sort_unstable();
    hits.into_iter()
        .take(limit)
        .map(|k| k.4.to_owned())
        .collect()
}

/// The word fragment ending at char column `col`: (start char column, fragment).
pub fn prefix_at(line: &str, col: usize) -> (usize, &str) {
    let end = line.char_indices().nth(col).map_or(line.len(), |(b, _)| b);
    let head = &line[..end];
    let start = head
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_word(c))
        .last()
        .map_or(end, |(b, _)| b);
    (head[..start].chars().count(), &head[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx(text: &str) -> WordIndex {
        WordIndex::from_str(text)
    }

    #[test]
    fn splits_on_non_word_chars_and_drops_single_chars() {
        let i = idx("foo_bar(x, baz2) foo_bar; a b");
        assert_eq!(i.count("foo_bar"), 2);
        assert_eq!(i.count("baz2"), 1);
        assert_eq!(i.count("x"), 0);
        assert_eq!(i.len(), 2);
    }

    #[test]
    fn unicode_words() {
        let i = idx("café naïve—Straße 日本語 é");
        assert_eq!(i.count("café"), 1);
        assert_eq!(i.count("naïve"), 1);
        assert_eq!(i.count("Straße"), 1);
        assert_eq!(i.count("日本語"), 1);
        assert_eq!(i.count("é"), 0);
    }

    #[test]
    fn rope_matches_str() {
        let text = "alpha beta alpha\ngamma_1 beta\n".repeat(500);
        let r = WordIndex::from_rope(&Rope::from_str(&text));
        assert_eq!(r.count("alpha"), 1000);
        assert_eq!(r.count("gamma_1"), 500);
        assert_eq!(r.len(), 3);
    }

    #[test]
    fn ranks_case_sensitive_then_insensitive_then_fuzzy() {
        // "fxoo" is fuzzy only; "Foo*" case-insensitive; "foo*" case-sensitive.
        let i = idx("fxoo fxoo fxoo FooBig FooBig format foobar foo_x foo_x");
        assert_eq!(
            suggest(&i, "foo", 10),
            ["foo_x", "foobar", "FooBig", "fxoo"]
        );
    }

    #[test]
    fn ties_by_frequency_then_shorter_then_alphabetical() {
        let i = idx("abz abz aby abcd abc");
        assert_eq!(suggest(&i, "ab", 10), ["abz", "abc", "aby", "abcd"]);
    }

    #[test]
    fn excludes_the_prefix_itself() {
        let i = idx("foo foo foobar Foo");
        assert_eq!(suggest(&i, "foo", 10), ["foobar", "Foo"]);
    }

    #[test]
    fn empty_prefix_gives_nothing() {
        assert!(suggest(&idx("foo bar"), "", 10).is_empty());
    }

    #[test]
    fn caps_at_limit() {
        let i = idx("aa1 aa2 aa3 aa4 aa5");
        assert_eq!(suggest(&i, "aa", 2), ["aa1", "aa2"]);
        assert!(suggest(&i, "aa", 0).is_empty());
    }

    #[test]
    fn merges_counts_across_buffers() {
        let (a, b) = (idx("abx aby aby"), idx("abx abx abz"));
        assert_eq!(suggest_all(&[&a, &b], "ab", 10), ["abx", "aby", "abz"]);
    }

    #[test]
    fn prefix_at_line_start_mid_word_and_after_punctuation() {
        assert_eq!(prefix_at("foo", 0), (0, ""));
        assert_eq!(prefix_at("  foobar", 5), (2, "foo"));
        assert_eq!(prefix_at("x.len", 5), (2, "len"));
        assert_eq!(prefix_at("foo(", 4), (4, ""));
        assert_eq!(prefix_at("foo", 99), (0, "foo"));
    }

    #[test]
    fn prefix_at_counts_chars_not_bytes() {
        assert_eq!(prefix_at("é.café x", 6), (2, "café"));
    }

    #[test]
    #[ignore]
    fn perf_index_110k_lines() {
        let mut text = String::new();
        let mut n = 0u64;
        while text.lines().count() < 110_000 || text.len() < 4_500_000 {
            for _ in 0..1000 {
                n = n
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let id = (n >> 33) % 40_000;
                text.push_str(&format!(
                    "    let value_{id} = compute_thing(item_{}, &mut état_{});\n",
                    id / 3,
                    id % 97
                ));
            }
        }
        let rope = Rope::from_str(&text);
        let mut best = f64::MAX;
        let mut words = 0;
        for _ in 0..5 {
            let t = std::time::Instant::now();
            words = WordIndex::from_rope(&rope).len();
            best = best.min(t.elapsed().as_secs_f64() * 1000.0);
        }
        let idx = WordIndex::from_rope(&rope);
        let time = |p| {
            let t = std::time::Instant::now();
            let n = suggest(&idx, p, 20).len();
            (n, t.elapsed().as_secs_f64() * 1000.0)
        };
        let (prefix, fuzzy) = (time("value_1"), time("vlu"));
        eprintln!(
            "lines={} bytes={} distinct={words} build_best={best:.1}ms suggest_prefix={prefix:?} suggest_fuzzy={fuzzy:?}",
            rope.len_lines(),
            text.len()
        );
        assert!(words > 10_000);
    }
}
