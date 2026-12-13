use crate::fuzzy;

/// Fuzzy-filtered list with a selection, shared by the command palette and Goto Anything.
pub struct Picker {
    items: Vec<String>,
    query: String,
    matches: Vec<(usize, Vec<usize>)>,
    selected: usize,
    /// Every item stays listed whatever the query (the query made the items, e.g. a search).
    fixed: bool,
    /// The query was prefilled and shows selected: the next edit replaces it.
    pub replace: bool,
}

impl Picker {
    pub fn new(items: Vec<String>) -> Self {
        let mut p = Picker {
            items,
            query: String::new(),
            matches: vec![],
            selected: 0,
            fixed: false,
            replace: false,
        };
        p.set_query("");
        p
    }

    /// A picker whose query doesn't filter `items`.
    pub fn fixed(items: Vec<String>) -> Self {
        Picker {
            fixed: true,
            ..Picker::new(items)
        }
    }

    pub fn set_query(&mut self, q: &str) {
        self.query = q.to_string();
        // fuzzy::filter sorts an empty query by length; keep the original order instead.
        self.matches = if q.is_empty() || self.fixed {
            (0..self.items.len()).map(|i| (i, vec![])).collect()
        } else {
            fuzzy::filter(q, &self.items)
                .into_iter()
                .map(|(i, _, idx)| (i, idx))
                .collect()
        };
        self.selected = 0;
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn matches(&self) -> &[(usize, Vec<usize>)] {
        &self.matches
    }

    pub fn item(&self, i: usize) -> &str {
        &self.items[i]
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Select the `n`th match, if there is one.
    pub fn select(&mut self, n: usize) {
        if n < self.matches.len() {
            self.selected = n;
        }
    }

    pub fn select_next(&mut self) {
        if !self.matches.is_empty() {
            self.selected = (self.selected + 1) % self.matches.len();
        }
    }

    pub fn select_prev(&mut self) {
        let n = self.matches.len();
        if n > 0 {
            self.selected = (self.selected + n - 1) % n;
        }
    }

    pub fn confirm(&self) -> Option<usize> {
        self.matches.get(self.selected).map(|(i, _)| *i)
    }
}

/// Goto Line query ("line" or "line:col", 1-based) as a 0-based (line, col), the line clamped to
/// `total_lines`. Characters other than digits are ignored; `None` without a line number.
pub fn parse_goto(query: &str, total_lines: usize) -> Option<(usize, usize)> {
    let (line, col) = query.split_once(':').unwrap_or((query, ""));
    let line = number(line)?.clamp(1, total_lines.max(1)) - 1;
    Some((line, number(col).unwrap_or(1).saturating_sub(1)))
}

/// The digits of `s` as a number, saturating; `None` without digits.
fn number(s: &str) -> Option<usize> {
    s.chars().filter_map(|c| c.to_digit(10)).fold(None, |n, d| {
        Some(
            n.unwrap_or(0usize)
                .saturating_mul(10)
                .saturating_add(d as usize),
        )
    })
}

/// "editor::SaveAs" -> "Save As", for listing actions in the command palette.
pub fn humanize(name: &str) -> String {
    match name {
        "workspace::OpenSettings" => return "Preferences: Settings".into(),
        "workspace::OpenKeyBindings" => return "Preferences: Key Bindings".into(),
        _ => {}
    }
    let mut out = String::new();
    for c in name.rsplit("::").next().unwrap_or(name).chars() {
        if c.is_uppercase() && !out.is_empty() {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_humanize_action_names() {
        assert_eq!(super::humanize("editor::SaveAs"), "Save As");
        assert_eq!(super::humanize("Undo"), "Undo");
        assert_eq!(super::humanize("a::b::AddCursorAbove"), "Add Cursor Above");
        assert_eq!(
            super::humanize("workspace::OpenSettings"),
            "Preferences: Settings"
        );
    }

    use super::*;

    fn items(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn shown(p: &Picker) -> Vec<&str> {
        p.matches().iter().map(|(i, _)| p.item(*i)).collect()
    }

    #[test]
    fn empty_query_keeps_original_order() {
        let p = Picker::new(items(&["longer item", "b", "mid"]));
        assert_eq!(p.query(), "");
        assert_eq!(shown(&p), ["longer item", "b", "mid"]);
        assert!(p.matches().iter().all(|(_, idx)| idx.is_empty()));
        assert_eq!(p.selected(), 0);
    }

    #[test]
    fn set_query_filters_and_orders_by_score() {
        let mut p = Picker::new(items(&["go to line", "save file", "open file", "Save As"]));
        p.set_query("sf");
        assert_eq!(p.query(), "sf");
        assert_eq!(shown(&p), ["save file"]);
        assert_eq!(p.matches()[0], (1, vec![0, 5]));
        p.set_query("sa");
        assert_eq!(shown(&p), ["Save As", "save file"]);
        p.set_query("");
        assert_eq!(
            shown(&p),
            ["go to line", "save file", "open file", "Save As"]
        );
    }

    #[test]
    fn select_picks_a_match_and_ignores_out_of_range() {
        let mut p = Picker::new(vec!["a".into(), "b".into()]);
        p.select(1);
        assert_eq!(p.selected(), 1);
        p.select(5);
        assert_eq!(p.selected(), 1);
    }

    #[test]
    fn fixed_picker_keeps_every_item_whatever_the_query() {
        let mut p = Picker::fixed(items(&["b.rs:1: x", "a.rs:9: y"]));
        p.set_query("zzz");
        assert_eq!(p.query(), "zzz");
        assert_eq!(shown(&p), ["b.rs:1: x", "a.rs:9: y"]);
    }

    #[test]
    fn selection_wraps_both_ways() {
        let mut p = Picker::new(items(&["a", "b", "c"]));
        p.select_prev();
        assert_eq!(p.selected(), 2);
        p.select_next();
        assert_eq!(p.selected(), 0);
        p.select_next();
        p.select_next();
        assert_eq!(p.selected(), 2);
        p.select_next();
        assert_eq!(p.selected(), 0);
    }

    #[test]
    fn selection_resets_on_new_query() {
        let mut p = Picker::new(items(&["ab", "ac", "ad"]));
        p.select_next();
        p.select_next();
        p.set_query("a");
        assert_eq!(p.selected(), 0);
    }

    #[test]
    fn confirm_returns_original_index() {
        let mut p = Picker::new(items(&["open file", "close tab", "close all"]));
        p.set_query("close");
        p.select_next();
        assert_eq!(p.confirm(), Some(2));
        p.set_query("open");
        assert_eq!(p.confirm(), Some(0));
    }

    #[test]
    fn confirm_none_without_matches() {
        let mut p = Picker::new(items(&["open file"]));
        p.set_query("zzz");
        assert!(p.matches().is_empty());
        assert_eq!(p.confirm(), None);
        assert_eq!(Picker::new(vec![]).confirm(), None);
    }

    #[test]
    fn select_on_empty_list_is_noop() {
        let mut p = Picker::new(vec![]);
        p.select_next();
        p.select_prev();
        assert_eq!(p.selected(), 0);
        let mut p = Picker::new(items(&["a"]));
        p.set_query("zzz");
        p.select_next();
        p.select_prev();
        assert_eq!(p.selected(), 0);
    }

    #[test]
    fn goto_line_only() {
        assert_eq!(parse_goto("12", 100), Some((11, 0)));
        assert_eq!(parse_goto("1", 100), Some((0, 0)));
    }

    #[test]
    fn goto_line_and_column() {
        assert_eq!(parse_goto("12:5", 100), Some((11, 4)));
        assert_eq!(parse_goto("12:", 100), Some((11, 0)));
        assert_eq!(parse_goto("3:0", 100), Some((2, 0)));
    }

    #[test]
    fn goto_clamps_line() {
        assert_eq!(parse_goto("0", 100), Some((0, 0)));
        assert_eq!(parse_goto("500", 100), Some((99, 0)));
        assert_eq!(
            parse_goto("999999999999999999999999999999", 7),
            Some((6, 0))
        );
        assert_eq!(parse_goto("5", 0), Some((0, 0)));
    }

    #[test]
    fn goto_ignores_non_digits() {
        assert_eq!(parse_goto("1a2", 100), Some((11, 0)));
        assert_eq!(parse_goto(" 4 : 2x", 100), Some((3, 1)));
    }

    #[test]
    fn goto_without_line_is_none() {
        assert_eq!(parse_goto("", 100), None);
        assert_eq!(parse_goto("abc", 100), None);
        assert_eq!(parse_goto(":5", 100), None);
    }
}
