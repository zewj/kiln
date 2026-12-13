//! kiln's log, and the Console panel (ctrl+`) that shows it and runs Lua typed into it.
//!
//! Anything may `log`: plugin errors, language servers, settings. The panel takes new lines on
//! its next tick.

use crate::editor::{BG, SELECTION, TEXT_FG, themed, ui};
use gpui::{
    Bounds, Context, ElementInputHandler, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    Pixels, Point, ScrollStrategy, UTF16Selection, UniformListScrollHandle, Window, actions,
    canvas, div, prelude::*, px, uniform_list,
};
use std::{
    collections::VecDeque,
    ops::Range,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

actions!(
    console,
    [
        ToggleConsole,
        ConsoleRun,
        ConsoleUp,
        ConsoleDown,
        ConsoleBackspace,
        ConsoleClose
    ]
);

/// Lines the log keeps.
const KEEP: usize = 2_000;
/// Bytes a logged line keeps.
const LINE_BYTES: usize = 64 << 10;
/// Panel height in lines, the input line included.
const PANEL_LINES: f32 = 11.;

static LOG: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// Lines ever logged, so the panel can tell it is behind.
static LOGGED: AtomicU64 = AtomicU64::new(0);

/// Add `msg` to kiln's log, one entry per line.
pub fn log(msg: impl AsRef<str>) {
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    for line in msg.as_ref().lines() {
        push(&mut log, capped(line), KEEP);
        LOGGED.fetch_add(1, Ordering::Relaxed);
    }
}

/// `line`, cut to at most `LINE_BYTES` (on a char boundary, ending in "…"): the panel lays
/// out each shown line whole.
fn capped(line: &str) -> String {
    if line.len() <= LINE_BYTES {
        return line.to_string();
    }
    let mut end = LINE_BYTES - '…'.len_utf8();
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &line[..end])
}

fn push(log: &mut VecDeque<String>, line: String, keep: usize) {
    if log.len() >= keep {
        log.pop_front();
    }
    log.push_back(line);
}

fn lines() -> Vec<String> {
    let log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    log.iter().cloned().collect()
}

/// The commands run so far, for Up/Down in the input line.
#[derive(Default)]
struct Recall {
    items: Vec<String>,
    /// Where Up/Down are, `None` past the newest (the line being typed).
    at: Option<usize>,
}

impl Recall {
    fn push(&mut self, cmd: &str) {
        if self.items.last().is_none_or(|l| l != cmd) {
            self.items.push(cmd.to_string());
        }
        self.at = None;
    }

    fn up(&mut self) -> Option<&str> {
        let i = self.at.unwrap_or(self.items.len()).checked_sub(1)?;
        self.at = Some(i);
        Some(&self.items[i])
    }

    /// The next newer command, or "" past the newest.
    fn down(&mut self) -> Option<&str> {
        let i = self.at? + 1;
        if i >= self.items.len() {
            self.at = None;
            return Some("");
        }
        self.at = Some(i);
        Some(&self.items[i])
    }
}

pub enum ConsoleEvent {
    /// Enter in the input line: run this Lua.
    Run(String),
    /// Escape: hide the panel.
    Close,
}

pub struct Console {
    focus: FocusHandle,
    input: String,
    recall: Recall,
    scroll: UniformListScrollHandle,
    lines: Vec<String>,
    /// `LOGGED` when `lines` was taken.
    seen: u64,
}

impl EventEmitter<ConsoleEvent> for Console {}

impl Focusable for Console {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Console {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // Pick up new log lines a few times a second; cheap when nothing came.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if this.update(cx, |c, cx| c.refresh(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            input: String::new(),
            recall: Recall::default(),
            scroll: UniformListScrollHandle::new(),
            lines: lines(),
            seen: LOGGED.load(Ordering::Relaxed),
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let now = LOGGED.load(Ordering::Relaxed);
        if now != self.seen {
            self.seen = now;
            self.lines = lines();
            self.scroll
                .scroll_to_item(self.lines.len().saturating_sub(1), ScrollStrategy::Bottom);
            cx.notify();
        }
    }

    fn run(&mut self, _: &ConsoleRun, _: &mut Window, cx: &mut Context<Self>) {
        let src = std::mem::take(&mut self.input);
        if src.trim().is_empty() {
            return;
        }
        self.recall.push(&src);
        log(format!("> {src}"));
        cx.emit(ConsoleEvent::Run(src));
        self.refresh(cx);
        cx.notify();
    }

