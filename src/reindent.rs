//! Reindent Lines (by bracket depth, for C-like languages) and Paste and Indent.

use crate::buffer::Buffer;
use crate::editor::Editor;
use crate::fold::{St, Syntax, lex, syntax_for};
use gpui::Context;
use std::ops::Range;

gpui::actions!(editor, [ReindentLines, PasteAndIndent]);

/// The lexer syntax for Reindent Lines, if `ext` is a C-like bracket language: `/* */`
/// comments and brackets (C, C++, C#, Java, JS/TS, Go, Rust, JSON, CSS...), not SQL.
pub fn c_like(ext: &str) -> Option<Syntax> {
    let syn = syntax_for(Some(ext));
    (syn.brackets && syn.block == Some(("/*", "*/")) && matches!(syn.line, "//" | ""))
        .then_some(syn)
}

/// Indent changes Reindent Lines makes to the `lines` (without their breaks) `want` picks: each is
/// (line, chars of old indent, new indent). Depth counts the lines holding an unclosed bracket,
/// so `foo(function() {` indents its body once. Lines that start inside a string or comment
/// and blank lines are left alone.
pub fn reindent<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    syn: &Syntax,
    unit: &str,
    want: impl Fn(usize) -> bool,
) -> Vec<(usize, usize, String)> {
    // The line each still-open bracket opened on, innermost last.
    let (mut open, mut st, mut out) = (Vec::<usize>::new(), St::Code, vec![]);
    for (l, line) in lines.into_iter().enumerate() {
        let ws = line.len() - line.trim_start_matches([' ', '\t']).len();
        if st == St::Code && ws < line.len() && want(l) {
            // Leading closers belong to the level they close.
            let closers = line[ws..]
                .chars()
                .take_while(|c| matches!(c, '}' | ')' | ']'));
            let keep = open.len() - closers.count().min(open.len());
            let depth = open[..keep].chunk_by(|a, b| a == b).count();
            let new = unit.repeat(depth);
            if line[..ws] != new {
                out.push((l, ws, new));
            }
        }
        lex(syn, line.as_bytes(), &mut st, |opens, _| match opens {
            true => open.push(l),
            false => drop(open.pop()),
        });
    }
    out
}

/// Reindent Lines: the lines the selections touch, or the whole file if nothing is selected.
/// One undo step; other languages are left alone with a status message.
pub fn run(ed: &mut Editor, cx: &mut Context<Editor>) {
    let ext = (ed.path().and_then(|p| p.extension()))
        .map_or(String::new(), |e| e.to_string_lossy().to_lowercase());
    let Some(syn) = c_like(&ext) else {
        let msg = "Reindent Lines only handles C-like bracket languages".to_string();
        return ed.set_status(msg, cx);
    };
    ed.act(cx, |b| reindent_buffer(b, &syn));
}

/// Reindent Lines on `b` (see `run`).
pub fn reindent_buffer(b: &mut Buffer, syn: &Syntax) {
    // A selection ending at a line's start doesn't take that line.
    let picked: Vec<Range<usize>> = (b.selections().iter())
        .filter(|s| !s.is_empty())
        .map(|s| {
            let (first, end) = (b.line_of(s.range().start), s.range().end);
            let last = b.line_of(end);
            let last = if last > first && end == b.line_start(last) {
                last - 1
            } else {
                last
            };
            first..last + 1
        })
        .collect();
    let unit = match b.indent_unit.as_str() {
        "" => "    ".to_string(),
        u => u.to_string(),
    };
    // The rope's own lines, so line numbers agree with `line_start` whatever the breaks.
    let breaks: &[char] = &[
        '\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
    ];
    let lines: Vec<String> = b.rope().lines().map(|l| l.to_string()).collect();
    let lines = lines.iter().map(|l| l.trim_end_matches(breaks));
    let want = |l| picked.is_empty() || picked.iter().any(|r: &Range<usize>| r.contains(&l));
    let edits: Vec<_> = (reindent(lines, syn, &unit, want).into_iter())
        .map(|(l, n, new)| (b.line_start(l)..b.line_start(l) + n, new))
        .collect();
    if !edits.is_empty() {
        b.replace_keeping_selections(edits);
    }
}

