//! Git status for the sidebar and the status bar, like Sublime Text 4: the branch, and files
//! marked modified, staged, added, untracked or ignored. Runs the `git` CLI off the UI thread;
//! a folder that isn't a repository, or no git at all, shows nothing.

use gpui::{App, SharedString};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A file's or folder's state in the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// Changed in the working tree.
    Modified,
    /// Changed and staged, nothing more in the working tree.
    Staged,
    /// A new file, staged.
    Added,
    Untracked,
    Conflict,
    Ignored,
    /// A folder holding one of the above (not counting ignored files).
    Changed,
}

/// One folder's `git status`, keyed by paths relative to that folder.
#[derive(Debug, Default)]
pub struct Status {
    /// Branch name, or the short commit hash on a detached HEAD.
    pub branch: String,
    files: HashMap<PathBuf, Mark>,
    /// Collapsed `dir/` entries: an untracked or ignored folder and all under it.
    dirs: HashMap<PathBuf, Mark>,
    changed: HashSet<PathBuf>,
    pub modified: usize,
    pub added: usize,
}

impl Status {
    /// The mark for `rel`, a path relative to the queried folder.
    pub fn mark(&self, rel: &Path) -> Option<Mark> {
        if let Some(&m) = self.files.get(rel) {
            return Some(m);
        }
        if self.changed.contains(rel) {
            return Some(Mark::Changed);
        }
        rel.ancestors().find_map(|a| self.dirs.get(a).copied())
    }

    /// The status bar text: the branch, then counts of changed and new files.
    pub fn label(&self) -> String {
        let mut s = self.branch.clone();
        if self.modified > 0 {
            s += &format!("  ~{}", self.modified);
        }
        if self.added > 0 {
            s += &format!(
                "{}+{}",
                if self.modified > 0 { " " } else { "  " },
                self.added
            );
        }
        s
    }
}

/// `git status --porcelain=v1 -z -b` output, run in a folder `prefix` (`git rev-parse
/// --show-prefix`) deep in its repository. Detached HEAD leaves `branch` empty.
pub fn parse_status(out: &[u8], prefix: &str) -> Status {
    let mut s = Status::default();
    let mut fields = out.split(|&b| b == 0).map(String::from_utf8_lossy);
    while let Some(f) = fields.next() {
        if let Some(head) = f.strip_prefix("## ") {
            s.branch = parse_branch(head);
            continue;
        }
        if f.len() < 4 {
            continue;
        }
        let (x, y) = (f.as_bytes()[0], f.as_bytes()[1]);
        // Renames and copies, in the index or the work tree (` R` after `git add -N` and a
        // move), are followed by the original path.
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            fields.next();
        }
        let Some(path) = f.get(3..) else { continue };
        let mark = match (x, y) {
            (b'?', b'?') => Mark::Untracked,
            (b'!', b'!') => Mark::Ignored,
            (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => Mark::Conflict,
            (_, b'M' | b'D' | b'T' | b'R' | b'C') => Mark::Modified,
            (b'A', _) => Mark::Added,
            _ => Mark::Staged,
        };
        let dir = path.ends_with('/');
        // A `dir/` holding the queried folder covers all of it: the empty key.
        let rel = match path.strip_prefix(prefix) {
            Some(rel) => rel,
            None if dir && prefix.starts_with(path) => "",
            None => continue,
        };
        let key: PathBuf = rel.split('/').filter(|c| !c.is_empty()).collect();
        // An empty `dir/` key is the queried folder itself, wholly untracked or ignored.
        if key.as_os_str().is_empty() && !dir {
            continue;
        }
        match mark {
            Mark::Ignored => {}
            Mark::Untracked | Mark::Added => s.added += 1,
            _ => s.modified += 1,
        }
        if mark != Mark::Ignored {
            for a in key.ancestors().skip(1) {
                if a.as_os_str().is_empty() || !s.changed.insert(a.to_path_buf()) {
                    break;
                }
            }
        }
        if dir { &mut s.dirs } else { &mut s.files }.insert(key, mark);
    }
    s
}

/// The branch from `git status -b`'s header; empty on a detached HEAD.
fn parse_branch(head: &str) -> String {
    if head.starts_with("HEAD (no branch)") {
        return String::new();
    }
    let head = head
        .strip_prefix("No commits yet on ")
        .or_else(|| head.strip_prefix("Initial commit on "))
        .unwrap_or(head);
    head.split("...")
        .next()
        .unwrap_or_default()
        .split(' ')
        .next()
        .unwrap_or_default()
        .to_string()
}

