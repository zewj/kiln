//! The command line, like Sublime's `subl`: `kiln [options] [file[:line[:col]] | folder | -]...`,
//! and the request a second kiln forwards to the one already running (see `instance`).

use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub const HELP: &str = "\
kiln - a text editor

Usage: kiln [options] [file[:line[:column]] | folder | -]...

Files open in the most recently used kiln window, folders in a new one.
  -           read stdin into a new tab
  -n, --new-window  open in a new window
  -a, --add         add the folders to the current window
  -w, --wait        wait until the files' tabs are closed (for git commit)
  -h, --help        show this help
  -v, --version     show the version
";

/// A path as typed, with the 1-based line and column after it, if any.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Location {
    #[serde(with = "wire_path")]
    pub path: PathBuf,
    pub line: Option<usize>,
    pub col: Option<usize>,
}

/// The parsed command line.
#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub help: bool,
    pub version: bool,
    pub new_window: bool,
    pub add: bool,
    pub wait: bool,
    pub stdin: bool,
    pub paths: Vec<Location>,
}

/// Parse the arguments after the program name. An unknown option is an error; an empty
/// argument is skipped; `--` makes the rest paths.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Args, String> {
    let mut a = Args::default();
    let mut options = true;
    for arg in args {
        if arg.is_empty() {
            continue;
        }
        if options && let Some(s) = arg.to_str() {
            let flag = match s {
                "--" => {
                    options = false;
                    continue;
                }
                "-" => &mut a.stdin,
                "-n" | "--new-window" => &mut a.new_window,
                "-a" | "--add" => &mut a.add,
                "-w" | "--wait" => &mut a.wait,
                "-h" | "--help" => &mut a.help,
                "-v" | "--version" => &mut a.version,
                s if s.starts_with('-') => return Err(format!("unknown option {s}")),
                _ => {
                    a.paths.push(location(&arg));
                    continue;
                }
            };
            *flag = true;
            continue;
        }
        a.paths.push(location(&arg));
    }
    Ok(a)
}

/// Split `file:line` or `file:line:col` off an argument. The colon of a drive (`C:12`) is never
/// a line: Windows file names can't hold any other colon.
pub fn location(arg: &OsStr) -> Location {
    let mut loc = Location {
        path: arg.into(),
        line: None,
        col: None,
    };
    let Some(arg) = arg.to_str() else {
        return loc;
    };
    // grep's `a.rs:12:` has one colon after the number.
    let mut rest = arg.strip_suffix(':').unwrap_or(arg);
    let mut nums = vec![];
    while nums.len() < 2 {
        let Some((head, tail)) = rest.rsplit_once(':') else {
            break;
        };
        let drive = head.len() == 1 && head.as_bytes()[0].is_ascii_alphabetic();
        if head.is_empty() || drive || tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit())
        {
            break;
        }
        // Too big for a line number is still one: it goes to the last line.
        nums.push(tail.parse::<usize>().unwrap_or(usize::MAX));
        rest = head;
    }
    match nums[..] {
        [line] => loc.line = Some(line),
        [col, line] => (loc.line, loc.col) = (Some(line), Some(col)),
        _ => return loc,
    }
    loc.path = rest.into();
    loc
}

/// What a kiln launch asks for, sent to the running kiln. Paths stay as typed: `cwd` resolves
/// them where they are opened.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    #[serde(with = "wire_path")]
    pub cwd: PathBuf,
    pub paths: Vec<Location>,
    pub new_window: bool,
    pub add: bool,
    pub wait: bool,
    /// The text read from stdin for `-`.
    pub stdin: Option<String>,
}

impl Request {
    pub fn new(args: &Args, cwd: PathBuf, stdin: Option<String>) -> Self {
        // `C:a.rs` is relative to this process's folder on C:, which the running kiln can't
        // know: make it absolute here.
        let paths = (args.paths.iter())
            .map(|l| match std::path::absolute(&l.path) {
                Ok(path) if is_drive_relative(&l.path) => Location { path, ..l.clone() },
                _ => l.clone(),
            })
            .collect();
        Self {
            cwd,
            paths,
            new_window: args.new_window,
            add: args.add,
            wait: args.wait,
            stdin,
        }
    }

    /// Nothing to open: a plain launch, which restores the last session.
    pub fn is_plain(&self) -> bool {
        self.paths.is_empty() && self.stdin.is_none()
    }

    /// `paths` made absolute against `cwd`.
    pub fn resolved(&self) -> Vec<Location> {
        (self.paths.iter())
            .map(|l| Location {
                path: self.resolve(&l.path),
                ..l.clone()
            })
            .collect()
    }

