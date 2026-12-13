//! Open Recent: the last files, folders and projects opened, kept in `Recent.json` in the
//! config folder.

use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
};

pub const RECENT_FILE: &str = "Recent.json";
const MAX_FILES: usize = 20;
const MAX_FOLDERS: usize = 10;

/// Newest first.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Recent {
    pub files: Vec<PathBuf>,
    pub folders: Vec<PathBuf>,
    /// `.sublime-project` files, for Switch Project.
    pub projects: Vec<PathBuf>,
}

fn push(list: &mut Vec<PathBuf>, p: &Path, max: usize) {
    let p = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    list.retain(|q| *q != p);
    list.insert(0, p);
    list.truncate(max);
}

impl Recent {
    pub fn add_file(&mut self, p: &Path) {
        push(&mut self.files, p, MAX_FILES);
    }

    pub fn add_folder(&mut self, p: &Path) {
        push(&mut self.folders, p, MAX_FOLDERS);
    }

    pub fn add_project(&mut self, p: &Path) {
        push(&mut self.projects, p, MAX_FOLDERS);
    }
}

/// `<dir>/Recent.json`, or an empty list if it is missing or unreadable.
pub fn load(dir: &Path) -> Recent {
    try_load(dir).unwrap_or_default()
}

/// `<dir>/Recent.json`; an empty list if it is missing, an error if it can't be read or parsed.
fn try_load(dir: &Path) -> io::Result<Recent> {
    match std::fs::read(dir.join(RECENT_FILE)) {
        Ok(b) => serde_json::from_slice(&b).map_err(io::Error::other),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Recent::default()),
        Err(e) => Err(e),
    }
}

/// Write `<dir>/Recent.json` through a temp file and a rename, as session.rs does. The temp
/// name is per process, so two kiln processes saving at once don't write into one file.
pub fn save(dir: &Path, recent: &Recent) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{RECENT_FILE}.{}.tmp", std::process::id()));
    let json = serde_json::to_vec_pretty(recent).map_err(io::Error::other)?;
    let mut f = std::fs::File::create(&tmp)?;
    io::Write::write_all(&mut f, &json)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, dir.join(RECENT_FILE))
}

/// Read, change and write back `<dir>/Recent.json`. A file that exists but can't be read or
/// parsed is left alone: `f` sees an empty list and nothing is written.
fn update_in<R>(dir: &Path, f: impl FnOnce(&mut Recent) -> R) -> R {
    match try_load(dir) {
        Ok(mut r) => {
            let out = f(&mut r);
            save(dir, &r).ok();
            out
        }
        Err(_) => f(&mut Recent::default()),
    }
}

/// The loaded config folder; None before startup has set one (and in tests).
fn dir(cx: &gpui::App) -> Option<PathBuf> {
    cx.try_global::<crate::settings::Config>()
        .and_then(|c| c.dir.clone())
}

/// The list as saved; empty before startup has set a config folder.
pub fn get(cx: &gpui::App) -> Recent {
    dir(cx).map(|d| load(&d)).unwrap_or_default()
}

/// Empty the list, even if the saved one can't be parsed.
pub fn clear(cx: &gpui::App) {
    if let Some(d) = dir(cx) {
        save(&d, &Recent::default()).ok();
    }
}

/// Read, change and write back the list. Read fresh each time, so several windows share it.
pub fn update<R>(cx: &gpui::App, f: impl FnOnce(&mut Recent) -> R) -> Option<R> {
    Some(update_in(&dir(cx)?, f))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kiln-recent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn newest_first_without_duplicates_and_capped() {
        let mut r = Recent::default();
        for i in 0..25 {
            r.add_file(Path::new(&format!("/f{i}")));
        }
        r.add_file(Path::new("/f10"));
        assert_eq!(r.files.len(), 20);
        assert!(r.files[0].ends_with("f10"));
        assert_eq!(r.files.iter().filter(|p| p.ends_with("f10")).count(), 1);
        for i in 0..12 {
            r.add_folder(Path::new(&format!("/d{i}")));
        }
        assert_eq!(r.folders.len(), 10);
        assert!(r.folders[0].ends_with("d11"));
    }

    #[test]
    fn saves_and_loads() {
        let d = tmp_dir("roundtrip");
        assert_eq!(load(&d), Recent::default());
        let file = d.join("a.txt");
        std::fs::write(&file, "x").unwrap();
        let mut r = Recent::default();
        r.add_file(&d.join("gone.txt"));
        r.add_file(&file);
        r.add_folder(&d.join("no-such-dir"));
        r.add_folder(&d);
        r.add_project(&d.join("gone.sublime-project"));
        r.add_project(&file);
        save(&d, &r).unwrap();
        let back = load(&d);
        assert_eq!(back, r);
        // A file from before projects were listed still loads.
        std::fs::write(d.join(RECENT_FILE), r#"{"files": [], "folders": []}"#).unwrap();
        assert!(load(&d).projects.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_that_does_not_parse_is_not_overwritten() {
        let d = tmp_dir("garbage");
        let mut r = Recent::default();
        for i in 0..5 {
            r.add_file(Path::new(&format!("/f{i}")));
        }
        save(&d, &r).unwrap();
        // Truncated: another process mid-write, or a crash.
        let full = std::fs::read(d.join(RECENT_FILE)).unwrap();
        let half = &full[..full.len() / 2];
        std::fs::write(d.join(RECENT_FILE), half).unwrap();
        update_in(&d, |r| r.add_file(Path::new("/new")));
        assert_eq!(std::fs::read(d.join(RECENT_FILE)).unwrap(), half);
        // A missing file is created.
        std::fs::remove_file(d.join(RECENT_FILE)).unwrap();
        update_in(&d, |r| r.add_file(Path::new("/new")));
        assert_eq!(load(&d).files.len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
