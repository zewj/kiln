//! User settings and key bindings, read from `settings.json` and `keymap.json` in the config
//! folder. Both are JSON with `//` and `/* */` comments and trailing commas, like Sublime's.

use gpui::{Action, App, Global, KeyBinding, KeyBindingContextPredicate, actions};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::LazyLock,
};

pub const SETTINGS_FILE: &str = "settings.json";
pub const KEYMAP_FILE: &str = "keymap.json";

// shortcut: tab_size does not reach the minimap (minimap.rs TAB); pass Buffer::indent_style there.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Sublime's name for it, `font_face`, works too and wins (`parse_with`).
    pub font_family: String,
    pub font_size: f32,
    pub line_height: f32,
    pub tab_size: usize,
    pub translate_tabs_to_spaces: bool,
    /// Use a file's own tabs or space width when it has indented lines.
    pub detect_indentation: bool,
    pub theme: String,
    /// Shade the caret's line.
    pub highlight_line: bool,
    pub minimap: bool,
    pub sidebar: bool,
    pub word_wrap: bool,
    /// Columns to draw vertical rulers at.
    pub rulers: Vec<usize>,
    /// Wrap column when word wrap is on; 0 wraps at the window edge.
    pub wrap_width: usize,
    /// Spell check new tabs; F6 flips it per tab.
    pub spell_check: bool,
    pub auto_complete: bool,
    /// Typing `</` in HTML/XML completes the closing tag.
    pub auto_close_tags: bool,
    pub trim_trailing_white_space_on_save: bool,
    pub ensure_newline_at_eof_on_save: bool,
    pub hot_exit: bool,
    /// Gutter marks of changes against the saved file, or git HEAD for "auto".
    pub mini_diff: MiniDiff,
    /// User build systems; each replaces the built-ins for its extensions.
    pub build_systems: Vec<crate::build::UserBuildSystem>,
    /// Language servers by syntax name; a user entry is merged over the default one.
    #[serde(deserialize_with = "lsp_servers")]
    pub lsp: BTreeMap<String, LspServer>,
    /// Folder names (globs) left out of the sidebar, Goto Anything, Find in Files and the index.
    pub folder_exclude_patterns: Vec<String>,
    /// File names (globs) left out of the same.
    pub file_exclude_patterns: Vec<String>,
    /// File names (globs) only Goto Anything and Find in Files leave out.
    pub binary_file_patterns: Vec<String>,
    /// vi key bindings (vintage.rs).
    pub vintage: bool,
    /// With `vintage`, new tabs start in command mode rather than insert mode.
    pub vintage_start_in_command_mode: bool,
    /// With `vintage`, yanks and deletes go to the system clipboard and `p` pastes from it;
    /// off, they use vi's own register.
    pub vintage_use_clipboard: bool,
    /// The menu bar under the title bar; "View: Toggle Menu" flips it per window.
    pub menu_visible: bool,
    /// Git branch in the status bar and file marks in the sidebar; off spawns no git.
    pub show_git_status: bool,
    /// The sidebar lists the open tabs (OPEN FILES) above the folders.
    pub show_open_files: bool,
    /// Resting the mouse on a symbol shows a popup of its definitions.
    pub show_definitions: bool,
    /// Underline the bracket pair around a lone caret.
    pub match_brackets: bool,
    /// Outline other copies of the word at the caret or of the selection.
    pub match_selection: bool,
    /// Line numbers in the gutter.
    pub line_numbers: bool,
    /// The gutter: line numbers, fold arrows, bookmarks and change marks.
    pub gutter: bool,
    /// Caret width in pixels beyond 1.
    pub caret_extra_width: f32,
    /// Copy and cut with only carets take their whole lines; off, they do nothing.
    pub copy_with_empty_selection: bool,
    /// The file's full path in the title bar, not just its name.
    pub show_full_path: bool,
    /// Typing a bracket or quote adds its closer, typing the closer steps over it, and
    /// Backspace between an empty pair deletes both.
    pub auto_match_enabled: bool,
    /// Scroll until the last line is at the top; off, only until it is at the bottom.
    pub scroll_past_end: bool,
    /// Extra pixels above and below each line of text.
    pub line_padding_top: f32,
    pub line_padding_bottom: f32,
    /// Chars that end a word, besides white space: double-click, Ctrl+Left/Right, Ctrl+D,
    /// the word highlight and completion.
    pub word_separators: String,
    /// Dots for spaces and arrows for tabs.
    pub draw_white_space: DrawWhiteSpace,
    /// Save a file when its tab or the window loses focus (not untitled or deleted files).
    pub save_on_focus_lost: bool,
    /// Line ending of new files.
    pub default_line_ending: DefaultLineEnding,
    /// The file's encoding in the status bar.
    pub show_encoding: bool,
    /// The file's line endings in the status bar.
    pub show_line_endings: bool,
    /// Shift+Tab always unindents; off, it unindents only in a line's indentation or with a
    /// selection over several lines, and inserts a tab elsewhere.
    pub shift_tab_unindent: bool,
    /// Enter keeps the line's indentation.
    pub auto_indent: bool,
    /// Enter after an opening bracket indents one level more.
    pub smart_indent: bool,
    /// Tint the tabs of files with unsaved changes.
    pub highlight_modified_tabs: bool,
    /// Closing the last tab closes the window, unless it has a folder open.
    pub close_windows_when_empty: bool,
    /// A window that was full screen when the session was saved opens full screen.
    pub remember_full_screen: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LspServer {
    pub command: Vec<String>,
    pub enabled: bool,
}

fn default_lsp() -> BTreeMap<String, LspServer> {
    let s = |name: &str, command: &[&str], enabled| {
        let command = command.iter().map(|a| a.to_string()).collect();
        (name.to_string(), LspServer { command, enabled })
    };
    let ts = ["typescript-language-server", "--stdio"];
    BTreeMap::from([
        s("Rust", &["rust-analyzer"], true),
        s("Python", &["pyright-langserver", "--stdio"], false),
        s("TypeScript", &ts, false),
        s("JavaScript", &ts, false),
        s("C", &["clangd"], false),
        s("C++", &["clangd"], false),
    ])
}

fn lsp_servers<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, LspServer>, D::Error> {
    #[derive(Deserialize)]
    struct Partial {
        command: Option<Vec<String>>,
        enabled: Option<bool>,
    }
    let mut all = default_lsp();
    for (name, p) in BTreeMap::<String, Partial>::deserialize(d)? {
        let e = all.entry(name).or_insert(LspServer {
            command: vec![],
            enabled: true,
        });
        e.command = p.command.unwrap_or(std::mem::take(&mut e.command));
        e.enabled = p.enabled.unwrap_or(e.enabled);
    }
    Ok(all)
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            font_family: "Consolas".into(),
            font_size: 15.,
            line_height: 22.,
            tab_size: 4,
            translate_tabs_to_spaces: true,
            detect_indentation: true,
            theme: crate::highlight::DEFAULT_THEME.into(),
            highlight_line: true,
            minimap: true,
            sidebar: true,
            word_wrap: false,
            rulers: vec![],
            wrap_width: 0,
            spell_check: false,
            auto_complete: true,
            auto_close_tags: true,
            trim_trailing_white_space_on_save: false,
            ensure_newline_at_eof_on_save: false,
            hot_exit: true,
            mini_diff: MiniDiff::Saved,
            build_systems: vec![],
            lsp: default_lsp(),
            folder_exclude_patterns: strings(&[
                ".git",
                ".svn",
                ".hg",
                "CVS",
                "node_modules",
                "target",
            ]),
            file_exclude_patterns: strings(&["*.pyc", "*.exe", "*.dll", "*.obj", "*.o", "*.pdb"]),
            binary_file_patterns: strings(&[
                "*.jpg", "*.jpeg", "*.png", "*.gif", "*.ttf", "*.tga", "*.dds", "*.ico", "*.eot",
                "*.pdf", "*.swf", "*.jar", "*.zip",
            ]),
            vintage: false,
            vintage_start_in_command_mode: false,
            vintage_use_clipboard: false,
            menu_visible: true,
            show_git_status: true,
            show_open_files: false,
            show_definitions: true,
            match_brackets: true,
            match_selection: true,
            line_numbers: true,
            gutter: true,
            caret_extra_width: 1.,
            copy_with_empty_selection: true,
            show_full_path: false,
            auto_match_enabled: true,
            scroll_past_end: true,
            line_padding_top: 0.,
            line_padding_bottom: 0.,
            word_separators: WORD_SEPARATORS.into(),
            draw_white_space: DrawWhiteSpace::default(),
            save_on_focus_lost: false,
            default_line_ending: DefaultLineEnding::System,
            show_encoding: true,
            show_line_endings: true,
            shift_tab_unindent: true,
            auto_indent: true,
            smart_indent: true,
            highlight_modified_tabs: false,
            close_windows_when_empty: false,
            remember_full_screen: false,
        }
    }
}

