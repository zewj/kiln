//! Benchmarks as ignored tests. Run with
//! `cargo test --release -- --ignored bench --nocapture`.
//! Each prints first / median / min over several runs. A shared lock keeps them serial.

use crate::buffer::{Buffer, Selection};
use crate::highlight::{self, Budget, Highlighter, MAX_FILE_CHARS, THEME};
use crate::plugins::Plugins;
use crate::{brackets, display, files, fuzzy, minimap, search, session, settings};
use std::{
    hint::black_box,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One screen of text lines.
const SCREEN: usize = 40;
/// Minimap rows at 760 px / 2 px per row.
const MINI_ROWS: usize = 380;
const MINI_COLS: usize = 100;

/// ~110k lines of Rust: `src/editor.rs` repeated.
static TEXT: LazyLock<String> = LazyLock::new(|| {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/editor.rs"))
        .expect("read editor.rs");
    let text = src.repeat(110_000 / src.lines().count() + 1);
    assert!(
        text.chars().count() <= MAX_FILE_CHARS,
        "too big: plain text"
    );
    text
});

/// `TEXT` on disk, for the open benchmark.
static FILE: LazyLock<PathBuf> = LazyLock::new(|| {
    let p = std::env::temp_dir().join(format!("kiln-bench-{}.rs", std::process::id()));
    std::fs::write(&p, TEXT.as_bytes()).unwrap();
    p
});

fn big() -> Buffer {
    let mut b = Buffer::from_str(&TEXT);
    b.path = Some("big.rs".into());
    b
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// Run `f` (which returns the time it measured) `runs` times; print first, median, min.
fn report(name: &str, runs: usize, mut f: impl FnMut() -> Duration) -> Duration {
    let mut t: Vec<Duration> = (0..runs).map(|_| f()).collect();
    let first = t[0];
    t.sort();
    println!(
        "{name:<48} first {:>9.3} ms  median {:>9.3} ms  min {:>9.3} ms  ({runs} runs)",
        ms(first),
        ms(t[runs / 2]),
        ms(t[0])
    );
    t[runs / 2]
}

fn timed<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let t = Instant::now();
    let v = f();
    (v, t.elapsed())
}

/// Spin until the background parser is done; returns lines it parsed in total.
fn wait_done(h: &Highlighter) -> usize {
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let (done, parsed) = h.bench_progress();
        if done {
            return parsed;
        }
        assert!(Instant::now() < deadline, "background parser too slow");
        std::thread::yield_now();
    }
}

fn unlimited() -> Budget {
    Budget::new(Duration::MAX)
}

/// Parse lines `from..from + SCREEN` like a frame does, without a time limit.
fn screen(h: &mut Highlighter, b: &Buffer, from: usize) -> Duration {
    let mut budget = unlimited();
    timed(|| {
        for l in from..(from + SCREEN).min(b.len_lines()) {
            black_box(h.line_within(b, l, &mut budget).expect("unlimited budget"));
        }
    })
    .1
}

/// Let a dropped highlighter's worker notice and stop before the next run.
fn settle() {
    std::thread::sleep(Duration::from_millis(30));
}

#[test]
#[ignore]
fn bench_open() {
    let _s = serial();
    let path: &Path = &FILE;
    println!(
        "\n== open: {} lines, {:.1} MB",
        big().len_lines(),
        TEXT.len() as f64 / 1e6
    );
    // Run alone in a fresh process: the first line includes loading the Rust syntax and
    // compiling its regexes; `first` of the next includes reading a just-written file.
    let head: String = TEXT.lines().take(SCREEN).collect::<Vec<_>>().join("\n");
    report("first Rust screen in process (syntax load)", 1, || {
        timed(|| {
            let mut b = Buffer::from_str(&head);
            b.path = Some("a.rs".into());
            let mut h = Highlighter::for_path(b.path.as_deref(), &b.line_text(0));
            screen(&mut h, &b, 0);
        })
        .1
    });
    report("open total: Buffer::open + for_buffer + screen", 7, || {
        let (_, d) = timed(|| {
            let b = Buffer::open(path).unwrap();
            let mut h = Highlighter::for_buffer(&b);
            screen(&mut h, &b, 0);
            (b, h)
        });
        settle();
        d
    });
    report("syntect SyntaxSet::load_defaults_newlines", 3, || {
        timed(|| black_box(syntect::parsing::SyntaxSet::load_defaults_newlines())).1
    });
    report("syntect ThemeSet::load_defaults", 3, || {
        timed(|| black_box(syntect::highlighting::ThemeSet::load_defaults())).1
    });
    let _ = &*THEME; // load the bundled themes outside the timed runs
    report("fs::read", 7, || timed(|| black_box(std::fs::read(path))).1);
    report("Buffer::open (read + utf8 + rope)", 7, || {
        timed(|| black_box(Buffer::open(path).unwrap())).1
    });
    report("Buffer::from_str (CRLF scan + copy + rope)", 7, || {
        timed(|| black_box(Buffer::from_str(&TEXT))).1
    });
    report("Highlighter::for_buffer (UI-thread part)", 7, || {
        let b = Buffer::open(path).unwrap();
        let (h, d) = timed(|| Highlighter::for_buffer(&b));
        drop(h);
        settle();
        d
    });
    std::fs::remove_file(path).ok();
}

/// The headless part of `main` before the window opens, then opening `path` and highlighting
/// its first screen, as the first frame does. Prints each step's time from `t0`. Process-wide
/// lazies make only the first call in a process meaningful: run each caller alone.
fn startup(t0: Instant, path: &Path) {
    let step = |name: &str, last: &mut Duration| {
        let now = t0.elapsed();
        println!(
            "  {name:<46} {:>8.3} ms  (at {:>8.3} ms)",
            ms(now - *last),
            ms(now)
        );
        *last = now;
    };
    let mut last = t0.elapsed();
    step("(warm threads spawned)", &mut last);
    let dir = std::env::temp_dir().join(format!("kiln-bench-cfg-{}", std::process::id()));
    for f in [settings::SETTINGS_FILE, settings::KEYMAP_FILE] {
        settings::ensure_file(&dir, f).unwrap();
    }
    last = t0.elapsed();
    let (s, _) = settings::load(&dir, &Default::default());
    let keymap = std::fs::read_to_string(dir.join(settings::KEYMAP_FILE)).unwrap();
    black_box(settings::parse_keymap(&keymap));
    step("settings + keymap parse (default files)", &mut last);
    let real = settings::config_dir();
    black_box(real.as_deref().map(|d| Plugins::load(&d.join("plugins"))));
    step("Plugins::load (user's plugins dir)", &mut last);
    black_box(real.as_deref().and_then(session::load));
    step("session::load (user's session)", &mut last);
    highlight::set_theme(&s.theme);
    step("set_theme (loads bundled themes)", &mut last);
    let b = Buffer::open(path).unwrap();
    step("Buffer::open", &mut last);
    let mut h = Highlighter::for_buffer(&b);
    step("Highlighter::for_buffer (loads syntaxes)", &mut last);
    // The first frame, with the real per-frame parse budget.
    let mut budget = highlight::FRAME_BUDGET;
    let shown = (0..SCREEN)
        .filter(|&l| h.line_within(&b, l, &mut budget).is_some())
        .count();
    step(
        &format!("first frame: {shown}/{SCREEN} lines highlighted"),
        &mut last,
    );
    screen(&mut h, &b, 0);
    step("rest of the first screen (unlimited budget)", &mut last);
    println!(
        "  total to first highlighted screen: {:.3} ms",
        ms(t0.elapsed())
    );
    std::fs::remove_dir_all(dir).ok();
}

