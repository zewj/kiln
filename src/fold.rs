//! Code folding: the region a line folds, and the set of folded regions.
//!
//! Regions come from indentation: a line followed by more-indented lines (blank lines inside
//! count). A following line at the header's own indent that only closes brackets (`}`, `)];`)
//! joins the region and is shown after the fold marker, as in `fn x() {…}`.

use std::ops::Range;

/// A foldable region: `start` is the header line, `start + 1..=end` are the hidden lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub start: usize,
    pub end: usize,
    /// `end` is a closing-bracket line, drawn after the marker.
    pub closer: bool,
}

/// Whether trimmed line text only closes brackets: starts with one and opens none.
pub fn is_closer(trimmed: &str) -> bool {
    trimmed.starts_with(['}', ')', ']']) && !trimmed.contains(['{', '(', '['])
}

/// The region `line` heads, if any. `indent(l)` is line `l`'s indent (None if blank),
/// `closer(l)` whether it only closes brackets. Reads only the region's lines and the one after.
pub fn region_at(
    line: usize,
    lines: usize,
    indent: impl Fn(usize) -> Option<usize>,
    closer: impl Fn(usize) -> bool,
) -> Option<Region> {
    let base = indent(line)?;
    let mut end = line;
    for k in line + 1..lines {
        match indent(k) {
            None => {}
            Some(i) if i > base => end = k,
            Some(i) => {
                if i == base && end > line && closer(k) {
                    return Some(Region {
                        start: line,
                        end: k,
                        closer: true,
                    });
                }
                break;
            }
        }
    }
    (end > line).then_some(Region {
        start: line,
        end,
        closer: false,
    })
}

/// Whether `line` heads a region; reads only up to the next non-blank line.
pub fn foldable(line: usize, lines: usize, indent: impl Fn(usize) -> Option<usize>) -> bool {
    let Some(base) = indent(line) else {
        return false;
    };
    (line + 1..lines).find_map(indent).is_some_and(|i| i > base)
}

