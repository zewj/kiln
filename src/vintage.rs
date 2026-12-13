//! Vintage mode: Sublime's vi key bindings, as a GPUI-free state machine over a `Buffer`.
//! Keys arrive as chars; `ESC`, `ENTER`, `BACKSPACE` and `REDO` stand for the special ones.
//! shortcut: only the primary caret takes part; extra cursors are dropped by the first command.

use crate::buffer::{Buffer, Selection, UndoMark};
use std::ops::Range;

pub const ESC: char = '\x1b';
pub const ENTER: char = '\n';
pub const BACKSPACE: char = '\x08';
/// Ctrl+R.
pub const REDO: char = '\x12';

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Insert,
    Normal,
    Visual,
    VisualLine,
}

/// What the editor has to do after a key, beyond the buffer edit.
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    /// The register changed: put this on the system clipboard.
    Yank(String),
    Save,
    Close,
    SaveClose,
    Status(String),
}

/// How a motion's target bounds an operator's range.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Exclusive,
    Inclusive,
    Linewise,
}

/// An insert session begun from command mode: folded into one undo step at Esc.
struct Session {
    mark: UndoMark,
    start: usize,
    /// The keys that began it, for `.`; None if it isn't repeatable.
    keys: Option<String>,
}

#[derive(Default)]
pub struct Vintage {
    pub mode: Mode,
    /// Keys of the command being typed.
    pending: String,
    /// The `:`, `/` or `?` line being typed, with its first char.
    prompt: Option<String>,
    register: String,
    linewise: bool,
    session: Option<Session>,
    /// The last change's keys and the text its insert session typed.
    last_change: Option<(String, Option<String>)>,
    /// The last `f t F T` and its char.
    last_find: Option<(char, char)>,
    /// The last search: pattern, forward, whole word (`*`/`#`).
    last_search: Option<(String, bool, bool)>,
    /// Visual mode's anchor and cursor chars (both inside the selection).
    visual: (usize, usize),
    /// Column `j`/`k` keep, while the caret is still where they left it.
    goal: Option<(usize, usize)>,
    status: Option<String>,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// 0 blank, 1 word, 2 punctuation; `big` makes every non-blank 1.
fn class(c: char, big: bool) -> u8 {
    if c.is_whitespace() {
        0
    } else if big || is_word(c) {
        1
    } else {
        2
    }
}

fn at(b: &Buffer, i: usize) -> char {
    b.rope().get_char(i).unwrap_or('\n')
}

fn line_len(b: &Buffer, line: usize) -> usize {
    b.line_end(line) - b.line_start(line)
}

/// The caret on a char: not after the last one of a non-empty line.
fn clamp(b: &Buffer, pos: usize) -> usize {
    let l = b.line_of(pos.min(b.len_chars()));
    let (s, e) = (b.line_start(l), b.line_end(l));
    pos.min(e.saturating_sub(1)).max(s)
}

fn first_nonblank(b: &Buffer, line: usize) -> usize {
    let s = b.line_start(line);
    s + b
        .line_text(line)
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .count()
}

fn word_forward(b: &Buffer, pos: usize, big: bool) -> usize {
    let n = b.len_chars();
    let mut i = pos;
    let c0 = class(at(b, i), big);
    if c0 != 0 {
        while i < n && class(at(b, i), big) == c0 {
            i += 1;
        }
    }
    while i < n && at(b, i).is_whitespace() {
        // An empty line is a word of its own.
        if at(b, i) == '\n' && i > pos && i > 0 && at(b, i - 1) == '\n' {
            break;
        }
        i += 1;
    }
    i
}

fn word_end(b: &Buffer, pos: usize, big: bool) -> usize {
    let n = b.len_chars();
    let mut i = pos + 1;
    while i < n && at(b, i).is_whitespace() {
        i += 1;
    }
    if i >= n {
        return n.saturating_sub(1);
    }
    let c = class(at(b, i), big);
    while i + 1 < n && class(at(b, i + 1), big) == c {
        i += 1;
    }
    i
}

fn word_back(b: &Buffer, pos: usize, big: bool) -> usize {
    if pos == 0 {
        return 0;
    }
    let mut i = pos - 1;
    while i > 0 && at(b, i).is_whitespace() {
        i -= 1;
    }
    let c = class(at(b, i), big);
    while i > 0 && class(at(b, i - 1), big) == c {
        i -= 1;
    }
    i
}

/// The `count`th `ch` after (or before) `pos` on its line.
fn find_in_line(b: &Buffer, pos: usize, ch: char, forward: bool, count: usize) -> Option<usize> {
    let l = b.line_of(pos);
    let (s, e) = (b.line_start(l), b.line_end(l));
    let hits = (s..e).filter(|&i| at(b, i) == ch);
    if forward {
        hits.filter(|&i| i > pos).nth(count - 1)
    } else {
        hits.rev().filter(|&i| i < pos).nth(count - 1)
    }
}

fn blank_line(b: &Buffer, l: usize) -> bool {
    line_len(b, l) == 0
}

/// Lines `{`/`}` stop at: the next (previous) empty line, else the text's end (start).
fn paragraph(b: &Buffer, pos: usize, forward: bool, count: usize) -> usize {
    let mut l = b.line_of(pos);
    let last = b.len_lines() - 1;
    for _ in 0..count {
        let was = l;
        if forward {
            while l < last && blank_line(b, l) {
                l += 1;
            }
            while l < last && !blank_line(b, l) {
                l += 1;
            }
            if l == last && !blank_line(b, l) {
                return b.len_chars();
            }
        } else {
            while l > 0 && blank_line(b, l) {
                l -= 1;
            }
            while l > 0 && !blank_line(b, l) {
                l -= 1;
            }
        }
        if l == was {
            break;
        }
    }
    b.line_start(l)
}

/// The `n`th match from `pos`, wrapping around; for `n` > 1 the matches are found once.
pub(crate) fn search(
    b: &Buffer,
    pat: &str,
    pos: usize,
    forward: bool,
    whole: bool,
    n: usize,
) -> Option<usize> {
    let q = crate::search::Query {
        text: pat.to_string(),
        regex: !whole,
        case_sensitive: true,
        whole_word: whole,
    };
    let re = crate::search::compile(&q).ok()?;
    let from = if forward { pos + 1 } else { pos };
    if n <= 1 {
        // One hop needs no count: search out from the caret.
        return crate::search::step(b.rope(), &re, from, forward).map(|(r, _)| r.start);
    }
    let hits = crate::search::find_all(b.rope(), &re, usize::MAX);
    let i = crate::search::next_from(&hits, from, forward)?;
    let (len, step) = (hits.len(), (n.max(1) - 1) % hits.len());
    let i = if forward {
        (i + step) % len
    } else {
        (i + len - step) % len
    };
    Some(hits[i].start)
}

/// The run of same-class chars at `pos` (`iw`), plus blanks after it or else before (`aw`).
fn word_object(b: &Buffer, pos: usize, inner: bool, big: bool) -> Range<usize> {
    let l = b.line_of(pos);
    let (s, e) = (b.line_start(l), b.line_end(l));
    if s == e {
        return s..s;
    }
    let c = class(at(b, pos), big);
    let (mut a, mut z) = (pos, pos + 1);
    while a > s && class(at(b, a - 1), big) == c {
        a -= 1;
    }
    while z < e && class(at(b, z), big) == c {
        z += 1;
    }
    if !inner {
        let z2 = (z..e).find(|&i| !at(b, i).is_whitespace()).unwrap_or(e);
        if z2 > z {
            z = z2;
        } else {
            while a > s && at(b, a - 1).is_whitespace() {
                a -= 1;
            }
        }
    }
    a..z
}

/// The pair of `q` quotes on the line around `pos` (or the first pair after it).
fn quote_object(b: &Buffer, pos: usize, inner: bool, q: char) -> Option<Range<usize>> {
    let l = b.line_of(pos);
    let qs: Vec<usize> = (b.line_start(l)..b.line_end(l))
        .filter(|&i| at(b, i) == q && (i == 0 || at(b, i - 1) != '\\'))
        .collect();
    let (o, c) = qs
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[o, c]| (o, c))
        .find(|&(_, c)| c >= pos)?;
    Some(if inner { o + 1..c } else { o..c + 1 })
}

