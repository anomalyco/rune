//! Owned lifetime guard for a device's off-UI-thread image upload worker ([`ImageUploadGuard`]).
//!
//! Declared on `Gpu` ahead of `Gpu::device` (like `DevicePipelineGuard`): dropping the guard
//! unregisters the worker, cancels queued uploads, evicts all resident texture handles for this
//! device, joins every active worker task, and drops the worker's `Device`/`Queue` clones strictly
//! before `Gpu::device` drops.
//!
//! When `rune_core::render_used::image_upload_used()` is still `false` at `Gpu` creation, the
//! guard holds the device/queue clones in a lightweight `PendingState::Waiting` slot instead of
//! constructing [`ImageUploadWorker`]. The first `ImageCache::new` / `register_image_upload`
//! (`mark_image_upload`, including warm-before-draw flows) or `worker::for_device` lookup
//! materializes all pending guards in FIFO registration order under a serialized activation lock,
//! dropping pending clones strictly before releasing each guard's state lock and rolling back any
//! inserted worker if registration unwinds.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering, fence};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[cfg(not(target_arch = "wasm32"))]
use rune_image::GpuImageUploader;

#[cfg(not(target_arch = "wasm32"))]
use crate::DeviceKey;

#[cfg(not(target_arch = "wasm32"))]
use super::ImageUploadWorker;

#[cfg(not(target_arch = "wasm32"))]
struct PendingDevice {
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    lost: Arc<AtomicBool>,
}

/// Explicit lifecycle state of a deferred [`ImageUploadGuard`].
#[cfg(not(target_arch = "wasm32"))]
enum PendingState<D> {
    /// Device registered before `image_upload_used()` latched; awaits activation, eviction, or drop.
    Waiting(D),
    /// Materialized worker stored in `DeferredRegistry::active` until this guard drops.
    Active,
    /// Lost, evicted before activation, or dropped.
    Closed,
}

#[cfg(not(target_arch = "wasm32"))]
struct PendingGuard<D> {
    device_key: u64,
    state: Mutex<PendingState<D>>,
}

