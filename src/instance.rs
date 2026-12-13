//! One kiln per user and config folder. A later launch hands its request (see `cli`) to the
//! running kiln over a named pipe and exits; that kiln opens it in its most recently focused
//! window. Only the same Windows user's processes are talked to, either way.

use crate::cli::{self, Args, HELP, Request};
use crate::editor::Editor;
use crate::workspace::Workspace;
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui::{App, AsyncApp, Entity, Global, Task, WeakEntity, Window, WindowHandle, WindowId};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a running kiln has to take a request before this launch starts on its own.
const ANSWER: Duration = Duration::from_secs(1);
/// The running kiln took the request.
const ACK: u8 = 1;
/// `--wait`: the request's tabs are all closed.
const DONE: u8 = 2;

/// A request a later launch forwarded; dropping `done` (or sending on it) ends its `--wait`.
pub struct Incoming {
    request: Request,
    done: std::sync::mpsc::Sender<()>,
}

/// How this process starts the app.
pub struct Launch {
    /// What its own command line asks for (the first file goes to `first`).
    request: Request,
    /// The first file named, for the first window's workspace (it sets the folder).
    pub first: Option<PathBuf>,
    /// Requests later launches forward, when this process is the running kiln.
    incoming: Option<UnboundedReceiver<Incoming>>,
    /// A running kiln didn't answer: it holds the session, so this one must not restore or
    /// save it.
    pub alone: bool,
}

impl Launch {
    /// Restore the last session: a plain launch that is the only kiln.
    pub fn restores(&self) -> bool {
        !self.alone && self.request.is_plain() && self.first.is_none()
    }

    fn new(mut request: Request, incoming: Option<UnboundedReceiver<Incoming>>) -> Self {
        let first = first_file(&mut request);
        Self {
            request,
            first,
            incoming,
            alone: false,
        }
    }
}

/// The first path if it is a file (or a new one), taken out of `request` unless a line is
/// asked for: the first window opens it, and its folder becomes the window's.
fn first_file(request: &mut Request) -> Option<PathBuf> {
    let first = request.resolved().into_iter().next()?;
    if first.path.is_dir() {
        return None;
    }
    if first.line.is_none() {
        request.paths.remove(0);
    }
    Some(first.path)
}

/// The pipe of the kiln using `config_dir`: a test's scratch config never reaches the real one.
pub fn pipe_name(config_dir: &Path) -> String {
    let key = config_dir.to_string_lossy().to_lowercase();
    let key = key.trim_end_matches(['\\', '/']);
    // FNV-1a: stable across builds, unlike std's hasher.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!(r"\\.\pipe\kiln-{h:016x}")
}

/// Read the command line and settle who opens it: print help or the version and exit, forward
/// it to a running kiln and exit, or return how this process starts.
pub fn startup() -> Launch {
    let args = match cli::parse(std::env::args_os().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            console::eprint(&format!("kiln: {e}\n\n{HELP}"));
            std::process::exit(2);
        }
    };
    if args.help {
        console::print(HELP);
        std::process::exit(0);
    }
    if args.version {
        console::print(&format!("kiln {}\n", env!("CARGO_PKG_VERSION")));
        std::process::exit(0);
    }
    let request = request(&args);
    match crate::settings::config_dir() {
        Some(dir) => pipe::start(request, &pipe_name(&dir)),
        None => Launch::new(request, None),
    }
}

