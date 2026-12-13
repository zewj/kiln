#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(test)]
mod bench;
mod brackets;
mod buffer;
mod build;
mod commands2;
mod comment;
mod completion;
mod display;
mod editor;
mod encoding;
mod files;
mod findbar;
mod findinfiles;
mod fold;
mod fuzzy;
mod highlight;
mod index;
mod jumps;
mod minimap;
mod minimap_view;
mod palette;
mod panes;
mod plugin_glue;
mod plugins;
mod scroll;
mod search;
mod session;
mod settings;
mod sidebar;
mod symbols;
mod tabbar;
mod tabs;
mod tree;
mod workspace;

use gpui::{App, Bounds, WeakEntity, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;
use session::Session;
use std::{cell::Cell, path::PathBuf, rc::Rc, sync::Arc, time::Duration};
use workspace::Workspace;

fn main() {
    let path = std::env::args_os().nth(1).map(PathBuf::from);

    application().run(move |cx: &mut App| {
        let config_errors = settings::reload(settings::config_dir(), cx);
        let plugin_errors = plugin_glue::load(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();

        // Hot exit: a plain launch restores the last session. A session this run doesn't
        // restore keeps any unsaved text it holds: this run then asks on close as without hot exit.
        let dir = cx
            .try_global::<settings::Config>()
            .and_then(|c| c.dir.clone());
        let stored = dir.as_deref().and_then(session::load);
        let restore = settings::get(cx).hot_exit && path.is_none();
        let owns_session = restore || !stored.as_ref().is_some_and(Session::has_unsaved);
        let session = stored.filter(|_| restore).map(Session::sanitized);
        let saver = dir
            .filter(|_| owns_session)
            .map(|d| Arc::new(session::Saver::new(d)));
        // Load the syntaxes of the files the first frame shows while the window is created.
        let shown = session.iter().flat_map(|s| &s.panes);
        let shown = shown.filter_map(|p| p.tabs.get(p.active)?.path.clone());
        highlight::warm(path.iter().cloned().chain(shown).collect());

        let bounds = Bounds::centered(None, size(px(1100.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| {
                let ws = cx.new(|cx| Workspace::new(path, session, window, cx));
                let errors: Vec<String> = config_errors.into_iter().chain(plugin_errors).collect();
                if !errors.is_empty() {
                    ws.update(cx, |ws, cx| ws.set_status(errors.join(" | "), cx));
                }

                if let Some(saver) = &saver {
                    autosave(ws.downgrade(), saver.clone(), cx);
                }

                // Save the session and close, or ask before closing with unsaved changes.
                let confirmed = Rc::new(Cell::new(false));
                let w = ws.clone();
                window.on_window_should_close(cx, move |window, cx| {
                    if confirmed.get() {
                        return true;
                    }
                    if settings::get(cx).hot_exit
                        && let Some(saver) = &saver
                    {
                        let s = w.read(cx).session(cx);
                        match saver.save(saver.ticket(), &s) {
                            Ok(_) => return true,
                            Err(e) => w.update(cx, |w, cx| {
                                w.set_status(format!("Could not save the session: {e}"), cx)
                            }),
                        }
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

/// How often hot exit writes the session while kiln runs, so a crash loses at most this much.
const AUTOSAVE_EVERY: Duration = Duration::from_secs(10);

/// While hot exit is on, write the session every `AUTOSAVE_EVERY` if anything changed. The
/// snapshot is taken on the UI thread (no text copied); the text and the write go to the
/// background. One write at a time: the loop waits for each before the next tick.
fn autosave(ws: WeakEntity<Workspace>, saver: Arc<session::Saver>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut last: Option<session::Key> = None;
        loop {
            cx.background_executor().timer(AUTOSAVE_EVERY).await;
            let Some(ws) = ws.upgrade() else { return };
            let snap = cx.update(|cx| {
                let snap = settings::get(cx)
                    .hot_exit
                    .then(|| ws.read(cx).snapshot(cx))?;
                (last.as_ref() != Some(&snap.key)).then(|| (saver.ticket(), snap))
            });
            let Some((ticket, snap)) = snap else {
                continue;
            };
            let key = snap.key.clone();
            let s = saver.clone();
            let saved = cx
                .background_spawn(async move { s.save(ticket, &snap.into_session()) })
                .await;
            match saved {
                Ok(_) => last = Some(key),
                Err(e) => {
                    ws.update(cx, |w, cx| {
                        w.set_status(format!("Could not save the session: {e}"), cx)
                    });
                }
            }
        }
    })
    .detach();
}
