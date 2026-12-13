#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod buffer;
mod display;
mod editor;
mod files;
mod fuzzy;
mod highlight;
mod minimap;
mod palette;
mod panes;
mod scroll;
mod tabs;
mod tree;

use editor::Editor;
use gpui::{App, Bounds, Focusable, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;
use std::{cell::Cell, path::PathBuf, rc::Rc};

fn main() {
    let path = std::env::args_os().nth(1).map(PathBuf::from);

    application().run(move |cx: &mut App| {
        cx.bind_keys(editor::key_bindings());
        cx.on_window_closed(|cx, _| cx.quit()).detach();

        let bounds = Bounds::centered(None, size(px(1100.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| {
                let editor = cx.new(|cx| Editor::new(path, cx));
                window.focus(&editor.focus_handle(cx), cx);

                // Ask before closing with unsaved changes.
                let confirmed = Rc::new(Cell::new(false));
                let ed = editor.clone();
                window.on_window_should_close(cx, move |window, cx| {
                    if confirmed.get() || !ed.read(cx).is_dirty() {
                        return true;
                    }
                    let rx = ed.update(cx, |ed, cx| ed.ask_close(window, cx));
                    let confirmed = confirmed.clone();
                    if let Some(rx) = rx {
                        window
                            .spawn(cx, async move |cx| {
                                if rx.await == Ok(0) {
                                    confirmed.set(true);
                                    cx.update(|window, _| window.remove_window()).ok();
                                }
                            })
                            .detach();
                    }
                    false
                });
                editor
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
