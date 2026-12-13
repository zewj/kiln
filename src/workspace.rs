//! The window's root view: owns the open editors, the window title and the pickers.

use crate::buffer::{Buffer, SavedSelections, Selection};
use crate::build::{BuildEvent, BuildPanel, BuildSystem};
use crate::editor::{BG, Editor, TEXT_FG, ViewState, themed, ui};
use crate::encoding::Encoding;
use crate::files;
use crate::findbar::{FindBar, FindEvent};
use crate::findinfiles::{self, Generation, Hit};
use crate::index::{self, Entry, Index};
use crate::jumps::Jumps;
use crate::palette::{GotoHistory, Picker, humanize, parse_goto, split_anything};
use crate::panes::{Layout, Panes};
use crate::project::{Excludes, Project, Roots};
use crate::search::{self, Query, Step};
use crate::session::{self, Session};
use crate::sidebar::{Sidebar, SidebarEvent, Target};
use crate::symbols::{self, Symbol};
use crate::tabbar::{TabInfo, tab_bar};
use crate::tabs::Tabs;
use gpui::{
    Action, Bounds, Context, ElementInputHandler, Entity, EntityId, EntityInputHandler,
    FocusHandle, Focusable, FontWeight, HighlightStyle, MouseButton, MouseMoveEvent,
    PathPromptOptions, Pixels, Point, PromptLevel, SharedString, StyledText, UTF16Selection,
    Window, actions, canvas, div, prelude::*, px, rgb,
};
use regex::Regex;
use std::{
    ops::Range,
    path::{Path, PathBuf},
    time::SystemTime,
};

actions!(
    workspace,
    [
        Open,
        GotoAnything,
        GotoLine,
        GotoSymbol,
        CommandPalette,
        PickerUp,
        PickerDown,
        PickerConfirm,
        PickerClose,
        PickerBackspace,
        ToggleSidebar,
        NewFile,
        ShowUnsavedChanges,
        CloseTab,
        CloseAllTabs,
        ReopenClosedTab,
        NextTab,
        PrevTab,
        SplitRight,
        SingleColumn,
        FocusPane1,
        FocusPane2,
        FocusPane3,
        FocusPane4,
        LayoutColumns2,
        LayoutColumns3,
        LayoutColumns4,
        LayoutRows2,
        LayoutRows3,
        LayoutGrid4,
        MoveToGroup1,
        MoveToGroup2,
        MoveToGroup3,
        MoveToGroup4,
        FocusGroupLeft,
        FocusGroupRight,
        MoveTabLeft,
        MoveTabRight,
        Find,
        Replace,
        FindNextMatch,
        FindPrevMatch,
        OpenSettings,
        OpenSyntaxSettings,
        OpenKeyBindings,
        FindInFiles,
        OpenFolder,
        CloseOtherTabs,
        CloseTabsToTheRight,
        CloseUnmodifiedTabs,
        CloseDeletedFiles,
        CopyFilePath,
        RevealInSideBar,
        SideBarCollapseAll,
        GotoSymbolInProject,
        GotoDefinition,
        JumpBack,
        JumpForward,
        ToggleFullScreen,
        ToggleDistractionFree,
        NewWindow,
        Exit,
        CloseWindow,
        NewSnippet,
        OpenRecent,
        OpenRecentFolder,
        ClearRecentItems,
        OpenProject,
        SaveProjectAs,
        EditProject,
        CloseProject,
        SwitchProject,
        AddFolderToProject,
        IncrementalFind,
    ]
);

/// Switch Project's picks: open this project file.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = workspace, no_json)]
pub struct OpenRecentProject(pub PathBuf);

/// Open Recent's picks: open this file, or make this folder the workspace folder.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = workspace, no_json)]
pub struct OpenRecentPath(pub PathBuf);

#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = workspace, no_json)]
pub struct OpenRecentDir(pub PathBuf);

/// Set Syntax: highlight the active editor as the named syntax.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = workspace, no_json)]
pub struct SetSyntax(pub String);

/// Indentation, line ending and encoding commands from the palette, for the active editor.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = workspace, no_json)]
pub struct FileFormat(pub Format);

#[derive(Clone, Copy, PartialEq)]
pub enum Format {
    ConvertIndentation {
        to_spaces: bool,
    },
    IndentUsingSpaces,
    TabWidth(usize),
    /// "CRLF", "LF" or "CR".
    LineEnding(&'static str),
    SaveWith(Encoding),
    ReopenWith(Encoding),
}

/// The palette's `FileFormat` entries, Sublime's wording.
fn format_commands() -> Vec<(String, Format)> {
    let mut v: Vec<(String, Format)> = vec![
        (
            "Indentation: Convert to Spaces".into(),
            Format::ConvertIndentation { to_spaces: true },
        ),
        (
            "Indentation: Convert to Tabs".into(),
            Format::ConvertIndentation { to_spaces: false },
        ),
        ("Indent Using Spaces".into(), Format::IndentUsingSpaces),
    ];
    v.extend([2, 4, 8].map(|w| (format!("Tab Width: {w}"), Format::TabWidth(w))));
    v.extend(
        [("Windows", "CRLF"), ("Unix", "LF"), ("Mac", "CR")]
            .map(|(os, e)| (format!("Line Endings: {os}"), Format::LineEnding(e))),
    );
    for e in Encoding::ALL {
        v.push((
            format!("Save with Encoding: {}", e.name()),
            Format::SaveWith(e),
        ));
    }
    for e in Encoding::ALL {
        v.push((
            format!("Reopen with Encoding: {}", e.name()),
            Format::ReopenWith(e),
        ));
    }
    v
}

/// The command palette's name for an action: Sublime's wording where `humanize` differs.
fn command_label(name: &str) -> String {
    match name {
        "workspace::CloseTabsToTheRight" => "Close Tabs to the Right".into(),
        "workspace::RevealInSideBar" => "Reveal in Side Bar".into(),
        "settings::SelectColorScheme" => "UI: Select Color Scheme".into(),
        "settings::SelectFont" => "UI: Select Font".into(),
        "workspace::SideBarCollapseAll" => "Side Bar: Collapse All".into(),
        "build::BuildWith" => "Build With...".into(),
        "workspace::GotoSymbolInProject" => "Goto Symbol in Project".into(),
        "menubar::ToggleMenu" => "View: Toggle Menu".into(),
        "menubar::About" => "Help: About kiln".into(),
        "editor::SpellingSuggestions" => "Spelling: Suggestions".into(),
        "editor::ToggleSpellCheck" => "Spelling: Toggle Spell Check".into(),
        "editor::NextMisspelling" => "Spelling: Next Misspelling".into(),
        "editor::PrevMisspelling" => "Spelling: Prev Misspelling".into(),
        "workspace::NewSnippet" => "Tools: New Snippet...".into(),
        "workspace::OpenRecent" => "File: Open Recent".into(),
        "workspace::OpenRecentFolder" => "File: Open Recent Folder".into(),
        "workspace::ClearRecentItems" => "File: Clear Recent Items".into(),
        "workspace::OpenProject" => "Project: Open Project...".into(),
        "workspace::SaveProjectAs" => "Project: Save Project As...".into(),
        "workspace::EditProject" => "Project: Edit Project".into(),
        "workspace::CloseProject" => "Project: Close Project".into(),
        "workspace::SwitchProject" => "Project: Switch Project".into(),
        "workspace::AddFolderToProject" => "Project: Add Folder to Project...".into(),
        "editor::SwapCase" => "Convert Case: Swap Case".into(),
        "editor::TitleCase" => "Convert Case: Title Case".into(),
        "editor::ConvertToSnakeCase" => "Convert Case: snake_case".into(),
        "editor::ConvertToCamelCase" => "Convert Case: camelCase".into(),
        "editor::ConvertToPascalCase" => "Convert Case: PascalCase".into(),
        "editor::ConvertToKebabCase" => "Convert Case: kebab-case".into(),
        "editor::ConvertToUpperSnakeCase" => "Convert Case: UPPER_SNAKE_CASE".into(),
        "editor::Rot13" => "Rot13 Selection".into(),
        "editor::SetMark" => "Mark: Set Mark".into(),
        "editor::SelectToMark" => "Mark: Select to Mark".into(),
        "editor::DeleteToMark" => "Mark: Delete to Mark".into(),
        "editor::SwapWithMark" => "Mark: Swap with Mark".into(),
        "editor::ClearMark" => "Mark: Clear Mark".into(),
        "editor::ShowScopeName" => "Developer: Show Scope Name".into(),
        "editor::SortLines" => "Sort Lines (Case Sensitive)".into(),
        "editor::SortLinesCaseInsensitive" => "Sort Lines (Case Insensitive)".into(),
        "editor::PermuteLinesReverse" => "Permute Lines: Reverse".into(),
        "editor::PermuteLinesUnique" => "Permute Lines: Unique".into(),
        "editor::PermuteLinesShuffle" => "Permute Lines: Shuffle".into(),
        "editor::PermuteSelectionsSort" => "Permute Selections: Sort".into(),
        "editor::PermuteSelectionsReverse" => "Permute Selections: Reverse".into(),
        "editor::PermuteSelectionsUnique" => "Permute Selections: Unique".into(),
        "editor::PermuteSelectionsShuffle" => "Permute Selections: Shuffle".into(),
        "editor::ReindentLines" => "Indentation: Reindent Lines".into(),
        "editor::PasteAndIndent" => "Paste and Indent".into(),
        "tag::CloseTag" => "Tag: Close Tag".into(),
        "tag::ExpandSelectionToTag" => "Tag: Expand Selection to Tag".into(),
        "tag::WrapSelectionWithTag" => "Tag: Wrap Selection With Tag".into(),
        n if n.starts_with("lsp::") => format!("LSP: {}", humanize(n)),
        _ => {
            // "Fold Level2" -> "Fold Level 2"
            let s = humanize(name);
            match s.char_indices().last() {
                Some((i, c)) if c.is_ascii_digit() && s[..i].ends_with(char::is_alphabetic) => {
                    format!("{} {c}", &s[..i])
                }
                _ => s,
            }
        }
    }
}

/// Most matches one search collects.
const MATCH_LIMIT: usize = 100_000;

/// From this size on, the find bar searches while typing off the UI thread.
const BACKGROUND_FIND_BYTES: usize = 1 << 20;

/// Gap between split panes, also the divider's grab area.
const DIVIDER: f32 = 4.;

/// An untitled tab never typed in: what an otherwise empty group shows.
fn placeholder(ed: &Entity<Editor>, cx: &gpui::App) -> bool {
    let ed = ed.read(cx);
    ed.path().is_none() && !ed.is_dirty() && ed.buffer().len_chars() == 0
}

thread_local! {
    /// Discard prompts and file dialogs open: `save_on_focus_lost` waits, as the dialog taking
    /// focus would otherwise save the changes it asks about, or Save As would first save into
    /// the old file.
    static ASKING: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether a discard prompt or file dialog is open.
pub fn asking() -> bool {
    ASKING.get() > 0
}

/// Open a native dialog with `open`, holding `save_on_focus_lost` off until it answers (or
/// is dropped unanswered): see `ASKING`.
pub(crate) fn dialog<T: 'static>(
    cx: &mut gpui::App,
    open: impl FnOnce(&mut gpui::App) -> futures::channel::oneshot::Receiver<T>,
) -> futures::channel::oneshot::Receiver<T> {
    struct Held;
    impl Drop for Held {
        fn drop(&mut self) {
            ASKING.set(ASKING.get() - 1);
        }
    }
    // Before the dialog: a native one may run its own message loop, blur included.
    ASKING.set(ASKING.get() + 1);
    let held = Held;
    let rx = open(cx);
    let (tx, out) = futures::channel::oneshot::channel();
    cx.spawn(async move |_| {
        let _held = held;
        if let Ok(a) = rx.await {
            tx.send(a).ok();
        }
    })
    .detach();
    out
}

/// `window.prompt` for a question that may discard unsaved changes; see `ASKING`.
fn ask(
    msg: &str,
    detail: Option<&str>,
    answers: &[&str],
    window: &mut Window,
    cx: &mut gpui::App,
) -> futures::channel::oneshot::Receiver<usize> {
    dialog(cx, |cx| {
        window.prompt(PromptLevel::Warning, msg, detail, answers, cx)
    })
}

/// Ask to discard unsaved changes in `n` editors, if any. 0 from the receiver means "discard".
pub fn ask_discard(
    n: usize,
    window: &mut Window,
    cx: &mut gpui::App,
) -> Option<futures::channel::oneshot::Receiver<usize>> {
    let msg = if n > 1 {
        format!("Discard unsaved changes in {n} files?")
    } else {
        "Discard unsaved changes?".into()
    };
    (n > 0).then(|| ask(&msg, None, &["Discard", "Cancel"], window, cx))
}

/// `close_windows_when_empty`: whether a window left with `tabs_left` tabs closes. As in
/// Sublime, not while a folder is open in it; kiln always has a root folder, so that is taken
/// as: a project is open or the sidebar is shown.
fn closes_when_empty(setting: bool, tabs_left: usize, folder_open: bool) -> bool {
    setting && tabs_left == 0 && !folder_open
}

/// Where `window` is, for the session: its normal bounds and whether it is maximized.
fn placement(window: &Window) -> session::Placement {
    let (b, maximized, full_screen) = match window.window_bounds() {
        gpui::WindowBounds::Maximized(b) => (b, true, false),
        gpui::WindowBounds::Fullscreen(b) => (b, false, true),
        gpui::WindowBounds::Windowed(b) => (b, false, false),
    };
    session::Placement {
        x: b.origin.x.into(),
        y: b.origin.y.into(),
        w: b.size.width.into(),
        h: b.size.height.into(),
        maximized,
        full_screen,
    }
}

pub fn key_bindings() -> Vec<gpui::KeyBinding> {
    use gpui::KeyBinding as K;
    let (c, p, k) = (Some("Workspace"), Some("Picker"), Some("Console"));
    vec![
        K::new("ctrl-o", Open, c),
        K::new("ctrl-k ctrl-o", OpenFolder, c),
        K::new("ctrl-p", GotoAnything, c),
        K::new("ctrl-shift-p", CommandPalette, c),
        K::new("ctrl-g", GotoLine, c),
        K::new("ctrl-r", GotoSymbol, c),
        K::new("ctrl-k ctrl-b", ToggleSidebar, c),
        K::new("ctrl-n", NewFile, c),
        K::new("ctrl-shift-n", NewWindow, c),
        K::new("ctrl-shift-w", CloseWindow, c),
        K::new("ctrl-w", CloseTab, c),
        K::new("ctrl-k ctrl-w", CloseAllTabs, c),
        K::new("ctrl-shift-t", ReopenClosedTab, c),
        K::new("ctrl-tab", NextTab, c),
        K::new("ctrl-pagedown", NextTab, c),
        K::new("ctrl-shift-tab", PrevTab, c),
        K::new("ctrl-pageup", PrevTab, c),
        K::new("ctrl-k ctrl-up", SplitRight, c),
        // Windows reports shift+digit as the shifted symbol on US layouts: bind both.
        K::new("alt-shift-1", SingleColumn, c),
        K::new("alt-!", SingleColumn, c),
        K::new("alt-shift-2", LayoutColumns2, c),
        K::new("alt-@", LayoutColumns2, c),
        K::new("alt-shift-3", LayoutColumns3, c),
        K::new("alt-#", LayoutColumns3, c),
        K::new("alt-shift-4", LayoutColumns4, c),
        K::new("alt-$", LayoutColumns4, c),
        K::new("alt-shift-8", LayoutRows2, c),
        K::new("alt-*", LayoutRows2, c),
        K::new("alt-shift-9", LayoutRows3, c),
        K::new("alt-(", LayoutRows3, c),
        K::new("alt-shift-5", LayoutGrid4, c),
        K::new("alt-%", LayoutGrid4, c),
        K::new("ctrl-1", FocusPane1, c),
        K::new("ctrl-2", FocusPane2, c),
        K::new("ctrl-3", FocusPane3, c),
        K::new("ctrl-4", FocusPane4, c),
        K::new("ctrl-shift-1", MoveToGroup1, c),
        K::new("ctrl-!", MoveToGroup1, c),
        K::new("ctrl-shift-2", MoveToGroup2, c),
        K::new("ctrl-@", MoveToGroup2, c),
        K::new("ctrl-shift-3", MoveToGroup3, c),
        K::new("ctrl-#", MoveToGroup3, c),
        K::new("ctrl-shift-4", MoveToGroup4, c),
        K::new("ctrl-$", MoveToGroup4, c),
        K::new("ctrl-k ctrl-left", FocusGroupLeft, c),
        K::new("ctrl-k ctrl-right", FocusGroupRight, c),
        K::new("ctrl-shift-pageup", MoveTabLeft, c),
        K::new("ctrl-shift-pagedown", MoveTabRight, c),
        K::new("ctrl-f", Find, c),
        K::new("ctrl-h", Replace, c),
        K::new("ctrl-i", IncrementalFind, c),
        K::new("f3", FindNextMatch, c),
        K::new("shift-f3", FindPrevMatch, c),
        K::new("up", PickerUp, p),
        K::new("down", PickerDown, p),
        K::new("enter", PickerConfirm, p),
        K::new("escape", PickerClose, p),
        K::new("backspace", PickerBackspace, p),
        K::new("ctrl-shift-f", FindInFiles, c),
        K::new("ctrl-b", crate::build::Build, c),
        K::new("ctrl-shift-b", crate::build::BuildWith, c),
        K::new("f4", crate::build::NextResult, c),
        K::new("shift-f4", crate::build::PrevResult, c),
        // With the editor focused, Escape is editor::SingleCursor; see render's capture_action.
        K::new("escape", crate::build::HideBuildPanel, c),
        K::new("ctrl-shift-r", GotoSymbolInProject, c),
        K::new("f12", GotoDefinition, c),
        K::new("alt--", JumpBack, c),
        K::new("alt-shift--", JumpForward, c),
        // Windows may report shift+minus as the shifted symbol, like alt-@ above.
        K::new("alt-_", JumpForward, c),
        K::new("alt-shift-_", JumpForward, c),
        K::new("ctrl-`", crate::console::ToggleConsole, c),
        K::new("enter", crate::console::ConsoleRun, k),
        K::new("up", crate::console::ConsoleUp, k),
        K::new("down", crate::console::ConsoleDown, k),
        K::new("backspace", crate::console::ConsoleBackspace, k),
        K::new("escape", crate::console::ConsoleClose, k),
        K::new("f11", ToggleFullScreen, c),
        K::new("shift-f11", ToggleDistractionFree, c),
    ]
}

enum PickerKind {
    /// Labels of files under these folders.
    Files(Roots),
    /// Each action with the text of its key binding.
    Commands(Vec<(Box<dyn Action>, String)>),
    /// Goto Line in a buffer of this many lines; the query is "line[:col]" and the list is empty.
    Line(usize),
    /// Goto Symbol: the symbols of the previewed editor.
    Symbols(Vec<Symbol>),
    /// Find in Files: the query's hits under the workspace root, and whether more were cut.
    FindInFiles(Vec<Hit>, bool),
    /// Build With...: the build systems for this file.
    Build(PathBuf, Vec<BuildSystem>),
    /// Goto Symbol in Project, or Goto Definition's candidates: paths are under the root.
    ProjectSymbols(Vec<Entry>),
    /// Goto Reference: the word, its references under these folders, and whether more were cut
    /// (`None` while searching).
    References(Roots, String, Vec<Hit>, Option<bool>),
    /// The sidebar's context menu for a row, drawn at a window position.
    Menu(Target, Point<Pixels>, Vec<MenuItem>),
    /// The name for a New File / New Folder / Rename of a sidebar row, typed at the bottom.
    Name(NameOp, Target),
    /// UI: Select Color Scheme / Select Font: values of these settings keys, previewed live;
    /// the value from before, put back on cancel.
    Setting(&'static [&'static str], String),
}

struct Palette {
    picker: Picker,
    kind: PickerKind,
    /// The editor a Line/Symbols picker previews in, and its view from before the picker opened.
    origin: Option<(Entity<Editor>, ViewState)>,
    /// Opened as Goto Anything, where ':', '@' or '#' (after a file, or alone for this file)
    /// switch to line, symbols or text.
    anything: bool,
    /// Goto Anything: the query in front of the picker's own, up to and including the
    /// operator ("main@", ":"); empty while listing files.
    head: String,
}

impl Palette {
    /// What the query shows in front of the picker's own query.
    fn prefix(&self) -> &str {
        &self.head
    }
}

/// A file Goto Anything shows while its picker is open, as Sublime's preview: dropped again
/// unless it is picked.
struct Transient {
    /// The tab that was showing before the first preview, shown again on cancel.
    back: Entity<Editor>,
    path: PathBuf,
    /// Its picker label, for the history.
    label: String,
    /// The tab the preview opened, if the file was not open; not watched until it is kept.
    opened: Option<Entity<Editor>>,
}

