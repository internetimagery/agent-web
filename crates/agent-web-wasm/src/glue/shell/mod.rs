//! The brush shell session (D-027): brush-core embedded in the wasm,
//! driving the [`Vfs`], plus the `shell` tool that exposes it to the model.
//!
//! brush-core 0.6 ships an *empty* builtins registry (the standard commands
//! live in the separate `brush-builtins` crate, which we do not use), so
//! every command here is a small custom builtin over the VFS. File
//! redirection (`>`, `>>`, `<`) works over the VFS too: the vendored
//! brush-core exposes an embedder hook at `Shell::open_file` (D-029, see
//! `vendor/brush-core/PATCH.md`), and [`VfsStream`] serves it.
//!
//! Plumbing:
//! - The shell is event-loop driven (D-035): `ShellSession::run` is an
//!   async future the caller awaits — on wasm from a `spawn_local` task
//!   the browser event loop drives, on native from `run_blocking`'s
//!   `block_on`. Nothing parks a thread while a command waits on the user,
//!   which is what makes the `run_js` builtin's approval dialog possible
//!   (a builtin that blocks the thread can never see the click that
//!   answers it).
//! - Output is captured by swapping the shell's stdout/stderr file
//!   descriptors for in-memory `Stream`s before each command.
//! - Builtins reach the VFS (and the host page) through thread-local slots:
//!   brush's builtin state (`BuiltinStates`) cannot be pre-seeded from
//!   outside, and `Registration::of` is const, so a slot is the only seam.
//!   One shell per thread is the design; the busy guard keeps commands from
//!   nesting, and its `Drop` clears the slots even if the future is
//!   cancelled mid-command.

mod builtins;
mod session;
mod spawner;
mod streams;
mod tools;

#[cfg(test)]
mod tests;

// Re-exported so every `glue::shell::X` path resolves exactly as it did
// before the split (public API unchanged). `glue` is a private module, so
// rustc's unused_imports lint flags re-exports that nothing in the crate
// names through this path; the allows keep them warning-free without
// dropping them.
#[allow(unused_imports)]
pub use builtins::{
    Cat, Cd, Echo, False, Grep, Help, Ls, Mkdir, PageAccess, Pwd, Rm, RunJs, Source, True, Write,
};
#[allow(unused_imports)]
pub use session::{ShellOutput, ShellSession};
#[allow(unused_imports)]
pub use streams::{CaptureStream, VfsStream};
pub use tools::ShellTools;

use std::cell::RefCell;
use std::io::ErrorKind as IoErrorKind;
use std::sync::{Arc, Mutex};

use brush_core::Error;

use crate::glue::vfs::Vfs;

// ---------------------------------------------------------------------------
// The VFS slot: builtins find the session's filesystem here.
// ---------------------------------------------------------------------------

thread_local! {
    static VFS_SLOT: RefCell<Option<Arc<Mutex<Vfs>>>> = RefCell::new(None);
}

/// Run `f` against the VFS bound to this thread by [`ShellSession::run`].
fn with_vfs<R>(f: impl FnOnce(&mut Vfs) -> R) -> R {
    VFS_SLOT.with(|slot| {
        let vfs = slot
            .borrow()
            .clone()
            .expect("VFS slot not bound: builtins must run inside ShellSession::run");
        let mut guard = vfs.lock().unwrap();
        f(&mut guard)
    })
}

fn set_vfs_slot(vfs: &Arc<Mutex<Vfs>>) {
    VFS_SLOT.with(|slot| *slot.borrow_mut() = Some(vfs.clone()));
}

fn clear_vfs_slot() {
    VFS_SLOT.with(|slot| *slot.borrow_mut() = None);
}

fn io_err(message: impl Into<String>) -> Error {
    // brush's `Error` converts from any `ErrorKind: From<T>`, and
    // `ErrorKind::IoError` takes an `io::Error` — so this is the builtin
    // error type: `BuiltinError` is implemented for `Error` (error.rs:346),
    // and `?` on io errors converts through the same blanket `From`.
    Error::from(std::io::Error::new(IoErrorKind::Other, message.into()))
}

// ---------------------------------------------------------------------------
// The page slot: the `run_js` builtin reaches the host page through here.
// ---------------------------------------------------------------------------

thread_local! {
    /// Bound for the duration of a command by [`ShellSession::run`], like
    /// [`VFS_SLOT`]; cleared by the run guard even on cancellation.
    static PAGE_SLOT: RefCell<Option<PageAccess>> = RefCell::new(None);
}

fn set_page_slot(page: &PageAccess) {
    PAGE_SLOT.with(|slot| *slot.borrow_mut() = Some(page.clone()));
}

fn clear_page_slot() {
    PAGE_SLOT.with(|slot| *slot.borrow_mut() = None);
}
