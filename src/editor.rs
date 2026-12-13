//! The editor view: draws a Buffer with GPUI and routes input into it.

use crate::buffer::{Buffer, SavedSelections, Selection, word_hits};
use crate::completion::{CompletionState, WordIndex, is_word_text, prefix_at, should_open};
use crate::diff::{Hunk, Mark};
use crate::display::{
    DisplayLine, RowMap, Wrap, char_at_col, cols, expand_cols, expand_from, expand_row,
    guide_indents, leading_cols, wrap_str,
};
use crate::fold::{FoldSet, Region};
use crate::highlight::{FRAME_BUDGET, Highlighter, Span, THEME};
use crate::minimap::{Minimap, colored_blocks};
use crate::minimap_view::MinimapView;
use crate::scroll::{Reveal, Scroll, col_window, max_x};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, GlobalElementId, Hsla, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollDelta, ScrollEvent,
    ShapedLine, SharedString, Style, Task, TextRun, UTF16Selection, Window, actions, div, fill,
    point, prelude::*, px, relative, rgb, size,
};
use std::{
    cell::Cell,
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use syntect::highlighting::{Color as SynColor, FontStyle as SynFontStyle, ThemeSettings};

actions!(
    editor,
    [
        Backspace,
        Delete,
        Left,
        Right,
        Up,
        Down,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        Home,
        End,
        SelectHome,
        SelectEnd,
        DocStart,
        DocEnd,
        SelectDocStart,
        SelectDocEnd,
        PageUp,
        PageDown,
        SelectPageUp,
        SelectPageDown,
        SelectAll,
        Newline,
        Tab,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
        Save,
        SaveAs,
        SingleCursor,
        AddNextOccurrence,
        AddCursorAbove,
        AddCursorBelow,
        DuplicateLine,
        DeleteLine,
        MoveLineUp,
        MoveLineDown,
        SelectLine,
        Indent,
        Outdent,
        /// Shift+Tab: unindent, or with `shift_tab_unindent` off maybe insert a tab.
        ShiftTab,
        SplitIntoLines,
        JoinLines,
        ToggleComment,
        ToggleBlockComment,
        DeleteWordLeft,
        DeleteWordRight,
        InsertLineAfter,
        InsertLineBefore,
        DeleteToLineEnd,
        DeleteToLineStart,
        UpperCase,
        LowerCase,
        SortLines,
        GoToBracket,
        ExpandSelectionToBrackets,
        ExpandSelectionToIndentation,
        SelectAllOccurrences,
        SkipOccurrence,
        SoftUndo,
        ShowCompletions,
        ToggleWordWrap,
        Transpose,
        ExpandSelectionToWord,
        ExpandSelectionToQuotes,
        ExpandSelectionToScope,
        PasteFromHistory,
        ToggleBookmark,
        NextBookmark,
        PrevBookmark,
        ClearBookmarks,
        SelectAllBookmarks,
        ToggleMacroRecording,
        PlayMacro,
        WrapParagraphAtRuler,
        SwapCase,
        TitleCase,
        Fold,
        Unfold,
        UnfoldAll,
        FoldAll,
        FoldLevel2,
        FoldLevel3,
        FoldLevel4,
        FoldLevel5,
        FoldLevel6,
        FoldLevel7,
        FoldLevel8,
        FoldLevel9,
        ToggleSpellCheck,
        NextMisspelling,
        PrevMisspelling,
        SpellingSuggestions,
        NextModification,
        PrevModification,
        RevertModification,
    ]
);

pub fn key_bindings() -> Vec<gpui::KeyBinding> {
    use gpui::KeyBinding as K;
    let c = Some("Editor");
    vec![
        K::new("backspace", Backspace, c),
        K::new("shift-backspace", Backspace, c),
        K::new("delete", Delete, c),
        K::new("left", Left, c),
        K::new("right", Right, c),
        K::new("up", Up, c),
        K::new("down", Down, c),
        K::new("shift-left", SelectLeft, c),
        K::new("shift-right", SelectRight, c),
        K::new("shift-up", SelectUp, c),
        K::new("shift-down", SelectDown, c),
        K::new("ctrl-left", WordLeft, c),
        K::new("ctrl-right", WordRight, c),
        K::new("ctrl-shift-left", SelectWordLeft, c),
        K::new("ctrl-shift-right", SelectWordRight, c),
        K::new("home", Home, c),
        K::new("end", End, c),
        K::new("shift-home", SelectHome, c),
        K::new("shift-end", SelectEnd, c),
        K::new("ctrl-home", DocStart, c),
        K::new("ctrl-end", DocEnd, c),
        K::new("ctrl-shift-home", SelectDocStart, c),
        K::new("ctrl-shift-end", SelectDocEnd, c),
        K::new("pageup", PageUp, c),
        K::new("pagedown", PageDown, c),
        K::new("shift-pageup", SelectPageUp, c),
        K::new("shift-pagedown", SelectPageDown, c),
        K::new("ctrl-a", SelectAll, c),
        K::new("enter", Newline, c),
        K::new("tab", Tab, c),
        K::new("ctrl-c", Copy, c),
        K::new("ctrl-x", Cut, c),
        K::new("ctrl-v", Paste, c),
        K::new("ctrl-z", Undo, c),
        K::new("ctrl-y", Redo, c),
        K::new("ctrl-shift-z", Redo, c),
        K::new("ctrl-s", Save, c),
        K::new("ctrl-shift-s", SaveAs, c),
        K::new("escape", SingleCursor, c),
        K::new("ctrl-d", AddNextOccurrence, c),
        K::new("ctrl-alt-up", AddCursorAbove, c),
        K::new("ctrl-alt-down", AddCursorBelow, c),
        K::new("ctrl-shift-d", DuplicateLine, c),
        K::new("ctrl-shift-k", DeleteLine, c),
        K::new("ctrl-shift-up", MoveLineUp, c),
        K::new("ctrl-shift-down", MoveLineDown, c),
        K::new("ctrl-l", SelectLine, c),
        K::new("ctrl-]", Indent, c),
        K::new("ctrl-[", Outdent, c),
        K::new("ctrl-shift-l", SplitIntoLines, c),
        K::new("ctrl-j", JoinLines, c),
        K::new("ctrl-/", ToggleComment, c),
        K::new("ctrl-shift-/", ToggleBlockComment, c),
        K::new("ctrl-shift-?", ToggleBlockComment, c),
        K::new("ctrl-?", ToggleBlockComment, c),
        K::new("alt-.", crate::tags::CloseTag, c),
        K::new("ctrl-shift-a", crate::tags::ExpandSelectionToTag, c),
        K::new("ctrl-backspace", DeleteWordLeft, c),
        K::new("ctrl-delete", DeleteWordRight, c),
        K::new("ctrl-enter", InsertLineAfter, c),
        K::new("ctrl-shift-enter", InsertLineBefore, c),
        K::new("shift-tab", ShiftTab, c),
        K::new("ctrl-k ctrl-k", DeleteToLineEnd, c),
        K::new("ctrl-k ctrl-backspace", DeleteToLineStart, c),
        K::new("ctrl-k ctrl-u", UpperCase, c),
        K::new("ctrl-k ctrl-l", LowerCase, c),
        K::new("f9", SortLines, c),
        K::new("ctrl-m", GoToBracket, c),
        K::new("ctrl-shift-m", ExpandSelectionToBrackets, c),
        K::new("ctrl-shift-j", ExpandSelectionToIndentation, c),
        K::new("alt-f3", SelectAllOccurrences, c),
        K::new("ctrl-k ctrl-d", SkipOccurrence, c),
        K::new("ctrl-u", SoftUndo, c),
        K::new("ctrl-space", ShowCompletions, c),
        K::new("alt-shift-w", ToggleWordWrap, c),
        K::new("ctrl-t", Transpose, c),
        K::new("ctrl-shift-space", ExpandSelectionToScope, c),
        K::new("ctrl-k ctrl-v", PasteFromHistory, c),
        K::new("ctrl-shift-v", crate::reindent::PasteAndIndent, c),
        K::new("ctrl-f2", ToggleBookmark, c),
        K::new("f2", NextBookmark, c),
        K::new("shift-f2", PrevBookmark, c),
        K::new("ctrl-shift-f2", ClearBookmarks, c),
        K::new("alt-f2", SelectAllBookmarks, c),
        K::new("ctrl-k ctrl-space", crate::commands2::SetMark, c),
        K::new("ctrl-k ctrl-a", crate::commands2::SelectToMark, c),
        K::new("ctrl-k ctrl-w", crate::commands2::DeleteToMark, c),
        K::new("ctrl-k ctrl-x", crate::commands2::SwapWithMark, c),
        K::new("ctrl-k ctrl-g", crate::commands2::ClearMark, c),
        K::new("ctrl-alt-shift-p", crate::commands2::ShowScopeName, c),
        K::new("ctrl-q", ToggleMacroRecording, c),
        K::new("ctrl-shift-q", PlayMacro, c),
        K::new("alt-q", WrapParagraphAtRuler, c),
        // Windows may report Shift+[ as `{`: bind every spelling.
        K::new("ctrl-shift-[", Fold, c),
        K::new("ctrl-shift-{", Fold, c),
        K::new("ctrl-{", Fold, c),
        K::new("ctrl-shift-]", Unfold, c),
        K::new("ctrl-shift-}", Unfold, c),
        K::new("ctrl-}", Unfold, c),
        K::new("ctrl-k ctrl-0", UnfoldAll, c),
        K::new("ctrl-k ctrl-j", UnfoldAll, c),
        K::new("ctrl-k ctrl-1", FoldAll, c),
        K::new("ctrl-k ctrl-2", FoldLevel2, c),
        K::new("ctrl-k ctrl-3", FoldLevel3, c),
        K::new("ctrl-k ctrl-4", FoldLevel4, c),
        K::new("ctrl-k ctrl-5", FoldLevel5, c),
        K::new("ctrl-k ctrl-6", FoldLevel6, c),
        K::new("ctrl-k ctrl-7", FoldLevel7, c),
        K::new("ctrl-k ctrl-8", FoldLevel8, c),
        K::new("ctrl-k ctrl-9", FoldLevel9, c),
        K::new("f6", ToggleSpellCheck, c),
        K::new("ctrl-f6", NextMisspelling, c),
        K::new("ctrl-shift-f6", SpellingSuggestions, c),
        K::new("ctrl-.", NextModification, c),
        K::new("ctrl-,", PrevModification, c),
        K::new("ctrl-k ctrl-z", RevertModification, c),
    ]
}

pub(crate) const BG: u32 = 0x1e1f22;
pub(crate) const GUTTER_FG: u32 = 0x6b6f76;
const GUTTER_ACTIVE: u32 = 0xc8ccd4;
/// Misspelled-word underline.
const SPELL_FG: u32 = 0xe05252;
const SPELL_MISSING: &str = "Spell check is not available on this system";
pub(crate) const TEXT_FG: u32 = 0xd4d4d4;
pub(crate) const SELECTION: u32 = 0x264f78;
const CURRENT_LINE: u32 = 0x26282d;
const CARET: u32 = 0xaeafad;
pub(crate) const ACCENT: u32 = 0xe5c07b;
/// Lines longer than this many chars shape only the columns in view.
const WINDOW_FROM: usize = 1000;
/// Lines a blank line looks up and down for the indent its guides continue.
const GUIDE_LOOK: usize = 50;
/// Leading chars read per line for indent guides.
const GUIDE_SCAN: usize = 400;

/// Quiet time after an edit before the gutter's change marks are recomputed.
const DIFF_DELAY: Duration = Duration::from_millis(150);
/// Gutter change marks: added, modified, deleted.
const DIFF_ADDED: u32 = 0x98c379;
const DIFF_MODIFIED: u32 = 0xe5a54b;
const DIFF_DELETED: u32 = 0xe06c75;
/// Quiet time after an edit before the completion word index is rebuilt.
const INDEX_DELAY: Duration = Duration::from_millis(250);
/// Chars before the caret read to find the word fragment being completed.
const PREFIX_SCAN: usize = 100;

/// Columns of a line the minimap draws.
const MINI_COLS: usize = 100;
/// Narrower panes (narrow splits) get no minimap.
const MINI_MIN_PANE_W: f32 = 500.;

fn to_hsla(c: SynColor) -> Hsla {
    gpui::Rgba {
        r: c.r as f32 / 255.,
        g: c.g as f32 / 255.,
        b: c.b as f32 / 255.,
        a: c.a as f32 / 255.,
    }
    .into()
}

/// A colour from the syntax theme, or `fallback` if the theme leaves it out.
pub(crate) fn themed(pick: fn(&ThemeSettings) -> Option<SynColor>, fallback: u32) -> Hsla {
    pick(&THEME.settings).map_or_else(|| rgb(fallback).into(), to_hsla)
}

/// A window colour derived from the colour scheme: sidebar, tabs, status bar, panels, pickers.
pub(crate) fn ui(pick: fn(&crate::highlight::Ui) -> SynColor) -> Hsla {
    to_hsla(pick(crate::highlight::ui()))
}

/// Text runs for one line from its highlight spans; plain text if they don't add up.
fn runs_for(spans: &[Span], text_len: usize, window: &Window) -> Vec<TextRun> {
    let base = window.text_style().font();
    if spans.iter().map(|s| s.0).sum::<usize>() != text_len {
        return vec![run(text_len, themed(|s| s.foreground, TEXT_FG), window)];
    }
    spans
        .iter()
        .map(|(len, style)| {
            let mut font = base.clone();
            if style.font_style.contains(SynFontStyle::BOLD) {
                font.weight = gpui::FontWeight::BOLD;
            }
            if style.font_style.contains(SynFontStyle::ITALIC) {
                font.style = gpui::FontStyle::Italic;
            }
            TextRun {
                len: *len,
                font,
                color: to_hsla(style.foreground),
                background_color: None,
                underline: None,
                strikethrough: None,
            }
        })
        .collect()
}

/// What the last paint produced, used for mouse hit-testing and IME placement.
struct Layout {
    text_origin: Point<Pixels>,
    line_height: Pixels,
    /// Visual row (a line, or a wrapped row) at the top of `rows`.
    first_row: usize,
    /// Per drawn row, top to bottom.
    rows: Vec<DrawnRow>,
    /// Horizontal scroll limit from the lines in view, for the wheel.
    max_x: f32,
    /// Width of one display column in px.
    char_w: f32,
    /// Left edge of the fold arrow column; it runs to the text.
    fold_x: Pixels,
    viewport_lines: usize,
    /// Text area size in px, for the minimap.
    height: f32,
    width: f32,
}

/// One drawn row: its line, which wrapped row of it, where its shaped text starts on screen,
/// the text, and its char map.
struct DrawnRow {
    line: usize,
    row: usize,
    x0: Pixels,
    shaped: ShapedLine,
    dl: DisplayLine,
    /// Left edge of the fold marker drawn after a folded line's text.
    marker: Option<Pixels>,
}

/// Row layout while wrapping or folding: rows per line (none for folded-away lines), and the
/// breaks of lines looked at recently.
struct WrapView {
    /// Whether lines wrap; without it every visible line is one row.
    wraps: bool,
    /// Display columns per row, and the tab size the breaks were found with.
    cols: usize,
    tab: usize,
    map: RowMap,
    lines: HashMap<usize, Rc<Wrap>>,
    /// The breaks of every line when not wrapping: none.
    flat: Rc<Wrap>,
    /// Buffer version the counts are for.
    version: u64,
}

/// Lines' breaks kept in a `WrapView` before it starts over.
const WRAP_CACHE: usize = 4096;
/// Lines this many chars long keep the breaks counting their rows found, for drawing them.
const WRAP_KEEP: usize = 1 << 16;

fn line_chars(b: &Buffer, line: usize) -> impl Iterator<Item = char> + '_ {
    let s = b.line_start(line);
    b.rope().chars_at(s).take(b.line_end(line) - s)
}

/// `line`'s indent in display columns for folding; None if blank.
fn indent_of(b: &Buffer, tab: usize, line: usize) -> Option<usize> {
    leading_cols(line_chars(b, line), tab, GUIDE_SCAN)
}

/// Fold regions of `b`: brackets, comments and headings for its file type, else indentation.
fn folder(b: &Buffer, tab: usize) -> crate::fold::Folder<'_> {
    let ext = b.path.as_deref().and_then(|p| p.extension());
    crate::fold::Folder {
        syn: crate::fold::syntax_for(ext.and_then(|e| e.to_str())),
        rope: b.rope(),
        tab,
        max: GUIDE_SCAN,
    }
}

/// The region `line` heads, if any.
fn region(b: &Buffer, tab: usize, line: usize) -> Option<Region> {
    folder(b, tab).region_at(line)
}

/// Where `line` breaks into rows `cols` wide.
fn wrap_of(b: &Buffer, line: usize, tab: usize, cols: usize) -> Wrap {
    let text = b.rope().slice(b.line_start(line)..b.line_end(line));
    match text.as_str() {
        Some(s) => wrap_str(s, tab, cols),
        None => wrap_str(&text.to_string(), tab, cols),
    }
}

/// The regions `level` deep (1: the outermost), for Fold Level.
fn level_regions(b: &Buffer, tab: usize, level: usize) -> Vec<Region> {
    folder(b, tab).level(level - 1)
}

/// Bring the highlighter, folds and row layout up to date with the buffer's edits since the
/// last call, and unfold folds hiding a caret.
fn sync_edits(
    buffer: &mut Buffer,
    highlighter: &mut Highlighter,
    folds: &mut FoldSet,
    wrap: Option<&mut WrapView>,
    tab: usize,
) {
    let edited = buffer.take_edited_line();
    let tail = buffer.take_edited_tail().unwrap_or(0);
    let mut from = edited;
    if let Some(line) = edited {
        highlighter.invalidate(line, buffer);
        let parts = buffer.take_line_edits();
        let b = &*buffer;
        // A touched fold is kept only if its region still ends by `hi`: look no further.
        let at = |l, hi: usize| folder(b, tab).region_within(l, hi.saturating_add(1));
        let low = match parts {
            Some(p) => folds.map_edits(&p, b.len_lines(), at),
            None => folds.map_edit(line, tail, b.len_lines(), at),
        };
        from = low.map_or(from, |l| Some(l.min(line)));
    }
    if !folds.is_empty() {
        for s in buffer.selections() {
            if let Some(h) = folds.reveal(buffer.line_of(s.head)) {
                from = Some(from.map_or(h, |l| l.min(h)));
            }
        }
    }
    if let Some(w) = wrap
        && (from.is_some() || w.version != buffer.version())
    {
        w.edited(buffer, from.unwrap_or(0));
    }
}

/// Whether chars `r` hold a tab. Tab-free, a char's display column is its index in the line,
/// which lets long lines skip walking their chars.
fn has_tab(b: &Buffer, r: Range<usize>) -> bool {
    b.rope().slice(r).chunks().any(|c| c.contains('\t'))
}

/// Display columns of `line`, tabs expanded.
fn line_cols(b: &Buffer, line: usize, tab: usize) -> usize {
    let (s, e) = (b.line_start(line), b.line_end(line));
    if e - s > WINDOW_FROM && !has_tab(b, s..e) {
        return e - s;
    }
    cols(line_chars(b, line), tab)
}

/// Display column of char `at` within its line.
fn col_of(b: &Buffer, at: usize, tab: usize) -> usize {
    let s = b.line_start(b.line_of(at));
    if at - s > WINDOW_FROM && !has_tab(b, s..at) {
        return at - s;
    }
    cols(b.rope().chars_at(s).take(at - s), tab)
}

/// `expand_cols` of `line` over display columns `window`; a line without tabs starts at the
/// window rather than walking up to it.
fn expand_line(b: &Buffer, line: usize, tab: usize, window: Range<usize>) -> DisplayLine {
    let (s, e) = (b.line_start(line), b.line_end(line));
    if window.start > 0 && !has_tab(b, s..e) {
        let c = (s + window.start).min(e);
        let byte = b.rope().char_to_byte(c) - b.rope().char_to_byte(s);
        let chars = b.rope().chars_at(c).take(e - c);
        return expand_from(chars, tab, window, (c - s, byte, c - s));
    }
    expand_cols(line_chars(b, line), tab, window)
}

