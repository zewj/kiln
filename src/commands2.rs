//! More Sublime editing commands: text helpers, the clipboard history and macros.
//! The `Buffer` methods that use these live in buffer.rs.

use gpui::{
    Action, App, BorderStyle, Bounds, Global, PaintQuad, Pixels, Subscription, actions, point, px,
    rgb, size,
};

actions!(
    editor,
    [
        ConvertToSnakeCase,
        ConvertToCamelCase,
        ConvertToPascalCase,
        ConvertToKebabCase,
        ConvertToUpperSnakeCase,
        Rot13,
        Arithmetic,
        SetMark,
        SelectToMark,
        DeleteToMark,
        SwapWithMark,
        ClearMark,
        ShowScopeName,
        SortLinesCaseInsensitive,
        PermuteLinesReverse,
        PermuteLinesUnique,
        PermuteLinesShuffle,
        PermuteSelectionsSort,
        PermuteSelectionsReverse,
        PermuteSelectionsUnique,
        PermuteSelectionsShuffle,
    ]
);

/// Wrap Paragraph's width: the first ruler, else `wrap_width`, else 80.
pub fn wrap_paragraph_width(s: &crate::settings::Settings) -> usize {
    match (s.rulers.first(), s.wrap_width) {
        (Some(&r), _) if r > 0 => r,
        (_, w) if w > 0 => w,
        _ => 80,
    }
}

/// Columns the view wraps at: `window_cols`, or `wrap_width` when it is set and narrower.
pub fn wrap_cols(window_cols: usize, wrap_width: usize) -> usize {
    if wrap_width > 0 {
        window_cols.min(wrap_width)
    } else {
        window_cols
    }
}

pub fn swap_case(s: &str) -> String {
    s.chars()
        .flat_map(|c| -> Vec<char> {
            if c.is_uppercase() {
                c.to_lowercase().collect()
            } else {
                c.to_uppercase().collect()
            }
        })
        .collect()
}

/// Upper-case each word's first letter and lower-case the rest; an apostrophe inside a
/// word doesn't start a new one.
pub fn title_case(s: &str) -> String {
    let mut in_word = false;
    s.chars()
        .flat_map(|c| -> Vec<char> {
            let out = if in_word {
                c.to_lowercase().collect()
            } else {
                c.to_uppercase().collect()
            };
            in_word = c.is_alphanumeric() || is_mark(c) || (in_word && c == '\'');
            out
        })
        .collect()
}

/// A combining mark (the accent in "e\u{301}"): part of the word it follows.
pub fn is_mark(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}')
}

