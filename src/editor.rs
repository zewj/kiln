//! The editor view: draws a Buffer with GPUI and routes input into it.

use crate::buffer::{Buffer, Selection};
use crate::highlight::{Highlighter, Span, THEME};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, GlobalElementId, Hsla, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathPromptOptions, Pixels, Point, PromptLevel,
    ScrollEvent, ShapedLine, SharedString, Style, TextRun, UTF16Selection, Window, actions, div,
    fill, point, prelude::*, px, relative, rgb, size,
};
use std::{ops::Range, path::PathBuf};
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
        Open,
        Save,
        SaveAs,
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
        K::new("ctrl-o", Open, c),
        K::new("ctrl-s", Save, c),
        K::new("ctrl-shift-s", SaveAs, c),
    ]
}

const BG: u32 = 0x1e1f22;
const GUTTER_FG: u32 = 0x6b6f76;
const GUTTER_ACTIVE: u32 = 0xc8ccd4;
const TEXT_FG: u32 = 0xd4d4d4;
const SELECTION: u32 = 0x264f78;
const CURRENT_LINE: u32 = 0x26282d;
const CARET: u32 = 0xaeafad;
const STATUS_BG: u32 = 0x18191c;
const TAB: &str = "    ";
// shortcut: lines are cut at this many chars when drawn, fine while there is no horizontal
// scroll; draw only the visible column range once horizontal scrolling exists.
const MAX_DRAW_CHARS: usize = 1000;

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
fn themed(pick: fn(&ThemeSettings) -> Option<SynColor>, fallback: u32) -> Hsla {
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
    lines: Vec<ShapedLine>,
    viewport_lines: usize,
    bounds: Bounds<Pixels>,
}

pub struct Editor {
    buffer: Buffer,
    focus_handle: FocusHandle,
    scroll_y: Pixels,
    marked: Option<Range<usize>>,
    layout: Option<Layout>,
    autoscroll: bool,
    selecting: bool,
    status: Option<SharedString>,
    title: String,
    highlighter: Highlighter,
    scroll_target: Option<Pixels>,
    last_frame: std::time::Instant,
}

/// Byte offset of char `c` in `s`.
fn byte_of(s: &str, c: usize) -> usize {
    s.char_indices().nth(c).map_or(s.len(), |(b, _)| b)
}

