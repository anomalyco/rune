//! Dedicated persistent worker dispatcher that keeps a single background thread alive inside a
//! caller-provided apartment guard (on Windows, `RoInitialize(RO_INIT_MULTITHREADED)`).
//!
//! Compiled on Windows and in tests on every host so worker lifecycle, thread-spawn failure
//! handling, apartment initialization failure handling, panic resilience, and re-entrancy are
//! verified deterministically without depending on live OS toast infrastructure.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};

/// Boxed work item executed on the persistent MTA worker thread.
pub(crate) type MtaTask = Box<dyn FnOnce() + Send + 'static>;

thread_local! {
    /// Non-zero worker ID while executing inside an [`MtaDispatcher`] worker loop, used to detect
    /// same-thread re-entrancy without locking the dispatcher mutex on ordinary caller threads.
    static CURRENT_WORKER: Cell<u64> = const { Cell::new(0) };
}

struct CurrentWorkerGuard {
    prev: u64,
}

impl CurrentWorkerGuard {
    fn enter(id: u64) -> Self {
        let prev = CURRENT_WORKER.with(|cell| cell.replace(id));
        Self { prev }
    }
}

impl Drop for CurrentWorkerGuard {
    fn drop(&mut self) {
        CURRENT_WORKER.with(|cell| cell.set(self.prev));
    }
}

enum MtaSlotState {
    Unstarted,
    Running {
        id: u64,
        tx: mpsc::Sender<MtaTask>,
    },
    ApartmentFailed,
}

/// Lazily spawns one background worker thread that enters an apartment once and keeps it alive
/// for the lifetime of the dispatcher (process-wide for a `static` instance).
///
/// Caller threads never initialize or tear down an apartment themselves, so UI/startup STA/OLE
/// apartments remain untouched while retained WinRT objects stay valid across calls.
pub(crate) struct MtaDispatcher {
    slot: Mutex<MtaSlotState>,
}

impl MtaDispatcher {
    pub(crate) const fn new() -> Self {
        Self {
            slot: Mutex::new(MtaSlotState::Unstarted),
        }
    }

    fn is_on_worker_thread(&self) -> bool {
        let current = CURRENT_WORKER.with(Cell::get);
        if current == 0 {
            return false;
        }
        let slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        matches!(&*slot, MtaSlotState::Running { id, .. } if *id == current)
    }

    fn clear_disconnected(&self, failed_id: u64) {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(&*slot, MtaSlotState::Running { id, .. } if *id == failed_id) {
            *slot = MtaSlotState::Unstarted;
        }
    }

    fn acquire_sender<G, E, S>(
        &self,
        thread_name: &'static str,
        enter_apartment: E,
        spawn_thread: S,
    ) -> Option<(u64, mpsc::Sender<MtaTask>)>
    where
        G: 'static,
        E: FnOnce() -> Option<G> + Send + 'static,
        S: FnOnce(&'static str, Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>,
    {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        match &*slot {
            MtaSlotState::Running { id, tx } => return Some((*id, tx.clone())),
            MtaSlotState::ApartmentFailed => return None,
            MtaSlotState::Unstarted => {}
        }

        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let worker_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel::<MtaTask>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);

        let spawned = spawn_thread(
            thread_name,
            Box::new(move || {
                let Some(_apartment) = enter_apartment() else {
                    ready_tx.send(false).ok();
                    return;
                };
                let _worker_guard = CurrentWorkerGuard::enter(worker_id);
                ready_tx.send(true).ok();
                while let Ok(task) = rx.recv() {
                    crate::caught("a WinRT toast operation", (), task);
                }
                // `_worker_guard` drops before `_apartment`, and every task plus its local
                // objects dropped before the loop exited, so `_apartment` uninitializes last.
            }),
        );

        if spawned.is_err() {
            // Transient OS thread-spawn failure: stay `Unstarted` so a later call can retry
            // cleanly without panicking.
            return None;
        }

        match ready_rx.recv() {
            Ok(true) => {
                *slot = MtaSlotState::Running {
                    id: worker_id,
                    tx: tx.clone(),
                };
                Some((worker_id, tx))
            }
            Ok(false) => {
                *slot = MtaSlotState::ApartmentFailed;
                None
            }
            Err(_) => None,
        }
    }

