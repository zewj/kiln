//! The editor view: draws a Buffer with GPUI and routes input into it.

use crate::buffer::{Buffer, SavedSelections, Selection, word_hits};
use crate::completion::{CompletionState, WordIndex, is_word_text, prefix_at, should_open};
use crate::display::{DisplayLine, cols, expand_cols, guide_indents, leading_cols};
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
        SplitIntoLines,
        JoinLines,
        ToggleComment,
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
        K::new("ctrl-backspace", DeleteWordLeft, c),
        K::new("ctrl-delete", DeleteWordRight, c),
        K::new("ctrl-enter", InsertLineAfter, c),
        K::new("ctrl-shift-enter", InsertLineBefore, c),
        K::new("shift-tab", Outdent, c),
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
    ]
}

pub(crate) const BG: u32 = 0x1e1f22;
pub(crate) const GUTTER_FG: u32 = 0x6b6f76;
const GUTTER_ACTIVE: u32 = 0xc8ccd4;
pub(crate) const TEXT_FG: u32 = 0xd4d4d4;
pub(crate) const SELECTION: u32 = 0x264f78;
const CURRENT_LINE: u32 = 0x26282d;
const CARET: u32 = 0xaeafad;
pub(crate) const STATUS_BG: u32 = 0x18191c;
pub(crate) const ACCENT: u32 = 0xe5c07b;
/// Lines longer than this many chars shape only the columns in view.
const WINDOW_FROM: usize = 1000;
/// Lines a blank line looks up and down for the indent its guides continue.
const GUIDE_LOOK: usize = 50;
/// Leading chars read per line for indent guides.
const GUIDE_SCAN: usize = 400;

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
    first_line: usize,
    /// Per drawn line: where its shaped text starts on screen, the text, its char map.
    lines: Vec<(Pixels, ShapedLine, DisplayLine)>,
    /// Horizontal scroll limit from the lines in view, for the wheel.
    max_x: f32,
    /// Width of one display column in px.
    char_w: f32,
    viewport_lines: usize,
    /// Text area size in px, for the minimap.
    height: f32,
    width: f32,
}

