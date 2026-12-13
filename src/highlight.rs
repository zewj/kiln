//! Syntax highlighting with syntect, cached per line. No UI code lives here.
//!
//! A background thread parses the whole file once and publishes the parser state every
//! `CHECKPOINT_LINES` lines. Drawing a line parses on the UI thread from the nearest known
//! state at or above it, so a jump deep into a big file costs at most that many lines once
//! the thread has passed it. The thread also keeps the spans of every line (for the minimap).
//! After an edit, old data below it stays as stale (drawn until replaced), and the re-parse
//! stops as soon as its state matches the old one again in unchanged text.

use crate::buffer::Buffer;
use ropey::Rope;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use syntect::{
    highlighting::{
        Color, HighlightState, Highlighter as Styler, RangedHighlightIterator, Style, Theme,
        ThemeSet, ThemeSettings,
    },
    parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet},
};

/// A run of `len` bytes drawn in one style.
pub type Span = (usize, Style);

/// Parser state at the start of a line.
type State = (ParseState, HighlightState);

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(|| {
    let set = SyntaxSet::load_defaults_newlines();
    crate::timings::mark("syntect SyntaxSet loaded");
    set
});

/// The theme used when settings name none or an unknown one.
pub const DEFAULT_THEME: &str = "base16-ocean.dark";

/// syntect's bundled themes plus the user's `Themes` folder (a user theme replaces a bundled
/// one of the same name), sorted by name, with missing editor colours filled in and the
/// window colours derived.
static THEMES: LazyLock<Vec<(String, Theme, Ui)>> = LazyLock::new(|| {
    let mut all: Vec<(String, Theme)> = ThemeSet::load_defaults().themes.into_iter().collect();
    // Tests see the bundled themes only, whatever the machine's config folder holds.
    #[cfg(not(test))]
    if let Some(dir) = crate::settings::config_dir() {
        let (user, errors) = user_themes(&dir.join("Themes"));
        for e in errors {
            crate::console::log(format!("Theme skipped: {e}"));
        }
        for (name, t) in user {
            all.retain(|(n, _)| !n.eq_ignore_ascii_case(&name));
            all.push((name, t));
        }
    }
    all.sort_by_key(|(n, _)| n.to_lowercase());
    let themes = all
        .into_iter()
        .map(|(name, mut t)| {
            complete_colours(&mut t.settings);
            let ui = derive_ui(&t.settings);
            (name, t, ui)
        })
        .collect();
    crate::timings::mark("themes loaded (bundled + user)");
    themes
});

/// The `.tmTheme` files in `dir`, named by file name, and why each other one failed to load.
fn user_themes(dir: &Path) -> (Vec<(String, Theme)>, Vec<String>) {
    let (mut themes, mut errors) = (vec![], vec![]);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (themes, errors);
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| Some(e.ok()?.path())).collect();
    paths.sort();
    for path in paths {
        let is_theme = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("tmTheme"));
        let Some(name) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|_| is_theme)
        else {
            continue;
        };
        match ThemeSet::get_theme(&path) {
            Ok(t) => themes.push((name.to_string(), t)),
            Err(e) => errors.push(format!("{}: {e}", path.display())),
        }
    }
    (themes, errors)
}

/// Window colours for one scheme, derived from its editor colours the way Sublime's adaptive
/// theme does: the chrome is a shade off the editor background, and text is pushed towards
/// black or white until it reads at 4.5:1 on everything it is drawn on.
#[derive(Debug, Clone, Copy)]
pub struct Ui {
    /// The editor background (active tab).
    pub bg: Color,
    /// Text on any of the backgrounds here.
    pub fg: Color,
    /// Sidebar, inactive tabs, status bar, panels and pickers.
    pub chrome: Color,
    /// The tab strip behind the tabs, a shade beyond `chrome`.
    pub bar: Color,
    /// A hovered row or tab.
    pub hover: Color,
    pub border: Color,
    /// Secondary text: inactive tabs, key hints, placeholders.
    pub dim: Color,
    /// A selected row, opaque.
    pub selection: Color,
    /// Match marks and notices.
    pub accent: Color,
}

const BLACK: Color = Color::BLACK;
const WHITE: Color = Color::WHITE;
/// kiln's accent on dark schemes; light ones get a darker shade of it.
const ACCENT: Color = Color {
    r: 0xe5,
    g: 0xc0,
    b: 0x7b,
    a: 255,
};

/// `a` moved `t` of the way to `b`, opaque.
fn mix(a: Color, b: Color, t: f32) -> Color {
    let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    Color {
        r: m(a.r, b.r),
        g: m(a.g, b.g),
        b: m(a.b, b.b),
        a: 255,
    }
}

/// `c` drawn over the opaque `under`.
fn over(c: Color, under: Color) -> Color {
    mix(under, Color { a: 255, ..c }, c.a as f32 / 255.)
}

/// WCAG relative luminance, 0 (black) to 1 (white).
fn luminance(c: Color) -> f32 {
    let lin = |v: u8| {
        let v = v as f32 / 255.;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

/// WCAG contrast ratio, 1 to 21.
fn contrast(a: Color, b: Color) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Whether black reads better on `c` than white does (luminance over about 0.179).
fn is_light(c: Color) -> bool {
    contrast(c, BLACK) > contrast(c, WHITE)
}

/// `fg`, moved towards `to` just far enough to read at 4.5:1 on every one of `bgs`.
fn readable(fg: Color, to: Color, bgs: &[Color]) -> Color {
    (0..=20)
        .map(|i| mix(fg, to, i as f32 / 20.))
        .find(|c| bgs.iter().all(|&b| contrast(*c, b) >= 4.5))
        .unwrap_or(to)
}

/// The window colours for a theme whose editor colours `complete_colours` has filled in.
pub fn derive_ui(s: &ThemeSettings) -> Ui {
    let bg = over(s.background.unwrap_or(BLACK), BLACK);
    let light = is_light(bg);
    let (shade, ink) = if light { (0.05, BLACK) } else { (0.22, WHITE) };
    let chrome = mix(bg, BLACK, shade);
    let bar = mix(bg, BLACK, shade * 1.8);
    let fg0 = over(s.foreground.unwrap_or(ink), bg);
    let hover = mix(chrome, fg0, 0.08);
    let selection = over(s.selection.unwrap_or(mix(chrome, fg0, 0.2)), chrome);
    let fg = readable(fg0, ink, &[bg, chrome, bar, hover, selection]);
    let dim = readable(mix(chrome, fg, 0.55), ink, &[chrome, bar, hover]);
    let accent = readable(ACCENT, ink, &[chrome, selection]);
    Ui {
        bg,
        fg,
        chrome,
        bar,
        hover,
        border: mix(chrome, fg, 0.25),
        dim,
        selection,
        accent,
    }
}

/// The current theme's window colours.
pub fn ui() -> &'static Ui {
    &THEMES[current_index()].2
}

/// Start loading the bundled themes (plus the user's) and syntaxes, each on its own thread.
/// Called first thing in `main`, so they load while the platform starts; whoever needs one
/// first waits for that load instead of doing it again.
pub fn preload() {
    let spawn = |name: &str, f: fn()| std::thread::Builder::new().name(name.into()).spawn(f);
    let _ = spawn("load-themes", || {
        LazyLock::force(&THEMES);
    });
    let _ = spawn("load-syntaxes", || {
        LazyLock::force(&SYNTAXES);
    });
}

/// Lines of each file `warm` parses: more than a first screen.
const WARM_LINES: usize = 100;

/// On a background thread, load the bundled themes and syntaxes and parse the first lines of
/// each of `paths`, discarding the result. syntect loads a syntax's contexts and compiles each
/// regex on first use (~15 ms for Rust's first screen), and both are shared, so the UI thread's
/// first frame of these files finds them ready if this ran while the window was being created.
/// The UI thread waits on whatever this is still loading, so it never does the work twice.
pub fn warm(paths: Vec<PathBuf>) -> Option<JoinHandle<()>> {
    let run = move || {
        let theme: &Theme = &THEME;
        let styler = Styler::new(theme);
        for path in paths {
            use std::io::BufRead;
            let Ok(file) = std::fs::File::open(&path) else {
                continue;
            };
            let mut lines = std::io::BufReader::new(file).lines().map_while(Result::ok);
            let Some(first) = lines.next() else {
                continue;
            };
            let syntax = syntax_for(Some(&path), &first);
            let mut state = (
                ParseState::new(syntax),
                HighlightState::new(&styler, ScopeStack::new()),
            );
            for line in std::iter::once(first).chain(lines).take(WARM_LINES) {
                parse_line(&line, &mut state, &styler);
            }
            crate::timings::mark(&format!("warm: first screen of {} parsed", path.display()));
        }
        LazyLock::force(&SYNTAXES); // for an empty `paths`
    };
    std::thread::Builder::new()
        .name("highlight-warm".into())
        .spawn(run)
        .ok()
}

/// Index into `THEMES` of the current theme; `usize::MAX` means the default.
static CURRENT: AtomicUsize = AtomicUsize::new(usize::MAX);

/// The bundled theme called `name`, ignoring case.
pub fn theme_index(name: &str) -> Option<usize> {
    let name = name.trim();
    THEMES
        .iter()
        .position(|(n, ..)| n.eq_ignore_ascii_case(name))
}

pub fn theme_names() -> Vec<&'static str> {
    THEMES.iter().map(|(n, ..)| n.as_str()).collect()
}

