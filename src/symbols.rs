//! Symbols of a buffer for Goto Symbol: one line-based regex pass per language, no parsing.

use regex::Regex;
use std::sync::LazyLock;

/// Most symbols one buffer yields.
pub const LIMIT: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    /// 0-based line.
    pub line: usize,
    /// What the picker shows, e.g. "fn open" or "struct Tabs".
    pub name: String,
}

/// Symbols in `text_lines` ((0-based line, text) pairs), picked by the file extension `ext`.
/// Unknown extensions yield nothing.
pub fn symbols<S: AsRef<str>>(
    text_lines: impl Iterator<Item = (usize, S)>,
    ext: &str,
) -> Vec<Symbol> {
    let Some(lang) = Lang::from_ext(ext) else {
        return vec![];
    };
    let mut in_fence = false;
    let mut out = vec![];
    for (line, text) in text_lines {
        if out.len() >= LIMIT {
            break;
        }
        let text = text.as_ref().trim_end();
        let name = match lang {
            Lang::Rust => rust(text),
            Lang::Python => python(text),
            Lang::Js => js(text),
            Lang::Go => go(text),
            Lang::C => c(text),
            Lang::Markdown => markdown(text, &mut in_fence),
        };
        if let Some(name) = name {
            out.push(Symbol { line, name });
        }
    }
    out
}

/// Whether files with extension `ext` can yield symbols.
pub fn supported(ext: &str) -> bool {
    Lang::from_ext(ext).is_some()
}

/// The identifier a symbol's `name` defines ("fn open" -> "open", "int *main" -> "main"), for
/// Goto Definition. `impl` blocks and markdown headings define none.
pub fn ident(name: &str) -> Option<&str> {
    if name.starts_with("impl ") || name.starts_with('#') {
        return None;
    }
    let last = name.rsplit([' ', '*', '&']).next()?;
    last.rsplit("::").next().filter(|s| !s.is_empty())
}

#[derive(Clone, Copy)]
enum Lang {
    Rust,
    Python,
    Js,
    Go,
    C,
    Markdown,
}

impl Lang {
    fn from_ext(ext: &str) -> Option<Self> {
        Some(match ext.to_ascii_lowercase().as_str() {
            "rs" => Lang::Rust,
            "py" | "pyw" | "pyi" => Lang::Python,
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => Lang::Js,
            "go" => Lang::Go,
            "c" | "h" | "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => Lang::C,
            "md" | "markdown" => Lang::Markdown,
            _ => return None,
        })
    }
}

/// A regex compiled on first use.
macro_rules! re {
    ($pat:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
        &*RE
    }};
}

/// "kind name" from the first two capture groups.
fn kind_name(re: &Regex, text: &str) -> Option<String> {
    let c = re.captures(text)?;
    Some(format!("{} {}", &c[1], &c[2]))
}

fn rust(text: &str) -> Option<String> {
    // Every pattern below starts with one of these after the indent (`\s` is `is_whitespace`);
    // checking first skips the regexes on most lines.
    const FIRST: [&str; 14] = [
        "pub",
        "const",
        "async",
        "unsafe",
        "extern",
        "fn",
        "struct",
        "enum",
        "trait",
        "mod",
        "type",
        "static",
        "macro_rules",
        "impl",
    ];
    let t = text.trim_start();
    if !FIRST.iter().any(|w| t.starts_with(w)) {
        return None;
    }
    rust_any(text)
}

/// `rust` without its first-word check.
fn rust_any(text: &str) -> Option<String> {
    if let Some(c) = re!(
        r#"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:const|async|unsafe|extern(?:\s+"[^"]*")?)\s+)*fn\s+([A-Za-z_]\w*)"#
    )
    .captures(text)
    {
        return Some(format!("fn {}", &c[1]));
    }
    if let Some(n) = kind_name(
        re!(
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?(struct|enum|trait|mod|type)\s+([A-Za-z_]\w*)"
        ),
        text,
    ) {
        return Some(n);
    }
    if let Some(n) = kind_name(
        re!(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(const|static)\s+(?:mut\s+)?([A-Za-z_]\w*)"),
        text,
    ) {
        return Some(n);
    }
    if let Some(c) = re!(r"^\s*macro_rules!\s*([A-Za-z_]\w*)").captures(text) {
        return Some(format!("macro_rules! {}", &c[1]));
    }
    let rest = re!(r"^\s*(?:unsafe\s+)?impl\b(.*)").captures(text)?;
    let head = skip_generics(rest.get(1)?.as_str());
    let head = head.split('{').next()?;
    let head = head.split(" where ").next()?.trim();
    let head = head.strip_suffix(" where").unwrap_or(head).trim();
    (!head.is_empty()).then(|| format!("impl {head}"))
}

/// `s` without a leading `<...>` generic list (nested brackets included).
fn skip_generics(s: &str) -> &str {
    let t = s.trim_start();
    if !t.starts_with('<') {
        return s;
    }
    let mut depth = 0;
    for (i, ch) in t.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return &t[i + 1..];
                }
            }
            _ => {}
        }
    }
    ""
}

