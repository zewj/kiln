//! Language Server Protocol client, like Sublime's LSP package: one server process per
//! (command, root folder), started on the first file of its language. JSON-RPC over stdio with
//! `Content-Length` framing; reading and writing run on their own threads.

use ropey::Rope;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::HashMap,
    ops::{Range, RangeInclusive},
    path::{Path, PathBuf},
    sync::Arc,
};

// ---- Framing ----

/// `msg` as one framed message.
pub fn frame(msg: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(msg).unwrap_or_default();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend(body);
    out
}

/// The largest message body taken; a bigger Content-Length is dropped as garbage.
const MAX_BODY: usize = 64 << 20;
/// The most bytes kept while looking for a header's end.
const MAX_HEADER: usize = 64 << 10;

/// Splits a byte stream into messages; bytes may arrive cut anywhere.
#[derive(Default)]
pub struct Framer {
    buf: Vec<u8>,
    /// `buf` before this holds no header end (so a push doesn't rescan it).
    scanned: usize,
}

impl Framer {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole message, if one has arrived. A body that is not JSON is skipped; a
    /// header without a usable length is dropped and reading resyncs at the next one.
    pub fn next(&mut self) -> Option<Value> {
        loop {
            let from = self.scanned.saturating_sub(3);
            let Some(end) = (self.buf[from..].windows(4))
                .position(|w| w == b"\r\n\r\n")
                .map(|i| from + i)
            else {
                self.scanned = self.buf.len();
                if self.buf.len() > MAX_HEADER {
                    // No header end in sight: keep only what could start one.
                    self.buf.drain(..self.buf.len() - 3);
                    self.scanned = 0;
                }
                return None;
            };
            self.scanned = end;
            let head = String::from_utf8_lossy(&self.buf[..end]);
            // A suffix match: bytes left from a dropped message may run into the key.
            let len = head.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                let k = k.trim().to_ascii_lowercase();
                k.ends_with("content-length")
                    .then(|| v.trim().parse::<usize>().ok())?
            });
            let start = end + 4;
            let Some(len) = len.filter(|&n| n <= MAX_BODY) else {
                self.buf.drain(..start); // no usable length: drop the header and resync
                self.scanned = 0;
                continue;
            };
            let stop = start.checked_add(len)?;
            if self.buf.len() < stop {
                return None;
            }
            let body: Vec<u8> = self.buf.drain(..stop).skip(start).collect();
            self.scanned = 0;
            if let Ok(v) = serde_json::from_slice(&body) {
                return Some(v);
            }
        }
    }
}

// ---- Positions: LSP counts UTF-16 code units per line ----

/// Whether `s` holds a line break ropey counts but LSP doesn't (VT, FF, NEL, U+2028,
/// U+2029). A byte scan first: only chunks with a possible lead byte decode their chars.
pub fn odd_breaks(s: ropey::RopeSlice) -> bool {
    s.chunks().any(has_odd_break)
}

/// `odd_breaks` for one piece of text.
pub fn has_odd_break(c: &str) -> bool {
    c.bytes().any(|b| matches!(b, 0x0b | 0x0c | 0xc2 | 0xe2))
        && c.contains(['\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}'])
}

/// Whether the char at `i` ends an LSP line: `\n`, or `\r` not followed by `\n`.
fn lsp_break(rope: &Rope, i: usize, c: char) -> bool {
    c == '\n' || (c == '\r' && rope.get_char(i + 1) != Some('\n'))
}

/// (line, UTF-16 column) of char offset `at`. Lines end at `\n`, `\r\n` or `\r` only.
pub fn to_lsp(rope: &Rope, at: usize) -> (u32, u32) {
    let at = at.min(rope.len_chars());
    let (line, start) = if odd_breaks(rope.slice(..at)) {
        let (mut line, mut start) = (0, 0);
        for (i, c) in rope.slice(..at).chars().enumerate() {
            if lsp_break(rope, i, c) {
                (line, start) = (line + 1, i + 1);
            }
        }
        (line, start)
    } else {
        let line = rope.char_to_line(at);
        (line, rope.line_to_char(line))
    };
    let col = rope.char_to_utf16_cu(at) - rope.char_to_utf16_cu(start);
    (line as u32, col as u32)
}

/// Char offset of an LSP position, clamped into the text (answers can be for an older text).
pub fn from_lsp(rope: &Rope, pos: (u32, u32)) -> usize {
    LspLines::new(rope).char_of(pos)
}

/// A text's LSP lines, for converting many positions: the scan for line breaks LSP doesn't
/// count runs once, and only a text that has some lists its line starts.
pub struct LspLines<'a> {
    rope: &'a Rope,
    starts: Option<Arc<Vec<usize>>>,
}

impl<'a> LspLines<'a> {
    pub fn new(rope: &'a Rope) -> Self {
        let starts = odd_breaks(rope.slice(..)).then(|| {
            let mut starts = vec![0];
            for (i, c) in rope.chars().enumerate() {
                if lsp_break(rope, i, c) {
                    starts.push(i + 1);
                }
            }
            Arc::new(starts)
        });
        Self { rope, starts }
    }

    /// Whether `d` may mark any of buffer lines `lines` (it may if unsure): without odd breaks
    /// LSP lines are the buffer's, and positions past the text clamp onto its last line.
    pub fn may_touch(&self, d: &Diag, lines: &RangeInclusive<usize>) -> bool {
        if self.starts.is_some() {
            return true;
        }
        let last = self.rope.len_lines().saturating_sub(1);
        let (s, e) = (d.start.0 as usize, d.end.0 as usize);
        s.min(last) <= *lines.end() && (s.max(e) + 1).min(last) >= *lines.start()
    }

    /// Char offset of an LSP position, clamped into the text.
    pub fn char_of(&self, (line, col): (u32, u32)) -> usize {
        let (rope, line) = (self.rope, line as usize);
        let len = rope.len_chars();
        let (start, end) = match &self.starts {
            Some(starts) => {
                let Some(&start) = starts.get(line) else {
                    return len;
                };
                let end = (start..len)
                    .find(|&i| matches!(rope.char(i), '\n' | '\r'))
                    .unwrap_or(len);
                (start, end)
            }
            None => {
                if line >= rope.len_lines() {
                    return len;
                }
                let end = if line + 1 < rope.len_lines() {
                    rope.line_to_char(line + 1) - 1 // before the newline
                } else {
                    len
                };
                (rope.line_to_char(line), end)
            }
        };
        let base = rope.char_to_utf16_cu(start);
        let max = rope.char_to_utf16_cu(end) - base;
        // utf16_cu_to_char rounds a position inside a surrogate pair down to its char.
        rope.utf16_cu_to_char(base + (col as usize).min(max))
    }
}

// ---- URIs ----

/// `file:///C:/x`, `file:///home/x`, or `file://server/share/x` for a UNC path.
pub fn path_to_uri(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = match s.strip_prefix("//?/") {
        Some(unc) if unc.starts_with("UNC/") => format!("/{}", &unc[3..]),
        Some(local) => local.to_string(),
        None => s,
    };
    // "//server/share/x": the server is the authority.
    let (host, path) = match s.strip_prefix("//") {
        Some(unc) => unc.split_at(unc.find('/').unwrap_or(unc.len())),
        None => ("", s.as_str()),
    };
    let mut out = String::from("file://");
    encode_into(&mut out, host);
    if !path.starts_with('/') {
        out.push('/');
    }
    encode_into(&mut out, path);
    out
}

fn encode_into(out: &mut String, s: &str) {
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' | b':' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
}

fn decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut raw = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = s
            .get(i + 1..i + 3)
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                raw.push(b);
                i += 3;
            }
            (b, _) => {
                raw.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(raw).ok()
}