/// The `open`/`close` pair enclosing `pos` (a bracket at `pos` counts as inside).
fn bracket_object(
    b: &Buffer,
    pos: usize,
    inner: bool,
    (open, close): (char, char),
) -> Option<Range<usize>> {
    let n = b.len_chars();
    let mut depth = 0usize;
    let mut o = None;
    let mut i = if at(b, pos) == close { pos } else { pos + 1 };
    while i > 0 {
        i -= 1;
        let c = at(b, i);
        if c == close && i != pos {
            depth += 1;
        } else if c == open {
            if depth == 0 {
                o = Some(i);
                break;
            }
            depth -= 1;
        }
    }
    let o = o?;
    let mut depth = 0usize;
    let c = (o + 1..n).find(|&i| {
        let c = at(b, i);
        if c == open {
            depth += 1;
        } else if c == close {
            if depth == 0 {
                return true;
            }
            depth -= 1;
        }
        false
    })?;
    Some(if inner { o + 1..c } else { o..c + 1 })
}

fn text_object(b: &Buffer, pos: usize, inner: bool, obj: char) -> Option<Range<usize>> {
    let pair = match obj {
        'w' | 'W' => return Some(word_object(b, pos, inner, obj == 'W')),
        '"' | '\'' | '`' => return quote_object(b, pos, inner, obj),
        '(' | ')' | 'b' => ('(', ')'),
        '{' | '}' | 'B' => ('{', '}'),
        '[' | ']' => ('[', ']'),
        '<' | '>' => ('<', '>'),
        _ => return None,
    };
    bracket_object(b, pos, inner, pair)
}

/// The largest count taken, so loops and sizes stay bounded.
const MAX_COUNT: usize = 99_999_999;
/// The most text one put inserts.
const MAX_PUT_BYTES: usize = 64 << 20;

/// Splits `[count]rest`; `0` starts no count. Counts are clamped to `MAX_COUNT`.
fn count_of(keys: &str) -> (Option<usize>, &str) {
    let digits = keys
        .char_indices()
        .take_while(|&(i, c)| c.is_ascii_digit() && (i > 0 || c != '0'))
        .count();
    let (n, rest) = keys.split_at(digits);
    // All digits: parsing fails only on overflow.
    let n = (!n.is_empty()).then(|| n.parse().unwrap_or(MAX_COUNT).min(MAX_COUNT));
    (n, rest)
}

enum Parse {
    More,
    Bad,
}

/// Motion keys at the front of `keys`: Ok(len) when complete.
fn motion_len(keys: &str) -> Result<usize, Parse> {
    let mut cs = keys.chars();
    match cs.next() {
        None => Err(Parse::More),
        Some('g') => match cs.next() {
            None => Err(Parse::More),
            Some('g') => Ok(2),
            Some(_) => Err(Parse::Bad),
        },
        Some('f' | 't' | 'F' | 'T') => match cs.next() {
            None => Err(Parse::More),
            Some(c) => Ok(1 + c.len_utf8()),
        },
        Some(
            'h' | 'j' | 'k' | 'l' | 'w' | 'b' | 'e' | 'W' | 'B' | 'E' | '0' | '^' | '$' | 'G' | ';'
            | ',' | '%' | '{' | '}' | 'n' | 'N' | '*' | '#' | ' ' | ENTER | BACKSPACE | '+' | '-',
        ) => Ok(1),
        Some(_) => Err(Parse::Bad),
    }
}

impl Vintage {
    pub fn new(command_mode: bool) -> Self {
        Self {
            mode: if command_mode {
                Mode::Normal
            } else {
                Mode::Insert
            },
            ..Default::default()
        }
    }

    /// Whether the caret draws as a block.
    pub fn block_caret(&self) -> bool {
        self.mode == Mode::Normal
    }

    /// The status bar text: the prompt being typed, else the mode, else pending keys.
    pub fn label(&self) -> Option<String> {
        if let Some(p) = &self.prompt {
            return Some(p.clone());
        }
        match self.mode {
            Mode::Insert => Some("-- INSERT --".into()),
            Mode::Visual => Some("-- VISUAL --".into()),
            Mode::VisualLine => Some("-- VISUAL LINE --".into()),
            Mode::Normal if !self.pending.is_empty() => Some(self.pending.clone()),
            Mode::Normal => None,
        }
    }

    /// The clipboard's text, read before a put: text copied elsewhere replaces the register,
    /// as whole lines when it ends with a newline.
    pub fn set_clipboard(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n");
        if text != self.register {
            self.linewise = text.ends_with('\n');
            self.register = text;
        }
    }

    /// Whether the next `key` may put (and so wants `set_clipboard` first).
    pub fn wants_clipboard(&self, k: char) -> bool {
        self.mode != Mode::Insert && self.prompt.is_none() && matches!(k, 'p' | 'P' | '.')
    }

    /// Esc (or Ctrl+[): leave insert or visual mode, or drop a half-typed command.
    /// False when there was nothing to leave, so the editor's own Esc runs.
    pub fn escape(&mut self, b: &mut Buffer) -> bool {
        if self.prompt.take().is_some() || !std::mem::take(&mut self.pending).is_empty() {
            return true;
        }
        match self.mode {
            Mode::Insert => {
                self.end_insert(b);
                true
            }
            Mode::Visual | Mode::VisualLine => {
                self.mode = Mode::Normal;
                b.set_selection(Selection::caret(clamp(b, self.visual.1)));
                true
            }
            Mode::Normal => false,
        }
    }

