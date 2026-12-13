//! File tree side panel.

use crate::highlight::THEME;
use crate::tree::FileTree;
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, Hsla, KeyBinding, ScrollStrategy,
    SharedString, UniformListScrollHandle, Window, actions, div, prelude::*, px, rgb, uniform_list,
};
use std::path::{Path, PathBuf};
use syntect::highlighting::{Color as SynColor, ThemeSettings};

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
}

pub struct Sidebar {
    tree: FileTree,
    title: SharedString,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
}

pub const WIDTH: f32 = 240.;
const ROW_H: f32 = 22.;
const INDENT: f32 = 12.;

/// A colour from the syntax theme, or `fallback` if the theme leaves it out (as in editor.rs).
fn themed(pick: fn(&ThemeSettings) -> Option<SynColor>, fallback: u32) -> Hsla {
    pick(&THEME.settings).map_or_else(
        || rgb(fallback).into(),
        |c| {
            gpui::Rgba {
                r: c.r as f32 / 255.,
                g: c.g as f32 / 255.,
                b: c.b as f32 / 255.,
                a: c.a as f32 / 255.,
            }
            .into()
        },
    )
}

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
        Self {
            title: title(&root),
            tree: FileTree::new(root),
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
        }
    }

    /// Shows the folder `root` instead, all closed.
    pub fn set_root(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.title = title(&root);
        self.tree.set_root(root);
        self.scroll = UniformListScrollHandle::new();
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
        cx.notify();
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
        let mut bg = themed(|s| s.background, 0x1e1f22);
        bg.l *= 0.8;
        let fg = themed(|s| s.foreground, 0xd4d4d4);
        let dim = themed(|s| s.gutter_foreground, 0x6b6f76);
        let selection = themed(|s| s.selection, 0x264f78);
        let hover = themed(|s| s.line_highlight, 0x26282d);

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
                                    .child(div().w(px(10.)).text_color(dim).child(chevron))
                                    .child(row.name.clone())
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .track_scroll(&self.scroll),
            )
    }
}
