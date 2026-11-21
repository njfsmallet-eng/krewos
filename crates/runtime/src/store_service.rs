//! Bounded SQLite execution on a dedicated blocking thread.

use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use tokio::sync::{mpsc, oneshot};

use crate::store::{SqliteStore, StoreError};

/// Number of waiting operations, excluding the one currently executing.
#[derive(Clone, Copy, Debug)]
pub struct QueueCapacity(NonZeroUsize);

impl QueueCapacity {
    pub fn new(capacity: usize) -> Option<Self> {
        if capacity > 4096 {
            return None;
        }
        NonZeroUsize::new(capacity).map(Self)
    }
}

impl Default for QueueCapacity {
    fn default() -> Self {
        Self(NonZeroUsize::new(128).unwrap_or(NonZeroUsize::MIN))
    }
}

type Job = Box<
    dyn FnOnce(
            &Arc<Mutex<SqliteStore>>,
        ) -> Result<Box<dyn FnOnce() + Send>, Box<dyn std::any::Any + Send>>
        + Send
        + 'static,
>;

type FailureHook = Arc<dyn Fn() + Send + Sync>;

struct SqliteServiceInner {
    sender: std::sync::RwLock<Option<mpsc::Sender<Job>>>,
    worker_alive: Arc<std::sync::atomic::AtomicBool>,
    worker_failed: Arc<std::sync::atomic::AtomicBool>,
    join_handle: Mutex<Option<std::thread::JoinHandle<()>>>,
    on_failure: Arc<Mutex<Option<FailureHook>>>,
}

/// Every clone shares the same bounded queue and SQLite thread. No result can borrow the store.
#[derive(Clone)]
pub struct SqliteService {
    inner: Arc<SqliteServiceInner>,
}

impl std::fmt::Debug for SqliteService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteService").finish_non_exhaustive()
    }
}

/// An admitted operation continues to completion even when this reply future is dropped.
pub struct StoreCall<T> {
    receiver: oneshot::Receiver<Result<T, StoreError>>,
}

impl<T> Future for StoreCall<T> {
    type Output = Result<T, StoreError>;
    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.receiver)
            .poll(context)
            .map(|reply| reply.unwrap_or(Err(StoreError::Unavailable)))
    }
}

impl SqliteService {
    pub fn start(
        store: Arc<Mutex<SqliteStore>>,
        capacity: QueueCapacity,
    ) -> Result<Self, StoreError> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (sender, mut receiver) = mpsc::channel::<Job>(capacity.0.get());
        let worker_alive = Arc::new(AtomicBool::new(true));
        let worker_failed = Arc::new(AtomicBool::new(false));
        let on_failure: Arc<Mutex<Option<FailureHook>>> = Arc::new(Mutex::new(None));

        let alive_for_thread = Arc::clone(&worker_alive);
        let failed_for_thread = Arc::clone(&worker_failed);
        let hook_for_thread = Arc::clone(&on_failure);
        let handle = std::thread::Builder::new()
            .name("krewos-sqlite".into())
            .spawn(move || {
                while let Some(job) = receiver.blocking_recv() {
                    match job(&store) {
                        Ok(deliver_reply) => deliver_reply(),
                        Err(aborted_reply) => {
                            failed_for_thread.store(true, Ordering::SeqCst);
                            alive_for_thread.store(false, Ordering::SeqCst);
                            tracing::error!(
                                "SQLite worker job panicked; marking SQLite service failed"
                            );
                            if let Some(hook) = hook_for_thread
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone()
                            {
                                hook();
                            }
                            drop(aborted_reply);
                            return;
                        }
                    }
                }
                alive_for_thread.store(false, Ordering::SeqCst);
            })
            .map_err(|_| StoreError::Internal {
                detail: "failed to start SQLite worker".into(),
            })?;