/// The first line of a command's output, e.g. `git rev-parse --show-prefix`.
fn first_line(out: &[u8]) -> String {
    String::from_utf8_lossy(out)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

/// A `git` command in `dir` that opens no console window, takes no optional locks (so a
/// background status never blocks the user's own git commands) and runs no fsmonitor hook.
pub fn command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    // A repo's core.fsmonitor names a program git would run for a mere status.
    cmd.args(["-c", "core.fsmonitor=false"])
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// stdout of a successful `git args` in `dir`; None if git is missing or fails.
fn run(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = command(dir).args(args).output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// Debounces and coalesces refreshes: one git run at a time, a request during a run runs once
/// more after it, and results from before a `reset` (new folders, setting off) are dropped.
#[derive(Debug, Default)]
pub struct Sync {
    generation: u64,
    waiting: bool,
    running: bool,
    again: bool,
}

impl Sync {
    /// A refresh is wanted. True: start the debounce timer, then call `start`.
    pub fn request(&mut self) -> bool {
        if self.running {
            self.again = true;
            return false;
        }
        !std::mem::replace(&mut self.waiting, true)
    }

    /// The timer fired: the run begins. Returns its generation, for `finish`.
    pub fn start(&mut self) -> u64 {
        self.waiting = false;
        self.running = true;
        self.generation
    }

    /// The run of `generation` ended. Returns (keep its result, request again).
    pub fn finish(&mut self, generation: u64) -> (bool, bool) {
        self.running = false;
        (
            generation == self.generation,
            std::mem::take(&mut self.again),
        )
    }

    /// The timer fired but nothing will run (the setting is off).
    pub fn cancel(&mut self) {
        self.waiting = false;
    }

    /// Results of runs already started are stale.
    pub fn reset(&mut self) {
        self.generation += 1;
    }
}

/// The dot colour for a mark; None for ignored (dimmed instead) and folders (theme's dim).
pub fn color(m: Mark) -> Option<u32> {
    match m {
        Mark::Modified => Some(0xe5a54b),
        Mark::Staged | Mark::Added => Some(0x61afef),
        Mark::Untracked => Some(0x98c379),
        Mark::Conflict => Some(0xe06c75),
        Mark::Ignored | Mark::Changed => None,
    }
}

/// Status bar labels by folder; each sidebar publishes its own folders'.
#[derive(Default)]
struct Labels(Vec<(PathBuf, SharedString)>);

impl gpui::Global for Labels {}

/// Sets (or with None, drops) the label for files under `dir`.
pub fn publish(dir: &Path, label: Option<SharedString>, cx: &mut App) {
    let l = &mut cx.default_global::<Labels>().0;
    l.retain(|(d, _)| d != dir);
    l.extend(label.map(|s| (dir.to_path_buf(), s)));
}

/// The branch label for the file at `path`, from the innermost folder holding it.
pub fn label(path: &Path, cx: &App) -> Option<SharedString> {
    if !crate::settings::get(cx).show_git_status {
        return None;
    }
    cx.try_global::<Labels>()?
        .0
        .iter()
        .filter(|(d, _)| path.starts_with(d))
        .max_by_key(|(d, _)| d.as_os_str().len())
        .map(|(_, s)| s.clone())
}

/// `dir`'s status (blocking: call off the UI thread). None if it isn't in a repository.
pub fn query(dir: &Path) -> Option<Status> {
    let prefix = first_line(&run(dir, &["rev-parse", "--show-prefix"])?);
    // "matching": an ignored folder is listed once, not walked.
    let args = [
        "status",
        "--porcelain=v1",
        "-z",
        "-b",
        "--ignored=matching",
        "--",
        ".",
    ];
    let mut s = parse_status(&run(dir, &args)?, &prefix);
    if s.branch.is_empty() {
        s.branch = run(dir, &["rev-parse", "--short", "HEAD"])
            .map_or_else(String::new, |o| first_line(&o));
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        s.split('/').collect()
    }

    #[test]
    fn test_parse_status_marks() {
        let out = b"## main...origin/main [ahead 1]\0 M src/a.rs\0M  b.txt\0A  new.rs\0?? notes.md\0UU c.rs\0MM both.rs\0!! debug.log\0";
        let s = parse_status(out, "");
        assert_eq!(s.branch, "main");
        assert_eq!(s.mark(&p("src/a.rs")), Some(Mark::Modified));
        assert_eq!(s.mark(&p("b.txt")), Some(Mark::Staged));
        assert_eq!(s.mark(&p("new.rs")), Some(Mark::Added));
        assert_eq!(s.mark(&p("notes.md")), Some(Mark::Untracked));
        assert_eq!(s.mark(&p("c.rs")), Some(Mark::Conflict));
        assert_eq!(s.mark(&p("both.rs")), Some(Mark::Modified));
        assert_eq!(s.mark(&p("debug.log")), Some(Mark::Ignored));
        assert_eq!(s.mark(&p("src")), Some(Mark::Changed));
        assert_eq!(s.mark(&p("clean.rs")), None);
        assert_eq!((s.modified, s.added), (4, 2));
    }

    #[test]
    fn test_parse_status_rename_skips_original_path() {
        let s = parse_status(b"## main\0R  new name.rs\0old name.rs\0 M x\0", "");
        assert_eq!(s.mark(&p("new name.rs")), Some(Mark::Staged));
        assert_eq!(s.mark(&p("old name.rs")), None);
        assert_eq!(s.mark(&p("x")), Some(Mark::Modified));
    }

    #[test]
    fn test_parse_status_collapsed_dirs() {
        let s = parse_status(b"## main\0?? new/\0!! target/\0", "");
        assert_eq!(s.mark(&p("new")), Some(Mark::Untracked));
        assert_eq!(s.mark(&p("new/deep/f.rs")), Some(Mark::Untracked));
        assert_eq!(s.mark(&p("target/debug/kiln.exe")), Some(Mark::Ignored));
        assert_eq!(s.mark(&p("targets")), None);
    }

    #[test]
    fn test_parse_status_unicode_spaces_and_nested_folders() {
        let s = parse_status(
            "## main\0 M dir one/caf\u{e9} \u{1f600}.txt\0".as_bytes(),
            "",
        );
        assert_eq!(
            s.mark(&p("dir one/caf\u{e9} \u{1f600}.txt")),
            Some(Mark::Modified)
        );
        assert_eq!(s.mark(&p("dir one")), Some(Mark::Changed));
    }

    #[test]
    fn test_parse_status_ignored_does_not_mark_folder_changed() {
        let s = parse_status(b"## main\0!! sub/x.pyc\0", "");
        assert_eq!(s.mark(&p("sub")), None);
        assert_eq!((s.modified, s.added), (0, 0));
    }

    #[test]
    fn test_parse_status_strips_prefix() {
        let s = parse_status(b"## dev\0 M sub/dir/a.rs\0?? sub/dir/n/\0", "sub/dir/");
        assert_eq!(s.mark(&p("a.rs")), Some(Mark::Modified));
        assert_eq!(s.mark(&p("n/f")), Some(Mark::Untracked));
        let whole = parse_status(b"## dev\0?? sub/dir/\0", "sub/dir/");
        assert_eq!(whole.mark(&p("x/y.rs")), Some(Mark::Untracked));
        // The folder is deep inside an ignored one: git names only the outer folder.
        let deep = parse_status(b"## dev\0!! a/\0", "a/b/c/");
        assert_eq!(deep.mark(&p("f.rs")), Some(Mark::Ignored));
    }

    #[test]
    fn test_parse_status_branch_forms() {
        let b = |h: &str| parse_status(format!("## {h}\0").as_bytes(), "").branch;
        assert_eq!(b("main"), "main");
        assert_eq!(b("feat/x...origin/feat/x [behind 2]"), "feat/x");
        assert_eq!(b("No commits yet on trunk"), "trunk");
        assert_eq!(b("Initial commit on trunk"), "trunk");
        assert_eq!(b("HEAD (no branch)"), "");
    }

    #[test]
    fn test_lookup_with_native_separators() {
        let s = parse_status(b"## main\0 M a/b/c.rs\0", "");
        let native: PathBuf = ["a", "b", "c.rs"].iter().collect();
        assert_eq!(s.mark(&native), Some(Mark::Modified));
        #[cfg(windows)]
        assert_eq!(s.mark(Path::new(r"a\b\c.rs")), Some(Mark::Modified));
    }

    #[test]
    fn test_label() {
        let s = parse_status(b"## main\0 M a\0M  b\0?? c\0", "");
        assert_eq!(s.label(), "main  ~2 +1");
        assert_eq!(parse_status(b"## main\0", "").label(), "main");
    }

    #[test]
    fn test_sync_debounces_and_coalesces() {
        let mut s = Sync::default();
        assert!(s.request(), "first request starts the timer");
        assert!(!s.request(), "already waiting");
        let g = s.start();
        assert!(!s.request(), "running: queued, no second process");
        assert!(!s.request());
        assert_eq!(s.finish(g), (true, true), "fresh result, one rerun");
        assert!(s.request());
        let g = s.start();
        assert_eq!(s.finish(g), (true, false));
    }

    #[test]
    fn test_sync_reset_drops_stale_result() {
        let mut s = Sync::default();
        s.request();
        let g = s.start();
        s.reset();
        assert!(!s.request(), "still running");
        assert_eq!(s.finish(g), (false, true));
    }

    /// A real repository under the temp folder; skipped without git.
    #[test]
    fn test_query_temp_repo() {
        let d = std::env::temp_dir().join(format!("kiln-git-q {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub dir")).unwrap();
        let git = |args: &[&str]| run(&d, args).is_some();
        if !git(&["init", "-q", "-b", "trunk"]) {
            let _ = std::fs::remove_dir_all(&d);
            return; // no git
        }
        assert_eq!(query(&d).unwrap().branch, "trunk", "unborn branch");
        std::fs::write(d.join("a.txt"), "1").unwrap();
        std::fs::write(d.join(".gitignore"), "*.log\n").unwrap();
        let commit = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "x",
        ];
        assert!(git(&["add", "."]) && git(&commit));
        std::fs::write(d.join("a.txt"), "2").unwrap();
        std::fs::write(d.join("sub dir").join("n\u{e9}w.rs"), "").unwrap();
        std::fs::write(d.join("x.log"), "").unwrap();
        let s = query(&d).unwrap();
        assert_eq!(s.branch, "trunk");
        assert_eq!(s.mark(Path::new("a.txt")), Some(Mark::Modified));
        assert_eq!(
            s.mark(
                d.join("sub dir")
                    .join("n\u{e9}w.rs")
                    .strip_prefix(&d)
                    .unwrap()
            ),
            Some(Mark::Untracked)
        );
        assert_eq!(s.mark(Path::new("x.log")), Some(Mark::Ignored));
        // From a subfolder: paths relative to it.
        let sub = query(&d.join("sub dir")).unwrap();
        assert_eq!(sub.mark(Path::new("n\u{e9}w.rs")), Some(Mark::Untracked));
        // Detached HEAD: the short hash.
        assert!(git(&["checkout", "-q", "--detach"]));
        let h = query(&d).unwrap().branch;
        assert!(
            h.len() >= 7 && h.chars().all(|c| c.is_ascii_hexdigit()),
            "{h}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn test_first_line() {
        assert_eq!(first_line(b"sub/dir/\n"), "sub/dir/");
        assert_eq!(first_line(b"a1b2c3d\r\n"), "a1b2c3d");
        assert_eq!(first_line(b"\n"), "");
    }

    /// Review 8: a rename in the work tree (`git add -N` then a move, git >= 2.18) is ` R`
    /// and, like an index rename, is followed by its original path under `-z`. Only `R`/`C` in
    /// X skip it, so the old path is parsed as an entry: a bogus mark and count, and a slice
    /// inside a multi-byte char (`&f[3..]`) panics the refresh.
    #[test]
    fn review8_worktree_rename_skips_original_path() {
        let s = parse_status(b"## main\0 R new.txt\0keep.txt\0", "");
        assert_eq!(s.mark(&p("p.txt")), None);
        assert_eq!(s.modified + s.added, 1);
    }

    /// Review 8: the same misread original path, when its third byte is inside a multi-byte
    /// char, panics at `&f[3..]`; on gpui's Windows thread pool that aborts the app.
    #[test]
    fn review8_worktree_rename_with_multibyte_original_does_not_panic() {
        let r = std::panic::catch_unwind(|| {
            parse_status(" R new.txt\0a\u{65e5}.txt\0".as_bytes(), "").modified
        });
        assert!(
            r.is_ok(),
            "parse_status panicked on a multi-byte original path"
        );
    }
}