    /// `path` against `cwd`; a drive-relative `C:a.rs` too, when `cwd` is on that drive.
    fn resolve(&self, path: &Path) -> PathBuf {
        let mut parts = path.components();
        if is_drive_relative(path)
            && let (Some(drive), Some(here)) = (parts.next(), self.cwd.components().next())
            && drive.as_os_str().eq_ignore_ascii_case(here.as_os_str())
        {
            return self.cwd.join(parts.as_path());
        }
        self.cwd.join(path)
    }
}

/// `C:a.rs`: a drive but no root.
fn is_drive_relative(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let mut parts = path.components();
    matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        && !matches!(parts.next(), Some(Component::RootDir))
}

/// Paths go over the pipe as text, or as UTF-16 units when they aren't valid Unicode (an
/// unpaired surrogate is a valid Windows file name).
mod wire_path {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::path::{Path, PathBuf};

    #[derive(Serialize, Deserialize)]
    #[serde(untagged)]
    enum Wire {
        Text(String),
        Wide(Vec<u16>),
    }

    pub fn serialize<S: Serializer>(p: &Path, s: S) -> Result<S::Ok, S::Error> {
        match p.to_str() {
            Some(t) => Wire::Text(t.into()),
            #[cfg(windows)]
            None => {
                use std::os::windows::ffi::OsStrExt;
                Wire::Wide(p.as_os_str().encode_wide().collect())
            }
            #[cfg(not(windows))]
            None => Wire::Text(p.to_string_lossy().into_owned()),
        }
        .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<PathBuf, D::Error> {
        Ok(match Wire::deserialize(d)? {
            Wire::Text(t) => t.into(),
            #[cfg(windows)]
            Wire::Wide(w) => {
                use std::os::windows::ffi::OsStringExt;
                std::ffi::OsString::from_wide(&w).into()
            }
            #[cfg(not(windows))]
            Wire::Wide(w) => String::from_utf16_lossy(&w).into(),
        })
    }
}

/// Most bytes one request may take: stdin text included.
const MAX_FRAME: u32 = 512 << 20;

/// Write `r` as a little-endian u32 length then its JSON.
pub fn write_request(w: &mut impl Write, r: &Request) -> io::Result<()> {
    let body = serde_json::to_vec(r)?;
    let len = u32::try_from(body.len())
        .ok()
        .filter(|&n| n <= MAX_FRAME)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "request too large"))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(&body)
}

