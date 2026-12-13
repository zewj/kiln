//! Lua plugins: every `*.lua` file in `<config dir>/plugins` runs once at startup.
//!
//! Lua API, through the global `kiln` table:
//!
//! - `kiln.command(name, fn)` adds "Plugin: name" to the command palette; running it calls `fn()`.
//! - `kiln.on_save(fn(path))` / `kiln.on_open(fn(path))` run after a file is saved / opened.
//! - `kiln.status(msg)` shows `msg` in the status bar.
//! - `print(...)` writes to the console (ctrl+`), whose input line runs Lua here too.
//! - `kiln.buffer`, only inside a command or hook:
//!   - `text()` the whole buffer.
//!   - `selections()` a list of `{from = n, to = n}`.
//!   - `replace(from, to, text)` replaces chars `from..to`.
//!   - `insert(text)` replaces every selection (or inserts at every caret).
//!   - `path()` the file path, or nil for an untitled buffer.
//!
//! Offsets are 0-based char offsets, `to` exclusive (for ASCII text, `text():sub(from + 1, to)`).
//! All offsets and `text()` refer to the buffer as it was when the callback started; the edits
//! are applied together afterwards as one undo step, and must not overlap.
//!
//! Sandbox: only the `string`, `table`, `math`, `utf8` libs plus `os.time/date/clock`; no `io`,
//! `require`, `dofile`/`loadfile` or binary chunks. Each load or callback may run about 10M VM
//! instructions (and 2 s) and the whole state may use 64 MB.

use mlua::{Function, HookTriggers, Lua, LuaOptions, StdLib, Table, VmState};
use std::{
    ops::Range,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
        mpsc,
    },
    time::Duration,
};

/// The buffer a command or hook runs against.
pub trait PluginHost {
    fn text(&self) -> String;
    fn selections(&self) -> Vec<Range<usize>>;
    fn path(&self) -> Option<String>;
}

/// What a command or hook asked for: edits (ascending, disjoint, ready for `replace_many`) and a
/// status message.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub edits: Vec<(Range<usize>, String)>,
    pub status: Option<String>,
    /// Lines from `print`, and a console expression's values.
    pub printed: Vec<String>,
}

#[derive(Clone, Copy, Debug)]
pub enum Event {
    Save,
    Open,
}

const TICK: u32 = 10_000;
const MAX_TICKS: u32 = 1_000; // 10M instructions
const TOO_LONG: &str = "plugin ran too long (over 10M instructions)";
/// How long the UI waits for a Lua call. The instruction limit can't stop one long C call (a
/// backtracking `string.find`), so every call runs on a worker thread and is given up on after
/// this; the worker then stops at its next instruction.
const WAIT: Duration = Duration::from_secs(2);
const TOO_SLOW: &str = "plugin ran too long (over 2 s)";
const CRASHED: &str = "plugin crashed";
const BUSY: &str = "Lua is still busy with a call that ran too long";

pub struct Plugins {
    lua: Lua,
    ticks: Arc<AtomicU32>,
    /// A worker is running (or stuck) in `lua`; touching it now would block the UI thread.
    busy: Arc<AtomicBool>,
}

/// Clears `busy` when the worker ends, even by panic.
struct Done(Arc<AtomicBool>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}

/// What plugins registered.
#[derive(Default)]
struct Registry {
    commands: Vec<(String, Function)>,
    on_save: Vec<Function>,
    on_open: Vec<Function>,
}

/// The buffer snapshot and the requests of the running callback.
struct Session {
    text: String,
    selections: Vec<Range<usize>>,
    path: Option<String>,
    edits: Vec<(Range<usize>, String)>,
    status: Option<String>,
    printed: Vec<String>,
}