pub struct Editor {
    buffer: Buffer,
    focus_handle: FocusHandle,
    scroll: Scroll,
    /// Horizontal scroll; its `y` is the x offset in px.
    hscroll: Scroll,
    marked: Option<Range<usize>>,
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
                b
            }
            None => Buffer::default(),
        };
        let mut ed = Self::with_buffer(buffer, cx);
        ed.status = status;
        ed
    }

    pub fn with_buffer(buffer: Buffer, cx: &mut Context<Self>) -> Self {
        let mut ed = Self {
            highlighter: Highlighter::for_buffer(&buffer),
            buffer,
            focus_handle: cx.focus_handle(),
            scroll: Scroll::default(),
            hscroll: Scroll::default(),
            marked: None,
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
            words: Arc::default(),
            words_version: 0,
            words_task: None,
            completion: None,
            suggest_gen: 0,
            suggest_task: None,
        };
        ed.index_words(false, cx);
        ed
    }

    /// Rebuild the word index off the UI thread, after `INDEX_DELAY` if `debounce`.
    fn index_words(&mut self, debounce: bool, cx: &mut Context<Self>) {
        self.words_version = self.buffer.version();
        let rope = self.buffer.rope().clone();
        self.words_task = Some(cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor().timer(INDEX_DELAY).await;
            }
            let words = cx
                .background_spawn(async move { WordIndex::from_rope(&rope) })
                .await;
            this.update(cx, |ed, _| ed.words = Arc::new(words)).ok();
        }));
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
        let (col, prefix) = prefix_at(&before, usize::MAX);
        let single = b.sel.is_empty() && b.selections().len() == 1;
        if !should_open(prefix.chars().count(), manual, single) {
            self.completion = None;
            return;
        }
        let (generation, version, start) = (self.suggest_gen, b.version(), from + col);
        let (words, prefix) = (self.words.clone(), prefix.to_string());
        // The fuzzy pass over a big index takes tens of ms: keep it off the UI thread.
        let found = cx.background_spawn(async move {
            crate::completion::suggest(&words, &prefix, crate::completion::MAX_ITEMS)
        });
        self.suggest_task = Some(cx.spawn(async move |this, cx| {
            let items = found.await;
            this.update(cx, |ed, cx| {
                let b = &ed.buffer;
                if ed.suggest_gen == generation && b.version() == version && b.sel.head == head {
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
        self.act(cx, |b| b.replace_many(vec![(range, word)]));
        true
    }

    /// Up/Down: move the popup selection while it is open, else the carets.
    fn up_down(&mut self, delta: isize, cx: &mut Context<Self>) {
        match &mut self.completion {
            Some(c) => {
                c.move_by(delta);
                cx.notify();
            }
            None => self.act(cx, |b| b.vertical(delta, false)),
        }
    }

    /// Close the popup and drop any suggestions still on their way.
    fn close_completion(&mut self) {
        self.completion = None;
        self.suggest_gen += 1;
    }

    pub fn path(&self) -> Option<&Path> {
        self.buffer.path.as_deref()
    }

    /// Show `msg` in the status bar until the next edit.
    pub fn set_status(&mut self, msg: String, cx: &mut Context<Self>) {
        self.status = Some(msg.into());
        cx.notify();
    }

    /// Re-read the file from disk (see `Buffer::reload`) and re-highlight from scratch.
    pub fn reload(&mut self, cx: &mut Context<Self>) -> std::io::Result<()> {
        self.buffer.reload()?;
        self.reset_highlighter();
        self.marked = None;
        self.status = Some(format!("Reloaded {}", self.file_name()).into());
        cx.notify();
        Ok(())
    }

    fn reset_highlighter(&mut self) {
        self.highlighter = Highlighter::for_buffer(&self.buffer);
    }

    pub fn is_dirty(&self) -> bool {
        self.buffer.dirty
    }

    pub(crate) fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    /// Run a buffer edit/move, then scroll to the cursor and redraw.
    pub(crate) fn act(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Buffer)) {
        self.buffer.indent_unit = crate::settings::get(cx).indent_unit();
        self.buffer.tracked(f);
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

    /// The minimap beside the text, sized from the last frame's layout (none before the first).
    fn minimap(&self, cx: &mut Context<Self>) -> Option<MinimapView> {
        if !crate::settings::get(cx).minimap {
            self.mini_shown.set(false);
            return None;
        }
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
        let total = self.buffer.len_lines();
        let m = Minimap {
            total_lines: total,
            lh,
            view_h: l.height,
            mini_h: l.height,
        };
        let y = self.scroll.y;
        let lines = m.visible_lines(y);
        let fg = themed(|s| s.foreground, TEXT_FG);
        let rows = lines
            .clone()
            .map(|i| {
                let spans: Option<Vec<(usize, Hsla)>> = self.highlighter.cached(i).map(|sp| {
                    sp.iter()
                        .map(|(n, st)| (*n, to_hsla(st.foreground)))
                        .collect()
                });
                colored_blocks(
                    &self.buffer.line_prefix(i, MINI_COLS),
                    spans.as_deref(),
                    fg,
                    MINI_COLS,
                )
            })
            .collect();
        let max = lh * total.saturating_sub(1) as f32;
        let jump = move |ed: &mut Self, to: f32, cx: &mut Context<Self>| {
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
                        let y = ed.scroll.y;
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

    fn index_for_point(&self, pos: Point<Pixels>) -> usize {
        let Some(l) = &self.layout else { return 0 };
        let y = pos.y - l.text_origin.y;
        if y < px(0.) && l.first_line == 0 {
            return 0;
        }
        let row = ((y / l.line_height).floor().max(0.) as usize).saturating_add(l.first_line);
        if row >= self.buffer.len_lines() {
            return self.buffer.len_chars();
        }
        let start = self.buffer.line_start(row);
        let Some((x0, shaped, dl)) = l.lines.get(row - l.first_line) else {
            return start;
        };
        let byte = shaped.closest_index_for_x(pos.x - *x0);
        start + dl.char_for_byte(byte)
    }

    /// Display (line, column) under `pos`, counting columns past a line's end (monospace).
    fn line_col_for_point(&self, pos: Point<Pixels>) -> (usize, usize) {
        let Some(l) = &self.layout else { return (0, 0) };
        let row = l.first_line as f32 + ((pos.y - l.text_origin.y) / l.line_height).floor();
        let col = ((pos.x - l.text_origin.x) / px(1.) + self.hscroll.y) / l.char_w;
        let last = self.buffer.len_lines() - 1;
        (
            (row.max(0.) as usize).min(last),
            col.round().max(0.) as usize,
        )
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.close_completion();
        if ev.modifiers.alt || ev.button == MouseButton::Middle {
            let at = self.line_col_for_point(ev.position);
            let tab = crate::settings::get(cx).tab_size;
            self.buffer.tracked(|b| b.column_select(at, at, tab));
            self.column_from = Some(at);
            self.marked = None;
            cx.notify();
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

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(from) = self.column_from {
            // The button came up where no mouse-up reached us.
            if ev.pressed_button.is_none() {
                self.column_from = None;
                return;
            }
            let to = self.line_col_for_point(ev.position);
            let tab = crate::settings::get(cx).tab_size;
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
        let max = (drawn_lh * self.buffer.len_lines().saturating_sub(1) as f32) / px(1.);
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

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.buffer.copy_text()));
    }

    fn cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        let mut text = String::new();
        self.act(cx, |b| text = b.cut());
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
        let rx = cx.prompt_for_new_path(&dir, name.as_deref());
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
                this.report_save(result, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Apply the trim / final newline save settings as one undoable edit, keeping selections.
    /// Done on the buffer rather than on the written bytes, so the file and the view agree.
    fn tidy_for_save(&mut self, cx: &App) {
        let s = crate::settings::get(cx);
        let edits = crate::settings::save_edits(
            &self.buffer.rope().to_string(),
            s.trim_trailing_white_space_on_save,
            s.ensure_newline_at_eof_on_save,
        );
        if edits.is_empty() {
            return;
        }
        // Also records the carried selections in the undo step, so redo keeps every cursor.
        self.buffer.replace_keeping_selections(edits);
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
            crate::plugin_glue::fire(self, crate::plugins::Event::Save, cx);
        }
        cx.notify();
    }

    pub fn file_name(&self) -> String {
        self.buffer
            .path
            .as_ref()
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The theme setting changed: recolour (before the minimap reads the old spans).
        if !self.highlighter.theme_is_current() {
            self.reset_highlighter();
        }
        // Checked here rather than per edit path: every edit renders.
        if self.buffer.version() != self.words_version {
            self.index_words(true, cx);
        }
        let (line, col) = self.buffer.cursor_pos();
        let status_left = self.status.clone().unwrap_or_else(|| {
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
        let status_right = format!(
            "{}   UTF-8   {}: {}   {}",
            if self.buffer.crlf { "CRLF" } else { "LF" },
            if font.translate_tabs_to_spaces {
                "Spaces"
            } else {
                "Tab Size"
            },
            font.tab_size,
            self.highlighter.syntax_name(),
        );

        let (family, size, lh) = (font.font_family.clone(), font.font_size, font.line_height);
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
            .on_action(cx.listener(|this, _: &Tab, _, cx| {
                if !this.accept_completion(cx) {
                    let unit = crate::settings::get(cx).indent_unit();
                    this.act(cx, |b| b.insert(&unit))
                }
            }))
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
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.act(cx, Buffer::select_all)))
            .on_action(cx.listener(|this, _: &SingleCursor, _, cx| {
                if this.completion.is_some() {
                    this.close_completion();
                    cx.notify();
                } else {
                    this.act(cx, Buffer::collapse)
                }
            }))
            .on_action(cx.listener(|this, _: &Up, _, cx| this.up_down(-1, cx)))
            .on_action(cx.listener(|this, _: &Down, _, cx| this.up_down(1, cx)))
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
                this.act(cx, |b| b.vertical(-n, false))
            }))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                let n = this.page_lines();
                this.act(cx, |b| b.vertical(n, false))
            }))
            .on_action(cx.listener(|this, _: &SelectPageUp, _, cx| {
                let n = this.page_lines();
                this.act(cx, |b| b.vertical(-n, true))
            }))
            .on_action(cx.listener(|this, _: &SelectPageDown, _, cx| {
                let n = this.page_lines();
                this.act(cx, |b| b.vertical(n, true))
            }))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_as));
        let el = movement!(el, cx,
            Left => |b| b.left(false), Right => |b| b.right(false),
            SelectLeft => |b| b.left(true), SelectRight => |b| b.right(true),
            SelectUp => |b| b.vertical(-1, true), SelectDown => |b| b.vertical(1, true),
            WordLeft => |b| b.word_left(false), WordRight => |b| b.word_right(false),
            SelectWordLeft => |b| b.word_left(true), SelectWordRight => |b| b.word_right(true),
            Home => |b| b.home(false), End => |b| b.end(false),
            SelectHome => |b| b.home(true), SelectEnd => |b| b.end(true),
            DocStart => |b| b.doc_start(false), DocEnd => |b| b.doc_end(false),
            SelectDocStart => |b| b.doc_start(true), SelectDocEnd => |b| b.doc_end(true),
            DuplicateLine => |b| b.duplicate_lines(), DeleteLine => |b| b.delete_lines(),
            MoveLineUp => |b| b.move_lines(true), MoveLineDown => |b| b.move_lines(false),
            SelectLine => |b| b.select_lines(), SplitIntoLines => |b| b.split_into_lines(),
            Indent => |b| b.indent(), Outdent => |b| b.outdent(), JoinLines => |b| b.join_lines(),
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
                .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
                .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_mouse_up))
                .on_mouse_move(cx.listener(Self::on_mouse_move))
                .on_scroll(cx.listener(Self::on_scroll))
                .flex()
                .child(div().flex_1().min_w_0().h_full().child(TextArea {
                    editor: cx.entity(),
                }))
                .children(self.minimap(cx)),
        )
        .child(
            div()
                .flex()
                .justify_between()
                .px_3()
                .h(px(24.))
                .bg(rgb(STATUS_BG))
                .text_size(px(12.))
                .line_height(px(24.))
                .text_color(rgb(GUTTER_FG))
                .child(status_left)
                .child(status_right),
        )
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
        self.marked
            .as_ref()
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
        // Enter and Tab arrive as actions; anything else typed is plain text.
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if range_utf16.is_none() && self.marked.is_none() {
            // Plain typing goes to every cursor; IME compositions stay at the primary.
            // Keep an open popup's list up until the new one arrives, so it doesn't flicker.
            let open = self.completion.take();
            self.act(cx, |b| b.type_text(&text));
            // A popup opened with Ctrl+Space keeps its one-char threshold while typing.
            let was_open = open.is_some();
            if is_word_text(&text) && (was_open || crate::settings::get(cx).auto_complete) {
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
        let l = self.layout.as_ref()?;
        let at = self.buffer.utf16_to_char(range_utf16.start);
        let line = self.buffer.line_of(at);
        let (x0, shaped, dl) = l.lines.get(line.checked_sub(l.first_line)?)?;
        let col = at - self.buffer.line_start(line);
        let x = *x0 + shaped.x_for_index(dl.byte_for_char(col));
        let y = l.text_origin.y + l.line_height * (line - l.first_line) as f32;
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
            .or(self.marked.clone())
            .unwrap_or_else(|| b.sel.range())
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
}

fn visible_lines(
    scroll_y: Pixels,
    lh: Pixels,
    viewport_lines: usize,
    total: usize,
) -> (usize, usize) {
    let first = ((scroll_y / lh).floor() as usize).min(total.saturating_sub(1));
    (first, (first + viewport_lines + 1).min(total))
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

/// The completion list as a box under the caret cell at `at` (above it if there is no room
/// below), kept inside `area`.
fn completion_popup(
    c: &CompletionState,
    at: Point<Pixels>,
    lh: Pixels,
    area: Bounds<Pixels>,
    window: &Window,
    out: &mut Prepaint,
) {
    let font_size = window.text_style().font_size.to_pixels(window.rem_size());
    let fg = themed(|s| s.foreground, TEXT_FG);
    let pad = px(6.);
    let rows: Vec<ShapedLine> = c
        .items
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
        rgb(STATUS_BG),
        px(1.),
        rgb(GUTTER_FG),
        gpui::BorderStyle::Solid,
    ));
    out.popup.push(fill(
        Bounds::new(
            point(x + px(1.), y + lh * c.selected as f32),
            size(w - px(2.), lh),
        ),
        themed(|s| s.selection, SELECTION),
    ));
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
        let gutter_w = digit_w + px(28.);
        let text_x = bounds.left() + gutter_w;
        let space_w = digit_w / digits as f32;
        let (cw, text_w) = (space_w / px(1.), (bounds.size.width - gutter_w) / px(1.));

        // Keep the caret on screen after keyboard moves, and highlight what is visible.
        let tab_size = crate::settings::get(cx).tab_size;
        let (spans, mx): (Vec<Vec<Span>>, f32) = self.editor.update(cx, |ed, _| {
            if let Some(line) = ed.buffer.take_edited_line() {
                ed.highlighter.invalidate(line, &ed.buffer);
            }
            let lh_f = lh / px(1.);
            let max = lh_f * ed.buffer.len_lines().saturating_sub(1) as f32;
            // Reveal before the glide steps: a dragged caret was hit-tested in the last frame's view.
            let reveal = ed.autoscroll.take();
            if let Some(kind) = reveal {
                let caret_y = ed.buffer.line_of(ed.buffer.sel.head) as f32 * lh_f;
                ed.scroll
                    .reveal(caret_y, lh_f, bounds.size.height / px(1.), kind);
            }
            let now = ed.epoch.elapsed().as_secs_f64();
            let mut more = ed.scroll.tick(now, max);
            let (first, last) =
                visible_lines(px(ed.scroll.y), lh, viewport_lines, ed.buffer.len_lines());

            // Horizontal limit from the lines in view plus the caret line, as Sublime does.
            let b = &ed.buffer;
            let head_line = b.line_of(b.sel.head);
            let line_cols = |l| {
                let (s, e) = (b.line_start(l), b.line_end(l));
                cols(b.rope().chars_at(s).take(e - s), tab_size)
            };
            let longest = (first..last).chain([head_line]).map(line_cols).max();
            let mx = max_x(longest.unwrap_or(0), cw, text_w);
            if let Some(kind) = reveal {
                let s = b.line_start(head_line);
                let caret_col = cols(b.rope().chars_at(s).take(b.sel.head - s), tab_size);
                ed.hscroll.reveal_x(caret_col as f32 * cw, cw, text_w, kind);
            }
            more |= ed.hscroll.tick(now, mx);
            // Parse at most a frame's worth of lines; the rest draw with stale or background
            // spans if known, else plain (an empty span list), until later frames catch up.
            let mut budget = FRAME_BUDGET;
            let spans = (first..last)
                .map(
                    |l| match ed.highlighter.line_within(&ed.buffer, l, &mut budget) {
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
            (spans, mx)
        });

        let ed = self.editor.read(cx);
        let b = &ed.buffer;
        let total = b.len_lines();
        let (first, last) = visible_lines(px(ed.scroll.y), lh, viewport_lines, total);
        let offset_y = bounds.top() - (px(ed.scroll.y) - lh * first as f32);
        let scroll_x = ed.hscroll.y;

        let (cur_line, _) = b.cursor_pos();
        let sels = b.selections();
        // The bracket at a lone caret and its partner get underlined.
        let pair: Vec<usize> = match sels.as_slice() {
            [s] if s.is_empty() => crate::brackets::matching(b.rope(), s.head)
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
        let focused = ed.focus_handle.is_focused(window);
        // Outline other occurrences of the word at the caret or selection, in view only.
        let word = b.highlight_word();
        let primary = b.sel.range();
        let occurrence = themed(|s| s.selection_border.or(s.selection), SELECTION);
        // Indent guides; blank lines look a bounded distance for their neighbours' indents.
        let (look_from, look_to) = (
            first.saturating_sub(GUIDE_LOOK),
            (last + GUIDE_LOOK).min(total),
        );
        let indents = guide_indents(
            &(look_from..look_to)
                .map(|l| {
                    let s = b.line_start(l);
                    leading_cols(
                        b.rope().chars_at(s).take(b.line_end(l) - s),
                        tab_size,
                        GUIDE_SCAN,
                    )
                })
                .collect::<Vec<_>>(),
        );
        let guide = themed(|s| s.guide, GUTTER_FG).opacity(0.5);

        let mut out = Prepaint {
            text_bounds: Bounds::from_corners(point(text_x, bounds.top()), bounds.bottom_right()),
            bg: vec![],
            gutter: vec![],
            lines: vec![],
            quads: vec![],
            carets: vec![],
            popup: vec![],
            popup_lines: vec![],
        };
        // Top-left of the primary caret's cell, for the completion popup.
        let mut primary_at = None;
        let mut shaped_lines = Vec::with_capacity(last - first);

        for (row, line) in (first..last).enumerate() {
            let y = offset_y + lh * row as f32;
            let ls = b.line_start(line);
            let le = b.line_end(line);
            let window_cols = if le - ls > WINDOW_FROM {
                col_window(scroll_x, cw, text_w)
            } else {
                0..usize::MAX
            };
            let dl = expand_cols(b.rope().chars_at(ls).take(le - ls), tab_size, window_cols);
            // Screen x of the first drawn char.
            let ox = text_x + px(dl.start_col as f32 * cw - scroll_x);
            // Stale spans for an edited line would color the wrong slice of a cut line.
            let line_bytes = b.rope().char_to_byte(le) - b.rope().char_to_byte(ls);
            let row_spans = match &spans[row] {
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

            if line == cur_line && single_caret {
                out.bg.push(fill(
                    Bounds::new(point(bounds.left(), y), size(bounds.size.width, lh)),
                    themed(|s| s.line_highlight, CURRENT_LINE),
                ));
            }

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
            out.gutter
                .push((point(text_x - px(14.) - num_shaped.width, y), num_shaped));

            for col in (0..indents[line - look_from]).step_by(tab_size.max(1)) {
                let x = text_x + px(col as f32 * cw - scroll_x);
                out.quads
                    .push(fill(Bounds::new(point(x, y), size(px(1.), lh)), guide));
            }

            // shortcut: searches the drawn text, so a word cut by a long line's window edge can
            // match as whole; harmless, the window is wider than the view.
            for h in word
                .as_deref()
                .map(|w| word_hits(&dl.text, w))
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

            // Selections on this line.
            for sel in sels.iter().map(|s| s.range()) {
                if sel.is_empty() || sel.start > le || sel.end < ls {
                    continue;
                }
                let s = sel.start.max(ls) - ls;
                let e = sel.end.min(le) - ls;
                let x0 = shaped.x_for_index(dl.byte_for_char(s));
                let mut x1 = shaped.x_for_index(dl.byte_for_char(e));
                if sel.end > le {
                    x1 += space_w; // show the selected newline
                }
                if x1 > x0 {
                    out.quads.push(fill(
                        Bounds::from_corners(point(ox + x0, y), point(ox + x1, y + lh)),
                        themed(|s| s.selection, SELECTION),
                    ));
                }
            }

            for &p in pair.iter().filter(|p| (ls..le).contains(*p)) {
                let x0 = shaped.x_for_index(dl.byte_for_char(p - ls));
                let x1 = shaped.x_for_index(dl.byte_for_char(p - ls + 1));
                out.quads.push(fill(
                    Bounds::from_corners(point(ox + x0, y + lh - px(2.)), point(ox + x1, y + lh)),
                    themed(|s| s.caret, CARET),
                ));
            }

            if line == cur_line {
                let x = shaped.x_for_index(dl.byte_for_char(b.sel.head - ls));
                primary_at = Some(point(ox + x, y));
            }

            if focused {
                for &(_, col) in carets.iter().filter(|c| c.0 == line) {
                    let x = shaped.x_for_index(dl.byte_for_char(col));
                    out.carets.push(fill(
                        Bounds::new(point(ox + x, y), size(px(2.), lh)),
                        themed(|s| s.caret, CARET),
                    ));
                }
            }

            // Underline text being composed by an IME.
            if let Some(m) = &ed.marked
                && m.start <= le
                && m.end >= ls
            {
                let x0 = shaped.x_for_index(dl.byte_for_char(m.start.max(ls) - ls));
                let x1 = shaped.x_for_index(dl.byte_for_char(m.end.min(le) - ls));
                out.quads.push(fill(
                    Bounds::from_corners(
                        point(ox + x0, y + lh - px(2.)),
                        point(ox + x1, y + lh - px(1.)),
                    ),
                    themed(|s| s.foreground, TEXT_FG),
                ));
            }

            out.lines.push((point(ox, y), shaped.clone()));
            shaped_lines.push((ox, shaped, dl));
        }

        if let (Some(c), Some(at), true) = (&ed.completion, primary_at, focused) {
            completion_popup(c, at, lh, out.text_bounds, window, &mut out);
        }

        self.editor.update(cx, |ed, _| {
            ed.layout = Some(Layout {
                text_origin: point(text_x, offset_y),
                line_height: lh,
                first_line: first,
                lines: shaped_lines,
                viewport_lines,
                max_x: mx,
                char_w: cw,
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
                line.paint(origin, lh, gpui::TextAlign::Left, None, window, cx)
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
                line.paint(origin, lh, gpui::TextAlign::Left, None, window, cx)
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