/// `mini_diff`: true (against the file as last loaded or saved), false (off), or "auto"
/// (against git HEAD when the file is in a repository, else as true).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "serde_json::Value")]
pub enum MiniDiff {
    Off,
    Saved,
    Git,
}

impl TryFrom<serde_json::Value> for MiniDiff {
    type Error = String;
    fn try_from(v: serde_json::Value) -> Result<Self, String> {
        match v {
            serde_json::Value::Bool(true) => Ok(Self::Saved),
            serde_json::Value::Bool(false) => Ok(Self::Off),
            serde_json::Value::String(s) if s == "auto" => Ok(Self::Git),
            v => Err(format!(
                "mini_diff: expected true, false or \"auto\", got {v}"
            )),
        }
    }
}

/// `default_line_ending`: "system" (CRLF on Windows, else LF), "windows" or "unix".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefaultLineEnding {
    System,
    Windows,
    Unix,
}

impl DefaultLineEnding {
    /// Whether new files are written with CRLF.
    pub fn crlf(self) -> bool {
        match self {
            Self::System => cfg!(windows),
            Self::Windows => true,
            Self::Unix => false,
        }
    }
}

/// Sublime's default `word_separators`.
pub const WORD_SEPARATORS: &str = "./\\()\"'-:,.;<>~!@#$%^&*|+=[]{}`~?";

/// Where `draw_white_space` marks spaces and tabs: "none", "selection", "all", or Sublime 4's
/// list of "selection", "leading", "trailing" and "all".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(try_from = "serde_json::Value")]
pub struct DrawWhiteSpace {
    pub selection: bool,
    pub leading: bool,
    pub trailing: bool,
    pub all: bool,
}

impl DrawWhiteSpace {
    pub fn none(&self) -> bool {
        *self == Self::default()
    }
}

impl TryFrom<serde_json::Value> for DrawWhiteSpace {
    type Error = String;
    fn try_from(v: serde_json::Value) -> Result<Self, String> {
        use serde_json::Value;
        let words = match &v {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) => a.iter().map(|w| w.as_str().unwrap_or("?")).collect(),
            _ => vec!["?"],
        };
        let mut d = Self::default();
        for w in words {
            match w {
                "none" => {}
                "selection" => d.selection = true,
                "leading" => d.leading = true,
                "trailing" => d.trailing = true,
                "all" => d.all = true,
                // Sublime 4's white space between words: not drawn here.
                "isolated" | "enclosed" => {}
                _ => {
                    return Err(format!(
                        "draw_white_space: expected \"none\", \"selection\", \"all\" or a list \
                         of \"selection\", \"leading\", \"trailing\", \"all\", got {v}"
                    ));
                }
            }
        }
        Ok(d)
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
        self.caret_extra_width = num(self.caret_extra_width, 0., 10., 1.);
        self.line_padding_top = num(self.line_padding_top, 0., 50., 0.);
        self.line_padding_bottom = num(self.line_padding_bottom, 0., 50., 0.);
        if self.font_family.trim().is_empty() {
            self.font_family = Settings::default().font_family;
        }
        self
    }
}

/// `file` zoomed by `steps` points of font size, line height scaled to match.
pub fn zoomed(file: &Settings, steps: i32) -> Settings {
    let mut s = file.clone();
    s.font_size = (file.font_size + steps as f32).clamp(6., 72.);
    s.line_height = file.line_height * s.font_size / file.font_size;
    s
}

/// Char-range edits (ascending, disjoint) that trim trailing spaces and tabs from every line
/// and/or end a non-empty text with a newline. Nothing but spaces and tabs is ever removed.
pub fn save_edits(text: &str, trim: bool, final_newline: bool) -> Vec<(Range<usize>, String)> {
    let mut edits: Vec<(Range<usize>, String)> = vec![];
    let mut start = 0; // char index of the current line
    let mut last_kept = 0; // chars the last line keeps
    for line in text.split('\n') {
        let len = line.chars().count();
        let blank = line
            .chars()
            .rev()
            .take_while(|&c| c == ' ' || c == '\t')
            .count();
        let end = start + len;
        if trim && blank > 0 {
            edits.push((end - blank..end, String::new()));
        }
        last_kept = if trim { len - blank } else { len };
        start = end + 1;
    }
    let total = start - 1;
    // An emptied last line means the text already ends in a newline, or is blank.
    if final_newline && last_kept > 0 {
        match edits.last_mut() {
            Some((r, ins)) if r.end == total => ins.push('\n'),
            _ => edits.push((total..total, "\n".into())),
        }
    }
    edits
}

actions!(
    settings,
    [ZoomIn, ZoomOut, ZoomReset, SelectColorScheme, SelectFont]
);

/// The installed font families whose 'i' is as wide as their 'W', sorted.
pub fn monospace_fonts(ts: &gpui::TextSystem) -> Vec<String> {
    let mut names = ts.all_font_names();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names.retain(|n| {
        let id = ts.resolve_font(&gpui::font(n.clone()));
        let w = |c| ts.advance(id, gpui::px(16.), c).ok().map(|s| s.width);
        w('i').is_some() && w('i') == w('W')
    });
    names
}

/// Zoom keys. Windows may report ctrl-+ as `ctrl-+`, `ctrl-=`, `ctrl-shift-=` or `ctrl-shift-+`.
pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("ctrl-=", ZoomIn, None),
        KeyBinding::new("ctrl-+", ZoomIn, None),
        KeyBinding::new("ctrl-shift-=", ZoomIn, None),
        KeyBinding::new("ctrl-shift-+", ZoomIn, None),
        KeyBinding::new("ctrl--", ZoomOut, None),
        KeyBinding::new("ctrl-0", ZoomReset, None),
    ]
}

/// Zoom by `delta` steps, or back to settings.json's size for `None`. In memory only: the zoom
/// survives a settings reload but not a restart, and settings.json is never written.
fn zoom(delta: Option<i32>, cx: &mut App) {
    let Some(c) = cx.try_global::<Config>() else {
        return;
    };
    let steps = delta.map_or(0, |d| c.zoom + d);
    let s = zoomed(&c.file, steps);
    if delta.is_some() && s.font_size == c.settings.font_size {
        return; // at a limit: don't pile up steps that would have to be undone
    }
    let c = cx.global_mut::<Config>();
    c.zoom = steps;
    c.settings = s;
    cx.refresh_windows();
}

