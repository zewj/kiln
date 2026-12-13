//! Sublime snippets: `.sublime-snippet` files and built-ins, Tab-trigger expansion, and the
//! field session (Tab / Shift+Tab between `$1`, `$2`, ... `$0`). No UI code lives here.
//!
//! Regex transforms (`${1/a/b/g}`, `${VAR/a/b/}`) are not supported: they go in as plain text.

use crate::buffer::Buffer;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Snippet {
    pub trigger: String,
    pub description: String,
    pub scope: String,
    pub content: String,
}

/// Palette: insert a snippet body at every selection.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = editor, no_json)]
pub struct InsertSnippet(pub String);

/// What Tools: New Snippet... opens, as in Sublime.
pub const NEW_SNIPPET: &str = "<snippet>
\t<content><![CDATA[
Hello, ${1:this} is a ${2:snippet}.
]]></content>
\t<!-- Optional: set a tabTrigger to define how to trigger the snippet -->
\t<!-- <tabTrigger>hello</tabTrigger> -->
\t<!-- Optional: set a scope to limit where the snippet will trigger -->
\t<!-- <scope>source.python</scope> -->
\t<!-- Optional: the palette's Snippet: name -->
\t<!-- <description>Hello</description> -->
</snippet>
";

/// `xml` without `<!-- -->` comments; CDATA sections are copied untouched.
fn strip_comments(xml: &str) -> String {
    let (mut out, mut rest) = (String::new(), xml);
    loop {
        match (rest.find("<![CDATA["), rest.find("<!--")) {
            (Some(c), m) if m.is_none_or(|m| c < m) => {
                let end = rest[c..].find("]]>").map_or(rest.len(), |e| c + e + 3);
                out.push_str(&rest[..end]);
                rest = &rest[end..];
            }
            (_, Some(m)) => {
                out.push_str(&rest[..m]);
                rest = rest[m..].find("-->").map_or("", |e| &rest[m + e + 3..]);
            }
            _ => return out + rest,
        }
    }
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The text of the first `<name>` element: CDATA as is, the rest unescaped.
fn tag(xml: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let start = xml.find(&open)? + open.len();
    let mut inner = &xml[start..start + xml[start..].find(&format!("</{name}>"))?];
    let mut out = String::new();
    while let Some(c) = inner.find("<![CDATA[") {
        out += &unescape(&inner[..c]);
        let body = &inner[c + 9..];
        let e = body.find("]]>").unwrap_or(body.len());
        out += &body[..e];
        inner = body.get(e + 3..).unwrap_or("");
    }
    Some(out + &unescape(inner))
}

/// The `<content>`, `<tabTrigger>`, `<scope>` and `<description>` of a `.sublime-snippet`.
pub fn parse_xml(xml: &str) -> Option<Snippet> {
    let xml = strip_comments(xml);
    let content = tag(&xml, "content")?.replace("\r\n", "\n");
    let field = |n| {
        tag(&xml, n)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    Some(Snippet {
        content: content.trim_matches('\n').into(),
        trigger: field("tabTrigger"),
        scope: field("scope"),
        description: field("description"),
    })
}

/// The base scope for a syntax name, or the file extension when the syntax is Plain Text.
pub fn scope_for(syntax: &str, ext: Option<&str>) -> String {
    let by_ext = match ext.map(str::to_ascii_lowercase).as_deref() {
        Some("rs") => "source.rust",
        Some("py" | "pyw") => "source.python",
        Some("js" | "mjs" | "cjs" | "jsx") => "source.js",
        Some("ts" | "tsx" | "mts" | "cts") => "source.ts",
        Some("md" | "markdown") => "text.html.markdown",
        _ => "text.plain",
    };
    match syntax {
        "Rust" => "source.rust",
        "Python" => "source.python",
        "JavaScript" | "JavaScript (Babel)" => "source.js",
        "TypeScript" | "TypeScriptReact" => "source.ts",
        "Markdown" | "MultiMarkdown" => "text.html.markdown",
        "Plain Text" => by_ext,
        other => return format!("source.{}", other.to_ascii_lowercase().replace(' ', "")),
    }
    .into()
}

/// Whether a `<scope>` selector applies to `scope`; empty applies everywhere.
/// shortcut: only each alternative's first scope counts (no descendant or `-` parts), as
/// the editor knows just the file's base scope.
pub fn scope_matches(selector: &str, scope: &str) -> bool {
    selector.trim().is_empty()
        || selector.split(',').any(|alt| {
            let base = alt.split_whitespace().next().unwrap_or("");
            !base.is_empty()
                && scope
                    .strip_prefix(base)
                    .is_some_and(|r| r.is_empty() || r.starts_with('.'))
        })
}

fn builtins() -> Vec<Snippet> {
    const R: &str = "source.rust";
    const P: &str = "source.python";
    const J: &str = "source.js, source.ts";
    const M: &str = "text.html.markdown";
    [
        (R, "fn", "fn", "fn ${1:name}($2) {\n\t$0\n}"),
        (R, "if", "if", "if ${1:condition} {\n\t$0\n}"),
        (R, "for", "for in", "for ${1:item} in ${2:iter} {\n\t$0\n}"),
        (R, "match", "match", "match ${1:expr} {\n\t${2:_} => $0,\n}"),
        (R, "impl", "impl", "impl ${1:Type} {\n\t$0\n}"),
        (R, "test", "test fn", "#[test]\nfn ${1:name}() {\n\t$0\n}"),
        (P, "def", "def", "def ${1:name}($2):\n\t${0:pass}"),
        (
            P,
            "class",
            "class",
            "class ${1:Name}:\n\tdef __init__(self$2):\n\t\t${0:pass}",
        ),
        (P, "if", "if", "if ${1:condition}:\n\t${0:pass}"),
        (
            P,
            "for",
            "for in",
            "for ${1:item} in ${2:items}:\n\t${0:pass}",
        ),
        (
            P,
            "main",
            "if __name__ == \"__main__\"",
            "if __name__ == \"__main__\":\n\t${0:main()}",
        ),
        (J, "fn", "function", "function ${1:name}($2) {\n\t$0\n}"),
        (
            J,
            "for",
            "for loop",
            "for (let ${1:i} = 0; $1 < ${2:n}; $1++) {\n\t$0\n}",
        ),
        (J, "if", "if", "if (${1:condition}) {\n\t$0\n}"),
        (J, "log", "console.log", "console.log(${1:$SELECTION});$0"),
        (M, "link", "Link", "[${1:$SELECTION}](${2:url})$0"),
        (M, "img", "Image", "![${1:alt}](${2:url})$0"),
        (
            M,
            "code",
            "Code block",
            "```${1:lang}\n${2:$SELECTION}\n```\n$0",
        ),
    ]
    .into_iter()
    .map(|(scope, trigger, description, content)| Snippet {
        trigger: trigger.into(),
        description: description.into(),
        scope: scope.into(),
        content: content.into(),
    })
    .collect()
}

/// `.sublime-snippet` files under the config dir's `Snippets` folder, then the built-ins.
fn load() -> Vec<Snippet> {
    let dir = crate::settings::config_dir().map(|d| d.join("Snippets"));
    let mut v: Vec<Snippet> = dir
        .into_iter()
        .flat_map(walkdir::WalkDir::new)
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "sublime-snippet"))
        .filter_map(|e| {
            let mut s = parse_xml(&std::fs::read_to_string(e.path()).ok()?)?;
            if s.description.is_empty() {
                s.description = e.path().file_stem()?.to_string_lossy().into();
            }
            Some(s)
        })
        .collect();
    v.extend(builtins());
    v
}