/// The words of an identifier or phrase: split at non-alphanumerics and at case changes
/// ("parseHTTPServer2" -> parse, HTTP, Server2).
fn words(s: &str) -> Vec<String> {
    let cs: Vec<char> = s.chars().collect();
    let mut out: Vec<String> = vec![];
    let mut cur = String::new();
    for (i, &c) in cs.iter().enumerate() {
        if !c.is_alphanumeric() && !is_mark(c) {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        // Case changes look past combining marks.
        let prev = cur.chars().rfind(|&p| !is_mark(p));
        let next = cs[i + 1..].iter().find(|&&n| !is_mark(n));
        let next_lower = next.is_some_and(|n| n.is_lowercase());
        let split = c.is_uppercase() && prev.is_some_and(|p| !p.is_uppercase() || next_lower);
        if split {
            out.push(std::mem::take(&mut cur));
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Rejoin each line's words with `sep`, each word through `word(index, word)`. Indentation and
/// trailing blanks stay; a line with no words is left alone.
fn recase(s: &str, sep: &str, word: impl Fn(usize, &str) -> String) -> String {
    s.split('\n')
        .map(|line| {
            let core = line.trim();
            let ws = words(core);
            if ws.is_empty() {
                return line.to_string();
            }
            let start = line.len() - line.trim_start().len();
            let joined: Vec<String> = ws.iter().enumerate().map(|(i, w)| word(i, w)).collect();
            format!(
                "{}{}{}",
                &line[..start],
                joined.join(sep),
                &line[start + core.len()..]
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn capitalised(w: &str) -> String {
    let lower = w.to_lowercase();
    let mut cs = lower.chars();
    cs.next()
        .map_or(String::new(), |c| c.to_uppercase().chain(cs).collect())
}

pub fn snake_case(s: &str) -> String {
    recase(s, "_", |_, w| w.to_lowercase())
}

pub fn kebab_case(s: &str) -> String {
    recase(s, "-", |_, w| w.to_lowercase())
}

pub fn camel_case(s: &str) -> String {
    recase(s, "", |i, w| {
        if i == 0 {
            w.to_lowercase()
        } else {
            capitalised(w)
        }
    })
}

pub fn pascal_case(s: &str) -> String {
    recase(s, "", |_, w| capitalised(w))
}

pub fn upper_snake_case(s: &str) -> String {
    recase(s, "_", |_, w| w.to_uppercase())
}

/// Rot13: ASCII letters 13 places on, everything else as is.
pub fn rot13(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'a'..='z' => ((c as u8 - b'a' + 13) % 26 + b'a') as char,
            'A'..='Z' => ((c as u8 - b'A' + 13) % 26 + b'A') as char,
            _ => c,
        })
        .collect()
}

// ---- Arithmetic ----

#[derive(Clone, Copy)]
enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    fn float(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
        }
    }
}

/// A recursive-descent parser over `+ - * / %`, parentheses, ints and floats.
struct Calc<'a> {
    s: &'a [u8],
    i: usize,
    depth: usize,
}

impl Calc<'_> {
    /// Deepest nesting of parentheses and signs, so no input can overflow the stack.
    const MAX_DEPTH: usize = 200;

    fn peek(&mut self) -> Option<u8> {
        while self.s.get(self.i).is_some_and(u8::is_ascii_whitespace) {
            self.i += 1;
        }
        self.s.get(self.i).copied()
    }

    fn expr(&mut self) -> Option<Num> {
        let mut v = self.term()?;
        while let Some(op @ (b'+' | b'-')) = self.peek() {
            self.i += 1;
            v = apply(op, v, self.term()?)?;
        }
        Some(v)
    }

    fn term(&mut self) -> Option<Num> {
        let mut v = self.unary()?;
        while let Some(op @ (b'*' | b'/' | b'%')) = self.peek() {
            self.i += 1;
            v = apply(op, v, self.unary()?)?;
        }
        Some(v)
    }

    fn unary(&mut self) -> Option<Num> {
        self.depth += 1;
        if self.depth > Self::MAX_DEPTH {
            return None;
        }
        let v = match self.peek()? {
            b'+' => {
                self.i += 1;
                self.unary()
            }
            b'-' => {
                self.i += 1;
                match self.unary()? {
                    Num::Int(i) => i.checked_neg().map(Num::Int),
                    Num::Float(f) => Some(Num::Float(-f)),
                }
            }
            b'(' => {
                self.i += 1;
                let v = self.expr()?;
                if self.peek()? != b')' {
                    return None;
                }
                self.i += 1;
                Some(v)
            }
            _ => {
                let start = self.i;
                while self
                    .s
                    .get(self.i)
                    .is_some_and(|c| c.is_ascii_digit() || *c == b'.')
                {
                    self.i += 1;
                }
                let t = std::str::from_utf8(&self.s[start..self.i]).ok()?;
                if t.contains('.') {
                    t.parse().ok().map(Num::Float)
                } else {
                    t.parse().ok().map(Num::Int)
                }
            }
        };
        self.depth -= 1;
        v
    }
}

fn apply(op: u8, a: Num, b: Num) -> Option<Num> {
    if let (Num::Int(x), Num::Int(y)) = (a, b) {
        return match op {
            b'+' => x.checked_add(y).map(Num::Int),
            b'-' => x.checked_sub(y).map(Num::Int),
            b'*' => x.checked_mul(y).map(Num::Int),
            b'%' => x.checked_rem(y).map(Num::Int),
            _ if y != 0 && x.checked_rem(y) == Some(0) => x.checked_div(y).map(Num::Int),
            _ => (y != 0).then(|| Num::Float(x as f64 / y as f64)),
        };
    }
    let (x, y) = (a.float(), b.float());
    let v = match op {
        b'+' => x + y,
        b'-' => x - y,
        b'*' => x * y,
        _ if y == 0. => return None,
        b'/' => x / y,
        _ => x % y,
    };
    v.is_finite().then_some(Num::Float(v))
}

/// Arithmetic: the value of `s` as an expression, or None if it isn't one.
pub fn arithmetic(s: &str) -> Option<String> {
    let mut p = Calc {
        s: s.as_bytes(),
        i: 0,
        depth: 0,
    };
    let v = p.expr()?;
    if p.peek().is_some() {
        return None;
    }
    Some(match v {
        Num::Int(i) => i.to_string(),
        // A whole float prints as an int: 1.5*2 is 3.
        Num::Float(f) if f.fract() == 0. && f.abs() < 1e15 => (f as i64).to_string(),
        Num::Float(f) => f.to_string(),
    })
}

// ---- Permute Lines / Selections ----

/// Drop repeats, keeping each first occurrence where it is.
pub fn unique<T: Eq + std::hash::Hash + Clone>(v: &mut Vec<T>) {
    let mut seen = std::collections::HashSet::new();
    v.retain(|x| seen.insert(x.clone()));
}

/// Fisher-Yates with a xorshift64 generator.
pub fn shuffle<T>(v: &mut [T], seed: u64) {
    let mut x = seed | 1; // xorshift is stuck at 0
    for i in (1..v.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.swap(i, (x % (i as u64 + 1)) as usize);
    }
}

/// A shuffle seed from the clock.
pub fn clock_seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
}

/// Stable sort ignoring case.
pub fn sort_ci<T: AsRef<str>>(v: &mut [T]) {
    v.sort_by_cached_key(|s| s.as_ref().to_lowercase());
}

/// (open, close) char indices of the quoted strings in `line`, per quote kind. Backslash
/// escapes and apostrophes between letters are skipped.
pub fn quote_pairs(line: &str) -> Vec<(usize, usize)> {
    let cs: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    for q in ['"', '\'', '`'] {
        let (mut open, mut esc) = (None, false);
        for (i, &c) in cs.iter().enumerate() {
            if std::mem::take(&mut esc) {
                continue;
            }
            if c == '\\' {
                esc = true;
                continue;
            }
            let inside_word = i > 0
                && i + 1 < cs.len()
                && cs[i - 1].is_alphanumeric()
                && cs[i + 1].is_alphanumeric();
            if c != q || (q == '\'' && inside_word) {
                continue;
            }
            match open.take() {
                Some(o) => out.push((o, i)),
                None => open = Some(i),
            }
        }
    }
    out
}

/// The leading indentation plus a line-comment marker and the spaces after it.
pub fn line_prefix(line: &str) -> &str {
    let indent = line.len() - line.trim_start().len();
    let rest = &line[indent..];
    // `#`, `--` and `;` need a space after them, so `#[derive]` or `--flag` isn't a comment.
    let spaced = |m: &str| {
        let next = rest[m.len()..].chars().next();
        m.starts_with('/') || next.is_none_or(char::is_whitespace)
    };
    let Some(m) = ["///", "//!", "//", "#", "--", ";"]
        .iter()
        .find(|m| rest.starts_with(**m) && spaced(m))
    else {
        return &line[..indent];
    };
    let after = &rest[m.len()..];
    let spaces = after.len() - after.trim_start_matches([' ', '\t']).len();
    &line[..indent + m.len() + spaces]
}

/// The words of `lines` (each line's own prefix dropped) refilled into lines of at most
/// `width` columns, each starting with the first line's prefix. A longer word gets a line.
pub fn rewrap(lines: &[&str], width: usize) -> String {
    let prefix = line_prefix(lines[0]);
    let cols = |s: &str| -> usize { s.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum() };
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for w in lines
        .iter()
        .flat_map(|l| l[line_prefix(l).len()..].split_whitespace())
    {
        if !cur.is_empty() && cols(&cur) + 1 + cols(w) <= width {
            cur.push(' ');
            cur.push_str(w);
        } else {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            cur = format!("{prefix}{w}");
        }
    }
    out.push(cur);
    out.join("\n")
}

/// A bookmark's gutter marker: a dot at the gutter's left edge `left`, on the row at `y`.
pub fn bookmark_dot(left: Pixels, y: Pixels, lh: Pixels) -> PaintQuad {
    let d = lh * 0.4;
    let at = point(left + px(4.), y + (lh - d) / 2.);
    let c = rgb(crate::editor::ACCENT);
    gpui::quad(
        Bounds::new(at, size(d, d)),
        d / 2.,
        c,
        px(0.),
        c,
        BorderStyle::Solid,
    )
}

/// The mark's gutter marker: a ring where a bookmark has a dot.
pub fn mark_ring(left: Pixels, y: Pixels, lh: Pixels) -> PaintQuad {
    let d = lh * 0.4;
    let at = point(left + px(4.), y + (lh - d) / 2.);
    gpui::quad(
        Bounds::new(at, size(d, d)),
        d / 2.,
        gpui::transparent_black(),
        px(1.),
        rgb(crate::editor::ACCENT),
        BorderStyle::Solid,
    )
}

// ---- Paste from History ----

/// The last copies and cuts made in kiln, newest first.
#[derive(Default)]
pub struct ClipRing(Vec<String>);
impl Global for ClipRing {}

impl ClipRing {
    const MAX: usize = 15;

    pub fn push(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.0.retain(|t| *t != text);
        self.0.insert(0, text);
        self.0.truncate(Self::MAX);
    }

    pub fn items(&self) -> &[String] {
        &self.0
    }
}

/// Paste one entry of the history (dispatched by the Paste from History picker).
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = editor, no_json)]
pub struct PasteHistoryItem(pub String);

