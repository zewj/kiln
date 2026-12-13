use crate::project::Excludes;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// Up to `limit` regular files under `root` as sorted '/'-separated relative paths, leaving out
/// what `excludes` skips (`binary`: its binary patterns too).
pub fn list_files(root: &Path, limit: usize, excludes: &Excludes, binary: bool) -> Vec<String> {
    let mut out: Vec<String> = WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            e.depth() == 0 || !excludes.skip(&name, e.file_type().is_dir(), binary)
        })
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .take(limit)
        .filter_map(|e| {
            let rel = e.path().strip_prefix(root).ok()?;
            let parts: Vec<_> = rel.iter().map(|c| c.to_string_lossy()).collect();
            Some(parts.join("/"))
        })
        .collect();
    out.sort();
    out
}

/// The path a sidebar New File / New Folder (`renaming: None`) or Rename (`Some(old)`) of
/// `name` in `dir` would create, or why the name is refused. New names may hold '/' or '\'
/// (missing folders are created); a rename may not.
pub fn validate_name(name: &str, dir: &Path, renaming: Option<&Path>) -> Result<PathBuf, String> {
    if name.trim().is_empty() {
        return Err("Name is empty".into());
    }
    let parts: Vec<&str> = name.split(['/', '\\']).collect();
    if renaming.is_some() && parts.len() > 1 {
        return Err("Name cannot contain / or \\".into());
    }
    for part in &parts {
        if part.is_empty() || *part == "." || *part == ".." {
            return Err(format!("Bad name part \"{part}\""));
        }
        if part
            .chars()
            .any(|c| c.is_control() || r#"<>:"|?*"#.contains(c))
        {
            return Err("Name cannot contain < > : \" | ? *".into());
        }
        // Windows drops these, so the name on disk would not be the one asked for.
        if part.ends_with(['.', ' ']) {
            return Err("Name cannot end in a dot or a space".into());
        }
        // Device names: writing to `NUL` (even `nul.txt`) throws the text away.
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit()
                && stem.as_bytes()[3] != b'0');
        if device {
            return Err(format!("{part} is a reserved device name"));
        }
    }
    let to = parts.iter().fold(dir.to_path_buf(), |p, part| p.join(part));
    if let Some(old) = renaming {
        let old_name = old.file_name().map(|n| n.to_string_lossy());
        if old_name.as_deref() == Some(name) {
            return Err("Name is unchanged".into());
        }
        // Windows: a case-only rename finds the old entry under the new spelling.
        if cfg!(windows) && old_name.is_some_and(|o| o.to_lowercase() == name.to_lowercase()) {
            return Ok(to);
        }
    }
    if to.symlink_metadata().is_ok() {
        return Err(format!("{name} already exists"));
    }
    Ok(to)
}

/// Creates an empty file at `path`, and any missing folders above it; fails if it exists.
pub fn create_file(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map(drop)
}

/// Creates the folder `path` and any missing ones above it.
pub fn create_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