/// The innermost region holding `line`, as its header or inside it.
pub fn enclosing(
    line: usize,
    lines: usize,
    indent: impl Fn(usize) -> Option<usize>,
    closer: impl Fn(usize) -> bool,
) -> Option<Region> {
    if let Some(r) = region_at(line, lines, &indent, &closer) {
        return Some(r);
    }
    // Only a line indented less than everything since can head a region holding `line`.
    let mut min = match indent(line) {
        Some(i) if closer(line) => i + 1,
        Some(i) => i,
        None => usize::MAX,
    };
    for k in (0..line).rev() {
        match indent(k) {
            Some(i) if i < min => {
                min = i;
                if let Some(r) = region_at(k, lines, &indent, &closer)
                    && r.end >= line
                {
                    return Some(r);
                }
                if i == 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

/// Every region nested `depth` regions deep (0: outermost), in one pass over the lines.
#[cfg(test)]
fn regions_at_depth(
    depth: usize,
    lines: usize,
    indent: impl Fn(usize) -> Option<usize>,
    closer: impl Fn(usize) -> bool,
) -> Vec<Region> {
    (indent_regions(lines, indent, closer).into_iter())
        .filter_map(|(r, d)| (d == depth).then_some(r))
        .collect()
}

/// Every indent region with its depth, sorted by start.
fn indent_regions(
    lines: usize,
    indent: impl Fn(usize) -> Option<usize>,
    closer: impl Fn(usize) -> bool,
) -> Vec<(Region, usize)> {
    // Lines that may head a region, each indented more than the one below it: the regions
    // still open, outermost first.
    let mut open: Vec<(usize, usize)> = vec![];
    let mut out = vec![];
    // The last non-blank line seen.
    let mut prev = 0;
    for k in 0..lines {
        let Some(i) = indent(k) else { continue };
        while let Some(&(h, hi)) = open.last()
            && hi >= i
        {
            open.pop();
            if prev > h {
                let closes = hi == i && closer(k);
                let end = if closes { k } else { prev };
                out.push((
                    Region {
                        start: h,
                        end,
                        closer: closes,
                    },
                    open.len(),
                ));
            }
        }
        open.push((k, i));
        prev = k;
    }
    while let Some((h, _)) = open.pop() {
        if prev > h {
            out.push((
                Region {
                    start: h,
                    end: prev,
                    closer: false,
                },
                open.len(),
            ));
        }
    }
    out.sort_by_key(|(r, _)| r.start);
    out
}

/// Every line's indent and whether it only closes brackets, as Fold Level reads them, from one
/// pass over the bytes: `leading_cols` of the line with its break (`Rope::lines`), and
/// `is_closer` of its first `max` chars trimmed. None if lines break at anything but '\n'
/// (ropey counts those too).
pub fn line_heads(
    rope: &ropey::Rope,
    tab_width: usize,
    max: usize,
) -> Option<Vec<(Option<usize>, bool)>> {
    use crate::display::leading_cols;
    /// Where the pass is in a line.
    #[derive(Clone, Copy, PartialEq)]
    enum At {
        /// In the leading whitespace: its columns and chars so far.
        Lead(usize, usize),
        /// Past a leading closing bracket, with this many chars of the first `max` left.
        Closer(usize),
        /// Nothing more to read on this line.
        Done,
        /// A non-ASCII char in the leading whitespace: left to `leading_cols`.
        Slow,
    }
    let tab_width = tab_width.max(1);
    let mut out = Vec::with_capacity(rope.len_lines());
    let mut slow = vec![];
    let (mut at, mut head) = (At::Lead(0, 0), (None, false));
    for chunk in rope.chunks() {
        let bytes = chunk.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if matches!(at, At::Done | At::Slow) {
                // `i` is on a char boundary here.
                match chunk[i..].find('\n') {
                    Some(p) => i += p,
                    None => break,
                }
            }
            let b = bytes[i];
            match at {
                At::Lead(col, n) => {
                    let col = match b {
                        b'\t' => col + tab_width - col % tab_width,
                        b'\n' | b' ' | 0x0b..=0x0d => col + 1,
                        0x80.. => {
                            // Search on from the char's first byte.
                            at = At::Slow;
                            continue;
                        }
                        _ => {
                            head.0 = Some(col);
                            at = match b {
                                b'}' | b')' | b']' => At::Closer(max - n - 1),
                                _ => At::Done,
                            };
                            head.1 = at != At::Done;
                            i += 1;
                            continue;
                        }
                    };
                    at = At::Lead(col, n + 1);
                    if n + 1 == max {
                        head.0 = Some(col);
                        at = At::Done;
                    }
                }
                At::Closer(left) if b != b'\n' => {
                    // A UTF-8 continuation byte is not a char of its own.
                    if b & 0xc0 != 0x80 {
                        if left == 0 {
                            at = At::Done;
                        } else if matches!(b, b'{' | b'(' | b'[') {
                            head.1 = false;
                            at = At::Done;
                        } else {
                            at = At::Closer(left - 1);
                        }
                    }
                }
                _ => {}
            }
            if b == b'\n' {
                if at == At::Slow {
                    slow.push(out.len());
                }
                out.push(head);
                (at, head) = (At::Lead(0, 0), (None, false));
            }
            i += 1;
        }
    }
    if at == At::Slow {
        slow.push(out.len());
    }
    out.push(head);
    if out.len() != rope.len_lines() {
        return None;
    }
    for l in slow {
        let line = rope.line(l);
        let first: String = line.chars().take(max).collect();
        out[l] = (
            leading_cols(line.chars(), tab_width, max),
            is_closer(first.trim()),
        );
    }
    Some(out)
}

/// What a language folds beyond indentation: bracket pairs, comments and Markdown sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Syntax {
    /// Line comment token; "" for none.
    pub line: &'static str,
    pub block: Option<(&'static str, &'static str)>,
    /// String quotes; those in `multi` may span lines.
    pub quotes: &'static [u8],
    pub multi: &'static [u8],
    /// Rust: lifetimes and char literals, raw strings, nested block comments.
    pub rust: bool,
    /// Python: triple-quoted strings.
    pub triple: bool,
    pub brackets: bool,
    /// Sections from `#` headings.
    pub markdown: bool,
    /// Bytes that may start a token in code, from the fields above.
    special: [bool; 256],
}

const PLAIN: Syntax = Syntax {
    line: "",
    block: None,
    quotes: b"",
    multi: b"",
    rust: false,
    triple: false,
    brackets: true,
    markdown: false,
    special: [false; 256],
};

/// `syn` with its `special` table filled in.
fn with_table(mut syn: Syntax) -> Syntax {
    let mut firsts: Vec<u8> = syn.quotes.to_vec();
    firsts.extend(syn.line.bytes().next());
    firsts.extend(syn.block.and_then(|b| b.0.bytes().next()));
    if syn.brackets {
        firsts.extend(b"{}[]()");
    }
    for b in firsts {
        syn.special[b as usize] = true;
    }
    syn
}

/// The fold syntax for a file extension; unknown ones fold brackets only.
pub fn syntax_for(ext: Option<&str>) -> Syntax {
    let c = Syntax {
        line: "//",
        block: Some(("/*", "*/")),
        quotes: b"\"'",
        ..PLAIN
    };
    let hash = Syntax {
        line: "#",
        block: None,
        ..c
    };
    with_table(match ext.unwrap_or("").to_ascii_lowercase().as_str() {
        "rs" => Syntax {
            multi: b"\"",
            rust: true,
            ..c
        },
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "tsx" | "go" => Syntax {
            quotes: b"\"'`",
            multi: b"`",
            ..c
        },
        "c" | "cc" | "cpp" | "cxx" | "h" | "hh" | "hpp" | "cs" | "java" | "kt" | "kts"
        | "scala" | "swift" | "dart" | "zig" | "php" | "json" | "jsonc" | "scss" | "less"
        | "glsl" | "hlsl" | "wgsl" => c,
        "css" => Syntax { line: "", ..c },
        "py" | "pyw" | "pyi" => Syntax {
            triple: true,
            ..hash
        },
        "sh" | "bash" | "zsh" | "rb" | "toml" | "yaml" | "yml" | "pl" | "r" | "ps1" | "conf"
        | "cmake" => hash,
        "sql" => Syntax { line: "--", ..c },
        "lua" => Syntax {
            line: "--",
            block: Some(("--[[", "]]")),
            ..c
        },
        "hs" => Syntax {
            line: "--",
            block: Some(("{-", "-}")),
            quotes: b"\"",
            ..c
        },
        "ini" => Syntax {
            line: ";",
            block: None,
            quotes: b"",
            ..c
        },
        "lisp" | "clj" | "el" => Syntax {
            line: ";",
            block: None,
            quotes: b"\"",
            ..c
        },
        "html" | "htm" | "xhtml" | "xml" | "svg" | "vue" => Syntax {
            line: "",
            block: Some(("<!--", "-->")),
            quotes: b"",
            ..c
        },
        "md" | "markdown" => Syntax {
            block: Some(("<!--", "-->")),
            brackets: false,
            markdown: true,
            ..PLAIN
        },
        _ => PLAIN,
    })
}

/// Where the lexer is at a line break.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum St {
    Code,
    /// In a block comment, nested this deep.
    Block(u32),
    /// In a string: its quote, triple-quoted, raw with this many `#`s.
    Str(u8, bool, Option<u8>),
}

/// Lex one line's bytes from state `st`, calling `on(open, first)` for each bracket in code,
/// `first` if nothing but whitespace comes before it on the line. Returns whether the line's
/// last code byte (comments and whitespace aside) is an opening bracket.
pub(crate) fn lex(syn: &Syntax, s: &[u8], st: &mut St, mut on: impl FnMut(bool, bool)) -> bool {
    let (mut last_open, mut seen, mut i) = (false, false, 0);
    while i < s.len() {
        let b = s[i];
        match *st {
            St::Block(d) => {
                let (open, close) = syn.block.unwrap_or_default();
                let (o, c) = (open.as_bytes()[0], close.as_bytes()[0]);
                match s[i..].iter().position(|&x| x == c || (syn.rust && x == o)) {
                    Some(p) => i += p,
                    None => break,
                }
                if s[i..].starts_with(close.as_bytes()) {
                    *st = if d > 1 { St::Block(d - 1) } else { St::Code };
                    i += close.len();
                } else if syn.rust && s[i..].starts_with(open.as_bytes()) {
                    *st = St::Block(d + 1);
                    i += open.len();
                } else {
                    i += 1;
                }
                seen = true;
            }
            St::Str(q, triple, raw) => {
                match s[i..].iter().position(|&x| x == q || x == b'\\') {
                    Some(p) => i += p,
                    None => break,
                }
                let b = s[i];
                if raw.is_none() && b == b'\\' {
                    i += 2;
                    continue;
                }
                i += 1;
                if b != q {
                    continue;
                }
                if triple {
                    if s[i..].starts_with(&[q, q]) {
                        (*st, i) = (St::Code, i + 2);
                    }
                } else if let Some(h) = raw {
                    let h = h as usize;
                    if s.len() >= i + h && s[i..i + h].iter().all(|&c| c == b'#') {
                        (*st, i) = (St::Code, i + h);
                    }
                } else {
                    *st = St::Code;
                }
            }
            St::Code => {
                if !syn.special[b as usize] {
                    let rest = &s[i..];
                    let p =
                        (rest.iter().position(|&x| syn.special[x as usize])).unwrap_or(rest.len());
                    if (last_open || !seen) && rest[..p].iter().any(|c| !c.is_ascii_whitespace()) {
                        (last_open, seen) = (false, true);
                    }
                    i += p;
                    continue;
                }
                if let Some((open, _)) = syn.block
                    && s[i..].starts_with(open.as_bytes())
                {
                    (*st, i, seen) = (St::Block(1), i + open.len(), true);
                    continue;
                }
                if !syn.line.is_empty() && s[i..].starts_with(syn.line.as_bytes()) {
                    break;
                }
                let first = !seen;
                seen = true;
                if syn.quotes.contains(&b) {
                    last_open = false;
                    if syn.rust && b == b'\'' {
                        i += rust_quote(&s[i..]);
                        continue;
                    }
                    let raw = (syn.rust && b == b'"')
                        .then(|| raw_hashes(&s[..i]))
                        .flatten();
                    let triple = syn.triple && s[i..].starts_with(&[b, b, b]);
                    i += if triple { 3 } else { 1 };
                    *st = St::Str(b, triple, raw);
                    continue;
                }
                last_open = false;
                if syn.brackets {
                    match b {
                        b'{' | b'[' | b'(' => {
                            on(true, first);
                            last_open = true;
                        }
                        b'}' | b']' | b')' => on(false, first),
                        _ => {}
                    }
                }
                i += 1;
            }
        }
    }
    if let St::Str(q, false, _) = *st
        && !syn.multi.contains(&q)
    {
        *st = St::Code;
    }
    last_open
}

/// Bytes a Rust `'` at `s[0]` takes: a char literal whole, a lifetime's quote alone.
fn rust_quote(s: &[u8]) -> usize {
    if s.get(1) == Some(&b'\\') {
        let rest = s.get(3..).unwrap_or_default();
        return rest.iter().position(|&c| c == b'\'').map_or(1, |p| p + 4);
    }
    let n = match s.get(1) {
        Some(&c) if c >= 0xf0 => 4,
        Some(&c) if c >= 0xe0 => 3,
        Some(&c) if c >= 0xc0 => 2,
        _ => 1,
    };
    if s.get(1 + n) == Some(&b'\'') {
        2 + n
    } else {
        1
    }
}

/// The `#`s of a Rust raw string whose quote follows `before`, if it is one.
fn raw_hashes(before: &[u8]) -> Option<u8> {
    let h = before.iter().rev().take_while(|&&c| c == b'#').count();
    let rest = &before[..before.len() - h];
    let rest = rest.strip_suffix(b"r")?;
    let rest = rest.strip_suffix(b"b").unwrap_or(rest);
    let word = |c: &u8| c.is_ascii_alphanumeric() || *c == b'_';
    (!rest.last().is_some_and(word)).then_some(h as u8)
}

/// A Markdown ATX heading's level.
fn heading(s: &[u8]) -> Option<usize> {
    let h = s.iter().take_while(|&&c| c == b'#').count();
    let space = s.get(h).is_none_or(|c| c.is_ascii_whitespace());
    ((1..=6).contains(&h) && space).then_some(h)
}

fn fence(s: &[u8]) -> bool {
    let t = s.trim_ascii_start();
    t.starts_with(b"```") || t.starts_with(b"~~~")
}

fn blank(s: &[u8]) -> bool {
    s.iter().all(u8::is_ascii_whitespace)
}

/// Longer lines (bytes) head no syntax region, so a minified line costs nothing per frame.
const LINE_CAP: usize = 10_000;
/// Lines `enclosing` lexes back over, per caret.
const LOOK: usize = 2_000;
const FENCE_LOOK: usize = 2_000;

/// Rank of a region kind where several start on one line: the lowest wins.
const BRACKET: u8 = 0;
const BLOCK: u8 = 1;
const RUN: u8 = 2;
const SECTION: u8 = 3;
const INDENT: u8 = 4;

/// Fold regions of a document: brackets, comments and headings by `syn`, else indentation.
/// A header line is lexed as if it starts in code.
pub struct Folder<'a> {
    pub syn: Syntax,
    pub rope: &'a ropey::Rope,
    pub tab: usize,
    /// Chars read for indent and closing-bracket lines, as `line_heads`.
    pub max: usize,
}