fn request(args: &Args) -> Request {
    let stdin = args.stdin.then(|| {
        let mut bytes = vec![];
        // A missing stdin reads as empty.
        let _ = std::io::stdin().read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let cwd = std::env::current_dir().unwrap_or_default();
    Request::new(args, cwd, stdin)
}

fn send_byte(pipe: &mut File, b: u8) -> bool {
    pipe.write_all(&[b]).is_ok()
}

fn read_byte(pipe: &mut File) -> Option<u8> {
    let mut b = [0];
    pipe.read_exact(&mut b).ok().map(|_| b[0])
}

/// The window requests open in when no new one is asked for.
#[derive(Default)]
struct Focused(Option<WindowId>);
impl Global for Focused {}

/// Remember `window` as the last focused one whenever it is activated.
pub fn track_focus<T: 'static>(entity: &Entity<T>, window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    cx.set_global(Focused(Some(id)));
    entity.update(cx, |_, cx| {
        cx.observe_window_activation(window, move |_, window, cx| {
            if window.is_window_active() {
                cx.set_global(Focused(Some(id)));
            }
        })
        .detach()
    });
}

/// Open this launch's own request in the last of the start-up `windows` once they are built,
/// then serve later launches' requests.
pub fn serve(
    launch: Launch,
    windows: Vec<Task<gpui::Result<WindowHandle<Workspace>>>>,
    cx: &mut App,
) {
    let Launch {
        request, incoming, ..
    } = launch;
    cx.spawn(async move |cx| {
        let mut first = None;
        for w in windows {
            first = w.await.ok().or(first);
        }
        if !request.is_plain() {
            open(request, first, cx).await;
        }
        let Some(mut incoming) = incoming else { return };
        while let Some(inc) = incoming.next().await {
            let wait = inc.request.wait;
            let eds = open(inc.request, None, cx).await;
            if wait {
                cx.spawn(async move |cx| {
                    while cx.update(|cx| eds.iter().any(|e| still_open(e, cx))) {
                        cx.background_executor()
                            .timer(Duration::from_millis(250))
                            .await;
                    }
                    let _ = inc.done.send(());
                })
                .detach();
            }
        }
    })
    .detach();
}

fn still_open(ed: &WeakEntity<Editor>, cx: &App) -> bool {
    ed.upgrade().is_some_and(|ed| {
        crate::all_workspaces(cx)
            .iter()
            .any(|w| w.read(cx).holds(&ed))
    })
}

/// Open `r` and bring its window to the front: in `window` (this launch's own request), in a
/// new window for `-n` or for folders without `-a`, else in the last focused one. Returns the
/// tabs it opened.
async fn open(
    r: Request,
    window: Option<WindowHandle<Workspace>>,
    cx: &mut AsyncApp,
) -> Vec<WeakEntity<Editor>> {
    let (folders, files): (Vec<_>, Vec<_>) =
        r.resolved().into_iter().partition(|l| l.path.is_dir());
    let new = window.is_none() && (r.new_window || (!r.add && !folders.is_empty()));
    let mut window = window.or_else(|| (!new).then(|| cx.update(last_window)).flatten());
    if window.is_none() {
        let opening = cx.update(|cx| crate::open_window(None, None, None, None, cx));
        window = opening.await.ok();
    }
    let Some(window) = window else {
        return vec![];
    };
    let folders = folders.into_iter().map(|l| l.path).collect();
    cx.update(|cx| {
        window.update(cx, |ws, window, cx| {
            let eds = ws.open_request(folders, r.add, files, r.stdin, window, cx);
            window.activate_window();
            eds.iter().map(Entity::downgrade).collect()
        })
    })
    .unwrap_or_default()
}

/// The last focused window, else the newest.
fn last_window(cx: &mut App) -> Option<WindowHandle<Workspace>> {
    let open = &cx.try_global::<crate::Open>()?.windows;
    let focused = cx.try_global::<Focused>().and_then(|f| f.0);
    let (id, _) = (open.iter())
        .find(|(w, _)| Some(*w) == focused)
        .or_else(|| open.last())?;
    let id = *id;
    cx.windows()
        .into_iter()
        .find(|w| w.window_id() == id)?
        .downcast::<Workspace>()
}

#[cfg(windows)]
mod console {
    use std::io::Write;
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE,
        STD_OUTPUT_HANDLE,
    };

    /// Write `s` to `which`. The release exe has no console of its own: with no output
    /// redirected, write to the shell's console, so `kiln --help` shows in cmd and PowerShell.
    fn write(which: STD_HANDLE, s: &str) {
        // SAFETY: plain Win32 calls without pointers.
        let missing = unsafe { GetStdHandle(which) }.is_ok_and(|h| h.is_invalid() || h.0.is_null());
        if !missing {
            let _ = match which {
                STD_ERROR_HANDLE => std::io::stderr().write_all(s.as_bytes()),
                _ => std::io::stdout().write_all(s.as_bytes()),
            };
            return;
        }
        // SAFETY: as above.
        if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok()
            && let Ok(mut con) = std::fs::File::options().write(true).open("CONOUT$")
        {
            let _ = con.write_all(s.as_bytes());
        }
    }

    pub fn print(s: &str) {
        write(STD_OUTPUT_HANDLE, s);
    }

    pub fn eprint(s: &str) {
        write(STD_ERROR_HANDLE, s);
    }
}