/// Deletes a file or a whole folder for good (`trash` off Windows).
#[cfg_attr(windows, allow(dead_code))]
pub fn delete_permanently(path: &Path) -> std::io::Result<()> {
    if path.symlink_metadata()?.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// Moves a file or folder to the Recycle Bin (Windows; elsewhere deletes it for good).
#[cfg(windows)]
pub fn trash(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW,
    };
    // WANTNUKEWARNING: the shell asks first if the item can't be recycled (too big, no bin).
    let flags = FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_NOERRORUI;
    // The shell wants a full path without the \\?\ prefix, ended by two NULs.
    let full = std::path::absolute(path)?;
    // Windows strips trailing dots and spaces here, which would name a different file.
    if full.file_name() != path.file_name() {
        return Err(std::io::Error::other(
            "this name can't be sent to the Recycle Bin (it ends in a dot or a space)",
        ));
    }
    let mut from: Vec<u16> = full.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: windows::core::PCWSTR(from.as_ptr()),
        fFlags: (flags | FOF_SILENT).0 as u16,
        ..Default::default()
    };
    // SAFETY: `op` and the NUL-terminated `from` it points into outlive the call.
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 {
        return Err(std::io::Error::other(format!("shell error {code:#x}")));
    }
    if op.fAnyOperationsAborted.as_bool() {
        return Err(std::io::Error::other("cancelled"));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn trash(path: &Path) -> std::io::Result<()> {
    delete_permanently(path)
}

/// Where `path` is after `from` was renamed to `to`: `to` itself, or the same place under a
/// renamed folder. None if `path` is not `from` or inside it.
pub fn retarget(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let mut rest = path.components();
    for f in from.components() {
        let p = rest.next()?.as_os_str().to_string_lossy();
        let f = f.as_os_str().to_string_lossy();
        let same = if cfg!(windows) {
            p.to_lowercase() == f.to_lowercase()
        } else {
            p == f
        };
        if !same {
            return None;
        }
    }
    let rest = rest.as_path();
    // join("") would append a trailing separator
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn validate_refuses_device_names_and_trailing_dots_or_spaces() {
        let root = tree("devices");
        for bad in [
            "NUL", "nul.txt", "CON", "com1", "LPT9.log", "a/aux", "x.", "y ", "d./z",
        ] {
            assert!(
                validate_name(bad, &root, None).is_err(),
                "{bad} was allowed"
            );
        }
        for good in ["null", "console.rs", "com10", ".gitignore", "a.b"] {
            assert!(
                validate_name(good, &root, None).is_ok(),
                "{good} was refused"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn trash_refuses_a_name_windows_would_change() {
        // GetFullPathNameW strips the trailing dot, so the shell would act on `x` instead.
        let root = tree("trashdot");
        fs::write(root.join("x"), "keep").unwrap();
        assert!(trash(&root.join("x.")).is_err());
        assert!(root.join("x").exists());
    }

    #[test]
    fn validate_refuses_empty_separators_dots_and_existing() {
        let root = tree("validate");
        let src = root.join("src");
        let ok = validate_name("new.rs", &src, None);
        let nested = validate_name("x/y.rs", &src, None);
        let empty = validate_name("  ", &src, None);
        let dots = validate_name("../out.rs", &src, None);
        let bad_char = validate_name("a?b", &src, None);
        let exists = validate_name("main.rs", &src, None);
        let old = src.join("main.rs");
        let sep = validate_name("a/b.rs", &src, Some(&old));
        let same = validate_name("main.rs", &src, Some(&old));
        let case_only = validate_name("Main.rs", &src, Some(&old));
        let taken = validate_name("a", &src, Some(&old));
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(ok, Ok(src.join("new.rs")));
        assert_eq!(nested, Ok(src.join("x").join("y.rs")));
        assert!(empty.is_err());
        assert!(dots.is_err());
        assert!(bad_char.is_err());
        assert!(exists.is_err());
        assert!(sep.is_err());
        assert!(same.is_err());
        assert!(taken.is_err());
        if cfg!(windows) {
            assert_eq!(case_only, Ok(src.join("Main.rs")));
        }
    }

    #[test]
    fn create_rename_delete_on_disk() {
        let root = tree("ops");
        let f = root.join("new/deep/a.txt");
        create_file(&f).unwrap();
        let again = create_file(&f);
        create_dir(&root.join("d1/d2")).unwrap();
        fs::rename(root.join("src"), root.join("lib")).unwrap();
        let moved = root.join("lib/a/b.rs").is_file();
        delete_permanently(&root.join("lib")).unwrap();
        delete_permanently(&f).unwrap();
        let (f_gone, lib_gone, d2) = (
            !f.exists(),
            !root.join("lib").exists(),
            root.join("d1/d2").is_dir(),
        );
        fs::remove_dir_all(&root).unwrap();
        assert!(again.is_err(), "create_file must not overwrite");
        assert!(moved && f_gone && lib_gone && d2);
    }

    #[test]
    fn retarget_maps_the_file_and_everything_under_a_folder() {
        let (from, to) = (Path::new("/r/src"), Path::new("/r/lib"));
        assert_eq!(
            retarget(Path::new("/r/src"), from, to),
            Some(to.to_path_buf())
        );
        assert_eq!(
            retarget(Path::new("/r/src/a/b.rs"), from, to),
            Some(PathBuf::from("/r/lib/a/b.rs"))
        );
        assert_eq!(retarget(Path::new("/r/srcx/b.rs"), from, to), None);
        assert_eq!(retarget(Path::new("/r/b.rs"), from, to), None);
        if cfg!(windows) {
            assert_eq!(
                retarget(Path::new("/R/SRC/b.rs"), from, to),
                Some(PathBuf::from("/r/lib/b.rs"))
            );
        }
    }

    fn defaults() -> Excludes {
        Excludes::from_settings(&crate::settings::Settings::default())
    }

    fn tree(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("kiln-files-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for f in [
            "src/main.rs",
            "src/a/b.rs",
            ".git/config",
            "target/x",
            "node_modules/y.js",
            ".hidden",
        ] {
            let p = root.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "").unwrap();
        }
        root
    }

    #[test]
    fn lists_visible_files_sorted() {
        let root = tree("lists");
        let got = list_files(&root, 100, &defaults(), false);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(got, [".hidden", "src/a/b.rs", "src/main.rs"]);
    }

    #[test]
    fn stops_at_limit() {
        let root = tree("limit");
        let got = list_files(&root, 1, &defaults(), false);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(got, [".hidden"]);
    }
}