impl<'a> Folder<'a> {
    fn lines(&self) -> usize {
        self.rope.len_lines()
    }

    fn text(&self, l: usize) -> std::borrow::Cow<'a, str> {
        let s = self.rope.line(l);
        s.as_str().map_or_else(|| s.to_string().into(), Into::into)
    }

    fn indent(&self, l: usize) -> Option<usize> {
        crate::display::leading_cols(self.rope.line(l).chars(), self.tab, self.max)
    }

    fn closer(&self, l: usize) -> bool {
        let s: String = self.rope.line(l).chars().take(self.max).collect();
        is_closer(s.trim())
    }

    fn is_comment(&self, s: &[u8]) -> bool {
        !self.syn.line.is_empty() && s.trim_ascii_start().starts_with(self.syn.line.as_bytes())
    }

    /// Line `l`'s first `max` chars, enough to tell comments, headings and fences.
    fn head(&self, l: usize) -> std::borrow::Cow<'a, str> {
        let s = self.rope.line(l);
        let s = s.slice(..s.len_chars().min(self.max));
        s.as_str().map_or_else(|| s.to_string().into(), Into::into)
    }

    /// Whether line `l` is too long to head a syntax region.
    fn long(&self, l: usize) -> bool {
        self.rope.line(l).len_bytes() > LINE_CAP
    }

    fn comment_line(&self, l: usize) -> bool {
        l < self.lines() && self.is_comment(self.head(l).as_bytes())
    }

    /// Whether `line` is in a fenced code block, by the fences in the lines just above.
    fn in_fence(&self, line: usize) -> bool {
        let from = line.saturating_sub(FENCE_LOOK);
        (from..line)
            .filter(|&k| fence(self.head(k).as_bytes()))
            .count()
            % 2
            == 1
    }

    /// `line`'s heading level, if it is a heading outside a fence.
    fn heading_at(&self, line: usize) -> Option<usize> {
        if !self.syn.markdown {
            return None;
        }
        let h = heading(self.head(line).as_bytes())?;
        (!self.in_fence(line)).then_some(h)
    }

    /// The region `line` heads, if any.
    pub fn region_at(&self, line: usize) -> Option<Region> {
        self.region_within(line, usize::MAX)
    }

    /// `region_at`, with the bracket, block comment and section scans reading no further than
    /// line `limit`: one closing later falls through to the next kind, as an unclosed one does.
    /// A region ending before `limit` is found as `region_at` finds it.
    pub fn region_within(&self, line: usize, limit: usize) -> Option<Region> {
        self.region_from(line, limit, true)
    }

    /// `region_within`, skipping the bracket scan unless `brackets`.
    fn region_from(&self, line: usize, limit: usize, brackets: bool) -> Option<Region> {
        let n = self.lines();
        if line >= n {
            return None;
        }
        self.syntax_region(line, limit, brackets)
            .or_else(|| region_at(line, n, |l| self.indent(l), |l| self.closer(l)))
    }

    fn syntax_region(&self, line: usize, limit: usize, brackets: bool) -> Option<Region> {
        let end = limit.saturating_add(1).min(self.lines());
        if !self.long(line) {
            let t = self.text(line);
            let mut st = St::Code;
            let mut depth = 0usize;
            let open = lex(&self.syn, t.as_bytes(), &mut st, |o, _| {
                depth = if o {
                    depth + 1
                } else {
                    depth.saturating_sub(1)
                }
            });
            if open
                && brackets
                && let Some(r) = self.bracket_end(line, depth, st, end)
            {
                return Some(r);
            }
            if matches!(st, St::Block(_))
                && let Some(r) = self.block_end(line, st, end)
            {
                return Some(r);
            }
            if self.is_comment(t.as_bytes()) && !(line > 0 && self.comment_line(line - 1)) {
                let mut end = line;
                while self.comment_line(end + 1) {
                    end += 1;
                }
                if end > line {
                    return Some(Region {
                        start: line,
                        end,
                        closer: false,
                    });
                }
            }
        }
        let h = self.heading_at(line)?;
        let (mut last, mut in_f) = (line, false);
        for k in line + 1..self.lines() {
            let t = self.text(k);
            let s = t.as_bytes();
            if fence(s) {
                in_f = !in_f;
            } else if !in_f && heading(s).is_some_and(|x| x <= h) {
                break;
            }
            if !blank(s) {
                // Text past `limit`: the section ends there or later.
                if k > limit {
                    return None;
                }
                last = k;
            }
        }
        (last > line).then_some(Region {
            start: line,
            end: last,
            closer: false,
        })
    }

    /// The region from `start`, whose last code byte opens a bracket `depth` deep, to its close.
    /// Lines from `end` on are not read.
    fn bracket_end(&self, start: usize, depth: usize, mut st: St, end: usize) -> Option<Region> {
        let mut d = depth;
        for k in start + 1..end {
            let mut hit = None;
            lex(
                &self.syn,
                self.text(k).as_bytes(),
                &mut st,
                |open, first| {
                    if hit.is_some() {
                    } else if open {
                        d += 1;
                    } else if d == depth {
                        hit = Some(first);
                    } else {
                        d -= 1;
                    }
                },
            );
            if let Some(first) = hit {
                return bracket_region(start, k, first, self.closer(k));
            }
        }
        None
    }

    /// The region from `start`, which ends inside a block comment, to the line closing it.
    /// Lines from `end` on are not read.
    fn block_end(&self, start: usize, mut st: St, end: usize) -> Option<Region> {
        for k in start + 1..end {
            let t = self.text(k);
            lex(&self.syn, t.as_bytes(), &mut st, |_, _| {});
            if !matches!(st, St::Block(_)) {
                return block_region(&self.syn, start, k, t.as_bytes());
            }
        }
        None
    }

    /// Whether `line` heads a region, reading little beyond the line itself (for the gutter).
    pub fn foldable(&self, line: usize) -> bool {
        let n = self.lines();
        if line >= n {
            return false;
        }
        if !self.long(line) && line + 1 < n {
            let t = self.text(line);
            let next = self.head(line + 1);
            let mut st = St::Code;
            if lex(&self.syn, t.as_bytes(), &mut st, |_, _| {})
                && !next.trim_start().starts_with(['}', ']', ')'])
            {
                return true;
            }
            if let (St::Block(_), Some((_, close))) = (st, self.syn.block)
                && next.trim() != close
            {
                return true;
            }
            if self.is_comment(t.as_bytes())
                && self.is_comment(next.as_bytes())
                && !(line > 0 && self.comment_line(line - 1))
            {
                return true;
            }
        }
        if let Some(h) = self.heading_at(line) {
            let body = (line + 1..n)
                .map(|k| self.head(k))
                .find(|t| !blank(t.as_bytes()))
                .is_some_and(|t| heading(t.as_bytes()).is_none_or(|x| x > h));
            if body {
                return true;
            }
        }
        foldable(line, n, |l| self.indent(l))
    }

    /// The innermost region holding `line`, as its header or inside it.
    pub fn enclosing(&self, line: usize) -> Option<Region> {
        if let Some(r) = self.region_at(line) {
            return Some(r);
        }
        let n = self.lines();
        if line >= n {
            return None;
        }
        let ind = enclosing(line, n, |l| self.indent(l), |l| self.closer(l));
        let mut heads: Vec<usize> = ind.map(|r| r.start).into_iter().collect();
        let holds = |r: &Region| r.start < line && line <= r.end;
        // Brackets and block comments still open at `line`, from a pass over the lines above.
        let from = line.saturating_sub(LOOK);
        let (mut st, mut stack, mut block) = (St::Code, Vec::<Option<usize>>::new(), None);
        for k in from..line {
            let t = self.text(k);
            let code = st == St::Code;
            let open = lex(&self.syn, t.as_bytes(), &mut st, |o, _| {
                if o {
                    stack.push(None);
                } else {
                    stack.pop();
                }
            });
            if open && code && t.len() <= LINE_CAP {
                *stack.last_mut().expect("an opener") = Some(k);
            }
            match st {
                St::Block(_) if code && t.len() <= LINE_CAP => block = Some(k),
                St::Block(_) => {}
                _ => block = None,
            }
        }
        // Whether the bracket at `stack[i]` closes: lexing on from `line` as `bracket_end`
        // would from its header, in one pass for all of them. An inner bracket closes before an
        // outer one, so once one stays open to the end of the file, so do those around it.
        let (mut k, mut depth) = (line, stack.len());
        let mut low = depth;
        let mut closes = |i: usize| {
            while low > i && k < n {
                lex(&self.syn, self.text(k).as_bytes(), &mut st, |o, _| {
                    if o {
                        depth += 1;
                    } else {
                        depth = depth.saturating_sub(1);
                        low = low.min(depth);
                    }
                });
                k += 1;
            }
            low <= i
        };
        let bracket = (stack.iter().enumerate().rev())
            .filter_map(|(i, h)| Some((i, (*h)?)))
            .find_map(|(i, h)| {
                let r = match closes(i) {
                    true => self.region_at(h),
                    false => self.region_from(h, usize::MAX, false),
                };
                r.filter(holds).map(|r| r.start)
            });
        heads.extend(bracket);
        heads.extend(block);
        if self.comment_line(line) {
            let mut s = line;
            while s > from && self.comment_line(s - 1) {
                s -= 1;
            }
            heads.push(s);
        }
        if self.syn.markdown {
            let section = (from..line).rev().filter(|&k| self.heading_at(k).is_some());
            heads.extend(
                section
                    .filter(|&h| self.region_at(h).is_some_and(|r| holds(&r)))
                    .take(1),
            );
        }
        (heads.into_iter())
            .filter_map(|h| self.region_at(h))
            .filter(holds)
            .max_by_key(|r| r.start)
    }

    /// Every region nested `depth` deep (0: outermost), from one pass over the document, as
    /// `region_at` gives them.
    pub fn level(&self, depth: usize) -> Vec<Region> {
        let n = self.lines();
        let fast = line_heads(self.rope, self.tab, self.max);
        let is_fast = fast.is_some();
        let heads =
            fast.unwrap_or_else(|| (0..n).map(|l| (self.indent(l), self.closer(l))).collect());
        let mut found: Vec<(Region, u8)> = (indent_regions(n, |l| heads[l].0, |l| heads[l].1)
            .into_iter())
        .map(|(r, _)| (r, INDENT))
        .collect();
        self.syntax_regions(is_fast, &heads, &mut found);
        found.sort_by_key(|&(r, rank)| (r.start, rank));
        found.dedup_by_key(|(r, _)| r.start);
        // Ends of the regions holding the current one.
        let mut open: Vec<usize> = vec![];
        let mut out = vec![];
        for (r, _) in found {
            while open.last().is_some_and(|&e| e < r.start) {
                open.pop();
            }
            if open.len() == depth {
                out.push(r);
            }
            open.push(r.end);
        }
        out
    }

    /// Push every bracket, comment and section region onto `found`, in one pass.
    fn syntax_regions(
        &self,
        fast: bool,
        heads: &[(Option<usize>, bool)],
        found: &mut Vec<(Region, u8)>,
    ) {
        let syn = &self.syn;
        let mut st = St::Code;
        // Open brackets, with their header line if they head one.
        let mut stack: Vec<Option<usize>> = vec![];
        let mut closed = vec![];
        let mut block: Option<usize> = None;
        // A run of comment lines: first, last, whether the first may head a region.
        let mut run: Option<(usize, usize, bool)> = None;
        // Markdown: in a fence, open sections (level, header), the last non-blank line.
        let (mut in_f, mut secs, mut last) = (false, Vec::<(usize, usize)>::new(), 0);
        let mut line = |k: usize, s: &[u8]| {
            let code = st == St::Code;
            let fits = s.len() <= LINE_CAP;
            let open = lex(syn, s, &mut st, |o, first| {
                if o {
                    stack.push(None);
                } else if let Some(Some(h)) = stack.pop() {
                    closed.push((h, first));
                }
            });
            for (h, first) in closed.drain(..) {
                found.extend(bracket_region(h, k, first, heads[k].1).map(|r| (r, BRACKET)));
            }
            if open && code && fits {
                *stack.last_mut().expect("an opener") = Some(k);
            }
            let in_block = matches!(st, St::Block(_));
            if let Some(h) = block
                && !in_block
            {
                found.extend(block_region(syn, h, k, s).map(|r| (r, BLOCK)));
                block = None;
            }
            if in_block && code && fits {
                block = Some(k);
            }
            if self.is_comment(s) {
                match &mut run {
                    Some((_, end, _)) => *end = k,
                    None => run = Some((k, k, fits)),
                }
            } else if let Some((start, end, true)) = run.take()
                && end > start
            {
                found.push((
                    Region {
                        start,
                        end,
                        closer: false,
                    },
                    RUN,
                ));
            }
            if syn.markdown {
                if fence(s) {
                    in_f = !in_f;
                } else if !in_f && let Some(h) = heading(s) {
                    close_sections(&mut secs, h, last, found);
                    secs.push((h, k));
                }
                if !blank(s) {
                    last = k;
                }
            }
        };
        if fast {
            let mut buf = vec![];
            let mut k = 0;
            for chunk in self.rope.chunks() {
                let mut c = chunk;
                while let Some(p) = c.find('\n') {
                    let s = c.as_bytes();
                    if buf.is_empty() {
                        line(k, &s[..=p]);
                    } else {
                        buf.extend_from_slice(&s[..=p]);
                        line(k, &buf);
                        buf.clear();
                    }
                    k += 1;
                    c = &c[p + 1..];
                }
                buf.extend_from_slice(c.as_bytes());
            }
            line(k, &buf);
        } else {
            for k in 0..self.lines() {
                line(k, self.text(k).as_bytes());
            }
        }
        if let Some((start, end, true)) = run
            && end > start
        {
            found.push((
                Region {
                    start,
                    end,
                    closer: false,
                },
                RUN,
            ));
        }
        close_sections(&mut secs, 0, last, found);
    }
}