#[cfg(not(windows))]
mod console {
    pub fn print(s: &str) {
        print!("{s}");
    }

    pub fn eprint(s: &str) {
        eprint!("{s}");
    }
}

#[cfg(windows)]
mod pipe {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::time::Instant;
    use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE};
    use windows::Win32::Security::{
        EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId,
        GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
    use windows::core::HSTRING;

    /// Who got the pipe name.
    pub(super) enum Elected {
        /// A kiln is serving it: this end talks to it.
        Client(File),
        /// This process won it: the first instance of the pipe.
        Server(File),
        /// Neither within the time, or someone else's pipe. `busy`: a kiln holds it.
        Neither { busy: bool },
    }

    pub fn start(request: Request, name: &str) -> Launch {
        match elect(name, true, ANSWER) {
            Elected::Client(pipe) => forward(pipe, &request, false),
            Elected::Server(pipe) if request.wait => wait_in_new_kiln(pipe, request, name),
            Elected::Server(pipe) => {
                let (tx, rx) = unbounded();
                let name = name.to_string();
                std::thread::spawn(move || listen(pipe, &name, tx));
                Launch::new(request, Some(rx))
            }
            Elected::Neither { busy } => Launch {
                alone: busy,
                ..Launch::new(request, None)
            },
        }
    }

    /// `--wait` with no kiln running: this process must exit when the tabs close, so start a
    /// kiln of its own (a plain launch) and hand it the request.
    fn wait_in_new_kiln(pipe: File, request: Request, name: &str) -> Launch {
        drop(pipe);
        let spawned = std::env::current_exe().and_then(|exe| {
            use std::os::windows::process::CommandExt;
            use std::process::Stdio;
            // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP: outlives this console and its Ctrl+C.
            std::process::Command::new(exe)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(0x0000_0008 | 0x0000_0200)
                .spawn()
        });
        if spawned.is_ok()
            && let Elected::Client(pipe) = elect(name, false, Duration::from_secs(15))
        {
            return forward(pipe, &request, true);
        }
        // shortcut: without a separate kiln, --wait lasts until this one quits.
        Launch::new(request, None)
    }

    /// Connect to the kiln serving `name`, or (`claim`) become it. Two launches at once can't
    /// both win: only one creates the first pipe instance.
    pub(super) fn elect(name: &str, claim: bool, within: Duration) -> Elected {
        let deadline = Instant::now() + within;
        let mut busy = false;
        loop {
            match File::options().read(true).write(true).open(name) {
                Ok(f) => return Elected::Client(f),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => busy = true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if claim && let Ok(f) = create(name, true) {
                        return Elected::Server(f);
                    }
                }
                Err(_) => return Elected::Neither { busy: false },
            }
            if Instant::now() >= deadline {
                return Elected::Neither { busy };
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn create(name: &str, first: bool) -> std::io::Result<File> {
        let mut mode = PIPE_ACCESS_DUPLEX;
        if first {
            mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let kind = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        // SAFETY: the name outlives the call; no security attributes (the default DACL lets
        // only this user, admins and SYSTEM write).
        let h = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(name),
                mode,
                kind,
                PIPE_UNLIMITED_INSTANCES,
                1 << 16,
                1 << 16,
                0,
                None,
            )
        };
        if h.is_invalid() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: a fresh handle this File now owns.
        Ok(unsafe { File::from_raw_handle(h.0) })
    }

    /// Send `request` to the kiln at the other end of `pipe`, then exit: at once, or for
    /// `--wait` when its tabs are closed. If it doesn't answer in time, start on its own.
    pub(super) fn forward(pipe: File, request: &Request, spawned: bool) -> Launch {
        let h = HANDLE(pipe.as_raw_handle());
        let mut pid = 0;
        // SAFETY: a live pipe handle and a local out-parameter.
        let server = unsafe { GetNamedPipeServerProcessId(h, &mut pid) }.map(|_| pid);
        let Ok(pid) = server
            .map_err(drop)
            .and_then(|p| same_user(p).then_some(p).ok_or(()))
        else {
            // Maybe this user's kiln running elevated: leave its session alone.
            return Launch {
                alone: true,
                ..Launch::new(request.clone(), None)
            };
        };
        // Let it bring its window to the front over this process's console.
        // SAFETY: no pointers.
        let _ = unsafe { AllowSetForegroundWindow(pid) };
        // A freshly started kiln may take longer to get to its pipe.
        let within = if spawned {
            Duration::from_secs(15)
        } else {
            ANSWER
        };
        let Some(mut pipe) = send(pipe, request, within) else {
            return Launch {
                alone: true,
                ..Launch::new(request.clone(), None)
            };
        };
        if request.wait {
            // DONE, or the kiln quit: either way the tabs are gone.
            let _ = read_byte(&mut pipe);
        }
        std::process::exit(0);
    }

    /// Send `request` and give the kiln `within` to take it: the pipe if it did.
    pub(super) fn send(pipe: File, request: &Request, within: Duration) -> Option<File> {
        let (tx, rx) = std::sync::mpsc::channel();
        let req = request.clone();
        std::thread::spawn(move || {
            let mut pipe = pipe;
            let ok =
                cli::write_request(&mut pipe, &req).is_ok() && read_byte(&mut pipe) == Some(ACK);
            let _ = tx.send(ok.then_some(pipe));
        });
        rx.recv_timeout(within).ok().flatten()
    }

    /// Serve the pipe: each connection gets its own thread. The next instance is created before
    /// a connection is handed off, so the name never vanishes for a launch to claim.
    pub(super) fn listen(first: File, name: &str, tx: UnboundedSender<Incoming>) {
        let mut current = first;
        loop {
            // SAFETY: a live pipe handle, synchronous connect.
            let connected = unsafe { ConnectNamedPipe(HANDLE(current.as_raw_handle()), None) };
            let ok = match connected {
                Ok(()) => true,
                // The client came between create and connect.
                Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
            };
            let next = create(name, false);
            if ok {
                let tx = tx.clone();
                std::thread::spawn(move || talk(current, tx));
            }
            match next {
                Ok(n) => current = n,
                Err(_) => return,
            }
        }
    }

    /// One client: take its request, acknowledge it, and for `--wait` tell it when it's done.
    fn talk(mut pipe: File, tx: UnboundedSender<Incoming>) {
        let mut pid = 0;
        // SAFETY: a live pipe handle and a local out-parameter.
        let client = unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) };
        if client.is_err() || !same_user(pid) {
            return;
        }
        let Ok(request) = cli::read_request(&mut pipe) else {
            return;
        };
        let wait = request.wait;
        let (done, finished) = std::sync::mpsc::channel();
        if tx.unbounded_send(Incoming { request, done }).is_err() || !send_byte(&mut pipe, ACK) {
            return;
        }
        if wait {
            let _ = finished.recv();
            send_byte(&mut pipe, DONE);
        }
        // Closing before the client read the last byte would drop it.
        let _ = pipe.sync_all();
    }

    /// Whether process `pid` runs as the same Windows user as this one.
    fn same_user(pid: u32) -> bool {
        // SAFETY: handles are checked and closed; the SID buffers outlive their use.
        unsafe {
            let Ok(other) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let theirs = user_of(other);
            let _ = CloseHandle(other);
            let mine = user_of(GetCurrentProcess());
            match (mine, theirs) {
                (Some(a), Some(b)) => {
                    let sid = |t: &Vec<u64>| (*(t.as_ptr() as *const TOKEN_USER)).User.Sid;
                    EqualSid(sid(&a), sid(&b)).is_ok()
                }
                _ => false,
            }
        }
    }

    /// `process`'s TOKEN_USER, in the buffer that also holds the SID it points to.
    unsafe fn user_of(process: HANDLE) -> Option<Vec<u64>> {
        let mut token = HANDLE::default();
        // SAFETY: the caller passes a live process handle; the token is closed below.
        unsafe {
            OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
            let mut len = 0;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
            // u64s keep TOKEN_USER's pointer aligned.
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            let got = GetTokenInformation(
                token,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                len,
                &mut len,
            );
            let _ = CloseHandle(token);
            got.ok()?;
            Some(buf)
        }
    }
}

