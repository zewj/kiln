#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(test)]
mod bench;
mod brackets;
mod buffer;
mod build;
mod cli;
mod commands2;
mod comment;
mod completion;
mod console;
mod diff;
mod display;
mod editor;
mod encoding;
mod files;
mod findbar;
mod findinfiles;
mod fold;
mod fuzzy;
mod git;
mod highlight;
mod hover;
mod image_view;
mod index;
mod instance;
mod jumps;
mod lsp;
mod menubar;
mod minimap;
mod minimap_view;
mod open_files;
mod palette;
mod panes;
mod plugin_glue;
mod plugins;
mod project;
mod recent;
mod reindent;
mod scroll;
mod search;
mod session;
mod settings;
mod sidebar;
mod snippets;
mod spell;
mod symbols;
mod tabbar;
mod tabs;
mod tags;
mod timings;
mod tree;
mod vintage;
mod workspace;

use gpui::{
    App, Bounds, Global, WeakEntity, Window, WindowBounds, WindowId, WindowOptions, prelude::*, px,
    size,
};
use gpui_platform::application;
use session::{Saver, Session};
use std::{path::PathBuf, sync::Arc, time::Duration};
use workspace::Workspace;

/// Every open window's workspace in the order opened, and the writer of their shared session.
#[derive(Default)]
struct Open {
    windows: Vec<(WindowId, WeakEntity<Workspace>)>,
    /// None when hot exit doesn't own `Session.json` this run.
    saver: Option<Arc<Saver>>,
    /// A quit or last-window close is writing the session: further ones wait for it.
    closing: bool,
}
impl Global for Open {}

/// Every open window's workspace, for changes that must reach all of them (a file rename).
pub(crate) fn all_workspaces(cx: &App) -> Vec<gpui::Entity<Workspace>> {
    cx.try_global::<Open>()
        .map(|o| o.windows.iter().filter_map(|(_, w)| w.upgrade()).collect())
        .unwrap_or_default()
}

fn main() {
    timings::start();
    // Forwarding to a running kiln exits inside startup(), before any loading.
    let launch = instance::startup();
    highlight::preload();
    let path = launch.first.clone();

    application().run(move |cx: &mut App| {
        timings::mark("gpui platform up");
        let config_errors = settings::reload(settings::config_dir(), cx);
        let plugin_errors = plugin_glue::load(cx);
        cx.set_global(Open::default());
        lsp::init(cx);
        // Quit when the last window is gone. GPUI drops a window from `cx.windows()` before this.
        cx.on_window_closed(|cx, id| {
            let open = cx.global_mut::<Open>();
            open.windows.retain(|(w, _)| *w != id);
            if open.windows.is_empty() {
                cx.quit();
                return;
            }
            // Drop the closed window from the session now, not at the next autosave: a crash in
            // between would bring back text the user just chose to discard.
            if let Some(saver) = open.saver.clone()
                && settings::get(cx).hot_exit
            {
                let (ticket, snaps) = (saver.ticket(), snapshots(cx));
                cx.background_spawn(async move {
                    let _ = saver.save(ticket, &session::Windows::from_snapshots(snaps));
                })
                .detach();
            }
        })
        .detach();

        // Hot exit: a plain launch restores the last session. A session this run doesn't
        // restore keeps any unsaved text it holds: this run then asks on close as without hot exit.
        let dir = cx
            .try_global::<settings::Config>()
            .and_then(|c| c.dir.clone());
        let stored = dir.as_deref().and_then(session::load);
        let restore = settings::get(cx).hot_exit && launch.restores();
        let owns_session = !launch.alone
            && (restore || !stored.as_ref().is_some_and(session::Windows::has_unsaved));
        let sessions: Vec<Option<Session>> = match stored.filter(|_| restore) {
            Some(w) => w.sanitized().windows.into_iter().map(Some).collect(),
            None => vec![None],
        };
        let saver = dir
            .filter(|_| owns_session)
            .map(|d| Arc::new(Saver::new(d)));
        cx.global_mut::<Open>().saver = saver.clone();
        // Load the syntaxes of the files the first frame shows while the windows are created.
        let shown = sessions.iter().flatten().flat_map(|s| &s.panes);
        let shown = shown.filter_map(|p| p.tabs.get(p.active)?.path.clone());
        highlight::warm(path.iter().cloned().chain(shown).collect());

        let errors: Vec<String> = config_errors.into_iter().chain(plugin_errors).collect();
        let mut status = (!errors.is_empty()).then(|| errors.join(" | "));
        let mut path = path;
        let mut windows = vec![];
        for s in sessions {
            let bounds = s
                .as_ref()
                .and_then(|s| s.bounds)
                .and_then(|p| saved_bounds(p, cx));
            windows.push(open_window(path.take(), s, bounds, status.take(), cx));
        }
        if let Some(saver) = saver {
            autosave(saver, cx);
        }
        instance::serve(launch, windows, cx);
        cx.activate(true);
    });
}