/// Paste and Indent's text for one caret: `text`'s lines moved so their least indent becomes
/// `indent` (the caret line's), keeping relative indents, written with spaces or tabs `width`
/// columns wide. `first_too`: the text goes at the line start, so its first line is indented
/// as well; else it follows text on the caret's line and goes in as it is. An unindented first
/// line doesn't count for the least indent when it looks copied from mid-line: no trailing line
/// break, and a later line at the least indent closes a bracket (`if a {` ... `    }`).
pub fn indent_paste(
    text: &str,
    indent: &str,
    first_too: bool,
    spaces: bool,
    width: usize,
) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let width = width.max(1);
    let lead = |l: &str| l.len() - l.trim_start_matches([' ', '\t']).len();
    let cols = |l: &str| crate::display::cols(l[..lead(l)].chars(), width);
    let blank = |l: &str| l.trim().is_empty();
    let rest = || lines[1..].iter().filter(|l| !blank(l));
    let rest_least = rest().map(|l| cols(l)).min();
    let mid_line = lead(lines[0]) == 0
        && !text.ends_with('\n')
        && rest()
            .any(|l| Some(cols(l)) == rest_least && l.trim_start().starts_with(['}', ')', ']']));
    let first_counts = !mid_line;
    let least = (lines.iter().enumerate())
        .filter(|&(i, l)| !blank(l) && (i > 0 || first_counts))
        .map(|(_, l)| cols(l))
        .min();
    let (Some(least), true) = (least, lines.len() > 1) else {
        return text.to_string();
    };
    let target = crate::display::cols(indent.chars(), width);
    let make = |c: usize| match spaces {
        true => " ".repeat(c),
        false => "\t".repeat(c / width) + &" ".repeat(c % width),
    };
    let out: Vec<String> = (lines.iter().enumerate())
        .map(|(i, l)| match (i == 0 && !first_too, blank(l)) {
            (true, _) => l[lead(l)..].to_string(),
            (false, true) => String::new(),
            (false, false) => make(target + cols(l).saturating_sub(least)) + &l[lead(l)..],
        })
        .collect();
    out.join("\n")
}

/// Ctrl+Shift+V: paste the clipboard re-indented to the caret line (`paste_indented`).
pub fn paste(ed: &mut Editor, cx: &mut Context<Editor>) {
    let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) else {
        return;
    };
    let (spaces, width) = ed.buffer().indent_style(crate::settings::get(cx));
    ed.act(cx, |b| paste_indented(b, &text, spaces, width));
}

