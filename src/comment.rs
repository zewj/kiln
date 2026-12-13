//! Line-comment toggling (Sublime Ctrl+/ semantics).

use ropey::Rope;
use std::ops::Range;

/// Line comment token for a file extension (no dot), or None if unknown.
pub fn line_token(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "rs" | "c" | "cpp" | "h" | "js" | "ts" | "jsx" | "tsx" | "go" | "java" | "cs" | "swift"
        | "kt" | "scala" | "dart" | "zig" => "//",
        "py" | "sh" | "bash" | "rb" | "toml" | "yaml" | "yml" | "pl" | "r" | "ps1" | "conf" => "#",
        "ini" | "lisp" | "clj" | "el" => ";",
        "lua" | "sql" | "hs" => "--",
        "vim" => "\"",
        _ => return None,
    })
}

/// Toggle line comments on `lines`. Returns edits in original char
/// coordinates, ascending and non-overlapping.
pub fn toggle(rope: &Rope, lines: &[usize], token: &str) -> Vec<(Range<usize>, String)> {
    let mut lines = lines.to_vec();
    lines.sort_unstable();
    lines.dedup();
    let tok: Vec<char> = token.chars().collect();

    // (line start char, indent in chars, chars after the indent) for non-blank lines.
    let mut info = Vec::new();
    for &l in &lines {
        let Some(line) = rope.get_line(l) else {
            continue;
        };
        let chars: Vec<char> = line
            .chars()
            .take_while(|&c| c != '\n' && c != '\r')
            .collect();
        let indent = chars.iter().take_while(|c| c.is_whitespace()).count();
        if indent < chars.len() {
            info.push((rope.line_to_char(l), indent, chars[indent..].to_vec()));
        }
    }

    if info.iter().all(|(_, _, rest)| rest.starts_with(&tok)) {
        // Uncomment (also the empty case: no edits).
        info.iter()
            .map(|(start, indent, rest)| {
                let space = usize::from(rest.get(tok.len()) == Some(&' '));
                let at = start + indent;
                (at..at + tok.len() + space, String::new())
            })
            .collect()
    } else {
        let col = info.iter().map(|(_, indent, _)| *indent).min().unwrap_or(0);
        info.iter()
            .map(|(start, _, _)| (start + col..start + col, format!("{token} ")))
            .collect()
    }
}

/// Block comment tokens for a file extension, or None (Python's `"""` is a string, not one).
pub fn block_tokens(ext: &str) -> Option<(&'static str, &'static str)> {
    Some(match ext {
        "rs" | "c" | "cc" | "cpp" | "h" | "hpp" | "js" | "mjs" | "ts" | "jsx" | "tsx" | "go"
        | "java" | "cs" | "swift" | "kt" | "scala" | "dart" | "css" | "scss" | "less" | "php"
        | "sql" => ("/*", "*/"),
        "html" | "htm" | "xhtml" | "xml" | "svg" | "vue" | "md" | "markdown" => ("<!--", "-->"),
        "lua" => ("--[[", "]]"),
        "hs" => ("{-", "-}"),
        _ => return None,
    })
}

/// Toggle block comments: each selection, or an empty caret's line content (or the block
/// comment around the caret). Edits are ascending and disjoint, in original char coordinates.
pub fn toggle_block(
    rope: &Rope,
    sels: &[Range<usize>],
    open: &str,
    close: &str,
) -> Vec<(Range<usize>, String)> {
    let mut groups: Vec<_> = sels
        .iter()
        .map(|r| block_one(rope, r.clone(), open, close))
        .filter(|g| !g.is_empty())
        .collect();
    groups.sort_by_key(|g| g[0].0.start);
    let mut out: Vec<(Range<usize>, String)> = vec![];
    for g in groups {
        // Two carets on one line (or overlapping selections) toggle it once.
        if out.last().is_none_or(|(r, _)| r.end <= g[0].0.start) {
            out.extend(g);
        }
    }
    out
}

