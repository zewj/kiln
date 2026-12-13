// Tab expansion for drawing: maps original char columns to bytes of the drawn text.

/// The drawn text of a whole line, or of a window of display columns of a long one.
pub struct DisplayLine {
    pub text: String,
    /// (original byte, display byte) for each drawn char, then the char after them.
    /// Original bytes count from the line start.
    map: Vec<(usize, usize)>,
    /// Line char index of the first drawn char.
    first: usize,
    /// Display column where `text` starts.
    pub start_col: usize,
    /// Whether chars after the window were left out.
    cut: bool,
}

/// `line` with each tab drawn as spaces up to the next multiple of `tab_width` (at least 1).
#[cfg(test)]
pub fn expand(line: &str, tab_width: usize) -> DisplayLine {
    expand_cols(line.chars(), tab_width, 0..usize::MAX)
}

/// Like `expand`, but only the chars that overlap display columns `cols`; a tab
/// straddling the window start is drawn whole.
pub fn expand_cols(
    line: impl Iterator<Item = char>,
    tab_width: usize,
    cols: std::ops::Range<usize>,
) -> DisplayLine {
    let tab_width = tab_width.max(1);
    let mut d = DisplayLine {
        text: String::new(),
        map: vec![],
        first: 0,
        start_col: 0,
        cut: false,
    };
    let (mut col, mut b, mut n) = (0, 0, 0);
    for ch in line {
        if col >= cols.end {
            d.cut = true;
            break;
        }
        let w = if ch == '\t' {
            tab_width - col % tab_width
        } else {
            1
        };
        if col + w > cols.start {
            if d.map.is_empty() {
                (d.first, d.start_col) = (n, col);
            }
            d.map.push((b, d.text.len()));
            if ch == '\t' {
                d.text.extend(std::iter::repeat_n(' ', w));
            } else {
                d.text.push(ch);
            }
        }
        col += w;
        b += ch.len_utf8();
        n += 1;
    }
    if d.map.is_empty() {
        (d.first, d.start_col) = (n, col);
    }
    d.map.push((b, d.text.len()));
    d
}

/// Display columns of `line` with tabs expanded.
pub fn cols(line: impl Iterator<Item = char>, tab_width: usize) -> usize {
    let tab_width = tab_width.max(1);
    line.fold(0, |col, ch| {
        col + if ch == '\t' {
            tab_width - col % tab_width
        } else {
            1
        }
    })
}

impl DisplayLine {
    /// Byte of line char `col` in `text`; chars outside the window clamp to its ends.
    pub fn byte_for_char(&self, col: usize) -> usize {
        col.checked_sub(self.first)
            .map_or(0, |c| self.map.get(c).map_or(self.text.len(), |m| m.1))
    }

    /// Line char at `byte` of `text`. Bytes in the second half of a wide char (a tab)
    /// snap to the next column.
    pub fn char_for_byte(&self, byte: usize) -> usize {
        let c = self.map.partition_point(|m| m.1 <= byte) - 1;
        self.first
            + match self.map.get(c + 1) {
                Some(next) if 2 * (byte - self.map[c].1) >= next.1 - self.map[c].1 => c + 1,
                _ => c,
            }
    }

