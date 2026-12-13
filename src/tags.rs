//! HTML/XML tag tools (Sublime's Close Tag, Expand Selection to Tag, Wrap With Tag).

use crate::buffer::Buffer;
use std::ops::Range;

gpui::actions!(tag, [CloseTag, ExpandSelectionToTag, WrapSelectionWithTag]);

/// Wrap Selection With Tag: both names are field 1, so typing renames them together.
pub const WRAP_SNIPPET: &str = "<${1:p}>$SELECTION</${1:p}>";

/// Extensions whose typed `</` completes the closing tag.
pub fn is_markup(ext: &str) -> bool {
    matches!(
        ext,
        "html" | "htm" | "xhtml" | "xml" | "svg" | "xsl" | "xslt" | "vue" | "plist"
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Open,
    Close,
    SelfClose,
}

struct Tag {
    range: Range<usize>,
    name: String,
    kind: Kind,
}

/// HTML elements with no close tag. An explicit close still pops them (XML's `<link>`).
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

fn starts(c: &[char], i: usize, pat: &str) -> bool {
    pat.chars()
        .enumerate()
        .all(|(k, p)| c.get(i + k).is_some_and(|x| x.eq_ignore_ascii_case(&p)))
}

/// Just past the first `pat` at or after `i`, or the end.
fn past(c: &[char], i: usize, pat: &str) -> usize {
    (i..c.len())
        .find(|&j| starts(c, j, pat))
        .map_or(c.len(), |j| j + pat.chars().count())
}

/// Tolerant tag scanner: comments, `<!...>`, `<?...?>` and CDATA are skipped, a stray `<`
/// is text, script/style bodies are raw text. Every step moves forward.
fn scan(c: &[char]) -> Vec<Tag> {
    let (mut tags, mut i, mut quotes) = (vec![], 0, true);
    while i < c.len() {
        if c[i] != '<' {
            i += 1;
            continue;
        }
        if starts(c, i, "<!--") {
            i = past(c, i + 4, "-->");
            continue;
        }
        if starts(c, i, "<![CDATA[") {
            i = past(c, i + 9, "]]>");
            continue;
        }
        if matches!(c.get(i + 1), Some('!' | '?')) {
            i = past(c, i + 2, ">");
            continue;
        }
        let close = c.get(i + 1) == Some(&'/');
        let ns = i + 1 + usize::from(close);
        if !c.get(ns).is_some_and(|ch| ch.is_alphabetic()) {
            i += 1;
            continue;
        }
        let mut j = ns;
        while j < c.len() && (c[j].is_alphanumeric() || matches!(c[j], '-' | '_' | ':' | '.')) {
            j += 1;
        }
        let name: String = c[ns..j].iter().collect();
        let mut quote = None;
        let end = loop {
            let Some(&ch) = c.get(j) else { break None };
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => {}
                None if quotes && (ch == '"' || ch == '\'') => quote = Some(ch),
                None if ch == '>' => break Some(j + 1),
                None if ch == '<' => break None,
                None => {}
            }
            j += 1;
        };
        let Some(end) = end else {
            if quote.is_some() {
                // An unclosed quote: rescan from here on without quotes rather than lose the rest.
                quotes = false;
            } else {
                i = j.max(i + 1);
            }
            continue;
        };
        let before_gt = c[ns..end - 1].iter().rev().find(|ch| !ch.is_whitespace());
        let kind = match (close, before_gt == Some(&'/')) {
            (true, _) => Kind::Close,
            (_, true) => Kind::SelfClose,
            _ => Kind::Open,
        };
        let raw = kind == Kind::Open
            && (name.eq_ignore_ascii_case("script") || name.eq_ignore_ascii_case("style"));
        let next = if raw {
            let pat = format!("</{name}");
            (end..c.len())
                .find(|&k| starts(c, k, &pat))
                .unwrap_or(c.len())
        } else {
            end
        };
        tags.push(Tag {
            range: i..end,
            name,
            kind,
        });
        i = next;
    }
    tags
}

/// Matched (open, close) tag indices, and the open tags left unclosed (innermost last).
/// A close tag pops through unclosed tags to its match; one with no match is ignored.
fn pair(tags: &[Tag]) -> (Vec<(usize, usize)>, Vec<usize>) {
    let (mut pairs, mut stack) = (vec![], Vec::<usize>::new());
    for (k, t) in tags.iter().enumerate() {
        match t.kind {
            Kind::Open => stack.push(k),
            Kind::Close => {
                let same = |&o: &usize| tags[o].name.eq_ignore_ascii_case(&t.name);
                if let Some(s) = stack.iter().rposition(same) {
                    pairs.push((stack[s], k));
                    stack.truncate(s);
                }
            }
            Kind::SelfClose => {}
        }
    }
    (pairs, stack)
}

/// Name of the innermost open tag before char `pos` with no close tag before `pos`.
pub fn unclosed_before(text: &str, pos: usize) -> Option<String> {
    let c: Vec<char> = text.chars().take(pos).collect();
    let tags = scan(&c);
    let (_, open) = pair(&tags);
    open.iter()
        .rev()
        .map(|&k| &tags[k].name)
        .find(|n| !VOID.iter().any(|v| v.eq_ignore_ascii_case(n)))
        .cloned()
}