/// Close the open sections at level `h` or deeper; their last non-blank line is `last`.
fn close_sections(
    secs: &mut Vec<(usize, usize)>,
    h: usize,
    last: usize,
    found: &mut Vec<(Region, u8)>,
) {
    while let Some(&(lv, start)) = secs.last()
        && lv >= h
    {
        secs.pop();
        if last > start {
            found.push((
                Region {
                    start,
                    end: last,
                    closer: false,
                },
                SECTION,
            ));
        }
    }
}

/// A bracket region from `start` to the close on line `close`; `first` if nothing comes before
/// the close on its line, `pure` if that line only closes brackets. A line closing and opening
/// again (`} else {`) stays out; a close after code (`x }`) is hidden with it.
fn bracket_region(start: usize, close: usize, first: bool, pure: bool) -> Option<Region> {
    let (end, closer) = match (first, pure) {
        (true, true) => (close, true),
        (true, false) => (close - 1, false),
        (false, _) => (close, false),
    };
    (end > start + usize::from(closer)).then_some(Region { start, end, closer })
}

/// A block comment region from `start` to line `end` holding `text`, closing it.
fn block_region(syn: &Syntax, start: usize, end: usize, text: &[u8]) -> Option<Region> {
    let close = syn.block.map_or("", |b| b.1);
    let closer = text.trim_ascii() == close.as_bytes();
    (end > start + usize::from(closer)).then_some(Region { start, end, closer })
}

/// The folded regions of a document; folds may nest.
#[derive(Debug, Default)]
pub struct FoldSet {
    /// Sorted by start; at most one per start.
    folds: Vec<Region>,
    /// Hidden lines: the folds' hidden ranges merged, sorted and disjoint.
    hidden: Vec<Range<usize>>,
    /// Hidden lines before each range of `hidden`, then in all of them.
    skipped: Vec<usize>,
    /// Lines in the document the folds are for.
    lines: usize,
}

impl FoldSet {
    pub fn is_empty(&self) -> bool {
        self.folds.is_empty()
    }

    pub fn folds(&self) -> &[Region] {
        &self.folds
    }

    /// Set the document length the folds refer to (before the first fold, or after a reload).
    pub fn set_lines(&mut self, lines: usize) {
        self.lines = lines;
    }

