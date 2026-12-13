//! Spell check (F6): which words of a line get checked, a cache of answers per word, and the
//! Windows Spell Checking API (`ISpellChecker`) on a thread of its own. No UI code lives here.
//!
//! Highlight spans carry a style only, no scope, so code files use a per-line heuristic: the
//! text after the line-comment token and the text inside quotes.

use ropey::Rope;
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::{
        LazyLock, Mutex, MutexGuard, PoisonError,
        mpsc::{Receiver, Sender, channel},
    },
};

/// Suggestions shown for a misspelled word.
pub const MAX_SUGGESTIONS: usize = 6;
/// Longer lines are not checked (minified files).
const MAX_LINE_BYTES: usize = crate::highlight::MAX_LINE_BYTES;

/// Replace a misspelled word with a suggestion; `from` must still be at `start..end` (chars).
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = editor, no_json)]
pub struct SpellReplace {
    pub start: usize,
    pub end: usize,
    pub from: String,
    pub to: String,
}

/// Add a word to the user's dictionary.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = editor, no_json)]
pub struct SpellAdd(pub String);

/// Stop flagging a word until kiln restarts.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = editor, no_json)]
pub struct SpellIgnore(pub String);

/// What gets checked in a file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// Plain text and Markdown: every word.
    Prose,
    /// Code: comments after `comment` (None: `//`, `# ` or `-- `) and text in `quotes`.
    Code {
        comment: Option<&'static str>,
        quotes: &'static str,
    },
}

/// The mode for a file highlighted as `syntax` with extension `ext`.
pub fn mode_for(syntax: &str, ext: Option<&str>) -> Mode {
    if syntax == "Plain Text" || syntax.contains("Markdown") {
        return Mode::Prose;
    }
    Mode::Code {
        comment: ext.and_then(crate::comment::line_token),
        // Rust's `'` is mostly lifetimes.
        quotes: if ext == Some("rs") { "\"" } else { "\"'`" },
    }
}

/// Checkable words of `line` (no newline) as (char range in the line, word).
pub fn line_words(line: &str, mode: Mode) -> Vec<(Range<usize>, &str)> {
    let mut bytes = vec![];
    match mode {
        Mode::Prose => words_in(line, 0..line.len(), false, &mut bytes),
        Mode::Code { comment, quotes } => {
            for (r, string) in code_regions(line, comment, quotes) {
                words_in(line, r, string, &mut bytes);
            }
        }
    }
    // Byte ranges ascend: count chars in one pass.
    let (mut at_byte, mut at_char) = (0, 0);
    let mut to_char = |b: usize| {
        at_char += line[at_byte..b].chars().count();
        at_byte = b;
        at_char
    };
    bytes
        .into_iter()
        .map(|r| {
            let s = to_char(r.start);
            (s..to_char(r.end), &line[r])
        })
        .collect()
}

/// Byte ranges of the words in `line[within]` worth checking. In a string (`escapes`), a
/// backslash and the char after it split words.
fn words_in(line: &str, within: Range<usize>, escapes: bool, out: &mut Vec<Range<usize>>) {
    let base = within.start;
    let text = &line[within];
    for chunk in text.split(char::is_whitespace) {
        let start = chunk.as_ptr() as usize - text.as_ptr() as usize;
        // URLs and mail addresses.
        if chunk.contains("://") || chunk.starts_with("www.") || chunk.contains('@') {
            continue;
        }
        let mut escaped = false;
        let mut token: Option<usize> = None;
        let flush = |from: Option<usize>, to: usize, out: &mut Vec<Range<usize>>| {
            if let Some(f) = from {
                let w = &chunk[f..to];
                let lead = w.len() - w.trim_start_matches(APOSTROPHES).len();
                let w = w.trim_matches(APOSTROPHES);
                if !skip(w) {
                    let s = base + start + f + lead;
                    out.push(s..s + w.len());
                }
            }
        };
        for (j, c) in chunk.char_indices() {
            let part = !escaped
                && (c.is_alphanumeric()
                    || crate::commands2::is_mark(c)
                    || c == '_'
                    || APOSTROPHES.contains(&c));
            escaped = escapes && !escaped && c == '\\';
            match (part, token) {
                (true, None) => token = Some(j),
                (false, Some(_)) => flush(token.take(), j, out),
                _ => {}
            }
        }
        flush(token, chunk.len(), out);
    }
}

