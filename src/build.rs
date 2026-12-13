//! Sublime-style build systems: pick a command for the active file, run it off the UI thread and
//! stream its output into a panel where error lines jump to their file.

use regex::Regex;
use serde::Deserialize;
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};

/// One `"build_systems"` entry of settings.json; it replaces the built-ins for its extensions.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct UserBuildSystem {
    /// File extensions, e.g. "py" or "c, h"; a leading dot is ignored.
    pub selector: String,
    pub cmd: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    /// Shown in Build With...; defaults to the command line.
    #[serde(default)]
    pub name: Option<String>,
}

/// A runnable build: argv steps run in turn, stopping at the first that fails. Not expanded yet.
#[derive(Debug, Clone, PartialEq)]
pub struct BuildSystem {
    pub name: String,
    pub steps: Vec<Vec<String>>,
    pub working_dir: String,
}

/// Values for `$file`, `$file_path`, `$file_name`, `$file_base_name` and `$folder`.
#[derive(Debug, Clone, PartialEq)]
pub struct Vars {
    pub file: String,
    pub file_path: String,
    pub file_name: String,
    pub file_base_name: String,
    pub folder: String,
}

impl Vars {
    /// Relative paths (e.g. a file named on the command line) are made absolute first.
    pub fn new(file: &Path, folder: &Path) -> Self {
        let s = |p: Option<&std::ffi::OsStr>| p.map(|p| p.to_string_lossy().into_owned());
        let file = &absolute(file);
        let folder = &absolute(folder);
        Self {
            file: file.display().to_string(),
            file_path: file
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            file_name: s(file.file_name()).unwrap_or_default(),
            file_base_name: s(file.file_stem()).unwrap_or_default(),
            folder: folder.display().to_string(),
        }
    }
}