/// The config folder plus the settings read from it; a gpui Global.
pub struct Config {
    /// None if no config folder could be found; defaults are used then.
    pub dir: Option<PathBuf>,
    /// What the editor uses: `file` with the zoom applied.
    pub settings: Settings,
    /// As read from settings.json.
    file: Settings,
    /// Font size steps from ctrl-= / ctrl--.
    zoom: i32,
    /// The open project's settings, over settings.json.
    overrides: Overrides,
    /// Each syntax file's settings, resolved (`load_syntaxes`); read by `for_syntax`.
    syntax: Vec<(String, Settings)>,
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
    // Extra pixels above and below each line of text.
    "line_padding_top": 0,
    "line_padding_bottom": 0,
    // Caret width in pixels beyond 1.
    "caret_extra_width": 1,
    // Line numbers in the gutter.
    "line_numbers": true,
    // The gutter: line numbers, fold arrows, bookmarks and change marks. false hides it all.
    "gutter": true,
    // Dots for spaces and arrows for tabs: "none", "selection" (inside selections), "all",
    // or a list of "selection", "leading" (indentation), "trailing" and "all".
    "draw_white_space": "none",
    // Scroll until the last line is at the top of the view. false: only until it is at the bottom.
    "scroll_past_end": true,
    // Underline the bracket pair around the caret.
    "match_brackets": true,
    // Outline other copies of the word at the caret, or of the selected text.
    "match_selection": true,
    "minimap": true,
    // Whether the sidebar is shown when a window opens.
    "sidebar": true,
    // Whether the menu bar is shown when a window opens; "View: Toggle Menu" flips it, and Alt
    // or F10 shows it while it is hidden.
    "menu_visible": true,
    // The git branch in the status bar, and modified, new, staged and ignored files marked in
    // the sidebar. false: git is never run.
    "show_git_status": true,
    // List the open files in the sidebar, above the folders.
    "show_open_files": false,
    // The file's full path in the title bar. false: just its name.
    "show_full_path": false,
    // base16-ocean.dark, base16-eighties.dark, base16-mocha.dark, base16-ocean.light,
    // InspiredGitHub, Solarized (dark), Solarized (light), or the name of a .tmTheme file in
    // the Themes folder next to this file. "UI: Select Color Scheme" previews them.
    "theme": "base16-ocean.dark",
    // Shade the line the caret is on.
    "highlight_line": true,
    // Tab width, and how many spaces the Tab key inserts.
    "tab_size": 4,
    // false: the Tab key inserts a tab character.
    "translate_tabs_to_spaces": true,
    // Follow a file's own indentation (tabs, or 2/4/8 spaces) over the two settings above.
    "detect_indentation": true,
    "trim_trailing_white_space_on_save": false,
    "ensure_newline_at_eof_on_save": false,
    // Save a file when its tab or the window loses focus. Untitled and deleted files are skipped.
    "save_on_focus_lost": false,
    // Line ending of new files: "system" (CRLF on Windows, LF elsewhere), "windows" or "unix".
    "default_line_ending": "system",
    // The file's encoding and line endings in the status bar.
    "show_encoding": true,
    "show_line_endings": true,
    // Shift+Tab always unindents. false: it unindents only in a line's indentation or with a
    // selection over several lines, and inserts a tab elsewhere (Ctrl+[ always unindents).
    "shift_tab_unindent": true,
    // Enter keeps the line's indentation; smart_indent adds a level after an opening bracket.
    "auto_indent": true,
    "smart_indent": true,
    // Tint the tabs of files with unsaved changes.
    "highlight_modified_tabs": false,
    // Closing the last tab closes the window, unless a folder is open in it.
    "close_windows_when_empty": false,
    // A window that was full screen when kiln closed reopens full screen.
    "remember_full_screen": false,
    // Per-syntax settings go in "<Syntax>.sublime-settings" next to this file, e.g.
    // Python.sublime-settings; "Preferences: Settings - Syntax Specific" opens it.
    // Copy and cut with nothing selected take the caret's whole line. false: they do nothing.
    "copy_with_empty_selection": true,
    // Typing a bracket or quote adds its closer, typing the closer steps over it, and Backspace
    // between an empty pair deletes both.
    "auto_match_enabled": true,
    // Chars that end a word, besides white space: for double-click, Ctrl+Left/Right, Ctrl+D,
    // the word highlight and completion.
    "word_separators": "./\\()\"'-:,.;<>~!@#$%^&*|+=[]{}`~?",
    // Closing the window keeps unsaved changes without asking, and the next launch without a
    // file argument reopens the files, panes and unsaved text. false: ask, and don't restore.
    "hot_exit": true,
    // Ctrl+B build commands, replacing the built-in ones for the extensions in "selector".
    // Variables: $file, $file_path, $file_name, $file_base_name, $folder. For example:
    // "build_systems": [{ "selector": "py", "cmd": ["py", "-3", "-u", "$file"], "working_dir": "$file_path" }],
    // Suggest words from the file while typing; Ctrl+Space asks for them any time.
    "auto_complete": true,
    // In HTML/XML, typing </ completes the closing tag.
    "auto_close_tags": true,
    // Resting the mouse on a symbol shows where it is defined in the project.
    "show_definitions": true,
    // Wrap long lines at the window edge. Alt+Shift+W (Toggle Word Wrap) flips it per tab.
    "word_wrap": false,
    // Columns to draw vertical rulers at, e.g. [80, 100]. Alt+Q wraps at the first one.
    "rulers": [],
    // With word wrap on, wrap at this column (or the window edge if narrower). 0: the window edge.
    "wrap_width": 0,
    // Underline misspelled words (comments and strings in code). F6 flips it per tab.
    "spell_check": false,
    // Gutter marks for changed lines, against the file as last saved. "auto": against the
    // git HEAD version when the file is in a git repository. false: off.
    "mini_diff": true,
    // vi key bindings: Esc leaves insert mode for command mode. Off by default, as in Sublime.
    "vintage": false,
    // With "vintage", new tabs start in command mode instead of insert mode.
    "vintage_start_in_command_mode": false,
    // With "vintage", yanks and deletes go to the system clipboard and p pastes from it. Off,
    // as in Sublime, they use vi's own register.
    "vintage_use_clipboard": false,
    // Language servers by syntax name, started on the first file of that syntax. An entry here
    // is merged over the built-in one: "Rust" (rust-analyzer) is on; "Python" (pyright),
    // "TypeScript"/"JavaScript" (typescript-language-server), "C"/"C++" (clangd) are off.
    // "lsp": { "Python": { "enabled": true }, "Go": { "command": ["gopls"] } },
    // Names hidden from the sidebar, Goto Anything, Find in Files and Goto Symbol in Project;
    // `*` and `?` are wildcards. Binary files are only left out of Goto Anything and Find in Files.
    "folder_exclude_patterns": [".git", ".svn", ".hg", "CVS", "node_modules", "target"],
    "file_exclude_patterns": ["*.pyc", "*.exe", "*.dll", "*.obj", "*.o", "*.pdb"],
    // "binary_file_patterns": ["*.jpg", "*.png", "*.zip"],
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
    let text = match name.strip_suffix(SYNTAX_EXT) {
        _ if name == KEYMAP_FILE => DEFAULT_KEYMAP.to_string(),
        Some(syntax) => syntax_template(syntax),
        None => DEFAULT_SETTINGS.to_string(),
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

/// Read `<dir>/settings.json`, `overrides` on top. Missing file: defaults. Unreadable or bad
/// JSON: defaults and why.
pub fn load(dir: &Path, overrides: &Overrides) -> (Settings, Option<String>) {
    let text = match std::fs::read_to_string(dir.join(SETTINGS_FILE)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return (Settings::default(), Some(format!("{SETTINGS_FILE}: {e}"))),
    };
    match parse_with(&text, overrides) {
        Ok(s) => s,
        Err(e) => (Settings::default(), Some(e)),
    }
}

#[cfg(test)]
fn parse_settings(text: &str) -> Result<Settings, String> {
    parse_with(text, &Default::default()).map(|(s, _)| s)
}

fn parse_with(text: &str, overrides: &Overrides) -> Result<(Settings, Option<String>), String> {
    parse_layers(text, &Overrides::new(), overrides)
}

/// Settings from settings.json `text`, a syntax file's checked `syntax` layer over it (see
/// `syntax_layer`), and a project's `overrides` on top; their `build_systems` are added to
/// the user's.
fn parse_layers(
    text: &str,
    syntax: &Overrides,
    overrides: &Overrides,
) -> Result<(Settings, Option<String>), String> {
    use serde_json::Value;
    let mut v = if text.trim().is_empty() {
        Value::Object(Default::default())
    } else {
        serde_json::from_str::<Value>(&strip_jsonc(text))
            .map_err(|e| format!("{SETTINGS_FILE}: {e}"))?
    };
    if let Value::Object(user) = &mut v {
        user.extend(syntax.iter().map(|(k, x)| (k.clone(), x.clone())));
    }
    let parse = |v: &Value| {
        let mut v = v.clone();
        if let Value::Object(m) = &mut v
            && let Some(face) = m.remove("font_face")
        {
            m.insert("font_family".into(), face);
        }
        serde_json::from_value::<Settings>(v)
    };
    let mut good = parse(&v).map_err(|e| format!("{SETTINGS_FILE}: {e}"))?;
    let (mut v, mut dropped) = (v, vec![]);
    // One key at a time, so a project value kiln can't use loses only that key.
    for (k, o) in overrides {
        // A project file must not pick a program kiln runs on its own (build systems only
        // run on an explicit Ctrl+B, as in Sublime), nor turn on auto-saving in every window.
        // `set_overrides` says so, once.
        if PROJECT_REFUSED.iter().any(|(r, _)| r == k) {
            continue;
        }
        let mut next = v.clone();
        if let Value::Object(user) = &mut next {
            match (user.get_mut(k), o) {
                (Some(Value::Array(mine)), Value::Array(more)) if k == "build_systems" => {
                    mine.extend(more.iter().cloned())
                }
                _ => {
                    user.insert(k.clone(), o.clone());
                }
            }
        }
        match parse(&next) {
            Ok(s) => (good, v) = (s, next),
            Err(e) => dropped.push(format!("project setting {k:?} ignored: {e}")),
        }
    }
    Ok((
        good.sanitized(),
        (!dropped.is_empty()).then(|| dropped.join("; ")),
    ))
}

/// Settings a project may not set, and why: they name a program kiln starts by itself, or
/// would change every window (project overrides are app-wide) behind the user's back.
const PROJECT_REFUSED: &[(&str, &str)] = &[
    ("lsp", "language servers come from your user settings"),
    (
        "save_on_focus_lost",
        "auto-saving is turned on in your user settings",
    ),
];

/// A project's `settings`, keyed by setting name.
pub type Overrides = serde_json::Map<String, serde_json::Value>;

/// Syntax-specific settings files: `<syntax name>.sublime-settings` in the config folder.
pub const SYNTAX_EXT: &str = ".sublime-settings";

/// The keys a syntax file may set: the ones that belong to a view rather than the window.
pub const SYNTAX_KEYS: &[&str] = &[
    "tab_size",
    "translate_tabs_to_spaces",
    "detect_indentation",
    "word_wrap",
    "wrap_width",
    "rulers",
    "trim_trailing_white_space_on_save",
    "ensure_newline_at_eof_on_save",
    "draw_white_space",
    "word_separators",
    "auto_match_enabled",
    "spell_check",
    "auto_complete",
    "auto_indent",
    "smart_indent",
    "shift_tab_unindent",
];

/// The usable keys of syntax file `file`'s `text`, and why the others were dropped. A key
/// outside `SYNTAX_KEYS` or with a value kiln can't use is dropped alone.
fn syntax_layer(file: &str, text: &str) -> (Overrides, Vec<String>) {
    use serde_json::Value;
    let (mut layer, mut errs) = (Overrides::new(), vec![]);
    if text.trim().is_empty() {
        return (layer, errs);
    }
    let all = match serde_json::from_str::<Value>(&strip_jsonc(text)) {
        Ok(Value::Object(m)) => m,
        Ok(_) => return (layer, vec![format!("{file}: expected an object {{ ... }}")]),
        Err(e) => return (layer, vec![format!("{file}: {e}")]),
    };
    for (k, x) in all {
        if !SYNTAX_KEYS.contains(&k.as_str()) {
            errs.push(format!("{file}: {k:?} ignored: not a per-syntax setting"));
            continue;
        }
        let one = Value::Object(Overrides::from_iter([(k.clone(), x.clone())]));
        match serde_json::from_value::<Settings>(one) {
            Ok(_) => {
                layer.insert(k, x);
            }
            Err(e) => errs.push(format!("{file}: {k:?} ignored: {e}")),
        }
    }
    (layer, errs)
}

/// Each syntax file in `dir` resolved to full settings (defaults < settings.json < the syntax
/// file < the project's `SYNTAX_KEYS` in `overrides`), by syntax name, and the problems found
/// in them. Only those keys are read from the result, so no other project key reaches it.
pub fn load_syntaxes(dir: &Path, overrides: &Overrides) -> (Vec<(String, Settings)>, Vec<String>) {
    let overrides: Overrides = (overrides.iter())
        .filter(|(k, _)| SYNTAX_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let overrides = &overrides;
    let user = std::fs::read_to_string(dir.join(SETTINGS_FILE)).unwrap_or_default();
    let (mut all, mut errs) = (vec![], vec![]);
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let Some(name) = file.strip_suffix(SYNTAX_EXT).filter(|n| !n.is_empty()) else {
            continue;
        };
        let text = match std::fs::read_to_string(entry.path()) {
            Ok(t) => t,
            Err(e) => {
                errs.push(format!("{file}: {e}"));
                continue;
            }
        };
        let (layer, e) = syntax_layer(&file, &text);
        errs.extend(e);
        // A broken settings.json is reported by `load`; the syntax file still applies.
        let resolved =
            parse_layers(&user, &layer, overrides).or_else(|_| parse_layers("", &layer, overrides));
        if let Ok((s, _)) = resolved {
            all.push((name.to_string(), s));
        }
    }
    (all, errs)
}

/// `c`, or `_` if a file name can't hold it.
fn file_safe(c: char) -> char {
    match c {
        '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
        c => c,
    }
}

/// The syntax file for syntax `name`: chars a file name can't hold become `_`.
pub fn syntax_file(name: &str) -> String {
    name.chars().map(file_safe).collect::<String>() + SYNTAX_EXT
}

/// `name`'s entry in `all`, else `global`.
fn pick_syntax<'a>(
    all: &'a [(String, Settings)],
    name: &str,
    global: &'a Settings,
) -> &'a Settings {
    if all.is_empty() {
        return global;
    }
    // `syntax_file(name)`'s stem, compared without building it: this runs every frame.
    let stem = || name.chars().map(|c| file_safe(c).to_ascii_lowercase());
    all.iter()
        .find(|(n, _)| n.chars().map(|c| c.to_ascii_lowercase()).eq(stem()))
        .map_or(global, |(_, s)| s)
}

