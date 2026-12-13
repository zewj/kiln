//! Line diff for the incremental diff (Sublime's mini_diff): which lines of the buffer differ
//! from a reference text. Myers O(ND) on line hashes, after trimming the common ends.

use crate::buffer::Buffer;
use crate::encoding::Encoding;
use crate::highlight::MAX_FILE_CHARS;
use crate::settings::MiniDiff;
use ropey::Rope;
use std::{
    ops::Range,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// One changed region: `old` lines of the reference became `new` lines of the buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

/// What the gutter shows for a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Added,
    Modified,
    /// Lines were deleted just above this line.
    Deleted,
}

/// Past this much work (edit distance times the changed middle's length) the diff stops and
/// calls the whole middle one changed region.
const MAX_COST: usize = 50_000_000;
/// Edit distance cap: the backtracking trace grows with its square.
const MAX_D: usize = 2_000;
/// Context lines around each change in a unified diff.
const CONTEXT: usize = 3;

/// The changed regions turning `a` into `b`, in order; adjacent edits share a hunk.
pub fn diff<T: PartialEq>(a: &[T], b: &[T]) -> Vec<Hunk> {
    let pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[pre..], &b[pre..]);
    let suf = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a, b) = (&a[..a.len() - suf], &b[..b.len() - suf]);
    if a.is_empty() && b.is_empty() {
        return vec![];
    }
    let mut hunks = myers(a, b).unwrap_or_else(|| {
        vec![Hunk {
            old: 0..a.len(),
            new: 0..b.len(),
        }]
    });
    for h in &mut hunks {
        h.old = h.old.start + pre..h.old.end + pre;
        h.new = h.new.start + pre..h.new.end + pre;
    }
    hunks
}

/// Myers' O(ND) diff; None if it would cost more than the caps allow.
fn myers<T: PartialEq>(a: &[T], b: &[T]) -> Option<Vec<Hunk>> {
    let (n, m) = (a.len(), b.len());
    let max = n + m;
    let off = max as isize + 1;
    // v[k + off]: furthest x on diagonal k; trace[d]: v over k in -d..=d after round d.
    let mut v = vec![0usize; 2 * max + 3];
    let mut trace: Vec<Vec<usize>> = vec![];
    for d in 0..=max {
        if d > MAX_D || d.saturating_mul(max) > MAX_COST {
            return None;
        }
        let di = d as isize;
        for k in (-di..=di).step_by(2) {
            let i = (k + off) as usize;
            let mut x = if k == -di || (k != di && v[i - 1] < v[i + 1]) {
                v[i + 1]
            } else {
                v[i - 1] + 1
            };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            v[i] = x;
            if x >= n && y >= m {
                trace.push(v[(off - di) as usize..=(off + di) as usize].to_vec());
                return Some(backtrack(&trace, n, m));
            }
        }
        trace.push(v[(off - di) as usize..=(off + di) as usize].to_vec());
    }
    None
}

/// Walk the trace back from (n, m), collecting each step's edit into hunks.
fn backtrack(trace: &[Vec<usize>], n: usize, m: usize) -> Vec<Hunk> {
    let (mut x, mut y) = (n, m);
    let mut hunks: Vec<Hunk> = vec![];
    for d in (1..trace.len()).rev() {
        let (di, prev) = (d as isize, &trace[d - 1]);
        let get = |k: isize| prev[(k + di - 1) as usize];
        let k = x as isize - y as isize;
        let down = k == -di || (k != di && get(k - 1) < get(k + 1));
        let pk = if down { k + 1 } else { k - 1 };
        let px = get(pk);
        let py = (px as isize - pk) as usize;
        // The edit: insert b[py] (down) or delete a[px], at (px, py).
        let (old, new) = if down {
            (px..px, py..py + 1)
        } else {
            (px..px + 1, py..py)
        };
        match hunks.last_mut() {
            Some(h) if h.old.start == old.end && h.new.start == new.end => {
                h.old.start = old.start;
                h.new.start = new.start;
            }
            _ => hunks.push(Hunk { old, new }),
        }
        (x, y) = (px, py);
    }
    hunks.reverse();
    hunks
}

/// A hash per line, newline included, numbered as the rope numbers its lines.
pub fn line_hashes(rope: &Rope) -> Vec<u64> {
    use std::hash::{DefaultHasher, Hasher};
    rope.lines()
        .map(|l| {
            let mut h = DefaultHasher::new();
            for c in l.chunks() {
                h.write(c.as_bytes());
            }
            h.finish()
        })
        .collect()
}