    /// Fold `r`, replacing a fold with the same header.
    pub fn add(&mut self, r: Region) {
        match self.folds.binary_search_by_key(&r.start, |f| f.start) {
            Ok(i) => self.folds[i] = r,
            Err(i) => self.folds.insert(i, r),
        }
        self.rebuild();
    }

    /// Fold every region in `rs` (one sort, for folding a whole level).
    pub fn add_all(&mut self, rs: impl IntoIterator<Item = Region>) {
        // New regions first, so the stable sort and dedup keep them over old folds.
        self.folds.splice(0..0, rs);
        self.folds.sort_by_key(|f| f.start);
        self.folds.dedup_by_key(|f| f.start);
        self.rebuild();
    }

    /// Unfold the fold headed by `start`; false if there was none.
    pub fn remove(&mut self, start: usize) -> bool {
        let Ok(i) = self.folds.binary_search_by_key(&start, |f| f.start) else {
            return false;
        };
        self.folds.remove(i);
        self.rebuild();
        true
    }

    pub fn clear(&mut self) {
        self.folds.clear();
        self.rebuild();
    }

    /// The outermost fold hiding `line`, by its header.
    pub fn header_of(&self, line: usize) -> Option<usize> {
        self.folds
            .iter()
            .take_while(|f| f.start < line)
            .find(|f| line <= f.end)
            .map(|f| f.start)
    }

    fn rebuild(&mut self) {
        self.hidden.clear();
        for f in &self.folds {
            let r = f.start + 1..f.end + 1;
            match self.hidden.last_mut() {
                Some(h) if r.start <= h.end => h.end = h.end.max(r.end),
                _ => self.hidden.push(r),
            }
        }
        self.skipped.clear();
        let mut n = 0;
        for h in &self.hidden {
            self.skipped.push(n);
            n += h.len();
        }
        self.skipped.push(n);
    }

    /// The fold headed by `line`.
    pub fn at(&self, line: usize) -> Option<Region> {
        self.folds
            .binary_search_by_key(&line, |f| f.start)
            .ok()
            .map(|i| self.folds[i])
    }

    pub fn is_hidden(&self, line: usize) -> bool {
        self.next_visible(line) != line
    }

    /// Unfold every fold hiding `line`; the lowest header unfolded, if any.
    pub fn reveal(&mut self, line: usize) -> Option<usize> {
        if !self.is_hidden(line) {
            return None;
        }
        let low = self.header_of(line)?;
        self.folds.retain(|f| !(f.start < line && line <= f.end));
        self.rebuild();
        Some(low)
    }