impl Plugins {
    pub fn new() -> Self {
        // shortcut: no `coroutine` lib, since the instruction hook is per Lua thread; add it with
        // a hook on each new thread if plugins need it.
        let libs = StdLib::STRING | StdLib::TABLE | StdLib::MATH | StdLib::UTF8 | StdLib::OS;
        let lua = Lua::new_with(libs, LuaOptions::default()).expect("Lua state");
        lua.set_memory_limit(64 << 20).ok();
        let ticks = Arc::new(AtomicU32::new(0));
        let t = ticks.clone();
        // One long C call (a huge string.rep, a slow pattern) is not interrupted by this; `WAIT`
        // keeps it off the UI thread.
        lua.set_hook(
            HookTriggers::new().every_nth_instruction(TICK),
            move |_, _| {
                if t.fetch_add(1, SeqCst) >= MAX_TICKS {
                    return Err(mlua::Error::runtime(TOO_LONG));
                }
                Ok(VmState::Continue)
            },
        )
        .expect("Lua hook");
        lua.set_app_data(Registry::default());
        let p = Self {
            lua,
            ticks,
            busy: Arc::new(AtomicBool::new(false)),
        };
        p.setup().expect("kiln Lua API");
        p
    }

    fn setup(&self) -> mlua::Result<()> {
        let lua = &self.lua;
        let ticks = self.ticks.clone();
        let exhausted = lua.create_function(move |_, ()| Ok(ticks.load(SeqCst) > MAX_TICKS))?;
        lua.load(
            r#"
            local exhausted, too_long = ...
            os = { time = os.time, date = os.date, clock = os.clock }
            dofile, loadfile = nil, nil
            local raw_load = load
            load = function(chunk, name, _, ...) return raw_load(chunk, name, "t", ...) end
            -- pcall must not swallow the instruction limit.
            local function guard(...)
                if exhausted() then error(too_long, 0) end
                return ...
            end
            local raw_pcall, raw_xpcall = pcall, xpcall
            pcall = function(...) return guard(raw_pcall(...)) end
            xpcall = function(...) return guard(raw_xpcall(...)) end
            "#,
        )
        .call::<()>((exhausted, TOO_LONG))?;
        let kiln = lua.create_table()?;
        kiln.set(
            "command",
            lua.create_function(|lua, (name, f): (String, Function)| {
                let mut reg = registry(lua);
                reg.commands.retain(|(n, _)| *n != name);
                reg.commands.push((name, f));
                Ok(())
            })?,
        )?;
        kiln.set(
            "on_save",
            lua.create_function(|lua, f: Function| {
                registry(lua).on_save.push(f);
                Ok(())
            })?,
        )?;
        kiln.set(
            "on_open",
            lua.create_function(|lua, f: Function| {
                registry(lua).on_open.push(f);
                Ok(())
            })?,
        )?;
        kiln.set(
            "status",
            lua.create_function(|lua, msg: String| {
                session(lua)?.status = Some(msg);
                Ok(())
            })?,
        )?;
        let buffer = lua.create_table()?;
        buffer.set(
            "text",
            lua.create_function(|lua, ()| Ok(session(lua)?.text.clone()))?,
        )?;
        buffer.set(
            "path",
            lua.create_function(|lua, ()| Ok(session(lua)?.path.clone()))?,
        )?;
        buffer.set(
            "selections",
            lua.create_function(|lua, ()| {
                let sels = session(lua)?.selections.clone();
                let list = lua.create_table()?;
                for r in sels {
                    let t: Table = lua.create_table()?;
                    t.set("from", r.start)?;
                    t.set("to", r.end)?;
                    list.push(t)?;
                }
                Ok(list)
            })?,
        )?;
        buffer.set(
            "replace",
            lua.create_function(|lua, (from, to, text): (usize, usize, String)| {
                session(lua)?.edits.push((from..to, text));
                Ok(())
            })?,
        )?;
        buffer.set(
            "insert",
            lua.create_function(|lua, text: String| {
                let mut s = session(lua)?;
                let parts: Vec<_> = s
                    .selections
                    .iter()
                    .map(|r| (r.clone(), text.clone()))
                    .collect();
                s.edits.extend(parts);
                Ok(())
            })?,
        )?;
        kiln.set("buffer", buffer)?;
        let tostring: Function = lua.globals().get("tostring")?;
        lua.globals().set(
            "print",
            lua.create_function(move |lua, values: mlua::MultiValue| {
                let parts = values
                    .into_iter()
                    .map(|v| tostring.call::<String>(v))
                    .collect::<mlua::Result<Vec<_>>>()?;
                let line = parts.join("\t");
                match lua.app_data_mut::<Session>() {
                    Some(mut s) => s.printed.push(line),
                    None => crate::console::log(line),
                }
                Ok(())
            })?,
        )?;
        lua.globals().set("kiln", kiln)
    }