        Ok(Self {
            inner: Arc::new(SqliteServiceInner {
                sender: std::sync::RwLock::new(Some(sender)),
                worker_alive,
                worker_failed,
                join_handle: Mutex::new(Some(handle)),
                on_failure,
            }),
        })
    }

    /// Register a callback invoked if the SQLite worker thread panics or terminates unexpectedly.
    pub fn set_failure_hook(&self, hook: impl Fn() + Send + Sync + 'static) {
        let hook: FailureHook = Arc::new(hook);
        if self.is_worker_failed() {
            hook();
            return;
        }
        *self
            .inner
            .on_failure
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn is_worker_alive(&self) -> bool {
        self.inner
            .worker_alive
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn is_worker_failed(&self) -> bool {
        self.inner
            .worker_failed
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Close the admission channel so already-admitted jobs drain in FIFO order, then join the
    /// SQLite worker thread synchronously.
    pub fn shutdown_blocking(&self) {
        {
            let mut guard = self.inner.sender.write().unwrap_or_else(|e| e.into_inner());
            *guard = None;
        }
        let handle = self
            .inner
            .join_handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(handle) = handle
            && handle.thread().id() != std::thread::current().id()
        {
            let _ = handle.join();
        }
    }

    /// Async wrapper around [`Self::shutdown_blocking`].
    pub async fn shutdown(&self) {
        let this = self.clone();
        let _ = tokio::task::spawn_blocking(move || this.shutdown_blocking()).await;
    }

    /// Fail immediately when saturated; never wait on a store lock in an async caller.
    pub fn submit<T, F>(&self, operation: F) -> Result<StoreCall<T>, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&SqliteStore) -> Result<T, StoreError> + Send + 'static,
    {
        let (sender, receiver) = oneshot::channel();
        let job: Job = Box::new(move |store: &Arc<Mutex<SqliteStore>>| {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                store
                    .lock()
                    .map_err(|_| StoreError::Unavailable)
                    .and_then(|guard| operation(&guard))
            }));
            match outcome {
                Ok(result) => Ok(Box::new(move || {
                    let _ = sender.send(result);
                })),
                Err(panic_payload) => Err(Box::new((sender, panic_payload))),
            }
        });
        self.admit(job)?;
        Ok(StoreCall { receiver })
    }

    /// Admit an operation to the bounded queue and wait synchronously for the SQLite worker reply.
    /// Fails immediately with [`StoreError::Busy`] when the queue is saturated.
    pub fn execute_blocking<T, F>(&self, operation: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&SqliteStore) -> Result<T, StoreError> + Send + 'static,
    {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let job: Job = Box::new(move |store: &Arc<Mutex<SqliteStore>>| {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                store
                    .lock()
                    .map_err(|_| StoreError::Unavailable)
                    .and_then(|guard| operation(&guard))
            }));
            match outcome {
                Ok(result) => Ok(Box::new(move || {
                    let _ = sender.send(result);
                })),
                Err(panic_payload) => Err(Box::new((sender, panic_payload))),
            }
        });
        self.admit(job)?;
        receiver.recv().unwrap_or(Err(StoreError::Unavailable))
    }

    fn admit(&self, job: Job) -> Result<(), StoreError> {
        if self.is_worker_failed() {
            return Err(StoreError::Unavailable);
        }
        let guard = self.inner.sender.read().unwrap_or_else(|e| e.into_inner());
        let Some(sender) = guard.as_ref() else {
            return Err(StoreError::Unavailable);
        };
        sender.try_send(job).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => StoreError::Busy,
            mpsc::error::TrySendError::Closed(_) => StoreError::Unavailable,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(capacity: usize) -> (tempfile::TempDir, SqliteService) {
        let dir = tempfile::tempdir().expect("fixture");
        let store = crate::store::SqliteStore::open(dir.path().join("test.sqlite")).expect("store");
        store.migrate().expect("migrate");
        let service = SqliteService::start(
            std::sync::Arc::new(std::sync::Mutex::new(store)),
            QueueCapacity::new(capacity).expect("capacity"),
        )
        .expect("worker");
        (dir, service)
    }

    #[tokio::test]
    async fn clones_share_one_worker_and_keep_fifo_order() {
        let (_dir, service) = fixture(4);
        let caller = std::thread::current().id();
        let first = service
            .submit(|store| Ok((std::thread::current().id(), store.schema_version()?)))
            .expect("submit");
        let second = service
            .clone()
            .submit(|_| Ok(std::thread::current().id()))
            .expect("submit");
        let (worker, version) = first.await.expect("first");
        assert_ne!(worker, caller);
        assert_eq!(worker, second.await.expect("second"));
        assert_eq!(version, crate::store::LATEST_SCHEMA_VERSION);
    }

    #[tokio::test]
    async fn a_full_queue_refuses_before_executing_the_operation() {
        let (_dir, service) = fixture(1);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let first = service
            .submit(move |_| {
                let _ = started_tx.send(());
                release_rx.recv().expect("release");
                Ok(())
            })
            .expect("first");
        started_rx.await.expect("started");
        let second = service.submit(|_| Ok(())).expect("queued");
        assert!(matches!(
            service.submit(|_| Ok(())),
            Err(crate::store::StoreError::Busy)
        ));
        release_tx.send(()).expect("release");
        first.await.expect("first");
        second.await.expect("second");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_blocked_sqlite_operation_does_not_block_the_async_runtime() {
        let (_dir, service) = fixture(1);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let blocked = service
            .submit(move |_| {
                let _ = started_tx.send(());
                release_rx.recv().expect("release");
                Ok(())
            })
            .expect("submit");
        started_rx.await.expect("started");
        let (heartbeat_tx, heartbeat_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _ = heartbeat_tx.send(());
        });
        heartbeat_rx.await.expect("runtime remains responsive");
        release_tx.send(()).expect("release");
        blocked.await.expect("operation");
    }

    #[tokio::test]
    async fn accepted_operations_finish_even_when_the_caller_drops_its_reply() {
        let (_dir, service) = fixture(4);
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let marker = ran.clone();
        drop(
            service
                .submit(move |_| {
                    marker.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                })
                .expect("accepted"),
        );
        let observed = service
            .submit(move |_| Ok(ran.load(std::sync::atomic::Ordering::SeqCst)))
            .expect("barrier")
            .await
            .expect("result");
        assert!(observed);
    }

    #[tokio::test]
    async fn operation_errors_do_not_close_the_worker() {
        let (_dir, service) = fixture(2);
        let bad = service
            .submit(|_| {
                Err::<(), _>(crate::store::StoreError::BadRequest {
                    detail: "fixture refusal".into(),
                })
            })
            .expect("submit")
            .await;
        assert!(matches!(
            bad,
            Err(crate::store::StoreError::BadRequest { .. })
        ));
        assert_eq!(
            service
                .submit(|store| store.schema_version())
                .expect("next")
                .await
                .expect("version"),
            crate::store::LATEST_SCHEMA_VERSION
        );
    }

    #[tokio::test]
    async fn execute_blocking_runs_on_sqlite_worker_and_refuses_when_saturated() {
        let (_dir, service) = fixture(1);
        let caller = std::thread::current().id();
        let (worker, version) = service
            .execute_blocking(|store| Ok((std::thread::current().id(), store.schema_version()?)))
            .expect("blocking call");
        assert_ne!(worker, caller);
        assert_eq!(version, crate::store::LATEST_SCHEMA_VERSION);

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let first = service
            .submit(move |_| {
                let _ = started_tx.send(());
                release_rx.recv().expect("release");
                Ok(())
            })
            .expect("first");
        started_rx.await.expect("started");
        let second = service.submit(|_| Ok(())).expect("queued");
        assert!(matches!(
            service.execute_blocking(|_| Ok(())),
            Err(crate::store::StoreError::Busy)
        ));
        release_tx.send(()).expect("release");
        first.await.expect("first");
        second.await.expect("second");
    }
}
