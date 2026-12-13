//! Syntax highlighting with syntect, cached per line. No UI code lives here.
//!
//! A background thread parses the whole file once and publishes the parser state every
//! `CHECKPOINT_LINES` lines. Drawing a line parses on the UI thread from the nearest known
//! state at or above it, so a jump deep into a big file costs at most that many lines once
//! the thread has passed it.

use crate::buffer::Buffer;
use ropey::Rope;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use syntect::{
    highlighting::{
        HighlightState, Highlighter as Styler, RangedHighlightIterator, Style, Theme, ThemeSet,
    },
    parsing::{ParseState, ScopeStack, SyntaxSet},
};

/// A run of `len` bytes drawn in one style.
pub type Span = (usize, Style);

/// Parser state at the start of a line.
type State = (ParseState, HighlightState);

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
pub static THEME: LazyLock<Theme> = LazyLock::new(|| {
    ThemeSet::load_defaults()
        .themes
        .remove("base16-ocean.dark")
        .expect("bundled theme")
});

/// The background parser publishes a state every this many lines.
pub const CHECKPOINT_LINES: usize = 128;

/// States the background parser has published: `states[k]` is the state at the start of line
/// `k * CHECKPOINT_LINES`. `states[0]` is always there.
struct Checkpoints {
    /// Bumped on every edit; a parser started for an older generation stops at its next push.
    generation: u64,
    states: Vec<State>,
}

type Shared = Arc<Mutex<Checkpoints>>;

fn lock(shared: &Shared) -> MutexGuard<'_, Checkpoints> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

