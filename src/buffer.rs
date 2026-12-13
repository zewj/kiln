//! Text buffer: rope storage, multiple selections, undo/redo, load/save.
//! All positions are char indices into the rope. No UI code lives here.

use ropey::Rope;
use std::{
    cell::RefCell,
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
};

/// A buffer's selections, primary first.
#[derive(Clone, Debug)]
pub struct SavedSelections(Vec<Selection>);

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

/// One replaced range of an edit; `at` is in pre-edit coordinates.
struct Part {
    at: usize,
    removed: String,
    inserted: String,
}

/// Primary selection plus the extra ones.
type Sels = (Selection, Vec<Selection>);

struct Edit {
    /// Ascending by `at`, disjoint.
    parts: Vec<Part>,
    before: Sels,
    after: Sels,
}

fn moved(s: Selection, to: usize, extend: bool) -> Selection {
    if extend {
        Selection {
            anchor: s.anchor,
            head: to,
        }
    } else {
        Selection::caret(to)
    }
}

/// Where pre-edit position `p` lands after `parts` (ascending, disjoint, pre-edit
/// coordinates). Inside removed text it clamps to the part's start; at an
/// insertion point `after` puts it past the inserted text.
fn shift(parts: &[(Range<usize>, String)], p: usize, after: bool) -> usize {
    let mut delta = 0isize;
    for (r, t) in parts {
        if r.start > p || (r.start == p && r.is_empty() && !after) {
            break;
        }
        let ins = t.chars().count() as isize;
        if p < r.end {
            return (r.start as isize + delta + if after { ins } else { 0 }) as usize;
        }
        delta += ins - r.len() as isize;
    }
    (p as isize + delta) as usize
}

#[derive(Default)]
pub struct Buffer {
    rope: Rope,
    /// Primary selection.
    pub sel: Selection,
    /// Other cursors; kept disjoint from `sel` and each other.
    extra: Vec<Selection>,
    /// Columns up/down movement tries to keep, aligned with `all()`; empty = none.
    goals: Vec<usize>,
    /// What the last whole-line `copy_text` produced, so `paste` can recognise it.
    /// shortcut: per buffer, so a line copy pasted into another buffer goes in
    /// inline; move to editor/app state if cross-buffer line paste matters.
    line_copy: RefCell<Option<String>>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    /// Whether the last edit may absorb the next typed character.
    can_merge: bool,
    pub path: Option<PathBuf>,
    pub crlf: bool,
    /// Text differs from the last save (or open); derived from `saved_at`.
    pub dirty: bool,
    /// `undo.len()` at the last save (or open).
    saved_at: usize,
    /// The saved state was truncated out of the history and can't be reached by undo/redo.
    /// (A pair rather than `Option` so the derived `Default` starts clean.)
    saved_lost: bool,
    /// Lowest line changed since the last `take_edited_line`.
    edited_from: Option<usize>,
    /// The file's modified time at the last open, save or reload.
    pub disk_mtime: Option<std::time::SystemTime>,
}