fn python(text: &str) -> Option<String> {
    kind_name(re!(r"^\s*(?:async\s+)?(def|class)\s+([A-Za-z_]\w*)"), text)
}

fn js(text: &str) -> Option<String> {
    if let Some(c) =
        re!(r"^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)")
            .captures(text)
    {
        return Some(format!("function {}", &c[1]));
    }
    if let Some(c) =
        re!(r"^\s*(?:export\s+)?(?:default\s+)?(?:abstract\s+)?class\s+([A-Za-z_$][\w$]*)")
            .captures(text)
    {
        return Some(format!("class {}", &c[1]));
    }
    kind_name(
        re!(
            r"^\s*(?:export\s+)?(const|let|var)\s+([A-Za-z_$][\w$]*)\s*(?::[^=]*)?=\s*(?:async\s+)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*(?::[^=]*)?=>"
        ),
        text,
    )
}

fn go(text: &str) -> Option<String> {
    if let Some(c) = re!(r"^func\s+(?:\(([^)]*)\)\s*)?([A-Za-z_]\w*)").captures(text) {
        return Some(match c.get(1) {
            Some(recv) => {
                let ty = recv.as_str().split_whitespace().last().unwrap_or("");
                format!("func ({ty}) {}", &c[2])
            }
            None => format!("func {}", &c[2]),
        });
    }
    kind_name(re!(r"^(type)\s+([A-Za-z_]\w*)"), text)
}

fn c(text: &str) -> Option<String> {
    if let Some(n) = kind_name(
        re!(
            r"^\s*(?:typedef\s+)?(struct|class|enum(?:\s+class)?|union)\s+([A-Za-z_]\w*)\s*(?:[:{].*)?$"
        ),
        text,
    ) {
        return Some(n);
    }
    // Definitions start at column 0 with a return type, and don't end like a statement.
    if text.ends_with(';') {
        return None;
    }
    let c = re!(r"^([A-Za-z_][\w:<>,\*&\s]*?[\s\*&])([A-Za-z_~][\w:~]*)\s*\(").captures(text)?;
    let first = c[1].split_whitespace().next()?;
    const NOT_TYPES: &[&str] = &["return", "else", "case", "goto", "delete", "new", "throw"];
    const NOT_NAMES: &[&str] = &["if", "for", "while", "switch", "sizeof", "return", "catch"];
    if NOT_TYPES.contains(&first) || NOT_NAMES.contains(&&c[2]) {
        return None;
    }
    let head = c[1].split_whitespace().collect::<Vec<_>>().join(" ");
    let sep = if head.ends_with(['*', '&']) { "" } else { " " };
    Some(format!("{head}{sep}{}", &c[2]))
}

