//! Bracket matching and auto-pairing. Positions are char indices.

use ropey::Rope;

/// What to do when a char is typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairAction {
    /// Insert this text with the caret at this char offset within it.
    Insert(String, usize),
    /// Just move the caret past the next char.
    SkipOver,
    /// Insert the typed char normally.
    Default,
}

/// Bracket at `pos` (preferred) or `pos - 1` and its partner index.
/// Chars scanned before `matching` gives up.
const SCAN_LIMIT: usize = 100_000;

/// (open, close, true if `c` is the opener) for a bracket char.
fn pair_of(c: char) -> Option<(char, char, bool)> {
    match c {
        '(' => Some(('(', ')', true)),
        '[' => Some(('[', ']', true)),
        '{' => Some(('{', '}', true)),
        ')' => Some(('(', ')', false)),
        ']' => Some(('[', ']', false)),
        '}' => Some(('{', '}', false)),
        _ => None,
    }
}

/// Bracket at `pos` (preferred) or `pos - 1` and its partner index.
/// Counts only the same bracket type. shortcut: brackets inside strings and
/// comments are counted too, use highlight tokens once mismatches annoy.
pub fn matching(rope: &Rope, pos: usize) -> Option<(usize, usize)> {
    let (at, (open, close, forward)) = [Some(pos), pos.checked_sub(1)]
        .into_iter()
        .flatten()
        .find_map(|i| Some((i, pair_of(rope.get_char(i)?)?)))?;
    // Both iterators start with the bracket itself, so depth hits 1 first.
    let (same, other, chars): (char, char, Box<dyn Iterator<Item = char>>) = if forward {
        (open, close, Box::new(rope.chars_at(at)))
    } else {
        (close, open, Box::new(rope.chars_at(at + 1).reversed()))
    };
    let mut depth = 0usize;
    for (k, c) in chars.take(SCAN_LIMIT + 1).enumerate() {
        if c == same {
            depth += 1;
        } else if c == other {
            depth -= 1;
            if depth == 0 {
                return Some((at, if forward { at + k } else { at - k }));
            }
        }
    }
    None
}

/// The innermost bracket pair (open, close) with `open < range.start` and `close >= range.end`.
pub fn enclosing(rope: &Rope, range: std::ops::Range<usize>) -> Option<(usize, usize)> {
    let mut depth = 0usize;
    let back = rope.chars_at(range.start).reversed().take(SCAN_LIMIT);
    for (k, c) in back.enumerate() {
        match pair_of(c) {
            Some((.., false)) => depth += 1,
            Some((.., true)) if depth > 0 => depth -= 1,
            Some((.., true)) => {
                let open = range.start - 1 - k;
                if let Some((_, close)) = matching(rope, open).filter(|m| m.1 >= range.end) {
                    return Some((open, close));
                }
            }
            None => {}
        }
    }
    None
}

