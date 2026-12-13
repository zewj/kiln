//! The window's root view: owns the open editors, the window title and the pickers.

use crate::buffer::Buffer;
use crate::editor::{ACCENT, BG, Editor, GUTTER_FG, SELECTION, STATUS_BG, TEXT_FG, themed};
use crate::files::list_files;
use crate::palette::{Picker, humanize};
use crate::sidebar::{Sidebar, SidebarEvent};
use crate::tabbar::{TabInfo, tab_bar};
use crate::tabs::Tabs;
use gpui::{
    Action, Bounds, Context, ElementInputHandler, Entity, EntityInputHandler, FocusHandle,
    Focusable, FontWeight, HighlightStyle, PathPromptOptions, Pixels, Point, PromptLevel,
    StyledText, UTF16Selection, Window, actions, canvas, div, prelude::*, px, rgb,
};
use std::{
    ops::Range,
    path::{Path, PathBuf},
};

actions!(
    workspace,
    [
        Open,
        GotoAnything,
        CommandPalette,
        PickerUp,
        PickerDown,
        PickerConfirm,
        PickerClose,
        PickerBackspace,
        ToggleSidebar,
        NewFile,
        CloseTab,
        NextTab,
        PrevTab,
    ]
);

pub fn key_bindings() -> Vec<gpui::KeyBinding> {
    use gpui::KeyBinding as K;
    let (c, p) = (Some("Workspace"), Some("Picker"));
    vec![
        K::new("ctrl-o", Open, c),
        K::new("ctrl-p", GotoAnything, c),
        K::new("ctrl-shift-p", CommandPalette, c),
        K::new("ctrl-k ctrl-b", ToggleSidebar, c),
        K::new("ctrl-n", NewFile, c),
        K::new("ctrl-w", CloseTab, c),
        K::new("ctrl-tab", NextTab, c),
        K::new("ctrl-pagedown", NextTab, c),
        K::new("ctrl-shift-tab", PrevTab, c),
        K::new("ctrl-pageup", PrevTab, c),
        K::new("up", PickerUp, p),
        K::new("down", PickerDown, p),
        K::new("enter", PickerConfirm, p),
        K::new("escape", PickerClose, p),
        K::new("backspace", PickerBackspace, p),
    ]
}

enum PickerKind {
    /// Paths are relative to this folder.
    Files(PathBuf),
    /// Each action with the text of its key binding.
    Commands(Vec<(Box<dyn Action>, String)>),
}

struct Palette {
    picker: Picker,
    kind: PickerKind,
}

pub struct Workspace {
    /// Goto Anything lists files under this folder; fixed for the session.
    root: PathBuf,
    /// Never empty: closing the last tab opens an untitled one.
    tabs: Tabs<Entity<Editor>>,
    sidebar: Entity<Sidebar>,
    show_sidebar: bool,
    palette: Option<Palette>,
    /// Focused while a picker is open, so keys and typed text never reach an editor.
    palette_focus: FocusHandle,
    title: String,
    /// Bumped per Goto Anything, so a slow file listing can't fill a newer picker.
    files_request: u64,
}

