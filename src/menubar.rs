//! Sublime's menu bar, drawn in the window: gpui 0.3 on Windows stores `set_menus` but draws
//! nothing. Every item dispatches an existing action; its key hint comes from the live keymap.

use crate::editor::ui;
use crate::workspace::Workspace;
use gpui::{
    Action, Context, FocusHandle, Focusable, KeyBinding, Modifiers, MouseButton, PromptLevel,
    Window, actions, deferred, div, prelude::*, px,
};
use std::{collections::HashSet, path::PathBuf};

actions!(
    menubar,
    [
        ToggleMenu,
        FocusMenuBar,
        About,
        MenuUp,
        MenuDown,
        MenuLeft,
        MenuRight,
        MenuConfirm,
        MenuClose,
    ]
);

/// Alt+letter: open the menu at this index.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = menubar, no_json)]
pub struct OpenMenu(pub usize);

/// The menus left to right, as `menus` builds them.
pub const TITLES: [&str; 10] = [
    "File",
    "Edit",
    "Selection",
    "Find",
    "View",
    "Goto",
    "Tools",
    "Project",
    "Preferences",
    "Help",
];

pub fn key_bindings() -> Vec<KeyBinding> {
    use KeyBinding as K;
    let (w, m) = (Some("Workspace"), Some("MenuBar"));
    let mut v = vec![
        // gpui sends a lone Alt press-and-release as the key "alt"; any key between cancels it.
        K::new("alt", FocusMenuBar, w),
        K::new("f10", FocusMenuBar, w),
        K::new("up", MenuUp, m),
        K::new("down", MenuDown, m),
        K::new("left", MenuLeft, m),
        K::new("right", MenuRight, m),
        K::new("enter", MenuConfirm, m),
        K::new("escape", MenuClose, m),
    ];
    // Sublime's access keys (F&ind, Prefere&nces). Alt+S is the find bar's in-selection toggle,
    // so Selection has none.
    let keys = [
        "alt-f", "alt-e", "", "alt-i", "alt-v", "alt-g", "alt-t", "alt-p", "alt-n",
    ];
    for (i, k) in keys.into_iter().chain(["alt-h"]).enumerate() {
        if !k.is_empty() {
            v.push(K::new(k, OpenMenu(i), w));
        }
    }
    v
}

pub const BAR_H: f32 = 24.;
pub const ROW_H: f32 = 22.;
pub const SEP_H: f32 = 9.;

pub enum Kind {
    Run(Box<dyn Action>),
    Sub(Vec<Item>),
    Sep,
}

pub struct Item {
    pub label: String,
    pub kind: Kind,
}

pub struct Menu {
    pub items: Vec<Item>,
}

/// What the dynamic parts of the menus list.
#[derive(Default)]
pub struct Data {
    pub files: Vec<PathBuf>,
    pub folders: Vec<PathBuf>,
    pub projects: Vec<PathBuf>,
    pub syntaxes: Vec<String>,
}

fn run(label: &str, a: impl Action) -> Item {
    Item {
        label: label.into(),
        kind: Kind::Run(Box::new(a)),
    }
}

fn sub(label: &str, items: Vec<Item>) -> Item {
    Item {
        label: label.into(),
        kind: Kind::Sub(items),
    }
}

fn sep() -> Item {
    Item {
        label: String::new(),
        kind: Kind::Sep,
    }
}

/// Most rows a submenu of names gets before it is split into lettered groups.
const GROUP: usize = 25;

/// `names` as rows, or in groups of at most `GROUP` labelled by their first letters.
fn grouped(names: &[String], item: impl Fn(&str) -> Item) -> Vec<Item> {
    if names.len() <= GROUP {
        return names.iter().map(|n| item(n)).collect();
    }
    let first = |n: &String| n.chars().next().unwrap_or(' ').to_ascii_uppercase();
    names
        .chunks(GROUP)
        .map(|c| {
            let label = format!("{} \u{2013} {}", first(&c[0]), first(&c[c.len() - 1]));
            sub(&label, c.iter().map(|n| item(n)).collect())
        })
        .collect()
}

