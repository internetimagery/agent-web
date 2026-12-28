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
//!
//! `/tmp` is the exception (D-033): session scratch memory. Everything
//! under it lives in separate in-memory stores that are skipped by
//! serialization — never persisted, always gone on reload — with their own
//! (much larger) caps. `/tmp` itself always exists, like on Linux.
//!
//! Error strings are prefixed with the command that surfaced them (`cat:`,
//! `rm:`, `ls:`, `grep:`, ...). The VFS exists solely to serve the shell
//! (D-033), so this is user-facing attribution — what a real shell prints —
//! not a layering leak. `read`'s `cat:` prefix is the one shared prefix:
//! `source` and `run_js` read files through it too.
//!
//! `write`/`remove`/`mkdir` branch on the two stores (persistent vs `/tmp`)
//! explicitly rather than through a unified `Store` abstraction: the stores
//! differ in real ways (the dirty flag is persistent-only, `/tmp`'s parent
//! check excludes the implicit `/tmp`, the limit-error wording differs), and
//! nesting `files`/`dirs` in a struct would change the serialized layout and
//! break existing localStorage blobs. The shared *logic* — cap arithmetic and
//! recursive removal — lives once in `check_caps`/`remove_tree`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

pub const MAX_FILES: usize = 64;
pub const MAX_TOTAL_BYTES: usize = 512 * 1024;
/// File cap for the ephemeral `/tmp` store (D-033). Scratch space, not
/// storage: generous, but a runaway agent must not OOM the tab.
pub const EPHEMERAL_MAX_FILES: usize = 1024;
/// Total-content cap for `/tmp` (D-033). In-memory only, so this is RAM —
/// the browser's own memory is the real ceiling.
pub const EPHEMERAL_MAX_BYTES: usize = 256 * 1024 * 1024;

/// One entry in an `ls` listing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LsEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: usize,
}

/// The whole filesystem: files, directories, and the current directory.
///
/// `/tmp` is special (D-033): its files and directories live in the
/// `tmp_files`/`tmp_dirs` stores, which are skipped by serialization —
/// session memory, never persisted. `/tmp` itself is implicit (always
/// exists, never stored), so a `Default`/deserialized VFS still has it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Vfs {
    files: BTreeMap<String, String>,
    dirs: BTreeSet<String>,
    cwd: String,
    #[serde(skip)]
    tmp_files: BTreeMap<String, String>,
    #[serde(skip)]
    tmp_dirs: BTreeSet<String>,
    /// Set by mutations to the *persistent* stores (files/dirs/cwd);
    /// cleared by [`Vfs::clear_dirty`] after a successful save, so the
    /// shell never rewrites an unchanged blob. `/tmp` mutations do not
    /// set it — those stores are skipped by serialization anyway.
    #[serde(skip)]
    dirty: bool,
}

impl Vfs {
    pub fn new() -> Self {
        let mut dirs = BTreeSet::new();
        dirs.insert("/".to_owned());
        Self { files: BTreeMap::new(), dirs, cwd: "/".to_owned(), ..Default::default() }
    }

