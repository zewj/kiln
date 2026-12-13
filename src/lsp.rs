//! Language Server Protocol client, like Sublime's LSP package: one server process per
//! (command, root folder), started on the first file of its language. JSON-RPC over stdio with
//! `Content-Length` framing; reading and writing run on their own threads.

use ropey::Rope;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
};

// ---- Framing ----

/// `msg` as one framed message.
pub fn frame(msg: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(msg).unwrap_or_default();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend(body);
    out
}

/// Splits a byte stream into messages; bytes may arrive cut anywhere.
#[derive(Default)]
pub struct Framer {
    buf: Vec<u8>,
}

impl Framer {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole message, if one has arrived. A body that is not JSON is skipped.
    pub fn next(&mut self) -> Option<Value> {
        loop {
            let end = self.buf.windows(4).position(|w| w == b"\r\n\r\n")?;
            let head = String::from_utf8_lossy(&self.buf[..end]);
            let len = head.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())?
            });
            let start = end + 4;
            let Some(len) = len else {
                self.buf.drain(..start); // no length: drop the header and resync
                continue;
            };
            if self.buf.len() < start + len {
                return None;
            }
            let body: Vec<u8> = self.buf.drain(..start + len).skip(start).collect();
            if let Ok(v) = serde_json::from_slice(&body) {
                return Some(v);
            }
        }
    }
}

// ---- Positions: LSP counts UTF-16 code units per line ----

/// (line, UTF-16 column) of char offset `at`.
pub fn to_lsp(rope: &Rope, at: usize) -> (u32, u32) {
    let at = at.min(rope.len_chars());
    let line = rope.char_to_line(at);
    let col = rope.char_to_utf16_cu(at) - rope.char_to_utf16_cu(rope.line_to_char(line));
    (line as u32, col as u32)
}

/// Char offset of an LSP position, clamped into the text (answers can be for an older text).
pub fn from_lsp(rope: &Rope, (line, col): (u32, u32)) -> usize {
    let line = line as usize;
    if line >= rope.len_lines() {
        return rope.len_chars();
    }
    let start = rope.line_to_char(line);
    let end = if line + 1 < rope.len_lines() {
        rope.line_to_char(line + 1) - 1 // before the newline
    } else {
        rope.len_chars()
    };
    let base = rope.char_to_utf16_cu(start);
    let max = rope.char_to_utf16_cu(end) - base;
    // utf16_cu_to_char rounds a position inside a surrogate pair down to its char.
    rope.utf16_cu_to_char(base + (col as usize).min(max))
}

// ---- URIs ----

pub fn path_to_uri(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s);
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        out.push('/');
    }
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' | b':' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut raw = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = rest.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok());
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
    let s = String::from_utf8(raw).ok()?;
    if cfg!(windows) {
        // "/C:/x" -> "C:\x"
        let s = s.strip_prefix('/').filter(|t| t.get(1..2) == Some(":")).unwrap_or(&s);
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
    pub fn range(&self, rope: &Rope) -> Range<usize> {
        let s = from_lsp(rope, self.start);
    s..from_lsp(rope, self.end).max(s)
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
pub fn diag_at<'a>(diags: &'a [Diag], rope: &Rope, at: usize) -> Option<&'a Diag> {
    diags
        .iter()
        .filter(|d| {
            let r = d.range(rope);
            r.contains(&at) || r.start == at
        })
        .min_by_key(|d| d.severity)
}

/// Start of the next (or previous) diagnostic from `at`, wrapping around.
pub fn step(diags: &[Diag], rope: &Rope, at: usize, forward: bool) -> Option<usize> {
    let starts: Vec<usize> = diags.iter().map(|d| d.range(rope).start).collect();
    if forward {
        starts.iter().find(|&&s| s > at).or(starts.first()).copied()
    } else {
        starts.iter().rev().find(|&&s| s < at).or(starts.last()).copied()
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
            v => v.get("value").and_then(Value::as_str).unwrap_or("").to_string(),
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

    /// Take request `id`; None if unknown or if the document has moved past its version.
    pub fn resolve(&mut self, id: i64, current: i32) -> Option<T> {
        let (version, t) = self.map.remove(&id)?;
        (version == current).then_some(t)
    }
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
    fn diagnostic_at_caret_and_stepping() {
        let r = Rope::from_str("0123456789\nabcdef\n");
        let d = vec![
            diag((0, 2), (0, 5), 2),
            diag((0, 4), (0, 6), 1),
            diag((1, 1), (1, 1), 2),
        ];
        assert_eq!(diag_at(&d, &r, 4).unwrap().severity, 1); // errors win
        assert_eq!(diag_at(&d, &r, 2).unwrap().severity, 2);
        assert!(diag_at(&d, &r, 7).is_none());
        assert_eq!(diag_at(&d, &r, 12).unwrap().start, (1, 1)); // zero-width: at its start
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
        let range = json!({"start": {"line": 4, "character": 2}, "end": {"line": 4, "character": 3}});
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
    fn stale_answers_are_dropped_by_version() {
        let mut p = Pending::default();
        p.insert(1, 3, "hover");
        p.insert(2, 3, "definition");
        assert_eq!(p.resolve(1, 4), None); // the text changed since
        assert_eq!(p.resolve(2, 3), Some("definition"));
        assert_eq!(p.resolve(2, 3), None); // answered once
        assert_eq!(p.resolve(9, 3), None);
    }
}
