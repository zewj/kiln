#![allow(dead_code)] // shortcut: wired into the editor next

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
}
