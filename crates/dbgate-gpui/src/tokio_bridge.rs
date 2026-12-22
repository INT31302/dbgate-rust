use anyhow::{Context as _, Result};
use gpui::{App, Global, Task};
use std::future::Future;
use std::sync::Arc;
use tokio::runtime::{Builder, Handle, Runtime};

/// Bridges GPUI's foreground/smol executor with a dedicated multi-threaded Tokio runtime.
///
/// `dbgate-core` relies on Tokio (`tokio-postgres`, `redis::aio`, `russh`, `tokio::time`).
/// Registering a single shared runtime as a GPUI global lets any UI view run Tokio futures
/// off the main UI thread and receive typed results back on GPUI's async task executor
/// without blocking frames or requiring a third-party `gpui-tokio` crate tied to a single
/// GPUI minor release.
#[derive(Clone)]
pub struct TokioBridge {
    runtime: Arc<Runtime>,
}

impl Global for TokioBridge {}

impl TokioBridge {
    /// Initializes and registers the shared Tokio runtime in GPUI globals.
    pub fn init(cx: &mut App) {
        if cx.has_global::<Self>() {
            return;
        }
        let runtime = Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("dbgate-tokio")
            .enable_all()
            .build()
            .expect("failed to initialize Tokio runtime for DbGate GPUI");
        cx.set_global(Self {
            runtime: Arc::new(runtime),
        });
    }

    pub fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    pub fn handle(&self) -> Handle {
        self.runtime.handle().clone()
    }

    /// Spawns a Tokio future onto the background Tokio thread pool and returns a GPUI `Task`
    /// that resolves when the Tokio future finishes. Dropping the returned GPUI `Task` aborts
    /// the underlying Tokio task.
    pub fn spawn<T, F>(cx: &App, fut: F) -> Task<Result<T>>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let handle = Self::global(cx).handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let join_handle = handle.spawn(async move {
            let result = fut.await;
            let _ = tx.send(result);
        });

        cx.background_executor().spawn(async move {
            struct AbortOnDrop(tokio::task::JoinHandle<()>);
            impl Drop for AbortOnDrop {
                fn drop(&mut self) {
                    self.0.abort();
                }
            }
            let guard = AbortOnDrop(join_handle);
            let output = rx
                .await
                .context("Tokio background task cancelled before delivering result")?;
            std::mem::forget(guard);
            output
        })
    }
}