// shortcut: keeps the end state of every line the UI parsed, so memory grows with how much of
// the file was shown. Drop states away from the view if memory matters.
pub struct Highlighter {
    styler: Styler<'static>,
    /// Lines the UI parsed: spans and the parser state at the end of the line.
    lines: BTreeMap<usize, (Vec<Span>, State)>,
    shared: Shared,
    /// The background parser; `None` when there is none (`for_path`, huge files).
    worker: Option<JoinHandle<()>>,
    /// The last `line_within` call ran out of budget or waited on the background parser.
    ran_out: bool,
}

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
        if b.len_chars() > MAX_FILE_CHARS {
            Self::for_path(None, "")
        } else {
            let mut h = Self::for_path(b.path.as_deref(), &b.line_text(0));
            h.spawn_worker(b);
            h
        }
    }

    /// Highlighter without a background parser: lines are parsed on demand, in order.
    pub fn for_path(path: Option<&Path>, first_line: &str) -> Self {
        // Syntaxes list whole names like "Makefile" among their extensions, so try the name first.
        let by = |part: Option<&std::ffi::OsStr>| {
            part.and_then(|s| SYNTAXES.find_syntax_by_extension(&s.to_string_lossy()))
        };
        let syntax = by(path.and_then(|p| p.file_name()))
            .or_else(|| by(path.and_then(|p| p.extension())))
            .or_else(|| SYNTAXES.find_syntax_by_first_line(first_line))
            .unwrap_or_else(|| SYNTAXES.find_syntax_plain_text());
        let styler = Styler::new(&THEME);
        let start = (
            ParseState::new(syntax),
            HighlightState::new(&styler, ScopeStack::new()),
        );
        Self {
            styler,
            lines: BTreeMap::new(),
            shared: Arc::new(Mutex::new(Checkpoints {
                generation: 0,
                states: vec![start],
            })),
            worker: None,
            ran_out: false,
        }
    }

    /// Start a background parser for the current generation from the last checkpoint.
    fn spawn_worker(&mut self, b: &Buffer) {
        let shared = self.shared.clone();
        let generation = lock(&shared).generation;
        let rope = b.rope().clone(); // O(1): shares the tree
        self.worker = std::thread::Builder::new()
            .name("highlight".into())
            .spawn(move || parse_in_background(&shared, generation, &rope))
            .ok(); // no thread: the UI parses everything itself, as without a worker
    }

    fn worker_running(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| !w.is_finished())
    }

    /// Forget everything from `line` on; call after an edit touching `line`, with the edited
    /// buffer. Restarts the background parser from the last checkpoint before `line`.
    pub fn invalidate(&mut self, line: usize, b: &Buffer) {
        drop(self.lines.split_off(&line));
        {
            let mut c = lock(&self.shared);
            c.generation += 1;
            c.states.truncate(line / CHECKPOINT_LINES + 1);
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
        if line >= buf.len_lines() {
            return Some(&[]);
        }
        if !self.lines.contains_key(&line) {
            let Some((mut i, mut state)) = self.start_for(line) else {
                self.ran_out = true;
                return None;
            };
            while i <= line {
                if !budget.allows() {
                    self.ran_out = true;
                    return None;
                }
                let spans = parse_line(&line_text(buf.rope(), i), &mut state, &self.styler);
                self.lines.insert(i, (spans, state.clone()));
                i += 1;
            }
        }
        self.cached(line)
    }

    /// The latest known state at or before the start of `line`: the end of a UI-parsed line or a
    /// checkpoint. `None` while that is too far back and the background parser will get there.
    fn start_for(&self, line: usize) -> Option<(usize, State)> {
        let ui = self.lines.range(..line).next_back();
        let (start, state) = {
            let c = lock(&self.shared);
            let k = (line / CHECKPOINT_LINES).min(c.states.len() - 1);
            match ui {
                Some((&l, (_, s))) if l + 1 >= k * CHECKPOINT_LINES => (l + 1, s.clone()),
                _ => (k * CHECKPOINT_LINES, c.states[k].clone()),
            }
        };
        (line - start < CHECKPOINT_LINES || !self.worker_running()).then_some((start, state))
    }

    /// Spans for `line` if already parsed; never parses (for the minimap).
    pub fn cached(&self, line: usize) -> Option<&[Span]> {
        self.lines.get(&line).map(|(s, _)| s.as_slice())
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

/// `Buffer::line_text` on a rope, so both threads parse exactly the same text.
fn line_text(rope: &Rope, line: usize) -> String {
    let start = rope.line_to_char(line);
    let end = if line + 1 < rope.len_lines() {
        rope.line_to_char(line + 1) - 1
    } else {
        rope.len_chars()
    };
    rope.slice(start..end).to_string()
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

/// Parse `rope` from the last checkpoint to the end, publishing a state every
/// `CHECKPOINT_LINES` lines. Stops as soon as `generation` is stale.
fn parse_in_background(shared: &Shared, generation: u64, rope: &Rope) {
    let styler = Styler::new(&THEME);
    let (mut i, mut state) = {
        let c = lock(shared);
        if c.generation != generation {
            return;
        }
        let k = c.states.len() - 1;
        (k * CHECKPOINT_LINES, c.states[k].clone())
    };
    let lines = rope.len_lines();
    while i < lines {
        parse_line(&line_text(rope, i), &mut state, &styler);
        i += 1;
        if i % CHECKPOINT_LINES == 0 && i < lines {
            let mut c = lock(shared);
            if c.generation != generation || c.states.len() != i / CHECKPOINT_LINES {
                return;
            }
            c.states.push(state.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn checkpoints(h: &Highlighter) -> usize {
        lock(&h.shared).states.len()
    }

    fn all_checkpoints(b: &Buffer) -> usize {
        (b.len_lines() - 1) / CHECKPOINT_LINES + 1
    }

    /// Wait (bounded) until the background parser has published every checkpoint.
    fn wait_for_worker(h: &Highlighter, b: &Buffer) {
        let deadline = Instant::now() + Duration::from_secs(120);
        while checkpoints(h) < all_checkpoints(b) {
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
        h.line(&b, 599);
        h.line(&b, 700);
        b.move_to(b.line_start(600), false);
        b.insert("/*");
        h.invalidate(b.take_edited_line().unwrap(), &b);
        assert!(h.cached(599).is_some() && h.cached(700).is_none());
        wait_for_worker(&h, &b);
        assert_matches_sequential(&mut h, &b);
    }

    #[test]
    fn test_stale_generation_is_dropped() {
        let (mut h, b) = hl("a.rs", include_str!("editor.rs"));
        let stale = lock(&h.shared).generation;
        h.invalidate(0, &b);
        parse_in_background(&h.shared, stale, b.rope());
        assert_eq!(checkpoints(&h), 1);
        parse_in_background(&h.shared, stale + 1, b.rope());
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
        assert_eq!(h.cached(9_000), Some(fresh.line(&b, 9_000)));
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
        assert_eq!(h.cached(30).map(<[Span]>::len), Some(1));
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
        assert_eq!(h.cached(10).map(<[Span]>::to_vec), parsed);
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
}