    /// Load every `*.lua` in `dir`, in name order. A missing dir is no plugins.
    /// Returns one message per file that failed.
    pub fn load(dir: &Path) -> (Self, Vec<String>) {
        let p = Self::new();
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|f| f.extension().is_some_and(|x| x == "lua"))
            .collect();
        files.sort();
        let mut errors = Vec::new();
        for f in files {
            let name = f
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let result = std::fs::read_to_string(&f)
                .map_err(|e| e.to_string())
                .and_then(|src| p.load_source(&name, &src));
            if let Err(e) = result {
                errors.push(format!("{name}: {e}"));
            }
        }
        (p, errors)
    }

    /// Run one plugin file's source.
    pub fn load_source(&self, name: &str, src: &str) -> Result<(), String> {
        let (name, src) = (format!("={name}"), src.to_string());
        self.off_thread(move |lua| {
            lua.load(src)
                .set_name(name)
                .set_mode(mlua::chunk::ChunkMode::Text)
                .exec()
                .map_err(short)
        })?
    }

    /// Run console input: an expression whose values are printed, or else a statement.
    pub fn eval(&self, src: &str, host: &dyn PluginHost) -> Result<Outcome, String> {
        let src = src.to_string();
        self.run(host, move |lua, _| {
            let chunk = |code: &str| {
                lua.load(code)
                    .set_name("=console")
                    .set_mode(mlua::chunk::ChunkMode::Text)
                    .into_function()
            };
            let f = chunk(&format!("return {src}")).or_else(|_| chunk(&src))?;
            let values: mlua::MultiValue = f.call(())?;
            if !values.is_empty() {
                let line = show(lua, values)?;
                session(lua)?.printed.push(line);
            }
            Ok(())
        })
    }

    pub fn command_names(&self) -> Vec<String> {
        if self.busy.load(SeqCst) {
            return Vec::new();
        }
        let reg = registry(&self.lua);
        reg.commands.iter().map(|(n, _)| n.clone()).collect()
    }

    pub fn run_command(&self, name: &str, host: &dyn PluginHost) -> Result<Outcome, String> {
        if self.busy.load(SeqCst) {
            return Err(BUSY.into());
        }
        let f = (registry(&self.lua).commands.iter())
            .find(|(n, _)| n == name)
            .map(|(_, f)| f.clone())
            .ok_or_else(|| format!("no plugin command {name:?}"))?;
        self.run(host, move |_, _| f.call::<()>(()))
    }

    /// Run every hook for `event`, with the host's path as argument; their edits form one batch.
    pub fn fire(&self, event: Event, host: &dyn PluginHost) -> Result<Outcome, String> {
        if self.busy.load(SeqCst) {
            return Err(BUSY.into());
        }
        let hooks = {
            let reg = registry(&self.lua);
            match event {
                Event::Save => reg.on_save.clone(),
                Event::Open => reg.on_open.clone(),
            }
        };
        if hooks.is_empty() {
            return Ok(Outcome::default());
        }
        self.run(host, move |_, path| {
            hooks.iter().try_for_each(|f| f.call::<()>(path.clone()))
        })
    }

    /// Call `f` (given the path) with a snapshot of `host` as `kiln.buffer`.
    fn run(
        &self,
        host: &dyn PluginHost,
        f: impl FnOnce(&Lua, Option<String>) -> mlua::Result<()> + Send + 'static,
    ) -> Result<Outcome, String> {
        let text = host.text();
        let len = text.chars().count();
        let path = host.path();
        let session = Session {
            text,
            selections: host.selections(),
            path: path.clone(),
            edits: Vec::new(),
            status: None,
            printed: Vec::new(),
        };
        let (result, s) = self.off_thread(move |lua| {
            lua.set_app_data(session);
            let result = f(lua, path);
            let s = lua.remove_app_data::<Session>().expect("session");
            (result, s)
        })?;
        result.map_err(short)?;
        Ok(Outcome {
            edits: normalize(s.edits, len)?,
            status: s.status,
            printed: s.printed,
        })
    }

    /// Run `job` on a worker thread with a fresh instruction budget, waiting at most `WAIT`.
    fn off_thread<T: Send + 'static>(
        &self,
        job: impl FnOnce(&Lua) -> T + Send + 'static,
    ) -> Result<T, String> {
        if self.busy.swap(true, SeqCst) {
            return Err(BUSY.into());
        }
        self.ticks.store(0, SeqCst);
        let (lua, done) = (self.lua.clone(), Done(self.busy.clone()));
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let out = job(&lua);
            drop(done);
            tx.send(out).ok();
        });
        rx.recv_timeout(WAIT).map_err(|e| match e {
            // The worker panicked before sending.
            mpsc::RecvTimeoutError::Disconnected => CRASHED.to_string(),
            mpsc::RecvTimeoutError::Timeout => {
                // Out of budget, so the worker errors at its next instruction.
                self.ticks.store(MAX_TICKS * 2, SeqCst);
                TOO_SLOW.to_string()
            }
        })
    }
}