/// The path of a `file:` URI; an authority other than `localhost` is a UNC server.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = decode(host)?;
    let path = decode(path)?;
    let s = if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        path
    } else {
        format!("//{host}{path}")
    };
    if cfg!(windows) {
        // "/C:/x" -> "C:\x"
        let s = s
            .strip_prefix('/')
            .filter(|t| t.get(1..2) == Some(":"))
            .unwrap_or(&s);
        Some(PathBuf::from(s.replace('/', "\\")))
    } else {
        Some(PathBuf::from(s))
    }
}

// ---- Diagnostics ----

#[derive(Clone, Debug, PartialEq)]
pub struct Diag {
    pub start: (u32, u32),
    pub end: (u32, u32),
    /// 1 error, 2 warning, 3 information, 4 hint.
    pub severity: u8,
    pub message: String,
}

impl Diag {
    /// Its char range in `rope`, clamped.
    #[cfg(test)]
    pub fn range(&self, rope: &Rope) -> Range<usize> {
        self.range_in(&LspLines::new(rope))
    }

    /// Its char range in `lines`' text, clamped.
    pub fn range_in(&self, lines: &LspLines) -> Range<usize> {
        let s = lines.char_of(self.start);
        s..lines.char_of(self.end).max(s)
    }
}

/// A publishDiagnostics notification's uri, document version and diagnostics, sorted.
pub fn parse_diagnostics(params: &Value) -> Option<(String, Option<i64>, Vec<Diag>)> {
    let uri = params.get("uri")?.as_str()?.to_string();
    let version = params.get("version").and_then(Value::as_i64);
    let mut diags: Vec<Diag> = params
        .get("diagnostics")?
        .as_array()?
        .iter()
        .filter_map(|d| {
            let r = d.get("range")?;
            Some(Diag {
                start: pos(r.get("start")?)?,
                end: pos(r.get("end")?)?,
                severity: d.get("severity").and_then(Value::as_u64).unwrap_or(1) as u8,
                message: d.get("message")?.as_str()?.to_string(),
            })
        })
        .collect();
    diags.sort_by_key(|d| (d.start, d.severity));
    Some((uri, version, diags))
}

/// The diagnostic under char `at` (errors first), for the status bar.
pub fn diag_at<'a>(
    diags: impl IntoIterator<Item = &'a Diag>,
    lines: &LspLines,
    at: usize,
) -> Option<&'a Diag> {
    diags
        .into_iter()
        .filter(|d| {
            let r = d.range_in(lines);
            r.contains(&at) || r.start == at
        })
        .min_by_key(|d| d.severity)
}

/// Start of the next (or previous) diagnostic from `at`, wrapping around.
pub fn step(diags: &[Diag], rope: &Rope, at: usize, forward: bool) -> Option<usize> {
    let lines = LspLines::new(rope);
    let starts: Vec<usize> = diags.iter().map(|d| d.range_in(&lines).start).collect();
    if forward {
        starts.iter().find(|&&s| s > at).or(starts.first()).copied()
    } else {
        starts
            .iter()
            .rev()
            .find(|&&s| s < at)
            .or(starts.last())
            .copied()
    }
}

fn pos(v: &Value) -> Option<(u32, u32)> {
    Some((
        v.get("line")?.as_u64()? as u32,
        v.get("character")?.as_u64()? as u32,
    ))
}

// ---- Answers ----

/// Hover result as plain text: markdown code fences stripped.
pub fn hover_text(result: &Value) -> Option<String> {
    fn part(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Array(a) => a.iter().map(part).collect::<Vec<_>>().join("\n\n"),
            v => v
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        }
    }
    let text = part(result.get("contents")?);
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with("```"))
        .collect();
    let text = lines.join("\n").trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// The first target of a definition answer: Location, Location[] or LocationLink[].
pub fn first_location(result: &Value) -> Option<(PathBuf, (u32, u32))> {
    let loc = match result {
        Value::Array(a) => a.first()?,
        v => v,
    };
    let uri = loc.get("uri").or_else(|| loc.get("targetUri"))?.as_str()?;
    let range = ["targetSelectionRange", "range"]
        .iter()
        .find_map(|k| loc.get(*k))?;
    Some((uri_to_path(uri)?, pos(range.get("start")?)?))
}

/// A completion answer (CompletionList or CompletionItem[]) as words for the popup: those that
/// start with `prefix` (any case), the server's order, no repeats.
pub fn completion_words(result: &Value, prefix: &str) -> Vec<String> {
    let items = match result {
        Value::Array(a) => a,
        v => match v.get("items").and_then(Value::as_array) {
            Some(a) => a,
            None => return vec![],
        },
    };
    let lower = prefix.to_lowercase();
    let mut out: Vec<String> = vec![];
    for it in items {
        let text = ["textEdit", "insertText", "label"]
            .iter()
            .find_map(|k| match *k {
                "textEdit" => it.get(k)?.get("newText")?.as_str(),
                k => it.get(k)?.as_str(),
            });
        if let Some(t) = text.filter(|t| t.to_lowercase().starts_with(&lower))
            && !out.iter().any(|o| o == t)
        {
            out.push(t.to_string());
        }
    }
    out
}

/// The server's words first, then the buffer's, at most `max`.
pub fn merge_words(mut server: Vec<String>, buffer: Vec<String>, max: usize) -> Vec<String> {
    for w in buffer {
        if !server.contains(&w) {
            server.push(w);
        }
    }
    server.truncate(max);
    server
}

/// Requests in flight by id, each with the document version it was asked at.
pub struct Pending<T> {
    map: HashMap<i64, (i32, T)>,
}

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Self {
            map: HashMap::new(),
        }
    }
}

impl<T> Pending<T> {
    pub fn insert(&mut self, id: i64, version: i32, t: T) {
        self.map.insert(id, (version, t));
    }

    /// Take request `id`; None if unknown or if its document (`current` gives the version now)
    /// has moved past the version it was asked at.
    pub fn resolve(&mut self, id: i64, current: impl FnOnce(&T) -> i32) -> Option<T> {
        let (version, t) = self.map.remove(&id)?;
        (version == current(&t)).then_some(t)
    }
}

// ---- The server process ----

/// What the writer thread sends. Whole-text messages are built there, off the UI thread.
pub enum Out {
    Json(Value),
    /// didOpen (with `lang`) or didChange (without) carrying the whole text.
    Text {
        uri: String,
        lang: Option<String>,
        version: i32,
        rope: Rope,
    },
}

impl Out {
    fn into_json(self) -> Value {
        match self {
            Out::Json(v) => v,
            Out::Text {
                uri,
                lang: Some(lang),
                version,
                rope,
            } => notification(
                "textDocument/didOpen",
                json!({"textDocument": {"uri": uri, "languageId": lang, "version": version,
                    "text": rope.to_string()}}),
            ),
            Out::Text {
                uri, version, rope, ..
            } => notification(
                "textDocument/didChange",
                json!({"textDocument": {"uri": uri, "version": version},
                    "contentChanges": [{"text": rope.to_string()}]}),
            ),
        }
    }
}

