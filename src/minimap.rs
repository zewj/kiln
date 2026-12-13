//! Minimap geometry: which lines to draw, where the viewport thumb sits, and how clicks and
//! drags map back to editor scroll. Pixels as f32, minimap y starts at 0 at its top. No UI code.

use std::ops::Range;

/// Minimap pixels per text line.
pub const MINI_LH: f32 = 2.0;
/// Minimap pixels per text column.
pub const MINI_CHAR_W: f32 = 1.0;

const TAB: usize = 4;

#[derive(Clone, Copy)]
pub struct Minimap {
    pub total_lines: usize,
    pub lh: f32,
    pub view_h: f32,
    pub mini_h: f32,
    /// `scroll_past_end`: the last line can scroll to the top, not just the bottom.
    pub past_end: bool,
}

impl Minimap {
    /// Editor max scroll: the last line can reach the top of the viewport, or the bottom
    /// without `past_end`.
    fn max_scroll(&self) -> f32 {
        if self.past_end {
            (self.lh * self.total_lines.saturating_sub(1) as f32).max(0.)
        } else {
            (self.lh * self.total_lines as f32 - self.view_h).max(0.)
        }
    }

    /// Scroll position as 0..=1 of max scroll.
    fn frac(&self, scroll_y: f32) -> f32 {
        let max = self.max_scroll();
        if max > 0. {
            (scroll_y / max).clamp(0., 1.)
        } else {
            0.
        }
    }

    fn thumb_h(&self) -> f32 {
        let h = if self.lh > 0. {
            self.view_h / self.lh * MINI_LH
        } else {
            0.
        };
        h.clamp(0., self.mini_h.max(0.))
    }

    /// Minimap y of the top line in view at max scroll.
    fn span(&self) -> f32 {
        if self.lh > 0. {
            self.max_scroll() / self.lh * MINI_LH
        } else {
            self.total_lines.saturating_sub(1) as f32 * MINI_LH
        }
    }

    /// How far the thumb top travels from scroll 0 to max scroll.
    fn travel(&self) -> f32 {
        self.span().min(self.mini_h - self.thumb_h()).max(0.)
    }

    /// How far the minimap content is scrolled up. Chosen so the thumb top (frac * travel)
    /// always equals the minimap y of the top visible line minus this offset.
    pub fn offset(&self, scroll_y: f32) -> f32 {
        let full = self.span();
        let room = (self.mini_h - self.thumb_h()).max(0.);
        (self.frac(scroll_y) * (full - room)).max(0.)
    }

    pub fn visible_lines(&self, scroll_y: f32) -> Range<usize> {
        let off = self.offset(scroll_y);
        let end = (((off + self.mini_h.max(0.)) / MINI_LH).ceil() as usize).min(self.total_lines);
        let start = ((off / MINI_LH).floor() as usize).min(end);
        start..end
    }

    /// (top, height) of the viewport highlight in minimap coordinates.
    pub fn thumb(&self, scroll_y: f32) -> (f32, f32) {
        (self.frac(scroll_y) * self.travel(), self.thumb_h())
    }

    /// Scroll that centers the viewport on the line under minimap y.
    pub fn scroll_for_click(&self, y: f32, scroll_y: f32) -> f32 {
        let line = (y + self.offset(scroll_y)) / MINI_LH;
        (line * self.lh - self.view_h / 2.).clamp(0., self.max_scroll())
    }

    /// Scroll after dragging the thumb by dy minimap pixels from where it was at start_scroll.
    pub fn scroll_for_drag(&self, start_scroll: f32, dy: f32) -> f32 {
        let max = self.max_scroll();
        let travel = self.travel();
        let s = if travel > 0. {
            start_scroll + dy * max / travel
        } else {
            start_scroll
        };
        s.clamp(0., max)
    }
}