/// The snippets for `scope`, user files first. Files are re-read at most once a second, so a
/// saved snippet works right away.
pub fn for_scope(scope: &str) -> Vec<Snippet> {
    static CACHE: Mutex<Option<(Instant, Arc<Vec<Snippet>>)>> = Mutex::new(None);
    let all = {
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        match &*c {
            Some((t, v)) if t.elapsed() < Duration::from_secs(1) => v.clone(),
            _ => c.insert((Instant::now(), Arc::new(load()))).1.clone(),
        }
    };
    all.iter()
        .filter(|s| scope_matches(&s.scope, scope))
        .cloned()
        .collect()
}

// ---- body ----

enum Node {
    /// Text, and whether it is the body's own (its tabs become the indent unit).
    Text(String, bool),
    Field(u32, Vec<Node>),
}

struct Parser<'a> {
    s: Vec<char>,
    i: usize,
    v: &'a Vars<'a>,
    /// Where `dollar` found a plain `$`. It parses the same from a given position whatever
    /// encloses it, so this stops unclosed `${1:` nests from re-parsing exponentially.
    plain: Vec<bool>,
}

impl Parser<'_> {
    /// Nodes up to the end, or up to an unescaped `}` when `inside` a `${...}`.
    fn seq(&mut self, inside: bool) -> Vec<Node> {
        let (mut out, mut text) = (vec![], String::new());
        while let Some(&c) = self.s.get(self.i) {
            match c {
                '}' if inside => break,
                '\\' if matches!(self.s.get(self.i + 1), Some('$' | '\\' | '}')) => {
                    text.push(self.s[self.i + 1]);
                    self.i += 2;
                }
                '$' => {
                    let at = self.i;
                    match (!self.plain[at]).then(|| self.dollar()).flatten() {
                        Some(nodes) => {
                            out.push(Node::Text(std::mem::take(&mut text), true));
                            out.extend(nodes);
                        }
                        None => {
                            self.plain[at] = true;
                            self.i = at + 1;
                            text.push('$');
                        }
                    }
                }
                _ => {
                    text.push(c);
                    self.i += 1;
                }
            }
        }
        out.push(Node::Text(text, true));
        out
    }

    fn take_while(&mut self, f: impl Fn(char) -> bool) -> String {
        let start = self.i;
        while self.s.get(self.i).is_some_and(|&c| f(c)) {
            self.i += 1;
        }
        self.s[start..self.i].iter().collect()
    }

    fn number(&mut self) -> Option<u32> {
        self.take_while(|c| c.is_ascii_digit()).parse().ok()
    }

    fn var(&mut self) -> String {
        match self
            .take_while(|c| c.is_alphanumeric() || c == '_')
            .as_str()
        {
            "TM_FILENAME" => self.v.file_name.into(),
            "TM_SELECTED_TEXT" | "SELECTION" => self.v.selection.into(),
            _ => String::new(),
        }
    }

    fn close(&mut self) -> Option<()> {
        (self.s.get(self.i) == Some(&'}')).then(|| self.i += 1)
    }

    /// `$1`, `${1}`, `${1:default}`, `$VAR`, `${VAR}`, `${VAR:default}` at the `$`; None
    /// if it is a plain `$`.
    fn dollar(&mut self) -> Option<Vec<Node>> {
        let open = self.i;
        self.i += 1;
        let c = *self.s.get(self.i)?;
        if c.is_ascii_digit() {
            return Some(vec![Node::Field(self.number()?, vec![])]);
        }
        if c.is_alphabetic() || c == '_' {
            return Some(vec![Node::Text(self.var(), false)]);
        }
        if c != '{' {
            return None;
        }
        self.i += 1;
        let c = *self.s.get(self.i)?;
        if c.is_ascii_digit() {
            let n = self.number()?;
            match self.s.get(self.i) {
                Some('}') => {
                    self.i += 1;
                    Some(vec![Node::Field(n, vec![])])
                }
                Some(':') => {
                    self.i += 1;
                    let kids = self.seq(true);
                    self.close()?;
                    Some(vec![Node::Field(n, kids)])
                }
                _ => self.raw(open),
            }
        } else if c.is_alphabetic() || c == '_' {
            let val = self.var();
            match self.s.get(self.i) {
                Some('}') => {
                    self.i += 1;
                    Some(vec![Node::Text(val, false)])
                }
                Some(':') => {
                    self.i += 1;
                    let default = self.seq(true);
                    self.close()?;
                    Some(if val.is_empty() {
                        default
                    } else {
                        vec![Node::Text(val, false)]
                    })
                }
                _ => self.raw(open),
            }
        } else {
            None
        }
    }

    /// A transform: the text from `open` to the next unescaped `}`, as is.
    fn raw(&mut self, open: usize) -> Option<Vec<Node>> {
        let mut j = self.i;
        while let Some(&c) = self.s.get(j) {
            match c {
                '\\' => j += 2,
                '}' => {
                    self.i = j + 1;
                    return Some(vec![Node::Text(self.s[open..=j].iter().collect(), true)]);
                }
                _ => j += 1,
            }
        }
        None
    }
}