/// The answer to a request from the server: settings we don't have, a refusal to edit, or
/// "method not found".
pub fn reply(msg: &Value) -> Value {
    let id = &msg["id"];
    let result = match msg["method"].as_str().unwrap_or("") {
        "workspace/configuration" => {
            let n = msg["params"]["items"].as_array().map_or(0, Vec::len);
            json!(vec![Value::Null; n])
        }
        "window/workDoneProgress/create"
        | "client/registerCapability"
        | "client/unregisterCapability"
        | "window/showMessageRequest" => Value::Null,
        "workspace/applyEdit" => json!({"applied": false}),
        _ => {
            let error = json!({"code": -32601, "message": "not supported"});
            return json!({"jsonrpc": "2.0", "id": id, "error": error});
        }
    };
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

pub fn request(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

/// A running server. A writer thread feeds its stdin and a reader thread hands each message from
/// its stdout to `sink`, so neither side can block the other. Dropping it kills the process tree.
pub struct Client {
    tx: std::sync::mpsc::Sender<Out>,
    child: std::sync::Mutex<std::process::Child>,
}

impl Client {
    pub fn spawn(
        cmd: &[String],
        root: &Path,
        mut sink: impl FnMut(Value) + Send + 'static,
    ) -> std::io::Result<Client> {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};
        let program = cmd.first().ok_or(std::io::ErrorKind::InvalidInput)?;
        let mut c = Command::new(program);
        c.args(&cmd[1..])
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        crate::build::no_window(&mut c);
        let mut child = c.spawn()?;
        let (mut stdin, mut stdout) = (child.stdin.take(), child.stdout.take());
        let (tx, rx) = std::sync::mpsc::channel::<Out>();
        std::thread::spawn(move || {
            let Some(stdin) = stdin.as_mut() else { return };
            for out in rx {
                let bytes = frame(&out.into_json());
                if stdin.write_all(&bytes).and_then(|_| stdin.flush()).is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            let Some(stdout) = stdout.as_mut() else {
                return;
            };
            let (mut framer, mut buf) = (Framer::default(), vec![0u8; 1 << 16]);
            while let Ok(n @ 1..) = stdout.read(&mut buf) {
                framer.push(&buf[..n]);
                while let Some(v) = framer.next() {
                    sink(v);
                }
            }
        });
        Ok(Client {
            tx,
            child: std::sync::Mutex::new(child),
        })
    }

    pub fn send(&self, out: Out) {
        let _ = self.tx.send(out);
    }

    fn running(&self) -> bool {
        let mut c = self.child.lock().unwrap_or_else(|e| e.into_inner());
        matches!(c.try_wait(), Ok(None))
    }

    fn kill(&self) {
        let c = self.child.lock().unwrap_or_else(|e| e.into_inner());
        crate::build::kill_tree(c.id());
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if self.running() {
            self.kill();
        }
    }
}

/// Normalised path for comparing a server's paths with ours.
fn norm(p: &Path) -> String {
    let p = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let s = p.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

/// The LSP languageId for a syntax name.
fn language_id(syntax: &str) -> String {
    match syntax {
        "C++" => "cpp".into(),
        "C#" => "csharp".into(),
        "Bourne Again Shell (bash)" => "shellscript".into(),
        s => s.to_lowercase().replace(' ', ""),
    }
}

// ---- The manager: servers and open documents, on the UI thread ----

use crate::editor::Editor;
use futures::{
    StreamExt,
    channel::{mpsc::unbounded, oneshot},
};
use gpui::{App, AppContext, Context, Entity, EntityId, Global, Subscription, WeakEntity, actions};
use std::time::SystemTime;

actions!(
    lsp,
    [Hover, NextDiagnostic, PrevDiagnostic, ShowDiagnosticsPanel]
);

pub fn key_bindings() -> Vec<gpui::KeyBinding> {
    use gpui::KeyBinding as K;
    let c = Some("Editor");
    vec![
        K::new("ctrl-k ctrl-i", Hover, c),
        K::new("f8", NextDiagnostic, c),
        K::new("shift-f8", PrevDiagnostic, c),
    ]
}

/// An editor's LSP state: what the server last said about its file, and the open hover.
#[derive(Default)]
pub struct View {
    pub diags: Vec<Diag>,
    /// Hover text with the caret and buffer version it was asked at; it shows while they hold.
    pub hover: Option<(String, usize, u64)>,
    lines: RefCell<Option<LinesCache>>,
}

/// The last `View::lines` scan.
struct LinesCache {
    /// Buffer version, first chunk's address and chars of its text.
    key: (u64, usize, usize),
    /// The text, held so that no other text can reuse that address.
    _text: Rope,
    starts: Option<Arc<Vec<usize>>>,
}

impl View {
    /// New diagnostics; with none, the text held for `lines` goes too.
    pub fn set_diags(&mut self, diags: Vec<Diag>) {
        if diags.is_empty() {
            *self.lines.get_mut() = None;
        }
        self.diags = diags;
    }

    /// `LspLines::new` for the buffer's text, without its whole-text scan: the buffer knows
    /// whether it has odd breaks, and the line starts of a text that has are kept until it
    /// changes.
    pub fn lines<'a>(&self, b: &'a crate::buffer::Buffer) -> LspLines<'a> {
        let (rope, version) = (b.rope(), b.version());
        if !b.odd_breaks() {
            // Nor keep an older text alive for the cache.
            self.lines.replace(None);
            return LspLines { rope, starts: None };
        }
        let first = rope.chunks().next().map_or(0, |c| c.as_ptr() as usize);
        let key = (version, first, rope.len_chars());
        let mut cache = self.lines.borrow_mut();
        let starts = match &*cache {
            Some(c) if c.key == key => c.starts.clone(),
            _ => {
                let starts = LspLines::new(rope).starts;
                *cache = Some(LinesCache {
                    key,
                    _text: rope.clone(),
                    starts: starts.clone(),
                });
                starts
            }
        };
        LspLines { rope, starts }
    }

    /// The diagnostic under the caret, for the status bar.
    pub fn caret_diag(&self, b: &crate::buffer::Buffer) -> Option<&Diag> {
        if self.diags.is_empty() {
            return None;
        }
        let (lines, at) = (self.lines(b), b.sel.head);
        let line = b.line_of(at);
        let near = (self.diags.iter()).filter(|d| lines.may_touch(d, &(line..=line)));
        diag_at(near, &lines, at)
    }
}

/// (command, root folder): one server for each.
type Key = (Vec<String>, PathBuf);

enum Req {
    Init,
    Shutdown,
    Ask(EntityId, oneshot::Sender<Value>),
}

struct Server {
    name: String,
    /// None once it failed to start or exited: it is not started again.
    client: Option<Client>,
    /// The initialize answer came; until then messages queue.
    ready: bool,
    queue: Vec<Out>,
    pending: Pending<Req>,
    next_id: i64,
    /// Latest diagnostics per file (by `norm` path), also for files not open yet.
    diags: HashMap<String, Vec<Diag>>,
    /// `$/progress` titles running, by token.
    progress: Vec<(String, String)>,
    status: String,
}

impl Server {
    fn send(&mut self, out: Out) {
        match &self.client {
            Some(c) if self.ready => c.send(out),
            Some(_) => self.queue.push(out),
            None => {}
        }
    }

    fn status(&self) -> String {
        match self.progress.first() {
            Some((_, title)) => format!("{}: {title}...", self.name),
            None => format!("{}: {}", self.name, self.status),
        }
    }
}

struct Doc {
    key: Key,
    path: PathBuf,
    uri: String,
    /// The LSP version: bumped per change sent, never reset (the buffer's restarts on reload).
    version: i32,
    buffer_version: u64,
    mtime: Option<SystemTime>,
    editor: WeakEntity<Editor>,
    _release: Subscription,
}

#[derive(Default)]
pub struct Lsp {
    servers: HashMap<Key, Server>,
    docs: HashMap<EntityId, Doc>,
}

struct LspGlobal(Entity<Lsp>);
impl Global for LspGlobal {}

pub fn init(cx: &mut App) {
    let lsp = cx.new(|cx: &mut Context<Lsp>| {
        cx.on_app_quit(|this, _| {
            this.quit();
            async {}
        })
        .detach();
        Lsp::default()
    });
    cx.set_global(LspGlobal(lsp));
}

fn global(cx: &App) -> Option<Entity<Lsp>> {
    cx.try_global::<LspGlobal>().map(|g| g.0.clone())
}

/// Bring the server's view of `editor`'s file up to date: open it (starting its server on first
/// use), send its changes, saves and renames. Cheap when nothing changed.
pub fn sync(editor: &Entity<Editor>, root: &Path, cx: &mut App) {
    let Some(lsp) = global(cx) else { return };
    let ed = editor.read(cx);
    if ed.image.is_some() {
        return;
    }
    let b = ed.buffer();
    let snap = Snap {
        path: ed.path().map(Path::to_path_buf),
        syntax: ed.syntax_name(),
        rope: b.rope().clone(),
        version: b.version(),
        mtime: b.disk_mtime,
    };
    let editor = editor.clone();
    lsp.update(cx, |l, cx| l.sync(&editor, snap, root, cx));
}

/// Ask `method` at char `at` of the editor's file; None if no server has it. The answer is
/// dropped (the receiver cancelled) if the text changes before it arrives.
pub fn ask(
    id: EntityId,
    rope: &Rope,
    version: u64,
    at: usize,
    method: &str,
    cx: &mut App,
) -> Option<oneshot::Receiver<Value>> {
    global(cx)?.update(cx, |l, _| l.ask(id, rope, version, at, method))
}

/// The status-bar text of the editor's server, e.g. "rust-analyzer: Indexing...".
pub fn status(id: EntityId, cx: &App) -> Option<String> {
    let l = global(cx)?;
    let l = l.read(cx);
    Some(l.servers.get(&l.docs.get(&id)?.key)?.status())
}

struct Snap {
    path: Option<PathBuf>,
    syntax: &'static str,
    rope: Rope,
    version: u64,
    mtime: Option<SystemTime>,
}

impl Lsp {
    fn sync(&mut self, editor: &Entity<Editor>, snap: Snap, root: &Path, cx: &mut Context<Self>) {
        let id = editor.entity_id();
        if let Some(d) = self.docs.get_mut(&id) {
            if Some(&d.path) == snap.path.as_ref() {
                let Some(s) = self.servers.get_mut(&d.key) else {
                    return;
                };
                // A reload restarts the buffer's version: a new mtime also means new text.
                let reloaded = d.mtime != snap.mtime && snap.mtime.is_some();
                if d.buffer_version != snap.version || reloaded {
                    d.buffer_version = snap.version;
                    d.version += 1;
                    s.send(Out::Text {
                        uri: d.uri.clone(),
                        lang: None,
                        version: d.version,
                        rope: snap.rope,
                    });
                }
                if reloaded {
                    d.mtime = snap.mtime;
                    let params = json!({"textDocument": {"uri": d.uri}});
                    s.send(Out::Json(notification("textDocument/didSave", params)));
                }
                return;
            }
            self.close(id); // renamed (Save As) or no longer a file
        }
        let Some(path) = snap.path else { return };
        let Some(conf) = crate::settings::get(cx)
            .lsp
            .get(snap.syntax)
            .filter(|c| c.enabled && !c.command.is_empty())
        else {
            return;
        };
        let root = match path.parent() {
            Some(dir) if !path.starts_with(root) => dir,
            _ => root,
        };
        let key = (conf.command.clone(), root.to_path_buf());
        if !self.servers.contains_key(&key) {
            self.start(key.clone(), cx);
        }
        // Tracked even if its server could not start, so the status bar says why.
        let s = self.servers.get_mut(&key).expect("just started");
        let uri = path_to_uri(&path);
        s.send(Out::Text {
            uri: uri.clone(),
            lang: Some(language_id(snap.syntax)),
            version: 1,
            rope: snap.rope,
        });
        let known = s.diags.get(&norm(&path)).cloned().unwrap_or_default();
        let _release = cx.observe_release(editor, move |l, _, _| l.close(id));
        self.docs.insert(
            id,
            Doc {
                key,
                path,
                uri,
                version: 1,
                buffer_version: snap.version,
                mtime: snap.mtime,
                editor: editor.downgrade(),
                _release,
            },
        );
        if !known.is_empty() {
            editor.update(cx, |ed, cx| {
                ed.lsp.set_diags(known);
                cx.notify();
            });
        }
    }

    fn close(&mut self, id: EntityId) {
        let Some(d) = self.docs.remove(&id) else {
            return;
        };
        if let Some(s) = self.servers.get_mut(&d.key) {
            let params = json!({"textDocument": {"uri": d.uri}});
            s.send(Out::Json(notification("textDocument/didClose", params)));
        }
    }

    fn start(&mut self, key: Key, cx: &mut Context<Self>) {
        let name = Path::new(&key.0[0])
            .file_stem()
            .map_or(key.0[0].clone(), |s| s.to_string_lossy().into_owned());
        let (tx, mut rx) = unbounded();
        let client = Client::spawn(&key.0, &key.1, move |v| {
            let _ = tx.unbounded_send(v);
        });
        crate::timings::mark(&format!("LSP spawned: {name}"));
        let status = match &client {
            Ok(_) => "starting".to_string(),
            Err(e) => format!("could not start ({e})"),
        };
        let mut s = Server {
            name,
            client: client.ok(),
            ready: false,
            queue: vec![],
            pending: Pending::default(),
            next_id: 1,
            diags: HashMap::new(),
            progress: vec![],
            status,
        };
        if let Some(c) = &s.client {
            let root = path_to_uri(&key.1);
            let caps = json!({
                "general": {"positionEncodings": ["utf-16"]},
                "window": {"workDoneProgress": true},
                "textDocument": {
                    "synchronization": {"didSave": true},
                    "hover": {"contentFormat": ["plaintext", "markdown"]},
                    "definition": {"linkSupport": true},
                    "completion": {"completionItem": {"snippetSupport": false}},
                    "publishDiagnostics": {"versionSupport": true},
                },
            });
            let params = json!({
                "processId": std::process::id(),
                "clientInfo": {"name": "kiln"},
                "rootUri": root,
                "rootPath": key.1,
                "workspaceFolders": [{"uri": root, "name": key.1.file_name()
                    .map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()}],
                "capabilities": caps,
            });
            c.send(Out::Json(request(0, "initialize", params)));
            s.pending.insert(0, 0, Req::Init);
            let key = key.clone();
            cx.spawn(async move |this, cx| {
                let mut taken = 0u32;
                while let Some(msg) = rx.next().await {
                    // A ready channel never yields: let the UI run between batches, so a
                    // flooding server can't freeze the window.
                    taken += 1;
                    if taken.is_multiple_of(64) {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(1))
                            .await;
                    }
                    if this
                        .update(cx, |l, cx| l.on_message(&key, msg, cx))
                        .is_err()
                    {
                        return;
                    }
                }
                // The reader ended: the server exited.
                this.update(cx, |l, cx| {
                    if let Some(s) = l.servers.get_mut(&key) {
                        s.client = None;
                        s.pending = Pending::default(); // waiting callers see a cancel
                        s.progress.clear();
                        // Once, in the status bar; it is not started again.
                        s.status = if s.ready {
                            "exited".into()
                        } else {
                            "exited at start (is it installed?)".into()
                        };
                        crate::console::log(format!("LSP {}", s.status()));
                    }
                    l.notify_docs(&key, cx);
                })
                .ok();
            })
            .detach();
        }
        self.servers.insert(key, s);
    }

    fn on_message(&mut self, key: &Key, msg: Value, cx: &mut Context<Self>) {
        let Some(s) = self.servers.get_mut(key) else {
            return;
        };
        let method = msg.get("method").and_then(Value::as_str);
        match (msg.get("id"), method) {
            // A request from the server: always answer, or some servers wait for ever.
            (Some(_), Some(_)) => {
                if let Some(c) = &s.client {
                    c.send(Out::Json(reply(&msg))); // answers skip the queue
                }
            }
            (Some(id), None) => {
                let Some(id) = id.as_i64() else { return };
                let docs = &self.docs;
                let current = |r: &Req| match r {
                    Req::Ask(doc, _) => docs.get(doc).map_or(-1, |d| d.version),
                    _ => 0,
                };
                let result = msg.get("result").cloned().unwrap_or(Value::Null);
                match s.pending.resolve(id, current) {
                    Some(Req::Init) => {
                        s.ready = true;
                        s.status = "ready".into();
                        crate::console::log(format!("LSP {}", s.status()));
                        if let Some(c) = &s.client {
                            c.send(Out::Json(notification("initialized", json!({}))));
                            s.queue.drain(..).for_each(|o| c.send(o));
                        }
                        self.notify_docs(key, cx);
                    }
                    Some(Req::Ask(_, tx)) => {
                        let _ = tx.send(result);
                    }
                    Some(Req::Shutdown) | None => {}
                }
            }
            (None, Some("textDocument/publishDiagnostics")) => {
                let Some((uri, version, diags)) = parse_diagnostics(&msg["params"]) else {
                    return;
                };
                let Some(path) = uri_to_path(&uri) else {
                    return;
                };
                let n = norm(&path);
                s.diags.insert(n.clone(), diags.clone());
                for d in self.docs.values() {
                    let stale = version.is_some_and(|v| v < d.version as i64);
                    if d.key == *key && norm(&d.path) == n && !stale {
                        let diags = diags.clone();
                        d.editor
                            .update(cx, |ed, cx| {
                                ed.lsp.set_diags(diags);
                                cx.notify();
                            })
                            .ok();
                    }
                }
            }
            (None, Some("window/logMessage" | "window/showMessage")) => {
                let text = msg["params"]["message"].as_str().unwrap_or_default();
                crate::console::log(format!("LSP {}: {text}", s.name));
            }
            (None, Some("$/progress")) => {
                let p = &msg["params"];
                let token = p["token"].to_string();
                let v = &p["value"];
                let before = s.status();
                match v["kind"].as_str() {
                    Some("begin") => {
                        let title = v["title"].as_str().unwrap_or("working").to_string();
                        s.progress.push((token, title));
                    }
                    Some("end") => s.progress.retain(|(t, _)| *t != token),
                    _ => {}
                }
                if s.status() != before {
                    self.notify_docs(key, cx);
                }
            }
            _ => {}
        }
    }

    /// Redraw the editors of `key`'s files (their status bar).
    fn notify_docs(&self, key: &Key, cx: &mut Context<Self>) {
        for d in self.docs.values().filter(|d| d.key == *key) {
            d.editor.update(cx, |_, cx| cx.notify()).ok();
        }
    }

    fn ask(
        &mut self,
        id: EntityId,
        rope: &Rope,
        version: u64,
        at: usize,
        method: &str,
    ) -> Option<oneshot::Receiver<Value>> {
        let d = self.docs.get_mut(&id)?;
        let s = self.servers.get_mut(&d.key)?;
        // Not before initialize is answered: F12 then falls back instead of waiting.
        if !s.ready || s.client.is_none() {
            return None;
        }
        // The server must have the text the position is in.
        if d.buffer_version != version {
            d.buffer_version = version;
            d.version += 1;
            s.send(Out::Text {
                uri: d.uri.clone(),
                lang: None,
                version: d.version,
                rope: rope.clone(),
            });
        }
        let (line, character) = to_lsp(rope, at);
        let mut params = json!({"textDocument": {"uri": d.uri},
            "position": {"line": line, "character": character}});
        if method == "textDocument/completion" {
            params["context"] = json!({"triggerKind": 1});
        }
        let (tx, rx) = oneshot::channel();
        let rid = s.next_id;
        s.next_id += 1;
        s.pending.insert(rid, d.version, Req::Ask(id, tx));
        s.send(Out::Json(request(rid, method, params)));
        Some(rx)
    }

    /// Quitting: ask every server to stop, give them a moment, then kill what is left.
    fn quit(&mut self) {
        let live: Vec<&mut Server> = self
            .servers
            .values_mut()
            .filter(|s| s.client.is_some())
            .collect();
        for s in live {
            let id = s.next_id;
            s.next_id += 1;
            s.pending.insert(id, 0, Req::Shutdown);
            if let Some(c) = &s.client {
                c.send(Out::Json(request(id, "shutdown", Value::Null)));
                c.send(Out::Json(notification("exit", Value::Null)));
            }
        }
        let t0 = std::time::Instant::now();
        let clients = || self.servers.values().filter_map(|s| s.client.as_ref());
        while clients().any(Client::running) && t0.elapsed() < std::time::Duration::from_millis(500)
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        clients().filter(|c| c.running()).for_each(Client::kill);
    }
}

