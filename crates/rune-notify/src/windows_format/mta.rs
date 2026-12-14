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
#[path = "mta_tests.rs"]
mod tests;