impl Drop for Plugins {
    fn drop(&mut self) {
        // Dropping the first `Lua` handle collects garbage under the lock a stuck worker holds;
        // leave the state to that worker instead.
        if self.busy.load(SeqCst) {
            let handle = self.lua.clone();
            std::mem::forget(std::mem::replace(&mut self.lua, handle));
        }
    }
}

impl Default for Plugins {
    fn default() -> Self {
        Self::new()
    }
}

fn registry(lua: &Lua) -> mlua::AppDataRefMut<'_, Registry> {
    lua.app_data_mut::<Registry>().expect("registry")
}

fn session(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, Session>> {
    lua.app_data_mut::<Session>().ok_or_else(|| {
        mlua::Error::runtime("kiln.buffer and kiln.status only work inside a command or hook")
    })
}

/// Values as `print` shows them: `tostring` of each, tab-separated.
fn show(lua: &Lua, values: mlua::MultiValue) -> mlua::Result<String> {
    let tostring: Function = lua.globals().get("tostring")?;
    let parts = values
        .into_iter()
        .map(|v| tostring.call::<String>(v))
        .collect::<mlua::Result<Vec<_>>>()?;
    Ok(parts.join("\t"))
}

/// The first line of a Lua error (the rest is a traceback).
fn short(e: mlua::Error) -> String {
    e.to_string().lines().next().unwrap_or_default().to_string()
}

/// Sort edits for `replace_many`; out-of-range or overlapping edits are an error.
fn normalize(
    mut edits: Vec<(Range<usize>, String)>,
    len: usize,
) -> Result<Vec<(Range<usize>, String)>, String> {
    edits.sort_by_key(|(r, _)| (r.start, r.end));
    for (r, _) in &edits {
        if r.start > r.end || r.end > len {
            return Err(format!(
                "edit {}..{} is outside the buffer (0..{len})",
                r.start, r.end
            ));
        }
    }
    for w in edits.windows(2) {
        let (a, b) = (&w[0].0, &w[1].0);
        if b.start < a.end || b.start == a.start {
            return Err(format!(
                "edits {}..{} and {}..{} overlap",
                a.start, a.end, b.start, b.end
            ));
        }
    }
    Ok(edits)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        text: String,
        sels: Vec<Range<usize>>,
    }

    impl PluginHost for Fake {
        fn text(&self) -> String {
            self.text.clone()
        }
        fn selections(&self) -> Vec<Range<usize>> {
            self.sels.clone()
        }
        fn path(&self) -> Option<String> {
            Some("a.txt".into())
        }
    }

    fn fake(text: &str, sels: &[(usize, usize)]) -> Fake {
        Fake {
            text: text.into(),
            sels: sels.iter().map(|&(a, b)| a..b).collect(),
        }
    }

    fn plugins(src: &str) -> Plugins {
        let p = Plugins::new();
        p.load_source("test.lua", src).unwrap();
        p
    }

    /// Review 7: the instruction limit can't stop one long C call, and console input reaches
    /// it directly: a backtracking pattern freezes the UI thread.
    #[test]
    fn review7_console_eval_cannot_freeze_in_a_pattern() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let p = Plugins::new();
            let r = p.eval(r#"("a"):rep(2000):find(".-.-.-b")"#, &fake("", &[]));
            tx.send(r.is_err()).ok();
        });
        let done = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert!(done.is_ok(), "eval still running after 5 s");
    }

    /// While a given-up call still holds the Lua state, later calls fail at once instead of
    /// waiting on it.
    #[test]
    fn calls_after_a_stuck_one_fail_fast() {
        let p = Plugins::new();
        let err = (p.eval(r#"("a"):rep(2000):find(".-.-.-b")"#, &fake("", &[]))).unwrap_err();
        assert!(err.contains("too long"), "{err}");
        let t = std::time::Instant::now();
        let err = p.eval("1", &fake("", &[])).unwrap_err();
        assert!(err.contains("busy"), "{err}");
        assert!(p.command_names().is_empty());
        assert!(p.fire(Event::Save, &fake("", &[])).is_err());
        assert!(t.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn eval_prints_an_expression_value() {
        let p = Plugins::new();
        let out = p.eval("1 + 2", &fake("", &[])).unwrap();
        assert_eq!(out.printed, ["3"]);
        let out = p.eval("'a', nil, true", &fake("", &[])).unwrap();
        assert_eq!(out.printed, ["a\tnil\ttrue"]);
    }

    #[test]
    fn eval_runs_statements_that_keep_state() {
        let p = Plugins::new();
        assert!(p.eval("x = 5", &fake("", &[])).unwrap().printed.is_empty());
        assert_eq!(p.eval("x * 2", &fake("", &[])).unwrap().printed, ["10"]);
        let out = p.eval("for i = 1, 2 do print('n', i) end", &fake("", &[]));
        assert_eq!(out.unwrap().printed, ["n\t1", "n\t2"]);
    }

    #[test]
    fn eval_reaches_the_buffer() {
        let p = Plugins::new();
        let host = fake("hello", &[(5, 5)]);
        assert_eq!(p.eval("#kiln.buffer.text()", &host).unwrap().printed, ["5"]);
        let out = p.eval("kiln.buffer.insert('!')", &host).unwrap();
        assert_eq!(out.edits, [(5..5, "!".to_string())]);
    }

    #[test]
    fn eval_reports_errors() {
        let p = Plugins::new();
        let e = p.eval("error('boom')", &fake("", &[])).unwrap_err();
        assert!(e.contains("boom"), "{e}");
        assert!(p.eval("this is not lua", &fake("", &[])).is_err());
        let e = p.eval("while true do end", &fake("", &[])).unwrap_err();
        assert!(e.contains("too long"), "{e}");
        // Still usable afterwards.
        assert_eq!(p.eval("1", &fake("", &[])).unwrap().printed, ["1"]);
    }

    #[test]
    fn command_runs_and_edits() {
        let p = plugins(
            r#"kiln.command("Upper", function()
                local t = kiln.buffer.text()
                for _, s in ipairs(kiln.buffer.selections()) do
                    kiln.buffer.replace(s.from, s.to, t:sub(s.from + 1, s.to):upper())
                end
                kiln.status("done")
            end)"#,
        );
        assert_eq!(p.command_names(), ["Upper"]);
        let out = p.run_command("Upper", &fake("abc def", &[(0, 3)])).unwrap();
        assert_eq!(out.edits, [(0..3, "ABC".to_string())]);
        assert_eq!(out.status.as_deref(), Some("done"));
    }

    #[test]
    fn edits_come_back_as_one_sorted_batch() {
        let p = plugins(
            r#"kiln.command("Many", function()
                kiln.buffer.replace(6, 8, "Z")
                kiln.buffer.insert("-")
            end)"#,
        );
        let out = p
            .run_command("Many", &fake("ab cd ef", &[(0, 0), (3, 5)]))
            .unwrap();
        assert_eq!(
            out.edits,
            [
                (0..0, "-".to_string()),
                (3..5, "-".to_string()),
                (6..8, "Z".to_string())
            ]
        );
    }

    #[test]
    fn bad_edits_are_errors_not_panics() {
        let p = plugins(
            r#"kiln.command("Far", function() kiln.buffer.replace(0, 99, "") end)
               kiln.command("Back", function() kiln.buffer.replace(2, 1, "") end)
               kiln.command("Overlap", function()
                   kiln.buffer.replace(0, 2, "") kiln.buffer.replace(1, 3, "")
               end)"#,
        );
        let host = fake("abcd", &[(0, 0)]);
        for name in ["Far", "Back", "Overlap"] {
            assert!(p.run_command(name, &host).is_err(), "{name}");
        }
    }

    #[test]
    fn on_save_fires_with_path() {
        let p = plugins(r#"kiln.on_save(function(path) kiln.status("saved " .. path) end)"#);
        let out = p.fire(Event::Save, &fake("", &[(0, 0)])).unwrap();
        assert_eq!(out.status.as_deref(), Some("saved a.txt"));
        let out = p.fire(Event::Open, &fake("", &[(0, 0)])).unwrap();
        assert_eq!(out.status, None);
    }

    #[test]
    fn syntax_error_is_reported_and_others_still_load() {
        let dir = std::env::temp_dir().join(format!("kiln-plugins-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.lua"), r#"kiln.command("A", function() end)"#).unwrap();
        std::fs::write(dir.join("b.lua"), "this is not lua").unwrap();
        std::fs::write(dir.join("c.lua"), r#"kiln.command("C", function() end)"#).unwrap();
        std::fs::write(dir.join("notes.txt"), "ignored").unwrap();
        let (p, errors) = Plugins::load(&dir);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(p.command_names(), ["A", "C"]);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].starts_with("b.lua"), "{errors:?}");
    }

    #[test]
    fn missing_dir_is_no_plugins() {
        let (p, errors) = Plugins::load(Path::new("/no/such/kiln/plugins"));
        assert!(p.command_names().is_empty() && errors.is_empty());
    }

    #[test]
    fn infinite_loops_are_stopped() {
        let p = plugins(r#"kiln.command("Spin", function() while true do end end)"#);
        let err = p.run_command("Spin", &fake("", &[(0, 0)])).unwrap_err();
        assert!(err.contains("too long"), "{err}");
        // The budget is per call: the next one runs again.
        assert!(p.run_command("Spin", &fake("", &[(0, 0)])).is_err());
        let err = Plugins::new()
            .load_source("spin.lua", "while true do end")
            .unwrap_err();
        assert!(err.contains("too long"), "{err}");
        let p = plugins(
            r#"kiln.command("Sneaky", function()
                while true do pcall(function() while true do end end) end
            end)"#,
        );
        let err = p.run_command("Sneaky", &fake("", &[(0, 0)])).unwrap_err();
        assert!(err.contains("too long"), "{err}");
    }

    #[test]
    fn unsafe_libs_are_missing() {
        let p = plugins(
            r#"assert(io == nil and require == nil and dofile == nil and loadfile == nil)
               assert(os.execute == nil and os.exit == nil and os.remove == nil)
               assert(os.date and string.upper)
               assert(load("\27Lua") == nil)
               assert(load("return string.upper('a')")() == "A")"#,
        );
        assert!(p.command_names().is_empty());
        assert!(p.load_source("x.lua", "io.open('x')").is_err());
        assert!(p.load_source("x.lua", "os.execute('echo hi')").is_err());
    }

    #[test]
    fn shipped_example_works() {
        let p = plugins(include_str!("../plugins/example.lua"));
        assert_eq!(p.command_names(), ["Insert Date", "Uppercase Selection"]);
        let out = p.run_command("Uppercase Selection", &fake("éb cd", &[(1, 2), (3, 5)]));
        assert_eq!(
            out.unwrap().edits,
            [(1..2, "B".to_string()), (3..5, "CD".to_string())]
        );
        let out = p.run_command("Insert Date", &fake("", &[(0, 0)])).unwrap();
        assert_eq!(out.edits[0].1.len(), 10);
    }

    /// Review 8: a worker that panics is reported as a crash, not as running too long, and
    /// leaves Lua free for the next call.
    #[test]
    fn panicking_worker_is_a_crash() {
        let p = Plugins::new();
        let err = p.off_thread(|_| -> u8 { panic!("boom") }).unwrap_err();
        assert_eq!(err, CRASHED);
        assert_eq!(p.off_thread(|_| 7).unwrap(), 7);
    }

    #[test]
    fn buffer_outside_a_callback_is_an_error() {
        let p = Plugins::new();
        assert!(p.load_source("x.lua", "kiln.buffer.text()").is_err());
    }
}
