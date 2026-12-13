//! Buffer file format: line endings, encoding and indentation style. A child module of
//! `buffer`, so it sees the buffer's private fields.

use super::*;
use crate::encoding::{self, Encoding};
use crate::settings::Settings;

/// Indentation guessed from the first lines of `text`: (spaces, width), width None when it
/// uses tabs or no space step stands out. None if no line is indented.
pub fn detect_indent(text: &str) -> Option<(bool, Option<usize>)> {
    let (mut tabs, mut spaces, mut prev) = (0, 0, 0);
    // How often the indent grows by 2..=8 spaces from one line to the next.
    let mut steps = [0usize; 9];
    // Splitting on both line ends covers CR files; CRLF's empty pieces are skipped as blank.
    for line in text
        .split(['\n', '\r'])
        .take(2000)
        .filter(|l| !l.trim().is_empty())
    {
        if line.starts_with('\t') {
            tabs += 1;
            continue;
        }
        let n = line.len() - line.trim_start_matches(' ').len();
        // One space is usually a comment's " *", not indentation.
        if n >= 2 {
            spaces += 1;
        }
        if n > prev && n - prev >= 2 && n - prev <= 8 {
            steps[n - prev] += 1;
        }
        prev = n;
    }
    if tabs == 0 && spaces == 0 {
        return None;
    }
    if tabs > spaces {
        return Some((false, None));
    }
    // Ties go to the wider step.
    let (width, &count) = steps.iter().enumerate().max_by_key(|&(_, c)| c).unwrap();
    Some((true, (count > 0).then_some(width)))
}

/// `\\.\pipe\x`, `\\.\COM1`, `\\?\pipe\x`: a device, not a file on a disk or share.
fn is_device_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    matches!(
        path.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::DeviceNS(_) | Prefix::Verbatim(_))
    )
}