/// The smallest tag contents or whole element that strictly contains `sel`.
pub fn expand_to_tag(text: &str, sel: Range<usize>) -> Option<Range<usize>> {
    let c: Vec<char> = text.chars().collect();
    let tags = scan(&c);
    let (pairs, _) = pair(&tags);
    pairs
        .iter()
        .flat_map(|&(o, e)| {
            let (o, e) = (&tags[o].range, &tags[e].range);
            [o.end..e.start, o.start..e.end]
        })
        .filter(|r| r.start <= sel.start && sel.end <= r.end && *r != sel)
        .min_by_key(|r| r.len())
}

/// Close-tag insertions at the carets; `only_after_slash`: just the carets right after `</`.
fn closings(b: &Buffer, only_after_slash: bool) -> Vec<(Range<usize>, String)> {
    let after_slash = |p: usize| p >= 2 && b.slice(p - 2..p) == "</";
    // Runs on every `/` typed: skip copying the text when no caret follows `</`.
    if only_after_slash && !b.selections().iter().any(|s| after_slash(s.head)) {
        return vec![];
    }
    let text = b.rope().to_string();
    let mut edits: Vec<(Range<usize>, String)> = vec![];
    for s in b.selections() {
        let p = s.head;
        let slash = after_slash(p);
        if only_after_slash && !slash {
            continue;
        }
        let Some(name) = unclosed_before(&text, if slash { p - 2 } else { p }) else {
            continue;
        };
        let t = if slash {
            format!("{name}>")
        } else {
            format!("</{name}>")
        };
        edits.push((p..p, t));
    }
    edits
}

fn insert_all(b: &mut Buffer, mut edits: Vec<(Range<usize>, String)>) {
    edits.sort_by_key(|(r, _)| r.start);
    edits.dedup_by_key(|(r, _)| r.start);
    if !edits.is_empty() {
        b.replace_keeping_selections(edits);
    }
}

/// Close Tag: at each caret, `</name>` for the nearest unclosed tag (just `name>` after `</`).
pub fn close_tag(b: &mut Buffer) {
    let edits = closings(b, false);
    insert_all(b, edits);
}

/// After typing `/`: complete `</` to `</name>` at each caret right after `</`.
pub fn complete_close(b: &mut Buffer) {
    let edits = closings(b, true);
    insert_all(b, edits);
}