/// The edits for one selection: two parts, or none.
fn block_one(rope: &Rope, r: Range<usize>, open: &str, close: &str) -> Vec<(Range<usize>, String)> {
    let (o, cl): (Vec<char>, Vec<char>) = (open.chars().collect(), close.chars().collect());
    let (a, z) = if r.is_empty() {
        let l = rope.char_to_line(r.start);
        let start = rope.line_to_char(l);
        let line: Vec<char> = rope
            .line(l)
            .chars()
            .take_while(|&c| c != '\n' && c != '\r')
            .collect();
        // A comment around the caret on its line.
        let p = r.start - start;
        let s = (0..=p.min(line.len()))
            .rev()
            .find(|&i| line[i..].starts_with(&o));
        if let Some(s) = s {
            let e = (s + o.len()..line.len()).find(|&i| line[i..].starts_with(&cl));
            if let Some(e) = e.filter(|&e| e + cl.len() >= p) {
                return unwrap(rope, start + s, start + e + cl.len(), &o, &cl);
            }
        }
        (start, start + line.len())
    } else {
        (r.start, r.end)
    };
    let text: Vec<char> = rope.slice(a..z).chars().collect();
    let lead = text.iter().take_while(|c| c.is_whitespace()).count();
    let trail = text[lead..]
        .iter()
        .rev()
        .take_while(|c| c.is_whitespace())
        .count();
    let (ta, tz) = (a + lead, z - trail);
    if ta == tz {
        return vec![];
    }
    let t = &text[lead..text.len() - trail];
    if t.len() >= o.len() + cl.len() && t.starts_with(&o) && t.ends_with(&cl) {
        return unwrap(rope, ta, tz, &o, &cl);
    }
    // The tokens just outside the selection, with or without a pad space.
    if !r.is_empty() {
        let pad_l = usize::from(r.start > 0 && rope.char(r.start - 1) == ' ');
        let pad_r = usize::from(r.end < rope.len_chars() && rope.char(r.end) == ' ');
        let (s, e) = (r.start - pad_l, r.end + pad_r);
        let before = s
            .checked_sub(o.len())
            .map(|b| rope.slice(b..s).chars().eq(o.iter().copied()));
        let after = (e + cl.len() <= rope.len_chars())
            .then(|| rope.slice(e..e + cl.len()).chars().eq(cl.iter().copied()));
        if before == Some(true) && after == Some(true) {
            return unwrap(rope, s - o.len(), e + cl.len(), &o, &cl);
        }
    }
    vec![(ta..ta, format!("{open} ")), (tz..tz, format!(" {close}"))]
}

/// Remove the tokens (and one pad space each) from the comment at `s..e`.
fn unwrap(rope: &Rope, s: usize, e: usize, o: &[char], cl: &[char]) -> Vec<(Range<usize>, String)> {
    let mut os = s + o.len();
    let mut ce = e - cl.len();
    if os < ce && rope.char(os) == ' ' {
        os += 1;
    }
    if os < ce && rope.char(ce - 1) == ' ' {
        ce -= 1;
    }
    vec![(s..os, String::new()), (ce..e, String::new())]
}