impl Buffer {
    /// Open `path`, decoding it as `forced`, or as its bytes suggest for None.
    pub(crate) fn open_as(path: &Path, forced: Option<Encoding>) -> io::Result<Self> {
        // A pipe or device would block the UI thread's read; even stating `\\.\pipe\x`
        // connects to it, so the device namespace is refused unseen.
        if is_device_path(path) || !fs::metadata(path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Not a regular file",
            ));
        }
        // Stat before reading, so a write racing the read shows up as a change later.
        let disk_mtime = mtime(path);
        let bytes = fs::read(path)?;
        let (text, enc) = match forced {
            Some(e) => (encoding::decode_as(&bytes, e)?, e),
            None => encoding::decode(bytes),
        };
        let mut buf = Self::from_str(&text);
        buf.path = Some(path.to_path_buf());
        buf.disk_mtime = disk_mtime;
        buf.encoding = enc;
        buf.forced_encoding = forced;
        buf.detected_indent = detect_indent(&text);
        Ok(buf)
    }

    /// The text as the file's bytes: its line ending and encoding.
    pub(super) fn file_bytes(&self) -> io::Result<Vec<u8>> {
        let mut text = self.rope.to_string();
        if self.crlf {
            text = text.replace('\n', "\r\n");
        } else if self.cr {
            text = text.replace('\n', "\r");
        }
        encoding::encode(&text, self.encoding)
    }

    /// "CRLF", "CR" or "LF".
    pub fn line_ending_name(&self) -> &'static str {
        match (self.crlf, self.cr) {
            (true, _) => "CRLF",
            (_, true) => "CR",
            _ => "LF",
        }
    }

    /// Write with the line ending `name` ("CRLF", "CR" or "LF") from the next save; a change
    /// makes the buffer dirty until then.
    pub fn set_line_ending(&mut self, name: &str) {
        if name == self.line_ending_name() {
            return;
        }
        (self.crlf, self.cr) = (name == "CRLF", name == "CR");
        self.saved_lost = true;
        self.update_dirty();
    }

    /// (indent with spaces, tab width): the palette's choice, else the file's own if
    /// `detect_indentation` is on, else the settings.
    pub fn indent_style(&self, s: &Settings) -> (bool, usize) {
        let found = self.detected_indent.filter(|_| s.detect_indentation);
        let spaces = self
            .use_spaces
            .or(found.map(|f| f.0))
            .unwrap_or(s.translate_tabs_to_spaces);
        let width = self
            .tab_width
            .or(found.and_then(|f| f.1))
            .unwrap_or(s.tab_size);
        (spaces, width)
    }

    /// What the Tab key inserts: `indent_style`'s width in spaces, or a tab.
    pub fn indent_unit_for(&self, s: &Settings) -> String {
        match self.indent_style(s) {
            (true, w) => " ".repeat(w),
            (false, _) => "\t".into(),
        }
    }

    /// Rewrite every line's leading whitespace as spaces, or as tabs plus leftover spaces,
    /// with tabs `width` columns wide. One undo step; indents with that from then on.
    pub fn convert_indentation(&mut self, to_spaces: bool, width: usize) {
        let width = width.max(1);
        let mut edits = vec![];
        for line in 0..self.len_lines() {
            let start = self.line_start(line);
            let lead: String = self
                .rope
                .chars_at(start)
                .take_while(|c| matches!(c, ' ' | '\t'))
                .collect();
            let cols = crate::display::cols(lead.chars(), width);
            let new = if to_spaces {
                " ".repeat(cols)
            } else {
                "\t".repeat(cols / width) + &" ".repeat(cols % width)
            };
            if new != lead {
                edits.push((start..start + lead.chars().count(), new));
            }
        }
        self.use_spaces = Some(to_spaces);
        if !edits.is_empty() {
            self.replace_keeping_selections(edits);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::{Encoding, encode};
    use crate::settings::Settings;

    fn temp(name: &str, bytes: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kiln-fmt-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn every_encoding_opens_and_saves_back_the_same_bytes() {
        for (i, enc) in Encoding::ALL.into_iter().enumerate() {
            let bytes = encode("caf\u{e9}\r\nx\r\n", enc).unwrap();
            let p = temp(&format!("enc{i}.txt"), &bytes);
            let mut b = Buffer::open(&p).unwrap();
            assert_eq!((b.text().as_str(), b.encoding), ("caf\u{e9}\nx\n", enc));
            assert!(b.crlf);
            b.save().unwrap();
            assert_eq!(fs::read(&p).unwrap(), bytes, "{enc:?}");
        }
    }

    #[test]
    fn invalid_utf8_opens_as_1252_and_saves_every_byte_back() {
        let bytes: Vec<u8> = (1..=255).filter(|&b| b != b'\r').collect();
        let p = temp("w1252.txt", &bytes);
        let mut b = Buffer::open(&p).unwrap();
        assert_eq!(b.encoding, Encoding::Windows1252);
        b.save().unwrap();
        assert_eq!(fs::read(&p).unwrap(), bytes);
    }

    #[test]
    fn mac_line_endings_load_as_lf_and_save_as_cr() {
        let p = temp("mac.txt", b"a\rb\r");
        let mut b = Buffer::open(&p).unwrap();
        assert_eq!((b.text().as_str(), b.cr, b.crlf), ("a\nb\n", true, false));
        assert_eq!(b.line_ending_name(), "CR");
        b.save().unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"a\rb\r");
    }

    #[test]
    fn set_line_ending_marks_dirty_and_saves_with_it() {
        let p = temp("eol.txt", b"a\nb");
        let mut b = Buffer::open(&p).unwrap();
        assert_eq!(b.line_ending_name(), "LF");
        b.set_line_ending("CRLF");
        assert!(b.dirty);
        b.save().unwrap();
        assert!(!b.dirty);
        assert_eq!(fs::read(&p).unwrap(), b"a\r\nb");
        b.set_line_ending("CR");
        b.save().unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"a\rb");
    }

    #[test]
    fn reload_with_forced_encoding_reads_the_bytes_that_way() {
        let p = temp("force.txt", "caf\u{e9}".as_bytes());
        let mut b = Buffer::open(&p).unwrap();
        b.forced_encoding = Some(Encoding::Windows1252);
        b.reload().unwrap();
        assert_eq!(
            (b.text().as_str(), b.encoding),
            ("caf\u{c3}\u{a9}", Encoding::Windows1252)
        );
        assert_eq!(b.forced_encoding, Some(Encoding::Windows1252));
        // Bytes the forced encoding can't read leave the buffer alone.
        b.forced_encoding = Some(Encoding::Utf16Le);
        fs::write(&p, b"abc").unwrap();
        assert!(b.reload().is_err());
        assert_eq!(b.text(), "caf\u{c3}\u{a9}");
    }

    #[test]
    fn detects_tabs_and_space_widths() {
        let tabs = "fn a() {\n\tx;\n\tif y {\n\t\tz;\n\t}\n}\n";
        assert_eq!(detect_indent(tabs), Some((false, None)));
        let two = "a:\n  b:\n    c: 1\n  d: 2\n";
        assert_eq!(detect_indent(two), Some((true, Some(2))));
        let four = "def a():\n    if x:\n        y()\n    z()\n";
        assert_eq!(detect_indent(four), Some((true, Some(4))));
        // Mixed: most indented lines start with a tab, so tabs win.
        let mixed = "a\n\tb\n\tc\n    d\n\te\n";
        assert_eq!(detect_indent(mixed), Some((false, None)));
        assert_eq!(detect_indent("a\nb\n\nc\n"), None);
        assert_eq!(detect_indent("a:\r  b\r"), Some((true, Some(2))));
        assert_eq!(detect_indent("a:\r\n\tb\r\n"), Some((false, None)));
    }

    #[test]
    fn indent_style_prefers_palette_then_detected_then_settings() {
        let mut s = Settings::default();
        let p = temp("ind.txt", b"a\n\tb\n");
        let mut b = Buffer::open(&p).unwrap();
        assert_eq!(b.indent_style(&s), (false, 4));
        assert_eq!(b.indent_unit_for(&s), "\t");
        s.detect_indentation = false;
        assert_eq!(b.indent_style(&s), (true, 4));
        b.use_spaces = Some(false);
        b.tab_width = Some(8);
        assert_eq!(b.indent_style(&s), (false, 8));
        let none = Buffer::from_str("a\nb");
        s.detect_indentation = true;
        s.tab_size = 3;
        assert_eq!(none.indent_style(&s), (true, 3));
        assert_eq!(none.indent_unit_for(&s), "   ");
        let two = Buffer::open(&temp("two.txt", b"a\n  b\n")).unwrap();
        assert_eq!(two.indent_style(&s), (true, 2));
    }

    #[test]
    fn convert_indentation_is_one_undo_step_and_only_leading() {
        let mut b = Buffer::from_str("\tx\t= 1;\n  \ty\n\t\tz\n");
        b.convert_indentation(true, 4);
        assert_eq!(b.text(), "    x\t= 1;\n    y\n        z\n");
        assert_eq!(b.use_spaces, Some(true));
        b.convert_indentation(false, 4);
        assert_eq!(b.text(), "\tx\t= 1;\n\ty\n\t\tz\n");
        assert_eq!(b.use_spaces, Some(false));
        b.undo();
        assert_eq!(b.text(), "    x\t= 1;\n    y\n        z\n");
        b.undo();
        assert_eq!(b.text(), "\tx\t= 1;\n  \ty\n\t\tz\n");
        // Leftover columns stay as spaces after the tabs.
        let mut b = Buffer::from_str("      a\n");
        b.convert_indentation(false, 4);
        assert_eq!(b.text(), "\t  a\n");
    }

    #[test]
    fn a_pipe_device_or_folder_is_not_opened() {
        let not_file = |p: &str| {
            let e = Buffer::open_as(Path::new(p), None).err().expect(p);
            assert_eq!(e.to_string(), "Not a regular file", "{p}");
        };
        not_file(r"\\.\pipe\kiln-no-such-pipe");
        not_file(r"\\?\pipe\kiln-no-such-pipe");
        not_file(&std::env::temp_dir().to_string_lossy());
        #[cfg(windows)]
        assert!(Buffer::open_as(Path::new("NUL"), None).is_err());
    }
}