/// `src/editor.rs`: a real, mid-sized Rust file.
fn editor_rs() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src/editor.rs"))
}

/// Run alone: `cargo test --release bench_startup_cold -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_startup_cold() {
    let t0 = Instant::now();
    println!("\n== startup, everything on the calling thread");
    startup(t0, &editor_rs());
}

/// Run alone: `cargo test --release bench_startup_warm -- --ignored --nocapture`.
/// `main` starts `highlight::warm` before the window is created; joining it here stands in for
/// platform and window setup taking at least as long (not measurable headless).
#[test]
#[ignore]
fn bench_startup_warm() {
    crate::timings::start(); // KILN_TIMINGS=<file> logs the warm thread's marks there
    let t0 = Instant::now();
    let warm = highlight::warm(vec![editor_rs()]).unwrap();
    warm.join().unwrap();
    println!("\n== startup after highlight::warm finished");
    println!("  warm thread wall time: {:.3} ms", ms(t0.elapsed()));
    startup(Instant::now(), &editor_rs());
}

/// Every `src/*.rs` as a restored session's tabs, `src/editor.rs` active (bundled data loaded
/// first). Reading the files one by one (before) and on several threads (now); every tab's
/// highlighter parsing at once (before) and only the shown one's (now, `for_buffer_lazy`): the
/// active tab's first frame and its whole-file background parse.
#[test]
#[ignore]
fn bench_startup_session() {
    let _s = serial();
    highlight::warm(vec![editor_rs()]).unwrap().join().unwrap();
    let dir = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src"));
    let mut paths: Vec<PathBuf> = (std::fs::read_dir(dir).unwrap())
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .collect();
    paths.sort();
    let active = paths.iter().position(|p| p.ends_with("editor.rs")).unwrap();
    println!("\n== session restore: {} tabs", paths.len());
    let open = |p: &mut PathBuf| Buffer::open(p).unwrap();
    black_box(paths.iter_mut().map(open).collect::<Vec<_>>()); // file cache warm for both
    report("read every tab, one by one", 5, || {
        timed(|| black_box(paths.iter_mut().map(open).collect::<Vec<_>>())).1
    });
    report("read every tab, workspace::par_map", 5, || {
        timed(|| black_box(crate::workspace::par_map(&mut paths, open))).1
    });
    let bufs: Vec<Buffer> = paths.iter_mut().map(open).collect();
    for (name, make) in [
        (
            "every tab parses",
            Highlighter::for_buffer as fn(&Buffer) -> Highlighter,
        ),
        ("shown tab parses", Highlighter::for_buffer_lazy),
    ] {
        println!("  -- {name}");
        let t0 = Instant::now();
        let (mut hs, d) = timed(|| bufs.iter().map(make).collect::<Vec<_>>());
        println!("  {:<46} {:>8.3} ms", "a highlighter per tab", ms(d));
        let (h, b) = (&mut hs[active], &bufs[active]);
        let mut budget = highlight::FRAME_BUDGET;
        let (shown, d) = timed(|| {
            (0..SCREEN)
                .filter(|&l| h.line_within(b, l, &mut budget).is_some())
                .count()
        });
        println!(
            "  {:<46} {:>8.3} ms",
            format!("first frame: {shown}/{SCREEN} lines"),
            ms(d)
        );
        println!(
            "  {:<46} {:>8.3} ms",
            "rest of the first screen",
            ms(screen(h, b, 0))
        );
        wait_done(h);
        println!(
            "  {:<46} {:>8.3} ms",
            "active tab fully parsed (background)",
            ms(t0.elapsed())
        );
        drop(hs);
        std::thread::sleep(Duration::from_millis(500)); // the other parsers stop
    }
}

/// A restored tab holding a ~50 MB file: what reading it costs the UI thread.
#[test]
#[ignore]
fn bench_startup_big_tab() {
    let _s = serial();
    let file = TempFile::new("kiln-bench-50mb.rs", &huge_text_part(45_000));
    report("Buffer::open, ~50 MB", 3, || {
        timed(|| black_box(Buffer::open(&file.0).unwrap())).1
    });
}

/// Run alone: costs of syntect's bundled data, each in a cold process state where it matters.
#[test]
#[ignore]
fn bench_syntect_load() {
    let _s = serial();
    println!("\n== syntect bundled data");
    report("SyntaxSet::load_defaults_newlines", 5, || {
        timed(|| black_box(syntect::parsing::SyntaxSet::load_defaults_newlines())).1
    });
    report("SyntaxSet::load_defaults_nonewlines", 5, || {
        timed(|| black_box(syntect::parsing::SyntaxSet::load_defaults_nonewlines())).1
    });
    report("ThemeSet::load_defaults", 5, || {
        timed(|| black_box(syntect::highlighting::ThemeSet::load_defaults())).1
    });
    let b = Buffer::open(&editor_rs()).unwrap();
    // Each run loads a fresh SyntaxSet, so its Rust regexes are compiled again.
    report("first Rust screen in a fresh SyntaxSet", 5, || {
        use syntect::easy::HighlightLines;
        let ss = syntect::parsing::SyntaxSet::load_defaults_newlines();
        let syntax = ss.find_syntax_by_extension("rs").unwrap();
        let mut hl = HighlightLines::new(syntax, &THEME);
        timed(|| {
            for l in 0..SCREEN {
                black_box(
                    hl.highlight_line(&format!("{}\n", b.line_text(l)), &ss)
                        .unwrap(),
                );
            }
        })
        .1
    });
}

