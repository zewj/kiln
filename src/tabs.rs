/// Ordered tabs with at most one active. Generic over the tab payload so it is testable without GPUI.
///
/// Several tabs can be selected at once (Sublime's Ctrl/Shift+click), and the group then shows
/// them side by side. The active tab is always one of the selected ones; plain focus changes
/// inside the selection keep it, and anything that brings in or focuses an unselected tab
/// collapses it to that tab.
pub struct Tabs<T> {
    items: Vec<T>,
    active: Option<usize>,
    /// Parallel to `items`, so a flag moves with its tab.
    selected: Vec<bool>,
}

impl<T> Default for Tabs<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            active: None,
            selected: Vec::new(),
        }
    }
}

impl<T> Tabs<T> {
    /// Focuses the first tab matching `same`, else inserts `item` right after the active tab and focuses it.
    pub fn open(&mut self, item: T, same: impl Fn(&T) -> bool) -> usize {
        let i = match self.position(same) {
            Some(i) => i,
            None => {
                let i = self.active.map_or(self.items.len(), |a| a + 1);
                self.items.insert(i, item);
                self.selected.insert(i, false);
                i
            }
        };
        self.select_only(i);
        i
    }

    /// Removes tab `i`. Closing the active tab focuses the nearest other selected tab (right
    /// first), else its right neighbor, or the left one at the end; the rest stay selected.
    pub fn close(&mut self, i: usize) -> Option<T> {
        if i >= self.items.len() {
            return None;
        }
        let item = self.items.remove(i);
        self.selected.remove(i);
        if self.active == Some(i)
            && let Some(s) = self.nearest_selected(i)
        {
            self.active = Some(s);
            return Some(item);
        }
        self.active = match self.active {
            _ if self.items.is_empty() => None,
            Some(a) if a > i => Some(a - 1),
            Some(a) if a == i => Some(i.min(self.items.len() - 1)),
            a => a,
        };
        if let Some(a) = self.active
            && !self.selected[a]
        {
            self.select_only(a);
        }
        Some(item)
    }

    /// The selected tab at or right of `i`, else the last one left of it.
    fn nearest_selected(&self, i: usize) -> Option<usize> {
        let sel = |&j: &usize| self.selected[j];
        (i..self.items.len())
            .find(sel)
            .or_else(|| (0..i.min(self.items.len())).rev().find(sel))
    }

    pub fn active(&self) -> Option<usize> {
        self.active
    }

    pub fn active_item(&self) -> Option<&T> {
        self.items.get(self.active?)
    }

    #[cfg(test)]
    pub fn active_item_mut(&mut self) -> Option<&mut T> {
        self.items.get_mut(self.active?)
    }

    /// Focuses tab `i`: inside the selection the others stay selected, outside it collapses.
    pub fn set_active(&mut self, i: usize) {
        if self.is_selected(i) {
            self.active = Some(i);
        } else {
            self.select_only(i);
        }
    }

    pub fn next(&mut self) {
        if let Some(a) = self.active {
            self.select_only((a + 1) % self.items.len());
        }
    }

    pub fn prev(&mut self) {
        if let Some(a) = self.active {
            self.select_only((a + self.items.len() - 1) % self.items.len());
        }
    }