/// Note a copy or cut in the history.
pub fn remember_clip(text: &str, cx: &mut App) {
    cx.default_global::<ClipRing>().push(text.to_string());
}

/// One line for the picker: each line trimmed, joined with a return mark, cut at 80 chars.
pub fn preview(text: &str) -> String {
    let one: String = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ⏎ ");
    match one.char_indices().nth(80) {
        Some((i, _)) => format!("{}…", &one[..i]),
        None => one,
    }
}

/// A picker command: its action and the key shown beside it.
type Command = (Box<dyn Action>, String);

/// Picker labels and the actions that paste them, newest first.
pub fn history_items(cx: &App) -> (Vec<String>, Vec<Command>) {
    let items = cx.try_global::<ClipRing>().map_or(&[][..], ClipRing::items);
    let labels = items.iter().map(|t| preview(t)).collect();
    let cmds = items
        .iter()
        .map(|t| {
            (
                Box::new(PasteHistoryItem(t.clone())) as Box<dyn Action>,
                String::new(),
            )
        })
        .collect();
    (labels, cmds)
}

// ---- Macros ----

/// Typed text, as a macro step.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = editor, no_json)]
pub struct InsertText(pub String);

/// The macro being recorded and the last one recorded.
#[derive(Default)]
struct Macros {
    recording: Option<Vec<Box<dyn Action>>>,
    last: Vec<Box<dyn Action>>,
    /// Watches keystrokes while recording.
    observer: Option<Subscription>,
}
impl Global for Macros {}

