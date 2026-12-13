//! Text buffer: rope storage, one selection, undo/redo, load/save.
//! All positions are char indices into the rope. No UI code lives here.

use ropey::Rope;
use std::{
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn caret(at: usize) -> Self {
        Self {
            anchor: at,
            head: at,
        }
    }
    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
    pub fn reversed(&self) -> bool {
        self.head < self.anchor
    }
}

struct Edit {
    at: usize,
    removed: String,
    inserted: String,
    before: Selection,
    after: Selection,
}

#[derive(Default)]
pub struct Buffer {
    rope: Rope,
    pub sel: Selection,
    /// Column that up/down movement tries to keep.
    goal_col: Option<usize>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    /// Whether the last edit may absorb the next typed character.
    can_merge: bool,
    pub path: Option<PathBuf>,
    pub crlf: bool,
    pub dirty: bool,
    /// Lowest line changed since the last `take_edited_line`.
    edited_from: Option<usize>,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Buffer {
    pub fn from_str(text: &str) -> Self {
        let crlf = text.contains("\r\n");
        Self {
            rope: Rope::from_str(&text.replace("\r\n", "\n")),
            crlf,
            ..Default::default()
        }
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        let bytes = fs::read(path)?;
        let text = String::from_utf8(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "file is not valid UTF-8"))?;
        let mut buf = Self::from_str(&text);
        buf.path = Some(path.to_path_buf());
        Ok(buf)
    }