pub fn menus(d: &Data) -> Vec<Menu> {
    use crate::build::*;
    use crate::editor::*;
    use crate::workspace::*;
    use crate::{commands2::*, console::ToggleConsole, lsp, settings, tags};
    let shown = |p: &PathBuf| p.display().to_string();
    let enc = |save: bool| {
        crate::encoding::Encoding::ALL
            .iter()
            .map(|&e| {
                let f = if save {
                    Format::SaveWith(e)
                } else {
                    Format::ReopenWith(e)
                };
                run(e.name(), FileFormat(f))
            })
            .collect()
    };
    let mut recent: Vec<Item> = (d.files.iter())
        .map(|p| run(&shown(p), OpenRecentPath(p.clone())))
        .collect();
    if !recent.is_empty() {
        recent.push(sep());
    }
    recent.extend(
        d.folders
            .iter()
            .map(|p| run(&shown(p), OpenRecentDir(p.clone()))),
    );
    if !d.folders.is_empty() {
        recent.push(sep());
    }
    recent.push(run("More Recent Files...", OpenRecent));
    recent.push(run("More Recent Folders...", OpenRecentFolder));
    recent.push(run("Clear Items", ClearRecentItems));
    let mut projects: Vec<Item> = (d.projects.iter())
        .map(|p| run(&shown(p), OpenRecentProject(p.clone())))
        .collect();
    if !projects.is_empty() {
        projects.push(sep());
    }
    projects.push(run("Clear Items", ClearRecentItems));
    let file = vec![
        run("New File", NewFile),
        sep(),
        run("Open File...", Open),
        run("Open Folder...", OpenFolder),
        sub("Open Recent", recent),
        sub("Reopen with Encoding", enc(false)),
        sep(),
        run("Save", Save),
        sub("Save with Encoding", enc(true)),
        run("Save As...", SaveAs),
        sep(),
        run("New Window", NewWindow),
        run("Close Window", CloseWindow),
        sep(),
        run("Close File", CloseTab),
        run("Reopen Closed File", ReopenClosedTab),
        run("Close All Files", CloseAllTabs),
        run("Close Other Files", CloseOtherTabs),
        sep(),
        run("Exit", Exit),
    ];
    let edit = vec![
        run("Undo", Undo),
        run("Redo", Redo),
        run("Soft Undo", SoftUndo),
        sep(),
        run("Copy", Copy),
        run("Cut", Cut),
        run("Paste", Paste),
        run("Paste and Indent", crate::reindent::PasteAndIndent),
        run("Paste from History", PasteFromHistory),
        sep(),
        sub(
            "Line",
            vec![
                run("Indent", Indent),
                run("Unindent", Outdent),
                run("Reindent", crate::reindent::ReindentLines),
                sep(),
                run("Swap Line Up", MoveLineUp),
                run("Swap Line Down", MoveLineDown),
                run("Duplicate Line", DuplicateLine),
                run("Delete Line", DeleteLine),
                run("Join Lines", JoinLines),
            ],
        ),
        sub(
            "Comment",
            vec![
                run("Toggle Comment", ToggleComment),
                run("Toggle Block Comment", ToggleBlockComment),
            ],
        ),
        sub(
            "Text",
            vec![
                run("Insert Line Before", InsertLineBefore),
                run("Insert Line After", InsertLineAfter),
                sep(),
                run("Delete Word Forward", DeleteWordRight),
                run("Delete Word Backward", DeleteWordLeft),
                run("Delete to End", DeleteToLineEnd),
                run("Delete to Beginning", DeleteToLineStart),
                sep(),
                run("Transpose", Transpose),
            ],
        ),
        sub(
            "Tag",
            vec![
                run("Close Tag", tags::CloseTag),
                run("Expand Selection to Tag", tags::ExpandSelectionToTag),
                run("Wrap Selection With Tag", tags::WrapSelectionWithTag),
            ],
        ),
        sub(
            "Code Folding",
            vec![
                run("Fold", Fold),
                run("Unfold", Unfold),
                run("Unfold All", UnfoldAll),
                sep(),
                run("Fold All", FoldAll),
                run("Fold Level 2", FoldLevel2),
                run("Fold Level 3", FoldLevel3),
                run("Fold Level 4", FoldLevel4),
                run("Fold Level 5", FoldLevel5),
                run("Fold Level 6", FoldLevel6),
                run("Fold Level 7", FoldLevel7),
                run("Fold Level 8", FoldLevel8),
                run("Fold Level 9", FoldLevel9),
            ],
        ),
        sub(
            "Convert Case",
            vec![
                run("Title Case", TitleCase),
                run("Upper Case", UpperCase),
                run("Lower Case", LowerCase),
                run("Swap Case", SwapCase),
                sep(),
                run("snake_case", ConvertToSnakeCase),
                run("camelCase", ConvertToCamelCase),
                run("PascalCase", ConvertToPascalCase),
                run("kebab-case", ConvertToKebabCase),
                run("UPPER_SNAKE_CASE", ConvertToUpperSnakeCase),
            ],
        ),
        sub(
            "Wrap",
            vec![run("Wrap Paragraph at Ruler", WrapParagraphAtRuler)],
        ),
        run("Show Completions", ShowCompletions),
        sep(),
        run("Sort Lines", SortLines),
        run("Sort Lines (Case Insensitive)", SortLinesCaseInsensitive),
        sub(
            "Permute Lines",
            vec![
                run("Reverse", PermuteLinesReverse),
                run("Unique", PermuteLinesUnique),
                run("Shuffle", PermuteLinesShuffle),
            ],
        ),
        sub(
            "Permute Selections",
            vec![
                run("Sort", PermuteSelectionsSort),
                run("Reverse", PermuteSelectionsReverse),
                run("Unique", PermuteSelectionsUnique),
                run("Shuffle", PermuteSelectionsShuffle),
            ],
        ),
    ];
    let selection = vec![
        run("Split into Lines", SplitIntoLines),
        run("Add Previous Line", AddCursorAbove),
        run("Add Next Line", AddCursorBelow),
        run("Single Selection", SingleCursor),
        sep(),
        run("Select All", SelectAll),
        run("Expand Selection to Line", SelectLine),
        run("Expand Selection to Word", ExpandSelectionToWord),
        run("Expand Selection to Scope", ExpandSelectionToScope),
        run("Expand Selection to Brackets", ExpandSelectionToBrackets),
        run(
            "Expand Selection to Indentation",
            ExpandSelectionToIndentation,
        ),
        run("Expand Selection to Quotes", ExpandSelectionToQuotes),
        run("Expand Selection to Tag", tags::ExpandSelectionToTag),
    ];
    let find = vec![
        run("Find...", Find),
        run("Find Next", FindNextMatch),
        run("Find Previous", FindPrevMatch),
        run("Incremental Find", IncrementalFind),
        sep(),
        run("Replace...", Replace),
        sep(),
        run("Quick Find All", SelectAllOccurrences),
        run("Quick Add Next", AddNextOccurrence),
        run("Quick Skip Next", SkipOccurrence),
        sep(),
        run("Find in Files...", FindInFiles),
        sub(
            "Find Results",
            vec![
                run("Show Results Panel", ShowBuildResults),
                run("Next Result", NextResult),
                run("Previous Result", PrevResult),
            ],
        ),
    ];
    let syntaxes = grouped(&d.syntaxes, |n| run(n, SetSyntax(n.into())));
    let view = vec![
        sub(
            "Side Bar",
            vec![
                run("Toggle Side Bar", ToggleSidebar),
                run("Reveal in Side Bar", RevealInSideBar),
                run("Collapse All", SideBarCollapseAll),
            ],
        ),
        run("Toggle Menu", self::ToggleMenu),
        run("Show Console", ToggleConsole),
        sep(),
        run("Toggle Full Screen", ToggleFullScreen),
        run("Toggle Distraction Free Mode", ToggleDistractionFree),
        sep(),
        sub(
            "Layout",
            vec![
                run("Single", SingleColumn),
                run("Columns: 2", LayoutColumns2),
                run("Columns: 3", LayoutColumns3),
                run("Columns: 4", LayoutColumns4),
                run("Rows: 2", LayoutRows2),
                run("Rows: 3", LayoutRows3),
                run("Grid: 4", LayoutGrid4),
            ],
        ),
        sub(
            "Groups",
            vec![
                run("New Group", SplitRight),
                sep(),
                run("Focus Group 1", FocusPane1),
                run("Focus Group 2", FocusPane2),
                run("Focus Group 3", FocusPane3),
                run("Focus Group 4", FocusPane4),
                sep(),
                run("Move File to Group 1", MoveToGroup1),
                run("Move File to Group 2", MoveToGroup2),
                run("Move File to Group 3", MoveToGroup3),
                run("Move File to Group 4", MoveToGroup4),
            ],
        ),
        sep(),
        sub("Syntax", syntaxes),
        sub(
            "Indentation",
            vec![
                run("Indent Using Spaces", FileFormat(Format::IndentUsingSpaces)),
                sep(),
                run("Tab Width: 2", FileFormat(Format::TabWidth(2))),
                run("Tab Width: 4", FileFormat(Format::TabWidth(4))),
                run("Tab Width: 8", FileFormat(Format::TabWidth(8))),
                sep(),
                run(
                    "Convert Indentation to Spaces",
                    FileFormat(Format::ConvertIndentation { to_spaces: true }),
                ),
                run(
                    "Convert Indentation to Tabs",
                    FileFormat(Format::ConvertIndentation { to_spaces: false }),
                ),
            ],
        ),
        sub(
            "Line Endings",
            vec![
                run("Windows", FileFormat(Format::LineEnding("CRLF"))),
                run("Unix", FileFormat(Format::LineEnding("LF"))),
                run("Mac OS 9", FileFormat(Format::LineEnding("CR"))),
            ],
        ),
        sep(),
        run("Word Wrap", ToggleWordWrap),
        run("Spell Check", ToggleSpellCheck),
        run("Next Misspelling", NextMisspelling),
        run("Prev Misspelling", PrevMisspelling),
    ];
    let goto = vec![
        run("Goto Anything...", GotoAnything),
        sep(),
        run("Goto Symbol...", GotoSymbol),
        run("Goto Symbol in Project...", GotoSymbolInProject),
        run("Goto Definition...", GotoDefinition),
        run("Goto Reference...", crate::hover::GotoReference),
        run("Goto Line...", GotoLine),
        sep(),
        run("Jump Back", JumpBack),
        run("Jump Forward", JumpForward),
        sep(),
        sub(
            "Switch File",
            vec![
                run("Next File", NextTab),
                run("Previous File", PrevTab),
                sep(),
                run("Move Tab Left", MoveTabLeft),
                run("Move Tab Right", MoveTabRight),
            ],
        ),
        sep(),
        run("Jump to Matching Bracket", GoToBracket),
        sub(
            "Bookmarks",
            vec![
                run("Toggle Bookmark", ToggleBookmark),
                run("Next Bookmark", NextBookmark),
                run("Prev Bookmark", PrevBookmark),
                run("Clear Bookmarks", ClearBookmarks),
                run("Select All Bookmarks", SelectAllBookmarks),
            ],
        ),
        sub(
            "Mark",
            vec![
                run("Set Mark", SetMark),
                run("Select to Mark", SelectToMark),
                run("Delete to Mark", DeleteToMark),
                run("Swap with Mark", SwapWithMark),
                run("Clear Mark", ClearMark),
            ],
        ),
        sub(
            "Modifications",
            vec![
                run("Next Modification", NextModification),
                run("Previous Modification", PrevModification),
                run("Revert Modification", RevertModification),
            ],
        ),
    ];
    let tools = vec![
        run("Command Palette...", CommandPalette),
        sep(),
        run("Build", Build),
        run("Build With...", BuildWith),
        run("Cancel Build", CancelBuild),
        sub(
            "Build Results",
            vec![
                run("Show Build Results", ShowBuildResults),
                run("Next Result", NextResult),
                run("Previous Result", PrevResult),
            ],
        ),
        sep(),
        run("Record Macro", ToggleMacroRecording),
        run("Playback Macro", PlayMacro),
        sep(),
        run("New Snippet...", NewSnippet),
        sep(),
        sub(
            "LSP",
            vec![
                run("Hover", lsp::Hover),
                run("Next Diagnostic", lsp::NextDiagnostic),
                run("Previous Diagnostic", lsp::PrevDiagnostic),
                run("Show Diagnostics Panel", lsp::ShowDiagnosticsPanel),
            ],
        ),
        run("Spelling Suggestions", SpellingSuggestions),
    ];
    let project = vec![
        run("Open Project...", OpenProject),
        run("Switch Project...", SwitchProject),
        sub("Open Recent", projects),
        sep(),
        run("Save Project As...", SaveProjectAs),
        run("Close Project", CloseProject),
        run("Edit Project", EditProject),
        sep(),
        run("Add Folder to Project...", AddFolderToProject),
    ];
    let prefs = vec![
        run("Settings", OpenSettings),
        run("Settings \u{2013} Syntax Specific", OpenSyntaxSettings),
        run("Key Bindings", OpenKeyBindings),
        sep(),
        run("Select Color Scheme...", settings::SelectColorScheme),
        run("Select Font...", settings::SelectFont),
        sub(
            "Font",
            vec![
                run("Larger", settings::ZoomIn),
                run("Smaller", settings::ZoomOut),
                sep(),
                run("Reset", settings::ZoomReset),
            ],
        ),
    ];
    let help = vec![run("About kiln", self::About)];
    let all = [
        file, edit, selection, find, view, goto, tools, project, prefs, help,
    ];
    all.into_iter().map(|items| Menu { items }).collect()
}