/// `p` made absolute against the current folder, or as it is if that fails.
pub fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// `s` with `$name` and `${name}` replaced; unknown variables are left as they are.
pub fn expand(s: &str, v: &Vars) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let (name, len) = match after.strip_prefix('{') {
            Some(b) => match b.find('}') {
                Some(e) => (&b[..e], e + 2),
                None => ("", 0),
            },
            None => {
                let e = after
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(after.len());
                (&after[..e], e)
            }
        };
        let value = match name {
            "file" => Some(&v.file),
            "file_path" => Some(&v.file_path),
            "file_name" => Some(&v.file_name),
            "file_base_name" => Some(&v.file_base_name),
            "folder" => Some(&v.folder),
            _ => None,
        };
        match value {
            Some(val) => {
                out.push_str(val);
                rest = &after[len..];
            }
            None => {
                out.push('$');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The folder holding the nearest Cargo.toml at or above `file`'s folder.
pub fn find_cargo_root(file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|d| d.join("Cargo.toml").is_file())
        .map(Path::to_path_buf)
}

/// Build systems for `file`, the default first: the user's for its extension if any, else the
/// built-ins. `cargo_root` is where `find_cargo_root` found a Cargo.toml.
pub fn systems_for(
    file: &Path,
    cargo_root: Option<&Path>,
    user: &[UserBuildSystem],
) -> Vec<BuildSystem> {
    let ext = file
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if ext.is_empty() {
        return vec![];
    }
    let mine: Vec<BuildSystem> = user
        .iter()
        .filter(|u| {
            u.selector
                .split(|c: char| c == ',' || c.is_whitespace())
                .any(|s| !s.is_empty() && s.trim_start_matches('.').eq_ignore_ascii_case(&ext))
        })
        .filter(|u| !u.cmd.is_empty())
        .map(|u| BuildSystem {
            name: u.name.clone().unwrap_or_else(|| u.cmd.join(" ")),
            steps: vec![u.cmd.clone()],
            working_dir: u.working_dir.clone().unwrap_or_else(|| "$file_path".into()),
        })
        .collect();
    if !mine.is_empty() {
        return mine;
    }
    let sys = |name: &str, steps: &[&[&str]]| BuildSystem {
        name: name.into(),
        steps: steps
            .iter()
            .map(|s| s.iter().map(|a| a.to_string()).collect())
            .collect(),
        working_dir: "$file_path".into(),
    };
    let exe = if cfg!(windows) {
        "$file_path/$file_base_name.exe"
    } else {
        "$file_path/$file_base_name"
    };
    let compiled = |lang: &str, cc: &str| {
        vec![
            sys(
                &format!("{lang} - Build and Run"),
                &[&[cc, "$file", "-o", exe], &[exe]],
            ),
            sys(&format!("{lang} - Build"), &[&[cc, "$file", "-o", exe]]),
        ]
    };
    match ext.as_str() {
        "rs" => match cargo_root {
            Some(root) => ["build", "run", "test"]
                .iter()
                .map(|c| BuildSystem {
                    working_dir: root.display().to_string(),
                    ..sys(&format!("Cargo {c}"), &[&["cargo", c]])
                })
                .collect(),
            None => vec![
                sys("Rust", &[&["rustc", "$file"]]),
                sys("Rust - Run", &[&["rustc", "$file", "-o", exe], &[exe]]),
            ],
        },
        "py" | "pyw" => vec![sys("Python", &[&["python", "-u", "$file"]])],
        "js" | "mjs" | "cjs" => vec![sys("Node", &[&["node", "$file"]])],
        "go" => vec![sys("Go run", &[&["go", "run", "$file"]])],
        "c" => compiled("C", "gcc"),
        "cpp" | "cc" | "cxx" | "c++" => compiled("C++", "g++"),
        "sh" | "bash" => vec![sys("Bash", &[&["bash", "$file"]])],
        "ps1" => vec![sys(
            "PowerShell",
            &[&[
                "powershell",
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                "$file",
            ]],
        )],
        _ => vec![],
    }
}

/// Where an output line points: a path as printed, 1-based line and column.
#[derive(Debug, Clone, PartialEq)]
pub struct ErrorLoc {
    pub path: String,
    pub line: usize,
    pub col: Option<usize>,
}

/// The file position in a rustc, gcc, go, Python or Node error line, if it has one.
pub fn parse_error(line: &str) -> Option<ErrorLoc> {
    // A path: an optional drive letter, then no ':' or quote, not starting with a blank.
    const P: &str = r#"(?P<path>(?:[A-Za-z]:)?[^:"\s][^:"]*?)"#;
    static RES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            // Python: `  File "C:\x\a.py", line 4, in <module>`
            r#"^\s*File "(?P<path>[^"]+)", line (?P<line>\d+)"#.to_string(),
            // Rust panic: `thread 'main' panicked at src/main.rs:3:21:`
            format!(r"panicked at {P}:(?P<line>\d+):(?P<col>\d+)"),
            // Node stack: `    at f (C:\x\a.js:2:6)`
            format!(r"\({P}:(?P<line>\d+):(?P<col>\d+)\)\s*$"),
            // rustc ` --> a.rs:2:18`, gcc/go `a.c:3:5: error`, node `C:\x\a.js:2`
            format!(r"^\s*(?:-->\s*)?{P}:(?P<line>\d+)(?::(?P<col>\d+))?(?::(?:\s|$)|\s*$)"),
        ]
        .iter()
        .map(|r| Regex::new(r).expect("valid build error regex"))
        .collect()
    });
    let c = RES.iter().find_map(|re| re.captures(line))?;
    let num = |name| c.name(name).and_then(|m| m.as_str().parse::<usize>().ok());
    Some(ErrorLoc {
        path: c["path"].trim_end().to_string(),
        line: num("line").filter(|&l| l > 0)?,
        col: num("col"),
    })
}

/// `path` as an existing file: absolute, under `cwd`, or under one of `cwd`'s ancestors
/// (cargo prints paths relative to the workspace root, not the member crate).
pub fn resolve(path: &str, cwd: &Path) -> Option<PathBuf> {
    let p = Path::new(path);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    cwd.ancestors().map(|d| d.join(p)).find(|f| f.is_file())
}

/// A jump target: the file and 0-based line and column.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub path: PathBuf,
    pub line: usize,
    pub col: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutLine {
    pub text: String,
    pub target: Option<Target>,
}

/// The panel's lines, keeping the last `cap`. Each line has a sequence number that survives
/// older lines falling off the front.
pub struct Output {
    lines: VecDeque<OutLine>,
    cap: usize,
    /// Sequence number of `lines[0]`.
    first: u64,
}