fn mtime(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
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
        // Stat before reading, so a write racing the read shows up as a change later.
        let disk_mtime = mtime(path);
        let bytes = fs::read(path)?;
        let text = String::from_utf8(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "file is not valid UTF-8"))?;
        let mut buf = Self::from_str(&text);
        buf.path = Some(path.to_path_buf());
        buf.disk_mtime = disk_mtime;
        Ok(buf)
    }

    /// Replace the text with the file's current contents, keeping the caret's line. Clears
    /// undo history, which belongs to the old text.
    pub fn reload(&mut self) -> io::Result<()> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no path"))?;
        let line = self.cursor_pos().0;
        let mut fresh = Self::open(&path)?;
        fresh.sel = Selection::caret(fresh.line_start(line.min(fresh.len_lines() - 1)));
        fresh.edited_from = Some(0);
        *self = fresh;
        Ok(())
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
        self.disk_mtime = mtime(path);
        self.path = Some(path.to_path_buf());
        self.saved_at = self.undo.len();
        self.saved_lost = false;
        // Later typing must not grow the saved edit.
        self.can_merge = false;
        self.update_dirty();
        Ok(())
    }

    fn update_dirty(&mut self) {
        self.dirty = self.saved_lost || self.undo.len() != self.saved_at;
    }

    // ---- queries ----

    #[cfg(test)]
    pub fn text(&self) -> String {
        self.rope.to_string()
    }
    pub fn rope(&self) -> &Rope {
        &self.rope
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

    /// All selections sorted by start (for drawing).
    pub fn selections(&self) -> Vec<Selection> {
        self.all()
    }

    /// Text to put on the clipboard: non-empty selections joined by "\n",
    /// or each caret's whole line when every cursor is a caret.
    pub fn copy_text(&self) -> String {
        let all = self.all();
        if all.iter().all(|s| s.is_empty()) {
            let mut lines: Vec<usize> = all.iter().map(|s| self.line_of(s.head)).collect();
            lines.dedup();
            let text: String = lines.iter().map(|&l| self.line_text(l) + "\n").collect();
            *self.line_copy.borrow_mut() = Some(text.clone());
            return text;
        }
        *self.line_copy.borrow_mut() = None;
        all.iter()
            .filter(|s| !s.is_empty())
            .map(|s| self.slice(s.range()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    // ---- multi-cursor plumbing ----

    /// `sel` plus `extra`, sorted by start.
    fn all(&self) -> Vec<Selection> {
        let mut v = Vec::with_capacity(self.extra.len() + 1);
        v.push(self.sel);
        v.extend_from_slice(&self.extra);
        v.sort_by_key(|s| s.range().start);
        v
    }

    fn primary_index(&self, all: &[Selection]) -> usize {
        all.iter().position(|s| *s == self.sel).unwrap_or(0)
    }

    /// Sort, clamp and merge `v`; the merged selection holding `v[primary]`
    /// becomes `sel`. `self.goals` must be aligned with `v` or empty.
    fn set_all(&mut self, v: Vec<Selection>, primary: usize) {
        debug_assert!(primary < v.len());
        let len = self.len_chars();
        let goals = std::mem::take(&mut self.goals);
        let keep = goals.len() == v.len();
        let n = v.len();
        let mut v: Vec<(Selection, usize, bool)> = v
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                let s = Selection {
                    anchor: s.anchor.min(len),
                    head: s.head.min(len),
                };
                (s, if keep { goals[i] } else { 0 }, i == primary)
            })
            .collect();
        v.sort_by_key(|(s, _, _)| s.range().start);
        let mut out: Vec<(Selection, usize, bool)> = Vec::with_capacity(n);
        for (s, g, p) in v {
            if let Some((last, last_g, last_p)) = out.last_mut() {
                let (a, b) = (last.range(), s.range());
                if a.end > b.start || (a.end == b.start && (last.is_empty() || s.is_empty())) {
                    let (start, end) = (a.start, a.end.max(b.end));
                    // Direction comes from a non-empty side, the primary's when it has one.
                    let rev = if (p || last.is_empty()) && !s.is_empty() {
                        s.reversed()
                    } else {
                        last.reversed()
                    };
                    if p {
                        *last_g = g;
                    }
                    *last = if rev {
                        Selection {
                            anchor: end,
                            head: start,
                        }
                    } else {
                        Selection {
                            anchor: start,
                            head: end,
                        }
                    };
                    *last_p |= p;
                    continue;
                }
            }
            out.push((s, g, p));
        }
        if keep {
            self.goals = out.iter().map(|(_, g, _)| *g).collect();
        }
        let pi = out.iter().position(|(_, _, p)| *p).unwrap_or(0);
        let mut sels: Vec<Selection> = out.into_iter().map(|(s, _, _)| s).collect();
        self.sel = sels.remove(pi);
        self.extra = sels;
    }

    fn state(&self) -> Sels {
        (self.sel, self.extra.clone())
    }

    /// Apply each selection through `f`, then merge.
    fn map(&mut self, f: impl Fn(&Self, Selection) -> Selection) {
        let all = self.all();
        let pi = self.primary_index(&all);
        let v = all.into_iter().map(|s| f(self, s)).collect();
        self.goals.clear();
        self.set_all(v, pi);
        self.can_merge = false;
    }

    // ---- editing ----

    /// The edit primitive: one `(range, text)` per selection in `all()` order,
    /// ranges in current coordinates, disjoint. Leaves a caret after each insertion.
    fn edit(&mut self, parts: Vec<(Range<usize>, String)>) {
        let cur = self.all();
        debug_assert_eq!(parts.len(), cur.len());
        let pi = self.primary_index(&cur);
        let typed = parts.iter().all(|(r, t)| {
            let mut cs = t.chars();
            r.is_empty() && cs.next().is_some_and(|c| !c.is_whitespace()) && cs.next().is_none()
        });

        // One ascending pass: carets with a running delta, and the stored parts.
        let mut carets = Vec::with_capacity(parts.len());
        let mut stored: Vec<Part> = Vec::new();
        let mut delta = 0isize;
        let mut prev_end = 0;
        for (r, t) in &parts {
            debug_assert!(prev_end <= r.start, "overlapping edit");
            prev_end = r.end;
            let ins = t.chars().count();
            carets.push(Selection::caret((r.start as isize + delta) as usize + ins));
            delta += ins as isize - r.len() as isize;
            if !(r.is_empty() && t.is_empty()) {
                stored.push(Part {
                    at: r.start,
                    removed: self.slice(r.clone()),
                    inserted: t.clone(),
                });
            }
        }
        if stored.is_empty() {
            // Nothing changes in the text; just move the carets (no undo step).
            self.goals.clear();
            self.set_all(carets, pi);
            return;
        }

        let before = self.state();
        let merge = typed
            && self.can_merge
            && stored.len() == cur.len()
            && self.undo.last().is_some_and(|e| {
                e.after == before
                    && e.parts.len() == stored.len()
                    && e.parts.iter().all(|p| p.removed.is_empty())
                    && stored
                        .iter()
                        .zip(&cur)
                        .all(|(p, s)| s.is_empty() && p.at == s.head)
            });

        self.mark_edited(stored[0].at);
        // Descending, so each stored `at` is still valid when applied.
        for p in stored.iter().rev() {
            self.rope.remove(p.at..p.at + p.removed.chars().count());
            self.rope.insert(p.at, &p.inserted);
        }
        self.goals.clear();
        self.set_all(carets, pi);

        if merge {
            let after = self.state();
            let last = self.undo.last_mut().unwrap();
            for (lp, p) in last.parts.iter_mut().zip(&stored) {
                lp.inserted.push_str(&p.inserted);
            }
            last.after = after;
            self.redo.clear();
            self.update_dirty();
        } else {
            self.record(stored, before);
        }
        self.can_merge = typed;
    }

    /// Push an applied edit as a new undo step; the current selections are its `after`.
    fn record(&mut self, parts: Vec<Part>, before: Sels) {
        // The saved state is in the redo stack, which this edit discards.
        if self.saved_at > self.undo.len() {
            self.saved_lost = true;
        }
        let after = self.state();
        self.undo.push(Edit {
            parts,
            before,
            after,
        });
        self.redo.clear();
        self.update_dirty();
    }

    /// Apply `parts` (pre-edit coordinates, ascending, disjoint) as one undo step
    /// that typing never merges into, then select `sels` (post-edit coordinates).
    fn commit(&mut self, parts: Vec<(Range<usize>, String)>, sels: Vec<Selection>, pi: usize) {
        let stored: Vec<Part> = parts
            .into_iter()
            .filter(|(r, t)| !(r.is_empty() && t.is_empty()))
            .map(|(r, t)| Part {
                at: r.start,
                removed: self.slice(r),
                inserted: t,
            })
            .collect();
        let before = self.state();
        if let Some(first) = stored.first() {
            self.mark_edited(first.at);
        }
        for p in stored.iter().rev() {
            self.rope.remove(p.at..p.at + p.removed.chars().count());
            self.rope.insert(p.at, &p.inserted);
        }
        self.goals.clear();
        self.set_all(sels, pi);
        self.can_merge = false;
        if !stored.is_empty() {
            self.record(stored, before);
        }
    }

    /// Replace `range` with `text`, leaving a caret after the insertion.
    /// Drops the extra cursors first (IME path edits one range).
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        let (before, n) = (self.state(), self.undo.len());
        self.extra.clear();
        self.goals.clear();
        self.edit(vec![(range, text.to_string())]);
        // Undo should bring back the cursors dropped above.
        if self.undo.len() > n {
            self.undo.last_mut().unwrap().before = before;
        }
    }

    /// Apply several `(range, text)` edits (ascending, disjoint) as one undo step, leaving
    /// one caret after the first insertion. Undo brings back the cursors from before.
    pub fn replace_many(&mut self, edits: Vec<(Range<usize>, String)>) {
        let Some(first) = edits.first() else { return };
        let (before, n) = (self.state(), self.undo.len());
        // `edit` wants exactly one selection per part; set them directly (no merging).
        let at = |r: &Range<usize>| Selection {
            anchor: r.start,
            head: r.end,
        };
        self.sel = at(&first.0);
        self.extra = edits[1..].iter().map(|(r, _)| at(r)).collect();
        self.goals.clear();
        self.can_merge = false;
        self.edit(edits);
        self.extra.clear();
        self.can_merge = false;
        if self.undo.len() > n {
            let after = self.state();
            let last = self.undo.last_mut().unwrap();
            last.before = before;
            last.after = after;
        }
    }

    pub fn insert(&mut self, text: &str) {
        let parts = self
            .all()
            .into_iter()
            .map(|s| (s.range(), text.to_string()))
            .collect();
        self.edit(parts);
    }

    pub fn backspace(&mut self) {
        let all = self.all();
        let pairs = all
            .iter()
            .all(|s| s.is_empty() && crate::brackets::backspace_pair(&self.rope, s.head));
        let parts = all
            .into_iter()
            .map(|s| {
                let r = if pairs {
                    s.head - 1..s.head + 1
                } else if s.is_empty() {
                    s.head.saturating_sub(1)..s.head
                } else {
                    s.range()
                };
                (r, String::new())
            })
            .collect();
        self.edit(parts);
    }

    pub fn delete_forward(&mut self) {
        let len = self.len_chars();
        let parts = self
            .all()
            .into_iter()
            .map(|s| {
                let r = if s.is_empty() {
                    s.head..(s.head + 1).min(len)
                } else {
                    s.range()
                };
                (r, String::new())
            })
            .collect();
        self.edit(parts);
    }

    /// Insert a newline at each cursor, carrying over that line's leading whitespace.
    pub fn newline(&mut self) {
        let parts = self
            .all()
            .into_iter()
            .map(|s| {
                let line = self.line_of(s.range().start);
                let indent: String = self
                    .line_text(line)
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .collect();
                (s.range(), format!("\n{indent}"))
            })
            .collect();
        self.edit(parts);
    }

    /// Cut: with only carets, cut their whole lines. Returns the copied text.
    pub fn cut(&mut self) -> String {
        let text = self.copy_text();
        let all = self.all();
        if all.iter().all(|s| s.is_empty()) {
            let len = self.len_chars();
            let line_sel = |b: &Self, s: Selection| {
                let l = b.line_of(s.head);
                Selection {
                    anchor: b.line_start(l),
                    head: (b.line_end(l) + 1).min(len),
                }
            };
            let v = all.iter().map(|&s| line_sel(self, s)).collect();
            let pi = self.primary_index(&all);
            self.goals.clear();
            self.set_all(v, pi);
        }
        self.insert("");
        text
    }

    /// Paste: one line per cursor when the line count matches (and there
    /// are several cursors), else the full text at each cursor. Text from a
    /// whole-line copy/cut goes in as whole lines above each caret's line.
    pub fn paste(&mut self, text: &str) {
        let text = &text.replace("\r\n", "\n").replace('\r', "\n");
        let pieces: Vec<&str> = text
            .strip_suffix('\n')
            .unwrap_or(text)
            .split('\n')
            .collect();
        let all = self.all();
        let line_mode = self.line_copy.borrow().as_ref() == Some(text);
        if line_mode && all.iter().all(|s| s.is_empty()) {
            // One piece per distinct caret line (as copy_text made them), else
            // the whole text; carets keep their place in the shifted text.
            let lines: Vec<usize> = all.iter().map(|s| self.line_of(s.head)).collect();
            let mut distinct = lines.clone();
            distinct.dedup();
            let split = distinct.len() > 1 && pieces.len() == distinct.len();
            let (mut parts, mut carets) = (Vec::new(), Vec::new());
            let (mut prev, mut k, mut shift) = (None, 0, 0);
            for (s, &line) in all.iter().zip(&lines) {
                let t = if prev.replace(line) == Some(line) {
                    String::new()
                } else if split {
                    k += 1;
                    format!("{}\n", pieces[k - 1])
                } else {
                    text.clone()
                };
                shift += t.chars().count();
                carets.push(Selection::caret(s.head + shift));
                let at = self.line_start(line);
                parts.push((at..at, t));
            }
            let (pi, n) = (self.primary_index(&all), self.undo.len());
            self.edit(parts);
            self.set_all(carets, pi);
            if self.undo.len() > n {
                self.undo.last_mut().unwrap().after = self.state();
            }
        } else if all.len() > 1 && pieces.len() == all.len() && pieces.iter().any(|p| !p.is_empty())
        {
            let parts = all
                .into_iter()
                .zip(pieces)
                .map(|(s, p)| (s.range(), p.to_string()))
                .collect();
            self.edit(parts);
        } else {
            self.insert(text);
        }
    }

    pub fn undo(&mut self) {
        let Some(e) = self.undo.pop() else { return };
        self.mark_edited(e.parts[0].at);
        // Ascending: parts below are already reverted, so `at` is valid.
        for p in &e.parts {
            self.rope.remove(p.at..p.at + p.inserted.chars().count());
            self.rope.insert(p.at, &p.removed);
        }
        (self.sel, self.extra) = e.before.clone();
        self.redo.push(e);
        self.after_history();
    }

    pub fn redo(&mut self) {
        let Some(e) = self.redo.pop() else { return };
        self.mark_edited(e.parts[0].at);
        for p in e.parts.iter().rev() {
            self.rope.remove(p.at..p.at + p.removed.chars().count());
            self.rope.insert(p.at, &p.inserted);
        }
        (self.sel, self.extra) = e.after.clone();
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
        self.goals.clear();
        self.update_dirty();
    }

    // ---- selection & movement ----

    /// Collapse to a single selection.
    pub fn set_selection(&mut self, sel: Selection) {
        let len = self.len_chars();
        self.extra.clear();
        self.sel = Selection {
            anchor: sel.anchor.min(len),
            head: sel.head.min(len),
        };
        self.can_merge = false;
        self.goals.clear();
    }

    /// Select each range (anchor at start); the first becomes the primary.
    pub fn select_ranges(&mut self, ranges: &[Range<usize>]) {
        if ranges.is_empty() {
            return;
        }
        let v = ranges
            .iter()
            .map(|r| Selection {
                anchor: r.start,
                head: r.end,
            })
            .collect();
        self.goals.clear();
        self.set_all(v, 0);
        self.can_merge = false;
    }

    /// Char index of 0-based `line`, `col` (both clamped); no `col` means the first non-blank.
    pub fn goto_target(&self, line: usize, col: Option<usize>) -> usize {
        let line = line.min(self.len_lines() - 1);
        let start = self.line_start(line);
        start
            + match col {
                Some(c) => c.min(self.line_end(line) - start),
                None => self
                    .line_text(line)
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .count(),
            }
    }

    /// Every selection, for putting back later with `restore_selections` (e.g. after a preview).
    pub fn save_selections(&self) -> SavedSelections {
        let mut v = vec![self.sel];
        v.extend_from_slice(&self.extra);
        SavedSelections(v)
    }

    /// Put back what `save_selections` returned, clamped to the current text.
    pub fn restore_selections(&mut self, saved: &SavedSelections) {
        self.goals.clear();
        self.set_all(saved.0.clone(), 0);
        self.can_merge = false;
    }

    /// Keep only the primary selection.
    pub fn collapse(&mut self) {
        self.extra.clear();
        self.goals.clear();
        self.can_merge = false;
    }

    /// Add a caret at `at`, keeping the primary.
    pub fn add_cursor(&mut self, at: usize) {
        let mut v = self.all();
        let pi = self.primary_index(&v);
        v.push(Selection::caret(at));
        self.goals.clear();
        self.set_all(v, pi);
        self.can_merge = false;
    }

    /// Per-cursor goal columns (current column where none is stored).
    fn current_goals(&self, all: &[Selection]) -> Vec<usize> {
        if self.goals.len() == all.len() {
            return self.goals.clone();
        }
        all.iter()
            .map(|s| s.head - self.line_start(self.line_of(s.head)))
            .collect()
    }

    /// Char index `delta` lines from `head` at column `goal`; None if off the doc.
    fn vertical_target(&self, head: usize, delta: isize, goal: usize) -> Option<usize> {
        let target = self.line_of(head) as isize + delta;
        if target < 0 || target as usize >= self.len_lines() {
            return None;
        }
        let t = target as usize;
        Some((self.line_start(t) + goal).min(self.line_end(t)))
    }

    /// Add a caret on the line above/below each cursor, at its goal column.
    pub fn add_cursor_vertical(&mut self, delta: isize) {
        let all = self.all();
        let goals = self.current_goals(&all);
        let (mut v, mut g) = (all.clone(), goals.clone());
        for (s, &goal) in all.iter().zip(&goals) {
            let target = self.vertical_target(s.head, delta, goal);
            if let Some(t) = target.filter(|t| !v.iter().any(|x| x.head == *t)) {
                v.push(Selection::caret(t));
                g.push(goal);
            }
        }
        self.goals = g;
        self.set_all(v, self.primary_index(&all));
        self.can_merge = false;
    }

    /// Ctrl+D: select the word at each caret, or add the next match of the
    /// primary's text (wrapping) as the new primary.
    pub fn add_next_occurrence(&mut self) {
        if self.sel.is_empty() {
            // Each caret takes the word after it, else the word before it, else stays.
            return self.map(|b, s| {
                if !s.is_empty() {
                    return s;
                }
                let mut r = b.word_range(s.head);
                if r.is_empty() && s.head > 0 {
                    r = b.word_range(s.head - 1);
                }
                if r.is_empty() {
                    return s;
                }
                Selection {
                    anchor: r.start,
                    head: r.end,
                }
            });
        }
        let needle = self.selected_text();
        let n = needle.chars().count();
        let all = self.all();
        let from = self.rope.char_to_byte(all.last().unwrap().range().end);
        // shortcut: copies the whole doc per press; search the rope if this shows up in profiles.
        let hay = self.rope.to_string();
        let found = hay[from..]
            .match_indices(&needle)
            .map(|(i, _)| i + from)
            .chain(hay.match_indices(&needle).map(|(i, _)| i))
            .map(|i| self.rope.byte_to_char(i))
            .find(|&at| {
                all.iter()
                    .all(|s| s.range().end <= at || at + n <= s.range().start)
            });
        if let Some(at) = found {
            let mut v = all;
            v.push(Selection {
                anchor: at,
                head: at + n,
            });
            self.goals.clear();
            let pi = v.len() - 1;
            self.set_all(v, pi);
            self.can_merge = false;
        }
    }

    /// Move the primary's head to `to` (keep the anchor if `extend`); other cursors stay.
    pub fn move_to(&mut self, to: usize, extend: bool) {
        let s = moved(self.sel, to.min(self.len_chars()), extend);
        let mut v = self.extra.clone();
        v.push(s);
        self.goals.clear();
        let pi = v.len() - 1;
        self.set_all(v, pi);
        self.can_merge = false;
    }

    pub fn left(&mut self, extend: bool) {
        self.map(|_, s| {
            if !extend && !s.is_empty() {
                Selection::caret(s.range().start)
            } else {
                moved(s, s.head.saturating_sub(1), extend)
            }
        });
    }

    pub fn right(&mut self, extend: bool) {
        self.map(|_, s| {
            if !extend && !s.is_empty() {
                Selection::caret(s.range().end)
            } else {
                moved(s, s.head + 1, extend)
            }
        });
    }

    /// Move `delta` lines (negative = up), each cursor keeping its goal column.
    pub fn vertical(&mut self, delta: isize, extend: bool) {
        let all = self.all();
        let goals = self.current_goals(&all);
        let edge = if delta < 0 { 0 } else { self.len_chars() };
        let v: Vec<Selection> = all
            .iter()
            .zip(&goals)
            .map(|(s, &g)| {
                let to = self.vertical_target(s.head, delta, g).unwrap_or(edge);
                moved(*s, to, extend)
            })
            .collect();
        let pi = self.primary_index(&all);
        self.goals = goals;
        self.set_all(v, pi);
        self.can_merge = false;
    }

    /// Home: jump to first non-blank, or to column 0 if already there.
    pub fn home(&mut self, extend: bool) {
        self.map(|b, s| {
            let line = b.line_of(s.head);
            let start = b.line_start(line);
            let blank = b
                .line_text(line)
                .chars()
                .take_while(|c| c.is_whitespace())
                .count();
            let to = if s.head == start + blank {
                start
            } else {
                start + blank
            };
            moved(s, to, extend)
        });
    }

    pub fn end(&mut self, extend: bool) {
        self.map(|b, s| moved(s, b.line_end(b.line_of(s.head)), extend));
    }

    pub fn doc_start(&mut self, extend: bool) {
        self.map(|_, s| moved(s, 0, extend));
    }

    pub fn doc_end(&mut self, extend: bool) {
        self.map(|b, s| moved(s, b.len_chars(), extend));
    }

    pub fn select_all(&mut self) {
        self.set_selection(Selection {
            anchor: 0,
            head: self.len_chars(),
        });
    }

    fn char_at(&self, i: usize) -> char {
        self.rope.char(i)
    }

    fn word_left_of(&self, mut i: usize) -> usize {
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
        i
    }

    fn word_right_of(&self, mut i: usize) -> usize {
        let len = self.len_chars();
        while i < len && self.char_at(i).is_whitespace() {
            i += 1;
        }
        if i < len {
            let w = is_word(self.char_at(i));
            while i < len && !self.char_at(i).is_whitespace() && is_word(self.char_at(i)) == w {
                i += 1;
            }
        }
        i
    }

    pub fn word_left(&mut self, extend: bool) {
        self.map(|b, s| moved(s, b.word_left_of(s.head), extend));
    }

    pub fn word_right(&mut self, extend: bool) {
        self.map(|b, s| moved(s, b.word_right_of(s.head), extend));
    }

    /// The word (or run of same-class chars) around `at`.
    fn word_range(&self, at: usize) -> Range<usize> {
        let len = self.len_chars();
        let at = at.min(len);
        let probe = if at < len {
            at
        } else if at > 0 {
            at - 1
        } else {
            return 0..0;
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
        s..e.max(s)
    }

    /// Select the word around `at`, collapsing to one cursor.
    pub fn select_word_at(&mut self, at: usize) {
        let r = self.word_range(at);
        self.set_selection(Selection {
            anchor: r.start,
            head: r.end,
        });
    }

    // ---- line commands ----

    /// First and last line `s` covers; a non-empty selection ending at
    /// column 0 does not cover that last line.
    fn line_span(&self, s: Selection) -> (usize, usize) {
        let r = s.range();
        let (first, last) = (self.line_of(r.start), self.line_of(r.end));
        if last > first && r.end == self.line_start(last) {
            (first, last - 1)
        } else {
            (first, last)
        }
    }

    /// Line blocks covered by `all` with overlapping or touching ones merged,
    /// plus each selection's block index.
    fn line_blocks(&self, all: &[Selection]) -> (Vec<(usize, usize)>, Vec<usize>) {
        let mut blocks: Vec<(usize, usize)> = Vec::new();
        let mut of = Vec::with_capacity(all.len());
        for s in all {
            let (f, l) = self.line_span(*s);
            match blocks.last_mut() {
                Some((_, pl)) if f <= *pl + 1 => *pl = (*pl).max(l),
                _ => blocks.push((f, l)),
            }
            of.push(blocks.len() - 1);
        }
        (blocks, of)
    }

    /// Every line touched by `all`, ascending, once each.
    fn touched_lines(&self, all: &[Selection]) -> Vec<usize> {
        let mut lines: Vec<usize> = all
            .iter()
            .flat_map(|s| {
                let (f, l) = self.line_span(*s);
                f..=l
            })
            .collect();
        lines.dedup();
        lines
    }

    /// Ctrl+Shift+D: a caret duplicates its line (caret moves to the lower copy);
    /// a selection duplicates its text right after it and selects the copy.
    pub fn duplicate_lines(&mut self) {
        let all = self.all();
        let mut parts: Vec<(Range<usize>, String)> = Vec::new();
        let mut prev_line = None;
        for s in &all {
            let (at, text) = if s.is_empty() {
                let l = self.line_of(s.head);
                if prev_line.replace(l) == Some(l) {
                    continue;
                }
                let start = self.line_start(l);
                (start, self.slice(start..self.line_end(l)) + "\n")
            } else {
                (s.range().end, self.slice(s.range()))
            };
            parts.push((at..at, text));
        }
        // Stable: at a shared point a selection's copy comes before a line copy.
        parts.sort_by_key(|(r, _)| r.start);
        parts.dedup_by(|cur, prev| {
            let same = cur.0 == prev.0;
            if same {
                prev.1.push_str(&cur.1);
            }
            same
        });
        let sels = all
            .iter()
            .map(|s| {
                if s.is_empty() {
                    return Selection::caret(shift(&parts, s.head, true));
                }
                let start = shift(&parts, s.range().end, false);
                let end = start + s.range().len();
                if s.reversed() {
                    Selection {
                        anchor: end,
                        head: start,
                    }
                } else {
                    Selection {
                        anchor: start,
                        head: end,
                    }
                }
            })
            .collect();
        let pi = self.primary_index(&all);
        self.commit(parts, sels, pi);
    }

    /// Ctrl+Shift+K: delete every line a selection covers; the caret keeps its
    /// column on the line that follows (the one above when the last line goes).
    pub fn delete_lines(&mut self) {
        let all = self.all();
        let (blocks, of) = self.line_blocks(&all);
        let n = self.len_lines();
        let parts: Vec<_> = blocks
            .iter()
            .map(|&(f, l)| {
                let r = if l + 1 < n {
                    self.line_start(f)..self.line_start(l + 1)
                } else if f > 0 {
                    self.line_end(f - 1)..self.len_chars()
                } else {
                    0..self.len_chars()
                };
                (r, String::new())
            })
            .collect();
        let width = |line: usize| self.line_end(line) - self.line_start(line);
        let sels = all
            .iter()
            .zip(&of)
            .map(|(s, &b)| {
                let (f, l) = blocks[b];
                // Pre-edit start and width of the line the caret lands on.
                let (start, w) = if l + 1 < n {
                    (parts[b].0.start, width(l + 1))
                } else if f > 0 {
                    (self.line_start(f - 1), width(f - 1))
                } else {
                    (0, 0)
                };
                let col = s.head - self.line_start(self.line_of(s.head));
                Selection::caret(shift(&parts, start, false) + col.min(w))
            })
            .collect();
        let pi = self.primary_index(&all);
        self.commit(parts, sels, pi);
    }

    /// Ctrl+Shift+Up/Down: swap each block of covered lines with the line
    /// above/below; a block already at that edge stays.
    pub fn move_lines(&mut self, up: bool) {
        let all = self.all();
        let (blocks, of) = self.line_blocks(&all);
        let n = self.len_lines();
        let mut parts = Vec::new();
        // Per block: (its part, offset of the block's text inside the new text).
        let mut moves = Vec::with_capacity(blocks.len());
        for &(f, l) in &blocks {
            let body = self.slice(self.line_start(f)..self.line_end(l));
            if up && f > 0 {
                let other = self.line_text(f - 1);
                moves.push(Some((parts.len(), 0)));
                parts.push((
                    self.line_start(f - 1)..self.line_end(l),
                    format!("{body}\n{other}"),
                ));
            } else if !up && l + 1 < n {
                let other = self.line_text(l + 1);
                moves.push(Some((parts.len(), other.chars().count() + 1)));
                parts.push((
                    self.line_start(f)..self.line_end(l + 1),
                    format!("{other}\n{body}"),
                ));
            } else {
                moves.push(None);
            }
        }
        let map = |p: usize, b: usize| match moves[b] {
            Some((k, off)) => {
                shift(&parts, parts[k].0.start, false) + off + p - self.line_start(blocks[b].0)
            }
            None => shift(&parts, p, false),
        };
        let sels = all
            .iter()
            .zip(&of)
            .map(|(s, &b)| Selection {
                anchor: map(s.anchor, b),
                head: map(s.head, b),
            })
            .collect();
        let pi = self.primary_index(&all);
        self.commit(parts, sels, pi);
    }

    /// Ctrl+L: extend each selection to whole lines, newline included; a
    /// selection already ending at a line start takes that line too.
    pub fn select_lines(&mut self) {
        self.map(|b, s| {
            let r = s.range();
            let last = b.line_of(r.end);
            Selection {
                anchor: b.line_start(b.line_of(r.start)),
                head: if last + 1 < b.len_lines() {
                    b.line_start(last + 1)
                } else {
                    b.len_chars()
                },
            }
        });
    }

    /// Ctrl+]: indent every touched line by one tab (if it starts with one) or 4 spaces.
    pub fn indent(&mut self) {
        self.reindent(|b, line| {
            let unit = if b.line_prefix(line, 1) == "\t" {
                "\t"
            } else {
                "    "
            };
            (0, unit.to_string())
        });
    }

    /// Ctrl+[: remove one leading tab, or up to 4 leading spaces, from every touched line.
    pub fn outdent(&mut self) {
        self.reindent(|b, line| {
            let head = b.line_prefix(line, 4);
            let n = if head.starts_with('\t') {
                1
            } else {
                head.chars().take_while(|c| *c == ' ').count()
            };
            (n, String::new())
        });
    }

    /// Replace the first `n` chars of every touched line with `text`, as `f(line)` says.
    fn reindent(&mut self, f: impl Fn(&Self, usize) -> (usize, String)) {
        let all = self.all();
        let parts: Vec<_> = self
            .touched_lines(&all)
            .into_iter()
            .map(|l| {
                let (n, text) = f(self, l);
                let at = self.line_start(l);
                (at..at + n, text)
            })
            .collect();
        self.commit_mapped(all, parts);
    }

    /// Commit line-start edits, moving every selection with its text.
    fn commit_mapped(&mut self, all: Vec<Selection>, parts: Vec<(Range<usize>, String)>) {
        // A selection edge at column 0 stays there, so whole-line selections stay whole.
        let map = |s: &Selection, p: usize| {
            let col0 = p == self.line_start(self.line_of(p));
            shift(&parts, p, s.is_empty() || !col0)
        };
        let sels = all
            .iter()
            .map(|s| Selection {
                anchor: map(s, s.anchor),
                head: map(s, s.head),
            })
            .collect();
        let pi = self.primary_index(&all);
        self.commit(parts, sels, pi);
    }

    /// Ctrl+/: comment or uncomment every touched line with `token`.
    pub fn toggle_comment(&mut self, token: &str) {
        let all = self.all();
        let parts = crate::comment::toggle(&self.rope, &self.touched_lines(&all), token);
        self.commit_mapped(all, parts);
    }

    /// Typed text with bracket and quote auto-pairing (single chars at empty cursors).
    pub fn type_text(&mut self, text: &str) {
        use crate::brackets::{PairAction, auto_pair};
        let mut chars = text.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else {
            return self.insert(text);
        };
        let all = self.all();
        if all.iter().any(|s| !s.is_empty()) {
            return self.insert(text);
        }
        let acts: Vec<_> = all
            .iter()
            .map(|s| auto_pair(&self.rope, s.head, ch))
            .collect();
        if acts.iter().all(|a| *a == PairAction::SkipOver) {
            return self.right(false);
        }
        if !acts.iter().all(|a| matches!(a, PairAction::Insert(..))) {
            return self.insert(text);
        }
        let parts: Vec<_> = all
            .iter()
            .zip(&acts)
            .map(|(s, a)| match a {
                PairAction::Insert(t, _) => (s.head..s.head, t.clone()),
                _ => unreachable!(),
            })
            .collect();
        let sels = all
            .iter()
            .zip(&acts)
            .map(|(s, a)| {
                let off = if let PairAction::Insert(_, o) = a {
                    *o
                } else {
                    0
                };
                Selection::caret(shift(&parts, s.head, false) + off)
            })
            .collect();
        let pi = self.primary_index(&all);
        self.commit(parts, sels, pi);
    }

    /// Ctrl+Shift+L: each selection spanning several lines becomes one per line.
    pub fn split_into_lines(&mut self) {
        let all = self.all();
        let pi = self.primary_index(&all);
        let (mut v, mut new_pi) = (Vec::new(), 0);
        for (i, s) in all.iter().enumerate() {
            if i == pi {
                new_pi = v.len();
            }
            let r = s.range();
            if self.line_of(r.start) == self.line_of(r.end) {
                v.push(*s);
                continue;
            }
            let (f, l) = self.line_span(*s);
            v.extend((f..=l).map(|line| Selection {
                anchor: r.start.max(self.line_start(line)),
                head: r.end.min(self.line_end(line)),
            }));
        }
        self.goals.clear();
        self.set_all(v, new_pi);
        self.can_merge = false;
    }

    /// Ctrl+J: join each touched line with the next (a multi-line selection joins
    /// only its own lines), replacing the newline and the next line's leading
    /// whitespace with one space.
    pub fn join_lines(&mut self) {
        let all = self.all();
        let n = self.len_lines();
        let mut joins: Vec<usize> = all
            .iter()
            .flat_map(|s| {
                let (f, l) = self.line_span(*s);
                f..l.max(f + 1)
            })
            .filter(|&k| k + 1 < n)
            .collect();
        joins.dedup();
        let parts: Vec<_> = joins
            .into_iter()
            .map(|k| {
                let next = self.line_start(k + 1);
                let ws = self
                    .line_text(k + 1)
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .count();
                (self.line_end(k)..next + ws, " ".to_string())
            })
            .collect();
        let sels = all
            .iter()
            .map(|s| Selection {
                anchor: shift(&parts, s.anchor, false),
                head: shift(&parts, s.head, false),
            })
            .collect();
        let pi = self.primary_index(&all);
        self.commit(parts, sels, pi);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_comment_comments_then_uncomments_keeping_cursor() {
        let mut b = Buffer::from_str("a\n  b\n");
        b.set_selection(Selection::caret(1));
        b.toggle_comment("//");
        assert_eq!(b.text(), "// a\n  b\n");
        assert_eq!(b.sel, Selection::caret(4));
        b.toggle_comment("//");
        assert_eq!(b.text(), "a\n  b\n");
        assert_eq!(b.sel, Selection::caret(1));
        b.undo();
        assert_eq!(b.text(), "// a\n  b\n");
    }

    #[test]
    fn toggle_comment_aligns_selected_lines_at_min_indent() {
        let mut b = Buffer::from_str("  a\n    b\n");
        b.select_all();
        b.toggle_comment("#");
        assert_eq!(b.text(), "  # a\n  #   b\n");
    }

    #[test]
    fn type_text_pairs_brackets_and_skips_closer() {
        let mut b = Buffer::from_str("");
        b.type_text("(");
        assert_eq!(b.text(), "()");
        assert_eq!(b.sel, Selection::caret(1));
        b.type_text(")");
        assert_eq!(b.text(), "()");
        assert_eq!(b.sel, Selection::caret(2));
    }

    #[test]
    fn type_text_pairs_at_every_cursor() {
        let mut b = multi("a\nb\n", &[c(1), c(3)], 1);
        b.type_text("[");
        assert_eq!(b.text(), "a[]\nb[]\n");
        assert_eq!(b.selections(), vec![c(2), c(6)]);
    }

    #[test]
    fn type_text_plain_after_word_quote() {
        let mut b = Buffer::from_str("don");
        b.set_selection(Selection::caret(3));
        b.type_text("'");
        assert_eq!(b.text(), "don'");
    }

    #[test]
    fn backspace_deletes_empty_pair() {
        let mut b = Buffer::from_str("()");
        b.set_selection(Selection::caret(1));
        b.backspace();
        assert_eq!(b.text(), "");
    }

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
    fn reload_takes_disk_text_and_keeps_caret_line() {
        let p = std::env::temp_dir().join(format!("kiln-reload-{}", std::process::id()));
        fs::write(&p, "a\nbb\ncc\n").unwrap();
        let mut b = Buffer::open(&p).unwrap();
        assert!(b.disk_mtime.is_some());
        b.sel = Selection::caret(b.line_start(2) + 1);
        b.insert("x");
        b.save().unwrap();
        fs::write(&p, "1\n2\nthree\n4\n").unwrap();
        b.reload().unwrap();
        assert_eq!(b.text(), "1\n2\nthree\n4\n");
        assert_eq!(b.cursor_pos(), (2, 0));
        assert!(!b.dirty);
        assert!(b.undo.is_empty());
        assert_eq!(b.take_edited_line(), Some(0));
        fs::write(&p, "one line").unwrap();
        b.reload().unwrap();
        assert_eq!(b.cursor_pos(), (0, 0));
        fs::remove_file(&p).ok();
    }

    /// Buffer with a fresh temp path, unique per test so parallel tests don't collide.
    fn saved_buf(name: &str, text: &str) -> (Buffer, PathBuf) {
        let p = std::env::temp_dir().join(format!("kiln-dirty-{name}-{}", std::process::id()));
        let mut b = buf(text, text.chars().count());
        b.path = Some(p.clone());
        (b, p)
    }

    #[test]
    fn undo_to_opened_text_is_clean() {
        let mut b = buf("x", 1);
        b.insert("a");
        assert!(b.dirty);
        b.undo();
        assert!(!b.dirty);
        b.redo();
        assert!(b.dirty);
    }

    #[test]
    fn undo_to_save_point_is_clean() {
        let (mut b, p) = saved_buf("savepoint", "");
        b.insert("a");
        b.save().unwrap();
        b.insert(" ");
        assert!(b.dirty);
        b.undo();
        assert!(!b.dirty);
        b.undo();
        assert!(b.dirty);
        b.redo();
        assert!(!b.dirty);
        fs::remove_file(&p).ok();
    }

    #[test]
    fn typing_after_save_does_not_merge_into_saved_edit() {
        let (mut b, p) = saved_buf("merge", "");
        b.insert("a");
        b.insert("b");
        b.save().unwrap();
        b.insert("c");
        b.undo();
        assert_eq!(b.text(), "ab");
        assert!(!b.dirty);
        fs::remove_file(&p).ok();
    }

    #[test]
    fn edit_below_save_point_stays_dirty() {
        let (mut b, p) = saved_buf("lost", "");
        b.insert("a");
        b.insert(" ");
        b.save().unwrap();
        b.undo();
        b.insert("z");
        assert!(b.dirty);
        // Same undo depth as at save, different text: must not read as clean.
        for _ in 0..3 {
            b.undo();
            assert!(b.dirty);
        }
        for _ in 0..3 {
            b.redo();
            assert!(b.dirty);
        }
        b.save().unwrap();
        assert!(!b.dirty);
        fs::remove_file(&p).ok();
    }

    #[test]
    fn multi_cursor_edit_then_undo_is_clean() {
        let mut b = multi("ab\ncd", &[c(1), c(4)], 1);
        b.insert("X");
        assert!(b.dirty);
        b.undo();
        assert!(!b.dirty);
    }

    #[test]
    fn no_op_edit_stays_clean() {
        let mut b = buf("ab", 0);
        b.backspace();
        assert!(!b.dirty);
        let mut d = Buffer::default();
        d.insert("a");
        d.undo();
        assert!(!d.dirty);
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

    // ---- multi-cursor ----

    fn s(anchor: usize, head: usize) -> Selection {
        Selection { anchor, head }
    }
    fn c(at: usize) -> Selection {
        Selection::caret(at)
    }
    /// Buffer with several selections; `primary` is the primary's head or anchor.
    fn multi(text: &str, sels: &[Selection], primary: usize) -> Buffer {
        let mut b = Buffer::from_str(text);
        let pi = sels
            .iter()
            .position(|s| s.head == primary || s.anchor == primary)
            .unwrap();
        b.set_all(sels.to_vec(), pi);
        b
    }
    fn heads(b: &Buffer) -> Vec<usize> {
        b.selections().iter().map(|s| s.head).collect()
    }

    #[test]
    fn normalize_merges_overlap_and_caret_at_edge() {
        let b = multi("abcdefgh", &[s(0, 3), s(2, 5), c(5), c(7), c(7)], 0);
        assert_eq!(b.selections(), vec![s(0, 5), c(7)]);
    }

    #[test]
    fn touching_selections_stay_separate() {
        let b = multi("abcd", &[s(0, 2), s(2, 4)], 2);
        assert_eq!(b.selections(), vec![s(0, 2), s(2, 4)]);
    }

    #[test]
    fn insert_at_all_cursors_shifts_offsets() {
        let mut b = multi("ab\ncd", &[c(1), c(4)], 1);
        b.insert("x");
        assert_eq!(b.text(), "axb\ncxd");
        assert_eq!(b.selections(), vec![c(2), c(6)]);
    }

    #[test]
    fn multi_cursor_typing_is_one_undo_step() {
        let mut b = multi("ab\ncd", &[c(1), c(4)], 1);
        b.insert("x");
        b.insert("y");
        assert_eq!(b.text(), "axyb\ncxyd");
        b.undo();
        assert_eq!(b.text(), "ab\ncd");
        assert_eq!(b.selections(), vec![c(1), c(4)]);
        b.redo();
        assert_eq!(b.text(), "axyb\ncxyd");
        assert_eq!(b.selections(), vec![c(3), c(8)]);
    }

    #[test]
    fn replace_many_is_one_undo_step_and_restores_cursors() {
        let mut b = multi("a1 a2 a3", &[c(0), c(8)], 8);
        b.replace_many(vec![(0..2, "bb".into()), (6..8, "c".into())]);
        assert_eq!(b.text(), "bb a2 c");
        assert_eq!(b.selections().len(), 1, "extra cursors dropped");
        b.undo();
        assert_eq!(b.text(), "a1 a2 a3");
        assert_eq!(b.selections(), vec![c(0), c(8)]);
        assert_eq!(b.sel, c(8));
        b.redo();
        assert_eq!(b.text(), "bb a2 c");
        assert_eq!(b.selections().len(), 1);
    }

    #[test]
    fn replace_many_handles_touching_and_empty() {
        let mut b = buf("abab", 0);
        b.replace_many(vec![(0..2, "x".into()), (2..4, "".into())]);
        assert_eq!(b.text(), "x");
        b.replace_many(vec![]);
        assert_eq!(b.text(), "x");
        b.undo();
        assert_eq!(b.text(), "abab");
    }

    #[test]
    fn select_ranges_makes_first_primary() {
        let mut b = buf("foo bar foo", 3);
        b.select_ranges(&[0..3, 8..11]);
        assert_eq!(b.sel, s(0, 3));
        assert_eq!(b.selections(), vec![s(0, 3), s(8, 11)]);
        b.insert("x");
        assert_eq!(b.text(), "x bar x");
        b.select_ranges(&[]);
        assert_eq!(b.text(), "x bar x");
        b.undo();
        assert_eq!(b.text(), "foo bar foo");
        assert_eq!(b.selections(), vec![s(0, 3), s(8, 11)]);
    }

    #[test]
    fn undo_redo_with_unequal_parts() {
        let mut b = multi("hello world", &[s(0, 5), c(11)], 0);
        b.insert("X");
        assert_eq!(b.text(), "X worldX");
        b.undo();
        assert_eq!(b.text(), "hello world");
        assert_eq!(b.selections(), vec![s(0, 5), c(11)]);
        b.redo();
        assert_eq!(b.text(), "X worldX");
        assert_eq!(b.selections(), vec![c(1), c(8)]);
    }

    #[test]
    fn backspace_skips_only_edge_cursor() {
        let mut b = multi("abc", &[c(0), c(2)], 2);
        b.backspace();
        assert_eq!(b.text(), "ac");
        assert_eq!(b.selections(), vec![c(0), c(1)]);
    }

    #[test]
    fn backspace_adjacent_carets_merge() {
        let mut b = multi("ab", &[c(1), c(2)], 2);
        b.backspace();
        assert_eq!(b.text(), "");
        assert_eq!(b.selections(), vec![c(0)]);
    }

    #[test]
    fn multi_newline_uses_each_lines_indent() {
        let mut b = multi("  a\nb", &[c(3), c(5)], 3);
        b.newline();
        assert_eq!(b.text(), "  a\n  \nb\n");
    }

    #[test]
    fn left_moves_all_and_merges() {
        let mut b = multi("abc", &[c(1), c(2)], 1);
        b.left(false);
        b.left(false);
        assert_eq!(b.selections(), vec![c(0)]);
    }

    #[test]
    fn primary_survives_moves_past_doc_end_and_shared_heads() {
        let mut b = multi("ab", &[c(0), c(2)], 2);
        b.right(false);
        assert_eq!(b.sel, c(2));
        let mut b = multi("abcd", &[s(0, 2), c(3)], 3);
        b.left(true);
        assert_eq!(b.sel, s(3, 2));
    }

    #[test]
    fn shift_right_extends_each() {
        let mut b = multi("abcd", &[c(0), c(2)], 0);
        b.right(true);
        assert_eq!(b.selections(), vec![s(0, 1), s(2, 3)]);
    }

    #[test]
    fn vertical_keeps_goal_per_cursor() {
        let mut b = multi("abcdef\nx\nabcdef\nabcdef\nx\nabcdef", &[c(5), c(19)], 5);
        b.vertical(1, false);
        assert_eq!(heads(&b), vec![8, 24]);
        b.vertical(1, false);
        assert_eq!(heads(&b), vec![14, 28]);
    }

    #[test]
    fn add_cursor_vertical_uses_goal() {
        let mut b = buf("long line\nab\nanother line", 7);
        b.add_cursor_vertical(1);
        assert_eq!(heads(&b), vec![7, 12]);
        b.add_cursor_vertical(1);
        assert_eq!(heads(&b), vec![7, 12, 20]);
        assert_eq!(b.sel, c(7));
    }

    #[test]
    fn add_next_occurrence_cycles() {
        let mut b = buf("foo bar foo", 1);
        b.add_next_occurrence();
        assert_eq!(b.selections(), vec![s(0, 3)]);
        b.add_next_occurrence();
        assert_eq!(b.selections(), vec![s(0, 3), s(8, 11)]);
        assert_eq!(b.sel, s(8, 11));
        b.add_next_occurrence();
        assert_eq!(b.selections(), vec![s(0, 3), s(8, 11)]);
    }

    #[test]
    fn add_next_occurrence_uses_char_offsets() {
        let mut b = buf("\u{e9}\u{e9} ab ab", 0);
        b.set_selection(s(3, 5));
        b.add_next_occurrence();
        assert_eq!(b.selections(), vec![s(3, 5), s(6, 8)]);
    }

    #[test]
    fn collapse_keeps_primary() {
        let mut b = multi("abcd", &[c(1), c(3)], 3);
        b.collapse();
        assert_eq!(b.selections(), vec![c(3)]);
        assert_eq!(b.sel, c(3));
    }

    #[test]
    fn set_selection_collapses() {
        let mut b = multi("abcd", &[c(1), c(3)], 3);
        b.set_selection(c(2));
        assert_eq!(b.selections(), vec![c(2)]);
    }

    #[test]
    fn replace_collapses_to_primary() {
        let mut b = multi("abcd", &[c(1), c(3)], 3);
        b.replace(0..1, "X");
        assert_eq!(b.text(), "Xbcd");
        assert_eq!(b.selections(), vec![c(1)]);
    }

    #[test]
    fn typing_through_replace_merges_undo() {
        let mut b = buf("", 0);
        b.replace(0..0, "a");
        b.replace(1..1, "b");
        b.replace(0..0, "c");
        assert_eq!(b.text(), "cab");
        b.undo();
        assert_eq!(b.text(), "ab");
        b.undo();
        assert_eq!(b.text(), "");
    }

    #[test]
    fn copy_text_joins_or_takes_lines() {
        let b = multi("ab\ncd", &[s(0, 1), s(3, 5)], 0);
        assert_eq!(b.copy_text(), "a\ncd");
        let b = multi("ab\ncd\nef", &[c(0), c(1), c(6)], 0);
        assert_eq!(b.copy_text(), "ab\nef\n");
    }

    #[test]
    fn paste_distributes_lines() {
        let mut b = multi("ab\ncd", &[c(1), c(4)], 1);
        b.paste("X\nY\n");
        assert_eq!(b.text(), "aXb\ncYd");
        let mut b = multi("ab\ncd", &[c(1), c(4)], 1);
        b.paste("Z\nW\nV");
        assert_eq!(b.text(), "aZ\nW\nVb\ncZ\nW\nVd");
        let mut b = buf("x", 0);
        b.paste("abc\n");
        assert_eq!(b.text(), "abc\nx");
    }

    #[test]
    fn cut_empty_carets_removes_lines() {
        let mut b = multi("ab\ncd\nef", &[c(0), c(1), c(7)], 0);
        assert_eq!(b.cut(), "ab\nef\n");
        assert_eq!(b.text(), "cd\n");
    }

    #[test]
    fn take_edited_line_reports_lowest_cursor() {
        let mut b = multi("a\nb\nc", &[c(4), c(2)], 4);
        b.insert("x");
        assert_eq!(b.take_edited_line(), Some(1));
    }

    #[test]
    fn merge_takes_direction_of_primary_selection() {
        let mut b = multi("abc", &[c(0), c(2)], 2);
        b.doc_start(true);
        assert_eq!(b.selections(), vec![s(2, 0)]);
    }

    #[test]
    fn merge_caret_into_reversed_stays_reversed() {
        let b = multi("abcdefgh", &[c(3), s(6, 3)], 6);
        assert_eq!(b.selections(), vec![s(6, 3)]);
    }

    #[test]
    fn add_next_occurrence_takes_word_before_caret() {
        let mut b = buf("foo bar foo", 3);
        b.add_next_occurrence();
        assert_eq!(b.selections(), vec![s(0, 3)]);
    }

    #[test]
    fn add_next_occurrence_without_word_leaves_caret() {
        let mut b = buf("foo\n", 4);
        b.add_next_occurrence();
        assert_eq!(b.selections(), vec![c(4)]);
    }

    #[test]
    fn add_next_occurrence_keeps_extra_selections() {
        let mut b = multi("foo bar", &[c(5), s(0, 3)], 5);
        b.add_next_occurrence();
        assert_eq!(b.selections(), vec![s(0, 3), s(4, 7)]);
    }

    #[test]
    fn merge_keeps_goals_of_surviving_cursors() {
        let mut b = multi("a\nb\nabcdef\nxy\nabcdef", &[c(0), c(2), c(19)], 0);
        b.vertical(-1, false);
        b.vertical(-1, false);
        assert_eq!(heads(&b), vec![0, 9]);
    }

    #[test]
    fn undo_replace_restores_extra_cursors() {
        let mut b = multi("abc", &[c(0), c(2)], 2);
        b.replace(0..0, "x");
        b.undo();
        assert_eq!(b.text(), "abc");
        assert_eq!(b.selections(), vec![c(0), c(2)]);
    }

    #[test]
    fn line_cut_then_paste_restores_lines() {
        let mut b = multi("a\nX\nb\nY\n", &[c(0), c(4)], 0);
        let clip = b.cut();
        assert_eq!(clip, "a\nb\n");
        assert_eq!(b.text(), "X\nY\n");
        b.paste(&clip);
        assert_eq!(b.text(), "a\nX\nb\nY\n");
    }

    #[test]
    fn line_paste_once_per_line() {
        let mut b = multi("ab\ncd", &[c(3), c(4)], 3);
        let clip = b.copy_text();
        b.paste(&clip);
        assert_eq!(b.text(), "ab\ncd\ncd");
        assert_eq!(b.selections(), vec![c(6), c(7)]);
    }

    #[test]
    fn line_paste_pairs_pieces_with_distinct_lines() {
        let mut b = multi("ab\ncd\nef", &[c(0), c(1), c(6)], 0);
        let clip = b.copy_text();
        b.paste(&clip);
        assert_eq!(b.text(), "ab\nab\ncd\nef\nef");
        assert_eq!(b.selections(), vec![c(3), c(4), c(12)]);
        b.undo();
        assert_eq!(b.selections(), vec![c(0), c(1), c(6)]);
        b.redo();
        assert_eq!(b.selections(), vec![c(3), c(4), c(12)]);
    }

    #[test]
    fn paste_blank_lines_is_not_a_no_op() {
        let mut b = multi("ab\ncd", &[c(1), c(4)], 1);
        b.paste("\n\n");
        assert_eq!(b.text(), "a\n\nb\nc\n\nd");
    }

    #[test]
    fn paste_normalizes_line_endings() {
        let mut b = buf("x", 0);
        b.paste("a\r\nb\rc");
        assert_eq!(b.text(), "a\nb\ncx");
    }

    #[test]
    fn rejects_non_utf8() {
        let p = std::env::temp_dir().join(format!("kiln-bin-{}", std::process::id()));
        fs::write(&p, [0xff, 0xfe, 0x00]).unwrap();
        assert!(Buffer::open(&p).is_err());
        fs::remove_file(&p).ok();
    }

    #[test]
    fn three_cursor_typing_is_one_undo_step() {
        let mut b = multi("xx\nyy\nzz", &[c(0), c(3), c(6)], 3);
        for t in ["a", "b", "#"] {
            b.insert(t);
        }
        assert_eq!(b.text(), "ab#xx\nab#yy\nab#zz");
        b.undo();
        assert_eq!(b.text(), "xx\nyy\nzz");
        assert_eq!(b.selections(), vec![c(0), c(3), c(6)]);
        assert_eq!(b.sel, c(3));
        assert!(b.undo.is_empty());
        b.redo();
        assert_eq!(b.text(), "ab#xx\nab#yy\nab#zz");
        assert_eq!(b.selections(), vec![c(3), c(9), c(15)]);
        assert!(b.redo.is_empty());
    }

    #[test]
    fn multi_cursor_space_breaks_undo_group_like_single() {
        // "# " is two steps with one cursor (space starts a new group); same at N cursors.
        let mut one = buf("", 0);
        one.insert("#");
        one.insert(" ");
        one.undo();
        assert_eq!(one.text(), "#");
        let mut b = multi("x\ny", &[c(0), c(2)], 0);
        b.insert("#");
        b.insert(" ");
        b.undo();
        assert_eq!(b.text(), "#x\n#y");
        b.undo();
        assert_eq!(b.text(), "x\ny");
    }

    #[test]
    fn multi_cursor_moving_one_cursor_breaks_undo_group() {
        let mut b = multi("xx\nyy", &[c(0), c(3)], 3);
        b.insert("a");
        b.move_to(b.sel.head - 1, false);
        b.insert("b");
        assert_eq!(b.text(), "abxx\nbayy");
        b.undo();
        assert_eq!(b.text(), "axx\nayy");
        b.undo();
        assert_eq!(b.text(), "xx\nyy");
    }

    #[test]
    fn multi_cursor_typing_after_save_is_a_new_step() {
        let (mut b, p) = saved_buf("multi", "xx\nyy");
        b.set_all(vec![c(0), c(3)], 0);
        b.insert("a");
        b.save().unwrap();
        b.insert("b");
        assert!(b.dirty);
        b.undo();
        assert_eq!(b.text(), "axx\nayy");
        assert!(!b.dirty);
        b.undo();
        assert_eq!(b.text(), "xx\nyy");
        assert!(b.dirty);
        fs::remove_file(&p).ok();
    }

    #[test]
    fn multi_cursor_backspace_steps_like_single() {
        // Backspace never merges with one cursor; same with several.
        let mut one = buf("abc", 3);
        one.backspace();
        one.backspace();
        one.undo();
        assert_eq!(one.text(), "ab");
        let mut b = multi("abc\nabc", &[c(3), c(7)], 3);
        b.backspace();
        b.backspace();
        b.undo();
        assert_eq!(b.text(), "ab\nab");
    }

    // ---- line commands ----

    /// Runs `cmd`, checks it is one clean-undoable step that restores text and
    /// selections both ways, and returns the buffer in its post-command state.
    fn one_step(mut b: Buffer, cmd: impl Fn(&mut Buffer)) -> Buffer {
        let (text0, sels0, sel0, n) = (b.text(), b.selections(), b.sel, b.undo.len());
        let dirty0 = b.dirty;
        cmd(&mut b);
        assert_eq!(b.undo.len(), n + 1, "exactly one undo step");
        assert!(b.dirty);
        let (text1, sels1, sel1) = (b.text(), b.selections(), b.sel);
        b.undo();
        assert_eq!((b.text(), b.selections(), b.sel), (text0, sels0, sel0));
        assert_eq!(b.dirty, dirty0);
        b.redo();
        assert_eq!((b.text(), b.selections(), b.sel), (text1, sels1, sel1));
        b
    }

    /// `cmd` changes nothing and records no undo step.
    fn no_op(mut b: Buffer, cmd: impl Fn(&mut Buffer)) {
        let (text0, sels0) = (b.text(), b.selections());
        cmd(&mut b);
        assert_eq!((b.text(), b.selections()), (text0, sels0));
        assert!(b.undo.is_empty() && !b.dirty);
    }

    #[test]
    fn duplicate_line_moves_caret_down() {
        let b = one_step(buf("ab\ncd", 1), Buffer::duplicate_lines);
        assert_eq!(b.text(), "ab\nab\ncd");
        assert_eq!(b.selections(), vec![c(4)]);
        let b = one_step(buf("ab", 2), Buffer::duplicate_lines);
        assert_eq!(b.text(), "ab\nab");
        assert_eq!(b.selections(), vec![c(5)]);
        let b = one_step(buf("", 0), Buffer::duplicate_lines);
        assert_eq!(b.text(), "\n");
        assert_eq!(b.selections(), vec![c(1)]);
        let b = one_step(buf("a\n", 2), Buffer::duplicate_lines);
        assert_eq!(b.text(), "a\n\n");
        assert_eq!(b.selections(), vec![c(3)]);
    }

    #[test]
    fn duplicate_selection_selects_copy() {
        let b = one_step(multi("abc", &[s(0, 2)], 0), Buffer::duplicate_lines);
        assert_eq!(b.text(), "ababc");
        assert_eq!(b.selections(), vec![s(2, 4)]);
        let b = one_step(multi("abc", &[s(2, 0)], 0), Buffer::duplicate_lines);
        assert_eq!(b.selections(), vec![s(4, 2)]);
    }

    #[test]
    fn duplicate_multi_cursor_once_per_line() {
        let b = one_step(
            multi("ab\ncd", &[c(0), c(1), c(4)], 1),
            Buffer::duplicate_lines,
        );
        assert_eq!(b.text(), "ab\nab\ncd\ncd");
        assert_eq!(b.selections(), vec![c(3), c(4), c(10)]);
        assert_eq!(b.sel, c(4));
        // A selection and a caret on one line.
        let b = one_step(multi("abcd", &[s(0, 1), c(3)], 3), Buffer::duplicate_lines);
        assert_eq!(b.text(), "abcd\naabcd");
        assert_eq!(b.selections(), vec![s(6, 7), c(9)]);
    }

    #[test]
    fn line_commands_do_not_merge_with_typing() {
        let mut b = buf("ab", 2);
        b.insert("x");
        b.duplicate_lines();
        b.insert("y");
        b.undo();
        assert_eq!(b.text(), "abx\nabx");
        b.undo();
        assert_eq!(b.text(), "abx");
    }

    #[test]
    fn delete_lines_keeps_column() {
        let b = one_step(buf("ab\ncd\nef", 4), Buffer::delete_lines);
        assert_eq!(b.text(), "ab\nef");
        assert_eq!(b.selections(), vec![c(4)]);
        // Last line: takes the newline before it, caret goes up.
        let b = one_step(buf("abc\nd", 5), Buffer::delete_lines);
        assert_eq!(b.text(), "abc");
        assert_eq!(b.selections(), vec![c(1)]);
        let b = one_step(buf("ab", 1), Buffer::delete_lines);
        assert_eq!(b.text(), "");
        assert_eq!(b.selections(), vec![c(0)]);
        // Column clamps to the shorter next line.
        let b = one_step(buf("abcd\nx", 3), Buffer::delete_lines);
        assert_eq!(b.text(), "x");
        assert_eq!(b.selections(), vec![c(1)]);
        no_op(buf("", 0), Buffer::delete_lines);
    }

    #[test]
    fn delete_lines_selection_and_multi() {
        // Selection ending at column 0 does not take that line.
        let b = one_step(multi("ab\ncd\nef", &[s(1, 6)], 1), Buffer::delete_lines);
        assert_eq!(b.text(), "ef");
        assert_eq!(b.selections(), vec![c(0)]);
        let b = one_step(
            multi("a\nb\nc\nd", &[c(0), c(2), c(6)], 2),
            Buffer::delete_lines,
        );
        assert_eq!(b.text(), "c");
        assert_eq!(b.selections(), vec![c(0)]);
    }

    #[test]
    fn move_lines_up_down() {
        let up = |b: &mut Buffer| b.move_lines(true);
        let down = |b: &mut Buffer| b.move_lines(false);
        let b = one_step(buf("a\nbc\nd", 3), up);
        assert_eq!(b.text(), "bc\na\nd");
        assert_eq!(b.selections(), vec![c(1)]);
        let b = one_step(buf("a\nbc\nd", 3), down);
        assert_eq!(b.text(), "a\nd\nbc");
        assert_eq!(b.selections(), vec![c(5)]);
        no_op(buf("a\nb", 1), up);
        no_op(buf("a\nb", 2), down);
        no_op(buf("", 0), up);
    }

    #[test]
    fn move_lines_blocks_and_edges() {
        let down = |b: &mut Buffer| b.move_lines(false);
        let b = one_step(multi("a\nb\nc\nd", &[s(2, 5)], 2), down);
        assert_eq!(b.text(), "a\nd\nb\nc");
        assert_eq!(b.selections(), vec![s(4, 7)]);
        // Two blocks move independently.
        let b = one_step(multi("a\nb\nc\nd", &[c(2), c(6)], 2), |b| {
            b.move_lines(true)
        });
        assert_eq!(b.text(), "b\na\nd\nc");
        assert_eq!(b.selections(), vec![c(0), c(4)]);
        // Adjacent cursors move as one block.
        let b = one_step(multi("a\nb\nc", &[c(0), c(2)], 0), down);
        assert_eq!(b.text(), "c\na\nb");
        assert_eq!(b.selections(), vec![c(2), c(4)]);
        // A block at the edge stays; the other one moves.
        let b = one_step(multi("a\nb\nc", &[c(0), c(4)], 0), |b| b.move_lines(true));
        assert_eq!(b.text(), "a\nc\nb");
        assert_eq!(b.selections(), vec![c(0), c(2)]);
    }

    #[test]
    fn select_lines_grows_by_a_line() {
        let mut b = buf("ab\ncd\nef", 1);
        b.select_lines();
        assert_eq!(b.selections(), vec![s(0, 3)]);
        b.select_lines();
        assert_eq!(b.selections(), vec![s(0, 6)]);
        b.select_lines();
        assert_eq!(b.selections(), vec![s(0, 8)]);
        b.select_lines();
        assert_eq!(b.selections(), vec![s(0, 8)]);
        assert!(b.undo.is_empty());
        let mut b = multi("ab\ncd\nef", &[c(0), c(7)], 7);
        b.select_lines();
        assert_eq!(b.selections(), vec![s(0, 3), s(6, 8)]);
        assert_eq!(b.sel, s(6, 8));
        let mut b = buf("", 0);
        b.select_lines();
        assert_eq!(b.selections(), vec![c(0)]);
    }

    #[test]
    fn indent_and_outdent() {
        let b = one_step(buf("ab\ncd", 1), Buffer::indent);
        assert_eq!(b.text(), "    ab\ncd");
        assert_eq!(b.selections(), vec![c(5)]);
        let b = one_step(b, Buffer::outdent);
        assert_eq!(b.text(), "ab\ncd");
        assert_eq!(b.selections(), vec![c(1)]);
        let b = one_step(buf("\tab", 1), Buffer::indent);
        assert_eq!(b.text(), "\t\tab");
        let b = one_step(buf("\t  ab", 4), Buffer::outdent);
        assert_eq!(b.text(), "  ab");
        assert_eq!(b.selections(), vec![c(3)]);
        let b = one_step(buf("  ab", 1), Buffer::outdent);
        assert_eq!(b.text(), "ab");
        assert_eq!(b.selections(), vec![c(0)]);
        no_op(buf("ab", 1), Buffer::outdent);
    }

    #[test]
    fn indent_selection_and_multi() {
        // Whole-line selection keeps its column-0 start; end at column 0 is not touched.
        let b = one_step(multi("ab\ncd\nef", &[s(0, 6)], 0), Buffer::indent);
        assert_eq!(b.text(), "    ab\n    cd\nef");
        assert_eq!(b.selections(), vec![s(0, 14)]);
        let b = one_step(multi("ab\ncd\nef", &[s(4, 1)], 4), Buffer::indent);
        assert_eq!(b.text(), "    ab\n    cd\nef");
        assert_eq!(b.selections(), vec![s(12, 5)]);
        // Two cursors on one line indent it once.
        let b = one_step(multi("ab", &[c(0), c(2)], 0), Buffer::indent);
        assert_eq!(b.text(), "    ab");
        assert_eq!(b.selections(), vec![c(4), c(6)]);
        let b = one_step(multi("    ab\n  cd", &[s(1, 9)], 1), Buffer::outdent);
        assert_eq!(b.text(), "ab\ncd");
        assert_eq!(b.selections(), vec![s(0, 3)]);
    }

    #[test]
    fn split_into_lines_per_line() {
        let mut b = multi("ab\ncd\nef", &[s(1, 7)], 1);
        b.split_into_lines();
        assert_eq!(b.selections(), vec![s(1, 2), s(3, 5), s(6, 7)]);
        let mut b = multi("ab\ncd\nef", &[s(0, 6)], 0);
        b.split_into_lines();
        assert_eq!(b.selections(), vec![s(0, 2), s(3, 5)]);
        // One line plus its newline (Ctrl+L then Ctrl+Shift+L) drops the newline.
        let mut b = multi("ab\ncd", &[s(0, 3)], 0);
        b.split_into_lines();
        assert_eq!(b.selections(), vec![s(0, 2)]);
        let mut b = multi("a\n\nb", &[s(0, 4)], 0);
        b.split_into_lines();
        assert_eq!(b.selections(), vec![s(0, 1), c(2), s(3, 4)]);
        let mut b = multi("abc d", &[s(2, 0), c(4)], 4);
        b.split_into_lines();
        assert_eq!(b.selections(), vec![s(2, 0), c(4)]);
        assert_eq!(b.sel, c(4));
        assert!(b.undo.is_empty());
    }

    #[test]
    fn join_lines_eats_indent() {
        let b = one_step(buf("ab\n   cd\nef", 1), Buffer::join_lines);
        assert_eq!(b.text(), "ab cd\nef");
        assert_eq!(b.selections(), vec![c(1)]);
        no_op(buf("ab", 1), Buffer::join_lines);
        no_op(buf("", 0), Buffer::join_lines);
        let b = one_step(buf("a\n", 0), Buffer::join_lines);
        assert_eq!(b.text(), "a ");
    }

    #[test]
    fn line_commands_on_empty_and_trailing_newline() {
        let b = one_step(buf("", 0), Buffer::indent);
        assert_eq!(b.text(), "    ");
        assert_eq!(b.selections(), vec![c(4)]);
        no_op(buf("", 0), Buffer::outdent);
        no_op(buf("", 0), Buffer::split_into_lines);
        // The empty last line of a file ending in "\n" is a real line.
        let b = one_step(buf("a\nb\n", 2), |b| b.move_lines(false));
        assert_eq!(b.text(), "a\n\nb");
        assert_eq!(b.selections(), vec![c(3)]);
        let b = one_step(buf("a\n", 2), Buffer::delete_lines);
        assert_eq!(b.text(), "a");
        assert_eq!(b.selections(), vec![c(0)]);
    }

    #[test]
    fn line_command_undo_to_save_point_is_clean() {
        let (mut b, p) = saved_buf("linecmd", "ab\ncd");
        b.save().unwrap();
        b.move_lines(true);
        assert!(b.dirty);
        b.undo();
        assert!(!b.dirty);
        b.redo();
        assert!(b.dirty);
        fs::remove_file(&p).ok();
    }

    #[test]
    fn join_lines_selection_and_multi() {
        // A multi-line selection joins only its own lines.
        let b = one_step(multi("a\nb\nc\nd", &[s(0, 5)], 0), Buffer::join_lines);
        assert_eq!(b.text(), "a b c\nd");
        assert_eq!(b.selections(), vec![s(0, 5)]);
        let b = one_step(multi("a\nb\nc", &[c(0), c(1)], 0), Buffer::join_lines);
        assert_eq!(b.text(), "a b\nc");
        assert_eq!(b.selections(), vec![c(0), c(1)]);
    }

    #[test]
    fn restore_selections_brings_back_every_cursor_and_the_primary() {
        let mut b = multi("ab\ncd\nef", &[s(0, 1), c(4), c(7)], 4);
        let saved = b.save_selections();
        b.set_selection(c(2));
        b.restore_selections(&saved);
        assert_eq!(b.selections(), vec![s(0, 1), c(4), c(7)]);
        assert_eq!(b.sel, c(4));
        assert!(!b.dirty);
    }

    #[test]
    fn restore_selections_clamps_to_shorter_text() {
        let mut b = Buffer::from_str("abcdef");
        b.set_selection(c(6));
        let saved = b.save_selections();
        b.select_all();
        b.replace(0..6, "ab");
        b.restore_selections(&saved);
        assert_eq!(b.selections(), vec![c(2)]);
    }

    #[test]
    fn goto_target_clamps_line_and_column() {
        let b = Buffer::from_str("ab\n    cd\n");
        assert_eq!(b.goto_target(0, Some(1)), 1);
        assert_eq!(b.goto_target(0, Some(9)), 2);
        assert_eq!(b.goto_target(1, Some(0)), 3);
        assert_eq!(b.goto_target(9, Some(0)), 10);
        assert_eq!(b.goto_target(2, Some(5)), 10);
    }

    #[test]
    fn goto_target_without_column_is_first_non_blank() {
        let b = Buffer::from_str("ab\n    cd\n\t\n");
        assert_eq!(b.goto_target(0, None), 0);
        assert_eq!(b.goto_target(1, None), 7);
        assert_eq!(b.goto_target(2, None), 11);
        assert_eq!(b.goto_target(3, None), 12);
    }
}