/// The current theme's name.
pub fn theme_name() -> &'static str {
    &THEMES[current_index()].0
}

/// Index into `THEMES` of the current theme.
fn current_index() -> usize {
    let i = CURRENT.load(Ordering::Relaxed);
    if i < THEMES.len() {
        i
    } else {
        theme_index(DEFAULT_THEME).expect("bundled theme")
    }
}

/// Names of the bundled syntaxes a user can pick (hidden ones left out), sorted.
pub fn syntax_names() -> Vec<&'static str> {
    let mut names: Vec<&str> = SYNTAXES
        .syntaxes()
        .iter()
        .filter(|s| !s.hidden)
        .map(|s| s.name.as_str())
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names
}

/// The pickable syntax called exactly `name`.
fn find_syntax(name: &str) -> Option<&'static SyntaxReference> {
    SYNTAXES
        .syntaxes()
        .iter()
        .find(|s| !s.hidden && s.name == name)
}

/// Make `name` the current theme; an unknown name selects the default and returns false.
/// Highlighters built for another theme notice via `theme_is_current`.
pub fn set_theme(name: &str) -> bool {
    let i = theme_index(name);
    CURRENT.store(i.unwrap_or(usize::MAX), Ordering::Relaxed);
    i.is_some()
}

/// The current theme: `&THEME` is a `&'static Theme`, `THEME.settings` its colours.
pub struct CurrentTheme;
pub static THEME: CurrentTheme = CurrentTheme;

impl std::ops::Deref for CurrentTheme {
    type Target = Theme;
    fn deref(&self) -> &Theme {
        &THEMES[current_index()].1
    }
}

/// Fill the editor colours a theme leaves out from its background and foreground, so light
/// themes get light fallbacks. A missing background or foreground is picked to suit the one
/// that is there; with neither, kiln's dark pair.
fn complete_colours(s: &mut ThemeSettings) {
    let grey = |v: u8| Color {
        r: v,
        g: v,
        b: v,
        a: 255,
    };
    let dark_bg = Color {
        r: 0x1e,
        g: 0x1f,
        b: 0x22,
        a: 255,
    };
    let bg = *s.background.get_or_insert(match s.foreground {
        Some(fg) if !is_light(fg) => grey(0xfa),
        _ => dark_bg,
    });
    let fg = *s
        .foreground
        .get_or_insert(if is_light(bg) { grey(0x10) } else { grey(0xd4) });
    let mix = |t: f32| {
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Color {
            r: m(bg.r, fg.r),
            g: m(bg.g, fg.g),
            b: m(bg.b, fg.b),
            a: 255,
        }
    };
    s.caret.get_or_insert(fg);
    s.line_highlight.get_or_insert(mix(0.06));
    s.selection.get_or_insert(mix(0.2));
    s.gutter_foreground.get_or_insert(mix(0.45));
}

/// The background parser publishes a state every this many lines. 64 rather than 128 halves
/// how far a re-parse runs after a keystroke before it can converge (`bench_keystroke_highlight`),
/// for ~150 bytes plus a parse stack per extra checkpoint (`bench_highlight`).
pub const CHECKPOINT_LINES: usize = 64;

/// What the background parser has published. Data at or below `fresh` may be stale: computed
/// for an older text and shifted by the line-count change of each edit since. Stale spans are
/// drawn until fresh ones are ready, and a re-parse stops early once its state matches a stale
/// checkpoint in text that has not changed since `base`.
struct Checkpoints {
    /// Bumped on every edit; a parser started for an older generation stops at its next push.
    generation: u64,
    /// `(line, state at the start of line)`, sorted by line, about `CHECKPOINT_LINES` apart.
    /// `(0, _)` is always there. Entries at lines `<= fresh` are fresh, the rest stale.
    states: Vec<(usize, State)>,
    /// Spans of every line the parser reached; empty if unknown. Lines `>= fresh` are stale.
    spans: Vec<Vec<Span>>,
    fresh: usize,
    /// The text of the last complete parse; `None` before one. All stale data below
    /// `converge_from` (and below the edits since `base`) was computed for it.
    base: Option<Rope>,
    /// A re-parse may not stop above this line: data above it may come from a text between
    /// `base` and now (an edit landed while a re-parse was running).
    converge_from: usize,
    /// Lines parsed by background parsers so far.
    #[cfg(test)]
    parsed: usize,
    /// Background parsers return after the first publish at or past this line.
    #[cfg(test)]
    stop_at: usize,
}

impl Checkpoints {
    fn done(&self) -> bool {
        self.fresh >= self.spans.len()
    }
}

type Shared = Arc<Mutex<Checkpoints>>;

fn lock(shared: &Shared) -> MutexGuard<'_, Checkpoints> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

// shortcut: keeps the end state of every line the UI parsed, so memory grows with how much of
// the file was shown. Drop states away from the view if memory matters.
pub struct Highlighter {
    theme: &'static Theme,
    styler: Styler<'static>,
    /// Lines the UI parsed: spans and the parser state at the end of the line.
    lines: BTreeMap<usize, (Vec<Span>, State)>,
    shared: Shared,
    /// The background parser; `None` when there is none (`for_path`, huge files).
    worker: Option<JoinHandle<()>>,
    /// The background parser starts at the first `line_within` (`for_buffer_lazy`).
    lazy: bool,
    /// The last `line_within` call ran out of budget or waited on the background parser.
    ran_out: bool,
    syntax: &'static SyntaxReference,
    /// Set Syntax's choice and the path it was made for; `rebuild` keeps it while the buffer's
    /// path is the same.
    forced: Option<Option<PathBuf>>,
    /// The syntax is Plain Text, whose lines parse the same whatever comes before them.
    plain: bool,
}

/// Lines a Plain Text highlighter keeps parsed before it starts over.
const PLAIN_CACHE: usize = 4096;

/// Longer lines are drawn as plain text (minified files).
pub const MAX_LINE_BYTES: usize = 4096;
/// Bigger files are drawn as plain text.
pub const MAX_FILE_CHARS: usize = 5_000_000;
/// Parse time `line_within` may spend per frame: half a 60 Hz frame. Release parses ~21k dense
/// Rust lines/s (`parse_speed`), so ~170 lines a frame.
pub const FRAME_TIME: Duration = Duration::from_millis(12);
/// A fresh per-frame budget; `let mut budget = FRAME_BUDGET;` gives each frame its own.
pub const FRAME_BUDGET: Budget = Budget::new(FRAME_TIME);

/// Parse time shared by the `line_within` calls of one frame. The clock starts at the first
/// parsed line, and that first line is always parsed, so every frame makes progress.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    limit: Duration,
    start: Option<Instant>,
}

impl Budget {
    pub const fn new(limit: Duration) -> Self {
        Self { limit, start: None }
    }

    /// May one more line be parsed? Starts the clock on first use.
    fn allows(&mut self) -> bool {
        match self.start {
            None => {
                self.start = Some(Instant::now());
                true
            }
            Some(t) => t.elapsed() < self.limit,
        }
    }
}

impl Highlighter {
    /// Highlighter for a buffer, with a background parser unless the file is huge (plain text).
    pub fn for_buffer(b: &Buffer) -> Self {
        Self::for_buffer_as(b, None, false)
    }

    /// `for_buffer` whose background parser waits for the first `line_within`: a restored tab
    /// costs no parse until it is shown, and leaves the CPU to the one that is.
    pub fn for_buffer_lazy(b: &Buffer) -> Self {
        Self::for_buffer_as(b, None, true)
    }