pub struct Workspace {
    /// Goto Anything, Find in Files and the sidebar work under this folder; Open Folder changes it.
    root: PathBuf,
    /// Editor groups in a Sublime layout, each with its own tabs. No group is ever empty: one
    /// that loses its last tab gets an untitled one, as the group stays until the layout changes.
    panes: Panes<Tabs<Entity<Editor>>>,
    /// The splitter being dragged: (vertical, its boundary index in the layout's cols or rows).
    divider_drag: Option<(bool, usize)>,
    /// Where the groups were last drawn, to turn a splitter drag into a layout fraction.
    pane_area: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// The open tab context menu's position; its entries act on the active tab.
    tab_menu: Option<Point<Pixels>>,
    sidebar: Entity<Sidebar>,
    show_sidebar: bool,
    palette: Option<Palette>,
    /// Focused while a picker is open, so keys and typed text never reach an editor.
    palette_focus: FocusHandle,
    title: String,
    /// Bumped per Goto Anything, so a slow file listing can't fill a newer picker.
    files_request: u64,
    /// This Goto Anything's file listing, once it landed.
    goto_files: Option<(Roots, Vec<String>)>,
    /// What Goto Anything picked for which query.
    goto_history: GotoHistory,
    /// The file Goto Anything is previewing.
    transient: Option<Transient>,
    /// Bumped per preview, so a slow file read can't show an older pick.
    preview_gen: u64,
    console: Entity<crate::console::Console>,
    show_console: bool,
    /// Find/replace panel; it searches the active editor's buffer.
    find: Entity<FindBar>,
    show_find: bool,
    /// Find-in-selection ranges and the editor they belong to; mapped through the bar's own
    /// replacements, re-taken when the toggle turns on or the bar opens on a multi-line selection.
    find_scopes: (Vec<Range<usize>>, Option<gpui::EntityId>),
    /// Bumped per status change, so a slow background match count can't overwrite a newer one.
    find_count: u64,
    /// The search while typing in a big buffer; replacing it drops one not started yet.
    find_task: Option<gpui::Task<()>>,
    /// Bumped per Find in Files query; a running search stops once it is superseded.
    fif: Generation,
    /// Goto Reference's searches, so a slow one can't fill a newer picker.
    refs: Generation,
    /// The folder Find in Files searches: `root`, or one picked by Find in Folder.
    fif_root: PathBuf,
    /// What Find in Files searches: every folder, or the one Find in Folder picked.
    fif_roots: Roots,
    /// Shift+F11: no sidebar, tabs, minimap or status bar; the text column centred.
    distraction_free: bool,
    /// Closed files with their caret/scroll, most recent last, for ctrl-shift-t.
    closed: Vec<(PathBuf, ViewState)>,
    /// Build output, shown under the panes.
    build: Entity<BuildPanel>,
    show_build: bool,
    /// The build system last picked in Build With..., which Ctrl+B then runs where it applies.
    build_choice: Option<String>,
    /// Symbols of the files under `index_roots`; `None` while the first walk runs.
    index: Option<Index>,
    /// The folders the index was built from; its paths are their labels.
    index_roots: Roots,
    /// The open `.sublime-project`, or one not saved yet (empty path) after Add Folder.
    project: Option<Project>,
    /// The folders the sidebar shows, to notice when settings change their excludes.
    shown_roots: Roots,
    /// Bumped per walk; a walk for an older root is dropped.
    index_gen: Generation,
    /// Files saved while the walk ran, re-read once it lands.
    index_stale: Vec<String>,
    /// A walk of `root` was started: the index is built on first use, not at every launch.
    index_started: bool,
    /// Positions left by Goto jumps, for Jump Back / Jump Forward.
    jumps: Jumps<Spot>,
    /// The window's place on screen, kept for the session.
    placement: session::Placement,
    pub(crate) menubar: crate::menubar::MenuBar,
    /// Incremental find (Ctrl+I): the editor, its view to go back to on Esc, and the selection
    /// typing searches from.
    incremental: Option<(Entity<Editor>, ViewState, Range<usize>)>,
}

/// A caret position a jump left, in an open editor or a file that may since have closed.
#[derive(Clone, PartialEq)]
struct Spot {
    editor: EntityId,
    path: Option<PathBuf>,
    line: usize,
    col: usize,
}

/// Most closed tabs ctrl-shift-t remembers.
const CLOSED_LIMIT: usize = 50;

