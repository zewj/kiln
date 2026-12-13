//! GPUI-free find/replace model. All positions are char indices into the rope.

use regex::{Captures, Regex, RegexBuilder};
use ropey::Rope;
use std::ops::Range;

pub struct Query {
    pub text: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
}

/// Empty text is an error so the panel can show "no query" instead of matching nothing.
/// `^`/`$` match at line boundaries (Sublime behavior); `.` does not cross newlines.
pub fn compile(q: &Query) -> Result<Regex, String> {
    if q.text.is_empty() {
        return Err("empty query".into());
    }
    let mut pat = if q.regex {
        q.text.clone()
    } else {
        regex::escape(&q.text)
    };
    if q.whole_word {
        pat = format!(r"\b(?:{pat})\b");
    }
    RegexBuilder::new(&pat)
        .multi_line(true)
        .case_insensitive(!q.case_sensitive)
        .build()
        .map_err(|e| e.to_string())
}

/// Non-empty matches as (char range, captures), in order.
/// shortcut: materializes the rope into one String per call; upgrade to chunked
/// search (regex-automata over rope chunks) when large files make this slow.
fn matches<'t>(
    rope: &'t Rope,
    text: &'t str,
    re: &'t Regex,
) -> impl Iterator<Item = (Range<usize>, Captures<'t>)> + 't {
    re.captures_iter(text).filter_map(move |c| {
        let m = c.get(0)?;
        if m.is_empty() {
            return None;
        }
        Some((rope.byte_to_char(m.start())..rope.byte_to_char(m.end()), c))
    })
}

/// Non-overlapping, non-empty match char ranges, at most `limit`.
/// `find_iter` (no capture groups) with a running char count instead of per-match rope lookups.
pub fn find_all(rope: &Rope, re: &Regex, limit: usize) -> Vec<Range<usize>> {
    let text = rope.to_string();
    let (mut byte, mut ch) = (0, 0);
    re.find_iter(&text)
        .filter(|m| !m.is_empty())
        .take(limit)
        .map(|m| {
            ch += text[byte..m.start()].chars().count();
            let start = ch;
            ch += m.as_str().chars().count();
            byte = m.end();
            start..ch
        })
        .collect()
}

/// Index of the first match starting at/after `pos` (forward) or the last match
/// starting before `pos` (backward), wrapping around. `None` if there are no matches.
pub fn next_from(matches: &[Range<usize>], pos: usize, forward: bool) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    let i = matches.partition_point(|m| m.start < pos);
    Some(if forward {
        if i == matches.len() { 0 } else { i }
    } else if i == 0 {
        matches.len() - 1
    } else {
        i - 1
    })
}

fn expand(caps: &Captures, replacement: &str, regex: bool) -> String {
    if regex {
        let mut out = String::new();
        caps.expand(replacement, &mut out);
        out
    } else {
        replacement.to_string()
    }
}

/// Edits in original-text char coordinates, ascending; apply them back to front.
/// Regex mode expands `$1`/`${name}`; literal mode inserts `replacement` verbatim.
pub fn replace_all(
    rope: &Rope,
    re: &Regex,
    replacement: &str,
    regex: bool,
) -> Vec<(Range<usize>, String)> {
    let text = rope.to_string();
    matches(rope, &text, re)
        .map(|(r, c)| (r, expand(&c, replacement, regex)))
        .collect()
}

