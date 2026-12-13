//! Sublime-style find/replace panel. Owns only its text fields and toggles; the owner
//! listens for `FindEvent`s and runs `search.rs` against the active buffer.

use crate::editor::ui;
use crate::search::Query;
use gpui::{
    Bounds, Context, ElementInputHandler, EntityInputHandler, EventEmitter, FocusHandle,
    MouseButton, Pixels, Point, SharedString, UTF16Selection, Window, actions, canvas, div,
    prelude::*, px,
};
use std::ops::Range;

actions!(
    findbar,
    [
        FindNext,
        FindPrev,
        FindAllMatches,
        CloseFind,
        ReplaceNext,
        ReplaceAllMatches,
        SwitchField,
        ToggleRegex,
        ToggleCase,
        ToggleWord,
        ToggleInSelection,
        TogglePreserveCase,
        HistoryOlder,
        HistoryNewer,
        FieldBackspace,
        FieldPaste,
        FieldSelectAll,
        FieldDeleteWord,
    ]
);

pub fn key_bindings() -> Vec<gpui::KeyBinding> {
    use gpui::KeyBinding as K;
    let c = Some("FindBar");
    vec![
        K::new("enter", FindNext, c),
        K::new("shift-enter", FindPrev, c),
        K::new("alt-enter", FindAllMatches, c),
        K::new("escape", CloseFind, c),
        K::new("tab", SwitchField, c),
        K::new("ctrl-alt-enter", ReplaceAllMatches, c),
        K::new("ctrl-shift-h", ReplaceNext, c),
        K::new("alt-r", ToggleRegex, c),
        K::new("alt-c", ToggleCase, c),
        K::new("alt-w", ToggleWord, c),
        K::new("alt-s", ToggleInSelection, c),
        K::new("alt-a", TogglePreserveCase, c),
        K::new("up", HistoryOlder, c),
        K::new("down", HistoryNewer, c),
        K::new("backspace", FieldBackspace, c),
        K::new("ctrl-v", FieldPaste, c),
        K::new("ctrl-a", FieldSelectAll, c),
        K::new("ctrl-backspace", FieldDeleteWord, c),
    ]
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Find,
    Replace,
}

pub enum FindEvent {
    QueryChanged(Query),
    Next,
    Prev,
    /// Select every match as a cursor (alt-enter).
    FindAll,
    /// The in-selection toggle changed; on means "scope to the current selections".
    InSelection(bool),
    Replace(String),
    ReplaceAll(String),
    Close,
}

pub struct FindBar {
    find: String,
    replace: String,
    regex: bool,
    case_sensitive: bool,
    whole_word: bool,
    /// Find, find-all and replace-all only look inside the owner's stored selection ranges.
    in_selection: bool,
    /// Replacements take the case pattern (ALL CAPS, Capitalized, lowercase) of each match.
    preserve_case: bool,
    show_replace: bool,
    status: SharedString,
    /// "Wrapped" shows beside the counter while set; `wrap_flash` tells timers apart.
    wrapped: bool,
    wrap_flash: u64,
    find_history: History,
    replace_history: History,
    find_focus: FocusHandle,
    replace_focus: FocusHandle,
    /// Field whose whole text is selected (ctrl-a); the next edit replaces or clears it.
    selected: Option<Field>,
    /// Set by the owner for incremental find (Ctrl+I); only the placeholder shows it.
    pub incremental: bool,
}

impl EventEmitter<FindEvent> for FindBar {}