/// Keyboard state of the open bar: the menu, whether its dropdown is down, and the highlighted
/// item per open column (empty: dropdown down, nothing highlighted, as after a click).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Nav {
    pub menu: usize,
    pub open: bool,
    pub path: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Esc,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Stay,
    /// Run the item at this path in `Nav::menu`.
    Run(Vec<usize>),
    Close,
}

/// How far down its column row `i` of `items` starts.
pub fn offset(items: &[Item], i: usize) -> f32 {
    let h = |it: &Item| {
        if matches!(it.kind, Kind::Sep) {
            SEP_H
        } else {
            ROW_H
        }
    };
    items.iter().take(i).map(h).sum()
}

impl Nav {
    /// The items of open column `depth` (0: the menu's own).
    fn column<'a>(&self, menus: &'a [Menu], depth: usize) -> &'a [Item] {
        let mut items = &menus[self.menu].items[..];
        for &i in &self.path[..depth] {
            match items.get(i).map(|it| &it.kind) {
                Some(Kind::Sub(v)) => items = v,
                _ => return &[],
            }
        }
        items
    }

    /// The highlighted item.
    pub fn item<'a>(&self, menus: &'a [Menu]) -> Option<&'a Item> {
        let (&last, _) = self.path.split_last()?;
        self.column(menus, self.path.len() - 1).get(last)
    }

    /// Open menu `menu`'s dropdown with its first item highlighted.
    fn switch(&mut self, menus: &[Menu], menu: usize) {
        self.menu = menu;
        self.open = true;
        self.path = step(&menus[menu].items, None, true).into_iter().collect();
    }

    pub fn key(&mut self, menus: &[Menu], key: Key) -> Outcome {
        let n = menus.len();
        let (prev, next) = ((self.menu + n - 1) % n, (self.menu + 1) % n);
        if !self.open {
            match key {
                Key::Left => self.menu = prev,
                Key::Right => self.menu = next,
                Key::Down | Key::Enter => self.switch(menus, self.menu),
                Key::Up => {
                    self.open = true;
                    self.path = step(&menus[self.menu].items, None, false)
                        .into_iter()
                        .collect();
                }
                Key::Esc => return Outcome::Close,
            }
            return Outcome::Stay;
        }
        let depth = self.path.len();
        let col = self.column(menus, depth.saturating_sub(1));
        let sub_open = |nav: &Nav| match nav.item(menus).map(|i| &i.kind) {
            Some(Kind::Sub(v)) => step(v, None, true),
            _ => None,
        };
        match key {
            Key::Up | Key::Down => {
                let down = key == Key::Down;
                match self.path.last_mut() {
                    Some(cur) => *cur = step(col, Some(*cur), down).unwrap_or(*cur),
                    None => self.path.extend(step(col, None, down)),
                }
            }
            Key::Right => match sub_open(self) {
                Some(first) => self.path.push(first),
                None => self.switch(menus, next),
            },
            Key::Left if depth > 1 => {
                self.path.pop();
            }
            Key::Left => self.switch(menus, prev),
            Key::Enter => match (sub_open(self), self.item(menus).map(|i| &i.kind)) {
                (Some(first), _) => self.path.push(first),
                (None, Some(Kind::Run(_))) => return Outcome::Run(self.path.clone()),
                _ => {}
            },
            Key::Esc if depth > 1 => {
                self.path.pop();
            }
            Key::Esc => return Outcome::Close,
        }
        Outcome::Stay
    }
}