/// Text as drawn: tabs become one space so char/byte offsets stay aligned.
fn display(s: String) -> SharedString {
    if s.contains('\t') {
        s.replace('\t', " ").into()
    } else {
        s.into()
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
        Self {
            highlighter: Highlighter::for_buffer(&buffer),
            buffer,
            focus_handle: cx.focus_handle(),
            scroll_y: px(0.),
            marked: None,
            layout: None,
            autoscroll: true,
            selecting: false,
            status,
            title: String::new(),
            scroll_target: None,
            last_frame: std::time::Instant::now(),
        }
    }

    fn reset_highlighter(&mut self) {
        self.highlighter = Highlighter::for_buffer(&self.buffer);
    }

    pub fn is_dirty(&self) -> bool {
        self.buffer.dirty
    }

    /// Run a buffer edit/move, then scroll to the cursor and redraw.
    fn act(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Buffer)) {
        f(&mut self.buffer);
        self.marked = None;
        self.autoscroll = true;
        self.status = None;
        cx.notify();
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
        let Some(shaped) = l.lines.get(row - l.first_line) else {
            return start;
        };
        let byte = shaped.closest_index_for_x(pos.x - l.text_origin.x);
        start + shaped.text[..byte].chars().count()
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        let at = self.index_for_point(ev.position);
        match ev.click_count {
            2 => self.buffer.select_word_at(at),
            n if n >= 3 => {
                let line = self.buffer.line_of(at);
                let end = (self.buffer.line_end(line) + 1).min(self.buffer.len_chars());
                self.buffer.set_selection(Selection {
                    anchor: self.buffer.line_start(line),
                    head: end,
                });
            }
            _ => {
                self.buffer.move_to(at, ev.modifiers.shift);
                self.selecting = true;
            }
        }
        self.marked = None;
        cx.notify();
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.selecting {
            let at = self.index_for_point(ev.position);
            self.buffer.move_to(at, true);
            // Inside the text area the caret is under the pointer, so only scroll when
            // dragging past an edge; this lets a wheel glide finish during a drag.
            let inside = self
                .layout
                .as_ref()
                .is_some_and(|l| l.bounds.contains(&ev.position));
            self.autoscroll = !inside;
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.selecting = false;
    }

    fn on_scroll(&mut self, ev: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let lh = window.line_height();
        let dy = ev.delta.pixel_delta(lh).y;
        let max = lh * self.buffer.len_lines().saturating_sub(1) as f32;
        if dy == px(0.) {
            return; // e.g. a touchpad gesture ending; must not cancel a glide
        }
        if ev.delta.precise() {
            // Touchpads already send smooth pixel deltas.
            self.scroll_y = (self.scroll_y - dy).clamp(px(0.), max);
            self.scroll_target = None;
        } else {
            // Wheel notches: glide there over the next frames (see prepaint).
            let from = self.scroll_target.unwrap_or_else(|| {
                self.last_frame = std::time::Instant::now(); // only when a glide starts
                self.scroll_y
            });
            self.scroll_target = Some((from - dy).clamp(px(0.), max));
        }
        self.autoscroll = false;
        cx.notify();
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        let text = if self.buffer.sel.is_empty() {
            // Sublime-style: copy the whole line when nothing is selected.
            let line = self.buffer.line_of(self.buffer.sel.head);
            self.buffer.line_text(line) + "\n"
        } else {
            self.buffer.selected_text()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn cut(&mut self, _: &Cut, w: &mut Window, cx: &mut Context<Self>) {
        self.copy(&Copy, w, cx);
        self.act(cx, |b| {
            if b.sel.is_empty() {
                let line = b.line_of(b.sel.head);
                let end = (b.line_end(line) + 1).min(b.len_chars());
                b.set_selection(Selection {
                    anchor: b.line_start(line),
                    head: end,
                });
            }
            b.insert("");
        });
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
            let text = text.replace("\r\n", "\n");
            self.act(cx, |b| b.insert(&text));
        }
    }

    fn open(&mut self, _: &Open, window: &mut Window, cx: &mut Context<Self>) {
        let confirm = self.confirm_discard(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Some(confirm) = confirm
                && confirm.await != Ok(0)
            {
                return;
            }
            let Ok(paths) = cx.update(|_, cx| {
                cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: None,
                })
            }) else {
                return;
            };
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update(cx, |this, cx| {
                match Buffer::open(&path) {
                    Ok(b) => {
                        this.buffer = b;
                        this.reset_highlighter();
                        this.scroll_y = px(0.);
                        this.marked = None;
                        this.status = None;
                    }
                    Err(e) => {
                        this.status = Some(format!("Could not open {}: {e}", path.display()).into())
                    }
                }
                this.autoscroll = true;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// If there are unsaved changes, ask before throwing them away.
    /// Returns a receiver where 0 means "discard".
    fn confirm_discard(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        self.buffer.dirty.then(|| {
            window.prompt(
                PromptLevel::Warning,
                "Discard unsaved changes?",
                None,
                &["Discard", "Cancel"],
                cx,
            )
        })
    }

    pub fn ask_close(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        self.confirm_discard(window, cx)
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.buffer.path.is_none() {
            return self.save_as(&SaveAs, window, cx);
        }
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
            this.update(cx, |this, cx| {
                let result = this.buffer.save_as(&path);
                this.reset_highlighter(); // the new extension may mean a new language
                this.report_save(result, cx);
            })
            .ok();
        })
        .detach();
    }

    fn report_save(&mut self, result: std::io::Result<()>, cx: &mut Context<Self>) {
        self.status = Some(match result {
            Ok(()) => "Saved".into(),
            Err(e) => format!("Save failed: {e}").into(),
        });
        cx.notify();
    }

    fn file_name(&self) -> String {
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = format!(
            "{}{} \u{2014} kiln",
            if self.buffer.dirty { "\u{25CF} " } else { "" },
            self.file_name()
        );
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }
        let (line, col) = self.buffer.cursor_pos();
        let status_left = self.status.clone().unwrap_or_else(|| {
            let sel = self.buffer.sel.range().len();
            if sel > 0 {
                format!("Ln {}, Col {} ({sel} selected)", line + 1, col + 1).into()
            } else {
                format!("Ln {}, Col {}", line + 1, col + 1).into()
            }
        });
        let status_right = format!("{}   UTF-8", if self.buffer.crlf { "CRLF" } else { "LF" });

        let el = div()
            .key_context("Editor")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(themed(|s| s.background, BG))
            .text_color(themed(|s| s.foreground, TEXT_FG))
            .font_family("Consolas")
            .text_size(px(15.))
            .line_height(px(22.))
            .on_action(cx.listener(|this, _: &Backspace, _, cx| this.act(cx, Buffer::backspace)))
            .on_action(cx.listener(|this, _: &Delete, _, cx| this.act(cx, Buffer::delete_forward)))
            .on_action(cx.listener(|this, _: &Newline, _, cx| this.act(cx, Buffer::newline)))
            .on_action(cx.listener(|this, _: &Tab, _, cx| this.act(cx, |b| b.insert(TAB))))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.act(cx, Buffer::select_all)))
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
            .on_action(cx.listener(Self::open))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_as));
        let el = movement!(el, cx,
            Left => |b| b.left(false), Right => |b| b.right(false),
            SelectLeft => |b| b.left(true), SelectRight => |b| b.right(true),
            Up => |b| b.vertical(-1, false), Down => |b| b.vertical(1, false),
            SelectUp => |b| b.vertical(-1, true), SelectDown => |b| b.vertical(1, true),
            WordLeft => |b| b.word_left(false), WordRight => |b| b.word_right(false),
            SelectWordLeft => |b| b.word_left(true), SelectWordRight => |b| b.word_right(true),
            Home => |b| b.home(false), End => |b| b.end(false),
            SelectHome => |b| b.home(true), SelectEnd => |b| b.end(true),
            DocStart => |b| b.doc_start(false), DocEnd => |b| b.doc_end(false),
            SelectDocStart => |b| b.doc_start(true), SelectDocEnd => |b| b.doc_end(true),
        );

        el.child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .cursor(CursorStyle::IBeam)
                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
                .on_mouse_move(cx.listener(Self::on_mouse_move))
                .on_scroll(cx.listener(Self::on_scroll))
                .child(TextArea {
                    editor: cx.entity(),
                }),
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
        let range = self.input_range(range_utf16);
        // Enter and Tab arrive as actions; anything else typed is plain text.
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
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
        self.autoscroll = true;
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
        let shaped = l.lines.get(line.checked_sub(l.first_line)?)?;
        let col = at - self.buffer.line_start(line);
        let x = l.text_origin.x + shaped.x_for_index(byte_of(&shaped.text, col));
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
    gutter: Vec<(Point<Pixels>, ShapedLine)>,
    lines: Vec<(Point<Pixels>, ShapedLine)>,
    quads: Vec<gpui::PaintQuad>,
    caret: Option<gpui::PaintQuad>,
}