/// Removes an inserted worker from [`DeferredRegistry::active`] and shuts it down if registration
/// unwinds before ownership transfers to `PendingState::Active`.
#[cfg(not(target_arch = "wasm32"))]
struct ActiveWorkerRollback<'a, D, W, S: FnMut(W)> {
    registry: &'a DeferredRegistry<D, W>,
    device_key: u64,
    shutdown: S,
    armed: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl<'a, D, W, S: FnMut(W)> ActiveWorkerRollback<'a, D, W, S> {
    fn insert(
        registry: &'a DeferredRegistry<D, W>,
        device_key: u64,
        worker: W,
        shutdown: S,
    ) -> Self {
        let guard = Self { registry, device_key, shutdown, armed: true };
        registry
            .active_list()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((device_key, worker));
        guard
    }

    #[inline]
    fn defuse(mut self) {
        self.armed = false;
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<D, W, S: FnMut(W)> Drop for ActiveWorkerRollback<'_, D, W, S> {
    fn drop(&mut self) {
        if self.armed
            && let Some(worker) = self.registry.take_active(self.device_key)
        {
            (self.shutdown)(worker);
        }
    }
}

/// Serialized registry of pending (pre-activation) and active worker handles.
///
/// Lock order is strictly acyclic:
/// `activation` -> `pending` (released before `pg.state`) -> `pg.state` -> `WORKER_REGISTRY` ->
/// `active` -> `worker.state`, and `activation` -> `UPLOADERS` (outside `pg.state`).
/// User callbacks (completion wakers during tail flush) and `evict_without_join` run with zero
/// registry locks held.
#[cfg(not(target_arch = "wasm32"))]
struct DeferredRegistry<D, W> {
    /// Stays `true` while any guard is queued in `pending` OR being activated under `activation`.
    /// Cleared only inside `activate_all` while holding both `activation` and an empty `pending`.
    has_pending: AtomicBool,
    activation: Mutex<()>,
    pending: Mutex<VecDeque<Weak<PendingGuard<D>>>>,
    /// Owns strong worker handles for active guards so `ImageUploadGuard` never carries `W` in
    /// its own layout or drop glue.
    active: OnceLock<Mutex<Vec<(u64, W)>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<D, W> DeferredRegistry<D, W> {
    const fn new() -> Self {
        Self {
            has_pending: AtomicBool::new(false),
            activation: Mutex::new(()),
            pending: Mutex::new(VecDeque::new()),
            active: OnceLock::new(),
        }
    }

    fn active_list(&self) -> &Mutex<Vec<(u64, W)>> {
        self.active.get_or_init(|| Mutex::new(Vec::new()))
    }

    #[inline]
    fn has_pending(&self) -> bool {
        self.has_pending.load(Ordering::Acquire)
    }

    fn push_pending(&self, guard: &Arc<PendingGuard<D>>) {
        let mut list = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|w| w.strong_count() > 0);
        list.push_back(Arc::downgrade(guard));
        self.has_pending.store(true, Ordering::Release);
    }

    fn take_pending_by_key(&self, device_key: u64) -> Option<Arc<PendingGuard<D>>> {
        if !self.has_pending() {
            return None;
        }
        let mut list = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut found = None;
        list.retain(|w| {
            let Some(pg) = w.upgrade() else {
                return false;
            };
            if pg.device_key == device_key && found.is_none() {
                found = Some(pg);
                false
            } else {
                true
            }
        });
        // Never clear `has_pending` here: a concurrent `activate_all` may still be publishing a
        // guard it already popped from `list`.
        found
    }

    fn evict_pending_by_key(&self, device_key: u64) {
        if let Some(pg) = self.take_pending_by_key(device_key) {
            let mut st = pg.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*st, PendingState::Waiting(_)) {
                let prev = std::mem::replace(&mut *st, PendingState::Closed);
                // Drop pending clones strictly before releasing `pg.state`.
                drop(prev);
            }
        }
    }

    fn take_active(&self, device_key: u64) -> Option<W> {
        let list = self.active.get()?;
        let mut list = list.lock().unwrap_or_else(|e| e.into_inner());
        list.iter()
            .position(|(k, _)| *k == device_key)
            .map(|idx| list.swap_remove(idx).1)
    }

    fn clone_active(&self, device_key: u64) -> Option<W>
    where
        W: Clone,
    {
        let list = self.active.get()?;
        let list = list.lock().unwrap_or_else(|e| e.into_inner());
        list.iter()
            .find(|(k, _)| *k == device_key)
            .map(|(_, w)| w.clone())
    }

    fn register_eager<P, R, F, Fin, S>(
        &self,
        pending: &PendingGuard<D>,
        create: F,
        finish: Fin,
        shutdown: S,
    ) where
        F: FnOnce() -> (W, Vec<P>, Option<R>),
        Fin: FnOnce(Option<R>, Vec<P>),
        S: FnOnce(W),
    {
        let (worker, pruned, pub_handle) = create();
        if let Some(handle) = pub_handle {
            let mut shutdown = Some(shutdown);
            let rollback = ActiveWorkerRollback::insert(self, pending.device_key, worker, |w| {
                if let Some(f) = shutdown.take() {
                    f(w);
                }
            });
            finish(Some(handle), pruned);
            *pending.state.lock().unwrap_or_else(|e| e.into_inner()) = PendingState::Active;
            rollback.defuse();
        } else {
            drop(worker);
            finish(None, pruned);
        }
    }

    /// Materializes every pending guard in FIFO registration order under `activation`, returning
    /// `(pruned, any_registered)` for post-lock cleanup and tail flushing.
    fn activate_all<P, R, F, G, S>(
        &self,
        mut create: F,
        mut publish: G,
        shutdown: S,
    ) -> (Vec<P>, bool)
    where
        F: FnMut(u64, &D) -> Option<(W, Vec<P>, Option<R>)>,
        G: FnMut(R) -> bool,
        S: Fn(W) + Copy,
    {
        let mut all_pruned = Vec::new();
        let mut any_registered = false;
        {
            let _serial = self.activation.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let next = {
                    let mut list = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                    // FIFO preserves registration order when two guards share a `DeviceId`.
                    let Some(next) = list.pop_front() else {
                        self.has_pending.store(false, Ordering::Release);
                        break;
                    };
                    next
                };
                if let Some(pg) = next.upgrade() {
                    self.activate_one(
                        &pg,
                        &mut create,
                        &mut publish,
                        shutdown,
                        &mut all_pruned,
                        &mut any_registered,
                    );
                }
            }
        }
        (all_pruned, any_registered)
    }

    fn activate_one<P, R, F, G, S>(
        &self,
        pg: &PendingGuard<D>,
        create: &mut F,
        publish: &mut G,
        shutdown: S,
        all_pruned: &mut Vec<P>,
        any_registered: &mut bool,
    ) where
        F: FnMut(u64, &D) -> Option<(W, Vec<P>, Option<R>)>,
        G: FnMut(R) -> bool,
        S: Fn(W) + Copy,
    {
        let (pub_handle, pruned) = {
            let mut st = pg.state.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(*st, PendingState::Waiting(_)) {
                return;
            }
            let PendingState::Waiting(dev) = std::mem::replace(&mut *st, PendingState::Closed)
            else {
                return;
            };
            let Some((worker, pruned, pub_handle)) = create(pg.device_key, &dev) else {
                drop(dev);
                return;
            };
            // Drop pending `Device`/`Queue` clones strictly BEFORE releasing `pg.state` so a
            // concurrent `ImageUploadGuard::drop` cannot return while activation holds them.
            drop(dev);
            if pub_handle.is_some() {
                let rollback = ActiveWorkerRollback::insert(self, pg.device_key, worker, shutdown);
                *st = PendingState::Active;
                rollback.defuse();
            } else {
                drop(worker);
            }
            (pub_handle, pruned)
        };
        all_pruned.extend(pruned);
        if let Some(handle) = pub_handle {
            *any_registered |= publish(handle);
        }
    }

    fn evict_guard(&self, pg: &PendingGuard<D>) -> bool {
        let mut st = pg.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*st, PendingState::Waiting(_)) {
            let prev = std::mem::replace(&mut *st, PendingState::Closed);
            drop(prev);
            false
        } else {
            matches!(*st, PendingState::Active)
        }
    }

    fn close_guard(&self, pg: &PendingGuard<D>) -> bool {
        let was_active = {
            let mut st = pg.state.lock().unwrap_or_else(|e| e.into_inner());
            match std::mem::replace(&mut *st, PendingState::Closed) {
                PendingState::Waiting(dev) => {
                    drop(dev);
                    false
                }
                PendingState::Active => true,
                PendingState::Closed => false,
            }
        };
        drop(self.take_pending_by_key(pg.device_key));
        was_active
    }
}