#[cfg(not(windows))]
mod pipe {
    use super::*;

    pub fn start(request: Request, _name: &str) -> Launch {
        Launch::new(request, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_name_is_per_config_dir() {
        let a = pipe_name(Path::new(r"C:\Users\a\AppData\Roaming\kiln"));
        assert_eq!(a, pipe_name(Path::new(r"c:\users\A\AppData\Roaming\kiln\")));
        assert_ne!(a, pipe_name(Path::new(r"C:\scratch\kiln")));
        assert!(a.starts_with(r"\\.\pipe\kiln-"));
    }

    #[test]
    fn first_file_goes_to_the_window_unless_it_has_a_line() {
        let dir = std::env::temp_dir();
        let req = |paths: &[&str]| {
            let args = cli::parse(paths.iter().map(std::ffi::OsString::from)).unwrap();
            Request::new(&args, dir.clone(), None)
        };
        let mut r = req(&["a.rs", "b.rs"]);
        assert_eq!(first_file(&mut r), Some(dir.join("a.rs")));
        assert_eq!(r.paths.len(), 1);
        let mut r = req(&["a.rs:3"]);
        assert_eq!(first_file(&mut r), Some(dir.join("a.rs")));
        assert_eq!(r.paths.len(), 1);
        // A folder: the window starts plain and the request sets its folder.
        let mut r = req(&["."]);
        assert_eq!(first_file(&mut r), None);
        assert_eq!(r.paths.len(), 1);
    }

    #[cfg(windows)]
    fn unique_pipe(tag: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!(r"\\.\pipe\kiln-test-{tag}-{}-{nanos}", std::process::id())
    }

    #[cfg(windows)]
    #[test]
    fn only_one_of_two_launches_serves() {
        let name = unique_pipe("race");
        let go = std::sync::Arc::new(std::sync::Barrier::new(2));
        let both: Vec<_> = (0..2)
            .map(|_| {
                let (name, go) = (name.clone(), go.clone());
                std::thread::spawn(move || {
                    go.wait();
                    match pipe::elect(&name, true, ANSWER) {
                        pipe::Elected::Server(f) => (1, Some(f)),
                        pipe::Elected::Client(f) => (0, Some(f)),
                        pipe::Elected::Neither { .. } => (0, None),
                    }
                })
            })
            .collect();
        let got: Vec<_> = both.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(got.iter().map(|g| g.0).sum::<i32>(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn a_request_reaches_the_server_and_wait_ends_on_done() {
        let name = unique_pipe("send");
        let pipe::Elected::Server(first) = pipe::elect(&name, true, ANSWER) else {
            panic!("no server");
        };
        let (tx, mut rx) = unbounded();
        let n = name.clone();
        std::thread::spawn(move || pipe::listen(first, &n, tx));
        let pipe::Elected::Client(client) = pipe::elect(&name, true, ANSWER) else {
            panic!("no client");
        };
        let req = Request {
            cwd: r"C:\w".into(),
            wait: true,
            stdin: Some("text".into()),
            ..Request::default()
        };
        let mut client = pipe::send(client, &req, ANSWER).expect("acknowledged");
        let inc = futures::executor::block_on(rx.next()).unwrap();
        assert_eq!(inc.request, req);
        drop(inc.done);
        assert_eq!(read_byte(&mut client), Some(DONE));
    }

    #[cfg(windows)]
    #[test]
    fn a_server_that_never_answers_times_out() {
        let name = unique_pipe("mute");
        let pipe::Elected::Server(_mute) = pipe::elect(&name, true, ANSWER) else {
            panic!("no server");
        };
        let pipe::Elected::Client(client) = pipe::elect(&name, true, ANSWER) else {
            panic!("no client");
        };
        let start = std::time::Instant::now();
        assert!(pipe::send(client, &Request::default(), Duration::from_millis(200)).is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
