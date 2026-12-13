//! Sublime Text projects (`.sublime-project`) and the exclude patterns every folder walk uses.

use crate::files::list_files;
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Whether `name` matches the glob `pat`: `*` any run of chars, `?` one char, the rest literal.
/// Case-insensitive on Windows, like its file names.
pub fn glob(pat: &str, name: &str) -> bool {
    let eq = |a: char, b: char| a == b || cfg!(windows) && a.to_lowercase().eq(b.to_lowercase());
    let (mut p, mut n) = (pat.chars(), name.chars());
    // Greedy, with one backtrack point: the pattern after the last `*`, and the name where
    // that `*`'s match ends. No allocation: this runs per pattern per file of every walk.
    let mut star: Option<(std::str::Chars, std::str::Chars)> = None;
    loop {
        match p.next() {
            Some('*') => {
                star = Some((p.clone(), n.clone()));
                continue;
            }
            Some(c) => {
                if n.next().is_some_and(|m| c == '?' || eq(c, m)) {
                    continue;
                }
            }
            None if n.clone().next().is_none() => return true,
            None => {}
        }
        // Mismatch: the last `*` takes one more char, if any is left.
        let Some((sp, sn)) = &mut star else {
            return false;
        };
        if sn.next().is_none() {
            return false;
        }
        (p, n) = (sp.clone(), sn.clone());
    }
}

/// Name patterns hidden from the sidebar, Goto Anything, Find in Files and the symbol index.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Excludes {
    pub folders: Vec<String>,
    pub files: Vec<String>,
    /// Files only Goto Anything and Find in Files leave out.
    pub binary: Vec<String>,
}

impl Excludes {
    /// True if an entry called `name` is left out; `binary`: binary_file_patterns apply too.
    pub fn skip(&self, name: &str, is_dir: bool, binary: bool) -> bool {
        let any = |pats: &[String]| pats.iter().any(|p| glob(p, name));
        if is_dir {
            any(&self.folders)
        } else {
            any(&self.files) || binary && any(&self.binary)
        }
    }
}

impl Excludes {
    /// The settings' patterns.
    pub fn from_settings(s: &crate::settings::Settings) -> Self {
        Self {
            folders: s.folder_exclude_patterns.clone(),
            files: s.file_exclude_patterns.clone(),
            binary: s.binary_file_patterns.clone(),
        }
    }

    /// These patterns plus a project folder's own.
    pub fn plus(&self, folders: &[String], files: &[String]) -> Self {
        let mut e = self.clone();
        e.folders.extend_from_slice(folders);
        e.files.extend_from_slice(files);
        e
    }
}

/// One top-level folder of the window.
#[derive(Clone, Debug, PartialEq)]
pub struct Root {
    pub path: PathBuf,
    /// Shown in the sidebar and in front of its files' paths when there are several roots.
    pub name: String,
    pub excludes: Excludes,
}

/// The window's folders. Files are named by labels: '/'-separated paths relative to their
/// root, behind the root's name when there is more than one root.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Roots(pub Vec<Root>);

impl Roots {
    pub fn single(path: PathBuf, excludes: Excludes) -> Self {
        Self(vec![Root {
            name: folder_name(&path),
            path,
            excludes,
        }])
    }

    /// Up to `limit` file labels, root by root, each root's sorted.
    pub fn list(&self, limit: usize, binary: bool) -> Vec<String> {
        let mut out = vec![];
        for r in &self.0 {
            let files = list_files(&r.path, limit - out.len(), &r.excludes, binary);
            if self.0.len() == 1 {
                return files;
            }
            out.extend(files.into_iter().map(|f| format!("{}/{f}", r.name)));
        }
        out
    }

    /// The file a label names.
    pub fn resolve(&self, label: &str) -> PathBuf {
        let (root, rel) = match self.0.as_slice() {
            [] => return PathBuf::from(label),
            [one] => (one, label),
            many => many
                .iter()
                .find_map(|r| Some((r, label.strip_prefix(&r.name)?.strip_prefix('/')?)))
                .unwrap_or((&many[0], label)),
        };
        rel.split('/')
            .fold(root.path.clone(), |p, part| p.join(part))
    }