/// Editor actions a macro leaves out: its own controls and ones that open a picker.
const NOT_RECORDED: [&str; 4] = [
    "editor::ToggleMacroRecording",
    "editor::PlayMacro",
    "editor::PasteFromHistory",
    "editor::SpellingSuggestions",
];

pub fn is_recording(cx: &App) -> bool {
    cx.try_global::<Macros>()
        .is_some_and(|m| m.recording.is_some())
}

/// Ctrl+Q: start recording, or stop and keep the macro. Returns whether now recording.
pub fn toggle_recording(cx: &mut App) -> bool {
    let m = cx.default_global::<Macros>();
    if let Some(steps) = m.recording.take() {
        m.last = steps;
        m.observer = None;
        return false;
    }
    m.recording = Some(Vec::new());
    // Runs after each keystroke's action was handled, so steps stay in order.
    let observer = cx.observe_keystrokes(|ev, _, cx| {
        if let Some(a) = &ev.action
            && a.name().starts_with("editor::")
            && !NOT_RECORDED.contains(&a.name())
        {
            record(a.boxed_clone(), cx);
        }
    });
    cx.global_mut::<Macros>().observer = Some(observer);
    true
}

fn record(step: Box<dyn Action>, cx: &mut App) {
    if is_recording(cx)
        && let Some(steps) = &mut cx.global_mut::<Macros>().recording
    {
        steps.push(step);
    }
}

/// Note typed text in the macro being recorded.
pub fn record_text(text: &str, cx: &mut App) {
    record(Box::new(InsertText(text.to_string())), cx);
}

/// The last recorded macro's steps.
pub fn macro_steps(cx: &App) -> Vec<Box<dyn Action>> {
    cx.try_global::<Macros>().map_or(Vec::new(), |m| {
        m.last.iter().map(|a| a.boxed_clone()).collect()
    })
}

#[cfg(test)]
mod tests {
    use crate::buffer::{Buffer, Selection};

    fn s(anchor: usize, head: usize) -> Selection {
        Selection { anchor, head }
    }

    fn buf(text: &str, sels: &[Selection]) -> Buffer {
        let mut b = Buffer::from_str(text);
        let ranges: Vec<_> = sels.iter().map(|s| s.anchor..s.head).collect();
        b.select_ranges(&ranges);
        b
    }

    #[test]
    fn swap_case_flips_selections_and_caret_words_in_one_undo() {
        let mut b = buf("Hello wORLD x", &[s(0, 5), s(8, 8)]);
        b.swap_case();
        assert_eq!(b.text(), "hELLO World x");
        assert_eq!(b.selections(), vec![s(0, 5), s(8, 8)]);
        b.undo();
        assert_eq!(b.text(), "Hello wORLD x");
    }

    #[test]
    fn case_styles_split_words_at_separators_and_case_changes() {
        use super::{camel_case, kebab_case, pascal_case, snake_case};
        assert_eq!(snake_case("parseHTTPServer2 now"), "parse_http_server2_now");
        assert_eq!(kebab_case("Foo_bar baz"), "foo-bar-baz");
        assert_eq!(camel_case("foo-bar_BAZ"), "fooBarBaz");
        assert_eq!(pascal_case("my XMLParser"), "MyXmlParser");
        // Per line, keeping indentation; a line without words stays.
        assert_eq!(
            snake_case("  Foo Bar \n--\n\tbazQux"),
            "  foo_bar \n--\n\tbaz_qux"
        );
    }

    #[test]
    fn convert_case_maps_selections_and_caret_words_in_one_undo() {
        let mut b = buf("fooBar x my thing", &[s(2, 2), s(9, 17)]);
        b.convert_case(super::snake_case);
        assert_eq!(b.text(), "foo_bar x my_thing");
        b.undo();
        assert_eq!(b.text(), "fooBar x my thing");
    }

    #[test]
    fn wrap_widths_follow_rulers_and_wrap_width() {
        use super::{wrap_cols, wrap_paragraph_width};
        let mut s = crate::settings::Settings::default();
        assert_eq!(wrap_paragraph_width(&s), 80);
        s.wrap_width = 72;
        assert_eq!(wrap_paragraph_width(&s), 72);
        s.rulers = vec![100, 120];
        assert_eq!(wrap_paragraph_width(&s), 100);
        assert_eq!(wrap_cols(150, 0), 150);
        assert_eq!(wrap_cols(150, 72), 72);
        assert_eq!(wrap_cols(50, 72), 50);
    }

    #[test]
    fn unique_shuffle_and_case_insensitive_sort() {
        let mut v = vec!["b", "a", "b", "c", "a"];
        super::unique(&mut v);
        assert_eq!(v, ["b", "a", "c"]);
        let mut n: Vec<u32> = (0..50).collect();
        super::shuffle(&mut n, 0);
        assert_ne!(n, (0..50).collect::<Vec<_>>());
        let mut m = n.clone();
        m.sort();
        assert_eq!(m, (0..50).collect::<Vec<_>>());
        let mut again: Vec<u32> = (0..50).collect();
        super::shuffle(&mut again, 0);
        assert_eq!(again, n, "same seed, same order");
        let mut w = vec!["b", "B", "a", "C"];
        super::sort_ci(&mut w);
        assert_eq!(w, ["a", "b", "B", "C"]);
    }