impl Output {
    pub fn new(cap: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            cap: cap.max(1),
            first: 0,
        }
    }

    pub fn push(&mut self, line: OutLine) {
        if self.lines.len() == self.cap {
            self.lines.pop_front();
            self.first += 1;
        }
        self.lines.push_back(line);
    }

    pub fn clear(&mut self) {
        self.first += self.lines.len() as u64;
        self.lines.clear();
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn get(&self, i: usize) -> Option<&OutLine> {
        self.lines.get(i)
    }

    pub fn seq(&self, i: usize) -> u64 {
        self.first + i as u64
    }

    /// Index of the line with sequence number `seq`, if it is still kept.
    pub fn index_of(&self, seq: u64) -> Option<usize> {
        let i = usize::try_from(seq.checked_sub(self.first)?).ok()?;
        (i < self.lines.len()).then_some(i)
    }

    /// The next (or previous) line with a target after (before) `from`, wrapping around.
    pub fn next_error(&self, from: Option<u64>, forward: bool) -> Option<u64> {
        let errs: Vec<u64> = (0..self.lines.len())
            .filter(|&i| self.lines[i].target.is_some())
            .map(|i| self.seq(i))
            .collect();
        if forward {
            let after = errs.iter().find(|&&s| from.is_none_or(|f| s > f));
            after.or(errs.first()).copied()
        } else {
            let before = errs.iter().rev().find(|&&s| from.is_none_or(|f| s < f));
            before.or(errs.last()).copied()
        }
    }
}

/// Longest line the panel keeps, in chars; the rest is cut.
const LINE_CAP: usize = 2000;

/// An output line as the panel shows it: no line ending, tabs as spaces, at most LINE_CAP chars.
pub fn clean_line(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_end_matches(['\r', '\n']);
    let mut out = String::with_capacity(text.len());
    let mut n = 0;
    for c in text.chars() {
        let (c, times) = if c == '\t' { (' ', 4 - n % 4) } else { (c, 1) };
        for _ in 0..times {
            if n == LINE_CAP {
                return out;
            }
            out.push(c);
            n += 1;
        }
    }
    out
}

/// What a running build sends the panel.
pub enum Msg {
    Line(OutLine),
    /// The exit code (None: could not run, or killed), and how long the build took.
    Done(Option<i32>, Duration),
}

/// A running build; cancelling (or dropping) it kills its process tree.
pub struct Job {
    cancelled: Arc<AtomicBool>,
    pid: Arc<Mutex<Option<u32>>>,
}

