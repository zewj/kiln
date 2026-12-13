//! Syntax highlighting with syntect, cached per line. No UI code lives here.

use crate::buffer::Buffer;
use std::{
    path::Path,
    sync::LazyLock,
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

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
pub static THEME: LazyLock<Theme> = LazyLock::new(|| {
    ThemeSet::load_defaults()
        .themes
        .remove("base16-ocean.dark")
        .expect("bundled theme")
});

// shortcut: keeps parser state for every line up to the last one shown, so memory grows with file
// size. Checkpoint states every N lines if memory matters (not for speed: clones are ~10% of
// parse time), and highlight in a background thread if catching up on large files gets slow.
pub struct Highlighter {
    styler: Styler<'static>,
    /// `states[i]` is the parser state at the start of line `i`; always `spans.len() + 1` long.
    states: Vec<(ParseState, HighlightState)>,
    spans: Vec<Vec<Span>>,
    /// The last `line_within` call ran out of budget.
    ran_out: bool,
}

/// Longer lines are drawn as plain text (minified files).
pub const MAX_LINE_BYTES: usize = 4096;
/// Bigger files are drawn as plain text.
pub const MAX_FILE_CHARS: usize = 5_000_000;
/// Parse time `line_within` may spend per frame: half a 60 Hz frame. Release parses ~21k dense
/// Rust lines/s (`parse_speed`), so ~170 lines a frame.
pub const FRAME_TIME: Duration = Duration::from_millis(8);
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
    pub fn for_buffer(b: &Buffer) -> Self {
        if b.len_chars() > MAX_FILE_CHARS {
            Self::for_path(None, "")
        } else {
            Self::for_path(b.path.as_deref(), &b.line_text(0))
        }
    }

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
            states: vec![start],
            spans: vec![],
            ran_out: false,
        }
    }

    /// Forget everything from `line` on; call after an edit touching `line`.
    pub fn invalidate(&mut self, line: usize) {
        self.spans.truncate(line);
        self.states.truncate(line + 1);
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
    /// Cached lines are free.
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
        while self.spans.len() <= line {
            if !budget.allows() {
                self.ran_out = true;
                return None;
            }
            self.parse_next(buf);
        }
        Some(&self.spans[line])
    }

    /// Spans for `line` if already parsed; never parses (for the minimap).
    #[allow(dead_code)] // shortcut: remove once the minimap uses it
    pub fn cached(&self, line: usize) -> Option<&[Span]> {
        self.spans.get(line).map(Vec::as_slice)
    }

    /// Whether the most recent `line_within` call ran out of budget. Describes that call only:
    /// a later call that hits the cache clears it.
    #[cfg(test)]
    pub fn pending(&self) -> bool {
        self.ran_out
    }

    fn parse_next(&mut self, buf: &Buffer) {
        let i = self.spans.len();
        let text = buf.line_text(i);
        let line_len = text.len();
        let (mut ps, mut hs) = self.states[i].clone();
        if line_len > MAX_LINE_BYTES {
            // Too slow to parse on every keystroke: draw plain, carry the state past it.
            self.spans.push(vec![(line_len, self.styler.get_default())]);
            self.states.push((ps, hs));
            return;
        }
        let with_nl = text + "\n"; // the newline syntax set expects it
        let ops = ps.parse_line(&with_nl, &SYNTAXES).unwrap_or_default();
        let spans = RangedHighlightIterator::new(&mut hs, &ops, &with_nl, &self.styler)
            .filter_map(|(style, _, r)| {
                let len = r.end.min(line_len).saturating_sub(r.start);
                (len > 0).then_some((len, style))
            })
            .collect();
        self.spans.push(spans);
        self.states.push((ps, hs));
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
        h.invalidate(b.take_edited_line().unwrap());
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

    /// 10k lines with an open block comment on line 1 so carried parser state matters.
    fn big() -> (Highlighter, Buffer) {
        let mut text = String::from("fn a() {}\n/*\n");
        for i in 0..9_998 {
            text += &format!("let x{i} = \"s\"; // c\n");
            if i == 50 {
                text += "*/\n";
            }
        }
        hl("a.rs", text.trim_end())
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
        h.invalidate(9_990);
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