/// The next non-separator row of `items` after `from` (down) or before it (up), wrapping;
/// from `None`, the first (down) or last (up).
fn step(items: &[Item], from: Option<usize>, down: bool) -> Option<usize> {
    let n = items.len();
    let ok = |i: usize| !matches!(items[i].kind, Kind::Sep);
    (1..=n)
        .map(|k| match (from, down) {
            (Some(f), true) => (f + k) % n,
            (Some(f), false) => (f + n * k - k) % n,
            (None, true) => k - 1,
            (None, false) => n - k,
        })
        .find(|&i| ok(i))
}

/// One keystroke as Sublime shows it: "Ctrl+Shift+P".
pub fn stroke_text(m: &Modifiers, key: &str) -> String {
    let mut out = String::new();
    for (on, name) in [
        (m.control, "Ctrl+"),
        (m.alt, "Alt+"),
        (m.shift, "Shift+"),
        (m.platform, "Win+"),
    ] {
        if on {
            out += name;
        }
    }
    let named = |k: &str| match k {
        "pageup" => "PageUp".to_string(),
        "pagedown" => "PageDown".to_string(),
        _ => {
            let mut c = k.chars();
            c.next()
                .map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
        }
    };
    out + &named(key)
}

/// The binding to show among an action's live ones, in the order they were added: the last
/// one the user added, else the first built-in (Ctrl+Y over Ctrl+Shift+Z, Alt+Shift+1 over Alt+!).
pub fn pick<T>(bindings: &[T], is_default: impl Fn(&T) -> bool) -> Option<&T> {
    (bindings.iter().rev().find(|b| !is_default(b))).or(bindings.first())
}

/// The bar's state, kept by the workspace.
pub struct MenuBar {
    /// Some while the bar has focus (Alt, F10, a click).
    pub nav: Option<Nav>,
    focus: FocusHandle,
    /// What had focus before the bar: items run there, and it gets focus back.
    back: Option<FocusHandle>,
    /// Built when the bar opens, with the recent lists of that moment.
    menus: Vec<Menu>,
    /// `menu_visible`, flipped by View > Toggle Menu. Full screen and distraction-free mode hide
    /// the bar anyway; Alt and F10 still bring it up.
    shown: bool,
    alt_click: AltClick,
}

/// Whether a lone Alt release follows a click made with Alt held (Alt+click, Alt+drag column
/// select): gpui still sends it as the key "alt", which must not focus the bar.
#[derive(Default)]
pub struct AltClick {
    clicked: bool,
    /// Alt is down: another modifier changing meanwhile (Ctrl+Alt+click) is no new press.
    held: bool,
}

impl AltClick {
    pub fn mouse_down(&mut self, alt: bool) {
        self.clicked |= alt;
    }

    /// A new Alt press starts over.
    pub fn modifiers_changed(&mut self, alt: bool) {
        if alt && !self.held {
            self.clicked = false;
        }
        self.held = alt;
    }

    /// Whether an Alt tap should toggle the bar; it clears the click.
    pub fn take_tap(&mut self) -> bool {
        !std::mem::take(&mut self.clicked)
    }
}

