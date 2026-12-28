// ---------------------------------------------------------------------------
// Task spawner: keep every brush task on the thread that drives the session.
// ---------------------------------------------------------------------------

use std::io::ErrorKind as IoErrorKind;

use brush_core::Error;

/// brush's default spawner hands pipeline stages and substitutions to
/// tokio's *blocking pool* on native — threads where the thread-local
/// `VFS_SLOT` is not bound, so builtins there panic. This spawner keeps
/// every task on the one thread that runs the session instead, so builtins
/// always see the bound slots — and native tests exercise the same
/// threading model production uses.
///
/// How tasks reach that thread differs per platform (D-035): on wasm there
/// is no tokio runtime to hand them to, so `spawn_local` gives them to the
/// browser's event loop and a oneshot bridges the result back; on native,
/// `run_blocking`'s `block_on` provides the runtime context that
/// `tokio::spawn` needs.
#[derive(Clone, Default)]
pub(super) struct SessionTaskSpawner;

impl brush_core::extensions::TaskSpawner for SessionTaskSpawner {
    fn spawn<F>(&self, future: F) -> brush_core::tasks::TaskHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        #[cfg(target_arch = "wasm32")]
        {
            // The browser event loop drives the task; the oneshot receiver is
            // Send + Sync (its value is Send), which is the contract
            // `TaskHandle::from_future` requires. A dropped sender means the
            // task was cancelled (page teardown); brush sees that as an error.
            let (tx, rx) = tokio::sync::oneshot::channel();
            wasm_bindgen_futures::spawn_local(async move {
                let _ = tx.send(future.await);
            });
            return brush_core::tasks::TaskHandle::from_future(async move {
                rx.await.map_err(|_| {
                    Error::from(std::io::Error::new(IoErrorKind::Other, "task cancelled"))
                })
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            use futures::FutureExt as _;
            return brush_core::tasks::TaskHandle::from_future(tokio::spawn(future).map(|r| {
                r.map_err(|e| Error::from(std::io::Error::new(IoErrorKind::Other, e)))
            }));
        }
    }

    fn spawn_blocking<F>(
        &self,
        future: F,
    ) -> impl std::future::Future<Output = brush_core::tasks::TaskHandle<F::Output>> + Send + use<F>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + Sync + 'static,
    {
        // Same as brush's wasm layer: with no other threads to run it on,
        // the handle is yielded once the task has finished.
        use futures::FutureExt as _;
        self.spawn(future)
            .map(|result| brush_core::tasks::TaskHandle::from_future(std::future::ready(result)))
    }
}

/// The shell extensions this crate builds brushes with: everything
/// default except the task spawner above.
pub(super) type SessionExtensions = brush_core::extensions::ShellExtensionsImpl<
    brush_core::extensions::DefaultErrorFormatter,
    brush_core::extensions::DefaultProcessLauncher,
    SessionTaskSpawner,
>;