    #[test]
    fn permute_lines_whole_buffer_without_selection_in_one_undo() {
        let mut b = buf("b\na\nb\nc\n", &[s(1, 1)]);
        b.permute_lines(|v| v.reverse());
        assert_eq!(b.text(), "c\nb\na\nb\n");
        b.undo();
        assert_eq!(b.text(), "b\na\nb\nc\n");
        b.permute_lines(super::unique);
        assert_eq!(b.text(), "b\na\nc\n");
        b.undo();
        b.permute_lines(|v| super::sort_ci(v));
        assert_eq!(b.text(), "a\nb\nb\nc\n");
    }

    #[test]
    fn permute_lines_unique_keeps_later_selections_on_their_text() {
        // Lines 0-2 selected; the caret on "z" after them must stay on "z".
        let mut b = buf("x\nx\ny\nw\nz", &[s(0, 5), s(8, 8)]);
        b.permute_lines(super::unique);
        assert_eq!(b.text(), "x\ny\nw\nz");
        assert_eq!(b.selections(), vec![s(0, 3), s(6, 6)]);
    }

    #[test]
    fn permute_selections_reorders_texts_and_reselects() {
        let mut b = buf("cc,a,bbb,a", &[s(0, 2), s(3, 4), s(5, 8), s(9, 10)]);
        b.permute_selections(|v| super::sort_ci(v));
        assert_eq!(b.text(), "a,a,bbb,cc");
        assert_eq!(b.selections(), vec![s(0, 1), s(2, 3), s(4, 7), s(8, 10)]);
        b.undo();
        assert_eq!(b.text(), "cc,a,bbb,a");
        b.permute_selections(super::unique);
        // The repeat's selection is emptied.
        assert_eq!(b.text(), "cc,a,bbb,");
        b.undo();
        b.permute_selections(|v| v.reverse());
        assert_eq!(b.text(), "a,bbb,a,cc");
        // One selection: nothing to permute.
        let mut one = buf("ba", &[s(0, 2)]);
        one.permute_selections(|v| v.reverse());
        assert_eq!(one.text(), "ba");
    }

    #[test]
    fn title_case_capitalises_each_word() {
        let mut b = buf("hello wORLD foo_bar it's", &[s(0, 24)]);
        b.title_case();
        assert_eq!(b.text(), "Hello World Foo_Bar It's");
    }

    #[test]
    fn transpose_swaps_chars_around_each_caret() {
        let mut b = buf("abcd efgh", &[s(1, 1), s(6, 6)]);
        b.transpose();
        assert_eq!(b.text(), "bacd fegh");
        assert_eq!(b.selections(), vec![s(2, 2), s(7, 7)]);
        b.undo();
        assert_eq!(b.text(), "abcd efgh");
        assert_eq!(b.selections(), vec![s(1, 1), s(6, 6)]);
    }

    #[test]
    fn transpose_at_line_end_swaps_the_two_chars_before() {
        let mut b = buf("ab\ncd", &[s(2, 2)]);
        b.transpose();
        assert_eq!(b.text(), "ba\ncd");
        assert_eq!(b.sel, s(2, 2));
    }

    #[test]
    fn transpose_does_nothing_at_line_start_or_with_one_selection() {
        let mut b = buf("ab\ncd", &[s(3, 3)]);
        b.transpose();
        assert_eq!(b.text(), "ab\ncd");
        let mut b = buf("ab\ncd", &[s(0, 2)]);
        b.transpose();
        assert_eq!(b.text(), "ab\ncd");
    }

    #[test]
    fn transpose_skips_a_caret_whose_pair_overlaps_the_previous() {
        let mut b = buf("abcd", &[s(1, 1), s(2, 2)]);
        b.transpose();
        assert_eq!(b.text(), "bacd");
    }

    #[test]
    fn transpose_rotates_selected_texts() {
        let mut b = buf("one two three", &[s(0, 3), s(4, 7), s(8, 13)]);
        b.transpose();
        assert_eq!(b.text(), "two three one");
        assert_eq!(b.selections(), vec![s(0, 3), s(4, 9), s(10, 13)]);
        b.undo();
        assert_eq!(b.text(), "one two three");
    }

    #[test]
    fn expand_to_word_grows_each_selection_to_word_bounds() {
        let mut b = buf("foo bar_baz qux", &[s(6, 6), s(13, 14)]);
        b.expand_to_word();
        assert_eq!(b.selections(), vec![s(4, 11), s(12, 15)]);
    }

    #[test]
    fn expand_to_quotes_takes_contents_then_quotes_then_outer_pair() {
        let mut b = buf("a = \"x 'y' z\" b", &[s(8, 8)]);
        b.expand_to_quotes();
        assert_eq!(b.sel, s(8, 9));
        b.expand_to_quotes();
        assert_eq!(b.sel, s(7, 10));
        b.expand_to_quotes();
        assert_eq!(b.sel, s(5, 12));
        b.expand_to_quotes();
        assert_eq!(b.sel, s(4, 13));
        b.expand_to_quotes();
        assert_eq!(b.sel, s(4, 13));
    }

