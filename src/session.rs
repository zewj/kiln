//! Hot exit: what a window had open, saved to `Session.json` on close and put back on the next
//! launch without a file argument. Pure data plus file I/O; the workspace does the GPUI side.

use ropey::Rope;
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};

pub const SESSION_FILE: &str = "Session.json";
/// Where a Session.json that can't be read is moved, so the next save doesn't destroy it.
pub const BAD_SESSION_FILE: &str = "Session.unreadable.json";

fn lenient_encoding<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<crate::encoding::Encoding, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

/// Most tabs a restore opens. Tabs with unsaved text are always kept; clean files fill the rest.
pub const MAX_TABS: usize = 200;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// The sidebar's folder.
    pub root: Option<PathBuf>,
    pub sidebar: bool,
    pub panes: Vec<Pane>,
    /// Index of the focused pane.
    pub focused: usize,
    /// Where the window was; None in files from before it was stored.
    pub bounds: Option<Placement>,
    /// The open `.sublime-project`; None without one, and in files from before it was stored.
    pub project: Option<PathBuf>,
    /// The groups' layout, one cell per pane; None in files from before it was stored.
    pub layout: Option<crate::panes::Layout>,
}

/// A window's place on screen, in logical pixels: its normal size when maximized.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub maximized: bool,
    /// Full screen; false in files from before it was stored.
    #[serde(default)]
    pub full_screen: bool,
}

impl Placement {
    /// Worth reopening there: a usable size, and its centre on one of `screens` (x, y, w, h).
    pub fn fits(&self, screens: &[(f32, f32, f32, f32)]) -> bool {
        let (cx, cy) = (self.x + self.w / 2., self.y + self.h / 2.);
        self.w >= 200.
            && self.h >= 150.
            && screens
                .iter()
                .any(|&(x, y, w, h)| cx >= x && cx < x + w && cy >= y && cy < y + h)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pane {
    pub tabs: Vec<Tab>,
    pub active: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tab {
    /// None for an untitled buffer.
    pub path: Option<PathBuf>,
    /// (anchor, head) char offsets, primary first.
    pub sels: Vec<(usize, usize)>,
    pub scroll_y: f32,
    /// The unsaved text (LF line ends), for dirty or untitled buffers; None means "read the file".
    pub text: Option<String>,
    /// Whether the text is written back with CRLF.
    pub crlf: bool,
    /// The file's modified time when the buffer last matched disk, so a later outside change
    /// is still noticed after a restore.
    pub mtime: Option<SystemTime>,
    /// Set Syntax's choice, or None for the syntax the path picks.
    pub syntax: Option<String>,
    /// Header lines of the folds.
    pub folds: Vec<usize>,
    /// Toggle Word Wrap's choice for this tab, or None to follow the setting.
    pub wrap: Option<bool>,
    /// The line at the top of the view and how many of its rows are scrolled past, which
    /// unlike `scroll_y` holds when the wrap width changes. None in older sessions.
    pub top: Option<(usize, f32)>,
    /// Whether the text is written back with lone CR (old Mac) line ends.
    pub cr: bool,
    /// What the text is written back as. An unknown name (from another kiln version) reads as
    /// UTF-8 rather than failing the whole session.
    #[serde(deserialize_with = "lenient_encoding")]
    pub encoding: crate::encoding::Encoding,
}

/// What autosave compares to see whether anything changed since its last write.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Key {
    /// The session with every tab's `text` left out.
    pub session: Session,
    /// Per tab in order: (editor id, buffer version, dirty), standing in for the text.
    pub marks: Vec<(u64, u64, bool)>,
}

/// A session taken on the UI thread without copying any text: ropes clone cheaply.
pub struct Snapshot {
    pub key: Key,
    /// Per tab in order: the unsaved text, or None.
    pub texts: Vec<Option<Rope>>,
}

impl Snapshot {
    /// The session to write, with the unsaved text put back in (slow for big buffers).
    pub fn into_session(self) -> Session {
        let mut s = self.key.session;
        let tabs = s.panes.iter_mut().flat_map(|p| &mut p.tabs);
        for (t, text) in tabs.zip(self.texts) {
            t.text = text.map(String::from);
        }
        s
    }
}

/// What `Session.json` holds: every open window's session, in the order they were opened.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Windows {
    pub windows: Vec<Session>,
}

impl From<Session> for Windows {
    fn from(s: Session) -> Self {
        Self { windows: vec![s] }
    }
}

impl Windows {
    /// One file from every window's snapshot, text put back in.
    pub fn from_snapshots(snaps: Vec<Snapshot>) -> Self {
        Self {
            windows: snaps.into_iter().map(Snapshot::into_session).collect(),
        }
    }