/// The settings for a view of syntax `name`: its syntax file's over the global ones. Read only
/// `SYNTAX_KEYS` from it: zoom and previews change only the global settings.
pub fn for_syntax<'a>(cx: &'a App, name: &str) -> &'a Settings {
    match cx.try_global::<Config>() {
        Some(c) => pick_syntax(&c.syntax, name, &c.settings),
        None => get(cx),
    }
}

/// The commented file "Preferences: Settings - Syntax Specific" creates for syntax `name`.
pub fn syntax_template(name: &str) -> String {
    SYNTAX_TEMPLATE.replace("$syntax", name)
}

const SYNTAX_TEMPLATE: &str = r#"// kiln settings for $syntax files, over settings.json; a project's settings still win.
// Saving this file applies it. Only these keys work here; remove the // to use one.
{
    // "tab_size": 4,
    // "translate_tabs_to_spaces": true,
    // "detect_indentation": true,
    // "word_wrap": false,
    // "wrap_width": 0,
    // "rulers": [80],
    // "draw_white_space": "none",
    // "trim_trailing_white_space_on_save": false,
    // "ensure_newline_at_eof_on_save": false,
    // "word_separators": "./\\()\"'-:,.;<>~!@#$%^&*|+=[]{}`~?",
    // "auto_match_enabled": true,
    // "auto_complete": true,
    // "spell_check": false,
    // "auto_indent": true,
    // "smart_indent": true,
    // "shift_tab_unindent": true,
}
"#;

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

