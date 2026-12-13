//! Text buffer: rope storage, multiple selections, undo/redo, load/save.
//! All positions are char indices into the rope. No UI code lives here.

use ropey::{Rope, RopeSlice};
use std::{
    cell::{Cell, RefCell},
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
};

#[path = "buffer_format.rs"]
mod format;
pub use format::detect_indent;

/// A buffer's selections, primary first.
#[derive(Clone, Debug)]
pub struct SavedSelections(Vec<Selection>);

impl SavedSelections {
    /// Primary first; must not be empty.
    pub fn new(sels: Vec<Selection>) -> Self {
        Self(sels)
    }

    pub fn as_slice(&self) -> &[Selection] {
        &self.0
    }
}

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

/// Most edit parts kept for the folds between two `take_line_edits` (a background tab's
/// Replace All may never be taken); past it the folds fall back to one changed span.
const MAX_LINE_PARTS: usize = 1 << 20;

/// One replaced range of an edit; `at` is in pre-edit coordinates.
struct Part {
    at: usize,
    removed: String,
    inserted: String,
}

impl Part {
    /// For `Buffer::mark_lines`.
    fn lines(&self) -> (usize, &str, &str) {
        (self.at, &self.removed, &self.inserted)
    }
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

/// `shift` for many positions over the same parts, in O(log parts) each.
struct Shift<'a> {
    parts: &'a [(Range<usize>, String)],
    /// Chars each part inserts.
    ins: Vec<usize>,
    /// Net chars the parts before each one add; one more entry for all of them.
    delta: Vec<isize>,
}

impl<'a> Shift<'a> {
    fn new(parts: &'a [(Range<usize>, String)]) -> Self {
        debug_assert!(parts.windows(2).all(|w| w[0].0.end <= w[1].0.start));
        let ins: Vec<usize> = parts.iter().map(|(_, t)| t.chars().count()).collect();
        let mut delta = Vec::with_capacity(parts.len() + 1);
        let mut d = 0isize;
        delta.push(d);
        for ((r, _), n) in parts.iter().zip(&ins) {
            d += *n as isize - r.len() as isize;
            delta.push(d);
        }
        Self { parts, ins, delta }
    }

    fn at(&self, p: usize, after: bool) -> usize {
        let past = |r: &Range<usize>| r.start > p || (r.start == p && r.is_empty() && !after);
        // The part `shift`'s scan stops at: the first past `p` or holding it.
        let k = self.parts.partition_point(|(r, _)| !past(r) && p >= r.end);
        let delta = self.delta[k];
        match self.parts.get(k) {
            Some((r, _)) if !past(r) => {
                (r.start as isize + delta + if after { self.ins[k] as isize } else { 0 }) as usize
            }
            _ => (p as isize + delta) as usize,
        }
    }
}

#[derive(Default)]
pub struct Buffer {
    rope: Rope,
    /// Whether the text holds a line break LSP doesn't count (`lsp::odd_breaks`); None until
    /// scanned, and again after an edit removes text from one that has some.
    odd_breaks: Cell<Option<bool>>,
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
    /// Old Mac line ends: lone `\r`, written back on save. Never set with `crlf`.
    pub cr: bool,
    /// What a save writes the text as.
    pub encoding: crate::encoding::Encoding,
    /// Reopen with Encoding's choice: reloads decode as this instead of guessing.
    pub forced_encoding: Option<crate::encoding::Encoding>,
    /// The file's own indentation, from `detect_indent` at open.
    detected_indent: Option<(bool, Option<usize>)>,
    /// Indent Using Spaces / Tab Width / Convert Indentation's choice for this buffer.
    pub use_spaces: Option<bool>,
    pub tab_width: Option<usize>,
    /// Text differs from the last save (or open); derived from `saved_at`.
    pub dirty: bool,
    /// `undo.len()` at the last save (or open).
    saved_at: usize,
    /// The saved state was truncated out of the history and can't be reached by undo/redo.
    /// (A pair rather than `Option` so the derived `Default` starts clean.)
    saved_lost: bool,
    /// Lowest line changed since the last `take_edited_line`.
    edited_from: Option<usize>,
    /// Fewest trailing lines left untouched by the edits since the last `take_edited_tail`.
    edited_tail: Option<usize>,
    /// Each edit since the last `take_line_edits` as its parts' lines, for the folds.
    line_edits: Vec<Vec<(usize, usize, usize)>>,
    /// Parts in `line_edits`; past `MAX_LINE_PARTS` they are dropped and this is `usize::MAX`.
    line_parts: usize,
    /// The file's modified time at the last open, save or reload.
    pub disk_mtime: Option<std::time::SystemTime>,
    /// Bumped on every text change.
    version: u64,
    /// Selections before each selection-only change, with the `version` they belong to.
    sel_history: Vec<(Sels, u64)>,
    /// One indent level for lines not indented with a tab; empty means 4 spaces.
    pub indent_unit: String,
    pub prefs: Prefs,
    /// Bookmarked line starts, ascending; `splice` carries them through edits.
    bookmarks: Vec<usize>,
    /// Sublime's mark (Ctrl+K Ctrl+Space): the selections it was set at; `splice` moves them.
    mark: Vec<Selection>,
    /// Fewest undo steps held since the last `undo_mark`.
    undo_low: usize,
    /// While `Some`, every splice as `(at, removed chars, inserted chars)`, in the order
    /// applied: snippet fields follow edits through it.
    edit_log: Option<Vec<(usize, usize, usize)>>,
}

/// How many bytes `a` and `b` (chunks of two texts, from the start, or from the end if `rev`)
/// have in common. Chunks the texts share are skipped by address, the rest compared whole.
fn common_bytes<'a>(
    mut a: impl Iterator<Item = &'a str>,
    mut b: impl Iterator<Item = &'a str>,
    rev: bool,
) -> usize {
    let (mut x, mut y, mut n): (&[u8], &[u8], usize) = (&[], &[], 0);
    loop {
        if x.is_empty() {
            match a.next() {
                Some(c) => x = c.as_bytes(),
                None => return n,
            }
            continue;
        }
        if y.is_empty() {
            match b.next() {
                Some(c) => y = c.as_bytes(),
                None => return n,
            }
            continue;
        }
        let k = x.len().min(y.len());
        let (p, q) = if rev {
            (&x[x.len() - k..], &y[y.len() - k..])
        } else {
            (&x[..k], &y[..k])
        };
        if p.as_ptr() != q.as_ptr() && p != q {
            let same = if rev {
                p.iter()
                    .rev()
                    .zip(q.iter().rev())
                    .take_while(|(c, d)| c == d)
                    .count()
            } else {
                p.iter().zip(q).take_while(|(c, d)| c == d).count()
            };
            return n + same;
        }
        n += k;
        if rev {
            (x, y) = (&x[..x.len() - k], &y[..y.len() - k]);
        } else {
            (x, y) = (&x[k..], &y[k..]);
        }
    }
}

/// How many chars `old` and `new` share at the start, then at the end of the rest, given that
/// they share at least their first `head` and last `tail`. Found a chunk at a time: equal bytes
/// up to a char boundary are equal chars.
fn common_ends(old: &Rope, new: &Rope, head: usize, tail: usize) -> (usize, usize) {
    let (ol, nl) = (old.len_chars(), new.len_chars());
    let head = head.min(ol.min(nl));
    let (o, n) = (old.slice(head..), new.slice(head..));
    let pre = head + o.byte_to_char(common_bytes(o.chunks(), n.chunks(), false));
    let most = ol.min(nl) - pre;
    if tail >= most {
        return (pre, most);
    }
    // The rest between the shared start and the known shared end, compared from its end.
    let (o, n) = (old.slice(pre..ol - tail), new.slice(pre..nl - tail));
    fn back(r: RopeSlice<'_>) -> ropey::iter::Chunks<'_> {
        r.chunks_at_byte(r.len_bytes()).0.reversed()
    }
    let at = o.len_bytes() - common_bytes(back(o), back(n), true);
    let first = o.byte_to_char(at);
    let first = first + usize::from(o.char_to_byte(first) < at);
    (pre, tail + o.len_chars() - first)
}

/// Where an undo group starts; see `Buffer::group_undo`.
pub struct UndoMark {
    steps: usize,
    rope: Rope,
    sels: Sels,
}

fn mtime(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The `word_separators` setting: which chars make up words (see `is_word`).
#[derive(Clone, Debug, PartialEq)]
pub struct WordSeps {
    src: std::sync::Arc<str>,
    /// Bit `c` set for each ASCII separator `c`.
    ascii: u128,
    other: std::sync::Arc<[char]>,
}

impl WordSeps {
    pub fn new(seps: &str) -> Self {
        let ascii = seps
            .chars()
            .filter(char::is_ascii)
            .fold(0u128, |m, c| m | 1 << c as u32);
        let other = seps.chars().filter(|c| !c.is_ascii()).collect();
        Self {
            src: seps.into(),
            ascii,
            other,
        }
    }

    pub fn src(&self) -> &str {
        &self.src
    }

    /// ASCII: anything but white space, control chars and the separators. Other chars:
    /// letters and digits that are not separators, so Unicode punctuation keeps ending words.
    pub fn is_word(&self, c: char) -> bool {
        if c.is_ascii() {
            (self.ascii >> c as u32) & 1 == 0 && c.is_ascii_graphic()
        } else {
            c.is_alphanumeric() && !self.other.contains(&c)
        }
    }
}

impl Default for WordSeps {
    fn default() -> Self {
        Self::new(crate::settings::WORD_SEPARATORS)
    }
}

/// Settings an edit reads, copied in by the editor (`Editor::sync_prefs`).
#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    /// `auto_match_enabled`.
    pub auto_match: bool,
    pub words: WordSeps,
    /// `auto_indent`: Enter keeps the line's indentation.
    pub auto_indent: bool,
    /// `smart_indent`: Enter after an opening bracket indents one level more.
    pub smart_indent: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            auto_match: true,
            words: WordSeps::default(),
            auto_indent: true,
            smart_indent: true,
        }
    }
}

/// Byte ranges of whole-word, case-sensitive matches of `word` in `text`.
pub fn word_hits(text: &str, word: &str, seps: &WordSeps) -> Vec<Range<usize>> {
    if word.is_empty() {
        return vec![];
    }
    let is_word = |c| seps.is_word(c);
    text.match_indices(word)
        .map(|(i, _)| i..i + word.len())
        .filter(|r| {
            !text[..r.start].chars().next_back().is_some_and(is_word)
                && !text[r.end..].chars().next().is_some_and(is_word)
        })
        .collect()
}

impl Buffer {
    pub fn from_str(text: &str) -> Self {
        let crlf = text.contains("\r\n");
        let cr = !crlf && text.contains('\r') && !text.contains('\n');
        // Copying the whole text to normalise it was ~1 ms of a 4 MB open; skip it for LF files.
        let rope = if crlf {
            Rope::from_str(&text.replace("\r\n", "\n"))
        } else if cr {
            Rope::from_str(&text.replace('\r', "\n"))
        } else {
            Rope::from_str(text)
        };
        Self {
            rope,
            crlf,
            cr,
            ..Default::default()
        }
    }

    /// Unsaved text put back by a session restore: dirty until saved, even after undo.
    pub fn unsaved(
        text: &str,
        path: Option<PathBuf>,
        crlf: bool,
        disk_mtime: Option<std::time::SystemTime>,
    ) -> Self {
        let mut buf = Self::from_str(text);
        buf.path = path;
        buf.crlf = crlf;
        buf.disk_mtime = disk_mtime;
        buf.detected_indent = detect_indent(text);
        buf.saved_lost = true;
        buf.update_dirty();
        buf
    }