    /// Runs `f` synchronously on the dedicated MTA worker thread and returns its result, or
    /// `None` if the worker could not be started, apartment initialization failed, or `f` panicked.
    pub(crate) fn run_sync<T, F, G, E>(
        &self,
        thread_name: &'static str,
        enter_apartment: E,
        f: F,
    ) -> Option<T>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
        G: 'static,
        E: FnOnce() -> Option<G> + Send + 'static,
    {
        self.run_sync_with(thread_name, enter_apartment, spawn_os_thread, f)
    }

    pub(crate) fn run_sync_with<T, F, G, E, S>(
        &self,
        thread_name: &'static str,
        enter_apartment: E,
        spawn_thread: S,
        f: F,
    ) -> Option<T>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
        G: 'static,
        E: FnOnce() -> Option<G> + Send + 'static,
        S: FnOnce(&'static str, Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>,
    {
        if self.is_on_worker_thread() {
            return crate::caught("a WinRT toast operation", None, || Some(f()));
        }
        let (worker_id, tx) = self.acquire_sender(thread_name, enter_apartment, spawn_thread)?;
        let (reply_tx, reply_rx) = mpsc::sync_channel::<T>(1);
        let task: MtaTask = Box::new(move || {
            let value = f();
            reply_tx.send(value).ok();
        });
        if tx.send(task).is_err() {
            self.clear_disconnected(worker_id);
            return None;
        }
        reply_rx.recv().ok()
    }

    /// Enqueues `task` on the dedicated MTA worker thread without blocking the caller. Returns
    /// `Err(task)` without dropping `task` if the worker is unavailable so callers holding
    /// apartment-bound handles can avoid running COM teardown on the caller thread.
    pub(crate) fn try_run_async<G, E>(
        &self,
        thread_name: &'static str,
        enter_apartment: E,
        task: MtaTask,
    ) -> Result<(), MtaTask>
    where
        G: 'static,
        E: FnOnce() -> Option<G> + Send + 'static,
    {
        self.try_run_async_with(thread_name, enter_apartment, spawn_os_thread, task)
    }

    pub(crate) fn try_run_async_with<G, E, S>(
        &self,
        thread_name: &'static str,
        enter_apartment: E,
        spawn_thread: S,
        task: MtaTask,
    ) -> Result<(), MtaTask>
    where
        G: 'static,
        E: FnOnce() -> Option<G> + Send + 'static,
        S: FnOnce(&'static str, Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>,
    {
        let Some((worker_id, tx)) =
            self.acquire_sender(thread_name, enter_apartment, spawn_thread)
        else {
            return Err(task);
        };
        match tx.send(task) {
            Ok(()) => Ok(()),
            Err(mpsc::SendError(failed)) => {
                self.clear_disconnected(worker_id);
                Err(failed)
            }
        }
    }

    /// Runs `task` synchronously on the dedicated MTA worker thread, returning `Err(task)`
    /// without dropping `task` if the worker is unavailable.
    pub(crate) fn try_run_sync_unit<G, E>(
        &self,
        thread_name: &'static str,
        enter_apartment: E,
        task: MtaTask,
    ) -> Result<(), MtaTask>
    where
        G: 'static,
        E: FnOnce() -> Option<G> + Send + 'static,
    {
        self.try_run_sync_unit_with(thread_name, enter_apartment, spawn_os_thread, task)
    }

    pub(crate) fn try_run_sync_unit_with<G, E, S>(
        &self,
        thread_name: &'static str,
        enter_apartment: E,
        spawn_thread: S,
        task: MtaTask,
    ) -> Result<(), MtaTask>
    where
        G: 'static,
        E: FnOnce() -> Option<G> + Send + 'static,
        S: FnOnce(&'static str, Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>,
    {
        if self.is_on_worker_thread() {
            crate::caught("a WinRT toast operation", (), task);
            return Ok(());
        }
        let Some((worker_id, tx)) =
            self.acquire_sender(thread_name, enter_apartment, spawn_thread)
        else {
            return Err(task);
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel::<()>(1);
        let wrapped: MtaTask = Box::new(move || {
            task();
            reply_tx.send(()).ok();
        });
        if let Err(mpsc::SendError(failed)) = tx.send(wrapped) {
            self.clear_disconnected(worker_id);
            return Err(failed);
        }
        reply_rx.recv().ok();
        Ok(())
    }
}

fn spawn_os_thread(
    name: &'static str,
    body: Box<dyn FnOnce() + Send + 'static>,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(body)
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::marker::PhantomData;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use super::*;

    struct TestApartmentGuard {
        uninit_count: Arc<AtomicUsize>,
        uninit_tx: mpsc::SyncSender<()>,
        _not_send: PhantomData<*const ()>,
    }

    impl Drop for TestApartmentGuard {
        fn drop(&mut self) {
            self.uninit_count.fetch_add(1, Ordering::SeqCst);
            self.uninit_tx.send(()).ok();
        }
    }

    #[test]
    fn mta_dispatcher_reuses_single_background_thread_and_keeps_apartment_alive() {
        let dispatcher = Arc::new(MtaDispatcher::new());
        let init_count = Arc::new(AtomicUsize::new(0));
        let uninit_count = Arc::new(AtomicUsize::new(0));
        let (uninit_tx, uninit_rx) = mpsc::sync_channel::<()>(1);

        let make_enter = || {
            let inits = Arc::clone(&init_count);
            let uninits = Arc::clone(&uninit_count);
            let tx = uninit_tx.clone();
            move || {
                inits.fetch_add(1, Ordering::SeqCst);
                Some(TestApartmentGuard {
                    uninit_count: uninits,
                    uninit_tx: tx,
                    _not_send: PhantomData,
                })
            }
        };

        let caller_tid = std::thread::current().id();
        let tid1 = dispatcher
            .run_sync("test-mta-worker", make_enter(), || {
                std::thread::current().id()
            })
            .expect("first sync task succeeds");
        assert_ne!(tid1, caller_tid);
        assert_eq!(init_count.load(Ordering::SeqCst), 1);
        assert_eq!(uninit_count.load(Ordering::SeqCst), 0);

        let dispatcher_clone = Arc::clone(&dispatcher);
        let enter_second = make_enter();
        let tid2 = std::thread::spawn(move || {
            let other_caller = std::thread::current().id();
            let worker_tid = dispatcher_clone
                .run_sync("test-mta-worker", enter_second, || {
                    std::thread::current().id()
                })
                .expect("second sync task succeeds");
            assert_ne!(worker_tid, other_caller);
            worker_tid
        })
        .join()
        .expect("helper thread panicked");

        assert_eq!(tid1, tid2);
        assert_eq!(init_count.load(Ordering::SeqCst), 1);
        assert_eq!(
            uninit_count.load(Ordering::SeqCst),
            0,
            "apartment must stay initialized across calls"
        );

        drop(dispatcher);
        assert_eq!(
            uninit_rx.recv_timeout(Duration::from_secs(5)),
            Ok(()),
            "apartment guard drops cleanly once dispatcher is dropped"
        );
        assert_eq!(uninit_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn mta_dispatcher_handles_spawn_failure_gracefully_and_recovers() {
        let dispatcher = MtaDispatcher::new();
        let failing_spawn =
            |_: &'static str, _: Box<dyn FnOnce() + Send + 'static>| -> std::io::Result<()> {
                Err(std::io::Error::other("simulated OS thread limit"))
            };

        assert_eq!(
            dispatcher.run_sync_with("test-mta-spawn-fail", || Some(()), failing_spawn, || 42),
            None
        );

        let ran = Arc::new(AtomicUsize::new(0));
        let ran_async = Arc::clone(&ran);
        let err_async = dispatcher.try_run_async_with(
            "test-mta-spawn-fail",
            || Some(()),
            failing_spawn,
            Box::new(move || {
                ran_async.fetch_add(1, Ordering::SeqCst);
            }),
        );
        assert!(err_async.is_err());

        let ran_sync = Arc::clone(&ran);
        let err_sync = dispatcher.try_run_sync_unit_with(
            "test-mta-spawn-fail",
            || Some(()),
            failing_spawn,
            Box::new(move || {
                ran_sync.fetch_add(1, Ordering::SeqCst);
            }),
        );
        assert!(err_sync.is_err());
        assert_eq!(ran.load(Ordering::SeqCst), 0);

        // Transient spawn failure leaves the slot `Unstarted`, so a later call recovers cleanly.
        assert_eq!(
            dispatcher.run_sync("test-mta-recover", || Some(()), || 99),
            Some(99)
        );
    }

    #[test]
    fn mta_dispatcher_disables_after_apartment_init_failure() {
        let dispatcher = MtaDispatcher::new();
        let spawn_attempts = Arc::new(AtomicUsize::new(0));

        let counting_spawn = |name: &'static str, body: Box<dyn FnOnce() + Send + 'static>| {
            spawn_attempts.fetch_add(1, Ordering::SeqCst);
            spawn_os_thread(name, body)
        };

        assert_eq!(
            dispatcher.run_sync_with("test-mta-apt-fail", || None::<()>, counting_spawn, || 1),
            None
        );
        assert_eq!(spawn_attempts.load(Ordering::SeqCst), 1);

        // Subsequent calls return `None`/`Err` immediately without spawning additional doomed
        // threads.
        assert_eq!(
            dispatcher.run_sync_with("test-mta-apt-fail", || Some(()), counting_spawn, || 2),
            None
        );
        assert!(
            dispatcher
                .try_run_async_with(
                    "test-mta-apt-fail",
                    || Some(()),
                    counting_spawn,
                    Box::new(|| {}),
                )
                .is_err()
        );
        assert_eq!(spawn_attempts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn mta_dispatcher_catches_task_panic_and_keeps_worker_alive() {
        let dispatcher = MtaDispatcher::new();
        let uninit_count = Arc::new(AtomicUsize::new(0));
        let (uninit_tx, _uninit_rx) = mpsc::sync_channel::<()>(1);
        let uninits = Arc::clone(&uninit_count);

        let tid_before = dispatcher
            .run_sync(
                "test-mta-panic",
                move || {
                    Some(TestApartmentGuard {
                        uninit_count: uninits,
                        uninit_tx,
                        _not_send: PhantomData,
                    })
                },
                || std::thread::current().id(),
            )
            .expect("initial task succeeds");

        let panicked: Option<usize> = dispatcher.run_sync("test-mta-panic", || Some(()), || {
            panic!("simulated WinRT task panic");
        });
        assert_eq!(panicked, None);

        let tid_after = dispatcher
            .run_sync("test-mta-panic", || Some(()), || std::thread::current().id())
            .expect("worker must remain alive after catching panic");
        assert_eq!(tid_before, tid_after);
        assert_eq!(uninit_count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn mta_dispatcher_supports_same_thread_reentrancy_and_async_tasks() {
        let dispatcher = Arc::new(MtaDispatcher::new());
        let nested_dispatcher = Arc::clone(&dispatcher);

        let (outer_tid, inner_val, unit_ran) = dispatcher
            .run_sync("test-mta-reentrant", || Some(()), move || {
                let outer_tid = std::thread::current().id();
                let inner_val = nested_dispatcher
                    .run_sync("test-mta-reentrant", || Some(()), move || {
                        assert_eq!(std::thread::current().id(), outer_tid);
                        7usize
                    })
                    .expect("nested run_sync must execute inline without deadlocking");
                let flag = Arc::new(AtomicUsize::new(0));
                let flag_inner = Arc::clone(&flag);
                assert!(
                    nested_dispatcher
                        .try_run_sync_unit(
                            "test-mta-reentrant",
                            || Some(()),
                            Box::new(move || {
                                assert_eq!(std::thread::current().id(), outer_tid);
                                flag_inner.store(1, Ordering::SeqCst);
                            }),
                        )
                        .is_ok()
                );
                (outer_tid, inner_val, flag.load(Ordering::SeqCst))
            })
            .expect("outer task succeeds");

        assert_eq!(inner_val, 7);
        assert_eq!(unit_ran, 1);

        let (done_tx, done_rx) = mpsc::sync_channel(1);
        assert!(
            dispatcher
                .try_run_async(
                    "test-mta-reentrant",
                    || Some(()),
                    Box::new(move || {
                        done_tx.send(std::thread::current().id()).ok();
                    }),
                )
                .is_ok()
        );
        assert_eq!(
            done_rx.recv_timeout(Duration::from_secs(5)),
            Ok(outer_tid)
        );
    }
}