impl MenuBar {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let focus = cx.focus_handle();
        // A click elsewhere closes it. Focus events arrive mid-draw: defer.
        cx.on_blur(&focus, window, |_, window, cx| {
            cx.defer_in(window, |ws, window, cx| {
                let mb = &mut ws.menubar;
                if !mb.focus.contains_focused(window, cx) && mb.nav.take().is_some() {
                    mb.back = None;
                    cx.notify();
                }
            })
        })
        .detach();
        Self {
            nav: None,
            focus,
            back: None,
            menus: vec![],
            shown: crate::settings::get(cx).menu_visible,
            alt_click: AltClick::default(),
        }
    }
}

thread_local! {
    /// "action keys" of every built-in binding, to tell the user's own apart.
    static DEFAULTS: HashSet<String> =
        crate::settings::default_bindings().iter().map(binding_id).collect();
}

fn keys_text(b: &KeyBinding) -> String {
    let strokes = b.keystrokes().iter();
    let text: Vec<_> = strokes
        .map(|k| stroke_text(k.modifiers(), k.key()))
        .collect();
    text.join(", ")
}

fn binding_id(b: &KeyBinding) -> String {
    format!("{} {}", b.action().name(), keys_text(b))
}

/// The key hint for `a` with `target` focused, from the live keymap.
fn hint(a: &dyn Action, target: &FocusHandle, window: &Window) -> String {
    let all = window.bindings_for_action_in(a, target);
    let is_default = |b: &KeyBinding| DEFAULTS.with(|d| d.contains(&binding_id(b)));
    pick(&all, is_default).map(keys_text).unwrap_or_default()
}

/// The bar's listeners on the workspace root: Alt / F10, Alt+letter, Toggle Menu, About.
pub fn listen(d: gpui::Div, cx: &mut Context<Workspace>) -> gpui::Div {
    d.capture_any_mouse_down(cx.listener(|ws, ev: &gpui::MouseDownEvent, _, _| {
        ws.menubar.alt_click.mouse_down(ev.modifiers.alt)
    }))
    .on_modifiers_changed(cx.listener(|ws, ev: &gpui::ModifiersChangedEvent, _, _| {
        ws.menubar.alt_click.modifiers_changed(ev.modifiers.alt)
    }))
    .on_action(cx.listener(|ws, _: &FocusMenuBar, w, cx| {
        // Releasing Alt after an Alt+click is not a tap.
        if ws.menubar.alt_click.take_tap() {
            ws.menu_toggle(w, cx)
        }
    }))
    .on_action(cx.listener(|ws, a: &OpenMenu, w, cx| ws.menu_open(a.0, true, w, cx)))
    .on_action(cx.listener(|ws, _: &ToggleMenu, _, cx| {
        ws.menubar.shown = !ws.menubar.shown;
        cx.notify();
    }))
    .on_action(cx.listener(|_, _: &About, w, cx| {
        let v = format!("kiln {}", env!("CARGO_PKG_VERSION"));
        let detail = Some("A Sublime Text style editor");
        drop(w.prompt(PromptLevel::Info, &v, detail, &["OK"], cx));
    }))
}