/// Scroll position that brings a caret line at `caret_y` into a view starting at `top`,
/// or None if it is already visible.
fn caret_fit(caret_y: f32, lh: f32, top: f32, height: f32) -> Option<f32> {
    if caret_y < top {
        Some(caret_y)
    } else if caret_y + lh > top + height {
        Some(caret_y + lh - height)
    } else {
        None
    }
}

/// One frame of eased scrolling from `cur` toward `target`; `dt` in seconds.
fn scroll_step(cur: f32, target: f32, dt: f32) -> f32 {
    const TAU: f32 = 0.06; // seconds to cover ~63% of the remaining distance
    let next = target - (target - cur) * (-dt / TAU).exp();
    if (target - next).abs() < 0.5 {
        target
    } else {
        next
    }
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

        // Keep the caret on screen after keyboard moves, and highlight what is visible.
        let spans: Vec<Vec<Span>> = self.editor.update(cx, |ed, _| {
            if let Some(line) = ed.buffer.take_edited_line() {
                ed.highlighter.invalidate(line);
            }
            let max = lh * ed.buffer.len_lines().saturating_sub(1) as f32;
            if let Some(target) = ed.scroll_target.map(|t| t.clamp(px(0.), max)) {
                let now = std::time::Instant::now();
                let dt = now.duration_since(ed.last_frame).as_secs_f32();
                ed.last_frame = now;
                ed.scroll_y = px(scroll_step(ed.scroll_y / px(1.), target / px(1.), dt));
                if ed.scroll_y == target {
                    ed.scroll_target = None;
                } else {
                    let e = self.editor.clone();
                    window.on_next_frame(move |_, cx| e.update(cx, |_, cx| cx.notify()));
                }
            }
            if ed.autoscroll {
                ed.autoscroll = false;
                // Judge against where a wheel glide will end, so it can't carry the caret away.
                let caret_y = ed.buffer.line_of(ed.buffer.sel.head) as f32 * (lh / px(1.));
                let dest = ed.scroll_target.unwrap_or(ed.scroll_y) / px(1.);
                if let Some(y) = caret_fit(caret_y, lh / px(1.), dest, bounds.size.height / px(1.))
                {
                    ed.scroll_y = px(y); // caret moves scroll instantly
                    ed.scroll_target = None;
                }
            }
            ed.scroll_y = ed.scroll_y.clamp(px(0.), max);
            let (first, last) =
                visible_lines(ed.scroll_y, lh, viewport_lines, ed.buffer.len_lines());
            (first..last)
                .map(|l| ed.highlighter.line(&ed.buffer, l).to_vec())
                .collect()
        });

        let ed = self.editor.read(cx);
        let b = &ed.buffer;
        let total = b.len_lines();
        let (first, last) = visible_lines(ed.scroll_y, lh, viewport_lines, total);
        let offset_y = bounds.top() - (ed.scroll_y - lh * first as f32);

        let ts = window.text_system().clone();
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

        let (cur_line, _) = b.cursor_pos();
        let sel = b.sel.range();
        let focused = ed.focus_handle.is_focused(window);

        let mut out = Prepaint {
            gutter: vec![],
            lines: vec![],
            quads: vec![],
            caret: None,
        };
        let mut shaped_lines = Vec::with_capacity(last - first);

        for (row, line) in (first..last).enumerate() {
            let y = offset_y + lh * row as f32;
            let text = display(b.line_prefix(line, MAX_DRAW_CHARS));
            let shaped = ts.shape_line(
                text.clone(),
                font_size,
                &runs_for(&spans[row], text.len(), window),
                None,
            );

            if line == cur_line && sel.is_empty() {
                out.quads.push(fill(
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

            // Selection on this line.
            let ls = b.line_start(line);
            let le = b.line_end(line);
            if !sel.is_empty() && sel.start <= le && sel.end >= ls {
                let s = sel.start.max(ls) - ls;
                let e = sel.end.min(le) - ls;
                let x0 = shaped.x_for_index(byte_of(&text, s));
                let mut x1 = shaped.x_for_index(byte_of(&text, e));
                if sel.end > le {
                    x1 += space_w; // show the selected newline
                }
                if x1 > x0 {
                    out.quads.push(fill(
                        Bounds::from_corners(point(text_x + x0, y), point(text_x + x1, y + lh)),
                        themed(|s| s.selection, SELECTION),
                    ));
                }
            }

            if focused && line == cur_line {
                let col = b.sel.head - ls;
                let x = shaped.x_for_index(byte_of(&text, col));
                out.caret = Some(fill(
                    Bounds::new(point(text_x + x, y), size(px(2.), lh)),
                    themed(|s| s.caret, CARET),
                ));
            }

            // Underline text being composed by an IME.
            if let Some(m) = &ed.marked
                && m.start <= le
                && m.end >= ls
            {
                let x0 = shaped.x_for_index(byte_of(&text, m.start.max(ls) - ls));
                let x1 = shaped.x_for_index(byte_of(&text, m.end.min(le) - ls));
                out.quads.push(fill(
                    Bounds::from_corners(
                        point(text_x + x0, y + lh - px(2.)),
                        point(text_x + x1, y + lh - px(1.)),
                    ),
                    themed(|s| s.foreground, TEXT_FG),
                ));
            }

            out.lines.push((point(text_x, y), shaped.clone()));
            shaped_lines.push(shaped);
        }

        self.editor.update(cx, |ed, _| {
            ed.layout = Some(Layout {
                text_origin: point(text_x, offset_y),
                line_height: lh,
                first_line: first,
                lines: shaped_lines,
                viewport_lines,
                bounds,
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
            for q in p.quads.drain(..) {
                window.paint_quad(q);
            }
            for (origin, line) in p.gutter.drain(..).chain(p.lines.drain(..)) {
                line.paint(origin, lh, gpui::TextAlign::Left, None, window, cx)
                    .ok();
            }
            if let Some(c) = p.caret.take() {
                window.paint_quad(c);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scroll_step_moves_partway_without_overshoot() {
        let y = scroll_step(0., 100., 0.016);
        assert!(y > 0. && y < 100.);
        assert!(scroll_step(100., 0., 0.016) < 100.);
    }

    #[test]
    fn test_caret_fit_only_moves_when_caret_hidden() {
        assert_eq!(caret_fit(100., 20., 50., 200.), None);
        assert_eq!(caret_fit(30., 20., 50., 200.), Some(30.));
        assert_eq!(caret_fit(300., 20., 50., 200.), Some(120.));
    }

    #[test]
    fn test_scroll_step_snaps_when_close_or_slow_frame() {
        assert_eq!(scroll_step(99.8, 100., 0.016), 100.);
        assert_eq!(scroll_step(0., 100., 5.0), 100.);
    }
}
