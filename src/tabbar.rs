//! Stateless tab strip: one row of tabs with close buttons and dirty dots.

use crate::editor::ui;
use gpui::{
    App, Context, Modifiers, MouseButton, MouseDownEvent, Pixels, Point, SharedString, Window, div,
    prelude::*, px,
};
use std::rc::Rc;

pub struct TabInfo {
    pub title: SharedString,
    pub dirty: bool,
    /// Draw the title in the accent colour: dirty, with `highlight_modified_tabs` on.
    pub tint: bool,
    pub tooltip: Option<SharedString>,
    /// One of the group's multi-selected tabs (the active one included).
    pub selected: bool,
}

struct Tip(SharedString);

/// A tab being dragged: its group and index.
struct DraggedTab {
    pane: usize,
    index: usize,
    title: SharedString,
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(6.))
            .py(px(2.))
            .bg(ui(|u| u.chrome))
            .border_1()
            .border_color(ui(|u| u.border))
            .text_color(ui(|u| u.fg))
            .text_sm()
            .child(self.0.clone())
    }
}

/// Group `pane`'s horizontal, scrollable row of tabs. Left press selects (`on_select` gets the
/// modifiers, for Ctrl and Shift multi-select), the close button or a
/// middle click closes, a right click asks for the context menu at the pointer. A dirty tab shows
/// a dot in place of the close button until it is hovered. A tab dragged onto a tab or the bar's
/// empty end calls `on_drop` with its (group, index) and the index dropped on (None: the end).
pub fn tab_bar(
    pane: usize,
    tabs: Vec<TabInfo>,
    active: Option<usize>,
    on_select: impl Fn(usize, Modifiers, &mut Window, &mut App) + 'static,
    on_close: impl Fn(usize, &mut Window, &mut App) + 'static,
    on_drop: impl Fn((usize, usize), Option<usize>, &mut Window, &mut App) + 'static,
    on_menu: impl Fn(usize, Point<Pixels>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let on_select = Rc::new(on_select);
    let on_close = Rc::new(on_close);
    let on_drop = Rc::new(on_drop);
    let on_menu = Rc::new(on_menu);
    let drop_end = on_drop.clone();
    let multi = tabs.iter().filter(|t| t.selected).count() > 1;
    div()
        .id(("tabs", pane))
        .flex()
        .flex_row()
        .flex_none()
        .w_full()
        .h(px(30.))
        .bg(ui(|u| u.bar))
        .overflow_x_scroll()
        .drag_over::<DraggedTab>(|s, _, _, _| s.bg(ui(|u| u.hover)))
        .on_drop(move |d: &DraggedTab, w, cx| drop_end((d.pane, d.index), None, w, cx))
        .children(tabs.into_iter().enumerate().map(|(i, tab)| {
            let is_active = active == Some(i);
            let is_selected = tab.selected && !is_active;
            let group = SharedString::from(format!("kiln-tab-close-{i}"));
            let close_btn = {
                let on_close = on_close.clone();
                let glyph = |s: &'static str| {
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(s)
                };
                let mut btn = div()
                    .id(("tab-close", i))
                    .group(group.clone())
                    .relative()
                    .flex_none()
                    .size(px(16.))
                    .rounded(px(3.))
                    .hover(|s| s.bg(ui(|u| u.border)))
                    // Keep the press from reaching the tab's select handler.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_close(i, window, cx);
                    });
                if tab.dirty {
                    btn = btn
                        .child(
                            glyph("\u{00D7}")
                                .invisible()
                                .group_hover(group.clone(), |s| s.visible()),
                        )
                        .child(glyph("\u{25CF}").group_hover(group, |s| s.invisible()));
                } else {
                    btn = btn.child(glyph("\u{00D7}"));
                }
                btn
            };
            let on_select = on_select.clone();
            let on_close = on_close.clone();
            let on_drop = on_drop.clone();
            let on_menu = on_menu.clone();
            let dragged = DraggedTab {
                pane,
                index: i,
                title: tab.title.clone(),
            };
            div()
                .id(("tab", i))
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .h_full()
                .pl(px(12.))
                .pr(px(6.))
                .whitespace_nowrap()
                .border_r_1()
                .border_color(ui(|u| u.bar))
                .bg(if is_active {
                    ui(|u| u.bg)
                } else if is_selected {
                    ui(|u| u.selection)
                } else {
                    ui(|u| u.chrome)
                })
                .text_color(if tab.tint {
                    ui(|u| u.accent)
                } else if is_active || is_selected {
                    ui(|u| u.fg)
                } else {
                    ui(|u| u.dim)
                })
                // Of several selected tabs, the focused one is marked along its top.
                .when(multi && is_active, |d| {
                    let mark = div().absolute().top_0().left_0().right_0().h(px(2.));
                    d.relative().child(mark.bg(ui(|u| u.accent)))
                })
                .when(!is_active && !is_selected, |d| {
                    d.hover(|s| s.bg(ui(|u| u.hover)))
                })
                .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, window, cx| {
                    on_select(i, e.modifiers, window, cx)
                })
                .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
                    cx.stop_propagation();
                    on_close(i, window, cx)
                })
                .on_mouse_down(MouseButton::Right, move |e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    on_menu(i, e.position, window, cx)
                })
                .on_drag(dragged, |d, _, _, cx| cx.new(|_| Tip(d.title.clone())))
                .drag_over::<DraggedTab>(|s, _, _, _| s.bg(ui(|u| u.border)))
                .on_drop(move |d: &DraggedTab, w, cx| on_drop((d.pane, d.index), Some(i), w, cx))
                .when_some(tab.tooltip.clone(), |d, tip| {
                    d.tooltip(move |_, cx| cx.new(|_| Tip(tip.clone())).into())
                })
                .child(tab.title.clone())
                .child(close_btn)
        }))
}