impl FindBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            find: String::new(),
            replace: String::new(),
            regex: false,
            case_sensitive: false,
            whole_word: false,
            in_selection: false,
            preserve_case: false,
            show_replace: true,
            status: SharedString::default(),
            wrapped: false,
            wrap_flash: 0,
            find_history: History::default(),
            replace_history: History::default(),
            find_focus: cx.focus_handle(),
            replace_focus: cx.focus_handle(),
            selected: None,
            incremental: false,
        }
    }

    /// The current query; the owner also needs `.regex` for `replace_one`/`replace_all`.
    pub fn query(&self) -> Query {
        Query {
            text: self.find.clone(),
            regex: self.regex,
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
        }
    }

    /// Counter text ("3 of 12", "No results", or a regex error; only its last line is shown).
    pub fn set_status(&mut self, text: SharedString, cx: &mut Context<Self>) {
        self.status = status_line(&text).to_string().into();
        cx.notify();
    }

    pub fn in_selection(&self) -> bool {
        self.in_selection
    }

    /// Set by the owner when the bar opens; emits nothing.
    pub fn set_in_selection(&mut self, on: bool, cx: &mut Context<Self>) {
        self.in_selection = on;
        cx.notify();
    }

    pub fn preserve_case(&self) -> bool {
        self.preserve_case
    }

    /// Show "Wrapped" beside the counter for a moment.
    pub fn flash_wrapped(&mut self, cx: &mut Context<Self>) {
        self.wrapped = true;
        self.wrap_flash += 1;
        let flash = self.wrap_flash;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1500))
                .await;
            this.update(cx, |this, cx| {
                if this.wrap_flash == flash {
                    this.wrapped = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Remember the find text (and the replacement, when replacing) in the up/down history.
    pub fn record(&mut self, replacing: bool) {
        self.find_history.push(&self.find);
        if replacing {
            self.replace_history.push(&self.replace);
        }
    }

    /// Up/down in a field: step through that field's history.
    fn walk_history(&mut self, older: bool, window: &Window, cx: &mut Context<Self>) {
        let field = self.focused_field(window);
        let (history, text) = match field {
            Field::Find => (&mut self.find_history, &mut self.find),
            Field::Replace => (&mut self.replace_history, &mut self.replace),
        };
        let Some(next) = (if older {
            history.older(text)
        } else {
            history.newer()
        }) else {
            return;
        };
        *text = next;
        self.selected = None;
        match field {
            Field::Replace => cx.notify(),
            Field::Find => self.query_changed(cx),
        }
    }

    fn emit_recorded(&mut self, ev: FindEvent, cx: &mut Context<Self>) {
        self.record(matches!(
            ev,
            FindEvent::Replace(_) | FindEvent::ReplaceAll(_)
        ));
        cx.emit(ev);
    }

    fn toggle_in_selection(&mut self, cx: &mut Context<Self>) {
        self.in_selection = !self.in_selection;
        cx.emit(FindEvent::InSelection(self.in_selection));
        self.query_changed(cx);
    }

    /// Hiding the replace row while it has focus: the find field takes focus on next render.
    pub fn show_replace(&mut self, on: bool, cx: &mut Context<Self>) {
        self.show_replace = on;
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut gpui::App) {
        window.focus(&self.find_focus, cx);
    }

    /// Prefill from the editor selection; emits `QueryChanged`.
    pub fn set_query_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.find = text.to_string();
        self.selected = None;
        self.find_history.reset();
        self.query_changed(cx);
    }

    fn focused_field(&self, window: &Window) -> Field {
        if self.show_replace && self.replace_focus.is_focused(window) {
            Field::Replace
        } else {
            Field::Find
        }
    }

    fn query_changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(FindEvent::QueryChanged(self.query()));
        cx.notify();
    }

    fn edit_field(&mut self, window: &Window, cx: &mut Context<Self>, f: impl FnOnce(&mut String)) {
        let field = self.focused_field(window);
        let replacing = self.selected.take() == Some(field);
        let (s, history) = match field {
            Field::Replace => (&mut self.replace, &mut self.replace_history),
            Field::Find => (&mut self.find, &mut self.find_history),
        };
        history.reset();
        if replacing {
            s.clear();
        }
        f(s);
        match field {
            Field::Replace => cx.notify(),
            Field::Find => self.query_changed(cx),
        }
    }

    fn toggle(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Self)) {
        f(self);
        self.query_changed(cx);
    }

    fn field(&self, field: Field, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (id, focus, text, placeholder) = match field {
            Field::Find if self.incremental => {
                ("fb-find", &self.find_focus, &self.find, "Incremental Find")
            }
            Field::Find => ("fb-find", &self.find_focus, &self.find, "Find"),
            Field::Replace => ("fb-replace", &self.replace_focus, &self.replace, "Replace"),
        };
        let focused = focus.is_focused(window);
        let selected = focused && self.selected == Some(field) && !text.is_empty();
        // Typed text reaches the field through this input handler while it has focus.
        let (handle, entity) = (focus.clone(), cx.entity());
        let input = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                window.handle_input(&handle, ElementInputHandler::new(bounds, entity), cx)
            },
        )
        .absolute()
        .size_full();
        let shown = if text.is_empty() && !focused {
            div().text_color(ui(|u| u.dim)).child(placeholder)
        } else if selected {
            div()
                .flex()
                .child(div().bg(ui(|u| u.selection)).child(text.to_string()))
        } else {
            // shortcut: caret is always at the end; add caret movement when the field needs editing.
            div().child(format!("{text}{}", if focused { "|" } else { "" }))
        };
        div()
            .id(id)
            .track_focus(focus)
            .relative()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .px_2()
            .border_1()
            .border_color(if focused {
                ui(|u| u.accent)
            } else {
                ui(|u| u.border)
            })
            .child(shown)
            .child(input)
    }
}

