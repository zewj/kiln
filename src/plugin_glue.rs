//! GPUI side of plugins: the loaded plugins as an app global, and running them on an editor.

use crate::{
    buffer::Buffer,
    editor::Editor,
    plugins::{Event, Outcome, PluginHost, Plugins},
};
use gpui::{App, Context, Entity, Global};
use std::ops::Range;

/// A plugin command, as listed in the command palette.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = plugin, no_json)]
pub struct RunPlugin(pub String);

struct Loaded(Plugins);
impl Global for Loaded {}

/// Load `<config dir>/plugins/*.lua`; returns the load errors as one status message.
pub fn load(cx: &mut App) -> Option<String> {
    let dir = crate::settings::config_dir()?.join("plugins");
    let (plugins, errors) = Plugins::load(&dir);
    crate::timings::mark("plugins (Lua) loaded");
    cx.set_global(Loaded(plugins));
    for e in &errors {
        crate::console::log(format!("Plugin error: {e}"));
    }
    (!errors.is_empty()).then(|| format!("Plugin errors: {}", errors.join("; ")))
}

pub fn command_names(cx: &App) -> Vec<String> {
    cx.try_global::<Loaded>()
        .map_or(Vec::new(), |p| p.0.command_names())
}

impl PluginHost for Buffer {
    fn text(&self) -> String {
        self.rope().to_string()
    }
    fn selections(&self) -> Vec<Range<usize>> {
        Buffer::selections(self).iter().map(|s| s.range()).collect()
    }
    fn path(&self) -> Option<String> {
        self.path.as_ref().map(|p| p.display().to_string())
    }
}

pub fn run_command(ed: &mut Editor, name: &str, cx: &mut Context<Editor>) {
    let Some(p) = cx.try_global::<Loaded>() else {
        return;
    };
    let result = p.0.run_command(name, ed.buffer());
    apply(ed, result, cx);
}

/// Run console Lua against `ed`; the outcome goes to the log and the buffer.
pub fn eval(ed: &mut Editor, src: &str, cx: &mut Context<Editor>) {
    if cx.try_global::<Loaded>().is_none() {
        // No config folder: plugins never loaded, but the console still gets an engine.
        cx.set_global(Loaded(Plugins::new()));
    }
    let result = cx.global::<Loaded>().0.eval(src, ed.buffer());
    apply(ed, result, cx);
}

pub fn fire(ed: &mut Editor, event: Event, cx: &mut Context<Editor>) {
    let Some(p) = cx.try_global::<Loaded>() else {
        return;
    };
    let result = p.0.fire(event, ed.buffer());
    apply(ed, result, cx);
}

/// Run on_open hooks for an editor that just opened a file.
pub fn opened(editor: &Entity<Editor>, cx: &mut App) {
    editor.update(cx, |ed, cx| {
        if ed.path().is_some() {
            fire(ed, Event::Open, cx);
        }
    });
}

fn apply(ed: &mut Editor, result: Result<Outcome, String>, cx: &mut Context<Editor>) {
    match result {
        Ok(out) => {
            for line in &out.printed {
                crate::console::log(line);
            }
            if !out.edits.is_empty() {
                // One undo step for the whole command or hook.
                // The buffer holds '\n' only (CRLF is added back on save), as paste ensures.
                let edits = out
                    .edits
                    .into_iter()
                    .map(|(r, t)| (r, t.replace("\r\n", "\n").replace('\r', "\n")))
                    .collect();
                ed.act(cx, |b| b.replace_keeping_selections(edits));
            }
            if let Some(msg) = out.status {
                ed.set_status(msg, cx);
            }
        }
        Err(e) => {
            crate::console::log(format!("Plugin error: {e}"));
            ed.set_status(format!("Plugin error: {e}"), cx)
        }
    }
}
