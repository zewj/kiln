//! Side-by-side split panes, independent of GPUI.
//!
//! shortcut: a flat row of columns, no nested split tree (no vertical splits);
//! upgrade to a tree of rows/columns when stacked panes are needed.

pub const MAX_PANES: usize = 4;
pub const MIN_PANE_PX: f32 = 120.;

pub struct Panes<T> {
    items: Vec<T>,
    /// Fraction of the usable width per pane; always sums to 1.0.
    ratios: Vec<f32>,
    focused: usize,
}

impl<T> Panes<T> {
    pub fn new(first: T) -> Self {
        Self {
            items: vec![first],
            ratios: vec![1.0],
            focused: 0,
        }
    }

    /// Inserts `item` right of the focused pane, halving the focused pane's
    /// width, and focuses it. Returns the new index, or `None` at `MAX_PANES`
    /// or when either half would be under `MIN_PANE_PX` of the usable `width`
    /// (then nothing changes and `item` is dropped; check `len()` first if it
    /// is costly to build).
    pub fn split(&mut self, item: T, width: f32) -> Option<usize> {
        let f = self.focused;
        let half = self.ratios[f] / 2.0;
        if self.items.len() >= MAX_PANES || half * width < MIN_PANE_PX {
            return None;
        }
        self.ratios[f] = half;
        self.ratios.insert(f + 1, half);
        self.items.insert(f + 1, item);
        self.focused = f + 1;
        Some(f + 1)
    }

    /// Removes pane `i`; its width goes to the left neighbor (right neighbor
    /// if `i` was first). Returns `None` for the last pane or a bad index.
    pub fn close(&mut self, i: usize) -> Option<T> {
        if self.items.len() <= 1 || i >= self.items.len() {
            return None;
        }
        let item = self.items.remove(i);
        let r = self.ratios.remove(i);
        // After removal the right neighbor of pane 0 sits at index 0.
        let heir = i.saturating_sub(1);
        self.ratios[heir] += r;
        if self.focused == i {
            self.focused = heir;
        } else if self.focused > i {
            self.focused -= 1;
        }
        Some(item)
    }

    pub fn focus(&mut self, i: usize) {
        self.focused = i.min(self.items.len() - 1);
    }

    #[cfg(test)]
    pub fn focus_left(&mut self) {
        self.focused = self.focused.saturating_sub(1);
    }

