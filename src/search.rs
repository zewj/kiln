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

/// First non-empty match starting at/after `from`, without copying the rope: searches whole
/// lines from `from`'s line start (so `^`/`\b` see their left context) where the rope's chunks
/// hold them, copying only lines split across chunks. Only matches starting before `before`
/// count, and the scan stops there (wrapping around to the caret). Exact only for queries that
/// can't match a newline, i.e. literal ones; a literal holding one searches the whole text.
pub fn find_forward(rope: &Rope, re: &Regex, from: usize, before: usize) -> Option<Range<usize>> {
    // In bytes from here on: chars are counted only for the match.
    let before = rope.char_to_byte(before.min(rope.len_chars()));
    let from = rope.char_to_byte(from.min(rope.len_chars()));
    if re.as_str().contains('\n') {
        // A match can span lines, so line-sized pieces would miss it.
        let text = rope.to_string();
        let mut b = from;
        while let Some(m) = re.find_at(&text, b) {
            if m.start() >= before {
                return None;
            }
            if !m.is_empty() {
                return Some(rope.byte_to_char(m.start())..rope.byte_to_char(m.end()));
            }
            b = m.end() + text[m.end()..].chars().next()?.len_utf8();
        }
        return None;
    }
    let start = rope.line_to_byte(rope.byte_to_line(from));
    let (mut chunks, byte, _, _) = rope.chunks_at_byte(start);
    // The first match in whole lines `seg` starting at byte `at`: Some(answer) ends the scan.
    let search = |seg: &str, at: usize| -> Option<Option<Range<usize>>> {
        if at >= before {
            return Some(None);
        }
        let mut b = from.saturating_sub(at).min(seg.len());
        while let Some(m) = re.find_at(seg, b) {
            if !m.is_empty() {
                let s = at + m.start();
                let c = |b| rope.byte_to_char(b);
                return Some((s < before).then(|| c(s)..c(at + m.end())));
            }
            match seg[m.end()..].chars().next() {
                Some(c) => b = m.end() + c.len_utf8(),
                None => break,
            }
        }
        None
    };
    // `carry`: the start of a line the next chunk ends, from byte `carry_at`; `at`: the byte
    // the unsearched text starts at.
    let (mut carry, mut carry_at, mut at) = (String::new(), start, start);
    let first = chunks.next().map(|c| &c[start - byte..]);
    for chunk in first.into_iter().chain(chunks) {
        let mut rest = chunk;
        if !carry.is_empty() {
            let Some(p) = rest.find('\n') else {
                carry.push_str(rest);
                at += rest.len();
                continue;
            };
            carry.push_str(&rest[..=p]);
            if let Some(found) = search(&carry, carry_at) {
                return found;
            }
            carry.clear();
            at += p + 1;
            rest = &rest[p + 1..];
        }
        if let Some(p) = rest.rfind('\n') {
            if let Some(found) = search(&rest[..=p], at) {
                return found;
            }
            at += p + 1;
            rest = &rest[p + 1..];
        }
        carry.push_str(rest);
        carry_at = at;
        at += rest.len();
    }
    search(&carry, carry_at).flatten()
}

/// Whether `r` is exactly a match (one that `find_forward` from its start would find).
pub fn is_match(rope: &Rope, re: &Regex, r: &Range<usize>) -> bool {
    !r.is_empty() && find_forward(rope, re, r.start, r.start + 1).as_ref() == Some(r)
}

/// The literal-query jump: the first match at/after the selection's start, or for find-next
/// (`next`) past the selection (a whole match when it is one, else one char), wrapping to the
/// top. Returns the match and whether it wrapped.
pub fn jump_forward(
    rope: &Rope,
    re: &Regex,
    sel: &Range<usize>,
    next: bool,
) -> Option<(Range<usize>, bool)> {
    let pos = if !next || sel.is_empty() {
        sel.start
    } else if is_match(rope, re, sel) {
        sel.end
    } else {
        sel.start + 1
    };
    find_forward(rope, re, pos, usize::MAX)
        .map(|r| (r, false))
        .or_else(|| find_forward(rope, re, 0, pos).map(|r| (r, true)))
}