/// A body rendered for one caret: text and each field occurrence `(number, chars)`.
#[derive(Debug, PartialEq)]
pub struct Rendered {
    pub text: String,
    pub fields: Vec<(u32, Range<usize>)>,
}

pub struct Vars<'a> {
    pub file_name: &'a str,
    pub selection: &'a str,
    /// The trigger line's indentation, added after each newline.
    pub indent: &'a str,
    /// What a tab in the body becomes.
    pub unit: &'a str,
}

struct Out<'a> {
    r: Rendered,
    len: usize,
    v: &'a Vars<'a>,
}

impl Out<'_> {
    fn push(&mut self, s: &str) {
        self.r.text += s;
        self.len += s.chars().count();
    }

    /// `register`: record fields (not in a mirror's copy of its default).
    fn emit(
        &mut self,
        nodes: &[Node],
        defaults: &HashMap<u32, &[Node]>,
        register: bool,
        depth: u8,
    ) {
        for n in nodes {
            match n {
                Node::Text(s, body) => {
                    for c in s.chars() {
                        match c {
                            // A variable's lines (e.g. a multi-line $SELECTION) keep their own indent.
                            '\n' if *body => {
                                self.push("\n");
                                self.push(self.v.indent);
                            }
                            '\t' if *body => self.push(self.v.unit),
                            c => self.push(c.encode_utf8(&mut [0; 4])),
                        }
                    }
                }
                Node::Field(k, kids) => {
                    let start = self.len;
                    if !kids.is_empty() {
                        self.emit(kids, defaults, register, depth);
                    } else if let Some(d) = defaults.get(k).filter(|_| depth < 8) {
                        self.emit(d, defaults, false, depth + 1);
                    }
                    if register {
                        self.r.fields.push((*k, start..self.len));
                    }
                }
            }
        }
    }
}

