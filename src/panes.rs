//! Editor groups laid out the way Sublime's View > Layout does, independent of GPUI.

use crate::tabs::Tabs;
use serde::{Deserialize, Serialize};

pub const MAX_PANES: usize = 4;
pub const MIN_PANE_PX: f32 = 120.;

/// Sublime's layout: column and row boundaries as fractions from 0 to 1, and per group the
/// boundary indices `[x0, y0, x1, y1]` of its cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub cols: Vec<f32>,
    pub rows: Vec<f32>,
    pub cells: Vec<[usize; 4]>,
}

fn even(n: usize) -> Vec<f32> {
    (0..=n).map(|i| i as f32 / n as f32).collect()
}

impl Layout {
    pub fn columns(n: usize) -> Self {
        Self {
            cols: even(n),
            rows: even(1),
            cells: (0..n).map(|i| [i, 0, i + 1, 1]).collect(),
        }
    }

    pub fn rows(n: usize) -> Self {
        Self {
            cols: even(1),
            rows: even(n),
            cells: (0..n).map(|i| [0, i, 1, i + 1]).collect(),
        }
    }

    pub fn grid() -> Self {
        Self {
            cols: even(2),
            rows: even(2),
            cells: vec![[0, 0, 1, 1], [1, 0, 2, 1], [0, 1, 1, 2], [1, 1, 2, 2]],
        }
    }

    /// Fit to use: fractions finite and rising strictly from 0 to 1, and 1..=`MAX_PANES` cells
    /// that are non-empty, inside them and don't overlap.
    pub fn is_valid(&self) -> bool {
        let fracs = |f: &[f32]| {
            f.len() >= 2
                && f[0] == 0.0
                && f[f.len() - 1] == 1.0
                && f.windows(2).all(|w| w[0] < w[1])
        };
        let (nc, nr) = (self.cols.len(), self.rows.len());
        fracs(&self.cols)
            && fracs(&self.rows)
            && (1..=MAX_PANES).contains(&self.cells.len())
            && (self.cells.iter()).all(|&[x0, y0, x1, y1]| x0 < x1 && y0 < y1 && x1 < nc && y1 < nr)
            && (self.cells.iter().enumerate()).all(|(i, a)| {
                self.cells[i + 1..]
                    .iter()
                    .all(|b| a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1])
            })
    }

    /// `[x, y, w, h]` per cell in a `w` by `h` area, with `divider` px between neighbours.
    pub fn rects(&self, w: f32, h: f32, divider: f32) -> Vec<[f32; 4]> {
        let half = divider / 2.0;
        // (start, length) of the span between boundaries `a` and `b`, inset by half a divider
        // on inner boundaries.
        let span = |f: &[f32], a: usize, b: usize, size: f32| {
            let start = f[a] * size + if a > 0 { half } else { 0.0 };
            let end = f[b] * size - if b + 1 < f.len() { half } else { 0.0 };
            (start, (end - start).max(0.0))
        };
        (self.cells.iter())
            .map(|&[x0, y0, x1, y1]| {
                let (x, cw) = span(&self.cols, x0, x1, w);
                let (y, ch) = span(&self.rows, y0, y1, h);
                [x, y, cw, ch]
            })
            .collect()
    }

    /// Puts boundary `i` of `cols` (`vertical`) or `rows` at `frac`, keeping the groups on both
    /// sides at least `MIN_PANE_PX` of `size` px. An undersized side may grow, never shrink.
    pub fn drag(&mut self, vertical: bool, i: usize, frac: f32, size: f32) {
        let f = if vertical {
            &mut self.cols
        } else {
            &mut self.rows
        };
        if i == 0 || i + 1 >= f.len() || size.is_nan() || size <= 0.0 || !frac.is_finite() {
            return;
        }
        let (cur, min) = (f[i], MIN_PANE_PX / size);
        // lo <= cur <= hi, so clamp never panics and the boundaries stay rising.
        let lo = (f[i - 1] + min).min(cur);
        let hi = (f[i + 1] - min).max(cur);
        f[i] = frac.clamp(lo, hi);
    }

    /// The layout moving a tab to group `n` (0-based) creates: `n + 1` groups along the current
    /// axis, or None when this one already has group `n` or `n` is past `MAX_PANES`.
    pub fn grown(&self, n: usize) -> Option<Layout> {
        if n >= MAX_PANES || n < self.cells.len() {
            return None;
        }
        let stacked = self.cols.len() == 2 && self.rows.len() > 2;
        Some(match stacked && n < 3 {
            true => Layout::rows(n + 1),
            false => Layout::columns(n + 1),
        })
    }
}