/// `diff` of two texts by line, CRLF read as LF.
#[cfg(test)]
pub fn diff_text(old: &str, new: &str) -> Vec<Hunk> {
    let hashes = |s: &str| line_hashes(&Rope::from_str(&s.replace("\r\n", "\n")));
    diff(&hashes(old), &hashes(new))
}

/// Index of the first hunk that could touch `line` or later; an empty `new` counts as one line.
fn first_from(hunks: &[Hunk], line: usize) -> usize {
    hunks.partition_point(|h| h.new.end.max(h.new.start + 1) <= line)
}

/// The mark for buffer `lines`: added or modified if a change covers one of them, deleted if
/// lines went missing just above the first; a deletion further in marks the range modified.
pub fn mark_for(hunks: &[Hunk], lines: Range<usize>) -> Option<Mark> {
    let mut deleted = false;
    for h in hunks[first_from(hunks, lines.start)..]
        .iter()
        .take_while(|h| h.new.start < lines.end)
    {
        match (h.old.is_empty(), h.new.is_empty()) {
            (_, true) if h.new.start == lines.start => deleted = true,
            (_, true) => return Some(Mark::Modified),
            (true, false) => return Some(Mark::Added),
            (false, false) => return Some(Mark::Modified),
        }
    }
    deleted.then_some(Mark::Deleted)
}

/// The hunks `mark_for` marks on `lines`: one line, or a fold header and its folded lines.
pub fn hunks_in(hunks: &[Hunk], lines: Range<usize>) -> &[Hunk] {
    let from = first_from(hunks, lines.start);
    let n = hunks[from..].partition_point(|h| h.new.start < lines.end);
    &hunks[from..from + n]
}

/// The next hunk starting below `line` (or the previous one above it), wrapping around.
pub fn step(hunks: &[Hunk], line: usize, forward: bool) -> Option<&Hunk> {
    if forward {
        hunks.iter().find(|h| h.new.start > line).or(hunks.first())
    } else {
        hunks
            .iter()
            .rev()
            .find(|h| h.new.start < line)
            .or(hunks.last())
    }
}

/// The edit that puts hunk `h` of `new` back to `old`'s text: a char range of `new` and its
/// replacement. Lines carry their newlines, so the edit is plain line slices.
pub fn revert_edit(old: &Rope, new: &Rope, h: &Hunk) -> (Range<usize>, String) {
    let line = |r: &Rope, l: usize| r.line_to_char(l.min(r.len_lines()));
    let text = old
        .slice(line(old, h.old.start)..line(old, h.old.end))
        .to_string();
    (line(new, h.new.start)..line(new, h.new.end), text)
}

/// A unified diff (3 lines of context) from `old`, the file on disk, to `new`, the buffer;
/// empty if they match.
pub fn unified(name: &str, old: &str, new: &str) -> String {
    let (old, new) = (old.replace("\r\n", "\n"), new.replace("\r\n", "\n"));
    let ol: Vec<&str> = old.split_inclusive('\n').collect();
    let nl: Vec<&str> = new.split_inclusive('\n').collect();
    let hunks = diff(&ol, &nl);
    if hunks.is_empty() {
        return String::new();
    }
    let mut out = format!("--- {name} (on disk)\n+++ {name} (unsaved)\n");
    let range = |start: usize, len: usize| match len {
        0 => format!("{start},0"),
        1 => format!("{}", start + 1),
        _ => format!("{},{len}", start + 1),
    };
    let push = |out: &mut String, sign: char, line: &str| {
        out.push(sign);
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str("\n\\ No newline at end of file\n");
        }
    };
    let mut i = 0;
    while i < hunks.len() {
        let mut j = i;
        while j + 1 < hunks.len() && hunks[j + 1].old.start - hunks[j].old.end <= 2 * CONTEXT {
            j += 1;
        }
        let (first, last) = (&hunks[i], &hunks[j]);
        let before = CONTEXT.min(first.old.start).min(first.new.start);
        let after = CONTEXT
            .min(ol.len() - last.old.end)
            .min(nl.len() - last.new.end);
        let (os, oe) = (first.old.start - before, last.old.end + after);
        let (ns, ne) = (first.new.start - before, last.new.end + after);
        out.push_str(&format!(
            "@@ -{} +{} @@\n",
            range(os, oe - os),
            range(ns, ne - ns)
        ));
        let mut at = os;
        for h in &hunks[i..=j] {
            ol[at..h.old.start]
                .iter()
                .for_each(|l| push(&mut out, ' ', l));
            ol[h.old.clone()]
                .iter()
                .for_each(|l| push(&mut out, '-', l));
            nl[h.new.clone()]
                .iter()
                .for_each(|l| push(&mut out, '+', l));
            at = h.old.end;
        }
        ol[at..oe].iter().for_each(|l| push(&mut out, ' ', l));
        i = j + 1;
    }
    out
}