    /// Moves tab `from` to index `to`; the same item stays active. Out-of-range indices are ignored.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        let len = self.items.len();
        if from >= len || to >= len {
            return;
        }
        let item = self.items.remove(from);
        self.items.insert(to, item);
        let flag = self.selected.remove(from);
        self.selected.insert(to, flag);
        self.active = self.active.map(|a| match a {
            _ if a == from => to,
            _ if from < a && a <= to => a - 1,
            _ if to <= a && a < from => a + 1,
            _ => a,
        });
    }

    /// Inserts `item` at index `i` (the end if past it) and makes it active.
    pub fn insert(&mut self, i: usize, item: T) -> usize {
        let i = i.min(self.items.len());
        self.items.insert(i, item);
        self.selected.insert(i, false);
        self.select_only(i);
        i
    }

    pub fn items(&self) -> &[T] {
        &self.items
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn position(&self, pred: impl Fn(&T) -> bool) -> Option<usize> {
        self.items.iter().position(pred)
    }

    /// The selected tabs in tab order: the active one alone unless several are selected.
    pub fn shown(&self) -> Vec<usize> {
        (0..self.items.len())
            .filter(|&i| self.selected[i])
            .collect()
    }

    pub fn is_selected(&self, i: usize) -> bool {
        self.selected.get(i).copied().unwrap_or(false)
    }

    /// Selects and focuses tab `i` alone.
    pub fn select_only(&mut self, i: usize) {
        if i < self.items.len() {
            self.selected.fill(false);
            self.selected[i] = true;
            self.active = Some(i);
        }
    }

    /// Ctrl+click: adds tab `i` to the selection and focuses it, or takes it out (never the
    /// last one), focusing the nearest selected tab if it had focus.
    pub fn toggle(&mut self, i: usize) {
        if i >= self.items.len() {
            return;
        }
        if !self.selected[i] {
            self.selected[i] = true;
            self.active = Some(i);
            return;
        }
        if self.shown().len() < 2 {
            return;
        }
        self.selected[i] = false;
        if self.active == Some(i) {
            self.active = self.nearest_selected(i);
        }
    }

    /// Shift+click: selects the tabs from the focused one to `i`, in place of the selection,
    /// and focuses `i`.
    pub fn select_range(&mut self, i: usize) {
        if i >= self.items.len() {
            return;
        }
        let a = self.active.unwrap_or(i);
        let (lo, hi) = (a.min(i), a.max(i));
        for (j, s) in self.selected.iter_mut().enumerate() {
            *s = (lo..=hi).contains(&j);
        }
        self.active = Some(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs(names: &[&'static str], active: usize) -> Tabs<&'static str> {
        let mut t = Tabs::default();
        for &n in names {
            t.open(n, |&x| x == n);
        }
        t.set_active(active);
        t
    }

    #[test]
    fn insert_clamps_and_activates() {
        let mut t = tabs(&["a", "b"], 0);
        assert_eq!(t.insert(1, "x"), 1);
        assert_eq!(t.items(), &["a", "x", "b"]);
        assert_eq!(t.active(), Some(1));
        assert_eq!(t.insert(9, "y"), 3);
        assert_eq!(t.active_item(), Some(&"y"));
    }

    #[test]
    fn empty_by_default() {
        let t: Tabs<&str> = Tabs::default();
        assert!(t.is_empty());
        assert_eq!(t.len(), 0);
        assert_eq!(t.active(), None);
        assert_eq!(t.active_item(), None);
    }

    #[test]
    fn open_into_empty_activates() {
        let mut t = Tabs::default();
        assert_eq!(t.open("a", |&x| x == "a"), 0);
        assert_eq!(t.active(), Some(0));
        assert_eq!(t.active_item(), Some(&"a"));
    }

    #[test]
    fn open_inserts_right_after_active() {
        let mut t = tabs(&["a", "b", "c"], 0);
        assert_eq!(t.open("x", |&x| x == "x"), 1);
        assert_eq!(t.items(), &["a", "x", "b", "c"]);
        assert_eq!(t.active(), Some(1));
    }

    #[test]
    fn open_sequence_appends_in_order() {
        let t = tabs(&["a", "b", "c"], 2);
        assert_eq!(t.items(), &["a", "b", "c"]);
    }

    #[test]
    fn open_duplicate_focuses_existing() {
        let mut t = tabs(&["a", "b", "c"], 2);
        assert_eq!(t.open("a", |&x| x == "a"), 0);
        assert_eq!(t.len(), 3);
        assert_eq!(t.active(), Some(0));
    }

    #[test]
    fn close_out_of_range_is_none() {
        let mut t = tabs(&["a", "b"], 1);
        assert_eq!(t.close(2), None);
        assert_eq!(t.items(), &["a", "b"]);
        assert_eq!(t.active(), Some(1));
    }

    #[test]
    fn close_last_remaining_clears_active() {
        let mut t = tabs(&["a"], 0);
        assert_eq!(t.close(0), Some("a"));
        assert!(t.is_empty());
        assert_eq!(t.active(), None);
        assert_eq!(t.active_item(), None);
    }

    #[test]
    fn close_active_activates_right_neighbor() {
        let mut t = tabs(&["a", "b", "c"], 1);
        assert_eq!(t.close(1), Some("b"));
        assert_eq!(t.active_item(), Some(&"c"));
    }

    #[test]
    fn close_active_at_end_activates_left_neighbor() {
        let mut t = tabs(&["a", "b", "c"], 2);
        assert_eq!(t.close(2), Some("c"));
        assert_eq!(t.active(), Some(1));
        assert_eq!(t.active_item(), Some(&"b"));
    }

    #[test]
    fn close_before_active_keeps_same_item() {
        let mut t = tabs(&["a", "b", "c"], 2);
        t.close(0);
        assert_eq!(t.active(), Some(1));
        assert_eq!(t.active_item(), Some(&"c"));
    }

    #[test]
    fn close_after_active_keeps_index() {
        let mut t = tabs(&["a", "b", "c"], 0);
        t.close(2);
        assert_eq!(t.active(), Some(0));
        assert_eq!(t.active_item(), Some(&"a"));
    }

    #[test]
    fn set_active_ignores_out_of_range() {
        let mut t = tabs(&["a", "b"], 0);
        t.set_active(5);
        assert_eq!(t.active(), Some(0));
    }

    #[test]
    fn next_and_prev_wrap() {
        let mut t = tabs(&["a", "b", "c"], 2);
        t.next();
        assert_eq!(t.active(), Some(0));
        t.prev();
        assert_eq!(t.active(), Some(2));
        t.prev();
        assert_eq!(t.active(), Some(1));
    }

    #[test]
    fn next_and_prev_on_empty_do_nothing() {
        let mut t: Tabs<&str> = Tabs::default();
        t.next();
        t.prev();
        assert_eq!(t.active(), None);
    }

    #[test]
    fn move_active_tab_keeps_it_active() {
        let mut t = tabs(&["a", "b", "c"], 0);
        t.move_tab(0, 2);
        assert_eq!(t.items(), &["b", "c", "a"]);
        assert_eq!(t.active_item(), Some(&"a"));
        assert_eq!(t.active(), Some(2));
    }

    #[test]
    fn move_from_left_of_active_to_right_keeps_active_item() {
        let mut t = tabs(&["a", "b", "c", "d"], 1);
        t.move_tab(0, 3);
        assert_eq!(t.items(), &["b", "c", "d", "a"]);
        assert_eq!(t.active_item(), Some(&"b"));
    }

    #[test]
    fn move_from_right_of_active_to_left_keeps_active_item() {
        let mut t = tabs(&["a", "b", "c", "d"], 1);
        t.move_tab(3, 0);
        assert_eq!(t.items(), &["d", "a", "b", "c"]);
        assert_eq!(t.active_item(), Some(&"b"));
    }

    #[test]
    fn move_on_same_side_keeps_active_index() {
        let mut t = tabs(&["a", "b", "c", "d"], 0);
        t.move_tab(1, 3);
        assert_eq!(t.items(), &["a", "c", "d", "b"]);
        assert_eq!(t.active(), Some(0));
    }

    #[test]
    fn move_out_of_range_is_ignored() {
        let mut t = tabs(&["a", "b"], 0);
        t.move_tab(0, 2);
        t.move_tab(2, 0);
        assert_eq!(t.items(), &["a", "b"]);
        assert_eq!(t.active(), Some(0));
    }

    #[test]
    fn active_item_mut_edits_active() {
        let mut t = Tabs::default();
        t.open(1, |_| false);
        t.open(2, |_| false);
        *t.active_item_mut().unwrap() += 10;
        assert_eq!(t.items(), &[1, 12]);
    }

    #[test]
    fn position_finds_first_match() {
        let t = tabs(&["a", "b", "c"], 0);
        assert_eq!(t.position(|&x| x == "c"), Some(2));
        assert_eq!(t.position(|&x| x == "z"), None);
    }

    // ---- multi-select ----

    fn multi(names: &[&'static str], pick: &[usize], active: usize) -> Tabs<&'static str> {
        let mut t = tabs(names, pick[0]);
        for &i in &pick[1..] {
            t.toggle(i);
        }
        t.set_active(active);
        t
    }

    #[test]
    fn single_tab_shows_alone() {
        let t = tabs(&["a", "b", "c"], 1);
        assert_eq!(t.shown(), vec![1]);
        assert!(t.is_selected(1) && !t.is_selected(0));
    }

    #[test]
    fn toggle_adds_and_focuses_then_removes() {
        let mut t = tabs(&["a", "b", "c", "d"], 1);
        t.toggle(3);
        assert_eq!(t.shown(), vec![1, 3]);
        assert_eq!(t.active(), Some(3));
        t.toggle(0);
        assert_eq!(t.shown(), vec![0, 1, 3]);
        t.toggle(1);
        assert_eq!(t.shown(), vec![0, 3]);
        assert_eq!(t.active(), Some(0));
    }

    #[test]
    fn toggle_off_the_focused_tab_focuses_the_nearest_selected() {
        let mut t = multi(&["a", "b", "c", "d"], &[0, 2, 3], 2);
        t.toggle(2);
        assert_eq!(t.active(), Some(3));
        t.toggle(3);
        assert_eq!(t.active(), Some(0));
        assert_eq!(t.shown(), vec![0]);
    }

    #[test]
    fn toggle_never_empties_the_selection() {
        let mut t = tabs(&["a", "b"], 1);
        t.toggle(1);
        assert_eq!(t.shown(), vec![1]);
        assert_eq!(t.active(), Some(1));
        t.toggle(5);
        assert_eq!(t.shown(), vec![1]);
    }

    #[test]
    fn range_selects_from_focused_to_clicked_and_focuses_it() {
        let mut t = tabs(&["a", "b", "c", "d", "e"], 3);
        t.select_range(1);
        assert_eq!(t.shown(), vec![1, 2, 3]);
        assert_eq!(t.active(), Some(1));
        // The range replaces the set; it runs from the focused tab.
        t.select_range(4);
        assert_eq!(t.shown(), vec![1, 2, 3, 4]);
        assert_eq!(t.active(), Some(4));
    }

    #[test]
    fn select_only_collapses() {
        let mut t = multi(&["a", "b", "c"], &[0, 1, 2], 1);
        t.select_only(2);
        assert_eq!(t.shown(), vec![2]);
        assert_eq!(t.active(), Some(2));
    }

    #[test]
    fn set_active_keeps_the_set_inside_it_and_collapses_outside() {
        let mut t = multi(&["a", "b", "c", "d"], &[0, 2], 0);
        t.set_active(2);
        assert_eq!(t.shown(), vec![0, 2]);
        assert_eq!(t.active(), Some(2));
        t.set_active(3);
        assert_eq!(t.shown(), vec![3]);
    }

    #[test]
    fn open_and_insert_collapse_to_the_new_tab() {
        let mut t = multi(&["a", "b", "c"], &[0, 2], 2);
        t.open("x", |&x| x == "x");
        assert_eq!(t.shown(), vec![3]);
        let mut t = multi(&["a", "b", "c"], &[0, 2], 2);
        t.open("a", |&x| x == "a");
        assert_eq!(t.shown(), vec![0]);
        let mut t = multi(&["a", "b", "c"], &[0, 2], 2);
        t.insert(1, "y");
        assert_eq!(t.shown(), vec![1]);
    }

    #[test]
    fn next_and_prev_collapse() {
        let mut t = multi(&["a", "b", "c"], &[0, 1], 1);
        t.next();
        assert_eq!(t.shown(), vec![2]);
        let mut t = multi(&["a", "b", "c"], &[0, 1], 1);
        t.prev();
        assert_eq!(t.shown(), vec![0]);
    }

    #[test]
    fn closing_the_focused_selected_tab_keeps_the_others_and_focuses_one() {
        let mut t = multi(&["a", "b", "c", "d"], &[0, 1, 3], 1);
        assert_eq!(t.close(1), Some("b"));
        assert_eq!(t.items(), &["a", "c", "d"]);
        assert_eq!(t.shown(), vec![0, 2]);
        assert_eq!(t.active_item(), Some(&"d"));
        // Closing the last selected one but one leaves a single tab.
        t.close(2);
        assert_eq!(t.shown(), vec![0]);
        assert_eq!(t.active_item(), Some(&"a"));
    }

    #[test]
    fn closing_another_tab_shifts_the_selection() {
        let mut t = multi(&["a", "b", "c", "d"], &[2, 3], 3);
        t.close(0);
        assert_eq!(t.shown(), vec![1, 2]);
        assert_eq!(t.active_item(), Some(&"d"));
        // A selected tab that is not focused, closed from elsewhere.
        t.close(1);
        assert_eq!(t.shown(), vec![1]);
        assert_eq!(t.active_item(), Some(&"d"));
    }

    #[test]
    fn closing_an_unselected_focused_tab_selects_its_successor() {
        let mut t = tabs(&["a", "b", "c"], 1);
        t.close(1);
        assert_eq!(t.shown(), vec![1]);
        t.close(1);
        t.close(0);
        assert_eq!(t.shown(), Vec::<usize>::new());
    }

    #[test]
    fn moving_a_tab_carries_its_selection() {
        let mut t = multi(&["a", "b", "c", "d"], &[0, 3], 3);
        t.move_tab(3, 1);
        assert_eq!(t.items(), &["a", "d", "b", "c"]);
        assert_eq!(t.shown(), vec![0, 1]);
        assert_eq!(t.active_item(), Some(&"d"));
        t.move_tab(2, 0);
        assert_eq!(t.items(), &["b", "a", "d", "c"]);
        assert_eq!(t.shown(), vec![1, 2]);
    }
}