/// Open a window on a new workspace: `path` and `session` as for `Workspace::new`, `bounds` or
/// centered, and `status` shown once it is up. Closing it saves or asks, see `should_close`.
/// The window is built on the executor's next turn: the task finishes then.
pub fn open_window(
    path: Option<PathBuf>,
    session: Option<Session>,
    bounds: Option<WindowBounds>,
    status: Option<String>,
    cx: &mut App,
) -> gpui::Task<gpui::Result<gpui::WindowHandle<Workspace>>> {
    let bounds = bounds.unwrap_or_else(|| {
        WindowBounds::Windowed(Bounds::centered(None, size(px(1100.), px(760.)), cx))
    });
    cx.open_window(
        WindowOptions {
            window_bounds: Some(bounds),
            ..Default::default()
        },
        move |window, cx| {
            let ws = cx.new(|cx| Workspace::new(path, session, window, cx));
            if let Some(msg) = status {
                ws.update(cx, |ws, cx| ws.set_status(msg, cx));
            }
            let id = window.window_handle().window_id();
            cx.global_mut::<Open>().windows.push((id, ws.downgrade()));
            instance::track_focus(&ws, window, cx);
            let w = ws.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                w.upgrade().is_none_or(|ws| should_close(&ws, window, cx))
            });
            ws
        },
    )
}

/// A restored window's bounds, unless no screen shows that spot any more (then centered).
fn saved_bounds(p: session::Placement, cx: &App) -> Option<WindowBounds> {
    let screens: Vec<_> = cx
        .displays()
        .iter()
        .map(|d| {
            let b = d.bounds();
            let f = f32::from;
            (
                f(b.origin.x),
                f(b.origin.y),
                f(b.size.width),
                f(b.size.height),
            )
        })
        .collect();
    if !p.fits(&screens) {
        return None;
    }
    let b = Bounds::new(gpui::point(px(p.x), px(p.y)), size(px(p.w), px(p.h)));
    let remember = settings::get(cx).remember_full_screen;
    Some(restored_bounds(&p, b, remember))
}

/// The kind of window to reopen `p` as, at `b`: full screen only with `remember_full_screen`.
fn restored_bounds(
    p: &session::Placement,
    b: Bounds<gpui::Pixels>,
    remember: bool,
) -> WindowBounds {
    if p.full_screen && remember {
        WindowBounds::Fullscreen(b)
    } else if p.maximized {
        WindowBounds::Maximized(b)
    } else {
        WindowBounds::Windowed(b)
    }
}

/// What closing a window does before it goes.
#[derive(Debug, PartialEq)]
enum CloseStep {
    /// Hot exit: write the session (unsaved text included) and close without asking.
    SaveSession,
    /// Ask before discarding unsaved changes, if there are any.
    Ask,
}