/// The reference text for the gutter marks and its line hashes; None when mini_diff is off.
/// `current`: the buffer's text when it matches the file (clean), else the file is read again.
/// Git mode reads `git show HEAD:./<name>` and falls back to that when git has no answer.
/// `forced`: the buffer's chosen encoding, if any, for reading the file or the commit.
pub fn load_base(
    mode: MiniDiff,
    path: Option<PathBuf>,
    current: Option<Rope>,
    forced: Option<Encoding>,
) -> Option<(Rope, Vec<u64>)> {
    let git = match (mode, &path) {
        (MiniDiff::Off, _) => return None,
        (MiniDiff::Git, Some(p)) => git_head(p, forced),
        _ => None,
    };
    let rope = git.or(current).or_else(|| {
        Some(
            Buffer::open_as(path.as_deref()?, forced)
                .ok()?
                .rope()
                .clone(),
        )
    })?;
    let hashes = line_hashes(&rope);
    Some((rope, hashes))
}

/// The committed text of `path`, or None if git is missing or doesn't track it. Decoded the
/// way the buffer opens the file; None rather than a lossy text if the bytes aren't valid in
/// `forced`, so Revert never writes replacement characters.
fn git_head(path: &Path, forced: Option<Encoding>) -> Option<Rope> {
    let (dir, name) = (path.parent()?, path.file_name()?.to_str()?);
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .args(["show", &format!("HEAD:./{name}")])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = match forced {
        Some(e) => crate::encoding::decode_as(&out.stdout, e).ok()?,
        None => crate::encoding::decode(out.stdout).0,
    };
    // The buffer's own line-ending normalisation, so unchanged lines hash the same.
    Some(Buffer::from_str(&text).rope().clone())
}