fn button(
    id: &'static str,
    label: &'static str,
    on: bool,
    cx: &mut Context<FindBar>,
    f: impl Fn(&mut FindBar, &mut Context<FindBar>) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_2()
        .border_1()
        .border_color(ui(|u| u.border))
        .when(on, |d| d.bg(ui(|u| u.selection)))
        // Keep focus in the field instead of a focus-tracking ancestor.
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(cx.listener(move |this, _, _, cx| f(this, cx)))
        .child(label)
}

/// Entries a field's history keeps.
const HISTORY_LEN: usize = 20;

/// Previous searches (or replacements), most recent first, walked with up/down.
#[derive(Default)]
struct History {
    items: Vec<String>,
    /// Index of the entry shown while walking; `None` when not walking.
    pos: Option<usize>,
    /// What the field held before the walk began; down past the newest entry restores it.
    draft: String,
}

impl History {
    /// Record `s` as the newest entry (empty ones are skipped); ends any walk.
    fn push(&mut self, s: &str) {
        self.reset();
        if s.is_empty() {
            return;
        }
        self.items.retain(|x| x != s);
        self.items.insert(0, s.to_string());
        self.items.truncate(HISTORY_LEN);
    }

    /// The next older entry, or `None` at the oldest; `current` is kept as the draft.
    fn older(&mut self, current: &str) -> Option<String> {
        let next = self.pos.map_or(0, |i| i + 1);
        let item = self.items.get(next)?.clone();
        if self.pos.is_none() {
            self.draft = current.to_string();
        }
        self.pos = Some(next);
        Some(item)
    }

    /// The next newer entry, the draft after the newest, or `None` when not walking.
    fn newer(&mut self) -> Option<String> {
        match self.pos? {
            0 => {
                self.pos = None;
                Some(std::mem::take(&mut self.draft))
            }
            i => {
                self.pos = Some(i - 1);
                Some(self.items[i - 1].clone())
            }
        }
    }

    /// The field was edited by hand: the next walk starts from the newest entry.
    fn reset(&mut self) {
        self.pos = None;
    }
}

/// Regex errors span several lines (pattern, caret, message); the bar has room for the message.
fn status_line(text: &str) -> &str {
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
}