    /// Open `path`, guessing its encoding, line ending and indentation.
    pub fn open(path: &Path) -> io::Result<Self> {
        if crate::image_view::is_image(path) {
            return crate::image_view::stub(path);
        }
        Self::open_as(path, None)
    }

    /// Replace the text with the file's current contents, keeping the caret's line. Clears
    /// undo history, which belongs to the old text.
    pub fn reload(&mut self) -> io::Result<()> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no path"))?;
        let line = self.cursor_pos().0;
        let mut fresh = Self::open_as(&path, self.forced_encoding)?;
        (fresh.use_spaces, fresh.tab_width) = (self.use_spaces, self.tab_width);
        fresh.sel = Selection::caret(fresh.line_start(line.min(fresh.len_lines() - 1)));
        fresh.edited_from = Some(0);
        // Bookmarks stay on their line numbers, as far as the new text reaches.
        let lines: Vec<usize> = self.bookmarks.iter().map(|&c| self.line_of(c)).collect();
        fresh.bookmarks = lines
            .into_iter()
            .filter(|&l| l < fresh.len_lines())
            .map(|l| fresh.line_start(l))
            .collect();
        fresh.bookmarks.dedup();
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
        fs::write(path, self.file_bytes()?)?;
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
        self.mark_tail(&stored[stored.len() - 1]);
        self.mark_lines(stored.iter().map(Part::lines));
        // Descending, so each stored `at` is still valid when applied.
        for p in stored.iter().rev() {
            self.splice(p.at, p.removed.chars().count(), &p.inserted);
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

    /// Replace `n` chars at `at` with `text`, carrying bookmarks along: one at an insertion
    /// point moves past it, one in removed text clamps into the new text.
    fn splice(&mut self, at: usize, n: usize, text: &str) {
        self.rope.remove(at..at + n);
        self.rope.insert(at, text);
        match self.odd_breaks.get() {
            Some(false) if crate::lsp::has_odd_break(text) => self.odd_breaks.set(Some(true)),
            Some(true) if n > 0 => self.odd_breaks.set(None),
            _ => {}
        }
        if let Some(log) = &mut self.edit_log {
            log.push((at, n, text.chars().count()));
        }
        if self.bookmarks.is_empty() && self.mark.is_empty() {
            return;
        }
        let ins = text.chars().count();
        let shift = |p: usize| {
            if p >= at + n {
                p + ins - n
            } else if p >= at {
                p.min(at + ins)
            } else {
                p
            }
        };
        for m in &mut self.mark {
            (m.anchor, m.head) = (shift(m.anchor), shift(m.head));
        }
        for i in 0..self.bookmarks.len() {
            let p = shift(self.bookmarks[i]);
            self.bookmarks[i] = self.rope.line_to_char(self.rope.char_to_line(p));
        }
        self.bookmarks.dedup();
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
        if let (Some(first), Some(last)) = (stored.first(), stored.last()) {
            self.mark_edited(first.at);
            self.mark_tail(last);
            self.mark_lines(stored.iter().map(Part::lines));
        }
        for p in stored.iter().rev() {
            self.splice(p.at, p.removed.chars().count(), &p.inserted);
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

    /// `replace_keeping_selections`, also carrying `ranges` (char offsets, such as an IME
    /// composition) through the edits: text inserted at either end stays outside them.
    pub fn replace_keeping_ranges(
        &mut self,
        edits: Vec<(Range<usize>, String)>,
        ranges: &mut [Range<usize>],
    ) {
        let sh = Shift::new(&edits);
        for r in ranges.iter_mut() {
            let start = sh.at(r.start, true);
            *r = start..sh.at(r.end, false).max(start);
        }
        self.replace_keeping_selections(edits);
    }

    /// `replace_many` (one undo step), with every selection carried through the edits instead
    /// of collapsing to one caret. `edits` must be ascending and disjoint.
    pub fn replace_keeping_selections(&mut self, edits: Vec<(Range<usize>, String)>) {
        let all = self.all();
        let primary = all.iter().position(|s| *s == self.sel).unwrap_or(0);
        let sh = Shift::new(&edits);
        let mapped: Vec<_> = all
            .iter()
            .map(|s| Selection {
                anchor: sh.at(s.anchor, s.anchor >= s.head),
                head: sh.at(s.head, s.head >= s.anchor),
            })
            .collect();
        let n = self.undo.len();
        self.replace_many(edits);
        self.set_all(mapped, primary);
        if self.undo.len() > n {
            let after = self.state();
            self.undo.last_mut().unwrap().after = after;
        }
    }

    /// Replace one range per selection (ascending, disjoint) as one undo step, leaving a caret
    /// after each insertion. Undo brings back the selections from before.
    pub fn replace_each(&mut self, edits: Vec<(Range<usize>, String)>) {
        let Some(first) = edits.first() else { return };
        debug_assert_eq!(edits.len(), self.all().len());
        let (before, n) = (self.state(), self.undo.len());
        let at = |r: &Range<usize>| Selection {
            anchor: r.start,
            head: r.end,
        };
        let pi = self.primary_index(&self.all());
        (self.sel, self.extra) = (
            at(&first.0),
            edits[1..].iter().map(|(r, _)| at(r)).collect(),
        );
        // `edit` takes the primary from `sel`'s place in the sorted list.
        if pi > 0 {
            self.extra.insert(0, self.sel);
            self.sel = self.extra.remove(pi);
        }
        self.goals.clear();
        self.edit(edits);
        if self.undo.len() > n {
            self.undo.last_mut().unwrap().before = before;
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
        let pairs = self.prefs.auto_match
            && all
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

    /// Leading whitespace of `line`.
    fn indent_of(&self, line: usize) -> String {
        self.line_text(line)
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect()
    }

    /// Text Enter puts in place of `r`, and the caret's offset in it: the line's indent,
    /// one unit more after an opening bracket, and a closer right after it on its own line.
    /// Without `prefs.smart_indent` just the indent; without `prefs.auto_indent` nothing.
    fn line_break(&self, r: Range<usize>) -> (String, usize) {
        if !self.prefs.auto_indent {
            return ("\n".into(), 1);
        }
        let indent = self.indent_of(self.line_of(r.start));
        if !self.prefs.smart_indent {
            let n = 1 + indent.chars().count();
            return (format!("\n{indent}"), n);
        }
        let unit = self.unit_for(&indent);
        let unit = unit.as_str();
        let prev = r.start.checked_sub(1).and_then(|i| self.rope.get_char(i));
        let next = self.rope.get_char(r.end);
        let text = match (prev, next) {
            (Some('('), Some(')')) | (Some('['), Some(']')) | (Some('{'), Some('}')) => {
                let caret = 1 + indent.chars().count() + unit.len();
                return (format!("\n{indent}{unit}\n{indent}"), caret);
            }
            (Some('(' | '[' | '{'), _) => format!("\n{indent}{unit}"),
            _ => format!("\n{indent}"),
        };
        let n = text.chars().count();
        (text, n)
    }

    /// Whether Shift+Tab unindents when `shift_tab_unindent` is off, as in Sublime: a caret or
    /// selection head in its line's indentation, or a selection over several lines.
    pub fn shift_tab_unindents(&self) -> bool {
        self.all().iter().any(|s| {
            let r = s.range();
            let line = self.line_of(s.head);
            self.line_of(r.start) != self.line_of(r.end)
                || (self.rope.slice(self.line_start(line)..s.head).chars())
                    .all(|c| c == ' ' || c == '\t')
        })
    }

    /// Enter at each cursor, auto-indenting (see `line_break`).
    pub fn newline(&mut self) {
        let all = self.all();
        let breaks: Vec<_> = all.iter().map(|s| self.line_break(s.range())).collect();
        let parts: Vec<_> = all
            .iter()
            .zip(&breaks)
            .map(|(s, (t, _))| (s.range(), t.clone()))
            .collect();
        let sh = Shift::new(&parts);
        let sels = all
            .iter()
            .zip(&breaks)
            .map(|(s, (_, off))| Selection::caret(sh.at(s.range().start, false) + off))
            .collect();
        let pi = self.primary_index(&all);
        self.commit(parts, sels, pi);
    }

    /// Ctrl+Enter / Ctrl+Shift+Enter: open a line below / above each cursor's line,
    /// with that line's indent (below also indents after an opening bracket).
    fn insert_line(&mut self, below: bool) {
        let all = self.all();
        let mut lines: Vec<usize> = all.iter().map(|s| self.line_of(s.head)).collect();
        lines.dedup();
        let parts: Vec<(Range<usize>, String, usize)> = lines
            .iter()
            .map(|&l| {
                if below {
                    let end = self.line_end(l);
                    let (t, off) = self.line_break(end..end);
                    (end..end, t, off)
                } else {
                    let indent = match self.prefs.auto_indent {
                        true => self.indent_of(l),
                        false => String::new(),
                    };
                    let n = indent.chars().count();
                    let start = self.line_start(l);
                    (start..start, indent + "\n", n)
                }
            })
            .collect();
        let sels = all
            .iter()
            .map(|s| {
                let k = lines.binary_search(&self.line_of(s.head)).unwrap();
                let (r, _, off) = &parts[k];
                Selection::caret(
                    r.start
                        + off
                        + parts[..k]
                            .iter()
                            .map(|p| p.1.chars().count())
                            .sum::<usize>(),
                )
            })
            .collect();
        let pi = self.primary_index(&all);
        self.commit(
            parts.into_iter().map(|(r, t, _)| (r, t)).collect(),
            sels,
            pi,
        );
    }

    pub fn insert_line_after(&mut self) {
        self.insert_line(true);
    }

    pub fn insert_line_before(&mut self) {
        self.insert_line(false);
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
        // The reverse edit, at where each part sits now.
        let mut d = 0isize;
        let back: Vec<_> = (e.parts.iter())
            .map(|p| {
                let at = p.at.saturating_add_signed(d);
                d += p.inserted.chars().count() as isize - p.removed.chars().count() as isize;
                (at, p.inserted.as_str(), p.removed.as_str())
            })
            .collect();
        self.mark_lines(back.into_iter());
        // Ascending: parts below are already reverted, so `at` is valid.
        for p in &e.parts {
            self.splice(p.at, p.inserted.chars().count(), &p.removed);
        }
        // Now in pre-edit coordinates, where the last part spans its removed text.
        self.mark_tail(&e.parts[e.parts.len() - 1]);
        (self.sel, self.extra) = e.before.clone();
        self.undo_low = self.undo_low.min(self.undo.len());
        self.redo.push(e);
        self.after_history();
    }

    pub fn redo(&mut self) {
        let Some(e) = self.redo.pop() else { return };
        self.mark_edited(e.parts[0].at);
        self.mark_tail(&e.parts[e.parts.len() - 1]);
        self.mark_lines(e.parts.iter().map(Part::lines));
        for p in e.parts.iter().rev() {
            self.splice(p.at, p.removed.chars().count(), &p.inserted);
        }
        (self.sel, self.extra) = e.after.clone();
        self.undo.push(e);
        self.after_history();
    }

    /// Run `f`; if it changed only the selections, remember the old ones for `soft_undo`.
    pub fn tracked(&mut self, f: impl FnOnce(&mut Self)) {
        let (before, version) = (self.state(), self.version);
        f(self);
        if self.version == version && self.state() != before {
            if self.sel_history.len() == 100 {
                self.sel_history.remove(0);
            }
            self.sel_history.push((before, version));
        }
    }

    /// Ctrl+U: put back the selections from before the last tracked change;
    /// once an edit is newer than those, undo the edit instead.
    pub fn soft_undo(&mut self) {
        match self.sel_history.pop() {
            Some((sels, v)) if v == self.version => {
                (self.sel, self.extra) = sels;
                self.goals.clear();
                self.can_merge = false;
            }
            _ => {
                self.sel_history.clear();
                self.undo();
            }
        }
    }

    /// Start (or stop) logging splices for `take_edit_log`.
    pub fn log_edits(&mut self, on: bool) {
        self.edit_log = on.then(Vec::new);
    }

    /// The splices since the last call; None if logging is off (or a reload reset it).
    pub fn take_edit_log(&mut self) -> Option<Vec<(usize, usize, usize)>> {
        self.edit_log.as_mut().map(std::mem::take)
    }

    /// Bumped on every text change (restarts at 0 on reload).
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Whether the text holds a line break LSP doesn't count; the whole text is scanned only
    /// the first time, and after removing text from one that has some.
    pub fn odd_breaks(&self) -> bool {
        let odd = self.odd_breaks.get().unwrap_or_else(|| {
            let odd = crate::lsp::odd_breaks(self.rope.slice(..));
            self.odd_breaks.set(Some(odd));
            odd
        });
        debug_assert_eq!(odd, crate::lsp::odd_breaks(self.rope.slice(..)));
        odd
    }

    fn mark_edited(&mut self, char_idx: usize) {
        self.version += 1;
        let line = self.line_of(char_idx);
        self.edited_from = Some(self.edited_from.map_or(line, |l| l.min(line)));
    }

    pub fn take_edited_line(&mut self) -> Option<usize> {
        self.edited_from.take()
    }

    /// Note an edit's parts `(at, removed, inserted)`, ascending in the current text, as the
    /// lines each replaces: `(first, last, new last)`.
    fn mark_lines<'a>(&mut self, parts: impl Iterator<Item = (usize, &'a str, &'a str)>) {
        if self.line_parts == usize::MAX {
            return;
        }
        let breaks = |s: &str| ropey::str_utils::byte_to_line_idx(s, s.len());
        let g: Vec<_> = parts
            .map(|(at, removed, inserted)| {
                let first = self.line_of(at);
                let last = self.line_of(at + removed.chars().count());
                let new_last = (last + breaks(inserted)).saturating_sub(breaks(removed));
                (first, last, new_last.max(first))
            })
            .fold(Vec::<(usize, usize, usize)>::new(), |mut g, (f, l, n)| {
                // Parts sharing a line are one span to the folds: their line changes add up.
                match g.last_mut() {
                    Some(p) if f <= p.1 => {
                        let delta = (p.2 as isize - p.1 as isize) + (n as isize - l as isize);
                        p.1 = p.1.max(l);
                        p.2 = (p.1 as isize + delta).max(p.0 as isize) as usize;
                    }
                    _ => g.push((f, l, n)),
                }
                g
            });
        self.line_parts += g.len();
        if self.line_parts > MAX_LINE_PARTS {
            self.line_edits = vec![];
            self.line_parts = usize::MAX;
        } else {
            self.line_edits.push(g);
        }
    }

    /// The edits since the last call, oldest first, as `FoldSet::map_edits` takes them; None
    /// if there were too many to keep (use `take_edited_line`/`take_edited_tail`) or none.
    pub fn take_line_edits(&mut self) -> Option<Vec<Vec<(usize, usize, usize)>>> {
        let lost = std::mem::take(&mut self.line_parts) == usize::MAX;
        let v = std::mem::take(&mut self.line_edits);
        (!lost && !v.is_empty()).then_some(v)
    }

    /// Lines after `last` (the final part of an edit, in pre-edit coordinates) are untouched.
    fn mark_tail(&mut self, last: &Part) {
        let end = last.at + last.removed.chars().count();
        let tail = self.len_lines() - 1 - self.line_of(end);
        self.edited_tail = Some(self.edited_tail.map_or(tail, |t| t.min(tail)));
    }

    /// Fewest lines at the end no edit touched since the last call; None after a reload.
    pub fn take_edited_tail(&mut self) -> Option<usize> {
        self.edited_tail.take()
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

    /// Rectangular selection from display `(line, col)` `from` to `to` (tabs expanded): one
    /// selection per line, head on `to`'s side. Lines shorter than the left column are skipped,
    /// except `to`'s line, which is kept (a caret at its end if short) and is the primary.
    pub fn column_select(&mut self, from: (usize, usize), to: (usize, usize), tab_width: usize) {
        let last = self.len_lines() - 1;
        let to = (to.0.min(last), to.1);
        let left = from.1.min(to.1);
        let mut v = vec![];
        let mut primary = 0;
        for line in from.0.min(to.0)..=from.0.max(to.0).min(last) {
            let ls = self.line_start(line);
            let n = self.line_end(line) - ls;
            let at =
                |col| crate::display::char_at_col(self.rope.chars_at(ls).take(n), tab_width, col);
            if line != to.0 && !at(left).1 {
                continue;
            }
            if line == to.0 {
                primary = v.len();
            }
            v.push(Selection {
                anchor: ls + at(from.1).0,
                head: ls + at(to.1).0,
            });
        }
        self.goals.clear();
        self.set_all(v, primary);
        self.can_merge = false;
    }

    /// The word to outline elsewhere in view: a lone caret's word, or a lone selection that is
    /// exactly one whole word on one line. At least 2 chars.
    pub fn highlight_word(&self) -> Option<String> {
        // Bounds the scan on huge one-token lines; longer "words" are not outlined.
        const MAX: usize = 100;
        if !self.extra.is_empty() {
            return None;
        }
        let r = self.sel.range();
        let len = self.len_chars();
        let word = |i: usize| i < len && self.is_word(self.char_at(i));
        let (mut s, mut e) = (r.start, r.end);
        if r.is_empty() {
            while s > 0 && r.start - s <= MAX && word(s - 1) {
                s -= 1;
            }
            while e - r.start <= MAX && word(e) {
                e += 1;
            }
        } else if r.len() > MAX || !r.clone().all(word) {
            return None;
        }
        let whole = !(s > 0 && word(s - 1)) && !word(e);
        (whole && (2..=MAX).contains(&(e - s))).then(|| self.slice(s..e))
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

    /// Turn each selection whose head `f` maps to a new place into a caret there; the primary
    /// stays primary.
    pub fn move_heads(&mut self, f: impl Fn(&Self, usize) -> Option<usize>) {
        let v: Vec<Selection> = std::iter::once(self.sel)
            .chain(self.extra.iter().copied())
            .map(|s| f(self, s.head).map_or(s, Selection::caret))
            .collect();
        self.goals.clear();
        self.set_all(v, 0);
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
                let r = b.word_at(s.head);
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

    /// `vertical` with the layout left to `f(buffer, head, stored goal)`, which gives where a
    /// cursor lands and the goal to keep (word wrap moves by visual rows).
    pub fn vertical_with(
        &mut self,
        extend: bool,
        mut f: impl FnMut(&Self, usize, Option<usize>) -> (usize, usize),
    ) {
        let all = self.all();
        let kept = self.goals.len() == all.len();
        let (v, goals): (Vec<Selection>, Vec<usize>) = all
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let (to, goal) = f(self, s.head, kept.then(|| self.goals[i]));
                (moved(*s, to.min(self.len_chars()), extend), goal)
            })
            .unzip();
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

    fn is_word(&self, c: char) -> bool {
        self.prefs.words.is_word(c)
    }

    /// Chars a word move from `i` passes: white space, then a run of one class.
    fn word_run(&self, chars: ropey::iter::Chars<'_>) -> usize {
        let mut it = chars.peekable();
        let mut n = 0;
        while it.next_if(|c| c.is_whitespace()).is_some() {
            n += 1;
        }
        if let Some(&c) = it.peek() {
            let w = self.is_word(c);
            while it
                .next_if(|&c| !c.is_whitespace() && self.is_word(c) == w)
                .is_some()
            {
                n += 1;
            }
        }
        n
    }

    fn word_left_of(&self, i: usize) -> usize {
        i - self.word_run(self.rope.chars_at(i).reversed())
    }

    fn word_right_of(&self, i: usize) -> usize {
        i + self.word_run(self.rope.chars_at(i))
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
        let w = self.is_word(self.char_at(probe));
        let same = |c: &char| self.is_word(*c) == w && (w || !c.is_whitespace()) && *c != '\n';
        let chars = || self.rope.chars_at(probe);
        let s = probe - chars().reversed().take_while(same).count();
        let e = probe + chars().take_while(same).count();
        s..e.max(s)
    }

    /// The word after a caret at `at`, else the word before it (empty if neither).
    fn word_at(&self, at: usize) -> Range<usize> {
        let r = self.word_range(at);
        if r.is_empty() && at > 0 {
            self.word_range(at - 1)
        } else {
            r
        }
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
        let sh = Shift::new(&parts);
        let sels = all
            .iter()
            .map(|s| {
                if s.is_empty() {
                    return Selection::caret(sh.at(s.head, true));
                }
                let start = sh.at(s.range().end, false);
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
        let sh = Shift::new(&parts);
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
                Selection::caret(sh.at(start, false) + col.min(w))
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
        let sh = Shift::new(&parts);
        let map = |p: usize, b: usize| match moves[b] {
            Some((k, off)) => {
                sh.at(parts[k].0.start, false) + off + p - self.line_start(blocks[b].0)
            }
            None => sh.at(p, false),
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

    /// One indent level for a line starting with `indent`: a tab if it starts with one, else
    /// the configured unit.
    fn unit_for(&self, indent: &str) -> String {
        if indent.starts_with('\t') {
            "\t".into()
        } else if self.indent_unit.is_empty() {
            "    ".into()
        } else {
            self.indent_unit.clone()
        }
    }

    /// Ctrl+]: indent every touched line by one tab (if it starts with one) or one unit.
    pub fn indent(&mut self) {
        self.reindent(|b, line| (0, b.unit_for(&b.line_prefix(line, 1))));
    }

    /// Ctrl+[: remove one leading tab, or up to one unit's width of leading spaces.
    pub fn outdent(&mut self) {
        let width = match self.indent_unit.as_str() {
            u if !u.is_empty() && u.chars().all(|c| c == ' ') => u.len(),
            _ => 4,
        };
        self.reindent(|b, line| {
            let head = b.line_prefix(line, width);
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
        let sh = Shift::new(&parts);
        let map = |s: &Selection, p: usize| {
            let col0 = p == self.line_start(self.line_of(p));
            sh.at(p, s.is_empty() || !col0)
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
        if !self.prefs.auto_match || all.iter().any(|s| !s.is_empty()) {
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
        let sh = Shift::new(&parts);
        let sels = all
            .iter()
            .zip(&acts)
            .map(|(s, a)| {
                let off = if let PairAction::Insert(_, o) = a {
                    *o
                } else {
                    0
                };
                Selection::caret(sh.at(s.head, false) + off)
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
        let sh = Shift::new(&parts);
        let sels = all
            .iter()
            .map(|s| Selection {
                anchor: sh.at(s.anchor, false),
                head: sh.at(s.head, false),
            })
            .collect();
        let pi = self.primary_index(&all);
        self.commit(parts, sels, pi);
    }

    /// Delete `f(selection)` at every selection, clipped so that neighbouring
    /// cursors' ranges never overlap. `f` must return a range holding the selection.
    fn delete_each(&mut self, f: impl Fn(&Self, Selection) -> Range<usize>) {
        let all = self.all();
        let parts = (0..all.len())
            .map(|i| {
                let lo = if i > 0 { all[i - 1].range().end } else { 0 };
                let hi = all.get(i + 1).map_or(self.len_chars(), |n| n.range().start);
                let r = f(self, all[i]);
                (r.start.max(lo)..r.end.min(hi), String::new())
            })
            .collect();
        self.edit(parts);
    }

    /// Ctrl+Backspace: delete the selection, or back to the previous word start.
    pub fn delete_word_left(&mut self) {
        self.delete_each(|b, s| {
            if s.is_empty() {
                b.word_left_of(s.head)..s.head
            } else {
                s.range()
            }
        });
    }

    /// Ctrl+Delete: delete the selection, or on to the next word end.
    pub fn delete_word_right(&mut self) {
        self.delete_each(|b, s| {
            if s.is_empty() {
                s.head..b.word_right_of(s.head)
            } else {
                s.range()
            }
        });
    }

    /// Ctrl+K Ctrl+K: delete to the line end; a caret already there eats the newline.
    pub fn delete_to_line_end(&mut self) {
        self.delete_each(|b, s| {
            let r = s.range();
            let end = b.line_end(b.line_of(r.end));
            if s.is_empty() && r.end == end {
                r.start..(end + 1).min(b.len_chars())
            } else {
                r.start..end.max(r.end)
            }
        });
    }

    /// Ctrl+K Ctrl+Backspace: delete from the line start to the selection's end;
    /// a caret already there eats the newline before it.
    pub fn delete_to_line_start(&mut self) {
        self.delete_each(|b, s| {
            let r = s.range();
            let start = b.line_start(b.line_of(r.start));
            if s.is_empty() && r.start == start {
                start.saturating_sub(1)..r.end
            } else {
                start..r.end
            }
        });
    }

    /// Map the text of every selection (or the word at a caret) through `f`,
    /// keeping each selection over its new text. Unchanged text is left alone.
    fn map_text(&mut self, f: impl Fn(&str) -> String) {
        let all = self.all();
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for s in &all {
            let r = if s.is_empty() {
                self.word_at(s.head)
            } else {
                s.range()
            };
            match ranges.last_mut() {
                Some(last) if r.start < last.end => last.end = last.end.max(r.end),
                _ if r.is_empty() => {}
                _ => ranges.push(r),
            }
        }
        let parts: Vec<_> = ranges
            .into_iter()
            .map(|r| {
                let t = f(&self.slice(r.clone()));
                (r, t)
            })
            .filter(|(r, t)| self.slice(r.clone()) != *t)
            .collect();
        self.commit_clamped(all, parts);
    }

    /// Commit `parts`, where a position inside a changed part keeps its offset, clamped, and
    /// its end stays the end.
    fn commit_clamped(&mut self, all: Vec<Selection>, parts: Vec<(Range<usize>, String)>) {
        let sh = Shift::new(&parts);
        let map = |p: usize| {
            // The first part holding `p` or ending at it; parts are sorted and disjoint.
            let k = parts.partition_point(|(r, _)| r.end < p);
            match parts.get(k) {
                Some((r, _)) if r.start <= p => {
                    let (start, n) = (sh.at(r.start, false), sh.ins[k]);
                    start + if p == r.end { n } else { (p - r.start).min(n) }
                }
                _ => sh.at(p, false),
            }
        };
        let sels = all
            .iter()
            .map(|s| Selection {
                anchor: map(s.anchor),
                head: map(s.head),
            })
            .collect();
        let pi = self.primary_index(&all);
        self.commit(parts, sels, pi);
    }

    /// Ctrl+K Ctrl+U.
    pub fn upper_case(&mut self) {
        self.map_text(str::to_uppercase);
    }

    /// Ctrl+K Ctrl+L.
    pub fn lower_case(&mut self) {
        self.map_text(str::to_lowercase);
    }

    /// F9: sort the lines each selection covers (case-sensitive), or the whole
    /// buffer when nothing is selected.
    pub fn sort_lines(&mut self) {
        let all = self.all();
        let blocks = if all.iter().all(|s| s.is_empty()) {
            let n = self.len_lines();
            // A trailing newline leaves an empty last line that would sort to the top.
            let last = if n > 1 && self.line_text(n - 1).is_empty() {
                n - 2
            } else {
                n - 1
            };
            vec![(0, last)]
        } else {
            self.line_blocks(&all).0
        };
        let parts: Vec<_> = blocks
            .into_iter()
            .filter_map(|(f, l)| {
                let r = self.line_start(f)..self.line_end(l);
                let old = self.slice(r.clone());
                let mut lines: Vec<&str> = old.split('\n').collect();
                lines.sort();
                let new = lines.join("\n");
                (new != old).then_some((r, new))
            })
            .collect();
        // Every block keeps its length, so the selections stay where they are.
        let pi = self.primary_index(&all);
        self.commit(parts, all, pi);
    }

    /// Ctrl+M: jump to the bracket matching the one at the caret, else to the
    /// closer of the enclosing pair.
    pub fn goto_bracket(&mut self) {
        use crate::brackets::{enclosing, matching};
        self.map(|b, s| {
            let to = matching(&b.rope, s.head)
                .map(|(_, m)| m)
                .or_else(|| enclosing(&b.rope, s.head..s.head).map(|(_, c)| c));
            to.map_or(s, Selection::caret)
        });
    }

    /// Ctrl+Shift+M: select inside the enclosing brackets; if that is already
    /// selected, take the brackets too.
    pub fn select_brackets(&mut self) {
        self.map(|b, s| {
            let r = s.range();
            match crate::brackets::enclosing(&b.rope, r.clone()) {
                Some((o, c)) if r == (o + 1..c) => Selection {
                    anchor: o,
                    head: c + 1,
                },
                Some((o, c)) => Selection {
                    anchor: o + 1,
                    head: c,
                },
                None => s,
            }
        });
    }

    /// Ctrl+Shift+J: select the lines around each selection's first line that are
    /// indented at least as deep, blank lines inside the block included.
    pub fn expand_to_indent(&mut self) {
        let depth = |b: &Self, l: usize| -> Option<usize> {
            let t = b.line_text(l);
            (!t.trim().is_empty()).then(|| {
                t.chars()
                    .take_while(|c| c.is_whitespace())
                    .map(|c| if c == '\t' { 4 } else { 1 })
                    .sum()
            })
        };
        self.map(|b, s| {
            let (first, last) = b.line_span(s);
            let level = (first..=last)
                .filter_map(|l| depth(b, l))
                .min()
                .unwrap_or(0);
            let inside = |l: usize| depth(b, l).is_none_or(|d| d >= level);
            let (mut f, mut l) = (first, last);
            while f > 0 && inside(f - 1) {
                f -= 1;
            }
            while l + 1 < b.len_lines() && inside(l + 1) {
                l += 1;
            }
            while f < first && depth(b, f).is_none() {
                f += 1;
            }
            while l > last && depth(b, l).is_none() {
                l -= 1;
            }
            Selection {
                anchor: b.line_start(f),
                head: b.line_end(l),
            }
        });
    }

    /// Alt+F3: select every match of the primary selection, or of the word at the caret.
    pub fn select_all_occurrences(&mut self) {
        let r = if self.sel.is_empty() {
            self.word_at(self.sel.head)
        } else {
            self.sel.range()
        };
        if r.is_empty() {
            return;
        }
        let needle = self.slice(r.clone());
        let n = needle.chars().count();
        let hay = self.rope.to_string();
        let v: Vec<Selection> = hay
            .match_indices(&needle)
            .map(|(i, _)| {
                let at = self.rope.byte_to_char(i);
                Selection {
                    anchor: at,
                    head: at + n,
                }
            })
            .collect();
        let pi = v.iter().position(|s| s.anchor == r.start).unwrap_or(0);
        self.goals.clear();
        self.set_all(v, pi);
        self.can_merge = false;
    }

    /// Ctrl+K Ctrl+D: like Ctrl+D, but the primary selection is dropped once the
    /// next match is added, so the primary moves on.
    pub fn skip_occurrence(&mut self) {
        let old = self.sel;
        let n = self.extra.len();
        self.add_next_occurrence();
        if old.is_empty() || self.extra.len() == n {
            return;
        }
        let mut v = self.all();
        v.retain(|s| *s != old);
        let pi = self.primary_index(&v);
        self.set_all(v, pi);
    }

    // ---- more Sublime commands; helpers and tests in commands2.rs ----

    /// Swap Case on each selection, or the word at a caret.
    pub fn swap_case(&mut self) {
        self.map_text(crate::commands2::swap_case);
    }

    /// Title Case on each selection, or the word at a caret.
    pub fn title_case(&mut self) {
        self.map_text(crate::commands2::title_case);
    }

    /// Convert Case (snake_case, camelCase, ...) on each selection, or the word at a caret.
    pub fn convert_case(&mut self, f: fn(&str) -> String) {
        self.map_text(f);
    }

    /// Permute Lines: reorder or drop, through `f`, the lines each selection covers, or the
    /// whole buffer's when nothing is selected.
    pub fn permute_lines(&mut self, f: impl Fn(&mut Vec<String>)) {
        let all = self.all();
        let blocks = if all.iter().all(|s| s.is_empty()) {
            let n = self.len_lines();
            // As sort_lines: a trailing newline's empty last line stays last.
            let last = n - 1 - usize::from(n > 1 && self.line_text(n - 1).is_empty());
            vec![(0, last)]
        } else {
            self.line_blocks(&all).0
        };
        let parts: Vec<_> = blocks
            .into_iter()
            .filter_map(|(first, last)| {
                let r = self.line_start(first)..self.line_end(last);
                let old = self.slice(r.clone());
                let mut lines: Vec<String> = old.split('\n').map(String::from).collect();
                f(&mut lines);
                let new = lines.join("\n");
                (new != old).then_some((r, new))
            })
            .collect();
        self.commit_clamped(all, parts);
    }

    /// Permute Selections: reorder the texts of the non-empty selections through `f`; any
    /// selections left over (Unique dropped their text) are emptied.
    pub fn permute_selections(&mut self, f: impl Fn(&mut Vec<String>)) {
        let all = self.all();
        let picked: Vec<Range<usize>> = all
            .iter()
            .filter(|s| !s.is_empty())
            .map(Selection::range)
            .collect();
        if picked.len() < 2 {
            return;
        }
        let mut texts: Vec<String> = picked.iter().map(|r| self.slice(r.clone())).collect();
        f(&mut texts);
        texts.resize(picked.len(), String::new());
        let parts = picked
            .into_iter()
            .zip(texts)
            .filter(|(r, t)| self.slice(r.clone()) != *t)
            .collect();
        self.commit_clamped(all, parts);
    }

    /// Ctrl+T: with only carets, swap the chars around each (the two before it at a line
    /// end) and step past them; with several selections, each takes the next one's text.
    pub fn transpose(&mut self) {
        let all = self.all();
        let pi = self.primary_index(&all);
        let (mut parts, mut sels) = (Vec::new(), Vec::new());
        if all.iter().all(|s| s.is_empty()) {
            let mut prev_end = 0;
            for s in &all {
                let p = s.head;
                let l = self.line_of(p);
                let (ls, le) = (self.line_start(l), self.line_end(l));
                let swap = if p > ls && p < le {
                    Some((p - 1, p + 1))
                } else if p == le && p >= ls + 2 {
                    Some((p - 2, p))
                } else {
                    None
                };
                match swap {
                    Some((a, caret)) if a >= prev_end => {
                        prev_end = a + 2;
                        let t = [self.char_at(a + 1), self.char_at(a)].iter().collect();
                        parts.push((a..a + 2, t));
                        sels.push(Selection::caret(caret));
                    }
                    _ => sels.push(*s),
                }
            }
        } else if all.len() > 1 {
            let mut delta = 0isize;
            for (i, s) in all.iter().enumerate() {
                let next = all[(i + 1) % all.len()];
                let t = self.slice(next.range());
                let (r, n) = (s.range(), t.chars().count());
                let start = (r.start as isize + delta) as usize;
                delta += n as isize - r.len() as isize;
                sels.push(if s.reversed() {
                    Selection {
                        anchor: start + n,
                        head: start,
                    }
                } else {
                    Selection {
                        anchor: start,
                        head: start + n,
                    }
                });
                parts.push((r, t));
            }
        } else {
            return;
        }
        self.commit(parts, sels, pi);
    }

    /// Select the smallest of `cands` that strictly holds `s`; `s` itself if none does.
    fn grow(s: Selection, cands: impl IntoIterator<Item = Range<usize>>) -> Selection {
        let r = s.range();
        cands
            .into_iter()
            .filter(|c| c.start <= r.start && r.end <= c.end && *c != r)
            .min_by_key(|c| c.len())
            .map_or(s, |c| Selection {
                anchor: c.start,
                head: c.end,
            })
    }

    /// `r` widened to whole words at both ends; a caret's word.
    fn word_grown(&self, r: Range<usize>) -> Range<usize> {
        if r.is_empty() {
            // Only a run of word chars, never the punctuation next to the caret.
            let at = r.start;
            let word = |i: usize| i < self.len_chars() && self.is_word(self.char_at(i));
            return if word(at) {
                self.word_range(at)
            } else if at > 0 && word(at - 1) {
                self.word_range(at - 1)
            } else {
                r
            };
        }
        // Only word chars grow, so a selection ending in punctuation stays put.
        let edge = |i: usize| self.is_word(self.char_at(i)).then(|| self.word_range(i));
        let start = edge(r.start).map_or(r.start, |w| w.start.min(r.start));
        let end = edge(r.end - 1).map_or(r.end, |w| w.end.max(r.end));
        start..end
    }

    /// Contents and whole of every quoted string on the line `r` starts on.
    fn quote_ranges(&self, r: &Range<usize>) -> Vec<Range<usize>> {
        let l = self.line_of(r.start);
        let ls = self.line_start(l);
        crate::commands2::quote_pairs(&self.line_text(l))
            .into_iter()
            .flat_map(|(o, c)| [ls + o + 1..ls + c, ls + o..ls + c + 1])
            .collect()
    }

    /// Expand Selection to Word.
    pub fn expand_to_word(&mut self) {
        self.map(|b, s| {
            let r = b.word_grown(s.range());
            if r.is_empty() {
                return s;
            }
            Selection {
                anchor: r.start,
                head: r.end,
            }
        });
    }

    /// Expand Selection to Quotes: the quoted text around each selection, then the quotes too.
    pub fn expand_to_quotes(&mut self) {
        self.map(|b, s| Self::grow(s, b.quote_ranges(&s.range())));
    }

    /// Ctrl+Shift+Space: grow each selection one step through word, quote contents, quotes,
    /// bracket contents, brackets and the line.
    pub fn expand_to_scope(&mut self) {
        self.map(|b, s| {
            let r = s.range();
            let mut cands = b.quote_ranges(&r);
            cands.push(b.word_grown(r.clone()));
            if let Some((o, c)) = crate::brackets::enclosing(&b.rope, r.clone()) {
                cands.extend([o + 1..c, o..c + 1]);
            }
            cands.push(b.line_start(b.line_of(r.start))..b.line_end(b.line_of(r.end)));
            Self::grow(s, cands)
        });
    }

    /// Alt+Q: rewrap the paragraph at each caret, or the paragraphs in each selection's
    /// lines, to `width` columns, keeping indentation and comment markers.
    pub fn wrap_paragraph(&mut self, width: usize) {
        use crate::commands2::{line_prefix, rewrap};
        let key = |b: &Self, l: usize| {
            let t = b.line_text(l);
            let p = line_prefix(&t);
            // A bare indent stays in the key, so `if x:` and its indented body stay apart.
            let k = if p.trim().is_empty() { p } else { p.trim_end() };
            (t[p.len()..].trim().is_empty(), k.to_string())
        };
        let all = self.all();
        let mut blocks: Vec<(usize, usize)> = Vec::new();
        for s in &all {
            let (mut f, mut l) = self.line_span(*s);
            if s.is_empty() {
                let k = key(self, f);
                if k.0 {
                    continue;
                }
                while f > 0 && key(self, f - 1) == k {
                    f -= 1;
                }
                while l + 1 < self.len_lines() && key(self, l + 1) == k {
                    l += 1;
                }
            }
            // Each run of non-blank lines with one prefix is a paragraph.
            let mut start = None;
            for line in f..=l + 1 {
                let k = (line <= l).then(|| key(self, line));
                if let Some(st) = start
                    && k.as_ref() != Some(&key(self, st))
                {
                    blocks.push((st, line - 1));
                    start = None;
                }
                if start.is_none() && k.is_some_and(|k| !k.0) {
                    start = Some(line);
                }
            }
        }
        blocks.sort_unstable();
        // Blocks sharing a line are one paragraph.
        blocks.dedup_by(|cur, prev| {
            let shared = cur.0 <= prev.1;
            if shared {
                prev.1 = prev.1.max(cur.1);
            }
            shared
        });
        let parts: Vec<_> = blocks
            .into_iter()
            .filter_map(|(f, l)| {
                let r = self.line_start(f)..self.line_end(l);
                let old = self.slice(r.clone());
                let lines: Vec<&str> = old.split('\n').collect();
                let new = rewrap(&lines, width);
                (new != old).then_some((r, new))
            })
            .collect();
        // A caret inside a rewrapped paragraph lands at its end.
        let map = |p: usize| match parts.iter().find(|(r, _)| r.contains(&p) || p == r.end) {
            Some((r, t)) => shift(&parts, r.start, false) + t.chars().count(),
            None => shift(&parts, p, false),
        };
        let sels = all
            .iter()
            .map(|s| Selection {
                anchor: map(s.anchor),
                head: map(s.head),
            })
            .collect();
        let pi = self.primary_index(&all);
        self.commit(parts, sels, pi);
    }

    /// Ctrl+F2: toggle a bookmark on each caret's line.
    pub fn toggle_bookmarks(&mut self) {
        let mut lines: Vec<usize> = self.all().iter().map(|s| self.line_of(s.head)).collect();
        lines.dedup();
        for l in lines {
            let p = self.line_start(l);
            match self.bookmarks.binary_search(&p) {
                Ok(i) => {
                    self.bookmarks.remove(i);
                }
                Err(i) => self.bookmarks.insert(i, p),
            }
        }
    }

    #[cfg(test)]
    pub fn bookmarked_lines(&self) -> Vec<usize> {
        self.bookmarks.iter().map(|&p| self.line_of(p)).collect()
    }

    pub fn is_bookmarked(&self, line: usize) -> bool {
        !self.bookmarks.is_empty() && self.bookmarks.binary_search(&self.line_start(line)).is_ok()
    }

    /// F2 / Shift+F2: a caret on the next (previous) bookmarked line, wrapping around.
    pub fn goto_bookmark(&mut self, forward: bool) {
        let here = self.line_start(self.line_of(self.sel.head));
        let marks = &self.bookmarks;
        let to = if forward {
            marks.iter().find(|&&p| p > here).or(marks.first())
        } else {
            marks.iter().rev().find(|&&p| p < here).or(marks.last())
        };
        if let Some(&p) = to {
            self.set_selection(Selection::caret(p));
        }
    }

    /// Ctrl+Shift+F2.
    pub fn clear_bookmarks(&mut self) {
        self.bookmarks.clear();
    }

    /// Alt+F2: select every bookmarked line.
    pub fn select_bookmarks(&mut self) {
        let ranges: Vec<_> = self
            .bookmarks
            .iter()
            .map(|&p| p..self.line_end(self.line_of(p)))
            .collect();
        self.select_ranges(&ranges);
    }

    // ---- the mark (Sublime's set_mark and friends); tests in commands2.rs ----

    /// Ctrl+K Ctrl+Space: set the mark at every selection.
    pub fn set_mark(&mut self) {
        self.mark = self.all();
    }

    /// Ctrl+K Ctrl+G: drop the mark.
    pub fn clear_mark(&mut self) {
        self.mark.clear();
    }

    /// The mark's selections, in order.
    pub fn mark(&self) -> Vec<Selection> {
        self.mark.clone()
    }

    /// Whether a mark point lies on `line`.
    pub fn marked_line(&self, line: usize) -> bool {
        if self.mark.is_empty() {
            return false;
        }
        let r = self.line_start(line)..=self.line_end(line);
        self.mark.iter().any(|m| r.contains(&m.head))
    }

    /// Ctrl+K Ctrl+A: extend the i-th selection over the i-th mark, as Sublime's `cover`;
    /// selections past the mark's count stay.
    pub fn select_to_mark(&mut self) {
        if self.mark.is_empty() {
            return;
        }
        let all = self.all();
        let pi = self.primary_index(&all);
        let v = all
            .iter()
            .enumerate()
            .map(|(i, s)| match self.mark.get(i) {
                Some(m) => {
                    let (lo, hi) = (
                        s.range().start.min(m.range().start),
                        s.range().end.max(m.range().end),
                    );
                    let (anchor, head) = if s.anchor < s.head {
                        (lo, hi)
                    } else {
                        (hi, lo)
                    };
                    Selection { anchor, head }
                }
                None => *s,
            })
            .collect();
        self.goals.clear();
        self.set_all(v, pi);
        self.can_merge = false;
    }

    /// Ctrl+K Ctrl+W: delete from each selection to the mark.
    pub fn delete_to_mark(&mut self) {
        self.select_to_mark();
        if self.all().iter().any(|s| !s.is_empty()) {
            self.insert("");
        }
    }

    /// Ctrl+K Ctrl+X: the selections become the mark, and the mark (if any) the selections.
    pub fn swap_with_mark(&mut self) {
        let cur = self.all();
        let old = std::mem::replace(&mut self.mark, cur);
        if old.is_empty() {
            return;
        }
        self.goals.clear();
        self.set_all(old, 0);
        self.can_merge = false;
    }

    /// Replace each non-empty selection's text with `f(text)`, as one undo step. If `f` fails
    /// for any, nothing changes and false is returned.
    pub fn map_selections(&mut self, f: impl Fn(&str) -> Option<String>) -> bool {
        let all = self.all();
        let mut parts = Vec::new();
        for r in all.iter().map(Selection::range).filter(|r| !r.is_empty()) {
            let old = self.slice(r.clone());
            let Some(new) = f(&old) else {
                return false;
            };
            if new != old {
                parts.push((r, new));
            }
        }
        self.commit_clamped(all, parts);
        true
    }

    /// Rot13 on each non-empty selection.
    pub fn rot13(&mut self) {
        self.map_selections(|t| Some(crate::commands2::rot13(t)));
    }

    /// Arithmetic: each non-empty selection becomes the value of the expression it holds.
    /// False, changing nothing, if one doesn't evaluate.
    pub fn arithmetic(&mut self) -> bool {
        self.map_selections(crate::commands2::arithmetic)
    }

    /// Start an undo group: later edits until `group_undo` become one step.
    pub fn undo_mark(&mut self) -> UndoMark {
        self.can_merge = false;
        self.undo_low = self.undo.len();
        UndoMark {
            steps: self.undo.len(),
            rope: self.rope.clone(),
            sels: self.state(),
        }
    }

    /// Fold the undo steps made since `mark` into one that replaces the changed middle of
    /// the text; undoing it puts back the selections from the mark. Left alone if an undo
    /// went back past the mark, since the older steps no longer follow the marked text.
    pub fn group_undo(&mut self, mark: UndoMark) {
        let n = mark.steps;
        if self.undo_low < n || self.undo.len() <= n {
            return;
        }
        if self.undo.len() == n + 1 {
            self.undo[n].before = mark.sels;
            return;
        }
        let steps = self.undo.split_off(n);
        let (old, new) = (&mark.rope, &self.rope);
        let (ol, nl) = (old.len_chars(), new.len_chars());
        // The steps leave the text before their first part and after their last alone, so
        // only the span between is compared.
        let (mut head, mut tail, mut len) = (usize::MAX, usize::MAX, ol);
        for e in &steps {
            let (Some(first), Some(last)) = (e.parts.first(), e.parts.last()) else {
                continue;
            };
            head = head.min(first.at);
            tail = tail.min(len.saturating_sub(last.at + last.removed.chars().count()));
            for p in &e.parts {
                len = (len + p.inserted.chars().count()).saturating_sub(p.removed.chars().count());
            }
        }
        if len != nl {
            (head, tail) = (0, 0);
        }
        let (pre, suf) = common_ends(old, new, head, tail);
        debug_assert_eq!((pre, suf), common_ends(old, new, 0, 0));
        let changed = pre + suf < ol.max(nl);
        if self.saved_at > n {
            if self.saved_at == n + steps.len() {
                self.saved_at = n + changed as usize;
            } else {
                self.saved_lost = true;
            }
        }
        if changed {
            self.undo.push(Edit {
                parts: vec![Part {
                    at: pre,
                    removed: old.slice(pre..ol - suf).to_string(),
                    inserted: new.slice(pre..nl - suf).to_string(),
                }],
                before: mark.sels,
                after: steps[steps.len() - 1].after.clone(),
            });
        }
        self.can_merge = false;
        self.update_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_undo_joins_multi_cursor_steps() {
        let text = "one\ntwo\nthree\nfour\n";
        let mut b = Buffer::from_str(text);
        b.select_ranges(&[1..1, 5..5, 13..13]);
        let mark = b.undo_mark();
        for t in ["a", " ", "b", "\n", "c"] {
            b.type_text(t);
        }
        b.backspace();
        let typed = b.rope().to_string();
        b.group_undo(mark);
        assert_eq!(b.rope().to_string(), typed);
        b.undo();
        assert_eq!(b.rope().to_string(), text);
        b.redo();
        assert_eq!(b.rope().to_string(), typed);
    }

    #[test]
    fn odd_breaks_follow_edits() {
        let mut b = Buffer::from_str("ab\ncd");
        assert!(!b.odd_breaks());
        b.type_text("\u{2028}");
        assert!(b.odd_breaks());
        b.type_text("x");
        assert!(b.odd_breaks());
        b.undo();
        b.undo();
        assert!(!b.odd_breaks());
        b.redo();
        assert!(b.odd_breaks());
        b.select_all();
        b.type_text("\u{c}");
        assert!(b.odd_breaks());
    }

    #[test]
    fn common_ends_match_a_char_by_char_scan() {
        let naive = |a: &Rope, b: &Rope| {
            let pre = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
            let (al, bl) = (a.len_chars(), b.len_chars());
            let suf = (a.chars_at(al).reversed())
                .zip(b.chars_at(bl).reversed())
                .take(al.min(bl) - pre)
                .take_while(|(x, y)| x == y)
                .count();
            (pre, suf)
        };
        let long = "é😀 line\n".repeat(3000);
        let pairs = [
            ("", ""),
            ("", "é"),
            ("abc", "abc"),
            ("aé", "aè"),
            ("éa", "èa"),
            ("x😀y", "x😁y"),
            ("ééé", "éé"),
            ("aaa", "aaaa"),
            ("é", "ũ"),
            ("éz", "ũz"),
            ("aéz", "bũz"),
            ("héllo wörld", "héllo, wörld"),
        ];
        for (a, b) in pairs {
            let (a, b) = (Rope::from_str(a), Rope::from_str(b));
            assert_eq!(common_ends(&a, &b, 0, 0), naive(&a, &b));
            assert_eq!(common_ends(&b, &a, 0, 0), naive(&b, &a));
        }
        // Many chunks, some shared with the clone.
        let a = Rope::from_str(&long);
        for at in [0, 1, 5000, 20000, a.len_chars()] {
            for ins in ["", "ü", "😀x"] {
                let mut b = a.clone();
                b.insert(at, ins);
                if at < b.len_chars() {
                    b.remove(at..at + 1);
                }
                assert_eq!(common_ends(&a, &b, 0, 0), naive(&a, &b));
                assert_eq!(common_ends(&b, &a, 0, 0), naive(&b, &a));
                // Known shared ends, as an edit at `at` gives them.
                let (h, t) = (at.saturating_sub(1), a.len_chars().saturating_sub(at + 2));
                assert_eq!(common_ends(&a, &b, h, t), naive(&a, &b));
            }
        }
    }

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
        let mut b = buf("    fn x();", 11);
        b.newline();
        assert_eq!(b.text(), "    fn x();\n    ");
    }

    #[test]
    fn shift_many_matches_shift() {
        let parts: Vec<(Range<usize>, String)> = vec![
            (2..2, "ab".into()),
            (4..6, "".into()),
            (6..6, "x".into()),
            (6..9, "\u{e9}\u{e9}".into()),
            (12..12, "".into()),
            (12..12, "yz".into()),
            (15..20, "q".into()),
        ];
        for k in 0..=parts.len() {
            let sh = Shift::new(&parts[..k]);
            for p in 0..25 {
                for after in [false, true] {
                    assert_eq!(
                        sh.at(p, after),
                        shift(&parts[..k], p, after),
                        "{k} {p} {after}"
                    );
                }
            }
        }
    }

    #[test]
    fn replace_keeping_selections_maps_every_cursor() {
        // Two carets get text inserted at each; both stay, after their insertion.
        let mut b = buf("ab cd", 2);
        b.extra = vec![Selection::caret(5)];
        b.replace_keeping_selections(vec![(2..2, "X".into()), (5..5, "Y".into())]);
        assert_eq!(b.text(), "abX cdY");
        let heads: Vec<_> = b.all().iter().map(|s| s.head).collect();
        assert_eq!(heads, vec![3, 7]);
        // A replaced selection stays selected over the new text; one undo restores all.
        let mut b = buf("ab cd", 0);
        b.sel = Selection { anchor: 3, head: 5 };
        b.replace_keeping_selections(vec![(3..5, "XYZ".into())]);
        assert_eq!(b.text(), "ab XYZ");
        assert_eq!((b.sel.anchor, b.sel.head), (3, 6));
        b.undo();
        assert_eq!(b.text(), "ab cd");
    }

    #[test]
    fn indent_unit_setting_drives_indent_outdent_and_enter() {
        let mut b = buf("x", 0);
        b.indent_unit = "  ".into();
        b.indent();
        assert_eq!(b.text(), "  x");
        let mut b = buf("      x", 0);
        b.indent_unit = "  ".into();
        b.outdent();
        assert_eq!(b.text(), "    x");
        let mut b = buf("f {", 3);
        b.indent_unit = "  ".into();
        b.newline();
        assert_eq!(b.text(), "f {\n  ");
        // An empty unit (the derived default) means 4 spaces.
        let mut b = buf("x", 0);
        b.indent();
        assert_eq!(b.text(), "    x");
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
    fn unsaved_buffer_stays_dirty_through_edit_and_undo() {
        let t = std::time::SystemTime::UNIX_EPOCH;
        let mut b = Buffer::unsaved("a\nb", Some(PathBuf::from("x.txt")), true, Some(t));
        assert!(b.dirty);
        assert_eq!(b.text(), "a\nb");
        assert!(b.crlf);
        assert_eq!(b.disk_mtime, Some(t));
        b.insert("z");
        b.undo();
        assert!(b.dirty);
        let b = Buffer::unsaved("a\r\nb", None, false, None);
        assert_eq!((b.text().as_str(), b.crlf), ("a\nb", false));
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
    fn take_edited_tail_counts_untouched_end_lines() {
        let mut b = Buffer::from_str("a\nb\nc\nd\ne");
        b.set_selection(Selection::caret(2));
        b.insert("x\ny");
        // Lines c, d, e follow the edited line untouched.
        assert_eq!(b.take_edited_tail(), Some(3));
        assert_eq!(b.take_edited_tail(), None);
        b.undo();
        assert_eq!(b.take_edited_tail(), Some(3));
        b.redo();
        assert_eq!(b.take_edited_tail(), Some(3));
        // Two edits: the lower one bounds the tail.
        b.set_selection(Selection::caret(b.line_start(5)));
        b.insert("z");
        b.set_selection(Selection::caret(0));
        b.insert("w");
        assert_eq!(b.take_edited_tail(), Some(0));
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
    fn vertical_with_keeps_goals_per_cursor() {
        // Each step moves a caret 3 chars on; the goal starts at its head and then is kept.
        let mut b = multi("0123456789", &[c(1), c(5)], 5);
        let step = |_: &Buffer, head: usize, goal: Option<usize>| (head + 3, goal.unwrap_or(head));
        b.vertical_with(false, step);
        assert_eq!(b.selections(), [c(4), c(8)]);
        let mut seen = vec![];
        b.vertical_with(true, |_, head, goal| {
            seen.push(goal);
            (head, goal.unwrap())
        });
        assert_eq!(seen, [Some(1), Some(5)]);
    }

    #[test]
    fn accepted_completion_is_its_own_undo_step() {
        let mut b = buf("", 0);
        b.type_text("f");
        b.type_text("o");
        b.replace_many(vec![(0..2, "foobar".into())]);
        assert_eq!((b.text().as_str(), b.sel), ("foobar", Selection::caret(6)));
        b.undo();
        assert_eq!((b.text().as_str(), b.sel), ("fo", Selection::caret(2)));
        b.undo();
        assert_eq!(b.text(), "");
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
    fn non_utf8_opens_as_windows_1252() {
        let p = std::env::temp_dir().join(format!("kiln-bin-{}", std::process::id()));
        fs::write(&p, [0xff, 0xfe, 0x00]).unwrap();
        let b = Buffer::open(&p).unwrap();
        assert_eq!(b.encoding, crate::encoding::Encoding::Windows1252);
        assert_eq!(b.text(), "\u{ff}\u{fe}\0");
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

    #[test]
    fn delete_word_left_and_right() {
        let b = one_step(buf("foo bar.baz", 7), Buffer::delete_word_left);
        assert_eq!((b.text(), b.sel), ("foo .baz".into(), c(4)));
        let b = one_step(buf("foo bar.baz", 4), Buffer::delete_word_right);
        assert_eq!(b.text(), "foo .baz");
        let b = one_step(multi("foo bar", &[s(1, 2)], 1), Buffer::delete_word_left);
        assert_eq!(b.text(), "fo bar");
        no_op(buf("ab", 0), Buffer::delete_word_left);
        no_op(buf("ab", 2), Buffer::delete_word_right);
    }

    #[test]
    fn delete_word_with_two_cursors_in_one_word() {
        let b = one_step(multi("abc def", &[c(2), c(3)], 3), Buffer::delete_word_left);
        assert_eq!((b.text(), b.selections()), (" def".into(), vec![c(0)]));
        let b = one_step(
            multi("abc def", &[c(0), c(1)], 0),
            Buffer::delete_word_right,
        );
        assert_eq!(b.text(), " def");
    }

    #[test]
    fn delete_to_line_end_and_start() {
        let b = one_step(buf("abc\ndef", 1), Buffer::delete_to_line_end);
        assert_eq!(b.text(), "a\ndef");
        // At the line end it eats the newline.
        let b = one_step(buf("abc\ndef", 3), Buffer::delete_to_line_end);
        assert_eq!(b.text(), "abcdef");
        let b = one_step(buf("abc\ndef", 6), Buffer::delete_to_line_start);
        assert_eq!((b.text(), b.sel), ("abc\nf".into(), c(4)));
        // At the line start it eats the newline before.
        let b = one_step(buf("abc\ndef", 4), Buffer::delete_to_line_start);
        assert_eq!((b.text(), b.sel), ("abcdef".into(), c(3)));
        no_op(buf("abc", 0), Buffer::delete_to_line_start);
        no_op(buf("abc", 3), Buffer::delete_to_line_end);
        let b = one_step(
            multi("ab\ncd", &[c(1), c(4)], 1),
            Buffer::delete_to_line_end,
        );
        assert_eq!(b.text(), "a\nc");
    }

    #[test]
    fn insert_line_after_and_before_keep_indent() {
        let b = one_step(buf("  ab\ncd", 3), Buffer::insert_line_after);
        assert_eq!((b.text(), b.sel), ("  ab\n  \ncd".into(), c(7)));
        let b = one_step(buf("  ab\ncd", 3), Buffer::insert_line_before);
        assert_eq!((b.text(), b.sel), ("  \n  ab\ncd".into(), c(2)));
        // Two cursors on one line add one line.
        let b = one_step(
            multi("ab\ncd", &[c(0), c(1), c(4)], 0),
            Buffer::insert_line_after,
        );
        assert_eq!(
            (b.text(), b.selections()),
            ("ab\n\ncd\n".into(), vec![c(3), c(7)])
        );
    }

    #[test]
    fn newline_indents_after_open_bracket() {
        let b = one_step(buf("    fn x() {", 12), Buffer::newline);
        assert_eq!(b.text(), "    fn x() {\n        ");
        let b = one_step(buf("\tf(", 3), Buffer::newline);
        assert_eq!(b.text(), "\tf(\n\t\t");
        let b = one_step(buf("(]", 1), Buffer::newline);
        assert_eq!(b.text(), "(\n    ]");
    }

    #[test]
    fn newline_without_smart_indent_only_keeps_the_indent() {
        let mut b = buf("    fn x() {}", 12);
        b.prefs.smart_indent = false;
        let b = one_step(b, Buffer::newline);
        assert_eq!((b.text(), b.sel), ("    fn x() {\n    }".into(), c(17)));
    }

    #[test]
    fn newline_without_auto_indent_starts_at_column_zero() {
        let mut b = buf("    fn x() {", 12);
        b.prefs.auto_indent = false;
        let b = one_step(b, Buffer::newline);
        assert_eq!(b.text(), "    fn x() {\n");
        let mut b = buf("  x {}", 5);
        b.prefs.auto_indent = false;
        assert_eq!(one_step(b, Buffer::newline).text(), "  x {\n}");
        let mut b = buf("  ab", 3);
        b.prefs.auto_indent = false;
        assert_eq!(one_step(b, Buffer::insert_line_before).text(), "\n  ab");
    }

    #[test]
    fn shift_tab_unindents_in_indentation_or_over_lines() {
        assert!(buf("    ab", 2).shift_tab_unindents());
        assert!(buf("    ab", 4).shift_tab_unindents());
        assert!(!buf("    ab", 5).shift_tab_unindents());
        assert!(multi("ab\ncd", &[s(1, 4)], 4).shift_tab_unindents());
        assert!(!multi("abcd", &[s(1, 3)], 3).shift_tab_unindents());
    }

    #[test]
    fn newline_between_brackets_puts_closer_on_own_line() {
        let b = one_step(buf("  x {}", 5), Buffer::newline);
        assert_eq!((b.text(), b.sel), ("  x {\n      \n  }".into(), c(12)));
        let b = one_step(multi("[]\n()", &[c(1), c(4)], 1), Buffer::newline);
        assert_eq!(b.text(), "[\n    \n]\n(\n    \n)");
        assert_eq!(heads(&b), vec![6, 15]);
    }

    #[test]
    fn upper_and_lower_case_selection_or_word() {
        let b = one_step(multi("foo bar", &[s(0, 2)], 0), Buffer::upper_case);
        assert_eq!(
            (b.text(), b.selections()),
            ("FOo bar".into(), vec![s(0, 2)])
        );
        let b = one_step(multi("foo bar baz", &[c(5), c(10)], 5), Buffer::upper_case);
        assert_eq!((b.text(), heads(&b)), ("foo BAR BAZ".into(), vec![5, 10]));
        let b = one_step(buf("ABC", 1), Buffer::lower_case);
        assert_eq!(b.text(), "abc");
        no_op(buf("abc", 1), Buffer::lower_case);
        no_op(buf("a  b", 2), Buffer::upper_case);
        // A caret just after a word takes that word.
        let b = one_step(buf("foo bar", 3), Buffer::upper_case);
        assert_eq!((b.text(), b.sel), ("FOO bar".into(), c(3)));
        // A word that grows keeps an end caret at its end.
        let b = one_step(buf("straße", 6), Buffer::upper_case);
        assert_eq!((b.text(), b.sel), ("STRASSE".into(), c(7)));
    }

    #[test]
    fn sort_lines_selection_or_whole_buffer() {
        let b = one_step(buf("c\nb\na\n", 0), Buffer::sort_lines);
        assert_eq!(b.text(), "a\nb\nc\n");
        let b = one_step(multi("z\nc\nB\na\n", &[s(2, 7)], 2), Buffer::sort_lines);
        assert_eq!(
            (b.text(), b.selections()),
            ("z\nB\na\nc\n".into(), vec![s(2, 7)])
        );
        no_op(buf("a\nb", 1), Buffer::sort_lines);
    }

    #[test]
    fn goto_bracket_round_trips_and_finds_enclosing() {
        let mut b = buf("f(a[b])", 1);
        b.goto_bracket();
        assert_eq!(b.sel, c(6));
        b.goto_bracket();
        assert_eq!(b.sel, c(1));
        let mut b = buf("f(ab)", 3);
        b.goto_bracket();
        assert_eq!(b.sel, c(4));
        let mut b = multi("(a)(b)", &[c(0), c(3)], 0);
        b.goto_bracket();
        assert_eq!(heads(&b), vec![2, 5]);
        let mut b = buf("ab", 1);
        b.goto_bracket();
        assert_eq!(b.sel, c(1));
    }

    #[test]
    fn select_brackets_contents_then_with_brackets_then_outer() {
        let mut b = buf("f(a[bc])", 5);
        b.select_brackets();
        assert_eq!(b.sel, s(4, 6));
        b.select_brackets();
        assert_eq!(b.sel, s(3, 7));
        b.select_brackets();
        assert_eq!(b.sel, s(2, 7));
        let mut b = buf("ab", 1);
        b.select_brackets();
        assert_eq!(b.sel, c(1));
    }

    #[test]
    fn expand_to_indent_selects_block() {
        let text = "fn a() {\n    x;\n\n        y;\n    z;\n}\n";
        let mut b = buf(text, 12);
        b.expand_to_indent();
        assert_eq!(b.selected_text(), "    x;\n\n        y;\n    z;");
        // Blank lines at the edges are left out.
        let mut b = buf("a\n\n  b\n\nc", 5);
        b.expand_to_indent();
        assert_eq!(b.selected_text(), "  b");
        // A selection starting on a deeper line keeps its shallower lines.
        let mut b = multi(text, &[s(20, 30)], 20);
        b.expand_to_indent();
        assert_eq!(b.selected_text(), "    x;\n\n        y;\n    z;");
    }

    #[test]
    fn select_all_occurrences_of_word_or_selection() {
        let mut b = buf("ab x ab ab", 1);
        b.select_all_occurrences();
        assert_eq!(b.selections(), vec![s(0, 2), s(5, 7), s(8, 10)]);
        assert_eq!(b.sel, s(0, 2));
        let mut b = multi("ab x ab ab", &[s(5, 7)], 5);
        b.select_all_occurrences();
        assert_eq!((b.selections().len(), b.sel), (3, s(5, 7)));
        let mut b = buf("a  b", 2);
        b.select_all_occurrences();
        assert_eq!(b.selections(), vec![c(2)]);
        let mut b = buf("ab x ab", 2);
        b.select_all_occurrences();
        assert_eq!(b.selections(), vec![s(0, 2), s(5, 7)]);
    }

    #[test]
    fn soft_undo_steps_back_through_selection_changes() {
        let mut b = buf("ab cd\nef", 0);
        b.tracked(|b| b.word_right(false));
        b.tracked(|b| b.vertical(1, true));
        b.tracked(|b| b.vertical(0, true)); // no change, no entry
        b.soft_undo();
        assert_eq!(b.sel, c(2));
        b.soft_undo();
        assert_eq!(b.sel, c(0));
        assert_eq!(b.text(), "ab cd\nef");
    }

    #[test]
    fn soft_undo_after_an_edit_undoes_the_edit() {
        let mut b = buf("ab", 0);
        b.tracked(|b| b.doc_end(false));
        b.tracked(|b| b.insert("x"));
        b.soft_undo();
        assert_eq!((b.text(), b.sel), ("ab".into(), c(2)));
        // Selection history from before the edit is gone, so this undoes nothing more.
        b.soft_undo();
        assert_eq!((b.text(), b.sel), ("ab".into(), c(2)));
    }

    #[test]
    fn skip_occurrence_moves_primary_to_next() {
        let mut b = multi("ab x ab ab", &[s(0, 2)], 0);
        b.skip_occurrence();
        assert_eq!((b.selections(), b.sel), (vec![s(5, 7)], s(5, 7)));
        b.add_next_occurrence();
        b.skip_occurrence();
        assert_eq!((b.selections(), b.sel), (vec![s(0, 2), s(5, 7)], s(0, 2)));
        // No other match: nothing changes.
        let mut b = multi("ab x", &[s(0, 2)], 0);
        b.skip_occurrence();
        assert_eq!(b.selections(), vec![s(0, 2)]);
        // A caret first selects its word, like Ctrl+D.
        let mut b = buf("ab x", 1);
        b.skip_occurrence();
        assert_eq!(b.sel, s(0, 2));
    }

    #[test]
    fn highlight_word_from_caret_or_whole_word_selection() {
        let w = |text: &str, sel: Selection| {
            let mut b = Buffer::from_str(text);
            b.sel = sel;
            b.highlight_word()
        };
        // Caret inside, before or right after a word.
        assert_eq!(w("foo bar", s(1, 1)).as_deref(), Some("foo"));
        assert_eq!(w("foo bar", s(4, 4)).as_deref(), Some("bar"));
        assert_eq!(w("foo bar", s(3, 3)).as_deref(), Some("foo"));
        // Too short, or not in a word.
        assert_eq!(w("a b", s(0, 0)), None);
        assert_eq!(w("foo  bar", s(4, 4)), None);
        // A selection must be exactly one whole word.
        assert_eq!(w("foo bar", s(4, 7)).as_deref(), Some("bar"));
        assert_eq!(w("foo bar", s(7, 4)).as_deref(), Some("bar"));
        assert_eq!(w("foo bar", s(0, 2)), None);
        assert_eq!(w("foo bar", s(0, 7)), None);
        assert_eq!(w("foo\nbar", s(0, 7)), None);
        // Not with several cursors.
        let mut b = buf("foo foo", 1);
        b.add_cursor(5);
        assert_eq!(b.highlight_word(), None);
    }

    #[test]
    fn word_hits_are_whole_word_and_case_sensitive() {
        assert_eq!(
            word_hits("foo xfoo foo_ Foo foo", "foo", &WordSeps::default()),
            vec![0..3, 18..21]
        );
        assert_eq!(word_hits("é foo", "foo", &WordSeps::default()), vec![3..6]);
        assert!(word_hits("", "foo", &WordSeps::default()).is_empty());
    }

    #[test]
    fn column_select_makes_one_selection_per_line_and_skips_short_lines() {
        let mut b = Buffer::from_str("abcdef\nab\n\nabcdef\n\tx");
        // Drag from line 0 col 1 to line 3 col 4: line 1 gets what it has, line 2 (empty) is
        // short of the left column and skipped.
        b.column_select((0, 1), (3, 4), 4);
        assert_eq!(b.selections(), vec![s(1, 4), s(8, 9), s(12, 15)]);
        // The line under the mouse is the primary.
        assert_eq!(b.sel, s(12, 15));
        // Right-to-left keeps the head on the mouse side.
        b.column_select((0, 4), (3, 1), 4);
        assert_eq!(b.selections(), vec![s(4, 1), s(9, 8), s(15, 12)]);
        // A zero-width column makes carets; tabs count by display column.
        b.column_select((3, 4), (4, 4), 4);
        assert_eq!(b.selections(), vec![s(15, 15), s(19, 19)]);
        // The mouse line is kept even when it is short: a caret at its end.
        b.column_select((0, 3), (1, 5), 4);
        assert_eq!(b.selections(), vec![s(3, 5), s(9, 9)]);
        assert_eq!(b.sel, s(9, 9));
    }
}

#[cfg(test)]
mod review5 {
    use super::*;
    #[test]
    fn rv_shift_random() {
        let mut x: u64 = 0x9e3779b97f4a7c15;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n) as usize
        };
        for _ in 0..20000 {
            let mut parts = vec![];
            let mut at = rnd(3);
            for _ in 0..rnd(6) {
                let len = rnd(3);
                let t = "é".repeat(rnd(3));
                parts.push((at..at + len, t));
                at += len + rnd(3);
            }
            let sh = Shift::new(&parts);
            for p in 0..at + 3 {
                for after in [false, true] {
                    assert_eq!(
                        sh.at(p, after),
                        shift(&parts, p, after),
                        "{parts:?} {p} {after}"
                    );
                }
            }
        }
    }
    #[test]
    fn rv_convert_case_scaling() {
        let run = |n: usize| {
            let mut b = Buffer::from_str(&"fooBar x\n".repeat(n));
            let ranges: Vec<_> = (0..n).map(|i| i * 9..i * 9 + 6).collect();
            b.select_ranges(&ranges);
            let t = std::time::Instant::now();
            b.convert_case(crate::commands2::snake_case);
            t.elapsed().as_secs_f64()
        };
        let (a, b) = (run(5000), run(20000));
        assert!(
            b / a < 6.0,
            "5k -> 20k selections: {a:.3}s -> {b:.3}s ({:.1}x)",
            b / a
        );
    }
    #[test]
    fn rv_convert_case_keeps_combining_marks() {
        assert_eq!(
            crate::commands2::snake_case("Cre\u{300}me bru\u{302}le\u{301}e"),
            "cre\u{300}me_bru\u{302}le\u{301}e"
        );
        // Case changes look past the marks.
        assert_eq!(crate::commands2::snake_case("E\u{301}COLE"), "e\u{301}cole");
        assert_eq!(crate::commands2::snake_case("ABC\u{301}d"), "ab_c\u{301}d");
    }
    #[test]
    fn rv_permute_unique_multi_cursor_undo() {
        let mut b = Buffer::from_str("a\na\nb\nx\nc\nc\nd\n");
        b.select_ranges(&[0..5, 8..13]);
        let before = b.text();
        b.permute_lines(crate::commands2::unique);
        assert_eq!(b.text(), "a\nb\nx\nc\nd\n");
        b.undo();
        assert_eq!(b.text(), before);
        assert_eq!(b.selections().len(), 2);
    }
    #[test]
    fn rv_convert_case_many_cursors_time() {
        let n = 50000;
        let text = "fooBar x\n".repeat(n);
        let mut b = Buffer::from_str(&text);
        let ranges: Vec<_> = (0..n).map(|i| i * 9..i * 9 + 6).collect();
        b.select_ranges(&ranges);
        let t = std::time::Instant::now();
        b.convert_case(crate::commands2::snake_case);
        let el = t.elapsed();
        assert!(b.text().starts_with("foo_bar x\n"));
        // Loose for a debug build under parallel tests; the quadratic version took far longer.
        assert!(
            el.as_millis() < 2000,
            "convert_case on {n} selections took {el:?}"
        );
    }

    /// Review 8: random edits (multi-cursor, odd and CR breaks, `\r\n` built from two splices,
    /// undo/redo, reload) with a fixed seed. The incremental odd-breaks flag must equal a full
    /// scan after every edit, and `group_undo`'s span shortcut must give the full-scan ends
    /// (its `debug_assert`), with one undo/redo going back to the marked text and forward again.
    #[test]
    fn review8_random_edits_keep_odd_breaks_and_undo_groups_exact() {
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        let mut rnd = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n.max(1) as u64) as usize
        };
        let pieces = [
            "a",
            "\u{e9}",
            "\n",
            "\r",
            "\r\n",
            "\u{b}",
            "\u{c}",
            "\u{85}",
            "\u{2028}",
            "\u{2029}",
            "xy",
            "\u{1f600}",
            "",
            "q\u{2028}r",
        ];
        let path =
            std::env::temp_dir().join(format!("kiln-review8-odd-{}.txt", std::process::id()));
        fs::write(&path, "one\ntwo\u{2028}three\r\nfour\u{c}\n").unwrap();
        let mut b = Buffer::open(&path).unwrap();
        let check = |b: &Buffer, what: &str| {
            let want = crate::lsp::odd_breaks(b.rope().slice(..));
            assert_eq!(
                b.odd_breaks.get().unwrap_or(want),
                want,
                "stale flag after {what}"
            );
            assert_eq!(b.odd_breaks(), want, "after {what}");
        };
        let mut reloads = 0;
        for round in 0..1500 {
            if round % 50 == 25 {
                // Odd breaks only from disk; the flag must start over.
                fs::write(
                    &path,
                    b.rope().to_string().replace(['\u{2028}', '\u{c}'], "\n") + "\u{2029}",
                )
                .unwrap();
                b.reload().unwrap();
                reloads += 1;
                check(&b, "reload");
            }
            let grouped = rnd(3) == 0;
            let mark = grouped.then(|| (b.undo_mark(), b.rope().to_string()));
            let mut history = false;
            for _ in 0..if grouped { 1 + rnd(6) } else { 1 } {
                let len = b.len_chars();
                // Sorted, disjoint ranges: 1 to 3 cursors.
                let mut pts: Vec<usize> = (0..2 * (1 + rnd(3))).map(|_| rnd(len + 1)).collect();
                pts.sort();
                pts.dedup();
                let ranges: Vec<Range<usize>> =
                    pts.chunks(2).map(|c| c[0]..*c.last().unwrap()).collect();
                let what = match rnd(10) {
                    0 => {
                        history = true;
                        b.undo();
                        "undo"
                    }
                    1 => {
                        history = true;
                        b.redo();
                        "redo"
                    }
                    2 => {
                        b.select_ranges(&ranges);
                        b.backspace();
                        "backspace"
                    }
                    3 => {
                        b.select_ranges(&ranges);
                        b.delete_forward();
                        "delete"
                    }
                    _ => {
                        b.select_ranges(&ranges);
                        b.type_text(pieces[rnd(pieces.len())]);
                        "type"
                    }
                };
                check(&b, what);
            }
            if let Some((mark, before)) = mark {
                let after = b.rope().to_string();
                let steps = b.undo.len();
                b.group_undo(mark);
                assert_eq!(b.rope().to_string(), after);
                check(&b, "group_undo");
                if !history && before != after && steps > b.undo.len() {
                    b.undo();
                    assert_eq!(b.rope().to_string(), before, "round {round}: group undo");
                    check(&b, "group undo");
                    b.redo();
                    assert_eq!(b.rope().to_string(), after, "round {round}: group redo");
                    check(&b, "group redo");
                }
            }
        }
        fs::remove_file(&path).ok();
        assert!(reloads > 0);
    }
    #[test]
    fn word_separators_set_where_words_end() {
        let caret = Selection::caret;
        let mut b = Buffer::from_str("foo-bar.baz qux");
        // Default: '-' and '.' end words, as in Sublime.
        b.word_right(false);
        assert_eq!(b.sel, caret(3));
        b.prefs.words = WordSeps::new(".");
        b.set_selection(caret(0));
        b.word_right(false);
        assert_eq!(b.sel, caret(7), "Ctrl+Right");
        b.set_selection(caret(7));
        b.word_left(false);
        assert_eq!(b.sel, caret(0), "Ctrl+Left");
        b.select_word_at(5);
        assert_eq!(b.sel.range(), 0..7, "double-click");
        b.set_selection(caret(1));
        b.add_next_occurrence();
        assert_eq!(b.sel.range(), 0..7, "Ctrl+D");
        b.set_selection(caret(1));
        assert_eq!(b.highlight_word().as_deref(), Some("foo-bar"));
        // ASCII punctuation left out of the list joins words; non-ASCII separators work.
        let mut b = Buffer::from_str("a$b c\u{e9}d");
        b.prefs.words = WordSeps::new("\u{e9}");
        b.select_word_at(0);
        assert_eq!(b.sel.range(), 0..3);
        b.select_word_at(4);
        assert_eq!(b.sel.range(), 4..5);
        assert_eq!(
            word_hits("x-y x", "x", &WordSeps::new(" ")),
            vec![4..5],
            "'-' joins words when it is not a separator"
        );
    }

    #[test]
    fn auto_match_off_types_brackets_and_quotes_plainly() {
        let mut b = Buffer::from_str("");
        b.prefs.auto_match = false;
        b.type_text("(");
        assert_eq!(b.text(), "(");
        b.type_text("\"");
        assert_eq!(b.text(), "(\"");
        let mut b = Buffer::from_str("()");
        b.prefs.auto_match = false;
        b.set_selection(Selection::caret(1));
        b.type_text(")");
        assert_eq!(b.text(), "())", "no step over the closer");
        let mut b = Buffer::from_str("()");
        b.prefs.auto_match = false;
        b.set_selection(Selection::caret(1));
        b.backspace();
        assert_eq!(b.text(), ")", "Backspace deletes only the opener");
    }
}

#[cfg(test)]
mod review10 {
    use super::*;

    /// save_on_focus_lost mid IME composition: `save_on_blur` runs `tidy_for_save`
    /// (trim_trailing_white_space_on_save) straight on the buffer, not through `act`, so the
    /// editor's `marked` range (char offsets) is not cleared or shifted. The IME's next
    /// update then replaces `marked` at its old offsets. Here the composition is "に" at 5..6
    /// after a line whose 3 trailing spaces get trimmed: 5..6 is now past the end, and the
    /// replace panics inside ropey (the editor's `input_range` does not clamp `marked`).
    #[test]
    fn a_save_trim_mid_composition_moves_the_marked_text() {
        let mut b = Buffer::from_str("a   \nに");
        let mut marked = 5..6;
        assert_eq!(b.rope().slice(marked.clone()).to_string(), "に");
        let edits = crate::settings::save_edits(&b.rope().to_string(), true, true);
        b.replace_keeping_ranges(edits, std::slice::from_mut(&mut marked));
        // The IME commits "日" over what it believes is its composition.
        b.replace(marked, "日");
        assert_eq!(
            b.rope().to_string(),
            "a\n日\n",
            "composition replaced at stale offsets"
        );
    }
}