    fn end_insert(&mut self, b: &mut Buffer) {
        self.mode = Mode::Normal;
        let head = b.sel.head;
        if let Some(s) = self.session.take() {
            if let Some(keys) = s.keys {
                // shortcut: the typed text is what lies between the insert's start and the
                // caret, so edits before the start or after moving away repeat wrongly.
                let typed = (head >= s.start).then(|| b.slice(s.start..head));
                self.last_change = Some((keys, typed));
            }
            b.group_undo(s.mark);
        }
        let l = b.line_of(head);
        let back = if head > b.line_start(l) {
            head - 1
        } else {
            head
        };
        b.set_selection(Selection::caret(clamp(b, back)));
    }

    /// One key in a mode other than insert (insert-mode keys go to the editor).
    pub fn key(&mut self, b: &mut Buffer, k: char) -> Effect {
        if k == ESC {
            self.escape(b);
            return Effect::None;
        }
        if self.prompt.is_some() {
            return self.prompt_key(b, k);
        }
        match self.mode {
            Mode::Insert => {
                match k {
                    ENTER => b.newline(),
                    BACKSPACE => b.backspace(),
                    _ => b.insert(&k.to_string()),
                }
                return Effect::None;
            }
            Mode::Normal => {
                let sel = b.sel;
                if !sel.is_empty() {
                    // A mouse selection: carry on in visual mode.
                    let c = if sel.head > sel.anchor {
                        sel.head - 1
                    } else {
                        sel.head
                    };
                    let a = if sel.head > sel.anchor {
                        sel.anchor
                    } else {
                        sel.anchor - 1
                    };
                    self.mode = Mode::Visual;
                    self.visual = (a, c);
                } else {
                    let c = clamp(b, sel.head);
                    if c != sel.head {
                        b.set_selection(Selection::caret(c));
                    }
                }
            }
            Mode::Visual | Mode::VisualLine => {}
        }
        if self.pending.is_empty() && matches!(k, ':' | '/' | '?') && self.mode == Mode::Normal {
            self.prompt = Some(k.to_string());
            return Effect::None;
        }
        self.pending.push(k);
        let keys = self.pending.clone();
        let from = self.mode;
        let mark = b.undo_mark();
        let r = if from == Mode::Normal {
            self.normal(b, &keys)
        } else {
            self.visual_key(b, &keys)
        };
        if self.mode == Mode::Insert {
            // Typing until Esc joins this command's undo step.
            self.session = Some(Session {
                mark,
                start: b.sel.head,
                keys: (from == Mode::Normal).then(|| keys.clone()),
            });
        } else {
            b.group_undo(mark);
        }
        let e = match r {
            Err(Parse::More) => return Effect::None,
            Err(Parse::Bad) => Effect::None,
            Ok(e) => e,
        };
        self.pending.clear();
        match self.status.take() {
            Some(s) if e == Effect::None => Effect::Status(s),
            _ => e,
        }
    }

    fn prompt_key(&mut self, b: &mut Buffer, k: char) -> Effect {
        let p = self.prompt.as_mut().unwrap();
        match k {
            BACKSPACE => {
                p.pop();
                if p.is_empty() {
                    self.prompt = None;
                }
                Effect::None
            }
            ENTER => {
                let p = self.prompt.take().unwrap();
                let (kind, text) = p.split_at(1);
                if kind == ":" {
                    return self.ex(b, text.trim());
                }
                if !text.is_empty() {
                    self.last_search = Some((text.to_string(), kind == "/", false));
                }
                self.pending = "n".into();
                let r = self.normal(b, "n");
                self.pending.clear();
                match (r, self.status.take()) {
                    (_, Some(s)) => Effect::Status(s),
                    _ => Effect::None,
                }
            }
            c => {
                p.push(c);
                Effect::None
            }
        }
    }

    fn ex(&mut self, b: &mut Buffer, cmd: &str) -> Effect {
        match cmd {
            "w" => Effect::Save,
            "q" | "q!" => Effect::Close,
            "wq" => Effect::SaveClose,
            "x" if b.dirty => Effect::SaveClose,
            "x" => Effect::Close,
            "" => Effect::None,
            _ => match cmd.parse::<usize>() {
                Ok(n) => {
                    let l = n.max(1).min(b.len_lines()) - 1;
                    b.set_selection(Selection::caret(first_nonblank(b, l)));
                    Effect::None
                }
                Err(_) => Effect::Status(format!("Not an editor command: {cmd}")),
            },
        }
    }

    /// Where motion `m` goes from `pos`, and how it bounds an operator.
    fn motion(
        &mut self,
        b: &Buffer,
        pos: usize,
        m: &str,
        count: Option<usize>,
    ) -> Option<(usize, Kind)> {
        use Kind::*;
        let n = count.unwrap_or(1);
        let line = b.line_of(pos);
        let last = b.len_lines() - 1;
        let mut cs = m.chars();
        let c0 = cs.next()?;
        let to_line = |l: usize| first_nonblank(b, l);
        Some(match c0 {
            'h' | BACKSPACE => (pos.saturating_sub(n).max(b.line_start(line)), Exclusive),
            'l' | ' ' => ((pos + n).min(b.line_end(line)), Exclusive),
            'j' | 'k' => {
                let goal = match self.goal {
                    Some((g, p)) if p == pos => g,
                    _ => pos - b.line_start(line),
                };
                let l = if c0 == 'j' {
                    (line + n).min(last)
                } else {
                    line.saturating_sub(n)
                };
                let t = clamp(b, b.line_start(l) + goal.min(line_len(b, l)));
                self.goal = Some((goal, t));
                (t, Linewise)
            }
            ENTER | '+' => (to_line((line + n).min(last)), Linewise),
            '-' => (to_line(line.saturating_sub(n)), Linewise),
            'w' | 'W' => {
                let mut p = pos;
                for _ in 0..n {
                    let q = word_forward(b, p, c0 == 'W');
                    if q == p {
                        break;
                    }
                    p = q;
                }
                (p, Exclusive)
            }
            'e' | 'E' => {
                let mut p = pos;
                for _ in 0..n {
                    let q = word_end(b, p, c0 == 'E');
                    if q == p {
                        break;
                    }
                    p = q;
                }
                (p, Inclusive)
            }
            'b' | 'B' => {
                let mut p = pos;
                for _ in 0..n {
                    let q = word_back(b, p, c0 == 'B');
                    if q == p {
                        break;
                    }
                    p = q;
                }
                (p, Exclusive)
            }
            '0' => (b.line_start(line), Exclusive),
            '^' => (to_line(line), Exclusive),
            '$' => (b.line_end((line + n - 1).min(last)), Exclusive),
            'g' => (
                to_line(count.map_or(0, |c| c.max(1) - 1).min(last)),
                Linewise,
            ),
            'G' => (
                to_line(count.map_or(last, |c| c.max(1) - 1).min(last)),
                Linewise,
            ),
            'f' | 't' | 'F' | 'T' | ';' | ',' => {
                let (kind, ch) = match c0 {
                    ';' | ',' => {
                        let (k, ch) = self.last_find?;
                        let flip = |k| match k {
                            'f' => 'F',
                            'F' => 'f',
                            't' => 'T',
                            _ => 't',
                        };
                        (if c0 == ',' { flip(k) } else { k }, ch)
                    }
                    k => {
                        let ch = cs.next()?;
                        self.last_find = Some((k, ch));
                        (k, ch)
                    }
                };
                let hit = find_in_line(b, pos, ch, kind.is_lowercase(), n)?;
                match kind {
                    'f' => (hit, Inclusive),
                    't' => (hit - 1, Inclusive),
                    'F' => (hit, Exclusive),
                    _ => (hit + 1, Exclusive),
                }
            }
            '%' => {
                let e = b.line_end(line);
                let br = (pos..e).find(|&i| "()[]{}".contains(at(b, i)))?;
                (
                    crate::brackets::matching(b.rope(), br).map(|(_, z)| z)?,
                    Inclusive,
                )
            }
            '}' | '{' => (paragraph(b, pos, c0 == '}', n), Exclusive),
            'n' | 'N' | '*' | '#' => {
                if matches!(c0, '*' | '#') {
                    let r = word_object(b, pos, true, false);
                    let w = b.slice(r.clone());
                    if !w.chars().any(is_word) {
                        return None;
                    }
                    self.last_search = Some((w, c0 == '*', true));
                }
                let (pat, fwd, whole) = self.last_search.clone()?;
                let forward = fwd == (c0 != 'N');
                let Some(p) = search(b, &pat, pos, forward, whole, n) else {
                    self.status = Some(format!("Pattern not found: {pat}"));
                    return None;
                };
                (p, Exclusive)
            }
            _ => return None,
        })
    }