    /// Whether a normalized absolute path is `/tmp` or lives under it.
    fn is_tmp(resolved: &str) -> bool {
        resolved == "/tmp" || resolved.starts_with("/tmp/")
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

    /// Whether `path` resolves to a directory (persistent or `/tmp`).
    pub fn is_dir(&self, path: &str) -> bool {
        let resolved = Self::normalize(path, &self.cwd);
        self.is_dir_resolved(&resolved)
    }

    /// Whether an already-resolved absolute path is a directory. `/tmp`
    /// itself is implicit; other `/tmp` paths live in `tmp_dirs`, and
    /// everything else in `dirs` (D-033). The single home for the
    /// persistent-vs-ephemeral directory check that `is_dir`, `set_cwd`,
    /// `list`, and `files_recursive` all need.
    fn is_dir_resolved(&self, resolved: &str) -> bool {
        if Self::is_tmp(resolved) {
            resolved == "/tmp" || self.tmp_dirs.contains(resolved)
        } else {
            self.dirs.contains(resolved)
        }
    }

    /// Change the working directory. The target must exist and be a dir.
    pub fn set_cwd(&mut self, path: &str) -> Result<(), String> {
        let resolved = Self::normalize(path, &self.cwd);
        if !self.is_dir_resolved(&resolved) {
            return Err(format!("cd: {}: no such directory", path));
        }
        self.cwd = resolved;
        self.dirty = true;
        Ok(())
    }

    /// Whether `path` exists (file or directory). Used by host tests and by
    /// `VfsStream::open` for the noclobber `CreateNew` hint (D-029).
    pub fn exists(&self, path: &str) -> bool {
        let resolved = Self::normalize(path, &self.cwd);
        if Self::is_tmp(&resolved) {
            return resolved == "/tmp"
                || self.tmp_files.contains_key(&resolved)
                || self.tmp_dirs.contains(&resolved);
        }
        self.files.contains_key(&resolved) || self.dirs.contains(&resolved)
    }

    pub fn read(&self, path: &str) -> Result<String, String> {
        let resolved = Self::normalize(path, &self.cwd);
        let store = if Self::is_tmp(&resolved) { &self.tmp_files } else { &self.files };
        store.get(&resolved).cloned().ok_or_else(|| format!("cat: {}: no such file", path))
    }

    /// Write `content` to `path`, creating parent directories as needed.
    pub fn write(&mut self, path: &str, content: &str) -> Result<(), String> {
        let resolved = Self::normalize(path, &self.cwd);
        if resolved == "/" {
            return Err("write: / is a directory".to_owned());
        }
        if resolved == "/tmp" {
            return Err("write: /tmp is a directory".to_owned());
        }
        let size = content.len();
        if Self::is_tmp(&resolved) {
            check_caps(&self.tmp_files, &resolved, size, EPHEMERAL_MAX_FILES, EPHEMERAL_MAX_BYTES)
                .map_err(|breach| match breach {
                    CapBreach::Files => format!("write: /tmp file limit reached ({EPHEMERAL_MAX_FILES} files)"),
                    CapBreach::Bytes => format!("write: /tmp limit reached ({EPHEMERAL_MAX_BYTES} bytes total)"),
                })?;
            self.tmp_mkdir_parents(&resolved);
            self.tmp_files.insert(resolved, content.to_owned());
            return Ok(());
        }
        check_caps(&self.files, &resolved, size, MAX_FILES, MAX_TOTAL_BYTES).map_err(|breach| {
            match breach {
                CapBreach::Files => format!("write: file limit reached ({MAX_FILES} files)"),
                CapBreach::Bytes => format!("write: storage limit reached ({MAX_TOTAL_BYTES} bytes total)"),
            }
        })?;
        self.mkdir_parents(&resolved)?;
        self.files.insert(resolved, content.to_owned());
        self.dirty = true;
        Ok(())
    }

    /// Remove a file, or a directory (recursively with `recursive`).
    pub fn remove(&mut self, path: &str, recursive: bool) -> Result<(), String> {
        let resolved = Self::normalize(path, &self.cwd);
        if resolved == "/" {
            return Err("rm: refusing to remove /".to_owned());
        }
        if resolved == "/tmp" {
            return Err("rm: refusing to remove /tmp".to_owned());
        }
        if Self::is_tmp(&resolved) {
            if self.tmp_files.remove(&resolved).is_some() {
                return Ok(());
            }
            if self.tmp_dirs.contains(&resolved) {
                if !recursive {
                    return Err(format!("rm: {}: is a directory (use -r)", path));
                }
                remove_tree(&mut self.tmp_files, &mut self.tmp_dirs, &resolved);
                return Ok(());
            }
            return Err(format!("rm: {}: no such file or directory", path));
        }
        if self.files.remove(&resolved).is_some() {
            self.dirty = true;
            return Ok(());
        }
        if self.dirs.contains(&resolved) {
            if !recursive {
                return Err(format!("rm: {}: is a directory (use -r)", path));
            }
            remove_tree(&mut self.files, &mut self.dirs, &resolved);
            self.dirty = true;
            return Ok(());
        }
        Err(format!("rm: {}: no such file or directory", path))
    }

    /// Create a directory; with `parents`, create missing ancestors too.
    pub fn mkdir(&mut self, path: &str, parents: bool) -> Result<(), String> {
        let resolved = Self::normalize(path, &self.cwd);
        if resolved == "/" || resolved == "/tmp" {
            return Ok(());
        }
        if Self::is_tmp(&resolved) {
            if self.tmp_dirs.contains(&resolved) {
                return if parents {
                    Ok(())
                } else {
                    Err(format!("mkdir: {}: file exists", path))
                };
            }
            if self.tmp_files.contains_key(&resolved) {
                return Err(format!("mkdir: {}: not a directory", path));
            }
            if !parents {
                let parent = parent_of(&resolved);
                if parent != "/tmp" && !self.tmp_dirs.contains(&parent) {
                    return Err(format!("mkdir: {}: no such directory (use -p)", path));
                }
            }
            self.tmp_mkdir_parents(&resolved);
            self.tmp_dirs.insert(resolved);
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
        self.dirty = true;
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

    /// Like `mkdir_parents`, but for paths under `/tmp` (D-033): ancestors
    /// land in `tmp_dirs`, and `/tmp` itself is implicit.
    fn tmp_mkdir_parents(&mut self, resolved: &str) {
        let mut parent = parent_of(resolved);
        while parent != "/tmp" && parent != "/" {
            self.tmp_dirs.insert(parent.clone());
            parent = parent_of(&parent);
        }
    }

    /// List the direct children of `path`: directories first, then files,
    /// each alphabetically. `/` merges in the ephemeral `/tmp` (D-033).
    pub fn list(&self, path: &str) -> Result<Vec<LsEntry>, String> {
        let resolved = Self::normalize(path, &self.cwd);
        let is_dir = self.is_dir_resolved(&resolved);
        if !is_dir {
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
        // The ephemeral tree (D-033): `/tmp` shows up under `/` even when
        // empty; under `/tmp`, list its tmp_dirs/tmp_files.
        if resolved == "/" {
            entries.push(LsEntry { name: "tmp".to_owned(), is_dir: true, size: 0 });
        } else if Self::is_tmp(&resolved) {
            for dir in self.tmp_dirs.iter() {
                if dir != &resolved && dir.starts_with(&prefix) && !dir[prefix.len()..].contains('/') {
                    entries.push(LsEntry { name: dir[prefix.len()..].to_owned(), is_dir: true, size: 0 });
                }
            }
            for (file, content) in self.tmp_files.iter() {
                if file.starts_with(&prefix) && !file[prefix.len()..].contains('/') {
                    entries.push(LsEntry {
                        name: file[prefix.len()..].to_owned(),
                        is_dir: false,
                        size: content.len(),
                    });
                }
            }
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(entries)
    }

    /// Every file under `path` (recursive), as `(absolute path, content)`,
    /// sorted by path. Merges the ephemeral `/tmp` tree when the target is
    /// `/` or under `/tmp` (D-033) — `grep -r /` sees scratch files too.
    pub fn files_recursive(&self, path: &str) -> Result<Vec<(String, String)>, String> {
        let resolved = Self::normalize(path, &self.cwd);
        let is_dir = self.is_dir_resolved(&resolved);
        if !is_dir {
            return Err(format!("grep: {}: no such directory", path));
        }
        let prefix = if resolved == "/" { "/".to_owned() } else { format!("{resolved}/") };
        let mut out: Vec<(String, String)> = Vec::new();
        for (file, content) in self.files.iter() {
            if file.starts_with(&prefix) {
                out.push((file.clone(), content.clone()));
            }
        }
        if resolved == "/" || Self::is_tmp(&resolved) {
            for (file, content) in self.tmp_files.iter() {
                if file.starts_with(&prefix) {
                    out.push((file.clone(), content.clone()));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    /// Whether the persistent stores changed since the last save.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Clear the dirty flag — called by the host after a save landed.
    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// Serialize the persistent stores to a JSON blob.
    ///
    /// `Vfs` holds only plain data (strings, sets, maps of strings), so
    /// serialization cannot fail; the `{}` fallback exists only to keep
    /// this infallible for callers. If it ever did fire, the stored blob
    /// would be replaced by an empty VFS — revisit this line before
    /// adding any field that can fail to serialize.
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

/// Which cap a pending write would exceed. The persistent and `/tmp` stores
/// word their limit errors differently (storage vs scratch), so `write` maps
/// this to the exact message at the call site — the cap *arithmetic* lives
/// here, once, instead of duplicated per store.
enum CapBreach {
    Files,
    Bytes,
}

/// Whether writing `size` bytes at `resolved` fits within `files`' file-count
/// and total-byte caps. Overwriting an existing file only re-checks the byte
/// cap (the file count does not grow); a new file checks both.
fn check_caps(
    files: &BTreeMap<String, String>,
    resolved: &str,
    size: usize,
    max_files: usize,
    max_bytes: usize,
) -> Result<(), CapBreach> {
    let existing = files.get(resolved).map(String::len).unwrap_or(0);
    let total: usize = files.values().map(String::len).sum();
    if files.contains_key(resolved) {
        if total - existing + size > max_bytes {
            return Err(CapBreach::Bytes);
        }
    } else {
        if files.len() >= max_files {
            return Err(CapBreach::Files);
        }
        if total + size > max_bytes {
            return Err(CapBreach::Bytes);
        }
    }
    Ok(())
}

/// Remove the directory `resolved` and everything under it from `files`/`dirs`.
/// `resolved` must already be a directory present in `dirs`. The doomed keys
/// are collected first (a `BTreeMap`/`BTreeSet` cannot be mutated while it is
/// being iterated), then removed. Shared by `remove`'s persistent and `/tmp`
/// branches, which are otherwise identical.
fn remove_tree(files: &mut BTreeMap<String, String>, dirs: &mut BTreeSet<String>, resolved: &str) {
    let prefix = format!("{resolved}/");
    let doomed_files: Vec<String> = files.keys().filter(|f| f.starts_with(&prefix)).cloned().collect();
    let doomed_dirs: Vec<String> = dirs.iter().filter(|d| d.starts_with(&prefix)).cloned().collect();
    for f in doomed_files {
        files.remove(&f);
    }
    for d in doomed_dirs {
        dirs.remove(&d);
    }
    dirs.remove(resolved);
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
        // `/tmp` is always listed at the root (D-033), even when empty.
        assert_eq!(names, vec!["adir", "dir", "tmp", "b.txt"]);
        assert!(entries[0].is_dir && !entries[3].is_dir);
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

    #[test]
    fn tmp_works_like_a_directory() {
        let mut vfs = Vfs::new();
        // /tmp exists from the start, like on Linux.
        assert!(vfs.exists("/tmp"));
        vfs.set_cwd("/tmp").unwrap();
        vfs.write("scratch.txt", "data").unwrap();
        assert_eq!(vfs.read("scratch.txt").unwrap(), "data");
        vfs.mkdir("deep/er", true).unwrap();
        assert!(vfs.exists("/tmp/deep/er"));
        // Listing merges: / shows tmp, /tmp shows its children.
        let root = vfs.list("/").unwrap();
        assert!(root.iter().any(|e| e.name == "tmp" && e.is_dir));
        let tmp = vfs.list("/tmp").unwrap();
        let names: Vec<&str> = tmp.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["deep", "scratch.txt"]);
        // rm routes too; /tmp itself is protected.
        vfs.remove("scratch.txt", false).unwrap();
        assert!(!vfs.exists("/tmp/scratch.txt"));
        assert!(vfs.remove("/tmp", true).is_err());
        vfs.remove("deep", true).unwrap();
        assert!(!vfs.exists("/tmp/deep"));
    }

    #[test]
    fn tmp_is_never_serialized() {
        let mut vfs = Vfs::new();
        vfs.write("/tmp/secret.txt", "gone on reload").unwrap();
        vfs.write("kept.txt", "persists").unwrap();
        let json = vfs.to_json();
        assert!(!json.contains("secret"), "tmp content must not hit the blob: {json}");
        let back = Vfs::from_json(&json).unwrap();
        assert!(!back.exists("/tmp/secret.txt"), "tmp must be empty after reload");
        assert_eq!(back.read("kept.txt").unwrap(), "persists");
        // cwd pointing into /tmp survives (it's just a string), and the
        // directory still exists implicitly.
        assert!(back.exists("/tmp"));
    }

    #[test]
    fn tmp_caps_are_separate_from_persistent_caps() {
        let mut vfs = Vfs::new();
        // Fill the persistent store to its file cap...
        for i in 0..MAX_FILES {
            vfs.write(&format!("f{i}.txt"), "x").unwrap();
        }
        assert!(vfs.write("overflow.txt", "x").is_err());
        // ...but /tmp has its own, larger budget.
        vfs.write("/tmp/big.txt", &"x".repeat(1024)).unwrap();
        assert!(vfs.exists("/tmp/big.txt"));
    }
}