impl Workspace {
    /// Alt tap / F10: focus the bar on its first menu, or leave it.
    fn menu_toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.menubar.nav {
            Some(_) => self.menu_close(window, cx),
            None => self.menu_open(0, false, window, cx),
        }
    }

    /// Focus the bar on `menu`; `dropdown`: with its dropdown down and first item highlighted.
    fn menu_open(
        &mut self,
        menu: usize,
        dropdown: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mb = &mut self.menubar;
        if mb.nav.is_none() {
            mb.back = window.focused(cx).filter(|f| *f != mb.focus);
            let r = crate::recent::get(cx);
            let syntaxes = crate::highlight::syntax_names();
            mb.menus = menus(&Data {
                files: r.files,
                folders: r.folders,
                projects: r.projects,
                syntaxes: syntaxes.into_iter().map(String::from).collect(),
            });
        }
        let mut nav = Nav {
            menu,
            ..Default::default()
        };
        if dropdown {
            nav.key(&mb.menus, Key::Down);
        }
        mb.nav = Some(nav);
        window.focus(&mb.focus, cx);
        cx.notify();
    }

    /// Where items run: what had focus before the bar, if it is still drawn, else the editor.
    fn menu_target(&self, window: &Window, cx: &Context<Self>) -> FocusHandle {
        let back = self.menubar.back.clone();
        let drawn = |f: &FocusHandle| window.is_action_available_in(&About, f, cx);
        back.filter(drawn)
            .unwrap_or_else(|| self.active_editor().focus_handle(cx))
    }

    fn menu_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menubar.nav.is_none() {
            return;
        }
        let back = self.menu_target(window, cx);
        (self.menubar.nav, self.menubar.back) = (None, None);
        window.focus(&back, cx);
        cx.notify();
    }

    fn menu_key(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        let mb = &mut self.menubar;
        let Some(nav) = &mut mb.nav else { return };
        match nav.key(&mb.menus, key) {
            Outcome::Stay => cx.notify(),
            Outcome::Close => self.menu_close(window, cx),
            Outcome::Run(_) => self.menu_run(window, cx),
        }
    }

    /// Run the highlighted item where the focus was before the bar took it.
    fn menu_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mb = &self.menubar;
        let action = match mb.nav.as_ref().and_then(|n| n.item(&mb.menus)) {
            Some(Item {
                kind: Kind::Run(a), ..
            }) => Some(a.boxed_clone()),
            _ => None,
        };
        self.menu_close(window, cx);
        if let Some(a) = action {
            window.dispatch_action(a, cx);
        }
    }

    /// The bar under the title bar; `bare` is distraction-free mode.
    pub(crate) fn render_menubar(
        &self,
        bare: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let mb = &self.menubar;
        if mb.nav.is_none() && (!mb.shown || bare || window.is_fullscreen()) {
            return None;
        }
        let titles = TITLES.iter().enumerate().map(|(i, &t)| {
            let here = mb.nav.as_ref().filter(|n| n.menu == i);
            let dropdown = here.is_some_and(|n| n.open).then(|| {
                let d = self.menu_dropdown(window, cx);
                deferred(div().absolute().top(px(BAR_H)).left_0().child(d)).with_priority(1)
            });
            div()
                .id(("menu-title", i))
                .relative()
                .h_full()
                .px_2()
                .flex()
                .items_center()
                .when(here.is_some(), |d| d.bg(ui(|u| u.selection)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |ws, _, w, cx| {
                        // Don't let the bar's focus tracking refocus it after a close.
                        w.prevent_default();
                        match &ws.menubar.nav {
                            Some(n) if n.open && n.menu == i => ws.menu_close(w, cx),
                            _ => ws.menu_open(i, false, w, cx),
                        }
                        if let Some(n) = &mut ws.menubar.nav {
                            n.open = true;
                        }
                    }),
                )
                .on_hover(cx.listener(move |ws, hovered: &bool, _, cx| {
                    let open = ws.menubar.nav.as_mut().filter(|n| *hovered && n.open);
                    if let Some(n) = open.filter(|n| n.menu != i) {
                        n.menu = i;
                        n.path.clear();
                        cx.notify();
                    }
                }))
                .child(t)
                .children(dropdown)
        });
        let titles: Vec<_> = titles.collect();
        Some(
            div()
                .id("menubar")
                .key_context("MenuBar")
                .track_focus(&mb.focus)
                .flex_none()
                .h(px(BAR_H))
                .px_1()
                .flex()
                .items_center()
                .bg(ui(|u| u.chrome))
                .border_b_1()
                .border_color(ui(|u| u.border))
                .text_color(ui(|u| u.fg))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, w, cx| {
                        // A click beside the titles: the bar's focus tracking took focus.
                        cx.defer_in(w, |ws, w, cx| {
                            if ws.menubar.nav.is_none() && ws.menubar.focus.is_focused(w) {
                                w.focus(&ws.active_editor().focus_handle(cx), cx);
                            }
                        })
                    }),
                )
                .on_action(cx.listener(|ws, _: &MenuUp, w, cx| ws.menu_key(Key::Up, w, cx)))
                .on_action(cx.listener(|ws, _: &MenuDown, w, cx| ws.menu_key(Key::Down, w, cx)))
                .on_action(cx.listener(|ws, _: &MenuLeft, w, cx| ws.menu_key(Key::Left, w, cx)))
                .on_action(cx.listener(|ws, _: &MenuRight, w, cx| ws.menu_key(Key::Right, w, cx)))
                .on_action(cx.listener(|ws, _: &MenuConfirm, w, cx| ws.menu_key(Key::Enter, w, cx)))
                .on_action(cx.listener(|ws, _: &MenuClose, w, cx| ws.menu_key(Key::Esc, w, cx)))
                .children(titles),
        )
    }

    /// The open menu's column, and one more beside the highlighted row per open submenu.
    fn menu_dropdown(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let mb = &self.menubar;
        let (Some(nav), Some(menu)) = (&mb.nav, mb.nav.as_ref().and_then(|n| mb.menus.get(n.menu)))
        else {
            return div();
        };
        let target = self.menu_target(window, cx);
        // Columns move up to stay in the window, as Windows' own menus do.
        let room = window.viewport_size().height / px(1.) - BAR_H - 4.;
        let (mut items, mut top, mut cols) = (&menu.items[..], 0f32, vec![]);
        for depth in 0..=nav.path.len() {
            let sel = nav.path.get(depth).copied();
            top = top.min(room - offset(items, items.len())).max(0.);
            cols.push(menu_column(items, depth, sel, top, &target, window, cx));
            match sel.map(|i| (i, &items[i].kind)) {
                Some((i, Kind::Sub(v))) => {
                    top += offset(items, i);
                    items = v;
                }
                _ => break,
            }
        }
        div().flex().items_start().children(cols)
    }
}