    /// A command-mode command; Err while incomplete (More) or unknown (Bad).
    fn normal(&mut self, b: &mut Buffer, keys: &str) -> Result<Effect, Parse> {
        let (count, rest) = count_of(keys);
        let mut cs = rest.chars();
        let c = cs.next().ok_or(Parse::More)?;
        let n = count.unwrap_or(1);
        let pos = b.sel.head;
        let line = b.line_of(pos);
        let caret = |b: &mut Buffer, at: usize| b.set_selection(Selection::caret(clamp(b, at)));
        let change = |v: &mut Self| v.last_change = Some((keys.to_string(), None));
        match c {
            'd' | 'c' | 'y' | '>' | '<' => return self.operator(b, c, count, &rest[1..], keys),
            'x' | 'X' | 'D' | 'C' | 's' | 'S' | 'Y' => {
                let (op, m) = match c {
                    'x' => ('d', "l"),
                    'X' => ('d', "h"),
                    'D' => ('d', "$"),
                    'C' => ('c', "$"),
                    's' => ('c', "l"),
                    'S' => ('c', "c"),
                    _ => ('y', "y"),
                };
                return self.operator(b, op, count, m, keys);
            }
            'i' | 'a' | 'I' | 'A' => {
                let at = match c {
                    'i' => pos,
                    'a' => (pos + 1).min(b.line_end(line)),
                    'I' => first_nonblank(b, line),
                    _ => b.line_end(line),
                };
                b.set_selection(Selection::caret(at));
                self.mode = Mode::Insert;
            }
            'o' | 'O' => {
                let indent = b.slice(b.line_start(line)..first_nonblank(b, line));
                if c == 'o' {
                    let e = b.line_end(line);
                    b.replace(e..e, &format!("\n{indent}"));
                } else {
                    let s = b.line_start(line);
                    b.replace(s..s, &format!("{indent}\n"));
                    b.set_selection(Selection::caret(s + indent.chars().count()));
                }
                self.mode = Mode::Insert;
            }
            'p' | 'P' => {
                self.put(b, c == 'P', n);
                change(self);
            }
            'J' => {
                let mut j = pos;
                for _ in 0..n.max(2) - 1 {
                    let l = b.line_of(j);
                    if l + 1 >= b.len_lines() {
                        break;
                    }
                    let (s, e) = (b.line_start(l), b.line_end(l));
                    let next = first_nonblank(b, l + 1);
                    let bare = next == b.line_end(l + 1) || at(b, next) == ')';
                    let sep = if bare || e == s || at(b, e - 1) == ' ' {
                        ""
                    } else {
                        " "
                    };
                    b.replace(e..next, sep);
                    j = e;
                }
                caret(b, j);
                change(self);
            }
            'r' => {
                let ch = cs.next().ok_or(Parse::More)?;
                let e = pos.saturating_add(n);
                if e > b.line_end(line) {
                    return Err(Parse::Bad);
                }
                b.replace(pos..e, &ch.to_string().repeat(n));
                caret(b, e - 1);
                change(self);
            }
            '~' => {
                let e = (pos + n).min(b.line_end(line));
                let t = swap_case(&b.slice(pos..e));
                b.replace(pos..e, &t);
                caret(b, e);
                change(self);
            }
            'u' | REDO => {
                for _ in 0..n {
                    let v = b.version();
                    if c == 'u' {
                        b.undo()
                    } else {
                        b.redo()
                    }
                    if b.version() == v {
                        break; // nothing left to undo (redo)
                    }
                }
                let at = b.sel.range().start;
                caret(b, at);
            }
            '.' => {
                let Some((last, typed)) = self.last_change.clone() else {
                    return Ok(Effect::None);
                };
                // A new count replaces the old ones, an operator's inner count too.
                let keys = match count {
                    Some(n) => {
                        let rest = count_of(&last).1;
                        match rest.chars().next() {
                            Some(op @ ('d' | 'c' | 'y' | '>' | '<')) => {
                                format!("{n}{op}{}", count_of(&rest[1..]).1)
                            }
                            _ => format!("{n}{rest}"),
                        }
                    }
                    None => last,
                };
                self.pending.clear();
                let mut e = Effect::None;
                for k in keys.chars() {
                    e = self.key(b, k);
                }
                if self.mode == Mode::Insert {
                    b.insert(&typed.unwrap_or_default());
                    self.end_insert(b);
                }
                return Ok(e);
            }
            'v' | 'V' => {
                self.mode = if c == 'v' {
                    Mode::Visual
                } else {
                    Mode::VisualLine
                };
                self.visual = (pos, pos);
                let s = self.visual_sel(b);
                b.set_selection(s);
            }
            _ => {
                let len = motion_len(rest)?;
                let (t, _) = self.motion(b, pos, &rest[..len], count).ok_or(Parse::Bad)?;
                caret(b, t);
            }
        }
        Ok(Effect::None)
    }