// ---- Editor commands ----

/// LSP: Hover: the server's hover text for the caret, in a popup.
pub fn hover(ed: &mut Editor, cx: &mut Context<Editor>) {
    let b = ed.buffer();
    let (head, version) = (b.sel.head, b.version());
    let rope = b.rope().clone();
    let id = cx.entity_id();
    let Some(rx) = ask(id, &rope, version, head, "textDocument/hover", cx) else {
        return ed.set_status("No language server ready for this file".into(), cx);
    };
    cx.spawn(async move |this, cx| {
        let text = rx.await.ok().and_then(|v| hover_text(&v));
        this.update(cx, |ed, cx| {
            let b = ed.buffer();
            if (b.sel.head, b.version()) != (head, version) {
                return; // moved on: drop it
            }
            match text {
                Some(t) => {
                    ed.lsp.hover = Some((t, head, version));
                    cx.notify();
                }
                None => ed.set_status("No hover information".into(), cx),
            }
        })
        .ok();
    })
    .detach();
}

/// F8 / Shift+F8: the caret to the next (previous) diagnostic.
pub fn step_diagnostic(ed: &mut Editor, forward: bool, cx: &mut Context<Editor>) {
    let b = ed.buffer();
    match step(&ed.lsp.diags, b.rope(), b.sel.head, forward) {
        Some(at) => ed.jump(cx, |b| b.set_selection(crate::buffer::Selection::caret(at))),
        None => ed.set_status("No diagnostics".into(), cx),
    }
}