impl Workspace {
    /// A window on `path` (or an untitled file), or on a restored `session` (already sanitized).
    pub fn new(
        path: Option<PathBuf>,
        session: Option<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::timings::mark("window open, building workspace");
        // A project named on the command line, or the one the session had open.
        let (path, project) = match path {
            Some(p) if crate::project::is_project_file(&p) => (None, Some(p)),
            p => (p, session.as_ref().and_then(|s| s.project.clone())),
        };
        let root = session
            .as_ref()
            .and_then(|s| s.root.clone())
            .filter(|r| r.is_dir())
            .or_else(|| {
                path.as_deref()
                    .and_then(Path::parent)
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_path_buf)
            })
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let palette_focus = cx.focus_handle();
        // Clicking elsewhere (e.g. into the editor) closes the picker.
        // Focus events arrive while the window draws, when a redraw can't be requested; defer.
        cx.on_blur(&palette_focus, window, |_, window, cx| {
            cx.defer_in(window, |this, window, cx| this.palette_blurred(window, cx))
        })
        .detach();
        let sidebar = cx.new(|cx| Sidebar::new(root.clone(), cx));
        crate::timings::mark("sidebar tree listed");
        cx.subscribe_in(
            &sidebar,
            window,
            |this, _, ev: &SidebarEvent, window, cx| match ev {
                SidebarEvent::Open(p) => this.open_path(p.clone(), window, cx),
                SidebarEvent::Menu(t, at) => this.show_menu(t.clone(), *at, window, cx),
            },
        )
        .detach();
        // Pick up files changed outside kiln when the window comes back.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.sidebar.update(cx, |s, cx| s.refresh(cx));
                // Activation can arrive mid-draw; defer so the reload's redraw isn't dropped.
                cx.defer_in(window, |this, _, cx| this.check_disk(cx));
            }
        })
        .detach();
        cx.observe_window_bounds(window, |this, window, _| {
            this.placement = placement(window);
        })
        .detach();
        let build = cx.new(BuildPanel::new);
        cx.subscribe_in(
            &build,
            window,
            |this, _, ev: &BuildEvent, window, cx| match ev {
                BuildEvent::Jump(t) => this.jump_to(t.clone(), window, cx),
            },
        )
        .detach();
        let console = cx.new(crate::console::Console::new);
        cx.subscribe_in(&console, window, |this, _, ev, window, cx| match ev {
            crate::console::ConsoleEvent::Run(src) => {
                let ed = this.active_editor().clone();
                ed.update(cx, |ed, cx| crate::plugin_glue::eval(ed, src, cx));
            }
            crate::console::ConsoleEvent::Close => {
                this.show_console = false;
                window.focus(&this.active_editor().focus_handle(cx), cx);
                cx.notify();
            }
        })
        .detach();
        let find = cx.new(FindBar::new);
        cx.subscribe_in(&find, window, |this, _, ev: &FindEvent, window, cx| {
            this.on_find_event(ev, window, cx)
        })
        .detach();
        let mut ws = Self {
            find,
            show_find: false,
            find_scopes: (vec![], None),
            find_count: 0,
            find_task: None,
            sidebar,
            show_sidebar: session
                .as_ref()
                .map_or(crate::settings::get(cx).sidebar, |s| s.sidebar),
            root,
            panes: Panes::new(Tabs::default()),
            divider_drag: None,
            pane_area: Default::default(),
            tab_menu: None,
            palette: None,
            palette_focus,
            title: String::new(),
            files_request: 0,
            goto_files: None,
            goto_history: GotoHistory::default(),
            transient: None,
            preview_gen: 0,
            console,
            show_console: false,
            fif: Generation::default(),
            refs: Generation::default(),
            fif_root: PathBuf::new(),
            fif_roots: Roots::default(),
            distraction_free: false,
            closed: Vec::new(),
            build,
            show_build: false,
            build_choice: None,
            index: None,
            index_roots: Roots::default(),
            project: None,
            shown_roots: Roots::default(),
            index_gen: Generation::default(),
            index_stale: Vec::new(),
            index_started: false,
            jumps: Jumps::default(),
            placement: placement(window),
            menubar: crate::menubar::MenuBar::new(window, cx),
            incremental: None,
        };
        ws.shown_roots = ws.roots(cx);
        // Settings may change the exclude patterns: list the folders again then.
        cx.observe_global::<crate::settings::Config>(|this, cx| {
            if this.roots(cx) != this.shown_roots {
                this.folders_changed(true, cx);
            }
        })
        .detach();
        // A closed window's project settings come off (another open project's apply).
        let id = cx.entity_id();
        cx.on_release(move |_, cx| {
            crate::settings::set_overrides(id, None, cx);
        })
        .detach();
        if let Some(s) = session {
            ws.restore(s, window, cx);
            crate::timings::mark("session tabs restored");
        }
        if ws.tabs().items().is_empty() {
            // A file named on the command line counts as opened.
            if let Some(p) = path.as_deref().filter(|p| p.is_file()) {
                crate::recent::update(cx, |r| r.add_file(p));
            }
            let editor = cx.new(|cx| Editor::new(path, cx));
            ws.add(editor.clone(), window, cx);
            crate::plugin_glue::opened(&editor, cx);
        }
        if let Some(p) = project.filter(|p| p.is_file()) {
            ws.open_project(p, cx);
        }
        crate::timings::mark("workspace built");
        ws
    }

    /// Reopen a session's layout, groups and tabs into a fresh workspace. Tabs that fail to open
    /// are skipped. Groups left with none get an untitled tab, or go in a session from before
    /// layouts were stored (side-by-side columns then).
    fn restore(&mut self, mut s: Session, window: &mut Window, cx: &mut Context<Self>) {
        // Read the files on several threads: the window waits for the slowest, not their sum.
        let mut tabs: Vec<&mut session::Tab> = (s.panes.iter_mut())
            .flat_map(|p| p.tabs.iter_mut())
            .collect();
        let mut buffers = par_map(&mut tabs, tab_buffer).into_iter();
        let mut groups: Vec<Vec<(bool, Entity<Editor>)>> = (s.panes.into_iter())
            .map(|pane| {
                (pane.tabs.into_iter().enumerate())
                    .filter_map(|(i, t)| {
                        let b = buffers.next().flatten()?;
                        Some((i == pane.active, restore_tab(t, b, cx)))
                    })
                    .collect()
            })
            .collect();
        if groups.iter().all(Vec::is_empty) {
            return;
        }
        let mut focused = s.focused;
        let layout = match s
            .layout
            .filter(|l| l.is_valid() && l.cells.len() == groups.len())
        {
            Some(l) => l,
            None => {
                focused = (groups.iter().take(focused + 1))
                    .filter(|g| !g.is_empty())
                    .count()
                    .saturating_sub(1);
                groups.retain(|g| !g.is_empty());
                let extra: Vec<_> = groups.split_off(groups.len().min(crate::panes::MAX_PANES));
                if let Some(g) = groups.last_mut() {
                    g.extend(extra.into_iter().flatten());
                }
                Layout::columns(groups.len())
            }
        };
        self.panes.set_layout(layout, Tabs::default);
        for (p, eds) in groups.into_iter().enumerate() {
            let Some(tabs) = self.panes.get_mut(p) else {
                break;
            };
            // `open` activates each tab it adds, so pick the active one after the loop.
            let mut active_tab = None;
            for (active, ed) in eds {
                let i = tabs.open(ed.clone(), |_| false);
                active_tab = active_tab.or(active.then_some(i));
            }
            if let Some(i) = active_tab {
                tabs.set_active(i);
            }
        }
        let eds: Vec<_> = (self.panes.items().iter())
            .flat_map(|t| t.items().to_vec())
            .collect();
        for ed in eds {
            self.watch(&ed, window, cx);
        }
        self.fill_empty(window, cx);
        self.panes.focus(focused);
        let i = self.tabs().active().unwrap_or(0);
        self.activate(i, window, cx);
    }

    /// What this window has open, for hot exit. Clean untitled tabs are left out.
    pub fn session(&self, cx: &gpui::App) -> Session {
        self.snapshot(cx).into_session()
    }

    /// `session` without copying any text, cheap enough for autosave to take on a timer.
    pub fn snapshot(&self, cx: &gpui::App) -> session::Snapshot {
        let (mut marks, mut texts) = (vec![], vec![]);
        // Goto Anything's preview tab is dropped unless picked, so it isn't restored either.
        let preview = self.transient.as_ref().and_then(|t| t.opened.as_ref());
        let panes = self.panes.items().iter().map(|tabs| {
            let mut out = session::Pane::default();
            for (i, e) in tabs.items().iter().enumerate() {
                let ed = e.read(cx);
                let (path, dirty, b) = (ed.path(), ed.is_dirty(), ed.buffer());
                if path.is_none() && !dirty || preview == Some(e) {
                    continue;
                }
                if tabs.active().is_some_and(|a| i <= a) {
                    out.active = out.tabs.len();
                }
                let view = ed.view_state();
                let (sels, scroll_y) = view.parts();
                marks.push((e.entity_id().as_u64(), b.version(), dirty));
                texts.push(dirty.then(|| b.rope().clone()));
                out.tabs.push(session::Tab {
                    path: path.map(Path::to_path_buf),
                    sels: sels.as_slice().iter().map(|s| (s.anchor, s.head)).collect(),
                    scroll_y,
                    text: None,
                    crlf: b.crlf,
                    mtime: b.disk_mtime,
                    syntax: ed.forced_syntax().map(String::from),
                    folds: ed.fold_headers(),
                    wrap: ed.wrap_choice(),
                    top: ed.top_line(),
                    cr: b.cr,
                    encoding: b.encoding,
                });
            }
            out
        });
        let session = Session {
            root: Some(self.root.clone()),
            sidebar: self.show_sidebar,
            panes: panes.collect(),
            focused: self.panes.focused(),
            layout: Some(self.panes.layout().clone()),
            bounds: Some(self.placement),
            project: self.project_path().map(Path::to_path_buf),
        };
        session::Snapshot {
            key: session::Key { session, marks },
            texts,
        }
    }

    pub(crate) fn active_editor(&self) -> &Entity<Editor> {
        self.tabs().active_item().expect("no pane is empty")
    }

    /// Tabs of the focused pane.
    fn tabs(&self) -> &Tabs<Entity<Editor>> {
        self.panes.focused_item()
    }

    /// (pane, tab) of the first editor matching `pred`, across all panes.
    fn find(&self, pred: impl Fn(&Entity<Editor>) -> bool) -> Option<(usize, usize)> {
        (0..self.panes.len()).find_map(|p| Some((p, self.panes.get(p)?.position(&pred)?)))
    }

    /// Width the panes share, excluding the sidebar and the dividers between panes.
    fn usable_width(&self, window: &Window) -> f32 {
        let sidebar = if self.sidebar_shown() {
            crate::sidebar::WIDTH
        } else {
            0.
        };
        let dividers = DIVIDER * (self.panes.len() - 1) as f32;
        (window.viewport_size().width / px(1.) - sidebar - dividers).max(0.)
    }

    fn add(&mut self, editor: Entity<Editor>, window: &mut Window, cx: &mut Context<Self>) {
        self.watch(&editor, window, cx);
        self.place(editor, window, cx);
    }

    /// Hook a new editor up to the workspace (redraws, duplicate-path check, pane focus).
    fn watch(&mut self, editor: &Entity<Editor>, window: &mut Window, cx: &mut Context<Self>) {
        let bare = self.distraction_free;
        editor.update(cx, |ed, _| ed.bare = bare);
        // Redraw (title, tabs) whenever an editor changes; re-index its file once it is written.
        let file = |ed: &Editor| (ed.path().map(Path::to_path_buf), ed.buffer().disk_mtime);
        let mut seen = file(editor.read(cx));
        cx.observe(editor, move |this, ed, cx| {
            let now = file(ed.read(cx));
            if now != seen {
                seen = now;
                this.index_saved(&ed, cx);
                this.project_saved(&ed, cx);
                this.sidebar.update(cx, |s, cx| s.git_refresh(cx));
            }
            crate::lsp::sync(&ed, &this.root, cx);
            cx.notify()
        })
        .detach();
        // save_on_focus_lost: leaving the tab (another tab, a panel, another app) saves it.
        // Focus events arrive mid-draw, when a save's redraw would be dropped; defer.
        // Kept on the editor, so it goes when the tab does.
        let ed = editor.downgrade();
        let hook = cx.on_blur(&editor.focus_handle(cx), window, move |_, window, cx| {
            let ed = ed.clone();
            cx.defer_in(window, move |_, _, cx| {
                ed.update(cx, |ed, cx| ed.save_on_blur(cx)).ok();
            })
        });
        editor.update(cx, |ed, _| ed.blur_hook = Some(hook));
        // Starting a server spawns a process: not before the window has shown a frame.
        let (this, ed) = (cx.weak_entity(), editor.downgrade());
        window.on_next_frame(move |_, cx| {
            // Next-frame callbacks run before that frame is presented; a task runs after it.
            cx.spawn(async move |cx| {
                this.update(cx, |this, cx| {
                    if let Some(ed) = ed.upgrade() {
                        crate::lsp::sync(&ed, &this.root, cx);
                    }
                })
            })
            .detach();
        });
        let (ws, me) = (cx.entity().downgrade(), editor.entity_id());
        editor.update(cx, |ed, _| {
            ed.path_taken = Some(std::rc::Rc::new(move |path, cx| {
                let want = canonical(path);
                ws.upgrade().is_some_and(|ws| {
                    ws.read(cx)
                        .find(|e| {
                            e.entity_id() != me
                                && e.read(cx).path().is_some_and(|p| canonical(p) == want)
                        })
                        .is_some()
                })
            }));
        });
        // The definitions popup asks the index; the first ask starts indexing.
        let ws = cx.entity().downgrade();
        editor.update(cx, |ed, _| {
            ed.hover.lookup = Some(std::rc::Rc::new(move |word, cx| {
                ws.upgrade()?.update(cx, |ws, cx| {
                    ws.ensure_index(cx);
                    let ix = ws.index.as_ref()?;
                    Some(ix.exact(word).into_iter().cloned().collect())
                })
            }));
        });
        // Clicking into an editor makes its pane the focused one.
        let id = editor.entity_id();
        cx.on_focus(&editor.focus_handle(cx), window, move |_, window, cx| {
            // Deferred like the picker's blur: focus events arrive mid-draw.
            cx.defer_in(window, move |this, _, cx| {
                if let Some((p, i)) = this.find(|e| e.entity_id() == id) {
                    this.panes.focus(p);
                    this.panes.focused_item_mut().set_active(i);
                    cx.notify();
                }
            })
        })
        .detach();
    }

    /// Put an already-subscribed editor into the focused pane and show it.
    fn place(&mut self, editor: Entity<Editor>, window: &mut Window, cx: &mut Context<Self>) {
        // An untitled tab that only held an empty group's place gives way.
        let p = self.panes.focused();
        self.panes.take_placeholder(p, |e| placeholder(e, cx));
        let i = self.panes.focused_item_mut().open(editor, |_| false);
        self.activate(i, window, cx);
        // A newly opened file is worth expanding folders for; a tab switch is not.
        self.reveal_active(true, cx);
    }

    fn activate_in(&mut self, pane: usize, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.panes.focus(pane);
        self.activate(i, window, cx);
    }

    fn activate(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.panes.focused_item_mut().set_active(i);
        let ed = self.active_editor().clone();
        window.focus(&ed.focus_handle(cx), cx);
        self.reveal_active(false, cx);
        cx.notify();
    }

    /// Highlight the active file in the sidebar, or nothing for an untitled tab.
    fn reveal_active(&mut self, expand: bool, cx: &mut Context<Self>) {
        let path = self.active_editor().read(cx).path().map(Path::to_path_buf);
        self.sidebar.update(cx, |s, cx| match path {
            Some(p) => s.reveal(&p, expand, cx),
            None => s.clear_selection(cx),
        });
    }

    /// Show the editor for `path`, opening the file if no editor has it yet.
    pub fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // shortcut: the same file cannot be open twice as independent buffers (last save would
        // win and lose the other's edits); share one buffer between views once splits exist.
        let want = canonical(&path);
        if let Some((p, i)) = self.find(|e| e.read(cx).path().is_some_and(|p| canonical(p) == want))
        {
            if let Some(t) = self.panes.get_mut(p) {
                t.select_only(i);
            }
            return self.activate_in(p, i, window, cx);
        }
        match Buffer::open(&path) {
            Ok(b) => {
                crate::recent::update(cx, |r| r.add_file(&path));
                let editor = cx.new(|cx| Editor::with_buffer(b, cx));
                self.add(editor.clone(), window, cx);
                crate::plugin_glue::opened(&editor, cx);
            }
            Err(e) => {
                let msg = format!("Could not open {}: {e}", path.display());
                self.active_editor()
                    .update(cx, |ed, cx| ed.set_status(msg, cx));
            }
        }
    }

    /// Show Unsaved Changes: a new tab with a unified diff of the file on disk to the buffer.
    fn show_unsaved_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ed = self.active_editor().read(cx);
        let Some(path) = ed.path().map(Path::to_path_buf) else {
            return self.set_status("Not saved to a file yet".into(), cx);
        };
        if ed.image.is_some() {
            return self.set_status("No unsaved changes".into(), cx);
        }
        let (name, new) = (ed.file_name(), ed.buffer().rope().to_string());
        let old = match Buffer::open_as(&path, ed.buffer().forced_encoding) {
            Ok(b) => b.rope().to_string(),
            Err(e) => return self.set_status(format!("Can't read {name}: {e}"), cx),
        };
        let text = crate::diff::unified(&name, &old, &new);
        if text.is_empty() {
            return self.set_status("No unsaved changes".into(), cx);
        }
        let diff = cx.new(|cx| {
            let mut ed = Editor::with_buffer(Buffer::from_str(&text), cx);
            ed.set_syntax("Diff", cx);
            ed
        });
        self.add(diff, window, cx);
    }

    /// Show `msg` in the active editor's status bar.
    pub fn set_status(&mut self, msg: String, cx: &mut Context<Self>) {
        self.active_editor()
            .update(cx, |ed, cx| ed.set_status(msg, cx));
    }

    /// Open a config file in a tab, writing its commented default first if it is missing.
    fn open_config(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let dir = cx
            .try_global::<crate::settings::Config>()
            .and_then(|c| c.dir.clone());
        match dir.map(|d| crate::settings::ensure_file(&d, name)) {
            Some(Ok(path)) => self.open_path(path, window, cx),
            Some(Err(e)) => self.set_status(format!("Could not create {name}: {e}"), cx),
            None => self.set_status("No config folder (APPDATA / HOME not set)".into(), cx),
        }
    }

    /// Close tab `i` of `pane`, asking first if it has unsaved changes.
    fn close_tab(&mut self, pane: usize, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ed) = self.panes.get(pane).and_then(|t| t.items().get(i)).cloned() else {
            return;
        };
        let (dirty, name) = (ed.read(cx).is_dirty(), ed.read(cx).file_name());
        let confirm = dirty.then(|| {
            let msg = format!("Discard unsaved changes in {name}?");
            ask(&msg, None, &["Discard", "Cancel"], window, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Some(confirm) = confirm
                && confirm.await != Ok(0)
            {
                return;
            }
            this.update_in(cx, |this, window, cx| this.remove(&ed, window, cx))
                .ok();
        })
        .detach();
    }

    /// Close every tab of the focused pane.
    fn close_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A snapshot: closing the last tab adds a fresh untitled one, which must stay.
        let eds = self.tabs().items().to_vec();
        self.close_editors(eds, window, cx);
    }

    /// Close the focused pane's tabs other than the active one, or only those right of it.
    fn close_others(&mut self, right_only: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self.tabs().active() else {
            return;
        };
        let items = self.tabs().items();
        let eds = others(items.len(), active, right_only)
            .map(|i| items[i].clone())
            .collect();
        self.close_editors(eds, window, cx);
    }

    /// Close the focused pane's tabs that `sweep` takes, asking about unsaved ones.
    fn close_sweep(&mut self, sweep: Sweep, window: &mut Window, cx: &mut Context<Self>) {
        let eds = (self.tabs().items().iter())
            .filter(|e| {
                let e = e.read(cx);
                sweeps(sweep, e.is_dirty(), e.path())
            })
            .cloned()
            .collect();
        self.close_editors(eds, window, cx);
    }

    /// Close `eds`, asking about each unsaved one in turn; Cancel keeps that tab and the ones
    /// after it.
    fn close_editors(
        &mut self,
        eds: Vec<Entity<Editor>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            for ed in eds {
                let confirm = this.update_in(cx, |_, window, cx| {
                    let (dirty, name) = (ed.read(cx).is_dirty(), ed.read(cx).file_name());
                    dirty.then(|| {
                        let msg = format!("Discard unsaved changes in {name}?");
                        ask(&msg, None, &["Discard", "Cancel"], window, cx)
                    })
                });
                let Ok(confirm) = confirm else { return };
                if let Some(confirm) = confirm
                    && confirm.await != Ok(0)
                {
                    return;
                }
                if this
                    .update_in(cx, |this, window, cx| this.remove(&ed, window, cx))
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
    }

    /// Drop `ed`'s tab now (no prompt), remembering its file for ctrl-shift-t. An emptied pane
    /// closes, or gets an untitled tab if it is the only pane.
    fn remove(&mut self, ed: &Entity<Editor>, window: &mut Window, cx: &mut Context<Self>) {
        // Look it up again: tabs and panes may have moved while a prompt was open.
        let Some((p, i)) = self.find(|e| e == ed) else {
            return;
        };
        if let Some(path) = ed.read(cx).path() {
            if self.closed.len() == CLOSED_LIMIT {
                self.closed.remove(0);
            }
            self.closed
                .push((path.to_path_buf(), ed.read(cx).view_state()));
        }
        self.panes.focus(p);
        self.panes.focused_item_mut().close(i);
        let left = (0..self.panes.len())
            .filter_map(|p| self.panes.get(p))
            .map(|t| t.items().len())
            .sum();
        self.fill_empty(window, cx);
        let i = self.tabs().active().unwrap_or(0);
        self.activate(i, window, cx);
        let on = crate::settings::get(cx).close_windows_when_empty;
        let folder_open = self.show_sidebar || self.project.is_some();
        if closes_when_empty(on, left, folder_open) {
            self.close_window(&CloseWindow, window, cx);
        }
    }

    /// Give every empty group an untitled tab (groups are never empty); focus stays.
    fn fill_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for p in 0..self.panes.len() {
            if self.panes.get(p).is_some_and(|t| t.items().is_empty()) {
                let fresh = cx.new(|cx| Editor::new(None, cx));
                self.watch(&fresh, window, cx);
                self.panes.get_mut(p).map(|t| t.open(fresh, |_| false));
            }
        }
    }

    /// Reopen the most recently closed file into the focused pane, with its caret and scroll.
    fn reopen_closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, view)) = self.closed.pop() else {
            return;
        };
        let want = canonical(&path);
        let open = |e: &Entity<Editor>, cx: &gpui::App| {
            e.read(cx).path().is_some_and(|p| canonical(p) == want)
        };
        // Already open again: just show it, its caret is newer than the saved one.
        let was_open = self.find(|e| open(e, cx)).is_some();
        self.open_path(path, window, cx);
        // open_path only reports a failure (e.g. the file was deleted) in the status bar.
        let ed = self.active_editor().clone();
        if !was_open && open(&ed, cx) {
            ed.update(cx, |ed, cx| ed.restore_view(&view, cx));
        }
    }

    /// Reload files changed outside kiln since they were opened or saved; warn instead for
    /// ones with unsaved edits. Deleted files are left as they are.
    fn check_disk(&mut self, cx: &mut Context<Self>) {
        let eds: Vec<Entity<Editor>> = (0..self.panes.len())
            .filter_map(|p| self.panes.get(p))
            .flat_map(|t| t.items().iter().cloned())
            .collect();
        for ed in eds {
            ed.update(cx, |ed, cx| {
                let Some(path) = ed.path() else { return };
                let disk = std::fs::metadata(path).and_then(|m| m.modified()).ok();
                match disk_change(ed.buffer().disk_mtime, disk, ed.is_dirty()) {
                    DiskChange::Unchanged => {}
                    DiskChange::Warn => {
                        let msg = format!("{} changed on disk", ed.file_name());
                        ed.set_status(msg, cx);
                    }
                    DiskChange::Reload => {
                        if let Err(e) = ed.reload(cx) {
                            let msg = format!("Could not reload {}: {e}", ed.file_name());
                            ed.set_status(msg, cx);
                        }
                    }
                }
            });
        }
    }

    /// Split the focused pane: the current file moves to a new pane on the right (it can't be
    /// shown twice), or the new pane gets an untitled file if it was the only tab.
    fn split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let width = self.usable_width(window);
        let moving = (self.tabs().items().len() > 1).then(|| self.active_editor().clone());
        let old = self.panes.focused();
        if self.panes.split(Tabs::default(), width).is_none() {
            let msg = "No room for another pane";
            return self
                .active_editor()
                .update(cx, |ed, cx| ed.set_status(msg.into(), cx));
        }
        match moving {
            Some(ed) => {
                if let Some(tabs) = self.panes.get_mut(old)
                    && let Some(i) = tabs.position(|e| *e == ed)
                {
                    tabs.close(i);
                }
                self.place(ed, window, cx);
            }
            None => {
                let fresh = cx.new(|cx| Editor::new(None, cx));
                self.add(fresh, window, cx);
            }
        }
    }

    /// Switch to `layout`, as Sublime does: tabs of the groups it drops move, in order, to the
    /// end of its last group (an empty group's untitled tab is dropped instead), and new groups
    /// get an untitled tab. The active tab stays active.
    fn set_layout(&mut self, layout: Layout, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active_editor().clone();
        self.panes.relayout(layout, |e| placeholder(e, cx));
        let last = self.panes.len() - 1;
        self.fill_empty(window, cx);
        match self.find(|e| *e == active) {
            Some((p, i)) => self.activate_in(p, i, window, cx),
            None => self.focus_pane(last, window, cx), // it was a dropped untitled tab
        }
    }

    /// Move tab `i` of group `from` to index `at` of group `to` (its end when None) and show it.
    /// An untitled tab that only held an empty group's place goes.
    fn move_tab(
        &mut self,
        (from, i): (usize, usize),
        to: usize,
        at: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stale = match self.panes.get(to).map(|t| t.items()) {
            Some([ed]) if from != to && placeholder(ed, cx) => Some(ed.clone()),
            _ => None,
        };
        if !self.panes.move_tab(from, i, to, at) {
            return;
        }
        if let Some(stale) = stale
            && let Some(j) = self.tabs().position(|e| *e == stale)
        {
            self.panes.focused_item_mut().close(j);
        }
        self.fill_empty(window, cx);
        let i = self.tabs().active().unwrap_or(0);
        self.activate(i, window, cx);
    }

    /// Ctrl+Shift+N: move the active tab to group `n`, adding groups first if there are fewer.
    fn move_to_group(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(l) = self.panes.layout().grown(n) {
            self.set_layout(l, window, cx);
        }
        let p = self.panes.focused();
        if let Some(i) = self
            .tabs()
            .active()
            .filter(|_| p != n && n < self.panes.len())
        {
            self.move_tab((p, i), n, None, window, cx);
        }
    }

    /// Ctrl+Shift+PageUp/PageDown: move the active tab one place left or right in its group.
    fn shift_tab(&mut self, right: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (p, Some(i)) = (self.panes.focused(), self.tabs().active()) else {
            return;
        };
        if let Some(to) = if right { Some(i + 1) } else { i.checked_sub(1) } {
            self.move_tab((p, i), p, Some(to), window, cx);
        }
    }

    fn focus_pane(&mut self, p: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.panes.get(p).and_then(|t| t.active()) {
            self.activate_in(p, i, window, cx);
        }
    }

    // ---- find / replace ----

    /// Show the find panel, prefilled from a non-empty single-line primary selection. A
    /// multi-line selection turns find-in-selection on (scoped to the selections), as Sublime
    /// does; any other opening turns it off, so stale ranges never linger.
    fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.set_incremental(None, cx);
        let b = self.active_editor().read(cx).buffer();
        let multiline = b
            .selections()
            .iter()
            .any(|s| b.line_of(s.range().start) != b.line_of(s.range().end));
        let text = b.selected_text();
        let prefill = (!multiline && !text.is_empty() && !text.contains('\n')).then_some(text);
        if multiline {
            self.take_find_scopes(cx);
        }
        // Reopening (say find -> replace) keeps the toggle: the selection is a match by now.
        let reset_scope = multiline || !self.show_find;
        self.show_find = true;
        self.find.update(cx, |f, cx| {
            f.show_replace(replace, cx);
            if reset_scope {
                f.set_in_selection(multiline, cx);
            }
            match prefill {
                Some(t) => f.set_query_text(&t, cx),
                None => f.set_status(SharedString::default(), cx),
            }
            f.focus(window, cx);
        });
        cx.notify();
    }

    /// Ctrl+I: the find bar searches from where it opened while typing; Enter keeps the match,
    /// Esc goes back to the selection from before.
    fn incremental_find(&mut self, _: &IncrementalFind, w: &mut Window, cx: &mut Context<Self>) {
        let ed = self.active_editor().clone();
        let (view, from) = (ed.read(cx).view_state(), ed.read(cx).buffer().sel.range());
        self.open_find(false, w, cx);
        self.set_incremental(Some((ed, view, from)), cx);
    }

    fn set_incremental(
        &mut self,
        mode: Option<(Entity<Editor>, ViewState, Range<usize>)>,
        cx: &mut Context<Self>,
    ) {
        let on = mode.is_some();
        self.incremental = mode;
        self.find.update(cx, |f, cx| {
            f.incremental = on;
            cx.notify()
        });
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_incremental(None, cx);
        self.show_find = false;
        // A search still running in the background must not select its match now.
        self.find_task = None;
        self.find_count += 1;
        window.focus(&self.active_editor().focus_handle(cx), cx);
        cx.notify();
    }

    fn on_find_event(&mut self, ev: &FindEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            FindEvent::QueryChanged(q) if q.text.is_empty() => {
                // A search for the old query still running must not select its match now.
                self.find_task = None;
                self.find_count += 1;
                if let Some((ed, view, _)) = &self.incremental {
                    ed.update(cx, |ed, cx| ed.restore_view(view, cx));
                }
                self.set_find_status("", cx)
            }
            FindEvent::QueryChanged(q) => self.goto_match(q, Step::Here, true, cx),
            // Incremental find: Enter keeps the match (found now if a big buffer's search is
            // still running), Esc puts the selection back.
            FindEvent::Next if self.incremental.is_some() => {
                let q = self.find.read(cx).query();
                if self.find_task.take().is_some() {
                    self.goto_match(&q, Step::Here, false, cx);
                }
                self.close_find(window, cx)
            }
            FindEvent::Close if self.incremental.is_some() => {
                if let Some((ed, view, _)) = self.incremental.take() {
                    ed.update(cx, |ed, cx| ed.restore_view(&view, cx));
                }
                self.close_find(window, cx)
            }
            FindEvent::Next => {
                let q = self.find.read(cx).query();
                self.goto_match(&q, Step::Next, false, cx)
            }
            FindEvent::Prev => {
                let q = self.find.read(cx).query();
                self.goto_match(&q, Step::Prev, false, cx)
            }
            FindEvent::FindAll => self.select_all_matches(window, cx),
            FindEvent::InSelection(on) => {
                if *on {
                    self.take_find_scopes(cx)
                }
            }
            FindEvent::Replace(with) => self.replace_next(with, cx),
            FindEvent::ReplaceAll(with) => self.replace_all(with, cx),
            FindEvent::Close => self.close_find(window, cx),
        }
    }

    /// The active editor's non-empty selections become the find-in-selection ranges.
    fn take_find_scopes(&mut self, cx: &Context<Self>) {
        let ed = self.active_editor();
        let scopes = ed
            .read(cx)
            .buffer()
            .selections()
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| s.range())
            .collect();
        self.find_scopes = (scopes, Some(ed.entity_id()));
    }

    /// The find-in-selection ranges for the active buffer, or `None` when the toggle is off.
    /// Ranges taken in another editor give an empty scope (nothing matches).
    fn find_scopes(&self, cx: &Context<Self>) -> Option<Vec<Range<usize>>> {
        if !self.find.read(cx).in_selection() {
            return None;
        }
        let ed = self.active_editor();
        if self.find_scopes.1 != Some(ed.entity_id()) {
            return Some(vec![]);
        }
        let len = ed.read(cx).buffer().len_chars();
        let clamp = |r: &Range<usize>| r.start.min(len)..r.end.min(len);
        Some(self.find_scopes.0.iter().map(clamp).collect())
    }

    fn set_find_status(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.find_count += 1;
        let text = text.into();
        self.find.update(cx, |f, cx| f.set_status(text, cx));
    }

    /// The compiled query, or `None` after showing why not (nothing for an empty query).
    fn compile(&mut self, q: &Query, cx: &mut Context<Self>) -> Option<Regex> {
        match search::compile(q) {
            Ok(re) => Some(re),
            Err(e) => {
                self.set_find_status(if q.text.is_empty() { "" } else { &e }, cx);
                None
            }
        }
    }

    /// Matches in the active buffer (inside the find-in-selection ranges when that is on);
    /// recomputed each time since the buffer may have changed.
    fn matches(&self, re: &Regex, cx: &Context<Self>) -> Vec<Range<usize>> {
        let buffer = self.active_editor().read(cx).buffer();
        let mut all = search::find_all(buffer.rope(), re, MATCH_LIMIT);
        if let Some(scopes) = self.find_scopes(cx) {
            all.retain(|m| search::in_scope(m, &scopes));
        }
        all
    }

    /// Select the match `step` picks relative to the primary selection (see `search::locate`).
    /// Searches out from the caret count "N of M" on a background thread afterwards. In a big
    /// buffer the search while typing runs there too, as do Next/Prev needing a full pass, and
    /// the match shows once found unless a newer search, an edit or another tab came first
    /// (`background` allows that for typing). Incremental find searches from where it started
    /// instead of the selection.
    fn goto_match(&mut self, q: &Query, step: Step, background: bool, cx: &mut Context<Self>) {
        if step != Step::Here {
            self.find_task = None; // so incremental find's Enter keeps this step's match
        }
        let Some(re) = self.compile(q, cx) else {
            return;
        };
        let ed = self.active_editor().clone();
        let scopes = self.find_scopes(cx);
        let b = ed.read(cx).buffer();
        let (asked_at, version) = (b.sel.range(), b.version());
        let sel = match &self.incremental {
            Some((e, _, from)) if *e == ed && step == Step::Here => {
                let len = b.len_chars(); // the buffer may have been edited since
                from.start.min(len)..from.end.min(len)
            }
            _ => asked_at.clone(),
        };
        let big = b.rope().len_bytes() >= BACKGROUND_FIND_BYTES;
        let full_pass = scopes.is_some() || !search::line_local(&re);
        let typing = background && step == Step::Here;
        if big && (typing || (step != Step::Here && full_pass)) {
            self.find_count += 1;
            let request = self.find_count;
            let (rope, literal) = (b.rope().clone(), !q.regex);
            let found = cx.background_spawn(async move {
                let s = scopes.as_deref();
                let found = search::locate(&rope, &re, &sel, step, literal, s, MATCH_LIMIT);
                (found, re)
            });
            let task = cx.spawn(async move |this, cx| {
                let (found, re) = found.await;
                this.update(cx, |this, cx| {
                    // Not after Esc, a click or an edit, nor in another tab. F3 works with
                    // the bar closed.
                    let b = ed.read(cx).buffer();
                    let current = this.find_count == request
                        && (this.show_find || !typing)
                        && *this.active_editor() == ed
                        && b.version() == version
                        && b.sel.range() == asked_at;
                    if current {
                        this.show_match(&ed, found, step, re, cx);
                        // Done (this is the latest search): incremental find's Enter keeps the
                        // match without searching again.
                        if let Some(t) = this.find_task.take() {
                            t.detach();
                        }
                    }
                })
                .ok();
            });
            // Next/Prev stay out of `find_task`, which incremental find's Enter takes as its own.
            if typing {
                self.find_task = Some(task);
            } else {
                task.detach();
            }
            return;
        }
        let found = search::locate(
            b.rope(),
            &re,
            &sel,
            step,
            !q.regex,
            scopes.as_deref(),
            MATCH_LIMIT,
        );
        self.show_match(&ed, found, step, re, cx);
    }

    /// Select `found` (from `search::locate`) in `ed` and show its count, or "No results".
    fn show_match(
        &mut self,
        ed: &Entity<Editor>,
        found: Option<search::Found>,
        step: Step,
        re: Regex,
        cx: &mut Context<Self>,
    ) {
        let Some((r, wrapped, count)) = found else {
            return self.set_find_status("No results", cx);
        };
        ed.update(cx, |ed, cx| {
            ed.act(cx, |b| {
                b.set_selection(Selection {
                    anchor: r.start,
                    head: r.end,
                })
            })
        });
        if wrapped && step != Step::Here {
            self.find.update(cx, |f, cx| f.flash_wrapped(cx));
        }
        match count {
            Some((i, n)) => self.set_find_status(format!("{} of {n}", i + 1), cx),
            None => self.count_matches_later(re, r.start, cx),
        }
    }

    /// Show "N of M" for the match at `start` once a full count finishes off the UI thread.
    fn count_matches_later(&mut self, re: Regex, start: usize, cx: &mut Context<Self>) {
        self.find_count += 1;
        let request = self.find_count;
        let rope = self.active_editor().read(cx).buffer().rope().clone();
        let count = cx.background_spawn(async move {
            let all = search::find_all(&rope, &re, MATCH_LIMIT);
            // A self-overlapping literal can land between full-scan matches; stay within M.
            let n = all.len();
            (
                all.partition_point(|m| m.start < start)
                    .min(n.saturating_sub(1)),
                n,
            )
        });
        cx.spawn(async move |this, cx| {
            let (i, n) = count.await;
            this.update(cx, |this, cx| {
                if this.find_count == request {
                    let text = format!("{} of {n}", i + 1);
                    this.find.update(cx, |f, cx| f.set_status(text.into(), cx));
                }
            })
            .ok();
        })
        .detach();
    }

    fn select_all_matches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let q = self.find.read(cx).query();
        let Some(re) = self.compile(&q, cx) else {
            return;
        };
        let matches = self.matches(&re, cx);
        if matches.is_empty() {
            return self.set_find_status("No results", cx);
        }
        self.active_editor()
            .update(cx, |ed, cx| ed.act(cx, |b| b.select_ranges(&matches)));
        self.close_find(window, cx);
    }

    /// The bar's replacement edits, in each match's case when preserve-case is on.
    fn cased(
        &self,
        edits: Vec<(Range<usize>, String)>,
        cx: &Context<Self>,
    ) -> Vec<(Range<usize>, String)> {
        if !self.find.read(cx).preserve_case() {
            return edits;
        }
        let b = self.active_editor().read(cx).buffer();
        edits
            .into_iter()
            .map(|(r, t)| {
                let t = search::preserve_case(&b.slice(r.clone()), &t);
                (r, t)
            })
            .collect()
    }

    /// Apply the bar's replacements, carrying the find-in-selection ranges along.
    fn apply_replacements(&mut self, edits: Vec<(Range<usize>, String)>, cx: &mut Context<Self>) {
        let ed = self.active_editor().clone();
        if self.find_scopes.1 == Some(ed.entity_id()) {
            self.find_scopes.0 = search::map_ranges(&self.find_scopes.0, &edits);
        }
        ed.update(cx, |ed, cx| {
            ed.act(cx, |b| match <[_; 1]>::try_from(edits) {
                Ok([(range, text)]) => b.replace(range, &text),
                Err(edits) => b.replace_many(edits),
            })
        });
    }

    /// Replace the selected match (if the selection is one), then go to the next match.
    fn replace_next(&mut self, with: &str, cx: &mut Context<Self>) {
        let q = self.find.read(cx).query();
        let Some(re) = self.compile(&q, cx) else {
            return;
        };
        let scopes = self.find_scopes(cx);
        let b = self.active_editor().read(cx).buffer();
        let sel = b.sel.range();
        let in_scope = scopes.is_none_or(|s| search::in_scope(&sel, &s));
        let edit = if !in_scope {
            None
        } else if !q.regex {
            // Literal: the text goes in verbatim, so no full scan to number the match.
            search::is_match(b.rope(), &re, &sel).then(|| (sel.clone(), with.to_string()))
        } else {
            // Numbered over every match, as `replace_one` counts them.
            search::find_all(b.rope(), &re, MATCH_LIMIT)
                .iter()
                .position(|m| *m == sel)
                .and_then(|i| search::replace_one(b.rope(), &re, with, q.regex, i))
        };
        if let Some(edit) = edit {
            let edits = self.cased(vec![edit], cx);
            self.apply_replacements(edits, cx);
        }
        self.goto_match(&q, Step::Next, false, cx);
    }

    fn replace_all(&mut self, with: &str, cx: &mut Context<Self>) {
        let q = self.find.read(cx).query();
        let Some(re) = self.compile(&q, cx) else {
            return;
        };
        let scopes = self.find_scopes(cx);
        let rope = self.active_editor().read(cx).buffer().rope();
        let mut edits = search::replace_all(rope, &re, with, q.regex);
        if let Some(scopes) = scopes {
            edits.retain(|(m, _)| search::in_scope(m, &scopes));
        }
        let n = edits.len();
        if n == 0 {
            return self.set_find_status("No results", cx);
        }
        let edits = self.cased(edits, cx);
        self.apply_replacements(edits, cx);
        self.set_find_status(format!("Replaced {n}"), cx);
    }

    /// The groups (tab bar over the active editor) where the layout puts them, with a draggable
    /// splitter on each inner boundary.
    fn render_panes(&self, window: &Window, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let l = self.panes.layout();
        let half = px(DIVIDER / 2.);
        let (last_col, last_row) = (l.cols.len() - 1, l.rows.len() - 1);
        let mut out = vec![];
        // Unit size: the rects are fractions of the area, the dividers are padding.
        for (p, [x, y, w, h]) in l.rects(1., 1., 0.).into_iter().enumerate() {
            let [c0, r0, c1, r1] = l.cells[p];
            // Several selected tabs show side by side as temporary columns of this group.
            let tabs = self.panes.get(p);
            let shown = tabs.map(|t| t.shown()).unwrap_or_default();
            let editors: Vec<_> = (shown.iter())
                .filter_map(|&i| tabs?.items().get(i).cloned())
                .collect();
            let multi = editors.len() > 1;
            out.push(
                div()
                    .absolute()
                    .left(gpui::relative(x))
                    .top(gpui::relative(y))
                    .w(gpui::relative(w))
                    .h(gpui::relative(h))
                    .bg(ui(|u| u.chrome))
                    .when(c0 > 0, |d| d.pl(half))
                    .when(c1 < last_col, |d| d.pr(half))
                    .when(r0 > 0, |d| d.pt(half))
                    .when(r1 < last_row, |d| d.pb(half))
                    .flex()
                    .flex_col()
                    .when(!self.distraction_free, |d| d.child(self.render_tabs(p, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .justify_center()
                            .bg(themed(|s| s.background, BG))
                            .children(editors.into_iter().enumerate().map(|(k, ed)| {
                                div()
                                    .h_full()
                                    .flex_1()
                                    .min_w_0()
                                    .when(k > 0, |d| d.border_l_1().border_color(ui(|u| u.border)))
                                    .when(!multi, |d| {
                                        d.when_some(self.text_column(window, cx), |d, w| {
                                            d.max_w(px(w))
                                        })
                                    })
                                    .child(ed)
                            })),
                    )
                    .into_any_element(),
            );
        }
        for (vertical, fracs) in [(true, &l.cols), (false, &l.rows)] {
            for (i, &f) in fracs.iter().enumerate().take(fracs.len() - 1).skip(1) {
                let bar = div().absolute().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.divider_drag = Some((vertical, i));
                        cx.stop_propagation();
                    }),
                );
                let bar = if vertical {
                    let bar = bar.left(gpui::relative(f)).ml(-half).top_0().h_full();
                    bar.w(px(DIVIDER))
                        .cursor(gpui::CursorStyle::ResizeLeftRight)
                } else {
                    let bar = bar.top(gpui::relative(f)).mt(-half).left_0().w_full();
                    bar.h(px(DIVIDER)).cursor(gpui::CursorStyle::ResizeUpDown)
                };
                out.push(bar.into_any_element());
            }
        }
        out
    }

    fn render_tabs(&self, pane: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.panes.get(pane).expect("pane index from layout");
        let tint = crate::settings::get(cx).highlight_modified_tabs;
        let infos: Vec<TabInfo> = (tabs.items().iter().enumerate())
            .map(|(i, e)| {
                let e = e.read(cx);
                TabInfo {
                    title: e.file_name().into(),
                    dirty: e.is_dirty(),
                    tint: tint && e.is_dirty(),
                    tooltip: e.path().map(|p| p.display().to_string().into()),
                    selected: tabs.is_selected(i),
                }
            })
            .collect();
        let (sel, close) = (cx.entity().downgrade(), cx.entity().downgrade());
        let (drop, menu) = (cx.entity().downgrade(), cx.entity().downgrade());
        tab_bar(
            pane,
            infos,
            tabs.active(),
            move |i, m, window, cx| {
                sel.update(cx, |this, cx| this.click_tab(pane, i, m, window, cx))
                    .ok();
            },
            move |i, window, cx| {
                close
                    .update(cx, |this, cx| this.close_tab(pane, i, window, cx))
                    .ok();
            },
            move |from, at, window, cx| {
                drop.update(cx, |this, cx| this.move_tab(from, pane, at, window, cx))
                    .ok();
            },
            move |i, at, window, cx| {
                menu.update(cx, |this, cx| {
                    this.activate_in(pane, i, window, cx);
                    this.tab_menu = Some(at);
                    cx.notify();
                })
                .ok();
            },
        )
    }

    /// A left press on tab `i` of `pane`: Ctrl adds or removes it from the selected tabs, Shift
    /// selects the range from the focused tab, a plain press shows it alone.
    fn click_tab(
        &mut self,
        pane: usize,
        i: usize,
        m: gpui::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.panes.focus(pane);
        let tabs = self.panes.focused_item_mut();
        match (m.control, m.shift) {
            (true, _) => tabs.toggle(i),
            (_, true) => tabs.select_range(i),
            _ => tabs.select_only(i),
        }
        let a = self.tabs().active().unwrap_or(0);
        self.activate(a, window, cx);
    }

    /// Close the focused group's selected tabs, asking about each unsaved one.
    fn close_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = self.tabs();
        let eds = (tabs.shown().into_iter())
            .filter_map(|i| tabs.items().get(i).cloned())
            .collect();
        self.close_editors(eds, window, cx);
    }

    /// The tab context menu; its entries run their actions on the active tab.
    fn render_tab_menu(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let entries: [(&str, Box<dyn Action>); 7] = [
            ("Close", Box::new(CloseTab)),
            ("Close Others", Box::new(CloseOtherTabs)),
            ("Close Tabs to the Right", Box::new(CloseTabsToTheRight)),
            ("Close Unmodified Tabs", Box::new(CloseUnmodifiedTabs)),
            ("Close Deleted Files", Box::new(CloseDeletedFiles)),
            ("Copy File Path", Box::new(CopyFilePath)),
            ("Reveal in Side Bar", Box::new(RevealInSideBar)),
        ];
        let rows = entries.map(|(label, action)| {
            div()
                .px_2()
                .hover(|s| s.bg(ui(|u| u.selection)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.tab_menu = None;
                        // The menu's Close takes every selected tab; Ctrl+W only the focused one.
                        if label == "Close" {
                            this.close_selected(window, cx);
                        } else {
                            window.dispatch_action(action.boxed_clone(), cx);
                        }
                        cx.notify();
                    }),
                )
                .child(label)
        });
        let menu = div()
            .occlude()
            .min_w(px(200.))
            .py_1()
            .bg(ui(|u| u.chrome))
            .border_1()
            .border_color(ui(|u| u.border))
            .rounded_md()
            .shadow_lg()
            .text_color(ui(|u| u.fg))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.tab_menu = None;
                cx.notify();
            }))
            .children(rows);
        let at = self.tab_menu?;
        Some((gpui::anchored().position(at).snap_to_window().child(menu)).into_any_element())
    }

    fn open(&mut self, _: &Open, window: &mut Window, cx: &mut Context<Self>) {
        let paths = dialog(cx, |cx| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: None,
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| this.open_path(path, window, cx))
                .ok();
        })
        .detach();
    }

    fn open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        let paths = dialog(cx, |cx| {
            cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: None,
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| this.set_root(dir, window, cx))
                .ok();
        })
        .detach();
    }

    /// Make `dir` the workspace folder: the sidebar, Goto Anything and Find in Files move there;
    /// open tabs stay.
    fn set_root(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_palette(window, cx);
        // Open Folder leaves the project.
        if self.project.take().is_some() {
            self.apply_project_settings(cx);
        }
        self.root = dir.clone();
        crate::recent::update(cx, |r| r.add_folder(&dir));
        self.folders_changed(false, cx);
        let msg = format!("Folder: {}", self.root.display());
        self.set_status(msg, cx);
    }

    /// The window's folders: the project's, or `root` alone; with the settings' excludes.
    fn roots(&self, cx: &gpui::App) -> Roots {
        let global = Excludes::from_settings(crate::settings::get(cx));
        match &self.project {
            Some(p) if !p.folders.is_empty() => p.roots(&global),
            _ => Roots::single(self.root.clone(), global),
        }
    }

    /// The folders (or their excludes) changed: the sidebar shows them, and listings, searches
    /// and the index of the old ones are dropped. `keep`: keep the sidebar's open folders.
    fn folders_changed(&mut self, keep: bool, cx: &mut Context<Self>) {
        // A listing or search still running for the old folders must not fill a picker.
        self.files_request += 1;
        self.fif.next();
        // Drop the old index (and any walk of it); the next use builds a new one.
        self.index_gen.next();
        self.index = None;
        self.index_started = false;
        let roots = self.roots(cx);
        self.shown_roots = roots.clone();
        let name = self
            .project
            .as_ref()
            .map(Project::name)
            .filter(|n| !n.is_empty());
        self.sidebar
            .update(cx, |s, cx| s.set_roots(roots, name, keep, cx));
        self.reveal_active(false, cx);
        cx.notify();
    }

    fn copy_file_path(&mut self, _: &CopyFilePath, _: &mut Window, cx: &mut Context<Self>) {
        let path = self.active_editor().read(cx).path().map(Path::to_path_buf);
        let msg = match path {
            Some(p) => {
                // A file named on the command line may be relative to where kiln started.
                let text = std::path::absolute(&p).unwrap_or(p).display().to_string();
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
                format!("Copied {text}")
            }
            None => "This file has no path yet".into(),
        };
        self.set_status(msg, cx);
    }

    fn reveal_in_sidebar(&mut self, _: &RevealInSideBar, _: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.active_editor().read(cx).path().map(canonical) else {
            return self.set_status("This file has no path yet".into(), cx);
        };
        if self.roots(cx).label_of(&path).is_none() {
            let msg = format!("Not in {}", self.root.display());
            return self.set_status(msg, cx);
        }
        self.show_sidebar = true;
        self.reveal_active(true, cx);
        cx.notify();
    }

    fn set_syntax(&mut self, a: &SetSyntax, _: &mut Window, cx: &mut Context<Self>) {
        let ok = self
            .active_editor()
            .update(cx, |ed, cx| ed.set_syntax(&a.0, cx));
        let msg = if ok {
            format!("Syntax: {}", a.0)
        } else {
            format!(
                "Can't set the syntax to {}: unknown, or the file is too big to highlight",
                a.0
            )
        };
        self.set_status(msg, cx);
    }

    fn file_format(&mut self, a: &FileFormat, window: &mut Window, cx: &mut Context<Self>) {
        let ed = self.active_editor().clone();
        let s = crate::settings::get(cx).clone();
        let act = |cx: &mut Context<Self>, f: &dyn Fn(&mut Buffer)| {
            ed.update(cx, |ed, cx| ed.act(cx, f));
        };
        match a.0 {
            Format::ConvertIndentation { to_spaces } => act(cx, &|b| {
                let width = b.indent_style(&s).1;
                b.convert_indentation(to_spaces, width)
            }),
            Format::IndentUsingSpaces => act(cx, &|b| b.use_spaces = Some(!b.indent_style(&s).0)),
            Format::TabWidth(w) => act(cx, &|b| b.tab_width = Some(w)),
            Format::LineEnding(e) => act(cx, &|b| b.set_line_ending(e)),
            Format::SaveWith(enc) => {
                let text = ed.read(cx).buffer().rope().to_string();
                if let Err(e) = crate::encoding::encode(&text, enc) {
                    return self.set_status(format!("Not saved: {e}"), cx);
                }
                act(cx, &|b| (b.encoding, b.forced_encoding) = (enc, None));
                // The palette is still dispatching: save once it has finished.
                cx.defer_in(window, move |_, window, cx| {
                    ed.focus_handle(cx)
                        .dispatch_action(&crate::editor::Save, window, cx);
                });
            }
            Format::ReopenWith(enc) => self.reopen_with(ed, enc, window, cx),
        }
    }

    /// Reopen with Encoding: read the file again as `enc`, asking first if that drops edits.
    fn reopen_with(
        &mut self,
        ed: Entity<Editor>,
        enc: Encoding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (dirty, name) = (ed.read(cx).is_dirty(), ed.read(cx).file_name());
        if ed.read(cx).path().is_none() {
            return self.set_status("Reopen with Encoding needs a saved file".into(), cx);
        }
        let confirm = dirty.then(|| {
            let msg = format!(
                "Discard unsaved changes in {name} and reopen it as {}?",
                enc.name()
            );
            ask(&msg, None, &["Reopen", "Cancel"], window, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Some(confirm) = confirm
                && confirm.await != Ok(0)
            {
                return;
            }
            this.update(cx, |this, cx| {
                let result = ed.update(cx, |ed, cx| {
                    let old = ed.buffer().forced_encoding;
                    ed.act(cx, |b| b.forced_encoding = Some(enc));
                    let result = ed.reload(cx);
                    if result.is_err() {
                        ed.act(cx, |b| b.forced_encoding = old);
                    }
                    result
                });
                if let Err(e) = result {
                    this.set_status(format!("Can't reopen {name} as {}: {e}", enc.name()), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Ask to discard unsaved changes if any editor has them. 0 from the receiver means "discard".
    pub fn ask_close(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        ask_discard(self.dirty_count(cx), window, cx)
    }

    /// How many editors have unsaved changes.
    pub fn dirty_count(&self, cx: &gpui::App) -> usize {
        self.panes
            .items()
            .iter()
            .flat_map(|t| t.items())
            .filter(|e| e.read(cx).is_dirty())
            .count()
    }

    /// Ctrl+Shift+N: another window on the same folder with one untitled tab, offset a little
    /// from this one so both show.
    fn new_window(&mut self, _: &NewWindow, window: &mut Window, cx: &mut Context<Self>) {
        let s = Session {
            root: Some(self.root.clone()),
            sidebar: self.show_sidebar,
            ..Default::default()
        };
        let offset = |mut b: gpui::Bounds<Pixels>| {
            b.origin += gpui::point(px(30.), px(30.));
            b
        };
        let bounds = match window.window_bounds() {
            gpui::WindowBounds::Maximized(b) => gpui::WindowBounds::Maximized(offset(b)),
            gpui::WindowBounds::Windowed(b) | gpui::WindowBounds::Fullscreen(b) => {
                gpui::WindowBounds::Windowed(offset(b))
            }
        };
        cx.defer(move |cx| {
            crate::open_window(None, Some(s), Some(bounds), None, cx).detach_and_log_err(cx)
        });
    }

    /// Exit (palette): close every window and quit, a hot exit of all of them if it is on.
    fn exit(&mut self, _: &Exit, window: &mut Window, cx: &mut Context<Self>) {
        let ws = cx.entity();
        // `crate::exit` reads every workspace, this one too, so run it once this update is over.
        window.defer(cx, move |window, cx| crate::exit(&ws, window, cx));
    }

    /// Ctrl+Shift+W: close this window as its close button does.
    fn close_window(&mut self, _: &CloseWindow, window: &mut Window, cx: &mut Context<Self>) {
        let ws = cx.entity();
        // `should_close` reads this workspace, so run it once this update is over.
        window.defer(cx, move |window, cx| {
            if crate::should_close(&ws, window, cx) {
                window.remove_window();
            }
        });
    }

    fn show_palette(&mut self, palette: Palette, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_origin(cx);
        self.take_palette();
        self.palette = Some(palette);
        window.focus(&self.palette_focus, cx);
        cx.notify();
    }

    /// Remove the picker; a Goto Reference scan still running for it stops.
    fn take_palette(&mut self) -> Option<Palette> {
        let p = self.palette.take();
        if matches!(
            &p,
            Some(Palette {
                kind: PickerKind::References(..),
                ..
            })
        ) {
            self.refs.next();
        }
        p
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.take_palette();
        window.focus(&self.active_editor().focus_handle(cx), cx);
        cx.notify();
    }

    fn goto_anything(&mut self, _: &GotoAnything, window: &mut Window, cx: &mut Context<Self>) {
        self.goto_files = None;
        let p = self.files_palette(cx);
        self.show_palette(p, window, cx);
    }

    /// Ctrl+`: show the console and type into it; again (while typing there) hides it.
    fn toggle_console(
        &mut self,
        _: &crate::console::ToggleConsole,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.show_console && self.console.focus_handle(cx).is_focused(window) {
            self.show_console = false;
            window.focus(&self.active_editor().focus_handle(cx), cx);
        } else {
            self.leave_palette(window, cx);
            self.show_console = true;
            window.focus(&self.console.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// Goto Anything's file list, filled in once the folder has been listed.
    fn files_palette(&mut self, cx: &mut Context<Self>) -> Palette {
        let palette = |files, roots| Palette {
            picker: Picker::new(files),
            kind: PickerKind::Files(roots),
            origin: None,
            anything: true,
            head: String::new(),
        };
        if let Some((roots, files)) = &self.goto_files {
            return palette(files.clone(), roots.clone());
        }
        let roots = self.roots(cx);
        self.files_request += 1;
        let request = self.files_request;
        let dir = roots.clone();
        let listed = roots.clone();
        let files = cx.background_spawn(async move { dir.list(50_000, true) });
        cx.spawn(async move |this, cx| {
            let files = files.await;
            this.update(cx, |this, cx| {
                if this.files_request != request {
                    return;
                }
                this.goto_files = Some((listed, files.clone()));
                if let Some(p) = &mut this.palette
                    && matches!(p.kind, PickerKind::Files(_))
                {
                    let query = p.picker.query().to_string();
                    p.picker = Picker::new(files);
                    p.picker.set_query(&query);
                    // Again with the files: history first, the preview, or a file's operator.
                    this.edit_query(cx, |_| {});
                }
            })
            .ok();
        })
        .detach();
        palette(vec![], roots)
    }

    /// The file a Goto Anything file part names: the highlighted row if the list shows that
    /// query, else the last pick for it, else the best match. (path, label)
    fn resolve_file(&self, file: &str) -> Option<(PathBuf, String)> {
        let (roots, files) = self.goto_files.as_ref()?;
        let shown = match &self.palette {
            Some(Palette {
                kind: PickerKind::Files(_),
                picker,
                ..
            }) if picker.query() == file => picker.confirm().map(|i| picker.item(i).to_string()),
            _ => None,
        };
        let label = shown
            .or_else(|| {
                let pick = self.goto_history.picks(file).into_iter().next()?;
                files.iter().find(|f| *f == pick).cloned()
            })
            .or_else(|| {
                let (i, _, _) = crate::fuzzy::filter(file, files).into_iter().next()?;
                Some(files[i].clone())
            })?;
        Some((roots.resolve(&label), label))
    }

    /// Show `path` as Goto Anything's preview, without focusing it, then run `then`; a file
    /// that is not open is read off the UI thread into a tab that is dropped unless kept.
    fn show_transient(
        &mut self,
        path: PathBuf,
        label: String,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        self.preview_gen += 1;
        let generation = self.preview_gen;
        let back = match &self.transient {
            Some(t) => t.back.clone(),
            None => self.active_editor().clone(),
        };
        let mut opened = None;
        if let Some(t) = self.transient.take() {
            match t.opened {
                Some(ed) if t.path == path => opened = Some(ed),
                Some(ed) => self.drop_tab(&ed),
                None => {}
            }
        }
        let want = canonical(&path);
        if let Some((p, i)) = self.find(|e| e.read(cx).path().is_some_and(|q| canonical(q) == want))
        {
            self.panes.focus(p);
            self.panes.focused_item_mut().set_active(i);
            self.transient = Some(Transient {
                back,
                path,
                label,
                opened,
            });
            cx.notify();
            return then(self, cx);
        }
        // Not open: the tab from before shows until the file has been read.
        self.show_tab(&back);
        self.transient = Some(Transient {
            back: back.clone(),
            path: path.clone(),
            label,
            opened: None,
        });
        let load = cx.background_spawn(async move { Buffer::open(&path) });
        cx.spawn(async move |this, cx| {
            let Ok(buffer) = load.await else { return };
            this.update(cx, |this, cx| {
                if this.preview_gen != generation || this.transient.is_none() {
                    return;
                }
                let ed = cx.new(|cx| Editor::with_buffer(buffer, cx));
                this.show_tab(&back);
                let tabs = this.panes.focused_item_mut();
                let i = tabs.open(ed.clone(), |_| false);
                tabs.set_active(i);
                if let Some(t) = &mut this.transient {
                    t.opened = Some(ed);
                }
                then(this, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Make `ed`'s tab the shown one, without focusing it.
    fn show_tab(&mut self, ed: &Entity<Editor>) {
        if let Some((p, i)) = self.find(|e| e == ed) {
            self.panes.focus(p);
            self.panes.focused_item_mut().set_active(i);
        }
    }

    /// Close a preview's tab: nothing to ask or remember, it was never watched.
    fn drop_tab(&mut self, ed: &Entity<Editor>) {
        if let Some((p, i)) = self.find(|e| e == ed) {
            self.panes.focus(p);
            self.panes.focused_item_mut().close(i);
        }
    }

    /// Goto Anything was cancelled: close the preview's tab and show the one from before.
    fn cancel_transient(&mut self, cx: &mut Context<Self>) {
        self.preview_gen += 1;
        let Some(t) = self.transient.take() else {
            return;
        };
        if let Some(ed) = &t.opened {
            self.drop_tab(ed);
        }
        self.show_tab(&t.back);
        cx.notify();
    }

    /// The previewed file was picked: it becomes an ordinary tab.
    fn commit_transient(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preview_gen += 1;
        let Some(t) = self.transient.take() else {
            return;
        };
        let tabs = self.panes.focused_item_mut();
        if let Some(a) = tabs.active() {
            tabs.select_only(a);
        }
        if let Some(ed) = t.opened {
            // The lone untitled stand-in it was opened beside gives way, as in `place`.
            let beside_stand_in = (self.find(|e| *e == ed))
                .and_then(|(p, _)| self.panes.get(p))
                .is_some_and(|tabs| matches!(tabs.items(), [a, b] if *a == t.back || *b == t.back));
            if t.back != ed && beside_stand_in && placeholder(&t.back, cx) {
                self.drop_tab(&t.back);
                self.show_tab(&ed);
            }
            self.watch(&ed, window, cx);
            crate::recent::update(cx, |r| r.add_file(&t.path));
            crate::plugin_glue::opened(&ed, cx);
            self.reveal_active(true, cx);
        }
    }

    fn goto_line(&mut self, _: &GotoLine, window: &mut Window, cx: &mut Context<Self>) {
        // Back to the unpreviewed view first, so it is what Escape returns to.
        self.restore_origin(cx);
        let p = self.line_palette(false, cx);
        self.show_palette(p, window, cx);
    }

    fn goto_symbol(&mut self, _: &GotoSymbol, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_origin(cx);
        let p = self.symbol_palette(false, cx);
        self.show_palette(p, window, cx);
        // Like typing '@' in Goto Anything: land on the first symbol right away.
        self.preview(cx);
    }

    fn origin(&self, cx: &Context<Self>) -> (Entity<Editor>, ViewState) {
        let ed = self.active_editor().clone();
        let view = ed.read(cx).view_state();
        (ed, view)
    }

    fn line_palette(&self, anything: bool, cx: &Context<Self>) -> Palette {
        Palette {
            picker: Picker::new(vec![]),
            kind: PickerKind::Line(self.active_editor().read(cx).buffer().len_lines()),
            origin: Some(self.origin(cx)),
            anything,
            head: String::new(),
        }
    }

    /// Goto Symbol's symbols of the active editor.
    fn buffer_symbols(&self, cx: &Context<Self>) -> Vec<Symbol> {
        let ed = self.active_editor().read(cx);
        let ext = ed.path().and_then(Path::extension).unwrap_or_default();
        // Lines borrowed from the rope unless split across its chunks.
        let lines = ed
            .buffer()
            .rope()
            .lines()
            .map(std::borrow::Cow::from)
            .enumerate();
        symbols::symbols(lines, &ext.to_string_lossy())
    }

    fn symbol_palette(&self, anything: bool, cx: &Context<Self>) -> Palette {
        self.symbols_palette(self.buffer_symbols(cx), anything, cx)
    }

    /// '#' in Goto Anything: the active editor's lines, fuzzy-matched like symbols.
    fn text_palette(&self, cx: &Context<Self>) -> Palette {
        let rope = self.active_editor().read(cx).buffer().rope();
        let lines = crate::palette::text_items(rope.lines().map(|l| l.to_string()));
        self.symbols_palette(lines, true, cx)
    }

    /// Goto Anything's palette for operator `op` on the active editor.
    fn op_palette(&self, op: char, cx: &Context<Self>) -> Palette {
        match op {
            ':' => self.line_palette(true, cx),
            '@' => self.symbol_palette(true, cx),
            _ => self.text_palette(cx),
        }
    }

    fn symbols_palette(&self, syms: Vec<Symbol>, anything: bool, cx: &Context<Self>) -> Palette {
        Palette {
            picker: Picker::new(syms.iter().map(|s| s.name.clone()).collect()),
            kind: PickerKind::Symbols(syms),
            origin: Some(self.origin(cx)),
            anything,
            head: String::new(),
        }
    }

    /// Put the previewed editor back as it was before the picker opened.
    /// The picker lost focus: close it, keeping the window's own deactivation out of it.
    fn palette_blurred(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_none() || self.palette_focus.is_focused(window) {
            return;
        }
        // Like Escape, a Goto Line/Symbol preview doesn't stick, unless the click went into the
        // previewed editor itself (it has just placed the caret there).
        let into_origin = self
            .palette
            .as_ref()
            .and_then(|p| p.origin.as_ref())
            .is_some_and(|(ed, _)| ed.focus_handle(cx).is_focused(window));
        // Clicking into a previewed file keeps it, as in Sublime.
        let into_preview = self.transient.as_ref().is_some_and(|t| {
            let want = canonical(&t.path);
            let shows = |e: &Entity<Editor>| {
                e.focus_handle(cx).is_focused(window)
                    && e.read(cx).path().is_some_and(|p| canonical(p) == want)
            };
            self.find(shows).is_some()
        });
        if into_preview {
            self.commit_transient(window, cx);
        } else if !into_origin {
            // Focus went to another editor (a tab click): that one stays shown.
            let focused = self.find(|e| e.focus_handle(cx).is_focused(window));
            let focused = focused.and_then(|(p, i)| self.panes.get(p)?.items().get(i).cloned());
            self.restore_origin(cx);
            if let Some(ed) = focused {
                self.show_tab(&ed);
            }
        }
        self.take_palette();
        cx.notify();
    }

    /// Cancel what the picker previewed: the editor's view, and a previewed file's tab.
    fn restore_origin(&mut self, cx: &mut Context<Self>) {
        if let Some(PickerKind::Setting(keys, before)) = self.palette.as_ref().map(|p| &p.kind) {
            crate::settings::preview(keys, before, cx);
        }
        self.restore_view(cx);
        self.cancel_transient(cx);
    }

    fn restore_view(&self, cx: &mut Context<Self>) {
        if let Some((ed, view)) = self.palette.as_ref().and_then(|p| p.origin.as_ref()) {
            ed.update(cx, |ed, cx| ed.restore_view(view, cx));
        }
    }

    /// Move the Line/Symbols picker's editor to the current pick, or back if there is none;
    /// show Goto Anything's highlighted file.
    fn preview(&mut self, cx: &mut Context<Self>) {
        let Some(p) = &self.palette else { return };
        if let (PickerKind::Setting(keys, _), Some(i)) = (&p.kind, p.picker.confirm()) {
            return crate::settings::preview(keys, p.picker.item(i), cx);
        }
        if let PickerKind::Files(roots) = &p.kind {
            // Nothing typed or picked yet: keep showing the tab from before.
            if p.picker.query().is_empty() && p.picker.selected() == 0 {
                return self.cancel_transient(cx);
            }
            let Some(i) = p.picker.confirm() else { return };
            let label = p.picker.item(i).to_string();
            let path = roots.resolve(&label);
            return self.show_transient(path, label, cx, |_, _| {});
        }
        let Some((ed, _)) = &p.origin else { return };
        // (line, column); no column means the line's first non-blank.
        let target = match &p.kind {
            PickerKind::Line(total) => {
                parse_goto(p.picker.query(), *total).map(|(l, c)| (l, Some(c)))
            }
            PickerKind::Symbols(syms) => p.picker.confirm().map(|i| (syms[i].line, None)),
            _ => return,
        };
        let Some((line, col)) = target else {
            return self.restore_view(cx);
        };
        ed.update(cx, |ed, cx| {
            ed.jump(cx, |b| {
                b.set_selection(Selection::caret(b.goto_target(line, col)))
            })
        });
    }

    fn command_palette(&mut self, _: &CommandPalette, window: &mut Window, cx: &mut Context<Self>) {
        // List what the editor offers, even if a picker has focus right now.
        window.focus(&self.active_editor().focus_handle(cx), cx);
        let mut cmds: Vec<(Box<dyn Action>, String)> = window
            .available_actions(cx)
            .into_iter()
            .filter(|a| {
                let n = a.name();
                !n.contains("::Picker") && !n.ends_with("CommandPalette") && !n.contains("::Menu")
            })
            .map(|a| {
                let key = window.keystroke_text_for(&*a, cx);
                let key = if key == a.name() { String::new() } else { key };
                (a, key)
            })
            .collect();
        cmds.sort_by_key(|(a, _)| command_label(a.name()));
        cmds.dedup_by_key(|(a, _)| a.name());
        let mut labels: Vec<String> = cmds.iter().map(|(a, _)| command_label(a.name())).collect();
        for name in crate::plugin_glue::command_names(cx) {
            labels.push(format!("Plugin: {name}"));
            cmds.push((Box::new(crate::plugin_glue::RunPlugin(name)), String::new()));
        }
        for name in crate::highlight::syntax_names() {
            labels.push(format!("Set Syntax: {name}"));
            cmds.push((Box::new(SetSyntax(name.into())), String::new()));
        }
        for (label, f) in format_commands() {
            labels.push(label);
            cmds.push((Box::new(FileFormat(f)), String::new()));
        }
        for s in self.active_editor().read(cx).snippets() {
            let name = if s.description.is_empty() {
                &s.trigger
            } else {
                &s.description
            };
            labels.push(format!("Snippet: {name}"));
            cmds.push((
                Box::new(crate::snippets::InsertSnippet(s.content)),
                String::new(),
            ));
        }
        let palette = Palette {
            picker: Picker::new(labels),
            kind: PickerKind::Commands(cmds),
            origin: None,
            anything: false,
            head: String::new(),
        };
        self.show_palette(palette, window, cx);
    }

    /// UI: Select Color Scheme / Select Font: pick a value of `keys` from `values`, starting on
    /// the current one.
    fn select_setting(
        &mut self,
        keys: &'static [&'static str],
        values: Vec<String>,
        current: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut picker = Picker::new(values);
        let at = picker
            .matches()
            .iter()
            .position(|(i, _)| picker.item(*i).eq_ignore_ascii_case(&current));
        picker.select(at.unwrap_or(0));
        let kind = PickerKind::Setting(keys, current);
        let palette = Palette {
            picker,
            kind,
            origin: None,
            anything: false,
            head: String::new(),
        };
        self.show_palette(palette, window, cx);
    }

    fn select_color_scheme(
        &mut self,
        _: &crate::settings::SelectColorScheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let names = crate::highlight::theme_names()
            .into_iter()
            .map(String::from);
        let current = crate::highlight::theme_name().to_string();
        let keys = crate::settings::THEME_KEYS;
        self.select_setting(keys, names.collect(), current, window, cx);
    }

    /// The installed monospace fonts are listed off the UI thread; the picker opens after.
    fn select_font(
        &mut self,
        _: &crate::settings::SelectFont,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ts = cx.text_system().clone();
        cx.spawn_in(window, async move |this, cx| {
            let fonts = cx
                .background_spawn(async move { crate::settings::monospace_fonts(&ts) })
                .await;
            this.update_in(cx, |this, window, cx| {
                let current = crate::settings::get(cx).font_family.clone();
                let keys = crate::settings::FONT_KEYS;
                this.select_setting(keys, fonts, current, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// File: Open Recent (Folder): a picker of the recorded files or folders that still exist.
    fn open_recent(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        // No stat per entry here: a missing path is reported when picked.
        let r = crate::recent::get(cx);
        let paths = if folders { r.folders } else { r.files };
        if paths.is_empty() {
            let what = if folders { "folders" } else { "files" };
            return self.set_status(format!("No recent {what}"), cx);
        }
        let labels = paths.iter().map(|p| p.display().to_string()).collect();
        let cmds = paths
            .into_iter()
            .map(|p| {
                let a: Box<dyn Action> = if folders {
                    Box::new(OpenRecentDir(p))
                } else {
                    Box::new(OpenRecentPath(p))
                };
                (a, String::new())
            })
            .collect();
        let palette = Palette {
            picker: Picker::new(labels),
            kind: PickerKind::Commands(cmds),
            origin: None,
            anything: false,
            head: String::new(),
        };
        self.show_palette(palette, window, cx);
    }

    /// Ctrl+K Ctrl+V: pick one of the last copies and cuts to paste into the active editor.
    fn paste_from_history(
        &mut self,
        _: &crate::editor::PasteFromHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (labels, cmds) = crate::commands2::history_items(cx);
        if labels.is_empty() {
            return;
        }
        let palette = Palette {
            picker: Picker::new(labels),
            kind: PickerKind::Commands(cmds),
            origin: None,
            anything: false,
            head: String::new(),
        };
        self.show_palette(palette, window, cx);
    }

    /// Ctrl+Shift+F6 or right-click: suggestions for the misspelled word at the caret, then
    /// Add to Dictionary and Ignore.
    fn spelling_suggestions(
        &mut self,
        _: &crate::editor::SpellingSuggestions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ed = self.active_editor().read(cx);
        let Some((range, word)) = ed.misspelling_at_caret(cx) else {
            return;
        };
        let Some(rx) = crate::spell::suggest(word.clone()) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let mut found = rx.recv().unwrap_or_default();
                    found.truncate(crate::spell::MAX_SUGGESTIONS);
                    found
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let mut labels = found.clone();
                let mut cmds: Vec<(Box<dyn Action>, String)> = found
                    .into_iter()
                    .map(|to| {
                        let a = crate::spell::SpellReplace {
                            start: range.start,
                            end: range.end,
                            from: word.clone(),
                            to,
                        };
                        (Box::new(a) as Box<dyn Action>, String::new())
                    })
                    .collect();
                labels.push("Add to Dictionary".into());
                cmds.push((
                    Box::new(crate::spell::SpellAdd(word.clone())),
                    String::new(),
                ));
                labels.push("Ignore".into());
                cmds.push((Box::new(crate::spell::SpellIgnore(word)), String::new()));
                let palette = Palette {
                    picker: Picker::new(labels),
                    kind: PickerKind::Commands(cmds),
                    origin: None,
                    anything: false,
                    head: String::new(),
                };
                this.show_palette(palette, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn run_plugin(
        &mut self,
        a: &crate::plugin_glue::RunPlugin,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ed = self.active_editor().clone();
        ed.update(cx, |ed, cx| crate::plugin_glue::run_command(ed, &a.0, cx));
    }

    fn edit_query(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut String)) {
        let Some(p) = &mut self.palette else { return };
        let mut q = format!("{}{}", p.prefix(), p.picker.query());
        if std::mem::take(&mut p.picker.replace) {
            q.truncate(p.prefix().len());
        }
        f(&mut q);
        if matches!(p.kind, PickerKind::FindInFiles(..)) {
            return self.find_in_files_query(q, cx);
        }
        if p.anything {
            let (file, op) = split_anything(&q);
            let head = op.map_or(0, |(c, _)| file.len() + c.len_utf8());
            if q[..head] != p.head {
                return self.switch_anything(q, cx);
            }
        }
        p.picker.set_query(&q[p.head.len()..]);
        if matches!(p.kind, PickerKind::Files(_)) {
            p.picker.promote(&self.goto_history.picks(&q));
        }
        self.preview(cx);
        cx.notify();
    }

    /// Goto Anything's query gained, lost or changed its operator: list files, or the line,
    /// symbols or text of this file or of the one the file part names.
    fn switch_anything(&mut self, q: String, cx: &mut Context<Self>) {
        self.restore_view(cx);
        let (file, op) = split_anything(&q);
        let Some((op, rest)) = op else {
            let mut p = self.files_palette(cx);
            p.picker.set_query(&q);
            p.picker.promote(&self.goto_history.picks(&q));
            self.palette = Some(p);
            self.preview(cx);
            return cx.notify();
        };
        let head = q[..file.len() + op.len_utf8()].to_string();
        if file.is_empty() {
            // This file's: the one from before any preview.
            self.cancel_transient(cx);
            let mut p = self.op_palette(op, cx);
            p.head = head;
            p.picker.set_query(rest);
            self.palette = Some(p);
            self.preview(cx);
            return cx.notify();
        }
        let Some((path, label)) = self.resolve_file(file) else {
            // The listing is still running; it applies the whole query again once it lands.
            if !matches!(
                self.palette.as_ref().map(|p| &p.kind),
                Some(PickerKind::Files(_))
            ) {
                self.palette = Some(self.files_palette(cx));
            }
            if let Some(p) = &mut self.palette {
                p.head.clear();
                p.picker.set_query(&q);
            }
            return cx.notify();
        };
        // Shown empty until the file is read (at once if it is open).
        let mut waiting = self.symbols_palette(vec![], true, cx);
        waiting.origin = None;
        waiting.head = head.clone();
        waiting.picker.set_query(rest);
        self.palette = Some(waiting);
        self.show_transient(path, label, cx, move |this, cx| {
            let Some(query) = this
                .palette
                .as_ref()
                .filter(|p| p.head == head)
                .map(|p| p.picker.query().to_string())
            else {
                return;
            };
            let mut p = this.op_palette(op, cx);
            p.head = head;
            p.picker.set_query(&query);
            this.palette = Some(p);
            this.preview(cx);
            cx.notify();
        });
        cx.notify();
    }

    fn picker_confirm(&mut self, _: &PickerConfirm, window: &mut Window, cx: &mut Context<Self>) {
        match self.palette.as_ref().map(|p| &p.kind) {
            Some(PickerKind::Name(..)) => return self.confirm_name(window, cx),
            Some(PickerKind::Menu(..)) => return self.confirm_menu(window, cx),
            _ => {}
        }
        // Line/Symbols: land on the pick even if nothing previewed it yet; then keep it.
        self.preview(cx);
        let back = self.transient.as_ref().map(|t| t.back.clone());
        let Some(p) = self.take_palette() else { return };
        if p.anything {
            let q = format!("{}{}", p.head, p.picker.query());
            let file = split_anything(&q).0;
            let label = match &p.kind {
                PickerKind::Files(_) => p.picker.confirm().map(|i| p.picker.item(i).to_string()),
                _ if !file.is_empty() => self.transient.as_ref().map(|t| t.label.clone()),
                _ => None,
            };
            if let Some(label) = label {
                self.goto_history.record(file, &label);
            }
        }
        // Enter before the named file was read (or it can't be): open it the ordinary way.
        let unread = p.anything && p.origin.is_none() && !matches!(p.kind, PickerKind::Files(_));
        let unread = unread
            .then(|| self.transient.as_ref().map(|t| t.path.clone()))
            .flatten();
        self.commit_transient(window, cx);
        self.close_palette(window, cx);
        if let Some(path) = unread {
            let from = back
                .as_ref()
                .map_or_else(|| self.here(cx), |b| caret_spot(b, cx));
            let line = p.head.ends_with(':');
            let opened = match line.then(|| parse_goto(p.picker.query(), usize::MAX)) {
                Some(Some((l, c))) => self.open_at(&path, l, Some(c), window, cx),
                _ => {
                    self.open_path(path, window, cx);
                    false
                }
            };
            if opened {
                self.jumps.push(from);
            }
            return;
        }
        // Goto Line lists nothing: it jumps whenever the query names a line.
        let jumped = match &p.kind {
            PickerKind::Line(total) => parse_goto(p.picker.query(), *total).is_some(),
            PickerKind::Commands(_) | PickerKind::Setting(..) => false,
            _ => p.picker.confirm().is_some(),
        };
        if jumped {
            // The preview has already moved a Line/Symbols caret: where it was is the origin.
            let from = match (&back, &p.origin) {
                // The previewed file is the tab from before: its caret has moved already.
                (Some(b), Some((ed, view))) if b == ed => {
                    spot(ed, view.parts().0.as_slice()[0].head, cx)
                }
                // A previewed file: the jump started in the tab from before.
                (Some(ed), _) => caret_spot(ed, cx),
                (None, Some((ed, view))) => spot(ed, view.parts().0.as_slice()[0].head, cx),
                (None, None) => self.here(cx),
            };
            self.jumps.push(from);
        }
        let Some(i) = p.picker.confirm() else {
            if let PickerKind::Setting(keys, before) = &p.kind {
                crate::settings::preview(keys, before, cx);
            }
            return;
        };
        match p.kind {
            PickerKind::Files(roots) => self.open_path(roots.resolve(p.picker.item(i)), window, cx),
            // Deferred, and sent to the editor that close_palette just focused.
            PickerKind::Commands(cmds) => window.dispatch_action(cmds[i].0.boxed_clone(), cx),
            PickerKind::Line(_) | PickerKind::Symbols(_) => {}
            PickerKind::FindInFiles(hits, _) => self.open_hit(&hits[i], window, cx),
            PickerKind::Build(path, systems) => {
                self.build_choice = Some(systems[i].name.clone());
                self.run_build(&path, &systems[i], cx);
            }
            PickerKind::ProjectSymbols(entries) => self.open_entry(&entries[i], window, cx),
            PickerKind::References(roots, _, hits, _) => {
                let h = &hits[i];
                self.open_at(&roots.resolve(&h.path), h.line, Some(h.col), window, cx);
            }
            PickerKind::Menu(..) | PickerKind::Name(..) => {} // handled above
            PickerKind::Setting(keys, before) => {
                // Writing the file under a dirty tab of it would lose one change or the other.
                let file = (cx.try_global::<crate::settings::Config>())
                    .and_then(|c| c.dir.as_ref())
                    .map(|d| canonical(&d.join(crate::settings::SETTINGS_FILE)));
                let dirty = file.is_some_and(|f| {
                    self.find(|e| {
                        let e = e.read(cx);
                        e.is_dirty() && e.path().is_some_and(|q| canonical(q) == f)
                    })
                    .is_some()
                });
                if dirty {
                    crate::settings::preview(keys, &before, cx);
                    let msg = format!("Save or close {} first", crate::settings::SETTINGS_FILE);
                    self.set_status(msg, cx);
                } else if let Err(e) = crate::settings::write_value(keys, p.picker.item(i), cx) {
                    self.set_status(e, cx);
                }
            }
        }
    }

    fn render_palette(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        const ROWS: usize = 12;
        let p = self.palette.as_ref()?;
        if matches!(p.kind, PickerKind::Menu(..) | PickerKind::Name(..)) {
            return None; // render_file_palette
        }
        let sel = p.picker.selected();
        let start = sel.saturating_sub(ROWS - 1);
        let hit = HighlightStyle {
            color: Some(ui(|u| u.accent)),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let rows = p
            .picker
            .matches()
            .iter()
            .enumerate()
            .skip(start)
            .take(ROWS)
            .map(|(n, (i, hits))| {
                let mut text = p.picker.item(*i).to_string();
                if let PickerKind::ProjectSymbols(e) = &p.kind {
                    // Matched on the name alone, so the hit indices still fit this prefix.
                    text = format!("{text}  \u{2014}  {}:{}", e[*i].path, e[*i].line + 1);
                }
                let marks: Vec<_> = text
                    .char_indices()
                    .enumerate()
                    .filter(|(c, _)| hits.contains(c))
                    .map(|(_, (b, ch))| (b..b + ch.len_utf8(), hit))
                    .collect();
                let key = match &p.kind {
                    PickerKind::Commands(c) => c[*i].1.clone(),
                    PickerKind::Symbols(s) => (s[*i].line + 1).to_string(),
                    _ => String::new(),
                };
                div()
                    .flex()
                    .justify_between()
                    .px_2()
                    .when(n == sel, |d| d.bg(ui(|u| u.selection)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            if let Some(p) = &mut this.palette {
                                p.picker.select(n);
                            }
                            this.picker_confirm(&PickerConfirm, window, cx);
                        }),
                    )
                    .child(StyledText::new(text).with_highlights(marks))
                    .child(div().text_color(ui(|u| u.dim)).child(key))
            })
            .collect::<Vec<_>>();
        let query = format!("{}{}", p.prefix(), p.picker.query());
        let in_folder = match self.fif_root.strip_prefix(&self.root) {
            _ if self.fif_roots.0.len() > 1 => "Find in files".to_string(),
            Ok(rel) if rel.as_os_str().is_empty() => "Find in files".to_string(),
            Ok(rel) => format!("Find in {}", rel.display()),
            Err(_) => format!("Find in {}", self.fif_root.display()),
        };
        let prompt = match p.kind {
            PickerKind::Files(_) => "Go to file",
            PickerKind::Commands(_) => "Run a command",
            PickerKind::Line(_) => "Go to line",
            PickerKind::Symbols(_) => "Go to symbol",
            PickerKind::FindInFiles(..) => &in_folder,
            PickerKind::Build(..) => "Build with",
            PickerKind::ProjectSymbols(_) => "Go to symbol in project",
            PickerKind::References(..) => "Go to reference",
            PickerKind::Menu(..) | PickerKind::Name(..) => "",
            PickerKind::Setting(keys, _) if keys == crate::settings::THEME_KEYS => "Color scheme",
            PickerKind::Setting(..) => "Font",
        };
        let capped = match &p.kind {
            PickerKind::FindInFiles(_, true) => Some(format!("{}+ matches", findinfiles::MAX_HITS)),
            PickerKind::References(.., Some(true)) => Some(format!(
                "First {} references; more were left out",
                crate::hover::MAX_REFS
            )),
            _ => None,
        };
        let empty = match &p.kind {
            PickerKind::Line(n) => format!("Line 1-{n}"),
            PickerKind::Symbols(s) if s.is_empty() => "No symbols".into(),
            PickerKind::ProjectSymbols(s) if s.is_empty() && self.index.is_none() => {
                "Indexing the project\u{2026}".into()
            }
            PickerKind::ProjectSymbols(s) if s.is_empty() => "No symbols".into(),
            PickerKind::References(_, w, _, None) => format!("Finding references to `{w}`\u{2026}"),
            PickerKind::References(_, w, h, _) if h.is_empty() => format!("No references to `{w}`"),
            _ => "No matches".into(),
        };
        Some(
            div()
                .absolute()
                .top(px(8.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    self.picker_frame(cx)
                        .w(px(640.))
                        .child(
                            div()
                                .relative()
                                .px_2()
                                .mb_1()
                                .bg(themed(|s| s.background, BG))
                                .flex()
                                .when(query.is_empty(), |d| d.text_color(ui(|u| u.dim)))
                                .child(if query.is_empty() {
                                    div().child(prompt.to_string())
                                } else if p.picker.replace {
                                    div().bg(ui(|u| u.selection)).child(query.clone())
                                } else {
                                    div().child(format!("{query}\u{2502}"))
                                })
                                .child(self.query_input(cx)),
                        )
                        .children(rows)
                        .when(p.picker.matches().is_empty(), |d| {
                            d.child(div().px_2().text_color(ui(|u| u.dim)).child(empty))
                        })
                        .children(
                            capped.map(|note| div().px_2().text_color(ui(|u| u.dim)).child(note)),
                        ),
                ),
        )
    }

    /// Typed text reaches the query through this input handler while the picker has focus.
    fn query_input(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (focus, entity) = (self.palette_focus.clone(), cx.entity());
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx)
            },
        )
        .absolute()
        .size_full()
    }

    /// The picker's box: focus, keys (up/down/enter/escape/backspace) and frame.
    fn picker_frame(&self, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .key_context("Picker")
            .text_color(ui(|u| u.fg))
            .track_focus(&self.palette_focus)
            .on_action(cx.listener(Self::picker_confirm))
            .on_action(cx.listener(|this, _: &PickerClose, window, cx| {
                this.restore_origin(cx);
                this.close_palette(window, cx)
            }))
            .on_action(cx.listener(|this, _: &PickerUp, _, cx| {
                if let Some(p) = &mut this.palette {
                    p.picker.select_prev();
                }
                this.preview(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &PickerDown, _, cx| {
                if let Some(p) = &mut this.palette {
                    p.picker.select_next();
                }
                this.preview(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &PickerBackspace, _, cx| {
                this.edit_query(cx, |q| {
                    q.pop();
                })
            }))
            .p_1()
            .bg(ui(|u| u.chrome))
            .border_1()
            .border_color(ui(|u| u.border))
            .rounded_md()
            .shadow_lg()
            .occlude()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        static RENDERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !RENDERED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            crate::timings::mark("first render");
            // The first draw is built now; next-frame callbacks run before a frame's present.
            window.on_next_frame(|window, _| {
                crate::timings::mark("first platform frame begins");
                window.on_next_frame(|_, _| {
                    crate::timings::mark("first frame presented (second frame begins)")
                });
            });
        }
        let ed = self.active_editor().read(cx);
        let project = match self.project.as_ref().map(Project::name) {
            Some(n) if !n.is_empty() => format!(" ({n})"),
            _ => String::new(),
        };
        let name = match ed.path() {
            Some(p) if crate::settings::get(cx).show_full_path => p.display().to_string(),
            _ => ed.file_name(),
        };
        let title = format!(
            "{}{name}{project} \u{2014} kiln",
            if ed.is_dirty() { "\u{25CF} " } else { "" },
        );
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }
        let font = crate::settings::get(cx);
        let (family, size, lh) = (font.font_family.clone(), font.font_size, font.line_height);
        div()
            .key_context("Workspace")
            .relative()
            .size_full()
            .font_family(family)
            .text_size(px(size))
            .line_height(px(lh))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_config(crate::settings::SETTINGS_FILE, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenSyntaxSettings, window, cx| {
                let syntax = this.active_editor().read(cx).syntax_name();
                let name = crate::settings::syntax_file(syntax);
                this.open_config(&name, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenKeyBindings, window, cx| {
                this.open_config(crate::settings::KEYMAP_FILE, window, cx)
            }))
            .text_color(themed(|s| s.foreground, TEXT_FG))
            .on_action(cx.listener(Self::open))
            .on_action(cx.listener(Self::goto_anything))
            .on_action(cx.listener(Self::command_palette))
            .on_action(cx.listener(Self::paste_from_history))
            .on_action(cx.listener(Self::spelling_suggestions))
            .on_action(cx.listener(Self::run_plugin))
            .on_action(cx.listener(Self::goto_line))
            .on_action(cx.listener(Self::goto_symbol))
            .on_action(cx.listener(Self::find_in_files))
            .on_action(cx.listener(Self::goto_symbol_in_project))
            .on_action(cx.listener(Self::goto_definition))
            .on_action(cx.listener(Self::goto_reference))
            .on_action(
                cx.listener(|this, a: &crate::hover::OpenDefinition, window, cx| {
                    let here = this.here(cx);
                    this.jumps.push(here);
                    this.open_entry(&a.0, window, cx);
                }),
            )
            .on_action(cx.listener(Self::show_diagnostics))
            .on_action(cx.listener(|this, _: &JumpBack, w, cx| this.jump_history(true, w, cx)))
            .on_action(cx.listener(|this, _: &JumpForward, w, cx| this.jump_history(false, w, cx)))
            .on_action(cx.listener(|_, _: &ToggleFullScreen, window, _| window.toggle_fullscreen()))
            .on_action(cx.listener(Self::toggle_distraction_free))
            .on_action(cx.listener(Self::new_window))
            .on_action(cx.listener(Self::close_window))
            .on_action(cx.listener(Self::exit))
            .on_action(cx.listener(Self::open_folder))
            .on_action(cx.listener(|this, _: &OpenRecent, w, cx| this.open_recent(false, w, cx)))
            .on_action(
                cx.listener(|this, _: &OpenRecentFolder, w, cx| this.open_recent(true, w, cx)),
            )
            .on_action(cx.listener(|this, a: &OpenRecentPath, w, cx| {
                if a.0.is_file() {
                    this.open_path(a.0.clone(), w, cx)
                } else {
                    this.set_status(format!("{} no longer exists", a.0.display()), cx)
                }
            }))
            .on_action(cx.listener(|this, a: &OpenRecentDir, w, cx| {
                if a.0.is_dir() {
                    this.set_root(a.0.clone(), w, cx)
                } else {
                    this.set_status(format!("{} no longer exists", a.0.display()), cx)
                }
            }))
            .on_action(cx.listener(Self::open_project_dialog))
            .on_action(cx.listener(Self::save_project_as))
            .on_action(cx.listener(Self::edit_project))
            .on_action(cx.listener(Self::close_project))
            .on_action(cx.listener(Self::switch_project))
            .on_action(cx.listener(Self::add_folder_to_project))
            .on_action(cx.listener(|this, a: &OpenRecentProject, w, cx| {
                this.leave_palette(w, cx);
                this.open_project(a.0.clone(), cx)
            }))
            .on_action(cx.listener(|this, _: &ClearRecentItems, _, cx| {
                crate::recent::clear(cx);
                this.set_status("Recent items cleared".into(), cx);
            }))
            .on_action(cx.listener(Self::copy_file_path))
            .on_action(cx.listener(Self::reveal_in_sidebar))
            .on_action(cx.listener(Self::set_syntax))
            .on_action(cx.listener(Self::select_color_scheme))
            .on_action(cx.listener(Self::select_font))
            .on_action(cx.listener(Self::file_format))
            .on_action(cx.listener(Self::build))
            .on_action(cx.listener(Self::build_with))
            .on_action(cx.listener(Self::toggle_console))
            .on_action(cx.listener(|this, _: &crate::build::CancelBuild, _, cx| {
                if !this.build.update(cx, |b, cx| b.cancel(cx)) {
                    this.set_status("No build is running".into(), cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &crate::build::ShowBuildResults, _, cx| {
                    this.show_build = true;
                    cx.notify();
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::build::HideBuildPanel, _, cx| {
                    this.show_build = false;
                    cx.notify();
                }),
            )
            .on_action(cx.listener(|this, _: &crate::build::NextResult, w, cx| {
                this.step_result(true, w, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::build::PrevResult, w, cx| {
                this.step_result(false, w, cx)
            }))
            // Escape in the editor closes the build panel first, as in Sublime, unless the
            // completion popup is open: that closes first.
            .capture_action(cx.listener(|this, _: &crate::editor::SingleCursor, _, cx| {
                let shown = this.show_build || this.show_console;
                if shown && !this.active_editor().read(cx).completion_open() {
                    this.show_build = false;
                    this.show_console = false;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &SideBarCollapseAll, _, cx| {
                this.sidebar.update(cx, |s, cx| s.collapse_all(cx))
            }))
            .on_action(
                cx.listener(|this, _: &CloseOtherTabs, w, cx| this.close_others(false, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &CloseTabsToTheRight, w, cx| this.close_others(true, w, cx)),
            )
            .on_action(cx.listener(|this, _: &CloseUnmodifiedTabs, w, cx| {
                this.close_sweep(Sweep::Unmodified, w, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseDeletedFiles, w, cx| {
                this.close_sweep(Sweep::Deleted, w, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                this.show_sidebar = !this.show_sidebar;
                // Don't leave focus on a sidebar that is no longer drawn.
                if !this.show_sidebar && this.sidebar.focus_handle(cx).contains_focused(window, cx)
                {
                    window.focus(&this.active_editor().focus_handle(cx), cx);
                }
                cx.notify();
            }))
            .flex()
            .on_action(cx.listener(|this, _: &NewFile, window, cx| {
                let ed = cx.new(|cx| Editor::new(None, cx));
                this.add(ed, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowUnsavedChanges, window, cx| {
                this.show_unsaved_changes(window, cx)
            }))
            .on_action(cx.listener(|this, _: &NewSnippet, window, cx| {
                // Where kiln reads snippets from; the user saves the new one there.
                if let Some(d) = crate::settings::config_dir() {
                    std::fs::create_dir_all(d.join("Snippets")).ok();
                }
                let ed = cx.new(|cx| {
                    let b = Buffer::from_str(crate::snippets::NEW_SNIPPET);
                    let mut ed = Editor::with_buffer(b, cx);
                    ed.set_syntax("XML", cx);
                    ed
                });
                this.add(ed, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if let Some(i) = this.tabs().active() {
                    this.close_tab(this.panes.focused(), i, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CloseAllTabs, w, cx| this.close_all(w, cx)))
            .on_action(cx.listener(|this, _: &ReopenClosedTab, w, cx| this.reopen_closed(w, cx)))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                this.panes.focused_item_mut().next();
                this.activate(this.tabs().active().unwrap_or(0), window, cx);
            }))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| {
                this.panes.focused_item_mut().prev();
                this.activate(this.tabs().active().unwrap_or(0), window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| this.split(window, cx)))
            .on_action(cx.listener(|this, _: &SingleColumn, w, cx| {
                this.set_layout(Layout::columns(1), w, cx)
            }))
            .on_action(cx.listener(|this, _: &LayoutColumns2, w, cx| {
                this.set_layout(Layout::columns(2), w, cx)
            }))
            .on_action(cx.listener(|this, _: &LayoutColumns3, w, cx| {
                this.set_layout(Layout::columns(3), w, cx)
            }))
            .on_action(cx.listener(|this, _: &LayoutColumns4, w, cx| {
                this.set_layout(Layout::columns(4), w, cx)
            }))
            .on_action(
                cx.listener(|this, _: &LayoutRows2, w, cx| this.set_layout(Layout::rows(2), w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &LayoutRows3, w, cx| this.set_layout(Layout::rows(3), w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &LayoutGrid4, w, cx| this.set_layout(Layout::grid(), w, cx)),
            )
            .on_action(cx.listener(|this, _: &MoveToGroup1, w, cx| this.move_to_group(0, w, cx)))
            .on_action(cx.listener(|this, _: &MoveToGroup2, w, cx| this.move_to_group(1, w, cx)))
            .on_action(cx.listener(|this, _: &MoveToGroup3, w, cx| this.move_to_group(2, w, cx)))
            .on_action(cx.listener(|this, _: &MoveToGroup4, w, cx| this.move_to_group(3, w, cx)))
            .on_action(cx.listener(|this, _: &FocusGroupLeft, w, cx| {
                let n = this.panes.len();
                this.focus_pane((this.panes.focused() + n - 1) % n, w, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusGroupRight, w, cx| {
                this.focus_pane((this.panes.focused() + 1) % this.panes.len(), w, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveTabLeft, w, cx| this.shift_tab(false, w, cx)))
            .on_action(cx.listener(|this, _: &MoveTabRight, w, cx| this.shift_tab(true, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPane1, w, cx| this.focus_pane(0, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPane2, w, cx| this.focus_pane(1, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPane3, w, cx| this.focus_pane(2, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPane4, w, cx| this.focus_pane(3, w, cx)))
            .on_action(cx.listener(|this, _: &Find, w, cx| this.open_find(false, w, cx)))
            .on_action(cx.listener(|this, _: &Replace, w, cx| this.open_find(true, w, cx)))
            .on_action(cx.listener(Self::incremental_find))
            .map(|d| crate::menubar::listen(d, cx))
            .on_action(cx.listener(|this, _: &FindNextMatch, _, cx| {
                let q = this.find.update(cx, |f, _| {
                    f.record(false);
                    f.query()
                });
                this.goto_match(&q, Step::Next, false, cx)
            }))
            .on_action(cx.listener(|this, _: &FindPrevMatch, _, cx| {
                let q = this.find.update(cx, |f, _| {
                    f.record(false);
                    f.query()
                });
                this.goto_match(&q, Step::Prev, false, cx)
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                let Some((vertical, i)) = this.divider_drag else {
                    return;
                };
                if ev.pressed_button != Some(MouseButton::Left) {
                    this.divider_drag = None;
                    return;
                }
                let (b, at) = (this.pane_area.get(), ev.position);
                let (pos, size) = match vertical {
                    true => (at.x - b.origin.x, b.size.width),
                    false => (at.y - b.origin.y, b.size.height),
                };
                if size > px(0.) {
                    this.panes.drag(vertical, i, pos / size, size / px(1.));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.divider_drag = None),
            )
            .flex_col()
            .children(self.render_menubar(self.distraction_free, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(self.sidebar_shown(), |d| d.child(self.render_side(cx)))
                    .child(self.render_main(window, cx)),
            )
            .children(self.render_palette(cx))
            .children(self.render_file_palette(cx))
            .children(self.render_tab_menu(cx))
    }
}

impl Workspace {
    /// The sidebar, under the OPEN FILES section if `show_open_files` is on.
    fn render_side(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if !crate::settings::get(cx).show_open_files {
            return self.sidebar.clone().into_any_element();
        }
        let groups: Vec<_> = (self.panes.items().iter())
            .map(|tabs| {
                let list = (tabs.items().iter())
                    .map(|e| crate::open_files::Tab {
                        id: e.clone(),
                        title: e.read(cx).file_name(),
                        dirty: e.read(cx).is_dirty(),
                    })
                    .collect();
                (list, tabs.active())
            })
            .collect();
        let entries = crate::open_files::entries(&groups, self.panes.focused());
        let (open, close) = (cx.entity().downgrade(), cx.entity().downgrade());
        crate::open_files::column(
            self.sidebar.clone(),
            entries,
            move |ed: &Entity<Editor>, window, cx| {
                open.update(cx, |this, cx| {
                    if let Some((p, i)) = this.find(|e| e == ed) {
                        if let Some(t) = this.panes.get_mut(p) {
                            t.select_only(i);
                        }
                        this.activate_in(p, i, window, cx);
                    }
                })
                .ok();
            },
            move |ed, window, cx| {
                close
                    .update(cx, |this, cx| {
                        if let Some((p, i)) = this.find(|e| e == ed) {
                            this.close_tab(p, i, window, cx);
                        }
                    })
                    .ok();
            },
        )
    }

    /// The panes with the panels under them.
    fn render_main(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child({
                let area = self.pane_area.clone();
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        canvas(move |b, _, _| area.set(b), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .children(self.render_panes(window, cx))
            })
            .when(self.show_build, |d| d.child(self.build.clone()))
            .when(self.show_console, |d| d.child(self.console.clone()))
            .when(self.show_find, |d| d.child(self.find.clone()))
    }
}

/// Only plain typed text is taken, for the picker query.
// shortcut: IME compositions and caret placement in the query are ignored; give the query a real
// text field when it needs editing beyond type and backspace.
impl EntityInputHandler for Workspace {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Goto Line takes only digits and the ':' before a column; a context menu takes no text.
        let kind = self.palette.as_ref().map(|p| &p.kind);
        if matches!(kind, Some(PickerKind::Menu(..))) {
            return;
        }
        let line = matches!(kind, Some(PickerKind::Line(_)));
        let text: String = text
            .chars()
            .filter(|c| !c.is_control() && (!line || c.is_ascii_digit() || *c == ':'))
            .collect();
        self.edit_query(cx, |q| q.push_str(&text));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

// ---- projects ----
impl Workspace {
    /// Close an open picker, putting back what it previewed.
    fn leave_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.restore_origin(cx);
            self.close_palette(window, cx);
        }
    }

    /// The open project's file, if it has been saved.
    fn project_path(&self) -> Option<&Path> {
        self.project
            .as_ref()
            .map(|p| p.path.as_path())
            .filter(|p| !p.as_os_str().is_empty())
    }

    /// Put the project's settings over the user's (or take them off without a project).
    /// Returns what went wrong, as a status suffix.
    fn apply_project_settings(&mut self, cx: &mut Context<Self>) -> String {
        let o = self.project.as_ref().map(Project::overrides);
        crate::settings::set_overrides(cx.entity_id(), o, cx)
            .map_or_else(String::new, |e| format!("; {e}"))
    }

    /// Open the project file `path`: its folders replace the window's; open tabs stay.
    fn open_project(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let path = std::path::absolute(&path).unwrap_or(path);
        match crate::project::load(&path) {
            Ok(p) => {
                crate::recent::update(cx, |r| r.add_project(&path));
                self.project = Some(p);
                self.project_loaded(false, cx);
            }
            Err(e) => self.set_status(format!("Can't open the project: {e}"), cx),
        }
    }

    /// `self.project` was (re)loaded: apply its folders and settings. `keep`: keep the
    /// sidebar's open folders.
    fn project_loaded(&mut self, keep: bool, cx: &mut Context<Self>) {
        let Some(p) = &self.project else { return };
        let first = p
            .roots(&Excludes::default())
            .0
            .first()
            .map(|r| r.path.clone());
        self.root = first.unwrap_or_else(|| p.dir().to_path_buf());
        let mut msg = format!("Project: {} ({} folders)", p.name(), p.folders.len());
        for w in &p.warnings {
            msg += &format!("; {w}");
        }
        msg += &self.apply_project_settings(cx);
        self.folders_changed(keep, cx);
        self.set_status(msg, cx);
    }

    /// Read the project file again after it changed.
    fn reload_project(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.project_path().map(Path::to_path_buf) else {
            return;
        };
        match crate::project::load(&path) {
            Ok(p) => {
                self.project = Some(p);
                self.project_loaded(true, cx);
            }
            Err(e) => self.set_status(format!("Project not reloaded: {e}"), cx),
        }
    }

    /// Saving the project file (Edit Project) applies it.
    fn project_saved(&mut self, ed: &Entity<Editor>, cx: &mut Context<Self>) {
        let (Some(project), Some(saved)) = (self.project_path(), ed.read(cx).path()) else {
            return;
        };
        if canonical(project) == canonical(saved) {
            self.reload_project(cx);
        }
    }

    fn open_project_dialog(
        &mut self,
        _: &OpenProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // shortcut: gpui's file dialog has no type filter; the pick is checked afterwards.
        let paths = dialog(cx, |cx| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Open Project".into()),
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                if !crate::project::is_project_file(&path) {
                    let msg = format!("{} is not a .sublime-project file", path.display());
                    return this.set_status(msg, cx);
                }
                this.leave_palette(window, cx);
                this.open_project(path, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Write the window's folders (and an open project's settings) to a new project file and
    /// open it.
    fn save_project_as(&mut self, _: &SaveProjectAs, window: &mut Window, cx: &mut Context<Self>) {
        let folders: Vec<PathBuf> = self.roots(cx).0.into_iter().map(|r| r.path).collect();
        let dir = self
            .project_path()
            .and_then(Path::parent)
            .map_or_else(|| self.root.clone(), Path::to_path_buf);
        let name = match self.project.as_ref().map(Project::name) {
            Some(n) if !n.is_empty() => n,
            _ => crate::project::folder_name(&self.root),
        };
        let file = format!("{name}.sublime-project");
        let rx = dialog(cx, |cx| cx.prompt_for_new_path(&dir, Some(&file)));
        let from = self.project.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut path))) = rx.await else {
                return;
            };
            if !crate::project::is_project_file(&path) {
                let mut name = path.file_name().unwrap_or_default().to_os_string();
                name.push(".sublime-project");
                path.set_file_name(name);
                // The dialog asked before replacing what was picked, not this name.
                if path.exists() {
                    let msg = format!("{} exists: not replaced", path.display());
                    this.update(cx, |this, cx| this.set_status(msg, cx)).ok();
                    return;
                }
            }
            let text = crate::project::new_text(&path, &folders, from.as_ref());
            let written = std::fs::write(&path, text);
            this.update(cx, |this, cx| match written {
                Ok(()) => this.open_project(path, cx),
                Err(e) => this.set_status(format!("Can't write {}: {e}", path.display()), cx),
            })
            .ok();
        })
        .detach();
    }

    fn edit_project(&mut self, _: &EditProject, window: &mut Window, cx: &mut Context<Self>) {
        match self.project_path().map(Path::to_path_buf) {
            Some(p) => self.open_path(p, window, cx),
            None => {
                let msg = "No saved project: Project: Save Project As... writes one".into();
                self.set_status(msg, cx)
            }
        }
    }

    /// Leave the project: its settings come off; the first folder stays open.
    fn close_project(&mut self, _: &CloseProject, _: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.project.take() else {
            return self.set_status("No project is open".into(), cx);
        };
        let err = self.apply_project_settings(cx);
        self.folders_changed(false, cx);
        self.set_status(format!("Closed project {}{err}", p.name()), cx);
    }

    /// A picker of the recent projects; a missing one is reported when picked.
    fn switch_project(&mut self, _: &SwitchProject, window: &mut Window, cx: &mut Context<Self>) {
        let paths = crate::recent::get(cx).projects;
        if paths.is_empty() {
            return self.set_status("No recent projects".into(), cx);
        }
        let labels = paths.iter().map(|p| p.display().to_string()).collect();
        let cmds = paths
            .into_iter()
            .map(|p| {
                (
                    Box::new(OpenRecentProject(p)) as Box<dyn Action>,
                    String::new(),
                )
            })
            .collect();
        let palette = Palette {
            picker: Picker::new(labels),
            kind: PickerKind::Commands(cmds),
            origin: None,
            anything: false,
            head: String::new(),
        };
        self.show_palette(palette, window, cx);
    }

    /// Add a folder to the project file, or to the window's folders if no project is saved.
    fn add_folder_to_project(
        &mut self,
        _: &AddFolderToProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = dialog(cx, |cx| {
            cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Add Folder".into()),
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            this.update(cx, |this, cx| this.add_folder(dir, cx)).ok();
        })
        .detach();
    }

    fn add_folder(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if let Some(path) = self.project_path().map(Path::to_path_buf) {
            // Writing the file under a dirty tab of it would lose one change or the other.
            let want = canonical(&path);
            let open_dirty = self.find(|e| {
                let e = e.read(cx);
                e.is_dirty() && e.path().is_some_and(|q| canonical(q) == want)
            });
            if open_dirty.is_some() {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                return self.set_status(format!("Save or close {name} first"), cx);
            }
            // Only a missing file starts afresh: an unreadable one must not be overwritten.
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(e) => return self.set_status(format!("Folder not added: {e}"), cx),
            };
            let written = crate::project::with_folder(&text, &path, &dir)
                .and_then(|t| std::fs::write(&path, t).map_err(|e| e.to_string()));
            return match written {
                Ok(()) => self.reload_project(cx),
                Err(e) => self.set_status(format!("Folder not added: {e}"), cx),
            };
        }
        match &mut self.project {
            Some(p) => p.folders.push(crate::project::Folder {
                path: dir.display().to_string(),
                ..Default::default()
            }),
            None => self.project = Some(Project::unsaved(&[self.root.clone(), dir.clone()])),
        }
        self.folders_changed(true, cx);
        self.set_status(format!("Added {}", dir.display()), cx);
    }
}

// ---- find in files ----
impl Workspace {
    /// Open the Find in Files picker, searching for a single-line selection right away.
    fn find_in_files(&mut self, _: &FindInFiles, window: &mut Window, cx: &mut Context<Self>) {
        let roots = self.roots(cx);
        self.find_in(self.root.clone(), roots, window, cx);
    }

    /// Find in Files in `roots`; `dir` names it in the prompt.
    fn find_in(&mut self, dir: PathBuf, roots: Roots, window: &mut Window, cx: &mut Context<Self>) {
        self.fif_root = dir;
        self.fif_roots = roots;
        let text = self.active_editor().read(cx).buffer().selected_text();
        let palette = Palette {
            picker: Picker::fixed(vec![]),
            kind: PickerKind::FindInFiles(vec![], false),
            origin: None,
            anything: false,
            head: String::new(),
        };
        self.show_palette(palette, window, cx);
        let text = if text.contains('\n') { "" } else { &text };
        self.find_in_files_query(text.into(), cx);
        if let Some(p) = &mut self.palette {
            p.picker.replace = !text.is_empty();
        }
    }

    /// Set the query and search for it off the UI thread, superseding any running search.
    fn find_in_files_query(&mut self, text: String, cx: &mut Context<Self>) {
        let n = self.fif.next();
        let Some(p) = &mut self.palette else { return };
        p.picker.set_query(&text);
        cx.notify();
        let q = Query {
            text,
            regex: false,
            case_sensitive: false,
            whole_word: false,
        };
        let Ok(re) = search::compile(&q) else {
            p.picker = Picker::fixed(vec![]);
            p.kind = PickerKind::FindInFiles(vec![], false);
            return;
        };
        let (root, generation) = (self.fif_roots.clone(), self.fif.clone());
        let found =
            cx.background_spawn(async move { findinfiles::search(&root, &re, &generation, n) });
        cx.spawn(async move |this, cx| {
            let Some((hits, capped)) = found.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(p) = &mut this.palette
                    && matches!(p.kind, PickerKind::FindInFiles(..))
                    && this.fif.is_current(n)
                {
                    let replace = p.picker.replace;
                    p.picker = Picker::fixed(hits.iter().map(Hit::label).collect());
                    p.picker.set_query(&q.text);
                    p.picker.replace = replace;
                    p.kind = PickerKind::FindInFiles(hits, capped);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Open the hit's file and select the match, unless the file could not be opened.
    fn open_hit(&mut self, hit: &Hit, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.fif_roots.resolve(&hit.path);
        self.open_path(path.clone(), window, cx);
        let ed = self.active_editor().clone();
        let want = canonical(&path);
        if ed.read(cx).path().is_none_or(|p| canonical(p) != want) {
            return;
        }
        ed.update(cx, |ed, cx| {
            ed.jump(cx, |b| {
                b.set_selection(Selection {
                    anchor: b.goto_target(hit.line, Some(hit.col)),
                    head: b.goto_target(hit.line, Some(hit.col + hit.len)),
                })
            })
        });
    }
}

// ---- sidebar file operations, window modes ----

/// An entry of the sidebar's context menu.
#[derive(Clone, Copy)]
enum MenuItem {
    NewFile,
    NewFolder,
    Rename,
    Delete,
    CopyPath,
    Reveal,
    FindInFolder,
}

impl MenuItem {
    fn label(self) -> &'static str {
        match self {
            MenuItem::NewFile => "New File",
            MenuItem::NewFolder => "New Folder",
            MenuItem::Rename => "Rename\u{2026}",
            MenuItem::Delete => "Delete",
            MenuItem::CopyPath => "Copy Path",
            MenuItem::Reveal => "Reveal in Explorer",
            MenuItem::FindInFolder => "Find in Folder\u{2026}",
        }
    }
}

/// What a name typed at the bottom of the window is for.
#[derive(Clone, Copy, PartialEq)]
enum NameOp {
    NewFile,
    NewFolder,
    Rename,
}

impl NameOp {
    fn prompt(self) -> &'static str {
        match self {
            NameOp::NewFile => "File Name:",
            NameOp::NewFolder => "Folder Name:",
            NameOp::Rename => "New Name:",
        }
    }

    /// The folder the name is in: a folder target's own, or its parent for a file or a rename.
    fn dir(self, t: &Target) -> PathBuf {
        if t.is_dir && self != NameOp::Rename {
            t.path.clone()
        } else {
            t.path.parent().map_or_else(PathBuf::new, Path::to_path_buf)
        }
    }

    /// Where the typed `name` puts the entry, or why it is refused.
    fn target(self, t: &Target, name: &str) -> Result<PathBuf, String> {
        let renaming = (self == NameOp::Rename).then_some(t.path.as_path());
        files::validate_name(name, &self.dir(t), renaming)
    }
}

fn name_of(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

impl Workspace {
    /// The sidebar is drawn (it is on, and distraction-free mode is off).
    fn sidebar_shown(&self) -> bool {
        self.show_sidebar && !self.distraction_free
    }

    /// Distraction-free mode's text column: about 100 columns plus the gutter.
    fn text_column(&self, window: &Window, cx: &Context<Self>) -> Option<f32> {
        if !self.distraction_free {
            return None;
        }
        let s = crate::settings::get(cx);
        let ts = window.text_system();
        let em = ts
            .em_width(
                ts.resolve_font(&gpui::font(s.font_family.clone())),
                px(s.font_size),
            )
            .map_or(s.font_size * 0.6, |w| w / px(1.));
        Some(em * 108.)
    }

    fn toggle_distraction_free(
        &mut self,
        _: &ToggleDistractionFree,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.distraction_free = !self.distraction_free;
        let bare = self.distraction_free;
        for ed in self.all_editors() {
            ed.update(cx, |ed, cx| {
                ed.bare = bare;
                cx.notify();
            });
        }
        if bare && self.sidebar.focus_handle(cx).contains_focused(window, cx) {
            window.focus(&self.active_editor().focus_handle(cx), cx);
        }
        cx.notify();
    }

    fn all_editors(&self) -> Vec<Entity<Editor>> {
        (0..self.panes.len())
            .filter_map(|p| self.panes.get(p))
            .flat_map(|t| t.items().iter().cloned())
            .collect()
    }

    /// Open editors on `from` or a file under it, with where each goes if `from` becomes `to`.
    /// Call before `from` changes on disk: its canonical form is gone afterwards.
    fn tabs_under(
        &self,
        from: &Path,
        to: &Path,
        cx: &Context<Self>,
    ) -> Vec<(Entity<Editor>, PathBuf)> {
        let canon = canonical(from);
        self.all_editors()
            .into_iter()
            .filter_map(|ed| {
                let p = ed.read(cx).path()?;
                let new = files::retarget(p, from, to)
                    .or_else(|| files::retarget(&canonical(p), &canon, to))?;
                Some((ed, new))
            })
            .collect()
    }

    fn show_menu(
        &mut self,
        t: Target,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use MenuItem::*;
        let mut items = vec![NewFile, NewFolder];
        if !t.is_root {
            items.extend([Rename, Delete]);
        }
        items.extend([CopyPath, Reveal]);
        if t.is_dir {
            items.push(FindInFolder);
        }
        let palette = Palette {
            picker: Picker::new(items.iter().map(|i| i.label().to_string()).collect()),
            kind: PickerKind::Menu(t, at, items),
            origin: None,
            anything: false,
            head: String::new(),
        };
        self.show_palette(palette, window, cx);
    }

    fn confirm_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.take_palette() else { return };
        self.close_palette(window, cx);
        let (PickerKind::Menu(t, _, items), Some(i)) = (p.kind, p.picker.confirm()) else {
            return;
        };
        match items[i] {
            MenuItem::NewFile => self.ask_name(NameOp::NewFile, t, window, cx),
            MenuItem::NewFolder => self.ask_name(NameOp::NewFolder, t, window, cx),
            MenuItem::Rename => self.ask_name(NameOp::Rename, t, window, cx),
            MenuItem::Delete => self.ask_delete(t.path, window, cx),
            MenuItem::CopyPath => {
                let text = std::path::absolute(&t.path)
                    .unwrap_or(t.path)
                    .display()
                    .to_string();
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
                self.set_status(format!("Copied {text}"), cx);
            }
            MenuItem::Reveal => reveal_in_explorer(&t.path),
            MenuItem::FindInFolder => {
                // The folder's own patterns when it is a project root, else the settings'.
                let all = self.roots(cx);
                let ex = all
                    .0
                    .iter()
                    .filter(|r| t.path.starts_with(&r.path))
                    .max_by_key(|r| r.path.as_os_str().len())
                    .map_or_else(
                        || Excludes::from_settings(crate::settings::get(cx)),
                        |r| r.excludes.clone(),
                    );
                let roots = Roots::single(t.path.clone(), ex);
                self.find_in(t.path, roots, window, cx)
            }
        }
    }

    /// Ask for a name at the bottom of the window; Rename starts from the current one, selected.
    fn ask_name(&mut self, op: NameOp, t: Target, window: &mut Window, cx: &mut Context<Self>) {
        let mut picker = Picker::fixed(vec![]);
        if op == NameOp::Rename {
            picker.set_query(&name_of(&t.path)); // edited from its end
        }
        let palette = Palette {
            picker,
            kind: PickerKind::Name(op, t),
            origin: None,
            anything: false,
            head: String::new(),
        };
        self.show_palette(palette, window, cx);
    }

    /// Enter in the name prompt: do it, or stay open while the name is refused.
    fn confirm_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Palette {
            kind: PickerKind::Name(op, t),
            picker,
            ..
        }) = &self.palette
        else {
            return;
        };
        let (op, t) = (*op, t.clone());
        let Ok(to) = op.target(&t, picker.query()) else {
            return; // the prompt shows why
        };
        self.close_palette(window, cx);
        let moved = if op == NameOp::Rename {
            self.tabs_under(&t.path, &to, cx)
        } else {
            vec![]
        };
        let done = match op {
            NameOp::NewFile => files::create_file(&to),
            NameOp::NewFolder => files::create_dir(&to),
            NameOp::Rename => std::fs::rename(&t.path, &to),
        };
        if let Err(e) = done {
            let what = if op == NameOp::Rename {
                "rename to"
            } else {
                "create"
            };
            return self.set_status(format!("Could not {what} {}: {e}", to.display()), cx);
        }
        match op {
            NameOp::NewFile => {
                self.sidebar.update(cx, |s, cx| s.refresh(cx));
                self.open_path(to, window, cx);
            }
            NameOp::NewFolder => self.sidebar.update(cx, |s, cx| {
                s.refresh(cx);
                s.reveal(&to, true, cx);
            }),
            NameOp::Rename => {
                // The buffers keep their text and unsaved state; only the path moves.
                for (ed, new) in moved {
                    ed.update(cx, |ed, cx| ed.act(cx, |b| b.path = Some(new)));
                }
                // Other windows on the same folder: their tabs must follow too, or saving one
                // would quietly write the old name again.
                let me = cx.entity_id();
                let others: Vec<Entity<Editor>> = crate::all_workspaces(cx)
                    .into_iter()
                    .filter(|w| w.entity_id() != me)
                    .flat_map(|w| w.read(cx).all_editors())
                    .collect();
                for ed in others {
                    let new = ed
                        .read(cx)
                        .path()
                        .and_then(|p| files::retarget(p, &t.path, &to));
                    if let Some(new) = new {
                        ed.update(cx, |ed, cx| ed.act(cx, |b| b.path = Some(new)));
                    }
                }
                for (p, _) in &mut self.closed {
                    if let Some(new) = files::retarget(p, &t.path, &to) {
                        *p = new;
                    }
                }
                self.sidebar.update(cx, |s, cx| s.renamed(&t.path, &to, cx));
            }
        }
    }

    /// Delete after a confirm. Tabs of deleted files close unless they have unsaved changes:
    /// those stay open on their path, and saving writes the file again.
    fn ask_delete(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let how = if cfg!(windows) {
            "It goes to the Recycle Bin."
        } else {
            "It is deleted permanently: this cannot be undone."
        };
        let detail = format!("{how} Open tabs with unsaved changes stay open.");
        let msg = format!("Delete {}?", name_of(&path));
        // Through `ask`: a blur save now would close a tab the dialog says stays open.
        let answer = ask(&msg, Some(&detail), &["Delete", "Cancel"], window, cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update_in(cx, |this, window, cx| this.delete_now(&path, window, cx))
                .ok();
        })
        .detach();
    }

    fn delete_now(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = self.tabs_under(path, path, cx);
        if let Err(e) = files::trash(path) {
            return self.set_status(format!("Could not delete {}: {e}", path.display()), cx);
        }
        let mut kept = 0;
        for (ed, _) in tabs {
            if ed.read(cx).is_dirty() {
                kept += 1;
            } else {
                self.remove(&ed, window, cx);
            }
        }
        self.sidebar.update(cx, |s, cx| s.refresh_after_delete(cx));
        if kept > 0 {
            self.set_status(
                format!("Deleted; {kept} tab(s) with unsaved changes kept open"),
                cx,
            );
        }
    }

    /// The context menu at its click position, or the name prompt at the bottom.
    fn render_file_palette(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let p = self.palette.as_ref()?;
        match &p.kind {
            PickerKind::Menu(_, at, _) => {
                let sel = p.picker.selected();
                let rows = p.picker.matches().iter().enumerate().map(|(n, (i, _))| {
                    div()
                        .px_2()
                        .when(n == sel, |d| d.bg(ui(|u| u.selection)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                // the frame would focus the closed menu's handle afterwards
                                window.prevent_default();
                                if let Some(p) = &mut this.palette {
                                    p.picker.select(n);
                                }
                                this.confirm_menu(window, cx);
                            }),
                        )
                        .child(p.picker.item(*i).to_string())
                });
                let rows = rows.collect::<Vec<_>>();
                let menu = self
                    .picker_frame(cx)
                    .min_w(px(200.))
                    .on_mouse_down_out(
                        cx.listener(|this, _, window, cx| this.close_palette(window, cx)),
                    )
                    .children(rows);
                Some(
                    gpui::anchored()
                        .position(*at)
                        .snap_to_window()
                        .child(menu)
                        .into_any_element(),
                )
            }
            PickerKind::Name(op, t) => {
                let name = p.picker.query();
                let error = (!name.is_empty())
                    .then(|| op.target(t, name).err())
                    .flatten();
                let field = if p.picker.replace {
                    div().bg(ui(|u| u.selection)).child(name.to_string())
                } else {
                    div().child(format!("{name}\u{2502}"))
                };
                let bar = self
                    .picker_frame(cx)
                    .w_full()
                    .rounded_none()
                    .flex()
                    .gap_2()
                    .child(div().text_color(ui(|u| u.dim)).child(op.prompt()))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .px_2()
                            .bg(themed(|s| s.background, BG))
                            .child(field)
                            .child(self.query_input(cx)),
                    )
                    .children(error.map(|e| div().text_color(rgb(0xe06c75)).child(e)));
                Some(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .child(bar)
                        .into_any_element(),
                )
            }
            _ => None,
        }
    }
}

/// Opens Explorer with `path` selected.
fn reveal_in_explorer(path: &Path) {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut cmd = std::process::Command::new("explorer");
    #[cfg(windows)]
    std::os::windows::process::CommandExt::raw_arg(
        &mut cmd,
        format!("/select,\"{}\"", path.display()),
    );
    #[cfg(not(windows))]
    cmd.arg(&path);
    // explorer's exit code is 1 even when it worked
    let _ = cmd.spawn();
}

// ---- build systems ----
impl Workspace {
    /// Ctrl+B: save the active file if needed, then run its build (the one last picked in
    /// Build With... if it applies, else the first).
    fn build(&mut self, _: &crate::build::Build, window: &mut Window, cx: &mut Context<Self>) {
        self.with_build_systems(window, cx, |this, path, systems, _, cx| {
            let i = this
                .build_choice
                .as_ref()
                .and_then(|c| systems.iter().position(|s| &s.name == c))
                .unwrap_or(0);
            this.run_build(&path, &systems[i], cx);
        });
    }

    /// Ctrl+Shift+B: pick one of the active file's build systems.
    fn build_with(
        &mut self,
        _: &crate::build::BuildWith,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_build_systems(window, cx, |this, path, systems, window, cx| {
            let palette = Palette {
                picker: Picker::new(systems.iter().map(|s| s.name.clone()).collect()),
                kind: PickerKind::Build(path, systems),
                origin: None,
                anything: false,
                head: String::new(),
            };
            this.show_palette(palette, window, cx);
        });
    }

    /// Save the active file if it has changes, then call `f` with its path and build systems.
    /// Deferred, so the save isn't dispatched from inside another action's dispatch.
    fn with_build_systems(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, PathBuf, Vec<BuildSystem>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        cx.defer_in(window, move |this, window, cx| {
            let ed = this.active_editor().clone();
            if ed.read(cx).path().is_none() {
                return this.set_status("Save the file before building".into(), cx);
            }
            if ed.read(cx).is_dirty() {
                ed.focus_handle(cx)
                    .dispatch_action(&crate::editor::Save, window, cx);
                if ed.read(cx).is_dirty() {
                    return this.set_status("Not built: the file could not be saved".into(), cx);
                }
            }
            let Some(path) = ed.read(cx).path().map(crate::build::absolute) else {
                return;
            };
            let user = &crate::settings::get(cx).build_systems;
            let cargo = crate::build::find_cargo_root(&path);
            let systems = crate::build::systems_for(&path, cargo.as_deref(), user);
            if systems.is_empty() {
                let ext = path.extension().map(|e| e.to_string_lossy().into_owned());
                let msg = match ext {
                    Some(e) => format!("No build system for .{e} files"),
                    None => "No build system for this file".into(),
                };
                return this.set_status(msg, cx);
            }
            f(this, path, systems, window, cx);
        });
    }

    fn run_build(&mut self, path: &Path, system: &BuildSystem, cx: &mut Context<Self>) {
        let vars = crate::build::Vars::new(path, &self.root);
        self.build.update(cx, |b, cx| b.run(system, &vars, cx));
        self.show_build = true;
        self.set_status(format!("Building: {}", system.name), cx);
        cx.notify();
    }

    /// F4 / Shift+F4: go to the next or previous error in the build output.
    fn step_result(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        match self.build.update(cx, |b, cx| b.step_error(forward, cx)) {
            Some(t) => {
                self.show_build = true;
                self.jump_to(t, window, cx);
            }
            None => self.set_status("No build errors".into(), cx),
        }
    }

    /// Open `t`'s file and put the caret on its line and column.
    fn jump_to(&mut self, t: crate::build::Target, window: &mut Window, cx: &mut Context<Self>) {
        self.open_path(t.path.clone(), window, cx);
        let ed = self.active_editor().clone();
        if ed
            .read(cx)
            .path()
            .is_none_or(|p| canonical(p) != canonical(&t.path))
        {
            return;
        }
        window.focus(&ed.focus_handle(cx), cx);
        ed.update(cx, |ed, cx| {
            ed.jump(cx, |b| {
                b.set_selection(Selection::caret(b.goto_target(t.line, t.col)))
            })
        });
    }

    /// Open what a command line named (absolute paths). Folders become the window's, or with
    /// `add` join them; files open at their 1-based line and column (a missing one as a new
    /// file); `stdin` goes in a new tab. Returns the tabs it opened, for `--wait`.
    pub fn open_request(
        &mut self,
        folders: Vec<PathBuf>,
        add: bool,
        files: Vec<crate::cli::Location>,
        stdin: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Entity<Editor>> {
        let mut folders = folders.into_iter();
        if !add && let Some(dir) = folders.next() {
            self.set_root(dir, window, cx);
        }
        for dir in folders {
            self.add_folder(dir, cx);
        }
        let mut opened = vec![];
        for f in files {
            let path = f.path;
            if crate::project::is_project_file(&path) && path.is_file() {
                self.open_project(path, cx);
                continue;
            }
            let want = canonical(&path);
            let is_open = |this: &Self, cx: &gpui::App| {
                this.find(|e| e.read(cx).path().is_some_and(|p| canonical(p) == want))
            };
            if is_open(self, cx).is_none() && !path.exists() {
                let ed = cx.new(|cx| Editor::new(Some(path), cx));
                self.add(ed.clone(), window, cx);
                crate::plugin_glue::opened(&ed, cx);
            } else if let Some(line) = f.line {
                let col = f.col.map(|c| c.saturating_sub(1));
                let line = line.saturating_sub(1);
                self.jump_to(crate::build::Target { path, line, col }, window, cx);
            } else {
                self.open_path(path, window, cx);
            }
            if let Some((p, i)) = is_open(self, cx) {
                opened.extend(self.panes.get(p).and_then(|t| t.items().get(i)).cloned());
            }
        }
        if let Some(text) = stdin {
            let ed = cx.new(|cx| Editor::with_buffer(Buffer::from_str(&text), cx));
            self.add(ed.clone(), window, cx);
            opened.push(ed);
        }
        opened
    }

    /// Whether `ed` is one of this window's tabs.
    pub(crate) fn holds(&self, ed: &Entity<Editor>) -> bool {
        self.find(|e| e == ed).is_some()
    }
}

// ---- project symbols, goto definition, jump history ----
impl Workspace {
    /// Index the root's files in the background, dropping any walk of an older root.
    /// Start indexing the root if nothing has yet: Goto Symbol in Project and Goto Definition.
    fn ensure_index(&mut self, cx: &mut Context<Self>) {
        if !self.index_started {
            self.reindex(cx);
        }
    }

    fn reindex(&mut self, cx: &mut Context<Self>) {
        self.index_started = true;
        let n = self.index_gen.next();
        self.index = None;
        self.index_stale.clear();
        self.index_roots = self.roots(cx);
        let (roots, generation) = (self.index_roots.clone(), self.index_gen.clone());
        let built = cx.background_spawn(async move { Index::build(&roots, &generation, n) });
        cx.spawn(async move |this, cx| {
            let Some(mut ix) = built.await else { return };
            this.update(cx, |this, cx| {
                if !this.index_gen.is_current(n) {
                    return;
                }
                // The walk may have read these before they were saved.
                for rel in this.index_stale.drain(..) {
                    let path = this.index_roots.resolve(&rel);
                    let text = std::fs::read_to_string(path).unwrap_or_default();
                    ix.replace_file(&rel, &text);
                }
                // Goto Symbol in Project opened during the walk: fill it now.
                if let Some(p) = &mut this.palette
                    && matches!(&p.kind, PickerKind::ProjectSymbols(e) if e.is_empty())
                {
                    let query = p.picker.query().to_string();
                    p.picker = Picker::new(ix.entries.iter().map(|e| e.name.clone()).collect());
                    p.picker.set_query(&query);
                    p.kind = PickerKind::ProjectSymbols(ix.entries.clone());
                }
                this.index = Some(ix);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// `ed`'s file was written (or renamed, or reloaded): index its text if it is under the root.
    fn index_saved(&mut self, ed: &Entity<Editor>, cx: &mut Context<Self>) {
        if !self.index_started {
            return; // the first use reads the file anyway
        }
        let ed = ed.read(cx);
        let Some(path) = ed.path() else { return };
        let Some(rel) = self.index_roots.label_of(path) else {
            return;
        };
        // The walk's limits: only files with symbols, none over its size cap.
        let ext = Path::new(&rel).extension().unwrap_or_default();
        let rope = ed.buffer().rope().clone();
        if !crate::symbols::supported(&ext.to_string_lossy())
            || rope.len_bytes() as u64 > crate::index::MAX_FILE
        {
            return;
        }
        if self.index.is_none() {
            self.index_stale.push(rel);
            return;
        }
        // Scan off the UI thread; drop the result if the folders changed meanwhile.
        let roots = self.index_roots.clone();
        let entries = cx.background_spawn({
            let rel = rel.clone();
            async move { crate::index::file_entries(&rel, &rope.to_string()) }
        });
        cx.spawn(async move |this, cx| {
            let entries = entries.await;
            this.update(cx, |this, _| {
                if this.index_roots == roots
                    && let Some(ix) = &mut this.index
                {
                    ix.replace_entries(&rel, entries);
                }
            })
            .ok();
        })
        .detach();
    }

    fn goto_symbol_in_project(
        &mut self,
        _: &GotoSymbolInProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_index(cx);
        let entries = self.index.as_ref().map_or(vec![], |ix| ix.entries.clone());
        self.show_project_symbols(entries, window, cx);
    }

    fn show_project_symbols(
        &mut self,
        entries: Vec<Entry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let palette = Palette {
            picker: Picker::new(entries.iter().map(|e| e.name.clone()).collect()),
            kind: PickerKind::ProjectSymbols(entries),
            origin: None,
            anything: false,
            head: String::new(),
        };
        self.show_palette(palette, window, cx);
    }

    /// F12: ask the file's language server, if it has one; if it knows no answer, fall back to
    /// the symbol index.
    fn goto_definition(&mut self, _: &GotoDefinition, window: &mut Window, cx: &mut Context<Self>) {
        let ed = self.active_editor().clone();
        let (rope, version, head) = {
            let b = ed.read(cx).buffer();
            (b.rope().clone(), b.version(), b.sel.head)
        };
        let id = ed.entity_id();
        let method = "textDocument/definition";
        let Some(rx) = crate::lsp::ask(id, &rope, version, head, method, cx) else {
            return self.goto_symbol_definition(window, cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let target = rx.await.ok().and_then(|v| crate::lsp::first_location(&v));
            this.update_in(cx, |ws, window, cx| {
                let ed = ws.active_editor().clone();
                let b = ed.read(cx).buffer();
                if ed.entity_id() != id || (b.version(), b.sel.head) != (version, head) {
                    return; // the user moved on
                }
                let Some((path, pos)) = target else {
                    return ws.goto_symbol_definition(window, cx);
                };
                let here = ws.here(cx);
                ws.jumps.push(here);
                ws.open_path(path.clone(), window, cx);
                let ed = ws.active_editor().clone();
                if ed
                    .read(cx)
                    .path()
                    .is_some_and(|p| canonical(p) == canonical(&path))
                {
                    ed.update(cx, |ed, cx| {
                        ed.jump(cx, |b| {
                            let at = crate::lsp::from_lsp(b.rope(), pos);
                            b.set_selection(Selection::caret(at))
                        })
                    });
                }
            })
            .ok();
        })
        .detach();
    }

    /// LSP: Show Diagnostics Panel: the file's diagnostics in a picker; picking one jumps there.
    fn show_diagnostics(
        &mut self,
        _: &crate::lsp::ShowDiagnosticsPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = crate::lsp::diagnostics_list(self.active_editor().read(cx));
        if list.is_empty() {
            return self.set_status("No diagnostics".into(), cx);
        }
        self.restore_origin(cx);
        let p = self.symbols_palette(list, false, cx);
        self.show_palette(p, window, cx);
        self.preview(cx);
    }

    /// The definition of the word at the caret, in this file first, then in the project.
    fn goto_symbol_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_index(cx);
        let word = match self.caret_word("Goto Definition", cx) {
            Ok(word) => word,
            Err(e) => return self.set_status(e, cx),
        };
        let mut local = self.buffer_symbols(cx);
        local.retain(|s| symbols::ident(&s.name) == Some(&*word));
        if let [s] = &local[..] {
            let (here, line) = (self.here(cx), s.line);
            self.jumps.push(here);
            self.active_editor().update(cx, |ed, cx| {
                ed.jump(cx, |b| {
                    b.set_selection(Selection::caret(b.goto_target(line, None)))
                })
            });
            return;
        }
        if !local.is_empty() {
            self.restore_origin(cx);
            let p = self.symbols_palette(local, false, cx);
            self.show_palette(p, window, cx);
            return self.preview(cx);
        }
        let found: Vec<Entry> = self
            .index
            .as_ref()
            .map_or(vec![], |ix| ix.exact(&word).into_iter().cloned().collect());
        match &found[..] {
            [] if self.index.is_none() => self.set_status(
                format!("No definition found for `{word}` (still indexing)"),
                cx,
            ),
            [] => self.set_status(format!("No definition found for `{word}`"), cx),
            [e] => {
                let here = self.here(cx);
                self.jumps.push(here);
                self.open_entry(e, window, cx);
            }
            _ => self.show_project_symbols(found, window, cx),
        }
    }

    /// A single-line selection, else the identifier at the caret; at most `hover::MAX_WORD`
    /// chars. The error is the status for command `what`.
    fn caret_word(&self, what: &str, cx: &Context<Self>) -> Result<String, String> {
        let b = self.active_editor().read(cx).buffer();
        let sel = b.selected_text();
        let word = if sel.is_empty() || sel.contains('\n') {
            let (line, col) = b.cursor_pos();
            index::word_at(&b.line_text(line), col)
        } else {
            Some(sel.trim().to_string())
        };
        let too_long = || format!("Selection too long for {what}");
        match word.filter(|w| !w.is_empty()) {
            None => Err("No word at the caret".into()),
            Some(w) if w.chars().count() > crate::hover::MAX_WORD => Err(too_long()),
            Some(w) => Ok(w),
        }
    }

    /// Shift+F12: whole-word references to the caret's word across the project, in a picker.
    fn goto_reference(
        &mut self,
        _: &crate::hover::GotoReference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A long one-line selection (minified code) would be over the regex size limit.
        let what = "Goto Reference";
        let re = self.caret_word(what, cx).and_then(|w| {
            let re = crate::hover::word_regex(&w)
                .map_err(|_| format!("Selection too long for {what}"))?;
            Ok((w, re))
        });
        let (word, re) = match re {
            Ok(found) => found,
            Err(e) => return self.set_status(e, cx),
        };
        let roots = self.roots(cx);
        let palette = Palette {
            picker: Picker::new(vec![]),
            kind: PickerKind::References(roots.clone(), word, vec![], None),
            origin: None,
            anything: false,
            head: String::new(),
        };
        // After `show_palette`, which stops the scan of a References picker it replaces.
        self.show_palette(palette, window, cx);
        let n = self.refs.next();
        let generation = self.refs.clone();
        let found = cx
            .background_spawn(async move { crate::hover::references(&roots, &re, &generation, n) });
        cx.spawn(async move |this, cx| {
            let Some((hits, cut)) = found.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(p) = &mut this.palette
                    && let PickerKind::References(_, _, list, capped) = &mut p.kind
                    && this.refs.is_current(n)
                {
                    let query = p.picker.query().to_string();
                    p.picker = Picker::new(hits.iter().map(Hit::label).collect());
                    p.picker.set_query(&query);
                    (*list, *capped) = (hits, Some(cut));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Open an index entry's file with the caret on its line, mid-view.
    fn open_entry(&mut self, e: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.index_roots.resolve(&e.path);
        self.open_at(&path, e.line, None, window, cx);
    }

    /// Show `path` with the caret at `line` (and `col`, else the first non-blank); false if the
    /// file could not be opened.
    fn open_at(
        &mut self,
        path: &Path,
        line: usize,
        col: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.open_path(path.to_path_buf(), window, cx);
        let ed = self.active_editor().clone();
        let want = canonical(path);
        if ed.read(cx).path().is_none_or(|p| canonical(p) != want) {
            return false;
        }
        ed.update(cx, |ed, cx| {
            ed.jump(cx, |b| {
                b.set_selection(Selection::caret(b.goto_target(line, col)))
            })
        });
        true
    }

    /// The active editor's caret.
    fn here(&self, cx: &Context<Self>) -> Spot {
        caret_spot(self.active_editor(), cx)
    }

    /// Jump Back (`back`) or Jump Forward through the jump history.
    fn jump_history(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.here(cx);
        let to = if back {
            self.jumps.back(here)
        } else {
            self.jumps.forward(here)
        };
        let Some(to) = to else { return };
        if let Some((p, i)) = self.find(|e| e.entity_id() == to.editor) {
            self.activate_in(p, i, window, cx);
            let ed = self.active_editor().clone();
            ed.update(cx, |ed, cx| {
                ed.jump(cx, |b| {
                    b.set_selection(Selection::caret(b.goto_target(to.line, Some(to.col))))
                })
            });
        } else if !to
            .path
            .as_ref()
            .is_some_and(|p| self.open_at(p, to.line, Some(to.col), window, cx))
        {
            self.set_status("That tab was closed".into(), cx);
        }
    }
}

/// `ed`'s caret, as a jump history entry.
fn caret_spot(ed: &Entity<Editor>, cx: &gpui::App) -> Spot {
    let b = ed.read(cx).buffer();
    let (line, col) = b.cursor_pos();
    spot(ed, b.line_start(line) + col, cx)
}

/// Where char offset `at` of `ed` is, as a jump history entry.
fn spot(ed: &Entity<Editor>, at: usize, cx: &gpui::App) -> Spot {
    let e = ed.read(cx);
    let b = e.buffer();
    let line = b.line_of(at);
    Spot {
        editor: ed.entity_id(),
        path: e.path().map(Path::to_path_buf),
        line,
        col: at - b.line_start(line),
    }
}

/// An editor for a session tab: its unsaved text as a dirty buffer, else the file from disk.
/// None if there is neither or the file can't be read.
/// A session tab's text: its unsaved text, else its file; None if that can't be read.
fn tab_buffer(t: &mut &mut session::Tab) -> Option<Buffer> {
    match (t.text.take(), &t.path) {
        (Some(text), _) => {
            let mut b = Buffer::unsaved(&text, t.path.clone(), t.crlf, t.mtime);
            (b.cr, b.encoding) = (t.cr && !t.crlf, t.encoding);
            Some(b)
        }
        (None, Some(p)) => Buffer::open(p).ok(),
        (None, None) => None,
    }
}

/// `f` of each item, in order, on up to one thread per core.
pub(crate) fn par_map<T: Send, R: Send>(items: &mut [T], f: impl Fn(&mut T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    if items.len() < 2 || threads < 2 {
        return items.iter_mut().map(f).collect();
    }
    let f = &f;
    std::thread::scope(|s| {
        let chunks = items.chunks_mut(items.len().div_ceil(threads));
        let handles: Vec<_> = chunks
            .map(|c| s.spawn(move || c.iter_mut().map(f).collect::<Vec<R>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    })
}

/// The editor for a session tab whose text is `buffer`.
fn restore_tab(t: session::Tab, buffer: Buffer, cx: &mut gpui::App) -> Entity<Editor> {
    let sels = t
        .sels
        .iter()
        .map(|&(anchor, head)| Selection { anchor, head });
    let view = ViewState::from_parts(SavedSelections::new(sels.collect()), t.scroll_y);
    cx.new(|cx| {
        let mut ed = Editor::with_buffer(buffer, cx);
        ed.restore_view(&view, cx);
        ed.restore_layout(&t.folds, t.wrap, t.top, cx);
        // A syntax no longer installed falls back to the one the path picks.
        if let Some(name) = &t.syntax {
            ed.set_syntax(name, cx);
        }
        ed
    })
}

/// Tabs Close Other Tabs (or, `right_only`, Close Tabs to the Right) closes, of `len` with
/// `active` active.
fn others(len: usize, active: usize, right_only: bool) -> impl Iterator<Item = usize> {
    let left = if right_only { 0 } else { active };
    (0..left).chain(active + 1..len)
}

/// Close Unmodified Tabs or Close Deleted Files.
#[derive(Clone, Copy)]
enum Sweep {
    Unmodified,
    Deleted,
}

/// Whether `sweep` closes a tab, `dirty` or not, showing `path`.
/// Only a file known to be missing counts as deleted: an unreachable drive does not.
fn sweeps(sweep: Sweep, dirty: bool, path: Option<&Path>) -> bool {
    match sweep {
        Sweep::Unmodified => !dirty,
        Sweep::Deleted => path.is_some_and(|p| matches!(p.try_exists(), Ok(false))),
    }
}

/// Same file, whatever spelling the path was opened with.
fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

#[derive(Debug, PartialEq)]
enum DiskChange {
    Unchanged,
    Reload,
    /// Changed on disk but the buffer has unsaved edits: leave it alone.
    Warn,
}

/// What to do with an open file whose modified time was `recorded` at open/save and is now
/// `disk` (`None` when it is gone or unreadable).
fn disk_change(recorded: Option<SystemTime>, disk: Option<SystemTime>, dirty: bool) -> DiskChange {
    match (recorded, disk) {
        (Some(r), Some(d)) if r != d && dirty => DiskChange::Warn,
        (Some(r), Some(d)) if r != d => DiskChange::Reload,
        _ => DiskChange::Unchanged,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_emptied_window_closes_only_when_set_and_without_a_folder() {
        use super::closes_when_empty;
        assert!(closes_when_empty(true, 0, false));
        assert!(!closes_when_empty(false, 0, false));
        assert!(!closes_when_empty(true, 1, false));
        assert!(!closes_when_empty(true, 0, true));
    }

    use super::*;
    use std::time::Duration;

    #[test]
    fn others_skips_the_active_tab() {
        let v = |len, active, right| others(len, active, right).collect::<Vec<_>>();
        assert_eq!(v(4, 1, false), [0, 2, 3]);
        assert_eq!(v(4, 1, true), [2, 3]);
        assert_eq!(v(4, 3, true), [] as [usize; 0]);
        assert_eq!(v(1, 0, false), [] as [usize; 0]);
    }

    #[test]
    fn sweeps_take_clean_tabs_or_files_gone_from_disk() {
        use Sweep::*;
        let dir = std::env::temp_dir().join(format!("kiln-sweep-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let here = dir.join("here.txt");
        std::fs::write(&here, "x").unwrap();
        let gone = dir.join("gone.txt");
        assert!(sweeps(Unmodified, false, Some(&here)));
        assert!(sweeps(Unmodified, false, None));
        assert!(!sweeps(Unmodified, true, Some(&here)));
        assert!(sweeps(Deleted, false, Some(&gone)));
        // Unsaved edits to a deleted file still go, after the discard prompt.
        assert!(sweeps(Deleted, true, Some(&gone)));
        assert!(!sweeps(Deleted, false, Some(&here)));
        // Untitled tabs have no file to lose.
        assert!(!sweeps(Deleted, false, None));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn command_labels_use_sublime_wording() {
        assert_eq!(
            command_label("workspace::SideBarCollapseAll"),
            "Side Bar: Collapse All"
        );
        assert_eq!(
            command_label("workspace::CloseOtherTabs"),
            "Close Other Tabs"
        );
        assert_eq!(command_label("workspace::OpenFolder"), "Open Folder");
        assert_eq!(command_label("editor::FoldLevel2"), "Fold Level 2");
        assert_eq!(
            command_label("workspace::CloseUnmodifiedTabs"),
            "Close Unmodified Tabs"
        );
        assert_eq!(
            command_label("workspace::CloseDeletedFiles"),
            "Close Deleted Files"
        );
    }

    #[test]
    fn disk_change_reloads_clean_warns_dirty_ignores_missing() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let later = Some(t + Duration::from_secs(1));
        assert_eq!(disk_change(Some(t), Some(t), false), DiskChange::Unchanged);
        assert_eq!(disk_change(Some(t), later, false), DiskChange::Reload);
        assert_eq!(disk_change(Some(t), later, true), DiskChange::Warn);
        assert_eq!(disk_change(Some(t), None, false), DiskChange::Unchanged);
        assert_eq!(disk_change(None, later, false), DiskChange::Unchanged);
    }
}