    /// `op` (d c y > <) then a motion, a text object, or itself for whole lines.
    fn operator(
        &mut self,
        b: &mut Buffer,
        op: char,
        count: Option<usize>,
        rest: &str,
        keys: &str,
    ) -> Result<Effect, Parse> {
        let (count2, rest) = count_of(rest);
        let count = match (count, count2) {
            (None, None) => None,
            (a, z) => Some(a.unwrap_or(1).saturating_mul(z.unwrap_or(1)).min(MAX_COUNT)),
        };
        let first = rest.chars().next().ok_or(Parse::More)?;
        let pos = b.sel.head;
        let len = b.len_chars();
        let (r, linewise) = if first == op {
            let l = b.line_of(pos);
            let l2 = (l + count.unwrap_or(1) - 1).min(b.len_lines() - 1);
            (pos..b.line_start(l2), true)
        } else if first == 'i' || first == 'a' {
            let obj = rest[1..].chars().next().ok_or(Parse::More)?;
            (
                text_object(b, pos, first == 'i', obj).ok_or(Parse::Bad)?,
                false,
            )
        } else {
            let m = &rest[..motion_len(rest)?];
            // `cw` on a word changes to its end, like `ce`.
            let m = match m {
                "w" if op == 'c' && !at(b, pos).is_whitespace() => "e",
                "W" if op == 'c' && !at(b, pos).is_whitespace() => "E",
                m => m,
            };
            let (t, kind) = self.motion(b, pos, m, count).ok_or(Parse::Bad)?;
            let (s, e) = (pos.min(t), pos.max(t));
            match kind {
                Kind::Linewise => (s..e, true),
                Kind::Inclusive => (s..(e + 1).min(len), false),
                Kind::Exclusive => {
                    let tl = b.line_of(e);
                    // `dw` on a line's last word stops at the line's end.
                    let e = if matches!(m, "w" | "W")
                        && tl > b.line_of(s)
                        && e <= first_nonblank(b, tl)
                    {
                        b.line_end(tl - 1)
                    } else {
                        e
                    };
                    (s..e, false)
                }
            }
        };
        if r.is_empty() && !linewise && op != 'c' {
            return Ok(Effect::None);
        }
        let e = self.apply(b, op, r, linewise);
        if op != 'y' {
            self.last_change = Some((keys.to_string(), None));
        }
        Ok(e)
    }

    /// Run operator `op` over `r` (widened to whole lines if `linewise`).
    fn apply(&mut self, b: &mut Buffer, op: char, mut r: Range<usize>, linewise: bool) -> Effect {
        let len = b.len_chars();
        let (l0, l1) = (b.line_of(r.start), b.line_of(r.end));
        if linewise {
            let next = l1 + 1;
            r = b.line_start(l0)..if next < b.len_lines() {
                b.line_start(next)
            } else {
                len
            };
        }
        let mut text = b.slice(r.clone());
        if linewise && !text.ends_with('\n') {
            text.push('\n');
        }
        let caret = |b: &mut Buffer, at: usize| b.set_selection(Selection::caret(clamp(b, at)));
        match op {
            'y' => {
                let head = b.sel.head.min(len);
                let at = match linewise {
                    true if b.line_of(head) == l0 => head,
                    true => first_nonblank(b, l0),
                    false => r.start,
                };
                caret(b, at);
            }
            'd' => {
                // Deleting the last lines takes the newline before them.
                if linewise && r.end == len && r.start > 0 && !b.slice(r.clone()).ends_with('\n') {
                    r.start -= 1;
                }
                b.replace(r.clone(), "");
                let at = r.start.min(b.len_chars());
                let at = if linewise {
                    first_nonblank(b, b.line_of(at))
                } else {
                    at
                };
                caret(b, at);
            }
            'c' => {
                if linewise {
                    let s = b.line_start(l0);
                    let indent = b.slice(s..first_nonblank(b, l0));
                    b.replace(s..b.line_end(l1), &indent);
                } else {
                    b.replace(r.clone(), "");
                }
                self.mode = Mode::Insert;
            }
            '>' | '<' => {
                b.set_selection(Selection {
                    anchor: b.line_start(l0),
                    head: b.line_end(l1),
                });
                if op == '>' {
                    b.indent()
                } else {
                    b.outdent()
                }
                caret(b, first_nonblank(b, l0));
                return Effect::None;
            }
            _ => {
                let t = swap_case(&b.slice(r.clone()));
                b.replace(r.clone(), &t);
                caret(b, r.start);
                return Effect::None;
            }
        }
        if text.is_empty() {
            return Effect::None; // `C` or `s` on an empty line: keep the register
        }
        self.register = text.clone();
        self.linewise = linewise;
        Effect::Yank(text)
    }

    /// `p` (after the caret or below its line) or `P` (before / above), `n` times.
    fn put(&mut self, b: &mut Buffer, before: bool, n: usize) {
        if self.register.is_empty() {
            return;
        }
        if self.register.len().saturating_mul(n) > MAX_PUT_BYTES {
            self.status = Some(format!("Not put: over {} MB", MAX_PUT_BYTES >> 20));
            return;
        }
        let text = self.register.repeat(n);
        let pos = b.sel.head;
        let line = b.line_of(pos);
        if self.linewise {
            let (at, ins, first) = if before {
                (b.line_start(line), text, line)
            } else if line + 1 < b.len_lines() {
                (b.line_start(line + 1), text, line + 1)
            } else {
                let t = format!("\n{}", text.strip_suffix('\n').unwrap_or(&text));
                (b.len_chars(), t, line + 1)
            };
            b.replace(at..at, &ins);
            b.set_selection(Selection::caret(first_nonblank(b, first)));
        } else {
            let at = if before || line_len(b, line) == 0 {
                pos
            } else {
                pos + 1
            };
            b.replace(at..at, &text);
            let end = at + text.chars().count() - 1;
            b.set_selection(Selection::caret(clamp(b, end)));
        }
    }

    /// The buffer selection showing visual mode's (inclusive) span.
    fn visual_sel(&self, b: &Buffer) -> Selection {
        let len = b.len_chars();
        let (a, c) = (self.visual.0.min(len), self.visual.1.min(len));
        let sel = |anchor: usize, head: usize| Selection {
            anchor: anchor.min(len),
            head: head.min(len),
        };
        if self.mode == Mode::VisualLine {
            let (la, lc) = (b.line_of(a), b.line_of(c));
            let after = |l: usize| {
                if l + 1 < b.len_lines() {
                    b.line_start(l + 1)
                } else {
                    len
                }
            };
            if lc >= la {
                sel(b.line_start(la), after(lc))
            } else {
                sel(after(la), b.line_start(lc))
            }
        } else if c >= a {
            sel(a, c + 1)
        } else {
            sel(a + 1, c)
        }
    }

    fn visual_key(&mut self, b: &mut Buffer, keys: &str) -> Result<Effect, Parse> {
        let len = b.len_chars();
        self.visual = (self.visual.0.min(len), self.visual.1.min(len));
        if b.sel != self.visual_sel(b) {
            // The selection changed under us (a click or drag): follow it.
            let s = b.sel;
            self.visual = if s.head > s.anchor {
                (s.anchor, s.head - 1)
            } else if s.head < s.anchor {
                (s.anchor - 1, s.head)
            } else {
                (s.head, s.head)
            };
        }
        let (count, rest) = count_of(keys);
        let c = rest.chars().next().ok_or(Parse::More)?;
        let (a, cur) = self.visual;
        match c {
            'v' | 'V' => {
                let m = if c == 'v' {
                    Mode::Visual
                } else {
                    Mode::VisualLine
                };
                if self.mode == m {
                    self.mode = Mode::Normal;
                    b.set_selection(Selection::caret(clamp(b, cur)));
                    return Ok(Effect::None);
                }
                self.mode = m;
            }
            'o' => self.visual = (cur, a),
            'd' | 'x' | 'y' | 'c' | '>' | '<' | '~' => {
                let linewise = self.mode == Mode::VisualLine;
                self.mode = Mode::Normal;
                b.set_selection(Selection::caret(cur.min(len)));
                let op = if c == 'x' { 'd' } else { c };
                // Whole lines widen in `apply`; one past an empty line would take the next.
                let end = if linewise { a.max(cur) } else { a.max(cur) + 1 };
                let r = a.min(cur).min(len)..end.min(len);
                return Ok(self.apply(b, op, r, linewise));
            }
            _ => {
                let m = &rest[..motion_len(rest)?];
                let (t, _) = self.motion(b, cur, m, count).ok_or(Parse::Bad)?;
                self.visual.1 = clamp(b, t);
            }
        }
        let s = self.visual_sel(b);
        b.set_selection(s);
        Ok(Effect::None)
    }
}