#[test]
#[ignore]
fn bench_highlight() {
    let _s = serial();
    let b = big();
    println!("\n== highlight: {} lines", b.len_lines());
    report("cold full background parse", 3, || {
        let (h, d) = timed(|| {
            let h = Highlighter::for_buffer(&b);
            wait_done(&h);
            h
        });
        assert!(h.cached(b.len_lines() - 2).is_some(), "spans published");
        d
    });
    report("line_within: one screen at top, cold", 9, || {
        let mut h = Highlighter::for_buffer(&b);
        let d = screen(&mut h, &b, 0);
        drop(h);
        settle();
        d
    });
    let mut h = Highlighter::for_buffer(&b);
    wait_done(&h);
    println!(
        "    {} checkpoints of CHECKPOINT_LINES = {}, {} bytes each plus their stacks",
        h.bench_checkpoints(),
        highlight::CHECKPOINT_LINES,
        size_of::<(
            syntect::parsing::ParseState,
            syntect::highlighting::HighlightState
        )>()
    );
    // A jump to an unseen place: parse from the nearest checkpoint.
    let mut mid = b.len_lines() / 2 + 77;
    report("line_within: one screen after a jump, parsed", 9, || {
        mid += 1000;
        screen(&mut h, &b, mid)
    });
    report("line_within: one screen, all cached", 9, || {
        screen(&mut h, &b, 0)
    });
    drop(h);
}

/// Per-keystroke highlight cost of `edit` (then `revert`) at `line`: UI-thread `invalidate`,
/// the next frame's screen re-parse, and the background re-parse until it converges.
fn keystroke(
    label: &str,
    runs: usize,
    line: usize,
    edit: impl Fn(&mut Buffer),
    revert: impl Fn(&mut Buffer),
) {
    let mut b = big();
    let line = line.min(b.len_lines() - 1);
    let top = line.saturating_sub(SCREEN / 2);
    let mut h = Highlighter::for_buffer(&b);
    wait_done(&h);
    screen(&mut h, &b, top);
    let (mut inv, mut frame, mut conv, mut lines) = (vec![], vec![], vec![], vec![]);
    for i in 0..runs * 2 {
        let at = b.line_start(line);
        b.set_selection(Selection::caret(at));
        if i % 2 == 0 {
            edit(&mut b)
        } else {
            revert(&mut b)
        }
        let before = h.bench_progress().1;
        let t = Instant::now();
        let edited = b.take_edited_line().expect("edited");
        h.invalidate(edited, &b);
        inv.push(t.elapsed());
        frame.push(screen(&mut h, &b, top));
        let after = wait_done(&h);
        conv.push(t.elapsed());
        lines.push(after - before);
    }
    let med = |v: &mut Vec<Duration>| {
        v.sort();
        ms(v[v.len() / 2])
    };
    lines.sort();
    println!(
        "{label:<40} invalidate {:>7.3} ms  screen re-parse {:>7.3} ms  converge {:>8.3} ms  ({} lines re-parsed, median of {})",
        med(&mut inv),
        med(&mut frame),
        med(&mut conv),
        lines[lines.len() / 2],
        runs * 2
    );
}

#[test]
#[ignore]
fn bench_keystroke_highlight() {
    let _s = serial();
    println!("\n== per-keystroke highlight (edit + revert)");
    let back = |b: &mut Buffer| {
        b.right(false);
        b.backspace();
    };
    keystroke("'x' at line 0", 10, 0, |b| b.type_text("x"), back);
    keystroke("'x' at line 55k", 10, 55_000, |b| b.type_text("x"), back);
    keystroke(
        "'x' at last line",
        10,
        usize::MAX,
        |b| b.type_text("x"),
        back,
    );
    keystroke(
        "Enter at line 0 (line shift)",
        10,
        0,
        |b| b.newline(),
        |b| {
            b.move_to(b.line_start(1), false);
            b.backspace();
        },
    );
    keystroke(
        "'/*' at line 0 (state change)",
        2,
        0,
        |b| b.insert("/*"),
        |b| {
            b.move_to(2, false);
            b.backspace();
            b.backspace();
        },
    );
}

#[test]
#[ignore]
fn bench_editing() {
    let _s = serial();
    println!("\n== editing (no highlighter)");
    let typing = |name: &str, end: bool, text: &str| {
        let mut b = big();
        let at = if end { b.len_chars() } else { 0 };
        b.set_selection(Selection::caret(at));
        report(name, 2001, || timed(|| b.type_text(text)).1);
    };
    typing("type_text 'a' at line 0 (merged undo)", false, "a");
    typing("type_text ' ' at line 0 (new undo step)", false, " ");
    typing("type_text 'a' at end (merged undo)", true, "a");
    typing("type_text ' ' at end (new undo step)", true, " ");
    typing("type_text '(' at line 0 (auto-pair)", false, "(");

    let mut b = big();
    let first = TEXT.find("self").unwrap();
    let presses: Vec<Duration> = {
        b.set_selection(Selection::caret(b.rope().byte_to_char(first)));
        b.add_next_occurrence(); // selects the word
        (0..100)
            .map(|_| timed(|| b.add_next_occurrence()).1)
            .collect()
    };
    println!(
        "{:<48} press 2 {:>8.3} ms  press 100 {:>8.3} ms",
        "Ctrl+D on 'self'",
        ms(presses[0]),
        ms(presses[99])
    );

    let re = search::compile(&query("self", true)).unwrap();
    let mut b = big();
    let (m, find) = timed(|| search::find_all(b.rope(), &re, 100_000));
    let ((), sel) = timed(|| b.select_ranges(&m));
    let ((), typed) = timed(|| b.type_text("x"));
    let ((), undo) = timed(|| b.undo());
    println!(
        "{:<48} find {:>8.3} ms  select_ranges {:>8.3} ms  type 'x' {:>8.3} ms  undo {:>8.3} ms  ({} cursors)",
        "select all 'self' (Find All) then type",
        ms(find),
        ms(sel),
        ms(typed),
        ms(undo),
        m.len()
    );
}

fn query(text: &str, case_sensitive: bool) -> search::Query {
    search::Query {
        text: text.into(),
        regex: false,
        case_sensitive,
        whole_word: false,
    }
}