/// One dropdown column `top` px below the bar, row `sel` highlighted.
fn menu_column(
    items: &[Item],
    depth: usize,
    sel: Option<usize>,
    top: f32,
    target: &FocusHandle,
    window: &Window,
    cx: &mut Context<Workspace>,
) -> impl IntoElement + use<> {
    let rows = items.iter().enumerate().map(|(i, it)| {
        let (hint, live) = match &it.kind {
            Kind::Sep => {
                let line = div().h(px(1.)).w_full().bg(ui(|u| u.border));
                let sep = div().h(px(SEP_H)).flex().items_center().child(line);
                return sep.into_any_element();
            }
            Kind::Run(a) => (
                hint(&**a, target, window),
                window.is_action_available_in(&**a, target, cx),
            ),
            Kind::Sub(_) => ("\u{25B8}".to_string(), true),
        };
        let run = matches!(it.kind, Kind::Run(_));
        div()
            .id(("menu-row", depth * 10_000 + i))
            .h(px(ROW_H))
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_8()
            .whitespace_nowrap()
            .when(sel == Some(i), |d| d.bg(ui(|u| u.selection)))
            .when(!live, |d| d.text_color(ui(|u| u.dim)))
            .on_hover(cx.listener(move |ws, hovered: &bool, _, cx| {
                if let Some(n) = ws.menubar.nav.as_mut().filter(|_| *hovered) {
                    n.path.truncate(depth);
                    n.path.push(i);
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |ws, _, w, cx| {
                if let Some(n) = ws.menubar.nav.as_mut() {
                    n.path.truncate(depth);
                    n.path.push(i);
                }
                if run {
                    ws.menu_run(w, cx)
                }
            }))
            .child(it.label.clone())
            .child(div().text_color(ui(|u| u.dim)).child(hint))
            .into_any_element()
    });
    div()
        .mt(px(top))
        .min_w(px(220.))
        .bg(ui(|u| u.chrome))
        .border_1()
        .border_color(ui(|u| u.border))
        .shadow_lg()
        .occlude()
        .children(rows.collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review 8: releasing Alt after an Alt+click or Alt+drag column select is no tap; the next
    /// Alt press is one again.
    #[test]
    fn alt_release_after_alt_click_is_no_tap() {
        let mut a = AltClick::default();
        assert!(a.take_tap());
        a.modifiers_changed(true);
        a.mouse_down(true);
        assert!(!a.take_tap());
        assert!(a.take_tap());
        // A plain click doesn't count; a held Alt pressed again clears a click.
        a.mouse_down(false);
        assert!(a.take_tap());
        a.mouse_down(true);
        a.modifiers_changed(false);
        a.modifiers_changed(true);
        assert!(a.take_tap());
        // Ctrl+Alt+click, Ctrl let go first: Alt is still held, so still no tap.
        a.mouse_down(true);
        a.modifiers_changed(true);
        assert!(!a.take_tap());
    }

    fn sample() -> Vec<Menu> {
        let data = Data {
            projects: vec![PathBuf::from("C:/p/a.sublime-project")],
            syntaxes: (0..60)
                .map(|i| format!("{}{i}", (b'A' + i / 3) as char))
                .collect(),
            ..Default::default()
        };
        menus(&data)
    }

    fn find<'a>(items: &'a [Item], label: &str) -> &'a Item {
        items
            .iter()
            .find(|i| i.label == label)
            .unwrap_or_else(|| panic!("no {label}"))
    }

    fn sub<'a>(items: &'a [Item], label: &str) -> &'a [Item] {
        match &find(items, label).kind {
            Kind::Sub(v) => v,
            _ => panic!("{label} is not a submenu"),
        }
    }

    fn action<'a>(items: &'a [Item], label: &str) -> &'a str {
        match &find(items, label).kind {
            Kind::Run(a) => a.name(),
            _ => panic!("{label} is not a command"),
        }
    }

    #[test]
    fn sublimes_menus_in_order_with_their_submenus() {
        let m = sample();
        assert_eq!(m.len(), TITLES.len());
        let edit = &m[1].items;
        assert_eq!(
            action(sub(edit, "Line"), "Duplicate Line"),
            "editor::DuplicateLine"
        );
        assert_eq!(
            action(sub(edit, "Comment"), "Toggle Comment"),
            "editor::ToggleComment"
        );
        assert_eq!(
            action(sub(edit, "Convert Case"), "Upper Case"),
            "editor::UpperCase"
        );
        assert_eq!(
            action(&m[3].items, "Incremental Find"),
            "workspace::IncrementalFind"
        );
        let view = &m[4].items;
        assert_eq!(
            action(sub(view, "Layout"), "Columns: 2"),
            "workspace::LayoutColumns2"
        );
        assert_eq!(action(view, "Toggle Menu"), "menubar::ToggleMenu");
        assert_eq!(action(&m[9].items, "About kiln"), "menubar::About");
    }

    #[test]
    fn no_separator_leads_trails_or_doubles() {
        fn check(items: &[Item], at: &str) {
            let sep: Vec<bool> = items.iter().map(|i| matches!(i.kind, Kind::Sep)).collect();
            assert!(
                !sep.first().unwrap_or(&false),
                "{at} starts with a separator"
            );
            assert!(!sep.last().unwrap_or(&false), "{at} ends with a separator");
            assert!(
                !sep.windows(2).any(|w| w[0] && w[1]),
                "{at} doubles a separator"
            );
            for i in items {
                if let Kind::Sub(v) = &i.kind {
                    assert!(!v.is_empty(), "{at} > {} is empty", i.label);
                    check(v, &i.label);
                }
            }
        }
        for (m, title) in sample().iter().zip(TITLES) {
            check(&m.items, title);
        }
        // Nothing recent: the Open Recent submenus still have their fixed items.
        let none = Data {
            syntaxes: vec!["Plain Text".into()],
            ..Default::default()
        };
        for (m, title) in menus(&none).iter().zip(TITLES) {
            check(&m.items, title);
        }
    }

    #[test]
    fn recent_projects_open_from_the_project_menu() {
        let m = sample();
        let recent = sub(&m[7].items, "Open Recent");
        assert_eq!(
            action(recent, "C:/p/a.sublime-project"),
            "workspace::OpenRecentProject"
        );
    }

    #[test]
    fn long_syntax_list_is_split_into_lettered_groups_that_fit_the_window() {
        let m = sample();
        let groups = sub(&m[4].items, "Syntax");
        assert!(groups.len() > 1);
        let mut n = 0;
        for g in groups {
            let Kind::Sub(v) = &g.kind else {
                panic!("{} is not a group", g.label)
            };
            assert!(v.len() <= 25, "{} has {}", g.label, v.len());
            n += v.len();
        }
        assert_eq!(n, 60);
        assert_eq!(groups[0].label, "A \u{2013} I");
        assert_eq!(
            action(sub(groups, "A \u{2013} I"), "A0"),
            "workspace::SetSyntax"
        );
    }

    fn menus3() -> Vec<Menu> {
        let run = |l: &str| Item {
            label: l.into(),
            kind: Kind::Run(Box::new(About)),
        };
        let sep = || Item {
            label: String::new(),
            kind: Kind::Sep,
        };
        let sub = |l: &str, v| Item {
            label: l.into(),
            kind: Kind::Sub(v),
        };
        vec![
            Menu {
                items: vec![
                    run("a0"),
                    sep(),
                    sub("a2", vec![run("x"), run("y")]),
                    run("a3"),
                ],
            },
            Menu {
                items: vec![run("b0")],
            },
            Menu {
                items: vec![run("c0"), run("c1")],
            },
        ]
    }

    fn nav(menu: usize, open: bool, path: &[usize]) -> Nav {
        Nav {
            menu,
            open,
            path: path.to_vec(),
        }
    }

    #[test]
    fn bar_focus_moves_between_menus_and_down_opens() {
        let m = menus3();
        let mut n = nav(0, false, &[]);
        assert_eq!(n.key(&m, Key::Left), Outcome::Stay);
        assert_eq!(n, nav(2, false, &[]));
        n.key(&m, Key::Right);
        assert_eq!(n, nav(0, false, &[]));
        n.key(&m, Key::Down);
        assert_eq!(n, nav(0, true, &[0]));
        let mut n = nav(1, false, &[]);
        n.key(&m, Key::Enter);
        assert_eq!(n, nav(1, true, &[0]));
        assert_eq!(nav(0, false, &[]).key(&m, Key::Esc), Outcome::Close);
    }

    #[test]
    fn up_down_skip_separators_and_wrap() {
        let m = menus3();
        let mut n = nav(0, true, &[0]);
        n.key(&m, Key::Down);
        assert_eq!(n.path, [2]);
        n.key(&m, Key::Down);
        n.key(&m, Key::Down);
        assert_eq!(n.path, [0]);
        n.key(&m, Key::Up);
        assert_eq!(n.path, [3]);
        // Opened by a click, nothing highlighted: Down takes the first, Up the last.
        let mut n = nav(0, true, &[]);
        n.key(&m, Key::Down);
        assert_eq!(n.path, [0]);
        let mut n = nav(0, true, &[]);
        n.key(&m, Key::Up);
        assert_eq!(n.path, [3]);
    }

    #[test]
    fn right_enters_submenus_else_next_menu_and_left_comes_back() {
        let m = menus3();
        let mut n = nav(0, true, &[2]);
        n.key(&m, Key::Right);
        assert_eq!(n, nav(0, true, &[2, 0]));
        n.key(&m, Key::Down);
        assert_eq!(n.path, [2, 1]);
        n.key(&m, Key::Left);
        assert_eq!(n, nav(0, true, &[2]));
        n.key(&m, Key::Left);
        assert_eq!(n, nav(2, true, &[0]));
        let mut n = nav(0, true, &[0]);
        n.key(&m, Key::Right);
        assert_eq!(n, nav(1, true, &[0]));
        // Enter opens a submenu too; Esc closes just it.
        let mut n = nav(0, true, &[2]);
        assert_eq!(n.key(&m, Key::Enter), Outcome::Stay);
        assert_eq!(n.path, [2, 0]);
        assert_eq!(n.key(&m, Key::Esc), Outcome::Stay);
        assert_eq!(n.path, [2]);
        assert_eq!(n.key(&m, Key::Esc), Outcome::Close);
    }

    #[test]
    fn enter_runs_the_highlighted_command() {
        let m = menus3();
        assert_eq!(
            nav(0, true, &[2, 1]).key(&m, Key::Enter),
            Outcome::Run(vec![2, 1])
        );
        assert_eq!(
            nav(2, true, &[1]).key(&m, Key::Enter),
            Outcome::Run(vec![1])
        );
        assert_eq!(nav(2, true, &[]).key(&m, Key::Enter), Outcome::Stay);
    }

    #[test]
    fn row_offsets_count_separators() {
        let m = menus3();
        assert_eq!(offset(&m[0].items, 0), 0.);
        assert_eq!(offset(&m[0].items, 2), ROW_H + SEP_H);
        assert_eq!(offset(&m[0].items, 3), 2. * ROW_H + SEP_H);
    }

    fn mods(s: &str) -> Modifiers {
        Modifiers {
            control: s.contains('c'),
            alt: s.contains('a'),
            shift: s.contains('s'),
            ..Default::default()
        }
    }

    #[test]
    fn key_hints_read_like_sublimes() {
        assert_eq!(stroke_text(&mods("cs"), "p"), "Ctrl+Shift+P");
        assert_eq!(stroke_text(&mods(""), "f3"), "F3");
        assert_eq!(stroke_text(&mods("a"), "-"), "Alt+-");
        assert_eq!(stroke_text(&mods("c"), "pagedown"), "Ctrl+PageDown");
        assert_eq!(stroke_text(&mods("c"), "`"), "Ctrl+`");
        assert_eq!(stroke_text(&mods("s"), "enter"), "Shift+Enter");
    }

    #[test]
    fn access_keys_use_only_free_keys_and_alt_layouts_still_work() {
        let all = crate::settings::default_bindings();
        let text = |b: &KeyBinding| keys_text(b);
        for b in all
            .iter()
            .filter(|b| b.action().name() == "menubar::OpenMenu")
        {
            let same = all.iter().filter(|o| text(o) == text(b)).count();
            assert_eq!(same, 1, "{} is bound elsewhere too", text(b));
        }
        let keymap = gpui::Keymap::new(all);
        let ctx = |c: &[&str]| -> Vec<gpui::KeyContext> {
            c.iter()
                .map(|c| gpui::KeyContext::parse(c).unwrap())
                .collect()
        };
        let editor = ctx(&["Workspace", "Editor"]);
        for (keys, want) in [
            ("alt-f", "menubar::OpenMenu"),
            ("alt-i", "menubar::OpenMenu"),
            ("f10", "menubar::FocusMenuBar"),
            ("alt", "menubar::FocusMenuBar"),
            ("ctrl-i", "workspace::IncrementalFind"),
            ("alt-shift-2", "workspace::LayoutColumns2"),
            ("alt-@", "workspace::LayoutColumns2"),
            ("alt-q", "editor::WrapParagraphAtRuler"),
        ] {
            let input = [gpui::Keystroke::parse(keys).unwrap()];
            let (found, _) = keymap.bindings_for_input(&input, &editor);
            assert_eq!(found[0].action().name(), want, "{keys}");
        }
        let input = [gpui::Keystroke::parse("down").unwrap()];
        let (found, _) = keymap.bindings_for_input(&input, &ctx(&["Workspace", "MenuBar"]));
        assert_eq!(found[0].action().name(), "menubar::MenuDown");
    }

    #[test]
    fn hint_prefers_the_users_binding_then_the_first_builtin() {
        let defaults = ["ctrl-y", "ctrl-shift-z"];
        let is_default = |b: &&str| defaults.contains(b);
        assert_eq!(
            pick(&["ctrl-y", "ctrl-shift-z"], is_default),
            Some(&"ctrl-y")
        );
        assert_eq!(
            pick(&["ctrl-y", "ctrl-shift-z", "f1"], is_default),
            Some(&"f1")
        );
        assert_eq!(pick::<&str>(&[], is_default), None);
    }
}
