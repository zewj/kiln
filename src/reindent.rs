//! Reindent Lines (by bracket depth, for C-like languages) and Paste and Indent.

use crate::editor::Editor;
use crate::fold::{St, Syntax, lex, syntax_for};
use gpui::Context;
use std::ops::Range;

gpui::actions!(editor, [ReindentLines]);

/// The lexer syntax for Reindent Lines, if `ext` is a C-like bracket language: `/* */`
/// comments and brackets (C, C++, C#, Java, JS/TS, Go, Rust, JSON, CSS...), not SQL.
pub fn c_like(ext: &str) -> Option<Syntax> {
    let syn = syntax_for(Some(ext));
    (syn.brackets && syn.block == Some(("/*", "*/")) && matches!(syn.line, "//" | ""))
        .then_some(syn)
}

/// Indent changes Reindent Lines makes to the lines of `text` that `want` picks: each is
/// (line, chars of old indent, new indent). Depth counts the lines holding an unclosed bracket,
/// so `foo(function() {` indents its body once. Lines that start inside a string or comment
/// and blank lines are left alone.
pub fn reindent(
    text: &str,
    syn: &Syntax,
    unit: &str,
    want: impl Fn(usize) -> bool,
) -> Vec<(usize, usize, String)> {
    // The line each still-open bracket opened on, innermost last.
    let (mut open, mut st, mut out) = (Vec::<usize>::new(), St::Code, vec![]);
    for (l, line) in text.split('\n').enumerate() {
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
    ed.act(cx, |b| {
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
        let text = b.rope().to_string();
        let want = |l| picked.is_empty() || picked.iter().any(|r: &Range<usize>| r.contains(&l));
        let edits: Vec<_> = (reindent(&text, &syn, &unit, want).into_iter())
            .map(|(l, n, new)| (b.line_start(l)..b.line_start(l) + n, new))
            .collect();
        if !edits.is_empty() {
            b.replace_keeping_selections(edits);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, want: impl Fn(usize) -> bool) -> String {
        let syn = c_like("rs").unwrap();
        let mut lines: Vec<String> = text.split('\n').map(String::from).collect();
        for (l, n, new) in reindent(text, &syn, "    ", want) {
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
        let edits = reindent("{\n\tx;\n  y;\n}", &syn, "\t", |_| true);
        assert_eq!(edits, vec![(2, 2, "\t".to_string())]);
    }
}
