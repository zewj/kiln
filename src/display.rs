// Tab expansion for drawing: maps original char columns to bytes of the drawn text.

pub struct DisplayLine {
    pub text: String,
    /// (original byte, display byte) for each original char, then the line end.
    map: Vec<(usize, usize)>,
}

/// `line` with each tab drawn as spaces up to the next multiple of `tab_width` (at least 1).
pub fn expand(line: &str, tab_width: usize) -> DisplayLine {
    let tab_width = tab_width.max(1);
    let mut text = String::with_capacity(line.len());
    let mut map = Vec::with_capacity(line.len() + 1);
    let mut col = 0;
    for (b, ch) in line.char_indices() {
        map.push((b, text.len()));
        if ch == '\t' {
            let n = tab_width - col % tab_width;
            text.extend(std::iter::repeat_n(' ', n));
            col += n;
        } else {
            text.push(ch);
            col += 1;
        }
    }
    map.push((line.len(), text.len()));
    DisplayLine { text, map }
}

impl DisplayLine {
    pub fn byte_for_char(&self, col: usize) -> usize {
        self.map.get(col).map_or(self.text.len(), |m| m.1)
    }

    /// Bytes in the second half of a wide char (a tab) snap to the next column.
    pub fn char_for_byte(&self, byte: usize) -> usize {
        let c = self.map.partition_point(|m| m.1 <= byte) - 1;
        match self.map.get(c + 1) {
            Some(next) if 2 * (byte - self.map[c].1) >= next.1 - self.map[c].1 => c + 1,
            _ => c,
        }
    }

    pub fn spans<T: Clone>(&self, spans: &[(usize, T)]) -> Vec<(usize, T)> {
        // Past the end stays past the end, so mismatched totals still mismatch.
        let disp = |b: usize| {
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
}
