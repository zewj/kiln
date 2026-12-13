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
    let (s, _) = settings::load(&dir);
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
    let t0 = Instant::now();
    let warm = highlight::warm(vec![editor_rs()]).unwrap();
    warm.join().unwrap();
    println!("\n== startup after highlight::warm finished");
    println!("  warm thread wall time: {:.3} ms", ms(t0.elapsed()));
    startup(Instant::now(), &editor_rs());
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
        let (v, d) = timed(|| files::list_files(&root, 50_000));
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