/// The spaces and tabs `mode` marks on the row of `line` covering chars `row` (`dl` drawn from
/// it), as (line char, is a tab). Only drawn chars are looked at, so a long line costs a window.
fn row_white_space(
    b: &Buffer,
    line: usize,
    row: Range<usize>,
    dl: &DisplayLine,
    sels: &[Selection],
    mode: crate::settings::DrawWhiteSpace,
) -> Vec<(usize, bool)> {
    let (ls, le) = (b.line_start(line), b.line_end(line));
    let rope = b.rope();
    let blank = |c: &char| *c == ' ' || *c == '\t';
    let drawn = dl.drawn();
    let (lo, hi) = (drawn.start.max(row.start - ls), drawn.end.min(row.end - ls));
    let hi = hi.max(lo);
    // Whether the `n` chars before (`back`) or from line char `at` are all blank. shortcut: a
    // run longer than `RUN` counts as blank throughout, so a huge blank line costs a window.
    const RUN: usize = 1 << 16;
    let blank_run = |at: usize, n: usize, back: bool| {
        let it = rope.chars_at(ls + at);
        let it = if back { it.reversed() } else { it };
        it.take(n.min(RUN)).all(|c| blank(&c))
    };
    // Only where they fall on this row matters: scan out from the row to the first non-blank.
    let lead_end = match mode.leading && blank_run(lo, lo, true) {
        true => {
            lo + rope
                .chars_at(ls + lo)
                .take(hi - lo)
                .take_while(blank)
                .count()
        }
        false => 0,
    };
    // A row all leading needs no trailing scan.
    let trail_start = match mode.trailing
        && lead_end < hi
        && blank_run(hi, (le - ls).saturating_sub(hi), false)
    {
        true => {
            let back = rope.chars_at(ls + hi).reversed().take(hi - lo);
            hi - back.take_while(blank).count()
        }
        false => usize::MAX,
    };
    let sels: Vec<Range<usize>> = (sels.iter().map(|s| s.range()))
        .filter(|r| mode.selection && r.start < le && r.end > ls)
        .map(|r| r.start.max(ls) - ls..r.end.min(le) - ls)
        .collect();
    let chars = (rope.chars_at(ls + lo).take(hi - lo).enumerate()).map(|(i, c)| (lo + i, c));
    crate::display::white_space_marks(chars, lead_end, trail_start, &sels, mode)
}

/// Furthest the view scrolls down, in px: the last row at the top, or with `past_end` off, at
/// the bottom of a `view_h` px view.
fn scroll_max(rows: usize, lh: f32, view_h: f32, past_end: bool) -> f32 {
    if past_end {
        lh * rows.saturating_sub(1) as f32
    } else {
        (lh * rows as f32 - view_h).max(0.)
    }
}

/// Whether `save_on_focus_lost` saves a tab that lost focus: it must be `enabled`, have a
/// file that is still `on_disk` and `unchanged` there since kiln last read or wrote it, and
/// unsaved changes. A file changed on disk waits for its warning or an explicit save.
pub(crate) fn saves_on_blur(
    enabled: bool,
    has_path: bool,
    dirty: bool,
    on_disk: bool,
    unchanged: bool,
) -> bool {
    enabled && has_path && dirty && on_disk && unchanged
}

/// Whether `path`'s modified time is still `recorded`, the one kiln last read or wrote. None
/// recorded (a session from before kiln kept it) counts as changed.
pub(crate) fn unchanged_on_disk(path: &Path, recorded: Option<std::time::SystemTime>) -> bool {
    let disk = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    disk.is_some() && disk == recorded
}

/// The end of the last line not folded away: where a move past the last row stops.
fn doc_end_shown(b: &Buffer, f: &FoldSet) -> usize {
    let last = b.len_lines() - 1;
    let shown = match f.is_hidden(last) {
        true => f.header_of(last).unwrap_or(last),
        false => last,
    };
    b.line_end(shown)
}

/// Rows each of `lines` wraps into (0 if folded away, 1 if `cols` is None), walking them in
/// order (cheaper than looking up each); short lines skip finding the breaks. Very long lines'
/// breaks are shared with `kept` (`WrapView::lines`), so an edit wraps them once.
fn row_counts(
    b: &Buffer,
    f: &FoldSet,
    lines: Range<usize>,
    tab: usize,
    cols: Option<usize>,
    kept: &mut HashMap<usize, Rc<Wrap>>,
) -> Vec<u32> {
    let shown = f.shown_in(lines.clone());
    let Some(cols) = cols else {
        return shown.map(u32::from).collect();
    };
    let rope = b.rope();
    let mut rows = |i: usize, l: ropey::RopeSlice| {
        let len = l.len_chars();
        let l = match len > 0 && l.char(len - 1) == '\n' {
            true => l.slice(..len - 1),
            false => l,
        };
        if l.len_chars() * tab.max(1) <= cols {
            return 1;
        }
        if l.len_chars() >= WRAP_KEEP && l.len_chars() == b.line_end(i) - b.line_start(i) {
            let w = kept
                .entry(i)
                .or_insert_with(|| Rc::new(wrap_of(b, i, tab, cols)));
            return w.rows() as u32;
        }
        let w = match l.as_str() {
            Some(s) => wrap_str(s, tab, cols),
            None => wrap_str(&l.to_string(), tab, cols),
        };
        w.rows() as u32
    };
    // Bytes and tabs per line from one scan. A line is at most as wide as its bytes, with
    // each tab counted `tab` wide; one no wider than a row is one row. Only wider ones need
    // their chars.
    let lens = line_bytes(rope, lines.clone());
    if lens.len() == lines.len() {
        return (lens.into_iter().zip(lines).zip(shown))
            .map(|(((len, tabs), i), shown)| match shown {
                false => 0,
                true if len + tabs * tab.saturating_sub(1) <= cols => 1,
                true => rows(i, rope.line(i)),
            })
            .collect();
    }
    // Other line breaks than '\n' (which ropey also counts) are in there: walk the lines.
    (rope.lines_at(lines.start).take(lines.len()).zip(shown))
        .zip(lines)
        .map(|((l, shown), i)| if shown { rows(i, l) } else { 0 })
        .collect()
}

/// Byte length (without the '\n') and tabs of each line in `lines`, split at '\n' only: as
/// many as `lines` holds unless other line breaks are in there.
fn line_bytes(rope: &ropey::Rope, lines: Range<usize>) -> Vec<(usize, usize)> {
    let last = lines.end >= rope.len_lines();
    let end = match last {
        true => rope.len_bytes(),
        false => rope.line_to_byte(lines.end),
    };
    let mut lens = Vec::with_capacity(lines.len());
    let mut cur = (0, 0);
    for chunk in rope
        .byte_slice(rope.line_to_byte(lines.start)..end)
        .chunks()
    {
        let any = chunk.contains('\t');
        let tabs = |s: &str| match any {
            true => s.bytes().filter(|&b| b == b'\t').count(),
            false => 0,
        };
        let mut rest = chunk;
        while let Some(p) = rest.find('\n') {
            lens.push((cur.0 + p, cur.1 + tabs(&rest[..p])));
            cur = (0, 0);
            rest = &rest[p + 1..];
        }
        cur = (cur.0 + rest.len(), cur.1 + tabs(rest));
    }
    if last {
        lens.push(cur);
    }
    lens
}

impl WrapView {
    fn new(b: &Buffer, wraps: bool, cols: usize, tab: usize) -> Self {
        Self {
            wraps,
            cols,
            tab,
            map: RowMap::new(b.len_lines()),
            lines: HashMap::new(),
            flat: Rc::default(),
            version: b.version(),
        }
    }

    /// Forget what an edit from `line` on may have changed.
    fn edited(&mut self, b: &Buffer, line: usize) {
        self.map.invalidate_from(line, b.len_lines());
        self.lines.clear();
        self.version = b.version();
    }

    fn wrap(&mut self, b: &Buffer, line: usize) -> Rc<Wrap> {
        if !self.wraps {
            return self.flat.clone();
        }
        if self.lines.len() >= WRAP_CACHE {
            self.lines.clear();
        }
        let (tab, cols) = (self.tab, self.cols);
        self.lines
            .entry(line)
            .or_insert_with(|| Rc::new(wrap_of(b, line, tab, cols)))
            .clone()
    }

    fn counted_cols(&self) -> Option<usize> {
        self.wraps.then_some(self.cols)
    }

    /// First visual row of `line`.
    fn row_of_line(&mut self, b: &Buffer, f: &FoldSet, line: usize) -> usize {
        let (tab, cols, kept) = (self.tab, self.counted_cols(), &mut self.lines);
        self.map
            .row_of(line, &mut |r| row_counts(b, f, r, tab, cols, kept))
    }

    /// Visual row of the caret at char `at`.
    fn row_of_char(&mut self, b: &Buffer, f: &FoldSet, at: usize) -> usize {
        let line = b.line_of(at);
        self.row_of_line(b, f, line) + self.wrap(b, line).row_of(at - b.line_start(line))
    }

    /// (line, row within it) at visual row `row`.
    fn locate(&mut self, b: &Buffer, f: &FoldSet, row: usize) -> (usize, usize) {
        let (tab, cols, kept) = (self.tab, self.counted_cols(), &mut self.lines);
        self.map
            .locate(row, &mut |r| row_counts(b, f, r, tab, cols, kept))
    }

    /// Visual rows in the document; estimated for stretches not counted yet.
    fn total(&self, b: &Buffer, f: &FoldSet) -> usize {
        let r = b.rope();
        self.map.total(|lines| {
            let wrapped = match self.wraps {
                true => (r.line_to_char(lines.end) - r.line_to_char(lines.start)) / self.cols,
                false => 0,
            };
            lines.len() - f.hidden_in(lines) + wrapped
        })
    }

    /// Display column of the caret at char `at`, counted from its row's left edge.
    fn x_col(&mut self, b: &Buffer, at: usize) -> usize {
        let line = b.line_of(at);
        let ls = b.line_start(line);
        let w = self.wrap(b, line);
        let r = w.row_of(at - ls);
        let col = cols(line_chars(b, line).take(at - ls), self.tab);
        col - w.row_start(r).1 + w.row_x(r)
    }

    /// Char at display column `x` (from the left edge) of row `r` of `line`. Rows but the last
    /// stop before their final char, which would draw at the start of the next row.
    fn char_at_x(&mut self, b: &Buffer, line: usize, r: usize, x: usize) -> usize {
        let w = self.wrap(b, line);
        let (start, col) = w.row_start(r);
        let end = match w.breaks.get(r) {
            Some(next) => next.0 - 1,
            None => b.line_end(line) - b.line_start(line),
        };
        let at = char_at_col(
            line_chars(b, line),
            self.tab,
            col + x.saturating_sub(w.row_x(r)),
        )
        .0;
        b.line_start(line) + at.clamp(start, end.max(start))
    }
}

/// Vintage's register when `vintage_use_clipboard` is off: what the last yank or delete took.
struct ViRegister(String);
impl gpui::Global for ViRegister {}

pub struct Editor {
    buffer: Buffer,
    focus_handle: FocusHandle,
    scroll: Scroll,
    /// Horizontal scroll; its `y` is the x offset in px.
    hscroll: Scroll,
    marked: Option<Range<usize>>,
    /// The workspace's `save_on_focus_lost` hook on this editor: dropped with it.
    pub(crate) blur_hook: Option<gpui::Subscription>,
    layout: Option<Layout>,
    autoscroll: Option<Reveal>,
    selecting: bool,
    /// Display (line, column) where an Alt or middle-button column drag started.
    column_from: Option<(usize, usize)>,
    status: Option<SharedString>,
    highlighter: Highlighter,
    epoch: std::time::Instant,
    /// Minimap press y while its left button is down.
    mini_drag: Rc<Cell<Option<f32>>>,
    /// Scroll position when the minimap drag started.
    mini_start: f32,
    /// Whether the last render drew the minimap.
    mini_shown: Cell<bool>,
    /// Set by the workspace: whether another open editor already has this path.
    pub(crate) path_taken: Option<PathTaken>,
    /// Set by the workspace in distraction-free mode: no minimap, no status bar.
    pub(crate) bare: bool,
    /// Words of the buffer for completion, rebuilt in the background after edits.
    words: Arc<WordIndex>,
    /// Buffer version the latest index build was started for.
    words_version: u64,
    /// The pending (debounced) index build; replacing it cancels the old one.
    words_task: Option<Task<()>>,
    /// The open completion popup.
    completion: Option<CompletionState>,
    /// Bumped per suggestion request, so a late answer to an older one is dropped.
    suggest_gen: u64,
    suggest_task: Option<Task<()>>,
    /// Word wrap for this tab, set by Toggle Word Wrap; None follows the setting.
    wrap_on: Option<bool>,
    /// Spell check for this tab, set by F6; None follows the setting.
    spell_on: Option<bool>,
    /// Row layout while wrapping or folding, made by the first frame that knows the width.
    wrap: Option<WrapView>,
    folds: FoldSet,
    /// Tab size the last frame drew with, for fold indents.
    tab: usize,
    /// The mouse is over the gutter: show the fold arrows.
    gutter_hover: bool,
    /// The definitions popup for the word under the mouse (hover.rs).
    pub(crate) hover: crate::hover::Hover,
    /// The last frame's top line and how many of its rows were scrolled past.
    top: Option<(usize, f32)>,
    /// A top line from a session, to scroll to once a frame knows the layout.
    pending_top: Option<(usize, f32)>,
    /// Incremental diff (diff.rs): the reference text and its line hashes, the mode it was
    /// loaded for, the buffer's hunks against it, and the version they were started for.
    diff_base: Option<(ropey::Rope, Arc<Vec<u64>>)>,
    diff_mode: Option<crate::settings::MiniDiff>,
    hunks: Arc<Vec<Hunk>>,
    diff_version: u64,
    diff_task: Option<Task<()>>,
    base_task: Option<Task<()>>,
    /// Snippet field mode: Tab / Shift+Tab move between the fields.
    snippet: Option<crate::snippets::Session>,
    /// Diagnostics and hover from the file's language server (lsp.rs).
    pub(crate) lsp: crate::lsp::View,
    /// Set for an image file: the tab shows it instead of the (empty) buffer.
    pub(crate) image: Option<crate::image_view::ImageView>,
    /// vi mode state (vintage.rs), and the keystroke hook that feeds it.
    vintage: crate::vintage::Vintage,
    _vintage_keys: gpui::Subscription,
}

pub(crate) type PathTaken = Rc<dyn Fn(&Path, &App) -> bool>;

/// Selections and scroll position, to put back after a preview (goto line/symbol).
pub(crate) struct ViewState {
    sels: SavedSelections,
    scroll_y: f32,
    scroll_x: f32,
}

impl ViewState {
    /// Selections (primary first, not empty) and scroll, as a session stores them.
    pub(crate) fn from_parts(sels: SavedSelections, scroll_y: f32) -> Self {
        // The session keeps no horizontal scroll; the caret reveal sets it on the first frame.
        Self {
            sels,
            scroll_y,
            scroll_x: 0.,
        }
    }

    pub(crate) fn parts(&self) -> (&SavedSelections, f32) {
        (&self.sels, self.scroll_y)
    }
}

impl Editor {
    pub fn new(path: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let mut status = None;
        let buffer = match path {
            Some(p) if p.exists() => Buffer::open(&p).unwrap_or_else(|e| {
                status = Some(format!("Could not open {}: {e}", p.display()).into());
                Buffer::default()
            }),
            Some(p) => {
                let mut b = Buffer::default();
                b.path = Some(p);
                b.crlf = crate::settings::get(cx).default_line_ending.crlf();
                b
            }
            None => {
                let mut b = Buffer::default();
                b.crlf = crate::settings::get(cx).default_line_ending.crlf();
                b
            }
        };
        let mut ed = Self::with_buffer(buffer, cx);
        ed.status = status;
        ed
    }

    pub fn with_buffer(mut buffer: Buffer, cx: &mut Context<Self>) -> Self {
        // An image's path stays out of the buffer, so nothing can save text over the file.
        // Unsaved text (a session's) or a file not written yet stays a text tab.
        let stub = !buffer.dirty && buffer.len_chars() == 0;
        let image =
            (buffer.path).take_if(|p| stub && p.is_file() && crate::image_view::is_image(p));
        let mut ed = Self {
            highlighter: Highlighter::for_buffer_lazy(&buffer),
            buffer,
            focus_handle: cx.focus_handle(),
            scroll: Scroll::default(),
            hscroll: Scroll::default(),
            marked: None,
            blur_hook: None,
            layout: None,
            autoscroll: Some(Reveal::Keyboard),
            selecting: false,
            column_from: None,
            status: None,
            epoch: std::time::Instant::now(),
            mini_drag: Rc::default(),
            mini_start: 0.,
            mini_shown: Cell::new(false),
            path_taken: None,
            bare: false,
            words: Arc::default(),
            words_version: 0,
            words_task: None,
            completion: None,
            suggest_gen: 0,
            suggest_task: None,
            wrap_on: None,
            spell_on: None,
            wrap: None,
            folds: FoldSet::default(),
            tab: 4,
            gutter_hover: false,
            hover: Default::default(),
            top: None,
            pending_top: None,
            diff_base: None,
            diff_mode: None,
            hunks: Arc::default(),
            diff_version: 0,
            diff_task: None,
            base_task: None,
            snippet: None,
            lsp: Default::default(),
            image: None,
            vintage: crate::vintage::Vintage::new(
                crate::settings::get(cx).vintage_start_in_command_mode,
            ),
            _vintage_keys: {
                // Before key bindings, so command-mode keys don't type or run editor actions.
                let me = cx.weak_entity();
                cx.intercept_keystrokes(move |e, window, cx| {
                    if crate::settings::get(cx).vintage
                        && let Some(ed) = me.upgrade()
                        && ed.read(cx).focus_handle.is_focused(window)
                        && ed.read(cx).image.is_none()
                    {
                        ed.update(cx, |ed, cx| ed.vintage_key(&e.keystroke, window, cx));
                    }
                })
            },
        };
        if let Some(path) = image {
            ed.image = Some(crate::image_view::ImageView::new(path, cx));
            return ed;
        }
        ed.index_words(false, cx);
        ed.load_diff_base(cx);
        ed
    }

    /// Copy the settings buffer edits read into the buffer; new word separators re-index words.
    fn sync_prefs(&mut self, cx: &mut Context<Self>) {
        let s = self.view_prefs(cx);
        self.buffer.prefs.auto_match = s.auto_match_enabled;
        self.buffer.prefs.auto_indent = s.auto_indent;
        self.buffer.prefs.smart_indent = s.smart_indent;
        if self.buffer.prefs.words.src() != s.word_separators {
            self.buffer.prefs.words = crate::buffer::WordSeps::new(&s.word_separators);
            self.index_words(false, cx);
        }
    }