impl Job {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(pid) = *self.pid.lock().unwrap_or_else(|e| e.into_inner()) {
            kill_tree(pid);
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Run `steps` in `cwd` on a background thread, one after another until one fails. stdout and
/// stderr share one pipe, so their lines arrive in the order they were written.
pub fn start(steps: Vec<Vec<String>>, cwd: PathBuf) -> (Job, Receiver<Msg>) {
    // Bounded: a flood of output waits for the panel instead of piling up in memory.
    let (tx, rx) = sync_channel(10_000);
    let job = Job {
        cancelled: Arc::default(),
        pid: Arc::default(),
    };
    let (cancelled, pid) = (job.cancelled.clone(), job.pid.clone());
    std::thread::spawn(move || {
        let t0 = Instant::now();
        let mut code = Some(0);
        for step in steps.iter().filter(|s| !s.is_empty()) {
            if cancelled.load(Ordering::SeqCst) {
                return;
            }
            code = match run_step(step, &cwd, &tx, &pid, &cancelled) {
                Ok(c) => c,
                Err(e) => {
                    let text = format!("[Could not run {}: {e}]", step[0]);
                    let _ = tx.send(Msg::Line(OutLine { text, target: None }));
                    None
                }
            };
            if code != Some(0) {
                break;
            }
        }
        let _ = tx.send(Msg::Done(code, t0.elapsed()));
    });
    (job, rx)
}

/// Run one command to its end, sending each output line. Its exit code, None if killed.
fn run_step(
    argv: &[String],
    cwd: &Path,
    tx: &SyncSender<Msg>,
    pid: &Mutex<Option<u32>>,
    cancelled: &AtomicBool,
) -> std::io::Result<Option<i32>> {
    let (reader, writer) = std::io::pipe()?;
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    no_window(&mut cmd);
    let mut child = cmd.spawn()?;
    // The pipe ends only once no process holds its write end: drop ours with the Command.
    drop(cmd);
    *pid.lock().unwrap_or_else(|e| e.into_inner()) = Some(child.id());
    if cancelled.load(Ordering::SeqCst) {
        kill_tree(child.id());
    }
    // Read on another thread: a detached grandchild can hold the pipe open long after the step
    // exits, so the step ends when its process does, not when the pipe does.
    // Set once the step is over. The reader holds the lock from checking it to sending a line,
    // so no line of this step can land after its Done (or inside the next step's output).
    let muted = Arc::new(Mutex::new(false));
    // Lines read so far, and whether the reader is waiting on a full channel (a busy panel).
    let read = Arc::new(AtomicU64::new(0));
    let sending = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let (tx2, cwd2, muted2) = (tx.clone(), cwd.to_path_buf(), muted.clone());
    let (read2, sending2) = (read.clone(), sending.clone());
    std::thread::spawn(move || {
        let _done = done_tx; // dropped when reading ends, which wakes the waiter below
        let mut reader = BufReader::new(reader);
        let mut buf = vec![];
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let gate = muted2.lock().unwrap_or_else(|e| e.into_inner());
                    if *gate {
                        break; // the step is over; a leftover child's output is not its
                    }
                    let text = clean_line(&buf);
                    let target = parse_error(&text).and_then(|l| {
                        Some(Target {
                            path: resolve(&l.path, &cwd2)?,
                            line: l.line - 1,
                            col: l.col.map(|c| c.saturating_sub(1)),
                        })
                    });
                    read2.fetch_add(1, Ordering::SeqCst);
                    sending2.store(true, Ordering::SeqCst);
                    let sent = tx2.send(Msg::Line(OutLine { text, target }));
                    sending2.store(false, Ordering::SeqCst);
                    drop(gate);
                    if sent.is_err() {
                        break; // nobody is listening any more
                    }
                }
            }
        }
    });
    let status = child.wait();
    *pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
    // Let the reader drain what the step wrote. Stop once it sits idle on the pipe for a moment
    // (a leftover child holds it open), but not while it is only waiting for a busy panel.
    let t0 = Instant::now();
    let mut seen = read.load(Ordering::SeqCst);
    while let Err(RecvTimeoutError::Timeout) = done_rx.recv_timeout(Duration::from_millis(300)) {
        let now = read.load(Ordering::SeqCst);
        let busy = now != seen || sending.load(Ordering::SeqCst);
        if !busy || t0.elapsed() > Duration::from_secs(10) {
            break;
        }
        seen = now;
    }
    *muted.lock().unwrap_or_else(|e| e.into_inner()) = true;
    Ok(status?.code())
}

#[cfg(windows)]
pub(crate) fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub(crate) fn no_window(_: &mut Command) {}

