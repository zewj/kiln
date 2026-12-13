//! File tree side panel.

use crate::editor::ui;
use crate::git::{self, Mark};
use crate::project::{Excludes, Roots};
use crate::tree::FileTree;
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, KeyBinding, MouseButton, MouseDownEvent,
    Pixels, Point, ScrollStrategy, SharedString, UniformListScrollHandle, Window, actions, div,
    prelude::*, px, uniform_list,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

actions!(sidebar, [SelectNext, SelectPrev, Confirm, Expand, Collapse]);

pub fn key_bindings() -> Vec<KeyBinding> {
    let c = Some("Sidebar");
    vec![
        KeyBinding::new("down", SelectNext, c),
        KeyBinding::new("up", SelectPrev, c),
        KeyBinding::new("enter", Confirm, c),
        KeyBinding::new("right", Expand, c),
        KeyBinding::new("left", Collapse, c),
    ]
}

pub enum SidebarEvent {
    Open(PathBuf),
    /// Right-click on a row (or the title, for the root folder) at this window position.
    Menu(Target, Point<Pixels>),
}

/// What a context menu acts on.
#[derive(Clone)]
pub struct Target {
    pub path: PathBuf,
    pub is_dir: bool,
    /// A root folder of the tree: no Rename or Delete.
    pub is_root: bool,
}

pub struct Sidebar {
    tree: FileTree,
    title: SharedString,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    /// Each root folder that is in a git repository, with its status.
    git: Vec<(PathBuf, Arc<git::Status>)>,
    git_sync: git::Sync,
    /// `show_git_status` as last drawn, to notice it change.
    git_on: bool,
}

/// Coalesces a burst of saves and tree changes into one git run.
const GIT_DELAY: Duration = Duration::from_millis(500);

pub const WIDTH: f32 = 240.;
const ROW_H: f32 = 22.;
const INDENT: f32 = 12.;