#[test]
#[ignore]
fn bench_find() {
    let _s = serial();
    let b = big();
    println!("\n== find");
    report("rope.to_string (copy inside find_all)", 9, || {
        timed(|| black_box(b.rope().to_string())).1
    });
    for (q, case) in [("self", true), ("self", false), ("zzqx", true)] {
        let re = search::compile(&query(q, case)).unwrap();
        let mut n = 0;
        report(&format!("find_all '{q}' case_sensitive={case}"), 9, || {
            let (m, d) = timed(|| search::find_all(b.rope(), &re, 100_000));
            n = m.len();
            d
        });
        println!("    {n} matches");
        // Same ranges as converting each match through the rope.
        let text = b.rope().to_string();
        let want: Vec<_> = re
            .find_iter(&text)
            .map(|m| b.rope().byte_to_char(m.start())..b.rope().byte_to_char(m.end()))
            .collect();
        assert_eq!(search::find_all(b.rope(), &re, 100_000), want);
    }
    let re = search::compile(&search::Query {
        text: r"fn \w+".into(),
        regex: true,
        case_sensitive: true,
        whole_word: false,
    })
    .unwrap();
    report("find_all regex 'fn \\w+'", 9, || {
        timed(|| black_box(search::find_all(b.rope(), &re, 100_000))).1
    });
}

/// 50k deterministic paths like `crates/net_core/src/handler/rope_buffer_123.rs`.
fn paths() -> Vec<String> {
    let words = [
        "core", "net", "ui", "editor", "buffer", "rope", "view", "render", "text", "layout",
        "tree", "file", "search", "theme", "parser", "token", "event", "window", "input", "config",
        "util", "test", "bench", "server", "client", "handler", "model",
    ];
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    let mut w = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        words[(x % words.len() as u64) as usize]
    };
    (0..50_000)
        .map(|i| format!("crates/{}_{}/src/{}/{}_{}_{i}.rs", w(), w(), w(), w(), w()))
        .collect()
}

#[test]
#[ignore]
fn bench_fuzzy() {
    let _s = serial();
    let items = paths();
    println!("\n== fuzzy: {} paths", items.len());
    for q in ["r", "edbuf", "src/editor_view", "zzqx"] {
        let mut out = vec![];
        report(&format!("filter '{q}'"), 7, || {
            let (o, d) = timed(|| fuzzy::filter(q, &items));
            out = o;
            d
        });
        // Fingerprint of the result, to check optimisations keep it identical.
        let sum = out.iter().enumerate().fold(0u64, |acc, (k, (i, sc, idx))| {
            let idx = idx
                .iter()
                .fold(0u64, |h, &j| h.wrapping_mul(131) ^ j as u64);
            let v = (*i as u64) ^ (*sc as u64).rotate_left(17) ^ idx.rotate_left(40);
            acc.wrapping_mul(31).wrapping_add(v ^ k as u64)
        });
        println!("    {} matches, fingerprint {sum:016x}", out.len());
    }

    // Read-only: the cargo registry sources are a big real tree.
    let root = std::env::var_os("CARGO_HOME")
        .map(|h| PathBuf::from(h).join("registry/src"))
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let mut n = 0;
    report(&format!("list_files {}", root.display()), 5, || {
        let ex = crate::project::Excludes::from_settings(&Default::default());
        let (v, d) = timed(|| files::list_files(&root, 50_000, &ex, false));
        n = v.len();
        d
    });
    println!("    {n} files");
}

#[test]
#[ignore]
fn bench_frame() {
    let _s = serial();
    let b = big();
    let mut h = Highlighter::for_buffer(&b);
    wait_done(&h);
    screen(&mut h, &b, 0);
    let fg = 0xc0c5ceu32;
    let color = |s: &syntect::highlighting::Style| {
        let c = s.foreground;
        u32::from_be_bytes([0, c.r, c.g, c.b])
    };
    println!("\n== per-frame CPU work outside GPUI");
    let rows: Vec<(String, Vec<(usize, u32)>)> = (0..MINI_ROWS)
        .map(|i| {
            let sp = h.cached(i).unwrap_or_default();
            (
                b.line_prefix(i, MINI_COLS),
                sp.iter().map(|(n, st)| (*n, color(st))).collect(),
            )
        })
        .collect();
    report("minimap::colored_blocks, 380 rows", 51, || {
        timed(|| {
            for (t, sp) in &rows {
                black_box(minimap::colored_blocks(t, Some(sp), fg, MINI_COLS));
            }
        })
        .1
    });
    report("minimap rows: cached + line_prefix + blocks", 51, || {
        timed(|| {
            for i in 0..MINI_ROWS {
                let sp: Option<Vec<(usize, u32)>> = h
                    .cached(i)
                    .map(|sp| sp.iter().map(|(n, st)| (*n, color(st))).collect());
                black_box(minimap::colored_blocks(
                    &b.line_prefix(i, MINI_COLS),
                    sp.as_deref(),
                    fg,
                    MINI_COLS,
                ));
            }
        })
        .1
    });
    report("text rows: line_within + line_prefix + expand", 51, || {
        let mut budget = unlimited();
        timed(|| {
            for l in 0..SCREEN {
                let sp = h.line_within(&b, l, &mut budget).unwrap().to_vec();
                let dl = display::expand(&b.line_prefix(l, 1000), 4);
                black_box(dl.spans(&sp));
            }
        })
        .1
    });
    // Worst case for the per-frame bracket match: the scan limit.
    let open = TEXT.find("impl Element for TextArea {").unwrap() + 26;
    let at = b.rope().byte_to_char(open);
    report("brackets::matching at a long block", 51, || {
        timed(|| black_box(brackets::matching(b.rope(), at))).1
    });
}

// ---- big files: 100 MB / 2M lines, and one 20 MB line ----

use crate::editor::FrameSim;
use std::fmt::Write as _;

/// Process memory in MB: (private bytes now, peak private bytes, peak working set).
#[cfg(windows)]
fn memory() -> (f64, f64, f64) {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        page_faults: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_nonpaged: usize,
        quota_nonpaged: usize,
        pagefile: usize,
        peak_pagefile: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
    }
    let mut c = Counters {
        cb: size_of::<Counters>() as u32,
        ..Default::default()
    };
    // SAFETY: `c` is a valid PROCESS_MEMORY_COUNTERS of the size passed.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    let mb = |b: usize| b as f64 / (1 << 20) as f64;
    (mb(c.pagefile), mb(c.peak_pagefile), mb(c.peak_working_set))
}

#[cfg(not(windows))]
fn memory() -> (f64, f64, f64) {
    (0., 0., 0.)
}