/// The buffer's hunks against a reference's line hashes; none for files too big to highlight.
pub fn buffer_hunks(base: &[u64], rope: &Rope) -> Vec<Hunk> {
    if rope.len_chars() > MAX_FILE_CHARS {
        return vec![];
    }
    diff(base, &line_hashes(rope))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(old: Range<usize>, new: Range<usize>) -> Hunk {
        Hunk { old, new }
    }

    #[test]
    fn same_text_has_no_hunks() {
        assert_eq!(diff_text("a\nb\n", "a\nb\n"), vec![]);
        assert_eq!(diff_text("", ""), vec![]);
    }

    #[test]
    fn insert_delete_modify() {
        assert_eq!(diff_text("a\nc\n", "a\nb\nc\n"), vec![h(1..1, 1..2)]);
        assert_eq!(diff_text("a\nb\nc\n", "a\nc\n"), vec![h(1..2, 1..1)]);
        assert_eq!(diff_text("a\nb\nc\n", "a\nX\nc\n"), vec![h(1..2, 1..2)]);
    }

    #[test]
    fn start_and_end_of_file() {
        assert_eq!(diff_text("b\nc\n", "a\nb\nc\n"), vec![h(0..0, 0..1)]);
        assert_eq!(diff_text("a\nb\nc\n", "b\nc\n"), vec![h(0..1, 0..0)]);
        assert_eq!(diff_text("a\nb\n", "a\nb\nc\n"), vec![h(2..2, 2..3)]);
        // A last line without a newline is a different line from the same text with one.
        assert_eq!(diff_text("a\nb", "a\nb\nc"), vec![h(1..2, 1..3)]);
    }

    #[test]
    fn empty_texts() {
        assert_eq!(diff_text("", "a\nb"), vec![h(0..1, 0..2)]);
        assert_eq!(diff_text("a\nb", ""), vec![h(0..2, 0..1)]);
    }

    #[test]
    fn crlf_is_normalised() {
        assert_eq!(diff_text("a\r\nb\r\nc\r\n", "a\nb\nc\n"), vec![]);
        assert_eq!(diff_text("a\r\nb\r\n", "a\nX\n"), vec![h(1..2, 1..2)]);
    }

    #[test]
    fn separate_changes_are_separate_hunks() {
        let old = "1\n2\n3\n4\n5\n6\n";
        let new = "1\nX\n3\n4\n6\nY\n";
        assert_eq!(
            diff_text(old, new),
            vec![h(1..2, 1..2), h(4..5, 4..4), h(6..6, 5..6)]
        );
    }

    #[test]
    fn generic_diff_is_minimal() {
        let a: Vec<char> = "abcabba".chars().collect();
        let b: Vec<char> = "cbabac".chars().collect();
        let hunks = diff(&a, &b);
        let changed: usize = hunks.iter().map(|h| h.old.len() + h.new.len()).sum();
        assert_eq!(changed, 5); // the classic Myers example: D = 5
    }

    #[test]
    fn marks() {
        let hunks = vec![h(1..1, 1..3), h(4..6, 5..6), h(8..9, 8..8)];
        assert_eq!(mark_for(&hunks, 0..1), None);
        assert_eq!(mark_for(&hunks, 1..2), Some(Mark::Added));
        assert_eq!(mark_for(&hunks, 2..3), Some(Mark::Added));
        assert_eq!(mark_for(&hunks, 5..6), Some(Mark::Modified));
        assert_eq!(mark_for(&hunks, 8..9), Some(Mark::Deleted));
        assert_eq!(mark_for(&hunks, 7..8), None);
        // A folded range with a deletion inside it is a changed range.
        assert_eq!(mark_for(&hunks, 7..10), Some(Mark::Modified));
        assert_eq!(mark_for(&hunks, 3..7), Some(Mark::Modified));
    }

    #[test]
    fn hunk_at_caret_line() {
        let hunks = vec![h(1..1, 1..3), h(8..9, 8..8)];
        assert_eq!(hunks_in(&hunks, 2..3), &hunks[..1]);
        assert_eq!(hunks_in(&hunks, 8..9), &hunks[1..]);
        assert_eq!(hunks_in(&hunks, 3..4), &[]);
        assert_eq!(hunks_in(&hunks, 0..10), &hunks[..]);
    }

    #[test]
    fn step_wraps() {
        let hunks = vec![h(1..1, 1..3), h(4..6, 5..6), h(8..9, 8..8)];
        assert_eq!(step(&hunks, 0, true), Some(&hunks[0]));
        assert_eq!(step(&hunks, 1, true), Some(&hunks[1]));
        assert_eq!(step(&hunks, 2, true), Some(&hunks[1]));
        assert_eq!(step(&hunks, 8, true), Some(&hunks[0]));
        assert_eq!(step(&hunks, 5, false), Some(&hunks[0]));
        assert_eq!(step(&hunks, 6, false), Some(&hunks[1]));
        assert_eq!(step(&hunks, 1, false), Some(&hunks[2]));
        assert_eq!(step(&[], 1, false), None);
    }

    /// Reverting every hunk, last first, gives back the reference exactly.
    fn reverts_to_reference(old: &str, new: &str) {
        let (o, mut n) = (Rope::from_str(old), Rope::from_str(new));
        let hunks = diff_text(old, new);
        for hk in hunks.iter().rev() {
            let (r, text) = revert_edit(&o, &n, hk);
            n.remove(r.clone());
            n.insert(r.start, &text);
        }
        assert_eq!(n.to_string(), old, "{old:?} <- {new:?}");
    }

    #[test]
    fn revert_restores_reference() {
        let cases = [
            ("a\nb\nc\n", "a\nX\nc\n"),
            ("a\nc\n", "a\nb\nc\n"),
            ("a\nb\nc\n", "a\nc\n"),
            ("a\nb", "a\nb\nc"),
            ("a\nb\nc", "a\nb"),
            ("a\nb\n", "a\nb"),
            ("a\nb", "a\nb\n"),
            ("a\nb\n", "a\nb\nc\n"),
            ("a\nb\nc\n", "a\nb\n"),
            ("", "x\ny\n"),
            ("x\ny\n", ""),
            ("1\n2\n3\n4\n5\n6\n", "1\nX\n3\n4\n6\nY\n"),
            ("b\nc\n", "a\nb\nc\n"),
            ("a\nb\nc\n", "b\nc\n"),
        ];
        for (old, new) in cases {
            reverts_to_reference(old, new);
        }
    }

    #[test]
    fn unified_diff() {
        assert_eq!(unified("f.txt", "a\nb\n", "a\nb\n"), "");
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
        let new = "1\n2\n3\n4\nX\n6\n7\n8\n9\n";
        assert_eq!(
            unified("f.txt", old, new),
            "--- f.txt (on disk)\n+++ f.txt (unsaved)\n@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+X\n 6\n 7\n 8\n"
        );
        assert_eq!(
            unified("f", "a", "a\n"),
            "--- f (on disk)\n+++ f (unsaved)\n@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+a\n"
        );
        assert_eq!(
            unified("f", "", "a\n"),
            "--- f (on disk)\n+++ f (unsaved)\n@@ -0,0 +1 @@\n+a\n"
        );
    }

    #[test]
    fn base_follows_mode() {
        let r = Rope::from_str("a\nb\n");
        assert!(load_base(MiniDiff::Off, None, Some(r.clone()), None).is_none());
        let (base, hashes) = load_base(MiniDiff::Saved, None, Some(r.clone()), None).unwrap();
        assert_eq!((base.to_string(), hashes.len()), ("a\nb\n".into(), 3));
        // Git mode without a path (or git) falls back to the saved text.
        assert!(load_base(MiniDiff::Git, None, Some(r), None).is_some());
        assert!(load_base(MiniDiff::Saved, None, None, None).is_none());
    }

    #[test]
    fn hashes_do_not_depend_on_chunking() {
        let text: String = (0..50)
            .map(|i| format!("{i} {}\n", "y".repeat(1500)))
            .collect();
        let mut built = Rope::new();
        for (i, c) in text.chars().enumerate() {
            built.insert_char(i, c);
        }
        assert!(built.chunks().count() > 50);
        assert_eq!(line_hashes(&built), line_hashes(&Rope::from_str(&text)));
    }

    #[test]
    fn diff_syntax_exists() {
        let b = Buffer::from_str("--- a\n+++ b\n");
        assert!(crate::highlight::Highlighter::forced(&b, "Diff").is_some());
    }

    #[test]
    fn huge_buffers_get_no_hunks() {
        let big = Rope::from_str(&"x".repeat(MAX_FILE_CHARS + 1));
        assert_eq!(buffer_hunks(&[1, 2], &big), vec![]);
    }

    #[test]
    #[ignore = "timing; run with -- --ignored"]
    fn big_file_few_changes_is_fast() {
        let old: String = (0..200_000)
            .map(|i| format!("line {i} of the file\n"))
            .collect();
        let mut lines: Vec<String> = old.lines().map(String::from).collect();
        lines[10] = "changed".into();
        lines.remove(100_000);
        lines.insert(150_000, "added".into());
        lines[199_000] = "changed too".into();
        let new = lines.join("\n") + "\n";
        let (o, n) = (Rope::from_str(&old), Rope::from_str(&new));
        let oh = line_hashes(&o);
        let t = std::time::Instant::now();
        let hunks = diff(&oh, &line_hashes(&n));
        let ms = t.elapsed().as_millis();
        assert_eq!(hunks.len(), 4);
        eprintln!("200k-line diff: {ms} ms");
        assert!(ms < 50, "{ms} ms");
    }
}