    /// Whole-line highlight spans (original byte lengths) remapped onto `text`.
    pub fn spans<T: Clone>(&self, spans: &[(usize, T)]) -> Vec<(usize, T)> {
        let (lo, hi) = (self.map[0], self.map[self.map.len() - 1]);
        // Past the end of an uncut line stays past the end, so mismatched totals still mismatch.
        let disp = |b: usize| {
            let b = if self.cut { b.min(hi.0) } else { b }.max(lo.0);
            let m = self.map[self.map.partition_point(|m| m.0 <= b) - 1];
            m.1 + (b - m.0)
        };
        let (mut orig, mut prev) = (0, 0);
        spans
            .iter()
            .map(|(len, t)| {
                orig += len;
                let d = disp(orig);
                (d - std::mem::replace(&mut prev, d), t.clone())
            })
            .filter(|s| s.0 > 0)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_tabs_is_identity() {
        let d = expand("h\u{e9}llo", 4);
        assert_eq!(d.text, "h\u{e9}llo");
        assert_eq!(d.byte_for_char(2), 3);
        assert_eq!(d.char_for_byte(3), 2);
        assert_eq!(d.spans(&[(6, 'a')]), vec![(6, 'a')]);
    }

    #[test]
    fn leading_tab_is_four_spaces() {
        assert_eq!(expand("\tx", 4).text, "    x");
    }

    #[test]
    fn mid_line_tab_advances_to_next_stop() {
        assert_eq!(expand("ab\tc", 4).text, "ab  c");
        assert_eq!(expand("abcd\te", 4).text, "abcd    e");
    }

    #[test]
    fn consecutive_tabs() {
        assert_eq!(expand("a\t\tb", 4).text, "a       b");
    }

    #[test]
    fn tab_width_is_a_parameter() {
        assert_eq!(expand("a\tb", 2).text, "a b");
        assert_eq!(expand("\tx", 8).text, "        x");
        assert_eq!(expand("abc\td", 1).text, "abc d");
    }

    #[test]
    fn round_trip_every_column() {
        let d = expand("a\tb\u{6F22}\tc", 4);
        assert_eq!(d.text, "a   b\u{6F22}  c");
        let bytes: Vec<usize> = (0..=6).map(|c| d.byte_for_char(c)).collect();
        assert_eq!(bytes, [0, 1, 4, 5, 8, 10, 11]);
        for c in 0..=6 {
            assert_eq!(d.char_for_byte(d.byte_for_char(c)), c);
        }
    }

    #[test]
    fn byte_inside_tab_snaps_by_half() {
        let d = expand("\tx", 4); // tab covers bytes 0..4
        assert_eq!(d.char_for_byte(1), 0);
        assert_eq!(d.char_for_byte(2), 1);
        assert_eq!(d.char_for_byte(3), 1);
        let d = expand("a\tb\u{6F22}\tc", 4); // tabs cover 1..4 and 8..10
        assert_eq!(d.char_for_byte(2), 1);
        assert_eq!(d.char_for_byte(3), 2);
        assert_eq!(d.char_for_byte(9), 5);
    }

    #[test]
    fn spans_remap_and_keep_total() {
        let d = expand("a\tb\u{6F22}\tc", 4); // 8 original bytes
        let out = d.spans(&[(2, 1), (4, 2), (2, 3)]);
        assert_eq!(out, vec![(4, 1), (4, 2), (3, 3)]);
        assert_eq!(out.iter().map(|s| s.0).sum::<usize>(), d.text.len());
    }

    #[test]
    fn col_past_end() {
        let d = expand("a\tb", 4);
        assert_eq!(d.byte_for_char(99), d.text.len());
        assert_eq!(d.char_for_byte(99), 3);
        assert_eq!(expand("", 4).byte_for_char(0), 0);
    }

    #[test]
    fn window_keeps_only_overlapping_chars() {
        let d = expand_cols("abcdefghij".chars(), 4, 3..6);
        assert_eq!(d.text, "def");
        assert_eq!(d.start_col, 3);
        assert_eq!(d.byte_for_char(4), 1);
        assert_eq!(d.byte_for_char(1), 0); // left of the window
        assert_eq!(d.byte_for_char(9), 3); // right of it
        assert_eq!(d.char_for_byte(2), 5);
    }

    #[test]
    fn window_starts_on_a_straddling_tab() {
        let d = expand_cols("a\tbcdef".chars(), 4, 2..5);
        assert_eq!(d.text, "   b");
        assert_eq!(d.start_col, 1);
        assert_eq!(d.char_for_byte(3), 2);
    }

    #[test]
    fn window_past_line_end_is_empty() {
        let d = expand_cols("abc".chars(), 4, 10..20);
        assert_eq!(d.text, "");
        assert_eq!(d.byte_for_char(1), 0);
        assert_eq!(d.char_for_byte(0), 3);
    }

    #[test]
    fn window_spans_are_sliced_to_the_text() {
        let d = expand_cols("aa\u{e9}bbbcc".chars(), 4, 1..5); // a\u{e9}bb, bytes 1..6
        let out = d.spans(&[(2, 1), (5, 2), (2, 3)]);
        assert_eq!(out, vec![(1, 1), (4, 2)]);
        assert_eq!(out.iter().map(|s| s.0).sum::<usize>(), d.text.len());
        // A short total still mismatches, so drawing falls back to plain text.
        let d = expand_cols("abcdef".chars(), 4, 0..3);
        assert_eq!(d.spans(&[(1, 1)]), vec![(1, 1)]);
    }

    #[test]
    fn cols_counts_tab_stops() {
        assert_eq!(cols("a\tb".chars(), 4), 5);
        assert_eq!(cols("".chars(), 4), 0);
    }
}