    /// `for_buffer` with `syntax` instead of the one the path or first line picks.
    fn for_buffer_as(b: &Buffer, syntax: Option<&'static SyntaxReference>, lazy: bool) -> Self {
        if b.len_chars() > MAX_FILE_CHARS {
            Self::for_path(None, "")
        } else {
            let mut h = match syntax {
                Some(s) => Self::with_syntax(s, &THEME),
                None => Self::for_path(b.path.as_deref(), &b.line_text(0)),
            };
            lock(&h.shared).spans = vec![Vec::new(); b.len_lines()];
            h.lazy = lazy;
            if !lazy {
                h.spawn_worker(b);
            }
            h
        }
    }

    /// Highlight `b` as the syntax called `name` (one of `syntax_names`), until `rebuild` sees
    /// the buffer under another path. None for an unknown name, or a file too big to highlight.
    pub fn forced(b: &Buffer, name: &str) -> Option<Self> {
        Self::forced_as(b, name, false)
    }

    /// `forced`, its background parser waiting for the first `line_within` if `lazy`.
    pub fn forced_as(b: &Buffer, name: &str, lazy: bool) -> Option<Self> {
        if b.len_chars() > MAX_FILE_CHARS {
            return None;
        }
        let mut h = Self::for_buffer_as(b, Some(find_syntax(name)?), lazy);
        h.forced = Some(b.path.clone());
        Some(h)
    }

    /// A fresh highlighter for `b` (after a reload, save-as or theme change), keeping a forced
    /// syntax if the path is still the one it was chosen for.
    pub fn rebuild(&self, b: &Buffer) -> Self {
        match &self.forced {
            Some(p) if *p == b.path => Self::forced(b, self.syntax_name()),
            _ => None,
        }
        .unwrap_or_else(|| Self::for_buffer(b))
    }

    /// Set Syntax's choice, if one is in force.
    pub fn forced_syntax(&self) -> Option<&'static str> {
        self.forced.as_ref().map(|_| self.syntax_name())
    }

    /// Whether the background parser is still waiting for the first `line_within`.
    pub fn is_lazy(&self) -> bool {
        self.lazy
    }

    /// Name of the syntax this highlights as, e.g. "Rust" or "Plain Text".
    pub fn syntax_name(&self) -> &'static str {
        &self.syntax.name
    }

    /// Highlighter without a background parser: lines are parsed on demand, in order.
    pub fn for_path(path: Option<&Path>, first_line: &str) -> Self {
        Self::with_theme(path, first_line, &THEME)
    }

    /// Whether this was built for the current theme; if not, build a new one to recolour.
    pub fn theme_is_current(&self) -> bool {
        std::ptr::eq(self.theme, &*THEME)
    }

    /// `for_path` with a given theme.
    fn with_theme(path: Option<&Path>, first_line: &str, theme: &'static Theme) -> Self {
        Self::with_syntax(syntax_for(path, first_line), theme)
    }

    fn with_syntax(syntax: &'static SyntaxReference, theme: &'static Theme) -> Self {
        let styler = Styler::new(theme);
        let start = (
            ParseState::new(syntax),
            HighlightState::new(&styler, ScopeStack::new()),
        );
        Self {
            theme,
            styler,
            lines: BTreeMap::new(),
            shared: Arc::new(Mutex::new(Checkpoints {
                generation: 0,
                states: vec![(0, start)],
                spans: Vec::new(),
                fresh: 0,
                base: None,
                converge_from: 0,
                #[cfg(test)]
                parsed: 0,
                #[cfg(test)]
                stop_at: usize::MAX,
            })),
            worker: None,
            lazy: false,
            ran_out: false,
            syntax,
            forced: None,
            plain: std::ptr::eq(syntax, SYNTAXES.find_syntax_plain_text()),
        }
    }

    /// Start a background parser for the current generation from the last checkpoint.
    fn spawn_worker(&mut self, b: &Buffer) {
        self.lazy = false;
        let shared = self.shared.clone();
        let generation = lock(&shared).generation;
        let rope = b.rope().clone(); // O(1): shares the tree
        let theme = self.theme;
        self.worker = std::thread::Builder::new()
            .name("highlight".into())
            .spawn(move || parse_in_background(&shared, generation, &rope, theme))
            .ok(); // no thread: the UI parses everything itself, as without a worker
    }

    fn worker_running(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| !w.is_finished())
    }

    /// Call after an edit whose lowest changed line is `line`, with the edited buffer. Marks
    /// everything from `line` on stale, shifted by the change in line count, and restarts the
    /// background parser from the last checkpoint at or before `line`.
    pub fn invalidate(&mut self, line: usize, b: &Buffer) {
        let dropped = self.lines.split_off(&line);
        let lines = b.len_lines();
        {
            let mut c = lock(&self.shared);
            // `spans` has a slot per line of the text before the edit, or none at all.
            let delta = if c.spans.is_empty() {
                0
            } else {
                lines as isize - c.spans.len() as isize
            };
            c.generation += 1;
            // A running re-parse already replaced the stale data above its frontier, and the
            // checkpoint at it, with data for a text that is neither `base` nor the current one.
            let from = if c.done() {
                0
            } else {
                c.converge_from.max(c.fresh + 1)
            };
            c.converge_from = if from > line {
                from.saturating_add_signed(delta).max(line + 1)
            } else {
                from
            };
            c.fresh = c.fresh.min(line);
            // Guess: the lines just below `line` were inserted or removed. The re-parse checks
            // the real extent of the edit (see `unchanged_from`) before trusting stale data.
            c.states.retain_mut(|(l, _)| {
                if *l <= line {
                    return true;
                }
                match l.checked_add_signed(delta) {
                    Some(n) if n > line => {
                        *l = n;
                        true
                    }
                    _ => false,
                }
            });
            if !c.spans.is_empty() {
                let at = (line + 1).min(c.spans.len());
                if delta > 0 {
                    let added = std::iter::repeat_n(Vec::new(), delta.unsigned_abs());
                    c.spans.splice(at..at, added);
                } else {
                    let end = at.saturating_add(delta.unsigned_abs()).min(c.spans.len());
                    c.spans.drain(at..end);
                }
                c.spans.resize(lines, Vec::new());
                // Lines the UI parsed before the first background parse reached them: keep them
                // as stale too, shifted the same way, so they aren't drawn plain. Only then:
                // with no complete parse, the re-parse can't stop early and replaces them all.
                let first_parse = c.base.is_none();
                for (l, (spans, _)) in dropped.into_iter().filter(|_| first_parse) {
                    if let Some(n) = l.checked_add_signed(delta).filter(|&n| n > line)
                        && let Some(slot) = c.spans.get_mut(n)
                        && slot.is_empty()
                    {
                        *slot = spans;
                    }
                }
            }
        }
        if self.worker.is_some() {
            self.spawn_worker(b);
        }
    }

    /// Spans for `line`, parsing every uncached line before it now. Can stall on big files;
    /// prefer `line_within` when drawing.
    #[cfg(test)]
    pub fn line(&mut self, buf: &Buffer, line: usize) -> &[Span] {
        self.line_within(buf, line, &mut Budget::new(Duration::MAX))
            .expect("unlimited budget")
    }

    /// Like `line`, but parses only while `budget` has time left (checked before every line).
    /// Returns `None` if `line` is not reached yet: draw it plain and try again next frame.
    /// Cached lines are free. With a background parser running, a line more than
    /// `CHECKPOINT_LINES` past every known state waits for the parser instead (also `None`).
    pub fn line_within(
        &mut self,
        buf: &Buffer,
        line: usize,
        budget: &mut Budget,
    ) -> Option<&[Span]> {
        self.ran_out = false;
        if self.lazy {
            self.spawn_worker(buf);
        }
        if line >= buf.len_lines() {
            return Some(&[]);
        }
        if !self.lines.contains_key(&line) {
            // Plain lines need no earlier state: keep only about a screenful's worth.
            if self.plain && self.lines.len() >= PLAIN_CACHE {
                self.lines.clear();
            }
            let Some((mut i, mut state)) = self.start_for(line) else {
                self.ran_out = true;
                return None;
            };
            while i <= line {
                if !budget.allows() {
                    self.ran_out = true;
                    return None;
                }
                let spans = parse_rope_line(buf.rope(), i, &mut state, &self.styler);
                self.lines.insert(i, (spans, state.clone()));
                i += 1;
            }
        }
        self.lines.get(&line).map(|(s, _)| s.as_slice())
    }

    /// The latest known state at or before the start of `line`: the end of a UI-parsed line or a
    /// checkpoint. `None` while that is too far back and the background parser will get there.
    fn start_for(&self, line: usize) -> Option<(usize, State)> {
        let (start, state) = self.nearest_start(line);
        (line - start < CHECKPOINT_LINES || !self.worker_running()).then_some((start, state))
    }

    /// `start_for` however far back that state is.
    fn nearest_start(&self, line: usize) -> (usize, State) {
        if self.plain {
            // Plain Text has no rules: every line starts in the first line's state.
            return (line, lock(&self.shared).states[0].1.clone());
        }
        let ui = self.lines.range(..line).next_back();
        let c = lock(&self.shared);
        // Fresh checkpoints only: a parse from a stale state would be cached as fresh.
        let k = c.states.partition_point(|(l, _)| *l <= line.min(c.fresh)) - 1;
        match ui {
            Some((&l, (_, s))) if l + 1 >= c.states[k].0 => (l + 1, s.clone()),
            _ => c.states[k].clone(),
        }
    }

    /// Show Scope Name: the scopes of the char at `pos`, outermost first, space-separated.
    /// Parses from the nearest known state, nothing cached; None while that state is so far
    /// back that the background parser will get there first. A line too long to highlight
    /// gives the scopes at its start.
    pub fn scope_at(&self, buf: &Buffer, pos: usize) -> Option<String> {
        let line = buf.line_of(pos);
        let (mut i, mut state) = self.start_for(line)?;
        while i < line {
            parse_rope_line(buf.rope(), i, &mut state, &self.styler);
            i += 1;
        }
        let (ps, hs) = &mut state;
        let mut stack = hs.path.clone();
        let text = buf.line_text(line);
        if text.len() <= MAX_LINE_BYTES {
            let ops = ps.parse_line(&format!("{text}\n"), &SYNTAXES).ok()?;
            let col = buf.rope().char_to_byte(pos) - buf.rope().char_to_byte(buf.line_start(line));
            for (_, op) in ops.iter().take_while(|(at, _)| *at <= col) {
                stack.apply(op).ok()?;
            }
        }
        let names: Vec<String> = stack.as_slice().iter().map(|s| s.build_string()).collect();
        Some(names.join(" "))
    }

    /// Spans for `line` if already known, maybe stale (from before an edit, shifted);
    /// never parses. For the minimap, and for lines `line_within` can't reach yet.
    pub fn cached(&self, line: usize) -> Option<Vec<Span>> {
        if let Some((s, _)) = self.lines.get(&line) {
            return Some(s.clone());
        }
        let c = lock(&self.shared);
        c.spans.get(line).filter(|s| !s.is_empty()).cloned()
    }

    /// Whether the most recent `line_within` call ran out of budget. Describes that call only:
    /// a later call that hits the cache clears it.
    #[cfg(test)]
    pub fn pending(&self) -> bool {
        self.ran_out
    }
}

