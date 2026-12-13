//! User settings and key bindings, read from `settings.json` and `keymap.json` in the config
//! folder. Both are JSON with `//` and `/* */` comments and trailing commas, like Sublime's.

use gpui::{Action, App, Global, KeyBinding, KeyBindingContextPredicate};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::LazyLock,
};

pub const SETTINGS_FILE: &str = "settings.json";
pub const KEYMAP_FILE: &str = "keymap.json";

// shortcut: tab_size and translate_tabs_to_spaces are not applied yet: the tab width is a
// constant in display.rs, minimap.rs and editor.rs (TAB). Route them once those share one value.
// shortcut: theme is not applied yet: highlight.rs loads one theme into a static at startup.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub font_family: String,
    pub font_size: f32,
    pub line_height: f32,
    #[allow(dead_code)]
    pub tab_size: usize,
    #[allow(dead_code)]
    pub translate_tabs_to_spaces: bool,
    #[allow(dead_code)]
    pub theme: String,
    pub minimap: bool,
    pub sidebar: bool,
    #[allow(dead_code)]
    pub word_wrap: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            font_family: "Consolas".into(),
            font_size: 15.,
            line_height: 22.,
            tab_size: 4,
            translate_tabs_to_spaces: true,
            theme: "base16-ocean.dark".into(),
            minimap: true,
            sidebar: true,
            word_wrap: false,
        }
    }
}

impl Settings {
    /// Pull numbers into ranges the editor can draw, so a half-typed value can't break layout.
    fn sanitized(mut self) -> Self {
        let num =
            |v: f32, lo: f32, hi: f32, def: f32| if v.is_finite() { v.clamp(lo, hi) } else { def };
        self.font_size = num(self.font_size, 6., 72., 15.);
        self.line_height = num(self.line_height, self.font_size, 200., 22.);
        self.tab_size = self.tab_size.clamp(1, 16);
        if self.font_family.trim().is_empty() {
            self.font_family = Settings::default().font_family;
        }
        self
    }
}

/// The config folder plus the settings read from it; a gpui Global.
pub struct Config {
    /// None if no config folder could be found; defaults are used then.
    pub dir: Option<PathBuf>,
    pub settings: Settings,
}

impl Global for Config {}

/// The current settings, or defaults if none were loaded (e.g. before startup finishes).
pub fn get(cx: &App) -> &Settings {
    static DEFAULT: LazyLock<Settings> = LazyLock::new(Settings::default);
    cx.try_global::<Config>().map_or(&DEFAULT, |c| &c.settings)
}

pub const DEFAULT_SETTINGS: &str = r#"// kiln settings. Saving this file applies it; remove a line to get its default back.
{
    "font_family": "Consolas",
    "font_size": 15,
    "line_height": 22,
    "minimap": true,
    // Whether the sidebar is shown when a window opens.
    "sidebar": true,

    // Not applied yet:
    "tab_size": 4,
    "translate_tabs_to_spaces": true,
    "theme": "base16-ocean.dark",
    "word_wrap": false,
}
"#;

pub const DEFAULT_KEYMAP: &str = r#"// kiln key bindings. Saving this file applies it; these win over the built-in bindings.
// "command" is an action name ("editor::DuplicateLine") or its snake_case form ("duplicate_line").
// "context" is optional ("Editor", "Workspace", "Sidebar", "FindBar", "Picker"); left out, it is
// the context the command is bound in by default. To put a window command (e.g. toggle_sidebar)
// on a key the editor already uses, add "context": "Editor" so it outranks the editor's binding.
[
    // { "keys": ["ctrl+shift+d"], "command": "duplicate_line" },
    // { "keys": ["ctrl+k", "ctrl+b"], "command": "toggle_sidebar" },
]
"#;

/// `<APPDATA>/kiln` on Windows, `$XDG_CONFIG_HOME/kiln` or `~/.config/kiln` elsewhere.
pub fn config_dir() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    Some(base?.join("kiln"))
}