    pub fn has_unsaved(&self) -> bool {
        self.windows.iter().any(Session::has_unsaved)
    }

    /// Each window sanitized; never no window at all, so a restore always opens one.
    pub fn sanitized(self) -> Self {
        let mut windows: Vec<Session> = self.windows.into_iter().map(Session::sanitized).collect();
        if windows.is_empty() {
            windows.push(Session::default());
        }
        Self { windows }
    }
}

/// Writes one folder's `Session.json` for autosave and close alike: one write at a time, and a
/// snapshot never replaces a newer one that landed first.
pub struct Saver {
    dir: PathBuf,
    taken: AtomicU64,
    written: Mutex<u64>,
}

impl Saver {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            taken: AtomicU64::new(0),
            written: Mutex::new(0),
        }
    }

    /// Take one when the snapshot is taken; it orders the saves.
    pub fn ticket(&self) -> u64 {
        self.taken.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Write `s` unless a later ticket already wrote; false if skipped.
    pub fn save(&self, ticket: u64, s: &Windows) -> io::Result<bool> {
        let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        if ticket <= *written {
            return Ok(false);
        }
        save(&self.dir, s)?;
        *written = ticket;
        Ok(true)
    }
}

impl Session {
    pub fn has_unsaved(&self) -> bool {
        self.panes
            .iter()
            .flat_map(|p| &p.tabs)
            .any(|t| t.text.is_some())
    }

    /// Fit to restore: clean tabs whose file is gone and repeated files are dropped, clean tabs
    /// past `MAX_TABS` are dropped, empty panes go, and indices and selections are made valid.
    pub fn sanitized(self) -> Self {
        let unsaved = self
            .panes
            .iter()
            .flat_map(|p| &p.tabs)
            .filter(|t| t.text.is_some())
            .count();
        let mut clean_left = MAX_TABS.saturating_sub(unsaved);
        // A stored layout keeps empty groups in their cells; without one they go.
        let layout =
            (self.layout.clone()).filter(|l| l.is_valid() && l.cells.len() == self.panes.len());
        let mut seen = std::collections::HashSet::new();
        let mut panes = vec![];
        let mut focused = 0;
        for (pi, pane) in self.panes.into_iter().enumerate() {
            let mut tabs = vec![];
            let mut active = 0;
            for (ti, mut t) in pane.tabs.into_iter().enumerate() {
                let keep = match (&t.path, &t.text) {
                    (_, Some(_)) => true,
                    (Some(p), None) => p.is_file() && clean_left > 0,
                    (None, None) => false,
                };
                // A path is claimed only by a tab that is kept.
                if !keep
                    || t.path
                        .as_deref()
                        .is_some_and(|p| !seen.insert(canonical(p)))
                {
                    continue;
                }
                if t.text.is_none() {
                    clean_left -= 1;
                }
                if ti <= pane.active {
                    active = tabs.len();
                }
                if t.sels.is_empty() {
                    t.sels.push((0, 0));
                }
                if !(t.scroll_y >= 0. && t.scroll_y.is_finite()) {
                    t.scroll_y = 0.;
                }
                if let Some((_, rows)) = &mut t.top
                    && !(*rows >= 0. && rows.is_finite())
                {
                    *rows = 0.;
                }
                tabs.push(t);
            }
            if tabs.is_empty() && layout.is_none() {
                continue;
            }
            if pi <= self.focused {
                focused = panes.len();
            }
            panes.push(Pane { tabs, active });
        }
        Session {
            layout: layout.filter(|_| panes.iter().any(|p| !p.tabs.is_empty())),
            panes,
            focused,
            ..self
        }
    }
}

fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Write `<dir>/Session.json` through a temp file and a rename, so a crash mid-write leaves the
/// previous session intact.
pub fn save(dir: &Path, session: &Windows) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{SESSION_FILE}.tmp"));
    let json = serde_json::to_vec(session).map_err(io::Error::other)?;
    let mut f = std::fs::File::create(&tmp)?;
    io::Write::write_all(&mut f, &json)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, dir.join(SESSION_FILE))
}

/// The session in `dir`, or None if there is none or it can't be read or parsed. A file from
/// before several windows (one bare `Session`) loads as one window.
pub fn load(dir: &Path) -> Option<Windows> {
    let file = dir.join(SESSION_FILE);
    let bytes = std::fs::read(&file);
    crate::timings::mark("session file read");
    let bytes = bytes.ok()?;
    let parsed = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|v| {
            // `Session` takes any object (all fields default), so look for the list first.
            if v.get("windows").is_some() {
                serde_json::from_value(v).ok()
            } else {
                serde_json::from_value::<Session>(v).ok().map(Windows::from)
            }
        });
    if parsed.is_none() {
        // It may hold unsaved text this version can't read: keep it rather than overwrite it.
        let _ = std::fs::rename(&file, dir.join(BAD_SESSION_FILE));
    }
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kiln-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn file_tab(p: &Path) -> Tab {
        Tab {
            path: Some(p.to_path_buf()),
            sels: vec![(0, 0)],
            ..Default::default()
        }
    }

    fn unsaved(path: Option<&Path>, text: &str) -> Tab {
        Tab {
            path: path.map(Path::to_path_buf),
            sels: vec![(1, 2)],
            text: Some(text.into()),
            ..Default::default()
        }
    }

    #[test]
    fn save_then_load_round_trips_everything_including_mtime() {
        let d = tmp_dir("roundtrip");
        let t = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
        let s = Session {
            root: Some(d.clone()),
            sidebar: false,
            panes: vec![
                Pane {
                    tabs: vec![
                        Tab {
                            path: Some(d.join("a.txt")),
                            sels: vec![(3, 5), (9, 9)],
                            scroll_y: 120.5,
                            text: Some("héllo\nworld".into()),
                            crlf: true,
                            mtime: Some(t),
                            syntax: Some("Python".into()),
                            folds: vec![2, 9],
                            wrap: Some(false),
                            top: Some((40, 1.5)),
                            cr: false,
                            encoding: crate::encoding::Encoding::Utf16Be,
                        },
                        unsaved(None, "untitled"),
                    ],
                    active: 1,
                },
                Pane {
                    tabs: vec![file_tab(&d.join("b.txt"))],
                    active: 0,
                },
            ],
            focused: 1,
            bounds: None,
            project: None,
            layout: Some(crate::panes::Layout {
                cols: vec![0.0, 0.3, 1.0],
                ..crate::panes::Layout::columns(2)
            }),
        };
        save(&d, &s.clone().into()).unwrap();
        assert_eq!(load(&d), Some(s.into()));
        // No temp file is left behind.
        let names: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().collect();
        assert_eq!(names.len(), 1);
    }

    #[test]
    fn a_session_written_before_set_syntax_was_stored_still_loads() {
        let d = tmp_dir("oldformat");
        let old = r#"{"root":null,"sidebar":true,"panes":[{"tabs":[{"path":null,
            "sels":[[1,1]],"scroll_y":0.0,"text":"hi","crlf":false,"mtime":null}],
            "active":0}],"focused":0}"#;
        std::fs::write(d.join(SESSION_FILE), old).unwrap();
        let s = load(&d).unwrap().windows.remove(0);
        assert_eq!(s.panes[0].tabs[0].text.as_deref(), Some("hi"));
        assert_eq!(s.panes[0].tabs[0].syntax, None);
        // Nor did it have folds, a wrap toggle or a top line.
        assert!(s.panes[0].tabs[0].folds.is_empty());
        assert_eq!(s.panes[0].tabs[0].wrap, None);
        assert_eq!(s.panes[0].tabs[0].top, None);
        assert_eq!(s.panes[0].tabs[0].encoding, crate::encoding::Encoding::Utf8);
        assert_eq!(s.layout, None);
    }

    fn grouped(layout: Option<crate::panes::Layout>) -> Session {
        let tab = |t: &str| Pane {
            tabs: vec![unsaved(None, t)],
            active: 0,
        };
        Session {
            panes: vec![tab("a"), Pane::default(), tab("c")],
            focused: 2,
            layout,
            ..Default::default()
        }
    }

    #[test]
    fn a_stored_layout_keeps_its_empty_groups() {
        let rows = crate::panes::Layout::rows(3);
        let s = grouped(Some(rows.clone())).sanitized();
        assert_eq!(s.layout, Some(rows));
        assert_eq!(s.panes.len(), 3);
        assert!(s.panes[1].tabs.is_empty());
        assert_eq!(s.focused, 2);
    }

    #[test]
    fn a_bad_or_mismatched_layout_is_dropped_with_the_empty_groups() {
        let mut bad = crate::panes::Layout::rows(3);
        bad.rows[1] = f32::NAN;
        for layout in [None, Some(bad), Some(crate::panes::Layout::grid())] {
            let s = grouped(layout).sanitized();
            assert_eq!(s.layout, None);
            assert_eq!(s.panes.len(), 2);
            assert_eq!(s.focused, 1);
        }
        let empty = Session {
            panes: vec![Pane::default(), Pane::default()],
            layout: Some(crate::panes::Layout::columns(2)),
            ..Default::default()
        };
        assert_eq!(empty.sanitized().layout, None);
    }

    fn snapshot(version: u64, caret: usize) -> Snapshot {
        Snapshot {
            key: Key {
                session: Session {
                    panes: vec![Pane {
                        tabs: vec![Tab {
                            sels: vec![(caret, caret)],
                            ..Default::default()
                        }],
                        active: 0,
                    }],
                    ..Default::default()
                },
                marks: vec![(7, version, true)],
            },
            texts: vec![Some(Rope::from_str("abc"))],
        }
    }

    #[test]
    fn the_key_changes_with_an_edit_a_caret_or_the_root_but_not_otherwise() {
        let k = snapshot(3, 1).key;
        assert_eq!(k, snapshot(3, 1).key);
        assert_ne!(k, snapshot(4, 1).key);
        assert_ne!(k, snapshot(3, 2).key);
        let mut rooted = snapshot(3, 1).key;
        rooted.session.root = Some(PathBuf::from("x"));
        assert_ne!(k, rooted);
    }

    #[test]
    fn a_snapshot_becomes_the_session_with_its_text() {
        let s = snapshot(3, 1).into_session();
        assert_eq!(s.panes[0].tabs[0].text.as_deref(), Some("abc"));
        assert_eq!(s.panes[0].tabs[0].sels, vec![(1, 1)]);
    }

    #[test]
    fn an_unknown_encoding_loads_as_utf8() {
        let d = tmp_dir("enc");
        let json =
            r#"{"windows":[{"panes":[{"tabs":[{"text":"hi","encoding":"Latin9"}],"active":0}]}]}"#;
        std::fs::write(d.join(SESSION_FILE), json).unwrap();
        let w = load(&d).expect("one odd field must not lose the session");
        let tab = &w.windows[0].panes[0].tabs[0];
        assert_eq!(tab.text.as_deref(), Some("hi"));
        assert_eq!(tab.encoding, crate::encoding::Encoding::Utf8);
    }

    #[test]
    fn an_unreadable_session_is_kept_aside_not_overwritten() {
        let d = tmp_dir("bad");
        std::fs::write(d.join(SESSION_FILE), "{ not json").unwrap();
        assert!(load(&d).is_none());
        assert_eq!(
            std::fs::read_to_string(d.join(BAD_SESSION_FILE)).unwrap(),
            "{ not json"
        );
    }

    fn one_tab(text: &str) -> Session {
        Session {
            panes: vec![Pane {
                tabs: vec![unsaved(None, &text.repeat(200_000))],
                active: 0,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn quick_saves_from_two_threads_leave_the_newest_valid_session() {
        let d = tmp_dir("race");
        let saver = std::sync::Arc::new(Saver::new(d.clone()));
        // A snapshot taken earlier never replaces a later one, whatever order they land in.
        let (older, newer) = (saver.ticket(), saver.ticket());
        assert!(saver.save(newer, &one_tab("b").into()).unwrap());
        assert!(!saver.save(older, &one_tab("a").into()).unwrap());
        assert_eq!(load(&d), Some(one_tab("b").into()));
        for _ in 0..5 {
            let (older, newer) = (saver.ticket(), saver.ticket());
            let s = saver.clone();
            let late = std::thread::spawn(move || s.save(older, &one_tab("a").into()).unwrap());
            saver.save(newer, &one_tab("b").into()).unwrap();
            late.join().unwrap();
            assert_eq!(load(&d), Some(one_tab("b").into()));
        }
        let names: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().collect();
        assert_eq!(names.len(), 1);
    }

    #[test]
    fn save_replaces_an_older_session() {
        let d = tmp_dir("replace");
        save(&d, &Session::default().into()).unwrap();
        let s = Session {
            focused: 0,
            sidebar: true,
            ..Default::default()
        };
        save(&d, &s.clone().into()).unwrap();
        assert_eq!(load(&d), Some(s.into()));
    }

    #[test]
    fn save_creates_the_config_folder() {
        let d = tmp_dir("mkdir").join("kiln");
        save(&d, &Session::default().into()).unwrap();
        assert!(d.join(SESSION_FILE).is_file());
    }

    #[test]
    fn load_gives_none_for_missing_or_broken_files() {
        let d = tmp_dir("broken");
        assert_eq!(load(&d), None);
        std::fs::write(d.join(SESSION_FILE), "{ not json").unwrap();
        assert_eq!(load(&d), None);
        std::fs::write(d.join(SESSION_FILE), [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(load(&d), None);
        std::fs::write(d.join(SESSION_FILE), r#"{"panes": 5}"#).unwrap();
        assert_eq!(load(&d), None);
    }

    #[test]
    fn has_unsaved_looks_for_any_tab_with_text() {
        let d = tmp_dir("unsaved");
        let mut s = Session {
            panes: vec![Pane {
                tabs: vec![file_tab(&d.join("a"))],
                active: 0,
            }],
            ..Default::default()
        };
        assert!(!s.has_unsaved());
        s.panes.push(Pane {
            tabs: vec![unsaved(None, "x")],
            active: 0,
        });
        assert!(s.has_unsaved());
    }

    #[test]
    fn sanitized_skips_missing_clean_files_but_keeps_missing_unsaved_ones() {
        let d = tmp_dir("missing");
        let here = d.join("here.txt");
        std::fs::write(&here, "x").unwrap();
        let gone = d.join("gone.txt");
        let s = Session {
            panes: vec![Pane {
                tabs: vec![
                    file_tab(&gone),
                    file_tab(&here),
                    unsaved(Some(&gone), "kept"),
                    unsaved(None, "untitled"),
                ],
                active: 1,
            }],
            ..Default::default()
        }
        .sanitized();
        let tabs = &s.panes[0].tabs;
        assert_eq!(tabs.len(), 3);
        assert_eq!(tabs[0].path.as_deref(), Some(here.as_path()));
        assert_eq!(tabs[1].text.as_deref(), Some("kept"));
        assert_eq!(tabs[2].path, None);
        // The active tab (here.txt) moved from 1 to 0 and is still the active one.
        assert_eq!(s.panes[0].active, 0);
    }

    #[test]
    fn sanitized_drops_repeated_files() {
        let d = tmp_dir("dupes");
        let a = d.join("a.txt");
        std::fs::write(&a, "x").unwrap();
        let s = Session {
            panes: vec![
                Pane {
                    tabs: vec![file_tab(&a)],
                    active: 0,
                },
                Pane {
                    tabs: vec![file_tab(&d.join(".").join("a.txt")), unsaved(None, "u")],
                    active: 0,
                },
            ],
            ..Default::default()
        }
        .sanitized();
        assert_eq!(s.panes[0].tabs.len(), 1);
        assert_eq!(s.panes[1].tabs.len(), 1);
        assert_eq!(s.panes[1].tabs[0].path, None);
    }

    #[test]
    fn sanitized_removes_empty_panes_and_clamps_indices() {
        let d = tmp_dir("empty");
        let a = d.join("a.txt");
        std::fs::write(&a, "x").unwrap();
        let s = Session {
            panes: vec![
                Pane {
                    tabs: vec![file_tab(&d.join("gone"))],
                    active: 0,
                },
                Pane {
                    tabs: vec![],
                    active: 3,
                },
                Pane {
                    tabs: vec![file_tab(&a)],
                    active: 7,
                },
            ],
            focused: 9,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(s.panes.len(), 1);
        assert_eq!(s.panes[0].active, 0);
        assert_eq!(s.focused, 0);
    }

    #[test]
    fn sanitized_keeps_the_focused_pane_when_an_earlier_one_goes() {
        let d = tmp_dir("focus");
        let a = d.join("a.txt");
        std::fs::write(&a, "x").unwrap();
        let s = Session {
            panes: vec![
                Pane {
                    tabs: vec![file_tab(&d.join("gone"))],
                    active: 0,
                },
                Pane {
                    tabs: vec![unsaved(None, "u")],
                    active: 0,
                },
                Pane {
                    tabs: vec![file_tab(&a)],
                    active: 0,
                },
            ],
            focused: 2,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(s.panes.len(), 2);
        assert_eq!(s.focused, 1);
    }

    #[test]
    fn sanitized_of_nothing_restorable_has_no_panes() {
        let s = Session {
            panes: vec![Pane {
                tabs: vec![file_tab(Path::new("/no/such/kiln/file"))],
                active: 0,
            }],
            focused: 0,
            ..Default::default()
        }
        .sanitized();
        assert!(s.panes.is_empty());
        assert_eq!(s.focused, 0);
    }

    #[test]
    fn sanitized_fixes_bad_selections_and_scroll() {
        let mut t = unsaved(None, "x");
        t.sels.clear();
        t.scroll_y = f32::NAN;
        t.top = Some((3, f32::INFINITY));
        let mut neg = unsaved(None, "y");
        neg.scroll_y = -40.;
        neg.top = Some((3, -1.));
        let s = Session {
            panes: vec![Pane {
                tabs: vec![t, neg],
                active: 0,
            }],
            ..Default::default()
        }
        .sanitized();
        assert_eq!(s.panes[0].tabs[0].sels, vec![(0, 0)]);
        assert_eq!(s.panes[0].tabs[0].scroll_y, 0.);
        assert_eq!(s.panes[0].tabs[1].scroll_y, 0.);
        assert_eq!(s.panes[0].tabs[0].top, Some((3, 0.)));
        assert_eq!(s.panes[0].tabs[1].top, Some((3, 0.)));
    }

    #[test]
    fn sanitized_caps_clean_tabs_but_never_drops_unsaved_ones() {
        let d = tmp_dir("cap");
        let mut tabs = vec![];
        for i in 0..MAX_TABS + 50 {
            let p = d.join(format!("{i}.txt"));
            std::fs::write(&p, "x").unwrap();
            tabs.push(file_tab(&p));
        }
        for _ in 0..10 {
            tabs.push(unsaved(None, "u"));
        }
        let s = Session {
            panes: vec![Pane { tabs, active: 0 }],
            ..Default::default()
        }
        .sanitized();
        let tabs = &s.panes[0].tabs;
        assert_eq!(tabs.len(), MAX_TABS);
        assert_eq!(tabs.iter().filter(|t| t.text.is_some()).count(), 10);
    }

    fn rooted(name: &str) -> Session {
        Session {
            root: Some(PathBuf::from(name)),
            ..Default::default()
        }
    }

    #[test]
    fn several_windows_round_trip_in_order() {
        let d = tmp_dir("windows");
        let w = Windows {
            windows: vec![one_tab("a"), rooted("b"), one_tab("c")],
        };
        save(&d, &w).unwrap();
        assert_eq!(load(&d), Some(w));
    }

    #[test]
    fn a_single_window_session_from_before_windows_loads_as_one_window() {
        let d = tmp_dir("onewindow");
        let old = r#"{"root":"C:/proj","sidebar":true,"panes":[{"tabs":[{"path":null,
            "sels":[[1,1]],"scroll_y":0.0,"text":"hi","crlf":false,"mtime":null}],
            "active":0}],"focused":0}"#;
        std::fs::write(d.join(SESSION_FILE), old).unwrap();
        let w = load(&d).unwrap();
        assert_eq!(w.windows.len(), 1);
        assert_eq!(w.windows[0].root, Some(PathBuf::from("C:/proj")));
        assert_eq!(w.windows[0].panes[0].tabs[0].text.as_deref(), Some("hi"));
        assert_eq!(w.windows[0].project, None);
    }

    #[test]
    fn the_open_project_round_trips() {
        let d = tmp_dir("project");
        let mut s = one_tab("x");
        s.project = Some(PathBuf::from("C:/p/demo.sublime-project"));
        let w = Windows { windows: vec![s] };
        save(&d, &w).unwrap();
        assert_eq!(load(&d), Some(w));
    }

    #[test]
    fn a_broken_window_list_does_not_load_as_an_empty_session() {
        let d = tmp_dir("badwindows");
        std::fs::write(d.join(SESSION_FILE), r#"{"windows": 5}"#).unwrap();
        assert_eq!(load(&d), None);
    }

    #[test]
    fn unsaved_text_in_any_window_counts() {
        let mut w = Windows {
            windows: vec![rooted("a")],
        };
        assert!(!w.has_unsaved());
        w.windows.push(one_tab("x"));
        assert!(w.has_unsaved());
    }

    #[test]
    fn sanitized_windows_keep_every_window_and_never_end_up_with_none() {
        let w = Windows {
            windows: vec![rooted("a"), one_tab("x")],
        }
        .sanitized();
        assert_eq!(w.windows.len(), 2);
        assert_eq!(w.windows[0].root, Some(PathBuf::from("a")));
        assert_eq!(w.windows[1].panes.len(), 1);
        let none = Windows { windows: vec![] }.sanitized();
        assert_eq!(none.windows, vec![Session::default()]);
    }

    #[test]
    fn snapshots_of_all_windows_become_one_file() {
        let w = Windows::from_snapshots(vec![snapshot(1, 0), snapshot(2, 1)]);
        assert_eq!(w.windows.len(), 2);
        assert_eq!(w.windows[1].panes[0].tabs[0].sels, vec![(1, 1)]);
    }

    #[test]
    fn placements_from_before_full_screen_was_stored_load() {
        let p: Placement =
            serde_json::from_str(r#"{"x":1,"y":2,"w":800,"h":600,"maximized":true}"#).unwrap();
        assert!(p.maximized && !p.full_screen);
    }

    #[test]
    fn a_window_goes_back_where_it_was_only_if_a_screen_still_shows_it() {
        let screens = [(0., 0., 1920., 1080.), (1920., 0., 1280., 1024.)];
        let at = |x, y, w, h| Placement {
            x,
            y,
            w,
            h,
            maximized: false,
            full_screen: false,
        };
        assert!(at(100., 100., 800., 600.).fits(&screens));
        // On the second screen.
        assert!(at(2000., 50., 800., 600.).fits(&screens));
        // That screen was unplugged.
        assert!(!at(2000., 50., 800., 600.).fits(&screens[..1]));
        // Mostly off every screen, or too small to use.
        assert!(!at(-700., 100., 800., 600.).fits(&screens));
        assert!(!at(100., 100., 50., 600.).fits(&screens));
        assert!(!at(f32::NAN, 100., 800., 600.).fits(&screens));
    }

    #[test]
    fn window_placement_round_trips_and_old_files_have_none() {
        let d = tmp_dir("placement");
        let s = Session {
            bounds: Some(Placement {
                x: 10.,
                y: 20.,
                w: 900.,
                h: 700.,
                maximized: true,
                full_screen: false,
            }),
            ..Default::default()
        };
        save(&d, &s.clone().into()).unwrap();
        assert_eq!(load(&d), Some(s.into()));
        assert_eq!(Session::default().bounds, None);
    }
}
