use std::cmp::Reverse;
use std::collections::HashMap;

use ropey::Rope;

use crate::buffer::WordSeps;
use crate::fuzzy;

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
    pub fn from_str(text: &str, seps: &WordSeps) -> Self {
        let mut counts: HashMap<String, u32> = HashMap::new();
        for w in text.split(|c: char| !seps.is_word(c)) {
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

    pub fn from_rope(rope: &Rope, seps: &WordSeps) -> Self {
        Self::from_str(&rope.to_string(), seps)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.counts.len()
    }

    #[cfg(test)]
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
            // Fuzzy hits must still start with the prefix's first letter, as in Sublime;
            // otherwise any long name scattered with those letters shows up.
            let first = prefix.chars().next().map(|c| c.to_lowercase().next());
            if starts_with_ignore_case(w, prefix)
                || w.chars().next().map(|c| c.to_lowercase().next()) != first
                || !is_subsequence(prefix, w)
            {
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
pub fn prefix_at<'a>(line: &'a str, col: usize, seps: &WordSeps) -> (usize, &'a str) {
    let end = line.char_indices().nth(col).map_or(line.len(), |(b, _)| b);
    let head = &line[..end];
    let start = head
        .char_indices()
        .rev()
        .take_while(|&(_, c)| seps.is_word(c))
        .last()
        .map_or(end, |(b, _)| b);
    (head[..start].chars().count(), &head[start..])
}

/// Most suggestions the popup lists.
pub const MAX_ITEMS: usize = 8;

/// The open completion popup: suggestions for the word fragment before the caret.
#[derive(Debug, Clone, PartialEq)]
pub struct CompletionState {
    pub items: Vec<String>,
    pub selected: usize,
    /// Char index where the fragment being completed starts.
    pub start: usize,
}

impl CompletionState {
    /// None when there is nothing to suggest.
    pub fn new(items: Vec<String>, start: usize) -> Option<Self> {
        (!items.is_empty()).then_some(Self {
            items,
            selected: 0,
            start,
        })
    }

    /// Move the selection `d` rows, wrapping at either end.
    pub fn move_by(&mut self, d: isize) {
        let n = self.items.len() as isize;
        self.selected = (self.selected as isize + d).rem_euclid(n) as usize;
    }

    /// The edit accepting the selection makes with the caret at `head`: (range, word).
    pub fn accept(&self, head: usize) -> (std::ops::Range<usize>, String) {
        (
            self.start.min(head)..head,
            self.items[self.selected].clone(),
        )
    }
}

/// Whether a fragment of `prefix_chars` before the caret opens the popup: two chars while
/// typing, one for Ctrl+Space, and only with a single caret.
pub fn should_open(prefix_chars: usize, manual: bool, single_caret: bool) -> bool {
    single_caret && prefix_chars >= if manual { 1 } else { 2 }
}

/// Whether typed `text` is word chars, which keep the popup going; anything else closes it.
pub fn is_word_text(text: &str, seps: &WordSeps) -> bool {
    !text.is_empty() && text.chars().all(|c| seps.is_word(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx(text: &str) -> WordIndex {
        WordIndex::from_str(text, &WordSeps::default())
    }

    fn prefix_at(line: &str, col: usize) -> (usize, &str) {
        super::prefix_at(line, col, &WordSeps::default())
    }

    fn is_word_text(text: &str) -> bool {
        super::is_word_text(text, &WordSeps::default())
    }

    #[test]
    fn word_separators_shape_the_completion_word() {
        let seps = WordSeps::new(".");
        assert_eq!(super::prefix_at("x.foo-ba", 8, &seps), (2, "foo-ba"));
        assert!(super::is_word_text("-", &seps));
        let i = WordIndex::from_str("foo-bar.baz", &seps);
        assert_eq!((i.count("foo-bar"), i.count("baz")), (1, 1));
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
        let r = WordIndex::from_rope(&Rope::from_str(&text), &WordSeps::default());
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
    fn fuzzy_suggestions_start_with_the_prefix_first_letter() {
        // "hello" is scattered through the long names, but they don't start with h.
        let i = idx("schedule_long_press_timer cached_view_follows help_lookup");
        assert_eq!(suggest(&i, "hello", 10), ["help_lookup"]);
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
    fn popup_opens_only_for_suggestions() {
        assert!(CompletionState::new(vec![], 3).is_none());
        let s = CompletionState::new(vec!["foo".into()], 3).unwrap();
        assert_eq!((s.selected, s.start), (0, 3));
    }

    #[test]
    fn popup_selection_wraps_both_ways() {
        let mut s = CompletionState::new(vec!["a1".into(), "a2".into(), "a3".into()], 0).unwrap();
        s.move_by(-1);
        assert_eq!(s.selected, 2);
        s.move_by(1);
        assert_eq!(s.selected, 0);
        s.move_by(1);
        assert_eq!(s.selected, 1);
    }

    #[test]
    fn accept_replaces_fragment_up_to_caret() {
        let mut s = CompletionState::new(vec!["foobar".into(), "food".into()], 4).unwrap();
        s.move_by(1);
        assert_eq!(s.accept(6), (4..6, "food".to_string()));
        // A caret that moved before the fragment start replaces nothing.
        assert_eq!(s.accept(2), (2..2, "food".to_string()));
    }

    #[test]
    fn open_rules() {
        assert!(should_open(2, false, true));
        assert!(!should_open(1, false, true), "typed fragment too short");
        assert!(should_open(1, true, true), "ctrl+space takes one char");
        assert!(!should_open(0, true, true));
        assert!(!should_open(3, true, false), "several cursors");
    }

    #[test]
    fn only_word_chars_keep_completing() {
        assert!(is_word_text("o"));
        assert!(is_word_text("é_2"));
        assert!(!is_word_text("."));
        assert!(!is_word_text("a b"));
        assert!(!is_word_text(""));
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
            words = WordIndex::from_rope(&rope, &WordSeps::default()).len();
            best = best.min(t.elapsed().as_secs_f64() * 1000.0);
        }
        let idx = WordIndex::from_rope(&rope, &WordSeps::default());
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