    #[test]
    fn expand_to_quotes_leaves_a_caret_outside_quotes() {
        let mut b = buf("x \"a\" y", &[s(0, 0), s(3, 3)]);
        b.expand_to_quotes();
        assert_eq!(b.selections(), vec![s(0, 0), s(3, 4)]);
    }

    #[test]
    fn expand_to_scope_steps_outward() {
        let mut b = buf("f(a, \"bc d\")\ny", &[s(7, 7)]);
        let mut seen = vec![];
        for _ in 0..7 {
            b.expand_to_scope();
            seen.push(b.sel);
        }
        assert_eq!(
            seen,
            vec![
                s(6, 8),
                s(6, 10),
                s(5, 11),
                s(2, 11),
                s(1, 12),
                s(0, 12),
                s(0, 12)
            ]
        );
    }

    #[test]
    fn wrap_paragraph_rewraps_keeping_comment_prefix() {
        let mut b = buf("// aaa bbb ccc ddd eee fff\n// ggg\n\nnext", &[s(0, 0)]);
        b.wrap_paragraph(20);
        assert_eq!(b.text(), "// aaa bbb ccc ddd\n// eee fff ggg\n\nnext");
        b.undo();
        assert_eq!(b.text(), "// aaa bbb ccc ddd eee fff\n// ggg\n\nnext");
    }

    #[test]
    fn wrap_paragraph_keeps_indent_and_wraps_every_caret_paragraph() {
        let mut b = buf(
            "    # one two three four\n\nalpha beta gamma\ndelta\n",
            &[s(5, 5), s(30, 30)],
        );
        b.wrap_paragraph(16);
        assert_eq!(
            b.text(),
            "    # one two\n    # three four\n\nalpha beta gamma\ndelta\n"
        );
        b.undo();
        b.wrap_paragraph(11);
        assert_eq!(
            b.text(),
            "    # one\n    # two\n    # three\n    # four\n\nalpha beta\ngamma delta\n"
        );
    }

    #[test]
    fn wrap_paragraph_with_selection_wraps_its_lines_only() {
        let mut b = buf("a b\nc d\n\ne f\ng", &[s(0, 10)]);
        b.wrap_paragraph(80);
        assert_eq!(b.text(), "a b c d\n\ne f\ng");
    }

    #[test]
    fn wrap_paragraph_merges_selections_sharing_a_line() {
        let mut b = buf("a\nb  c\nd", &[s(0, 3), s(5, 8)]);
        b.wrap_paragraph(80);
        assert_eq!(b.text(), "a b c d");
    }

    #[test]
    fn wrap_paragraph_does_not_take_attributes_or_flags_for_comments() {
        // Plain text to the wrapper: joined like prose, no `#` or `--` dropped.
        let mut b = buf("#[a]\n#[b]\n\n--x\n--y", &[s(0, 0), s(11, 11)]);
        b.wrap_paragraph(80);
        assert_eq!(b.text(), "#[a] #[b]\n\n--x --y");
    }

    #[test]
    fn expand_to_word_keeps_a_caret_between_spaces() {
        let mut b = buf("a   b", &[s(2, 2)]);
        b.expand_to_word();
        assert_eq!(b.sel, s(2, 2));
    }

    #[test]
    fn undo_group_is_skipped_when_history_went_below_the_mark() {
        let mut b = buf("abc", &[s(3, 3)]);
        b.type_text("1");
        b.type_text(" ");
        let mark = b.undo_mark();
        b.undo();
        b.type_text("x");
        b.type_text(" ");
        b.type_text("y");
        b.group_undo(mark);
        assert_eq!(b.text(), "abc1x y");
        b.undo();
        assert_eq!(b.text(), "abc1x ");
        for _ in 0..10 {
            b.undo();
        }
        assert_eq!(b.text(), "abc");
    }

    #[test]
    fn undo_group_undo_restores_carets_from_before_the_mark() {
        let mut b = buf("ab", &[s(0, 0)]);
        let mark = b.undo_mark();
        b.set_selection(s(2, 2));
        b.type_text("x");
        b.type_text(" ");
        b.group_undo(mark);
        b.undo();
        assert_eq!(b.text(), "ab");
        assert_eq!(b.sel, s(0, 0));
    }

    #[test]
    fn bookmarks_toggle_per_caret_line_and_jump_with_wrap() {
        let mut b = buf("a\nb\nc\nd", &[s(2, 2), s(6, 6)]);
        b.toggle_bookmarks();
        assert_eq!(b.bookmarked_lines(), vec![1, 3]);
        b.set_selection(s(2, 2));
        b.toggle_bookmarks();
        assert_eq!(b.bookmarked_lines(), vec![3]);
        b.toggle_bookmarks();
        b.set_selection(s(0, 0));
        b.goto_bookmark(true);
        assert_eq!(b.sel, s(2, 2));
        b.goto_bookmark(true);
        assert_eq!(b.sel, s(6, 6));
        b.goto_bookmark(true);
        assert_eq!(b.sel, s(2, 2));
        b.goto_bookmark(false);
        assert_eq!(b.sel, s(6, 6));
        b.select_bookmarks();
        assert_eq!(b.selections(), vec![s(2, 3), s(6, 7)]);
        b.clear_bookmarks();
        assert!(b.bookmarked_lines().is_empty());
    }