/// Expand Selection to Tag for every selection; ones not inside an element stay.
pub fn expand_selection(b: &mut Buffer) {
    let text = b.rope().to_string();
    let ranges: Vec<_> = (b.selections().iter())
        .map(|s| expand_to_tag(&text, s.range()).unwrap_or(s.range()))
        .collect();
    b.select_ranges(&ranges);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Selection;

    fn at(s: &str) -> (String, usize) {
        let i = s.find('|').unwrap();
        (s.replace('|', ""), s[..i].chars().count())
    }

    fn unclosed(s: &str) -> Option<String> {
        let (t, p) = at(s);
        unclosed_before(&t, p)
    }

    #[test]
    fn unclosed_finds_innermost_open_tag() {
        assert_eq!(unclosed("<div><p>hi|").as_deref(), Some("p"));
        assert_eq!(unclosed("<div><p>hi</p>|").as_deref(), Some("div"));
        assert_eq!(unclosed("<div></div>|"), None);
        assert_eq!(unclosed("plain | text"), None);
        assert_eq!(unclosed("<UL><li>a</LI>|").as_deref(), Some("UL"));
    }

    #[test]
    fn unclosed_skips_void_self_closing_comments_and_decls() {
        let s = "<?xml version=\"1.0\"?><!DOCTYPE html><div><br><img src=\"a>b\"><x/>\
                 <!-- <span> --><input type=text>|";
        assert_eq!(unclosed(s).as_deref(), Some("div"));
        assert_eq!(unclosed("<a><![CDATA[<b>]]>|").as_deref(), Some("a"));
        assert_eq!(
            unclosed("<script>if (a<b) x = '<p>'</script>|"),
            None,
            "script body is raw text"
        );
    }

    #[test]
    fn unclosed_ignores_a_tag_the_caret_is_inside() {
        assert_eq!(unclosed("<div><p cl|ass=x>").as_deref(), Some("div"));
    }

    #[test]
    fn void_name_closed_explicitly_still_pops() {
        // XML may use `<link>` with content.
        assert_eq!(unclosed("<rss><link>x</link>|").as_deref(), Some("rss"));
    }

    #[test]
    fn unclosed_counts_chars_not_bytes() {
        assert_eq!(unclosed("<p>é<b>é|").as_deref(), Some("b"));
    }

    fn expand(s: &str) -> Option<String> {
        let t = s.replace(['[', ']'], "");
        let a = s.find('[').unwrap();
        let b = s.find(']').unwrap() - 1;
        let sel = s[..a].chars().count()..s[..b].chars().count();
        expand_to_tag(&t, sel).map(|r| t.chars().skip(r.start).take(r.len()).collect())
    }

    #[test]
    fn expand_selects_contents_then_element_then_outward() {
        let doc = "<div><p>héllo</p></div>";
        assert_eq!(
            expand("<div><p>hé[]llo</p></div>").as_deref(),
            Some("héllo")
        );
        assert_eq!(
            expand("<div><p>[héllo]</p></div>").as_deref(),
            Some("<p>héllo</p>")
        );
        assert_eq!(expand("<div>[<p>héllo</p>]</div>").as_deref(), Some(doc));
        assert_eq!(expand(&format!("[{doc}]")), None);
        assert_eq!(expand("<p>[]</p>").as_deref(), Some("<p></p>"));
        assert_eq!(expand("<div><br>[]</div>").as_deref(), Some("<br>"));
    }

    #[test]
    fn expand_from_inside_an_open_tag_takes_the_element() {
        assert_eq!(
            expand("<a hr[]ef=x>t</a>").as_deref(),
            Some("<a href=x>t</a>")
        );
    }

    #[test]
    fn expand_skips_unmatched_tags() {
        assert_eq!(expand("<div><p>a[]</div>").as_deref(), Some("<p>a"));
    }

    /// Tiny LCG: fuzz-ish markup must never panic, hang or go out of bounds.
    #[test]
    fn fuzz_never_panics() {
        let alphabet: Vec<char> = "<>/!-?\"' aébr=\n[]CDATpx".chars().collect();
        let mut seed = 0x2545_f491_u64;
        for _ in 0..300 {
            let len = (seed >> 33) as usize % 40;
            let s: String = (0..len)
                .map(|_| {
                    seed = seed
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    alphabet[(seed >> 33) as usize % alphabet.len()]
                })
                .collect();
            let n = s.chars().count();
            for p in 0..=n {
                let _ = unclosed_before(&s, p);
                for q in p..=n {
                    if let Some(r) = expand_to_tag(&s, p..q) {
                        assert!(
                            r.start <= p && q <= r.end && r.end <= n && r != (p..q),
                            "{s:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn big_malformed_input_stays_fast() {
        for unit in [
            "<a \"", "<", "<!", "<a<b", "<script>", "<p>", "</q>", "<!--",
        ] {
            let s = unit.repeat(20_000);
            let n = s.chars().count();
            let _ = unclosed_before(&s, n);
            let _ = expand_to_tag(&s, n / 2..n / 2);
        }
    }

    fn sels(b: &Buffer) -> Vec<String> {
        b.selections().iter().map(|s| b.slice(s.range())).collect()
    }

    #[test]
    fn close_tag_inserts_at_every_caret() {
        let mut b = Buffer::from_str("<ul><li>a\n<li>b\n");
        b.select_ranges(&[9..9, 15..15]);
        close_tag(&mut b);
        assert_eq!(b.text(), "<ul><li>a</li>\n<li>b</li>\n");
        assert_eq!(
            b.selections(),
            vec![Selection::caret(14), Selection::caret(25)]
        );
        b.undo();
        assert_eq!(b.text(), "<ul><li>a\n<li>b\n");
    }

    #[test]
    fn close_tag_after_lt_slash_adds_only_the_name() {
        let mut b = Buffer::from_str("<div>x</");
        b.set_selection(Selection::caret(8));
        close_tag(&mut b);
        assert_eq!(b.text(), "<div>x</div>");
    }

    #[test]
    fn typing_lt_slash_completes_the_tag() {
        let mut b = Buffer::from_str("<div><p>x");
        b.set_selection(Selection::caret(9));
        b.type_text("<");
        b.type_text("/");
        complete_close(&mut b);
        assert_eq!(b.text(), "<div><p>x</p>");
        assert_eq!(b.selections(), vec![Selection::caret(13)]);
        // Only right after `</`.
        b.type_text("/");
        complete_close(&mut b);
        assert_eq!(b.text(), "<div><p>x</p>/");
    }

    #[test]
    fn expand_selection_repeats_outward() {
        let mut b = Buffer::from_str("<div><p>hi</p></div>");
        b.set_selection(Selection::caret(9));
        expand_selection(&mut b);
        assert_eq!(sels(&b), vec!["hi"]);
        expand_selection(&mut b);
        assert_eq!(sels(&b), vec!["<p>hi</p>"]);
        expand_selection(&mut b);
        // The div's contents equal the p element, so the next step is the div.
        assert_eq!(sels(&b), vec!["<div><p>hi</p></div>"]);
    }

    #[test]
    fn wrap_snippet_links_both_names_and_keeps_the_text() {
        let mut b = Buffer::from_str("  a\n  b");
        let s = crate::snippets::expand(
            &mut b,
            WRAP_SNIPPET,
            std::slice::from_ref(&(2..7)),
            "",
            "    ",
            true,
        );
        assert!(s.is_some());
        assert_eq!(b.text(), "  <p>a\n  b</p>");
        assert_eq!(sels(&b), vec!["p", "p"]);
        b.type_text("d");
        b.type_text("i");
        assert_eq!(b.text(), "  <di>a\n  b</di>");
    }
}