    /// The label of `path`, if it is under a root.
    pub fn label_of(&self, path: &Path) -> Option<String> {
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        self.0.iter().find_map(|r| {
            let rel = path
                .strip_prefix(&r.path)
                .ok()
                .map(Path::to_path_buf)
                .or_else(|| Some(canon(path).strip_prefix(canon(&r.path)).ok()?.to_path_buf()))?;
            let rel: Vec<_> = rel.iter().map(|c| c.to_string_lossy()).collect();
            let rel = rel.join("/");
            Some(if self.0.len() == 1 {
                rel
            } else {
                format!("{}/{rel}", r.name)
            })
        })
    }
}

/// The folder's name, or the whole path for a drive root.
pub fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// `rel` (relative, or absolute) joined onto `dir`, with `.` and `..` parts worked out.
fn join_clean(dir: &Path, rel: &str) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in dir.join(rel).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// Whether `path` names a `.sublime-project` file.
pub fn is_project_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("sublime-project"))
}

/// One `folders` entry of a project file.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Folder {
    /// Relative to the project file's folder, or absolute.
    pub path: String,
    pub name: Option<String>,
    pub folder_exclude_patterns: Vec<String>,
    pub file_exclude_patterns: Vec<String>,
}

/// An open `.sublime-project`.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub path: PathBuf,
    pub folders: Vec<Folder>,
    /// Overrides of the user's settings while the project is open.
    pub settings: serde_json::Map<String, serde_json::Value>,
    /// The `build_systems` entries kiln can run, as written.
    pub build_systems: Vec<serde_json::Value>,
    /// What was left out of the file, and why.
    pub warnings: Vec<String>,
}

/// Parse the project file `path` holding `text` (JSON with comments and trailing commas).
pub fn parse(path: &Path, text: &str) -> Result<Project, String> {
    use serde_json::Value;
    let bad = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let v: Value = if text.trim().is_empty() {
        Value::Object(Default::default())
    } else {
        serde_json::from_str(&crate::settings::strip_jsonc(text)).map_err(|e| bad(&e))?
    };
    let Value::Object(mut top) = v else {
        return Err(bad(&"expected a JSON object"));
    };
    let mut warnings = vec![];
    let list = |v: Option<Value>| match v {
        Some(Value::Array(a)) => a,
        _ => vec![],
    };
    let folders = list(top.remove("folders"))
        .into_iter()
        .enumerate()
        .filter_map(|(i, f)| match serde_json::from_value::<Folder>(f) {
            Ok(f) if !f.path.is_empty() => Some(f),
            Ok(_) => {
                warnings.push(format!("folder {} skipped: no \"path\"", i + 1));
                None
            }
            Err(e) => {
                warnings.push(format!("folder {} skipped: {e}", i + 1));
                None
            }
        })
        .collect();
    let build_systems = list(top.remove("build_systems"))
        .into_iter()
        .enumerate()
        .filter(|(i, b)| {
            let ok = serde_json::from_value::<crate::build::UserBuildSystem>(b.clone()).is_ok();
            if !ok {
                let name = b["name"]
                    .as_str()
                    .map_or(format!("{}", i + 1), str::to_string);
                warnings.push(format!(
                    "build system {name} skipped: kiln needs \"cmd\" and \"selector\" (extensions)"
                ));
            }
            ok
        })
        .map(|(_, b)| b)
        .collect();
    let settings = match top.remove("settings") {
        Some(Value::Object(m)) => m,
        _ => Default::default(),
    };
    Ok(Project {
        path: path.to_path_buf(),
        folders,
        settings,
        build_systems,
        warnings,
    })
}

/// Read and parse the project file at `path`.
pub fn load(path: &Path) -> Result<Project, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(path, &text)
}

impl Project {
    /// A project not saved yet (`path` empty) on these folders, e.g. after Add Folder to
    /// Project in a window without one.
    pub fn unsaved(folders: &[PathBuf]) -> Self {
        let folders = folders
            .iter()
            .map(|f| Folder {
                path: f.display().to_string(),
                ..Folder::default()
            })
            .collect();
        Self {
            path: PathBuf::new(),
            folders,
            settings: Default::default(),
            build_systems: vec![],
            warnings: vec![],
        }
    }