/// Only the last window's close is a hot exit. Closing any other window would lose its unsaved
/// text from the next session, so that asks as without hot exit.
fn close_step(hot_exit: bool, last: bool) -> CloseStep {
    if hot_exit && last {
        CloseStep::SaveSession
    } else {
        CloseStep::Ask
    }
}

/// For the window close button and Close Window: true to close now. Otherwise it may ask, and
/// closes the window itself on Discard.
pub fn should_close(ws: &gpui::Entity<Workspace>, window: &mut Window, cx: &mut App) -> bool {
    let id = window.window_handle().window_id();
    let open = cx.global::<Open>();
    if open.closing {
        return false;
    }
    let last = open.windows.iter().all(|(w, _)| *w == id);
    if close_step(settings::get(cx).hot_exit, last) == CloseStep::SaveSession {
        let w = ws.downgrade();
        let saving = save_all(ws, window, cx, move |ok, window, cx| match ok {
            true => window.remove_window(),
            false => {
                if let Some(ws) = w.upgrade()
                    && ask_close(&ws, window, cx)
                {
                    window.remove_window();
                }
            }
        });
        if saving {
            return false;
        }
    }
    ask_close(ws, window, cx)
}

/// Ask before discarding `ws`'s unsaved changes: true to close now, else the dialog closes the
/// window on Discard.
fn ask_close(ws: &gpui::Entity<Workspace>, window: &mut Window, cx: &mut App) -> bool {
    let Some(rx) = ws.update(cx, |w, cx| w.ask_close(window, cx)) else {
        return true;
    };
    window
        .spawn(cx, async move |cx| {
            if rx.await == Ok(0) {
                cx.update(|window, _| window.remove_window()).ok();
            }
        })
        .detach();
    false
}

/// Exit: quit with every window. With hot exit, all of them go into the session unasked;
/// without (or if that write fails), ask once about the unsaved changes of every window.
pub fn exit(ws: &gpui::Entity<Workspace>, window: &mut Window, cx: &mut App) {
    if cx.global::<Open>().closing {
        return;
    }
    let saving = settings::get(cx).hot_exit
        && save_all(ws, window, cx, |ok, window, cx| match ok {
            true => cx.quit(),
            false => ask_exit(window, cx),
        });
    if !saving {
        ask_exit(window, cx);
    }
}

/// Quit, after asking about the unsaved changes of every window if there are any.
fn ask_exit(window: &mut Window, cx: &mut App) {
    let open = cx.global::<Open>();
    let live: Vec<_> = open
        .windows
        .iter()
        .filter_map(|(_, w)| w.upgrade())
        .collect();
    let n = live.iter().map(|w| w.read(cx).dirty_count(cx)).sum();
    let Some(rx) = workspace::ask_discard(n, window, cx) else {
        return cx.quit();
    };
    window
        .spawn(cx, async move |cx| {
            if rx.await == Ok(0) {
                cx.update(|_, cx| cx.quit()).ok();
            }
        })
        .detach();
}

/// Write every window's session off the UI thread, then `done(true)` from `window`. Edits made
/// while it writes are written again before that. A failed write is said in `ws`'s status bar
/// and gives `done(false)`. False (and no `done`) if hot exit doesn't own the session this run.
fn save_all(
    ws: &gpui::Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
    done: impl FnOnce(bool, &mut Window, &mut App) + 'static,
) -> bool {
    let open = cx.global_mut::<Open>();
    let Some(saver) = open.saver.clone() else {
        return false;
    };
    open.closing = true;
    let ws = ws.downgrade();
    window
        .spawn(cx, async move |cx| {
            let mut last: Option<Vec<session::Key>> = None;
            let saved = loop {
                let next = cx.update(|_, cx| {
                    let snaps = snapshots(cx);
                    let keys: Vec<session::Key> = snaps.iter().map(|s| s.key.clone()).collect();
                    (last.as_ref() != Some(&keys)).then(|| (saver.ticket(), snaps, keys))
                });
                let Some((ticket, snaps, keys)) = next.ok().flatten() else {
                    break Ok(());
                };
                let s = saver.clone();
                let write = cx.background_spawn(async move {
                    s.save(ticket, &session::Windows::from_snapshots(snaps))
                });
                match write.await {
                    Ok(_) => last = Some(keys),
                    Err(e) => break Err(e),
                }
            };
            cx.update(|window, cx| {
                cx.global_mut::<Open>().closing = false;
                if let Err(e) = &saved
                    && let Some(ws) = ws.upgrade()
                {
                    ws.update(cx, |w, cx| {
                        w.set_status(format!("Could not save the session: {e}"), cx)
                    });
                }
                done(saved.is_ok() && last.is_some(), window, cx)
            })
            .ok();
        })
        .detach();
    true
}