/// 100k blocks of 20 lines (2M lines, ~110 MB), one "needle" per block.
fn huge_text() -> String {
    huge_text_part(100_000)
}

/// `blocks` of `huge_text`'s blocks.
fn huge_text_part(blocks: usize) -> String {
    let mut s = String::with_capacity(blocks * 1200);
    for i in 0..blocks {
        writeln!(s, "fn item_{i:07}(alpha: u64, beta: u64) -> u64 {{").unwrap();
        for j in 0..18 {
            if j == 9 {
                writeln!(
                    s,
                    "    let needle = alpha.wrapping_mul(beta) + {j:02}; // keep"
                )
                .unwrap();
            } else {
                writeln!(
                    s,
                    "    let value_{j:02} = alpha.wrapping_mul(beta) + gamma_{j:02};"
                )
                .unwrap();
            }
        }
        s.push_str("}\n");
    }
    s
}

/// One 20 MB line of minified JS.
fn long_line() -> String {
    let unit = "function f(a,b){return a+b*2};var x=[1,2,3],y={k:\"v\"};";
    unit.repeat((20 << 20) / unit.len())
}

/// `text` written to a temp file named `name`, removed on drop.
struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str, text: &str) -> Self {
        let p = std::env::temp_dir().join(format!("kiln-bench-{}-{name}", std::process::id()));
        std::fs::write(&p, text).unwrap();
        Self(p)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

static HUGE: LazyLock<String> = LazyLock::new(huge_text);

fn huge() -> Buffer {
    let mut b = Buffer::from_str(&HUGE);
    b.path = Some("huge.rs".into());
    b
}

/// Median of 3 runs of a frame after `setup`.
fn frame3(name: &str, mut setup: impl FnMut() -> FrameSim) {
    report(name, 3, || {
        let mut s = setup();
        let d = timed(|| s.frame()).1;
        drop(s);
        settle();
        d
    });
}

/// Open `name` holding `text`: times, and memory once opened. Run each caller alone for
/// meaningful memory figures (peaks are process-wide).
fn open_big(name: &str, text: impl Fn() -> String) {
    // Written a tenth at a time, so the peak before opening stays low.
    let f = TempFile::new(name, "");
    let (mut lines, mut len) = (0, 0);
    {
        use std::io::Write;
        let mut w = std::fs::File::create(&f.0).unwrap();
        for _ in 0..10 {
            let t = text();
            lines += t.matches('\n').count();
            len += t.len();
            w.write_all(t.as_bytes()).unwrap();
        }
    }
    let lines = lines + 1;
    let mb = len as f64 / 1e6;
    let (base, base_peak, _) = memory();
    println!("\n== open {name}: {lines} lines, {mb:.1} MB");
    report("Buffer::open", 3, || {
        timed(|| black_box(Buffer::open(&f.0).unwrap())).1
    });
    report("open + for_buffer + first frame + len_lines", 3, || {
        let (s, d) = timed(|| {
            let b = Buffer::open(&f.0).unwrap();
            black_box(b.len_lines());
            let mut s = FrameSim::new(b);
            s.frame();
            s
        });
        drop(s);
        settle();
        d
    });
    let b = Buffer::open(&f.0).unwrap();
    let (now, peak, _) = memory();
    println!(
        "    memory: open buffer {:.0} MB private, peak while opening +{:.0} MB over the start",
        now - base,
        peak - base_peak.max(base)
    );
    drop(b);
}

/// Run alone: `cargo test --release bench_big_open_lines -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_big_open_lines() {
    let _s = serial();
    open_big("huge.rs", || huge_text_part(10_000));
}

/// Run alone: `cargo test --release bench_big_open_long_line -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_big_open_long_line() {
    let _s = serial();
    open_big("min.js", || long_line()[..2 << 20].to_string());
}

#[test]
#[ignore]
fn bench_big_scroll() {
    let _s = serial();
    println!("\n== scroll: per-frame work, 2M lines");
    let jump = |s: &mut FrameSim, line: usize| {
        let at = s.buffer.line_start(line.min(s.buffer.len_lines() - 1));
        s.buffer.set_selection(Selection::caret(at));
        s.reveal = true;
    };
    for (label, wrap, fold) in [
        ("", false, false),
        ("wrap ", true, false),
        ("folds ", false, true),
    ] {
        let mk = || {
            let mut s = FrameSim::new(huge());
            s.wrap_on = wrap;
            if fold {
                s.fold_level(1);
            }
            s.frame();
            s
        };
        frame3(&format!("{label}first frame at top"), mk);
        for (where_, line) in [("middle", 1_000_000), ("end", usize::MAX)] {
            frame3(&format!("{label}jump to {where_}"), || {
                let mut s = mk();
                jump(&mut s, line);
                s
            });
        }
        let mut s = mk();
        jump(&mut s, usize::MAX);
        let (m0, _, _) = memory();
        let (mut n, t) = (0, Instant::now());
        loop {
            s.frame();
            n += 1;
            if !s.pending || n == 3000 {
                break;
            }
        }
        println!(
            "{:<48} {n} frames, {:.1} ms, +{:.0} MB private",
            format!("{label}frames until the end is highlighted"),
            ms(t.elapsed()),
            memory().0 - m0
        );
        jump(&mut s, 1_000_000);
        s.frame();
        report(&format!("{label}scroll 1 row in the middle"), 21, || {
            s.top_row += 1;
            timed(|| s.frame()).1
        });
        if fold {
            let mut b = huge();
            report("Fold Level 1 (fold all)", 3, || {
                let mut s = FrameSim::new(std::mem::take(&mut b));
                let d = timed(|| s.fold_level(1)).1;
                b = std::mem::take(&mut s.buffer);
                d
            });
        }
    }

    println!(
        "\n== scroll: highlighted file ({} lines), before the background parse",
        big().len_lines()
    );
    for (where_, line) in [("middle", 55_000), ("end", usize::MAX)] {
        frame3(&format!("jump to {where_} right after open"), || {
            let mut s = FrameSim::new(big());
            jump(&mut s, line);
            s
        });
    }

    println!("\n== one 20 MB line");
    let mut text = Some(long_line());
    let one = Buffer::from_str(&text.take().unwrap());
    for wrap in [false, true] {
        let label = if wrap { "wrap " } else { "" };
        let mk = || {
            let mut s = FrameSim::new(Buffer::from_str(&one.slice(0..one.len_chars())));
            s.wrap_on = wrap;
            s
        };
        frame3(&format!("{label}first frame"), mk);
        let mut s = mk();
        s.frame();
        report(&format!("{label}frame, nothing changed"), 7, || {
            timed(|| s.frame()).1
        });
        s.buffer.set_selection(Selection::caret(10_000_000));
        s.reveal = true;
        s.frame();
        report(&format!("{label}frame, caret mid-line in view"), 7, || {
            timed(|| s.frame()).1
        });
        report(&format!("{label}type 'x' mid-line + frame"), 7, || {
            timed(|| {
                s.buffer.type_text("x");
                s.reveal = true;
                s.frame()
            })
            .1
        });
    }
}