impl Workspace {
    pub fn new(path: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let root = path
            .as_deref()
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let palette_focus = cx.focus_handle();
        // Clicking elsewhere (e.g. into the editor) closes the picker.
        cx.on_blur(&palette_focus, window, |this, window, cx| {
            // Blur also fires when the window goes inactive; keep the picker open then.
            if !this.palette_focus.is_focused(window) {
                this.palette = None;
                cx.notify();
            }
        })
        .detach();
        let sidebar = cx.new(|cx| Sidebar::new(root.clone(), cx));
        cx.subscribe_in(
            &sidebar,
            window,
            |this, _, ev: &SidebarEvent, window, cx| match ev {
                SidebarEvent::Open(p) => this.open_path(p.clone(), window, cx),
            },
        )
        .detach();
        // Pick up files changed outside kiln when the window comes back.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.sidebar.update(cx, |s, cx| s.refresh(cx));
            }
        })
        .detach();
        let mut ws = Self {
            sidebar,
            show_sidebar: true,
            root,
            tabs: Tabs::default(),
            palette: None,
            palette_focus,
            title: String::new(),
            files_request: 0,
        };
        let editor = cx.new(|cx| Editor::new(path, cx));
        ws.add(editor, window, cx);
        ws
    }

    fn active_editor(&self) -> &Entity<Editor> {
        self.tabs.active_item().expect("there is always a tab")
    }

    fn add(&mut self, editor: Entity<Editor>, window: &mut Window, cx: &mut Context<Self>) {
        // Redraw (title, later tabs) whenever an editor changes.
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        let i = self.tabs.open(editor, |_| false);
        self.activate(i, window, cx);
    }

    fn activate(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.set_active(i);
        let ed = self.active_editor().clone();
        window.focus(&ed.focus_handle(cx), cx);
        if let Some(p) = ed.read(cx).path().map(Path::to_path_buf) {
            self.sidebar.update(cx, |s, cx| s.reveal(&p, true, cx));
        }
        cx.notify();
    }

    /// Show the editor for `path`, opening the file if no editor has it yet.
    pub fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // shortcut: the same file cannot be open twice as independent buffers (last save would
        // win and lose the other's edits); share one buffer between views once splits exist.
        let key = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let want = key(&path);
        let existing = self
            .tabs
            .position(|e| e.read(cx).path().is_some_and(|p| key(p) == want));
        if let Some(i) = existing {
            return self.activate(i, window, cx);
        }
        match Buffer::open(&path) {
            Ok(b) => {
                let editor = cx.new(|cx| Editor::with_buffer(b, cx));
                self.add(editor, window, cx);
            }
            Err(e) => {
                let msg = format!("Could not open {}: {e}", path.display());
                self.active_editor()
                    .update(cx, |ed, cx| ed.set_status(msg, cx));
            }
        }
    }

    /// Close tab `i`, asking first if it has unsaved changes.
    fn close_tab(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = self.tabs.items().get(i).cloned() else {
            return;
        };
        let (dirty, name) = (ed.read(cx).is_dirty(), ed.read(cx).file_name());
        let confirm = dirty.then(|| {
            let msg = format!("Discard unsaved changes in {name}?");
            window.prompt(PromptLevel::Warning, &msg, None, &["Discard", "Cancel"], cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Some(confirm) = confirm
                && confirm.await != Ok(0)
            {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                // Look it up again: tabs may have moved while the prompt was open.
                if let Some(i) = this.tabs.position(|e| *e == ed) {
                    this.tabs.close(i);
                }
                match this.tabs.active() {
                    Some(i) => this.activate(i, window, cx),
                    None => {
                        let fresh = cx.new(|cx| Editor::new(None, cx));
                        this.add(fresh, window, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let infos: Vec<TabInfo> = self
            .tabs
            .items()
            .iter()
            .map(|e| {
                let e = e.read(cx);
                TabInfo {
                    title: e.file_name().into(),
                    dirty: e.is_dirty(),
                    tooltip: e.path().map(|p| p.display().to_string().into()),
                }
            })
            .collect();
        let (sel, close) = (cx.entity().downgrade(), cx.entity().downgrade());
        tab_bar(
            "tabs",
            infos,
            self.tabs.active(),
            move |i, window, cx| {
                sel.update(cx, |this, cx| this.activate(i, window, cx)).ok();
            },
            move |i, window, cx| {
                close
                    .update(cx, |this, cx| this.close_tab(i, window, cx))
                    .ok();
            },
        )
    }

    fn open(&mut self, _: &Open, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| this.open_path(path, window, cx))
                .ok();
        })
        .detach();
    }

    /// Ask to discard unsaved changes if any editor has them. 0 from the receiver means "discard".
    pub fn ask_close(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        let n = self
            .tabs
            .items()
            .iter()
            .filter(|e| e.read(cx).is_dirty())
            .count();
        let msg = if n > 1 {
            format!("Discard unsaved changes in {n} files?")
        } else {
            "Discard unsaved changes?".into()
        };
        (n > 0).then(|| window.prompt(PromptLevel::Warning, &msg, None, &["Discard", "Cancel"], cx))
    }

    fn show_palette(&mut self, palette: Palette, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = Some(palette);
        window.focus(&self.palette_focus, cx);
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        window.focus(&self.active_editor().focus_handle(cx), cx);
        cx.notify();
    }

    fn goto_anything(&mut self, _: &GotoAnything, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root.clone();
        self.files_request += 1;
        let request = self.files_request;
        self.show_palette(
            Palette {
                picker: Picker::new(vec![]),
                kind: PickerKind::Files(root.clone()),
            },
            window,
            cx,
        );
        let files = cx.background_spawn(async move { list_files(&root, 50_000) });
        cx.spawn(async move |this, cx| {
            let files = files.await;
            this.update(cx, |this, cx| {
                if let Some(p) = &mut this.palette
                    && matches!(p.kind, PickerKind::Files(_))
                    && this.files_request == request
                {
                    let query = p.picker.query().to_string();
                    p.picker = Picker::new(files);
                    p.picker.set_query(&query);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn command_palette(&mut self, _: &CommandPalette, window: &mut Window, cx: &mut Context<Self>) {
        // List what the editor offers, even if a picker has focus right now.
        window.focus(&self.active_editor().focus_handle(cx), cx);
        let mut cmds: Vec<(Box<dyn Action>, String)> = window
            .available_actions(cx)
            .into_iter()
            .filter(|a| !a.name().contains("::Picker") && !a.name().ends_with("CommandPalette"))
            .map(|a| {
                let key = window.keystroke_text_for(&*a, cx);
                let key = if key == a.name() { String::new() } else { key };
                (a, key)
            })
            .collect();
        cmds.sort_by_key(|(a, _)| humanize(a.name()));
        cmds.dedup_by_key(|(a, _)| a.name());
        let palette = Palette {
            picker: Picker::new(cmds.iter().map(|(a, _)| humanize(a.name())).collect()),
            kind: PickerKind::Commands(cmds),
        };
        self.show_palette(palette, window, cx);
    }

    fn edit_query(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut String)) {
        if let Some(p) = &mut self.palette {
            let mut q = p.picker.query().to_string();
            f(&mut q);
            p.picker.set_query(&q);
            cx.notify();
        }
    }

    fn picker_confirm(&mut self, _: &PickerConfirm, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.palette.take() else { return };
        self.close_palette(window, cx);
        let Some(i) = p.picker.confirm() else { return };
        match p.kind {
            PickerKind::Files(root) => self.open_path(root.join(p.picker.item(i)), window, cx),
            // Deferred, and sent to the editor that close_palette just focused.
            PickerKind::Commands(cmds) => window.dispatch_action(cmds[i].0.boxed_clone(), cx),
        }
    }

    fn render_palette(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        const ROWS: usize = 12;
        let p = self.palette.as_ref()?;
        let sel = p.picker.selected();
        let start = sel.saturating_sub(ROWS - 1);
        let hit = HighlightStyle {
            color: Some(rgb(ACCENT).into()),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let rows = p
            .picker
            .matches()
            .iter()
            .enumerate()
            .skip(start)
            .take(ROWS)
            .map(|(n, (i, hits))| {
                let text = p.picker.item(*i).to_string();
                let marks: Vec<_> = text
                    .char_indices()
                    .enumerate()
                    .filter(|(c, _)| hits.contains(c))
                    .map(|(_, (b, ch))| (b..b + ch.len_utf8(), hit))
                    .collect();
                let key = match &p.kind {
                    PickerKind::Commands(c) => c[*i].1.clone(),
                    PickerKind::Files(_) => String::new(),
                };
                div()
                    .flex()
                    .justify_between()
                    .px_2()
                    .when(n == sel, |d| d.bg(themed(|s| s.selection, SELECTION)))
                    .child(StyledText::new(text).with_highlights(marks))
                    .child(div().text_color(rgb(GUTTER_FG)).child(key))
            });
        let query = p.picker.query();
        let prompt = match p.kind {
            PickerKind::Files(_) => "Go to file",
            PickerKind::Commands(_) => "Run a command",
        };
        // Typed text reaches the query through this input handler while the picker has focus.
        let (focus, entity) = (self.palette_focus.clone(), cx.entity());
        let input = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx)
            },
        )
        .absolute()
        .size_full();
        Some(
            div()
                .absolute()
                .top(px(8.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .key_context("Picker")
                        .track_focus(&self.palette_focus)
                        .on_action(cx.listener(Self::picker_confirm))
                        .on_action(cx.listener(|this, _: &PickerClose, window, cx| {
                            this.close_palette(window, cx)
                        }))
                        .on_action(cx.listener(|this, _: &PickerUp, _, cx| {
                            if let Some(p) = &mut this.palette {
                                p.picker.select_prev();
                            }
                            cx.notify();
                        }))
                        .on_action(cx.listener(|this, _: &PickerDown, _, cx| {
                            if let Some(p) = &mut this.palette {
                                p.picker.select_next();
                            }
                            cx.notify();
                        }))
                        .on_action(cx.listener(|this, _: &PickerBackspace, _, cx| {
                            this.edit_query(cx, |q| {
                                q.pop();
                            })
                        }))
                        .w(px(640.))
                        .p_1()
                        .bg(rgb(STATUS_BG))
                        .border_1()
                        .border_color(rgb(GUTTER_FG))
                        .rounded_md()
                        .shadow_lg()
                        .occlude()
                        .child(
                            div()
                                .relative()
                                .px_2()
                                .mb_1()
                                .bg(themed(|s| s.background, BG))
                                .when(query.is_empty(), |d| d.text_color(rgb(GUTTER_FG)))
                                .child(if query.is_empty() {
                                    prompt.to_string()
                                } else {
                                    format!("{query}\u{2502}")
                                })
                                .child(input),
                        )
                        .children(rows)
                        .when(p.picker.matches().is_empty(), |d| {
                            d.child(div().px_2().text_color(rgb(GUTTER_FG)).child("No matches"))
                        }),
                ),
        )
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ed = self.active_editor().read(cx);
        let title = format!(
            "{}{} \u{2014} kiln",
            if ed.is_dirty() { "\u{25CF} " } else { "" },
            ed.file_name()
        );
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }
        div()
            .key_context("Workspace")
            .relative()
            .size_full()
            .font_family("Consolas")
            .text_size(px(15.))
            .line_height(px(22.))
            .text_color(themed(|s| s.foreground, TEXT_FG))
            .on_action(cx.listener(Self::open))
            .on_action(cx.listener(Self::goto_anything))
            .on_action(cx.listener(Self::command_palette))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.show_sidebar = !this.show_sidebar;
                cx.notify();
            }))
            .flex()
            .on_action(cx.listener(|this, _: &NewFile, window, cx| {
                let ed = cx.new(|cx| Editor::new(None, cx));
                this.add(ed, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if let Some(i) = this.tabs.active() {
                    this.close_tab(i, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                this.tabs.next();
                this.activate(this.tabs.active().unwrap_or(0), window, cx);
            }))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| {
                this.tabs.prev();
                this.activate(this.tabs.active().unwrap_or(0), window, cx);
            }))
            .when(self.show_sidebar, |d| d.child(self.sidebar.clone()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(self.render_tabs(cx))
                    .child(div().flex_1().min_h_0().child(self.active_editor().clone())),
            )
            .children(self.render_palette(cx))
    }
}

/// Only plain typed text is taken, for the picker query.
// shortcut: IME compositions and caret placement in the query are ignored; give the query a real
// text field when it needs editing beyond type and backspace.
impl EntityInputHandler for Workspace {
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
        self.edit_query(cx, |q| q.push_str(text));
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
