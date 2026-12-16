//! The virtual filesystem (D-027): a tiny, pure-Rust, serializable store
//! that the brush shell's builtins read and write.
//!
//! Deliberately in Rust, not JS: brush builtins run inside the wasm module
//! and need direct access, and `js_sys` values are `!Send` (which conflicts
//! with the state bounds on builtin state and the host `ToolProvider`).
//! Persistence is a JSON blob in localStorage (`agent-web:vfs`), loaded at
//! `ShellSession` start and saved after each command — the per-operation
//! path never touches JS.
//!
//! Caps keep the blob small (root storage is at a premium): 64 files,
//! 512 KB of content in total. Paths are absolute, POSIX-style, and always
//! start at `/`; `normalize` collapses `.`/`..` and resolves against the
//! current directory.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

pub const MAX_FILES: usize = 64;
pub const MAX_TOTAL_BYTES: usize = 512 * 1024;

/// One entry in an `ls` listing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LsEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: usize,
}

/// The whole filesystem: files, directories, and the current directory.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Vfs {
    files: BTreeMap<String, String>,
    dirs: BTreeSet<String>,
    cwd: String,
}

impl Vfs {
    pub fn new() -> Self {
        let mut dirs = BTreeSet::new();
        dirs.insert("/".to_owned());
        Self { files: BTreeMap::new(), dirs, cwd: "/".to_owned() }
    }

    /// Resolve `path` against `cwd` into a clean absolute path.
    ///
    /// Pure string work (no `std::fs`): `./x`, `a/../b`, and trailing
    /// slashes all collapse; `..` never escapes past `/`.
    pub fn normalize(path: &str, cwd: &str) -> String {
        let joined = if path.starts_with('/') {
            path.to_owned()
        } else if cwd.ends_with('/') {
            format!("{cwd}{path}")
        } else {
            format!("{cwd}/{path}")
        };
        let mut out: Vec<String> = Vec::new();
        for component in Path::new(&joined).components() {
            match component {
                Component::Prefix(_) | Component::RootDir => {}
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                Component::Normal(part) => out.push(part.to_string_lossy().into_owned()),
            }
        }
        format!("/{}", out.join("/"))
    }

    pub fn cwd(&self) -> &str {
        &self.cwd
    }

    /// Change the working directory. The target must exist and be a dir.
    pub fn set_cwd(&mut self, path: &str) -> Result<(), String> {
        let resolved = Self::normalize(path, &self.cwd);
        if !self.dirs.contains(&resolved) {
            return Err(format!("cd: {}: no such directory", path));
        }
        self.cwd = resolved;
        Ok(())
    }

    /// Whether `path` exists (file or directory). Used by host tests and by
    /// `VfsStream::open` for the noclobber `CreateNew` hint (D-029).
    pub fn exists(&self, path: &str) -> bool {
        let resolved = Self::normalize(path, &self.cwd);
        self.files.contains_key(&resolved) || self.dirs.contains(&resolved)
    }

    pub fn read(&self, path: &str) -> Result<String, String> {
        let resolved = Self::normalize(path, &self.cwd);
        self.files.get(&resolved).cloned().ok_or_else(|| format!("cat: {}: no such file", path))
    }

    /// Write `content` to `path`, creating parent directories as needed.
    pub fn write(&mut self, path: &str, content: &str) -> Result<(), String> {
        let resolved = Self::normalize(path, &self.cwd);
        if resolved == "/" {
            return Err("write: / is a directory".to_owned());
        }
        let size = content.len();
        let existing = self.files.get(&resolved).map(String::len).unwrap_or(0);
        let total: usize = self.files.values().map(String::len).sum();
        if !self.files.contains_key(&resolved) {
            if self.files.len() >= MAX_FILES {
                return Err(format!("write: file limit reached ({MAX_FILES} files)"));
            }
            if total + size > MAX_TOTAL_BYTES {
                return Err(format!(
                    "write: storage limit reached ({} bytes total)",
                    MAX_TOTAL_BYTES
                ));
            }
        } else if total - existing + size > MAX_TOTAL_BYTES {
            return Err(format!(
                "write: storage limit reached ({} bytes total)",
                MAX_TOTAL_BYTES
            ));
        }
        self.mkdir_parents(&resolved)?;
        self.files.insert(resolved, content.to_owned());
        Ok(())
    }