#[test]
#[ignore]
fn bench_big_fold() {
    let _s = serial();
    println!("\n== folding, 2M lines");
    let mut b = huge();
    report("Fold All (brackets, comments, indent)", 3, || {
        let mut s = FrameSim::new(std::mem::take(&mut b));
        let d = timed(|| s.fold_level(1)).1;
        assert_eq!(s.folds.folds().len(), 100_000);
        b = std::mem::take(&mut s.buffer);
        d
    });
    // Typing at the end with every function folded: the folds shift, none is rescanned.
    let mut s = FrameSim::new(b);
    s.fold_level(1);
    let end = s.buffer.len_chars();
    s.buffer.set_selection(Selection::caret(end));
    s.reveal = true;
    s.frame();
    report("folded: type 'a' at end + frame", 21, || {
        timed(|| {
            s.buffer.type_text("a");
            s.reveal = true;
            s.frame()
        })
        .1
    });
    // The gutter on hover: fold markers for a screen of lines.
    let f = crate::fold::Folder {
        syn: crate::fold::syntax_for(Some("rs")),
        rope: s.buffer.rope(),
        tab: 4,
        max: 400,
    };
    report("gutter markers, 41 lines mid-file", 21, || {
        timed(|| (1_000_000..1_000_041).filter(|&l| f.foldable(l)).count()).1
    });
    report("Fold at caret (enclosing), mid-file", 7, || {
        timed(|| black_box(f.enclosing(1_000_010))).1
    });
    let one = Buffer::from_str(&long_line());
    let f = crate::fold::Folder {
        syn: crate::fold::syntax_for(Some("js")),
        rope: one.rope(),
        tab: 4,
        max: 400,
    };
    report("gutter marker on one 20 MB line", 7, || {
        timed(|| black_box(f.foldable(0))).1
    });
}

#[test]
#[ignore]
fn bench_big_edit() {
    let _s = serial();
    println!("\n== edits, 2M lines");
    let mut s = FrameSim::new(huge());
    let end = s.buffer.len_chars();
    s.buffer.set_selection(Selection::caret(end));
    s.reveal = true;
    s.frame();
    report("type 'a' at end + frame", 21, || {
        timed(|| {
            s.buffer.type_text("a");
            s.reveal = true;
            s.frame()
        })
        .1
    });
    drop(s);

    // Vintage: Esc after typing "a b" in insert mode joins its undo steps into one.
    let mut b = huge();
    let mid = b.line_start(1_000_000);
    report("insert 'a b' + Esc (group_undo)", 7, || {
        b.set_selection(Selection::caret(mid));
        let mark = b.undo_mark();
        for t in ["a", " ", "b"] {
            b.type_text(t);
        }
        timed(|| b.group_undo(mark)).1
    });
    drop(b);

    // 10k cursors: select 10k lines, Ctrl+Shift+L, then type.
    let ten_k = |s: &mut FrameSim| {
        let (a, z) = (s.buffer.line_start(500_000), s.buffer.line_end(510_000 - 1));
        s.buffer.set_selection(Selection { anchor: a, head: z });
        timed(|| s.buffer.split_into_lines()).1
    };
    let mut s = FrameSim::new(huge());
    report("Ctrl+Shift+L on 10k lines", 3, || ten_k(&mut s));
    s.buffer.end(false);
    s.frame();
    println!("    {} cursors", s.buffer.selections().len());
    for ch in ["x", "("] {
        report(&format!("10k cursors: type '{ch}' + frame"), 3, || {
            timed(|| {
                s.buffer.type_text(ch);
                s.frame()
            })
            .1
        });
    }
    drop(s);

    let re = search::compile(&query("needle", true)).unwrap();
    let (mut find, mut apply, mut frame, mut undo, mut undo_frame, mut n) =
        (vec![], vec![], vec![], vec![], vec![], 0);
    for _ in 0..3 {
        let mut s = FrameSim::new(huge());
        s.frame();
        let (edits, d) = timed(|| search::replace_all(s.buffer.rope(), &re, "pin", false));
        n = edits.len();
        find.push(d);
        apply.push(timed(|| s.buffer.replace_many(edits)).1);
        frame.push(timed(|| s.frame()).1);
        undo.push(timed(|| s.buffer.undo()).1);
        undo_frame.push(timed(|| s.frame()).1);
    }
    let med = |v: &mut Vec<Duration>| {
        v.sort();
        ms(v[v.len() / 2])
    };
    println!(
        "{:<48} replace_all {:>8.3} ms  replace_many {:>8.3} ms  frame {:>8.3} ms  undo {:>8.3} ms  frame {:>8.3} ms  ({n} matches, median of 3)",
        "replace all 'needle' -> 'pin'",
        med(&mut find),
        med(&mut apply),
        med(&mut frame),
        med(&mut undo),
        med(&mut undo_frame)
    );
}