fn markdown(text: &str, in_fence: &mut bool) -> Option<String> {
    if text.trim_start().starts_with("```") || text.trim_start().starts_with("~~~") {
        *in_fence = !*in_fence;
        return None;
    }
    if *in_fence {
        return None;
    }
    let c = re!(r"^(#{1,6})\s+(.*?)(?:\s+#+)?\s*$").captures(text)?;
    (!c[2].is_empty()).then(|| format!("{} {}", &c[1], &c[2]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first-word check in `rust` drops only lines its regexes would not match: every
    /// line of this crate's sources, plus odd indents and near-misses.
    #[test]
    fn rust_first_word_check_drops_no_symbol() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
        let mut text = String::from(
            "\u{a0}fn a\n\u{3000}pub struct B\n\tunsafe impl C\n  impl<T> D\nfnx\n  r#fn e\n\
             pub(crate) static F: u8\nmacro_rules!g\n async  fn h\n type I = u8;\n",
        );
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            if path.extension().is_some_and(|x| x == "rs") {
                text += &std::fs::read_to_string(path).unwrap();
            }
        }
        let mut found = 0;
        for line in text.lines() {
            let line = line.trim_end();
            assert_eq!(rust(line), rust_any(line), "{line:?}");
            found += usize::from(rust(line).is_some());
        }
        assert!(found > 500, "{found}");
    }

    fn names(text: &str, ext: &str) -> Vec<(usize, String)> {
        let lines = text.lines().enumerate().map(|(i, l)| (i, l.to_string()));
        symbols(lines, ext)
            .into_iter()
            .map(|s| (s.line, s.name))
            .collect()
    }

    fn only_names(text: &str, ext: &str) -> Vec<String> {
        names(text, ext).into_iter().map(|(_, n)| n).collect()
    }

    #[test]
    fn rust_items_with_prefixes_and_indentation() {
        let src = "\
use std::fmt;
pub struct Tabs {
    items: Vec<u8>,
}
pub(crate) enum Kind { A }
trait Draw {}
mod tests {
    pub async fn open() {}
    unsafe fn raw() {}
    pub const fn fast() {}
    extern \"C\" fn ffi() {}
}
macro_rules! hello {
const MAX: usize = 3;
pub static mut COUNT: u32 = 0;
pub type Id = u32;
// fn commented() {}
let fn_like = 1;
";
        assert_eq!(
            names(src, "rs"),
            vec![
                (1, "struct Tabs".to_string()),
                (4, "enum Kind".to_string()),
                (5, "trait Draw".to_string()),
                (6, "mod tests".to_string()),
                (7, "fn open".to_string()),
                (8, "fn raw".to_string()),
                (9, "fn fast".to_string()),
                (10, "fn ffi".to_string()),
                (12, "macro_rules! hello".to_string()),
                (13, "const MAX".to_string()),
                (14, "static COUNT".to_string()),
                (15, "type Id".to_string()),
            ]
        );
    }

    #[test]
    fn rust_impl_blocks_are_readable() {
        let src = "\
impl<T> Tabs<T> {
impl<T: Into<String>> Foo<T> {
impl fmt::Display for Tabs {
    impl Clone for Inner where T: Clone {
unsafe impl Send for Ptr {}
";
        assert_eq!(
            only_names(src, "rs"),
            vec![
                "impl Tabs<T>",
                "impl Foo<T>",
                "impl fmt::Display for Tabs",
                "impl Clone for Inner",
                "impl Send for Ptr",
            ]
        );
    }

    #[test]
    fn python_defs_and_classes() {
        let src = "\
class Foo(Base):
    def bar(self):
        pass
    async def baz(self):
        pass
def top():
# def comment():
";
        assert_eq!(
            names(src, "py"),
            vec![
                (0, "class Foo".to_string()),
                (1, "def bar".to_string()),
                (3, "def baz".to_string()),
                (5, "def top".to_string()),
            ]
        );
    }

    #[test]
    fn js_and_ts_functions_classes_and_arrows() {
        let src = "\
export default async function load(url) {
class View extends Base {
export const handler = async (req, res) => {
const one = x => x + 1;
  const typed = (a: number): number => a;
const notFn = 5;
function* gen() {
";
        let want = vec![
            "function load",
            "class View",
            "const handler",
            "const one",
            "const typed",
            "function gen",
        ];
        assert_eq!(only_names(src, "js"), want);
        assert_eq!(only_names(src, "tsx"), want);
    }

    #[test]
    fn go_funcs_methods_and_types() {
        let src = "\
package main
func main() {
func (t *Tabs) Open(path string) error {
type Tabs struct {
    func inner() {}
";
        assert_eq!(
            only_names(src, "go"),
            vec!["func main", "func (*Tabs) Open", "type Tabs"]
        );
    }

    #[test]
    fn c_functions_at_column_zero_and_types() {
        let src = "\
#include <stdio.h>
int main(int argc, char **argv) {
static void *alloc(size_t n)
{
int prototype(void);
    if (x) {
else if (y) {
struct point {
typedef struct node {
class Widget : public Base {
enum class Color {
struct point *make(void) {
return foo(x);
";
        assert_eq!(
            only_names(src, "c"),
            vec![
                "int main",
                "static void *alloc",
                "struct point",
                "struct node",
                "class Widget",
                "enum class Color",
                "struct point *make",
            ]
        );
        assert_eq!(
            only_names("void Foo::bar() {", "cpp"),
            vec!["void Foo::bar"]
        );
    }

    #[test]
    fn markdown_headings_outside_fences() {
        let src = "\
# Title
text
## Install ##
```sh
# not a heading
```
###NoSpace
### Usage
";
        assert_eq!(
            names(src, "md"),
            vec![
                (0, "# Title".to_string()),
                (2, "## Install".to_string()),
                (7, "### Usage".to_string()),
            ]
        );
    }

    #[test]
    fn unknown_extension_is_empty() {
        assert!(names("fn main() {}", "txt").is_empty());
        assert!(names("fn main() {}", "").is_empty());
    }

    #[test]
    fn extension_case_is_ignored() {
        assert_eq!(only_names("fn main() {}", "RS"), vec!["fn main"]);
    }

    #[test]
    fn capped_at_limit() {
        let lines = (0..LIMIT + 50).map(|i| (i, format!("fn f{i}() {{}}")));
        assert_eq!(symbols(lines, "rs").len(), LIMIT);
    }

    #[test]
    fn ident_is_the_defined_name() {
        assert_eq!(ident("fn open"), Some("open"));
        assert_eq!(ident("struct Tabs"), Some("Tabs"));
        assert_eq!(ident("macro_rules! hello"), Some("hello"));
        assert_eq!(ident("func (*Server) Serve"), Some("Serve"));
        assert_eq!(ident("int *main"), Some("main"));
        assert_eq!(ident("const char &name"), Some("name"));
        assert_eq!(ident("void Foo::bar"), Some("bar"));
        assert_eq!(ident("Foo::~Foo"), Some("~Foo"));
        assert_eq!(ident("impl Display for Tabs"), None);
        assert_eq!(ident("impl Tabs"), None);
        assert_eq!(ident("## Install"), None);
    }

    #[test]
    fn supported_matches_from_ext() {
        assert!(supported("rs") && supported("TSX") && supported("md"));
        assert!(!supported("txt") && !supported(""));
    }
}
