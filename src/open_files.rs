//! The sidebar's OPEN FILES section (Sublime's `show_open_files`): this window's tabs in group
//! and tab order, above the folder tree.

use crate::editor::ui;
use gpui::{AnyElement, App, MouseButton, SharedString, Window, div, prelude::*, px};
use std::rc::Rc;

const ROW_H: f32 = 22.;
/// Rows shown before the section scrolls, so the folder tree keeps most of the height.
const MAX_ROWS: f32 = 10.;

type OnTab<T> = Rc<dyn Fn(&T, &mut Window, &mut App)>;

/// The sidebar column: the OPEN FILES section over `tree`. A click on a file calls `open`, a
/// middle click or its × `close`.
pub fn column<T: Clone + 'static>(
    tree: impl IntoElement,
    entries: Vec<Entry<T>>,
    open: impl Fn(&T, &mut Window, &mut App) + 'static,
    close: impl Fn(&T, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let (open, close): (OnTab<T>, OnTab<T>) = (Rc::new(open), Rc::new(close));
    let heading = |s: SharedString| {
        let d = div().px_2().h(px(ROW_H)).flex().items_center();
        d.text_color(ui(|u| u.dim)).text_size(px(12.)).child(s)
    };
    let rows = entries.into_iter().enumerate().map(|(i, e)| match e {
        Entry::Group(g) => heading(format!("GROUP {}", g + 1).into()).into_any_element(),
        Entry::File { tab, active } => row(i, tab, active, &open, &close),
    });
    div()
        .flex_none()
        .w(px(crate::sidebar::WIDTH))
        .h_full()
        .flex()
        .flex_col()
        .bg(ui(|u| u.chrome))
        .child(
            div()
                .flex_none()
                .font_family("Consolas")
                .text_size(px(14.))
                .line_height(px(ROW_H))
                .text_color(ui(|u| u.fg))
                .child(heading("OPEN FILES".into()).h(px(ROW_H + 6.)))
                .child(
                    div()
                        .id("open-files")
                        .max_h(px(ROW_H * MAX_ROWS))
                        .overflow_y_scroll()
                        .children(rows),
                ),
        )
        .child(div().flex_1().min_h_0().child(tree))
        .into_any_element()
}

fn row<T: Clone + 'static>(
    i: usize,
    tab: Tab<T>,
    active: bool,
    open: &OnTab<T>,
    close: &OnTab<T>,
) -> AnyElement {
    let group = SharedString::from(format!("open-file-{i}"));
    let (id, id2, id3) = (tab.id.clone(), tab.id.clone(), tab.id);
    let (open, close, close2) = (open.clone(), close.clone(), close.clone());
    // × on hover; an unsaved file shows its dot until then.
    let glyph = |s: &'static str| div().absolute().inset_0().flex().justify_center().child(s);
    let mut btn = div()
        .id(("open-file-close", i))
        .relative()
        .flex_none()
        .size(px(16.))
        .rounded(px(3.))
        .line_height(px(16.))
        .hover(|s| s.bg(ui(|u| u.border)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            close(&id2, window, cx)
        })
        .child(
            glyph("\u{00D7}")
                .invisible()
                .group_hover(group.clone(), |s| s.visible()),
        );
    if tab.dirty {
        btn = btn.child(glyph("\u{25CF}").group_hover(group.clone(), |s| s.invisible()));
    }
    div()
        .id(("open-file", i))
        .group(group)
        .h(px(ROW_H))
        .flex()
        .items_center()
        .gap_1()
        .pl(px(20.))
        .pr_2()
        .whitespace_nowrap()
        .cursor_pointer()
        .when(active, |d| d.bg(ui(|u| u.selection)))
        .when(!active, |d| d.hover(|s| s.bg(ui(|u| u.hover))))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            open(&id, window, cx)
        })
        .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
            cx.stop_propagation();
            close2(&id3, window, cx)
        })
        .child(div().flex_1().min_w_0().overflow_hidden().child(tab.title))
        .child(btn)
        .into_any_element()
}

/// One tab as the section shows it; `id` says which tab a click means.
#[derive(Debug, Clone, PartialEq)]
pub struct Tab<T> {
    pub id: T,
    pub title: String,
    pub dirty: bool,
}

/// A line of the section: a group heading (only with several groups) or a tab.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry<T> {
    Group(usize),
    File { tab: Tab<T>, active: bool },
}

/// The section's lines for `groups` (each its tabs and active index), `focused` the group with
/// the active tab.
pub fn entries<T: Clone>(groups: &[(Vec<Tab<T>>, Option<usize>)], focused: usize) -> Vec<Entry<T>> {
    let mut out = vec![];
    for (g, (tabs, active)) in groups.iter().enumerate() {
        if groups.len() > 1 {
            out.push(Entry::Group(g));
        }
        out.extend(tabs.iter().enumerate().map(|(i, tab)| Entry::File {
            tab: tab.clone(),
            active: g == focused && *active == Some(i),
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: u32, dirty: bool) -> Tab<u32> {
        Tab {
            id,
            title: format!("f{id}"),
            dirty,
        }
    }

    fn file(id: u32, dirty: bool, active: bool) -> Entry<u32> {
        Entry::File {
            tab: tab(id, dirty),
            active,
        }
    }

    #[test]
    fn one_group_lists_its_tabs_in_order_without_a_heading() {
        let got = entries(
            &[(vec![tab(1, false), tab(2, true), tab(3, false)], Some(1))],
            0,
        );
        assert_eq!(
            got,
            [
                file(1, false, false),
                file(2, true, true),
                file(3, false, false)
            ]
        );
    }

    #[test]
    fn several_groups_get_headings_and_only_the_focused_active_tab_is_active() {
        let groups = [
            (vec![tab(1, false), tab(2, false)], Some(0)),
            (vec![tab(3, true)], Some(0)),
        ];
        let got = entries(&groups, 1);
        assert_eq!(
            got,
            [
                Entry::Group(0),
                file(1, false, false),
                file(2, false, false),
                Entry::Group(1),
                file(3, true, true),
            ]
        );
    }

    #[test]
    fn no_tabs_no_lines() {
        assert!(entries::<u32>(&[], 0).is_empty());
        assert!(entries::<u32>(&[(vec![], None)], 0).is_empty());
    }
}