/// Ctrl+Shift+/: block comments where the file type has them, else line comments.
/// One undo step for every cursor. False when the file type has neither.
pub fn toggle_block_comment(b: &mut crate::buffer::Buffer, ext: &str) -> bool {
    if let Some((open, close)) = block_tokens(ext) {
        let sels: Vec<_> = b.selections().iter().map(|s| s.range()).collect();
        let edits = toggle_block(b.rope(), &sels, open, close);
        if !edits.is_empty() {
            b.replace_keeping_selections(edits);
        }
        true
    } else if let Some(token) = line_token(ext) {
        b.toggle_comment(token);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Check edits are ascending/non-overlapping, apply them, return the text.
    fn apply(text: &str, lines: &[usize], token: &str) -> String {
        let mut rope = Rope::from_str(text);
        let edits = toggle(&rope, lines, token);
        for w in edits.windows(2) {
            assert!(w[0].0.end <= w[1].0.start, "edits overlap or unsorted");
        }
        for (r, s) in edits.into_iter().rev() {
            rope.remove(r.clone());
            rope.insert(r.start, &s);
        }
        rope.to_string()
    }

    #[test]
    fn tokens_by_extension() {
        assert_eq!(line_token("rs"), Some("//"));
        assert_eq!(line_token("tsx"), Some("//"));
        assert_eq!(line_token("py"), Some("#"));
        assert_eq!(line_token("conf"), Some("#"));
        assert_eq!(line_token("ini"), Some(";"));
        assert_eq!(line_token("lua"), Some("--"));
        assert_eq!(line_token("vim"), Some("\""));
        assert_eq!(line_token("clj"), Some(";"));
        assert_eq!(line_token("md"), None);
        assert_eq!(line_token(""), None);
    }

    #[test]
    fn comments_lines() {
        assert_eq!(apply("a\nb\n", &[0, 1], "//"), "// a\n// b\n");
    }

    #[test]
    fn comment_edits_are_inserts_in_original_coords() {
        let rope = Rope::from_str("a\nb\n");
        assert_eq!(
            toggle(&rope, &[1, 0, 1], "//"),
            vec![(0..0, "// ".to_string()), (2..2, "// ".to_string())]
        );
    }

    #[test]
    fn uncomments_lines() {
        assert_eq!(apply("// a\n  // b\n", &[0, 1], "//"), "a\n  b\n");
    }

    #[test]
    fn uncomment_without_trailing_space() {
        assert_eq!(apply("//a\n# b", &[0], "//"), "a\n# b");
        assert_eq!(apply("#x", &[0], "#"), "x");
    }

    #[test]
    fn uncomment_removes_only_one_space() {
        assert_eq!(apply("//   a", &[0], "//"), "  a");
    }

    #[test]
    fn mixed_comments_all() {
        assert_eq!(apply("// a\nb\n", &[0, 1], "//"), "// // a\n// b\n");
    }

    #[test]
    fn aligns_at_min_indent() {
        assert_eq!(
            apply("    a\n  b\n      c", &[0, 1, 2], "//"),
            "  //   a\n  // b\n  //     c"
        );
    }

    #[test]
    fn blank_lines_skipped() {
        // Zero-width and whitespace-only lines neither decide nor get edited,
        // and do not drag the min indent to 0.
        assert_eq!(
            apply("  a\n\n \t\n  b\n", &[0, 1, 2, 3], "//"),
            "  // a\n\n \t\n  // b\n"
        );
        assert_eq!(apply("// a\n\n// b", &[0, 1, 2], "//"), "a\n\nb");
    }

    #[test]
    fn all_blank_no_edits() {
        let rope = Rope::from_str("\n  \n");
        assert!(toggle(&rope, &[0, 1, 2], "//").is_empty());
    }

    #[test]
    fn out_of_range_line_ignored() {
        let rope = Rope::from_str("a");
        assert_eq!(toggle(&rope, &[0, 9], "//"), vec![(0..0, "// ".into())]);
    }

    #[test]
    fn crlf_lines() {
        assert_eq!(
            apply("a\r\n\r\nb\r\n", &[0, 1, 2], "#"),
            "# a\r\n\r\n# b\r\n"
        );
        assert_eq!(apply("# a\r\n#\r\n", &[0, 1], "#"), "a\r\n\r\n");
    }

    #[test]
    fn last_line_without_newline() {
        assert_eq!(apply("x\ny", &[1], "--"), "x\n-- y");
        assert_eq!(apply("x\n-- y", &[1], "--"), "x\ny");
    }

    #[test]
    fn multibyte_chars() {
        // \u{e9} and \u{1f600} are multi-byte in UTF-8 but one char each.
        let src = "\u{e9}\n  \u{1f600}x\n";
        let rope = Rope::from_str(src);
        assert_eq!(toggle(&rope, &[1], "//"), vec![(4..4, "// ".to_string())]);
        let done = apply(src, &[0, 1], "//");
        assert_eq!(done, "// \u{e9}\n//   \u{1f600}x\n");
        assert_eq!(apply(&done, &[0, 1], "//"), src);
    }

    fn block(src: &str) -> String {
        // `[`/`]` mark a selection, `|` a caret; several allowed.
        let mut text = String::new();
        let (mut sels, mut start) = (vec![], 0);
        for c in src.chars() {
            let n = text.chars().count();
            match c {
                '[' => start = n,
                ']' => sels.push(start..n),
                '|' => sels.push(n..n),
                _ => text.push(c),
            }
        }
        let mut b = crate::buffer::Buffer::from_str(&text);
        b.select_ranges(&sels);
        assert!(toggle_block_comment(&mut b, "rs"));
        let mut out: Vec<char> = b.text().chars().collect();
        let mut marks: Vec<(usize, char)> = vec![];
        for s in b.selections() {
            if s.is_empty() {
                marks.push((s.head, '|'));
            } else {
                marks.push((s.range().end, ']'));
                marks.push((s.range().start, '['));
            }
        }
        marks.sort_by_key(|m| std::cmp::Reverse(m.0));
        for (i, c) in marks {
            out.insert(i, c);
        }
        out.into_iter().collect()
    }

    #[test]
    fn block_tokens_by_extension() {
        assert_eq!(block_tokens("rs"), Some(("/*", "*/")));
        assert_eq!(block_tokens("css"), Some(("/*", "*/")));
        assert_eq!(block_tokens("html"), Some(("<!--", "-->")));
        assert_eq!(block_tokens("md"), Some(("<!--", "-->")));
        assert_eq!(block_tokens("py"), None);
    }

    #[test]
    fn block_wraps_selection_and_toggles_back() {
        assert_eq!(block("a [b c] d"), "a [/* b c */] d");
        assert_eq!(block("a [/* b c */] d"), "a [b c] d");
        assert_eq!(block("a [/*b c*/] d"), "a [b c] d");
        // Tokens just outside the selection.
        assert_eq!(block("a /* [b c] */ d"), "a [b c] d");
    }

    #[test]
    fn block_empty_caret_comments_line_content() {
        assert_eq!(block("  let| x;  \nnext"), "  /* let| x; */  \nnext");
        assert_eq!(block("  /* let| x; */  \nnext"), "  let| x;  \nnext");
        // Caret inside a comment that is only part of the line.
        assert_eq!(block("f(); /* n|ote */ g();"), "f(); n|ote g();");
        assert_eq!(block("|\n"), "|\n", "blank line untouched");
    }

    #[test]
    fn block_multiple_cursors_one_step() {
        assert_eq!(block("[a] b [c]"), "[/* a */] b [/* c */]");
        // Two carets on one line comment it once.
        assert_eq!(block("a| b|\nc"), "/* a| b */|\nc");
        let mut b = crate::buffer::Buffer::from_str("a\nb");
        b.select_ranges(&[0..0, 2..2]);
        toggle_block_comment(&mut b, "rs");
        assert_eq!(b.text(), "/* a */\n/* b */");
        b.undo();
        assert_eq!(b.text(), "a\nb");
    }

    #[test]
    fn block_falls_back_to_line_comments() {
        let mut b = crate::buffer::Buffer::from_str("x = 1");
        assert!(toggle_block_comment(&mut b, "py"));
        assert_eq!(b.text(), "# x = 1");
        assert!(!toggle_block_comment(&mut b, "nope"));
    }
}