#[cfg(test)]
mod review5 {
    use super::*;
    #[test]
    fn rv_revert_every_hunk_restores_base() {
        let mut x: u64 = 88172645463325252;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n) as usize
        };
        for _ in 0..3000 {
            let pick = ["a", "b", "c", ""];
            let mk = |rnd: &mut dyn FnMut(u64) -> usize| {
                let n = rnd(6);
                let mut s: Vec<&str> = (0..n).map(|_| pick[rnd(4)]).collect::<Vec<_>>();
                let mut t = s.join("\n");
                if rnd(2) == 0 {
                    t.push('\n');
                }
                s.clear();
                t
            };
            let old = mk(&mut rnd);
            let new = mk(&mut rnd);
            let (or, mut nr) = (Rope::from_str(&old), Rope::from_str(&new));
            let hunks = diff(&line_hashes(&or), &line_hashes(&nr));
            for h in hunks.iter().rev() {
                let (r, t) = revert_edit(&or, &nr, h);
                nr.remove(r.clone());
                nr.insert(r.start, &t);
            }
            assert_eq!(nr.to_string(), old, "new {new:?}");
        }
    }
    #[test]
    fn revert_all_hunks_in_one_edit_restores_base() {
        let mut x: u64 = 0x2545f4914f6cdd1d;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n) as usize
        };
        let pick = ["a", "b", "c", ""];
        for _ in 0..3000 {
            let mut mk = || {
                let mut t = (0..rnd(6))
                    .map(|_| pick[rnd(4)])
                    .collect::<Vec<_>>()
                    .join("\n");
                if rnd(2) == 0 {
                    t.push('\n');
                }
                t
            };
            let (old, new) = (mk(), mk());
            let (or, nr) = (Rope::from_str(&old), Rope::from_str(&new));
            let edits: Vec<_> = diff(&line_hashes(&or), &line_hashes(&nr))
                .iter()
                .map(|h| revert_edit(&or, &nr, h))
                .collect();
            let mut b = Buffer::from_str(&new);
            b.replace_many(edits);
            assert_eq!(b.text(), old, "new {new:?}");
        }
    }
    #[test]
    fn rv_fold_header_mark_vs_revert() {
        let hunks = vec![Hunk {
            old: 8..9,
            new: 8..9,
        }];
        // Fold 7..=10 drawn on header 7: gutter shows a change, Revert at the caret finds none.
        assert_eq!(mark_for(&hunks, 7..11), Some(Mark::Modified));
        assert_eq!(
            hunks_in(&hunks, 7..11),
            &hunks[..],
            "revert on the marked fold header"
        );
        assert_eq!(hunks_in(&hunks, 7..8), &[]);
    }
    #[test]
    fn rv_git_head_non_utf8() {
        let d = std::env::temp_dir().join(format!("kiln-rv5-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .current_dir(&d)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{args:?}"
            );
        };
        git(&["init", "-q"]);
        let f = d.join("a.txt");
        std::fs::write(&f, b"caf\xe9\nline two\n").unwrap();
        git(&["add", "a.txt"]);
        git(&[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "x",
        ]);
        let disk = Buffer::open(&f).unwrap().rope().clone();
        let head = git_head(&f, None).unwrap();
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(disk.to_string(), "caf\u{e9}\nline two\n");
        assert_eq!(
            buffer_hunks(&line_hashes(&head), &disk),
            vec![],
            "head {:?}",
            head.to_string()
        );
    }
}