    #[test]
    fn bookmarks_move_with_edits_undo_and_redo() {
        let mut b = buf("a\nb\nc", &[s(4, 4)]);
        b.toggle_bookmarks();
        assert_eq!(b.bookmarked_lines(), vec![2]);
        // Enter at column 0 of the marked line pushes it down.
        b.newline();
        assert_eq!(b.bookmarked_lines(), vec![3]);
        b.undo();
        assert_eq!(b.bookmarked_lines(), vec![2]);
        b.redo();
        assert_eq!(b.bookmarked_lines(), vec![3]);
        b.undo();
        // Deleting a line above pulls it up; typing on it keeps it.
        b.set_selection(s(0, 0));
        b.delete_lines();
        assert_eq!(b.bookmarked_lines(), vec![1]);
        b.set_selection(s(2, 2));
        b.type_text("x");
        assert_eq!(b.bookmarked_lines(), vec![1]);
        b.select_all();
        b.insert("");
        assert_eq!(b.bookmarked_lines(), vec![0]);
    }

    #[test]
    fn undo_group_makes_several_edits_one_step() {
        let mut b = buf("abc", &[s(1, 1), s(3, 3)]);
        b.type_text("z");
        let mark = b.undo_mark();
        b.type_text("x");
        b.newline();
        b.set_selection(s(0, 0));
        b.delete_lines();
        b.group_undo(mark);
        let after = b.text();
        b.undo();
        assert_eq!(b.text(), "azbcz");
        assert_eq!(b.selections(), vec![s(2, 2), s(5, 5)]);
        b.redo();
        assert_eq!(b.text(), after);
        b.undo();
        b.undo();
        assert_eq!(b.text(), "abc");
    }

    #[test]
    fn clip_ring_keeps_newest_first_without_duplicates() {
        let mut r = super::ClipRing::default();
        for i in 0..20 {
            r.push(i.to_string());
        }
        r.push("17".into());
        assert_eq!(r.items().len(), 15);
        assert_eq!(r.items()[0], "17");
        assert_eq!(r.items()[1], "19");
        r.push(String::new());
        assert_eq!(r.items()[0], "17");
    }

    #[test]
    fn preview_is_one_trimmed_line() {
        assert_eq!(super::preview("  fn a() {\n  b\n}\n"), "fn a() { ⏎ b ⏎ }");
    }

    #[test]
    fn select_to_mark_covers_each_caret_and_its_mark() {
        let mut b = buf("abcdefghij", &[s(2, 2), s(6, 6)]);
        b.select_to_mark();
        assert_eq!(b.selections(), vec![s(2, 2), s(6, 6)], "no mark: no change");
        b.set_mark();
        assert_eq!(b.mark(), vec![s(2, 2), s(6, 6)]);
        assert!(b.marked_line(0) && !b.marked_line(1));
        b.select_ranges(&[4..4, 9..9]);
        b.select_to_mark();
        // As Sublime's Region.cover: an empty or reversed selection ends at the start.
        assert_eq!(b.selections(), vec![s(4, 2), s(9, 6)]);
        // More selections than marks: the extra ones stay.
        b.select_ranges(&[0..0, 5..5, 8..8]);
        b.clear_mark();
        b.set_selection(s(7, 7));
        b.set_mark();
        b.select_ranges(&[1..1, 9..9]);
        b.select_to_mark();
        assert_eq!(b.selections(), vec![s(7, 1), s(9, 9)]);
    }

    #[test]
    fn delete_to_mark_removes_text_between_caret_and_mark_in_one_undo() {
        let mut b = buf("hello world", &[s(2, 2)]);
        b.set_mark();
        b.set_selection(s(8, 8));
        b.delete_to_mark();
        assert_eq!(b.text(), "herld");
        assert_eq!(b.selections(), vec![s(2, 2)]);
        b.undo();
        assert_eq!(b.text(), "hello world");
    }

    #[test]
    fn swap_with_mark_exchanges_selections_and_mark() {
        let mut b = buf("abcdefgh", &[s(1, 3)]);
        b.swap_with_mark();
        // No mark yet: as Sublime, it is set and the selections stay.
        assert_eq!(b.selections(), vec![s(1, 3)]);
        assert_eq!(b.mark(), vec![s(1, 3)]);
        b.set_selection(s(6, 6));
        b.swap_with_mark();
        assert_eq!(b.selections(), vec![s(1, 3)]);
        assert_eq!(b.mark(), vec![s(6, 6)]);
        b.clear_mark();
        assert!(b.mark().is_empty());
    }