/// The hover popup's text while the caret and text are as they were when it was asked.
pub fn shown_hover(ed: &Editor) -> Option<&str> {
    let (text, head, version) = ed.lsp.hover.as_ref()?;
    let b = ed.buffer();
    ((b.sel.head, b.version()) == (*head, *version)).then_some(text.as_str())
}

/// The status-bar message of the diagnostic under the caret.
pub fn caret_message(ed: &Editor) -> Option<String> {
    let b = ed.buffer();
    let d = ed.lsp.caret_diag(b)?;
    let first = d.message.lines().next().unwrap_or("");
    Some(format!("{}: {first}", severity_name(d.severity)))
}

pub fn severity_name(s: u8) -> &'static str {
    match s {
        1 => "error",
        2 => "warning",
        3 => "info",
        _ => "hint",
    }
}

/// Underline/gutter colour: red errors, yellow warnings, grey for the rest.
pub fn severity_color(s: u8) -> u32 {
    match s {
        1 => 0xe05252,
        2 => 0xe5c07b,
        _ => 0x6b6f76,
    }
}

/// The editor's diagnostics as a Goto Symbol list: "line: error: message".
pub fn diagnostics_list(ed: &Editor) -> Vec<crate::symbols::Symbol> {
    ed.lsp
        .diags
        .iter()
        .map(|d| crate::symbols::Symbol {
            line: d.start.0 as usize,
            name: format!(
                "{}: {}: {}",
                d.start.0 + 1,
                severity_name(d.severity),
                d.message.lines().next().unwrap_or("")
            ),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framer_reads_joined_and_split_messages() {
        let a = json!({"id": 1, "result": "é😀"});
        let b = json!({"method": "x"});
        let mut bytes = frame(&a);
        bytes.extend(frame(&b));
        // Joined: both from one push.
        let mut f = Framer::default();
        f.push(&bytes);
        assert_eq!(f.next(), Some(a.clone()));
        assert_eq!(f.next(), Some(b.clone()));
        assert_eq!(f.next(), None);
        // Split at every byte: inside the header and inside multi-byte chars.
        let mut f = Framer::default();
        let mut got = vec![];
        for byte in &bytes {
            f.push(std::slice::from_ref(byte));
            got.extend(f.next());
        }
        assert_eq!(got, vec![a, b]);
    }

    #[test]
    fn framer_skips_bad_bodies_and_other_headers() {
        let mut f = Framer::default();
        f.push(b"Content-Length: 3\r\n\r\nxyzContent-Type: x\r\ncontent-length: 2\r\n\r\n{}");
        assert_eq!(f.next(), Some(json!({})));
        assert_eq!(f.next(), None);
    }

    #[test]
    fn positions_count_utf16_and_clamp() {
        let r = Rope::from_str("a😀b\nxé\n");
        assert_eq!(to_lsp(&r, 0), (0, 0));
        assert_eq!(to_lsp(&r, 2), (0, 3)); // after the emoji: 2 code units
        assert_eq!(to_lsp(&r, 3), (0, 4));
        assert_eq!(to_lsp(&r, 6), (1, 2));
        assert_eq!(to_lsp(&r, 7), (2, 0));
        assert_eq!(from_lsp(&r, (0, 3)), 2);
        assert_eq!(from_lsp(&r, (1, 1)), 5);
        // Inside a surrogate pair: the char start. Past the line end: the line end.
        assert_eq!(from_lsp(&r, (0, 2)), 1);
        assert_eq!(from_lsp(&r, (1, 99)), 6);
        assert_eq!(from_lsp(&r, (99, 0)), 7);
        for at in 0..=r.len_chars() {
            assert_eq!(from_lsp(&r, to_lsp(&r, at)), at);
        }
    }

    #[test]
    fn uris_round_trip_windows_and_unix_paths() {
        if cfg!(windows) {
            let p = Path::new(r"C:\Users\a b\x#.rs");
            let u = path_to_uri(p);
            assert_eq!(u, "file:///C:/Users/a%20b/x%23.rs");
            assert_eq!(uri_to_path(&u).unwrap(), p);
            // rust-analyzer's spelling: lower-case drive, escaped colon.
            assert_eq!(
                uri_to_path("file:///c%3A/Users/x.rs").unwrap(),
                Path::new(r"c:\Users\x.rs")
            );
        } else {
            let p = Path::new("/home/a b/é.rs");
            assert_eq!(uri_to_path(&path_to_uri(p)).unwrap(), p);
        }
        assert_eq!(uri_to_path("http://x"), None);
    }

    fn diag(s: (u32, u32), e: (u32, u32), severity: u8) -> Diag {
        Diag {
            start: s,
            end: e,
            severity,
            message: format!("m{severity}"),
        }
    }

    #[test]
    fn diagnostics_parse_and_map_to_char_ranges() {
        let params = json!({"uri": "file:///x.rs", "version": 3, "diagnostics": [
            {"range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 2}},
             "severity": 2, "message": "w"},
            {"range": {"start": {"line": 0, "character": 1}, "end": {"line": 0, "character": 3}},
             "message": "no severity"},
        ]});
        let (uri, version, d) = parse_diagnostics(&params).unwrap();
        assert_eq!((uri.as_str(), version), ("file:///x.rs", Some(3)));
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].start, (0, 1)); // sorted by position
        assert_eq!(d[0].severity, 1); // missing severity counts as an error
        assert_eq!((d[1].severity, d[1].message.as_str()), (2, "w"));
        let r = Rope::from_str("é😀z\nab\n");
        assert_eq!(d[0].range(&r), 1..2); // UTF-16 1..3 is the emoji
        assert_eq!(d[1].range(&r), 4..6);
        // Stale ranges past the text clamp; a reversed range becomes empty.
        assert_eq!(diag((9, 0), (9, 5), 1).range(&r), 7..7);
        assert_eq!(diag((1, 2), (1, 0), 1).range(&r), 6..6);
    }

    #[test]
    fn may_touch_keeps_every_diagnostic_drawn_on_the_lines() {
        let r = Rope::from_str("ab\ncd\n\nef");
        let lines = LspLines::new(&r);
        let n = r.len_lines();
        for d in (0..6).flat_map(|s| (0..6).map(move |e| diag((s, 1), (e, 0), 1))) {
            let m = d.range_in(&lines);
            let m = m.start..m.end.max(m.start + 1);
            for l in 0..n {
                // A row draws the mark's chars inside the line, as prepaint does.
                let (ls, le) = (r.line_to_char(l), r.line_to_char(l) + r.line(l).len_chars());
                let le = if l + 1 < n { le - 1 } else { le };
                let drawn = m.start.max(ls) < m.end.min(le);
                let caret = (ls..=le).any(|at| m.contains(&at) || m.start == at);
                if drawn || caret {
                    assert!(lines.may_touch(&d, &(l..=l)), "{d:?} on line {l}");
                }
            }
        }
    }

    #[test]
    fn diagnostic_at_caret_and_stepping() {
        let r = Rope::from_str("0123456789\nabcdef\n");
        let d = vec![
            diag((0, 2), (0, 5), 2),
            diag((0, 4), (0, 6), 1),
            diag((1, 1), (1, 1), 2),
        ];
        assert_eq!(diag_at(&d, &LspLines::new(&r), 4).unwrap().severity, 1); // errors win
        assert_eq!(diag_at(&d, &LspLines::new(&r), 2).unwrap().severity, 2);
        assert!(diag_at(&d, &LspLines::new(&r), 7).is_none());
        assert_eq!(diag_at(&d, &LspLines::new(&r), 12).unwrap().start, (1, 1)); // zero-width: at its start
        assert_eq!(step(&d, &r, 0, true), Some(2));
        assert_eq!(step(&d, &r, 2, true), Some(4));
        assert_eq!(step(&d, &r, 4, true), Some(12));
        assert_eq!(step(&d, &r, 12, true), Some(2)); // wraps
        assert_eq!(step(&d, &r, 4, false), Some(2));
        assert_eq!(step(&d, &r, 2, false), Some(12)); // wraps
        assert_eq!(step(&[], &r, 0, true), None);
    }

    #[test]
    fn hover_text_takes_every_shape_and_strips_fences() {
        let md = json!({"contents": {"kind": "markdown",
            "value": "```rust\nfn f() -> u8\n```\n\n---\nDoc *text*."}});
        assert_eq!(hover_text(&md).unwrap(), "fn f() -> u8\n\n---\nDoc *text*.");
        let ms = json!({"contents": [{"language": "rust", "value": "x: u8"}, "plain"]});
        assert_eq!(hover_text(&ms).unwrap(), "x: u8\n\nplain");
        assert_eq!(hover_text(&json!({"contents": "s"})).unwrap(), "s");
        assert_eq!(hover_text(&json!({"contents": ""})), None);
        assert_eq!(hover_text(&Value::Null), None);
    }

    #[test]
    fn first_location_reads_locations_and_links() {
        let range =
            json!({"start": {"line": 4, "character": 2}, "end": {"line": 4, "character": 3}});
        let (uri, p) = if cfg!(windows) {
            ("file:///C:/a.rs", PathBuf::from(r"C:\a.rs"))
        } else {
            ("file:///a.rs", PathBuf::from("/a.rs"))
        };
        let loc = json!({"uri": uri, "range": range});
        assert_eq!(first_location(&loc), Some((p.clone(), (4, 2))));
        assert_eq!(first_location(&json!([loc])), Some((p.clone(), (4, 2))));
        let link = json!([{"targetUri": uri, "targetRange": range,
            "targetSelectionRange": {"start": {"line": 5, "character": 1}, "end": {"line": 5, "character": 1}}}]);
        assert_eq!(first_location(&link), Some((p, (5, 1))));
        assert_eq!(first_location(&json!([])), None);
        assert_eq!(first_location(&Value::Null), None);
    }

    #[test]
    fn completion_answers_become_popup_words() {
        let items = json!([
            {"label": "push(…)", "textEdit": {"newText": "push", "range": {}}},
            {"label": "Pop", "insertText": "pop_front"},
            {"label": "len"},
            {"label": "push", "insertText": "push"},
        ]);
        assert_eq!(completion_words(&items, "p"), ["push", "pop_front"]);
        let list = json!({"isIncomplete": true, "items": [{"label": "PartialEq"}]});
        assert_eq!(completion_words(&list, "pa"), ["PartialEq"]);
        assert!(completion_words(&Value::Null, "p").is_empty());
        let w = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            merge_words(w(&["push", "pop"]), w(&["pos", "push", "pa"]), 4),
            ["push", "pop", "pos", "pa"]
        );
        assert_eq!(merge_words(w(&["a", "b"]), w(&["c"]), 1), ["a"]);
    }

    #[test]
    fn stale_answers_are_dropped_by_version() {
        let mut p = Pending::default();
        p.insert(1, 3, "hover");
        p.insert(2, 3, "definition");
        assert_eq!(p.resolve(1, |_| 4), None); // the text changed since
        assert_eq!(p.resolve(2, |_| 3), Some("definition"));
        assert_eq!(p.resolve(2, |_| 3), None); // answered once
        assert_eq!(p.resolve(9, |_| 3), None);
    }

    /// Starts rust-analyzer on a scratch cargo project and waits for its type-mismatch error.
    /// `cargo test -- --ignored lsp::` (needs rust-analyzer on PATH; can take a minute or two).
    #[test]
    #[ignore]
    fn rust_analyzer_reports_a_type_error() {
        use std::time::{Duration, Instant};
        let root = std::env::temp_dir().join(format!("kiln-lsp-it-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"lspit\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        let text = "fn main() {\n    let x: u8 = \"s\";\n    let _ = x;\n}\n";
        let file = root.join("src").join("main.rs");
        std::fs::write(&file, text).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let cmd = vec!["rust-analyzer".to_string()];
        let client = Client::spawn(&cmd, &root, move |v| {
            let _ = tx.send(v);
        })
        .expect("rust-analyzer on PATH");
        let uri = path_to_uri(&file);
        let params = json!({"processId": std::process::id(), "rootUri": path_to_uri(&root),
            "workspaceFolders": [{"uri": path_to_uri(&root), "name": "lspit"}],
            "capabilities": {"window": {"workDoneProgress": true}}});
        client.send(Out::Json(request(0, "initialize", params)));
        let t0 = Instant::now();
        let mut found = None;
        while found.is_none() && t0.elapsed() < Duration::from_secs(240) {
            let msg = match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(msg) => msg,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => panic!("rust-analyzer exited (only the rustup proxy installed?)"),
            };
            match (msg.get("id"), msg["method"].as_str()) {
                (Some(_), Some(_)) => client.send(Out::Json(reply(&msg))),
                (Some(_), None) => {
                    client.send(Out::Json(notification("initialized", json!({}))));
                    client.send(Out::Text {
                        uri: uri.clone(),
                        lang: Some("rust".into()),
                        version: 1,
                        rope: Rope::from_str(text),
                    });
                    // The type error comes from cargo check, which runs on save.
                    let saved = json!({"textDocument": {"uri": uri}});
                    client.send(Out::Json(notification("textDocument/didSave", saved)));
                }
                (None, Some("textDocument/publishDiagnostics")) => {
                    let (u, _, d) = parse_diagnostics(&msg["params"]).unwrap();
                    if uri_to_path(&u).map(|p| norm(&p)) == Some(norm(&file)) {
                        found = d.into_iter().find(|d| d.severity == 1);
                    }
                }
                _ => {}
            }
        }
        drop(client); // kills it
        let _ = std::fs::remove_dir_all(&root);
        let d = found.expect("an error diagnostic within 4 minutes");
        eprintln!("{:?} after {:?}", d, t0.elapsed());
        assert_eq!(d.start.0, 1);
    }

    #[test]
    fn replies_to_server_requests() {
        let cfg = json!({"id": 7, "method": "workspace/configuration",
            "params": {"items": [{}, {}]}});
        assert_eq!(
            reply(&cfg),
            json!({"jsonrpc": "2.0", "id": 7, "result": [null, null]})
        );
        let create = json!({"id": "t", "method": "window/workDoneProgress/create"});
        assert_eq!(reply(&create)["result"], Value::Null);
        let other = json!({"id": 1, "method": "x/unknown"});
        assert_eq!(reply(&other)["error"]["code"], -32601);
    }

    /// A stand-in language server: canned answers, a diagnostic per didOpen, a check that it got
    /// its configuration request answered.
    const FAKE_SERVER: &str = r#"
import sys, json
inp, out = sys.stdin.buffer, sys.stdout.buffer
def send(m):
    b = json.dumps(m).encode("utf-8")
    out.write(b"Content-Length: %d\r\n\r\n" % len(b) + b)
    out.flush()
def read():
    n = None
    while True:
        line = inp.readline()
        if not line:
            sys.exit(0)
        line = line.strip()
        if not line:
            break
        k, v = line.split(b":", 1)
        if k.lower() == b"content-length":
            n = int(v)
    return json.loads(inp.read(n))
uri = None
while True:
    m = read()
    meth, mid = m.get("method"), m.get("id")
    if meth == "initialize":
        send({"jsonrpc": "2.0", "id": "c1", "method": "workspace/configuration",
              "params": {"items": [{"section": "x"}]}})
        send({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {"hoverProvider": True}}})
    elif mid == "c1":
        send({"jsonrpc": "2.0", "method": "test/configReply", "params": m.get("result")})
    elif meth == "textDocument/didOpen":
        d = m["params"]["textDocument"]
        uri = d["uri"]
        rng = {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 6}}
        send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {
            "uri": uri, "version": d["version"],
            "diagnostics": [{"range": rng, "severity": 1, "message": "mismatched types \u00e9"}]}})
    elif meth == "textDocument/didChange":
        t = m["params"]["contentChanges"][0]["text"]
        send({"jsonrpc": "2.0", "method": "test/changed",
              "params": {"version": m["params"]["textDocument"]["version"], "text": t}})
    elif meth == "textDocument/hover":
        p = m["params"]["position"]
        send({"jsonrpc": "2.0", "id": mid, "result": {"contents": {"kind": "markdown",
              "value": "```rust\nlet x: u8\n```\nat %d:%d" % (p["line"], p["character"])}}})
    elif meth == "textDocument/definition":
        send({"jsonrpc": "2.0", "id": mid, "result": [{"uri": uri, "range": {
              "start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 7}}}]})
    elif meth == "shutdown":
        send({"jsonrpc": "2.0", "id": mid, "result": None})
    elif meth == "exit":
        sys.exit(0)
"#;

    /// The client against FAKE_SERVER over real pipes: `cargo test -- --ignored lsp::` (needs
    /// `python` on PATH).
    #[test]
    #[ignore]
    fn talks_to_a_fake_server_over_stdio() {
        use std::sync::mpsc::RecvTimeoutError;
        use std::time::Duration;
        let dir = std::env::temp_dir().join(format!("kiln-fake-lsp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fake.py"), FAKE_SERVER).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let cmd = ["python", "-u", "fake.py"].map(String::from);
        let client = Client::spawn(&cmd, &dir, move |v| {
            let _ = tx.send(v);
        })
        .expect("python on PATH");
        let next = || match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(m) => m,
            Err(RecvTimeoutError::Timeout) => panic!("no answer from the fake server"),
            Err(e) => panic!("fake server gone: {e}"),
        };
        client.send(Out::Json(request(0, "initialize", json!({}))));
        let m = next(); // its own request comes first; answer it as the manager does
        assert_eq!(m["method"], "workspace/configuration");
        client.send(Out::Json(reply(&m)));
        assert_eq!(next()["id"], 0);
        assert_eq!(
            next(),
            json!({"jsonrpc": "2.0", "method": "test/configReply",
            "params": [null]})
        );
        client.send(Out::Json(notification("initialized", json!({}))));
        // Non-ASCII both ways: the frame length is in bytes.
        let file = dir.join("main.rs");
        let uri = path_to_uri(&file);
        let rope = Rope::from_str("fn main() {\n    é😀 = 1;\n}\n");
        client.send(Out::Text {
            uri: uri.clone(),
            lang: Some("rust".into()),
            version: 1,
            rope: rope.clone(),
        });
        let (u, version, diags) = parse_diagnostics(&next()["params"]).unwrap();
        assert_eq!((uri_to_path(&u).unwrap(), version), (file.clone(), Some(1)));
        assert_eq!(diags[0].message, "mismatched types é");
        assert_eq!(diags[0].range(&rope), 16..17); // UTF-16 4..6 is the emoji
        let edited = Rope::from_str("fn main() {}\n");
        client.send(Out::Text {
            uri: uri.clone(),
            lang: None,
            version: 2,
            rope: edited.clone(),
        });
        assert_eq!(
            next()["params"],
            json!({"version": 2, "text": "fn main() {}\n"})
        );
        let at = |c| json!({"textDocument": {"uri": uri}, "position": {"line": 0, "character": c}});
        client.send(Out::Json(request(5, "textDocument/hover", at(4))));
        let m = next();
        assert_eq!(m["id"], 5);
        assert_eq!(hover_text(&m["result"]).unwrap(), "let x: u8\nat 0:4");
        client.send(Out::Json(request(6, "textDocument/definition", at(4))));
        let m = next();
        assert_eq!(first_location(&m["result"]), Some((file, (0, 3))));
        client.send(Out::Json(request(7, "shutdown", Value::Null)));
        assert_eq!(next()["id"], 7);
        client.send(Out::Json(notification("exit", Value::Null)));
        let t0 = std::time::Instant::now();
        while client.running() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!client.running(), "exit ends the server");
        drop(client);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- review6: failing tests ----

    #[test]
    fn review6_framer_resyncs_after_an_absurd_content_length() {
        // A bogus huge length makes `next` wait for ever while `buf` grows with every later
        // message: the server goes silent and memory is unbounded.
        let mut f = Framer::default();
        f.push(b"Content-Length: 99999999999\r\n\r\n");
        f.push(&frame(&json!({"a": 1})));
        assert_eq!(f.next(), Some(json!({"a": 1})));
    }

    #[test]
    fn review6_framer_content_length_overflow_does_not_panic() {
        // start + len overflows (debug: panic on the reader thread; release: wraps).
        let mut f = Framer::default();
        f.push(b"Content-Length: 18446744073709551615\r\n\r\n{}");
        f.push(&frame(&json!({"a": 1})));
        assert_eq!(f.next(), Some(json!({"a": 1})));
    }

    #[cfg(windows)]
    #[test]
    fn review6_unc_paths_round_trip() {
        for (p, u) in [
            (r"\\server\share\a b.rs", "file://server/share/a%20b.rs"),
            (r"\\?\UNC\server\share\a.rs", "file://server/share/a.rs"),
            (r"\\?\C:\x\a.rs", "file:///C:/x/a.rs"),
        ] {
            assert_eq!(path_to_uri(Path::new(p)), u);
        }
        let unc = Some(PathBuf::from(r"\\server\share\a b.rs"));
        assert_eq!(uri_to_path("file://server/share/a%20b.rs"), unc);
        assert_eq!(uri_to_path("file:////server/share/a%20b.rs"), unc);
    }

    #[test]
    fn review6_framer_drops_endless_header_garbage() {
        let mut f = Framer::default();
        for _ in 0..1000 {
            f.push(&[b'x'; 1000]);
            assert_eq!(f.next(), None);
        }
        assert!(f.buf.len() <= MAX_HEADER + 1000);
        f.push(&frame(&json!({"a": 1})));
        assert_eq!(f.next(), Some(json!({"a": 1})));
    }

    #[test]
    fn review6_lsp_positions_after_a_form_feed_round_trip() {
        let r = Rope::from_str("a\x0cb\r\nx\ry\u{2028}z\n");
        assert_eq!(to_lsp(&r, 7), (2, 0));
        assert_eq!(to_lsp(&r, 9), (2, 2));
        assert_eq!(from_lsp(&r, (0, 99)), 3);
        for at in 0..=r.len_chars() {
            if r.get_char(at.wrapping_sub(1)) == Some('\r') && r.get_char(at) == Some('\n') {
                continue; // inside a \r\n
            }
            assert_eq!(from_lsp(&r, to_lsp(&r, at)), at, "at {at}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn review6_unc_and_localhost_uris() {
        // RFC 8089 forms servers send: the authority is the UNC host / localhost.
        assert_eq!(
            uri_to_path("file://server/share/a.rs"),
            Some(PathBuf::from(r"\\server\share\a.rs"))
        );
        assert_eq!(
            uri_to_path("file://localhost/C:/x/a.rs"),
            Some(PathBuf::from(r"C:\x\a.rs"))
        );
    }

    #[test]
    fn review6_lsp_lines_break_only_at_newlines() {
        // LSP lines end at \n, \r\n, \r only; ropey also breaks at form feed, U+2028 etc., so
        // every position after one is a line off (diagnostics, hover, F12, completion).
        let rope = Rope::from_str("a\x0cb\nerr\n");
        assert_eq!(from_lsp(&rope, (1, 0)), 4);
        assert_eq!(to_lsp(&rope, 4), (1, 0));
        let rope = Rope::from_str("a\u{2028}b\nerr\n");
        assert_eq!(from_lsp(&rope, (1, 0)), 4);
    }

    /// Review 8: `View::lines` keyed by (version, first chunk address, length) must never hand
    /// back another text's line starts: random edits, undo/redo back to equal texts, and a
    /// reload (its version restarts at 0) of the same length, against a fresh scan each time.
    #[test]
    #[allow(clippy::single_range_in_vec_init)] // one selection
    fn review8_view_lines_cache_never_stale() {
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut rnd = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n.max(1) as u64) as usize
        };
        let path =
            std::env::temp_dir().join(format!("kiln-review8-lines-{}.txt", std::process::id()));
        let body = "ab\u{2028}cd\nef\u{c}gh\n".repeat(400);
        std::fs::write(&path, &body).unwrap();
        let mut b = crate::buffer::Buffer::open(&path).unwrap();
        let mut v = View::default();
        v.set_diags(vec![diag((0, 0), (0, 1), 1)]);
        let pieces = ["\u{2028}", "x", "\n", "\u{b}", ""];
        let mut reloads = 0;
        for round in 0..600 {
            if round % 40 == 20 {
                // Same length, breaks moved; the version restarts at 0.
                let t = b
                    .rope()
                    .to_string()
                    .replacen('\u{2028}', "\n", 1)
                    .replacen('\n', "\u{2028}", 2);
                std::fs::write(&path, t).unwrap();
                b.reload().unwrap();
                reloads += 1;
            }
            match rnd(8) {
                0 => b.undo(),
                1 => b.redo(),
                _ => {
                    let len = b.len_chars();
                    let a = rnd(len + 1);
                    let e = (a + rnd(3)).min(len);
                    b.select_ranges(&[a..e]);
                    b.type_text(pieces[rnd(pieces.len())]);
                }
            }
            let got = v.lines(&b).starts.clone();
            let want = LspLines::new(b.rope()).starts;
            assert_eq!(got.as_deref(), want.as_deref(), "round {round}");
        }
        assert!(reloads > 0);
        // Directed: a table cached at version v, then a reload of a same-length text and v
        // edits that net to no change in length, which brings the version back to v.
        std::fs::write(&path, "a\u{2028}b\nc\n").unwrap();
        b.reload().unwrap();
        for _ in 0..3 {
            b.select_ranges(&[0..0]);
            b.type_text("z");
        }
        let v3 = b.version();
        let first = v.lines(&b).starts.clone();
        assert_eq!(first.as_deref(), LspLines::new(b.rope()).starts.as_deref());
        std::fs::write(&path, "a\nb\u{2028}c\n").unwrap();
        b.reload().unwrap();
        b.select_ranges(&[0..0]);
        b.type_text("zz");
        b.select_ranges(&[0..1]);
        b.type_text("");
        b.select_ranges(&[0..0]);
        b.type_text("q");
        assert_eq!(b.version(), v3);
        let got = v.lines(&b).starts.clone();
        assert_eq!(got.as_deref(), LspLines::new(b.rope()).starts.as_deref());
        std::fs::remove_file(&path).ok();
    }
}
