/// Ordered tabs with at most one active. Generic over the tab payload so it is testable without GPUI.
pub struct Tabs<T> {
    items: Vec<T>,
    active: Option<usize>,
}

impl<T> Default for Tabs<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            active: None,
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
                i
            }
        };
        self.active = Some(i);
        i
    }

    /// Removes tab `i`. Closing the active tab focuses its right neighbor, or the left one at the end.
    pub fn close(&mut self, i: usize) -> Option<T> {
        if i >= self.items.len() {
            return None;
        }
        let item = self.items.remove(i);
        self.active = match self.active {
            _ if self.items.is_empty() => None,
            Some(a) if a > i => Some(a - 1),
            Some(a) if a == i => Some(i.min(self.items.len() - 1)),
            a => a,
        };
        Some(item)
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

    pub fn set_active(&mut self, i: usize) {
        if i < self.items.len() {
            self.active = Some(i);
        }
    }

    pub fn next(&mut self) {
        if let Some(a) = self.active {
            self.active = Some((a + 1) % self.items.len());
        }
    }

    pub fn prev(&mut self) {
        if let Some(a) = self.active {
            self.active = Some((a + self.items.len() - 1) % self.items.len());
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
        self.active = Some(i);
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
}
