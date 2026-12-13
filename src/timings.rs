//! Opt-in start-up timings. With `KILN_TIMINGS=1` each `mark` appends a line to
//! `kiln-timings.txt` in the temp folder (any other value is the file to write instead): ms since
//! the process was created, the thread, and the phase. Off, a mark costs one atomic load.

use std::{
    io::Write,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::Instant,
};

struct Log {
    /// `main`'s start, and how long after process creation that was.
    t0: Instant,
    offset_ms: f64,
    file: Mutex<std::fs::File>,
}

static LOG: OnceLock<Option<Log>> = OnceLock::new();

/// Call first thing in `main`: starts the clock and the log if `KILN_TIMINGS` asks for one.
pub fn start() {
    LOG.get_or_init(|| {
        let v = std::env::var_os("KILN_TIMINGS").filter(|v| !v.is_empty() && v != "0")?;
        let path = match v.to_str() {
            Some("1") => std::env::temp_dir().join("kiln-timings.txt"),
            _ => PathBuf::from(v),
        };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()?;
        let log = Log {
            t0: Instant::now(),
            offset_ms: since_process_created(),
            file: Mutex::new(file),
        };
        let mut f = log.file.lock().ok()?;
        writeln!(f, "--- kiln start-up, pid {}", std::process::id()).ok()?;
        writeln!(f, "{:>9.2} ms  [main] main() entered", log.offset_ms).ok()?;
        drop(f);
        Some(log)
    });
}

/// Record that `phase` just finished.
pub fn mark(phase: &str) {
    let Some(Some(log)) = LOG.get() else { return };
    let ms = log.offset_ms + log.t0.elapsed().as_secs_f64() * 1e3;
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("?");
    if let Ok(mut f) = log.file.lock() {
        let _ = writeln!(f, "{ms:>9.2} ms  [{name}] {phase}");
    }
}

/// Ms from this process's creation to now: what the loader and runtime took before `main`.
#[cfg(windows)]
fn since_process_created() -> f64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetProcessTimes(p: isize, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        fn GetSystemTimePreciseAsFileTime(t: *mut u64);
    }
    let [mut created, mut now, mut exit, mut kernel, mut user] = [0u64; 5];
    // SAFETY: each pointer is a valid FILETIME-sized (u64) out parameter.
    let ok = unsafe {
        GetSystemTimePreciseAsFileTime(&mut now);
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return 0.;
    }
    now.saturating_sub(created) as f64 / 1e4 // FILETIME counts 100 ns
}

#[cfg(not(windows))]
fn since_process_created() -> f64 {
    0.
}