    /// `!is_hidden(l)` for each line `l` of `lines`, in order: one search, then a walk.
    pub fn shown_in(&self, lines: Range<usize>) -> impl Iterator<Item = bool> + '_ {
        let mut i = self.hidden.partition_point(|h| h.end <= lines.start);
        lines.map(move |l| {
            while self.hidden.get(i).is_some_and(|h| h.end <= l) {
                i += 1;
            }
            !self.hidden.get(i).is_some_and(|h| h.start <= l)
        })
    }

    /// `line`, or the first line after the hidden stretch holding it.
    pub fn next_visible(&self, line: usize) -> usize {
        let i = self.hidden.partition_point(|h| h.end <= line);
        match self.hidden.get(i) {
            Some(h) if h.start <= line => h.end,
            _ => line,
        }
    }

    /// Lines not hidden before `line`: its row with every line one row.
    pub fn visible_index(&self, line: usize) -> usize {
        let i = self.hidden.partition_point(|h| h.end <= line);
        let inside = self
            .hidden
            .get(i)
            .map_or(0, |h| line.saturating_sub(h.start));
        line - self.skipped.get(i).copied().unwrap_or(0) - inside
    }

    /// The line `visible_index` gives `k` for.
    pub fn nth_visible(&self, k: usize) -> usize {
        // The ranges starting at or before visible line k, by binary search.
        let (mut lo, mut hi) = (0, self.hidden.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.hidden[mid].start - self.skipped[mid] <= k {
                true => lo = mid + 1,
                false => hi = mid,
            }
        }
        k + self.skipped.get(lo).copied().unwrap_or(0)
    }

    /// Hidden lines within `lines`.
    pub fn hidden_in(&self, lines: Range<usize>) -> usize {
        let i = self.hidden.partition_point(|h| h.end <= lines.start);
        self.hidden[i..]
            .iter()
            .take_while(|h| h.start < lines.end)
            .map(|h| h.end.min(lines.end) - h.start.max(lines.start))
            .sum()
    }

    /// Follow an edit known only as a span: lines from `first` on changed, the last `tail` lines
    /// did not, and the document is now `lines` long. See `map_edits`.
    pub fn map_edit(
        &mut self,
        first: usize,
        tail: usize,
        lines: usize,
        region_at: impl Fn(usize, usize) -> Option<Region>,
    ) -> Option<usize> {
        let last = |n: usize| n.saturating_sub(tail + 1).max(first);
        let part = (first, last(self.lines), last(lines));
        self.map_edits(&[vec![part]], lines, region_at)
    }

    /// Follow edits, oldest first, leaving a document `lines` long. Each edit is its parts
    /// `(first, last, new_last)`: lines `first..=last` became `first..=new_last`, ascending,
    /// numbered as before that edit. Untouched folds shift; a fold a part touches is kept only
    /// if `region_at` its moved header gives a region ending where its end line went; it is
    /// also given the last such line, past which it need not look (see `region_within`).
    /// Returns the lowest header of a touched fold (hidden lines may change from there).
    pub fn map_edits(
        &mut self,
        edits: &[Vec<(usize, usize, usize)>],
        lines: usize,
        region_at: impl Fn(usize, usize) -> Option<Region>,
    ) -> Option<usize> {
        // Per fold: header, the lines its end may now be on, touched, closer.
        let mut v: Vec<(usize, usize, usize, bool, bool)> = (self.folds.iter())
            .map(|f| (f.start, f.end, f.end, false, f.closer))
            .collect();
        for parts in edits {
            // Line count change from the parts above each part, then from all of them.
            let mut before = Vec::with_capacity(parts.len() + 1);
            let mut d = 0isize;
            for p in parts {
                before.push(d);
                d += p.2 as isize - p.1 as isize;
            }
            before.push(d);
            // The part holding `line` (Ok) or the index of the first part below it (Err).
            let find = |line: usize| {
                let i = parts.partition_point(|p| p.1 < line);
                match parts.get(i) {
                    Some(p) if p.0 <= line => Ok(i),
                    _ => Err(i),
                }
            };
            let at = |i: usize, line: usize| line.saturating_add_signed(before[i]);
            for f in &mut v {
                let (Ok(i) | Err(i)) = find(f.0);
                f.3 |= parts.get(i).is_some_and(|p| p.0 <= f.2);
                f.0 = match find(f.0) {
                    // An edit starting on the header line keeps it there; one ending on it
                    // carries it with the lines below.
                    Ok(i) if parts[i].0 == f.0 => at(i, f.0),
                    Ok(i) => at(i, f.0 + parts[i].2)
                        .saturating_sub(parts[i].1)
                        .max(at(i, parts[i].0)),
                    Err(i) => at(i, f.0),
                };
                f.1 = match find(f.1) {
                    Ok(i) => at(i, parts[i].0),
                    Err(i) => at(i, f.1),
                };
                f.2 = match find(f.2) {
                    Ok(i) => at(i, parts[i].2),
                    Err(i) => at(i, f.2),
                };
            }
        }
        let mut low: Option<usize> = None;
        self.folds = (v.into_iter())
            .filter_map(|(start, lo, hi, touched, closer)| {
                if !touched {
                    return Some(Region {
                        start,
                        end: lo,
                        closer,
                    });
                }
                low = Some(low.map_or(start, |l| l.min(start)));
                region_at(start, hi).filter(|r| (lo..=hi).contains(&r.end))
            })
            .collect();
        self.lines = lines;
        self.folds.sort_by_key(|f| f.start);
        self.folds.dedup_by_key(|f| f.start);
        self.rebuild();
        low
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::leading_cols;

    #[test]
    fn line_heads_match_reading_each_line() {
        let long = " ".repeat(398);
        for text in [
            String::new(),
            "a\n".into(),
            "  x\n\t y\n   \n\n\t\n z".into(),
            "\u{a0}\u{a0}a\n \u{3000}}\n é\n\r\n  \r\nq\n".into(),
            "}\n  });\n\t) {\n]é(\n})]\r\n} // (\n  }é\n)".into(),
            // Runs and closers reaching the limit, with and without the line break counted.
            format!("{long}\n{long} \n{long}  \n{long}x\n{long}\t\n{long}}}\n{long}}}{{\n"),
            format!(
                "}}{}(\n}}{}(\n}}{}(\n",
                "x".repeat(397),
                "x".repeat(398),
                "x".repeat(399)
            ),
            "x\n".repeat(5000) + "    deep\n" + &"\t".repeat(700),
        ] {
            let b = crate::buffer::Buffer::from_str(&text);
            let rope = b.rope();
            for (tab, max) in [(4, 400), (3, 2), (1, 400)] {
                let want: Vec<_> = (rope.lines().enumerate())
                    .map(|(i, l)| {
                        let first = b.line_prefix(i, max);
                        (leading_cols(l.chars(), tab, max), is_closer(first.trim()))
                    })
                    .collect();
                assert_eq!(line_heads(rope, tab, max), Some(want), "{text:?} {max}");
            }
        }
        // Other line breaks: left to the caller.
        assert_eq!(line_heads(&ropey::Rope::from_str("a\rb\n"), 4, 400), None);
        assert_eq!(
            line_heads(&ropey::Rope::from_str("a\u{2028}b"), 4, 400),
            None
        );
    }

    /// (lines, indent, closer) accessors over `text`.
    fn doc(
        text: &str,
    ) -> (
        usize,
        impl Fn(usize) -> Option<usize>,
        impl Fn(usize) -> bool,
    ) {
        let v: Vec<String> = text.split('\n').map(String::from).collect();
        let w = v.clone();
        (
            v.len(),
            move |l: usize| leading_cols(v[l].chars(), 4, 400),
            move |l: usize| is_closer(w[l].trim()),
        )
    }

    const RUST: &str =
        "fn a() {\n    let x = 1;\n\n    if x {\n        y();\n    }\n}\nfn b() {}\n";

    fn reg(start: usize, end: usize, closer: bool) -> Region {
        Region { start, end, closer }
    }

    #[test]
    fn indent_region_takes_blank_lines_and_the_closing_brace() {
        let (n, ind, cl) = doc(RUST);
        assert_eq!(region_at(0, n, &ind, &cl), Some(reg(0, 6, true)));
        assert_eq!(region_at(3, n, &ind, &cl), Some(reg(3, 5, true)));
        assert_eq!(region_at(1, n, &ind, &cl), None);
        assert_eq!(region_at(2, n, &ind, &cl), None); // blank
        assert_eq!(region_at(7, n, &ind, &cl), None);
        assert!(foldable(0, n, &ind) && foldable(3, n, &ind) && !foldable(1, n, &ind));
    }

    #[test]
    fn indent_region_without_brace_drops_trailing_blanks() {
        let (n, ind, cl) = doc("def f():\n    a\n\n    b\n\n\ndef g():\n    pass");
        assert_eq!(region_at(0, n, &ind, &cl), Some(reg(0, 3, false)));
        assert_eq!(region_at(6, n, &ind, &cl), Some(reg(6, 7, false)));
    }

    #[test]
    fn brace_line_that_opens_again_stays_out() {
        let (n, ind, cl) = doc("if a {\n    x\n} else {\n    y\n}");
        assert_eq!(region_at(0, n, &ind, &cl), Some(reg(0, 1, false)));
        assert_eq!(region_at(2, n, &ind, &cl), Some(reg(2, 4, true)));
        assert!(is_closer("});") && is_closer("]") && !is_closer("} else {") && !is_closer("x"));
    }

    #[test]
    fn enclosing_finds_the_innermost_region() {
        let (n, ind, cl) = doc(RUST);
        assert_eq!(enclosing(4, n, &ind, &cl), Some(reg(3, 5, true)));
        assert_eq!(enclosing(5, n, &ind, &cl), Some(reg(3, 5, true))); // its closing brace
        assert_eq!(enclosing(3, n, &ind, &cl), Some(reg(3, 5, true))); // a header
        assert_eq!(enclosing(1, n, &ind, &cl), Some(reg(0, 6, true)));
        assert_eq!(enclosing(2, n, &ind, &cl), Some(reg(0, 6, true))); // blank inside
        assert_eq!(enclosing(7, n, &ind, &cl), None);
    }

    #[test]
    fn regions_by_depth_match_region_at() {
        let (n, ind, cl) = doc(RUST);
        assert_eq!(regions_at_depth(0, n, &ind, &cl), vec![reg(0, 6, true)]);
        assert_eq!(regions_at_depth(1, n, &ind, &cl), vec![reg(3, 5, true)]);
        assert_eq!(regions_at_depth(2, n, &ind, &cl), vec![]);
        let (n, ind, cl) = doc("def f():\n    a\n\n    b\n\n\ndef g():\n    pass");
        assert_eq!(
            regions_at_depth(0, n, &ind, &cl),
            vec![reg(0, 3, false), reg(6, 7, false)]
        );
    }

    fn set(folds: &[Region], lines: usize) -> FoldSet {
        let mut s = FoldSet::default();
        s.set_lines(lines);
        for &f in folds {
            s.add(f);
        }
        s
    }

    #[test]
    fn fold_set_hides_nested_folds_and_unfolds() {
        let mut s = set(&[reg(3, 5, true), reg(0, 6, true)], 9);
        assert_eq!(s.folds(), &[reg(0, 6, true), reg(3, 5, true)]);
        assert!(!s.is_hidden(0) && (1..=6).all(|l| s.is_hidden(l)) && !s.is_hidden(7));
        assert_eq!(s.next_visible(2), 7);
        assert_eq!(s.next_visible(7), 7);
        assert_eq!(s.hidden_in(0..4), 3);
        assert!(s.remove(0));
        assert!(!s.remove(0));
        // The inner fold is still folded.
        assert!(!s.is_hidden(1) && s.is_hidden(4) && !s.is_hidden(6));
        assert_eq!(s.hidden_in(0..9), 2);
        s.add(reg(0, 6, true));
        assert_eq!(s.reveal(4), Some(0));
        assert!(s.is_empty());
        assert_eq!(s.reveal(4), None);
        s.add_all([reg(3, 5, false), reg(0, 6, true)]);
        s.add_all([reg(3, 4, true)]);
        assert_eq!(s.folds(), &[reg(0, 6, true), reg(3, 4, true)]);
    }

    #[test]
    fn visible_lines_count_past_folds() {
        // Lines 2-4 and 7-8 hidden.
        let s = set(&[reg(1, 4, true), reg(6, 8, true)], 12);
        let shown = [0, 1, 5, 6, 9, 10, 11];
        for (k, &l) in shown.iter().enumerate() {
            assert_eq!(s.visible_index(l), k);
            assert_eq!(s.nth_visible(k), l);
        }
        let none = set(&[], 3);
        assert_eq!((none.visible_index(2), none.nth_visible(2)), (2, 2));
    }

    #[test]
    fn visible_lines_are_cheap_on_110k_lines() {
        let folds: Vec<Region> = (0..27_500).map(|i| reg(i * 4, i * 4 + 3, true)).collect();
        let mut s = set(&[], 110_000);
        s.add_all(folds);
        let t = std::time::Instant::now();
        let mut sum = 0;
        for k in 0..10_000 {
            sum += s.visible_index(s.nth_visible(k * 2));
        }
        assert!(sum > 0);
        assert!(t.elapsed().as_millis() < 50, "{:?}", t.elapsed());
    }

    #[test]
    fn fold_set_follows_edits() {
        let folds = [reg(2, 4, false), reg(10, 12, false), reg(20, 25, true)];
        // Two lines inserted inside line 15: folds above stay, below shift.
        let mut s = set(&folds, 30);
        assert_eq!(s.map_edit(15, 14, 32, |_, _| None), None);
        assert_eq!(s.folds(), &[folds[0], folds[1], reg(22, 27, true)]);
        assert!(s.is_hidden(23) && !s.is_hidden(22));
        // Typing on header line 10 that keeps its region keeps the fold.
        let mut s = set(&folds, 30);
        let low = s.map_edit(10, 19, 30, |l, _| (l == 10).then_some(reg(10, 12, false)));
        assert_eq!(low, Some(10));
        assert_eq!(s.folds(), &folds);
        // A header edit that breaks the region drops the fold.
        let mut s = set(&folds, 30);
        s.map_edit(10, 19, 30, |_, _| None);
        assert_eq!(s.folds(), &[folds[0], folds[2]]);
        // A line added inside fold 20..25 (say by replace-all): the region grows by one.
        let mut s = set(&folds, 30);
        let low = s.map_edit(22, 7, 31, |l, _| (l == 20).then_some(reg(20, 26, true)));
        assert_eq!(low, Some(20));
        assert_eq!(s.folds(), &[folds[0], folds[1], reg(20, 26, true)]);
        // Deleting line 9 with its newline reaches the start of header line 10, which moves up.
        let mut s = set(&folds, 30);
        s.map_edit(9, 19, 29, |l, _| (l == 9).then_some(reg(9, 11, false)));
        assert_eq!(s.folds(), &[folds[0], reg(9, 11, false), reg(19, 24, true)]);
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;
    use crate::buffer::{Buffer, Selection};
    use crate::display::leading_cols;

    fn text_of(b: &Buffer, l: usize) -> String {
        b.line_text(l).trim_end_matches('\n').to_string()
    }

    fn region_of(b: &Buffer, line: usize) -> Option<Region> {
        region_at(
            line,
            b.len_lines(),
            |l| leading_cols(text_of(b, l).chars(), 4, 400),
            |l| is_closer(text_of(b, l).trim()),
        )
    }

    /// What `Editor::sync_edits` does with the buffer's edit tracking.
    fn sync(b: &mut Buffer, s: &mut FoldSet) {
        let edits = b.take_line_edits().unwrap();
        s.map_edits(&edits, b.len_lines(), |l, _| region_of(b, l));
    }

    fn folded(b: &Buffer, header: usize) -> FoldSet {
        let mut s = FoldSet::default();
        s.set_lines(b.len_lines());
        s.add(region_of(b, header).unwrap());
        s
    }

    const DOC: &str = "a\nfn f() {\n    x\n}\nb";

    fn fold_1_3() -> [Region; 1] {
        [Region {
            start: 1,
            end: 3,
            closer: true,
        }]
    }

    #[test]
    fn review_multi_cursor_typing_around_a_fold_keeps_it() {
        let mut b = Buffer::from_str(DOC);
        let mut s = folded(&b, 1);
        // Carets at the end of line 0 and of line 4, both visible.
        let (e0, e4) = (b.line_end(0), b.line_end(4));
        b.select_ranges(&[e0..e0, e4..e4]);
        b.insert("z");
        sync(&mut b, &mut s);
        assert_eq!(s.folds(), &fold_1_3());
        // Undo, then a newline typed on both lines in one go (two edits in one sync).
        b.undo();
        sync(&mut b, &mut s);
        assert_eq!(s.folds(), &fold_1_3());
        b.insert("\n");
        b.insert("q");
        sync(&mut b, &mut s);
        let moved = Region {
            start: 2,
            end: 4,
            closer: true,
        };
        assert_eq!(s.folds(), &[moved]);
    }

    #[test]
    fn two_breaks_added_on_a_fold_end_line_keep_the_fold() {
        let mut b = Buffer::from_str("def f():\n    g(x, y, z)\nb");
        let mut s = folded(&b, 0);
        b.set_selection(Selection::caret(0));
        let t = b.text();
        let hits: Vec<usize> = t.match_indices(", ").map(|(i, _)| i).collect();
        let edits = hits
            .iter()
            .map(|&i| (i..i + 2, ",\n      ".to_string()))
            .collect();
        b.replace_keeping_selections(edits);
        sync(&mut b, &mut s);
        assert_eq!(
            s.folds(),
            &[Region {
                start: 0,
                end: 3,
                closer: false
            }]
        );
    }

    #[test]
    fn review_save_tidy_around_a_fold_keeps_it() {
        let mut b = Buffer::from_str("a \nfn f() {\n    x\n}\nb ");
        let mut s = folded(&b, 1);
        b.set_selection(Selection::caret(0));
        let (e0, e4) = (b.line_end(0), b.line_end(4));
        // trim_trailing_white_space_on_save on lines 0 and 4
        b.replace_keeping_selections(vec![
            (e0 - 1..e0, String::new()),
            (e4 - 1..e4, String::new()),
        ]);
        sync(&mut b, &mut s);
        assert_eq!(s.folds(), &fold_1_3());
    }

    #[test]
    fn review_newline_at_eof_keeps_a_fold_reaching_the_end() {
        let mut b = Buffer::from_str("def f():\n    a\n    b");
        let mut s = folded(&b, 0);
        b.set_selection(Selection::caret(0));
        let n = b.len_chars();
        // ensure_newline_at_eof_on_save
        b.replace_keeping_selections(vec![(n..n, "\n".into())]);
        sync(&mut b, &mut s);
        let want = Region {
            start: 0,
            end: 2,
            closer: false,
        };
        assert_eq!(s.folds(), &[want]);
    }
}

#[cfg(test)]
mod syntax_tests {
    use super::*;

    fn fdr<'a>(ext: &str, rope: &'a ropey::Rope) -> Folder<'a> {
        Folder {
            syn: syntax_for(Some(ext)),
            rope,
            tab: 4,
            max: 400,
        }
    }

    fn at(ext: &str, text: &str, line: usize) -> Option<(usize, usize, bool)> {
        let rope = ropey::Rope::from_str(text);
        fdr(ext, &rope)
            .region_at(line)
            .map(|r| (r.start, r.end, r.closer))
    }

    fn level(ext: &str, text: &str, depth: usize) -> Vec<(usize, usize, bool)> {
        let rope = ropey::Rope::from_str(text);
        let v = fdr(ext, &rope).level(depth);
        v.iter().map(|r| (r.start, r.end, r.closer)).collect()
    }

    #[test]
    fn bracket_region_needs_no_indent() {
        // K&R brace, body not indented.
        assert_eq!(
            at("rs", "fn a() {\nx();\ny();\n}\nz", 0),
            Some((0, 3, true))
        );
        // JSON on one indent level.
        let json = "{\n\"a\": [\n1,\n2\n],\n\"b\": 1\n}";
        assert_eq!(at("json", json, 0), Some((0, 6, true)));
        assert_eq!(at("json", json, 1), Some((1, 4, true)));
        assert_eq!(at("json", json, 2), None);
        // Trailing comment after the opener.
        assert_eq!(at("rs", "if x { // go\ny\n}", 0), Some((0, 2, true)));
        // The close shares its line with more code: `} else {` stays out, `x }` stays in.
        assert_eq!(
            at("rs", "if a {\nx\n} else {\ny\n}", 0),
            Some((0, 1, false))
        );
        assert_eq!(at("rs", "if a {\nx\ny }\nz", 0), Some((0, 2, false)));
        // Nothing between the brackets: no region.
        assert_eq!(at("rs", "fn a() {\n}", 0), None);
        // Unbalanced: falls back to indentation.
        assert_eq!(at("rs", "fn a() {\n    x", 0), Some((0, 1, false)));
    }

    #[test]
    fn brackets_in_strings_and_comments_do_not_count() {
        for text in [
            "let s = \"{\";\ny\n}",
            "f(\"\\\"{\");\ny\n}",
            "x // {\ny\n}",
            "/* { */\ny\n}",
            "let r = r#\"{\"#;\ny\n}",
            "let c = '{';\ny\n}",
        ] {
            assert_eq!(at("rs", text, 0), None, "{text:?}");
        }
        // A raw string ends at its first quote, backslash or not.
        assert_eq!(
            at("rs", "let r = r\"\\\"; x {\ny\n}", 0),
            Some((0, 2, true))
        );
        // A lifetime is no char literal.
        assert_eq!(
            at("rs", "fn f<'a>(x: &'a str) {\nx\n}", 0),
            Some((0, 2, true))
        );
        // A brace inside a string spanning lines is not a header at Fold All.
        let s = "let s = \"a\n{\nc\n}\";\nfn x() {\ny\n}\n";
        assert_eq!(level("rs", s, 0), vec![(4, 6, true)]);
        // An apostrophe in prose is not a quote.
        assert_eq!(at("txt", "don't (\nx\n)", 0), Some((0, 2, true)));
        assert_eq!(at("py", "x = \"don't\" + f(\nx\n)", 0), Some((0, 2, true)));
        assert_eq!(at("py", "# don't (\nx\n)", 0), None);
        // Python triple quotes span lines.
        let py = "s = \"\"\"\n{\n\"\"\"\nd = {\n1\n}";
        assert_eq!(level("py", py, 0), vec![(3, 5, true)]);
        // Markdown has no bracket regions.
        assert_eq!(at("md", "don't (\nx\n)", 0), None);
    }

    #[test]
    fn comment_runs_and_block_comments_fold() {
        assert_eq!(at("rs", "// a\n// b\nfn x() {}", 0), Some((0, 1, false)));
        assert_eq!(at("rs", "// a\n// b\nfn x() {}", 1), None);
        assert_eq!(at("rs", "// a\nfn x() {}", 0), None);
        assert_eq!(
            at("rs", "    // a\n    // b\n    x", 0),
            Some((0, 1, false))
        );
        assert_eq!(at("py", "# a\n# b\nx", 0), Some((0, 1, false)));
        assert_eq!(at("rs", "/*\n * a\n */\nx", 0), Some((0, 2, true)));
        assert_eq!(at("rs", "/* a\n b */\nx", 0), Some((0, 1, false)));
        assert_eq!(at("rs", "x(); /* a\nb\n*/", 0), Some((0, 2, true)));
        assert_eq!(at("rs", "/* a */\nx", 0), None);
        assert_eq!(at("html", "<!--\na\n-->", 0), Some((0, 2, true)));
    }

    #[test]
    fn markdown_folds_sections_by_heading() {
        let md = "# A\ntext\n## B\nmore\n\n# C\nend";
        assert_eq!(at("md", md, 0), Some((0, 3, false)));
        assert_eq!(at("md", md, 2), Some((2, 3, false)));
        assert_eq!(at("md", md, 5), Some((5, 6, false)));
        assert_eq!(at("md", md, 1), None);
        assert_eq!(at("md", "#tag\nx", 0), None);
        // `#` lines in a fenced block are no headings.
        let fenced = "# A\n```sh\n# not\nx\n```\ny";
        assert_eq!(at("md", fenced, 0), Some((0, 5, false)));
        assert_eq!(at("md", fenced, 2), None);
        let rope = ropey::Rope::from_str(fenced);
        assert!(!fdr("md", &rope).foldable(2));
        assert_eq!(level("md", md, 0), vec![(0, 3, false), (5, 6, false)]);
        assert_eq!(level("md", md, 1), vec![(2, 3, false)]);
        assert_eq!(level("md", fenced, 0), vec![(0, 5, false)]);
    }

    #[test]
    fn enclosing_finds_bracket_comment_and_section_regions() {
        let enc = |ext: &str, text: &str, line: usize| {
            let rope = ropey::Rope::from_str(text);
            (fdr(ext, &rope).enclosing(line)).map(|r| (r.start, r.end, r.closer))
        };
        let json = "{\n\"a\": [\n1,\n2\n],\n\"b\": 1\n}";
        assert_eq!(enc("json", json, 2), Some((1, 4, true)));
        assert_eq!(enc("json", json, 5), Some((0, 6, true)));
        assert_eq!(enc("rs", "fn a() {\nx();\n}", 1), Some((0, 2, true)));
        assert_eq!(enc("rs", "// a\n// b\nx", 1), Some((0, 1, false)));
        assert_eq!(enc("rs", "/*\na\nb\n*/", 2), Some((0, 3, true)));
        assert_eq!(enc("md", "# A\n## B\nx\ny", 3), Some((1, 3, false)));
        assert_eq!(enc("rs", "a\nb", 1), None);
    }

    #[test]
    fn fold_levels_use_merged_regions() {
        let rs = "// a\n// b\nfn a() {\n    x\n    if y {\n        z\n    }\n}\n";
        assert_eq!(level("rs", rs, 0), vec![(0, 1, false), (2, 7, true)]);
        assert_eq!(level("rs", rs, 1), vec![(4, 6, true)]);
        let json = "{\n\"a\": [\n1,\n2\n],\n\"b\": 1\n}";
        assert_eq!(level("json", json, 1), vec![(1, 4, true)]);
    }

    const FIXTURES: &[(&str, &str)] = &[
        (
            "rs",
            "// a\n// b\nfn a() {\nx\n    if y {\n        z\n    } else {\n  w\n    }\n}\n",
        ),
        (
            "rs",
            "/*\n * doc\n */\nstruct S {\n    a: u8,\n}\nfn f<'a>(x: &'a str) {\nlet c = '{';\n}",
        ),
        ("json", "{\n\"a\": [\n1,\n2\n],\n\"b\": {\n\"c\": 1\n}\n}"),
        ("md", "# A\ntext\n## B\nmore\n\n# C\nend\n- a\n    - b"),
        (
            "py",
            "def f(\n    a,\n):\n    # x\n    # y\n    return [\n1,\n]\nclass C:\n    pass",
        ),
        ("yaml", "a:\n  b: 1\n  c:\n    - d\n# e\n# f\ng: 2"),
        ("txt", "a (\nb\n)\n  c\n d"),
    ];

    /// Fold All and the gutter must agree with the region a click folds, or an edit drops folds.
    #[test]
    fn levels_foldable_and_region_at_agree() {
        for &(ext, text) in FIXTURES {
            let rope = ropey::Rope::from_str(text);
            let f = fdr(ext, &rope);
            let all: Vec<Region> = (0..6).flat_map(|d| f.level(d)).collect();
            for r in &all {
                assert_eq!(f.region_at(r.start), Some(*r), "{ext} {text:?}");
            }
            for l in 0..rope.len_lines() {
                let r = f.region_at(l);
                assert_eq!(f.foldable(l), r.is_some(), "{ext} line {l} {text:?}");
                if let Some(r) = r {
                    assert!(all.contains(&r), "{ext} {r:?} not in levels");
                }
            }
        }
    }

    /// `region_within` finds every region ending before its limit as `region_at` does: what
    /// `map_edits` relies on to keep a touched fold.
    #[test]
    fn region_within_agrees_with_region_at_below_the_limit() {
        for &(ext, text) in FIXTURES {
            let rope = ropey::Rope::from_str(text);
            let f = fdr(ext, &rope);
            let n = rope.len_lines();
            for l in 0..n {
                let Some(r) = f.region_at(l) else { continue };
                for limit in r.end + 1..=n + 1 {
                    assert_eq!(f.region_within(l, limit), Some(r), "{ext} {l} {limit}");
                }
            }
        }
    }

    #[test]
    fn python_and_yaml_keep_indent_regions() {
        for &(ext, text) in &FIXTURES[4..6] {
            let rope = ropey::Rope::from_str(text);
            let f = fdr(ext, &rope);
            let n = rope.len_lines();
            let ind = |l: usize| f.indent(l);
            let cl = |l: usize| f.closer(l);
            for l in 0..n {
                if let Some(r) = region_at(l, n, ind, cl) {
                    assert_eq!(f.region_at(l), Some(r), "{ext} {l}");
                }
            }
        }
    }
}