pub struct Panes<T> {
    items: Vec<T>,
    layout: Layout,
    focused: usize,
}

impl<T> Panes<T> {
    pub fn new(first: T) -> Self {
        Self {
            items: vec![first],
            layout: Layout::columns(1),
            focused: 0,
        }
    }

    /// Inserts `item` right of the focused group, halving its width, and focuses it. Returns the
    /// new index, or `None` at `MAX_PANES`, in a layout with more than one row, or when either
    /// half would be under `MIN_PANE_PX` of `width` (then nothing changes and `item` is dropped).
    pub fn split(&mut self, item: T, width: f32) -> Option<usize> {
        let (f, l) = (self.focused, &mut self.layout);
        let [x0, _, x1, _] = l.cells[f];
        let half = (l.cols[x1] - l.cols[x0]) / 2.0;
        if self.items.len() >= MAX_PANES || l.rows.len() != 2 || half * width < MIN_PANE_PX {
            return None;
        }
        // Rebuild the boundaries from the cells' edges, so a cell spanning several columns (a
        // restored layout) splits at its middle without leaving a duplicate boundary.
        let mut spans: Vec<(f32, f32)> = (l.cells.iter())
            .map(|&[a, _, b, _]| (l.cols[a], l.cols[b]))
            .collect();
        let (a, b) = spans[f];
        spans[f] = (a, a + half);
        spans.insert(f + 1, (a + half, b));
        let mut cols: Vec<f32> = spans.iter().flat_map(|&(a, b)| [a, b]).collect();
        cols.extend([0.0, 1.0]);
        cols.sort_by(f32::total_cmp);
        cols.dedup();
        let at = |x: f32| cols.iter().position(|&c| c == x).unwrap_or(0);
        l.cells = spans.iter().map(|&(a, b)| [at(a), 0, at(b), 1]).collect();
        l.cols = cols;
        self.items.insert(f + 1, item);
        self.focused = f + 1;
        Some(f + 1)
    }