    #[cfg(test)]
    pub fn focus_right(&mut self) {
        self.focus(self.focused + 1);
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

    /// `(x, w)` per pane across `width`, with `divider` px between panes.
    pub fn layout(&self, width: f32, divider: f32) -> Vec<(f32, f32)> {
        let n = self.ratios.len();
        let usable = (width - divider * (n - 1) as f32).max(0.0);
        let mut x = 0.0;
        let mut out = Vec::with_capacity(n);
        for (i, r) in self.ratios.iter().enumerate() {
            // The last pane absorbs rounding so the right edge lands on `width`.
            let w = if i + 1 == n { width - x } else { usable * r };
            // Dividers alone can overflow a tiny width: squeeze the overflow to 0-wide panes.
            let px = x.min(width);
            out.push((px, w.min(width - px).max(0.0)));
            x += w + divider;
        }
        out
    }

    /// Moves divider `d` (between panes `d` and `d + 1`) by `dx` px.
    /// shortcut: `width` is the usable width (total minus dividers) since no
    /// divider size is passed; take `divider` here if the drift ever shows.
    pub fn drag_divider(&mut self, d: usize, dx: f32, width: f32) {
        if d + 1 >= self.ratios.len() || width <= 0.0 {
            return;
        }
        let min = MIN_PANE_PX / width;
        let pair = self.ratios[d] + self.ratios[d + 1];
        // A pane already under min (window shrank) may grow but never shrink further.
        let lo = self.ratios[d].min(min);
        let hi = (pair - self.ratios[d + 1].min(min)).max(lo); // rounding must not make clamp panic
        let left = (self.ratios[d] + dx / width).clamp(lo, hi);
        self.ratios[d] = left;
        self.ratios[d + 1] = pair - left;
    }

    /// Pane under `x`, or `None` on a divider or outside `0..width`.
    #[cfg(test)]
    pub fn index_at(&self, x: f32, width: f32, divider: f32) -> Option<usize> {
        self.layout(width, divider)
            .iter()
            .position(|&(px, w)| x >= px && x < px + w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: f32 = 1000.0;

    fn assert_sum_one<T>(p: &Panes<T>) {
        let sum: f32 = p.ratios.iter().sum();
        assert!((sum - 1.0).abs() < 1e-5, "ratios {:?} sum {sum}", p.ratios);
        assert_eq!(p.ratios.len(), p.items.len());
    }

    /// Three panes 'a' 'b' 'c' with ratios 0.5 0.25 0.25.
    fn abc() -> Panes<char> {
        let mut p = Panes::new('a');
        p.split('b', W);
        p.split('c', W);
        p
    }

    #[test]
    fn new_has_one_full_pane() {
        let p = Panes::new('a');
        assert_eq!(p.len(), 1);
        assert_eq!(p.ratios, vec![1.0]);
        assert_eq!(p.focused(), 0);
        assert_eq!(*p.focused_item(), 'a');
    }

    #[test]
    fn split_halves_focused_and_focuses_new() {
        let mut p = Panes::new('a');
        assert_eq!(p.split('b', W), Some(1));
        assert_eq!(p.ratios, vec![0.5, 0.5]);
        assert_eq!(*p.focused_item(), 'b');
        p.focus(0);
        assert_eq!(p.split('c', W), Some(1));
        assert_eq!(p.items(), &['a', 'c', 'b']);
        assert_eq!(p.ratios, vec![0.25, 0.25, 0.5]);
        assert_eq!(*p.focused_item(), 'c');
        assert_sum_one(&p);
    }

    #[test]
    fn split_caps_at_max_panes() {
        let mut p = abc();
        assert_eq!(p.split('d', W), Some(3));
        let ratios = p.ratios.clone();
        assert_eq!(p.split('e', 1e6), None); // wide enough: refused by the cap alone
        assert_eq!(p.len(), MAX_PANES);
        assert_eq!(p.ratios, ratios);
        assert_eq!(p.focused(), 3);
        assert_eq!(p.items(), &['a', 'b', 'c', 'd']);
    }

    #[test]
    fn split_refuses_panes_under_min_width() {
        let mut p = Panes::new('a');
        assert_eq!(p.split('b', 2.0 * MIN_PANE_PX - 1.0), None);
        assert_eq!(p.len(), 1);
        assert_eq!(p.split('b', 2.0 * MIN_PANE_PX), Some(1));
        assert_eq!(p.split('c', 2.0 * MIN_PANE_PX), None);
        assert_eq!(p.ratios, vec![0.5, 0.5]);
    }

    #[test]
    fn drag_can_widen_an_undersized_pane() {
        let mut p = Panes::new('a');
        p.split('b', W);
        // 200px usable: 150 | 50, pair below 2 * min after a window shrink
        p.ratios = vec![0.75, 0.25];
        p.drag_divider(0, -20.0, 200.0);
        assert!((p.ratios[1] * 200.0 - 70.0).abs() < 1e-3, "{:?}", p.ratios);
        // shrinking the small pane further is refused
        p.drag_divider(0, 10.0, 200.0);
        assert!((p.ratios[1] * 200.0 - 70.0).abs() < 1e-3, "{:?}", p.ratios);
        // the big pane may not be pushed under min while growing the small one
        p.drag_divider(0, -100.0, 200.0);
        assert!(
            (p.ratios[0] * 200.0 - MIN_PANE_PX).abs() < 1e-3,
            "{:?}",
            p.ratios
        );
        assert_sum_one(&p);
    }

    #[test]
    fn layout_narrower_than_dividers_stays_in_bounds() {
        let mut p = abc();
        p.split('d', W);
        for width in [0.0, 2.0, 5.0, 9.0] {
            for &(x, w) in &p.layout(width, 3.0) {
                assert!(w >= 0.0 && x >= 0.0 && x <= width, "{width}: {x} {w}");
                assert!(x + w <= width + 1e-3, "{width}: {x} {w}");
            }
        }
    }

    #[test]
    fn last_pane_refuses_close() {
        let mut p = Panes::new('a');
        assert_eq!(p.close(0), None);
        assert_eq!(p.len(), 1);
        assert_eq!(p.ratios, vec![1.0]);
    }

    #[test]
    fn close_out_of_range_is_noop() {
        let mut p = abc();
        assert_eq!(p.close(3), None);
        assert_eq!(p.len(), 3);
    }

    #[test]
    fn close_first_gives_width_right() {
        // focused on the closed pane
        let mut p = abc();
        p.focus(0);
        assert_eq!(p.close(0), Some('a'));
        assert_eq!(p.items(), &['b', 'c']);
        assert_eq!(p.ratios, vec![0.75, 0.25]);
        assert_eq!(*p.focused_item(), 'b');
        assert_sum_one(&p);
        // focused right of the closed pane
        let mut p = abc();
        p.focus(2);
        p.close(0);
        assert_eq!(*p.focused_item(), 'c');
    }

    #[test]
    fn close_middle_gives_width_left() {
        let mut p = abc();
        p.focus(1);
        assert_eq!(p.close(1), Some('b'));
        assert_eq!(p.ratios, vec![0.75, 0.25]);
        assert_eq!(*p.focused_item(), 'a');
        assert_sum_one(&p);
        let mut p = abc();
        p.focus(0);
        p.close(1);
        assert_eq!(*p.focused_item(), 'a');
        let mut p = abc();
        p.focus(2);
        p.close(1);
        assert_eq!(*p.focused_item(), 'c');
    }

    #[test]
    fn close_last_gives_width_left() {
        let mut p = abc();
        assert_eq!(p.close(2), Some('c'));
        assert_eq!(p.ratios, vec![0.5, 0.5]);
        assert_eq!(*p.focused_item(), 'b');
        assert_sum_one(&p);
        let mut p = abc();
        p.focus(0);
        p.close(2);
        assert_eq!(*p.focused_item(), 'a');
    }

    #[test]
    fn focus_moves_are_clamped() {
        let mut p = abc();
        p.focus_right();
        assert_eq!(p.focused(), 2);
        p.focus_left();
        p.focus_left();
        p.focus_left();
        assert_eq!(p.focused(), 0);
        p.focus(9);
        assert_eq!(p.focused(), 2);
    }

    #[test]
    fn accessors() {
        let mut p = abc();
        assert_eq!(p.get(1), Some(&'b'));
        assert_eq!(p.get(3), None);
        *p.get_mut(0).unwrap() = 'z';
        *p.focused_item_mut() = 'y';
        assert_eq!(p.items(), &['z', 'b', 'y']);
        assert!(!p.is_empty());
    }

    #[test]
    fn layout_sums_to_width_exactly() {
        let mut p = abc();
        p.split('d', W);
        for width in [1000.0, 997.3, 641.0, 333.33] {
            let l = p.layout(width, 3.0);
            assert_eq!(l.len(), 4);
            assert_eq!(l[0].0, 0.0);
            for i in 0..3 {
                assert!((l[i + 1].0 - (l[i].0 + l[i].1 + 3.0)).abs() < 1e-3);
            }
            let (x, w) = l[3];
            assert_eq!(x + w, width);
        }
    }

    #[test]
    fn layout_right_edge_exact_when_last_pane_widest() {
        let mut p = Panes::new('a');
        p.split('b', W);
        p.drag_divider(0, -300.0, 1000.0);
        for width in [1000.0, 997.3, 641.0, 333.33] {
            let (x, w) = p.layout(width, 3.0)[1];
            // x + (width - x) is exact only when x >= width / 2; else 1 ulp.
            assert!((x + w - width).abs() <= width * f32::EPSILON);
        }
    }

    #[test]
    fn layout_is_proportional_after_dividers() {
        let p = abc();
        let l = p.layout(404.0, 2.0);
        assert_eq!(l, vec![(0.0, 200.0), (202.0, 100.0), (304.0, 100.0)]);
    }

    #[test]
    fn drag_moves_only_neighbors() {
        let mut p = abc();
        p.drag_divider(1, 100.0, 1000.0);
        assert!((p.ratios[1] - 0.35).abs() < 1e-5);
        assert!((p.ratios[2] - 0.15).abs() < 1e-5);
        assert_eq!(p.ratios[0], 0.5);
        assert_sum_one(&p);
    }

    #[test]
    fn drag_clamps_at_min_width_both_ways() {
        let mut p = Panes::new('a');
        p.split('b', W);
        p.drag_divider(0, 10_000.0, 1000.0);
        assert!((p.ratios[1] * 1000.0 - MIN_PANE_PX).abs() < 1e-3);
        assert_sum_one(&p);
        p.drag_divider(0, -10_000.0, 1000.0);
        assert!((p.ratios[0] * 1000.0 - MIN_PANE_PX).abs() < 1e-3);
        assert_sum_one(&p);
    }

    #[test]
    fn drag_too_narrow_or_bad_index_keeps_ratios() {
        let mut p = abc();
        let before = p.ratios.clone();
        p.drag_divider(1, 10.0, 300.0); // panes 1+2 are 150px < 2 * min
        p.drag_divider(2, 10.0, 1000.0);
        p.drag_divider(0, 10.0, 0.0);
        assert_eq!(p.ratios, before);
    }

    #[test]
    fn index_at_hits_panes_and_dividers() {
        let p = abc();
        // panes: [0,200) [202,302) [304,404)
        assert_eq!(p.index_at(0.0, 404.0, 2.0), Some(0));
        assert_eq!(p.index_at(199.9, 404.0, 2.0), Some(0));
        assert_eq!(p.index_at(201.0, 404.0, 2.0), None);
        assert_eq!(p.index_at(250.0, 404.0, 2.0), Some(1));
        assert_eq!(p.index_at(303.0, 404.0, 2.0), None);
        assert_eq!(p.index_at(403.0, 404.0, 2.0), Some(2));
        assert_eq!(p.index_at(-1.0, 404.0, 2.0), None);
        assert_eq!(p.index_at(404.0, 404.0, 2.0), None);
    }

    #[test]
    fn ratios_always_sum_to_one() {
        let mut p = Panes::new(0);
        let width = 1600.0;
        for step in 0..40 {
            match step % 5 {
                0 | 1 => {
                    p.split(step, width);
                }
                2 => p.drag_divider(step % p.len(), 37.5 - step as f32 * 3.0, width),
                3 => p.focus_left(),
                _ => {
                    p.close(step % p.len());
                }
            }
            assert_sum_one(&p);
            assert!(p.focused() < p.len());
        }
    }
}