/// Which match the find bar picks, relative to the primary selection.
#[derive(Clone, Copy, PartialEq)]
pub enum Step {
    /// First at/after its start (incremental search while typing).
    Here,
    Next,
    Prev,
}

/// A find bar match, whether the search wrapped around to it, and (index, total) when every
/// match was counted.
pub type Found = (Range<usize>, bool, Option<(usize, usize)>);

/// The match the find bar goes to from selection `sel` (see `Found`). Literal forward searches (`literal`, no
/// `scopes`) jump with a scan from the caret and count nothing; the rest take one full pass of
/// at most `limit` matches, kept to `scopes` when given.
pub fn locate(
    rope: &Rope,
    re: &Regex,
    sel: &Range<usize>,
    step: Step,
    literal: bool,
    scopes: Option<&[Range<usize>]>,
    limit: usize,
) -> Option<Found> {
    let (pos, forward) = match step {
        Step::Here => (sel.start, true),
        // Past the current match, so repeated Enter advances; a bare caret keeps its spot.
        Step::Next => (sel.start + usize::from(!sel.is_empty()), true),
        Step::Prev => (sel.start, false),
    };
    if forward && literal && scopes.is_none() {
        let (r, wrapped) = jump_forward(rope, re, sel, step == Step::Next)?;
        return Some((r, wrapped, None));
    }
    let mut matches = find_all(rope, re, limit);
    if let Some(scopes) = scopes {
        matches.retain(|m| in_scope(m, scopes));
    }
    let i = next_from(&matches, pos, forward)?;
    let r = matches[i].clone();
    let wrapped = (r.start < pos) == forward;
    Some((r, wrapped, Some((i, matches.len()))))
}

/// Whether `m` lies entirely inside one of `scopes` (the find-in-selection ranges).
pub fn in_scope(m: &Range<usize>, scopes: &[Range<usize>]) -> bool {
    scopes.iter().any(|s| s.start <= m.start && m.end <= s.end)
}

/// `ranges` after applying `edits` (original char coordinates, ascending, disjoint; the
/// replacement's char length is its new size). An endpoint inside an edit moves to its edge.
pub fn map_ranges(ranges: &[Range<usize>], edits: &[(Range<usize>, String)]) -> Vec<Range<usize>> {
    let map = |p: usize, is_end: bool| {
        let mut out = p as isize;
        for (r, t) in edits {
            let n = t.chars().count() as isize;
            if r.end <= p {
                out += n - r.len() as isize;
            } else {
                if r.start < p {
                    // Inside the edit: snap to its (already shifted) start or new end.
                    out += r.start as isize - p as isize + if is_end { n } else { 0 };
                }
                break;
            }
        }
        out as usize
    };
    ranges
        .iter()
        .map(|r| map(r.start, false)..map(r.end, true))
        .collect()
}