/// Paste and Indent into `b`, as `indent_paste` says, for each caret. One undo step.
/// Whole lines go in above an empty caret's line, as a whole-line paste does; at a caret with
/// only whitespace before it on the line, the text replaces that whitespace.
pub fn paste_indented(b: &mut Buffer, text: &str, spaces: bool, width: usize) {
    let text = &text.replace("\r\n", "\n").replace('\r', "\n");
    let sels = b.selections();
    let lines =
        |s: &crate::buffer::Selection| (b.line_of(s.range().start), b.line_of(s.range().end));
    // Single lines, a line per caret, or two carets on one line: an ordinary paste.
    let shared = sels.windows(2).any(|w| lines(&w[1]).0 <= lines(&w[0]).1);
    let per_caret = sels.len() > 1 && text.trim_end_matches('\n').split('\n').count() == sels.len();
    if !text.contains('\n') || shared || per_caret {
        return b.paste(text);
    }
    let whole = text.ends_with('\n');
    let mut keep_carets = true;
    let edits: Vec<_> = (sels.iter())
        .map(|s| {
            let r = s.range();
            let ls = b.line_start(b.line_of(r.start));
            let line = b.line_text(b.line_of(r.start));
            let indent = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
            let before = b.slice(ls..r.start);
            if s.is_empty() && whole {
                return (ls..ls, indent_paste(text, indent, true, spaces, width));
            }
            keep_carets = false;
            if before.trim().is_empty() {
                let mut t = indent_paste(text, indent, true, spaces, width);
                // What followed the selection keeps its place after the pasted lines.
                if whole {
                    t += &before;
                }
                (ls..r.end, t)
            } else {
                (r.clone(), indent_paste(text, indent, false, spaces, width))
            }
        })
        .collect();
    if keep_carets {
        b.replace_keeping_selections(edits);
    } else {
        b.replace_each(edits);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, want: impl Fn(usize) -> bool) -> String {
        let syn = c_like("rs").unwrap();
        let mut lines: Vec<String> = text.split('\n').map(String::from).collect();
        for (l, n, new) in reindent(text.split('\n'), &syn, "    ", want) {
            lines[l] = new + &lines[l][n..];
        }
        lines.join("\n")
    }

    #[test]
    fn c_like_takes_brace_languages_only() {
        for ext in [
            "rs", "c", "cpp", "js", "ts", "go", "java", "cs", "json", "css",
        ] {
            assert!(c_like(ext).is_some(), "{ext}");
        }
        for ext in ["py", "md", "txt", "sql", "lua", "html", "rb", ""] {
            assert!(c_like(ext).is_none(), "{ext}");
        }
    }

    #[test]
    fn indents_by_bracket_depth() {
        let src = "fn a() {\nlet x = [\n1,\n];\n      if y {\nz();\n}\n}";
        let want =
            "fn a() {\n    let x = [\n        1,\n    ];\n    if y {\n        z();\n    }\n}";
        assert_eq!(run(src, |_| true), want);
    }

    #[test]
    fn brackets_opened_on_one_line_count_once() {
        let src = "foo(function() {\nbar();\n});";
        assert_eq!(run(src, |_| true), "foo(function() {\n    bar();\n});");
    }

    #[test]
    fn else_stays_at_the_outer_level() {
        let src = "if a {\nb();\n    } else {\nc();\n}";
        assert_eq!(
            run(src, |_| true),
            "if a {\n    b();\n} else {\n    c();\n}"
        );
    }

    #[test]
    fn brackets_in_strings_and_comments_do_not_count() {
        let src = "fn a() {\nlet s = \"{(\"; // [\n/* { */ x();\n}";
        assert_eq!(
            run(src, |_| true),
            "fn a() {\n    let s = \"{(\"; // [\n    /* { */ x();\n}"
        );
    }

    #[test]
    fn lines_inside_a_block_comment_or_string_keep_their_whitespace() {
        let src = "fn a() {\n/* one\n   two {\n*/\nlet s = \"a\n  b\";\n}";
        let want = "fn a() {\n    /* one\n   two {\n*/\n    let s = \"a\n  b\";\n}";
        assert_eq!(run(src, |_| true), want);
    }

    #[test]
    fn blank_lines_stay_as_they_are() {
        let src = "{\n\n   \nx\n}";
        assert_eq!(run(src, |_| true), "{\n\n   \n    x\n}");
    }

    #[test]
    fn only_wanted_lines_change_but_depth_comes_from_the_whole_file() {
        let src = "mod m {\nfn a() {\nx();\ny();\n}\n}";
        assert_eq!(
            run(src, |l| l == 3),
            "mod m {\nfn a() {\nx();\n        y();\n}\n}"
        );
    }

    #[test]
    fn tabs_unit_and_unchanged_lines_make_no_edit() {
        let syn = c_like("c").unwrap();
        let edits = reindent("{\n\tx;\n  y;\n}".split('\n'), &syn, "\t", |_| true);
        assert_eq!(edits, vec![(2, 2, "\t".to_string())]);
    }

    #[test]
    fn paste_moves_a_whole_line_block_to_the_caret_indent() {
        let got = indent_paste("if a {\n    b();\n}\n", "    ", true, true, 4);
        assert_eq!(got, "    if a {\n        b();\n    }\n");
    }

    #[test]
    fn paste_ignores_an_unindented_first_line_copied_from_mid_line() {
        let got = indent_paste("if a {\n        b();\n    }", "  ", false, true, 4);
        assert_eq!(got, "if a {\n      b();\n  }");
    }

    #[test]
    fn paste_outdents_and_writes_tabs_with_leftover_spaces() {
        assert_eq!(
            indent_paste("        a\n            b", "", true, true, 4),
            "a\n    b"
        );
        assert_eq!(
            indent_paste("    x\n      y", "\t", true, false, 4),
            "\tx\n\t  y"
        );
    }

    #[test]
    fn paste_measures_tabs_in_columns_and_leaves_blank_lines_empty() {
        assert_eq!(
            indent_paste("\ta\n\n   \n\t\tb", "  ", true, true, 4),
            "  a\n\n\n      b"
        );
    }

    #[test]
    fn paste_keeps_a_single_line_as_it_is() {
        assert_eq!(indent_paste("  foo", "    ", false, true, 4), "  foo");
    }

    fn pasted(text: &str, clip: &str) -> String {
        let mut b = Buffer::from_str(&text.replace('|', ""));
        b.set_selection(crate::buffer::Selection::caret(text.find('|').unwrap()));
        paste_indented(&mut b, clip, true, 4);
        let caret = b.sel.head;
        let mut out = b.rope().to_string();
        out.insert(caret, '|');
        out
    }

    #[test]
    fn paste_at_an_indented_blank_line_indents_every_line() {
        let got = pasted("fn a() {\n    |\n}", "x();\nif y {\n  z();\n}");
        assert_eq!(got, "fn a() {\n    x();\n    if y {\n      z();\n    }|\n}");
    }

    #[test]
    fn paste_after_text_leaves_the_first_line_alone() {
        let got = pasted("    let v = |;", "vec![\n  1,\n]");
        assert_eq!(got, "    let v = vec![\n      1,\n    ]|;");
    }

    #[test]
    fn paste_of_whole_lines_goes_above_the_caret_line_and_the_caret_stays() {
        let got = pasted("{\n    fo|o\n}", "a\n  b\n");
        assert_eq!(got, "{\n    a\n      b\n    fo|o\n}");
    }

    #[test]
    fn paste_and_indent_is_one_undo_step() {
        let mut b = Buffer::from_str("{\n    \n}");
        b.set_selection(crate::buffer::Selection::caret(6));
        paste_indented(&mut b, "a\nb", true, 4);
        assert_eq!(b.rope().to_string(), "{\n    a\n    b\n}");
        b.undo();
        assert_eq!(b.rope().to_string(), "{\n    \n}");
    }

    #[test]
    fn paste_and_indent_at_several_carets_leaves_a_caret_after_each() {
        let mut b = Buffer::from_str("{\n  \n}\n{\n        \n}");
        b.set_selection(crate::buffer::Selection::caret(4));
        b.add_cursor(17);
        paste_indented(&mut b, "x\n  y\nz", true, 4);
        assert_eq!(
            b.rope().to_string(),
            "{\n  x\n    y\n  z\n}\n{\n        x\n          y\n        z\n}"
        );
        let carets: Vec<usize> = b.selections().iter().map(|s| s.head).collect();
        assert_eq!(carets, [15, 51]);
        b.undo();
        assert_eq!(b.rope().to_string(), "{\n  \n}\n{\n        \n}");
    }

    #[test]
    fn reindent_buffer_follows_the_rope_lines_and_is_one_undo_step() {
        // A form feed is a line break to the rope: line numbers must still match.
        let src = "{\n\u{c}\n  x;\ny;\n}";
        let mut b = Buffer::from_str(src);
        let syn = c_like("c").unwrap();
        reindent_buffer(&mut b, &syn);
        assert_eq!(b.rope().to_string(), "{\n\u{c}\n    x;\n    y;\n}");
        b.undo();
        assert_eq!(b.rope().to_string(), src);
        // Only the selected line: "y;" (line 4), selected to the start of the next line.
        let at = src.find("y;").unwrap();
        b.set_selection(crate::buffer::Selection {
            anchor: at,
            head: at + 3,
        });
        reindent_buffer(&mut b, &syn);
        assert_eq!(b.rope().to_string(), "{\n\u{c}\n  x;\n    y;\n}");
    }

    #[test]
    fn paste_keeps_a_block_copied_from_column_zero_without_its_last_break() {
        let got = indent_paste("for x in y:\n    print(x)", "    ", true, true, 4);
        assert_eq!(got, "    for x in y:\n        print(x)");
    }
}