fn is_closer(c: char) -> bool {
    matches!(c, ')' | ']' | '}')
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Decide how to handle `typed` at caret `pos`.
pub fn auto_pair(rope: &Rope, pos: usize, typed: char) -> PairAction {
    let next = rope.get_char(pos);
    let prev = pos.checked_sub(1).and_then(|i| rope.get_char(i));
    // Whitespace covers \n and \r; None is end of file.
    let open_after = next.is_none_or(|c| c.is_whitespace() || is_closer(c));
    let pair = |close: char| PairAction::Insert(format!("{typed}{close}"), 1);
    match typed {
        '(' | '[' | '{' if open_after => pair(match typed {
            '(' => ')',
            '[' => ']',
            _ => '}',
        }),
        '"' | '\'' | '`' if next == Some(typed) => PairAction::SkipOver,
        '"' | '\'' | '`' if open_after && !prev.is_some_and(is_word) => pair(typed),
        ')' | ']' | '}' if next == Some(typed) => PairAction::SkipOver,
        _ => PairAction::Default,
    }
}

/// True when the chars at `pos - 1` and `pos` form an empty pair.
pub fn backspace_pair(rope: &Rope, pos: usize) -> bool {
    let Some(prev) = pos.checked_sub(1).and_then(|i| rope.get_char(i)) else {
        return false;
    };
    matches!(
        (prev, rope.get_char(pos)),
        ('(', Some(')'))
            | ('[', Some(']'))
            | ('{', Some('}'))
            | ('"', Some('"'))
            | ('\'', Some('\''))
            | ('`', Some('`'))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> Rope {
        Rope::from_str(s)
    }

    fn ins(s: &str) -> PairAction {
        PairAction::Insert(s.to_string(), 1)
    }

    #[test]
    fn matching_simple_and_nested() {
        let t = r("a(b[c]{d}(e))");
        assert_eq!(matching(&t, 1), Some((1, 12)));
        assert_eq!(matching(&t, 3), Some((3, 5)));
        assert_eq!(matching(&t, 12), Some((12, 1)));
        assert_eq!(matching(&t, 13), Some((12, 1))); // after last char
        assert_eq!(matching(&t, 9), Some((9, 11)));
    }

    #[test]
    fn enclosing_finds_innermost_pair_around_range() {
        let t = r("a(b[c]{d}(e))");
        assert_eq!(enclosing(&t, 2..2), Some((1, 12)));
        assert_eq!(enclosing(&t, 4..5), Some((3, 5)));
        assert_eq!(enclosing(&t, 3..6), Some((1, 12)));
        assert_eq!(enclosing(&t, 2..12), Some((1, 12)));
        assert_eq!(enclosing(&t, 1..13), None);
        assert_eq!(enclosing(&t, 0..0), None);
        assert_eq!(enclosing(&r("(x"), 1..1), None);
    }

    #[test]
    fn matching_prefers_pos_over_before() {
        let t = r("()()");
        assert_eq!(matching(&t, 2), Some((2, 3)));
        assert_eq!(matching(&t, 1), Some((1, 0)));
    }

    #[test]
    fn matching_falls_back_to_before() {
        let t = r("(x) y");
        assert_eq!(matching(&t, 1), Some((0, 2)));
        assert_eq!(matching(&t, 3), Some((2, 0)));
        assert_eq!(matching(&t, 4), None);
    }

    #[test]
    fn matching_across_lines() {
        let t = r("fn f() {\n    if x {\n    }\n}\n");
        let open = 7;
        let close = t.len_chars() - 2;
        assert_eq!(matching(&t, open), Some((open, close)));
        assert_eq!(matching(&t, close), Some((close, open)));
    }

    #[test]
    fn matching_unmatched_none() {
        assert_eq!(matching(&r("(()"), 0), None);
        assert_eq!(matching(&r("())"), 2), None);
        assert_eq!(matching(&r("abc"), 1), None);
    }

    #[test]
    fn matching_at_file_edges() {
        assert_eq!(matching(&r(""), 0), None);
        assert_eq!(matching(&r("()"), 0), Some((0, 1)));
        assert_eq!(matching(&r("()"), 2), Some((1, 0)));
        assert_eq!(matching(&r("x"), 5), None);
    }

    #[test]
    fn matching_multibyte() {
        let t = r("(\u{1f600}\u{e9})");
        assert_eq!(matching(&t, 0), Some((0, 3)));
    }

    #[test]
    fn matching_scan_limit() {
        let fill = "x".repeat(99_999);
        let near = r(&format!("({fill})"));
        assert_eq!(matching(&near, 0), Some((0, 100_000)));
        let far = r(&format!("({fill}x)"));
        assert_eq!(matching(&far, 0), None);
    }

    #[test]
    fn opener_pairs_before_space_eol_eof_closer() {
        assert_eq!(auto_pair(&r(""), 0, '('), ins("()"));
        assert_eq!(auto_pair(&r("a b"), 1, '['), ins("[]"));
        assert_eq!(auto_pair(&r("a\nb"), 1, '{'), ins("{}"));
        assert_eq!(auto_pair(&r("a\r\nb"), 1, '('), ins("()"));
        assert_eq!(auto_pair(&r("f()"), 2, '['), ins("[]"));
    }

    #[test]
    fn opener_default_before_word() {
        assert_eq!(auto_pair(&r("foo"), 0, '('), PairAction::Default);
    }

    #[test]
    fn quote_skips_over_same_quote() {
        assert_eq!(auto_pair(&r("\"\""), 1, '"'), PairAction::SkipOver);
        assert_eq!(auto_pair(&r("it's"), 2, '\''), PairAction::SkipOver);
    }

    #[test]
    fn quote_pairs_after_non_word() {
        assert_eq!(auto_pair(&r(""), 0, '"'), ins("\"\""));
        assert_eq!(auto_pair(&r("x = "), 4, '\''), ins("''"));
        assert_eq!(auto_pair(&r("f()"), 2, '`'), ins("``"));
    }

    #[test]
    fn quote_default_after_word_or_before_word() {
        assert_eq!(auto_pair(&r("don"), 3, '\''), PairAction::Default);
        assert_eq!(auto_pair(&r("a_"), 2, '"'), PairAction::Default);
        assert_eq!(auto_pair(&r(" x"), 1, '"'), PairAction::Default);
        assert_eq!(auto_pair(&r("'"), 0, '"'), PairAction::Default);
    }

    #[test]
    fn closer_skips_over_same_closer() {
        assert_eq!(auto_pair(&r("()"), 1, ')'), PairAction::SkipOver);
        assert_eq!(auto_pair(&r("[]"), 1, ']'), PairAction::SkipOver);
        assert_eq!(auto_pair(&r("(]"), 1, ')'), PairAction::Default);
        assert_eq!(auto_pair(&r("{"), 1, '}'), PairAction::Default);
    }

    #[test]
    fn other_chars_default() {
        assert_eq!(auto_pair(&r(""), 0, 'a'), PairAction::Default);
    }

    #[test]
    fn backspace_pairs() {
        for p in ["()", "[]", "{}", "\"\"", "''", "``"] {
            assert!(backspace_pair(&r(p), 1), "{p}");
        }
        assert!(!backspace_pair(&r("(]"), 1));
        assert!(!backspace_pair(&r("()"), 0));
        assert!(!backspace_pair(&r("()"), 2));
        assert!(!backspace_pair(&r("( )"), 1));
        assert!(!backspace_pair(&r(""), 0));
    }
}