/// Straight and curly apostrophes: inside a word they belong to it (doesn't).
const APOSTROPHES: [char; 3] = ['\'', '\u{2018}', '\u{2019}'];

/// Words not worth checking: single letters, and ones with digits, ALLCAPS, camelCase or
/// snake_case.
fn skip(w: &str) -> bool {
    let mut chars = w.chars();
    let first_upper = chars.next().is_some_and(char::is_uppercase);
    w.chars().count() < 2
        || w.chars().any(|c| c.is_numeric() || c == '_')
        || (first_upper && w.chars().all(|c| !c.is_lowercase()))
        || chars.any(char::is_uppercase)
}

/// Byte ranges of `line` that are comment text or inside quotes, and whether each is a string.
fn code_regions(line: &str, comment: Option<&str>, quotes: &str) -> Vec<(Range<usize>, bool)> {
    let mut out = vec![];
    let mut i = 0;
    while let Some(c) = line[i..].chars().next() {
        let rest = &line[i..];
        let tok = match comment {
            Some(t) => rest.starts_with(t).then_some(t.len()),
            // Unknown language: `#` and `--` only before a space, so `#[x]` and `i--` aren't.
            None => ["//", "# ", "-- "]
                .iter()
                .find(|t| rest.starts_with(**t) || rest == t.trim_end())
                .map(|t| t.trim_end().len()),
        };
        if let Some(n) = tok {
            out.push((i + n..line.len(), false));
            break;
        }
        if quotes.contains(c)
            && let Some(end) = closing(&rest[1..], c)
        {
            out.push((i + 1..i + 1 + end, true));
            i += end + 2;
            continue;
        }
        i += c.len_utf8();
    }
    out
}

/// Byte offset in `s` of the first `q` not escaped by a backslash.
fn closing(s: &str, q: char) -> Option<usize> {
    let mut escaped = false;
    for (j, c) in s.char_indices() {
        if c == q && !escaped {
            return Some(j);
        }
        escaped = !escaped && c == '\\';
    }
    None
}

/// Checkable words of the whole text as (char range in `rope`, word).
pub fn doc_words(rope: &Rope, mode: Mode) -> Vec<(Range<usize>, String)> {
    let mut out = vec![];
    for (i, line) in rope.lines().enumerate() {
        if line.len_bytes() > MAX_LINE_BYTES {
            continue;
        }
        let text = line.to_string();
        let start = rope.line_to_char(i);
        for (r, w) in line_words(text.trim_end_matches(['\n', '\r']), mode) {
            out.push((start + r.start..start + r.end, w.to_string()));
        }
    }
    out
}

/// The misspelled words of the whole text as (char range, true), for `next_bad`; checks the
/// unknown ones first, so call it off the UI thread.
pub fn doc_misspellings(rope: &Rope, mode: Mode) -> Vec<(Range<usize>, bool)> {
    let words = doc_words(rope, mode);
    let distinct: Vec<&str> = words
        .iter()
        .map(|w| w.1.as_str())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    // Short locks: drawing reads the cache too.
    const CHUNK: usize = 1024;
    let mut unknown = vec![];
    for chunk in distinct.chunks(CHUNK) {
        unknown.extend(cache().unknown(chunk.iter().copied()));
    }
    ask_and_wait(unknown);
    let mut bad = HashSet::new();
    for chunk in distinct.chunks(CHUNK) {
        let c = cache();
        bad.extend(chunk.iter().copied().filter(|w| c.get(w) == Some(false)));
    }
    words
        .iter()
        .filter(|w| bad.contains(w.1.as_str()))
        .map(|w| (w.0.clone(), true))
        .collect()
}