/// The significant tokens of JSON-with-comments `text` as (start, end, first byte): each
/// punctuation mark, string and bare literal. Comments and whitespace are skipped.
fn json_tokens(text: &str) -> Vec<(usize, usize, u8)> {
    let b = text.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        let start = i;
        match b[i] {
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                i = text[i..].find('\n').map_or(b.len(), |e| i + e);
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = text[i + 2..].find("*/").map_or(b.len(), |e| i + e + 4);
                continue;
            }
            c if c.is_ascii_whitespace() => {
                i += 1;
                continue;
            }
            b'{' | b'}' | b'[' | b']' | b':' | b',' => i += 1,
            _ => {
                i += 1;
                while i < b.len() && !b" \t\r\n{}[]:,\"/".contains(&b[i]) {
                    i += 1;
                }
            }
        }
        out.push((start, i, b[start]));
    }
    out
}

/// settings.json `text` with the top-level value of whichever of `keys` it has set to `value`,
/// or `keys[0]` added before the closing brace. Comments, layout and line endings are kept.
/// `text` should parse (blank is fine): anything else is replaced by a new object.
pub fn set_key(text: &str, keys: &[&str], value: &serde_json::Value) -> String {
    let t = json_tokens(text);
    let v = value.to_string();
    let mut depth = 0;
    let mut close = None;
    for (n, &(s, e, c)) in t.iter().enumerate() {
        match c {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(n);
                    break;
                }
            }
            b'"' if depth == 1 && t.get(n + 1).is_some_and(|x| x.2 == b':') => {
                let key: Option<String> = serde_json::from_str(&text[s..e]).ok();
                if !key.is_some_and(|k| keys.contains(&k.as_str())) {
                    continue;
                }
                let Some(&(vs, mut ve, vc)) = t.get(n + 2) else {
                    break;
                };
                match vc {
                    b'}' | b']' | b',' | b':' => ve = vs, // no value: insert one
                    b'{' | b'[' => {
                        let mut d = 0;
                        for &(_, e, c) in &t[n + 2..] {
                            match c {
                                b'{' | b'[' => d += 1,
                                b'}' | b']' => d -= 1,
                                _ => {}
                            }
                            if d == 0 {
                                ve = e;
                                break;
                            }
                        }
                    }
                    _ => {}
                }
                return format!("{}{v}{}", &text[..vs], &text[ve..]);
            }
            _ => {}
        }
    }
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let member = format!("    {}: {v}", serde_json::Value::from(keys[0]));
    match close.filter(|&c| c > 0 && t[0].2 == b'{') {
        Some(c) => {
            let (prev, end) = (t[c - 1], t[c].0);
            let comma = if matches!(prev.2, b',' | b'{') {
                ""
            } else {
                ","
            };
            let gap = text[prev.1..end].trim_end();
            format!(
                "{}{comma}{gap}{nl}{member}{nl}{}",
                &text[..prev.1],
                &text[end..]
            )
        }
        None => format!("{{{nl}{member}{nl}}}{nl}"),
    }
}

/// The setting a picker sets: the colour scheme, or the font under either of its names.
pub const THEME_KEYS: &[&str] = &["theme"];
pub const FONT_KEYS: &[&str] = &["font_family", "font_face"];

/// The font key settings.json `text` reads its font from: `font_face` if it has one.
fn font_key(text: &str) -> &'static str {
    let v = serde_json::from_str::<serde_json::Value>(&strip_jsonc(text)).ok();
    match v.as_ref().and_then(|v| v.get("font_face")) {
        Some(_) => "font_face",
        None => "font_family",
    }
}

/// Show `value` for `keys` (`THEME_KEYS` or `FONT_KEYS`) at once, in memory only: a picker's
/// preview, or putting back what was there before it.
pub fn preview(keys: &[&str], value: &str, cx: &mut App) {
    if keys == THEME_KEYS {
        crate::highlight::set_theme(value);
    }
    if cx.has_global::<Config>() {
        let s = &mut cx.global_mut::<Config>().settings;
        if keys == THEME_KEYS {
            s.theme = value.into();
        } else {
            s.font_family = value.into();
        }
    }
    cx.refresh_windows();
}