    /// The file name without `.sublime-project`.
    pub fn name(&self) -> String {
        self.path
            .file_stem()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    }

    /// The folder holding the project file.
    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    /// The folders, resolved against the project file's folder, named and filtered.
    pub fn roots(&self, global: &Excludes) -> Roots {
        let mut roots: Vec<Root> = vec![];
        for f in &self.folders {
            let path = join_clean(self.dir(), &f.path);
            let base = f.name.clone().unwrap_or_else(|| folder_name(&path));
            let mut name = base.clone();
            for n in 2.. {
                if !roots.iter().any(|r| r.name == name) {
                    break;
                }
                name = format!("{base} ({n})");
            }
            let excludes = global.plus(&f.folder_exclude_patterns, &f.file_exclude_patterns);
            roots.push(Root {
                path,
                name,
                excludes,
            });
        }
        Roots(roots)
    }

    /// Settings overrides, with the project's build systems under `build_systems`.
    pub fn overrides(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut o = self.settings.clone();
        if !self.build_systems.is_empty() {
            o.insert("build_systems".into(), self.build_systems.clone().into());
        }
        o
    }
}

/// `to` as a '/'-separated path relative to `dir` ("." for `dir` itself), or absolute when
/// the two share no root (another drive).
pub fn relative(dir: &Path, to: &Path) -> String {
    let same = |a: &std::path::Component, b: &std::path::Component| {
        let (a, b) = (
            a.as_os_str().to_string_lossy(),
            b.as_os_str().to_string_lossy(),
        );
        if cfg!(windows) {
            a.to_lowercase() == b.to_lowercase()
        } else {
            a == b
        }
    };
    let (a, b): (Vec<_>, Vec<_>) = (dir.components().collect(), to.components().collect());
    let shared = a.iter().zip(&b).take_while(|(x, y)| same(x, y)).count();
    if shared == 0 {
        return to.display().to_string().replace('\\', "/");
    }
    let mut parts: Vec<String> = vec!["..".into(); a.len() - shared];
    parts.extend(
        b[shared..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

/// A new project file at `project` listing `folders`. `from`: the project being saved under
/// a new name, whose folder names, patterns, settings and build systems are kept.
pub fn new_text(project: &Path, folders: &[PathBuf], from: Option<&Project>) -> String {
    use serde_json::{Value, json};
    let dir = project.parent().unwrap_or(Path::new("."));
    let folders: Vec<_> = folders
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let mut v = json!({ "path": relative(dir, f) });
            if let Some(old) = from.and_then(|p| p.folders.get(i)) {
                if let Some(n) = &old.name {
                    v["name"] = n.clone().into();
                }
                for (k, pats) in [
                    ("folder_exclude_patterns", &old.folder_exclude_patterns),
                    ("file_exclude_patterns", &old.file_exclude_patterns),
                ] {
                    if !pats.is_empty() {
                        v[k] = pats.clone().into();
                    }
                }
            }
            v
        })
        .collect();
    let mut v = json!({ "folders": folders });
    if let Some(p) = from {
        if !p.settings.is_empty() {
            v["settings"] = Value::Object(p.settings.clone());
        }
        if !p.build_systems.is_empty() {
            v["build_systems"] = p.build_systems.clone().into();
        }
    }
    serde_json::to_string_pretty(&v).unwrap_or_default() + "\n"
}

/// The project file `text` at `project` with `folder` added to its folders. Other keys are
/// kept; comments are not.
pub fn with_folder(text: &str, project: &Path, folder: &Path) -> Result<String, String> {
    use serde_json::Value;
    let mut v: Value = if text.trim().is_empty() {
        Value::Object(Default::default())
    } else {
        serde_json::from_str(&crate::settings::strip_jsonc(text)).map_err(|e| e.to_string())?
    };
    let Some(top) = v.as_object_mut() else {
        return Err("the project file is not a JSON object".into());
    };
    let dir = project.parent().unwrap_or(Path::new("."));
    let entry = serde_json::json!({ "path": relative(dir, folder) });
    match top.entry("folders").or_insert_with(|| Value::Array(vec![])) {
        Value::Array(a) => a.push(entry),
        other => *other = Value::Array(vec![entry]),
    }
    Ok(serde_json::to_string_pretty(&v).map_err(|e| e.to_string())? + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_star_question_and_literal() {
        assert!(glob("*.pyc", "a.pyc"));
        assert!(glob("*.pyc", ".pyc"));
        assert!(!glob("*.pyc", "a.pyc.txt"));
        assert!(glob("a?c", "abc"));
        assert!(!glob("a?c", "ac"));
        assert!(glob("target", "target"));
        assert!(!glob("target", "targets"));
        assert!(glob("*", ""));
        assert!(glob("a*b*c", "aXXbYYc"));
        assert!(!glob("a*b*c", "aXXbYY"));
        assert!(glob("*.tar.*", "x.tar.gz"));
        assert!(glob("??", "\u{e9}\u{e9}"));
    }

    #[test]
    fn glob_case_follows_the_os() {
        assert_eq!(glob("*.EXE", "a.exe"), cfg!(windows));
        assert_eq!(glob("Target", "target"), cfg!(windows));
    }

    #[test]
    fn excludes_split_folders_files_and_binary() {
        let ex = Excludes {
            folders: vec!["node_modules".into(), ".git".into()],
            files: vec!["*.o".into()],
            binary: vec!["*.png".into()],
        };
        assert!(ex.skip(".git", true, false));
        assert!(!ex.skip(".gitignore", false, false));
        assert!(!ex.skip("node_modules", false, false)); // a file of that name stays
        assert!(ex.skip("x.o", false, false));
        assert!(!ex.skip("x.o", true, false)); // a folder of that name stays
        assert!(!ex.skip("a.png", false, false));
        assert!(ex.skip("a.png", false, true));
        assert!(!ex.skip("a.png", true, true));
    }

    fn tmp(name: &str, files: &[&str]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("kiln-proj-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for f in files {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "").unwrap();
        }
        root
    }

    fn ex() -> Excludes {
        Excludes {
            folders: vec!["target".into()],
            files: vec!["*.o".into()],
            binary: vec!["*.png".into()],
        }
    }

    #[test]
    fn one_root_labels_are_relative_paths() {
        let d = tmp(
            "one",
            &["src/a.rs", "x.o", "i.png", "target/t.rs", ".gitignore"],
        );
        let r = Roots::single(d.clone(), ex());
        assert_eq!(r.list(100, false), [".gitignore", "i.png", "src/a.rs"]);
        assert_eq!(r.list(100, true), [".gitignore", "src/a.rs"]);
        assert_eq!(r.resolve("src/a.rs"), d.join("src/a.rs"));
        assert_eq!(
            r.label_of(&d.join("src").join("a.rs")).as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(r.label_of(&std::env::temp_dir().join("elsewhere")), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn several_roots_label_by_name() {
        let d = tmp("many", &["one/a.rs", "two/b.rs", "two/c.o"]);
        let r = Roots(vec![
            Root {
                path: d.join("one"),
                name: "One".into(),
                excludes: ex(),
            },
            Root {
                path: d.join("two"),
                name: "Two".into(),
                excludes: ex(),
            },
        ]);
        assert_eq!(r.list(100, true), ["One/a.rs", "Two/b.rs"]);
        assert_eq!(r.list(1, true), ["One/a.rs"]);
        assert_eq!(r.resolve("Two/b.rs"), d.join("two").join("b.rs"));
        assert_eq!(r.label_of(&d.join("two/b.rs")).as_deref(), Some("Two/b.rs"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    const SAMPLE: &str = r#"{
        // two folders
        "folders": [
            { "path": "src", "name": "Source", "file_exclude_patterns": ["*.tmp"], },
            { "path": "." },
        ],
        "settings": { "tab_size": 2 },
        "build_systems": [
            { "name": "Run", "selector": "py", "cmd": ["py", "$file"] },
            { "name": "Shell", "shell_cmd": "make" },
        ],
    }"#;

    #[test]
    fn parses_sublime_project_with_comments() {
        let dir = std::env::temp_dir().join("kiln-proj-parse");
        let p = parse(&dir.join("demo.sublime-project"), SAMPLE).unwrap();
        assert_eq!(p.name(), "demo");
        assert_eq!(p.folders.len(), 2);
        assert_eq!(p.folders[0].name.as_deref(), Some("Source"));
        assert_eq!(p.settings["tab_size"], 2);
        assert_eq!(p.build_systems.len(), 1);
        assert_eq!(p.warnings.len(), 1);
        assert!(p.warnings[0].contains("Shell"), "{:?}", p.warnings);
        let o = p.overrides();
        assert_eq!(o["tab_size"], 2);
        assert_eq!(o["build_systems"].as_array().unwrap().len(), 1);
        assert!(parse(&dir.join("x.sublime-project"), "{ nope").is_err());
        // An empty file is an empty project, as Sublime treats it.
        assert!(
            parse(&dir.join("x.sublime-project"), "")
                .unwrap()
                .folders
                .is_empty()
        );
    }

    #[test]
    fn roots_resolve_against_the_project_and_get_unique_names() {
        let dir = std::env::temp_dir().join("kiln-proj-roots");
        let p = parse(&dir.join("demo.sublime-project"), SAMPLE).unwrap();
        let r = p.roots(&ex());
        assert_eq!(r.0[0].path, dir.join("src"));
        assert_eq!(r.0[0].name, "Source");
        assert_eq!(r.0[0].excludes.files, ["*.o", "*.tmp"]);
        assert_eq!(r.0[1].path, dir);
        assert_eq!(r.0[1].name, "kiln-proj-roots");
        let twice = r#"{"folders": [{"path": "a/x"}, {"path": "b/x"}]}"#;
        let r = parse(&dir.join("t.sublime-project"), twice)
            .unwrap()
            .roots(&ex());
        assert_eq!([&r.0[0].name, &r.0[1].name], ["x", "x (2)"]);
    }

    #[test]
    fn relative_paths() {
        let base = std::env::temp_dir().join("kiln-rel");
        assert_eq!(relative(&base, &base), ".");
        assert_eq!(relative(&base, &base.join("a").join("b")), "a/b");
        assert_eq!(
            relative(&base.join("p"), &base.join("q").join("r")),
            "../q/r"
        );
        if cfg!(windows) {
            assert_eq!(relative(Path::new("C:\\x"), Path::new("D:\\y")), "D:/y");
        }
    }

    #[test]
    fn new_text_and_with_folder_round_trip() {
        let base = std::env::temp_dir().join("kiln-proj-new");
        let file = base.join("p.sublime-project");
        let text = new_text(&file, &[base.clone(), base.join("lib")], None);
        let p = parse(&file, &text).unwrap();
        let paths: Vec<_> = p.folders.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, [".", "lib"]);
        let more = with_folder(SAMPLE, &file, &base.join("extra")).unwrap();
        let p = parse(&file, &more).unwrap();
        assert_eq!(p.folders.len(), 3);
        assert_eq!(p.folders[2].path, "extra");
        assert_eq!(p.settings["tab_size"], 2); // other keys kept
        // Save As keeps the old project's names, patterns and settings.
        let moved = new_text(
            &base.join("sub").join("q.sublime-project"),
            &[base.join("lib")],
            Some(&p),
        );
        let q = parse(&base.join("sub").join("q.sublime-project"), &moved).unwrap();
        assert_eq!(q.folders[0].path, "../lib");
        assert_eq!(q.folders[0].name.as_deref(), Some("Source"));
        assert_eq!(q.settings["tab_size"], 2);
        assert_eq!(q.build_systems.len(), 1);
        let u = Project::unsaved(&[base.join("a")]);
        assert_eq!(u.roots(&Excludes::default()).0[0].path, base.join("a"));
    }
}