#[cfg(test)]
mod review10 {
    use super::*;

    /// Fold (Ctrl+Shift+[) below many unclosed openers: `enclosing` tries `region_at` on each
    /// open bracket head in its 2,000-line look-back, and each lexes to the end of the file.
    /// 300 unclosed openers should cost about what one does, not ~300x.
    #[test]
    fn enclosing_below_unclosed_openers_is_not_quadratic() {
        let time = |openers: usize| {
            let text = "f(\n".repeat(openers) + &"x\n".repeat(5_000);
            let rope = ropey::Rope::from_str(&text);
            let f = Folder {
                syn: syntax_for(Some("js")),
                rope: &rope,
                tab: 4,
                max: 400,
            };
            let t = std::time::Instant::now();
            std::hint::black_box(f.enclosing(openers + 5));
            t.elapsed()
        };
        let (one, many) = (time(1), time(300));
        assert!(many < one * 20, "1 opener {one:?}, 300 openers {many:?}");
    }

    /// Word moves and Ctrl+D with odd separator sets: none of them may panic or hang.
    #[test]
    fn odd_word_separators_do_not_panic() {
        use crate::buffer::{Buffer, Selection, WordSeps};
        let all: String = (0u8..128).map(char::from).collect();
        for seps in ["", "é→日\u{1F600}", all.as_str(), "  \t\n"] {
            for text in ["", "a", "é日 x\u{1F600}y\n\tfoo(bar)é", "((((", "\n\n"] {
                let w = WordSeps::new(seps);
                let _ = crate::buffer::word_hits(text, "foo", &w);
                let _ = crate::completion::prefix_at(text, 3, &w);
                let mut b = Buffer::from_str(text);
                b.prefs.words = w;
                for at in 0..=b.len_chars() {
                    b.set_selection(Selection::caret(at));
                    b.word_right(false);
                    b.word_left(true);
                    b.select_word_at(at);
                    b.set_selection(Selection::caret(at));
                    b.add_next_occurrence();
                    b.add_next_occurrence();
                }
            }
        }
    }
}