    /// Remove a file, or a directory (recursively with `recursive`).
    pub fn remove(&mut self, path: &str, recursive: bool) -> Result<(), String> {
        let resolved = Self::normalize(path, &self.cwd);
        if resolved == "/" {
            return Err("rm: refusing to remove /".to_owned());
        }
        if self.files.remove(&resolved).is_some() {
            return Ok(());
        }
        if self.dirs.contains(&resolved) {
            if !recursive {
                return Err(format!("rm: {}: is a directory (use -r)", path));
            }
            let prefix = if resolved == "/" { "/".to_owned() } else { format!("{resolved}/") };
            let doomed_files: Vec<String> = self
                .files
                .keys()
                .filter(|f| f.starts_with(&prefix))
                .cloned()
                .collect();
            let doomed_dirs: Vec<String> = self
                .dirs
                .iter()
                .filter(|d| d.starts_with(&prefix))
                .cloned()
                .collect();
            for f in doomed_files {
                self.files.remove(&f);
            }
            for d in doomed_dirs {
                self.dirs.remove(&d);
            }
            self.dirs.remove(&resolved);
            return Ok(());
        }
        Err(format!("rm: {}: no such file or directory", path))
    }

    /// Create a directory; with `parents`, create missing ancestors too.
    pub fn mkdir(&mut self, path: &str, parents: bool) -> Result<(), String> {
        let resolved = Self::normalize(path, &self.cwd);
        if resolved == "/" {
            return Ok(());
        }
        if self.dirs.contains(&resolved) {
            if parents {
                return Ok(());
            }
            return Err(format!("mkdir: {}: file exists", path));
        }
        if self.files.contains_key(&resolved) {
            return Err(format!("mkdir: {}: not a directory", path));
        }
        if !parents {
            let parent = parent_of(&resolved);
            if !self.dirs.contains(&parent) {
                return Err(format!("mkdir: {}: no such directory (use -p)", path));
            }
        } else {
            self.mkdir_parents(&resolved)?;
        }
        self.dirs.insert(resolved);
        Ok(())
    }

    fn mkdir_parents(&mut self, resolved: &str) -> Result<(), String> {
        let parent = parent_of(resolved);
        if self.dirs.insert(parent.clone()) && parent != "/" {
            // Recurse upward; caps are enforced by callers (write) or by
            // depth (paths are short), so this cannot run away.
            self.mkdir_parents(&parent)?;
        }
        Ok(())
    }

    /// List the direct children of `path`: directories first, then files,
    /// each alphabetically.
    pub fn list(&self, path: &str) -> Result<Vec<LsEntry>, String> {
        let resolved = Self::normalize(path, &self.cwd);
        if !self.dirs.contains(&resolved) {
            return Err(format!("ls: {}: no such directory", path));
        }
        let prefix = if resolved == "/" { "/".to_owned() } else { format!("{resolved}/") };
        let mut entries: Vec<LsEntry> = Vec::new();
        for dir in self.dirs.iter() {
            if dir != &resolved && dir.starts_with(&prefix) && !dir[prefix.len()..].contains('/') {
                entries.push(LsEntry { name: dir[prefix.len()..].to_owned(), is_dir: true, size: 0 });
            }
        }
        for (file, content) in self.files.iter() {
            if file.starts_with(&prefix) && !file[prefix.len()..].contains('/') {
                entries.push(LsEntry {
                    name: file[prefix.len()..].to_owned(),
                    is_dir: false,
                    size: content.len(),
                });
            }
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(entries)
    }

    // Introspection helpers kept for future limits UI / debugging.
    #[allow(dead_code)]
    pub fn total_bytes(&self) -> usize {
        self.files.values().map(String::len).sum()
    }

    #[allow(dead_code)]
    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }

    pub fn from_json(json: &str) -> Result<Self, String> {
        let vfs: Vfs = serde_json::from_str(json).map_err(|e| format!("vfs JSON invalid: {e}"))?;
        Ok(vfs)
    }
}