    /// Switches to `layout`: groups past its cells are taken out and returned in order, missing
    /// ones are made by `make`. Focus stays on its group, or the last one if that went.
    pub fn set_layout(&mut self, layout: Layout, make: impl FnMut() -> T) -> Vec<T> {
        let n = layout.cells.len();
        let gone = self.items.split_off(n.min(self.items.len()));
        self.items.resize_with(n, make);
        self.layout = layout;
        self.focused = self.focused.min(n - 1);
        gone
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub fn drag(&mut self, vertical: bool, i: usize, frac: f32, size: f32) {
        self.layout.drag(vertical, i, frac, size);
    }

    pub fn focus(&mut self, i: usize) {
        self.focused = i.min(self.items.len() - 1);
    }

    pub fn focused(&self) -> usize {
        self.focused
    }

    pub fn focused_item(&self) -> &T {
        &self.items[self.focused]
    }

    pub fn focused_item_mut(&mut self) -> &mut T {
        &mut self.items[self.focused]
    }

    pub fn items(&self) -> &[T] {
        &self.items
    }

    pub fn get(&self, i: usize) -> Option<&T> {
        self.items.get(i)
    }

    pub fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        self.items.get_mut(i)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[allow(dead_code)] // pairs with len(); panes are never empty
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

impl<T> Panes<Tabs<T>> {
    /// Switches to `layout` the way Sublime does: the tabs of groups it drops move, in order, to
    /// the end of its last group. A dropped group holding only a stand-in tab (`placeholder`)
    /// moves nothing, and a stand-in alone in the last group gives way to arriving tabs.
    pub fn relayout(&mut self, layout: Layout, placeholder: impl Fn(&T) -> bool) {
        let gone = self.set_layout(layout, Tabs::default);
        let last = self.items.len() - 1;
        for mut tabs in gone {
            if matches!(tabs.items(), [t] if placeholder(t)) {
                continue;
            }
            if !tabs.items().is_empty() {
                self.take_placeholder(last, &placeholder);
            }
            while let Some(t) = tabs.close(0) {
                self.items[last].insert(usize::MAX, t);
            }
        }
    }

    /// Takes out group `g`'s tab if it is its only one and a stand-in, to make room for a real one.
    pub fn take_placeholder(&mut self, g: usize, placeholder: impl Fn(&T) -> bool) -> Option<T> {
        let tabs = self.items.get_mut(g)?;
        match tabs.items() {
            [t] if placeholder(t) => tabs.close(0),
            _ => None,
        }
    }

    /// Moves tab `i` of group `from` to index `at` of group `to` (its end when None), makes it
    /// active there and focuses `to`. False, and nothing changes, for a bad group or tab.
    pub fn move_tab(&mut self, from: usize, i: usize, to: usize, at: Option<usize>) -> bool {
        let at = at.unwrap_or(usize::MAX);
        if to >= self.items.len() || self.items.get(from).is_none_or(|t| i >= t.items().len()) {
            return false;
        }
        if from == to {
            let tabs = &mut self.items[to];
            let at = at.min(tabs.items().len() - 1);
            tabs.move_tab(i, at);
            tabs.set_active(at);
        } else if let Some(item) = self.items[from].close(i) {
            self.items[to].insert(at, item);
        }
        self.focused = to;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review 7: `is_valid` lets a hand-edited session put two groups in one cell; the later
    /// group hides the other's tabs.
    #[test]
    fn review7_is_valid_rejects_overlapping_cells() {
        let l = Layout {
            cells: vec![[0, 0, 1, 1], [0, 0, 1, 1]],
            ..Layout::columns(1)
        };
        assert!(!l.is_valid(), "{l:?}");
    }

    /// Review 7: a restored one-row layout whose cell spans two columns passes `is_valid`, and
    /// splitting it inserts a duplicate boundary: a zero-width group and an invalid layout.
    #[test]
    fn review7_split_of_a_spanning_cell_stays_valid() {
        let l = Layout {
            cols: vec![0.0, 0.5, 1.0],
            rows: vec![0.0, 1.0],
            cells: vec![[0, 0, 2, 1]],
        };
        assert!(l.is_valid());
        let mut p = Panes::new('a');
        p.set_layout(l, || 'x');
        p.split('b', W);
        assert_sane(&p);
    }

    const W: f32 = 1000.0;

    /// Widths of a one-row layout's cells, as fractions.
    fn widths<T>(p: &Panes<T>) -> Vec<f32> {
        let c = &p.layout.cols;
        p.layout.cells.iter().map(|k| c[k[2]] - c[k[0]]).collect()
    }

    fn assert_sane<T>(p: &Panes<T>) {
        assert!(p.layout.is_valid(), "{:?}", p.layout);
        assert_eq!(p.layout.cells.len(), p.items.len());
        assert!(p.focused < p.items.len());
    }

    /// Three panes 'a' 'b' 'c' with widths 0.5 0.25 0.25.
    fn abc() -> Panes<char> {
        let mut p = Panes::new('a');
        p.split('b', W);
        p.split('c', W);
        p
    }

    #[test]
    fn presets_are_valid_and_even() {
        for l in [
            Layout::columns(1),
            Layout::columns(4),
            Layout::rows(3),
            Layout::grid(),
        ] {
            assert!(l.is_valid(), "{l:?}");
        }
        assert_eq!(Layout::columns(4).cols, vec![0.0, 0.25, 0.5, 0.75, 1.0]);
        assert_eq!(Layout::rows(2).rows, vec![0.0, 0.5, 1.0]);
        assert_eq!(Layout::grid().cells.len(), 4);
    }

    #[test]
    fn invalid_layouts_are_caught() {
        let bad = |f: fn(&mut Layout)| {
            let mut l = Layout::grid();
            f(&mut l);
            assert!(!l.is_valid(), "{l:?}");
        };
        bad(|l| l.cols = vec![0.0, 1.0, 0.5]);
        bad(|l| l.cols = vec![0.0, 0.5]);
        bad(|l| l.rows = vec![0.0, f32::NAN, 1.0]);
        bad(|l| l.rows = vec![0.0]);
        bad(|l| l.cells.push([0, 0, 3, 1]));
        bad(|l| l.cells[0] = [1, 0, 1, 1]);
        bad(|l| l.cells.clear());
        bad(|l| {
            l.cells.push([0, 0, 1, 1]);
        });
    }

    #[test]
    fn rects_of_columns_leave_dividers_and_fill_the_area() {
        let r = Layout::columns(2).rects(404.0, 300.0, 4.0);
        assert_eq!(
            r,
            vec![[0.0, 0.0, 200.0, 300.0], [204.0, 0.0, 200.0, 300.0]]
        );
    }

    #[test]
    fn rects_of_grid_and_rows() {
        let r = Layout::grid().rects(204.0, 104.0, 4.0);
        assert_eq!(r[0], [0.0, 0.0, 100.0, 50.0]);
        assert_eq!(r[1], [104.0, 0.0, 100.0, 50.0]);
        assert_eq!(r[2], [0.0, 54.0, 100.0, 50.0]);
        assert_eq!(r[3], [104.0, 54.0, 100.0, 50.0]);
        let r = Layout::rows(3).rects(90.0, 300.0, 0.0);
        assert_eq!(r[1], [0.0, 100.0, 90.0, 100.0]);
    }

    #[test]
    fn rects_never_go_negative_in_a_tiny_area() {
        for (w, h) in [(0.0, 0.0), (2.0, 1.0), (5.0, 9.0)] {
            for r in Layout::grid().rects(w, h, 4.0) {
                assert!(r[2] >= 0.0 && r[3] >= 0.0, "{w}x{h}: {r:?}");
            }
        }
    }

    #[test]
    fn rects_with_unit_size_are_the_fractions() {
        let mut l = Layout::columns(3);
        l.cols = vec![0.0, 0.2, 0.7, 1.0];
        let r = l.rects(1.0, 1.0, 0.0);
        assert!((r[1][0] - 0.2).abs() < 1e-6 && (r[1][2] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn drag_sets_the_boundary_and_clamps_at_min_size() {
        let mut l = Layout::columns(2);
        l.drag(true, 1, 0.3, W);
        assert_eq!(l.cols[1], 0.3);
        l.drag(true, 1, 0.99, W);
        assert!((l.cols[1] - (1.0 - MIN_PANE_PX / W)).abs() < 1e-6);
        l.drag(true, 1, -5.0, W);
        assert!((l.cols[1] - MIN_PANE_PX / W).abs() < 1e-6);
        let mut l = Layout::rows(3);
        l.drag(false, 1, 0.9, W);
        assert!((l.rows[1] - (2.0 / 3.0 - MIN_PANE_PX / W)).abs() < 1e-6);
        assert!(l.is_valid());
    }

    #[test]
    fn drag_can_widen_an_undersized_group_but_not_shrink_it() {
        let mut l = Layout::columns(2);
        l.cols[1] = 0.75; // 150 | 50 in a 200px area
        l.drag(true, 1, 0.65, 200.0);
        assert!((l.cols[1] - 0.65).abs() < 1e-6);
        l.drag(true, 1, 0.7, 200.0);
        assert!((l.cols[1] - 0.65).abs() < 1e-6);
        l.drag(true, 1, 0.1, 200.0);
        assert!((l.cols[1] - 0.6).abs() < 1e-6); // the big one stops at min
    }

    #[test]
    fn drag_ignores_outer_edges_bad_indices_and_no_size() {
        let mut l = Layout::grid();
        let before = l.clone();
        l.drag(true, 0, 0.5, W);
        l.drag(true, 2, 0.5, W);
        l.drag(false, 7, 0.5, W);
        l.drag(true, 1, 0.3, 0.0);
        l.drag(true, 1, f32::NAN, W);
        assert_eq!(l, before);
    }

    #[test]
    fn grown_follows_the_current_axis() {
        assert_eq!(Layout::columns(1).grown(2), Some(Layout::columns(3)));
        assert_eq!(Layout::columns(2).grown(1), None);
        assert_eq!(Layout::rows(2).grown(2), Some(Layout::rows(3)));
        assert_eq!(Layout::rows(2).grown(3), Some(Layout::columns(4)));
        assert_eq!(Layout::grid().grown(3), None);
        assert_eq!(Layout::columns(1).grown(4), None);
    }

    #[test]
    fn new_has_one_full_pane() {
        let p = Panes::new('a');
        assert_eq!(p.len(), 1);
        assert_eq!(p.layout, Layout::columns(1));
        assert_eq!(*p.focused_item(), 'a');
    }

    #[test]
    fn split_halves_focused_and_focuses_new() {
        let mut p = Panes::new('a');
        assert_eq!(p.split('b', W), Some(1));
        assert_eq!(widths(&p), vec![0.5, 0.5]);
        assert_eq!(*p.focused_item(), 'b');
        p.focus(0);
        assert_eq!(p.split('c', W), Some(1));
        assert_eq!(p.items(), &['a', 'c', 'b']);
        assert_eq!(widths(&p), vec![0.25, 0.25, 0.5]);
        assert_eq!(*p.focused_item(), 'c');
        assert_sane(&p);
    }

    #[test]
    fn split_caps_at_max_panes_and_refuses_rows() {
        let mut p = abc();
        assert_eq!(p.split('d', W), Some(3));
        assert_eq!(p.split('e', 1e6), None);
        assert_eq!(p.len(), MAX_PANES);
        let mut p = Panes::new('a');
        p.set_layout(Layout::rows(2), || 'b');
        assert_eq!(p.split('c', 1e6), None);
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn split_refuses_panes_under_min_width() {
        let mut p = Panes::new('a');
        assert_eq!(p.split('b', 2.0 * MIN_PANE_PX - 1.0), None);
        assert_eq!(p.len(), 1);
        assert_eq!(p.split('b', 2.0 * MIN_PANE_PX), Some(1));
        assert_eq!(p.split('c', 2.0 * MIN_PANE_PX), None);
        assert_eq!(widths(&p), vec![0.5, 0.5]);
    }

    #[test]
    fn more_groups_are_made_and_focus_stays() {
        let mut p = Panes::new('a');
        let mut n = 'b';
        let gone = p.set_layout(Layout::grid(), || {
            n = (n as u8 + 1) as char;
            n
        });
        assert!(gone.is_empty());
        assert_eq!(p.items(), &['a', 'c', 'd', 'e']);
        assert_eq!(p.focused(), 0);
        assert_sane(&p);
    }

    #[test]
    fn fewer_groups_hand_back_the_rest_in_order() {
        let mut p = abc();
        p.split('d', W);
        p.focus(3);
        let gone = p.set_layout(Layout::columns(2), || unreachable!());
        assert_eq!(gone, vec!['c', 'd']);
        assert_eq!(p.items(), &['a', 'b']);
        assert_eq!(p.focused(), 1);
        assert_eq!(p.layout, Layout::columns(2));
        assert_sane(&p);
    }

    fn groups(gs: &[&[char]]) -> Panes<Tabs<char>> {
        let mut p = Panes::new(Tabs::default());
        p.set_layout(Layout::columns(gs.len()), Tabs::default);
        for (g, tabs) in gs.iter().enumerate() {
            for &t in *tabs {
                p.get_mut(g).unwrap().open(t, |_| false);
            }
        }
        p
    }

    fn names(p: &Panes<Tabs<char>>, g: usize) -> String {
        p.get(g).unwrap().items().iter().collect()
    }

    #[test]
    fn move_tab_to_another_group() {
        let mut p = groups(&[&['a', 'b', 'c'], &['x', 'y']]);
        assert!(p.move_tab(0, 1, 1, Some(1)));
        assert_eq!(names(&p, 0), "ac");
        assert_eq!(names(&p, 1), "xby");
        assert_eq!(p.get(1).unwrap().active(), Some(1));
        assert_eq!(p.focused(), 1);
        assert!(p.move_tab(1, 0, 0, None));
        assert_eq!(names(&p, 0), "acx");
        assert_eq!(p.get(0).unwrap().active(), Some(2));
        // the last tab may leave; the caller refills the group
        let mut p = groups(&[&['a'], &[]]);
        assert!(p.move_tab(0, 0, 1, Some(9)));
        assert_eq!(names(&p, 0), "");
        assert_eq!(names(&p, 1), "a");
    }

    #[test]
    fn move_tab_within_a_group_reorders() {
        let mut p = groups(&[&['a', 'b', 'c']]);
        assert!(p.move_tab(0, 0, 0, Some(2)));
        assert_eq!(names(&p, 0), "bca");
        assert_eq!(p.get(0).unwrap().active(), Some(2));
        assert!(p.move_tab(0, 2, 0, None));
        assert_eq!(names(&p, 0), "bca");
    }

    #[test]
    fn relayout_merges_dropped_groups_into_the_last_in_order() {
        let mut p = groups(&[&['a'], &['_'], &['c', 'd'], &['e']]);
        p.relayout(Layout::columns(2), |&t| t == '_');
        assert_eq!((names(&p, 0), names(&p, 1)), ("a".into(), "cde".into()));
        assert_eq!(p.get(1).unwrap().active(), Some(2));
        // a dropped group of only a stand-in moves nothing; a real lone tab stays
        let mut p = groups(&[&['a'], &['b'], &['_']]);
        p.relayout(Layout::columns(2), |&t| t == '_');
        assert_eq!((names(&p, 0), names(&p, 1)), ("a".into(), "b".into()));
        assert_sane(&p);
    }

    #[test]
    fn take_placeholder_only_takes_a_lone_stand_in() {
        let mut p = groups(&[&['_'], &['_', 'x'], &['y']]);
        let ph = |&t: &char| t == '_';
        assert_eq!(p.take_placeholder(0, ph), Some('_'));
        assert_eq!(p.take_placeholder(1, ph), None);
        assert_eq!(p.take_placeholder(2, ph), None);
        assert_eq!(p.take_placeholder(5, ph), None);
        assert_eq!(names(&p, 1), "_x");
    }

    #[test]
    fn move_tab_rejects_bad_indices() {
        let mut p = groups(&[&['a'], &['x']]);
        assert!(!p.move_tab(0, 1, 1, None));
        assert!(!p.move_tab(2, 0, 1, None));
        assert!(!p.move_tab(0, 0, 2, None));
        assert_eq!((names(&p, 0), names(&p, 1)), ("a".into(), "x".into()));
    }

    #[test]
    fn dragging_a_selected_tab_out_shrinks_its_group_and_lands_alone() {
        let mut p = groups(&[&['a', 'b', 'c'], &['x', 'y']]);
        let g0 = p.get_mut(0).unwrap();
        g0.select_only(0);
        g0.toggle(1);
        g0.toggle(2);
        p.get_mut(1).unwrap().toggle(0);
        assert!(p.move_tab(0, 1, 1, Some(1)));
        assert_eq!(p.get(0).unwrap().shown(), vec![0, 1]);
        assert_eq!(p.get(1).unwrap().shown(), vec![1]);
        assert_eq!(names(&p, 1), "xby");
    }

    #[test]
    fn moving_the_focused_selected_tab_within_its_group_keeps_the_set() {
        let mut p = groups(&[&['a', 'b', 'c', 'd']]);
        let g = p.get_mut(0).unwrap();
        g.select_only(1);
        g.toggle(3);
        assert!(p.move_tab(0, 3, 0, Some(2)));
        assert_eq!(names(&p, 0), "abdc");
        assert_eq!(p.get(0).unwrap().shown(), vec![1, 2]);
        assert_eq!(p.get(0).unwrap().active(), Some(2));
    }

    #[test]
    fn relayout_keeps_selections_and_never_changes_the_layout_on_its_own() {
        let mut p = groups(&[&['a', 'b'], &['x', 'y']]);
        p.get_mut(0).unwrap().toggle(0);
        let before = p.layout().clone();
        assert_eq!(p.get(0).unwrap().shown(), vec![0, 1]);
        assert_eq!(p.layout(), &before);
        p.relayout(Layout::columns(1), |_| false);
        assert_eq!(names(&p, 0), "abxy");
        assert_eq!(p.get(0).unwrap().shown(), vec![3]);
    }
}