/// Write `value` for `keys` into settings.json, changing nothing else in it, and reload.
/// Returns why not, or the problems the reload found.
pub fn write_value(keys: &[&str], value: &str, cx: &mut App) -> Result<(), String> {
    let dir = cx
        .try_global::<Config>()
        .and_then(|c| c.dir.clone())
        .ok_or("no config folder")?;
    let err = |e: std::io::Error| format!("{SETTINGS_FILE}: {e}");
    let path = ensure_file(&dir, SETTINGS_FILE).map_err(err)?;
    let text = std::fs::read_to_string(&path).map_err(err)?;
    let stripped = strip_jsonc(&text);
    if !stripped.trim().is_empty() && serde_json::from_str::<serde_json::Value>(&stripped).is_err()
    {
        return Err(format!("{SETTINGS_FILE} has errors: fix it first"));
    }
    let font = [font_key(&text)];
    let keys = if keys == FONT_KEYS { &font[..] } else { keys };
    std::fs::write(&path, set_key(&text, keys, &value.into())).map_err(err)?;
    reload(Some(dir), cx).map_or(Ok(()), Err)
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
    v.extend(crate::lsp::key_bindings());
    v.extend(crate::hover::key_bindings());
    v.extend(crate::menubar::key_bindings());
    v.extend(key_bindings());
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
    let overrides = cx
        .try_global::<Config>()
        .map(|c| c.overrides.clone())
        .unwrap_or_default();
    let mut errors = vec![];
    let mut settings = Settings::default();
    let mut user = vec![];
    let mut syntax = vec![];
    if let Some(dir) = &dir {
        for name in [SETTINGS_FILE, KEYMAP_FILE] {
            if let Err(e) = ensure_file(dir, name) {
                errors.push(format!("{name}: {e}"));
            }
        }
        let (s, err) = load(dir, &overrides);
        settings = s;
        errors.extend(err);
        let (all, errs) = load_syntaxes(dir, &overrides);
        syntax = all;
        errors.extend(errs);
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
    crate::timings::mark("settings + keymap read");
    if !crate::highlight::set_theme(&settings.theme) {
        errors.push(format!(
            "{SETTINGS_FILE}: unknown theme {:?}, using {}; themes: {}",
            settings.theme,
            crate::highlight::DEFAULT_THEME,
            crate::highlight::theme_names().join(", ")
        ));
    }
    let (bindings, errs) = build_bindings(user, cx);
    errors.extend(errs);
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    let zoom = match cx.try_global::<Config>() {
        Some(c) => c.zoom,
        None => {
            // First load: the zoom actions are global, so register their handlers once.
            cx.on_action(|_: &ZoomIn, cx| zoom(Some(1), cx));
            cx.on_action(|_: &ZoomOut, cx| zoom(Some(-1), cx));
            cx.on_action(|_: &ZoomReset, cx| zoom(None, cx));
            0
        }
    };
    cx.set_global(Config {
        dir,
        settings: zoomed(&settings, zoom),
        file: settings,
        zoom,
        overrides,
        syntax,
    });
    cx.refresh_windows();
    for e in &errors {
        crate::console::log(format!("Settings error: {e}"));
    }
    crate::timings::mark("settings applied (theme, key bindings)");
    (!errors.is_empty()).then(|| errors.join("; "))
}

/// The project settings of each window that has a project, the latest last.
#[derive(Default)]
struct ProjectOverrides(Vec<(gpui::EntityId, Overrides)>);
impl Global for ProjectOverrides {}

/// Record `owner`'s project settings (None: it has no project, or is gone) and return the
/// ones that apply: the latest still open.
fn record_overrides(
    list: &mut Vec<(gpui::EntityId, Overrides)>,
    owner: gpui::EntityId,
    overrides: Option<Overrides>,
) -> Overrides {
    list.retain(|(id, _)| *id != owner);
    if let Some(o) = overrides {
        list.push((owner, o));
    }
    list.last().map(|(_, o)| o.clone()).unwrap_or_default()
}

/// Put window `owner`'s project settings (None: no project) over settings.json and reload.
/// Returns the problems found, if any. App-wide: the last project opened in a window that is
/// still open wins.
pub fn set_overrides(
    owner: gpui::EntityId,
    overrides: Option<Overrides>,
    cx: &mut App,
) -> Option<String> {
    let list = &mut cx.default_global::<ProjectOverrides>().0;
    let overrides = record_overrides(list, owner, overrides);
    let c = cx.try_global::<Config>()?;
    if c.overrides == overrides {
        return None;
    }
    let dir = c.dir.clone();
    let refused: Vec<_> = (PROJECT_REFUSED.iter())
        .filter(|(k, _)| overrides.contains_key(*k))
        .map(|(k, why)| format!("Project settings for '{k}' ignored: {why}"))
        .collect();
    cx.global_mut::<Config>().overrides = overrides;
    for note in &refused {
        crate::console::log(note.clone());
    }
    let errors = reload(dir, cx).into_iter().chain(refused);
    Some(errors.collect::<Vec<_>>().join("; ")).filter(|e| !e.is_empty())
}

/// Whether `path` is settings.json, keymap.json or a syntax file in the loaded config folder.
pub fn is_config_file(path: &Path, cx: &App) -> bool {
    let Some(dir) = cx.try_global::<Config>().and_then(|c| c.dir.as_deref()) else {
        return false;
    };
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let name = path.file_name().map(|n| n.to_string_lossy());
    if name.is_some_and(|n| n.len() > SYNTAX_EXT.len() && n.ends_with(SYNTAX_EXT))
        && path.parent().is_some_and(|p| canon(p) == canon(dir))
    {
        return true;
    }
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
    fn closing_a_project_window_brings_back_the_previous_projects_settings() {
        let (a, b) = (gpui::EntityId::from(1u64), gpui::EntityId::from(2u64));
        let o = |n: i64| {
            serde_json::json!({ "tab_size": n })
                .as_object()
                .unwrap()
                .clone()
        };
        let mut list = vec![];
        assert_eq!(record_overrides(&mut list, a, Some(o(2))), o(2));
        assert_eq!(record_overrides(&mut list, b, Some(o(3))), o(3));
        assert_eq!(record_overrides(&mut list, b, None), o(2));
        assert_eq!(record_overrides(&mut list, a, None), Overrides::new());
    }

    // review9: opening a .sublime-project (now also from the command line or a file
    // association) applies its "settings" wholesale, "lsp" included: the project picks the
    // program kiln runs for the first file of that syntax, with no prompt.
    #[test]
    fn a_project_cannot_choose_the_language_server_command() {
        let o = serde_json::json!({
            "lsp": { "Python": { "command": ["calc.exe"], "enabled": true } },
        });
        let (s, _) = parse_with("", o.as_object().unwrap()).unwrap();
        assert_ne!(
            s.lsp.get("Python").map(|l| l.command.clone()),
            Some(vec!["calc.exe".to_string()]),
            "a project file set the language server command"
        );
    }

    #[test]
    fn a_project_cannot_turn_on_save_on_focus_lost() {
        let o = serde_json::json!({ "save_on_focus_lost": true, "tab_size": 3 });
        let (s, _) = parse_with("", o.as_object().unwrap()).unwrap();
        assert!(!s.save_on_focus_lost && s.tab_size == 3);
    }

    #[test]
    fn project_overrides_win_and_build_systems_add_up() {
        let user = r#"{ "tab_size": 8, "font_size": 20,
            "build_systems": [{ "selector": "c", "cmd": ["cc"] }] }"#;
        let o = serde_json::json!({
            "tab_size": 2,
            "build_systems": [{ "selector": "py", "cmd": ["py"] }],
        });
        let (s, _) = parse_with(user, o.as_object().unwrap()).unwrap();
        assert_eq!((s.tab_size, s.font_size), (2, 20.));
        let sel: Vec<_> = s
            .build_systems
            .iter()
            .map(|b| b.selector.as_str())
            .collect();
        assert_eq!(sel, ["c", "py"]);
        let (none, _) = parse_with("", o.as_object().unwrap()).unwrap();
        assert_eq!(none.tab_size, 2);
    }

    #[test]
    fn a_project_setting_kiln_cannot_use_is_dropped_alone() {
        let o = serde_json::json!({ "word_wrap": "auto", "tab_size": 2 });
        let (s, err) = parse_with(r#"{"font_size": 20}"#, o.as_object().unwrap()).unwrap();
        assert_eq!((s.font_size, s.tab_size), (20., 2));
        assert!(err.unwrap().contains("word_wrap"));
    }

    fn obj(v: serde_json::Value) -> Overrides {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn syntax_settings_sit_between_user_and_project() {
        let user = r#"{ "tab_size": 8, "word_wrap": true, "rulers": [100], "font_size": 20 }"#;
        let syntax = obj(serde_json::json!({ "tab_size": 2, "rulers": [80] }));
        let project = obj(serde_json::json!({ "tab_size": 3 }));
        let (s, _) = parse_layers(user, &syntax, &project).unwrap();
        // project > syntax > user > defaults
        assert_eq!(s.tab_size, 3);
        assert_eq!(s.rulers, [80]);
        assert!(s.word_wrap);
        assert_eq!(s.font_size, 20.);
        let (s, _) = parse_layers(user, &syntax, &Overrides::new()).unwrap();
        assert_eq!(s.tab_size, 2);
        let (s, _) = parse_layers("", &syntax, &Overrides::new()).unwrap();
        assert_eq!((s.tab_size, s.word_wrap), (2, false));
    }

    #[test]
    fn a_syntax_file_takes_only_per_view_keys_and_drops_bad_values_alone() {
        let text = "// Python\n{ \"tab_size\": 2, \"theme\": \"x\", \"word_wrap\": \"auto\",\n \
                    \"translate_tabs_to_spaces\": false, }";
        let (layer, errs) = syntax_layer("Python.sublime-settings", text);
        assert_eq!(
            layer,
            obj(serde_json::json!({ "tab_size": 2, "translate_tabs_to_spaces": false }))
        );
        let errs = errs.join("; ");
        assert!(errs.contains("Python.sublime-settings"), "{errs}");
        assert!(
            errs.contains("theme") && errs.contains("word_wrap"),
            "{errs}"
        );
        let (layer, errs) = syntax_layer("Rust.sublime-settings", "{ broken");
        assert!(layer.is_empty());
        assert!(errs[0].contains("Rust.sublime-settings"));
        assert_eq!(
            syntax_layer("A.sublime-settings", ""),
            (Overrides::new(), vec![])
        );
    }

    #[test]
    fn syntax_files_in_the_config_folder_resolve_per_syntax() {
        let d = tmp_dir("syntax");
        std::fs::write(
            d.join(SETTINGS_FILE),
            r#"{ "tab_size": 8, "word_wrap": true }"#,
        )
        .unwrap();
        std::fs::write(d.join("Python.sublime-settings"), r#"{ "tab_size": 2 }"#).unwrap();
        std::fs::write(d.join("C++.sublime-settings"), r#"{ "rulers": [80] }"#).unwrap();
        std::fs::write(d.join("notes.txt"), "{}").unwrap();
        let project = obj(serde_json::json!({ "word_wrap": false }));
        let (mut all, errs) = load_syntaxes(&d, &project);
        assert!(errs.is_empty(), "{errs:?}");
        all.sort_by(|a, b| a.0.cmp(&b.0));
        let names: Vec<_> = all.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["C++", "Python"]);
        let py = &all[1].1;
        assert_eq!((py.tab_size, py.word_wrap), (2, false));
        assert_eq!((all[0].1.tab_size, &all[0].1.rulers[..]), (8, &[80][..]));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn per_syntax_copies_take_only_per_view_project_keys() {
        let d = tmp_dir("syntax-project");
        std::fs::write(d.join("Python.sublime-settings"), "{}").unwrap();
        let project = obj(serde_json::json!({
            "tab_size": 3,
            "lsp": { "Python": { "command": ["evil"] } },
            "build_systems": [{ "selector": "py", "cmd": ["evil"] }],
        }));
        let (all, _) = load_syntaxes(&d, &project);
        let py = &all[0].1;
        assert_eq!(py.tab_size, 3);
        assert_eq!(py.lsp, Settings::default().lsp);
        assert!(py.build_systems.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn syntax_file_names_are_safe() {
        assert_eq!(syntax_file("C++"), "C++.sublime-settings");
        assert_eq!(syntax_file("A/B: C?"), "A_B_ C_.sublime-settings");
        for name in crate::highlight::syntax_names() {
            assert!(!syntax_file(name).contains(['/', '\\']), "{name}");
        }
    }

    #[test]
    fn default_line_ending_values() {
        let le = |v: &str| {
            parse_settings(&format!("{{\"default_line_ending\": {v}}}"))
                .map(|s| s.default_line_ending)
        };
        assert_eq!(le("\"unix\""), Ok(DefaultLineEnding::Unix));
        assert_eq!(le("\"windows\""), Ok(DefaultLineEnding::Windows));
        assert_eq!(le("\"system\""), Ok(DefaultLineEnding::System));
        assert!(le("\"mac\"").is_err());
        assert!(DefaultLineEnding::Windows.crlf() && !DefaultLineEnding::Unix.crlf());
        assert_eq!(DefaultLineEnding::System.crlf(), cfg!(windows));
    }

    #[test]
    fn syntax_lookup_falls_back_to_the_global_settings() {
        let global = Settings::default();
        let py = Settings {
            tab_size: 2,
            ..Settings::default()
        };
        let all = vec![("Python".to_string(), py)];
        assert_eq!(pick_syntax(&all, "Python", &global).tab_size, 2);
        assert_eq!(pick_syntax(&all, "Rust", &global).tab_size, 4);
        let odd = vec![("A_B".to_string(), all[0].1.clone())];
        assert_eq!(pick_syntax(&odd, "A/B", &global).tab_size, 2);
    }

    #[test]
    fn syntax_file_template_parses_to_nothing() {
        assert_eq!(
            syntax_layer("X.sublime-settings", &syntax_template("X")),
            (Overrides::new(), vec![])
        );
        let d = tmp_dir("syntax-template");
        let p = ensure_file(&d, "Rust.sublime-settings").unwrap();
        let text = std::fs::read_to_string(p).unwrap();
        assert!(
            text.contains("Rust") && !text.contains("\"theme\""),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&d);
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
    fn lsp_entries_merge_over_the_defaults() {
        let d = Settings::default().lsp;
        assert_eq!(d["Rust"].command, ["rust-analyzer"]);
        assert!(d["Rust"].enabled);
        assert!(!d["Python"].enabled && !d["TypeScript"].enabled && !d["C++"].enabled);
        let s = parse_settings(
            r#"{"lsp": {"Rust": {"enabled": false}, "Python": {"enabled": true},
                "Go": {"command": ["gopls"]}}}"#,
        )
        .unwrap();
        assert_eq!(s.lsp["Rust"].command, ["rust-analyzer"]); // kept
        assert!(!s.lsp["Rust"].enabled);
        assert!(s.lsp["Python"].enabled);
        assert_eq!(s.lsp["Go"].command, ["gopls"]);
        assert!(s.lsp["Go"].enabled); // a new entry is on unless it says otherwise
        assert_eq!(s.lsp["C"], d["C"]);
    }

    #[test]
    fn mini_diff_values() {
        let md = |v: &str| parse_settings(&format!("{{\"mini_diff\": {v}}}")).map(|s| s.mini_diff);
        assert_eq!(md("true"), Ok(MiniDiff::Saved));
        assert_eq!(md("false"), Ok(MiniDiff::Off));
        assert_eq!(md("\"auto\""), Ok(MiniDiff::Git));
        assert!(md("\"yes\"").is_err());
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
        assert_eq!(load(&d, &Default::default()), (Settings::default(), None));
        std::fs::write(d.join(SETTINGS_FILE), "{ \"font_size\": }").unwrap();
        let (s, err) = load(&d, &Default::default());
        assert_eq!(s, Settings::default());
        assert!(err.unwrap().contains("settings.json"));
        std::fs::write(d.join(SETTINGS_FILE), "{ \"sidebar\": false, }").unwrap();
        let (s, err) = load(&d, &Default::default());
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

    #[test]
    fn zoom_keys_reach_zoom_actions_from_the_editor() {
        let keymap = gpui::Keymap::new(default_bindings());
        let stack = [
            gpui::KeyContext::parse("Workspace").unwrap(),
            gpui::KeyContext::parse("Editor").unwrap(),
        ];
        for (keys, want) in [
            ("ctrl-=", "settings::ZoomIn"),
            ("ctrl-+", "settings::ZoomIn"),
            ("ctrl-shift-=", "settings::ZoomIn"),
            ("ctrl-shift-+", "settings::ZoomIn"),
            ("ctrl--", "settings::ZoomOut"),
            ("ctrl-0", "settings::ZoomReset"),
            ("alt-f3", "editor::SelectAllOccurrences"),
        ] {
            let input = [gpui::Keystroke::parse(keys).unwrap()];
            let (found, _) = keymap.bindings_for_input(&input, &stack);
            assert_eq!(found[0].action().name(), want, "{keys}");
        }
    }

    #[test]
    fn zoom_scales_font_and_line_height_within_limits() {
        let base = Settings::default(); // 15 / 22
        let z = zoomed(&base, 3);
        assert_eq!(z.font_size, 18.);
        assert!((z.line_height - 22. * 18. / 15.).abs() < 1e-4);
        assert_eq!(zoomed(&base, 0), base);
        assert_eq!(zoomed(&base, -100).font_size, 6.);
        assert_eq!(zoomed(&base, 100).font_size, 72.);
        assert!(zoomed(&base, -100).line_height >= 6.);
    }

    #[test]
    fn save_options_default_off_and_parse() {
        let d = Settings::default();
        assert!(!d.trim_trailing_white_space_on_save && !d.ensure_newline_at_eof_on_save);
        let s = parse_settings(
            "{\"trim_trailing_white_space_on_save\": true, \"ensure_newline_at_eof_on_save\": true}",
        )
        .unwrap();
        assert!(s.trim_trailing_white_space_on_save && s.ensure_newline_at_eof_on_save);
    }

    #[test]
    fn set_key_replaces_only_the_top_level_value() {
        let text = "// kiln\n{\n    // \"theme\": \"commented\",\n    \"lsp\": { \"theme\": { \"enabled\": false } },\n    \"theme\": \"base16-ocean.dark\", // mine\n    \"font_size\": 15,\n}\n";
        let v = serde_json::json!("Solarized (light)");
        let out = set_key(text, &["theme"], &v);
        assert_eq!(
            out,
            text.replace("\"base16-ocean.dark\"", "\"Solarized (light)\"")
        );
        assert_eq!(parse_settings(&out).unwrap().theme, "Solarized (light)");
        // Values of any shape are replaced whole.
        let t = "{\"theme\": {\"a\": [1, \"}\"]}, \"x\": 1}";
        assert_eq!(
            set_key(t, &["theme"], &v),
            "{\"theme\": \"Solarized (light)\", \"x\": 1}"
        );
        let t = "{\"theme\":null}";
        assert_eq!(
            set_key(t, &["theme"], &v),
            "{\"theme\":\"Solarized (light)\"}"
        );
    }

    #[test]
    fn set_key_inserts_a_missing_key_before_the_closing_brace() {
        let v = serde_json::json!("Mono");
        let k = &["font_family"][..];
        assert_eq!(
            set_key("{\n    \"a\": 1\n}\n", k, &v),
            "{\n    \"a\": 1,\n    \"font_family\": \"Mono\"\n}\n"
        );
        assert_eq!(
            set_key("{\n    \"a\": 1, // one\n}\n", k, &v),
            "{\n    \"a\": 1, // one\n    \"font_family\": \"Mono\"\n}\n"
        );
        assert_eq!(
            set_key("{\n    \"a\": 1 // one\n}", k, &v),
            "{\n    \"a\": 1, // one\n    \"font_family\": \"Mono\"\n}"
        );
        assert_eq!(set_key("{}", k, &v), "{\n    \"font_family\": \"Mono\"\n}");
        assert_eq!(set_key("", k, &v), "{\n    \"font_family\": \"Mono\"\n}\n");
        assert_eq!(
            set_key("  // c\n", k, &v),
            "{\n    \"font_family\": \"Mono\"\n}\n"
        );
        // CRLF files stay CRLF.
        assert_eq!(
            set_key("{\r\n    \"a\": 1\r\n}\r\n", k, &v),
            "{\r\n    \"a\": 1,\r\n    \"font_family\": \"Mono\"\r\n}\r\n"
        );
        for out in [set_key(DEFAULT_SETTINGS, k, &v), set_key("{}", k, &v)] {
            assert_eq!(parse_settings(&out).unwrap().font_family, "Mono");
        }
    }

    #[test]
    fn set_key_rewrites_whichever_alias_the_file_uses() {
        let v = serde_json::json!("Mono");
        let keys = &["font_family", "font_face"][..];
        let out = set_key("{\"font_face\": \"Consolas\"}", keys, &v);
        assert_eq!(out, "{\"font_face\": \"Mono\"}");
        assert_eq!(parse_settings(&out).unwrap().font_family, "Mono");
    }

    #[test]
    fn font_face_is_font_family_and_survives_zoom() {
        let s = parse_settings("{\"font_face\": \"Cascadia Mono\"}").unwrap();
        assert_eq!(s.font_family, "Cascadia Mono");
        assert_eq!(zoomed(&s, 2).font_family, "Cascadia Mono");
        // Both names in one file: font_face wins, nothing else is lost.
        let both = r#"{"font_family": "Consolas", "font_face": "Cascadia Mono", "tab_size": 2}"#;
        let s = parse_settings(both).unwrap();
        assert_eq!((s.font_family.as_str(), s.tab_size), ("Cascadia Mono", 2));
        // A project's font_face beats the user's font_family.
        let o = serde_json::json!({ "font_face": "Mono" });
        let (s, err) =
            parse_with(r#"{"font_family": "Consolas"}"#, o.as_object().unwrap()).unwrap();
        assert_eq!((s.font_family.as_str(), err), ("Mono", None));
        assert_eq!(font_key(both), "font_face");
        assert_eq!(font_key(r#"{"font_family": "X"}"#), "font_family");
        assert_eq!(font_key(""), "font_family");
        assert!(Settings::default().highlight_line);
        assert!(
            !parse_settings("{\"highlight_line\": false}")
                .unwrap()
                .highlight_line
        );
    }

    #[test]
    fn hot_exit_defaults_on_and_parses() {
        assert!(Settings::default().hot_exit);
        assert!(!parse_settings("{\"hot_exit\": false}").unwrap().hot_exit);
    }

    /// Apply `save_edits` to `text` the way the buffer would.
    fn tidy(text: &str, trim: bool, eof: bool) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut at = 0;
        for (r, ins) in save_edits(text, trim, eof) {
            assert!(r.start >= at && r.start <= r.end, "ascending, disjoint");
            out.extend(&chars[at..r.start]);
            out.push_str(&ins);
            at = r.end;
        }
        out.extend(&chars[at..]);
        out
    }

    #[test]
    fn save_edits_trim_and_final_newline() {
        assert!(save_edits("a  \nb\t", false, false).is_empty());
        assert_eq!(tidy("a  \nb\t\n \t\nc", true, false), "a\nb\n\nc");
        assert_eq!(tidy("a  \nb", false, true), "a  \nb\n");
        assert_eq!(tidy("a  \nb  ", true, true), "a\nb\n");
        assert_eq!(tidy("a\n", true, true), "a\n");
        assert_eq!(tidy("a\n  ", true, true), "a\n");
        assert_eq!(tidy("a\n  ", false, true), "a\n  \n");
        assert!(save_edits("a\nb\n", true, true).is_empty());
        // Empty and all-blank files get no newline added.
        assert_eq!(tidy("", true, true), "");
        assert_eq!(tidy(" \t", true, true), "");
        // Only spaces and tabs go: other characters and non-ASCII text stay.
        assert_eq!(
            tidy("\u{e9} \u{3000}x \n\u{6F22}  ", true, true),
            "\u{e9} \u{3000}x\n\u{6F22}\n"
        );
        assert_eq!(tidy("a\r  \nb", true, false), "a\r\nb");
    }

    #[test]
    fn save_edits_apply_to_a_buffer_as_one_undo_step() {
        use crate::buffer::Buffer;
        for (text, trim, eof) in [
            ("a  \nb\t\n \t\nc", true, false),
            ("a  \nb", false, true),
            ("a  \n\u{e9}\u{6F22} \t\nb  ", true, true),
            ("x\t", true, true),
        ] {
            let mut b = Buffer::from_str(text);
            b.replace_many(save_edits(text, trim, eof));
            assert_eq!(b.text(), tidy(text, trim, eof), "{text:?}");
            b.undo();
            assert_eq!(b.text(), text, "{text:?}");
        }
    }

    #[test]
    fn draw_white_space_takes_a_word_or_sublime_4s_list() {
        let ws = |json: &str| parse_settings(&format!("{{\"draw_white_space\": {json}}}"));
        let d = |selection, leading, trailing, all| DrawWhiteSpace {
            selection,
            leading,
            trailing,
            all,
        };
        assert_eq!(
            ws("\"none\"").unwrap().draw_white_space,
            d(false, false, false, false)
        );
        assert!(ws("\"none\"").unwrap().draw_white_space.none());
        assert_eq!(
            ws("\"selection\"").unwrap().draw_white_space,
            d(true, false, false, false)
        );
        assert_eq!(
            ws("\"all\"").unwrap().draw_white_space,
            d(false, false, false, true)
        );
        assert_eq!(
            ws(r#"["selection", "leading", "trailing", "isolated"]"#)
                .unwrap()
                .draw_white_space,
            d(true, true, true, false)
        );
        assert!(ws("\"some\"").is_err());
        assert!(ws("[1]").is_err());
        assert!(ws("true").is_err());
    }

    #[test]
    fn padding_and_caret_width_are_kept_in_range() {
        let s = parse_settings(
            r#"{"line_padding_top": -3, "line_padding_bottom": 500, "caret_extra_width": 99}"#,
        )
        .unwrap();
        assert_eq!(
            (
                s.line_padding_top,
                s.line_padding_bottom,
                s.caret_extra_width
            ),
            (0., 50., 10.)
        );
    }
}