/// Frames with the per-frame marks on: LSP diagnostics, mini_diff hunks, spell check, rulers.
#[test]
#[ignore]
fn bench_big_marks() {
    let _s = serial();
    // A diagnostic every `every` lines, a hunk every 50 lines.
    let marked = |b: Buffer, every: usize| {
        let lines = b.len_lines();
        let mut s = FrameSim::new(b);
        s.lsp.diags = (0..lines)
            .step_by(every)
            .map(|l| crate::lsp::Diag {
                start: (l as u32, 4),
                end: (l as u32, 10),
                severity: 2,
                message: "unused".into(),
            })
            .collect();
        s.hunks = std::sync::Arc::new(
            (0..lines)
                .step_by(50)
                .map(|l| crate::diff::Hunk {
                    old: l..l + 1,
                    new: l..l + 1,
                })
                .collect(),
        );
        s.spell = true;
        s.rulers = vec![80, 100];
        s.frame();
        s
    };
    for (label, every) in [("10 diags", 200_000), ("2k diags", 1_000)] {
        println!("\n== marks, 2M lines, {label}");
        let mut s = marked(huge(), every);
        let mid = s.buffer.line_start(1_000_000);
        s.buffer.set_selection(Selection::caret(mid));
        s.reveal = true;
        s.frame();
        report("frame, nothing changed", 7, || timed(|| s.frame()).1);
        report("scroll 1 row + frame", 7, || {
            s.top_row += 1;
            timed(|| s.frame()).1
        });
        report("type 'a' mid-file + frame", 7, || {
            timed(|| {
                s.buffer.type_text("a");
                s.reveal = true;
                s.frame()
            })
            .1
        });
    }
    println!("\n== marks, 20 MB line, 1 diag");
    let mut s = marked(Buffer::from_str(&long_line()), 1);
    s.buffer.set_selection(Selection::caret(10_000_000));
    s.reveal = true;
    s.frame();
    report("frame, caret mid-line", 7, || timed(|| s.frame()).1);
    report("type 'x' mid-line + frame", 7, || {
        timed(|| {
            s.buffer.type_text("x");
            s.reveal = true;
            s.frame()
        })
        .1
    });
    // draw_white_space "all": the same frames with every space and tab in view marked.
    let all = settings::DrawWhiteSpace {
        all: true,
        ..Default::default()
    };
    s.white_space = all;
    s.frame();
    report("white space all: frame, caret mid-line", 7, || {
        timed(|| s.frame()).1
    });
    println!("\n== marks, 2M lines, 10 diags, draw_white_space all");
    let mut s = marked(huge(), 200_000);
    s.white_space = all;
    s.buffer
        .set_selection(Selection::caret(s.buffer.line_start(1_000_000)));
    s.reveal = true;
    s.frame();
    report("frame, nothing changed", 7, || timed(|| s.frame()).1);
    report("scroll 1 row + frame", 7, || {
        s.top_row += 1;
        timed(|| s.frame()).1
    });
}