/// Each field number's first non-empty default, outermost first.
fn defaults<'n>(nodes: &'n [Node], d: &mut HashMap<u32, &'n [Node]>) {
    for n in nodes {
        if let Node::Field(k, kids) = n {
            if !kids.is_empty() {
                d.entry(*k).or_insert(kids);
            }
            defaults(kids, d);
        }
    }
}

pub fn render(body: &str, v: &Vars) -> Rendered {
    let s: Vec<char> = body.chars().collect();
    let nodes = Parser {
        plain: vec![false; s.len()],
        s,
        i: 0,
        v,
    }
    .seq(false);
    let mut d = HashMap::new();
    defaults(&nodes, &mut d);
    let mut out = Out {
        r: Rendered {
            text: String::new(),
            fields: vec![],
        },
        len: 0,
        v,
    };
    out.emit(&nodes, &d, true, 0);
    if !out.r.fields.iter().any(|f| f.0 == 0) {
        out.r.fields.push((0, out.len..out.len));
    }
    out.r
}

// ---- triggers ----

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `before` ends with trigger `t`, not as the tail of a longer word.
fn ends_with_trigger(before: &str, t: &str) -> bool {
    before
        .strip_suffix(t)
        .is_some_and(|rest| !t.is_empty() && !(t.starts_with(is_word) && rest.ends_with(is_word)))
}

/// The snippet whose trigger ends right before every caret, with the trigger ranges.
pub fn trigger_at<'a>(
    b: &Buffer,
    snips: &'a [Snippet],
) -> Option<(&'a Snippet, Vec<Range<usize>>)> {
    let sels = b.selections();
    if sels.iter().any(|s| !s.is_empty()) {
        return None;
    }
    let before = |h: usize| b.slice(b.line_start(b.line_of(h))..h);
    let first = before(b.sel.head);
    let mut best: Option<&Snippet> = None;
    for s in snips {
        if ends_with_trigger(&first, &s.trigger)
            && best.is_none_or(|b| s.trigger.len() > b.trigger.len())
        {
            best = Some(s);
        }
    }
    let s = best?;
    let n = s.trigger.chars().count();
    let ranges = sels
        .iter()
        .map(|c| ends_with_trigger(&before(c.head), &s.trigger).then(|| c.head - n..c.head))
        .collect::<Option<Vec<_>>>()?;
    // Carets closer than the trigger's length: one expansion would eat the other's trigger.
    let mut sorted = ranges.clone();
    sorted.sort_by_key(|r| r.start);
    if sorted.windows(2).any(|w| w[0].end > w[1].start) {
        return None;
    }
    Some((s, ranges))
}