/// The next flagged range after `caret` (or the previous one before it), wrapping around.
/// `words` is ascending; `bad` says which entries are misspelled.
pub fn next_bad(
    words: &[(Range<usize>, bool)],
    caret: usize,
    forward: bool,
) -> Option<Range<usize>> {
    let bad: Vec<&Range<usize>> = words.iter().filter(|w| w.1).map(|w| &w.0).collect();
    let hit = if forward {
        bad.iter().find(|r| r.start > caret).or(bad.first())
    } else {
        bad.iter().rev().find(|r| r.end < caret).or(bad.last())
    };
    hit.map(|r| (*r).clone())
}

/// Answers per word: true when spelled right. Words sent to the checker and not yet answered
/// are `asked`, so a redraw doesn't send them again.
#[derive(Default)]
pub struct Cache {
    answers: HashMap<String, bool>,
    asked: HashSet<String>,
}

impl Cache {
    /// Whether `word` is spelled right, if known.
    pub fn get(&self, word: &str) -> Option<bool> {
        self.answers.get(word).copied()
    }

    /// The words among `words` neither answered nor asked, once each; they count as asked now.
    pub fn unknown<'a>(&mut self, words: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        words
            .into_iter()
            .filter(|w| !self.answers.contains_key(*w) && self.asked.insert(w.to_string()))
            .map(str::to_string)
            .collect()
    }

    pub fn answer(&mut self, word: String, ok: bool) {
        self.asked.remove(&word);
        self.answers.insert(word, ok);
    }

    /// The checker failed: these may be asked again.
    pub fn forget(&mut self, words: &[String]) {
        for w in words {
            self.asked.remove(w);
        }
    }
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

pub fn cache() -> MutexGuard<'static, Cache> {
    CACHE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// For each line in `lines`, the char ranges of its misspelled words, plus the words the cache
/// doesn't know yet (now asked: send them to `ask_and_wait`).
pub fn marks(rope: &Rope, lines: &[usize], mode: Mode) -> (Vec<Vec<Range<usize>>>, Vec<String>) {
    let mut c = cache();
    let mut unknown = vec![];
    let marks = lines
        .iter()
        .map(|&l| {
            let Some(line) = rope.get_line(l).filter(|s| s.len_bytes() <= MAX_LINE_BYTES) else {
                return vec![];
            };
            let text = line.to_string();
            let words = line_words(text.trim_end_matches(['\n', '\r']), mode);
            unknown.extend(c.unknown(words.iter().map(|w| w.1)));
            words
                .into_iter()
                .filter(|w| c.get(w.1) == Some(false))
                .map(|w| w.0)
                .collect()
        })
        .collect();
    (marks, unknown)
}

// ---- The checker thread ----

#[cfg_attr(not(windows), allow(dead_code))]
enum Req {
    /// Check the words and put the answers in the cache, then reply.
    Check(Vec<String>, Sender<()>),
    Suggest(String, Sender<Vec<String>>),
    Add(String),
    Ignore(String),
}

#[cfg(windows)]
static SERVICE: LazyLock<Option<Sender<Req>>> = LazyLock::new(|| {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("spell".into())
        .spawn(move || win::serve(rx))
        .ok()?;
    Some(tx)
});

#[cfg(windows)]
fn service() -> Option<&'static Sender<Req>> {
    SERVICE.as_ref()
}

#[cfg(not(windows))]
fn service() -> Option<&'static Sender<Req>> {
    None
}

/// Whether this system can spell check at all (false off Windows).
pub fn available() -> bool {
    service().is_some()
}

fn send<T>(make: impl FnOnce(Sender<T>) -> Req) -> Option<Receiver<T>> {
    let (tx, rx) = channel();
    service()?.send(make(tx)).ok()?;
    Some(rx)
}

