#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod brackets;
mod buffer;
mod comment;
mod display;
mod editor;
mod files;
mod findbar;
mod findinfiles;
mod fuzzy;
mod highlight;
mod minimap;
mod minimap_view;
mod palette;
mod panes;
mod plugin_glue;
mod plugins;
mod scroll;
mod search;
mod settings;
mod sidebar;
mod symbols;
mod tabbar;
mod tabs;
mod tree;
mod workspace;

use gpui::{App, Bounds, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;
use std::{cell::Cell, path::PathBuf, rc::Rc};
use workspace::Workspace;

fn main() {
    let path = std::env::args_os().nth(1).map(PathBuf::from);

    application().run(move |cx: &mut App| {
        let config_errors = settings::reload(settings::config_dir(), cx);
        let plugin_errors = plugin_glue::load(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();

        let bounds = Bounds::centered(None, size(px(1100.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| {
                let ws = cx.new(|cx| Workspace::new(path, window, cx));
                let errors: Vec<String> = config_errors.into_iter().chain(plugin_errors).collect();
                if !errors.is_empty() {
                    ws.update(cx, |ws, cx| ws.set_status(errors.join(" | "), cx));
                }

                // Ask before closing with unsaved changes.
                let confirmed = Rc::new(Cell::new(false));
                let w = ws.clone();
                window.on_window_should_close(cx, move |window, cx| {
                    if confirmed.get() {
                        return true;
                    }
                    let Some(rx) = w.update(cx, |w, cx| w.ask_close(window, cx)) else {
                        return true;
                    };
                    let confirmed = confirmed.clone();
                    window
                        .spawn(cx, async move |cx| {
                            if rx.await == Ok(0) {
                                confirmed.set(true);
                                cx.update(|window, _| window.remove_window()).ok();
                            }
                        })
                        .detach();
                    false
                });
                ws
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