    /// Rebuild the word index off the UI thread, after `INDEX_DELAY` if `debounce`.
    fn index_words(&mut self, debounce: bool, cx: &mut Context<Self>) {
        self.words_version = self.buffer.version();
        let (rope, seps) = (self.buffer.rope().clone(), self.buffer.prefs.words.clone());
        self.words_task = Some(cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor().timer(INDEX_DELAY).await;
            }
            let words = cx
                .background_spawn(async move { WordIndex::from_rope(&rope, &seps) })
                .await;
            this.update(cx, |ed, _| ed.words = Arc::new(words)).ok();
        }));
    }

    // ---- Incremental diff (logic in diff.rs) ----

    /// Load the reference text off the UI thread, then diff against it.
    fn load_diff_base(&mut self, cx: &mut Context<Self>) {
        let mode = crate::settings::get(cx).mini_diff;
        self.diff_mode = Some(mode);
        let path = self.buffer.path.clone();
        // Untitled tabs have nothing to differ from.
        let current = (!self.buffer.dirty && path.is_some()).then(|| self.buffer.rope().clone());
        let forced = self.buffer.forced_encoding;
        self.base_task = Some(cx.spawn(async move |this, cx| {
            let base = cx
                .background_spawn(
                    async move { crate::diff::load_base(mode, path, current, forced) },
                )
                .await;
            this.update(cx, |ed, cx| {
                ed.diff_base = base.map(|(r, h)| (r, Arc::new(h)));
                ed.diff_hunks(false, cx);
            })
            .ok();
        }));
    }

    /// Recompute the hunks in the background, after `DIFF_DELAY` if `debounce`.
    fn diff_hunks(&mut self, debounce: bool, cx: &mut Context<Self>) {
        self.diff_version = self.buffer.version();
        let Some((_, base)) = self.diff_base.clone() else {
            self.diff_task = None;
            if !self.hunks.is_empty() {
                self.hunks = Arc::default();
                cx.notify();
            }
            return;
        };
        let rope = self.buffer.rope().clone();
        self.diff_task = Some(cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor().timer(DIFF_DELAY).await;
            }
            let hunks = cx
                .background_spawn(async move { crate::diff::buffer_hunks(&base, &rope) })
                .await;
            this.update(cx, |ed, cx| {
                ed.hunks = Arc::new(hunks);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Hunks for the text as it is now, for the commands: the background result may be stale.
    fn hunks_now(&self) -> Vec<Hunk> {
        self.diff_base.as_ref().map_or(vec![], |(_, base)| {
            crate::diff::buffer_hunks(base, self.buffer.rope())
        })
    }

    /// Next/Prev Modification: caret to the start of the next (previous) change, wrapping.
    fn goto_modification(&mut self, forward: bool, cx: &mut Context<Self>) {
        let line = self.buffer.line_of(self.buffer.sel.head);
        // A fold header stands for its folded lines, as its gutter mark does: Next skips them.
        let line = if forward {
            self.marked_lines(line).end - 1
        } else {
            line
        };
        match crate::diff::step(&self.hunks_now(), line, forward) {
            Some(h) => {
                let at = self
                    .buffer
                    .line_start(h.new.start.min(self.buffer.len_lines() - 1));
                self.jump(cx, |b| b.set_selection(Selection::caret(at)));
            }
            None => self.set_status("No modifications".into(), cx),
        }
    }

    /// The lines a gutter change mark on `line` covers: a fold header's include its fold.
    fn marked_lines(&self, line: usize) -> Range<usize> {
        line..self.folds.at(line).map_or(line + 1, |f| f.end + 1)
    }

    /// Revert Modification: the changes marked at the caret back to the reference text, one
    /// undo step. On a fold header that is every change in the fold.
    fn revert_modification(&mut self, cx: &mut Context<Self>) {
        let line = self.buffer.line_of(self.buffer.sel.head);
        let hunks = self.hunks_now();
        let edits: Vec<_> = match &self.diff_base {
            Some((base, _)) => crate::diff::hunks_in(&hunks, self.marked_lines(line))
                .iter()
                .map(|h| crate::diff::revert_edit(base, self.buffer.rope(), h))
                .collect(),
            None => vec![],
        };
        if edits.is_empty() {
            return self.set_status("No modification at the caret".into(), cx);
        }
        self.act(cx, |b| b.replace_many(edits));
    }

    /// Look up completions for the word fragment before a lone caret and open the popup
    /// with them (or close it if there are none). `manual`: Ctrl+Space rather than typing.
    fn request_completions(&mut self, manual: bool, cx: &mut Context<Self>) {
        self.suggest_gen += 1;
        let b = &self.buffer;
        let head = b.sel.head;
        let from = head
            .saturating_sub(PREFIX_SCAN)
            .max(b.line_start(b.line_of(head)));
        let before = b.slice(from..head);
        let (col, prefix) = prefix_at(&before, usize::MAX, &b.prefs.words);
        let single = b.sel.is_empty() && b.selections().len() == 1;
        if !should_open(prefix.chars().count(), manual, single) {
            self.completion = None;
            return;
        }
        let (generation, version, start) = (self.suggest_gen, b.version(), from + col);
        let (words, prefix) = (self.words.clone(), prefix.to_string());
        let method = "textDocument/completion";
        let lsp = crate::lsp::ask(cx.entity_id(), b.rope(), version, head, method, cx);
        let lsp_prefix = prefix.clone();
        let triggers: Vec<String> = self.snippets().into_iter().map(|s| s.trigger).collect();
        // The fuzzy pass over a big index takes tens of ms: keep it off the UI thread.
        let found = cx.background_spawn(async move {
            let max = crate::completion::MAX_ITEMS;
            let words = crate::completion::suggest(&words, &prefix, max);
            let triggers: Vec<&str> = triggers.iter().map(String::as_str).collect();
            crate::snippets::merge_items(&triggers, &prefix, words, max)
        });
        self.suggest_task = Some(cx.spawn(async move |this, cx| {
            let items = found.await;
            let current = |ed: &Self| {
                let b = &ed.buffer;
                ed.suggest_gen == generation && b.version() == version && b.sel.head == head
            };
            this.update(cx, |ed, cx| {
                if current(ed) {
                    ed.completion = CompletionState::new(items, start);
                    cx.notify();
                }
            })
            .ok();
            // The language server's words go ahead of the buffer's once it answers.
            let Some(Ok(answer)) = (match lsp {
                Some(rx) => Some(rx.await),
                None => None,
            }) else {
                return;
            };
            this.update(cx, |ed, cx| {
                if current(ed) {
                    let words = crate::lsp::completion_words(&answer, &lsp_prefix);
                    let buffer = ed.completion.take().map_or(vec![], |c| c.items);
                    let max = crate::completion::MAX_ITEMS;
                    let items = crate::lsp::merge_words(words, buffer, max);
                    ed.completion = CompletionState::new(items, start);
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Put the selected suggestion in place of the fragment; false if no popup is open.
    fn accept_completion(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(c) = self.completion.take() else {
            return false;
        };
        let (range, word) = c.accept(self.buffer.sel.head);
        match self.snippets().into_iter().find(|s| s.trigger == word) {
            // Only the bare fragment is a trigger: `suggest` never lists it as a word.
            Some(s) if self.buffer.slice(range.clone()) == word => {
                self.expand_snippet(&s.content, vec![range], false, cx)
            }
            _ => self.act(cx, |b| b.replace_many(vec![(range, word)])),
        }
        true
    }

    // ---- Snippets (logic in snippets.rs) ----

    /// This file's extension, lowercased; empty when it has none.
    fn ext(&self) -> String {
        let ext = self.path().and_then(|p| p.extension());
        ext.map_or(String::new(), |e| e.to_string_lossy().to_lowercase())
    }

    /// The snippets for this file's syntax (or extension).
    pub(crate) fn snippets(&self) -> Vec<crate::snippets::Snippet> {
        let ext = self
            .path()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str());
        let scope = crate::snippets::scope_for(self.highlighter.syntax_name(), ext);
        crate::snippets::for_scope(&scope)
    }

    /// Put `body` in place of each of `ranges` (one undo step) and start its fields;
    /// `selected`: the ranges are the selections `$SELECTION` stands for.
    fn expand_snippet(
        &mut self,
        body: &str,
        ranges: Vec<Range<usize>>,
        selected: bool,
        cx: &mut Context<Self>,
    ) {
        self.end_snippet();
        let unit = self.buffer.indent_unit_for(self.view_prefs(cx));
        let name = (self.path().and_then(|p| p.file_name()))
            .map_or(String::new(), |n| n.to_string_lossy().into_owned());
        let mut s = None;
        self.act(cx, |b| {
            s = crate::snippets::expand(b, body, &ranges, &name, &unit, selected)
        });
        self.snippet = s;
    }

    /// Carry the fields through the edits since the last look; an edit outside the current
    /// field ends field mode.
    fn sync_snippet(&mut self) {
        if let Some(s) = &mut self.snippet
            && !self.buffer.take_edit_log().is_some_and(|log| s.sync(&log))
        {
            self.end_snippet();
        }
    }

    fn end_snippet(&mut self) {
        self.snippet = None;
        self.buffer.log_edits(false);
    }

    /// Tab / Shift+Tab in field mode; false (field mode over) if no caret is in the field.
    fn snippet_step(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        self.sync_snippet();
        let Some(mut s) = self.snippet.take() else {
            return false;
        };
        if !s.holds_carets(&self.buffer) {
            self.end_snippet();
            return false;
        }
        let mut more = false;
        self.act(cx, |b| more = s.step(b, forward));
        if more {
            self.snippet = Some(s);
        } else {
            self.end_snippet();
        }
        true
    }

    /// Tab: accept a completion, else the next field, else expand a trigger, else indent.
    fn tab_key(&mut self, cx: &mut Context<Self>) {
        if self.accept_completion(cx) || self.snippet_step(true, cx) {
            return;
        }
        let snips = self.snippets();
        if let Some((s, ranges)) = crate::snippets::trigger_at(&self.buffer, &snips) {
            return self.expand_snippet(&s.content, ranges, false, cx);
        }
        let unit = self.buffer.indent_unit_for(self.view_prefs(cx));
        self.act(cx, |b| b.insert(&unit))
    }

    /// Up/Down: move the popup selection while it is open, else the carets.
    fn up_down(&mut self, delta: isize, cx: &mut Context<Self>) {
        match &mut self.completion {
            Some(c) => {
                c.move_by(delta);
                cx.notify();
            }
            None => self.vertical(delta, false, cx),
        }
    }

    fn wrapping(&self, cx: &App) -> bool {
        self.wrap_on
            .unwrap_or_else(|| self.view_prefs(cx).word_wrap)
    }

    // ---- Spell check (logic in spell.rs) ----

    fn spell_enabled(&self, cx: &App) -> bool {
        self.spell_on
            .unwrap_or_else(|| self.view_prefs(cx).spell_check)
    }

    fn spell_mode(&self) -> crate::spell::Mode {
        let ext = self.buffer.path.as_deref().and_then(|p| p.extension());
        crate::spell::mode_for(self.highlighter.syntax_name(), ext.and_then(|e| e.to_str()))
    }

    /// F6: spell check this tab on or off.
    fn toggle_spell(&mut self, cx: &mut Context<Self>) {
        let on = !self.spell_enabled(cx) && crate::spell::available();
        self.spell_on = Some(on);
        self.status = Some(match (on, crate::spell::available()) {
            (_, false) => SPELL_MISSING.into(),
            (true, _) => "Spell check on".into(),
            (false, _) => "Spell check off".into(),
        });
        cx.notify();
    }

    /// Check `words` on the spell thread, then redraw; spell check goes off if that fails.
    fn spell_ask(&mut self, words: Vec<String>, cx: &mut Context<Self>) {
        if words.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_spawn(async move { crate::spell::ask_and_wait(words) })
                .await;
            this.update(cx, |ed, cx| {
                if !ok {
                    ed.spell_on = Some(false);
                    ed.status = Some(SPELL_MISSING.into());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Next/Prev Misspelling: select the next (or previous) misspelled word, wrapping around.
    /// The whole text is checked off the UI thread first.
    fn spell_jump(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.buffer.rope().len_chars() > crate::highlight::MAX_FILE_CHARS {
            return self.set_status("Too big to spell check".into(), cx);
        }
        if !self.spell_enabled(cx) {
            self.toggle_spell(cx);
        }
        let (rope, mode, version) = (
            self.buffer.rope().clone(),
            self.spell_mode(),
            self.buffer.version(),
        );
        cx.spawn(async move |this, cx| {
            let flags = cx
                .background_spawn(async move { crate::spell::doc_misspellings(&rope, mode) })
                .await;
            this.update(cx, |ed, cx| {
                if ed.buffer.version() != version || !ed.spell_enabled(cx) {
                    return;
                }
                match crate::spell::next_bad(&flags, ed.buffer.sel.head, forward) {
                    Some(r) => ed.jump(cx, |b| {
                        b.set_selection(Selection {
                            anchor: r.start,
                            head: r.end,
                        })
                    }),
                    None => {
                        ed.status = Some("No misspellings".into());
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// The misspelled word touching char `at`: its char range and text.
    fn misspelling_at(&self, at: usize, cx: &App) -> Option<(Range<usize>, String)> {
        if !self.spell_enabled(cx) {
            return None;
        }
        let b = &self.buffer;
        let line = b.line_of(at);
        let (ls, text) = (b.line_start(line), b.line_text(line));
        let col = at - ls;
        let c = crate::spell::cache();
        crate::spell::line_words(text.trim_end_matches(['\n', '\r']), self.spell_mode())
            .into_iter()
            .find(|(r, w)| r.start <= col && col <= r.end && c.get(w) == Some(false))
            .map(|(r, w)| (ls + r.start..ls + r.end, w.to_string()))
    }

    /// For Spelling: Suggestions, the misspelled word at the caret.
    pub(crate) fn misspelling_at_caret(&self, cx: &App) -> Option<(Range<usize>, String)> {
        self.misspelling_at(self.buffer.sel.head, cx)
    }

    /// Right-click on a misspelled word: caret there, then its suggestions.
    fn on_right_click(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.hover.dismiss();
        window.focus(&self.focus_handle, cx);
        let at = self.index_for_point(ev.position);
        if self.misspelling_at(at, cx).is_none() {
            return;
        }
        self.act(cx, |b| {
            b.collapse();
            b.move_to(at, false);
        });
        // Two frames on, as for Ctrl+Alt+click: the workspace must see this pane focused.
        window.on_next_frame(|window, _| {
            window.on_next_frame(|window, cx| {
                window.dispatch_action(Box::new(SpellingSuggestions), cx)
            })
        });
    }

    /// Apply edits made since the last look to the highlighter, the folds and the wrap rows,
    /// and unfold any fold a caret moved into.
    fn sync_edits(&mut self) {
        sync_edits(
            &mut self.buffer,
            &mut self.highlighter,
            &mut self.folds,
            self.wrap.as_mut(),
            self.tab,
        );
    }

    /// Visual rows in the document: lines, or wrapped rows.
    fn total_rows(&mut self) -> usize {
        self.sync_edits();
        self.wrap.as_ref().map_or(self.buffer.len_lines(), |w| {
            w.total(&self.buffer, &self.folds)
        })
    }

    /// Change the folds with `f`, which returns the lowest header it folded or unfolded,
    /// keeping the top line of the view in place.
    fn refold(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Self) -> Option<usize>) {
        self.tab = self.buffer.indent_style(self.view_prefs(cx)).1;
        self.sync_edits();
        if self.folds.is_empty() {
            self.folds.set_lines(self.buffer.len_lines());
        }
        let lh = self.layout.as_ref().map_or(20., |l| l.line_height / px(1.));
        let (top, into) = self.top_row(lh);
        let Some(from) = f(self) else { return };
        // A caret now folded away goes to the end of the fold's header line, kept in view.
        let folds = &self.folds;
        let b = &self.buffer;
        if b.selections()
            .iter()
            .any(|s| folds.is_hidden(b.line_of(s.head)))
        {
            self.autoscroll = Some(Reveal::Keyboard);
        }
        self.buffer.move_heads(|b, h| {
            let header = folds.header_of(b.line_of(h))?;
            Some(b.line_end(header))
        });
        // move_heads is no edit: nothing else would tell the layout.
        if let Some(w) = &mut self.wrap {
            w.edited(&self.buffer, from);
        }
        let y = self.y_for_row(top, into, lh);
        self.scroll.set_y(y);
        self.close_completion();
        cx.notify();
    }

    /// Fold the region at or around each caret.
    fn fold(&mut self, _: &Fold, _: &mut Window, cx: &mut Context<Self>) {
        self.refold(cx, |ed| {
            let (b, tab) = (&ed.buffer, ed.tab);
            let mut low = None;
            let mut lines: Vec<usize> = b.selections().iter().map(|s| b.line_of(s.head)).collect();
            lines.sort_unstable();
            lines.dedup();
            for line in lines {
                if let Some(r) = folder(b, tab).enclosing(line) {
                    ed.folds.add(r);
                    low = Some(low.map_or(r.start, |l: usize| l.min(r.start)));
                }
            }
            low
        });
    }

    /// Unfold the folds headed by the carets' lines.
    fn unfold(&mut self, _: &Unfold, _: &mut Window, cx: &mut Context<Self>) {
        self.refold(cx, |ed| {
            let lines: Vec<usize> = ed
                .buffer
                .selections()
                .iter()
                .map(|s| ed.buffer.line_of(s.head))
                .collect();
            lines.into_iter().filter(|&l| ed.folds.remove(l)).min()
        });
    }

    fn unfold_all(&mut self, _: &UnfoldAll, _: &mut Window, cx: &mut Context<Self>) {
        self.refold(cx, |ed| {
            let low = ed.folds.folds().first().map(|f| f.start);
            ed.folds.clear();
            low
        });
    }

    /// Fold everything `level` regions deep (1: the outermost), unfolding the rest.
    fn fold_level(&mut self, level: usize, cx: &mut Context<Self>) {
        self.refold(cx, |ed| {
            let regions = level_regions(&ed.buffer, ed.tab, level);
            let low = [ed.folds.folds().first(), regions.first()]
                .into_iter()
                .flatten()
                .map(|r| r.start)
                .min();
            ed.folds.clear();
            ed.folds.add_all(regions);
            low
        });
    }

    /// Gutter click on `line`'s arrow: fold or unfold it; false if it has no arrow.
    fn toggle_fold(&mut self, line: usize, cx: &mut Context<Self>) -> bool {
        if self.folds.at(line).is_some() {
            self.refold(cx, |ed| ed.folds.remove(line).then_some(line));
            return true;
        }
        let r = region(&self.buffer, self.tab, line);
        if let Some(r) = r {
            self.refold(cx, |ed| {
                ed.folds.add(r);
                Some(line)
            });
        }
        r.is_some()
    }

    /// Move the carets `delta` lines, or visual rows while wrapping, keeping their columns.
    fn vertical(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        self.sync_edits();
        let Some(w) = &mut self.wrap else {
            return self.act(cx, |b| b.vertical(delta, extend));
        };
        // A step onto a folded-away line unfolds it rather than skipping the fold.
        if delta.abs() == 1 && !self.folds.is_empty() {
            let b = &self.buffer;
            let mut low: Option<usize> = None;
            for s in b.selections() {
                let line = b.line_of(s.head);
                let wr = w.wrap(b, line);
                let r = wr.row_of(s.head - b.line_start(line));
                let next = match delta {
                    1 if r + 1 == wr.rows() => line + 1,
                    -1 if r == 0 && line > 0 => line - 1,
                    _ => continue,
                };
                if let Some(h) = self.folds.reveal(next) {
                    low = Some(low.map_or(h, |l| l.min(h)));
                }
            }
            if let Some(h) = low {
                w.edited(b, h);
            }
        }
        let f = &self.folds;
        self.buffer.tracked(|b| {
            b.vertical_with(extend, |b, head, goal| {
                let goal = goal.unwrap_or_else(|| w.x_col(b, head));
                let Some(row) = w.row_of_char(b, f, head).checked_add_signed(delta) else {
                    return (0, goal);
                };
                let (line, r) = w.locate(b, f, row);
                if w.row_of_line(b, f, line) + r != row {
                    return (doc_end_shown(b, f), goal);
                }
                (w.char_at_x(b, line, r, goal), goal)
            })
        });
        self.act(cx, |_| {});
    }

    /// Home/End: while wrapping, to the visual row's start/end first, then the line's.
    fn home_end(&mut self, end: bool, extend: bool, cx: &mut Context<Self>) {
        self.sync_edits();
        let Some(w) = self.wrap.as_mut().filter(|w| w.wraps) else {
            return self.act(cx, |b| if end { b.end(extend) } else { b.home(extend) });
        };
        self.buffer.tracked(|b| {
            b.vertical_with(extend, |b, head, _| {
                let line = b.line_of(head);
                let ls = b.line_start(line);
                let wr = w.wrap(b, line);
                let to = ls
                    + match end {
                        true => wr.end_from(head - ls, b.line_end(line) - ls),
                        false => {
                            let blank = line_chars(b, line).take_while(|c| c.is_whitespace());
                            wr.home_from(head - ls, blank.count())
                        }
                    };
                // The goal Up/Down keep after this, as after a plain Home/End.
                (to, w.x_col(b, to))
            })
        });
        self.act(cx, |_| {});
    }

    /// Visual row at the top of the view and how far into it the view starts, in px.
    fn top_row(&mut self, lh: f32) -> ((usize, usize), f32) {
        self.sync_edits();
        let row = (self.scroll.y / lh).floor().max(0.) as usize;
        let at = match &mut self.wrap {
            Some(w) => w.locate(&self.buffer, &self.folds, row),
            None => (row.min(self.buffer.len_lines().saturating_sub(1)), 0),
        };
        (at, self.scroll.y - row as f32 * lh)
    }

    /// Scroll position that puts row `r` of `line` at the top, `into` px down into it.
    fn y_for_row(&mut self, (line, r): (usize, usize), into: f32, lh: f32) -> f32 {
        self.sync_edits();
        let row = match &mut self.wrap {
            Some(w) => {
                w.row_of_line(&self.buffer, &self.folds, line)
                    + r.min(w.wrap(&self.buffer, line).rows() - 1)
            }
            None => line,
        };
        row as f32 * lh + into
    }

    /// Close the popup and drop any suggestions still on their way.
    fn close_completion(&mut self) {
        self.completion = None;
        self.suggest_gen += 1;
    }

    pub fn path(&self) -> Option<&Path> {
        (self.image.as_ref().map(|i| i.path.as_path())).or(self.buffer.path.as_deref())
    }

    /// Show `msg` in the status bar until the next edit.
    pub fn set_status(&mut self, msg: String, cx: &mut Context<Self>) {
        self.status = Some(msg.into());
        cx.notify();
    }

    /// A keystroke while vintage is on: command-mode keys go to the state machine instead of
    /// the bindings and text input; Ctrl+[ is Esc.
    fn vintage_key(&mut self, ks: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        use crate::vintage::{BACKSPACE, ENTER, Effect, Mode, REDO};
        let m = &ks.modifiers;
        let ctrl_only = m.control && !m.alt && !m.shift && !m.platform;
        if ctrl_only && ks.key == "[" {
            cx.stop_propagation();
            return window.dispatch_action(Box::new(SingleCursor), cx);
        }
        // AltGr arrives as Ctrl+Alt with the character it types.
        let alt_gr = m.control && m.alt && ks.key_char.is_some();
        let k = match (ks.key.as_str(), &ks.key_char) {
            _ if self.vintage.mode == Mode::Insert => return,
            ("r", _) if ctrl_only => REDO,
            _ if (m.control || m.alt || m.platform) && !alt_gr => return,
            // Their bindings would edit: in command mode they do nothing.
            ("tab" | "delete", _) => return cx.stop_propagation(),
            ("enter", _) => ENTER,
            ("backspace", _) => BACKSPACE,
            ("space", _) => ' ',
            (_, Some(c)) if c.chars().count() == 1 => c.chars().next().unwrap(),
            _ => return,
        };
        cx.stop_propagation();
        // Off, vi's register is shared by the tabs but kept off the system clipboard.
        let use_clipboard = crate::settings::get(cx).vintage_use_clipboard;
        if self.vintage.wants_clipboard(k) {
            let text = if use_clipboard {
                cx.read_from_clipboard().and_then(|i| i.text())
            } else {
                cx.try_global::<ViRegister>().map(|r| r.0.clone())
            };
            if let Some(text) = text {
                self.vintage.set_clipboard(&text);
            }
        }
        let mut v = std::mem::take(&mut self.vintage);
        let mut effect = Effect::None;
        self.act(cx, |b| effect = v.key(b, k));
        self.vintage = v;
        let close = || Box::new(crate::workspace::CloseTab);
        match effect {
            Effect::None => {}
            Effect::Yank(text) if use_clipboard => {
                crate::commands2::remember_clip(&text, cx);
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            Effect::Yank(text) => cx.set_global(ViRegister(text)),
            Effect::Save => window.dispatch_action(Box::new(Save), cx),
            Effect::Close => window.dispatch_action(close(), cx),
            Effect::SaveClose => {
                window.dispatch_action(Box::new(Save), cx);
                window.dispatch_action(close(), cx);
            }
            Effect::Status(msg) => self.status = Some(msg.into()),
        }
    }

    /// Esc's vintage step: leave insert or visual mode, or drop a half-typed command.
    fn vintage_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if !crate::settings::get(cx).vintage {
            return false;
        }
        let (mut v, mut used) = (std::mem::take(&mut self.vintage), false);
        self.act(cx, |b| used = v.escape(b));
        self.vintage = v;
        used
    }

    /// Typed or IME text is dropped outside insert mode.
    fn vintage_blocks_text(&self, cx: &App) -> bool {
        crate::settings::get(cx).vintage && self.vintage.mode != crate::vintage::Mode::Insert
    }

    /// Re-read the file from disk (see `Buffer::reload`) and re-highlight from scratch.
    pub fn reload(&mut self, cx: &mut Context<Self>) -> std::io::Result<()> {
        self.buffer.reload()?;
        self.folds.clear();
        self.reset_highlighter();
        // The fresh buffer's version restarts, so version checks can't see the change.
        self.index_words(false, cx);
        self.load_diff_base(cx);
        self.marked = None;
        self.status = Some(format!("Reloaded {}", self.file_name()).into());
        cx.notify();
        Ok(())
    }

    fn reset_highlighter(&mut self) {
        self.highlighter = self.highlighter.rebuild(&self.buffer);
    }

    /// Highlight as the syntax called `name` until the path changes; false if there is none.
    pub fn set_syntax(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        let lazy = self.highlighter.is_lazy(); // a restored tab not shown yet
        let Some(h) = Highlighter::forced_as(&self.buffer, name, lazy) else {
            return false;
        };
        self.highlighter = h;
        cx.notify();
        true
    }

    /// Whether the word completion popup is showing.
    pub fn completion_open(&self) -> bool {
        self.completion.is_some()
    }

    /// Set Syntax's choice, if one is in force.
    pub fn forced_syntax(&self) -> Option<&'static str> {
        self.highlighter.forced_syntax()
    }

    /// Settings for this view: its syntax file's over the global ones. Read only the per-view
    /// keys (`settings::SYNTAX_KEYS`) from it.
    fn view_prefs<'a>(&self, cx: &'a App) -> &'a crate::settings::Settings {
        crate::settings::for_syntax(cx, self.highlighter.syntax_name())
    }

    pub fn syntax_name(&self) -> &'static str {
        self.highlighter.syntax_name()
    }

    pub fn is_dirty(&self) -> bool {
        self.buffer.dirty
    }

    pub(crate) fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    /// Run a buffer edit/move, then scroll to the cursor and redraw.
    pub(crate) fn act(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Buffer)) {
        if let Some(image) = &mut self.image {
            // Edits don't reach an image; a rename (which sets the path) does.
            let mut scratch = Buffer::default();
            scratch.path = Some(image.path.clone());
            f(&mut scratch);
            image.path = scratch.path.unwrap_or_else(|| image.path.clone());
            return cx.notify();
        }
        self.buffer.indent_unit = self.buffer.indent_unit_for(self.view_prefs(cx));
        self.buffer.tracked(f);
        self.sync_snippet();
        self.marked = None;
        // Any edit or caret move closes the popup; typing a word char reopens it.
        self.close_completion();
        self.autoscroll = Some(Reveal::Keyboard);
        self.status = None;
        cx.notify();
    }

    /// Like `act`, but an off-screen caret is scrolled to mid-view.
    pub(crate) fn jump(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Buffer)) {
        self.act(cx, f);
        self.autoscroll = Some(Reveal::Center);
    }

    pub(crate) fn view_state(&self) -> ViewState {
        ViewState {
            sels: self.buffer.save_selections(),
            scroll_y: self.scroll.y,
            scroll_x: self.hscroll.y,
        }
    }

    pub(crate) fn restore_view(&mut self, view: &ViewState, cx: &mut Context<Self>) {
        self.buffer.restore_selections(&view.sels);
        self.scroll.set_y(view.scroll_y);
        self.hscroll.set_y(view.scroll_x);
        self.autoscroll = None;
        self.marked = None;
        cx.notify();
    }

    /// Header lines of the folds, for the session.
    pub(crate) fn fold_headers(&self) -> Vec<usize> {
        self.folds.folds().iter().map(|f| f.start).collect()
    }

    /// Toggle Word Wrap's choice, None if it follows the setting.
    pub(crate) fn wrap_choice(&self) -> Option<bool> {
        self.wrap_on
    }

    /// The top line and the rows of it scrolled past, for the session; a restored tab not
    /// drawn yet gives back what it was restored with.
    pub(crate) fn top_line(&self) -> Option<(usize, f32)> {
        self.pending_top.or(self.top)
    }

    /// Put back a session's folds (by header, dropping any whose region is gone), wrap
    /// choice and top line (scrolled to on the first frame).
    pub(crate) fn restore_layout(
        &mut self,
        headers: &[usize],
        wrap: Option<bool>,
        top: Option<(usize, f32)>,
        cx: &mut Context<Self>,
    ) {
        self.wrap_on = wrap;
        self.pending_top = top;
        let (b, tab) = (&self.buffer, self.view_prefs(cx).tab_size);
        self.tab = tab;
        self.folds.set_lines(b.len_lines());
        let regions = headers
            .iter()
            .filter_map(|&h| (h < b.len_lines()).then(|| region(b, tab, h)).flatten());
        self.folds.add_all(regions);
        cx.notify();
    }

    /// The minimap beside the text, sized from the last frame's layout (none before the first).
    /// The scroll position as if nothing wrapped and folded lines were gone (what the minimap
    /// shows), from a visual one.
    fn line_space_y(&mut self, lh: f32) -> f32 {
        let ((line, _), into) = self.top_row(lh);
        self.folds.visible_index(line) as f32 * lh + into.min(lh)
    }

    /// The minimap draws lines unwrapped: its scroll positions are in line heights.
    fn minimap(&mut self, cx: &mut Context<Self>) -> Option<MinimapView> {
        if !crate::settings::get(cx).minimap {
            self.mini_shown.set(false);
            return None;
        }
        // Folds follow any edit since the last frame before their lines are counted.
        self.sync_edits();
        // Judge the whole pane (text + minimap if it was drawn), so hiding it can't flip it back.
        let l = self.layout.as_ref()?;
        let pane = l.width
            + if self.mini_shown.get() {
                crate::minimap_view::WIDTH
            } else {
                0.
            };
        self.mini_shown.set(pane >= MINI_MIN_PANE_W);
        if !self.mini_shown.get() {
            return None;
        }
        let lh = l.line_height / px(1.);
        // Folded lines get no minimap row, as in the text.
        let lines = self.buffer.len_lines();
        let total = lines - self.folds.hidden_in(0..lines);
        let m = Minimap {
            total_lines: total,
            lh,
            view_h: l.height,
            mini_h: l.height,
            past_end: crate::settings::get(cx).scroll_past_end,
        };
        let y = self.line_space_y(lh);
        let lines = m.visible_lines(y);
        let fg = themed(|s| s.foreground, TEXT_FG);
        let mut line = self.folds.nth_visible(lines.start);
        let len = self.buffer.len_lines();
        let rows = lines
            .clone()
            .map_while(|_| {
                let i = line;
                if i >= len {
                    return None;
                }
                line = self.folds.next_visible(line + 1);
                let spans: Option<Vec<(usize, Hsla)>> = self.highlighter.cached(i).map(|sp| {
                    sp.iter()
                        .map(|(n, st)| (*n, to_hsla(st.foreground)))
                        .collect()
                });
                Some(colored_blocks(
                    &self.buffer.line_prefix(i, MINI_COLS),
                    spans.as_deref(),
                    fg,
                    MINI_COLS,
                ))
            })
            .collect();
        let jump = move |ed: &mut Self, to: f32, cx: &mut Context<Self>| {
            let k = (to / lh).floor().max(0.);
            let line = (ed.folds.nth_visible(k as usize)).min(ed.buffer.len_lines() - 1);
            let to = ed.y_for_row((line, 0), to - k * lh, lh);
            let view_h = ed.layout.as_ref().map_or(0., |l| l.height);
            let past_end = crate::settings::get(cx).scroll_past_end;
            let max = scroll_max(ed.total_rows(), lh, view_h, past_end);
            ed.scroll.pixels(ed.scroll.y - to, max);
            cx.notify();
        };
        let (press, drag) = (cx.entity().downgrade(), cx.entity().downgrade());
        Some(MinimapView {
            rows,
            first_line: lines.start,
            offset: m.offset(y),
            thumb: m.thumb(y),
            on_press: Rc::new(move |py, on_thumb, _, cx| {
                press
                    .update(cx, |ed, cx| {
                        let y = ed.line_space_y(lh);
                        ed.mini_start = if on_thumb {
                            y
                        } else {
                            m.scroll_for_click(py, y)
                        };
                        jump(ed, ed.mini_start, cx);
                    })
                    .ok();
            }),
            on_drag: Rc::new(move |dy, _, cx| {
                drag.update(cx, |ed, cx| {
                    jump(ed, m.scroll_for_drag(ed.mini_start, dy), cx)
                })
                .ok();
            }),
            drag: self.mini_drag.clone(),
        })
    }

    fn page_lines(&self) -> isize {
        self.layout
            .as_ref()
            .map_or(20, |l| l.viewport_lines.saturating_sub(1).max(1)) as isize
    }

    /// Visual row under `pos` (not clamped), and its index in the last frame's rows.
    fn row_at(&self, pos: Point<Pixels>) -> (usize, Option<usize>) {
        let Some(l) = &self.layout else {
            return (0, None);
        };
        let i = ((pos.y - l.text_origin.y) / l.line_height).floor();
        let row = (l.first_row as f32 + i).max(0.) as usize;
        (
            row,
            (i >= 0. && (i as usize) < l.rows.len()).then_some(i as usize),
        )
    }

    fn index_for_point(&mut self, pos: Point<Pixels>) -> usize {
        self.sync_edits();
        let Some(l) = &self.layout else { return 0 };
        if pos.y < l.text_origin.y && l.first_row == 0 {
            return 0;
        }
        let (row, drawn) = self.row_at(pos);
        let b = &self.buffer;
        // The last frame's rows may name lines an edit since then removed.
        if let Some(d) = drawn.map(|i| &l.rows[i]).filter(|d| d.line < b.len_lines()) {
            let byte = d.shaped.closest_index_for_x(pos.x - d.x0);
            let at = b.line_start(d.line) + d.dl.char_for_byte(byte);
            // Past the end of a wrapped row: stay on it rather than start the next.
            return match self.wrap.as_mut().map(|w| w.wrap(b, d.line)) {
                Some(w) if d.row < w.breaks.len() => {
                    at.min(b.line_start(d.line) + w.breaks[d.row].0 - 1)
                }
                _ => at,
            };
        }
        match &mut self.wrap {
            Some(w) => {
                let (line, r) = w.locate(b, &self.folds, row);
                if w.row_of_line(b, &self.folds, line) + r < row {
                    return b.len_chars(); // below the last row
                }
                b.line_start(line) + w.wrap(b, line).row_start(r).0
            }
            None if row >= b.len_lines() => b.len_chars(),
            None => b.line_start(row),
        }
    }

    /// The identifier drawn under `pos` and its bounds on screen; none off the text.
    pub(crate) fn hover_word(&mut self, pos: Point<Pixels>) -> Option<(String, Bounds<Pixels>)> {
        self.sync_edits();
        let l = self.layout.as_ref()?;
        let i = self.row_at(pos).1.filter(|_| pos.x >= l.text_origin.x)?;
        let d = &l.rows[i];
        // Left of the row's text (a wrapped row's indent) is no word either.
        if d.line >= self.buffer.len_lines() || pos.x < d.x0 {
            return None;
        }
        // None past the row's end, unlike a click's closest index.
        let byte = d.shaped.index_for_x(pos.x - d.x0)?;
        let line = self.buffer.rope().line(d.line);
        let (r, word) = crate::hover::word_near(line, d.dl.char_for_byte(byte))?;
        let x = |c| d.x0 + d.shaped.x_for_index(d.dl.byte_for_char(c));
        let top = l.text_origin.y + l.line_height * i as f32;
        let bounds =
            Bounds::from_corners(point(x(r.start), top), point(x(r.end), top + l.line_height));
        Some((word, bounds))
    }

    /// Display (line, column) under `pos`, counting columns past a line's end (monospace).
    fn line_col_for_point(&mut self, pos: Point<Pixels>) -> (usize, usize) {
        self.sync_edits();
        let Some(l) = &self.layout else { return (0, 0) };
        let x = ((pos.x - l.text_origin.x) / px(1.) + self.hscroll.y) / l.char_w;
        let x = x.round().max(0.) as usize;
        let (row, _) = self.row_at(pos);
        match &mut self.wrap {
            Some(w) => {
                let (line, r) = w.locate(&self.buffer, &self.folds, row);
                let wr = w.wrap(&self.buffer, line);
                (line, wr.row_start(r).1 + x.saturating_sub(wr.row_x(r)))
            }
            None => (row.min(self.buffer.len_lines() - 1), x),
        }
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.hover.dismiss();
        self.close_completion();
        if ev.modifiers.alt && ev.modifiers.control && ev.button == MouseButton::Left {
            // Ctrl+Alt+click: caret there, then Goto Definition on the word.
            let at = self.index_for_point(ev.position);
            self.buffer.tracked(|b| {
                b.collapse();
                b.move_to(at, false);
            });
            self.marked = None;
            cx.notify();
            // Two frames on: the first draw tells the workspace this pane now has focus.
            window.on_next_frame(|window, _| {
                window.on_next_frame(|window, cx| {
                    window.dispatch_action(Box::new(crate::workspace::GotoDefinition), cx)
                })
            });
            return;
        }
        if (ev.modifiers.alt && !ev.modifiers.control) || ev.button == MouseButton::Middle {
            let at = self.line_col_for_point(ev.position);
            let tab = self.tab;
            self.buffer.tracked(|b| b.column_select(at, at, tab));
            self.column_from = Some(at);
            self.marked = None;
            cx.notify();
            return;
        }
        if ev.button == MouseButton::Left && self.fold_click(ev.position, cx) {
            return;
        }
        let at = self.index_for_point(ev.position);
        let plain = ev.click_count < 2 && !ev.modifiers.control;
        self.buffer.tracked(|b| match ev.click_count {
            2 => b.select_word_at(at),
            n if n >= 3 => {
                let line = b.line_of(at);
                let end = (b.line_end(line) + 1).min(b.len_chars());
                b.set_selection(Selection {
                    anchor: b.line_start(line),
                    head: end,
                });
            }
            _ if ev.modifiers.control => b.add_cursor(at),
            _ => {
                b.collapse();
                b.move_to(at, ev.modifiers.shift);
            }
        });
        self.selecting |= plain;
        self.marked = None;
        cx.notify();
    }

    /// A click on a fold arrow toggles it, on a fold marker unfolds it; false if neither.
    fn fold_click(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        self.sync_edits();
        let Some(l) = &self.layout else { return false };
        let (_, drawn) = self.row_at(pos);
        let Some(d) = drawn.map(|i| &l.rows[i]) else {
            return false;
        };
        let line = d.line;
        if line >= self.buffer.len_lines() {
            return false;
        }
        if (l.fold_x..l.text_origin.x).contains(&pos.x) && d.row == 0 {
            return self.toggle_fold(line, cx);
        }
        if d.marker.is_some_and(|x| pos.x >= x) {
            let end = self.buffer.line_end(line);
            self.refold(cx, |ed| ed.folds.remove(line).then_some(line));
            self.act(cx, |b| b.set_selection(Selection::caret(end)));
            return true;
        }
        false
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        crate::hover::mouse_moved(self, ev.position, ev.pressed_button.is_some(), cx);
        let hover = self
            .layout
            .as_ref()
            .is_some_and(|l| ev.position.x < l.text_origin.x);
        if hover != self.gutter_hover {
            self.gutter_hover = hover;
            cx.notify();
        }
        if let Some(from) = self.column_from {
            // The button came up where no mouse-up reached us.
            if ev.pressed_button.is_none() {
                self.column_from = None;
                return;
            }
            let to = self.line_col_for_point(ev.position);
            let tab = self.tab;
            self.buffer.column_select(from, to, tab);
            self.autoscroll = Some(Reveal::Drag);
            cx.notify();
        } else if self.selecting {
            let at = self.index_for_point(ev.position);
            self.buffer.move_to(at, true);
            self.autoscroll = Some(Reveal::Drag);
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.selecting = false;
        self.column_from = None;
    }

    fn on_scroll(&mut self, ev: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.hover.dismiss() {
            cx.notify();
        }
        let lh = window.line_height();
        let d = ev.delta.pixel_delta(lh);
        // Windows already turns shift+wheel into x; other platforms may not.
        let (dx, dy) = if ev.modifiers.shift && d.x == px(0.) {
            (d.y, px(0.))
        } else {
            (d.x, d.y)
        };
        // The end of the file in the line height the text is drawn with, not the window default.
        let drawn_lh = self.layout.as_ref().map_or(lh, |l| l.line_height);
        let view_h = self.layout.as_ref().map_or(0., |l| l.height);
        let past_end = crate::settings::get(cx).scroll_past_end;
        let max = scroll_max(self.total_rows(), drawn_lh / px(1.), view_h, past_end);
        // max_x is 0 while wrapping: nothing to scroll sideways.
        let max_x = self.layout.as_ref().map_or(0., |l| l.max_x);
        // Fractional line deltas come from hi-res wheels and touchpads: already smooth.
        let smooth = match ev.delta {
            ScrollDelta::Lines(l) => l.y.fract() != 0. || l.x.fract() != 0.,
            ScrollDelta::Pixels(_) => true,
        };
        let now = self.epoch.elapsed().as_secs_f64();
        for (s, d, max) in [(&mut self.scroll, dy, max), (&mut self.hscroll, dx, max_x)] {
            if smooth {
                s.pixels(d / px(1.), max);
            } else {
                s.wheel(d / px(1.), max, now);
            }
        }
        self.autoscroll = None;
        self.close_completion();
        cx.notify();
    }

    /// `copy_with_empty_selection` off and nothing selected: copy and cut do nothing.
    fn copy_skipped(&self, cx: &App) -> bool {
        !crate::settings::get(cx).copy_with_empty_selection
            && self.buffer.selections().iter().all(|s| s.is_empty())
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if self.copy_skipped(cx) {
            return;
        }
        let text = self.buffer.copy_text();
        crate::commands2::remember_clip(&text, cx);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        if self.copy_skipped(cx) {
            return;
        }
        let mut text = String::new();
        self.act(cx, |b| text = b.cut());
        crate::commands2::remember_clip(&text, cx);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
            let text = text.replace("\r\n", "\n");
            self.act(cx, |b| b.paste(&text));
        }
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.buffer.path.is_none() {
            return self.save_as(&SaveAs, window, cx);
        }
        self.tidy_for_save(cx);
        let result = self.buffer.save();
        self.report_save(result, cx);
    }

    /// `save_on_focus_lost`: save a changed file that is still on disk; never asks for a path.
    pub(crate) fn save_on_blur(&mut self, cx: &mut Context<Self>) {
        let path = self.buffer.path.as_deref();
        let on_disk = path.is_some_and(Path::exists);
        let unchanged = path.is_some_and(|p| unchanged_on_disk(p, self.buffer.disk_mtime));
        let enabled = crate::settings::get(cx).save_on_focus_lost;
        // Not while a dialog took the focus (a discard question, a file dialog), nor mid IME
        // composition.
        let enabled = enabled && !crate::workspace::asking() && self.marked.is_none();
        if saves_on_blur(
            enabled,
            path.is_some(),
            self.buffer.dirty,
            on_disk,
            unchanged,
        ) {
            self.tidy_for_save(cx);
            let result = self.buffer.save();
            self.report_save(result, cx);
        }
    }

    fn save_as(&mut self, _: &SaveAs, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self
            .buffer
            .path
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .or_else(dirs_home)
            .unwrap_or_else(|| PathBuf::from("."));
        let name = self
            .buffer
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        let rx = crate::workspace::dialog(cx, |cx| cx.prompt_for_new_path(&dir, name.as_deref()));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            // Two tabs on one file would silently overwrite each other's saves.
            let taken = this
                .update(cx, |this, _| this.path_taken.clone())
                .ok()
                .flatten();
            if let Some(taken) = taken
                && cx.update(|_, app| taken(&path, app)).unwrap_or(false)
            {
                let msg = format!("{} is open in another tab", path.display());
                this.update(cx, |this, cx| this.set_status(msg, cx)).ok();
                return;
            }
            this.update(cx, |this, cx| {
                this.tidy_for_save(cx);
                let result = this.buffer.save_as(&path);
                this.reset_highlighter(); // the new extension may mean a new language
                if result.is_ok() {
                    crate::recent::update(cx, |r| r.add_file(&path));
                }
                this.report_save(result, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Apply the trim / final newline save settings as one undoable edit, keeping selections.
    /// Done on the buffer rather than on the written bytes, so the file and the view agree.
    fn tidy_for_save(&mut self, cx: &App) {
        let s = self.view_prefs(cx);
        let edits = crate::settings::save_edits(
            &self.buffer.rope().to_string(),
            s.trim_trailing_white_space_on_save,
            s.ensure_newline_at_eof_on_save,
        );
        if edits.is_empty() {
            return;
        }
        // Also records the carried selections in the undo step, so redo keeps every cursor.
        // An IME composition moves with its text.
        let marked = self.marked.as_mut().map(std::slice::from_mut);
        self.buffer
            .replace_keeping_ranges(edits, marked.unwrap_or_default());
    }

    fn report_save(&mut self, result: std::io::Result<()>, cx: &mut Context<Self>) {
        let saved = result.is_ok();
        self.status = Some(match result {
            Ok(()) => "Saved".into(),
            Err(e) => format!("Save failed: {e}").into(),
        });
        // Saving settings.json or keymap.json applies it, after this save's dispatch is done.
        if self.status.as_deref() == Some("Saved")
            && let Some(path) = self.buffer.path.clone()
            && crate::settings::is_config_file(&path, cx)
        {
            let me = cx.entity().downgrade();
            cx.defer(move |cx| {
                let dir = cx
                    .try_global::<crate::settings::Config>()
                    .and_then(|c| c.dir.clone());
                let msg = match crate::settings::reload(dir, cx) {
                    Some(e) => format!("Saved; settings not fully applied: {e}"),
                    None => "Saved and applied".into(),
                };
                me.update(cx, |ed, cx| ed.set_status(msg, cx)).ok();
            });
        }
        if saved {
            self.load_diff_base(cx);
            crate::plugin_glue::fire(self, crate::plugins::Event::Save, cx);
        }
        cx.notify();
    }

    pub fn file_name(&self) -> String {
        self.path()
            .and_then(|p| p.file_name())
            .map_or("untitled".into(), |n| n.to_string_lossy().into_owned())
    }
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// Wires a movement action that has a plain and a select variant.
macro_rules! movement {
    ($el:expr, $cx:expr, $($act:ident => |$b:ident| $body:expr),* $(,)?) => {
        $el$(.on_action($cx.listener(|this, _: &$act, _, cx| this.act(cx, |$b| $body))))*
    };
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(view) = &self.image {
            return crate::image_view::render(view, &self.focus_handle, self.bare, window, cx);
        }
        self.sync_prefs(cx);
        // The theme setting changed: recolour (before the minimap reads the old spans).
        if !self.highlighter.theme_is_current() {
            self.reset_highlighter();
        }
        // Checked here rather than per edit path: every edit renders.
        if self.buffer.version() != self.words_version {
            self.index_words(true, cx);
        }
        if self.diff_mode != Some(crate::settings::get(cx).mini_diff) {
            self.load_diff_base(cx);
        } else if self.buffer.version() != self.diff_version {
            self.diff_hunks(true, cx);
        }
        let (line, col) = self.buffer.cursor_pos();
        let recording = crate::commands2::is_recording(cx).then(|| "Recording macro".into());
        let diag = crate::lsp::caret_message(self).map(Into::into);
        let status_left = self
            .status
            .clone()
            .or(recording)
            .or(diag)
            .unwrap_or_else(|| {
                let n = self.buffer.selections().len();
                let sel = self.buffer.sel.range().len();
                if n > 1 {
                    format!("{n} selections").into()
                } else if sel > 0 {
                    format!("Ln {}, Col {} ({sel} selected)", line + 1, col + 1).into()
                } else {
                    format!("Ln {}, Col {}", line + 1, col + 1).into()
                }
            });
        let font = crate::settings::get(cx);
        let status_left = match self.vintage.label().filter(|_| font.vintage) {
            Some(mode) => format!("{mode}   {status_left}").into(),
            None => status_left,
        };
        let (spaces, tab_size) = self.buffer.indent_style(self.view_prefs(cx));
        let server = crate::lsp::status(cx.entity_id(), cx);
        let branch = (self.buffer.path.as_deref()).and_then(|p| crate::git::label(p, cx));
        let indent = format!("{}: {tab_size}", if spaces { "Spaces" } else { "Tab Size" });
        let status_right = status_right(&[
            branch.as_deref(),
            server.as_deref(),
            font.show_line_endings
                .then(|| self.buffer.line_ending_name()),
            font.show_encoding.then(|| self.buffer.encoding.name()),
            Some(&indent),
            Some(self.highlighter.syntax_name()),
        ]);

        let (family, size) = (font.font_family.clone(), font.font_size);
        let lh = font.line_height + font.line_padding_top + font.line_padding_bottom;
        let el = div()
            .key_context("Editor")
            .relative()
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(themed(|s| s.background, BG))
            .text_color(themed(|s| s.foreground, TEXT_FG))
            .font_family(family)
            .text_size(px(size))
            .line_height(px(lh))
            .on_action(cx.listener(|this, _: &Backspace, _, cx| this.act(cx, Buffer::backspace)))
            .on_action(cx.listener(|this, _: &Delete, _, cx| this.act(cx, Buffer::delete_forward)))
            .on_action(cx.listener(|this, _: &Newline, _, cx| {
                if !this.accept_completion(cx) {
                    this.act(cx, Buffer::newline)
                }
            }))
            .on_action(cx.listener(|this, _: &Tab, _, cx| this.tab_key(cx)))
            .on_action(cx.listener(|this, _: &Outdent, _, cx| {
                if !this.snippet_step(false, cx) {
                    this.act(cx, Buffer::outdent)
                }
            }))
            .on_action(cx.listener(|this, _: &ShiftTab, _, cx| {
                if this.snippet_step(false, cx) {
                } else if this.view_prefs(cx).shift_tab_unindent
                    || this.buffer.shift_tab_unindents()
                {
                    this.act(cx, Buffer::outdent)
                } else {
                    let unit = this.buffer.indent_unit_for(this.view_prefs(cx));
                    this.act(cx, |b| b.insert(&unit))
                }
            }))
            .on_action(
                cx.listener(|this, a: &crate::snippets::InsertSnippet, _, cx| {
                    let ranges = this.buffer.selections().iter().map(|s| s.range()).collect();
                    this.expand_snippet(&a.0, ranges, true, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &ShowCompletions, _, cx| this.request_completions(true, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleComment, _, cx| {
                let ext = this
                    .path()
                    .and_then(|p| p.extension())
                    .map(|e| e.to_string_lossy().to_lowercase());
                match ext.as_deref().and_then(crate::comment::line_token) {
                    Some(token) => this.act(cx, |b| b.toggle_comment(token)),
                    None => this.set_status("No comment syntax for this file type".into(), cx),
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleBlockComment, _, cx| {
                let ext = this.ext();
                let mut ok = false;
                this.act(cx, |b| ok = crate::comment::toggle_block_comment(b, &ext));
                if !ok {
                    this.set_status("No comment syntax for this file type".into(), cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &crate::reindent::ReindentLines, _, cx| {
                    crate::reindent::run(this, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::reindent::PasteAndIndent, _, cx| {
                    crate::reindent::paste(this, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &crate::tags::CloseTag, _, cx| {
                this.act(cx, crate::tags::close_tag)
            }))
            .on_action(
                cx.listener(|this, _: &crate::tags::ExpandSelectionToTag, _, cx| {
                    this.act(cx, crate::tags::expand_selection)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::tags::WrapSelectionWithTag, _, cx| {
                    let ranges = this.buffer.selections().iter().map(|s| s.range()).collect();
                    this.expand_snippet(crate::tags::WRAP_SNIPPET, ranges, true, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.act(cx, Buffer::select_all)))
            .on_action(
                cx.listener(|this, _: &crate::lsp::Hover, _, cx| crate::lsp::hover(this, cx)),
            )
            .on_action(cx.listener(|this, _: &crate::lsp::NextDiagnostic, _, cx| {
                crate::lsp::step_diagnostic(this, true, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::lsp::PrevDiagnostic, _, cx| {
                crate::lsp::step_diagnostic(this, false, cx)
            }))
            .on_action(cx.listener(|this, _: &SingleCursor, _, cx| {
                this.lsp.hover = None;
                this.sync_snippet();
                let closed = if this.completion.is_some() {
                    this.close_completion();
                    true
                } else if this.snippet.is_some() {
                    this.end_snippet();
                    true
                } else {
                    false
                };
                if closed {
                    // vi: one Esc closes the popup (or snippet fields) and leaves insert mode.
                    if this.vintage.mode == crate::vintage::Mode::Insert {
                        this.vintage_escape(cx);
                    }
                    cx.notify();
                } else if !this.vintage_escape(cx) {
                    this.act(cx, Buffer::collapse)
                }
            }))
            .on_action(cx.listener(|this, _: &Up, _, cx| this.up_down(-1, cx)))
            .on_action(cx.listener(|this, _: &Down, _, cx| this.up_down(1, cx)))
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.vertical(-1, true, cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.vertical(1, true, cx)))
            .on_action(cx.listener(|this, _: &Home, _, cx| this.home_end(false, false, cx)))
            .on_action(cx.listener(|this, _: &End, _, cx| this.home_end(true, false, cx)))
            .on_action(cx.listener(|this, _: &SelectHome, _, cx| this.home_end(false, true, cx)))
            .on_action(cx.listener(|this, _: &SelectEnd, _, cx| this.home_end(true, true, cx)))
            .on_action(cx.listener(|this, _: &ToggleWordWrap, _, cx| {
                this.wrap_on = Some(!this.wrapping(cx));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &AddNextOccurrence, _, cx| {
                this.act(cx, Buffer::add_next_occurrence)
            }))
            .on_action(cx.listener(|this, _: &AddCursorAbove, _, cx| {
                this.act(cx, |b| b.add_cursor_vertical(-1))
            }))
            .on_action(cx.listener(|this, _: &AddCursorBelow, _, cx| {
                this.act(cx, |b| b.add_cursor_vertical(1))
            }))
            .on_action(cx.listener(|this, _: &Undo, _, cx| this.act(cx, Buffer::undo)))
            .on_action(cx.listener(|this, _: &Redo, _, cx| this.act(cx, Buffer::redo)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| {
                let n = this.page_lines();
                this.vertical(-n, false, cx)
            }))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                let n = this.page_lines();
                this.vertical(n, false, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectPageUp, _, cx| {
                let n = this.page_lines();
                this.vertical(-n, true, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectPageDown, _, cx| {
                let n = this.page_lines();
                this.vertical(n, true, cx)
            }))
            .on_action(cx.listener(Self::fold))
            .on_action(cx.listener(Self::unfold))
            .on_action(cx.listener(Self::unfold_all))
            .on_action(cx.listener(|this, _: &FoldAll, _, cx| this.fold_level(1, cx)))
            .on_action(cx.listener(|this, _: &FoldLevel2, _, cx| this.fold_level(2, cx)))
            .on_action(cx.listener(|this, _: &FoldLevel3, _, cx| this.fold_level(3, cx)))
            .on_action(cx.listener(|this, _: &FoldLevel4, _, cx| this.fold_level(4, cx)))
            .on_action(cx.listener(|this, _: &FoldLevel5, _, cx| this.fold_level(5, cx)))
            .on_action(cx.listener(|this, _: &FoldLevel6, _, cx| this.fold_level(6, cx)))
            .on_action(cx.listener(|this, _: &FoldLevel7, _, cx| this.fold_level(7, cx)))
            .on_action(cx.listener(|this, _: &FoldLevel8, _, cx| this.fold_level(8, cx)))
            .on_action(cx.listener(|this, _: &FoldLevel9, _, cx| this.fold_level(9, cx)))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_as))
            .on_action(cx.listener(|this, _: &ToggleSpellCheck, _, cx| this.toggle_spell(cx)))
            .on_action(cx.listener(|this, _: &NextMisspelling, _, cx| this.spell_jump(true, cx)))
            .on_action(cx.listener(|this, _: &PrevMisspelling, _, cx| this.spell_jump(false, cx)))
            .on_action(
                cx.listener(|this, _: &NextModification, _, cx| this.goto_modification(true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PrevModification, _, cx| this.goto_modification(false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &RevertModification, _, cx| this.revert_modification(cx)),
            )
            .on_action(cx.listener(|this, a: &crate::spell::SpellReplace, _, cx| {
                let r = a.start..a.end;
                if r.end <= this.buffer.len_chars() && this.buffer.slice(r.clone()) == a.from {
                    let to = a.to.clone();
                    this.act(cx, |b| b.replace_many(vec![(r, to)]));
                }
            }))
            .on_action(cx.listener(|_, a: &crate::spell::SpellAdd, _, cx| {
                crate::spell::add(a.0.clone());
                cx.notify();
            }))
            .on_action(cx.listener(|_, a: &crate::spell::SpellIgnore, _, cx| {
                crate::spell::ignore(a.0.clone());
                cx.notify();
            }));
        let el = movement!(el, cx,
            Left => |b| b.left(false), Right => |b| b.right(false),
            SelectLeft => |b| b.left(true), SelectRight => |b| b.right(true),
            WordLeft => |b| b.word_left(false), WordRight => |b| b.word_right(false),
            SelectWordLeft => |b| b.word_left(true), SelectWordRight => |b| b.word_right(true),
            DocStart => |b| b.doc_start(false), DocEnd => |b| b.doc_end(false),
            SelectDocStart => |b| b.doc_start(true), SelectDocEnd => |b| b.doc_end(true),
            DuplicateLine => |b| b.duplicate_lines(), DeleteLine => |b| b.delete_lines(),
            MoveLineUp => |b| b.move_lines(true), MoveLineDown => |b| b.move_lines(false),
            SelectLine => |b| b.select_lines(), SplitIntoLines => |b| b.split_into_lines(),
            Indent => |b| b.indent(), JoinLines => |b| b.join_lines(),
            DeleteWordLeft => |b| b.delete_word_left(), DeleteWordRight => |b| b.delete_word_right(),
            InsertLineAfter => |b| b.insert_line_after(), InsertLineBefore => |b| b.insert_line_before(),
            DeleteToLineEnd => |b| b.delete_to_line_end(),
            DeleteToLineStart => |b| b.delete_to_line_start(),
            UpperCase => |b| b.upper_case(), LowerCase => |b| b.lower_case(),
            SortLines => |b| b.sort_lines(), SkipOccurrence => |b| b.skip_occurrence(),
            ExpandSelectionToBrackets => |b| b.select_brackets(),
            ExpandSelectionToIndentation => |b| b.expand_to_indent(),
            SelectAllOccurrences => |b| b.select_all_occurrences(),
        );
        let el = el
            .on_action(
                cx.listener(|this, _: &GoToBracket, _, cx| this.jump(cx, Buffer::goto_bracket)),
            )
            .on_action(cx.listener(|this, _: &SoftUndo, _, cx| {
                // Outside `act`'s tracking, or the restore would itself be recorded.
                this.buffer.soft_undo();
                this.act(cx, |_| {})
            }));
        // More Sublime commands; logic in buffer.rs and commands2.rs.
        let el = movement!(el, cx,
            Transpose => |b| b.transpose(), SwapCase => |b| b.swap_case(),
            TitleCase => |b| b.title_case(), ExpandSelectionToWord => |b| b.expand_to_word(),
            ExpandSelectionToQuotes => |b| b.expand_to_quotes(),
            ExpandSelectionToScope => |b| b.expand_to_scope(),
            ToggleBookmark => |b| b.toggle_bookmarks(), ClearBookmarks => |b| b.clear_bookmarks(),
            SelectAllBookmarks => |b| b.select_bookmarks(),
        );
        let el = {
            use crate::commands2::*;
            movement!(el, cx,
                ConvertToSnakeCase => |b| b.convert_case(snake_case),
                ConvertToCamelCase => |b| b.convert_case(camel_case),
                ConvertToPascalCase => |b| b.convert_case(pascal_case),
                ConvertToKebabCase => |b| b.convert_case(kebab_case),
                ConvertToUpperSnakeCase => |b| b.convert_case(upper_snake_case),
                Rot13 => |b| b.rot13(),
                SetMark => |b| b.set_mark(), SelectToMark => |b| b.select_to_mark(),
                DeleteToMark => |b| b.delete_to_mark(), SwapWithMark => |b| b.swap_with_mark(),
                ClearMark => |b| b.clear_mark(),
                SortLinesCaseInsensitive => |b| b.permute_lines(|v| sort_ci(v)),
                PermuteLinesReverse => |b| b.permute_lines(|v| v.reverse()),
                PermuteLinesUnique => |b| b.permute_lines(unique),
                PermuteLinesShuffle => |b| b.permute_lines(|v| shuffle(v, clock_seed())),
                PermuteSelectionsSort => |b| b.permute_selections(|v| sort_ci(v)),
                PermuteSelectionsReverse => |b| b.permute_selections(|v| v.reverse()),
                PermuteSelectionsUnique => |b| b.permute_selections(unique),
                PermuteSelectionsShuffle => |b| b.permute_selections(|v| shuffle(v, clock_seed())),
            )
        };
        let el =
            el.on_action(cx.listener(|this, _: &NextBookmark, _, cx| {
                this.jump(cx, |b| b.goto_bookmark(true))
            }))
            .on_action(cx.listener(|this, _: &PrevBookmark, _, cx| {
                this.jump(cx, |b| b.goto_bookmark(false))
            }))
            .on_action(
                cx.listener(|this, _: &crate::commands2::Arithmetic, _, cx| {
                    let mut ok = true;
                    this.act(cx, |b| ok = b.arithmetic());
                    if !ok {
                        this.status = Some("Arithmetic: not a valid expression".into());
                    }
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::commands2::ShowScopeName, _, cx| {
                    let at = this.buffer.sel.head;
                    let scope = this.highlighter.scope_at(&this.buffer, at);
                    let msg = scope.unwrap_or_else(|| "Scope: still parsing, try again".into());
                    this.status = Some(msg.into());
                    cx.notify();
                }),
            )
            .on_action(cx.listener(|this, _: &WrapParagraphAtRuler, _, cx| {
                let width = crate::commands2::wrap_paragraph_width(this.view_prefs(cx));
                this.act(cx, |b| b.wrap_paragraph(width))
            }))
            .on_action(
                cx.listener(|this, a: &crate::commands2::PasteHistoryItem, _, cx| {
                    this.act(cx, |b| b.paste(&a.0))
                }),
            )
            .on_action(
                cx.listener(|this, a: &crate::commands2::InsertText, _, cx| {
                    this.act(cx, |b| b.type_text(&a.0))
                }),
            )
            .on_action(cx.listener(|this, _: &ToggleMacroRecording, _, cx| {
                this.status =
                    (!crate::commands2::toggle_recording(cx)).then(|| "Macro recorded".into());
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &PlayMacro, window, cx| {
                // Each step goes through normal dispatch, after this handler lets go of the editor.
                let steps = crate::commands2::macro_steps(cx);
                let (mark, focus, me) = (
                    this.buffer.undo_mark(),
                    this.focus_handle.clone(),
                    cx.entity(),
                );
                window.defer(cx, move |window, cx| {
                    for step in &steps {
                        focus.dispatch_action(&**step, window, cx);
                    }
                    me.update(cx, |ed, cx| {
                        ed.buffer.group_undo(mark);
                        cx.notify();
                    });
                });
            }));

        let el = el.children(crate::hover::popup(self, cx));
        el.child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .cursor(CursorStyle::IBeam)
                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
                .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
                .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_click))
                .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
                .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_mouse_up))
                .on_mouse_move(cx.listener(Self::on_mouse_move))
                .on_scroll(cx.listener(Self::on_scroll))
                .id("text-area")
                .on_hover(cx.listener(|this, hovered: &bool, window, cx| {
                    if !hovered {
                        crate::hover::left_text(this, window, cx);
                    }
                    if !hovered && this.gutter_hover {
                        this.gutter_hover = false;
                        cx.notify();
                    }
                }))
                .flex()
                .child(div().flex_1().min_w_0().h_full().child(TextArea {
                    editor: cx.entity(),
                }))
                .children((!self.bare).then(|| self.minimap(cx)).flatten()),
        )
        .child(
            div()
                .flex()
                .when(self.bare, |d| d.hidden())
                .justify_between()
                .px_3()
                .h(px(24.))
                .bg(ui(|u| u.chrome))
                .text_size(px(12.))
                .line_height(px(24.))
                .text_color(ui(|u| u.dim))
                .child(status_left)
                .child(status_right),
        )
        .into_any_element()
    }
}

impl Focusable for Editor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for Editor {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let b = &self.buffer;
        let range = b.utf16_to_char(range_utf16.start)..b.utf16_to_char(range_utf16.end);
        actual.replace(b.char_to_utf16(range.start)..b.char_to_utf16(range.end));
        Some(b.slice(range))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let b = &self.buffer;
        let r = b.sel.range();
        Some(UTF16Selection {
            range: b.char_to_utf16(r.start)..b.char_to_utf16(r.end),
            reversed: b.sel.reversed(),
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let b = &mut self.buffer;
        let (s, e) = (
            b.utf16_to_char(range_utf16.start),
            b.utf16_to_char(range_utf16.end),
        );
        b.set_selection(Selection { anchor: s, head: e });
        cx.notify();
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.buffer.len_utf16())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let b = &self.buffer;
        self.marked()
            .map(|r| b.char_to_utf16(r.start)..b.char_to_utf16(r.end))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vintage_blocks_text(cx) {
            return;
        }
        // Enter and Tab arrive as actions; anything else typed is plain text.
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        crate::commands2::record_text(&text, cx);
        if range_utf16.is_none() && self.marked.is_none() {
            // Plain typing goes to every cursor; IME compositions stay at the primary.
            // Keep an open popup's list up until the new one arrives, so it doesn't flicker.
            let open = self.completion.take();
            self.act(cx, |b| b.type_text(&text));
            if text == "/"
                && crate::settings::get(cx).auto_close_tags
                && crate::tags::is_markup(&self.ext())
            {
                self.act(cx, crate::tags::complete_close);
            }
            // A popup opened with Ctrl+Space keeps its one-char threshold while typing.
            let was_open = open.is_some();
            if is_word_text(&text, &self.buffer.prefs.words)
                && (was_open || self.view_prefs(cx).auto_complete)
            {
                self.completion = open;
                self.request_completions(was_open, cx);
            }
            return;
        }
        let range = self.input_range(range_utf16);
        self.act(cx, |b| b.replace(range, &text));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        new_sel_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vintage_blocks_text(cx) {
            return;
        }
        let range = self.input_range(range_utf16);
        let start = range.start;
        let len = text.chars().count();
        self.buffer.replace(range, text);
        self.marked = (len > 0).then(|| start..start + len);
        if let Some(sel) = new_sel_utf16 {
            // new_sel is relative to the inserted text, in UTF-16 units.
            let base = self.buffer.char_to_utf16(start);
            let ins16 = text.encode_utf16().count();
            let s = self.buffer.utf16_to_char(base + sel.start.min(ins16));
            let e = self.buffer.utf16_to_char(base + sel.end.min(ins16));
            self.buffer.set_selection(Selection { anchor: s, head: e });
        }
        self.autoscroll = Some(Reveal::Keyboard);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.sync_edits();
        let at = self.buffer.utf16_to_char(range_utf16.start);
        let line = self.buffer.line_of(at);
        let col = at - self.buffer.line_start(line);
        let row = match &mut self.wrap {
            Some(w) => w.wrap(&self.buffer, line).row_of(col),
            None => 0,
        };
        let l = self.layout.as_ref()?;
        let i = l.rows.iter().position(|d| d.line == line && d.row == row)?;
        let d = &l.rows[i];
        let x = d.x0 + d.shaped.x_for_index(d.dl.byte_for_char(col));
        let y = l.text_origin.y + l.line_height * i as f32;
        Some(Bounds::new(point(x, y), size(px(2.), l.line_height)))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        b: Bounds<Pixels>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, b, w, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        p: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let at = self.index_for_point(p);
        Some(self.buffer.char_to_utf16(at))
    }
}

impl Editor {
    fn input_range(&self, range_utf16: Option<Range<usize>>) -> Range<usize> {
        let b = &self.buffer;
        range_utf16
            .map(|r| b.utf16_to_char(r.start)..b.utf16_to_char(r.end))
            .or(self.marked())
            .unwrap_or_else(|| b.sel.range())
    }

    /// The IME composition, kept inside the text should an edit have missed it.
    fn marked(&self) -> Option<Range<usize>> {
        let n = self.buffer.len_chars();
        let r = self.marked.as_ref()?;
        Some(r.start.min(n)..r.end.clamp(r.start.min(n), n))
    }
}

/// Custom element that paints the gutter, text, selection and caret.
struct TextArea {
    editor: Entity<Editor>,
}

struct Prepaint {
    /// Where text, selections and carets may draw: right of the gutter.
    text_bounds: Bounds<Pixels>,
    /// Current-line band, under everything and across the gutter.
    bg: Vec<gpui::PaintQuad>,
    gutter: Vec<(Point<Pixels>, ShapedLine)>,
    lines: Vec<(Point<Pixels>, ShapedLine)>,
    quads: Vec<gpui::PaintQuad>,
    carets: Vec<gpui::PaintQuad>,
    /// Completion popup box and its rows, over everything else.
    popup: Vec<gpui::PaintQuad>,
    popup_lines: Vec<(Point<Pixels>, ShapedLine)>,
    /// `line_padding_top` / `_bottom`: how far text sits below the middle of its row.
    text_dy: Pixels,
}

fn run(len: usize, color: Hsla, window: &Window) -> TextRun {
    TextRun {
        len,
        font: window.text_style().font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

/// The completion list (or hover text) as a box under the caret cell at `at` (above it if there
/// is no room below), kept inside `area`.
fn text_popup(
    items: &[String],
    selected: Option<usize>,
    at: Point<Pixels>,
    lh: Pixels,
    area: Bounds<Pixels>,
    window: &Window,
    out: &mut Prepaint,
) {
    let font_size = window.text_style().font_size.to_pixels(window.rem_size());
    let fg = themed(|s| s.foreground, TEXT_FG);
    let pad = px(6.);
    let rows: Vec<ShapedLine> = items
        .iter()
        .map(|w| {
            let text: SharedString = w.clone().into();
            let runs = [run(text.len(), fg, window)];
            window
                .text_system()
                .shape_line(text, font_size, &runs, None)
        })
        .collect();
    let widest = rows
        .iter()
        .map(|r| r.width)
        .fold(px(0.), |a, b| if b > a { b } else { a });
    let (w, h) = (widest + pad * 2., lh * rows.len() as f32);
    let x = if at.x + w > area.right() {
        area.right() - w
    } else {
        at.x
    };
    let x = if x < area.left() { area.left() } else { x };
    let below = at.y + lh;
    let y = if below + h > area.bottom() && at.y - h >= area.top() {
        at.y - h
    } else {
        below
    };
    out.popup.push(gpui::quad(
        Bounds::new(point(x, y), size(w, h)),
        px(3.),
        ui(|u| u.chrome),
        px(1.),
        ui(|u| u.border),
        gpui::BorderStyle::Solid,
    ));
    if let Some(sel) = selected {
        out.popup.push(fill(
            Bounds::new(point(x + px(1.), y + lh * sel as f32), size(w - px(2.), lh)),
            themed(|s| s.selection, SELECTION),
        ));
    }
    for (i, r) in rows.into_iter().enumerate() {
        out.popup_lines.push((point(x + pad, y + lh * i as f32), r));
    }
}

impl Element for TextArea {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let lh = window.line_height();
        let font_size = window.text_style().font_size.to_pixels(window.rem_size());
        let viewport_lines = (bounds.size.height / lh).ceil() as usize;

        let ts = window.text_system().clone();
        let total = self.editor.read(cx).buffer.len_lines();
        let digits = total.to_string().len().max(3);
        let digit_w = ts
            .shape_line(
                "0".repeat(digits).into(),
                font_size,
                &[run(digits, rgb(TEXT_FG).into(), window)],
                None,
            )
            .width;
        let prefs = crate::settings::get(cx);
        let view = crate::settings::for_syntax(cx, self.editor.read(cx).syntax_name());
        let (gutter_on, numbers_on) = (prefs.gutter, prefs.gutter && prefs.line_numbers);
        // Line numbers, then the fold arrow column, then a gap; with no gutter, a margin.
        let gutter_w = match (gutter_on, numbers_on) {
            (false, _) => px(6.),
            (true, false) => px(36.),
            (true, true) => digit_w + px(40.),
        };
        let text_x = bounds.left() + gutter_w;
        // No fold column without a gutter, so clicks there can't fold.
        let fold_x = if gutter_on { text_x - px(24.) } else { text_x };
        // Line padding: text sits `text_dy` below the middle of its taller row.
        let text_dy = px((prefs.line_padding_top - prefs.line_padding_bottom) / 2.);
        let caret_w = px(1. + prefs.caret_extra_width);
        let (match_brackets, match_selection) = (prefs.match_brackets, prefs.match_selection);
        let white_space = view.draw_white_space;
        let past_end = prefs.scroll_past_end;
        let space_w = digit_w / digits as f32;
        let (cw, text_w) = (space_w / px(1.), (bounds.size.width - gutter_w) / px(1.));

        // Keep the caret on screen after keyboard moves, and highlight what is visible.
        let tab_size = (self.editor.read(cx).buffer).indent_style(view).1;
        let want_wrap = self.editor.read(cx).wrapping(cx);
        // One column spare for the caret after a full row.
        let wrap_cols = crate::commands2::wrap_cols(
            ((text_w / cw).floor() as usize).saturating_sub(1).max(1),
            view.wrap_width,
        );
        let focused = self.editor.read(cx).focus_handle.is_focused(window);
        let (rows, shown, spans, mx, first_row, misspelled) = self.editor.update(cx, |ed, cx| {
            ed.tab = tab_size;
            ed.sync_edits();
            // Focus went elsewhere (palette, find bar): the popup goes, or it would come back.
            if !focused {
                ed.close_completion();
            }
            let lh_f = lh / px(1.);
            // Wrap or folding turned on or off, or the width or tab size changed: keep the top
            // line put.
            let want_rows = want_wrap || !ed.folds.is_empty();
            let stale = match &ed.wrap {
                Some(w) => {
                    !want_rows
                        || w.wraps != want_wrap
                        || (want_wrap && w.cols != wrap_cols)
                        || w.tab != tab_size
                }
                None => want_rows,
            };
            if stale {
                let (top, into) = ed.top_row(lh_f);
                ed.wrap =
                    want_rows.then(|| WrapView::new(&ed.buffer, want_wrap, wrap_cols, tab_size));
                let y = ed.y_for_row(top, into, lh_f);
                ed.scroll.set_y(y);
                if want_wrap {
                    ed.hscroll.set_y(0.);
                }
            }
            if let Some((line, into)) = ed.pending_top.take() {
                let line = line.min(ed.buffer.len_lines() - 1);
                let rows = (ed.wrap.as_mut()).map_or(1, |w| w.wrap(&ed.buffer, line).rows());
                let y = ed.y_for_row((line, 0), into.min(rows as f32) * lh_f, lh_f);
                ed.scroll.set_y(y);
            }
            let total_rows = ed.total_rows();
            let max = scroll_max(total_rows, lh_f, bounds.size.height / px(1.), past_end);
            // Reveal before the glide steps: a dragged caret was hit-tested in the last frame's view.
            let reveal = ed.autoscroll.take();
            if let Some(kind) = reveal {
                let head = ed.buffer.sel.head;
                let row = match &mut ed.wrap {
                    Some(w) => w.row_of_char(&ed.buffer, &ed.folds, head),
                    None => ed.buffer.line_of(head),
                };
                ed.scroll
                    .reveal(row as f32 * lh_f, lh_f, bounds.size.height / px(1.), kind);
            }
            let now = ed.epoch.elapsed().as_secs_f64();
            let mut more = ed.scroll.tick(now, max);
            let first_row =
                ((ed.scroll.y / lh_f).floor().max(0.) as usize).min(total_rows.saturating_sub(1));
            // (line, row of it, its breaks while wrapping) for each row in view.
            let (b, folds) = (&ed.buffer, &ed.folds);
            let rows: Vec<(usize, usize, Option<Rc<Wrap>>)> = match &mut ed.wrap {
                Some(w) => {
                    let (mut line, mut r) = w.locate(b, folds, first_row);
                    let mut v = Vec::with_capacity(viewport_lines + 1);
                    while v.len() <= viewport_lines && line < b.len_lines() {
                        let lw = w.wrap(b, line);
                        let n = lw.rows();
                        v.push((line, r, w.wraps.then_some(lw)));
                        r += 1;
                        if r >= n {
                            (line, r) = (folds.next_visible(line + 1), 0);
                        }
                    }
                    v
                }
                None => (first_row..(first_row + viewport_lines + 1).min(b.len_lines()))
                    .map(|l| (l, 0, None))
                    .collect(),
            };
            if let Some(&(line, r, _)) = rows.first() {
                let into = (ed.scroll.y / lh_f - first_row as f32).clamp(0., 1.);
                ed.top = Some((line, r as f32 + into));
            }
            // The lines in view, ascending; folds can leave gaps between them.
            let mut shown: Vec<usize> = rows.iter().map(|r| r.0).collect();
            shown.dedup();

            // Horizontal limit from the lines in view plus the caret line, as Sublime does;
            // none while wrapping.
            let mx = if ed.wrap.as_ref().is_some_and(|w| w.wraps) {
                0.
            } else {
                let head_line = b.line_of(b.sel.head);
                let longest = shown
                    .iter()
                    .copied()
                    .chain([head_line])
                    .map(|l| line_cols(b, l, tab_size))
                    .max();
                if let Some(kind) = reveal {
                    let caret_col = col_of(b, b.sel.head, tab_size);
                    ed.hscroll.reveal_x(caret_col as f32 * cw, cw, text_w, kind);
                }
                max_x(longest.unwrap_or(0), cw, text_w)
            };
            more |= ed.hscroll.tick(now, mx);
            // Parse at most a frame's worth of lines; the rest draw with stale or background
            // spans if known, else plain (an empty span list), until later frames catch up.
            let mut budget = FRAME_BUDGET;
            let spans: Vec<Vec<Span>> = shown
                .iter()
                .map(
                    |&l| match ed.highlighter.line_within(&ed.buffer, l, &mut budget) {
                        Some(s) => s.to_vec(),
                        None => {
                            more = true;
                            ed.highlighter.cached(l).unwrap_or_default()
                        }
                    },
                )
                .collect();
            if more {
                let e = self.editor.clone();
                window.on_next_frame(move |_, cx| e.update(cx, |_, cx| cx.notify()));
            }
            // Misspelled char ranges per shown line, from the cache; new words go to the checker.
            let misspelled = if ed.spell_enabled(cx) {
                let (marks, unknown) =
                    crate::spell::marks(ed.buffer.rope(), &shown, ed.spell_mode());
                ed.spell_ask(unknown, cx);
                marks
            } else {
                vec![]
            };
            (rows, shown, spans, mx, first_row, misspelled)
        });

        let ed = self.editor.read(cx);
        let block = crate::settings::get(cx).vintage && ed.vintage.block_caret();
        let highlight_line = crate::settings::get(cx).highlight_line;
        let b = &ed.buffer;
        let total = b.len_lines();
        let first = rows.first().map_or(0, |r| r.0);
        let last = rows.last().map_or(0, |r| r.0 + 1);
        let offset_y = bounds.top() - (px(ed.scroll.y) - lh * first_row as f32);
        let scroll_x = ed.hscroll.y;

        let (cur_line, _) = b.cursor_pos();
        let sels = b.selections();
        // The bracket at a lone caret and its partner get underlined.
        let pair: Vec<usize> = match sels.as_slice() {
            [s] if s.is_empty() && match_brackets => crate::brackets::matching(b.rope(), s.head)
                .map(|(a, z)| vec![a, z])
                .unwrap_or_default(),
            _ => vec![],
        };
        let single_caret = sels.len() == 1 && sels[0].is_empty();
        // (line, column) of every caret, found once rather than per drawn line.
        let carets: Vec<(usize, usize)> = sels
            .iter()
            .map(|s| {
                let l = b.line_of(s.head);
                (l, s.head - b.line_start(l))
            })
            .collect();
        // Outline other occurrences of the word at the caret or selection, in view only.
        let word = match_selection.then(|| b.highlight_word()).flatten();
        let primary = b.sel.range();
        let occurrence = themed(|s| s.selection_border.or(s.selection), SELECTION);
        // Indent guides; blank lines look a bounded distance for their neighbours' indents,
        // over the lines folds leave visible.
        let folds = &ed.folds;
        let guide_lines: Vec<usize> = (first.saturating_sub(GUIDE_LOOK)..first)
            .chain(shown.iter().copied())
            .chain(last..(last + GUIDE_LOOK).min(total))
            .filter(|&l| !folds.is_hidden(l))
            .collect();
        let indents = guide_indents(
            &guide_lines
                .iter()
                .map(|&l| indent_of(b, tab_size, l))
                .collect::<Vec<_>>(),
        );
        let indent_at = |l: usize| guide_lines.binary_search(&l).map_or(0, |i| indents[i]);
        let gutter_fg = themed(|s| s.gutter_foreground, GUTTER_FG);
        let shape = |text: SharedString, color: Hsla| {
            ts.shape_line(
                text.clone(),
                font_size,
                &[run(text.len(), color, window)],
                None,
            )
        };
        let guide = themed(|s| s.guide, GUTTER_FG).opacity(0.5);
        let (draw_ws, ws_color) = (!white_space.none(), guide);
        // Rulers, full height behind the text; the text mask clips any scrolled into the gutter.
        let rulers: Vec<_> = (crate::settings::for_syntax(cx, self.editor.read(cx).syntax_name())
            .rulers
            .iter())
        .map(|&col| {
            let x = text_x + px(col as f32 * cw - scroll_x);
            fill(
                Bounds::new(point(x, bounds.top()), size(px(1.), bounds.size.height)),
                guide,
            )
        })
        .collect();
        let hunks = ed.hunks.clone();
        // LSP diagnostics as (chars, colour); an empty range still marks one char.
        // Built only with diagnostics: it scans the text, which a 100 MB file can't afford per frame.
        let lsp_lines = (!ed.lsp.diags.is_empty()).then(|| ed.lsp.lines(b));
        let near = shown.first().map_or(0, |&l| l)..=shown.last().map_or(0, |&l| l);
        let diag_marks: Vec<(Range<usize>, u32)> = (lsp_lines.iter())
            .flat_map(|l| ed.lsp.diags.iter().map(move |d| (l, d)))
            .filter(|(l, d)| l.may_touch(d, &near))
            .map(|(lsp_lines, d)| {
                let r = d.range_in(lsp_lines);
                let c = crate::lsp::severity_color(d.severity);
                (r.start..r.end.max(r.start + 1), c)
            })
            .collect();

        let mut out = Prepaint {
            text_bounds: Bounds::from_corners(point(text_x, bounds.top()), bounds.bottom_right()),
            bg: vec![],
            gutter: vec![],
            lines: vec![],
            quads: vec![],
            carets: vec![],
            popup: vec![],
            popup_lines: vec![],
            text_dy,
        };
        out.quads.extend(rulers);
        // Top-left of the primary caret's cell, for the completion popup.
        let mut primary_at = None;
        let mut drawn = Vec::with_capacity(rows.len());

        for (i, (line, r, wrap)) in rows.into_iter().enumerate() {
            let y = offset_y + lh * i as f32;
            let ls = b.line_start(line);
            let le = b.line_end(line);
            // This row's chars [rs, re), whether it ends the line, its text, and the screen x
            // of its first drawn char.
            let (rs, re, last_row, dl, ox) = match &wrap {
                Some(w) => {
                    let (cs, col) = w.row_start(r);
                    let last_row = r + 1 == w.rows();
                    let ce = if last_row { le - ls } else { w.breaks[r].0 };
                    let byte = b.rope().char_to_byte(ls + cs) - b.rope().char_to_byte(ls);
                    let chars = b.rope().chars_at(ls + cs).take(ce - cs);
                    let dl = expand_row(chars, tab_size, (cs, byte, col), !last_row);
                    let ox = text_x + px(w.row_x(r) as f32 * cw);
                    (ls + cs, ls + ce, last_row, dl, ox)
                }
                None => {
                    let window_cols = if le - ls > WINDOW_FROM {
                        col_window(scroll_x, cw, text_w)
                    } else {
                        0..usize::MAX
                    };
                    let dl = expand_line(b, line, tab_size, window_cols);
                    let ox = text_x + px(dl.start_col as f32 * cw - scroll_x);
                    (ls, le, true, dl, ox)
                }
            };
            // A caret at a row's end draws at the start of the next row, unless the line ends.
            let on_row = |c: usize| (rs..re).contains(&c) || (last_row && c == re);
            // Stale spans for an edited line would color the wrong slice of a cut line.
            let line_bytes = b.rope().char_to_byte(le) - b.rope().char_to_byte(ls);
            let row_spans = match &spans[shown.binary_search(&line).unwrap_or(0)] {
                s if s.iter().map(|s| s.0).sum::<usize>() == line_bytes => dl.spans(s),
                _ => vec![],
            };
            let text: SharedString = dl.text.clone().into();
            let shaped = ts.shape_line(
                text.clone(),
                font_size,
                &runs_for(&row_spans, text.len(), window),
                None,
            );

            if line == cur_line && single_caret && highlight_line {
                out.bg.push(fill(
                    Bounds::new(point(bounds.left(), y), size(bounds.size.width, lh)),
                    themed(|s| s.line_highlight, CURRENT_LINE),
                ));
            }

            if r == 0 && gutter_on {
                let num: SharedString = (line + 1).to_string().into();
                let color = if line == cur_line {
                    themed(|s| s.foreground, GUTTER_ACTIVE)
                } else {
                    themed(|s| s.gutter_foreground, GUTTER_FG)
                };
                let num_shaped = ts.shape_line(
                    num.clone(),
                    font_size,
                    &[run(num.len(), color, window)],
                    None,
                );
                if numbers_on {
                    out.gutter
                        .push((point(fold_x - px(2.) - num_shaped.width, y), num_shaped));
                }
                if b.is_bookmarked(line) {
                    out.bg
                        .push(crate::commands2::bookmark_dot(bounds.left(), y, lh));
                } else if b.marked_line(line) {
                    out.bg
                        .push(crate::commands2::mark_ring(bounds.left(), y, lh));
                } else if let Some(s) = (ed.lsp.diags.iter())
                    .filter(|d| d.start.0 as usize == line)
                    .map(|d| d.severity)
                    .min()
                {
                    let (d, c) = (lh * 0.4, rgb(crate::lsp::severity_color(s)));
                    let at = point(bounds.left() + px(4.), y + (lh - d) / 2.);
                    let sq = Bounds::new(at, size(d, d));
                    out.bg.push(gpui::quad(
                        sq,
                        d / 2.,
                        c,
                        px(0.),
                        c,
                        gpui::BorderStyle::Solid,
                    ));
                }
                // Fold arrows: always on folded lines, on every foldable line while hovered.
                let arrow = if folds.at(line).is_some() {
                    Some("\u{25b8}")
                } else if ed.gutter_hover && folder(b, tab_size).foldable(line) {
                    Some("\u{25be}")
                } else {
                    None
                };
                if let Some(a) = arrow {
                    out.gutter
                        .push((point(fold_x + px(4.), y), shape(a.into(), gutter_fg)));
                }
            }

            // Change marks at the gutter's right edge: a bar on every row of a changed line (on a
            // fold header if any folded line changed), a wedge where lines were deleted above.
            let span = folds.at(line).map_or(line + 1, |f| f.end + 1);
            match crate::diff::mark_for(&hunks, line..span).filter(|_| gutter_on) {
                Some(Mark::Deleted) if r == 0 => out.bg.extend((0..4).map(|i| {
                    let h = px(8. - 2. * i as f32);
                    let at = point(text_x - px(5. - i as f32), y - h / 2.);
                    fill(Bounds::new(at, size(px(1.), h)), rgb(DIFF_DELETED))
                })),
                Some(m @ (Mark::Added | Mark::Modified)) => {
                    let c = if m == Mark::Added {
                        DIFF_ADDED
                    } else {
                        DIFF_MODIFIED
                    };
                    let at = point(text_x - px(4.), y);
                    out.bg.push(fill(Bounds::new(at, size(px(3.), lh)), rgb(c)));
                }
                _ => {}
            }

            // Continuation rows keep the guides left of where their text starts.
            let guides = match &wrap {
                Some(w) if r > 0 => indent_at(line).min(w.indent),
                _ => indent_at(line),
            };
            for col in (0..guides).step_by(tab_size.max(1)) {
                let x = text_x + px(col as f32 * cw - scroll_x);
                out.quads
                    .push(fill(Bounds::new(point(x, y), size(px(1.), lh)), guide));
            }

            // shortcut: searches the drawn text, so a word cut by a long line's window edge can
            // match as whole; harmless, the window is wider than the view.
            for h in word
                .as_deref()
                .map(|w| word_hits(&dl.text, w, &b.prefs.words))
                .unwrap_or_default()
            {
                let (s, e) = (ls + dl.char_for_byte(h.start), ls + dl.char_for_byte(h.end));
                if s <= primary.start && primary.end <= e {
                    continue;
                }
                let (x0, x1) = (shaped.x_for_index(h.start), shaped.x_for_index(h.end));
                out.quads.push(gpui::outline(
                    Bounds::from_corners(point(ox + x0, y), point(ox + x1, y + lh)),
                    occurrence,
                    gpui::BorderStyle::Solid,
                ));
            }

            // Selections on this row.
            for sel in sels.iter().map(|s| s.range()) {
                if sel.is_empty() || sel.start > re || sel.end < rs || !on_row(sel.start.max(rs)) {
                    continue;
                }
                let s = sel.start.max(rs) - ls;
                let e = sel.end.min(re) - ls;
                let x0 = shaped.x_for_index(dl.byte_for_char(s));
                let mut x1 = shaped.x_for_index(dl.byte_for_char(e));
                if sel.end > le && last_row {
                    x1 += space_w; // show the selected newline
                }
                if x1 > x0 {
                    out.quads.push(fill(
                        Bounds::from_corners(point(ox + x0, y), point(ox + x1, y + lh)),
                        themed(|s| s.selection, SELECTION),
                    ));
                }
            }

            if draw_ws {
                let mid = y + lh / 2. + text_dy;
                for (c, tab) in row_white_space(b, line, rs..re, &dl, &sels, white_space) {
                    let x0 = ox + shaped.x_for_index(dl.byte_for_char(c));
                    let x1 = ox + shaped.x_for_index(dl.byte_for_char(c + 1));
                    if tab {
                        // An arrow: a shaft and a head.
                        let shaft = Bounds::from_corners(
                            point(x0 + px(2.), mid),
                            point(x1 - px(2.), mid + px(1.)),
                        );
                        out.quads.push(fill(shaft, ws_color));
                        let head =
                            Bounds::new(point(x1 - px(4.), mid - px(2.)), size(px(2.), px(5.)));
                        out.quads.push(fill(head, ws_color));
                    } else {
                        let dot = Bounds::new(
                            point((x0 + x1) / 2. - px(1.), mid - px(1.)),
                            size(px(2.), px(2.)),
                        );
                        out.quads.push(fill(dot, ws_color));
                    }
                }
            }

            for &p in pair.iter().filter(|p| (rs..re).contains(*p)) {
                let x0 = shaped.x_for_index(dl.byte_for_char(p - ls));
                let x1 = shaped.x_for_index(dl.byte_for_char(p - ls + 1));
                out.quads.push(fill(
                    Bounds::from_corners(point(ox + x0, y + lh - px(2.)), point(ox + x1, y + lh)),
                    themed(|s| s.caret, CARET),
                ));
            }

            // Red dots under misspelled words.
            let k = shown.binary_search(&line).unwrap_or(0);
            for m in misspelled.get(k).into_iter().flatten() {
                let (s, e) = ((ls + m.start).max(rs), (ls + m.end).min(re));
                if s < e {
                    let x0 = ox + shaped.x_for_index(dl.byte_for_char(s - ls));
                    let x1 = ox + shaped.x_for_index(dl.byte_for_char(e - ls));
                    let mut x = x0;
                    while x < x1 {
                        let dot = Bounds::new(point(x, y + lh - px(2.)), size(px(2.), px(2.)));
                        out.quads.push(fill(dot, rgb(SPELL_FG)));
                        x += px(4.);
                    }
                }
            }

            // Squiggles under LSP diagnostics: 2px steps alternating up and down.
            for (m, c) in &diag_marks {
                let (s, e) = (m.start.max(rs), m.end.min(re));
                if s < e {
                    let x0 = ox + shaped.x_for_index(dl.byte_for_char(s - ls));
                    let x1 = ox + shaped.x_for_index(dl.byte_for_char(e - ls));
                    let (mut x, mut up) = (x0, false);
                    while x < x1 {
                        let dy = if up { px(3.) } else { px(2.) };
                        let dot = Bounds::new(point(x, y + lh - dy), size(px(2.), px(1.)));
                        out.quads.push(fill(dot, rgb(*c)));
                        (x, up) = (x + px(2.), !up);
                    }
                }
            }

            if on_row(b.sel.head) {
                let x = shaped.x_for_index(dl.byte_for_char(b.sel.head - ls));
                primary_at = Some(point(ox + x, y));
            }

            if focused {
                for &(_, col) in carets.iter().filter(|c| c.0 == line && on_row(ls + c.1)) {
                    let x = shaped.x_for_index(dl.byte_for_char(col));
                    let (w, caret) = (
                        if block { px(cw) } else { caret_w },
                        themed(|s| s.caret, CARET),
                    );
                    // A see-through block in vintage command mode, so the char shows.
                    let caret = if block { caret.opacity(0.5) } else { caret };
                    out.carets
                        .push(fill(Bounds::new(point(ox + x, y), size(w, lh)), caret));
                }
            }

            // Underline text being composed by an IME.
            if let Some(m) = &ed.marked
                && m.start <= re
                && m.end >= rs
            {
                let x0 = shaped.x_for_index(dl.byte_for_char(m.start.max(rs) - ls));
                let x1 = shaped.x_for_index(dl.byte_for_char(m.end.min(re) - ls));
                out.quads.push(fill(
                    Bounds::from_corners(
                        point(ox + x0, y + lh - px(2.)),
                        point(ox + x1, y + lh - px(1.)),
                    ),
                    themed(|s| s.foreground, TEXT_FG),
                ));
            }

            // A folded line ends in a boxed "…", then its closing line's text: `fn x() {…}`.
            let marker = match folds.at(line) {
                Some(f) if last_row => {
                    let x = ox + shaped.width + space_w * 0.5;
                    let dots = shape("\u{2026}".into(), gutter_fg);
                    let w = dots.width + space_w;
                    out.quads.push(gpui::quad(
                        Bounds::new(point(x, y + px(2.)), size(w, lh - px(4.))),
                        px(3.),
                        themed(|s| s.line_highlight, CURRENT_LINE),
                        px(1.),
                        gutter_fg,
                        gpui::BorderStyle::Solid,
                    ));
                    out.lines.push((point(x + space_w * 0.5, y), dots));
                    if f.closer {
                        let tail = b.line_prefix(f.end, GUIDE_SCAN).trim().to_string();
                        let fg = themed(|s| s.foreground, TEXT_FG);
                        out.lines
                            .push((point(x + w + space_w * 0.5, y), shape(tail.into(), fg)));
                    }
                    Some(x)
                }
                _ => None,
            };

            out.lines.push((point(ox, y), shaped.clone()));
            drawn.push(DrawnRow {
                line,
                row: r,
                x0: ox,
                shaped,
                dl,
                marker,
            });
        }

        if let (Some(c), Some(at), true) = (&ed.completion, primary_at, focused) {
            text_popup(
                &c.items,
                Some(c.selected),
                at,
                lh,
                out.text_bounds,
                window,
                &mut out,
            );
        } else if let (Some(t), Some(at), true) = (crate::lsp::shown_hover(ed), primary_at, focused)
        {
            // shortcut: long hovers are cut to 20 lines of 120 chars; no scrolling popup.
            let lines: Vec<String> = (t.lines().take(20))
                .map(|l| l.chars().take(120).collect())
                .collect();
            text_popup(&lines, None, at, lh, out.text_bounds, window, &mut out);
        }

        self.editor.update(cx, |ed, _| {
            ed.layout = Some(Layout {
                text_origin: point(text_x, offset_y),
                line_height: lh,
                first_row,
                rows: drawn,
                viewport_lines,
                max_x: mx,
                char_w: cw,
                fold_x,
                height: bounds.size.height / px(1.),
                width: bounds.size.width / px(1.),
            });
        });
        out
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        p: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.editor.read(cx).focus_handle.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.editor.clone()),
            cx,
        );
        let lh = window.line_height();
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            for q in p.bg.drain(..) {
                window.paint_quad(q);
            }
            for (origin, line) in p.gutter.drain(..) {
                line.paint(
                    origin + point(px(0.), p.text_dy),
                    lh,
                    gpui::TextAlign::Left,
                    None,
                    window,
                    cx,
                )
                .ok();
            }
        });
        let text = gpui::ContentMask {
            bounds: p.text_bounds,
        };
        window.with_content_mask(Some(text), |window| {
            for q in p.quads.drain(..) {
                window.paint_quad(q);
            }
            for (origin, line) in p.lines.drain(..) {
                line.paint(
                    origin + point(px(0.), p.text_dy),
                    lh,
                    gpui::TextAlign::Left,
                    None,
                    window,
                    cx,
                )
                .ok();
            }
            for c in p.carets.drain(..) {
                window.paint_quad(c);
            }
            for q in p.popup.drain(..) {
                window.paint_quad(q);
            }
            for (origin, line) in p.popup_lines.drain(..) {
                line.paint(origin, lh, gpui::TextAlign::Left, None, window, cx)
                    .ok();
            }
        });
    }
}

/// The CPU work of one editor frame outside GPUI (render, minimap, prepaint without shaping),
/// on the same data paths, for `bench.rs`.
#[cfg(test)]
pub(crate) struct FrameSim {
    pub buffer: Buffer,
    pub highlighter: Highlighter,
    pub folds: FoldSet,
    wrap: Option<WrapView>,
    pub tab: usize,
    pub wrap_on: bool,
    /// Wrap width in columns, and lines in view.
    pub cols: usize,
    pub view_lines: usize,
    /// First visual row in view.
    pub top_row: usize,
    /// Scroll the primary caret into the middle of the view on the next frame.
    pub reveal: bool,
    /// Horizontal scroll in px (8 px columns, 1200 px wide view).
    scroll_x: f32,
    /// The last frame left lines to highlight: the real one asks for another frame.
    pub pending: bool,
    /// LSP diagnostics, mini_diff hunks, spell check and rulers, as the real frame draws them.
    pub lsp: crate::lsp::View,
    pub hunks: Arc<Vec<Hunk>>,
    pub spell: bool,
    pub rulers: Vec<usize>,
    pub white_space: crate::settings::DrawWhiteSpace,
}

#[cfg(test)]
impl FrameSim {
    pub fn new(buffer: Buffer) -> Self {
        Self {
            highlighter: Highlighter::for_buffer(&buffer),
            buffer,
            folds: FoldSet::default(),
            wrap: None,
            tab: 4,
            wrap_on: false,
            cols: 150,
            view_lines: 40,
            top_row: 0,
            reveal: false,
            scroll_x: 0.,
            pending: false,
            lsp: Default::default(),
            hunks: Arc::default(),
            spell: false,
            rulers: vec![],
            white_space: Default::default(),
        }
    }

    /// Fold Level `level`, as `Editor::fold_level`.
    pub fn fold_level(&mut self, level: usize) {
        sync_edits(
            &mut self.buffer,
            &mut self.highlighter,
            &mut self.folds,
            self.wrap.as_mut(),
            self.tab,
        );
        let regions = level_regions(&self.buffer, self.tab, level);
        self.folds.set_lines(self.buffer.len_lines());
        self.folds.clear();
        self.folds.add_all(regions);
        if let Some(w) = &mut self.wrap {
            w.edited(&self.buffer, 0);
        }
    }

    /// One frame; returns the rows drawn.
    pub fn frame(&mut self) -> usize {
        use std::hint::black_box;
        let (tab, cw, text_w) = (self.tab, 8f32, 1200f32);
        self.pending = false;
        // render()
        let (line, col) = self.buffer.cursor_pos();
        black_box((self.buffer.selections().len(), line, col));
        // The status bar's diagnostic at the caret (`lsp::caret_message`).
        let b = &self.buffer;
        black_box(self.lsp.caret_diag(b));
        // minimap()
        sync_edits(
            &mut self.buffer,
            &mut self.highlighter,
            &mut self.folds,
            self.wrap.as_mut(),
            tab,
        );
        let lines = self.buffer.len_lines();
        let total = lines - self.folds.hidden_in(0..lines);
        let top = self.top_line();
        let first_mini = self.folds.visible_index(top).min(total - 1);
        let mut l = self.folds.nth_visible(first_mini.saturating_sub(190));
        for _ in 0..380 {
            if l >= lines {
                break;
            }
            let spans: Option<Vec<(usize, Hsla)>> = self.highlighter.cached(l).map(|sp| {
                sp.iter()
                    .map(|(n, st)| (*n, to_hsla(st.foreground)))
                    .collect()
            });
            black_box(colored_blocks(
                &self.buffer.line_prefix(l, MINI_COLS),
                spans.as_deref(),
                to_hsla(SynColor::WHITE),
                MINI_COLS,
            ));
            l = self.folds.next_visible(l + 1);
        }
        // prepaint(), first half
        sync_edits(
            &mut self.buffer,
            &mut self.highlighter,
            &mut self.folds,
            self.wrap.as_mut(),
            tab,
        );
        let want_rows = self.wrap_on || !self.folds.is_empty();
        let stale = match &self.wrap {
            Some(w) => {
                !want_rows || w.wraps != self.wrap_on || (self.wrap_on && w.cols != self.cols)
            }
            None => want_rows,
        };
        if stale {
            self.wrap =
                want_rows.then(|| WrapView::new(&self.buffer, self.wrap_on, self.cols, tab));
        }
        let b = &self.buffer;
        let total_rows = self
            .wrap
            .as_ref()
            .map_or(b.len_lines(), |w| w.total(b, &self.folds));
        let reveal = std::mem::take(&mut self.reveal);
        if reveal {
            let row = match &mut self.wrap {
                Some(w) => w.row_of_char(b, &self.folds, b.sel.head),
                None => b.line_of(b.sel.head),
            };
            self.top_row = row.saturating_sub(self.view_lines / 2);
        }
        let first_row = self.top_row.min(total_rows.saturating_sub(1));
        let folds = &self.folds;
        let rows: Vec<(usize, usize, Option<Rc<Wrap>>)> = match &mut self.wrap {
            Some(w) => {
                let (mut line, mut r) = w.locate(b, folds, first_row);
                let mut v = Vec::with_capacity(self.view_lines + 1);
                while v.len() <= self.view_lines && line < b.len_lines() {
                    let lw = w.wrap(b, line);
                    let n = lw.rows();
                    v.push((line, r, w.wraps.then_some(lw)));
                    r += 1;
                    if r >= n {
                        (line, r) = (folds.next_visible(line + 1), 0);
                    }
                }
                v
            }
            None => (first_row..(first_row + self.view_lines + 1).min(b.len_lines()))
                .map(|l| (l, 0, None))
                .collect(),
        };
        let mut shown: Vec<usize> = rows.iter().map(|r| r.0).collect();
        shown.dedup();
        if !self.wrap.as_ref().is_some_and(|w| w.wraps) {
            let head_line = b.line_of(b.sel.head);
            let longest = shown
                .iter()
                .copied()
                .chain([head_line])
                .map(|l| line_cols(b, l, tab))
                .max();
            if reveal {
                let caret_col = col_of(b, b.sel.head, tab) as f32 * cw;
                self.scroll_x = (caret_col - text_w / 2.).max(0.);
            }
            black_box(max_x(longest.unwrap_or(0), cw, text_w));
        }
        let mut budget = FRAME_BUDGET;
        let spans: Vec<Vec<Span>> = shown
            .iter()
            .map(|&l| match self.highlighter.line_within(b, l, &mut budget) {
                Some(s) => s.to_vec(),
                None => {
                    self.pending = true;
                    self.highlighter.cached(l).unwrap_or_default()
                }
            })
            .collect();
        let misspelled = if self.spell {
            let ext = b.path.as_deref().and_then(|p| p.extension());
            let mode = crate::spell::mode_for(
                self.highlighter.syntax_name(),
                ext.and_then(|e| e.to_str()),
            );
            crate::spell::marks(b.rope(), &shown, mode).0
        } else {
            vec![]
        };
        // prepaint(), second half
        black_box(self.rulers.iter().map(|&c| c as f32 * cw).sum::<f32>());
        let hunks = self.hunks.clone();
        let lsp_lines = (!self.lsp.diags.is_empty()).then(|| self.lsp.lines(b));
        let near = shown.first().map_or(0, |&l| l)..=shown.last().map_or(0, |&l| l);
        let diag_marks: Vec<(Range<usize>, u32)> = (lsp_lines.iter())
            .flat_map(|l| self.lsp.diags.iter().map(move |d| (l, d)))
            .filter(|(l, d)| l.may_touch(d, &near))
            .map(|(lsp_lines, d)| {
                let r = d.range_in(lsp_lines);
                let c = crate::lsp::severity_color(d.severity);
                (r.start..r.end.max(r.start + 1), c)
            })
            .collect();
        let sels = b.selections();
        let pair: Vec<usize> = match sels.as_slice() {
            [s] if s.is_empty() => crate::brackets::matching(b.rope(), s.head)
                .map(|(a, z)| vec![a, z])
                .unwrap_or_default(),
            _ => vec![],
        };
        let carets: Vec<(usize, usize)> = sels
            .iter()
            .map(|s| {
                let l = b.line_of(s.head);
                (l, s.head - b.line_start(l))
            })
            .collect();
        let word = b.highlight_word();
        let first = rows.first().map_or(0, |r| r.0);
        let last = rows.last().map_or(0, |r| r.0 + 1);
        let guide_lines: Vec<usize> = (first.saturating_sub(GUIDE_LOOK)..first)
            .chain(shown.iter().copied())
            .chain(last..(last + GUIDE_LOOK).min(b.len_lines()))
            .filter(|&l| !folds.is_hidden(l))
            .collect();
        black_box(guide_indents(
            &guide_lines
                .iter()
                .map(|&l| indent_of(b, tab, l))
                .collect::<Vec<_>>(),
        ));
        let n = rows.len();
        for (line, r, wrap) in rows {
            let ls = b.line_start(line);
            let le = b.line_end(line);
            let (rs, re, dl) = match &wrap {
                Some(w) => {
                    let (cs, col) = w.row_start(r);
                    let last_row = r + 1 == w.rows();
                    let ce = if last_row { le - ls } else { w.breaks[r].0 };
                    let byte = b.rope().char_to_byte(ls + cs) - b.rope().char_to_byte(ls);
                    let chars = b.rope().chars_at(ls + cs).take(ce - cs);
                    (
                        ls + cs,
                        ls + ce,
                        expand_row(chars, tab, (cs, byte, col), !last_row),
                    )
                }
                None => {
                    let window_cols = if le - ls > WINDOW_FROM {
                        col_window(self.scroll_x, cw, text_w)
                    } else {
                        0..usize::MAX
                    };
                    (ls, le, expand_line(b, line, tab, window_cols))
                }
            };
            let line_bytes = b.rope().char_to_byte(le) - b.rope().char_to_byte(ls);
            let row_spans = match &spans[shown.binary_search(&line).unwrap_or(0)] {
                s if s.iter().map(|s| s.0).sum::<usize>() == line_bytes => dl.spans(s),
                _ => vec![],
            };
            black_box(row_spans);
            for h in word
                .as_deref()
                .map(|w| word_hits(&dl.text, w, &b.prefs.words))
                .unwrap_or_default()
            {
                black_box(dl.char_for_byte(h.start));
            }
            for sel in sels.iter().map(|s| s.range()) {
                if sel.is_empty() || sel.start > re || sel.end < rs {
                    continue;
                }
                black_box(dl.byte_for_char(sel.start.max(rs) - ls));
            }
            for &p in pair.iter().filter(|p| (rs..re).contains(*p)) {
                black_box(dl.byte_for_char(p - ls));
            }
            if !self.white_space.none() {
                for (c, _) in row_white_space(b, line, rs..re, &dl, &sels, self.white_space) {
                    black_box((dl.byte_for_char(c), dl.byte_for_char(c + 1)));
                }
            }
            for &(_, col) in carets.iter().filter(|c| c.0 == line) {
                black_box(dl.byte_for_char(col));
            }
            if r == 0 {
                black_box(
                    (self.lsp.diags.iter())
                        .filter(|d| d.start.0 as usize == line)
                        .map(|d| d.severity)
                        .min(),
                );
            }
            let span = folds.at(line).map_or(line + 1, |f| f.end + 1);
            black_box(crate::diff::mark_for(&hunks, line..span));
            let k = shown.binary_search(&line).unwrap_or(0);
            for m in misspelled.get(k).into_iter().flatten() {
                let (s, e) = ((ls + m.start).max(rs), (ls + m.end).min(re));
                if s < e {
                    black_box((dl.byte_for_char(s - ls), dl.byte_for_char(e - ls)));
                }
            }
            for (m, _) in &diag_marks {
                let (s, e) = (m.start.max(rs), m.end.min(re));
                if s < e {
                    black_box((dl.byte_for_char(s - ls), dl.byte_for_char(e - ls)));
                }
            }
            black_box(folds.at(line));
        }
        n
    }

    fn top_line(&mut self) -> usize {
        match &mut self.wrap {
            Some(w) => w.locate(&self.buffer, &self.folds, self.top_row).0,
            None => self.top_row.min(self.buffer.len_lines() - 1),
        }
    }
}

/// The status bar's right side: each of `items` that is shown, three spaces apart.
fn status_right(items: &[Option<&str>]) -> String {
    let shown: Vec<&str> = items
        .iter()
        .flatten()
        .copied()
        .filter(|s| !s.is_empty())
        .collect();
    shown.join("   ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_right_leaves_out_hidden_items() {
        let all = [
            Some("main"),
            Some("CRLF"),
            Some("UTF-8"),
            Some("Spaces: 4"),
            Some("Rust"),
        ];
        assert_eq!(status_right(&all), "main   CRLF   UTF-8   Spaces: 4   Rust");
        let some = [None, None, Some("UTF-8"), Some("Tab Size: 4"), Some("Rust")];
        assert_eq!(status_right(&some), "UTF-8   Tab Size: 4   Rust");
        assert_eq!(status_right(&[None, Some("")]), "");
    }

    #[test]
    fn scroll_max_stops_at_the_last_row_top_or_bottom() {
        assert_eq!(scroll_max(100, 20., 400., true), 1980.);
        assert_eq!(scroll_max(100, 20., 400., false), 1600.);
        // Shorter than the view: no scrolling without past_end.
        assert_eq!(scroll_max(5, 20., 400., false), 0.);
        assert_eq!(scroll_max(0, 20., 400., true), 0.);
    }

    #[test]
    fn save_on_blur_only_saves_changed_files_on_disk() {
        assert!(saves_on_blur(true, true, true, true, true));
        assert!(!saves_on_blur(false, true, true, true, true), "setting off");
        assert!(!saves_on_blur(true, false, true, false, false), "untitled");
        assert!(
            !saves_on_blur(true, true, false, true, true),
            "nothing to save"
        );
        assert!(
            !saves_on_blur(true, true, true, false, false),
            "file deleted"
        );
        assert!(
            !saves_on_blur(true, true, true, true, false),
            "changed on disk"
        );
    }

    #[test]
    fn row_counts_match_counting_each_line() {
        // The per-line count `row_counts` used to do for every line.
        let each =
            |b: &Buffer, f: &FoldSet, lines: Range<usize>, tab: usize, cols: Option<usize>| {
                (b.rope().lines_at(lines.start).take(lines.len()).zip(lines))
                    .map(|(l, i)| {
                        if f.is_hidden(i) {
                            return 0;
                        }
                        let Some(cols) = cols else { return 1 };
                        let len = l.len_chars();
                        let l = match len > 0 && l.char(len - 1) == '\n' {
                            true => l.slice(..len - 1),
                            false => l,
                        };
                        wrap_str(&l.to_string(), tab, cols).rows() as u32
                    })
                    .collect::<Vec<u32>>()
            };
        let long = "word ".repeat(40);
        let wide = "\u{e9}\u{1f600}".repeat(30);
        for text in [
            format!("a\n{long}\n\tx\t{long}\n{wide}\n\n{{\n  {long}\n}}\nend\n"),
            format!("a\r\n{long}\u{2028}b\rc\n{long}"),
            format!("{long}\n").repeat(3000),
            // Lines long enough for their breaks to be kept, ending in "\n" and "\r\n".
            format!(
                "a\n{}\n{}\r\nb",
                "ab ".repeat(30_000),
                "cd\t".repeat(30_000)
            ),
        ] {
            let b = Buffer::from_str(&text);
            let n = b.len_lines();
            let mut f = folds(&b, &[(2, 4), (6, 7)]);
            for fs in [FoldSet::default(), std::mem::take(&mut f)] {
                for cols in [None, Some(10), Some(37), Some(500)] {
                    // Kept breaks are for one width: a new map per `cols`, used twice.
                    let mut kept = HashMap::new();
                    for r in [0..n, 1..n.min(4), n - 1..n, 0..n.min(1024), n.min(1024)..n] {
                        for _ in 0..2 {
                            assert_eq!(
                                row_counts(&b, &fs, r.clone(), 4, cols, &mut kept),
                                each(&b, &fs, r.clone(), 4, cols),
                                "{r:?} {cols:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn long_line_shortcuts_match_walking_the_line() {
        let plain = "ab\u{e9}c(d)".repeat(400);
        let tabbed = format!("{}\tx", "ab\u{e9}c".repeat(500));
        let b = Buffer::from_str(&format!("{plain}\n{tabbed}\nshort\tline"));
        for line in 0..3 {
            let (s, e) = (b.line_start(line), b.line_end(line));
            assert_eq!(line_cols(&b, line, 4), cols(line_chars(&b, line), 4));
            for at in [s, s + 1, s + 1500, s + 1999, e] {
                let at = at.min(e);
                let walked = cols(b.rope().chars_at(s).take(at - s), 4);
                assert_eq!(col_of(&b, at, 4), walked, "line {line} at {at}");
            }
            for w in [
                0..usize::MAX,
                0..150,
                1..9,
                1000..1150,
                1997..2150,
                5000..5100,
            ] {
                let (fast, slow) = (
                    expand_line(&b, line, 4, w.clone()),
                    expand_cols(line_chars(&b, line), 4, w.clone()),
                );
                assert_eq!(fast.text, slow.text, "line {line} {w:?}");
                assert_eq!(fast.start_col, slow.start_col, "line {line} {w:?}");
                for c in 0..e - s + 1 {
                    assert_eq!(fast.byte_for_char(c), slow.byte_for_char(c));
                }
                for by in 0..fast.text.len() {
                    assert_eq!(fast.char_for_byte(by), slow.char_for_byte(by));
                }
                let spans = [(3, 'a'), (5000, 'b'), (9000, 'c')];
                assert_eq!(fast.spans(&spans), slow.spans(&spans));
            }
        }
    }

    #[test]
    fn wrap_view_maps_chars_rows_and_columns() {
        // Line 0 wraps at 6 columns into "aaaa " / "bbbb " / "cccc"; line 1 fits.
        let b = Buffer::from_str("aaaa bbbb cccc\nxx");
        let f = FoldSet::default();
        let mut w = WrapView::new(&b, true, 6, 4);
        assert_eq!(
            [0, 4, 5, 10, 14, 15].map(|c| w.row_of_char(&b, &f, c)),
            [0, 0, 1, 2, 2, 3]
        );
        assert_eq!(w.locate(&b, &f, 3), (1, 0));
        assert_eq!(w.total(&b, &f), 4);
        assert_eq!(w.x_col(&b, 7), 2);
        assert_eq!(w.char_at_x(&b, 0, 1, 2), 7);
        // Past a row's end stops before its last char; the last row reaches the line end.
        assert_eq!(w.char_at_x(&b, 0, 0, 99), 4);
        assert_eq!(w.char_at_x(&b, 0, 2, 99), 14);
    }

    #[test]
    fn wrap_view_recounts_after_an_edit() {
        let mut b = Buffer::from_str("aaaa bbbb cccc\nxx");
        let f = FoldSet::default();
        let mut w = WrapView::new(&b, true, 6, 4);
        assert_eq!(w.row_of_line(&b, &f, 1), 3);
        b.set_selection(Selection::caret(4));
        b.replace(4..14, "");
        let line = b.take_edited_line().unwrap();
        w.edited(&b, line);
        assert_eq!(w.row_of_line(&b, &f, 1), 1);
        assert_eq!(w.total(&b, &f), 2);
    }

    #[test]
    fn key_bindings_parse() {
        let n = |name: &str| {
            key_bindings()
                .iter()
                .filter(|k| k.action().name() == name)
                .count()
        };
        assert_eq!(
            (
                n("editor::Fold"),
                n("editor::Unfold"),
                n("editor::UnfoldAll")
            ),
            (3, 3, 2)
        );
    }

    /// Folds on `b` from `regions` (start, end).
    fn folds(b: &Buffer, regions: &[(usize, usize)]) -> FoldSet {
        let mut f = FoldSet::default();
        f.set_lines(b.len_lines());
        for &(start, end) in regions {
            f.add(Region {
                start,
                end,
                closer: false,
            });
        }
        f
    }

    #[test]
    fn rows_skip_folded_lines_with_wrap() {
        // Line 0 wraps at 6 columns into 3 rows; lines 2-3 are folded under line 1.
        let b = Buffer::from_str("aaaa bbbb cccc\nfn {\n  x\n}\nyy");
        let f = folds(&b, &[(1, 3)]);
        let mut w = WrapView::new(&b, true, 6, 4);
        assert_eq!(w.row_of_line(&b, &f, 4), 4);
        assert_eq!(w.locate(&b, &f, 3), (1, 0));
        assert_eq!(w.locate(&b, &f, 4), (4, 0));
        assert_eq!(w.total(&b, &f), 5);
        assert_eq!(w.row_of_char(&b, &f, b.line_start(4) + 1), 4);
    }

    #[test]
    fn a_move_past_the_end_stops_before_a_fold_reaching_it() {
        let b = Buffer::from_str("a\nfn {\n  x\n  y");
        assert_eq!(doc_end_shown(&b, &folds(&b, &[(1, 3)])), b.line_end(1));
        assert_eq!(doc_end_shown(&b, &folds(&b, &[(1, 2)])), b.len_chars());
    }

    #[test]
    fn rows_skip_folded_lines_without_wrap() {
        let b = Buffer::from_str("a\nfn {\n  x\n  y\n}\nz");
        let f = folds(&b, &[(1, 4)]);
        let mut w = WrapView::new(&b, false, 6, 4);
        assert_eq!(w.row_of_line(&b, &f, 5), 2);
        assert_eq!(w.locate(&b, &f, 2), (5, 0));
        assert_eq!(w.total(&b, &f), 3);
        // Not wrapping: a long line stays one row.
        let long = Buffer::from_str(&"x ".repeat(100));
        let mut w = WrapView::new(&long, false, 6, 4);
        assert_eq!(w.total(&long, &FoldSet::default()), 1);
        assert_eq!(w.wrap(&long, 0).rows(), 1);
    }

    /// Feed `b`'s pending edit to `f` as `sync_edits` does.
    fn follow(b: &mut Buffer, f: &mut FoldSet) {
        let (line, tail) = (b.take_edited_line().unwrap(), b.take_edited_tail());
        f.map_edit(line, tail.unwrap_or(0), b.len_lines(), |l, _| {
            region(b, 4, l)
        });
    }

    #[test]
    fn folds_follow_buffer_edits() {
        let mut b = Buffer::from_str("x\nfn a() {\n    y\n}\nfn b() {\n    z\n}");
        // Markdown: indentation alone, so re-indenting a header can break its region.
        b.path = Some("notes.md".into());
        let mut f = FoldSet::default();
        f.set_lines(b.len_lines());
        f.add(region(&b, 4, 1).unwrap());
        f.add(region(&b, 4, 4).unwrap());
        // Typing on a folded header keeps it folded.
        b.set_selection(Selection::caret(b.line_start(1) + 4));
        b.insert("q");
        follow(&mut b, &mut f);
        assert_eq!(
            f.folds().iter().map(|r| r.start).collect::<Vec<_>>(),
            [1, 4]
        );
        // Deleting the line above moves both folds up.
        b.set_selection(Selection::caret(0));
        b.select_lines();
        b.delete_lines();
        follow(&mut b, &mut f);
        assert_eq!(
            f.folds().iter().map(|r| r.start).collect::<Vec<_>>(),
            [0, 3]
        );
        // Indenting a header past its body breaks the region: that fold goes.
        b.set_selection(Selection::caret(b.line_start(3)));
        b.insert("        ");
        follow(&mut b, &mut f);
        assert_eq!(
            f.folds()
                .iter()
                .map(|r| (r.start, r.end))
                .collect::<Vec<_>>(),
            [(0, 2)]
        );
    }

    #[test]
    fn bracket_folds_follow_edits() {
        // A K&R body indentation alone would not fold.
        let mut b = Buffer::from_str("fn a() {\nx();\n}\nz");
        b.path = Some("a.rs".into());
        let mut f = FoldSet::default();
        f.set_lines(b.len_lines());
        let r = region(&b, 4, 0).unwrap();
        assert_eq!((r.start, r.end, r.closer), (0, 2, true));
        f.add(r);
        // Typing on the header keeps the fold.
        b.set_selection(Selection::caret(2));
        b.insert("q");
        follow(&mut b, &mut f);
        assert_eq!(f.folds(), &[r]);
        // Deleting the closing brace drops it.
        b.set_selection(Selection::caret(b.line_start(2)));
        b.delete_forward();
        follow(&mut b, &mut f);
        assert!(f.is_empty());
    }

    #[test]
    fn region_reads_indent_and_closing_brace_from_the_buffer() {
        let b = Buffer::from_str("fn a() {\n\tx\n}\n");
        assert_eq!(
            region(&b, 4, 0),
            Some(Region {
                start: 0,
                end: 2,
                closer: true
            })
        );
    }

    #[test]
    #[ignore]
    fn perf_fold_level_110k_lines() {
        let b = Buffer::from_str(&"fn f() {\n    let x = 1;\n    g(x);\n}\n".repeat(27_500));
        let t = std::time::Instant::now();
        let regions = level_regions(&b, 4, 1);
        let find = t.elapsed();
        let mut f = FoldSet::default();
        f.set_lines(b.len_lines());
        f.add_all(regions);
        let add = t.elapsed();
        let mut w = WrapView::new(&b, false, 60, 4);
        let end = w.locate(&b, &f, usize::MAX);
        eprintln!(
            "find={find:?} add={add:?} rows={:?} end={end:?}",
            t.elapsed()
        );
        assert_eq!(f.folds().len(), 27_500);
        assert_eq!(w.total(&b, &f), 27_501);
    }

    #[test]
    #[ignore]
    fn perf_wrap_rows_110k_lines() {
        let line = "    let value = compute_thing(item, &mut state, other_argument_here);\n";
        let b = Buffer::from_str(&line.repeat(110_000));
        let t = std::time::Instant::now();
        let f = FoldSet::default();
        let mut w = WrapView::new(&b, true, 60, 4);
        let end = w.locate(&b, &f, usize::MAX);
        let all = t.elapsed();
        let t = std::time::Instant::now();
        w.edited(&b, 100_000);
        w.locate(&b, &f, usize::MAX);
        let tail = t.elapsed();
        eprintln!("count all={all:?} after edit near end={tail:?} end={end:?}");
        assert_eq!(end, (110_000, 0));
    }
}

#[cfg(test)]
mod review10 {
    use super::*;

    /// save_on_focus_lost on a dirty tab whose file another program changed meanwhile (the
    /// status bar said "changed on disk"): leaving the tab must not write over that change.
    /// `save_on_blur` only asks `saves_on_blur(enabled, has_path, dirty, exists)`; the disk
    /// mtime `check_disk` compares is never consulted. (This shows the decision has no
    /// disk-change input; `Buffer::save` does not check the mtime either.)
    #[test]
    fn save_on_blur_does_not_overwrite_a_file_changed_on_disk() {
        let dir = std::env::temp_dir().join(format!("kiln-review10-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.txt");
        std::fs::write(&p, "mine\n").unwrap();
        let mut b = Buffer::open(&p).unwrap();
        b.type_text("edit ");
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&p, "theirs\n").unwrap();
        let disk = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
        assert_ne!(disk, b.disk_mtime, "precondition: changed on disk");
        let unchanged = unchanged_on_disk(&p, b.disk_mtime);
        let saves = saves_on_blur(true, b.path.is_some(), b.dirty, p.exists(), unchanged);
        std::fs::remove_dir_all(&dir).ok();
        assert!(!saves, "blur would overwrite the external change unasked");
    }
}