impl Drop for Highlighter {
    fn drop(&mut self) {
        lock(&self.shared).generation += 1; // stops the background parser
    }
}

/// For `bench.rs`: whether the background parse is complete, and lines it has parsed so far.
#[cfg(test)]
impl Highlighter {
    pub(crate) fn bench_progress(&self) -> (bool, usize) {
        let c = lock(&self.shared);
        (c.done(), c.parsed)
    }

    /// Number of stored checkpoints.
    pub(crate) fn bench_checkpoints(&self) -> usize {
        lock(&self.shared).states.len()
    }
}

/// The syntax for a file at `path` starting with `first_line`; plain text if none fits.
fn syntax_for(path: Option<&Path>, first_line: &str) -> &'static SyntaxReference {
    // Syntaxes list whole names like "Makefile" among their extensions, so try the name first.
    let by = |part: Option<&std::ffi::OsStr>| {
        part.and_then(|s| SYNTAXES.find_syntax_by_extension(&s.to_string_lossy()))
    };
    by(path.and_then(|p| p.file_name()))
        .or_else(|| by(path.and_then(|p| p.extension())))
        .or_else(|| SYNTAXES.find_syntax_by_first_line(first_line))
        .unwrap_or_else(|| SYNTAXES.find_syntax_plain_text())
}

/// `parse_line` on `line` of `rope` (as `Buffer::line_text` gives it, so both threads parse
/// the same text), without copying a line too long to parse.
fn parse_rope_line(rope: &Rope, line: usize, state: &mut State, styler: &Styler) -> Vec<Span> {
    let start = rope.line_to_char(line);
    let end = if line + 1 < rope.len_lines() {
        rope.line_to_char(line + 1) - 1
    } else {
        rope.len_chars()
    };
    let text = rope.slice(start..end);
    if text.len_bytes() > MAX_LINE_BYTES {
        return vec![(text.len_bytes(), styler.get_default())];
    }
    parse_line(&text.to_string(), state, styler)
}

/// Spans for one line of `text` (no newline), advancing `state` past it.
fn parse_line(text: &str, state: &mut State, styler: &Styler) -> Vec<Span> {
    let line_len = text.len();
    if line_len > MAX_LINE_BYTES {
        // Too slow to parse on every keystroke: draw plain, carry the state past it.
        return vec![(line_len, styler.get_default())];
    }
    let (ps, hs) = state;
    let with_nl = format!("{text}\n"); // the newline syntax set expects it
    let ops = ps.parse_line(&with_nl, &SYNTAXES).unwrap_or_default();
    // Run the iterator to the end even when the spans are not wanted: it advances `hs`.
    RangedHighlightIterator::new(hs, &ops, &with_nl, styler)
        .filter_map(|(style, _, r)| {
            let len = r.end.min(line_len).saturating_sub(r.start);
            (len > 0).then_some((len, style))
        })
        .collect()
}

/// First line of `new` from which on every line is unchanged since `old` (same text, shifted
/// by the line-count difference). Found by comparing the two texts backwards from the end.
fn unchanged_from(old: &Rope, new: &Rope) -> usize {
    let (mut a, mut b) = (
        old.chunks_at_byte(old.len_bytes()).0,
        new.chunks_at_byte(new.len_bytes()).0,
    );
    let (mut x, mut y): (&[u8], &[u8]) = (&[], &[]);
    let mut same = 0;
    loop {
        if x.is_empty() {
            match a.prev() {
                Some(s) => x = s.as_bytes(),
                None => break,
            }
            continue;
        }
        if y.is_empty() {
            match b.prev() {
                Some(s) => y = s.as_bytes(),
                None => break,
            }
            continue;
        }
        let n = x.len().min(y.len());
        let (tx, ty) = (&x[x.len() - n..], &y[y.len() - n..]);
        if tx != ty {
            same += tx
                .iter()
                .rev()
                .zip(ty.iter().rev())
                .take_while(|(p, q)| p == q)
                .count();
            break;
        }
        same += n;
        (x, y) = (&x[..x.len() - n], &y[..y.len() - n]);
    }
    // The line holding the first unchanged byte may still differ before it; the next one
    // starts after an unchanged newline, so it starts a line in both texts.
    new.byte_to_line(new.len_bytes() - same) + 1
}

