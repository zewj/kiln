//! Stateless tab strip: one row of tabs with close buttons and dirty dots.

use gpui::{
    App, Context, MouseButton, MouseDownEvent, Pixels, Point, SharedString, Window, div,
    prelude::*, px, rgb,
};
use std::rc::Rc;

const ACTIVE_BG: u32 = 0x1e1f22; // editor BG
const INACTIVE_BG: u32 = 0x18191c; // STATUS_BG
const HOVER_BG: u32 = 0x2a2c31;
const BAR_BG: u32 = 0x141517;
const ACTIVE_FG: u32 = 0xc8ccd4;
const INACTIVE_FG: u32 = 0x6b6f76;
const CLOSE_HOVER_BG: u32 = 0x3a3d43;

pub struct TabInfo {
    pub title: SharedString,
    pub dirty: bool,
    pub tooltip: Option<SharedString>,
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
            .bg(rgb(INACTIVE_BG))
            .border_1()
            .border_color(rgb(CLOSE_HOVER_BG))
            .text_color(rgb(ACTIVE_FG))
            .text_sm()
            .child(self.0.clone())
    }
}

/// Group `pane`'s horizontal, scrollable row of tabs. Left press selects, the close button or a
/// middle click closes, a right click asks for the context menu at the pointer. A dirty tab shows
/// a dot in place of the close button until it is hovered. A tab dragged onto a tab or the bar's
/// empty end calls `on_drop` with its (group, index) and the index dropped on (None: the end).
pub fn tab_bar(
    pane: usize,
    tabs: Vec<TabInfo>,
    active: Option<usize>,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
    on_close: impl Fn(usize, &mut Window, &mut App) + 'static,
    on_drop: impl Fn((usize, usize), Option<usize>, &mut Window, &mut App) + 'static,
    on_menu: impl Fn(usize, Point<Pixels>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let on_select = Rc::new(on_select);
    let on_close = Rc::new(on_close);
    let on_drop = Rc::new(on_drop);
    let on_menu = Rc::new(on_menu);
    let drop_end = on_drop.clone();
    div()
        .id(("tabs", pane))
        .flex()
        .flex_row()
        .flex_none()
        .w_full()
        .h(px(30.))
        .bg(rgb(BAR_BG))
        .overflow_x_scroll()
        .drag_over::<DraggedTab>(|s, _, _, _| s.bg(rgb(HOVER_BG)))
        .on_drop(move |d: &DraggedTab, w, cx| drop_end((d.pane, d.index), None, w, cx))
        .children(tabs.into_iter().enumerate().map(|(i, tab)| {
            let is_active = active == Some(i);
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
                    .hover(|s| s.bg(rgb(CLOSE_HOVER_BG)))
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
                .border_color(rgb(BAR_BG))
                .bg(rgb(if is_active { ACTIVE_BG } else { INACTIVE_BG }))
                .text_color(rgb(if is_active { ACTIVE_FG } else { INACTIVE_FG }))
                .when(!is_active, |d| d.hover(|s| s.bg(rgb(HOVER_BG))))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    on_select(i, window, cx)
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
                .drag_over::<DraggedTab>(|s, _, _, _| s.bg(rgb(CLOSE_HOVER_BG)))
                .on_drop(move |d: &DraggedTab, w, cx| on_drop((d.pane, d.index), Some(i), w, cx))
                .when_some(tab.tooltip.clone(), |d, tip| {
                    d.tooltip(move |_, cx| cx.new(|_| Tip(tip.clone())).into())
                })
                .child(tab.title.clone())
                .child(close_btn)
        }))
}