#[test]
#[ignore]
fn bench_big_search() {
    let _s = serial();
    println!("\n== search, 2M lines");
    let b = huge();
    for (q, regex) in [("needle", false), (r"needle\s*=", true), ("zzqx", false)] {
        let re = search::compile(&search::Query {
            text: q.into(),
            regex,
            case_sensitive: true,
            whole_word: false,
        })
        .unwrap();
        let mut n = 0;
        report(&format!("find_all '{q}'"), 3, || {
            let (m, d) = timed(|| search::find_all(b.rope(), &re, 100_000));
            n = m.len();
            d
        });
        println!("    {n} matches");
        report(
            &format!("find bar typing '{q}': UI thread (compile + rope clone)"),
            3,
            || {
                let q = search::Query {
                    text: q.into(),
                    regex,
                    case_sensitive: true,
                    whole_word: false,
                };
                timed(|| black_box((search::compile(&q).unwrap(), b.rope().clone()))).1
            },
        );
        if !regex {
            let sel = 0..0;
            report(
                &format!("jump_forward '{q}' from the top (find bar typing)"),
                3,
                || timed(|| black_box(search::jump_forward(b.rope(), &re, &sel, false))).1,
            );
        }
    }

    // Find in Files: 5k files of ~200 lines.
    let root = std::env::temp_dir().join(format!("kiln-bench-fif-{}", std::process::id()));
    let src = std::fs::read_to_string(editor_rs()).unwrap();
    let chunk: String = src.lines().take(200).collect::<Vec<_>>().join("\n");
    for d in 0..50 {
        let dir = root.join(format!("d{d:02}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..100 {
            std::fs::write(dir.join(format!("f{f:03}.rs")), &chunk).unwrap();
        }
    }
    for q in ["zzqx", "fn"] {
        let re = search::compile(&query(q, false)).unwrap();
        let g = crate::findinfiles::Generation::default();
        let mut hits = 0;
        report(
            &format!("Find in Files '{q}', 5k files (background)"),
            3,
            || {
                let n = g.next();
                let roots = crate::project::Roots::single(root.clone(), Default::default());
                let (r, d) = timed(|| crate::findinfiles::search(&roots, &re, &g, n));
                hits = r.map_or(0, |r| r.0.len());
                d
            },
        );
        println!("    {hits} hits");
    }
    std::fs::remove_dir_all(&root).ok();
}

/// One press of each caret-relative search, from mid-file, at 2M lines.
#[test]
#[ignore]
fn bench_big_find_step() {
    let _s = serial();
    println!("\n== find steps from mid-file, 2M lines");
    let b = huge();
    let mid = b.len_chars() / 2;
    let sel = mid..mid;
    // `item_0000005` is near the top, so from mid-file it wraps after scanning the rest.
    for (pat, whole) in [("needle", false), ("needle", true), ("item_0000005", false)] {
        for forward in [true, false] {
            let name = format!("vintage {pat} whole={whole} forward={forward}");
            report(&name, 3, || {
                timed(|| black_box(crate::vintage::search(&b, pat, mid, forward, whole, 1))).1
            });
        }
    }
    for (q, regex) in [
        ("needle", false),
        (r"let needle = \w+", true),
        (r"needle\s*=", true),
        ("item_0000005", false),
        ("zzqx", false),
    ] {
        let re = search::compile(&search::Query {
            text: q.into(),
            regex,
            case_sensitive: true,
            whole_word: false,
        })
        .unwrap();
        for step in [search::Step::Next, search::Step::Prev] {
            let name = format!(
                "locate '{q}' {}",
                if step == search::Step::Next {
                    "Next"
                } else {
                    "Prev"
                }
            );
            report(&name, 3, || {
                timed(|| {
                    black_box(search::locate(
                        b.rope(),
                        &re,
                        &sel,
                        step,
                        !regex,
                        None,
                        100_000,
                    ))
                })
                .1
            });
        }
    }
    report("goto symbol '@' symbols of the buffer", 3, || {
        timed(|| {
            let lines = b.rope().lines().map(|l| l.to_string()).enumerate();
            black_box(crate::symbols::symbols(lines, "rs"))
        })
        .1
    });
    report(
        "goto symbol '@' symbols of the buffer, lines borrowed",
        3,
        || {
            timed(|| {
                let lines = b.rope().lines().map(std::borrow::Cow::from).enumerate();
                black_box(crate::symbols::symbols(lines, "rs"))
            })
            .1
        },
    );
}

#[test]
#[ignore]
fn bench_big_session() {
    let _s = serial();
    println!("\n== session autosave, 100 MB unsaved buffer");
    let mut b = huge();
    b.type_text("x");
    let dir = std::env::temp_dir().join(format!("kiln-bench-session-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let saver = session::Saver::new(dir.clone());
    let snap = |b: &Buffer| session::Snapshot {
        key: session::Key::default(),
        texts: vec![Some(b.rope().clone())],
    };
    report("snapshot on the UI thread (rope clone)", 7, || {
        timed(|| black_box(snap(&b))).1
    });
    report("into_session + write (background)", 3, || {
        let s = snap(&b);
        let mut w = session::Windows::from_snapshots(vec![]);
        timed(|| {
            let mut sess = s.key.session.clone();
            sess.panes = vec![session::Pane {
                tabs: vec![session::Tab::default()],
                ..Default::default()
            }];
            let s = session::Snapshot {
                key: session::Key {
                    session: sess,
                    marks: vec![],
                },
                texts: s.texts.clone(),
            };
            w = session::Windows::from_snapshots(vec![s]);
            saver.save(saver.ticket(), &w).unwrap()
        })
        .1
    });
    std::fs::remove_dir_all(&dir).ok();
}

/// review10: a folded header whose bracket never closes, typed on before the bracket. Every
/// keystroke touches the fold, and `map_edits` re-runs `region_at` on its header, which lexes
/// to the end of the file looking for the close before falling back to the (3-line) indent
/// region. Control: the same header without the '('.
#[test]
#[ignore]
fn bench_type_on_unclosed_folded_header() {
    let _s = serial();
    println!("\n== typing on a folded 3-line header, 2M balanced lines below");
    let body = "    a;\n".repeat(3) + &"let value = alpha.wrapping_mul(beta);\n".repeat(2_000_000);
    for (name, head) in [
        ("unclosed 'call('", "call(\n"),
        ("control 'call'", "call\n"),
    ] {
        let mut b = Buffer::from_str(&(head.to_string() + &body));
        b.path = Some("huge.rs".into());
        let mut s = FrameSim::new(b);
        let r = crate::fold::Folder {
            syn: crate::fold::syntax_for(Some("rs")),
            rope: s.buffer.rope(),
            tab: 4,
            max: 400,
        }
        .region_at(0)
        .expect("indent region");
        assert_eq!((r.start, r.end), (0, 3));
        s.folds.set_lines(s.buffer.len_lines());
        s.folds.add(r);
        s.buffer.set_selection(Selection::caret(4)); // before the '(' (or the line end)
        s.frame();
        report(
            &format!("type 'a' on folded header + frame, {name}"),
            7,
            || {
                timed(|| {
                    s.buffer.type_text("a");
                    s.frame()
                })
                .1
            },
        );
        assert_eq!(s.folds.folds().len(), 1, "the fold is kept");
    }
}

/// review10: word_separators "" and every ASCII char on a 20 MB line with no white space.
#[test]
#[ignore]
fn bench_review10_words_no_space() {
    let _s = serial();
    println!("\n== review10 words, 20 MB line without white space");
    let line = long_line().replace(' ', "_");
    for seps in [
        "",
        "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
    ] {
        let mut one = Buffer::from_str(&line);
        one.prefs.words = crate::buffer::WordSeps::new(seps);
        let mid = one.len_chars() / 2;
        report(&format!("double-click, {} seps", seps.len()), 3, || {
            timed(|| one.select_word_at(mid)).1
        });
        one.set_selection(Selection::caret(mid));
        report(&format!("word right, {} seps", seps.len()), 3, || {
            one.set_selection(Selection::caret(mid));
            timed(|| one.word_right(false)).1
        });
        one.set_selection(Selection::caret(mid));
        report(&format!("Ctrl+D, {} seps", seps.len()), 3, || {
            one.set_selection(Selection::caret(mid));
            timed(|| one.add_next_occurrence()).1
        });
    }
}

/// review10: draw_white_space leading + trailing on a 20 MB line of spaces, wrapped.
#[test]
#[ignore]
fn bench_review10_white_space_blank_line() {
    let _s = serial();
    println!("\n== review10 draw_white_space on a 20 MB blank line");
    let mut s = FrameSim::new(Buffer::from_str(&" ".repeat(20 << 20)));
    s.white_space = settings::DrawWhiteSpace {
        leading: true,
        trailing: true,
        ..Default::default()
    };
    s.wrap_on = true;
    s.frame();
    report("frame, leading+trailing, wrapped", 3, || {
        timed(|| s.frame()).1
    });
    s.wrap_on = false;
    s.frame();
    report("frame, leading+trailing, unwrapped", 3, || {
        timed(|| s.frame()).1
    });
    s.white_space = Default::default();
    s.frame();
    report("control: frame, none, unwrapped", 3, || {
        timed(|| s.frame()).1
    });
    s.wrap_on = true;
    s.frame();
    report("control: frame, none, wrapped", 3, || timed(|| s.frame()).1);
}

/// review10: other fold paths that read to the end of the file or repeat a look-back.
#[test]
#[ignore]
fn bench_review10_fold_paths() {
    let _s = serial();
    println!("\n== review10 fold paths, 2M lines");
    // A lone Markdown H1 over 2M lines: `region_at` on it (gutter click, or each keystroke on
    // it while folded, via `map_edits`) reads every line.
    let md = String::from("# Title\n")
        + &"Some paragraph text here, nothing special.\n".repeat(2_000_000);
    let b = Buffer::from_str(&md);
    let f = crate::fold::Folder {
        syn: crate::fold::syntax_for(Some("md")),
        rope: b.rope(),
        tab: 4,
        max: 400,
    };
    report("region_at on a lone H1 (Markdown)", 5, || {
        timed(|| black_box(f.region_at(0))).1
    });
    // Fold with many carets: `Editor::fold` calls `enclosing` once per caret, no dedup.
    let h = huge();
    let f = crate::fold::Folder {
        syn: crate::fold::syntax_for(Some("rs")),
        rope: h.rope(),
        tab: 4,
        max: 400,
    };
    report("Fold (enclosing) x 1,000 carets mid-file", 3, || {
        timed(|| {
            for i in 0..1_000 {
                black_box(f.enclosing(1_000_000 + i * 20 + 5));
            }
        })
        .1
    });
    // word_separators "" on a 20 MB minified line: double-click selects the whole line,
    // a rope.char() lookup per char.
    let mut one = Buffer::from_str(&long_line());
    one.prefs.words = crate::buffer::WordSeps::new("");
    let mid = one.len_chars() / 2;
    report("double-click word, seps \"\", 20 MB line", 3, || {
        timed(|| one.select_word_at(mid)).1
    });
}
