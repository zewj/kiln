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
    expand_from(line, tab_width, cols, (0, 0, 0))
}

/// `expand_cols` for chars starting at line (char, byte, display column) `at`.
pub fn expand_from(
    line: impl Iterator<Item = char>,
    tab_width: usize,
    cols: std::ops::Range<usize>,
    at: (usize, usize, usize),
) -> DisplayLine {
    let tab_width = tab_width.max(1);
    let mut d = DisplayLine {
        text: String::new(),
        map: vec![],
        first: 0,
        start_col: 0,
        cut: false,
    };
    let (mut n, mut b, mut col) = at;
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

/// Display columns of `line`'s leading whitespace, reading at most `max` chars; `None` if blank.
pub fn leading_cols(
    line: impl Iterator<Item = char>,
    tab_width: usize,
    max: usize,
) -> Option<usize> {
    let tab_width = tab_width.max(1);
    let (mut col, mut n) = (0, 0);
    for ch in line.take(max) {
        match ch {
            '\t' => col += tab_width - col % tab_width,
            c if c.is_whitespace() => col += 1,
            _ => return Some(col),
        }
        n += 1;
    }
    (n == max).then_some(col)
}

/// Indent-guide depth per line from `leading_cols`: a blank line takes the smaller indent of the
/// nearest non-blank lines above and below it (0 if one side has none in the slice).
pub fn guide_indents(lines: &[Option<usize>]) -> Vec<usize> {
    let mut prev = None;
    let mut out: Vec<usize> = lines
        .iter()
        .map(|l| {
            prev = l.or(prev);
            l.or(prev).unwrap_or(0)
        })
        .collect();
    let mut next = None;
    for (o, l) in out.iter_mut().zip(lines).rev() {
        match l {
            Some(n) => next = Some(*n),
            None => *o = (*o).min(next.unwrap_or(0)),
        }
    }
    out
}

/// Line char nearest display column `col` (a tab snaps to its closer edge), and whether the line
/// reaches `col`. Past the end gives the line's char count.
pub fn char_at_col(
    line: impl Iterator<Item = char>,
    tab_width: usize,
    col: usize,
) -> (usize, bool) {
    let tab_width = tab_width.max(1);
    let (mut c, mut n) = (0, 0);
    for ch in line {
        if c >= col {
            return (n, true);
        }
        let w = if ch == '\t' {
            tab_width - c % tab_width
        } else {
            1
        };
        if c + w > col {
            return (if 2 * (col - c) >= w { n + 1 } else { n }, true);
        }
        c += w;
        n += 1;
    }
    (n, c >= col)
}

/// Where a line breaks into rows for word wrap.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Wrap {
    /// Display column continuation rows are drawn from: the line's indent, or 0 when that
    /// would leave them less than half the width.
    pub indent: usize,
    /// (line char, display column) each continuation row starts at, ascending.
    pub breaks: Vec<(usize, usize)>,
}

/// Breaks `line` into rows `width` display columns wide, before the word that overflows
/// (a word longer than a row is cut). Whitespace may hang past the edge rather than start a row.
pub fn wrap_line(line: impl Iterator<Item = char>, tab_width: usize, width: usize) -> Wrap {
    let (tab_width, width) = (tab_width.max(1), width.max(1));
    let mut w = Wrap::default();
    // The line's indent, once its first non-blank char is seen.
    let mut lead = None;
    let (mut n, mut col) = (0, 0);
    // Where the current row starts and how many columns it has.
    let (mut row, mut avail) = ((0, 0), width);
    // The last place in this row a break may go: before a word, after blanks or punctuation.
    let mut chance = None;
    let mut prev = None;
    for ch in line {
        let cw = if ch == '\t' {
            tab_width - col % tab_width
        } else {
            1
        };
        let blank = ch.is_whitespace();
        if lead.is_none() && !blank {
            lead = Some(col);
            if 2 * col <= width {
                w.indent = col;
            }
        }
        if let (Some(p), Some(ind)) = (prev, lead)
            && !blank
            && col > ind
            && n > row.0
            && (char::is_whitespace(p) || (!is_word(p) && is_word(ch)))
        {
            chance = Some((n, col));
        }
        if !blank && n > row.0 && col + cw > row.1 + avail {
            avail = width - w.indent;
            // Break at the chance only if what follows it fits the next row.
            row = match chance {
                Some(c) if col + cw - c.1 <= avail => c,
                _ => (n, col),
            };
            w.breaks.push(row);
            chance = None;
        }
        col += cw;
        n += 1;
        prev = Some(ch);
    }
    w
}