/// Write the commented default for `name` into `dir` unless the file already exists.
pub fn ensure_file(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let path = dir.join(name);
    let text = if name == KEYMAP_FILE {
        DEFAULT_KEYMAP
    } else {
        DEFAULT_SETTINGS
    };
    std::fs::create_dir_all(dir)?;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut f) => std::io::Write::write_all(&mut f, text.as_bytes())?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    Ok(path)
}

/// Read `<dir>/settings.json`. Missing file: defaults. Unreadable or bad JSON: defaults and why.
pub fn load(dir: &Path) -> (Settings, Option<String>) {
    let text = match std::fs::read_to_string(dir.join(SETTINGS_FILE)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Settings::default(), None),
        Err(e) => return (Settings::default(), Some(format!("{SETTINGS_FILE}: {e}"))),
    };
    match parse_settings(&text) {
        Ok(s) => (s, None),
        Err(e) => (Settings::default(), Some(e)),
    }
}

fn parse_settings(text: &str) -> Result<Settings, String> {
    serde_json::from_str::<Settings>(&strip_jsonc(text))
        .map(Settings::sanitized)
        .map_err(|e| format!("{SETTINGS_FILE}: {e}"))
}

/// Remove `//` and `/* */` comments outside strings, and commas right before `]` or `}`.
/// Newlines are kept so parse errors point at the right line.
pub fn strip_jsonc(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push(c);
                while let Some(c) = chars.next() {
                    out.push(c);
                    match c {
                        '\\' => out.extend(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '/' if chars.peek() == Some(&'/') => {
                while chars.peek().is_some_and(|&c| c != '\n' && c != '\r') {
                    chars.next();
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    if c == '\n' {
                        out.push('\n');
                    }
                    prev = c;
                }
                out.push(' ');
            }
            ']' | '}' => {
                let kept = out.trim_end().len();
                if out[..kept].ends_with(',') {
                    out.remove(kept - 1);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// One keymap entry, with keys already in gpui form.
#[derive(Debug, PartialEq)]
pub struct UserBinding {
    pub keys: String,
    pub command: String,
    pub context: Option<String>,
    pub args: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawBinding {
    keys: Vec<String>,
    command: String,
    #[serde(default)]
    context: Option<String>,
    #[serde(default)]
    args: Option<serde_json::Value>,
}

/// Parse keymap.json text. A broken file is one error; a broken entry is skipped with an error.
pub fn parse_keymap(text: &str) -> (Vec<UserBinding>, Vec<String>) {
    let entries: Vec<serde_json::Value> = match serde_json::from_str(&strip_jsonc(text)) {
        Ok(v) => v,
        Err(e) => return (vec![], vec![format!("{KEYMAP_FILE}: {e}")]),
    };
    let mut errors = vec![];
    let bindings = entries
        .into_iter()
        .enumerate()
        .filter_map(|(i, v)| {
            let entry = serde_json::from_value::<RawBinding>(v)
                .map_err(|e| e.to_string())
                .and_then(|r| {
                    Ok(UserBinding {
                        keys: gpui_keys(&r.keys)?,
                        command: r.command,
                        context: r.context.filter(|c| !c.trim().is_empty()),
                        args: r.args,
                    })
                });
            entry
                .map_err(|e| errors.push(format!("{KEYMAP_FILE} entry {}: {e}", i + 1)))
                .ok()
        })
        .collect();
    (bindings, errors)
}

/// Sublime keys (`["ctrl+k", "ctrl+b"]`) as a gpui keystroke string (`"ctrl-k ctrl-b"`).
pub fn gpui_keys(keys: &[String]) -> Result<String, String> {
    if keys.is_empty() {
        return Err("no keys".into());
    }
    let strokes = keys
        .iter()
        .map(|k| {
            let k = k.trim().to_lowercase();
            // A literal plus key: "+" or "ctrl++".
            let (mods, key) = match k.strip_suffix('+') {
                Some(rest) if rest.is_empty() || rest.ends_with('+') => {
                    (rest.strip_suffix('+').unwrap_or(rest), "+")
                }
                _ => match k.rsplit_once('+') {
                    Some((m, key)) => (m, key),
                    None => ("", k.as_str()),
                },
            };
            let mut parts: Vec<&str> = if mods.is_empty() {
                vec![]
            } else {
                mods.split('+').collect()
            };
            parts.push(key);
            if parts.iter().any(|p| p.is_empty() || p.contains(' ')) {
                return Err(format!("bad key {k:?}"));
            }
            Ok(parts.join("-"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(strokes.join(" "))
}

/// The registered action `command` names: exact (`editor::DuplicateLine`), or the last part in
/// any case or snake_case (`duplicate_line`, `DuplicateLine`). Ambiguous names are an error.
pub fn resolve_command<'a>(command: &str, names: &[&'a str]) -> Result<&'a str, String> {
    let norm = |s: &str| s.replace('_', "").to_lowercase();
    let want = norm(command);
    let full = command.contains("::");
    let hits: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| {
            let part = if full {
                n
            } else {
                n.rsplit("::").next().unwrap_or(n)
            };
            norm(part) == want
        })
        .collect();
    match hits.as_slice() {
        [one] => Ok(one),
        [] => Err(format!("unknown command {command:?}")),
        many => Err(format!(
            "command {command:?} is ambiguous: {}",
            many.join(", ")
        )),
    }
}

/// Every built-in key binding.
pub fn default_bindings() -> Vec<KeyBinding> {
    let mut v = crate::editor::key_bindings();
    v.extend(crate::workspace::key_bindings());
    v.extend(crate::sidebar::key_bindings());
    v.extend(crate::findbar::key_bindings());
    v
}

/// Context for a user binding that names none: where `action` is bound by default, else where
/// its namespace's first default binding is. That outranks the default binding, since gpui ranks
/// deeper contexts first and, within one context, later bindings first.
fn default_context(
    action: &str,
    defaults: &[KeyBinding],
) -> Option<Rc<KeyBindingContextPredicate>> {
    let ns = |n: &str| n.rsplit_once("::").map(|(ns, _)| ns.to_string());
    let first = |pred: &dyn Fn(&str) -> bool| {
        defaults
            .iter()
            .find(|b| pred(b.action().name()))
            .map(|b| b.predicate())
    };
    first(&|n| n == action)
        .or_else(|| first(&|n| ns(n).is_some() && ns(n) == ns(action)))
        .flatten()
}

/// The default bindings plus the user's, built against the registered actions.
fn build_bindings(user: Vec<UserBinding>, cx: &App) -> (Vec<KeyBinding>, Vec<String>) {
    let defaults = default_bindings();
    let names = cx.all_action_names();
    let mut errors = vec![];
    let mut user_bindings = vec![];
    for u in user {
        let built = (|| -> Result<KeyBinding, String> {
            let name = resolve_command(&u.command, names)?;
            let action: Box<dyn Action> = cx
                .build_action(name, u.args)
                .map_err(|e| format!("{name}: {e}"))?;
            let context = match &u.context {
                Some(c) => Some(Rc::new(
                    KeyBindingContextPredicate::parse(c)
                        .map_err(|e| format!("context {c:?}: {e}"))?,
                )),
                None => default_context(name, &defaults),
            };
            KeyBinding::load(&u.keys, action, context, false, None, cx)
                .map_err(|e| format!("keys {:?}: {e}", u.keys))
        })();
        match built {
            Ok(b) => user_bindings.push(b),
            Err(e) => errors.push(format!("{KEYMAP_FILE}: {e}")),
        }
    }
    let mut all = defaults;
    all.extend(user_bindings); // added last, so they win over defaults in the same context
    (all, errors)
}

/// (Re)load both files from `dir`, store the settings and rebind every key. The default files
/// are written first if missing. Returns the problems found, joined, if any.
pub fn reload(dir: Option<PathBuf>, cx: &mut App) -> Option<String> {
    let mut errors = vec![];
    let mut settings = Settings::default();
    let mut user = vec![];
    if let Some(dir) = &dir {
        for name in [SETTINGS_FILE, KEYMAP_FILE] {
            if let Err(e) = ensure_file(dir, name) {
                errors.push(format!("{name}: {e}"));
            }
        }
        let (s, err) = load(dir);
        settings = s;
        errors.extend(err);
        match std::fs::read_to_string(dir.join(KEYMAP_FILE)) {
            Ok(text) => {
                let (u, errs) = parse_keymap(&text);
                user = u;
                errors.extend(errs);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => errors.push(format!("{KEYMAP_FILE}: {e}")),
        }
    }
    let (bindings, errs) = build_bindings(user, cx);
    errors.extend(errs);
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    cx.set_global(Config { dir, settings });
    cx.refresh_windows();
    (!errors.is_empty()).then(|| errors.join("; "))
}

/// Whether `path` is settings.json or keymap.json in the loaded config folder.
pub fn is_config_file(path: &Path, cx: &App) -> bool {
    let Some(dir) = cx.try_global::<Config>().and_then(|c| c.dir.as_deref()) else {
        return false;
    };
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    [SETTINGS_FILE, KEYMAP_FILE]
        .iter()
        .any(|name| canon(&dir.join(name)) == canon(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("kiln-settings-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn strip_jsonc_removes_comments() {
        let src = "{\n  // line\n  \"a\": 1, /* block */ \"b\": 2\n}";
        let v: serde_json::Value = serde_json::from_str(&strip_jsonc(src)).unwrap();
        assert_eq!(v, serde_json::json!({"a": 1, "b": 2}));
    }

    #[test]
    fn strip_jsonc_leaves_strings_alone() {
        let src = r#"{"url": "http://x//y", "c": "/* no */", "q": "say \"//hi\" \\", "z": "a\\"}"#;
        assert_eq!(strip_jsonc(src), src);
    }

    #[test]
    fn strip_jsonc_trailing_commas_nested() {
        let src = "{\"a\": [1, 2, [3,],], \"b\": {\"c\": {},},\n}";
        let v: serde_json::Value = serde_json::from_str(&strip_jsonc(src)).unwrap();
        assert_eq!(v, serde_json::json!({"a": [1, 2, [3]], "b": {"c": {}}}));
    }

    #[test]
    fn strip_jsonc_comma_then_comment_then_bracket() {
        let src = "[1, // one\n 2, /* two */\n]";
        let v: serde_json::Value = serde_json::from_str(&strip_jsonc(src)).unwrap();
        assert_eq!(v, serde_json::json!([1, 2]));
    }

    #[test]
    fn strip_jsonc_crlf_keeps_lines() {
        let src = "{\r\n  // c\r\n  /* a\r\n b */ \"x\": 1,\r\n}\r\n";
        let out = strip_jsonc(src);
        assert_eq!(out.matches('\n').count(), src.matches('\n').count());
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v, serde_json::json!({"x": 1}));
    }

    #[test]
    fn strip_jsonc_unterminated_does_not_panic() {
        strip_jsonc("{\"a\": \"open");
        strip_jsonc("{ /* open");
        strip_jsonc("\"\\");
        strip_jsonc("// \u{e9}\u{4e2d} only");
        assert_eq!(strip_jsonc("[\"\u{e9}\",]"), "[\"\u{e9}\"]");
    }

    #[test]
    fn default_templates_parse() {
        assert_eq!(parse_settings(DEFAULT_SETTINGS), Ok(Settings::default()));
        assert_eq!(parse_keymap(DEFAULT_KEYMAP), (vec![], vec![]));
    }

    #[test]
    fn partial_settings_keep_defaults() {
        let s =
            parse_settings("{ \"font_size\": 18, \"minimap\": false, \"unknown\": 1 }").unwrap();
        assert_eq!(s.font_size, 18.);
        assert!(!s.minimap);
        assert_eq!(s.font_family, "Consolas");
        assert_eq!(s.line_height, 22.);
    }

    #[test]
    fn settings_are_clamped() {
        let s = parse_settings(
            "{\"font_size\": 0, \"line_height\": -3, \"tab_size\": 0, \"font_family\": \" \"}",
        )
        .unwrap();
        assert_eq!((s.font_size, s.line_height, s.tab_size), (6., 6., 1));
        assert_eq!(s.font_family, "Consolas");
    }

    #[test]
    fn load_missing_bad_and_good() {
        let d = tmp_dir("load");
        assert_eq!(load(&d), (Settings::default(), None));
        std::fs::write(d.join(SETTINGS_FILE), "{ \"font_size\": }").unwrap();
        let (s, err) = load(&d);
        assert_eq!(s, Settings::default());
        assert!(err.unwrap().contains("settings.json"));
        std::fs::write(d.join(SETTINGS_FILE), "{ \"sidebar\": false, }").unwrap();
        let (s, err) = load(&d);
        assert!(!s.sidebar && err.is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn ensure_file_never_overwrites() {
        let d = tmp_dir("ensure").join("kiln");
        let p = ensure_file(&d, SETTINGS_FILE).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), DEFAULT_SETTINGS);
        std::fs::write(&p, "{}").unwrap();
        ensure_file(&d, SETTINGS_FILE).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{}");
        let k = ensure_file(&d, KEYMAP_FILE).unwrap();
        assert_eq!(std::fs::read_to_string(&k).unwrap(), DEFAULT_KEYMAP);
        std::fs::remove_dir_all(d.parent().unwrap()).unwrap();
    }

    #[test]
    fn key_conversion() {
        let k = |v: &[&str]| gpui_keys(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(k(&["ctrl+shift+d"]), Ok("ctrl-shift-d".into()));
        assert_eq!(k(&["ctrl+k", "ctrl+b"]), Ok("ctrl-k ctrl-b".into()));
        assert_eq!(k(&["F3"]), Ok("f3".into()));
        assert_eq!(k(&["ctrl++"]), Ok("ctrl-+".into()));
        assert_eq!(k(&["+"]), Ok("+".into()));
        assert!(k(&[]).is_err());
        assert!(k(&["ctrl+"]).is_err());
        assert!(k(&[""]).is_err());
        assert!(k(&["ctrl++a"]).is_err());
    }

    #[test]
    fn keymap_parsing_skips_bad_entries() {
        let text = r#"[
            { "keys": ["ctrl+shift+d"], "command": "duplicate_line" }, // dup
            { "keys": ["ctrl+k", "ctrl+b"], "command": "workspace::ToggleSidebar", "context": "Workspace" },
            { "command": "no_keys" },
            { "keys": [], "command": "empty" },
            { "keys": ["f5"], "command": "x", "args": {"n": 1} },
        ]"#;
        let (b, errs) = parse_keymap(text);
        assert_eq!(b.len(), 3);
        assert_eq!(b[0].keys, "ctrl-shift-d");
        assert_eq!(b[0].context, None);
        assert_eq!(b[1].keys, "ctrl-k ctrl-b");
        assert_eq!(b[1].context.as_deref(), Some("Workspace"));
        assert_eq!(b[2].args, Some(serde_json::json!({"n": 1})));
        assert_eq!(errs.len(), 2);
        assert!(errs[0].contains("entry 3"));
        let (b, errs) = parse_keymap("{ not an array }");
        assert!(b.is_empty() && errs.len() == 1);
    }

    fn context_of(action: &str) -> Option<String> {
        default_context(action, &default_bindings()).map(|p| format!("{p}"))
    }

    #[test]
    fn default_contexts() {
        assert_eq!(
            context_of("editor::DuplicateLine").as_deref(),
            Some("Editor")
        );
        assert_eq!(
            context_of("workspace::OpenSettings").as_deref(),
            Some("Workspace")
        );
        assert_eq!(context_of("workspace::PickerUp").as_deref(), Some("Picker"));
        assert_eq!(context_of("nowhere::Thing"), None);
    }

    #[test]
    fn template_commands_resolve_against_real_actions() {
        let defaults = default_bindings();
        let mut names: Vec<&str> = defaults.iter().map(|b| b.action().name()).collect();
        names.push("workspace::OpenSettings");
        names.push("workspace::OpenKeyBindings");
        names.sort();
        names.dedup();
        assert_eq!(
            resolve_command("duplicate_line", &names),
            Ok("editor::DuplicateLine")
        );
        assert_eq!(
            resolve_command("toggle_sidebar", &names),
            Ok("workspace::ToggleSidebar")
        );
        assert_eq!(
            resolve_command("open_settings", &names),
            Ok("workspace::OpenSettings")
        );
    }

    /// Which action the keymap picks for `keys` with an editor focused inside the workspace.
    fn winner(user: KeyBinding, keys: &'static str) -> String {
        let mut all = default_bindings();
        all.push(user);
        let keymap = gpui::Keymap::new(all);
        let input = [gpui::Keystroke::parse(keys).unwrap()];
        let stack = [
            gpui::KeyContext::parse("Workspace").unwrap(),
            gpui::KeyContext::parse("Editor").unwrap(),
        ];
        let (found, _) = keymap.bindings_for_input(&input, &stack);
        found[0].action().name().to_string()
    }

    #[test]
    fn user_binding_beats_default_in_its_inferred_context() {
        use crate::{editor::DeleteLine, workspace::ToggleSidebar};
        // An editor command on an editor key: inferred "Editor", so the user's wins.
        let c = context_of("editor::DeleteLine");
        let b = KeyBinding::new("ctrl-shift-d", DeleteLine, c.as_deref());
        assert_eq!(winner(b, "ctrl-shift-d"), "editor::DeleteLine");
        // A workspace command on an editor key loses to the deeper Editor default...
        let c = context_of("workspace::ToggleSidebar");
        let b = KeyBinding::new("ctrl-shift-d", ToggleSidebar, c.as_deref());
        assert_eq!(winner(b, "ctrl-shift-d"), "editor::DuplicateLine");
        // ...unless the entry says "context": "Editor"; the action still bubbles to the workspace.
        let b = KeyBinding::new("ctrl-shift-d", ToggleSidebar, Some("Editor"));
        assert_eq!(winner(b, "ctrl-shift-d"), "workspace::ToggleSidebar");
    }

    #[test]
    fn command_resolution() {
        let names = [
            "editor::DuplicateLine",
            "workspace::ToggleSidebar",
            "sidebar::SelectNext",
            "findbar::SelectNext",
        ];
        assert_eq!(
            resolve_command("duplicate_line", &names),
            Ok("editor::DuplicateLine")
        );
        assert_eq!(
            resolve_command("DuplicateLine", &names),
            Ok("editor::DuplicateLine")
        );
        assert_eq!(
            resolve_command("editor::DuplicateLine", &names),
            Ok("editor::DuplicateLine")
        );
        assert_eq!(
            resolve_command("sidebar::select_next", &names),
            Ok("sidebar::SelectNext")
        );
        assert!(resolve_command("workspace::DuplicateLine", &names).is_err());
        assert!(
            resolve_command("nope", &names)
                .unwrap_err()
                .contains("unknown")
        );
        assert!(
            resolve_command("select_next", &names)
                .unwrap_err()
                .contains("ambiguous")
        );
    }
}
