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

/// How long a running kiln has to say HELLO before this launch starts on its own.
const ANSWER: Duration = Duration::from_secs(1);
/// The running kiln took the request.
const ACK: u8 = 1;
/// `--wait`: the request's tabs are all closed.
const DONE: u8 = 2;
/// The running kiln is listening: the request is sent, however long that takes.
const HELLO: u8 = 3;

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
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_SUCCESS, HANDLE,
        HANDLE_FLAG_INHERIT, HANDLE_FLAGS, HLOCAL, LocalFree, SetHandleInformation,
    };
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
    };
    use windows::Win32::Security::{
        EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SECURITY_ATTRIBUTES, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TokenOwner, TokenUser,
    };
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
        SECURITY_SQOS_PRESENT,
    };
    use windows::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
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
        // std spawns with bInheritHandles = TRUE: keep this launch's own stdout and stderr
        // (git's pipe, say) out of the long-lived kiln, or the caller never sees them close.
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: plain Win32 calls on this process's own handles.
            unsafe {
                if let Ok(h) = GetStdHandle(which) {
                    let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
                }
            }
        }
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
            // The server may identify this client, never act as it.
            let qos = SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0;
            match File::options()
                .read(true)
                .write(true)
                .security_qos_flags(qos)
                .open(name)
            {
                Ok(f) => return Elected::Client(f),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => busy = true,
                // Held by a kiln this process may not talk to (an elevated one): leave its
                // session alone.
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    return Elected::Neither { busy: true };
                }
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
        let sd = only_me().ok_or_else(std::io::Error::last_os_error)?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        // SAFETY: the name and descriptor outlive the call; the descriptor is freed after it.
        let (h, err) = unsafe {
            let h = CreateNamedPipeW(
                &HSTRING::from(name),
                mode,
                kind,
                PIPE_UNLIMITED_INSTANCES,
                1 << 16,
                1 << 16,
                0,
                Some(&sa),
            );
            let err = std::io::Error::last_os_error();
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            (h, err)
        };
        if h.is_invalid() {
            return Err(err);
        }
        // SAFETY: a fresh handle this File now owns.
        Ok(unsafe { File::from_raw_handle(h.0) })
    }

    /// A security descriptor (free with LocalFree) letting in only SYSTEM and this process's
    /// default owner: the user, or for an elevated kiln the Administrators group, which a
    /// non-elevated process holds deny-only and so can't open its pipe.
    fn only_me() -> Option<PSECURITY_DESCRIPTOR> {
        let me = mine(TokenOwner)?;
        // SAFETY: the SID lives in `me`; the strings Windows allocates are freed here.
        unsafe {
            let mut s = windows::core::PWSTR::null();
            ConvertSidToStringSidW(sid(&me), &mut s).ok()?;
            let text = s.to_string();
            let _ = LocalFree(Some(HLOCAL(s.0.cast())));
            let sddl = HSTRING::from(format!("D:P(A;;GA;;;{})(A;;GA;;;SY)", text.ok()?));
            let mut sd = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .ok()?;
            Some(sd)
        }
    }

    /// Whether the pipe object behind `h` is owned as this process's would be, or by this
    /// user: not an elevated kiln's (Administrators) from a normal launch, nor another user's.
    /// Unlike the server's PID, which may be reused after it exits, the owner can't go stale.
    pub(super) fn owned_by_me(h: HANDLE) -> bool {
        let (Some(owner_me), Some(user_me)) = (mine(TokenOwner), mine(TokenUser)) else {
            return false;
        };
        let (mut owner, mut sd) = (PSID::default(), PSECURITY_DESCRIPTOR::default());
        // SAFETY: a live handle and local out-parameters; the descriptor holding `owner` is
        // freed after the comparison.
        unsafe {
            let got = GetSecurityInfo(
                h,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                None,
                None,
                Some(&mut sd),
            );
            if got != ERROR_SUCCESS {
                return false;
            }
            let same =
                EqualSid(sid(&owner_me), owner).is_ok() || EqualSid(sid(&user_me), owner).is_ok();
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            same
        }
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
            .and_then(|p| (owned_by_me(h) && same_user(p)).then_some(p).ok_or(()))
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

    /// Give the kiln `within` to say HELLO, then send `request`: the pipe if the kiln took it.
    /// Only the HELLO is timed, so a big stdin can't run out the clock and open twice.
    pub(super) fn send(pipe: File, request: &Request, within: Duration) -> Option<File> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut pipe = pipe;
            if read_byte(&mut pipe) == Some(HELLO) {
                // After a give-up the send fails (or the pipe is dropped unread with the
                // channel) and the pipe closes before any of the request was written.
                let _ = tx.send(pipe);
            }
        });
        let mut pipe = rx.recv_timeout(within).ok()?;
        (cli::write_request(&mut pipe, request).is_ok() && read_byte(&mut pipe) == Some(ACK))
            .then_some(pipe)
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
            // Only this thread adds to PENDING, so the check can't be overtaken.
            if ok && PENDING.load(Ordering::SeqCst) < MAX_PENDING {
                PENDING.fetch_add(1, Ordering::SeqCst);
                let tx = tx.clone();
                std::thread::spawn(move || talk(current, tx));
            }
            match next {
                Ok(n) => current = n,
                Err(_) => return,
            }
        }
    }

    /// Connections whose request hasn't arrived yet.
    static PENDING: AtomicUsize = AtomicUsize::new(0);
    /// shortcut: a same-user client that connects and never writes holds one of these for
    /// good; past this many, later launches start on their own. Upgrade to a read timeout
    /// (CancelSynchronousIo) if that ever happens outside a bug.
    const MAX_PENDING: usize = 16;

    /// One client: say HELLO, take its request, acknowledge it, and for `--wait` tell it when
    /// it's done.
    fn talk(mut pipe: File, tx: UnboundedSender<Incoming>) {
        let request = take(&mut pipe);
        PENDING.fetch_sub(1, Ordering::SeqCst);
        let Some(request) = request else { return };
        let wait = request.wait;
        let (done, finished) = std::sync::mpsc::channel();
        // A client that gave up can't read the ACK: its request isn't opened here as well.
        if !send_byte(&mut pipe, ACK) || tx.unbounded_send(Incoming { request, done }).is_err() {
            return;
        }
        if wait {
            let _ = finished.recv();
            send_byte(&mut pipe, DONE);
        }
        // Closing before the client read the last byte would drop it.
        let _ = pipe.sync_all();
    }

    /// The request of a same-user client, after telling it this kiln is listening.
    fn take(pipe: &mut File) -> Option<Request> {
        let mut pid = 0;
        // SAFETY: a live pipe handle and a local out-parameter.
        let client = unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) };
        if client.is_err() || !same_user(pid) || !send_byte(pipe, HELLO) {
            return None;
        }
        cli::read_request(pipe).ok()
    }

    /// Whether process `pid` runs as the same Windows user as this one.
    fn same_user(pid: u32) -> bool {
        // SAFETY: handles are checked and closed; the SID buffers outlive their use.
        unsafe {
            let Ok(other) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let theirs = token_sid(other, TokenUser);
            let _ = CloseHandle(other);
            match (mine(TokenUser), theirs) {
                (Some(a), Some(b)) => EqualSid(sid(&a), sid(&b)).is_ok(),
                _ => false,
            }
        }
    }

    /// This process's TokenUser or TokenOwner (see `token_sid`).
    fn mine(class: TOKEN_INFORMATION_CLASS) -> Option<Vec<u64>> {
        // SAFETY: the current-process pseudo handle is always live.
        unsafe { token_sid(GetCurrentProcess(), class) }
    }

    /// The SID in a `token_sid` buffer; valid while the buffer is.
    fn sid(info: &[u64]) -> PSID {
        // SAFETY: `token_sid` filled the buffer with an aligned TOKEN_USER or TOKEN_OWNER,
        // both of which start with the SID pointer.
        unsafe { *info.as_ptr().cast::<PSID>() }
    }

    /// `process`'s TOKEN_USER or TOKEN_OWNER (`class`), in the buffer that also holds the SID
    /// it points to.
    unsafe fn token_sid(process: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Option<Vec<u64>> {
        let mut token = HANDLE::default();
        // SAFETY: the caller passes a live process handle; the token is closed below.
        unsafe {
            OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
            let mut len = 0;
            let _ = GetTokenInformation(token, class, None, 0, &mut len);
            // u64s keep TOKEN_USER's pointer aligned.
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            let got =
                GetTokenInformation(token, class, Some(buf.as_mut_ptr().cast()), len, &mut len);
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

    #[cfg(windows)]
    #[test]
    fn a_kiln_pipe_is_owned_by_this_user() {
        use std::os::windows::io::AsRawHandle;
        let name = unique_pipe("owner");
        let pipe::Elected::Server(_server) = pipe::elect(&name, true, ANSWER) else {
            panic!("no server");
        };
        let pipe::Elected::Client(client) = pipe::elect(&name, true, ANSWER) else {
            panic!("no client");
        };
        let h = windows::Win32::Foundation::HANDLE(client.as_raw_handle());
        assert!(pipe::owned_by_me(h));
    }

    // review9: a pipe this user can't open (a kiln running elevated, or another user's pipe
    // with a DACL that shuts this user out) still means "someone holds the name": the launch
    // must run `alone`, not restore and later save the same session a second time.
    #[cfg(windows)]
    #[test]
    fn a_pipe_this_user_cannot_open_counts_as_busy() {
        use windows::Win32::Security::{
            ACL, ACL_REVISION, InitializeAcl, InitializeSecurityDescriptor, PSECURITY_DESCRIPTOR,
            SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl,
        };
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
        };
        use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT};
        let name = unique_pipe("denied");
        let mut acl = vec![0u64; 8];
        let mut sd = SECURITY_DESCRIPTOR::default();
        // SAFETY: local buffers that outlive the pipe's creation.
        let h = unsafe {
            InitializeAcl(acl.as_mut_ptr().cast::<ACL>(), 64, ACL_REVISION).unwrap();
            let psd = PSECURITY_DESCRIPTOR(std::ptr::from_mut(&mut sd).cast());
            InitializeSecurityDescriptor(psd, 1).unwrap();
            // An empty DACL: nobody may read or write.
            SetSecurityDescriptorDacl(psd, true, Some(acl.as_ptr().cast::<ACL>()), false).unwrap();
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: psd.0,
                bInheritHandle: false.into(),
            };
            CreateNamedPipeW(
                &windows::core::HSTRING::from(name.as_str()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_WAIT,
                1,
                512,
                512,
                0,
                Some(&sa),
            )
        };
        assert!(!h.is_invalid());
        match pipe::elect(&name, true, Duration::from_millis(100)) {
            pipe::Elected::Neither { busy } => assert!(
                busy,
                "elected Neither {{ busy: false }}: this launch would restore the held session"
            ),
            _ => panic!("expected Neither"),
        }
        // SAFETY: the handle created above.
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(h) };
    }

    // review9: a client that gave up waiting (and so starts a kiln of its own with the same
    // files) must not also have its request opened by the server.
    #[cfg(windows)]
    #[test]
    fn a_request_the_client_gave_up_on_is_not_opened_too() {
        let name = unique_pipe("late");
        let pipe::Elected::Server(first) = pipe::elect(&name, true, ANSWER) else {
            panic!("no server");
        };
        let pipe::Elected::Client(client) = pipe::elect(&name, true, ANSWER) else {
            panic!("no client");
        };
        let req = Request {
            cwd: r"C:\w".into(),
            paths: vec![cli::location("a.txt".as_ref())],
            ..Request::default()
        };
        // The server is slow (busy starting up): the client times out and goes it alone.
        assert!(pipe::send(client, &req, Duration::from_millis(100)).is_none());
        let (tx, mut rx) = unbounded();
        let n = name.clone();
        std::thread::spawn(move || pipe::listen(first, &n, tx));
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            rx.try_recv().is_err(),
            "the server opens a request whose client already opened it itself"
        );
    }

    // review9: kiln's client end lets the server impersonate it at full level. Only the
    // same-user check before any write keeps a squatting server from doing so; ask for
    // identification only (SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION).
    #[cfg(windows)]
    #[test]
    fn the_server_can_identify_but_not_impersonate_a_client() {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Security::{
            GetTokenInformation, RevertToSelf, SECURITY_IMPERSONATION_LEVEL,
            SecurityIdentification, TOKEN_QUERY, TokenImpersonationLevel,
        };
        use windows::Win32::System::Pipes::ImpersonateNamedPipeClient;
        use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
        let name = unique_pipe("qos");
        let pipe::Elected::Server(mut server) = pipe::elect(&name, true, ANSWER) else {
            panic!("no server");
        };
        let pipe::Elected::Client(mut client) = pipe::elect(&name, true, ANSWER) else {
            panic!("no client");
        };
        client.write_all(&[7]).unwrap();
        assert_eq!(read_byte(&mut server), Some(7));
        let level = std::thread::spawn(move || {
            // SAFETY: a live pipe handle; the impersonation is reverted on this thread.
            unsafe {
                ImpersonateNamedPipeClient(HANDLE(server.as_raw_handle())).unwrap();
                let mut token = HANDLE::default();
                OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token).unwrap();
                let mut level = SECURITY_IMPERSONATION_LEVEL::default();
                let mut len = 0;
                GetTokenInformation(
                    token,
                    TokenImpersonationLevel,
                    Some(std::ptr::from_mut(&mut level).cast()),
                    std::mem::size_of::<SECURITY_IMPERSONATION_LEVEL>() as u32,
                    &mut len,
                )
                .unwrap();
                let _ = windows::Win32::Foundation::CloseHandle(token);
                RevertToSelf().unwrap();
                level
            }
        })
        .join()
        .unwrap();
        assert!(
            level.0 <= SecurityIdentification.0,
            "impersonation level {}",
            level.0
        );
    }

    // review9: `send`'s one second covers writing the whole request and the server's read and
    // JSON parse of it: a big `-` stdin times out though the server is healthy, and the text
    // then opens twice (here, and in the client's own `alone` kiln).
    #[cfg(windows)]
    #[test]
    fn a_big_stdin_is_taken_within_the_answer_time() {
        let name = unique_pipe("big");
        let pipe::Elected::Server(first) = pipe::elect(&name, true, ANSWER) else {
            panic!("no server");
        };
        let (tx, _rx) = unbounded();
        let n = name.clone();
        std::thread::spawn(move || pipe::listen(first, &n, tx));
        let pipe::Elected::Client(client) = pipe::elect(&name, true, ANSWER) else {
            panic!("no client");
        };
        let req = Request {
            cwd: r"C:\w".into(),
            stdin: Some("line \"quoted\"\tand\ttabbed\n".repeat(8 << 20)),
            ..Request::default()
        };
        let start = std::time::Instant::now();
        let took = pipe::send(client, &req, ANSWER);
        assert!(
            took.is_some(),
            "a healthy kiln timed out on 200 MB of stdin after {:?}",
            start.elapsed()
        );
    }
}