/// Ctrl+Backspace: drop trailing spaces, then the word (or run of punctuation) before them.
fn delete_word(s: &mut String) {
    s.truncate(s.trim_end().len());
    let word = s.chars().next_back().is_some_and(is_word);
    let keep = s
        .char_indices()
        .rev()
        .find(|&(_, c)| c.is_whitespace() || is_word(c) != word)
        .map_or(0, |(i, c)| i + c.len_utf8());
    s.truncate(keep);
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Fields are single-line: keep the clipboard's first line.
fn first_line(text: &str) -> &str {
    text.split('\n').next().unwrap_or("").trim_end_matches('\r')
}

impl Render for FindBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.show_replace && self.replace_focus.is_focused(window) {
            window.focus(&self.find_focus, cx);
        }
        let toggles = div()
            .flex()
            .gap_1()
            .child(button("fb-regex", ".*", self.regex, cx, |t, cx| {
                t.toggle(cx, |t| t.regex = !t.regex)
            }))
            .child(button("fb-case", "Aa", self.case_sensitive, cx, |t, cx| {
                t.toggle(cx, |t| t.case_sensitive = !t.case_sensitive)
            }))
            .child(button(
                "fb-word",
                "\u{201C}ab\u{201D}",
                self.whole_word,
                cx,
                |t, cx| t.toggle(cx, |t| t.whole_word = !t.whole_word),
            ))
            .child(button("fb-sel", "Sel", self.in_selection, cx, |t, cx| {
                t.toggle_in_selection(cx)
            }))
            .child(button("fb-pcase", "AB", self.preserve_case, cx, |t, cx| {
                t.preserve_case = !t.preserve_case;
                cx.notify()
            }));
        let find_row = div()
            .flex()
            .items_center()
            .gap_2()
            .child(toggles)
            .child(self.field(Field::Find, window, cx))
            .child(
                div()
                    .w(px(220.))
                    .flex_none()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .flex()
                    .gap_2()
                    .text_color(ui(|u| u.dim))
                    .when(self.wrapped, |d| {
                        d.child(div().text_color(ui(|u| u.accent)).child("Wrapped"))
                    })
                    .child(self.status.clone()),
            )
            .child(button("fb-find-btn", "Find", false, cx, |t, cx| {
                t.emit_recorded(FindEvent::Next, cx)
            }))
            .child(button("fb-prev-btn", "Prev", false, cx, |t, cx| {
                t.emit_recorded(FindEvent::Prev, cx)
            }))
            .child(button("fb-all-btn", "Find All", false, cx, |t, cx| {
                t.emit_recorded(FindEvent::FindAll, cx)
            }));
        let replace_row = self.show_replace.then(|| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(118.)).flex_none().child("Replace"))
                .child(self.field(Field::Replace, window, cx))
                .child(button("fb-replace-btn", "Replace", false, cx, |t, cx| {
                    t.emit_recorded(FindEvent::Replace(t.replace.clone()), cx)
                }))
                .child(button(
                    "fb-replace-all-btn",
                    "Replace All",
                    false,
                    cx,
                    |t, cx| t.emit_recorded(FindEvent::ReplaceAll(t.replace.clone()), cx),
                ))
        });
        div()
            .key_context("FindBar")
            .on_action(cx.listener(|t, _: &FindNext, _, cx| t.emit_recorded(FindEvent::Next, cx)))
            .on_action(cx.listener(|t, _: &FindPrev, _, cx| t.emit_recorded(FindEvent::Prev, cx)))
            .on_action(
                cx.listener(|t, _: &FindAllMatches, _, cx| t.emit_recorded(FindEvent::FindAll, cx)),
            )
            .on_action(cx.listener(|_, _: &CloseFind, _, cx| cx.emit(FindEvent::Close)))
            .on_action(cx.listener(|this, _: &ReplaceNext, _, cx| {
                this.emit_recorded(FindEvent::Replace(this.replace.clone()), cx)
            }))
            .on_action(cx.listener(|this, _: &ReplaceAllMatches, _, cx| {
                this.emit_recorded(FindEvent::ReplaceAll(this.replace.clone()), cx)
            }))
            .on_action(cx.listener(|this, _: &SwitchField, window, cx| {
                let to = if this.show_replace && this.find_focus.is_focused(window) {
                    &this.replace_focus
                } else {
                    &this.find_focus
                };
                window.focus(to, cx);
                this.selected = None;
                cx.notify();
            }))
            .on_action(
                cx.listener(|this, _: &ToggleRegex, _, cx| this.toggle(cx, |t| t.regex = !t.regex)),
            )
            .on_action(cx.listener(|this, _: &ToggleCase, _, cx| {
                this.toggle(cx, |t| t.case_sensitive = !t.case_sensitive)
            }))
            .on_action(cx.listener(|this, _: &ToggleWord, _, cx| {
                this.toggle(cx, |t| t.whole_word = !t.whole_word)
            }))
            .on_action(
                cx.listener(|this, _: &ToggleInSelection, _, cx| this.toggle_in_selection(cx)),
            )
            .on_action(cx.listener(|this, _: &TogglePreserveCase, _, cx| {
                this.preserve_case = !this.preserve_case;
                cx.notify()
            }))
            .on_action(
                cx.listener(|this, _: &HistoryOlder, window, cx| {
                    this.walk_history(true, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &HistoryNewer, window, cx| {
                this.walk_history(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FieldBackspace, window, cx| {
                this.edit_field(window, cx, |s| {
                    s.pop();
                })
            }))
            .on_action(cx.listener(|this, _: &FieldPaste, window, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    this.edit_field(window, cx, |s| s.push_str(first_line(&text)));
                }
            }))
            .on_action(cx.listener(|this, _: &FieldSelectAll, window, cx| {
                this.selected = Some(this.focused_field(window));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &FieldDeleteWord, window, cx| {
                this.edit_field(window, cx, delete_word)
            }))
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .p_1()
            .bg(ui(|u| u.chrome))
            .border_t_1()
            .border_color(ui(|u| u.border))
            .font_family("Consolas")
            .text_size(px(14.))
            // The bar keeps the fixed dark status colours, so its text can't follow a light theme.
            .text_color(ui(|u| u.fg))
            .child(find_row)
            .children(replace_row)
    }
}

/// Only plain typed text is taken, into whichever field has focus.
// shortcut: IME compositions and caret placement are ignored, like the picker query; give the
// fields a real text input when they need editing beyond type, backspace and paste.
impl EntityInputHandler for FindBar {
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_field(window, cx, |s| s.push_str(text));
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

    #[test]
    fn status_keeps_last_line_of_regex_error() {
        let err = "regex parse error:\n    (\n    ^\nerror: unclosed group\n";
        assert_eq!(status_line(err), "error: unclosed group");
        assert_eq!(status_line("3 of 12"), "3 of 12");
        assert_eq!(status_line(""), "");
    }

    #[test]
    fn delete_word_drops_last_word_and_spaces_before_it() {
        let del = |s: &str| {
            let mut s = s.to_string();
            delete_word(&mut s);
            s
        };
        assert_eq!(del("foo bar"), "foo ");
        assert_eq!(del("foo bar  "), "foo ");
        assert_eq!(del("foo_bar1"), "");
        assert_eq!(del("a.b(("), "a.b");
        assert_eq!(del("caf\u{e9}"), "");
        assert_eq!(del(""), "");
    }

    #[test]
    fn paste_keeps_first_line() {
        assert_eq!(first_line("foo\r\nbar"), "foo");
        assert_eq!(first_line("foo"), "foo");
        assert_eq!(first_line(""), "");
    }

    #[test]
    fn history_dedupes_most_recent_first_and_caps() {
        let mut h = History::default();
        for s in ["a", "b", "", "a"] {
            h.push(s);
        }
        assert_eq!(h.items, vec!["a", "b"]);
        for i in 0..30 {
            h.push(&i.to_string());
        }
        assert_eq!(h.items.len(), HISTORY_LEN);
        assert_eq!(h.items[0], "29");
    }

    #[test]
    fn history_cycles_and_restores_draft() {
        let mut h = History::default();
        h.push("one");
        h.push("two");
        assert_eq!(h.newer(), None);
        assert_eq!(h.older("dra").as_deref(), Some("two"));
        assert_eq!(h.older("two").as_deref(), Some("one"));
        assert_eq!(h.older("one"), None);
        assert_eq!(h.newer().as_deref(), Some("two"));
        assert_eq!(h.newer().as_deref(), Some("dra"));
        assert_eq!(h.newer(), None);
        // Typing ends the walk: the next Up starts from the newest again.
        h.older("x");
        h.reset();
        assert_eq!(h.older("y").as_deref(), Some("two"));
        h.push("one");
        assert_eq!(h.older("").as_deref(), Some("one"));
    }
}