/// Parse `rope` from the last fresh checkpoint, publishing spans and a state every
/// `CHECKPOINT_LINES` lines. Stops at the end, when `generation` is stale, or when its state
/// equals a stale checkpoint in unchanged text: all stale data below is then valid again.
fn parse_in_background(shared: &Shared, generation: u64, rope: &Rope, theme: &Theme) {
    let styler = Styler::new(theme);
    let lines = rope.len_lines();
    let (mut i, mut state, base, converge_from) = {
        let mut c = lock(shared);
        if c.generation != generation {
            return;
        }
        c.spans.resize(lines, Vec::new());
        let k = c.states.partition_point(|(l, _)| *l <= c.fresh) - 1;
        let (i, state) = c.states[k].clone();
        (i, state, c.base.clone(), c.converge_from)
    };
    // No complete earlier parse: nothing to converge with.
    let converge_from = base.map_or(usize::MAX, |old| {
        converge_from.max(unchanged_from(&old, rope))
    });
    let mut last = i; // last published line
    let mut batch = Vec::with_capacity(CHECKPOINT_LINES);
    // The first stale checkpoint at or after `i`, and whether there are none left.
    let mut next: Option<(usize, State)> = None;
    let mut no_more = false;
    while i < lines {
        let mut spans = parse_rope_line(rope, i, &mut state, &styler);
        spans.shrink_to_fit();
        batch.push(spans);
        i += 1;
        if i >= converge_from && !no_more && next.as_ref().is_none_or(|n| n.0 < i) {
            let c = lock(shared);
            next = c
                .states
                .get(c.states.partition_point(|(l, _)| *l < i))
                .cloned();
            no_more = next.is_none();
        }
        let converged =
            i >= converge_from && next.as_ref().is_some_and(|(l, s)| *l == i && *s == state);
        if !converged && i - last < CHECKPOINT_LINES && i < lines {
            continue;
        }
        let mut c = lock(shared);
        if c.generation != generation {
            return;
        }
        #[cfg(test)]
        {
            c.parsed += batch.len();
        }
        c.spans.splice(last..i, batch.drain(..));
        // Replace the stale checkpoints passed since the last publish; at the end, all left.
        let from = c.states.partition_point(|(l, _)| *l <= last);
        let to = if i < lines {
            c.states.partition_point(|(l, _)| *l <= i)
        } else {
            c.states.len()
        };
        c.states.drain(from..to);
        if i < lines {
            c.states.insert(from, (i, state.clone()));
        }
        c.fresh = i;
        if converged || i == lines {
            // Converging off the grid leaves checkpoints close together (64, 65, ...); drop
            // those whose neighbours are close enough anyway, so repeated edits don't pile up.
            let mut j = from.saturating_sub(1).max(1);
            while j + 1 < c.states.len() {
                if c.states[j + 1].0 - c.states[j - 1].0 <= CHECKPOINT_LINES {
                    c.states.remove(j);
                } else if c.states[j].0 >= i {
                    break;
                } else {
                    j += 1;
                }
            }
            c.fresh = lines;
            c.base = Some(rope.clone());
            return;
        }
        #[cfg(test)]
        if i >= c.stop_at {
            return;
        }
        last = i;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_at_lists_the_scope_stack_under_the_char() {
        let b = Buffer::from_str("fn a() {}\nlet s = \"hi\";\n");
        let h = Highlighter::for_path(Some(Path::new("a.rs")), "");
        let at_fn = h.scope_at(&b, 0).unwrap();
        assert!(at_fn.starts_with("source.rust"), "{at_fn}");
        assert!(at_fn.contains("storage.type.function"), "{at_fn}");
        // Inside the string on line 2.
        let inside = h.scope_at(&b, 20).unwrap();
        assert!(inside.contains("string.quoted.double"), "{inside}");
        let plain = Highlighter::for_path(None, "").scope_at(&b, 3).unwrap();
        assert_eq!(plain, "text.plain");
    }

    /// Review 7: a user scheme whose background is mid-grey (luminance 0.18..0.25) is called
    /// dark, so window text is pushed to white, which can't reach 4.5:1 there (black can).
    #[test]
    fn review7_mid_grey_user_scheme_gets_readable_window_text() {
        let mut s = ThemeSettings {
            background: Some(Color {
                r: 0x80,
                g: 0x80,
                b: 0x80,
                a: 255,
            }),
            ..Default::default()
        };
        complete_colours(&mut s);
        let ui = derive_ui(&s);
        let c = contrast(ui.fg, ui.bg);
        assert!(c >= 4.5, "fg/bg {c:.2}");
    }

    /// Review 7: a light user .tmTheme without `foreground` gets kiln's light-grey text, and a
    /// dark-text one without `background` gets kiln's dark background: unreadable either way.
    #[test]
    fn review7_user_scheme_missing_one_colour_stays_readable() {
        let mut light = ThemeSettings {
            background: Some(Color::WHITE),
            ..Default::default()
        };
        complete_colours(&mut light);
        let c = contrast(light.foreground.unwrap(), light.background.unwrap());
        assert!(c >= 4.5, "light scheme, no foreground: {c:.2}");
        let mut dark_ink = ThemeSettings {
            foreground: Some(Color::BLACK),
            ..Default::default()
        };
        complete_colours(&mut dark_ink);
        let c = contrast(dark_ink.foreground.unwrap(), dark_ink.background.unwrap());
        assert!(c >= 4.5, "black text, no background: {c:.2}");
    }

    fn hl(name: &str, text: &str) -> (Highlighter, Buffer) {
        let b = Buffer::from_str(text);
        (
            Highlighter::for_path(Some(Path::new(name)), &b.line_text(0)),
            b,
        )
    }

    fn colors(spans: &[Span]) -> Vec<syntect::highlighting::Color> {
        spans.iter().map(|s| s.1.foreground).collect()
    }

    #[test]
    fn test_user_themes_load_valid_files_and_skip_broken_ones() {
        let d = std::env::temp_dir().join(format!("kiln-themes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let good = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>name</key><string>Whatever</string>
<key>settings</key><array><dict><key>settings</key><dict>
<key>background</key><string>#FFFFFF</string><key>foreground</key><string>#000000</string>
</dict></dict></array></dict></plist>"#;
        std::fs::write(d.join("Paper.tmTheme"), good).unwrap();
        std::fs::write(d.join("Broken.tmTheme"), "<plist><dict>").unwrap();
        std::fs::write(d.join("notes.txt"), "not a theme").unwrap();
        let (themes, errors) = user_themes(&d);
        let names: Vec<_> = themes.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Paper"]);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("Broken.tmTheme"), "{errors:?}");
        assert_eq!(user_themes(&d.join("missing")).0.len(), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn test_ui_text_is_readable_on_every_bundled_scheme() {
        for (name, _, ui) in THEMES.iter() {
            let pairs = [
                ("fg/bg", ui.fg, ui.bg),
                ("fg/chrome", ui.fg, ui.chrome),
                ("fg/bar", ui.fg, ui.bar),
                ("fg/hover", ui.fg, ui.hover),
                ("fg/selection", ui.fg, ui.selection),
                ("dim/chrome", ui.dim, ui.chrome),
                ("dim/bar", ui.dim, ui.bar),
                ("dim/hover", ui.dim, ui.hover),
                ("accent/chrome", ui.accent, ui.chrome),
                ("accent/selection", ui.accent, ui.selection),
            ];
            for (what, fg, bg) in pairs {
                let c = contrast(fg, bg);
                assert!(c >= 4.5, "{name} {what}: {c:.2}");
            }
        }
    }

    #[test]
    fn test_light_schemes_get_a_light_ui_and_dark_ones_a_dark_ui() {
        for name in ["InspiredGitHub", "Solarized (light)", "base16-ocean.light"] {
            let ui = &THEMES[theme_index(name).unwrap()].2;
            assert!(luminance(ui.chrome) > 0.5, "{name}");
            assert!(luminance(ui.bar) > 0.4, "{name}");
        }
        for name in ["base16-ocean.dark", "Solarized (dark)", "base16-mocha.dark"] {
            let ui = &THEMES[theme_index(name).unwrap()].2;
            assert!(luminance(ui.chrome) < 0.1, "{name}");
            // A shade off the editor, not the editor colour itself.
            assert!(luminance(ui.chrome) < luminance(ui.bg), "{name}");
        }
    }

    #[test]
    fn test_bundled_theme_names_resolve_any_case() {
        for name in [
            "base16-ocean.dark",
            "base16-eighties.dark",
            "base16-mocha.dark",
            "base16-ocean.light",
            "InspiredGitHub",
            "Solarized (dark)",
            "Solarized (light)",
        ] {
            let i = theme_index(name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(THEMES[i].0, name);
            assert_eq!(theme_index(&name.to_uppercase()), Some(i));
        }
        assert_eq!(theme_index("Monokai"), None);
        assert_eq!(theme_index(""), None);
    }

    #[test]
    fn test_every_bundled_theme_has_all_editor_colours() {
        for (name, t, _) in THEMES.iter() {
            let s = &t.settings;
            let all = [
                s.background,
                s.foreground,
                s.caret,
                s.selection,
                s.line_highlight,
                s.gutter_foreground,
            ];
            assert!(all.iter().all(Option::is_some), "{name}");
        }
    }

    #[test]
    fn test_complete_derives_missing_colours_and_keeps_given_ones() {
        use syntect::highlighting::{Color, ThemeSettings};
        let white = Color {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        };
        let black = Color {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        };
        let red = Color {
            r: 255,
            g: 0,
            b: 0,
            a: 255,
        };
        let mut s = ThemeSettings {
            background: Some(white),
            foreground: Some(black),
            caret: Some(red),
            ..Default::default()
        };
        complete_colours(&mut s);
        assert_eq!(s.caret, Some(red));
        // Derived colours sit between background and foreground, nearer the background.
        for c in [s.line_highlight, s.selection, s.gutter_foreground] {
            let c = c.unwrap();
            assert!(c.r == c.g && c.g == c.b && c.r > 100 && c.r < 255, "{c:?}");
        }
        let mut empty = ThemeSettings::default();
        complete_colours(&mut empty);
        assert!(empty.background.is_some() && empty.caret == empty.foreground);
    }

    #[test]
    fn test_highlighter_knows_its_theme() {
        let light = &THEMES[theme_index("InspiredGitHub").unwrap()].1;
        let b = Buffer::from_str("fn main() {}");
        let current = Highlighter::for_buffer(&b);
        let other = Highlighter::with_theme(Some(Path::new("a.rs")), "", light);
        // Tests never switch the theme, so the current one is the default.
        assert!(current.theme_is_current());
        assert!(!other.theme_is_current());
        let (mut c, mut o) = (current, other);
        assert_ne!(colors(c.line(&b, 0)), colors(o.line(&b, 0)));
    }

    #[test]
    fn test_line_spans_cover_line_bytes() {
        let text = "let s = \"e\u{1F642}\u{6F22}\"; // \u{6F22}\t";
        let (mut h, b) = hl("a.rs", text);
        let total: usize = h.line(&b, 0).iter().map(|s| s.0).sum();
        assert_eq!(total, text.len());
        assert!(h.line(&b, 0).iter().all(|s| s.0 > 0));
    }

    #[test]
    fn test_line_block_comment_spans_lines() {
        let (mut h, b) = hl("a.rs", "/*\nhello\n*/\nfn x() {}");
        let comment = colors(h.line(&b, 0))[0];
        assert_eq!(colors(h.line(&b, 1)), vec![comment]);
        assert_ne!(colors(h.line(&b, 3))[0], comment);
    }

    #[test]
    fn test_invalidate_rehighlights_later_lines() {
        let (mut h, mut b) = hl("a.rs", "fn a() {}\nfn b() {}");
        let before = colors(h.line(&b, 1));
        b.insert("/*");
        h.invalidate(b.take_edited_line().unwrap(), &b);
        let comment = colors(h.line(&b, 0))[0];
        assert_ne!(colors(h.line(&b, 1)), before);
        assert_eq!(colors(h.line(&b, 1)), vec![comment]);
    }

    #[test]
    fn test_unknown_extension_is_one_plain_span() {
        let (mut h, b) = hl("notes.zzz", "just some words");
        assert_eq!(h.line(&b, 0).len(), 1);
    }

    #[test]
    fn test_line_too_long_is_plain_and_next_line_still_highlights() {
        let long = format!("let x = \"{}\";", "a".repeat(MAX_LINE_BYTES));
        let (mut h, b) = hl("a.rs", &format!("{long}\nfn x() {{}}"));
        assert_eq!(h.line(&b, 0).len(), 1);
        assert_eq!(h.line(&b, 0)[0].0, long.len());
        assert!(h.line(&b, 1).len() > 1);
    }

    #[test]
    fn test_for_buffer_huge_file_is_plain() {
        let mut b = Buffer::from_str(&format!("fn x() {{}}\n{}", "a".repeat(MAX_FILE_CHARS)));
        b.path = Some("big.rs".into());
        assert_eq!(Highlighter::for_buffer(&b).line(&b, 0).len(), 1);
        // Set Syntax can't apply either, so it says so instead of claiming the syntax.
        assert!(Highlighter::forced(&b, "Rust").is_none());
    }

    #[test]
    fn test_plain_lines_parse_alone_as_from_the_top() {
        let long = "b".repeat(MAX_LINE_BYTES + 1);
        let text = format!("one\n\n  tab\there \u{e9}\u{1f600}\n{long}\n/* x\nlast");
        let b = Buffer::from_str(&text);
        // From the top with the state carried along, as every syntax is parsed.
        let mut h = Highlighter::for_path(None, "");
        assert!(h.plain);
        let styler = Styler::new(&THEME);
        let mut state = lock(&h.shared).states[0].1.clone();
        let want: Vec<Vec<Span>> = (0..b.len_lines())
            .map(|l| parse_line(&b.line_text(l), &mut state, &styler))
            .collect();
        // Each line alone, bottom up, with a budget of one line per call.
        for l in (0..b.len_lines()).rev() {
            let got = h.line_within(&b, l, &mut Budget::new(Duration::ZERO));
            assert_eq!(got, Some(&want[l][..]), "line {l}");
            assert_eq!(h.cached(l).as_ref(), Some(&want[l]));
        }
        assert_eq!(want[3], vec![(long.len(), styler.get_default())]);
    }

    #[test]
    fn test_plain_highlighter_keeps_a_bounded_cache() {
        let b = Buffer::from_str(&"x\n".repeat(PLAIN_CACHE * 3));
        let mut h = Highlighter::for_path(None, "");
        for l in (0..b.len_lines()).step_by(2) {
            assert!(
                h.line_within(&b, l, &mut Budget::new(Duration::ZERO))
                    .is_some()
            );
        }
        assert!(h.lines.len() <= PLAIN_CACHE);
    }

    #[test]
    fn test_for_path_matches_whole_file_name() {
        let (mut h, b) = hl("Makefile", "all: build");
        assert!(h.line(&b, 0).len() > 1);
    }

    /// `n` lines with an open block comment on line 1 so carried parser state matters.
    fn generated(n: usize) -> String {
        let mut text = String::from("fn a() {}\n/*\n");
        for i in 0..n - 2 {
            text += &format!("let x{i} = \"s\"; // c\n");
            if i == 50 {
                text += "*/\n";
            }
        }
        text.trim_end().to_string()
    }

    /// 10k generated lines, no background parser.
    fn big() -> (Highlighter, Buffer) {
        hl("a.rs", &generated(10_000))
    }

    fn rust_buffer(text: &str) -> Buffer {
        let mut b = Buffer::from_str(text);
        b.path = Some("a.rs".into());
        b
    }

    /// Fresh checkpoints.
    fn checkpoints(h: &Highlighter) -> usize {
        let c = lock(&h.shared);
        c.states.iter().filter(|(l, _)| *l <= c.fresh).count()
    }

    fn all_checkpoints(b: &Buffer) -> usize {
        (b.len_lines() - 1) / CHECKPOINT_LINES + 1
    }

    /// Wait (bounded) until the background parser is done: everything fresh.
    fn wait_for_worker(h: &Highlighter, _: &Buffer) {
        let deadline = Instant::now() + Duration::from_secs(120);
        while !lock(&h.shared).done() {
            assert!(Instant::now() < deadline, "background parser too slow");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Every line of `h`, parsed bottom-up so each run starts from a checkpoint, equals one
    /// sequential pass from the top.
    fn assert_matches_sequential(h: &mut Highlighter, b: &Buffer) {
        let mut fresh = Highlighter::for_path(Some(Path::new("a.rs")), "");
        for l in (0..b.len_lines()).rev() {
            let got = h.line(b, l).to_vec();
            assert_eq!(got, fresh.line(b, l), "line {l}");
        }
    }

    /// The spans the background parser stored for every line equal one sequential pass.
    fn assert_store_matches_sequential(h: &Highlighter, b: &Buffer) {
        let mut fresh = Highlighter::for_path(Some(Path::new("a.rs")), "");
        for l in 0..b.len_lines() {
            let got = lock(&h.shared).spans[l].clone();
            assert_eq!(got, fresh.line(b, l), "line {l}");
        }
    }

    /// A highlighter without a thread whose background parse ran to the end, so tests can
    /// run `parse_in_background` step by step.
    fn parsed(text: &str) -> (Highlighter, Buffer) {
        let (h, b) = hl("a.rs", text);
        reparse(&h, &b);
        (h, b)
    }

    /// Run one background parse now; returns how many lines it parsed.
    fn reparse(h: &Highlighter, b: &Buffer) -> usize {
        let (generation, before) = {
            let c = lock(&h.shared);
            (c.generation, c.parsed)
        };
        parse_in_background(&h.shared, generation, b.rope(), h.theme);
        lock(&h.shared).parsed - before
    }

    fn edit_at(h: &mut Highlighter, b: &mut Buffer, line: usize, text: &str) {
        b.move_to(b.line_start(line), false);
        b.insert(text);
        h.invalidate(b.take_edited_line().unwrap(), b);
    }

    #[test]
    fn test_edit_keeps_lines_below_coloured_shifted_then_stops_early() {
        let (mut h, mut b) = parsed(&generated(3_000));
        let old = h.cached(2_000).unwrap();
        edit_at(&mut h, &mut b, 0, "x\n");
        assert_eq!(h.cached(2_001), Some(old), "stale, shifted by the new line");
        let n = reparse(&h, &b);
        assert!(n <= 2 * CHECKPOINT_LINES, "{n} lines parsed");
        assert_store_matches_sequential(&h, &b);
        assert_matches_sequential(&mut h, &b);
        // Removing a line shifts the other way.
        b.move_to(b.line_start(0), false);
        b.move_to(b.line_start(1), true);
        b.backspace();
        h.invalidate(b.take_edited_line().unwrap(), &b);
        let n = reparse(&h, &b);
        assert!(n <= 2 * CHECKPOINT_LINES, "{n} lines parsed");
        assert_store_matches_sequential(&h, &b);
        assert_matches_sequential(&mut h, &b);
    }

    #[test]
    fn test_edit_before_first_parse_keeps_ui_lines_coloured_shifted() {
        let (mut h, mut b) = hl("a.rs", &generated(300));
        // As `for_buffer` before its worker has published anything: an empty slot per line.
        lock(&h.shared).spans = vec![Vec::new(); b.len_lines()];
        let old = h.line(&b, 30).to_vec();
        assert!(!old.is_empty());
        edit_at(&mut h, &mut b, 5, "x\n");
        assert_eq!(h.cached(31), Some(old), "stale, shifted by the new line");
        assert_eq!(h.cached(40), None, "never parsed");
        reparse(&h, &b);
        assert_store_matches_sequential(&h, &b);
        assert_matches_sequential(&mut h, &b);
    }

    #[test]
    fn test_one_char_edit_in_plain_text_stops_early() {
        let (mut h, mut b) = parsed(&generated(3_000));
        edit_at(&mut h, &mut b, 1_000, "y");
        let n = reparse(&h, &b);
        assert!(n <= 2 * CHECKPOINT_LINES, "{n} lines parsed");
        assert_store_matches_sequential(&h, &b);
    }

    #[test]
    fn test_open_comment_at_top_reparses_to_end_with_worker() {
        let mut b = rust_buffer(&generated(2_000));
        let mut h = Highlighter::for_buffer(&b);
        wait_for_worker(&h, &b);
        let before = lock(&h.shared).parsed;
        // Rust block comments nest: the old `*/` now closes the inner one only.
        edit_at(&mut h, &mut b, 0, "/*");
        assert!(h.cached(1_500).is_some(), "stale spans drawn meanwhile");
        wait_for_worker(&h, &b);
        let n = lock(&h.shared).parsed - before;
        assert!(n >= 2_000 - CHECKPOINT_LINES, "{n} lines parsed");
        assert_store_matches_sequential(&h, &b);
        assert_matches_sequential(&mut h, &b);
    }

    #[test]
    fn test_edit_far_below_lowest_edited_line_is_not_trusted_stale() {
        // One edit in two places: the editor reports only the lowest line.
        let (mut h, mut b) = parsed(&generated(3_000));
        let far = b.line_start(2_000);
        b.replace_many(vec![(0..0, " ".into()), (far..far, "/*".into())]);
        h.invalidate(b.take_edited_line().unwrap(), &b);
        reparse(&h, &b);
        assert_store_matches_sequential(&h, &b);
        assert_matches_sequential(&mut h, &b);
    }

    #[test]
    fn test_edit_during_reparse_does_not_converge_on_mixed_data() {
        let (mut h, mut b) = parsed(&generated(3_000));
        // Everything below line 0 becomes a comment; the re-parse gets only part way.
        edit_at(&mut h, &mut b, 0, "/*");
        lock(&h.shared).stop_at = 500;
        reparse(&h, &b);
        lock(&h.shared).stop_at = usize::MAX;
        // Above the old frontier the stale data is comment, as the new text is: it must not
        // be taken as proof that the older data below the frontier is right too.
        edit_at(&mut h, &mut b, 200, " ");
        reparse(&h, &b);
        assert_store_matches_sequential(&h, &b);
        assert_matches_sequential(&mut h, &b);
    }

    #[test]
    fn test_unchanged_from_finds_last_changed_line() {
        let old = Rope::from_str("a\nb\nc\nd\n");
        assert_eq!(unchanged_from(&old, &Rope::from_str("a\nX\nc\nd\n")), 2);
        assert_eq!(unchanged_from(&old, &Rope::from_str("a\nb\nb\nc\nd\n")), 2);
        assert_eq!(unchanged_from(&old, &Rope::from_str("xa\nb\nc\nd\n")), 1);
        assert_eq!(unchanged_from(&old, &old.clone()), 1);
        // The common byte suffix may start inside a character.
        let (e, i) = (
            Rope::from_str("x\n\u{e9}\ny\n"),
            Rope::from_str("x\n\u{129}\ny\n"),
        );
        assert_eq!(unchanged_from(&e, &i), 2);
    }

    #[test]
    fn test_repeated_new_lines_at_top_do_not_pile_up_checkpoints() {
        let (mut h, mut b) = parsed(&generated(3_000));
        for _ in 0..300 {
            edit_at(&mut h, &mut b, 0, "\n");
            let n = reparse(&h, &b);
            assert!(n <= 2 * CHECKPOINT_LINES, "{n} lines parsed");
        }
        let n = lock(&h.shared).states.len();
        assert!(n <= 2 * all_checkpoints(&b), "{n} checkpoints");
        assert_store_matches_sequential(&h, &b);
        assert_matches_sequential(&mut h, &b);
    }

    /// Run with `cargo test --release span_memory -- --ignored --nocapture`: heap held by the
    /// background parser's spans and checkpoints for a 100k-line Rust file.
    #[test]
    #[ignore]
    fn span_memory() {
        let src = include_str!("editor.rs");
        let text = src.repeat(100_000 / src.lines().count() + 1);
        let b = rust_buffer(&text);
        let t = Instant::now();
        let h = Highlighter::for_buffer(&b);
        wait_for_worker(&h, &b);
        let c = lock(&h.shared);
        let spans: usize = c
            .spans
            .iter()
            .map(|s| size_of::<Vec<Span>>() + s.capacity() * size_of::<Span>())
            .sum();
        let n: usize = c.spans.iter().map(Vec::len).sum();
        println!(
            "{} lines in {:.1}s: {n} spans, {:.1} MB of spans ({} B each), {} checkpoints",
            b.len_lines(),
            t.elapsed().as_secs_f64(),
            spans as f64 / 1e6,
            size_of::<Span>(),
            c.states.len()
        );
    }

    #[test]
    fn test_states_are_send() {
        fn send<T: Send>() {}
        send::<State>();
        send::<Rope>();
    }

    #[test]
    fn test_worker_reaches_end_with_checkpoint_every_n_lines() {
        let b = rust_buffer(&generated(1_000));
        let h = Highlighter::for_buffer(&b);
        wait_for_worker(&h, &b);
        assert_eq!(checkpoints(&h), 1_000_usize.div_ceil(CHECKPOINT_LINES));
    }

    #[test]
    fn test_lazy_worker_starts_at_first_line_within() {
        let mut b = rust_buffer(include_str!("editor.rs"));
        let mut h = Highlighter::for_buffer_lazy(&b);
        // An edit before it is shown keeps it lazy.
        b.move_to(b.line_start(10), false);
        b.insert("/*");
        h.invalidate(b.take_edited_line().unwrap(), &b);
        std::thread::sleep(Duration::from_millis(20));
        assert!(h.worker.is_none() && checkpoints(&h) == 1);
        h.line(&b, 0);
        wait_for_worker(&h, &b);
        assert_matches_sequential(&mut h, &b);
    }

    #[test]
    fn test_checkpoint_started_spans_match_sequential() {
        let b = rust_buffer(include_str!("editor.rs"));
        let mut h = Highlighter::for_buffer(&b);
        wait_for_worker(&h, &b);
        assert_matches_sequential(&mut h, &b);
    }

    #[test]
    fn test_invalidate_mid_file_restarts_worker_and_matches_fresh_parse() {
        let mut b = rust_buffer(include_str!("editor.rs"));
        let mut h = Highlighter::for_buffer(&b);
        wait_for_worker(&h, &b);
        // A non-blank line (a blank one has no spans to keep), wherever editor.rs puts it.
        let later = (700..b.len_lines())
            .find(|&l| !b.line_text(l).trim().is_empty())
            .unwrap();
        h.line(&b, 599);
        h.line(&b, later);
        b.move_to(b.line_start(600), false);
        b.insert("/*");
        h.invalidate(b.take_edited_line().unwrap(), &b);
        // The later line is kept as stale spans until the re-parse replaces them.
        assert!(h.cached(599).is_some() && h.cached(later).is_some());
        wait_for_worker(&h, &b);
        assert_matches_sequential(&mut h, &b);
        assert_store_matches_sequential(&h, &b);
    }

    #[test]
    fn test_stale_generation_is_dropped() {
        let (mut h, b) = hl("a.rs", include_str!("editor.rs"));
        let stale = lock(&h.shared).generation;
        h.invalidate(0, &b);
        parse_in_background(&h.shared, stale, b.rope(), h.theme);
        assert_eq!(checkpoints(&h), 1);
        parse_in_background(&h.shared, stale + 1, b.rope(), h.theme);
        assert_eq!(checkpoints(&h), all_checkpoints(&b));
    }

    #[test]
    fn test_far_line_parses_at_most_n_lines_once_worker_passed() {
        let b = rust_buffer(&generated(10_000));
        let mut h = Highlighter::for_buffer(&b);
        wait_for_worker(&h, &b);
        let mut calls = 0;
        while h.line_within(&b, 9_000, &mut zero()).is_none() {
            calls += 1;
        }
        assert!(calls < CHECKPOINT_LINES, "{calls} lines parsed");
        let (mut fresh, _) = big();
        assert_eq!(h.cached(9_000).as_deref(), Some(fresh.line(&b, 9_000)));
    }

    /// Run with `cargo test --release jump_speed -- --ignored --nocapture`: time from opening a
    /// 100k-line file until a line near the end is coloured, at 8 ms of UI parsing per frame.
    #[test]
    #[ignore]
    fn jump_speed() {
        const FRAME: Duration = Duration::from_millis(16);
        let b = rust_buffer(&generated(100_000));
        let target = 99_990;
        let jump = |mut h: Highlighter| {
            let t = Instant::now();
            let mut frames = 0;
            loop {
                frames += 1;
                let frame = Instant::now();
                if h.line_within(&b, target, &mut Budget::new(Duration::from_millis(8)))
                    .is_some()
                {
                    break (t.elapsed().as_secs_f64(), frames, h);
                }
                std::thread::sleep(FRAME.saturating_sub(frame.elapsed()));
            }
        };
        let (secs, frames, _) = jump(Highlighter::for_path(Some(Path::new("a.rs")), ""));
        println!("UI thread only: {secs:.2}s, {frames} frames");
        let (secs, frames, h) = jump(Highlighter::for_buffer(&b));
        println!("with background parser, jump at open: {secs:.2}s, {frames} frames");
        drop(h);
        let h = Highlighter::for_buffer(&b);
        wait_for_worker(&h, &b);
        let (secs, frames, _) = jump(h);
        println!(
            "after the background parser finished: {:.1}ms, {frames} frames",
            secs * 1e3
        );
    }

    fn zero() -> Budget {
        Budget::new(Duration::ZERO)
    }

    #[test]
    fn test_line_within_zero_budget_parses_one_line() {
        let (mut h, b) = big();
        let mut budget = zero();
        assert!(h.line_within(&b, 5000, &mut budget).is_none());
        assert!(h.pending());
        assert!(h.cached(0).is_some());
        assert!(h.cached(1).is_none());
    }

    #[test]
    fn test_line_within_shared_spent_budget_parses_nothing_more() {
        let (mut h, b) = big();
        let mut budget = zero();
        assert!(h.line_within(&b, 5000, &mut budget).is_none());
        assert!(h.line_within(&b, 5001, &mut budget).is_none());
        assert!(h.cached(1).is_none());
    }

    #[test]
    fn test_line_within_resumes_and_matches_line() {
        let (mut h, b) = big();
        let mut frames = 0;
        let got = loop {
            frames += 1;
            if let Some(s) = h.line_within(&b, 5000, &mut zero()) {
                break s.to_vec();
            }
        };
        assert!(!h.pending());
        assert_eq!(frames, 5001);
        let (mut fresh, _) = big();
        assert_eq!(got, fresh.line(&b, 5000));
        // Line 30 is inside the block comment: one comment-colored span.
        assert_eq!(h.cached(30).map(|s| s.len()), Some(1));
    }

    #[test]
    fn test_line_within_generous_budget_reaches_line() {
        let (mut h, b) = big();
        let mut budget = Budget::new(Duration::from_secs(600));
        let got = h.line_within(&b, 5000, &mut budget).map(<[Span]>::to_vec);
        let (mut fresh, _) = big();
        assert_eq!(got.as_deref(), Some(fresh.line(&b, 5000)));
    }

    #[test]
    fn test_frame_budget_const_starts_on_first_use() {
        let (mut h, b) = big();
        let mut budget = FRAME_BUDGET;
        assert!(h.line_within(&b, 0, &mut budget).is_some());
    }

    #[test]
    fn test_cached_none_before_parse_some_after() {
        let (mut h, b) = big();
        assert!(h.cached(10).is_none());
        h.line(&b, 9);
        let parsed = h.line_within(&b, 10, &mut zero()).map(<[Span]>::to_vec);
        assert_eq!(h.cached(10), parsed);
        assert!(h.cached(11).is_none());
    }

    #[test]
    fn test_cached_line_costs_no_budget() {
        let (mut h, b) = big();
        h.line(&b, 200);
        let mut budget = zero();
        // Spend the free first line, then cached lines still come back.
        assert!(h.line_within(&b, 201, &mut budget).is_some());
        assert!(h.line_within(&b, 200, &mut budget).is_some());
        assert!(h.line_within(&b, 100, &mut budget).is_some());
        assert!(!h.pending());
    }

    #[test]
    fn test_invalidate_reparses_only_from_edit() {
        let (mut h, b) = big();
        h.line(&b, 9_999);
        h.invalidate(9_990, &b);
        let mut calls = 0;
        while h.line_within(&b, 9_999, &mut zero()).is_none() {
            calls += 1;
        }
        assert_eq!(calls, 9);
    }

    #[test]
    fn test_line_within_past_end_is_free_and_empty() {
        let (mut h, b) = big();
        let mut budget = zero();
        h.line_within(&b, 0, &mut budget);
        assert_eq!(
            h.line_within(&b, 20_000, &mut budget).map(<[Span]>::len),
            Some(0)
        );
    }

    /// Run with `cargo test --release parse_speed -- --ignored --nocapture` for throughput.
    #[test]
    #[ignore]
    fn parse_speed() {
        let (mut h, b) = big();
        let t = std::time::Instant::now();
        h.line(&b, 9_999);
        let secs = t.elapsed().as_secs_f64();
        println!("10k lines in {secs:.3}s = {:.0} lines/s", 10_000.0 / secs);
    }

    #[test]
    fn test_line_past_end_is_empty() {
        let (mut h, b) = hl("a.rs", "x");
        assert!(h.line(&b, 5).is_empty());
    }

    #[test]
    fn syntax_names_round_trip_and_skip_hidden() {
        let names = syntax_names();
        assert!(names.contains(&"Rust") && names.contains(&"Plain Text"));
        for n in &names {
            let s = find_syntax(n).expect("listed name is found");
            assert_eq!(s.name, *n);
            assert!(!s.hidden);
        }
        assert!(find_syntax("No Such Syntax").is_none());
        assert!(find_syntax("rust").is_none(), "exact names only");
    }

    #[test]
    fn forced_syntax_survives_rebuild_until_path_changes() {
        let mut b = rust_buffer("fn main() {}");
        assert_eq!(Highlighter::for_buffer(&b).syntax_name(), "Rust");
        assert!(Highlighter::forced(&b, "Nope").is_none());
        let h = Highlighter::forced(&b, "Python").unwrap();
        assert_eq!(h.syntax_name(), "Python");
        let h = h.rebuild(&b); // reload / theme change
        assert_eq!(h.syntax_name(), "Python");
        b.path = Some("b.rs".into()); // save as
        assert_eq!(h.rebuild(&b).syntax_name(), "Rust");
        // An untitled buffer keeps its choice while it stays untitled.
        let u = Buffer::from_str("x = 1");
        let h = Highlighter::forced(&u, "Python").unwrap();
        assert_eq!(h.rebuild(&u).syntax_name(), "Python");
    }
}