fn parent_of(path: &str) -> String {
    // `path` is always absolute and normalized (starts with `/`), so the
    // head of `rsplit_once('/')` either already starts with `/` or is empty
    // (the root's parent is the root).
    match path.rsplit_once('/') {
        Some((head, _)) if head.is_empty() => "/".to_owned(),
        Some((head, _)) => head.to_owned(),
        None => "/".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_collapses_dots_and_resolves_against_cwd() {
        assert_eq!(Vfs::normalize("a/b", "/x"), "/x/a/b");
        assert_eq!(Vfs::normalize("./a/../b", "/x"), "/x/b");
        assert_eq!(Vfs::normalize("/y/..", "/x"), "/");
        assert_eq!(Vfs::normalize("../../etc", "/x/y"), "/etc");
        assert_eq!(Vfs::normalize("a/", "/"), "/a");
        assert_eq!(Vfs::normalize("", "/x"), "/x");
    }

    #[test]
    fn write_read_and_auto_mkdir() {
        let mut vfs = Vfs::new();
        vfs.write("notes/todo.txt", "buy milk").unwrap();
        assert!(vfs.dirs.contains("/notes"));
        assert_eq!(vfs.read("notes/todo.txt").unwrap(), "buy milk");
        assert_eq!(vfs.read("/notes/todo.txt").unwrap(), "buy milk");
        assert!(vfs.exists("notes"));
        assert!(!vfs.exists("notes/nope"));
    }

    #[test]
    fn caps_enforced() {
        let mut vfs = Vfs::new();
        let big = "x".repeat(MAX_TOTAL_BYTES);
        assert!(vfs.write("big.txt", &big).is_ok());
        assert!(vfs.write("over.txt", "more").is_err(), "total cap must hold");
        let mut vfs2 = Vfs::new();
        for i in 0..MAX_FILES {
            assert!(vfs2.write(&format!("f{i}.txt"), "x").is_ok());
        }
        assert!(vfs2.write("overflow.txt", "x").is_err(), "file count cap must hold");
    }

    #[test]
    fn list_sorts_dirs_first_then_names() {
        let mut vfs = Vfs::new();
        vfs.write("b.txt", "b").unwrap();
        vfs.write("dir/a.txt", "a").unwrap();
        vfs.mkdir("adir", false).unwrap();
        let entries = vfs.list("/").unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["adir", "dir", "b.txt"]);
        assert!(entries[0].is_dir && !entries[2].is_dir);
    }

    #[test]
    fn cd_and_ls_errors() {
        let mut vfs = Vfs::new();
        assert!(vfs.set_cwd("/nowhere").is_err());
        vfs.mkdir("deep/er", true).unwrap();
        vfs.set_cwd("deep").unwrap();
        assert_eq!(vfs.cwd(), "/deep");
        vfs.set_cwd("..").unwrap();
        assert_eq!(vfs.cwd(), "/");
        assert!(vfs.list("/nope").is_err());
    }

    #[test]
    fn rm_file_and_recursive_dir() {
        let mut vfs = Vfs::new();
        vfs.write("keep/a.txt", "a").unwrap();
        vfs.write("keep/sub/b.txt", "b").unwrap();
        assert!(vfs.remove("keep", false).is_err(), "dir needs -r");
        vfs.remove("keep/a.txt", false).unwrap();
        assert!(!vfs.exists("keep/a.txt"));
        vfs.remove("keep", true).unwrap();
        assert!(!vfs.exists("keep"));
        assert!(!vfs.exists("keep/sub/b.txt"));
        assert!(vfs.remove("gone", false).is_err());
        assert!(vfs.remove("/", true).is_err(), "must not rm /");
    }

    #[test]
    fn mkdir_without_p_needs_existing_parent() {
        let mut vfs = Vfs::new();
        assert!(vfs.mkdir("x/y", false).is_err());
        vfs.mkdir("x", false).unwrap();
        vfs.mkdir("x/y", false).unwrap();
        assert!(vfs.mkdir("x", false).is_err(), "already exists");
        assert!(vfs.mkdir("x", true).is_ok(), "-p tolerates existing");
    }

    #[test]
    fn json_round_trips() {
        let mut vfs = Vfs::new();
        vfs.write("a/b.txt", "hello").unwrap();
        vfs.set_cwd("a").unwrap();
        let json = vfs.to_json();
        let back = Vfs::from_json(&json).unwrap();
        assert_eq!(back.cwd(), "/a");
        assert_eq!(back.read("b.txt").unwrap(), "hello");
        assert!(Vfs::from_json("not json").is_err());
    }
}