/// Check `words` (from `Cache::unknown`), blocking until the answers are in the cache. False
/// if the checker is missing or failed; the words are forgotten then. Run it off the UI thread.
pub fn ask_and_wait(words: Vec<String>) -> bool {
    if words.is_empty() {
        return true;
    }
    let kept = words.clone();
    let done = send(|tx| Req::Check(words, tx)).is_some_and(|rx| rx.recv().is_ok());
    if !done {
        cache().forget(&kept);
    }
    done
}

/// Up to `MAX_SUGGESTIONS` spellings for `word`, best first; wait on the receiver off the UI
/// thread.
pub fn suggest(word: String) -> Option<Receiver<Vec<String>>> {
    send(|tx| Req::Suggest(word, tx))
}

/// Add `word` to the user's dictionary (kept by Windows across restarts).
pub fn add(word: String) {
    cache().answer(word.clone(), true);
    if let Some(s) = service() {
        s.send(Req::Add(word)).ok();
    }
}

/// Accept `word` for this session.
pub fn ignore(word: String) {
    cache().answer(word.clone(), true);
    if let Some(s) = service() {
        s.send(Req::Ignore(word)).ok();
    }
}

#[cfg(windows)]
mod win {
    use super::{MAX_SUGGESTIONS, Req, cache};
    use std::sync::mpsc::Receiver;
    use windows::{
        Win32::{
            Globalization::{
                GetUserDefaultLocaleName, ISpellChecker, ISpellCheckerFactory, SpellCheckerFactory,
            },
            System::Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree,
            },
        },
        core::{HRESULT, HSTRING, PWSTR},
    };

    const S_OK: HRESULT = HRESULT(0);

    /// A checker for one language. COM must be initialised on the calling thread.
    pub struct Speller(ISpellChecker);

    impl Speller {
        /// None if the language isn't installed or the API is missing.
        pub fn new(lang: &str) -> Option<Self> {
            let lang = HSTRING::from(lang);
            // SAFETY: plain COM calls on a thread that initialised COM.
            unsafe {
                let f: ISpellCheckerFactory =
                    CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_INPROC_SERVER).ok()?;
                if !f.IsSupported(&lang).ok()?.as_bool() {
                    return None;
                }
                f.CreateSpellChecker(&lang).ok().map(Self)
            }
        }

        /// The user's language if Windows can check it, else US English.
        fn for_user() -> Option<Self> {
            let mut buf = [0u16; 85];
            // SAFETY: the buffer is LOCALE_NAME_MAX_LENGTH long.
            let n = unsafe { GetUserDefaultLocaleName(&mut buf) };
            let user = String::from_utf16_lossy(&buf[..(n.max(1) as usize - 1)]);
            Self::new(&user).or_else(|| Self::new("en-US"))
        }

        pub fn is_correct(&self, word: &str) -> bool {
            // SAFETY: COM calls on the thread that made the checker.
            unsafe {
                let Ok(errors) = self.0.Check(&HSTRING::from(word)) else {
                    return true;
                };
                let mut e = None;
                // S_FALSE (also a success code) means no error.
                !(errors.Next(&mut e) == S_OK && e.is_some())
            }
        }

        pub fn suggest(&self, word: &str) -> Vec<String> {
            let mut out = vec![];
            // SAFETY: each returned string is ours to free with CoTaskMemFree.
            unsafe {
                let Ok(list) = self.0.Suggest(&HSTRING::from(word)) else {
                    return out;
                };
                while out.len() < MAX_SUGGESTIONS {
                    let mut s = [PWSTR::null()];
                    let mut n = 0;
                    if list.Next(&mut s, Some(&mut n)) != S_OK || n == 0 {
                        break;
                    }
                    out.push(s[0].to_string().unwrap_or_default());
                    CoTaskMemFree(Some(s[0].0 as *const _));
                }
            }
            out
        }

        fn add(&self, word: &str) {
            // SAFETY: COM call on the thread that made the checker.
            unsafe { self.0.Add(&HSTRING::from(word)).ok() };
        }

        fn ignore(&self, word: &str) {
            // SAFETY: COM call on the thread that made the checker.
            unsafe { self.0.Ignore(&HSTRING::from(word)).ok() };
        }
    }

    /// Initialise COM on this thread.
    pub fn init_com() -> bool {
        // SAFETY: once per thread, before any other COM call on it.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() }
    }

    /// The checker thread: answers requests until every sender is gone. Without a checker it
    /// returns at once, so sends fail and callers see spell check as unavailable.
    pub(super) fn serve(rx: Receiver<Req>) {
        let Some(sp) = init_com().then(Speller::for_user).flatten() else {
            return;
        };
        crate::timings::mark("spell checker ready (COM)");
        for req in rx {
            match req {
                Req::Check(words, done) => {
                    let answers: Vec<(String, bool)> = words
                        .into_iter()
                        .map(|w| {
                            let ok = sp.is_correct(&w);
                            (w, ok)
                        })
                        .collect();
                    let mut c = cache();
                    for (w, ok) in answers {
                        c.answer(w, ok);
                    }
                    drop(c);
                    done.send(()).ok();
                }
                Req::Suggest(word, reply) => {
                    reply.send(sp.suggest(&word)).ok();
                }
                Req::Add(word) => sp.add(&word),
                Req::Ignore(word) => sp.ignore(&word),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: Mode = Mode::Code {
        comment: Some("//"),
        quotes: "\"",
    };

    fn words(line: &str, mode: Mode) -> Vec<&str> {
        line_words(line, mode).into_iter().map(|w| w.1).collect()
    }

    #[test]
    fn prose_checks_every_plain_word() {
        assert_eq!(
            words("Teh quick, brown fox-jumps.", Mode::Prose),
            ["Teh", "quick", "brown", "fox", "jumps"]
        );
    }

    #[test]
    fn skips_digits_caps_camel_snake_and_urls() {
        let line =
            "abc1 HTTP fooBar foo_bar https://exmaple.com/pathh www.exmaple.org me@exmaple.com ok";
        assert_eq!(words(line, Mode::Prose), ["ok"]);
    }

    #[test]
    fn keeps_inner_apostrophes_and_strips_outer_ones() {
        assert_eq!(
            words("doesn't 'hello' it's", Mode::Prose),
            ["doesn't", "hello", "it's"]
        );
    }

    #[test]
    fn escapes_split_words_in_strings_only() {
        assert_eq!(words(r#"x("one\ntwo")"#, CODE), ["one", "two"]);
        // A Windows path in prose or a comment keeps its words whole.
        assert_eq!(
            words(r"see C:\Users\cat\Desktop", Mode::Prose),
            ["see", "Users", "cat", "Desktop"]
        );
        assert_eq!(words(r"// in C:\Users\cat", CODE), ["in", "Users", "cat"]);
    }

    #[test]
    fn curly_apostrophes_stay_inside_words() {
        assert_eq!(
            words("doesn\u{2019}t \u{2018}quoted\u{2019}", Mode::Prose),
            ["doesn\u{2019}t", "quoted"]
        );
    }

    #[test]
    fn single_letters_are_skipped() {
        assert_eq!(words("a cat I saw", Mode::Prose), ["cat", "saw"]);
    }

    #[test]
    fn ranges_are_in_chars() {
        // "é" is two bytes but one char.
        let w = line_words("café naïve", Mode::Prose);
        assert_eq!(w, [(0..4, "café"), (5..10, "naïve")]);
    }

    #[test]
    fn code_checks_comments_and_strings_only() {
        let line = r#"let mispeled = "a strng"; // a commnet"#;
        assert_eq!(words(line, CODE), ["strng", "commnet"]);
    }

    #[test]
    fn comment_token_inside_a_string_is_text() {
        let line = r#"f("no // comment here") + x"#;
        assert_eq!(words(line, CODE), ["no", "comment", "here"]);
    }

    #[test]
    fn escaped_quote_stays_in_the_string() {
        assert_eq!(
            code_regions(r#"x = "say \"hi\" now" y"#, Some("//"), "\""),
            [(5..19, true)]
        );
    }

    #[test]
    fn unclosed_quote_is_not_a_string() {
        assert!(code_regions(r#"x = "open"#, Some("//"), "\"").is_empty());
    }

    #[test]
    fn fallback_comments_need_a_space_after_hash_and_dashes() {
        let fallback = Mode::Code {
            comment: None,
            quotes: "\"'",
        };
        assert_eq!(words("# real comment", fallback), ["real", "comment"]);
        assert_eq!(
            words("#[derive(Debug)] i-- x", fallback),
            Vec::<&str>::new()
        );
        assert_eq!(words("y -- note", fallback), ["note"]);
        assert_eq!(words("z // also", fallback), ["also"]);
    }

    #[test]
    fn mode_follows_syntax_and_extension() {
        assert_eq!(mode_for("Plain Text", Some("txt")), Mode::Prose);
        assert_eq!(mode_for("Markdown", Some("md")), Mode::Prose);
        assert_eq!(
            mode_for("Rust", Some("rs")),
            Mode::Code {
                comment: Some("//"),
                quotes: "\""
            }
        );
        assert_eq!(
            mode_for("Python", Some("py")),
            Mode::Code {
                comment: Some("#"),
                quotes: "\"'`"
            }
        );
        assert_eq!(
            mode_for("Unknown", None),
            Mode::Code {
                comment: None,
                quotes: "\"'`"
            }
        );
    }

    #[test]
    fn doc_words_use_document_char_offsets() {
        let rope = Rope::from_str("hi there\nsecond lne\n");
        let w = doc_words(&rope, Mode::Prose);
        assert_eq!(w.last(), Some(&(16..19, "lne".to_string())));
        assert_eq!(w.len(), 4);
    }

    #[test]
    fn next_bad_wraps_both_ways() {
        let w = [(0..3, true), (4..7, false), (8..11, true), (12..15, false)];
        assert_eq!(next_bad(&w, 0, true), Some(8..11));
        assert_eq!(next_bad(&w, 9, true), Some(0..3));
        assert_eq!(next_bad(&w, 9, false), Some(0..3));
        assert_eq!(next_bad(&w, 1, false), Some(8..11));
        assert_eq!(next_bad(&[(0..3, false)], 0, true), None);
    }

    #[test]
    fn cache_asks_each_unknown_word_once() {
        let mut c = Cache::default();
        assert_eq!(c.unknown(["teh", "cat", "teh"]), ["teh", "cat"]);
        // Asked and not answered yet: not asked again.
        assert_eq!(c.unknown(["teh", "dog"]), ["dog"]);
        c.answer("teh".into(), false);
        c.answer("cat".into(), true);
        assert_eq!(
            (c.get("teh"), c.get("cat"), c.get("dog")),
            (Some(false), Some(true), None)
        );
        assert!(c.unknown(["teh", "cat"]).is_empty());
        // A failed check may be asked again.
        c.forget(&["dog".into()]);
        assert_eq!(c.unknown(["dog"]), ["dog"]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_checker_accepts_hello_and_flags_helo() {
        if !win::init_com() {
            eprintln!("skipped: COM unavailable");
            return;
        }
        let Some(sp) = win::Speller::new("en-US") else {
            eprintln!("skipped: en-US spell checking is not installed");
            return;
        };
        assert!(sp.is_correct("hello"));
        assert!(!sp.is_correct("helo"));
        assert!(sp.suggest("helo").iter().any(|s| s == "hello"));
    }
}
