// ---------------------------------------------------------------------------
// Output capture: an in-memory brush `Stream`.
// ---------------------------------------------------------------------------

use std::io::{ErrorKind as IoErrorKind, Write as IoWrite};
use std::sync::{Arc, Mutex};

use brush_core::openfiles::Stream;
use brush_core::OpenHint;

// Only the unix-only `Stream` trait items below use brush's `Error`; on
// wasm32 (no cfg(unix)) the import would be unused.
#[cfg(unix)]
use brush_core::Error;

use crate::glue::vfs::Vfs;

/// A brush [`Stream`] that collects everything written to it. Cloning shares
/// the same buffer (that is what `clone_box` is for).
#[derive(Clone, Default)]
pub struct CaptureStream(Arc<Mutex<Vec<u8>>>);

impl CaptureStream {
    pub fn new() -> Self {
        Self::default()
    }

    /// The captured bytes as UTF-8, lossy on invalid sequences.
    pub fn contents(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl IoWrite for CaptureStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl std::io::Read for CaptureStream {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Ok(0) // EOF: nothing ever reads from the captured streams
    }
}

impl Stream for CaptureStream {
    fn clone_box(&self) -> Box<dyn Stream> {
        Box::new(self.clone())
    }

    // unix-only trait items (cfg(unix) in brush): a capture stream has no
    // file descriptor to hand out.
    #[cfg(unix)]
    fn try_clone_to_owned(&self) -> Result<std::os::fd::OwnedFd, Error> {
        Err(Error::from(std::io::Error::new(
            IoErrorKind::Unsupported,
            "capture stream has no file descriptor",
        )))
    }

    #[cfg(unix)]
    fn try_borrow_as_fd(&self) -> Result<std::os::fd::BorrowedFd<'_>, Error> {
        Err(Error::from(std::io::Error::new(
            IoErrorKind::Unsupported,
            "capture stream has no file descriptor",
        )))
    }
}

// ---------------------------------------------------------------------------
// VfsStream: an in-memory brush `Stream` backed by the VFS (D-029).
// ---------------------------------------------------------------------------

/// What a [`VfsStream`] does. A read stream snapshots the file's bytes at
/// open; a write stream accumulates bytes and writes them through to the
/// VFS on every `write` call (prefix = existing content for `>>`, or the
/// truncation-on-first-write behavior for `>` — the VFS has no truncate
/// primitive, so truncation happens with the first write instead of at
/// open; the observable behavior is the same for every command we run).
#[derive(Clone)]
enum VfsStreamState {
    Read { data: Vec<u8>, pos: usize },
    Write { written: Vec<u8>, prefix: Option<String> },
}

/// Serves one brush file open (redirection, sourcing, history) from the
/// session's [`Vfs`] via the vendored `Shell::open_file` hook (D-029, see
/// `vendor/brush-core/PATCH.md` patch #5).
#[derive(Clone)]
pub struct VfsStream {
    vfs: Arc<Mutex<Vfs>>,
    path: String,
    inner: Arc<Mutex<VfsStreamState>>,
}

impl VfsStream {
    /// Open `path` (raw, as brush gave it to us) per `hint`. `Vfs::read` /
    /// `write` / `exists` resolve against the VFS's *own* cwd, so raw paths
    /// give redirection cwd fidelity (`cd /tmp; echo x > f` → `/tmp/f`).
    pub fn open(
        vfs: Arc<Mutex<Vfs>>,
        path: &str,
        hint: OpenHint,
    ) -> Result<Self, std::io::Error> {
        let state = match hint {
            OpenHint::Read => {
                let data = vfs
                    .lock()
                    .map_err(|_| poisoned())?
                    .read(path)
                    .map_err(|_| not_found(path))?
                    .into_bytes();
                VfsStreamState::Read { data, pos: 0 }
            }
            OpenHint::Append => {
                // `>>` keeps existing content; a missing file starts empty.
                let prefix = vfs.lock().map_err(|_| poisoned())?.read(path).ok();
                VfsStreamState::Write { written: Vec::new(), prefix }
            }
            OpenHint::Write | OpenHint::CreateNew => {
                if hint == OpenHint::CreateNew
                    && vfs.lock().map_err(|_| poisoned())?.exists(path)
                {
                    return Err(std::io::Error::new(
                        IoErrorKind::AlreadyExists,
                        format!("{path}: file exists"),
                    ));
                }
                VfsStreamState::Write { written: Vec::new(), prefix: None }
            }
        };
        Ok(Self { vfs, path: path.to_owned(), inner: Arc::new(Mutex::new(state)) })
    }
}

fn poisoned() -> std::io::Error {
    std::io::Error::new(IoErrorKind::Other, "vfs lock poisoned")
}

fn not_found(path: &str) -> std::io::Error {
    std::io::Error::new(IoErrorKind::NotFound, format!("{path}: no such file or directory"))
}

impl IoWrite for VfsStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let (prefix, written) = {
            let mut state = self.inner.lock().map_err(|_| poisoned())?;
            match &mut *state {
                VfsStreamState::Write { written, prefix } => {
                    written.extend_from_slice(buf);
                    (prefix.take().unwrap_or_default(), std::mem::take(written))
                }
                VfsStreamState::Read { .. } => {
                    return Err(std::io::Error::new(
                        IoErrorKind::Unsupported,
                        "vfs stream opened for reading",
                    ));
                }
            }
        };
        // The inner lock is dropped here, *before* the VFS lock is taken —
        // builtins release the VFS lock before writing stdout, and this
        // write-through path must not hold both at once (deadlock).
        let mut content = prefix;
        content.push_str(&String::from_utf8_lossy(&written));
        let mut vfs = self.vfs.lock().map_err(|_| poisoned())?;
        vfs.write(&self.path, &content)
            .map_err(|e| std::io::Error::new(IoErrorKind::Other, e))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(()) // every write already went through to the VFS
    }
}

impl std::io::Read for VfsStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut state = self.inner.lock().map_err(|_| poisoned())?;
        match &mut *state {
            VfsStreamState::Read { data, pos } => {
                let n = std::cmp::min(buf.len(), data.len() - *pos);
                buf[..n].copy_from_slice(&data[*pos..*pos + n]);
                *pos += n;
                Ok(n)
            }
            VfsStreamState::Write { .. } => Err(std::io::Error::new(
                IoErrorKind::Unsupported,
                "vfs stream opened for writing",
            )),
        }
    }
}

impl Stream for VfsStream {
    fn clone_box(&self) -> Box<dyn Stream> {
        Box::new(self.clone())
    }

    // unix-only trait items (cfg(unix) in brush): a VFS stream has no file
    // descriptor to hand out (CaptureStream pattern).
    #[cfg(unix)]
    fn try_clone_to_owned(&self) -> Result<std::os::fd::OwnedFd, Error> {
        Err(Error::from(std::io::Error::new(
            IoErrorKind::Unsupported,
            "vfs stream has no file descriptor",
        )))
    }

    #[cfg(unix)]
    fn try_borrow_as_fd(&self) -> Result<std::os::fd::BorrowedFd<'_>, Error> {
        Err(Error::from(std::io::Error::new(
            IoErrorKind::Unsupported,
            "vfs stream has no file descriptor",
        )))
    }
}