    fn recall(&mut self, up: bool, cx: &mut Context<Self>) {
        let line = if up {
            self.recall.up()
        } else {
            self.recall.down()
        };
        if let Some(line) = line {
            self.input = line.to_string();
            cx.notify();
        }
    }
}

impl Render for Console {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = crate::settings::get(cx);
        let (font, lh) = (s.font_family.clone(), s.line_height);
        let focused = self.focus.is_focused(window);
        let (focus, entity) = (self.focus.clone(), cx.entity());
        let input = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx)
            },
        )
        .absolute()
        .size_full();
        div()
            .id("console")
            .key_context("Console")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::run))
            .on_action(cx.listener(|this, _: &ConsoleUp, _, cx| this.recall(true, cx)))
            .on_action(cx.listener(|this, _: &ConsoleDown, _, cx| this.recall(false, cx)))
            .on_action(cx.listener(|this, _: &ConsoleBackspace, _, cx| {
                this.input.pop();
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &ConsoleClose, _, cx| cx.emit(ConsoleEvent::Close)))
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus, cx);
            }))
            .flex_none()
            .flex()
            .flex_col()
            .h(px(lh * PANEL_LINES + 8.))
            .w_full()
            .py_1()
            .border_t_1()
            .border_color(ui(|u| u.border))
            .bg(themed(|s| s.background, BG))
            .text_color(themed(|s| s.foreground, TEXT_FG))
            .font_family(font)
            .child(
                uniform_list(
                    "console-log",
                    self.lines.len(),
                    cx.processor(move |this, range: Range<usize>, _, _| {
                        range
                            .filter_map(|i| {
                                let line = this.lines.get(i)?;
                                Some(
                                    div()
                                        .h(px(lh))
                                        .px_2()
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .child(line.clone()),
                                )
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .w_full()
                .track_scroll(&self.scroll),
            )
            .child(
                div()
                    .relative()
                    .h(px(lh))
                    .px_2()
                    .flex()
                    .border_t_1()
                    .border_color(ui(|u| u.border))
                    .when(focused, |d| d.bg(themed(|s| s.selection, SELECTION)))
                    .child(div().text_color(ui(|u| u.dim)).child("> "))
                    .child(if focused {
                        format!("{}\u{2502}", self.input)
                    } else if self.input.is_empty() {
                        "Lua (ctrl+` to type here)".to_string()
                    } else {
                        self.input.clone()
                    })
                    .child(input),
            )
    }
}

/// Only plain typed text is taken, as in the pickers.
impl EntityInputHandler for Console {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input.extend(text.chars().filter(|c| !c.is_control()));
        self.recall.at = None;
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review 7: a line is kept whole however long it is; the panel lays out each shown line
    /// in full, so one huge value printed from the console (`("x"):rep(3e7)`) stalls the UI.
    #[test]
    fn review7_log_bounds_each_line() {
        log(format!("review7-huge {}", "x".repeat(4 << 20)));
        let long = lines()
            .into_iter()
            .filter(|l| l.starts_with("review7-huge"));
        for l in long {
            assert!(l.len() <= 64 << 10, "kept a {} byte line", l.len());
        }
    }

    #[test]
    fn log_ring_drops_the_oldest() {
        let mut log = VecDeque::new();
        for i in 0..5 {
            push(&mut log, i.to_string(), 3);
        }
        assert_eq!(log, ["2", "3", "4"]);
    }

    #[test]
    fn log_splits_lines() {
        let before = LOGGED.load(Ordering::Relaxed);
        log("console test one\nconsole test two");
        assert!(LOGGED.load(Ordering::Relaxed) >= before + 2);
        let all = lines();
        let i = all.iter().position(|l| l == "console test one").unwrap();
        assert_eq!(all[i + 1], "console test two");
    }

    #[test]
    fn recall_walks_back_and_forth() {
        let mut r = Recall::default();
        assert_eq!(r.up(), None);
        assert_eq!(r.down(), None);
        r.push("a");
        r.push("b");
        r.push("b");
        assert_eq!(r.up(), Some("b"));
        assert_eq!(r.up(), Some("a"));
        assert_eq!(r.up(), None);
        assert_eq!(r.down(), Some("b"));
        assert_eq!(r.down(), Some(""));
        assert_eq!(r.down(), None);
        assert_eq!(r.up(), Some("b"));
    }
}
