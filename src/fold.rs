//! Code folding: the region a line folds, and the set of folded regions.
//!
//! Regions come from indentation: a line followed by more-indented lines (blank lines inside
//! count). A following line at the header's own indent that only closes brackets (`}`, `)];`)
//! joins the region and is shown after the fold marker, as in `fn x() {…}`.

use std::ops::Range;

/// A foldable region: `start` is the header line, `start + 1..=end` are the hidden lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub start: usize,
    pub end: usize,
    /// `end` is a closing-bracket line, drawn after the marker.
    pub closer: bool,
}

/// Whether trimmed line text only closes brackets: starts with one and opens none.
pub fn is_closer(trimmed: &str) -> bool {
    trimmed.starts_with(['}', ')', ']']) && !trimmed.contains(['{', '(', '['])
}

/// The region `line` heads, if any. `indent(l)` is line `l`'s indent (None if blank),
/// `closer(l)` whether it only closes brackets. Reads only the region's lines and the one after.
pub fn region_at(
    line: usize,
    lines: usize,
    indent: impl Fn(usize) -> Option<usize>,
    closer: impl Fn(usize) -> bool,
) -> Option<Region> {
    let base = indent(line)?;
    let mut end = line;
    for k in line + 1..lines {
        match indent(k) {
            None => {}
            Some(i) if i > base => end = k,
            Some(i) => {
                if i == base && end > line && closer(k) {
                    return Some(Region {
                        start: line,
                        end: k,
                        closer: true,
                    });
                }
                break;
            }
        }
    }
    (end > line).then_some(Region {
        start: line,
        end,
        closer: false,
    })
}

/// Whether `line` heads a region; reads only up to the next non-blank line.
pub fn foldable(line: usize, lines: usize, indent: impl Fn(usize) -> Option<usize>) -> bool {
    let Some(base) = indent(line) else {
        return false;
    };
    (line + 1..lines).find_map(indent).is_some_and(|i| i > base)
}