/// `wrap_line` for a line held in one str. ASCII lines without tabs (most code) jump straight
/// to where each row overflows instead of walking every char.
pub fn wrap_str(line: &str, tab_width: usize, width: usize) -> Wrap {
    if !line.is_ascii() || line.contains('\t') {
        return wrap_line(line.chars(), tab_width, width);
    }
    // One byte is one char is one column. Same rules as `wrap_line`.
    let width = width.max(1);
    let b = line.as_bytes();
    let blank = |i: usize| char::from(b[i]).is_whitespace();
    let word = |i: usize| b[i].is_ascii_alphanumeric() || b[i] == b'_';
    let mut w = Wrap::default();
    let Some(lead) = (0..b.len()).find(|&i| !blank(i)) else {
        return w;
    };
    if 2 * lead <= width {
        w.indent = lead;
    }
    let (mut row, mut avail) = (0, width);
    // The first non-blank char past the row's end starts the next row, or the last chance
    // before it does if what follows the chance fits.
    while let Some(over) = (row + avail..b.len()).find(|&i| !blank(i)) {
        avail = width - w.indent;
        let chance = (row.max(lead) + 1..=over)
            .rev()
            .find(|&c| !blank(c) && (blank(c - 1) || (!word(c - 1) && word(c))));
        row = match chance {
            Some(c) if over + 1 - c <= avail => c,
            _ => over,
        };
        w.breaks.push((row, row));
    }
    w
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Wrap {
    pub fn rows(&self) -> usize {
        self.breaks.len() + 1
    }

    /// Row holding line char `c`; a break char starts the next row.
    pub fn row_of(&self, c: usize) -> usize {
        self.breaks.partition_point(|b| b.0 <= c)
    }

    /// (line char, display column) row `r` starts at.
    pub fn row_start(&self, r: usize) -> (usize, usize) {
        r.checked_sub(1).map_or((0, 0), |i| self.breaks[i])
    }

    /// Display column row `r`'s text is drawn from.
    pub fn row_x(&self, r: usize) -> usize {
        if r == 0 { 0 } else { self.indent }
    }

    /// Home from line char `c`: the start of its row, then the line's first non-blank
    /// (`indent_end`), then column 0.
    pub fn home_from(&self, c: usize, indent_end: usize) -> usize {
        let start = self.row_start(self.row_of(c)).0;
        match c {
            _ if start > 0 && c != start => start,
            _ if c == indent_end => 0,
            _ => indent_end,
        }
    }

    /// End from line char `c` in a line `len` chars long: the end of its row (before its
    /// last char, which would draw on the next row), then the line's end.
    pub fn end_from(&self, c: usize, len: usize) -> usize {
        match self.breaks.get(self.row_of(c)) {
            Some(&(next, _)) if c + 1 != next => next - 1,
            _ => len,
        }
    }
}

/// Like `expand_cols` for one wrapped row: `chars` start at line char `first.0`, which is
/// `first.1` bytes into the line, at display column `first.2`. `cut`: more of the line follows.
pub fn expand_row(
    chars: impl Iterator<Item = char>,
    tab_width: usize,
    first: (usize, usize, usize),
    cut: bool,
) -> DisplayLine {
    let mut d = expand_from(chars, tab_width, 0..usize::MAX, first);
    d.cut = cut;
    d
}

/// Counts the rows of each line in a range of lines, for `RowMap`.
pub trait Rows: FnMut(std::ops::Range<usize>) -> Vec<u32> {}
impl<F: FnMut(std::ops::Range<usize>) -> Vec<u32>> Rows for F {}

/// Lines per chunk of the row map.
pub const CHUNK: usize = 1024;

/// Visual rows per line under word wrap, counted a chunk of lines at a time when first
/// needed, so a scroll position maps to (line, row) without wrapping the whole file.
pub struct RowMap {
    lines: usize,
    /// Per chunk: its rows in total and per line, once counted.
    chunks: Vec<Option<(usize, Vec<u32>)>>,
}

impl RowMap {
    pub fn new(lines: usize) -> Self {
        Self {
            lines,
            chunks: vec![None; lines.div_ceil(CHUNK)],
        }
    }

    /// Forget the counts from `line` on, the document now being `lines` long.
    pub fn invalidate_from(&mut self, line: usize, lines: usize) {
        self.chunks.truncate(line / CHUNK);
        self.chunks.resize(lines.div_ceil(CHUNK), None);
        self.lines = lines;
    }

    fn lines_of(&self, chunk: usize) -> std::ops::Range<usize> {
        chunk * CHUNK..((chunk + 1) * CHUNK).min(self.lines)
    }

    /// Chunk `i`'s counts, counting them now if needed.
    fn chunk(&mut self, i: usize, rows: &mut impl Rows) -> &(usize, Vec<u32>) {
        if self.chunks[i].is_none() {
            let per = rows(self.lines_of(i));
            self.chunks[i] = Some((per.iter().map(|&r| r as usize).sum(), per));
        }
        self.chunks[i].as_ref().unwrap()
    }

    /// First visual row of `line`; `rows` counts one line's rows.
    pub fn row_of(&mut self, line: usize, rows: &mut impl Rows) -> usize {
        let line = line.min(self.lines);
        let ci = line / CHUNK;
        let before: usize = (0..ci).map(|i| self.chunk(i, rows).0).sum();
        if ci == self.chunks.len() {
            return before;
        }
        let per = &self.chunk(ci, rows).1;
        before
            + per[..line - ci * CHUNK]
                .iter()
                .map(|&r| r as usize)
                .sum::<usize>()
    }

    /// (line, row within it) at visual row `row`; past the end gives the last row.
    pub fn locate(&mut self, row: usize, rows: &mut impl Rows) -> (usize, usize) {
        let mut left = row;
        for i in 0..self.chunks.len() {
            let (sum, per) = self.chunk(i, rows);
            if left < *sum {
                for (j, &r) in per.iter().enumerate() {
                    if left < r as usize {
                        return (i * CHUNK + j, left);
                    }
                    left -= r as usize;
                }
            }
            left -= sum;
        }
        // The last row of the last line that has rows (folds can leave lines with none).
        for i in (0..self.chunks.len()).rev() {
            let per = &self.chunk(i, rows).1;
            if let Some(j) = per.iter().rposition(|&r| r > 0) {
                return (i * CHUNK + j, per[j] as usize - 1);
            }
        }
        (0, 0)
    }

    /// Rows in all: counted where known, `estimate(lines)` for chunks not counted yet.
    pub fn total(&self, estimate: impl Fn(std::ops::Range<usize>) -> usize) -> usize {
        (0..self.chunks.len())
            .map(|i| match &self.chunks[i] {
                Some((sum, _)) => *sum,
                None => estimate(self.lines_of(i)),
            })
            .sum()
    }
}

/// The spaces and tabs `draw_white_space` marks among `chars` (line char index, char), as
/// (line char, is a tab): inside `sels` (line char ranges) for "selection", before `lead_end`
/// for "leading", from `trail_start` on for "trailing", and all of them for "all".
pub fn white_space_marks(
    chars: impl Iterator<Item = (usize, char)>,
    lead_end: usize,
    trail_start: usize,
    sels: &[std::ops::Range<usize>],
    mode: crate::settings::DrawWhiteSpace,
) -> Vec<(usize, bool)> {
    chars
        .filter(|&(i, c)| {
            (c == ' ' || c == '\t')
                && (mode.all
                    || (mode.leading && i < lead_end)
                    || (mode.trailing && i >= trail_start)
                    || (mode.selection && sels.iter().any(|r| r.contains(&i))))
        })
        .map(|(i, c)| (i, c == '\t'))
        .collect()
}

impl DisplayLine {
    /// The line chars `text` draws.
    pub fn drawn(&self) -> std::ops::Range<usize> {
        self.first..self.first + self.map.len() - 1
    }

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
    fn home_and_end_stop_at_the_row_then_the_line() {
        // Rows "aaaa ", "bbbb ", "cccc".
        let w = wrap_str("aaaa bbbb cccc", 4, 6);
        assert_eq!(w.breaks, vec![(5, 5), (10, 10)]);
        assert_eq!(w.end_from(0, 14), 4);
        assert_eq!(w.end_from(4, 14), 14);
        assert_eq!(w.end_from(7, 14), 9);
        assert_eq!(w.end_from(12, 14), 14);
        assert_eq!(w.home_from(7, 0), 5);
        assert_eq!(w.home_from(5, 0), 0);
        assert_eq!(w.home_from(12, 0), 10);
        assert_eq!(w.home_from(2, 0), 0);
        // On the first row, Home toggles between the indent and column 0.
        let w = wrap_str("  aa bb cc", 4, 6);
        assert_eq!(w.home_from(1, 2), 2);
        assert_eq!(w.home_from(2, 2), 0);
        assert_eq!(w.home_from(w.breaks[0].0, 2), 2);
    }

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

    #[test]
    fn leading_cols_expands_tabs_and_blank_is_none() {
        assert_eq!(leading_cols("    x".chars(), 4, 100), Some(4));
        assert_eq!(leading_cols("\t  x".chars(), 4, 100), Some(6));
        assert_eq!(leading_cols("x".chars(), 4, 100), Some(0));
        assert_eq!(leading_cols("   ".chars(), 4, 100), None);
        assert_eq!(leading_cols("".chars(), 4, 100), None);
        // The scan stops at `max` chars.
        assert_eq!(leading_cols("          x".chars(), 4, 3), Some(3));
    }

    #[test]
    fn blank_lines_take_the_smaller_neighbour_indent() {
        let got = guide_indents(&[Some(4), None, None, Some(8), None, Some(0)]);
        assert_eq!(got, vec![4, 4, 4, 8, 0, 0]);
        // A blank run at either end has nothing on that side: no guides.
        assert_eq!(guide_indents(&[None, Some(4), None]), vec![0, 4, 0]);
    }

    #[test]
    fn char_at_col_snaps_tabs_and_reports_short_lines() {
        assert_eq!(char_at_col("abcd".chars(), 4, 2), (2, true));
        assert_eq!(char_at_col("abcd".chars(), 4, 4), (4, true));
        assert_eq!(char_at_col("ab".chars(), 4, 5), (2, false));
        // "\tx": the tab covers cols 0..4; col 1 snaps left, col 3 right.
        assert_eq!(char_at_col("\tx".chars(), 4, 1), (0, true));
        assert_eq!(char_at_col("\tx".chars(), 4, 3), (1, true));
        assert_eq!(char_at_col("\tx".chars(), 4, 5), (2, true));
        assert_eq!(char_at_col("".chars(), 4, 0), (0, true));
    }

    fn breaks(line: &str, width: usize) -> Vec<(usize, usize)> {
        wrap_line(line.chars(), 4, width).breaks
    }

    #[test]
    fn wrap_breaks_before_the_word_that_overflows() {
        assert_eq!(breaks("hello world foo", 11), [(12, 12)]);
        assert_eq!(breaks("hello world foo", 10), [(6, 6)]);
        assert_eq!(breaks("short", 10), []);
        assert_eq!(breaks("", 10), []);
    }

    #[test]
    fn wrap_hard_breaks_a_word_longer_than_the_row() {
        assert_eq!(breaks("abcdefghij", 4), [(4, 4), (8, 8)]);
    }

    #[test]
    fn wrap_breaks_after_punctuation() {
        assert_eq!(breaks("foo.barbaz", 6), [(4, 4)]);
    }

    #[test]
    fn wrap_indents_continuation_rows() {
        let w = wrap_line("    foo bar baz".chars(), 4, 12);
        assert_eq!((w.indent, w.breaks), (4, vec![(12, 12)]));
        // Rows after the first have the indent less room: "bazzz quxx" takes two.
        let w = wrap_line("    a bar bazzz quxx".chars(), 4, 12);
        assert_eq!((w.indent, w.breaks), (4, vec![(10, 10), (16, 16)]));
    }

    #[test]
    fn wrap_caps_a_deep_indent_so_rows_make_progress() {
        // The indent is more than half the row: continuation rows start at column 0.
        let w = wrap_line("        x y".chars(), 4, 8);
        assert_eq!((w.indent, w.breaks), (0, vec![(8, 8)]));
        let w = wrap_line("    foo bar".chars(), 4, 6);
        assert_eq!((w.indent, w.breaks), (0, vec![(6, 6)]));
    }

    #[test]
    fn wrap_counts_tab_columns() {
        // Chars \t a b ' ' c d sit at columns 0 4 5 6 7 8.
        assert_eq!(breaks("\tab cd", 6), [(4, 7)]);
    }

    #[test]
    fn wrap_tiny_widths_still_progress() {
        assert_eq!(breaks("abc", 0), [(1, 1), (2, 2)]);
        assert_eq!(breaks("abc", 1), [(1, 1), (2, 2)]);
    }

    #[test]
    fn wrap_rows_map_chars_to_rows() {
        let w = wrap_line("    a bar bazzz quxx".chars(), 4, 12);
        assert_eq!(w.rows(), 3);
        assert_eq!(w.row_of(0), 0);
        assert_eq!(w.row_of(9), 0);
        // A break char starts the next row.
        assert_eq!(w.row_of(10), 1);
        assert_eq!(w.row_of(20), 2);
        assert_eq!(w.row_start(0), (0, 0));
        assert_eq!(w.row_start(2), (16, 16));
        assert_eq!((w.row_x(0), w.row_x(1)), (0, 4));
    }

    #[test]
    fn expand_row_keeps_line_tab_stops_and_offsets() {
        // Row from char 2 ('b', byte 2, col 5) of "\tab\tc": the tab after b is 2 wide.
        let d = expand_row("b\tc".chars(), 4, (2, 2, 5), false);
        assert_eq!(d.text, "b  c");
        assert_eq!(d.start_col, 5);
        assert_eq!(d.byte_for_char(2), 0);
        assert_eq!(d.byte_for_char(4), 3);
        assert_eq!(d.char_for_byte(3), 4);
        // Whole-line spans (original bytes) land on this row's slice only.
        assert_eq!(d.spans(&[(2, 'a'), (3, 'b')]), vec![(4, 'b')]);
        let cut = expand_row("ab".chars(), 4, (0, 0, 0), true);
        assert_eq!(cut.spans(&[(1, 'x'), (4, 'y')]), vec![(1, 'x'), (1, 'y')]);
    }

    #[test]
    fn wrap_str_matches_wrap_line() {
        // Random lines of words, blanks and punctuation at every width up to past their
        // length; every fourth line has non-ASCII and tabs, which take the slow path.
        let ascii: Vec<char> = "aaab_  .(\u{b}".chars().collect();
        let mixed: Vec<char> = "aab_ .é\t".chars().collect();
        let mut seed = 7u64;
        for n in 0..3000 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let alphabet = if n % 4 == 0 { &mixed } else { &ascii };
            let len = (seed >> 40) as usize % 40;
            let line: String = (0..len)
                .map(|i| {
                    let k = (seed >> (i % 50)) as usize ^ i.wrapping_mul(2654435761);
                    alphabet[k % alphabet.len()]
                })
                .collect();
            for width in 0..45 {
                assert_eq!(
                    wrap_str(&line, 4, width),
                    wrap_line(line.chars(), 4, width),
                    "{line:?} at {width}"
                );
            }
        }
    }

    /// Rows per line for the row map tests: 1, 2, 3, 1, 2, 3, ...
    fn rows3(l: usize) -> usize {
        1 + l % 3
    }

    fn per_line(f: fn(usize) -> usize) -> impl Rows {
        move |lines: std::ops::Range<usize>| lines.map(|l| f(l) as u32).collect()
    }

    #[test]
    fn row_map_finds_rows_across_chunks() {
        let mut m = RowMap::new(3000);
        let mut rows = per_line(rows3);
        // Lines 0..1500 hold 500 groups of 1+2+3 rows.
        assert_eq!(m.row_of(1500, &mut rows), 3000);
        assert_eq!(m.row_of(1, &mut rows), 1);
        assert_eq!(m.locate(3000, &mut rows), (1500, 0));
        assert_eq!(m.locate(3002, &mut rows), (1501, 1));
        assert_eq!(m.locate(5, &mut rows), (2, 2));
        // Past the end: the last row of the last line (line 2999 has 3 rows).
        assert_eq!(m.locate(1_000_000, &mut rows), (2999, 2));
        assert_eq!(m.total(|_| unreachable!()), 6000);
    }

    #[test]
    fn row_map_estimates_unknown_chunks_and_recounts_after_edits() {
        let mut m = RowMap::new(3000);
        let mut rows = per_line(rows3);
        m.row_of(10, &mut rows);
        // Only the first chunk is counted; the rest come from the estimate.
        let known = (0..CHUNK).map(rows3).sum::<usize>();
        assert_eq!(m.total(|r| r.len()), known + 3000 - CHUNK);
        // An edit at line 1500 that removes 100 lines: its chunk and later ones are recounted,
        // the first chunk keeps its counts.
        m.invalidate_from(1500, 2900);
        let mut ones = per_line(|_| 1);
        assert_eq!(m.locate(known + 5, &mut ones), (CHUNK + 5, 0));
        assert_eq!(m.row_of(CHUNK, &mut ones), known);
        assert_eq!(m.locate(usize::MAX, &mut ones), (2899, 0));
        assert_eq!(m.total(|_| unreachable!()), known + 2900 - CHUNK);
    }

    #[test]
    fn row_map_skips_folded_lines_with_no_rows() {
        // Wrapped lines of 1-3 rows; lines 1..1500 folded away under line 0.
        let mut rows = per_line(|l| if (1..1500).contains(&l) { 0 } else { rows3(l) });
        let mut m = RowMap::new(3000);
        assert_eq!(m.row_of(1500, &mut rows), 1);
        assert_eq!(m.locate(0, &mut rows), (0, 0));
        assert_eq!(m.locate(1, &mut rows), (1500, 0));
        assert_eq!(m.locate(3, &mut rows), (1501, 1));
        // The last lines folded away: past the end is the last line that has rows.
        let mut rows = per_line(|l| if l >= 1 { 0 } else { 2 });
        let mut m = RowMap::new(3000);
        assert_eq!(m.locate(1_000_000, &mut rows), (0, 1));
        assert_eq!(m.total(|_| unreachable!()), 2);
    }
    #[test]
    fn white_space_marks_follow_the_mode() {
        use crate::settings::DrawWhiteSpace as D;
        let line = "  a b\t ";
        let chars = || line.chars().enumerate();
        let (lead, trail) = (2, 5);
        let all = D {
            all: true,
            ..D::default()
        };
        let marks = |m: D, sels: &[std::ops::Range<usize>]| {
            white_space_marks(chars(), lead, trail, sels, m)
        };
        assert_eq!(
            marks(all, &[]),
            [(0, false), (1, false), (3, false), (5, true), (6, false)]
        );
        assert!(marks(D::default(), &[0..3, 3..7]).is_empty());
        let sel = D {
            selection: true,
            ..D::default()
        };
        assert_eq!(marks(sel, &[1..2, 3..4]), [(1, false), (3, false)]);
        assert!(marks(sel, &[]).is_empty());
        let lead_only = D {
            leading: true,
            ..D::default()
        };
        assert_eq!(marks(lead_only, &[]), [(0, false), (1, false)]);
        let trail_only = D {
            trailing: true,
            ..D::default()
        };
        assert_eq!(marks(trail_only, &[]), [(5, true), (6, false)]);
        let both = D {
            leading: true,
            selection: true,
            ..D::default()
        };
        assert_eq!(
            marks(both, &[3..4, 9..9]),
            [(0, false), (1, false), (3, false)]
        );
        // Only the chars passed in are looked at.
        let some = white_space_marks(chars().skip(3).take(2), lead, trail, &[], all);
        assert_eq!(some, [(3, false)]);
    }

    #[test]
    fn drawn_is_the_line_chars_a_window_draws() {
        assert_eq!(expand("ab\tc", 4).drawn(), 0..4);
        let d = expand_cols("abcdefgh".chars(), 4, 2..5);
        assert_eq!(d.drawn(), 2..5);
        assert_eq!(expand("", 4).drawn(), 0..0);
    }
}