fn swap_case(s: &str) -> String {
    s.chars()
        .flat_map(|c| -> Box<dyn Iterator<Item = char>> {
            if c.is_uppercase() {
                Box::new(c.to_lowercase())
            } else {
                Box::new(c.to_uppercase())
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Selection;

    /// A buffer in command mode with the caret at `|` (removed from the text).
    fn setup(text: &str) -> (Vintage, Buffer) {
        let at = text
            .find('|')
            .map(|i| text[..i].chars().count())
            .unwrap_or(0);
        let mut b = Buffer::from_str(&text.replacen('|', "", 1));
        b.set_selection(Selection::caret(at));
        let v = Vintage {
            mode: Mode::Normal,
            ..Default::default()
        };
        (v, b)
    }

    fn feed(v: &mut Vintage, b: &mut Buffer, keys: &str) -> Effect {
        let mut last = Effect::None;
        for k in keys.chars() {
            last = v.key(b, k);
        }
        last
    }

    /// Text with `|` at the caret.
    fn show(b: &Buffer) -> String {
        let mut t = b.text();
        let at = t.char_indices().nth(b.sel.head).map_or(t.len(), |(i, _)| i);
        t.insert(at, '|');
        t
    }

    fn run(text: &str, keys: &str) -> String {
        let (mut v, mut b) = setup(text);
        feed(&mut v, &mut b, keys);
        show(&b)
    }

    #[test]
    fn word_motions_take_counts() {
        assert_eq!(run("|one two three", "w"), "one |two three");
        assert_eq!(run("|one two three", "2w"), "one two |three");
        assert_eq!(run("one two |three", "b"), "one |two three");
        assert_eq!(run("|one two", "e"), "on|e two");
        assert_eq!(run("|a.b c", "W"), "a.b |c");
        assert_eq!(run("|a.b c", "w"), "a|.b c");
        assert_eq!(run("a.b |c", "B"), "|a.b c");
        assert_eq!(run("|ab.cd x", "E"), "ab.c|d x");
    }

    #[test]
    fn line_motions() {
        assert_eq!(run("  ab|cd", "0"), "|  abcd");
        assert_eq!(run("  ab|cd", "^"), "  |abcd");
        assert_eq!(run("|abcd\nxy", "$"), "abc|d\nxy");
        assert_eq!(run("a|bc\nxyz\nq", "j"), "abc\nx|yz\nq");
        assert_eq!(run("abc\nxyz\nq|", "2k"), "|abc\nxyz\nq");
        assert_eq!(run("abc\nx|yz\n  q", "G"), "abc\nxyz\n  |q");
        assert_eq!(run("abc\nx|yz\n  q", "gg"), "|abc\nxyz\n  q");
        assert_eq!(run("abc\nxyz\n  |q", "2G"), "abc\n|xyz\n  q");
        // Carets sit on characters: `l` stops on the last one.
        assert_eq!(run("a|b", "5l"), "a|b");
        assert_eq!(run("ab|c", "h"), "a|bc");
    }

    #[test]
    fn find_char_motions_repeat() {
        assert_eq!(run("|a,b,c,d", "f,"), "a|,b,c,d");
        assert_eq!(run("|a,b,c,d", "2f,"), "a,b|,c,d");
        assert_eq!(run("|a,b,c,d", "t,"), "|a,b,c,d");
        assert_eq!(run("|ab,b,c,d", "t,"), "a|b,b,c,d");
        assert_eq!(run("|a,b,c,d", "f,;"), "a,b|,c,d");
        assert_eq!(run("|a,b,c,d", "f,;,"), "a|,b,c,d");
        assert_eq!(run("a,b,c|,d", "F,"), "a,b|,c,d");
        assert_eq!(run("a,b,c|,d", "T,"), "a,b,|c,d");
    }

    #[test]
    fn bracket_and_paragraph_motions() {
        assert_eq!(run("|f(a(b)c)", "%"), "f(a(b)c|)");
        assert_eq!(run("f(a(b)c|)", "%"), "f|(a(b)c)");
        assert_eq!(run("|a\nb\n\nc\n\nd", "}"), "a\nb\n|\nc\n\nd");
        assert_eq!(run("|a\nb\n\nc\n\nd", "2}"), "a\nb\n\nc\n|\nd");
        assert_eq!(run("a\nb\n\nc\n|d", "{"), "a\nb\n|\nc\nd");
    }

    #[test]
    fn delete_with_motions_and_counts() {
        assert_eq!(run("|one two three", "dw"), "|two three");
        assert_eq!(run("|one two three", "2dw"), "|three");
        assert_eq!(run("|one two three", "d2w"), "|three");
        // `dw` on the last word of a line keeps the newline.
        assert_eq!(run("a |bc\nd", "dw"), "a| \nd");
        assert_eq!(run("|one two", "de"), "| two");
        assert_eq!(run("on|e two", "d$"), "o|n");
        assert_eq!(run("on|e two", "D"), "o|n");
        assert_eq!(run("one t|wo", "d0"), "|wo");
        assert_eq!(run("|abc", "x"), "|bc");
        assert_eq!(run("|abcd", "3x"), "|d");
        assert_eq!(run("ab|c", "X"), "a|c");
        assert_eq!(run("a|,b,c", "dt,"), "a|,c");
        assert_eq!(run("|a,b,c", "df,"), "|b,c");
    }

    #[test]
    fn linewise_delete_yank_and_put() {
        assert_eq!(run("a\n|b\nc", "dd"), "a\n|c");
        assert_eq!(run("a\nb\n|c", "dd"), "a\n|b");
        assert_eq!(run("|a\nb\nc\nd", "2dd"), "|c\nd");
        assert_eq!(run("|a\nb\nc", "dj"), "|c");
        assert_eq!(run("|a\n  b\nc", "yyjp"), "a\n  b\n|a\nc");
        assert_eq!(run("|a\nb", "yyP"), "|a\na\nb");
        assert_eq!(run("a\n|b", "ddP"), "|b\na");
        assert_eq!(run("a\n|b", "ddp"), "a\n|b");
        assert_eq!(run("|a\nb", "Yjp"), "a\nb\n|a");
        assert_eq!(run("|a\nb", "yy2p"), "a\n|a\na\nb");
    }

    #[test]
    fn charwise_put() {
        assert_eq!(run("|abc", "ylp"), "a|abc");
        assert_eq!(run("|abc", "ywP"), "ab|cabc");
        assert_eq!(run("|ab cd", "dwP"), "ab| cd");
    }

    #[test]
    fn yank_reports_the_text_for_the_clipboard() {
        let (mut v, mut b) = setup("|one two");
        assert_eq!(feed(&mut v, &mut b, "yw"), Effect::Yank("one ".into()));
        assert_eq!(feed(&mut v, &mut b, "yy"), Effect::Yank("one two\n".into()));
        assert_eq!(show(&b), "|one two");
    }

    #[test]
    fn clipboard_text_becomes_the_register() {
        let (mut v, mut b) = setup("|ab");
        v.set_clipboard("X\n");
        feed(&mut v, &mut b, "p");
        assert_eq!(show(&b), "ab\n|X");
        v.set_clipboard("Y");
        feed(&mut v, &mut b, "p");
        assert_eq!(show(&b), "ab\nX|Y");
    }

    #[test]
    fn change_enters_insert_and_is_one_undo_step() {
        let (mut v, mut b) = setup("|one two");
        feed(&mut v, &mut b, "cw");
        assert_eq!(v.mode, Mode::Insert);
        assert_eq!(show(&b), "| two");
        b.type_text("x");
        b.type_text("y");
        feed(&mut v, &mut b, "\x1b");
        assert_eq!(v.mode, Mode::Normal);
        assert_eq!(show(&b), "x|y two");
        feed(&mut v, &mut b, "u");
        assert_eq!(b.text(), "one two");
    }

    #[test]
    fn change_commands() {
        assert_eq!(run("  a|b\nc", "cc\x1b"), " | \nc");
        assert_eq!(run("a|bc", "C\x1b"), "|a");
        assert_eq!(run("|one two", "ce\x1b"), "| two");
        assert_eq!(run("on|e two", "ciw\x1b"), "| two");
    }

    #[test]
    fn insert_commands_place_the_caret() {
        let check = |text: &str, keys: &str, want: &str| {
            let (mut v, mut b) = setup(text);
            feed(&mut v, &mut b, keys);
            assert_eq!(v.mode, Mode::Insert, "{keys}");
            assert_eq!(show(&b), want, "{keys}");
        };
        check("a|bc", "i", "a|bc");
        check("a|bc", "a", "ab|c");
        check("  a|bc", "I", "  |abc");
        check("a|bc\nd", "A", "abc|\nd");
        check("  a|bc\nd", "o", "  abc\n  |\nd");
        check("  a|bc\nd", "O", "  |\n  abc\nd");
    }

    #[test]
    fn escape_from_insert_steps_back_and_groups_typing() {
        let (mut v, mut b) = setup("|ab");
        feed(&mut v, &mut b, "A");
        b.type_text("c");
        b.type_text("d");
        assert!(v.escape(&mut b));
        assert_eq!(show(&b), "abc|d");
        feed(&mut v, &mut b, "u");
        assert_eq!(b.text(), "ab");
        // Esc in command mode with nothing pending is left to the editor.
        assert!(!v.escape(&mut b));
    }

    #[test]
    fn small_edits() {
        assert_eq!(run("|a\n  b\nc", "J"), "a| b\nc");
        assert_eq!(run("|a\nb\nc", "3J"), "a b| c");
        assert_eq!(run("|abc", "rx"), "|xbc");
        assert_eq!(run("|abc", "2rx"), "x|xc");
        assert_eq!(run("|aBc", "~"), "A|Bc");
        assert_eq!(run("|aBc", "3~"), "Ab|C");
    }

    #[test]
    fn every_command_is_one_undo_step_and_redo_works() {
        let (mut v, mut b) = setup("|a\nb\nc\nd");
        feed(&mut v, &mut b, "3dd");
        assert_eq!(b.text(), "d");
        feed(&mut v, &mut b, "u");
        assert_eq!(b.text(), "a\nb\nc\nd");
        feed(&mut v, &mut b, "\x12");
        assert_eq!(b.text(), "d");
    }

    #[test]
    fn dot_repeats_the_last_change() {
        assert_eq!(run("|a b c d", "dw."), "|c d");
        assert_eq!(run("|a b c d", "dw2."), "|d");
        let (mut v, mut b) = setup("|one two");
        feed(&mut v, &mut b, "ciw");
        b.type_text("X");
        feed(&mut v, &mut b, "\x1bw.");
        assert_eq!(show(&b), "X |X");
        let (mut v, mut b) = setup("|a\nb");
        feed(&mut v, &mut b, "A");
        b.type_text(";");
        feed(&mut v, &mut b, "\x1bj.");
        assert_eq!(b.text(), "a;\nb;");
    }

    #[test]
    fn text_objects() {
        assert_eq!(run("one t|wo three", "diw"), "one | three");
        assert_eq!(run("one t|wo three", "daw"), "one |three");
        assert_eq!(run("x = \"a|bc\";", "di\""), "x = \"|\";");
        assert_eq!(run("x = \"a|bc\";", "da\""), "x = |;");
        assert_eq!(run("f(a, (|b), c)", "di("), "f(a, (|), c)");
        assert_eq!(run("f(a|, (b), c)", "di("), "f(|)");
        assert_eq!(run("f(a|, (b), c)", "da("), "|f");
        assert_eq!(run("{ a[|1] }", "di["), "{ a[|] }");
        assert_eq!(run("{ a[|1] }", "di{"), "{|}");
        assert_eq!(run("{ a[|1] }", "ca{\x1b"), "|");
        assert_eq!(run("{ a[|1] }", "yi{P"), "{ a[1]|  a[1] }");
    }

    #[test]
    fn visual_line_edges() {
        assert_eq!(run("a\n|\nb", "Vd"), "a\n|b");
        assert_eq!(run("a\n|b", "V~"), "a\n|B");
        // The text shrank under visual mode (Ctrl+X passes through): no panic.
        let (mut v, mut b) = setup("a\nb\n|c");
        feed(&mut v, &mut b, "V");
        b.replace(0..b.len_chars(), "");
        feed(&mut v, &mut b, "j");
    }

    #[test]
    fn visual_mode() {
        let (mut v, mut b) = setup("a|bcd");
        feed(&mut v, &mut b, "vl");
        assert_eq!(v.mode, Mode::Visual);
        assert_eq!(b.sel.range(), 1..3);
        feed(&mut v, &mut b, "d");
        assert_eq!((v.mode, show(&b)), (Mode::Normal, "a|d".into()));
        assert_eq!(run("a|bcd", "vhy"), "|abcd");
        assert_eq!(run("a|bcd", "v~"), "a|Bcd");
        assert_eq!(run("a\n|b\nc\nd", "Vjd"), "a\n|d");
        assert_eq!(run("a\n|b\nc", "Vyjp"), "a\nb\nc\n|b");
        assert_eq!(run("a\n|b\nc", "Vj>"), "a\n    |b\n    c");
        assert_eq!(run("a\n    |b\n    c", "Vj<"), "a\n|b\nc");
        let (mut v, mut b) = setup("a|bc");
        feed(&mut v, &mut b, "vc");
        assert_eq!((v.mode, show(&b)), (Mode::Insert, "a|c".into()));
        let (mut v, mut b) = setup("a|bc");
        feed(&mut v, &mut b, "vl");
        assert!(v.escape(&mut b));
        assert_eq!((v.mode, show(&b)), (Mode::Normal, "ab|c".into()));
    }

    #[test]
    fn search() {
        assert_eq!(run("|a foo b foo", "/foo\n"), "a |foo b foo");
        assert_eq!(run("|a foo b foo", "/foo\nn"), "a foo b |foo");
        assert_eq!(run("|a foo b foo", "/foo\nnn"), "a |foo b foo");
        assert_eq!(run("|a foo b foo", "/foo\nN"), "a foo b |foo");
        assert_eq!(run("a foo b |foo", "?foo\n"), "a |foo b foo");
        assert_eq!(run("|foo x foobar foo", "*"), "foo x foobar |foo");
        assert_eq!(run("foo x foobar |foo", "#"), "|foo x foobar foo");
        // The full scan's tiling: "aaaa" holds "aa" at 0 and 2, never at 1.
        assert_eq!(run("|aaaa\naa", "/aa\n"), "aa|aa\naa");
        assert_eq!(run("|aaaa\naa", "/aa\nn"), "aaaa\n|aa");
        assert_eq!(run("|aaaa\naa", "/aa\nnn"), "|aaaa\naa");
        assert_eq!(run("a|aaa\naa", "?aa\n"), "|aaaa\naa");
        assert_eq!(run("|aaaa\naa", "?aa\n"), "aaaa\n|aa");
        assert_eq!(run("|aaaa\naa", "/aa\n2n"), "|aaaa\naa");
        // Anchors per line, and a pattern that can span lines.
        assert_eq!(run("|xa\na\na", "/^a\n"), "xa\n|a\na");
        assert_eq!(run("|xa\na\na", "/^a\nnn"), "xa\n|a\na");
        assert_eq!(run("xa\n|a\na", "?a$\n"), "x|a\na\na");
        assert_eq!(run("|xa\na\nb", "/a\\sb\n"), "xa\n|a\nb");
        let (mut v, mut b) = setup("|abc");
        assert_eq!(
            feed(&mut v, &mut b, "/zz\n"),
            Effect::Status("Pattern not found: zz".into())
        );
    }

    #[test]
    fn command_line() {
        let (mut v, mut b) = setup("|a\nb\nc");
        feed(&mut v, &mut b, ":w");
        assert_eq!(v.label().as_deref(), Some(":w"));
        assert_eq!(feed(&mut v, &mut b, "\n"), Effect::Save);
        assert_eq!(feed(&mut v, &mut b, ":q\n"), Effect::Close);
        assert_eq!(feed(&mut v, &mut b, ":wq\n"), Effect::SaveClose);
        assert_eq!(feed(&mut v, &mut b, ":3\n"), Effect::None);
        assert_eq!(b.sel.head, 4);
        assert_eq!(feed(&mut v, &mut b, ":x\n"), Effect::Close);
        assert!(matches!(feed(&mut v, &mut b, ":zz\n"), Effect::Status(_)));
        feed(&mut v, &mut b, ":w\x08\x08");
        assert_eq!(v.label(), None);
    }

    #[test]
    fn labels() {
        let (mut v, mut b) = setup("|ab");
        assert_eq!(v.label(), None);
        feed(&mut v, &mut b, "v");
        assert_eq!(v.label().as_deref(), Some("-- VISUAL --"));
        feed(&mut v, &mut b, "V");
        assert_eq!(v.label().as_deref(), Some("-- VISUAL LINE --"));
        feed(&mut v, &mut b, "Vi");
        assert_eq!(v.label().as_deref(), Some("-- INSERT --"));
    }

    #[test]
    fn caret_left_at_line_end_is_pulled_onto_the_last_char() {
        // A click or undo can leave the caret after the last char.
        let (mut v, mut b) = setup("abc|\nd");
        feed(&mut v, &mut b, "x");
        assert_eq!(show(&b), "a|b\nd");
    }

    #[test]
    fn mouse_selection_in_command_mode_becomes_visual() {
        let (mut v, mut b) = setup("abcd");
        b.set_selection(Selection { anchor: 1, head: 3 });
        feed(&mut v, &mut b, "d");
        assert_eq!(show(&b), "a|d");
    }

    // ---- review6: failing tests ----

    #[test]
    fn review6_change_on_an_empty_line_keeps_the_register() {
        // `C` on an empty line deletes nothing, yet sets the register (and clipboard) to "".
        let (mut v, mut b) = setup("|foo\n\n");
        feed(&mut v, &mut b, "yiwjC");
        let e = feed(&mut v, &mut b, "\x1bp");
        assert_eq!(b.text(), "foo\nfoo\n", "p after C on an empty line: {e:?}");
    }

    #[test]
    fn review6_change_on_an_empty_line_does_not_clear_the_clipboard() {
        let (mut v, mut b) = setup("foo\n|\n");
        assert_ne!(feed(&mut v, &mut b, "C"), Effect::Yank(String::new()));
        let (mut v, mut b) = setup("foo\n|\n");
        assert_ne!(feed(&mut v, &mut b, "s"), Effect::Yank(String::new()));
    }

    #[test]
    fn review6_huge_put_count_does_not_panic() {
        // register.repeat(n): "capacity overflow" panic in release too; 999999999p aborts on OOM.
        let _ = run("|ab", "yl18446744073709551615p");
    }

    #[test]
    fn review6_huge_replace_count_does_not_panic() {
        // pos + n overflows: debug panics; release wraps to pos - 1 and repeat(n) panics.
        let _ = run("a|b", "18446744073709551615rx");
    }

    #[test]
    fn review6_operator_count_product_does_not_overflow() {
        // 2^32 * 2^32: debug panics; release wraps to a count of 0.
        let _ = run("|a b c", "4294967296d4294967296w");
    }

    #[test]
    fn review6_dot_with_a_count_replaces_the_operators_counts() {
        // vim: after `2d2w`, `5.` deletes 5 words, not 5 * 2.
        let r = run("|1 2 3 4 5 6 7 8 9 10 11 12", "2d2w5.");
        assert_eq!(r, "|10 11 12");
    }

    #[test]
    fn review6_search_counts_wrap_without_looping() {
        assert_eq!(run("|ab x ab x ab", "2*"), "ab x ab x |ab");
        assert_eq!(run("|ab x ab x ab", "3*"), "|ab x ab x ab");
        let _ = run("|ab x ab x ab", "99999999*");
        let _ = run("|ab x ab", "99999999w99999999b99999999e99999999u");
    }
}