#[cfg(not(target_arch = "wasm32"))]
static REGISTRY: DeferredRegistry<PendingDevice, Arc<ImageUploadWorker>> = DeferredRegistry::new();

#[cfg(not(target_arch = "wasm32"))]
fn shutdown_worker(worker: Arc<ImageUploadWorker>) {
    worker.shutdown_and_join();
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn register_now_cold(
    pending: &PendingGuard<PendingDevice>,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    device_key: u64,
    lost: Arc<AtomicBool>,
) {
    REGISTRY.register_eager(
        pending,
        || {
            let (worker, pruned, registered) =
                super::create_worker_locked(device, queue, device_key, lost);
            let weak = registered.then(|| Arc::downgrade(&worker) as Weak<dyn GpuImageUploader>);
            (worker, pruned, weak)
        },
        super::finish_worker_registration,
        shutdown_worker,
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn activate_pending_uploaders() {
    if REGISTRY.has_pending() {
        activate_pending_uploaders_cold();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn activate_pending_uploaders_cold() {
    let (pruned, any_registered) = REGISTRY.activate_all(
        |device_key, dev| {
            if dev.lost.load(Ordering::Acquire) {
                return None;
            }
            let (worker, pruned, registered) = super::create_worker_locked(
                &dev.device,
                &dev.queue,
                device_key,
                Arc::clone(&dev.lost),
            );
            let weak = registered.then(|| Arc::downgrade(&worker) as Weak<dyn GpuImageUploader>);
            Some((worker, pruned, weak))
        },
        rune_image::register_gpu_uploader_no_flush,
        shutdown_worker,
    );
    for dead in pruned {
        dead.evict_without_join();
    }
    if any_registered {
        rune_image::flush_pending_pre_device_tails();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn evict_active_worker_cold(device_key: u64) {
    if let Some(worker) = REGISTRY.clone_active(device_key) {
        worker.evict_without_join();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn shutdown_active_worker_cold(device_key: u64) {
    if let Some(worker) = REGISTRY.take_active(device_key) {
        worker.shutdown_and_join();
    }
}

/// Owned lifetime guard for a device's off-UI-thread image upload worker.
///
/// Declared on `Gpu` ahead of `Gpu::device` (like `DevicePipelineGuard`): dropping `ImageUploadGuard`
/// unregisters the worker, cancels queued uploads, evicts all resident texture handles for this
/// device, joins every active worker task, and drops the worker's `wgpu::Device`/`wgpu::Queue`
/// clones strictly before `Gpu::device` drops.
pub struct ImageUploadGuard {
    #[cfg(not(target_arch = "wasm32"))]
    device_key: u64,
    #[cfg(not(target_arch = "wasm32"))]
    pending: Arc<PendingGuard<PendingDevice>>,
}

impl ImageUploadGuard {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn register(
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        device_key: DeviceKey,
        lost: Arc<AtomicBool>,
    ) -> Self {
        let max_texture_dim = device.limits().max_texture_dimension_2d.max(1);
        rune_image::pixels::limit_side(max_texture_dim);
        let key_u64 = device_key.as_u64();
        let pending = Arc::new(PendingGuard {
            device_key: key_u64,
            state: Mutex::new(PendingState::Closed),
        });
        if rune_core::render_used::image_upload_used() {
            register_now_cold(&pending, device, queue, key_u64, lost);
            return Self { device_key: key_u64, pending };
        }
        if lost.load(Ordering::Acquire) {
            return Self { device_key: key_u64, pending };
        }
        *pending.state.lock().unwrap_or_else(|e| e.into_inner()) =
            PendingState::Waiting(PendingDevice {
                device: device.clone(),
                queue: queue.clone(),
                lost,
            });
        // Construct the owning guard before publishing `pending` so any unwind during activation
        // or its post-lock tail flush runs `ImageUploadGuard::drop` instead of leaking a worker.
        let guard = Self { device_key: key_u64, pending };
        REGISTRY.push_pending(&guard.pending);
        rune_core::render_used::register_on_image_upload(activate_pending_uploaders);
        fence(Ordering::SeqCst);
        if rune_core::render_used::image_upload_used() {
            activate_pending_uploaders();
        }
        guard
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn device_key(&self) -> u64 {
        self.device_key
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn evict(&self) {
        if REGISTRY.evict_guard(&self.pending) && rune_core::render_used::image_used() {
            evict_active_worker_cold(self.device_key);
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn noop() -> Self {
        Self {}
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ImageUploadGuard {
    fn drop(&mut self) {
        if REGISTRY.close_guard(&self.pending) && rune_core::render_used::image_used() {
            shutdown_active_worker_cold(self.device_key);
        }
    }
}

/// Immediately evicts the off-UI-thread image upload worker registered for `device_key` (called on
/// device loss or removal so no further uploads start and dead GPU texture handles drop immediately).
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub fn evict_image_uploader_by_key(device_key: u64) {
    REGISTRY.evict_pending_by_key(device_key);
    if rune_core::render_used::image_used() {
        super::evict_image_uploader_by_key_cold(device_key);
    }
}

/// Marks slots currently active in a window as freshly used on `device_key` so multi-window
/// rest eviction on a shared device never drops textures actively shown by another window.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)]
pub fn touch_active_for_device(
    device_key: u64,
    active_slot_ptrs: &rune_core::HashSet<usize>,
    now: rune_core::time::Instant,
) {
    if !rune_core::render_used::image_used() || active_slot_ptrs.is_empty() {
        return;
    }
    super::touch_active_for_device_cold(device_key, active_slot_ptrs, now);
}

/// Evicts off-UI-thread GPU textures on `device_key` not referenced by `keep_slot_ptrs` whose
/// device-wide `last_used` timestamp is at least `min_age` old (preserving textures shown in this
/// or any sibling window sharing the device).
#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)]
pub fn evict_stale_for_device(
    device_key: u64,
    keep_slot_ptrs: &rune_core::HashSet<usize>,
    now: rune_core::time::Instant,
    min_age: std::time::Duration,
) -> bool {
    if !rune_core::render_used::image_used() {
        return false;
    }
    super::evict_stale_for_device_cold(device_key, keep_slot_ptrs, now, min_age)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "guard_tests.rs"]
mod tests;