#[cfg(test)]
mod review5_fuzz {
    #[test]
    fn rv_fuzz_no_panic() {
        let alpha: Vec<char> = "a b\"'`\\\u{2019}\u{301}\u{1f600}\u{a0}${}:\n\r\t1_/X"
            .chars()
            .collect();
        let mut x: u64 = 1234567;
        let mut rnd = |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        let code = crate::spell::Mode::Code {
            comment: Some("//"),
            quotes: "\"'`",
        };
        let code2 = crate::spell::Mode::Code {
            comment: None,
            quotes: "\"",
        };
        for _ in 0..200000 {
            let n = rnd(13);
            let s: String = (0..n).map(|_| alpha[rnd(alpha.len())]).collect();
            let line = s.replace(['\n', '\r'], "");
            for m in [crate::spell::Mode::Prose, code, code2] {
                for (r, w) in crate::spell::line_words(&line, m) {
                    let got: String = line.chars().skip(r.start).take(r.len()).collect();
                    assert_eq!(got, w, "{line:?}");
                }
            }
            let v = crate::snippets::Vars {
                file_name: "f",
                selection: "s$",
                indent: " ",
                unit: "\t",
            };
            let r = crate::snippets::render(&s, &v);
            let len = r.text.chars().count();
            assert!(
                r.fields
                    .iter()
                    .all(|f| f.1.start <= f.1.end && f.1.end <= len),
                "{s:?}"
            );
            let t: String = (0..rnd(13)).map(|_| alpha[rnd(alpha.len())]).collect();
            crate::diff::unified("x", &s, &t);
            crate::commands2::snake_case(&s);
            crate::commands2::camel_case(&s);
            crate::commands2::pascal_case(&s);
            crate::commands2::kebab_case(&s);
        }
    }
    #[test]
    fn rv_spell_combining_split() {
        let w: Vec<_> =
            crate::spell::line_words("nai\u{308}ve cafe\u{301}", crate::spell::Mode::Prose)
                .into_iter()
                .map(|w| w.1)
                .collect();
        assert_eq!(w, ["nai\u{308}ve", "cafe\u{301}"]);
    }
}
