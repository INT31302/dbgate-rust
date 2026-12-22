use dbgate_core::CommandError;
use gpui::{App, Global, Task};
use std::future::Future;
use std::sync::Arc;
use tokio::runtime::{Builder, Handle, Runtime};

/// Bridges GPUI's foreground/smol executor with a dedicated multi-threaded Tokio runtime.
///
/// `dbgate-core` relies on Tokio (`tokio-postgres`, `redis::aio`, `russh`, `tokio::time`).
/// Registering a single shared runtime as a GPUI global lets any UI view run Tokio futures
/// off the main UI thread and receive typed `CommandError` results back on GPUI's async
/// task executor without blocking frames.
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

    /// Spawns a Tokio future returning `Result<T, CommandError>` onto the shared Tokio thread
    /// pool and delivers the typed result back onto GPUI's executor. Dropping the returned GPUI
    /// `Task` aborts the underlying Tokio task.
    pub fn spawn<T, F>(cx: &App, fut: F) -> Task<Result<T, CommandError>>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, CommandError>> + Send + 'static,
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
            let output = rx.await.map_err(|_| {
                CommandError::connection_closed(
                    None,
                    "백그라운드 작업이 결과를 전달하기 전에 취소되었습니다.",
                )
            })?;
            std::mem::forget(guard);
            output
        })
    }

    /// Spawns an infallible Tokio future (e.g., native file dialog picker) onto the shared
    /// Tokio runtime.
    pub fn spawn_value<T, F>(cx: &App, fut: F) -> Task<Option<T>>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        let handle = Self::global(cx).handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let join_handle = handle.spawn(async move {
            let value = fut.await;
            let _ = tx.send(value);
        });

        cx.background_executor().spawn(async move {
            struct AbortOnDrop(tokio::task::JoinHandle<()>);
            impl Drop for AbortOnDrop {
                fn drop(&mut self) {
                    self.0.abort();
                }
            }
            let guard = AbortOnDrop(join_handle);
            let output = rx.await.ok();
            std::mem::forget(guard);
            output
        })
    }
}