/// The edit for match number `index` (same numbering as `find_all`).
pub fn replace_one(
    rope: &Rope,
    re: &Regex,
    replacement: &str,
    regex: bool,
    index: usize,
) -> Option<(Range<usize>, String)> {
    let text = rope.to_string();
    matches(rope, &text, re)
        .nth(index)
        .map(|(r, c)| (r, expand(&c, replacement, regex)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(text: &str) -> Query {
        Query {
            text: text.into(),
            regex: false,
            case_sensitive: false,
            whole_word: false,
        }
    }

    fn rx(text: &str) -> Query {
        Query {
            regex: true,
            ..q(text)
        }
    }

    fn find(text: &str, query: &Query) -> Vec<Range<usize>> {
        find_all(&Rope::from_str(text), &compile(query).unwrap(), usize::MAX)
    }

    #[test]
    fn literal_escapes_metachars() {
        assert_eq!(find("a.b axb a.b", &q("a.b")), vec![0..3, 8..11]);
    }

    #[test]
    fn case_insensitive_by_default() {
        assert_eq!(find("Foo foo FOO", &q("foo")), vec![0..3, 4..7, 8..11]);
    }

    #[test]
    fn case_sensitive_when_asked() {
        let query = Query {
            case_sensitive: true,
            ..q("foo")
        };
        assert_eq!(find("Foo foo FOO", &query), vec![4..7]);
    }

    #[test]
    fn whole_word_only() {
        let query = Query {
            whole_word: true,
            ..q("cat")
        };
        assert_eq!(find("cat concat cats cat", &query), vec![0..3, 16..19]);
    }

    #[test]
    fn whole_word_wraps_alternation() {
        let query = Query {
            whole_word: true,
            ..rx("a|b")
        };
        assert_eq!(find("ab a b", &query), vec![3..4, 5..6]);
    }

    #[test]
    fn regex_replace_expands_captures() {
        let rope = Rope::from_str("x=1, y=22");
        let re = compile(&rx(r"(\w)=(?<n>\d+)")).unwrap();
        let edits = replace_all(&rope, &re, "${n}:$1", true);
        assert_eq!(
            edits,
            vec![(0..3, "1:x".to_string()), (5..9, "22:y".to_string())]
        );
    }

    #[test]
    fn literal_replacement_keeps_dollar() {
        let rope = Rope::from_str("ab ab");
        let re = compile(&q("ab")).unwrap();
        let edits = replace_all(&rope, &re, "$1${x}", false);
        assert_eq!(
            edits,
            vec![(0..2, "$1${x}".to_string()), (3..5, "$1${x}".to_string())]
        );
    }

    #[test]
    fn regex_matches_across_lines() {
        assert_eq!(find("foo\nbar", &rx(r"o\nb")), vec![2..5]);
    }

    #[test]
    fn caret_matches_each_line_start() {
        assert_eq!(find("ab\nab\n", &rx("^a")), vec![0..1, 3..4]);
    }

    #[test]
    fn non_ascii_gives_char_offsets() {
        // "\u{e9}" is 2 bytes, "\u{1f600}" is 4 bytes; offsets must count chars.
        let text = "\u{e9}\u{1f600} hit \u{e9}hit";
        assert_eq!(find(text, &q("hit")), vec![3..6, 8..11]);
        let re = compile(&q("hit")).unwrap();
        let edits = replace_all(&Rope::from_str(text), &re, "X", false);
        assert_eq!(edits[1].0, 8..11);
    }

    #[test]
    fn empty_matches_are_skipped() {
        assert_eq!(find("bab", &rx("a*")), vec![1..2]);
        assert_eq!(find("x\ny", &rx("^")), Vec::<Range<usize>>::new());
        let re = compile(&rx("a*")).unwrap();
        assert_eq!(replace_all(&Rope::from_str("bab"), &re, "-", true).len(), 1);
    }

    #[test]
    fn invalid_regex_is_err() {
        assert!(compile(&rx("(unclosed")).is_err());
    }

    #[test]
    fn empty_query_is_err() {
        assert!(compile(&q("")).is_err());
        assert!(compile(&rx("")).is_err());
    }

    #[test]
    fn next_from_forward_wraps() {
        let m = [2..4, 6..8, 10..12];
        assert_eq!(next_from(&m, 0, true), Some(0));
        assert_eq!(next_from(&m, 6, true), Some(1));
        assert_eq!(next_from(&m, 7, true), Some(2));
        assert_eq!(next_from(&m, 11, true), Some(0));
    }

    #[test]
    fn next_from_backward_wraps() {
        let m = [2..4, 6..8, 10..12];
        assert_eq!(next_from(&m, 6, false), Some(0));
        assert_eq!(next_from(&m, 7, false), Some(1));
        assert_eq!(next_from(&m, 2, false), Some(2));
        assert_eq!(next_from(&m, 0, false), Some(2));
        assert_eq!(next_from(&m, 99, false), Some(2));
    }

    #[test]
    fn next_from_empty_is_none() {
        assert_eq!(next_from(&[], 0, true), None);
        assert_eq!(next_from(&[], 0, false), None);
    }

    #[test]
    fn limit_caps_results() {
        let rope = Rope::from_str("a a a a a");
        let re = compile(&q("a")).unwrap();
        assert_eq!(find_all(&rope, &re, 2), vec![0..1, 2..3]);
    }

    #[test]
    fn replace_one_targets_index() {
        let rope = Rope::from_str("k1 k2 k3");
        let re = compile(&rx(r"k(\d)")).unwrap();
        assert_eq!(
            replace_one(&rope, &re, "v$1", true, 1),
            Some((3..5, "v2".to_string()))
        );
        assert_eq!(replace_one(&rope, &re, "v$1", true, 3), None);
    }
}
