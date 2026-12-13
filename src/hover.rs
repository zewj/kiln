//! Sublime's definition hover popup (`show_definitions`) and Goto Reference (Shift+F12).

use crate::editor::{Editor, ui};
use crate::findinfiles::{self, Generation, Hit};
use crate::index::Entry;
use crate::project::Roots;
use gpui::{
    App, AsyncApp, Bounds, Context, Focusable, KeyBinding, MouseButton, Pixels, Point,
    Subscription, WeakEntity, Window, actions, anchored, deferred, div, point, prelude::*, px,
};
use regex::Regex;
use std::{
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

actions!(hover, [GotoReference]);

/// The popup's pick: open this definition as Goto Definition would.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = hover, no_json)]
pub struct OpenDefinition(pub Entry);

pub fn key_bindings() -> Vec<KeyBinding> {
    vec![KeyBinding::new(
        "shift-f12",
        GotoReference,
        Some("Workspace"),
    )]
}

/// How long the mouse rests on a word before its definitions show.
const DELAY: Duration = Duration::from_millis(500);

/// Most references Goto Reference lists.
pub const MAX_REFS: usize = 2000;
/// Most definitions the popup lists; the rest are counted.
pub const MAX_DEFS: usize = 8;

/// The identifier char range of `line` that char column `col` is on; none between words.
pub fn word_range(line: &str, col: usize) -> Option<Range<usize>> {
    let chars: Vec<char> = line.chars().collect();
    let is_word = |i: &usize| {
        chars
            .get(*i)
            .is_some_and(|c| c.is_alphanumeric() || *c == '_')
    };
    if !is_word(&col) {
        return None;
    }
    let start = (0..col).rev().take_while(is_word).last().unwrap_or(col);
    let end = (col..chars.len()).take_while(is_word).count() + col;
    Some(start..end)
}

/// Chars either side of the column `word_near` looks at; a longer word is cut there.
const NEAR: usize = 256;

/// The word at char `col` of `line` and its char range there, reading only `NEAR` chars either
/// side, so hovering a long (minified) line doesn't copy it whole.
pub fn word_near(line: ropey::RopeSlice, col: usize) -> Option<(Range<usize>, String)> {
    let lo = col.saturating_sub(NEAR);
    let hi = (col + NEAR).min(line.len_chars());
    if lo >= hi {
        return None;
    }
    let text = line.slice(lo..hi).to_string();
    let r = word_range(&text, col - lo)?;
    let word = text.chars().skip(r.start).take(r.len()).collect();
    Some((r.start + lo..r.end + lo, word))
}

/// The longest word or selection Goto Reference looks for, in chars.
pub const MAX_WORD: usize = 1000;

/// Whole-word, case-sensitive matches of `word`; an error if it is too long to compile.
pub fn word_regex(word: &str) -> Result<Regex, regex::Error> {
    // `\b` is Unicode-aware, as `word_range` is; '_' and digits are word chars. Only a word-char
    // edge gets one, so a selection like `foo()` still matches.
    let edge = |c: Option<char>| match c {
        Some(c) if c.is_alphanumeric() || c == '_' => r"\b",
        _ => "",
    };
    let (start, end) = (edge(word.chars().next()), edge(word.chars().last()));
    Regex::new(&format!("{start}{}{end}", regex::escape(word)))
}

/// References (`word_regex` matches) under `roots`, at most `MAX_REFS`, and whether more were
/// cut; `None` once generation `n` is superseded.
pub fn references(
    roots: &Roots,
    re: &Regex,
    generation: &Generation,
    n: u64,
) -> Option<(Vec<Hit>, bool)> {
    findinfiles::search_limited(roots, re, generation, n, MAX_REFS)
}

/// The popup's definitions: sorted, without repeats, at most `MAX_DEFS`, and how many more.
pub fn popup_defs(mut found: Vec<Entry>) -> (Vec<Entry>, usize) {
    found.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
    found.dedup_by(|a, b| (&a.path, a.line) == (&b.path, b.line));
    let more = found.len().saturating_sub(MAX_DEFS);
    found.truncate(MAX_DEFS);
    (found, more)
}

/// A definition's line in the popup: "path:LINE", 1-based.
pub fn def_label(e: &Entry) -> String {
    format!("{}:{}", e.path, e.line + 1)
}

/// The workspace's index lookup: the definitions of a word, or `None` while still indexing.
pub type Lookup = Rc<dyn Fn(&str, &mut App) -> Option<Vec<Entry>>>;

/// An editor's hover state. Per mouse move only the resting point is stored; the index is asked
/// once the mouse has rested for `DELAY`.
#[derive(Default)]
pub struct Hover {
    /// Bumped per move and per dismissal: a lookup started under an older one is dropped.
    generation: u64,
    /// Where the mouse rests over the text, and since when.
    at: Option<(Point<Pixels>, Instant)>,
    /// A timer is waiting for the mouse to rest.
    waiting: bool,
    pub lookup: Option<Lookup>,
    shown: Option<Shown>,
    /// The mouse is over the popup.
    over: bool,
    /// Hides the popup on any keystroke; taken on the first popup.
    keys: Option<Subscription>,
}

struct Shown {
    /// The hovered word on screen; the popup sits flush under it.
    word: Bounds<Pixels>,
    defs: Vec<Entry>,
    more: usize,
}

impl Hover {
    /// Hide the popup and forget the resting point; true if a popup was showing.
    pub fn dismiss(&mut self) -> bool {
        self.generation += 1;
        self.at = None;
        self.over = false;
        self.shown.take().is_some()
    }

    /// The mouse left the text area (perhaps for the popup): stop waiting, keep the popup.
    pub fn left(&mut self) {
        self.generation += 1;
        self.at = None;
    }
}

/// The mouse left the text area: keep the popup only if it went onto the popup (or the word).
/// Deferred, so the popup's own hover event has landed first.
pub fn left_text(ed: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    ed.hover.left();
    if ed.hover.shown.is_none() {
        return;
    }
    cx.defer_in(window, |ed, window, cx| {
        let pos = window.mouse_position();
        let h = &mut ed.hover;
        if !h.over && h.shown.as_ref().is_some_and(|s| !s.word.contains(&pos)) {
            h.dismiss();
            cx.notify();
        }
    });
}

/// The mouse moved over the text area: hide a popup it moved off, and (re)start the rest timer.
pub fn mouse_moved(ed: &mut Editor, pos: Point<Pixels>, pressed: bool, cx: &mut Context<Editor>) {
    let on = crate::settings::get(cx).show_definitions;
    let h = &mut ed.hover;
    if let Some(s) = &h.shown {
        if s.word.contains(&pos) {
            return;
        }
        h.dismiss();
        cx.notify();
    }
    if pressed || !on || h.lookup.is_none() {
        h.left();
        return;
    }
    h.generation += 1;
    h.at = Some((pos, Instant::now()));
    if !std::mem::replace(&mut h.waiting, true) {
        cx.spawn(async move |this, cx| rest(this, cx).await)
            .detach();
    }
}

/// Sleep until the mouse has rested `DELAY`, then look its word up and show the popup.
async fn rest(this: WeakEntity<Editor>, cx: &mut AsyncApp) -> Option<()> {
    let (pos, generation) = loop {
        let step = this
            .update(cx, |ed, _| {
                let h = &mut ed.hover;
                let wait = h.at.and_then(|(_, t)| DELAY.checked_sub(t.elapsed()));
                match (h.at, wait) {
                    (Some(_), Some(d)) if !d.is_zero() => Ok(d),
                    (at, _) => {
                        h.waiting = false;
                        Err(at.map(|(pos, _)| (pos, h.generation)))
                    }
                }
            })
            .ok()?;
        match step {
            Ok(d) => cx.background_executor().timer(d).await,
            Err(fire) => break fire?,
        }
    };
    // Three steps, so the workspace is never asked from inside this editor's update.
    let (word, bounds, lookup) = this
        .update(cx, |ed, _| {
            let (word, bounds) = ed.hover_word(pos)?;
            Some((word, bounds, ed.hover.lookup.clone()?))
        })
        .ok()??;
    let found = cx.update(|cx| lookup(&word, cx))?;
    if found.is_empty() {
        return None;
    }
    let (defs, more) = popup_defs(found);
    this.update(cx, |ed, cx| {
        if ed.hover.generation != generation {
            return;
        }
        if ed.hover.keys.is_none() {
            let me = cx.weak_entity();
            ed.hover.keys = Some(cx.intercept_keystrokes(move |_, _, cx| {
                me.update(cx, |ed, cx| {
                    if ed.hover.dismiss() {
                        cx.notify();
                    }
                })
                .ok();
            }));
        }
        ed.hover.shown = Some(Shown {
            word: bounds,
            defs,
            more,
        });
        cx.notify();
    })
    .ok()
}

/// The popup, drawn over everything under the hovered word.
pub fn popup(ed: &Editor, cx: &mut Context<Editor>) -> Option<impl IntoElement + use<>> {
    let s = ed.hover.shown.as_ref()?;
    let rows = s.defs.iter().map(|e| {
        let pick = e.clone();
        div()
            .px_2()
            .cursor_pointer()
            .text_color(ui(|u| u.accent))
            .hover(|st| st.bg(ui(|u| u.selection)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |ed, _, window, cx| {
                    ed.hover.dismiss();
                    cx.notify();
                    // The hovered pane first, so the jump starts there and opens in it; two frames
                    // on, as Ctrl+Alt+click does, once the workspace has seen the focus.
                    window.focus(&ed.focus_handle(cx), cx);
                    let pick = pick.clone();
                    window.on_next_frame(move |window, _| {
                        window.on_next_frame(move |window, cx| {
                            window.dispatch_action(Box::new(OpenDefinition(pick)), cx)
                        })
                    });
                }),
            )
            .child(def_label(e))
    });
    let more = (s.more > 0).then(|| {
        div()
            .px_2()
            .text_color(ui(|u| u.dim))
            .child(format!("+{} more", s.more))
    });
    let body = div()
        .id("definitions-popup")
        .occlude()
        .py_1()
        .min_w(px(160.))
        .bg(ui(|u| u.chrome))
        .border_1()
        .border_color(ui(|u| u.border))
        .rounded_md()
        .shadow_lg()
        .text_size(px(13.))
        .text_color(ui(|u| u.fg))
        // Off the popup and not back on the word: gone.
        .on_hover(cx.listener(|ed, hovered: &bool, window, cx| {
            ed.hover.over = *hovered;
            let pos = window.mouse_position();
            let off = |s: &Shown| !s.word.contains(&pos);
            if !hovered && ed.hover.shown.as_ref().is_some_and(off) {
                ed.hover.dismiss();
                cx.notify();
            }
        }))
        .on_scroll(cx.listener(|ed, _, _, cx| {
            ed.hover.dismiss();
            cx.notify();
        }))
        .on_mouse_down_out(cx.listener(|ed, _, _, cx| {
            ed.hover.dismiss();
            cx.notify();
        }))
        .child(div().px_2().text_color(ui(|u| u.dim)).child("Definitions:"))
        .children(rows)
        .children(more);
    let at = point(s.word.left(), s.word.bottom());
    Some(deferred(anchored().position(at).snap_to_window().child(body)).with_priority(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn entry(path: &str, line: usize) -> Entry {
        Entry {
            path: path.into(),
            line,
            name: "fn open".into(),
        }
    }

    #[test]
    fn word_range_is_the_identifier_under_the_column() {
        assert_eq!(word_range("let foo_1 = x;", 4), Some(4..9));
        assert_eq!(word_range("let foo_1 = x;", 8), Some(4..9));
        assert_eq!(word_range("let foo_1 = x;", 6), Some(4..9));
    }

    #[test]
    fn word_range_is_none_off_words() {
        // Just after a word (where the caret rule would still take it), on spaces, past the end.
        assert_eq!(word_range("let foo = x;", 7), None);
        assert_eq!(word_range("a  b", 1), None);
        assert_eq!(word_range("foo", 3), None);
        assert_eq!(word_range("", 0), None);
    }

    #[test]
    fn word_range_counts_chars_not_bytes() {
        assert_eq!(word_range("\u{e9}\u{e9} caf\u{e9}", 4), Some(3..7));
    }

    #[test]
    fn word_regex_matches_whole_words_only_case_sensitively() {
        let re = word_regex("foo").unwrap();
        assert!(re.is_match("x = foo(1)"));
        assert!(re.is_match("foo"));
        for s in ["foobar", "_foo", "foo_", "foo1", "Foo", "FOO"] {
            assert!(!re.is_match(s), "{s}");
        }
        // Regex characters in the word are literal.
        assert!(!word_regex("a.b").unwrap().is_match("axb"));
    }

    #[test]
    fn word_regex_bounds_only_word_char_edges() {
        // A selection that starts or ends in punctuation still matches.
        assert!(word_regex("foo()").unwrap().is_match("x = foo();"));
        assert!(!word_regex("foo()").unwrap().is_match("x = xfoo();"));
        assert!(word_regex("-x").unwrap().is_match("a -x b"));
        assert!(!word_regex("-x").unwrap().is_match("a -xy"));
    }

    #[test]
    fn popup_defs_sort_dedup_and_cap() {
        let found = vec![entry("b.rs", 3), entry("a.rs", 9), entry("b.rs", 3)];
        let (defs, more) = popup_defs(found);
        assert_eq!(defs, [entry("a.rs", 9), entry("b.rs", 3)]);
        assert_eq!(more, 0);
        let many = (0..MAX_DEFS + 3).map(|i| entry("a.rs", i)).collect();
        let (defs, more) = popup_defs(many);
        assert_eq!((defs.len(), more), (MAX_DEFS, 3));
    }

    #[test]
    fn def_label_is_path_and_1_based_line() {
        assert_eq!(def_label(&entry("src/a.rs", 0)), "src/a.rs:1");
    }

    #[test]
    fn references_find_whole_words_skip_binary_and_excluded_and_stop_when_superseded() {
        let root = std::env::temp_dir().join(format!("kiln-refs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (f, body) in [
            (
                "src/a.rs",
                &b"fn open() {}\nlet reopen = 1;\n  open();\n"[..],
            ),
            ("bin.dat", b"open\0"),
            ("target/x.rs", b"open"),
            ("b.txt", b"Open open_all\nx.open\n"),
        ] {
            let p = root.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        }
        let g = Generation::default();
        let n = g.next();
        let ex = crate::project::Excludes::from_settings(&Default::default());
        let roots = Roots::single(root.clone(), ex);
        let re = word_regex("open").unwrap();
        let got = references(&roots, &re, &g, n);
        g.next();
        let stale = references(&roots, &re, &g, n);
        fs::remove_dir_all(&root).unwrap();
        let (hits, capped) = got.unwrap();
        let at: Vec<_> = hits
            .iter()
            .map(|h| (h.path.as_str(), h.line, h.col))
            .collect();
        assert_eq!(
            at,
            [("b.txt", 1, 2), ("src/a.rs", 0, 3), ("src/a.rs", 2, 2)]
        );
        assert!(!capped);
        assert!(stale.is_none());
    }

    #[test]
    fn word_near_reads_a_window_of_a_long_line() {
        let rope = ropey::Rope::from_str("x\u{e9} foo_1 bar\n");
        let line = rope.line(0);
        assert_eq!(word_near(line, 4), Some((3..8, "foo_1".into())));
        assert_eq!(word_near(line, 2), None);
        assert_eq!(word_near(line, 11), Some((9..12, "bar".into())));
        assert_eq!(word_near(line, 12), None);
        assert_eq!(word_near(line, 999), None);
        // A long line: the word far in is found at its real columns.
        let long = format!("{}needle {}", ". ".repeat(50_000), "y".repeat(1000));
        let rope = ropey::Rope::from_str(&long);
        assert_eq!(
            word_near(rope.line(0), 100_003),
            Some((100_000..100_006, "needle".into()))
        );
        // A word longer than the window is cut at it.
        let (r, w) = word_near(rope.line(0), 100_500).unwrap();
        assert_eq!((r, w.len()), (100_244..100_756, 512));
    }

    /// Review 8: Goto Reference takes any one-line selection as the word, and `word_regex`
    /// `expect`s the compiled literal; a selection of about 320 KB or more (one minified line) is
    /// over the regex size limit and panics, on the background task Shift+F12 starts.
    #[test]
    fn review8_word_regex_of_a_long_selection_does_not_panic() {
        let long = "ab ".repeat(140_000);
        let r = std::panic::catch_unwind(|| word_regex(long.trim()).map(|re| re.as_str().len()));
        assert!(r.is_ok(), "word_regex panicked on a 420 KB selection");
        assert!(r.unwrap().is_err());
    }
}