    #[test]
    fn mark_moves_with_edits_undo_and_redo_without_bookmarks() {
        let mut b = buf("abc\ndef", &[s(5, 5)]);
        b.set_mark();
        b.set_selection(s(0, 0));
        b.type_text("xy");
        assert_eq!(b.mark(), vec![s(7, 7)]);
        b.undo();
        assert_eq!(b.mark(), vec![s(5, 5)]);
        b.redo();
        assert_eq!(b.mark(), vec![s(7, 7)]);
        // Deleting text over the mark clamps it to the deletion point.
        b.set_selection(s(5, 9));
        b.insert("");
        assert_eq!(b.mark(), vec![s(5, 5)]);
        // An edit after the mark leaves it.
        b.set_selection(s(2, 3));
        b.set_mark();
        b.set_selection(s(5, 5));
        b.type_text("z");
        assert_eq!(b.mark(), vec![s(2, 3)]);
    }

    #[test]
    fn typing_around_a_mark_jump_is_two_undo_steps() {
        let mut b = buf("abcdef", &[s(1, 1)]);
        b.set_mark();
        b.set_selection(s(4, 4));
        b.type_text("x");
        b.swap_with_mark();
        b.type_text("y");
        assert_eq!(b.text(), "aybcdxef");
        b.undo();
        assert_eq!(b.text(), "abcdxef");
    }

    #[test]
    fn rot13_maps_non_empty_selections_only() {
        assert_eq!(super::rot13("Hello, World! 123"), "Uryyb, Jbeyq! 123");
        let mut b = buf("abc nop", &[s(0, 3), s(5, 5)]);
        b.rot13();
        assert_eq!(b.text(), "nop nop");
        assert_eq!(b.selections(), vec![s(0, 3), s(5, 5)]);
    }

    #[test]
    fn arithmetic_evaluates_ints_floats_and_precedence() {
        use super::arithmetic as a;
        assert_eq!(a("1+2*3").as_deref(), Some("7"));
        assert_eq!(a(" (1 + 2) * 3 ").as_deref(), Some("9"));
        assert_eq!(a("7/2").as_deref(), Some("3.5"));
        assert_eq!(a("8/2").as_deref(), Some("4"));
        assert_eq!(a("7 % 3").as_deref(), Some("1"));
        assert_eq!(a("-2 - -3").as_deref(), Some("1"));
        assert_eq!(a("1.5*2").as_deref(), Some("3"));
        assert_eq!(a("0.25+1").as_deref(), Some("1.25"));
        assert_eq!(a("2*(3+(4-1))/3").as_deref(), Some("4"));
        for bad in [
            "",
            "1+",
            "(1",
            "1)",
            "abc",
            "1/0",
            "5%0",
            "1 2",
            "9223372036854775807+1",
            "1..2",
        ] {
            assert_eq!(a(bad), None, "{bad:?}");
        }
        assert_eq!(a(&"(".repeat(10_000)), None);
    }

    #[test]
    fn arithmetic_command_replaces_selections_or_leaves_all_on_error() {
        let mut b = buf("1+1 x 2*3", &[s(0, 3), s(6, 9)]);
        assert!(b.arithmetic());
        assert_eq!(b.text(), "2 x 6");
        let mut b = buf("1+1 x 2*3", &[s(0, 3), s(4, 5)]);
        assert!(!b.arithmetic());
        assert_eq!(b.text(), "1+1 x 2*3");
    }

    #[test]
    fn upper_snake_case_splits_words() {
        assert_eq!(
            super::upper_snake_case("parseHTTP server-2"),
            "PARSE_HTTP_SERVER_2"
        );
    }
}

#[cfg(test)]
mod review_tests {
    use crate::buffer::{Buffer, Selection};

    #[test]
    fn review_expand_to_scope_from_before_closing_quote() {
        let mut b = Buffer::from_str("f(a, \"bc d\")");
        b.set_selection(Selection::caret(10)); // after `d`, before `"`
        let mut got = vec![];
        for _ in 0..5 {
            b.expand_to_scope();
            let r = b.selections()[0].range();
            got.push(b.text()[r].to_string());
        }
        assert_eq!(
            got,
            ["d", "bc d", "\"bc d\"", "a, \"bc d\"", "(a, \"bc d\")"]
        );
    }

    #[test]
    fn review_wrap_paragraph_keeps_an_indented_line_separate() {
        let mut b = Buffer::from_str("if x:\n    y = 1");
        b.set_selection(Selection::caret(0));
        b.wrap_paragraph(80);
        assert_eq!(b.text(), "if x:\n    y = 1");
    }

    #[test]
    fn review_reload_keeps_bookmarks() {
        let path = std::env::temp_dir().join("kiln_review_bm.txt");
        std::fs::write(&path, "a\nb\nc").unwrap();
        let mut b = Buffer::open(&path).unwrap();
        b.set_selection(Selection::caret(2));
        b.toggle_bookmarks();
        assert!(b.is_bookmarked(1));
        b.reload().unwrap();
        assert!(b.is_bookmarked(1), "reload dropped the bookmark");
    }
    #[test]
    fn review_expand_to_scope_in_a_multi_line_file() {
        let mut b = Buffer::from_str("x = f(a, \"bc d\")\r\nfor i in y: print(i)\r\n");
        b.set_selection(Selection::caret(14));
        let mut got = vec![];
        for _ in 0..3 {
            b.expand_to_scope();
            let r = b.selections()[0].range();
            got.push(b.text()[r].to_string());
        }
        assert_eq!(got, ["d", "bc d", "\"bc d\""]);
    }
}