    pub fn save(&mut self) -> io::Result<()> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no path"))?;
        self.save_as(&path)
    }

    pub fn save_as(&mut self, path: &Path) -> io::Result<()> {
        let mut text = self.rope.to_string();
        if self.crlf {
            text = text.replace('\n', "\r\n");
        }
        fs::write(path, text)?;
        self.path = Some(path.to_path_buf());
        self.dirty = false;
        self.can_merge = false;
        Ok(())
    }

    // ---- queries ----

    #[cfg(test)]
    pub fn text(&self) -> String {
        self.rope.to_string()
    }
    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }
    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }
    pub fn line_of(&self, char_idx: usize) -> usize {
        self.rope.char_to_line(char_idx)
    }
    pub fn line_start(&self, line: usize) -> usize {
        self.rope.line_to_char(line)
    }
    /// Char index just before the line's newline (or end of text).
    pub fn line_end(&self, line: usize) -> usize {
        if line + 1 < self.len_lines() {
            self.rope.line_to_char(line + 1) - 1
        } else {
            self.len_chars()
        }
    }
    pub fn line_text(&self, line: usize) -> String {
        self.rope
            .slice(self.line_start(line)..self.line_end(line))
            .to_string()
    }
    /// At most the first `max` chars of a line.
    pub fn line_prefix(&self, line: usize, max: usize) -> String {
        let start = self.line_start(line);
        self.slice(start..self.line_end(line).min(start + max))
    }
    /// (line, column) of the head, both 0-based, column in chars.
    pub fn cursor_pos(&self) -> (usize, usize) {
        let line = self.line_of(self.sel.head);
        (line, self.sel.head - self.line_start(line))
    }
    pub fn slice(&self, range: Range<usize>) -> String {
        self.rope.slice(range).to_string()
    }
    pub fn selected_text(&self) -> String {
        self.slice(self.sel.range())
    }
    pub fn char_to_utf16(&self, c: usize) -> usize {
        self.rope.char_to_utf16_cu(c.min(self.len_chars()))
    }
    pub fn utf16_to_char(&self, u: usize) -> usize {
        self.rope.utf16_cu_to_char(u.min(self.rope.len_utf16_cu()))
    }
    pub fn len_utf16(&self) -> usize {
        self.rope.len_utf16_cu()
    }

    // ---- editing ----

    /// Replace `range` with `text`, leaving a caret after the insertion.
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        let before = self.sel;
        let removed = self.slice(range.clone());
        let typed_char = removed.is_empty()
            && text.chars().count() == 1
            && !text.chars().next().unwrap().is_whitespace();
        let after = Selection::caret(range.start + text.chars().count());

        self.mark_edited(range.start);
        self.rope.remove(range.clone());
        self.rope.insert(range.start, text);

        let merge = typed_char
            && self.can_merge
            && self.undo.last().is_some_and(|e| {
                e.removed.is_empty() && e.at + e.inserted.chars().count() == range.start
            });
        if merge {
            let last = self.undo.last_mut().unwrap();
            last.inserted.push_str(text);
            last.after = after;
        } else {
            self.undo.push(Edit {
                at: range.start,
                removed,
                inserted: text.to_string(),
                before,
                after,
            });
        }
        self.redo.clear();
        self.can_merge = typed_char;
        self.sel = after;
        self.goal_col = None;
        self.dirty = true;
    }

    pub fn insert(&mut self, text: &str) {
        self.replace(self.sel.range(), text);
    }

    pub fn backspace(&mut self) {
        let range = if self.sel.is_empty() {
            let h = self.sel.head;
            if h == 0 {
                return;
            }
            h - 1..h
        } else {
            self.sel.range()
        };
        self.replace(range, "");
    }

    pub fn delete_forward(&mut self) {
        let range = if self.sel.is_empty() {
            let h = self.sel.head;
            if h >= self.len_chars() {
                return;
            }
            h..h + 1
        } else {
            self.sel.range()
        };
        self.replace(range, "");
    }

    /// Insert a newline, carrying over the current line's leading whitespace.
    pub fn newline(&mut self) {
        let line = self.line_of(self.sel.range().start);
        let indent: String = self
            .line_text(line)
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        self.insert(&format!("\n{indent}"));
    }

    pub fn undo(&mut self) {
        let Some(e) = self.undo.pop() else { return };
        let end = e.at + e.inserted.chars().count();
        self.mark_edited(e.at);
        self.rope.remove(e.at..end);
        self.rope.insert(e.at, &e.removed);
        self.sel = e.before;
        self.redo.push(e);
        self.after_history();
    }

    pub fn redo(&mut self) {
        let Some(e) = self.redo.pop() else { return };
        let end = e.at + e.removed.chars().count();
        self.mark_edited(e.at);
        self.rope.remove(e.at..end);
        self.rope.insert(e.at, &e.inserted);
        self.sel = e.after;
        self.undo.push(e);
        self.after_history();
    }

    fn mark_edited(&mut self, char_idx: usize) {
        let line = self.line_of(char_idx);
        self.edited_from = Some(self.edited_from.map_or(line, |l| l.min(line)));
    }

    pub fn take_edited_line(&mut self) -> Option<usize> {
        self.edited_from.take()
    }

    fn after_history(&mut self) {
        self.can_merge = false;
        self.goal_col = None;
        self.dirty = true;
    }

    // ---- selection & movement ----

    pub fn set_selection(&mut self, sel: Selection) {
        let len = self.len_chars();
        self.sel = Selection {
            anchor: sel.anchor.min(len),
            head: sel.head.min(len),
        };
        self.can_merge = false;
        self.goal_col = None;
    }

    /// Move the head to `to`; keep the anchor if `extend`.
    pub fn move_to(&mut self, to: usize, extend: bool) {
        let to = to.min(self.len_chars());
        self.sel = if extend {
            Selection {
                anchor: self.sel.anchor,
                head: to,
            }
        } else {
            Selection::caret(to)
        };
        self.can_merge = false;
    }

    pub fn left(&mut self, extend: bool) {
        self.goal_col = None;
        if !extend && !self.sel.is_empty() {
            return self.move_to(self.sel.range().start, false);
        }
        self.move_to(self.sel.head.saturating_sub(1), extend);
    }

    pub fn right(&mut self, extend: bool) {
        self.goal_col = None;
        if !extend && !self.sel.is_empty() {
            return self.move_to(self.sel.range().end, false);
        }
        self.move_to(self.sel.head + 1, extend);
    }

    /// Move `delta` lines (negative = up), keeping the goal column.
    pub fn vertical(&mut self, delta: isize, extend: bool) {
        let (line, col) = self.cursor_pos();
        let goal = *self.goal_col.get_or_insert(col);
        let target = line as isize + delta;
        let to = if target < 0 {
            0
        } else if target as usize >= self.len_lines() {
            self.len_chars()
        } else {
            let t = target as usize;
            (self.line_start(t) + goal).min(self.line_end(t))
        };
        self.move_to(to, extend);
    }

    /// Home: jump to first non-blank, or to column 0 if already there.
    pub fn home(&mut self, extend: bool) {
        self.goal_col = None;
        let line = self.line_of(self.sel.head);
        let start = self.line_start(line);
        let blank = self
            .line_text(line)
            .chars()
            .take_while(|c| c.is_whitespace())
            .count();
        let to = if self.sel.head == start + blank {
            start
        } else {
            start + blank
        };
        self.move_to(to, extend);
    }

    pub fn end(&mut self, extend: bool) {
        self.goal_col = None;
        let to = self.line_end(self.line_of(self.sel.head));
        self.move_to(to, extend);
    }

    pub fn doc_start(&mut self, extend: bool) {
        self.goal_col = None;
        self.move_to(0, extend);
    }

    pub fn doc_end(&mut self, extend: bool) {
        self.goal_col = None;
        self.move_to(self.len_chars(), extend);
    }

    pub fn select_all(&mut self) {
        self.goal_col = None;
        self.sel = Selection {
            anchor: 0,
            head: self.len_chars(),
        };
        self.can_merge = false;
    }

    fn char_at(&self, i: usize) -> char {
        self.rope.char(i)
    }

    pub fn word_left(&mut self, extend: bool) {
        self.goal_col = None;
        let mut i = self.sel.head;
        while i > 0 && self.char_at(i - 1).is_whitespace() {
            i -= 1;
        }
        if i > 0 {
            let w = is_word(self.char_at(i - 1));
            while i > 0 && !self.char_at(i - 1).is_whitespace() && is_word(self.char_at(i - 1)) == w
            {
                i -= 1;
            }
        }
        self.move_to(i, extend);
    }

    pub fn word_right(&mut self, extend: bool) {
        self.goal_col = None;
        let len = self.len_chars();
        let mut i = self.sel.head;
        while i < len && self.char_at(i).is_whitespace() {
            i += 1;
        }
        if i < len {
            let w = is_word(self.char_at(i));
            while i < len && !self.char_at(i).is_whitespace() && is_word(self.char_at(i)) == w {
                i += 1;
            }
        }
        self.move_to(i, extend);
    }

    /// Select the word (or run of same-class chars) around `at`.
    pub fn select_word_at(&mut self, at: usize) {
        let len = self.len_chars();
        let at = at.min(len);
        let probe = if at < len {
            at
        } else if at > 0 {
            at - 1
        } else {
            return self.move_to(0, false);
        };
        let w = is_word(self.char_at(probe));
        let same = |c: char| is_word(c) == w && (w || !c.is_whitespace()) && c != '\n';
        let mut s = probe;
        while s > 0 && same(self.char_at(s - 1)) {
            s -= 1;
        }
        let mut e = probe;
        while e < len && same(self.char_at(e)) {
            e += 1;
        }
        self.set_selection(Selection {
            anchor: s,
            head: e.max(s),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(text: &str, at: usize) -> Buffer {
        let mut b = Buffer::from_str(text);
        b.sel = Selection::caret(at);
        b
    }

    #[test]
    fn typing_then_undo_is_one_step() {
        let mut b = buf("", 0);
        for c in ["h", "e", "y"] {
            b.insert(c);
        }
        assert_eq!(b.text(), "hey");
        b.undo();
        assert_eq!(b.text(), "");
        b.redo();
        assert_eq!(b.text(), "hey");
        assert_eq!(b.sel, Selection::caret(3));
    }

    #[test]
    fn space_breaks_undo_group() {
        let mut b = buf("", 0);
        for c in ["a", "b", " ", "c"] {
            b.insert(c);
        }
        b.undo();
        assert_eq!(b.text(), "ab ");
        b.undo();
        assert_eq!(b.text(), "ab");
    }

    #[test]
    fn moving_cursor_breaks_undo_group() {
        let mut b = buf("", 0);
        b.insert("a");
        b.left(false);
        b.insert("b");
        assert_eq!(b.text(), "ba");
        b.undo();
        assert_eq!(b.text(), "a");
    }

    #[test]
    fn replace_selection_and_undo_restores_selection() {
        let mut b = buf("hello world", 0);
        b.set_selection(Selection {
            anchor: 6,
            head: 11,
        });
        b.insert("there");
        assert_eq!(b.text(), "hello there");
        b.undo();
        assert_eq!(b.text(), "hello world");
        assert_eq!(
            b.sel,
            Selection {
                anchor: 6,
                head: 11
            }
        );
    }

    #[test]
    fn backspace_and_delete_at_edges() {
        let mut b = buf("ab", 0);
        b.backspace();
        assert_eq!(b.text(), "ab");
        b.doc_end(false);
        b.delete_forward();
        assert_eq!(b.text(), "ab");
        b.backspace();
        assert_eq!(b.text(), "a");
    }

    #[test]
    fn vertical_keeps_goal_column() {
        let mut b = buf("long line\nab\nanother line", 7);
        b.vertical(1, false);
        assert_eq!(b.cursor_pos(), (1, 2));
        b.vertical(1, false);
        assert_eq!(b.cursor_pos(), (2, 7));
        b.vertical(-5, false);
        assert_eq!(b.sel.head, 0);
    }

    #[test]
    fn home_toggles_between_indent_and_column_zero() {
        let mut b = buf("    code", 8);
        b.home(false);
        assert_eq!(b.sel.head, 4);
        b.home(false);
        assert_eq!(b.sel.head, 0);
        b.home(false);
        assert_eq!(b.sel.head, 4);
    }

    #[test]
    fn newline_keeps_indent() {
        let mut b = buf("    fn x() {", 12);
        b.newline();
        assert_eq!(b.text(), "    fn x() {\n    ");
    }

    #[test]
    fn word_movement() {
        let mut b = buf("foo.bar  baz", 0);
        b.word_right(false);
        assert_eq!(b.sel.head, 3);
        b.word_right(false);
        assert_eq!(b.sel.head, 4);
        b.word_right(false);
        assert_eq!(b.sel.head, 7);
        b.word_right(false);
        assert_eq!(b.sel.head, 12);
        b.word_left(false);
        assert_eq!(b.sel.head, 9);
    }

    #[test]
    fn double_click_word() {
        let mut b = buf("let foo_bar = 1;", 0);
        b.select_word_at(6);
        assert_eq!(b.selected_text(), "foo_bar");
    }

    #[test]
    fn crlf_round_trip() {
        let dir = std::env::temp_dir().join(format!("kiln-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("crlf.txt");
        fs::write(&p, "a\r\nb\r\n").unwrap();
        let mut b = Buffer::open(&p).unwrap();
        assert!(b.crlf);
        assert_eq!(b.text(), "a\nb\n");
        b.doc_end(false);
        b.insert("c");
        b.save().unwrap();
        assert!(!b.dirty);
        assert_eq!(fs::read_to_string(&p).unwrap(), "a\r\nb\r\nc");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn utf16_mapping() {
        let b = buf("e\u{1F642}\u{6F22}", 0);
        assert_eq!(b.len_utf16(), 4);
        assert_eq!(b.char_to_utf16(2), 3);
        assert_eq!(b.utf16_to_char(3), 2);
    }

    #[test]
    fn test_take_edited_line_reports_lowest_line_once() {
        let mut b = buf("a\nb\nc", 4);
        b.insert("x");
        b.set_selection(Selection::caret(2));
        b.insert("y");
        assert_eq!(b.take_edited_line(), Some(1));
        assert_eq!(b.take_edited_line(), None);
        b.undo();
        assert_eq!(b.take_edited_line(), Some(1));
        b.redo();
        assert_eq!(b.take_edited_line(), Some(1));
    }

    #[test]
    fn test_line_prefix_caps_chars() {
        let b = buf("abcdef\nxy", 0);
        assert_eq!(b.line_prefix(0, 3), "abc");
        assert_eq!(b.line_prefix(1, 3), "xy");
    }

    #[test]
    fn rejects_non_utf8() {
        let p = std::env::temp_dir().join(format!("kiln-bin-{}", std::process::id()));
        fs::write(&p, [0xff, 0xfe, 0x00]).unwrap();
        assert!(Buffer::open(&p).is_err());
        fs::remove_file(&p).ok();
    }
}