/// Read one request `write_request` wrote.
pub fn read_request(r: &mut impl Read) -> io::Result<Request> {
    let mut len = [0; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len);
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "request too large",
        ));
    }
    let mut body = vec![0; len as usize];
    r.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Result<Args, String> {
        parse(a.iter().map(OsString::from))
    }

    fn loc(path: &str, line: Option<usize>, col: Option<usize>) -> Location {
        Location {
            path: path.into(),
            line,
            col,
        }
    }

    #[test]
    fn location_splits_line_and_column() {
        assert_eq!(location("a.rs".as_ref()), loc("a.rs", None, None));
        assert_eq!(location("a.rs:12".as_ref()), loc("a.rs", Some(12), None));
        assert_eq!(
            location("a.rs:12:3".as_ref()),
            loc("a.rs", Some(12), Some(3))
        );
        assert_eq!(
            location(r"C:\x.rs:12:3".as_ref()),
            loc(r"C:\x.rs", Some(12), Some(3))
        );
        assert_eq!(location(r"C:\x.rs".as_ref()), loc(r"C:\x.rs", None, None));
        assert_eq!(location("c:/x:7".as_ref()), loc("c:/x", Some(7), None));
    }

    #[test]
    fn location_never_splits_a_drive_or_non_numbers() {
        assert_eq!(location("C:12".as_ref()), loc("C:12", None, None));
        assert_eq!(location("C:12:4".as_ref()), loc("C:12", Some(4), None));
        assert_eq!(location("a.rs:x".as_ref()), loc("a.rs:x", None, None));
        assert_eq!(location("a.rs:".as_ref()), loc("a.rs:", None, None));
        assert_eq!(location(":5".as_ref()), loc(":5", None, None));
        // At most a line and a column.
        assert_eq!(location("a:1:2:3".as_ref()), loc("a:1", Some(2), Some(3)));
    }

    #[test]
    fn parse_reads_flags_and_paths() {
        let a = args(&["-n", "--add", "-w", "a.rs:3", "", "src", "-"]).unwrap();
        assert_eq!(
            a,
            Args {
                new_window: true,
                add: true,
                wait: true,
                stdin: true,
                paths: vec![loc("a.rs", Some(3), None), loc("src", None, None)],
                ..Args::default()
            }
        );
        let a = args(&["--new-window", "-a", "--wait"]).unwrap();
        assert!(a.new_window && a.add && a.wait && a.paths.is_empty());
        assert!(args(&["-h"]).unwrap().help);
        assert!(args(&["--help"]).unwrap().help);
        assert!(args(&["-v"]).unwrap().version);
        assert!(args(&["--version"]).unwrap().version);
        assert_eq!(args(&[]).unwrap(), Args::default());
    }

    #[test]
    fn parse_rejects_unknown_options() {
        assert!(args(&["-x"]).unwrap_err().contains("-x"));
        assert!(args(&["a", "--frob"]).unwrap_err().contains("--frob"));
        assert!(args(&["-nw"]).is_err());
    }

    #[test]
    fn double_dash_makes_the_rest_paths() {
        let a = args(&["--", "-n", "-"]).unwrap();
        assert!(!a.new_window && !a.stdin);
        assert_eq!(a.paths, vec![loc("-n", None, None), loc("-", None, None)]);
    }

    #[test]
    fn request_resolves_paths_against_cwd() {
        let a = args(&["-w", "rel.rs:4", r"C:\abs\b.rs"]).unwrap();
        let r = Request::new(&a, r"C:\work".into(), None);
        assert!(r.wait && !r.is_plain());
        assert_eq!(
            r.resolved(),
            vec![
                loc(r"C:\work\rel.rs", Some(4), None),
                loc(r"C:\abs\b.rs", None, None)
            ]
        );
    }

    #[test]
    fn plain_means_nothing_to_open() {
        let plain = |a: &[&str], stdin: Option<&str>| {
            Request::new(&args(a).unwrap(), ".".into(), stdin.map(String::from)).is_plain()
        };
        assert!(plain(&[], None));
        assert!(plain(&["-n"], None));
        assert!(!plain(&["a.rs"], None));
        assert!(!plain(&["-"], Some("")));
        assert!(!plain(&["-a", "src"], None));
    }

    #[test]
    fn requests_round_trip() {
        let r = Request {
            cwd: r"C:\Users\ü".into(),
            paths: vec![loc("a b.rs", Some(1), Some(2)), loc("src", None, None)],
            new_window: true,
            add: false,
            wait: true,
            stdin: Some("line\n\"quoted\"\r\n\u{1F600}".into()),
        };
        let mut bytes = vec![];
        write_request(&mut bytes, &r).unwrap();
        write_request(&mut bytes, &Request::default()).unwrap();
        let mut rd = io::Cursor::new(bytes);
        assert_eq!(read_request(&mut rd).unwrap(), r);
        assert_eq!(read_request(&mut rd).unwrap(), Request::default());
        assert!(read_request(&mut rd).is_err());
    }

    #[test]
    fn read_request_rejects_garbage() {
        let huge = u32::MAX.to_le_bytes().to_vec();
        assert!(read_request(&mut io::Cursor::new(huge)).is_err());
        let mut bad = 3u32.to_le_bytes().to_vec();
        bad.extend(b"{x}");
        assert!(read_request(&mut io::Cursor::new(bad)).is_err());
        assert!(read_request(&mut io::Cursor::new(vec![9, 0])).is_err());
    }

    // review9: a valid Windows file name that isn't valid UTF-16 (an unpaired surrogate) or
    // such a cwd can't be serialized: the request isn't forwarded and the launch starts a
    // second, `alone` kiln instead.
    #[cfg(windows)]
    #[test]
    fn a_non_unicode_path_can_still_be_forwarded() {
        use std::os::windows::ffi::OsStringExt;
        let odd = OsString::from_wide(&[0x61, 0xD800, 0x62]);
        let r = Request::new(&args(&[]).unwrap(), r"C:\w".into(), None);
        let r = Request {
            paths: vec![location(&odd)],
            ..r
        };
        let mut buf = vec![];
        assert!(
            write_request(&mut buf, &r).is_ok(),
            "the request can't be sent"
        );
        assert_eq!(read_request(&mut io::Cursor::new(buf)).unwrap(), r);
    }

    // review9: a line number past usize stays in the path, so `a.rs:99999999999999999999`
    // opens a new tab whose save writes the NTFS stream "99999999999999999999" of a.rs; and
    // grep's `a.rs:12:` (trailing colon) isn't split either.
    #[test]
    fn absurd_line_numbers_and_a_trailing_colon_still_split() {
        assert_eq!(
            location("a.rs:99999999999999999999".as_ref()).path,
            PathBuf::from("a.rs")
        );
        assert_eq!(location("a.rs:12:".as_ref()), loc("a.rs", Some(12), None));
    }

    // review9: `C:a.rs` is relative to the launching shell's folder on C:, but `resolved` runs
    // in the running kiln, where `cwd.join` drops `cwd` and leaves a drive-relative path that
    // kiln's own current folder (not the launch's) completes.
    #[cfg(windows)]
    #[test]
    fn a_drive_relative_path_resolves_against_the_launch_folder() {
        let r = Request {
            cwd: r"C:\w".into(),
            paths: vec![location("C:a.rs".as_ref())],
            ..Request::default()
        };
        assert_eq!(r.resolved()[0].path, PathBuf::from(r"C:\w\a.rs"));
    }
}