/// Completion items: an exact trigger first, then `words`, then triggers starting with `prefix`.
pub fn merge_items(
    triggers: &[&str],
    prefix: &str,
    words: Vec<String>,
    limit: usize,
) -> Vec<String> {
    let exact = triggers.iter().filter(|t| **t == prefix);
    let more = triggers
        .iter()
        .filter(|t| **t != prefix && t.starts_with(prefix));
    let mut out: Vec<String> = vec![];
    for w in exact
        .map(|t| t.to_string())
        .chain(words)
        .chain(more.map(|t| t.to_string()))
    {
        if !out.contains(&w) {
            out.push(w);
        }
    }
    out.truncate(limit);
    out
}

// ---- fields ----

/// Fields of an expanded snippet: `$1`, `$2`, ... then `$0`, each with its occurrences.
#[derive(Debug)]
pub struct Session {
    fields: Vec<Vec<Range<usize>>>,
    cur: usize,
}

/// Replace each of `ranges` with `body` (one undo step) and select field 1. None when there
/// are no fields left to visit. Starts the buffer's edit log for `Session::sync`.
/// `selected`: the ranges are selections for `$SELECTION` (a trigger is not).
pub fn expand(
    b: &mut Buffer,
    body: &str,
    ranges: &[Range<usize>],
    file_name: &str,
    unit: &str,
    selected: bool,
) -> Option<Session> {
    let body = body.replace("\r\n", "\n");
    let mut groups: BTreeMap<u32, Vec<Range<usize>>> = BTreeMap::new();
    let (mut edits, mut delta) = (vec![], 0isize);
    for r in ranges {
        let line = b.line_text(b.line_of(r.start));
        let indent: String = line
            .chars()
            .take_while(|c| matches!(c, ' ' | '\t'))
            .collect();
        let selection = if selected {
            b.slice(r.clone())
        } else {
            String::new()
        };
        let v = Vars {
            file_name,
            selection: &selection,
            indent: &indent,
            unit,
        };
        let out = render(&body, &v);
        let at = (r.start as isize + delta) as usize;
        for (n, f) in out.fields {
            groups.entry(n).or_default().push(at + f.start..at + f.end);
        }
        delta += out.text.chars().count() as isize - r.len() as isize;
        edits.push((r.clone(), out.text));
    }
    b.replace_many(edits);
    let last = groups.remove(&0).unwrap_or_default();
    let mut fields: Vec<_> = groups.into_values().collect();
    fields.push(last);
    let s = Session { fields, cur: 0 };
    s.select(b);
    (s.fields.len() > 1).then(|| {
        b.log_edits(true);
        s
    })
}

impl Session {
    fn select(&self, b: &mut Buffer) {
        b.select_ranges(&self.fields[self.cur]);
    }

    /// Carry the fields through `log` (see `Buffer::take_edit_log`); false once an edit
    /// falls outside the current field.
    pub fn sync(&mut self, log: &[(usize, usize, usize)]) -> bool {
        let cur = self.cur;
        for &(at, n, k) in log {
            let end = at + n;
            let holds = |r: &Range<usize>| r.start <= at && end <= r.end;
            let active: Vec<_> = self.fields[cur]
                .iter()
                .filter(|r| holds(r))
                .cloned()
                .collect();
            if active.is_empty() {
                return false;
            }
            for (fi, field) in self.fields.iter_mut().enumerate() {
                field.retain_mut(|r| {
                    // The current field, and fields around it, take what is typed into it.
                    let grows = holds(r)
                        && (fi == cur
                            || active.iter().any(|a| r.start <= a.start && a.end <= r.end));
                    if grows {
                        r.end = r.end + k - n;
                        return true;
                    }
                    let swallowed = n > 0
                        && if r.start == r.end {
                            at < r.start && r.start < end
                        } else {
                            at <= r.start && r.end <= end
                        };
                    if swallowed {
                        return false;
                    }
                    let map = |p: usize, start: bool| {
                        if p < at || (!start && p == at) {
                            p
                        } else if p >= end {
                            p + k - n
                        } else {
                            at + k
                        }
                    };
                    let s = map(r.start, true);
                    *r = s..map(r.end, false).max(s);
                    true
                });
            }
        }
        true
    }