/// The innermost region holding `line`, as its header or inside it.
pub fn enclosing(
    line: usize,
    lines: usize,
    indent: impl Fn(usize) -> Option<usize>,
    closer: impl Fn(usize) -> bool,
) -> Option<Region> {
    if let Some(r) = region_at(line, lines, &indent, &closer) {
        return Some(r);
    }
    // Only a line indented less than everything since can head a region holding `line`.
    let mut min = match indent(line) {
        Some(i) if closer(line) => i + 1,
        Some(i) => i,
        None => usize::MAX,
    };
    for k in (0..line).rev() {
        match indent(k) {
            Some(i) if i < min => {
                min = i;
                if let Some(r) = region_at(k, lines, &indent, &closer)
                    && r.end >= line
                {
                    return Some(r);
                }
                if i == 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

/// Every region nested `depth` regions deep (0: outermost), in one pass over the lines.
pub fn regions_at_depth(
    depth: usize,
    lines: usize,
    indent: impl Fn(usize) -> Option<usize>,
    closer: impl Fn(usize) -> bool,
) -> Vec<Region> {
    // Lines that may head a region, each indented more than the one below it: the regions
    // still open, outermost first.
    let mut open: Vec<(usize, usize)> = vec![];
    let mut out = vec![];
    // The last non-blank line seen.
    let mut prev = 0;
    for k in 0..lines {
        let Some(i) = indent(k) else { continue };
        while let Some(&(h, hi)) = open.last()
            && hi >= i
        {
            open.pop();
            if open.len() == depth && prev > h {
                let closes = hi == i && closer(k);
                out.push(Region {
                    start: h,
                    end: if closes { k } else { prev },
                    closer: closes,
                });
            }
        }
        open.push((k, i));
        prev = k;
    }
    while let Some((h, _)) = open.pop() {
        if open.len() == depth && prev > h {
            out.push(Region {
                start: h,
                end: prev,
                closer: false,
            });
        }
    }
    out.sort_by_key(|r| r.start);
    out
}

/// Every line's indent and whether it only closes brackets, as Fold Level reads them, from one
/// pass over the bytes: `leading_cols` of the line with its break (`Rope::lines`), and
/// `is_closer` of its first `max` chars trimmed. None if lines break at anything but '\n'
/// (ropey counts those too).
pub fn line_heads(
    rope: &ropey::Rope,
    tab_width: usize,
    max: usize,
) -> Option<Vec<(Option<usize>, bool)>> {
    use crate::display::leading_cols;
    /// Where the pass is in a line.
    #[derive(Clone, Copy, PartialEq)]
    enum At {
        /// In the leading whitespace: its columns and chars so far.
        Lead(usize, usize),
        /// Past a leading closing bracket, with this many chars of the first `max` left.
        Closer(usize),
        /// Nothing more to read on this line.
        Done,
        /// A non-ASCII char in the leading whitespace: left to `leading_cols`.
        Slow,
    }
    let tab_width = tab_width.max(1);
    let mut out = Vec::with_capacity(rope.len_lines());
    let mut slow = vec![];
    let (mut at, mut head) = (At::Lead(0, 0), (None, false));
    for chunk in rope.chunks() {
        let bytes = chunk.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if matches!(at, At::Done | At::Slow) {
                // `i` is on a char boundary here.
                match chunk[i..].find('\n') {
                    Some(p) => i += p,
                    None => break,
                }
            }
            let b = bytes[i];
            match at {
                At::Lead(col, n) => {
                    let col = match b {
                        b'\t' => col + tab_width - col % tab_width,
                        b'\n' | b' ' | 0x0b..=0x0d => col + 1,
                        0x80.. => {
                            // Search on from the char's first byte.
                            at = At::Slow;
                            continue;
                        }
                        _ => {
                            head.0 = Some(col);
                            at = match b {
                                b'}' | b')' | b']' => At::Closer(max - n - 1),
                                _ => At::Done,
                            };
                            head.1 = at != At::Done;
                            i += 1;
                            continue;
                        }
                    };
                    at = At::Lead(col, n + 1);
                    if n + 1 == max {
                        head.0 = Some(col);
                        at = At::Done;
                    }
                }
                At::Closer(left) if b != b'\n' => {
                    // A UTF-8 continuation byte is not a char of its own.
                    if b & 0xc0 != 0x80 {
                        if left == 0 {
                            at = At::Done;
                        } else if matches!(b, b'{' | b'(' | b'[') {
                            head.1 = false;
                            at = At::Done;
                        } else {
                            at = At::Closer(left - 1);
                        }
                    }
                }
                _ => {}
            }
            if b == b'\n' {
                if at == At::Slow {
                    slow.push(out.len());
                }
                out.push(head);
                (at, head) = (At::Lead(0, 0), (None, false));
            }
            i += 1;
        }
    }
    if at == At::Slow {
        slow.push(out.len());
    }
    out.push(head);
    if out.len() != rope.len_lines() {
        return None;
    }
    for l in slow {
        let line = rope.line(l);
        let first: String = line.chars().take(max).collect();
        out[l] = (
            leading_cols(line.chars(), tab_width, max),
            is_closer(first.trim()),
        );
    }
    Some(out)
}

/// The folded regions of a document; folds may nest.
#[derive(Debug, Default)]
pub struct FoldSet {
    /// Sorted by start; at most one per start.
    folds: Vec<Region>,
    /// Hidden lines: the folds' hidden ranges merged, sorted and disjoint.
    hidden: Vec<Range<usize>>,
    /// Hidden lines before each range of `hidden`, then in all of them.
    skipped: Vec<usize>,
    /// Lines in the document the folds are for.
    lines: usize,
}

impl FoldSet {
    pub fn is_empty(&self) -> bool {
        self.folds.is_empty()
    }

    pub fn folds(&self) -> &[Region] {
        &self.folds
    }

    /// Set the document length the folds refer to (before the first fold, or after a reload).
    pub fn set_lines(&mut self, lines: usize) {
        self.lines = lines;
    }

    /// Fold `r`, replacing a fold with the same header.
    pub fn add(&mut self, r: Region) {
        match self.folds.binary_search_by_key(&r.start, |f| f.start) {
            Ok(i) => self.folds[i] = r,
            Err(i) => self.folds.insert(i, r),
        }
        self.rebuild();
    }

    /// Fold every region in `rs` (one sort, for folding a whole level).
    pub fn add_all(&mut self, rs: impl IntoIterator<Item = Region>) {
        // New regions first, so the stable sort and dedup keep them over old folds.
        self.folds.splice(0..0, rs);
        self.folds.sort_by_key(|f| f.start);
        self.folds.dedup_by_key(|f| f.start);
        self.rebuild();
    }

    /// Unfold the fold headed by `start`; false if there was none.
    pub fn remove(&mut self, start: usize) -> bool {
        let Ok(i) = self.folds.binary_search_by_key(&start, |f| f.start) else {
            return false;
        };
        self.folds.remove(i);
        self.rebuild();
        true
    }

    pub fn clear(&mut self) {
        self.folds.clear();
        self.rebuild();
    }

    /// The outermost fold hiding `line`, by its header.
    pub fn header_of(&self, line: usize) -> Option<usize> {
        self.folds
            .iter()
            .take_while(|f| f.start < line)
            .find(|f| line <= f.end)
            .map(|f| f.start)
    }

    fn rebuild(&mut self) {
        self.hidden.clear();
        for f in &self.folds {
            let r = f.start + 1..f.end + 1;
            match self.hidden.last_mut() {
                Some(h) if r.start <= h.end => h.end = h.end.max(r.end),
                _ => self.hidden.push(r),
            }
        }
        self.skipped.clear();
        let mut n = 0;
        for h in &self.hidden {
            self.skipped.push(n);
            n += h.len();
        }
        self.skipped.push(n);
    }

    /// The fold headed by `line`.
    pub fn at(&self, line: usize) -> Option<Region> {
        self.folds
            .binary_search_by_key(&line, |f| f.start)
            .ok()
            .map(|i| self.folds[i])
    }

    pub fn is_hidden(&self, line: usize) -> bool {
        self.next_visible(line) != line
    }

    /// Unfold every fold hiding `line`; the lowest header unfolded, if any.
    pub fn reveal(&mut self, line: usize) -> Option<usize> {
        if !self.is_hidden(line) {
            return None;
        }
        let low = self.header_of(line)?;
        self.folds.retain(|f| !(f.start < line && line <= f.end));
        self.rebuild();
        Some(low)
    }

    /// `!is_hidden(l)` for each line `l` of `lines`, in order: one search, then a walk.
    pub fn shown_in(&self, lines: Range<usize>) -> impl Iterator<Item = bool> + '_ {
        let mut i = self.hidden.partition_point(|h| h.end <= lines.start);
        lines.map(move |l| {
            while self.hidden.get(i).is_some_and(|h| h.end <= l) {
                i += 1;
            }
            !self.hidden.get(i).is_some_and(|h| h.start <= l)
        })
    }

    /// `line`, or the first line after the hidden stretch holding it.
    pub fn next_visible(&self, line: usize) -> usize {
        let i = self.hidden.partition_point(|h| h.end <= line);
        match self.hidden.get(i) {
            Some(h) if h.start <= line => h.end,
            _ => line,
        }
    }

    /// Lines not hidden before `line`: its row with every line one row.
    pub fn visible_index(&self, line: usize) -> usize {
        let i = self.hidden.partition_point(|h| h.end <= line);
        let inside = self
            .hidden
            .get(i)
            .map_or(0, |h| line.saturating_sub(h.start));
        line - self.skipped.get(i).copied().unwrap_or(0) - inside
    }

    /// The line `visible_index` gives `k` for.
    pub fn nth_visible(&self, k: usize) -> usize {
        // The ranges starting at or before visible line k, by binary search.
        let (mut lo, mut hi) = (0, self.hidden.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.hidden[mid].start - self.skipped[mid] <= k {
                true => lo = mid + 1,
                false => hi = mid,
            }
        }
        k + self.skipped.get(lo).copied().unwrap_or(0)
    }

    /// Hidden lines within `lines`.
    pub fn hidden_in(&self, lines: Range<usize>) -> usize {
        let i = self.hidden.partition_point(|h| h.end <= lines.start);
        self.hidden[i..]
            .iter()
            .take_while(|h| h.start < lines.end)
            .map(|h| h.end.min(lines.end) - h.start.max(lines.start))
            .sum()
    }

    /// Follow an edit known only as a span: lines from `first` on changed, the last `tail` lines
    /// did not, and the document is now `lines` long. See `map_edits`.
    pub fn map_edit(
        &mut self,
        first: usize,
        tail: usize,
        lines: usize,
        region_at: impl Fn(usize) -> Option<Region>,
    ) -> Option<usize> {
        let last = |n: usize| n.saturating_sub(tail + 1).max(first);
        let part = (first, last(self.lines), last(lines));
        self.map_edits(&[vec![part]], lines, region_at)
    }

    /// Follow edits, oldest first, leaving a document `lines` long. Each edit is its parts
    /// `(first, last, new_last)`: lines `first..=last` became `first..=new_last`, ascending,
    /// numbered as before that edit. Untouched folds shift; a fold a part touches is kept only
    /// if `region_at` its moved header gives a region ending where its end line went.
    /// Returns the lowest header of a touched fold (hidden lines may change from there).
    pub fn map_edits(
        &mut self,
        edits: &[Vec<(usize, usize, usize)>],
        lines: usize,
        region_at: impl Fn(usize) -> Option<Region>,
    ) -> Option<usize> {
        // Per fold: header, the lines its end may now be on, touched, closer.
        let mut v: Vec<(usize, usize, usize, bool, bool)> = (self.folds.iter())
            .map(|f| (f.start, f.end, f.end, false, f.closer))
            .collect();
        for parts in edits {
            // Line count change from the parts above each part, then from all of them.
            let mut before = Vec::with_capacity(parts.len() + 1);
            let mut d = 0isize;
            for p in parts {
                before.push(d);
                d += p.2 as isize - p.1 as isize;
            }
            before.push(d);
            // The part holding `line` (Ok) or the index of the first part below it (Err).
            let find = |line: usize| {
                let i = parts.partition_point(|p| p.1 < line);
                match parts.get(i) {
                    Some(p) if p.0 <= line => Ok(i),
                    _ => Err(i),
                }
            };
            let at = |i: usize, line: usize| line.saturating_add_signed(before[i]);
            for f in &mut v {
                let (Ok(i) | Err(i)) = find(f.0);
                f.3 |= parts.get(i).is_some_and(|p| p.0 <= f.2);
                f.0 = match find(f.0) {
                    // An edit starting on the header line keeps it there; one ending on it
                    // carries it with the lines below.
                    Ok(i) if parts[i].0 == f.0 => at(i, f.0),
                    Ok(i) => at(i, f.0 + parts[i].2)
                        .saturating_sub(parts[i].1)
                        .max(at(i, parts[i].0)),
                    Err(i) => at(i, f.0),
                };
                f.1 = match find(f.1) {
                    Ok(i) => at(i, parts[i].0),
                    Err(i) => at(i, f.1),
                };
                f.2 = match find(f.2) {
                    Ok(i) => at(i, parts[i].2),
                    Err(i) => at(i, f.2),
                };
            }
        }
        let mut low: Option<usize> = None;
        self.folds = (v.into_iter())
            .filter_map(|(start, lo, hi, touched, closer)| {
                if !touched {
                    return Some(Region {
                        start,
                        end: lo,
                        closer,
                    });
                }
                low = Some(low.map_or(start, |l| l.min(start)));
                region_at(start).filter(|r| (lo..=hi).contains(&r.end))
            })
            .collect();
        self.lines = lines;
        self.folds.sort_by_key(|f| f.start);
        self.folds.dedup_by_key(|f| f.start);
        self.rebuild();
        low
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::leading_cols;

    #[test]
    fn line_heads_match_reading_each_line() {
        let long = " ".repeat(398);
        for text in [
            String::new(),
            "a\n".into(),
            "  x\n\t y\n   \n\n\t\n z".into(),
            "\u{a0}\u{a0}a\n \u{3000}}\n é\n\r\n  \r\nq\n".into(),
            "}\n  });\n\t) {\n]é(\n})]\r\n} // (\n  }é\n)".into(),
            // Runs and closers reaching the limit, with and without the line break counted.
            format!("{long}\n{long} \n{long}  \n{long}x\n{long}\t\n{long}}}\n{long}}}{{\n"),
            format!(
                "}}{}(\n}}{}(\n}}{}(\n",
                "x".repeat(397),
                "x".repeat(398),
                "x".repeat(399)
            ),
            "x\n".repeat(5000) + "    deep\n" + &"\t".repeat(700),
        ] {
            let b = crate::buffer::Buffer::from_str(&text);
            let rope = b.rope();
            for (tab, max) in [(4, 400), (3, 2), (1, 400)] {
                let want: Vec<_> = (rope.lines().enumerate())
                    .map(|(i, l)| {
                        let first = b.line_prefix(i, max);
                        (leading_cols(l.chars(), tab, max), is_closer(first.trim()))
                    })
                    .collect();
                assert_eq!(line_heads(rope, tab, max), Some(want), "{text:?} {max}");
            }
        }
        // Other line breaks: left to the caller.
        assert_eq!(line_heads(&ropey::Rope::from_str("a\rb\n"), 4, 400), None);
        assert_eq!(
            line_heads(&ropey::Rope::from_str("a\u{2028}b"), 4, 400),
            None
        );
    }

    /// (lines, indent, closer) accessors over `text`.
    fn doc(
        text: &str,
    ) -> (
        usize,
        impl Fn(usize) -> Option<usize>,
        impl Fn(usize) -> bool,
    ) {
        let v: Vec<String> = text.split('\n').map(String::from).collect();
        let w = v.clone();
        (
            v.len(),
            move |l: usize| leading_cols(v[l].chars(), 4, 400),
            move |l: usize| is_closer(w[l].trim()),
        )
    }

    const RUST: &str =
        "fn a() {\n    let x = 1;\n\n    if x {\n        y();\n    }\n}\nfn b() {}\n";

    fn reg(start: usize, end: usize, closer: bool) -> Region {
        Region { start, end, closer }
    }

    #[test]
    fn indent_region_takes_blank_lines_and_the_closing_brace() {
        let (n, ind, cl) = doc(RUST);
        assert_eq!(region_at(0, n, &ind, &cl), Some(reg(0, 6, true)));
        assert_eq!(region_at(3, n, &ind, &cl), Some(reg(3, 5, true)));
        assert_eq!(region_at(1, n, &ind, &cl), None);
        assert_eq!(region_at(2, n, &ind, &cl), None); // blank
        assert_eq!(region_at(7, n, &ind, &cl), None);
        assert!(foldable(0, n, &ind) && foldable(3, n, &ind) && !foldable(1, n, &ind));
    }

    #[test]
    fn indent_region_without_brace_drops_trailing_blanks() {
        let (n, ind, cl) = doc("def f():\n    a\n\n    b\n\n\ndef g():\n    pass");
        assert_eq!(region_at(0, n, &ind, &cl), Some(reg(0, 3, false)));
        assert_eq!(region_at(6, n, &ind, &cl), Some(reg(6, 7, false)));
    }

    #[test]
    fn brace_line_that_opens_again_stays_out() {
        let (n, ind, cl) = doc("if a {\n    x\n} else {\n    y\n}");
        assert_eq!(region_at(0, n, &ind, &cl), Some(reg(0, 1, false)));
        assert_eq!(region_at(2, n, &ind, &cl), Some(reg(2, 4, true)));
        assert!(is_closer("});") && is_closer("]") && !is_closer("} else {") && !is_closer("x"));
    }

    #[test]
    fn enclosing_finds_the_innermost_region() {
        let (n, ind, cl) = doc(RUST);
        assert_eq!(enclosing(4, n, &ind, &cl), Some(reg(3, 5, true)));
        assert_eq!(enclosing(5, n, &ind, &cl), Some(reg(3, 5, true))); // its closing brace
        assert_eq!(enclosing(3, n, &ind, &cl), Some(reg(3, 5, true))); // a header
        assert_eq!(enclosing(1, n, &ind, &cl), Some(reg(0, 6, true)));
        assert_eq!(enclosing(2, n, &ind, &cl), Some(reg(0, 6, true))); // blank inside
        assert_eq!(enclosing(7, n, &ind, &cl), None);
    }

    #[test]
    fn regions_by_depth_match_region_at() {
        let (n, ind, cl) = doc(RUST);
        assert_eq!(regions_at_depth(0, n, &ind, &cl), vec![reg(0, 6, true)]);
        assert_eq!(regions_at_depth(1, n, &ind, &cl), vec![reg(3, 5, true)]);
        assert_eq!(regions_at_depth(2, n, &ind, &cl), vec![]);
        let (n, ind, cl) = doc("def f():\n    a\n\n    b\n\n\ndef g():\n    pass");
        assert_eq!(
            regions_at_depth(0, n, &ind, &cl),
            vec![reg(0, 3, false), reg(6, 7, false)]
        );
    }

    fn set(folds: &[Region], lines: usize) -> FoldSet {
        let mut s = FoldSet::default();
        s.set_lines(lines);
        for &f in folds {
            s.add(f);
        }
        s
    }

    #[test]
    fn fold_set_hides_nested_folds_and_unfolds() {
        let mut s = set(&[reg(3, 5, true), reg(0, 6, true)], 9);
        assert_eq!(s.folds(), &[reg(0, 6, true), reg(3, 5, true)]);
        assert!(!s.is_hidden(0) && (1..=6).all(|l| s.is_hidden(l)) && !s.is_hidden(7));
        assert_eq!(s.next_visible(2), 7);
        assert_eq!(s.next_visible(7), 7);
        assert_eq!(s.hidden_in(0..4), 3);
        assert!(s.remove(0));
        assert!(!s.remove(0));
        // The inner fold is still folded.
        assert!(!s.is_hidden(1) && s.is_hidden(4) && !s.is_hidden(6));
        assert_eq!(s.hidden_in(0..9), 2);
        s.add(reg(0, 6, true));
        assert_eq!(s.reveal(4), Some(0));
        assert!(s.is_empty());
        assert_eq!(s.reveal(4), None);
        s.add_all([reg(3, 5, false), reg(0, 6, true)]);
        s.add_all([reg(3, 4, true)]);
        assert_eq!(s.folds(), &[reg(0, 6, true), reg(3, 4, true)]);
    }

    #[test]
    fn visible_lines_count_past_folds() {
        // Lines 2-4 and 7-8 hidden.
        let s = set(&[reg(1, 4, true), reg(6, 8, true)], 12);
        let shown = [0, 1, 5, 6, 9, 10, 11];
        for (k, &l) in shown.iter().enumerate() {
            assert_eq!(s.visible_index(l), k);
            assert_eq!(s.nth_visible(k), l);
        }
        let none = set(&[], 3);
        assert_eq!((none.visible_index(2), none.nth_visible(2)), (2, 2));
    }

    #[test]
    fn visible_lines_are_cheap_on_110k_lines() {
        let folds: Vec<Region> = (0..27_500).map(|i| reg(i * 4, i * 4 + 3, true)).collect();
        let mut s = set(&[], 110_000);
        s.add_all(folds);
        let t = std::time::Instant::now();
        let mut sum = 0;
        for k in 0..10_000 {
            sum += s.visible_index(s.nth_visible(k * 2));
        }
        assert!(sum > 0);
        assert!(t.elapsed().as_millis() < 50, "{:?}", t.elapsed());
    }

    #[test]
    fn fold_set_follows_edits() {
        let folds = [reg(2, 4, false), reg(10, 12, false), reg(20, 25, true)];
        // Two lines inserted inside line 15: folds above stay, below shift.
        let mut s = set(&folds, 30);
        assert_eq!(s.map_edit(15, 14, 32, |_| None), None);
        assert_eq!(s.folds(), &[folds[0], folds[1], reg(22, 27, true)]);
        assert!(s.is_hidden(23) && !s.is_hidden(22));
        // Typing on header line 10 that keeps its region keeps the fold.
        let mut s = set(&folds, 30);
        let low = s.map_edit(10, 19, 30, |l| (l == 10).then_some(reg(10, 12, false)));
        assert_eq!(low, Some(10));
        assert_eq!(s.folds(), &folds);
        // A header edit that breaks the region drops the fold.
        let mut s = set(&folds, 30);
        s.map_edit(10, 19, 30, |_| None);
        assert_eq!(s.folds(), &[folds[0], folds[2]]);
        // A line added inside fold 20..25 (say by replace-all): the region grows by one.
        let mut s = set(&folds, 30);
        let low = s.map_edit(22, 7, 31, |l| (l == 20).then_some(reg(20, 26, true)));
        assert_eq!(low, Some(20));
        assert_eq!(s.folds(), &[folds[0], folds[1], reg(20, 26, true)]);
        // Deleting line 9 with its newline reaches the start of header line 10, which moves up.
        let mut s = set(&folds, 30);
        s.map_edit(9, 19, 29, |l| (l == 9).then_some(reg(9, 11, false)));
        assert_eq!(s.folds(), &[folds[0], reg(9, 11, false), reg(19, 24, true)]);
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;
    use crate::buffer::{Buffer, Selection};
    use crate::display::leading_cols;

    fn text_of(b: &Buffer, l: usize) -> String {
        b.line_text(l).trim_end_matches('\n').to_string()
    }

    fn region_of(b: &Buffer, line: usize) -> Option<Region> {
        region_at(
            line,
            b.len_lines(),
            |l| leading_cols(text_of(b, l).chars(), 4, 400),
            |l| is_closer(text_of(b, l).trim()),
        )
    }

    /// What `Editor::sync_edits` does with the buffer's edit tracking.
    fn sync(b: &mut Buffer, s: &mut FoldSet) {
        let edits = b.take_line_edits().unwrap();
        s.map_edits(&edits, b.len_lines(), |l| region_of(b, l));
    }

    fn folded(b: &Buffer, header: usize) -> FoldSet {
        let mut s = FoldSet::default();
        s.set_lines(b.len_lines());
        s.add(region_of(b, header).unwrap());
        s
    }

    const DOC: &str = "a\nfn f() {\n    x\n}\nb";

    fn fold_1_3() -> [Region; 1] {
        [Region {
            start: 1,
            end: 3,
            closer: true,
        }]
    }

    #[test]
    fn review_multi_cursor_typing_around_a_fold_keeps_it() {
        let mut b = Buffer::from_str(DOC);
        let mut s = folded(&b, 1);
        // Carets at the end of line 0 and of line 4, both visible.
        let (e0, e4) = (b.line_end(0), b.line_end(4));
        b.select_ranges(&[e0..e0, e4..e4]);
        b.insert("z");
        sync(&mut b, &mut s);
        assert_eq!(s.folds(), &fold_1_3());
        // Undo, then a newline typed on both lines in one go (two edits in one sync).
        b.undo();
        sync(&mut b, &mut s);
        assert_eq!(s.folds(), &fold_1_3());
        b.insert("\n");
        b.insert("q");
        sync(&mut b, &mut s);
        let moved = Region {
            start: 2,
            end: 4,
            closer: true,
        };
        assert_eq!(s.folds(), &[moved]);
    }

    #[test]
    fn two_breaks_added_on_a_fold_end_line_keep_the_fold() {
        let mut b = Buffer::from_str("def f():\n    g(x, y, z)\nb");
        let mut s = folded(&b, 0);
        b.set_selection(Selection::caret(0));
        let t = b.text();
        let hits: Vec<usize> = t.match_indices(", ").map(|(i, _)| i).collect();
        let edits = hits
            .iter()
            .map(|&i| (i..i + 2, ",\n      ".to_string()))
            .collect();
        b.replace_keeping_selections(edits);
        sync(&mut b, &mut s);
        assert_eq!(
            s.folds(),
            &[Region {
                start: 0,
                end: 3,
                closer: false
            }]
        );
    }

    #[test]
    fn review_save_tidy_around_a_fold_keeps_it() {
        let mut b = Buffer::from_str("a \nfn f() {\n    x\n}\nb ");
        let mut s = folded(&b, 1);
        b.set_selection(Selection::caret(0));
        let (e0, e4) = (b.line_end(0), b.line_end(4));
        // trim_trailing_white_space_on_save on lines 0 and 4
        b.replace_keeping_selections(vec![
            (e0 - 1..e0, String::new()),
            (e4 - 1..e4, String::new()),
        ]);
        sync(&mut b, &mut s);
        assert_eq!(s.folds(), &fold_1_3());
    }

    #[test]
    fn review_newline_at_eof_keeps_a_fold_reaching_the_end() {
        let mut b = Buffer::from_str("def f():\n    a\n    b");
        let mut s = folded(&b, 0);
        b.set_selection(Selection::caret(0));
        let n = b.len_chars();
        // ensure_newline_at_eof_on_save
        b.replace_keeping_selections(vec![(n..n, "\n".into())]);
        sync(&mut b, &mut s);
        let want = Region {
            start: 0,
            end: 2,
            closer: false,
        };
        assert_eq!(s.folds(), &[want]);
    }
}