/// The folder's name, or the whole path for a drive root.
fn title(root: &Path) -> SharedString {
    root.file_name()
        .map_or_else(
            || root.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
        .into()
}

impl Sidebar {
    pub fn new(root: impl Into<PathBuf>, cx: &mut Context<Self>) -> Self {
        let root = root.into();
        let ex = Excludes::from_settings(crate::settings::get(cx));
        let mut s = Self {
            title: title(&root),
            tree: FileTree::with_roots(Roots::single(root, ex)),
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            git: vec![],
            git_sync: git::Sync::default(),
            git_on: crate::settings::get(cx).show_git_status,
        };
        s.git_refresh(cx);
        s
    }

    /// Re-reads git status off the UI thread, debounced; one git run at a time.
    pub fn git_refresh(&mut self, cx: &mut Context<Self>) {
        if !crate::settings::get(cx).show_git_status || !self.git_sync.request() {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(GIT_DELAY).await;
            let Ok(Some((roots, generation))) = this.update(cx, |s, cx| {
                if !crate::settings::get(cx).show_git_status {
                    s.git_sync.cancel();
                    return None;
                }
                let roots: Vec<PathBuf> = s.tree.roots().map(Path::to_path_buf).collect();
                Some((roots, s.git_sync.start()))
            }) else {
                return;
            };
            let found = cx
                .background_spawn(async move {
                    roots
                        .into_iter()
                        .filter_map(|r| Some((git::query(&r).map(Arc::new)?, r)))
                        .map(|(st, r)| (r, st))
                        .collect()
                })
                .await;
            crate::timings::mark("git status read");
            this.update(cx, |s, cx| {
                let (fresh, again) = s.git_sync.finish(generation);
                if fresh {
                    s.set_git(found, cx);
                }
                if again {
                    s.git_refresh(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Replaces the git status, and the status bar labels with it.
    fn set_git(&mut self, git: Vec<(PathBuf, Arc<git::Status>)>, cx: &mut Context<Self>) {
        for (root, _) in &self.git {
            git::publish(root, None, cx);
        }
        for (root, st) in &git {
            git::publish(root, Some(st.label().into()), cx);
        }
        self.git = git;
        cx.notify();
        // The status bar is in the editors, which a hidden sidebar's notify doesn't redraw.
        cx.refresh_windows();
    }

    /// The git mark for a row's path: no allocation, a few hash lookups.
    fn git_mark(&self, path: &Path) -> Option<Mark> {
        if !self.git_on {
            return None;
        }
        self.git
            .iter()
            .find_map(|(root, st)| st.mark(path.strip_prefix(root).ok()?))
    }

    /// Shows `roots` under the heading `name` (None: the first root's folder name). `keep`:
    /// keep open folders and the selection (new excludes, an added folder); else all closed.
    pub fn set_roots(
        &mut self,
        roots: Roots,
        name: Option<String>,
        keep: bool,
        cx: &mut Context<Self>,
    ) {
        self.title = match name {
            Some(n) => n.into(),
            None => roots
                .0
                .first()
                .map_or_else(SharedString::default, |r| title(&r.path)),
        };
        if keep {
            self.tree.set_roots(roots);
        } else {
            self.tree = FileTree::with_roots(roots);
            self.scroll = UniformListScrollHandle::new();
        }
        // Maybe other folders: a run already under way is for the old ones. The old marks
        // stay until the new run, so a settings reload doesn't flicker.
        self.git_sync.reset();
        self.git_refresh(cx);
        cx.notify();
    }

    /// Closes every folder.
    pub fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.tree.collapse_all();
        self.scroll_to_selected(cx);
    }

    /// Selects `path` and scrolls to it. `expand`: open collapsed ancestors (a newly opened
    /// file); otherwise a row not visible now only clears the highlight (a tab switch).
    pub fn reveal(&mut self, path: &Path, expand: bool, cx: &mut Context<Self>) {
        self.tree.reveal(path, expand);
        self.scroll_to_selected(cx);
    }

    /// Drops the highlight, e.g. when the active tab has no file.
    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.tree.clear_selection();
        cx.notify();
    }

    /// Re-reads the tree from disk.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.tree.refresh();
        self.git_refresh(cx);
        cx.notify();
    }

    /// `from` was renamed to `to`: re-reads, keeping its open folders and the selection.
    pub fn renamed(&mut self, from: &Path, to: &Path, cx: &mut Context<Self>) {
        self.tree.renamed(from, to);
        self.git_refresh(cx);
        self.scroll_to_selected(cx);
    }

    /// Re-reads after a delete; a deleted selection moves to the row now in its place.
    pub fn refresh_after_delete(&mut self, cx: &mut Context<Self>) {
        let was = self.tree.selected();
        self.tree.refresh();
        if let (None, Some(i)) = (self.tree.selected(), was) {
            self.tree
                .select(i.min(self.tree.rows().len().saturating_sub(1)));
        }
        self.git_refresh(cx);
        self.scroll_to_selected(cx);
    }

    fn scroll_to_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.tree.selected() {
            self.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Folder: expand/collapse. File: emit `Open`.
    fn activate(&mut self, i: usize, cx: &mut Context<Self>) {
        self.tree.select(i);
        if let Some(path) = self.tree.toggle(i) {
            cx.emit(SidebarEvent::Open(path));
        }
        self.scroll_to_selected(cx);
    }

    /// Toggles the selected row only if it is a folder whose expanded state equals `expanded`.
    fn toggle_dir_if(&mut self, expanded: bool, cx: &mut Context<Self>) {
        let Some(i) = self.tree.selected() else {
            return;
        };
        let row = &self.tree.rows()[i];
        if row.is_dir && row.expanded == expanded {
            self.activate(i, cx);
        }
    }
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Focusable for Sidebar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Sidebar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = ui(|u| u.chrome);
        let fg = ui(|u| u.fg);
        let dim = ui(|u| u.dim);
        let selection = ui(|u| u.selection);
        let hover = ui(|u| u.hover);
        let git_on = crate::settings::get(cx).show_git_status;
        if git_on != self.git_on {
            self.git_on = git_on;
            if git_on {
                self.git_refresh(cx);
            } else {
                self.git_sync.reset();
                for (root, _) in self.git.drain(..) {
                    git::publish(&root, None, cx);
                }
            }
        }

        div()
            .key_context("Sidebar")
            .track_focus(&self.focus_handle)
            .w(px(WIDTH))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(bg)
            .text_color(fg)
            .font_family("Consolas")
            .text_size(px(14.))
            .line_height(px(ROW_H))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.tree.select_next();
                this.scroll_to_selected(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                this.tree.select_prev();
                this.scroll_to_selected(cx);
            }))
            .on_action(cx.listener(|this, _: &Confirm, _, cx| {
                if let Some(i) = this.tree.selected() {
                    this.activate(i, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Expand, _, cx| this.toggle_dir_if(false, cx)))
            .on_action(cx.listener(|this, _: &Collapse, _, cx| this.toggle_dir_if(true, cx)))
            .child(
                div()
                    .px_2()
                    .h(px(ROW_H + 6.))
                    .flex()
                    .items_center()
                    .text_color(dim)
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                            window.prevent_default(); // keep focus off the sidebar
                            let target = Target {
                                path: this.tree.root().to_path_buf(),
                                is_dir: true,
                                is_root: true,
                            };
                            cx.emit(SidebarEvent::Menu(target, ev.position));
                        }),
                    )
                    .child(self.title.clone()),
            )
            .child(
                uniform_list(
                    "sidebar-rows",
                    self.tree.rows().len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let selected = this.tree.selected();
                        range
                            .map(|i| {
                                let row = &this.tree.rows()[i];
                                let mark = this.git_mark(&row.path);
                                let dot = match mark {
                                    Some(Mark::Changed) => Some(dim.opacity(0.7)),
                                    Some(m) => git::color(m).map(|c| gpui::rgb(c).into()),
                                    None => None,
                                };
                                let chevron = match (row.is_dir, row.expanded) {
                                    (false, _) => " ",
                                    (true, false) => "\u{25B8}",
                                    (true, true) => "\u{25BE}",
                                };
                                div()
                                    .id(i)
                                    .h(px(ROW_H))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .pl(px(8. + INDENT * row.depth as f32))
                                    .pr_2()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .cursor_pointer()
                                    .when(selected == Some(i), |d| d.bg(selection))
                                    .when(selected != Some(i), |d| d.hover(|s| s.bg(hover)))
                                    .on_click({
                                        // a refresh between render and click can shift rows
                                        let path = row.path.clone();
                                        cx.listener(move |this, _, window, cx| {
                                            window.focus(&this.focus_handle, cx);
                                            if let Some(i) = this.tree.index_of(&path) {
                                                this.activate(i, cx);
                                            }
                                        })
                                    })
                                    .on_mouse_down(MouseButton::Right, {
                                        let (path, is_dir, is_root) =
                                            (row.path.clone(), row.is_dir, row.is_root);
                                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                            // the menu takes focus, not the sidebar
                                            window.prevent_default();
                                            if let Some(i) = this.tree.index_of(&path) {
                                                this.tree.select(i);
                                                cx.notify();
                                            }
                                            let target = Target {
                                                path: path.clone(),
                                                is_dir,
                                                is_root,
                                            };
                                            cx.emit(SidebarEvent::Menu(target, ev.position));
                                        })
                                    })
                                    .child(div().w(px(10.)).text_color(dim).child(chevron))
                                    .when(mark == Some(Mark::Ignored), |d| d.text_color(dim))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .child(row.name.clone()),
                                    )
                                    .when_some(dot, |d, c: gpui::Hsla| {
                                        let r = if row.is_dir { 5. } else { 7. };
                                        d.child(div().flex_none().size(px(r)).rounded_full().bg(c))
                                    })
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .track_scroll(&self.scroll),
            )
    }
}