    /// Whether every caret is still in (or at the edge of) the current field.
    pub fn holds_carets(&self, b: &Buffer) -> bool {
        b.selections().iter().all(|s| {
            let r = s.range();
            self.fields[self.cur]
                .iter()
                .any(|f| f.start <= r.start && r.end <= f.end)
        })
    }

    /// Select the next (or previous) field; false once `$0` is reached and the session ends.
    pub fn step(&mut self, b: &mut Buffer, forward: bool) -> bool {
        let last = self.fields.len() - 1;
        let live = |i: &usize| !self.fields[*i].is_empty();
        self.cur = if forward {
            (self.cur + 1..last).find(live).unwrap_or(last)
        } else {
            (0..self.cur).rev().find(live).unwrap_or(self.cur)
        };
        self.select(b);
        self.cur != last
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Selection;

    fn vars<'a>(indent: &'a str, unit: &'a str) -> Vars<'a> {
        Vars {
            file_name: "a.rs",
            selection: "",
            indent,
            unit,
        }
    }

    fn sel_texts(b: &Buffer) -> Vec<String> {
        b.selections().iter().map(|s| b.slice(s.range())).collect()
    }

    #[test]
    fn xml_reads_the_four_tags_and_cdata() {
        let s = parse_xml(
            "<snippet>\r\n\t<content><![CDATA[\r\nfn ${1:x}() {}\r\n]]></content>\r\n\
             \t<tabTrigger>fn</tabTrigger>\n<scope>source.rust</scope>\n\
             <description>Function</description>\n</snippet>",
        )
        .unwrap();
        assert_eq!(s.content, "fn ${1:x}() {}");
        assert_eq!(s.trigger, "fn");
        assert_eq!(s.scope, "source.rust");
        assert_eq!(s.description, "Function");
    }

    #[test]
    fn xml_skips_comments_and_unescapes_without_cdata() {
        let s = parse_xml(NEW_SNIPPET).unwrap();
        assert_eq!((s.trigger.as_str(), s.scope.as_str()), ("", ""));
        assert_eq!(s.content, "Hello, ${1:this} is a ${2:snippet}.");
        let s = parse_xml("<snippet><content>a &lt; b &amp;&amp; c</content></snippet>").unwrap();
        assert_eq!(s.content, "a < b && c");
        assert!(parse_xml("<snippet></snippet>").is_none());
    }

    #[test]
    fn render_indents_lines_and_converts_tabs() {
        let r = render("fn ${1:name}($2) {\n\t$0\n}", &vars("  ", "    "));
        assert_eq!(r.text, "fn name() {\n      \n  }");
        assert_eq!(r.fields, vec![(1, 3..7), (2, 8..8), (0, 18..18)]);
    }

    #[test]
    fn render_nested_fields_and_mirrors() {
        let r = render("${1:foo ${2:bar}} $1", &vars("", "\t"));
        assert_eq!(r.text, "foo bar foo bar");
        // The mirror copies the text, not the nested field; no $0 means the end.
        assert_eq!(
            r.fields,
            vec![(2, 4..7), (1, 0..7), (1, 8..15), (0, 15..15)]
        );
    }

    #[test]
    fn render_escapes_variables_and_literal_braces() {
        let v = Vars {
            selection: "sel",
            ..vars("", "\t")
        };
        let r = render(
            r"\$x } $TM_FILENAME ${TM_FILENAME:d} ${NOPE:none} $NOPE. $SELECTION${TM_SELECTED_TEXT}",
            &v,
        );
        assert_eq!(r.text, "$x } a.rs a.rs none . selsel");
        let r = render(r"${1/a/b/g} \} $", &v);
        assert_eq!(r.text, "${1/a/b/g} } $");
        assert_eq!(r.fields, vec![(0, 14..14)]);
    }

    #[test]
    fn scopes_from_syntax_or_extension() {
        assert_eq!(scope_for("Rust", Some("rs")), "source.rust");
        assert_eq!(scope_for("Python", None), "source.python");
        assert_eq!(scope_for("Plain Text", Some("ts")), "source.ts");
        assert_eq!(scope_for("Plain Text", None), "text.plain");
        assert_eq!(scope_for("Markdown", Some("md")), "text.html.markdown");
        assert!(scope_matches("source.js, source.ts", "source.ts"));
        assert!(scope_matches("source", "source.rust"));
        assert!(scope_matches("", "text.plain"));
        assert!(!scope_matches("source.r", "source.rust"));
        assert!(!scope_matches("source.python", "source.rust"));
    }

    fn snip(trigger: &str, content: &str) -> Snippet {
        Snippet {
            trigger: trigger.into(),
            content: content.into(),
            ..Snippet::default()
        }
    }

    #[test]
    fn trigger_needs_every_caret_after_a_whole_trigger() {
        let snips = [snip("f", "x"), snip("fn", "y")];
        let mut b = Buffer::from_str("fn\n  fn");
        b.set_selection(Selection::caret(2));
        b.add_cursor(7);
        let (s, ranges) = trigger_at(&b, &snips).unwrap();
        assert_eq!((s.content.as_str(), ranges), ("y", vec![0..2, 5..7]));
        let mut b = Buffer::from_str("xfn");
        b.set_selection(Selection::caret(3));
        assert!(trigger_at(&b, &snips).is_none_or(|(s, _)| s.trigger != "fn"));
        let mut b = Buffer::from_str("fn ab");
        b.set_selection(Selection::caret(2));
        b.add_cursor(5);
        assert!(trigger_at(&b, &snips).is_none());
    }

    #[test]
    fn expand_at_each_caret_is_one_undo_step() {
        let snips = [snip("fn", "fn ${1:x}() {\n\t$0\n}")];
        let mut b = Buffer::from_str("fn\n  fn");
        b.set_selection(Selection::caret(2));
        b.add_cursor(7);
        let (s, ranges) = trigger_at(&b, &snips).unwrap();
        let session = expand(&mut b, &s.content.clone(), &ranges, "a.rs", "    ", false);
        assert!(session.is_some());
        assert_eq!(b.text(), "fn x() {\n    \n}\n  fn x() {\n      \n  }");
        assert_eq!(sel_texts(&b), vec!["x", "x"]);
        b.undo();
        assert_eq!(b.text(), "fn\n  fn");
    }

    fn start(body: &str) -> (Buffer, Session) {
        let mut b = Buffer::from_str("");
        let s = expand(&mut b, body, std::slice::from_ref(&(0..0)), "", "\t", false).unwrap();
        (b, s)
    }

    fn sync(b: &mut Buffer, s: &mut Session) -> bool {
        s.sync(&b.take_edit_log().unwrap())
    }

    #[test]
    fn mirrors_type_together_then_tab_and_shift_tab_move() {
        let (mut b, mut s) = start("${1:a}-${2:b}-$1");
        assert_eq!(sel_texts(&b), vec!["a", "a"]);
        b.type_text("x");
        b.type_text("y");
        assert!(sync(&mut b, &mut s));
        assert_eq!(b.text(), "xy-b-xy");
        assert!(s.holds_carets(&b));
        assert!(s.step(&mut b, true));
        assert_eq!(sel_texts(&b), vec!["b"]);
        assert!(s.step(&mut b, false));
        assert_eq!(sel_texts(&b), vec!["xy", "xy"]);
        assert!(s.step(&mut b, true));
        assert!(!s.step(&mut b, true));
        assert_eq!(b.selections(), vec![Selection::caret(7)]);
    }

    #[test]
    fn adjacent_field_shifts_instead_of_growing() {
        let (mut b, mut s) = start("${1:a}${2:b}");
        b.type_text("z");
        b.type_text("z");
        assert!(sync(&mut b, &mut s));
        assert!(s.step(&mut b, true));
        assert_eq!(b.selections(), vec![Selection { anchor: 2, head: 3 }]);
    }

    #[test]
    fn typing_over_a_parent_drops_its_nested_field() {
        let (mut b, mut s) = start("${1:foo ${2:bar}}!");
        b.type_text("q");
        assert!(sync(&mut b, &mut s));
        assert_eq!(b.text(), "q!");
        // Field 2 went with the text: Tab lands on the end ($0).
        assert!(!s.step(&mut b, true));
        assert_eq!(b.selections(), vec![Selection::caret(2)]);
    }

    #[test]
    fn nested_parent_grows_with_its_child() {
        let (mut b, mut s) = start("${1:f ${2:b}}$3");
        assert!(s.step(&mut b, true));
        b.type_text("xyz");
        assert!(sync(&mut b, &mut s));
        assert!(s.step(&mut b, false));
        assert_eq!(sel_texts(&b), vec!["f xyz"]);
    }

    #[test]
    fn an_edit_outside_the_field_ends_the_session() {
        let (mut b, mut s) = start("${1:a} $2");
        b.set_selection(Selection::caret(3));
        assert!(!s.holds_carets(&b));
        b.type_text("Z");
        assert!(!sync(&mut b, &mut s));
    }

    #[test]
    fn a_trigger_is_not_the_selection() {
        let mut b = Buffer::from_str("log");
        let body = "console.log(${1:$SELECTION});$0";
        expand(&mut b, body, std::slice::from_ref(&(0..3)), "", "\t", false);
        assert_eq!(b.text(), "console.log();");
        b.undo();
        expand(&mut b, body, std::slice::from_ref(&(0..3)), "", "\t", true);
        assert_eq!(b.text(), "console.log(log);");
    }

    #[test]
    fn no_fields_means_no_session() {
        let mut b = Buffer::from_str("");
        assert!(
            expand(
                &mut b,
                "plain$0 text",
                std::slice::from_ref(&(0..0)),
                "",
                "\t",
                false
            )
            .is_none()
        );
        assert_eq!(b.selections(), vec![Selection::caret(5)]);
    }

    #[test]
    fn completion_items_put_an_exact_trigger_first() {
        let words = vec!["format".to_string(), "for".to_string()];
        assert_eq!(
            merge_items(&["fn", "for"], "fo", words.clone(), 8),
            vec!["format", "for"]
        );
        assert_eq!(
            merge_items(&["fn"], "fn", vec!["fnord".into()], 8),
            vec!["fn", "fnord"]
        );
        assert_eq!(merge_items(&["fn"], "fn", words, 1), vec!["fn"]);
    }
}

#[cfg(test)]
mod review5 {
    use super::*;
    #[test]
    fn rv_forty_unclosed_fields_are_fast() {
        let v = Vars {
            file_name: "",
            selection: "",
            indent: "",
            unit: "\t",
        };
        let body = format!("{}${{2:a}}", "${1:".repeat(40));
        let t = std::time::Instant::now();
        let r = render(&body, &v);
        assert!(t.elapsed().as_millis() < 50, "{:?}", t.elapsed());
        // The closed field inside still works.
        assert_eq!(r.text, format!("{}a", "${1:".repeat(40)));
        assert!(r.fields.iter().any(|f| f.0 == 2));
    }
    #[test]
    fn rv_unclosed_nested_fields_time() {
        let body = "${1:".repeat(24);
        let v = Vars {
            file_name: "",
            selection: "",
            indent: "",
            unit: "\t",
        };
        let t = std::time::Instant::now();
        let r = render(&body, &v);
        let el = t.elapsed();
        assert_eq!(r.text, body);
        assert!(
            el.as_millis() < 200,
            "render of 24 unclosed ${{1: took {el:?}"
        );
    }
    #[test]
    fn rv_overlapping_triggers() {
        let snips = [Snippet {
            trigger: "!!".into(),
            content: "<${1:x}>".into(),
            description: String::new(),
            scope: String::new(),
        }];
        let mut b = Buffer::from_str("!!!");
        b.select_ranges(&[2..2, 3..3]);
        assert!(trigger_at(&b, &snips).is_none());
        let mut b = Buffer::from_str("!! !!");
        b.select_ranges(&[2..2, 5..5]);
        assert_eq!(
            trigger_at(&b, &snips).map(|(_, r)| r),
            Some(vec![0..2, 3..5])
        );
    }
    #[test]
    fn rv_selection_with_dollar_and_brace() {
        let v = Vars {
            file_name: "",
            selection: "a$1}${2:x}\\",
            indent: "",
            unit: "\t",
        };
        let r = render("<${1:$SELECTION}>$0", &v);
        assert_eq!(r.text, "<a$1}${2:x}\\>");
    }
}
