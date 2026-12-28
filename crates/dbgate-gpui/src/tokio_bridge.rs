use dbgate_core::CommandError;
use gpui::{App, Global, Task};
use std::future::Future;
use std::sync::Arc;
use tokio::runtime::{Builder, Handle, Runtime};

#[derive(Clone)]
pub struct TokioBridge {
    runtime: Arc<Runtime>,
}

impl Global for TokioBridge {}

struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);

impl AbortOnDrop {
    fn new(handle: tokio::task::JoinHandle<()>) -> Self {
        Self(Some(handle))
    }

    fn disarm(&mut self) {
        let _ = self.0.take();
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

impl TokioBridge {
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

        let mut guard = AbortOnDrop::new(join_handle);
        cx.background_executor().spawn(async move {
            let output = rx.await.map_err(|_| {
                CommandError::connection_closed(
                    None,
                    "백그라운드 작업이 결과를 전달하기 전에 취소되었습니다.",
                )
            })?;
            guard.disarm();
            output
        })
    }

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

        let mut guard = AbortOnDrop::new(join_handle);
        cx.background_executor().spawn(async move {
            let output = rx.await.ok();
            guard.disarm();
            output
        })
    }
}

#[cfg(test)]
mod tests {
    use super::AbortOnDrop;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[tokio::test]
    async fn abort_on_drop_disarms_cleanly_and_aborts_when_dropped_early() {
        let completed = Arc::new(AtomicBool::new(false));
        let completed_bg = completed.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            completed_bg.store(true, Ordering::SeqCst);
            let _ = tx.send(());
        });
        let mut guard = AbortOnDrop::new(handle);
        rx.await.unwrap();
        guard.disarm();
        drop(guard);
        assert!(completed.load(Ordering::SeqCst));

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (aborted_tx, aborted_rx) = tokio::sync::oneshot::channel();
        let handle2 = tokio::spawn(async move {
            struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);
            impl Drop for DropSignal {
                fn drop(&mut self) {
                    if let Some(tx) = self.0.take() {
                        let _ = tx.send(());
                    }
                }
            }
            let _signal = DropSignal(Some(aborted_tx));
            let _ = started_tx.send(());
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let guard2 = AbortOnDrop::new(handle2);
        started_rx.await.unwrap();
        drop(guard2);
        tokio::time::timeout(Duration::from_secs(2), aborted_rx)
            .await
            .expect("dropping armed guard must abort underlying Tokio task")
            .unwrap();
    }

    #[gpui::test]
    async fn tokio_bridge_spawn_and_spawn_value_deliver_results_and_abort_on_drop(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::TokioBridge;
        use dbgate_core::CommandError;

        cx.executor().allow_parking();
        cx.update(TokioBridge::init);
        cx.update(TokioBridge::init);

        let ok_task = cx.update(|cx| TokioBridge::spawn(cx, async { Ok::<_, CommandError>(42usize) }));
        let err_task = cx.update(|cx| {
            TokioBridge::spawn(cx, async {
                Err::<usize, _>(CommandError::validation("bad input", false))
            })
        });
        let val_task = cx.update(|cx| TokioBridge::spawn_value(cx, async { "ready".to_owned() }));
        let panic_task = cx.update(|cx| {
            TokioBridge::spawn_value(cx, async {
                panic!("simulated background panic");
            })
        });

        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let (aborted_tx, aborted_rx) = tokio::sync::oneshot::channel::<()>();
        let dropped_task = cx.update(|cx| {
            TokioBridge::spawn(cx, async move {
                struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);
                impl Drop for DropSignal {
                    fn drop(&mut self) {
                        if let Some(tx) = self.0.take() {
                            let _ = tx.send(());
                        }
                    }
                }
                let _signal = DropSignal(Some(aborted_tx));
                let _ = started_tx.send(());
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok::<_, CommandError>(())
            })
        });

        assert_eq!(ok_task.await.unwrap(), 42);
        assert_eq!(err_task.await.unwrap_err().message, "bad input");
        assert_eq!(val_task.await.as_deref(), Some("ready"));
        assert_eq!(panic_task.await, None);

        started_rx.await.unwrap();
        drop(dropped_task);
        let aborted = cx
            .update(|cx| {
                TokioBridge::spawn_value(cx, async move {
                    tokio::time::timeout(Duration::from_secs(2), aborted_rx)
                        .await
                        .is_ok()
                })
            })
            .await;
        assert_eq!(aborted, Some(true));
    }
}