/// Every open window's session, without copying text, in the order the windows were opened.
fn snapshots(cx: &App) -> Vec<session::Snapshot> {
    let open = cx.global::<Open>();
    let live = open.windows.iter().filter_map(|(_, w)| w.upgrade());
    live.map(|ws| ws.read(cx).snapshot(cx)).collect()
}

/// How often hot exit writes the session while kiln runs, so a crash loses at most this much.
const AUTOSAVE_EVERY: Duration = Duration::from_secs(10);

/// While hot exit is on, write every window's session every `AUTOSAVE_EVERY` if anything changed,
/// in one file. The snapshots are taken on the UI thread (no text copied); the text and the write
/// go to the background. One write at a time: the loop waits for each before the next tick.
fn autosave(saver: Arc<Saver>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut last: Option<Vec<session::Key>> = None;
        loop {
            cx.background_executor().timer(AUTOSAVE_EVERY).await;
            let snap = cx.update(|cx| {
                if !settings::get(cx).hot_exit {
                    return None;
                }
                let snaps = snapshots(cx);
                let keys: Vec<session::Key> = snaps.iter().map(|s| s.key.clone()).collect();
                (!snaps.is_empty() && last.as_ref() != Some(&keys))
                    .then(|| (saver.ticket(), snaps, keys))
            });
            let Some((ticket, snaps, keys)) = snap else {
                continue;
            };
            let s = saver.clone();
            let saved = cx
                .background_spawn(async move {
                    s.save(ticket, &session::Windows::from_snapshots(snaps))
                })
                .await;
            match saved {
                Ok(_) => last = Some(keys),
                Err(e) => cx.update(|cx| {
                    let first = cx
                        .global::<Open>()
                        .windows
                        .iter()
                        .find_map(|(_, w)| w.upgrade());
                    if let Some(ws) = first {
                        ws.update(cx, |w, cx| {
                            w.set_status(format!("Could not save the session: {e}"), cx)
                        });
                    }
                }),
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_screen_comes_back_only_when_remembered() {
        let b = Bounds::new(gpui::point(px(1.), px(2.)), size(px(800.), px(600.)));
        let p = |maximized, full_screen| session::Placement {
            x: 1.,
            y: 2.,
            w: 800.,
            h: 600.,
            maximized,
            full_screen,
        };
        assert_eq!(
            restored_bounds(&p(false, true), b, true),
            WindowBounds::Fullscreen(b)
        );
        assert_eq!(
            restored_bounds(&p(false, true), b, false),
            WindowBounds::Windowed(b)
        );
        assert_eq!(
            restored_bounds(&p(true, false), b, true),
            WindowBounds::Maximized(b)
        );
        assert_eq!(
            restored_bounds(&p(false, false), b, true),
            WindowBounds::Windowed(b)
        );
    }

    #[test]
    fn only_the_last_window_closes_with_hot_exit() {
        assert_eq!(close_step(true, true), CloseStep::SaveSession);
        assert_eq!(close_step(true, false), CloseStep::Ask);
        assert_eq!(close_step(false, true), CloseStep::Ask);
        assert_eq!(close_step(false, false), CloseStep::Ask);
    }
}