/// `replacement` in the case pattern of `matched`: ALL CAPS (two or more cased letters, all
/// upper), Capitalized (first cased letter upper; a lone capital counts), or lowercase.
/// Anything else (camelCase, no letters) leaves `replacement` as is.
pub fn preserve_case(matched: &str, replacement: &str) -> String {
    let mut cased = matched
        .chars()
        .filter(|c| c.is_uppercase() || c.is_lowercase());
    let Some(first) = cased.next() else {
        return replacement.to_string();
    };
    let (mut n, mut upper) = (1, usize::from(first.is_uppercase()));
    for c in cased {
        n += 1;
        upper += usize::from(c.is_uppercase());
    }
    if n >= 2 && upper == n {
        replacement.to_uppercase()
    } else if first.is_uppercase() {
        let mut cs = replacement.chars();
        cs.next()
            .map_or_else(String::new, |f| f.to_uppercase().chain(cs).collect())
    } else if upper == 0 {
        replacement.to_lowercase()
    } else {
        replacement.to_string()
    }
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

    /// `find_forward` agrees with the full scan (`find_all` + `next_from`) from every position,
    /// including across window edges (2-line windows here).
    #[test]
    fn find_forward_matches_full_scan() {
        let text = "self.x\nfoo self\n\nself_y self\nabc\nSELF";
        let rope = Rope::from_str(text);
        for query in [
            q("self"),
            Query {
                whole_word: true,
                ..q("self")
            },
            q("f s"),
        ] {
            let re = compile(&query).unwrap();
            let all = find_all(&rope, &re, usize::MAX);
            for from in 0..=rope.len_chars() {
                let want = all.iter().find(|m| m.start >= from).cloned();
                assert_eq!(
                    find_forward(&rope, &re, from, usize::MAX),
                    want,
                    "from {from}"
                );
                assert_eq!(
                    find_forward(&rope, &re, from, usize::MAX),
                    want,
                    "from {from}"
                );
            }
        }
    }

    /// Across chunk edges: many chunks, lines split between them, a line longer than a chunk.
    #[test]
    fn find_forward_matches_full_scan_across_chunks() {
        let mut text = String::new();
        for i in 0..3000 {
            text.push_str(match i % 7 {
                0 => "self.x \u{e9}\u{1f600} self\n",
                3 => "\n",
                5 => "no match here at all\n",
                _ => "a self_y ",
            });
        }
        text.push_str(&"long ".repeat(800));
        text.push_str("self");
        let rope = Rope::from_str(&text);
        assert!(rope.chunks().count() > 10);
        for query in [
            q("self"),
            Query {
                whole_word: true,
                ..q("self")
            },
            q("f s"),
        ] {
            let re = compile(&query).unwrap();
            let all = find_all(&rope, &re, usize::MAX);
            let len = rope.len_chars();
            for from in (0..=len).step_by(97).chain(len - 10..=len) {
                let want = all.iter().find(|m| m.start >= from).cloned();
                assert_eq!(
                    find_forward(&rope, &re, from, usize::MAX),
                    want,
                    "from {from}"
                );
                let before = from + 500;
                let want = want.filter(|m| m.start < before);
                assert_eq!(find_forward(&rope, &re, from, before), want, "from {from}");
            }
        }
    }

    #[test]
    fn find_forward_counts_chars_not_bytes() {
        let rope = Rope::from_str("é\nüé x\nx");
        let re = compile(&q("x")).unwrap();
        assert_eq!(find_forward(&rope, &re, 0, usize::MAX), Some(5..6));
        assert_eq!(find_forward(&rope, &re, 6, usize::MAX), Some(7..8));
        assert_eq!(find_forward(&rope, &re, 8, usize::MAX), None);
    }

    #[test]
    fn locate_jumps_for_literals_and_counts_otherwise() {
        let rope = Rope::from_str("ab ab ab");
        let lit = compile(&q("ab")).unwrap();
        let re = compile(&rx("a.")).unwrap();
        let (zz, zs) = (compile(&q("zz")).unwrap(), compile(&rx("z+")).unwrap());
        let loc = |re, sel: Range<usize>, step, literal, scopes: Option<&[Range<usize>]>| {
            locate(&rope, re, &sel, step, literal, scopes, usize::MAX)
        };
        assert_eq!(
            loc(&lit, 1..1, Step::Here, true, None),
            Some((3..5, false, None))
        );
        assert_eq!(
            loc(&lit, 6..8, Step::Next, true, None),
            Some((0..2, true, None))
        );
        assert_eq!(
            loc(&re, 1..1, Step::Here, false, None),
            Some((3..5, false, Some((1, 3))))
        );
        assert_eq!(
            loc(&re, 3..5, Step::Next, false, None),
            Some((6..8, false, Some((2, 3))))
        );
        assert_eq!(
            loc(&re, 0..2, Step::Prev, false, None),
            Some((6..8, true, Some((2, 3))))
        );
        // Literal backward searches and scoped ones count.
        assert_eq!(
            loc(&lit, 3..5, Step::Prev, true, None),
            Some((0..2, false, Some((0, 3))))
        );
        let scopes = [0..1, 3..8];
        let scoped = loc(&lit, 6..8, Step::Next, true, Some(&scopes));
        assert_eq!(scoped, Some((3..5, true, Some((0, 2)))));
        assert_eq!(loc(&zz, 0..0, Step::Here, true, None), None);
        assert_eq!(loc(&zs, 0..0, Step::Here, false, None), None);
    }

    #[test]
    fn find_forward_finds_literals_spanning_lines_across_chunks() {
        let text: String = (0..3000).map(|i| format!("line {i} end\n")).collect();
        let rope = Rope::from_str(&text);
        assert!(rope.chunks().count() > 10);
        for i in (0..3000).step_by(7) {
            let needle = format!("{i} end\nline {}", i + 1);
            let re = compile(&q(&needle)).unwrap();
            let all = find_all(&rope, &re, usize::MAX);
            if i == 2999 {
                assert!(all.is_empty());
                continue;
            }
            assert_eq!(
                find_forward(&rope, &re, 0, usize::MAX),
                all.first().cloned(),
                "{i}"
            );
            let past = all[0].start + 1;
            assert_eq!(
                find_forward(&rope, &re, past, usize::MAX),
                all.get(1).cloned()
            );
            assert_eq!(find_forward(&rope, &re, 0, all[0].start), None);
        }
    }

    #[test]
    fn jump_forward_steps_over_self_overlapping_matches() {
        let rope = Rope::from_str("aaaa\nx aa");
        let re = compile(&q("aa")).unwrap();
        assert_eq!(
            jump_forward(&rope, &re, &(0..0), false),
            Some((0..2, false))
        );
        assert_eq!(
            jump_forward(&rope, &re, &(0..2), false),
            Some((0..2, false))
        );
        assert_eq!(jump_forward(&rope, &re, &(0..2), true), Some((2..4, false)));
        assert_eq!(jump_forward(&rope, &re, &(2..4), true), Some((7..9, false)));
        assert_eq!(jump_forward(&rope, &re, &(7..9), true), Some((0..2, true)));
        // A selection that isn't a match moves on by one char.
        assert_eq!(jump_forward(&rope, &re, &(0..3), true), Some((1..3, false)));
        assert!(is_match(&rope, &re, &(1..3)));
        assert!(!is_match(&rope, &re, &(0..3)));
        let none = compile(&q("zz")).unwrap();
        assert_eq!(jump_forward(&rope, &none, &(3..3), true), None);
    }

    #[test]
    fn find_forward_stops_before_limit() {
        let rope = Rope::from_str("ab\nab\nab\n");
        let re = compile(&q("b")).unwrap();
        assert_eq!(find_forward(&rope, &re, 0, 4), Some(1..2));
        assert_eq!(find_forward(&rope, &re, 2, 4), None);
        assert_eq!(find_forward(&rope, &re, 2, 5), Some(4..5));
    }

    #[test]
    fn in_scope_needs_whole_match_inside_one_range() {
        let scopes = [2..6, 10..14];
        assert!(in_scope(&(2..6), &scopes));
        assert!(in_scope(&(11..13), &scopes));
        assert!(!in_scope(&(5..7), &scopes));
        assert!(!in_scope(&(0..2), &scopes));
        assert!(!in_scope(&(6..10), &scopes));
        assert!(!in_scope(&(1..3), &[]));
    }

    #[test]
    fn map_ranges_shifts_through_edits() {
        // "aa bb cc dd": scope over "bb cc" (3..8); replace "bb" with "xxxx" and "aa" with "".
        let edits = vec![(0..2, String::new()), (3..5, "xxxx".to_string())];
        assert_eq!(map_ranges(&[3..8, 9..11], &edits), vec![1..8, 9..11]);
        // An endpoint inside an edit snaps to its edge: start to the start, end to the new end.
        let one = [(1..4), (0..3)];
        assert_eq!(
            map_ranges(&one[..1], &[(0..2, "z".into()), (3..5, "yy".into())]),
            vec![0..4]
        );
        assert_eq!(map_ranges(&one[1..], &[]), vec![0..3]);
    }

    #[test]
    fn preserve_case_follows_matched_pattern() {
        assert_eq!(preserve_case("FOO", "bar"), "BAR");
        assert_eq!(preserve_case("Foo", "bar"), "Bar");
        assert_eq!(preserve_case("foo", "BaR"), "bar");
        assert_eq!(preserve_case("F", "bar"), "Bar");
        assert_eq!(preserve_case("FOO_BAR", "baz_qux"), "BAZ_QUX");
        assert_eq!(preserve_case("Foo", "élan"), "Élan");
        // Mixed or no letters: left as typed.
        assert_eq!(preserve_case("fooBar", "bazQux"), "bazQux");
        assert_eq!(preserve_case("123", "Abc"), "Abc");
        assert_eq!(preserve_case("Foo", ""), "");
    }
}