/// `blocks` coloured by the span (byte_len, colour) under each run's start; `fg` without spans.
pub fn colored_blocks<C: Copy>(
    text: &str,
    spans: Option<&[(usize, C)]>,
    fg: C,
    max: usize,
) -> Vec<(usize, usize, C)> {
    // shortcut: tab-expanded columns are read as char indices, so colours drift after a tab;
    // map through display::expand if that shows at minimap scale.
    blocks(text, max)
        .into_iter()
        .map(|(col, len)| {
            let byte = text.char_indices().nth(col).map_or(text.len(), |(b, _)| b);
            let mut end = 0;
            let color = spans
                .and_then(|sp| {
                    sp.iter().find(|(n, _)| {
                        end += n;
                        end > byte
                    })
                })
                .map_or(fg, |&(_, c)| c);
            (col, len, color)
        })
        .collect()
}

/// (start_col, len) runs of non-whitespace chars; tabs advance to the next multiple of 4.
/// Columns at or past max_chars are dropped, and scanning stops there.
pub fn blocks(line: &str, max_chars: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut run: Option<usize> = None;
    let mut col = 0;
    for c in line.chars() {
        if col >= max_chars {
            break;
        }
        if c.is_whitespace() {
            if let Some(start) = run.take() {
                out.push((start, col - start));
            }
            col = if c == '\t' {
                (col / TAB + 1) * TAB
            } else {
                col + 1
            };
        } else {
            run.get_or_insert(col);
            col += 1;
        }
    }
    if let Some(start) = run {
        out.push((start, col.min(max_chars) - start));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colored_blocks_takes_span_colour_under_each_run() {
        let spans = [(4, 'r'), (4, 'b')];
        let got = colored_blocks("abc defg", Some(&spans), 'x', 100);
        assert_eq!(got, vec![(0, 3, 'r'), (4, 4, 'b')]);
        assert_eq!(colored_blocks("ab", None, 'x', 100), vec![(0, 2, 'x')]);
    }

    #[test]
    fn colored_blocks_counts_spans_in_bytes() {
        // "\u{e9}" is 2 bytes; the second span starts at char 2 ("b").
        let spans = [(3, 'r'), (2, 'b')];
        let got = colored_blocks("\u{e9}a bc", Some(&spans), 'x', 100);
        assert_eq!(got, vec![(0, 2, 'r'), (3, 2, 'b')]);
    }

    const LH: f32 = 20.;

    fn map(total_lines: usize) -> Minimap {
        // viewport shows 30 lines -> thumb 60 minimap px; minimap 400 px tall (200 lines)
        Minimap {
            total_lines,
            lh: LH,
            view_h: 600.,
            mini_h: 400.,
            past_end: true,
        }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn without_past_end_the_thumb_follows_the_view_to_the_last_line() {
        let m = Minimap {
            past_end: false,
            ..map(1000)
        };
        let max = m.max_scroll();
        for scroll in [0., max / 3., max] {
            let (top, h) = m.thumb(scroll);
            let top_line_y = scroll / LH * MINI_LH;
            assert!(close(top, top_line_y - m.offset(scroll)), "{scroll}");
            assert!(
                close(top + h, top_line_y + h - m.offset(scroll)),
                "{scroll}"
            );
        }
        // At the end the thumb's bottom is the last line's bottom, at the minimap's bottom.
        let (top, h) = m.thumb(max);
        assert!(close(top + h, 1000. * MINI_LH - m.offset(max)));
        assert!(close(top + h, 400.));
    }

    #[test]
    fn tiny_file_fits_without_offset() {
        let m = map(10);
        assert_eq!(m.offset(0.), 0.);
        assert_eq!(m.offset(m.max_scroll()), 0.);
        assert_eq!(m.visible_lines(0.), 0..10);
        assert_eq!(m.visible_lines(m.max_scroll()), 0..10);
    }

    #[test]
    fn tiny_file_thumb_tracks_lines_exactly() {
        let m = map(10);
        let (top, h) = m.thumb(5. * LH);
        assert!(close(top, 5. * MINI_LH), "top {top}");
        assert!(close(h, 60.));
    }

    #[test]
    fn huge_file_offset_scrolls_proportionally() {
        let m = map(100_000);
        assert_eq!(m.offset(0.), 0.);
        // last line top minus the thumb's room (400 - 60): the thumb ends on the last line
        let span = 99_999. * MINI_LH - 340.;
        assert!(close(m.offset(m.max_scroll()), span));
        let half = m.offset(m.max_scroll() / 2.);
        assert!(close(half, span / 2.), "half {half}");
    }

    #[test]
    fn huge_file_visible_lines_fill_minimap() {
        let m = map(100_000);
        assert_eq!(m.visible_lines(0.), 0..200);
        // at max scroll the file ends inside the minimap, like the editor's overscroll
        assert_eq!(m.visible_lines(m.max_scroll()), 99_829..100_000);
        let mid = m.visible_lines(m.max_scroll() / 2.);
        assert!(
            mid.end - mid.start >= 200 && mid.end - mid.start <= 201,
            "{mid:?}"
        );
    }

    #[test]
    fn huge_file_thumb_stays_inside() {
        let m = map(100_000);
        for i in 0..=100 {
            let s = m.max_scroll() * i as f32 / 100.;
            let (top, h) = m.thumb(s);
            assert!(
                top >= 0. && top + h <= m.mini_h + 1e-3,
                "scroll {s}: top {top} h {h}"
            );
        }
        let (top, h) = m.thumb(m.max_scroll());
        assert!(close(top + h, m.mini_h), "bottom at max scroll: {top} {h}");
    }

    #[test]
    fn thumb_sits_on_the_lines_it_marks() {
        for (n, tol) in [(1000, 1e-3), (100_000, 0.1)] {
            let m = map(n);
            for i in 0..=200 {
                let s = m.max_scroll() * i as f32 / 200.;
                let (top, h) = m.thumb(s);
                let line_y = s / LH * MINI_LH;
                assert!(
                    (top - (line_y - m.offset(s))).abs() < tol,
                    "{n} lines, scroll {s}: top {top} vs {}",
                    line_y - m.offset(s)
                );
                assert!(top >= 0. && top + h <= m.mini_h + 1e-3, "{n}: {top} {h}");
                // dragging by dy moves the thumb top by dy
                let dy = if top + 37. + h <= m.mini_h { 37. } else { -37. };
                let (top2, _) = m.thumb(m.scroll_for_drag(s, dy));
                assert!((top2 - top - dy).abs() < 0.05, "{n}: {top} -> {top2}");
            }
        }
    }

    #[test]
    fn click_on_thumb_center_keeps_scroll() {
        for n in [1000, 100_000] {
            let m = map(n);
            for i in 1..10 {
                let s = m.max_scroll() * i as f32 / 10.;
                let (top, h) = m.thumb(s);
                let c = m.scroll_for_click(top + h / 2., s);
                assert!((c - s).abs() < 2., "{n}: {s} -> {c}");
            }
        }
    }

    #[test]
    fn thumb_height_clamped_to_minimap() {
        let m = Minimap {
            total_lines: 1000,
            lh: LH,
            view_h: 10_000.,
            mini_h: 400.,
            past_end: true,
        };
        let (top, h) = m.thumb(0.);
        assert_eq!(h, 400.);
        assert_eq!(top, 0.);
    }

    #[test]
    fn click_centers_viewport_on_line() {
        let m = map(1000);
        // y=200 at scroll 0 -> line 100; centered: 100*20 - 300
        assert!(close(m.scroll_for_click(200., 0.), 100. * LH - 300.));
    }

    #[test]
    fn click_at_top_and_bottom_clamps() {
        let m = map(100_000);
        assert_eq!(m.scroll_for_click(0., 0.), 0.);
        assert_eq!(m.scroll_for_click(-50., 0.), 0.);
        let t = map(10);
        assert_eq!(t.scroll_for_click(t.mini_h, 0.), t.max_scroll());
        let max = m.max_scroll();
        // bottom edge at max scroll lies past the end of the file
        assert_eq!(m.scroll_for_click(m.mini_h, max), max);
        assert_eq!(m.scroll_for_click(1e9, max), max);
    }

    #[test]
    fn drag_thumb_to_bottom_reaches_max_scroll() {
        for n in [10, 1000, 100_000] {
            let m = map(n);
            let (top, h) = m.thumb(0.);
            let s = m.scroll_for_drag(0., m.mini_h - h - top);
            assert!(
                close(s, m.max_scroll()),
                "{n} lines: {s} vs {}",
                m.max_scroll()
            );
            assert_eq!(m.scroll_for_drag(0., 1e9), m.max_scroll());
            assert_eq!(m.scroll_for_drag(m.max_scroll(), -1e9), 0.);
        }
    }

    #[test]
    fn drag_round_trip_follows_pointer() {
        let m = map(100_000);
        let start = m.max_scroll() / 4.;
        let (top0, _) = m.thumb(start);
        let s = m.scroll_for_drag(start, 37.);
        let (top1, _) = m.thumb(s);
        assert!((top1 - top0 - 37.).abs() < 0.05, "{top0} -> {top1}");
    }

    #[test]
    fn zero_and_one_line_are_safe() {
        for n in [0, 1] {
            let m = map(n);
            assert_eq!(m.max_scroll(), 0.);
            assert_eq!(m.offset(0.), 0.);
            assert_eq!(m.visible_lines(0.), 0..n);
            let (top, h) = m.thumb(0.);
            assert_eq!(top, 0.);
            assert!(h.is_finite());
            assert_eq!(m.scroll_for_click(100., 0.), 0.);
            assert_eq!(m.scroll_for_drag(0., 50.), 0.);
        }
    }

    #[test]
    fn degenerate_sizes_do_not_panic_or_nan() {
        let cases = [
            Minimap {
                total_lines: 50,
                lh: 0.,
                view_h: 600.,
                mini_h: 400.,
                past_end: true,
            },
            Minimap {
                total_lines: 50,
                lh: LH,
                view_h: 600.,
                mini_h: 0.,
                past_end: true,
            },
            Minimap {
                total_lines: 50,
                lh: LH,
                view_h: 0.,
                mini_h: 400.,
                past_end: true,
            },
        ];
        for m in cases {
            let (top, h) = m.thumb(100.);
            assert!(top.is_finite() && h.is_finite());
            assert!(m.offset(100.).is_finite());
            assert!(m.scroll_for_click(10., 100.).is_finite());
            assert!(m.scroll_for_drag(100., 10.).is_finite());
            let r = m.visible_lines(100.);
            assert!(r.start <= r.end && r.end <= 50);
        }
    }

    #[test]
    fn blocks_splits_words() {
        assert_eq!(
            blocks("let x = 1;", 100),
            vec![(0, 3), (4, 1), (6, 1), (8, 2)]
        );
        assert_eq!(blocks("", 100), vec![]);
        assert_eq!(blocks("    ", 100), vec![]);
    }

    #[test]
    fn blocks_leading_indent_and_tabs() {
        assert_eq!(blocks("    fn", 100), vec![(4, 2)]);
        assert_eq!(blocks("\tfn", 100), vec![(4, 2)]);
        assert_eq!(blocks("ab\tc", 100), vec![(0, 2), (4, 1)]);
        assert_eq!(blocks("abcd\tc", 100), vec![(0, 4), (8, 1)]);
        assert_eq!(blocks("\t\tx", 100), vec![(8, 1)]);
    }

    #[test]
    fn blocks_count_chars_not_bytes() {
        // "\u{e9}t\u{e9} \u{4e16}\u{754c}" = 3 chars, space, 2 chars
        assert_eq!(
            blocks("\u{e9}t\u{e9} \u{4e16}\u{754c}", 100),
            vec![(0, 3), (4, 2)]
        );
    }

    #[test]
    fn blocks_capped_at_max_chars() {
        assert_eq!(blocks("abcdef ghi", 4), vec![(0, 4)]);
        assert_eq!(blocks("ab cdef", 5), vec![(0, 2), (3, 2)]);
        assert_eq!(blocks("ab    cd", 4), vec![(0, 2)]);
        assert_eq!(blocks("\t\tx", 6), vec![]);
        assert_eq!(blocks("abc", 0), vec![]);
    }
}