/// Kill `pid` and everything it started (cargo's rustc, the program `cargo run` runs).
pub(crate) fn kill_tree(pid: u32) {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/T", "/F"]);
        c
    } else {
        let mut c = Command::new("kill");
        c.args(["-KILL", &pid.to_string()]);
        c
    };
    no_window(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Started here, so it runs even if kiln is quitting; waited for off the UI thread.
    if let Ok(mut child) = cmd.spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// The panel's last line: "[Finished in 1.2s]", plus the exit code if it is not 0.
pub fn finished(elapsed: Duration, code: Option<i32>) -> String {
    let t = format!("{:.1}s", elapsed.as_secs_f64());
    match code {
        Some(0) => format!("[Finished in {t}]"),
        Some(c) => format!("[Finished in {t} with exit code {c}]"),
        None => format!("[Finished in {t} with an error]"),
    }
}

// ---- the output panel ----

use crate::editor::{ACCENT, BG, GUTTER_FG, SELECTION, TEXT_FG, themed};
use gpui::{
    Context, EventEmitter, IntoElement, MouseButton, ParentElement, Render, ScrollStrategy, Styled,
    UniformListScrollHandle, Window, actions, div, prelude::*, px, rgb, uniform_list,
};

actions!(
    build,
    [
        Build,
        BuildWith,
        CancelBuild,
        ShowBuildResults,
        NextResult,
        PrevResult,
        HideBuildPanel,
    ]
);

/// Lines the panel keeps.
const KEEP: usize = 10_000;
/// Panel height in lines.
const PANEL_LINES: f32 = 10.;

pub enum BuildEvent {
    /// An error line was clicked.
    Jump(Target),
}

/// Build output: the lines of the current (or last) build, its process, and the picked error.
pub struct BuildPanel {
    out: Output,
    job: Option<Job>,
    /// Bumped per build, so a superseded build's output is dropped.
    generation: u64,
    /// Sequence number of the error F4 or a click went to last.
    current: Option<u64>,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<BuildEvent> for BuildPanel {}

impl BuildPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // Don't leave a build running after kiln quits.
        cx.on_app_quit(|this: &mut Self, _| {
            this.job = None;
            async {}
        })
        .detach();
        Self {
            out: Output::new(KEEP),
            job: None,
            generation: 0,
            current: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    /// Start `system` for the file in `vars`, killing a build still running.
    pub fn run(&mut self, system: &BuildSystem, vars: &Vars, cx: &mut Context<Self>) {
        self.job = None; // dropping it kills the process tree
        self.generation += 1;
        self.out.clear();
        self.current = None;
        let steps = system
            .steps
            .iter()
            .map(|s| s.iter().map(|a| expand(a, vars)).collect())
            .collect();
        // A relative working_dir is taken from the file's folder.
        let cwd = Path::new(&vars.file_path).join(expand(&system.working_dir, vars));
        let (job, rx) = start(steps, cwd);
        self.job = Some(job);
        let generation = self.generation;
        // Collect output every 16 ms: at most one redraw per frame however fast lines come.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let more = this
                    .update(cx, |p, cx| p.drain(generation, &rx, cx))
                    .unwrap_or(false);
                if !more {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Take what the build sent so far. False once it is done or superseded.
    fn drain(&mut self, generation: u64, rx: &Receiver<Msg>, cx: &mut Context<Self>) -> bool {
        use std::sync::mpsc::TryRecvError;
        if generation != self.generation {
            return false;
        }
        let (mut changed, mut more) = (false, true);
        // A bounded batch per tick, so a flood can't hold up the UI thread.
        for _ in 0..KEEP {
            match rx.try_recv() {
                Ok(Msg::Line(l)) => self.out.push(l),
                Ok(Msg::Done(code, t)) => {
                    self.out.push(OutLine {
                        text: finished(t, code),
                        target: None,
                    });
                    self.job = None;
                    more = false;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.job = None;
                    more = false;
                    break;
                }
            }
            changed = true;
            if !more {
                break;
            }
        }
        if changed {
            self.scroll_to(self.out.len().saturating_sub(1));
            cx.notify();
        }
        more
    }

    /// Kill the running build, if any. True if there was one.
    pub fn cancel(&mut self, cx: &mut Context<Self>) -> bool {
        if self.job.take().is_none() {
            return false;
        }
        self.generation += 1;
        self.out.push(OutLine {
            text: "[Cancelled]".into(),
            target: None,
        });
        self.scroll_to(self.out.len().saturating_sub(1));
        cx.notify();
        true
    }

    /// Pick the next (or previous) error line and return where it points.
    pub fn step_error(&mut self, forward: bool, cx: &mut Context<Self>) -> Option<Target> {
        let seq = self.out.next_error(self.current, forward)?;
        self.pick(seq, cx)
    }

    fn pick(&mut self, seq: u64, cx: &mut Context<Self>) -> Option<Target> {
        let i = self.out.index_of(seq)?;
        self.current = Some(seq);
        self.scroll.scroll_to_item(i, ScrollStrategy::Center);
        cx.notify();
        self.out.get(i)?.target.clone()
    }

    fn scroll_to(&self, i: usize) {
        self.scroll.scroll_to_item(i, ScrollStrategy::Bottom);
    }
}

impl Render for BuildPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = crate::settings::get(cx);
        let (font, lh) = (s.font_family.clone(), s.line_height);
        let current = self.current.and_then(|seq| self.out.index_of(seq));
        div()
            .id("build-panel")
            .flex_none()
            .h(px(lh * PANEL_LINES + 8.))
            .w_full()
            .py_1()
            .border_t_1()
            .border_color(rgb(GUTTER_FG))
            .bg(themed(|s| s.background, BG))
            .text_color(themed(|s| s.foreground, TEXT_FG))
            .font_family(font)
            .child(
                uniform_list(
                    "build-output",
                    self.out.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .filter_map(|i| {
                                let line = this.out.get(i)?;
                                let seq = this.out.seq(i);
                                let err = line.target.is_some();
                                Some(
                                    div()
                                        .id(("build-line", seq as usize))
                                        .h(px(lh))
                                        .px_2()
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .when(current == Some(i), |d| {
                                            d.bg(themed(|s| s.selection, SELECTION))
                                        })
                                        .when(err, |d| {
                                            d.text_color(rgb(ACCENT))
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        if let Some(t) = this.pick(seq, cx) {
                                                            cx.emit(BuildEvent::Jump(t));
                                                        }
                                                    }),
                                                )
                                        })
                                        .child(line.text.clone()),
                                )
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .size_full()
                .track_scroll(&self.scroll),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Vars {
        Vars::new(Path::new("/w/src/main.rs"), Path::new("/w"))
    }

    #[test]
    fn expand_replaces_each_variable_without_prefix_clashes() {
        let v = vars();
        assert_eq!(expand("$file", &v), v.file);
        assert_eq!(
            expand("$file_path|$file_name|$file_base_name|$folder", &v),
            format!("{}|main.rs|main|{}", v.file_path, v.folder)
        );
        assert_eq!(expand("${file_name}x", &v), "main.rsx");
        assert_eq!(expand("$nope $ 5$", &v), "$nope $ 5$");
    }

    fn names(v: &[BuildSystem]) -> Vec<&str> {
        v.iter().map(|b| b.name.as_str()).collect()
    }

    #[test]
    fn rust_uses_cargo_when_there_is_a_cargo_toml() {
        let f = Path::new("/w/src/main.rs");
        let cargo = systems_for(f, Some(Path::new("/w")), &[]);
        assert_eq!(names(&cargo), ["Cargo build", "Cargo run", "Cargo test"]);
        assert_eq!(cargo[0].steps, [["cargo", "build"]]);
        assert_eq!(cargo[0].working_dir, Path::new("/w").display().to_string());
        let plain = systems_for(f, None, &[]);
        assert_eq!(plain[0].steps, [["rustc", "$file"]]);
        assert_eq!(plain[0].working_dir, "$file_path");
    }

    #[test]
    fn builtins_by_extension() {
        let first = |name: &str| systems_for(Path::new(name), None, &[])[0].steps.clone();
        assert_eq!(first("a.py"), [["python", "-u", "$file"]]);
        assert_eq!(first("a.js"), [["node", "$file"]]);
        assert_eq!(first("a.go"), [["go", "run", "$file"]]);
        assert_eq!(first("a.sh"), [["bash", "$file"]]);
        assert_eq!(first("a.PY"), [["python", "-u", "$file"]]);
        assert_eq!(first("a.ps1")[0][0], "powershell");
        assert!(first("a.ps1")[0].ends_with(&["-File".into(), "$file".into()]));
        let c = first("a.c");
        assert_eq!((c.len(), c[0][0].as_str()), (2, "gcc"));
        assert_eq!(first("a.cpp")[0][0], "g++");
        assert!(systems_for(Path::new("a.txt"), None, &[]).is_empty());
        assert!(systems_for(Path::new("Makefile"), None, &[]).is_empty());
    }

    #[test]
    fn user_systems_override_builtins_for_their_extensions() {
        let user = vec![UserBuildSystem {
            selector: ".py, pyw".into(),
            cmd: vec!["py".into(), "-3".into(), "$file".into()],
            working_dir: None,
            name: None,
        }];
        let py = systems_for(Path::new("a.py"), None, &user);
        assert_eq!(names(&py), ["py -3 $file"]);
        assert_eq!(py[0].steps, [["py", "-3", "$file"]]);
        assert_eq!(py[0].working_dir, "$file_path");
        assert_eq!(
            names(&systems_for(Path::new("a.pyw"), None, &user)).len(),
            1
        );
        assert_eq!(systems_for(Path::new("a.js"), None, &user)[0].name, "Node");
    }

    #[test]
    fn user_systems_parse_from_json() {
        let u: Vec<UserBuildSystem> = serde_json::from_str(
            r#"[{"selector": "py", "cmd": ["py", "$file"], "working_dir": "$folder", "name": "Py"}]"#,
        )
        .unwrap();
        assert_eq!(u[0].working_dir.as_deref(), Some("$folder"));
        assert_eq!(systems_for(Path::new("a.py"), None, &u)[0].name, "Py");
    }

    fn loc(path: &str, line: usize, col: Option<usize>) -> Option<ErrorLoc> {
        Some(ErrorLoc {
            path: path.into(),
            line,
            col,
        })
    }

    // Real output from rustc 1.100, Python 3.15 and Node on Windows; gcc's documented format.
    #[test]
    fn parses_rustc_lines() {
        assert_eq!(parse_error(" --> bad.rs:2:18"), loc("bad.rs", 2, Some(18)));
        assert_eq!(
            parse_error("   --> src\\main.rs:10:5"),
            loc("src\\main.rs", 10, Some(5))
        );
        assert_eq!(
            parse_error("thread 'main' (15256) panicked at pan.rs:3:21:"),
            loc("pan.rs", 3, Some(21))
        );
        for no in [
            "error[E0308]: mismatched types",
            "  |",
            "2 |     let x: i32 = \"a\";",
            "error: aborting due to 1 previous error",
            "For more information about this error, try `rustc --explain E0308`.",
            "warning: 3 warnings emitted",
            "    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.52s",
        ] {
            assert_eq!(parse_error(no), None, "{no}");
        }
    }

    #[test]
    fn parses_gcc_and_go_lines() {
        assert_eq!(
            parse_error("C:\\x\\a.c:3:5: error: expected ';' before '}' token"),
            loc("C:\\x\\a.c", 3, Some(5))
        );
        assert_eq!(
            parse_error("a.cpp:12:1: warning: no return statement"),
            loc("a.cpp", 12, Some(1))
        );
        assert_eq!(
            parse_error("./main.go:5:2: undefined: x"),
            loc("./main.go", 5, Some(2))
        );
        assert_eq!(parse_error("In file included from a.h:3:2,"), None);
    }

    #[test]
    fn parses_python_and_node_lines() {
        let py = r#"  File "C:\Users\cat\fx\a.py", line 4, in <module>"#;
        assert_eq!(parse_error(py), loc("C:\\Users\\cat\\fx\\a.py", 4, None));
        assert_eq!(parse_error("ValueError: boom"), None);
        assert_eq!(parse_error("    f()"), None);
        assert_eq!(
            parse_error("C:\\Users\\cat\\fx\\a.js:2"),
            loc("C:\\Users\\cat\\fx\\a.js", 2, None)
        );
        assert_eq!(
            parse_error("    at Object.<anonymous> (C:\\Users\\cat\\fx\\a.js:2:6)"),
            loc("C:\\Users\\cat\\fx\\a.js", 2, Some(6))
        );
    }

    fn line(text: &str, err: bool) -> OutLine {
        OutLine {
            text: text.into(),
            target: err.then(|| Target {
                path: PathBuf::from(text),
                line: 0,
                col: None,
            }),
        }
    }

    #[test]
    fn output_keeps_the_last_lines_and_their_sequence_numbers() {
        let mut o = Output::new(3);
        for i in 0..5 {
            o.push(line(&i.to_string(), false));
        }
        assert_eq!(o.len(), 3);
        assert_eq!(o.get(0).unwrap().text, "2");
        assert_eq!(o.seq(0), 2);
        assert_eq!(o.index_of(4), Some(2));
        assert_eq!(o.index_of(1), None);
        o.clear();
        assert_eq!(o.len(), 0);
        o.push(line("x", false));
        assert_eq!(o.seq(0), 5);
    }

    #[test]
    fn next_error_steps_both_ways_and_wraps() {
        let mut o = Output::new(10);
        for (t, e) in [("a", false), ("b", true), ("c", false), ("d", true)] {
            o.push(line(t, e));
        }
        assert_eq!(o.next_error(None, true), Some(1));
        assert_eq!(o.next_error(Some(1), true), Some(3));
        assert_eq!(o.next_error(Some(3), true), Some(1));
        assert_eq!(o.next_error(None, false), Some(3));
        assert_eq!(o.next_error(Some(1), false), Some(3));
        assert_eq!(o.next_error(Some(3), false), Some(1));
        assert_eq!(Output::new(4).next_error(None, true), None);
    }

    #[test]
    fn clean_line_drops_the_ending_expands_tabs_and_caps() {
        assert_eq!(clean_line(b"a\tb\r\n"), "a   b");
        assert_eq!(clean_line(b"\xffok\n"), "\u{fffd}ok");
        assert_eq!(clean_line(&[b'x'; 5000]).chars().count(), LINE_CAP);
    }

    /// A shell command line for this OS.
    fn shell(script: &str) -> Vec<String> {
        if cfg!(windows) {
            vec!["cmd".into(), "/C".into(), script.into()]
        } else {
            vec!["sh".into(), "-c".into(), script.into()]
        }
    }

    fn collect(rx: Receiver<Msg>) -> (Vec<String>, Option<i32>) {
        let mut lines = vec![];
        for m in rx.iter() {
            match m {
                Msg::Line(l) => lines.push(l.text),
                Msg::Done(code, _) => return (lines, code),
            }
        }
        panic!("no Done");
    }

    #[test]
    fn start_merges_stdout_and_stderr_and_reports_the_exit_code() {
        let cwd = std::env::temp_dir();
        let (_job, rx) = start(vec![shell("echo one&& echo two 1>&2&& exit 3")], cwd);
        let (lines, code) = collect(rx);
        let lines: Vec<&str> = lines.iter().map(|l| l.trim_end()).collect();
        assert_eq!(lines, ["one", "two"]);
        assert_eq!(code, Some(3));
    }

    #[test]
    fn start_stops_at_a_failing_step_and_reports_a_missing_program() {
        let cwd = std::env::temp_dir();
        let (_job, rx) = start(vec![shell("exit 2"), shell("echo never")], cwd.clone());
        assert_eq!(collect(rx), (vec![], Some(2)));
        let (_job, rx) = start(vec![vec!["kiln-no-such-program".into()]], cwd);
        let (lines, code) = collect(rx);
        assert!(lines[0].contains("kiln-no-such-program"), "{lines:?}");
        assert_eq!(code, None);
    }

    #[test]
    fn vars_make_a_relative_file_absolute() {
        let v = Vars::new(Path::new("a.py"), Path::new("."));
        assert!(Path::new(&v.file).is_absolute(), "{}", v.file);
        assert!(!v.file_path.is_empty());
        assert_eq!(v.file_name, "a.py");
    }

    #[test]
    fn cancel_kills_the_whole_process_tree() {
        // The shell's child keeps the pipe open: output only ends if the whole tree dies.
        let sleeper = if cfg!(windows) {
            "echo go&& ping -n 30 127.0.0.1 >NUL"
        } else {
            "echo go; sleep 30"
        };
        let (job, rx) = start(vec![shell(sleeper)], std::env::temp_dir());
        let first = rx.recv_timeout(Duration::from_secs(10));
        assert!(matches!(first, Ok(Msg::Line(_))));
        job.cancel();
        let t0 = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_secs(10)) {
                Ok(Msg::Done(..)) | Err(_) => break,
                Ok(Msg::Line(_)) => {}
            }
        }
        assert!(t0.elapsed() < Duration::from_secs(8), "{:?}", t0.elapsed());
    }

    #[test]
    fn a_step_ends_when_its_process_does_even_if_a_detached_child_keeps_the_pipe() {
        let script = if cfg!(windows) {
            "start /B ping -n 25 127.0.0.1 >NUL & echo started"
        } else {
            "(sleep 25 &) ; echo started"
        };
        let t0 = Instant::now();
        let (_job, rx) = start(
            vec![shell(script), shell("echo next")],
            std::env::temp_dir(),
        );
        let (lines, code) = collect(rx);
        assert!(t0.elapsed() < Duration::from_secs(6), "{:?}", t0.elapsed());
        assert_eq!(code, Some(0));
        let lines: Vec<&str> = lines.iter().map(|l| l.trim_end()).collect();
        assert_eq!(lines, ["started", "next"]);
    }

    #[test]
    fn a_slow_reader_still_gets_every_line_before_done() {
        let step: Vec<String> = if cfg!(windows) {
            ["python", "-c", "for i in range(10300): print(i)"]
                .map(String::from)
                .to_vec()
        } else {
            shell("seq 0 10299")
        };
        let (_job, rx) = start(vec![step], std::env::temp_dir());
        // The panel falls behind: the channel fills and the reader waits on it.
        std::thread::sleep(Duration::from_millis(1500));
        let (lines, code) = collect(rx);
        assert_eq!(code, Some(0));
        assert_eq!(lines.len(), 10300);
        assert_eq!(lines.last().map(|l| l.trim_end()), Some("10299"));
    }

    #[test]
    fn finished_line() {
        let t = Duration::from_millis(1234);
        assert_eq!(finished(t, Some(0)), "[Finished in 1.2s]");
        assert_eq!(finished(t, Some(1)), "[Finished in 1.2s with exit code 1]");
        assert_eq!(finished(t, None), "[Finished in 1.2s with an error]");
    }
}
