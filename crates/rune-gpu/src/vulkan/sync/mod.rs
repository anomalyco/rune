//! GPU progress tracking (`VulkanSync`), waiter-pinned pooled `VkFence` ring fallback (P0-8),
//! cycle-free `RetainedObject` retirement (P1-4), submission-ordered layout reconciliation (P1-1),
//! mapped-buffer submit rejection (P0-2), and frame-bound swapchain submission (P1-3).

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use core::time::Duration;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::ThreadId;
use rune_core::time::Instant;

use super::vk_ffi as vk;
use super::{VulkanError, lock_unpoison};
use super::allocator::VulkanAllocation;
use super::command::VulkanCommandPool;
use super::device::VulkanDeviceShared;
use super::readback::UploadSlab;
use super::swapchain::SwapchainRetired;

mod fixup;
mod submit;
#[cfg(test)]
mod tests;

pub use submit::{VulkanQueue, VulkanQueueWait};

/// Cycle-free raw GPU handle kept alive until its submission serial finishes on the GPU (P1-4).
///
/// None of these variants hold `Arc<VulkanDeviceShared>`, eliminating reference cycles on drop.
pub enum RetainedObject {
    CommandPool(VulkanCommandPool),
    UploadSlabPin(Arc<UploadSlab>),
    Buffer { raw: vk::Buffer, allocation: Option<VulkanAllocation> },
    Image { raw: vk::Image, allocation: Option<VulkanAllocation> },
    ImageView(vk::ImageView),
    Sampler(vk::Sampler),
    DescriptorSet { pool_id: u64, set: vk::DescriptorSet },
    Pipeline(vk::Pipeline),
    Semaphore(vk::Semaphore),
    QueryPool(vk::QueryPool),
    SwapchainGen(SwapchainRetired),
    Callback(Box<dyn FnOnce() + Send + Sync>),
}

/// Ordered retirement queue pairing submission serials with cycle-free `RetainedObject`s.
#[derive(Default)]
pub struct RetainedResources {
    entries: VecDeque<(u64, Vec<RetainedObject>)>,
    deferred: Vec<RetainedObject>,
}

impl RetainedResources {
    pub fn push(&mut self, serial: u64, resources: Vec<RetainedObject>) {
        if resources.is_empty() { return; }
        if self.entries.back().is_some_and(|&(last, _)| serial < last) {
            let idx = self.entries.partition_point(|&(s, _)| s <= serial);
            self.entries.insert(idx, (serial, resources));
        } else {
            self.entries.push_back((serial, resources));
        }
    }

    pub(crate) fn push_deferred(&mut self, obj: RetainedObject) { self.deferred.push(obj); }

    pub fn take_completed(&mut self, completed_serial: u64) -> Vec<RetainedObject> {
        let mut out = Vec::new();
        while let Some(&(serial, _)) = self.entries.front() {
            if serial <= completed_serial {
                if let Some((_, mut batch)) = self.entries.pop_front() { out.append(&mut batch); }
            } else {
                break;
            }
        }
        out
    }

    pub fn drain_all(&mut self) -> Vec<RetainedObject> {
        let mut out = Vec::new();
        while let Some((_, mut batch)) = self.entries.pop_front() { out.append(&mut batch); }
        out.append(&mut self.deferred);
        out
    }

    /// Extracts every queued or deferred `RetainedObject` matching `pred`, preserving FIFO order.
    pub(crate) fn take_matching(&mut self, mut pred: impl FnMut(&RetainedObject) -> bool) -> Vec<RetainedObject> {
        let mut extracted = Vec::new();
        self.entries.retain_mut(|(_, batch)| {
            let mut keep = Vec::with_capacity(batch.len());
            for item in batch.drain(..) {
                if pred(&item) { extracted.push(item); } else { keep.push(item); }
            }
            *batch = keep;
            !batch.is_empty()
        });
        let mut keep_deferred = Vec::with_capacity(self.deferred.len());
        for item in self.deferred.drain(..) {
            if pred(&item) { extracted.push(item); } else { keep_deferred.push(item); }
        }
        self.deferred = keep_deferred;
        extracted
    }

    /// Returns the maximum submission serial among queued entries matching `pred`, if any.
    #[must_use]
    pub(crate) fn max_serial_matching(
        &self,
        mut pred: impl FnMut(&RetainedObject) -> bool,
    ) -> Option<u64> {
        let mut max_serial: Option<u64> = None;
        for (serial, batch) in &self.entries {
            if batch.iter().any(&mut pred) {
                max_serial = Some(max_serial.map_or(*serial, |m| m.max(*serial)));
            }
        }
        max_serial
    }

    #[must_use] pub fn min_serial(&self) -> Option<u64> { self.entries.front().map(|&(s, _)| s) }

    #[must_use] pub fn pending_batches(&self) -> usize { self.entries.len() }
}

/// Pooled `VkFence` pinned across concurrent waiters via `active_waiters` (P0-8).
pub(crate) struct FenceSlot {
    pub(crate) raw: vk::Fence,
    active_waiters: AtomicU32,
}

impl FenceSlot {
    fn new(raw: vk::Fence) -> Self {
        Self { raw, active_waiters: AtomicU32::new(0) }
    }
    fn has_waiters(&self) -> bool { self.active_waiters.load(Ordering::Acquire) > 0 }
}

/// RAII waiter pin ensuring no thread resets or destroys a `FenceSlot` during `vkWaitForFences`.
struct FenceWaitGuard {
    slots: Vec<Arc<FenceSlot>>,
}

impl Drop for FenceWaitGuard {
    fn drop(&mut self) {
        for slot in &self.slots {
            slot.active_waiters.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

enum SyncBackend {
    Timeline { semaphore: vk::Semaphore },
    FenceRing { free_fences: Vec<Arc<FenceSlot>>, in_flight: VecDeque<(u64, Arc<FenceSlot>)> },
}

struct SyncState {
    backend: SyncBackend,
    retained: RetainedResources,
    next_retire_id: u64,
    active_retires: Vec<(u64, u64, ThreadId)>,
}

struct ActiveRetireGuard<'a> {
    sync: &'a VulkanSync,
    id: u64,
}

impl Drop for ActiveRetireGuard<'_> {
    fn drop(&mut self) {
        let mut state = lock_unpoison(&self.sync.state);
        if let Some(pos) = state.active_retires.iter().position(|&(id, _, _)| id == self.id) {
            state.active_retires.swap_remove(pos);
            self.sync.retire_cv.notify_all();
        }
    }
}

pub(crate) enum SubmitSignal {
    Timeline { semaphore: vk::Semaphore, value: u64 },
    Fence { slot: Arc<FenceSlot>, serial: u64 },
}

/// Per-device GPU timeline and resource retirement coordinator.
pub struct VulkanSync {
    last_submitted: AtomicU64,
    last_completed: AtomicU64,
    state: Mutex<SyncState>,
    retire_cv: Condvar,
}

impl VulkanSync {
    /// Creates a `VulkanSync` in `FenceRing` fallback mode without issuing Vulkan calls.
    #[must_use]
    pub fn new_fence_ring() -> Self {
        let backend = SyncBackend::FenceRing { free_fences: Vec::new(), in_flight: VecDeque::new() };
        Self { last_submitted: AtomicU64::new(0), last_completed: AtomicU64::new(0), state: Mutex::new(SyncState { backend, retained: RetainedResources::default(), next_retire_id: 0, active_retires: Vec::new() }), retire_cv: Condvar::new() }
    }

    /// # Safety
    /// `raw` must wrap a live `VkDevice` that outlives the returned `VulkanSync` (with timeline
    /// semaphores enabled when `use_timeline` is `true`), and `shutdown` must run before destroying `raw`.
    pub(crate) unsafe fn new(raw: &vk::Device, use_timeline: bool) -> Result<Self, VulkanError> {
        if !use_timeline { return Ok(Self::new_fence_ring()); }
        let mut type_info = vk::SemaphoreTypeCreateInfo { semaphore_type: vk::SemaphoreType::TIMELINE, initial_value: 0, ..Default::default() };
        let mut info = vk::SemaphoreCreateInfo::default();
        // SAFETY: both structs have Vulkan headers; timeline semaphores are verified enabled on `raw`.
        let semaphore = unsafe { vk::push_next(&mut info, &mut type_info); raw.create_semaphore(&info) }
            .map_err(|e| VulkanError::from_vk("vkCreateSemaphore(timeline)", e))?;
        Ok(Self { last_submitted: AtomicU64::new(0), last_completed: AtomicU64::new(0), state: Mutex::new(SyncState { backend: SyncBackend::Timeline { semaphore }, retained: RetainedResources::default(), next_retire_id: 0, active_retires: Vec::new() }), retire_cv: Condvar::new() })
    }

    fn begin_active_retire_locked(&self, state: &mut SyncState, min_serial: u64) -> ActiveRetireGuard<'_> {
        let id = state.next_retire_id;
        state.next_retire_id = state.next_retire_id.wrapping_add(1);
        state.active_retires.push((id, min_serial, std::thread::current().id()));
        ActiveRetireGuard { sync: self, id }
    }

    fn wait_active_retires(&self, target_serial: u64, deadline: Option<Instant>) -> bool {
        let me = std::thread::current().id();
        let mut state = lock_unpoison(&self.state);
        while state.active_retires.iter().any(|&(_, min_serial, tid)| min_serial <= target_serial && tid != me) {
            match deadline {
                None => state = self.retire_cv.wait(state).unwrap_or_else(|e| e.into_inner()),
                Some(end) => {
                    let Some(rem) = end.checked_duration_since(rune_core::time::now()) else { return false; };
                    if rem.is_zero() { return false; }
                    let (next, wait_res) = self.retire_cv.wait_timeout(state, rem).unwrap_or_else(|e| e.into_inner());
                    state = next;
                    if wait_res.timed_out() {
                        return !state.active_retires.iter().any(|&(_, min_serial, tid)| min_serial <= target_serial && tid != me);
                    }
                }
            }
        }
        true
    }

    #[must_use] pub fn uses_timeline_semaphore(&self) -> bool {
        matches!(lock_unpoison(&self.state).backend, SyncBackend::Timeline { .. })
    }

    #[must_use] pub fn last_submitted_serial(&self) -> u64 { self.last_submitted.load(Ordering::Acquire) }
    #[must_use] pub fn last_completed_serial(&self) -> u64 { self.last_completed.load(Ordering::Acquire) }

    /// Prepares the next serial without publishing `last_submitted` yet (P1-5). Caller MUST hold
    /// `submit_lock`. Only reuses pooled `FenceSlot`s with `active_waiters == 0` (P0-8).
    pub(crate) fn prepare_submit(&self, raw: &vk::Device) -> Result<(u64, SubmitSignal), VulkanError> {
        let serial = self.last_submitted.load(Ordering::Acquire).saturating_add(1);
        let mut state = lock_unpoison(&self.state);
        match &mut state.backend {
            SyncBackend::Timeline { semaphore, .. } => {
                Ok((serial, SubmitSignal::Timeline { semaphore: *semaphore, value: serial }))
            }
            SyncBackend::FenceRing { free_fences, .. } => {
                let slot = if let Some(pos) = free_fences.iter().position(|s| !s.has_waiters()) {
                    let s = free_fences.swap_remove(pos);
                    // SAFETY: `s` has zero active waiters and is no longer referenced by any queue.
                    if let Err(err) = unsafe { raw.reset_fences(&[s.raw]) } {
                        free_fences.push(s);
                        return Err(VulkanError::from_vk("vkResetFences", err));
                    }
                    s
                } else {
                    // SAFETY: creates an unsignaled `VkFence` on `raw`.
                    let f = unsafe { raw.create_fence(&vk::FenceCreateInfo::default()) }
                        .map_err(|e| VulkanError::from_vk("vkCreateFence", e))?;
                    Arc::new(FenceSlot::new(f))
                };
                Ok((serial, SubmitSignal::Fence { slot, serial }))
            }
        }
    }

    /// Publishes `last_submitted` ONLY after `vkQueueSubmit` succeeds (P1-5).
    pub(crate) fn commit_submit(&self, signal: SubmitSignal, retained: Vec<RetainedObject>) {
        let mut state = lock_unpoison(&self.state);
        let serial = match signal {
            SubmitSignal::Timeline { value, .. } => value,
            SubmitSignal::Fence { slot, serial } => {
                if let SyncBackend::FenceRing { in_flight, .. } = &mut state.backend {
                    in_flight.push_back((serial, slot));
                }
                serial
            }
        };
        state.retained.push(serial, retained);
        self.last_submitted.store(serial, Ordering::Release);
    }

    pub(crate) fn rollback_submit(&self, signal: SubmitSignal) {
        if let SubmitSignal::Fence { slot, .. } = signal {
            let mut state = lock_unpoison(&self.state);
            if let SyncBackend::FenceRing { free_fences, .. } = &mut state.backend {
                free_fences.push(slot);
            }
        }
    }

    /// Registers a cycle-free `RetainedObject` to destroy once `serial` completes (or immediately
    /// outside the mutex if `serial` already completed or device is lost).
    pub(crate) fn retire_at(&self, shared: &VulkanDeviceShared, serial: u64, obj: RetainedObject) {
        if serial == 0 || shared.is_hardware_lost() {
            release_retained(shared, vec![obj]);
            return;
        }
        let immediate = {
            let mut state = lock_unpoison(&self.state);
            if self.last_completed.load(Ordering::Acquire) >= serial || shared.is_hardware_lost() {
                let guard = matches!(obj, RetainedObject::Callback(_))
                    .then(|| self.begin_active_retire_locked(&mut state, serial));
                Some((obj, guard))
            } else {
                state.retained.push(serial, vec![obj]);
                None
            }
        };
        if let Some((item, _guard)) = immediate {
            release_retained(shared, vec![item]);
        }
    }

    pub fn poll_completed(&self, shared: &VulkanDeviceShared) -> Result<u64, VulkanError> {
        self.poll_completed_up_to(shared, u64::MAX)
    }

    pub fn poll_completed_up_to(&self, shared: &VulkanDeviceShared, max_serial: u64) -> Result<u64, VulkanError> {
        if shared.is_hardware_lost() {
            let drained = lock_unpoison(&self.state).retained.drain_all();
            release_retained(shared, drained);
            return Err(VulkanError::DeviceLost);
        }

        let poll_res: Result<(u64, Vec<RetainedObject>, Option<ActiveRetireGuard<'_>>), (VulkanError, Vec<RetainedObject>)> = {
            let mut state = lock_unpoison(&self.state);
            let completed_res: Result<u64, VulkanError> = match &mut state.backend {
                SyncBackend::Timeline { semaphore } => {
                    // SAFETY: `semaphore` is a live timeline semaphore on `shared.raw`.
                    unsafe { shared.raw.get_semaphore_counter_value(*semaphore) }
                        .map_err(|e| VulkanError::from_vk("vkGetSemaphoreCounterValue", e))
                }
                SyncBackend::FenceRing { free_fences, in_flight } => {
                    let mut done = self.last_completed.load(Ordering::Acquire);
                    let mut err_out = None;
                    while let Some(&(serial, ref slot)) = in_flight.front() {
                        if serial > max_serial { break; }
                        // SAFETY: `slot.raw` is a live in-flight fence on `shared.raw`.
                        match unsafe { shared.raw.get_fence_status(slot.raw) } {
                            Ok(true) => {
                                let (_, s) = in_flight.pop_front().unwrap();
                                free_fences.push(s);
                                done = done.max(serial);
                            }
                            Ok(false) => break,
                            Err(err) => {
                                err_out = Some(VulkanError::from_vk("vkGetFenceStatus", err));
                                break;
                            }
                        }
                    }
                    match err_out {
                        Some(e) => {
                            self.advance_completed(done);
                            Err(e)
                        }
                        None => Ok(done),
                    }
                }
            };
            match completed_res {
                Ok(completed) => {
                    let capped = completed.min(max_serial);
                    self.advance_completed(capped);
                    let min_serial = state.retained.min_serial().unwrap_or(capped);
                    let batch = state.retained.take_completed(capped);
                    let guard = batch
                        .iter()
                        .any(|obj| matches!(obj, RetainedObject::Callback(_)))
                        .then(|| self.begin_active_retire_locked(&mut state, min_serial));
                    Ok((capped, batch, guard))
                }
                Err(err) => {
                    let drained = if matches!(err, VulkanError::DeviceLost) {
                        shared.mark_hardware_lost_locked();
                        state.retained.drain_all()
                    } else {
                        Vec::new()
                    };
                    Err((err, drained))
                }
            }
        };
        let (completed, to_release, _retire_guard) = match poll_res {
            Ok(triple) => triple,
            Err((err, drained)) => {
                if !drained.is_empty() {
                    release_retained(shared, drained);
                }
                if matches!(err, VulkanError::DeviceLost) {
                    shared.notify_hardware_lost();
                }
                return Err(err);
            }
        };
        release_retained(shared, to_release);
        Ok(completed)
    }

    pub fn wait_for_serial(
        &self, shared: &VulkanDeviceShared, target_serial: u64, timeout: Option<Duration>,
    ) -> Result<bool, VulkanError> {
        if shared.is_lost() {
            if shared.is_hardware_lost() { self.drain_hardware_lost(shared); }
            return Err(VulkanError::DeviceLost);
        }
        let deadline = timeout.and_then(|d| rune_core::time::now().checked_add(d));
        if target_serial == 0 || self.last_completed.load(Ordering::Acquire) >= target_serial {
            let _ = self.poll_completed_up_to(shared, target_serial)?;
            return Ok(target_serial == 0 || self.wait_active_retires(target_serial, deadline));
        }
        let timeout_ns = timeout
            .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(u64::MAX);

        let wait_target = {
            let state = lock_unpoison(&self.state);
            match &state.backend {
                SyncBackend::Timeline { semaphore } => WaitTarget::Timeline { semaphore: *semaphore },
                SyncBackend::FenceRing { in_flight, .. } => {
                    // P0-8: pin every waited `FenceSlot` under `state` lock before releasing it!
                    let slots: Vec<Arc<FenceSlot>> = in_flight
                        .iter()
                        .filter(|&&(s, _)| s <= target_serial)
                        .map(|(_, slot)| {
                            slot.active_waiters.fetch_add(1, Ordering::AcqRel);
                            Arc::clone(slot)
                        })
                        .collect();
                    WaitTarget::Fences(FenceWaitGuard { slots })
                }
            }
        };

        match wait_target {
            WaitTarget::Timeline { semaphore } => {
                let sems = [semaphore];
                let vals = [target_serial];
                let info = vk::SemaphoreWaitInfo { semaphore_count: 1, p_semaphores: sems.as_ptr(), p_values: vals.as_ptr(), ..Default::default() };
                // SAFETY: `semaphore` is a live timeline semaphore on `shared.raw`.
                let res = unsafe { shared.raw.wait_semaphores(&info, timeout_ns) };
                match res {
                    Ok(()) => {
                        let _ = self.poll_completed_up_to(shared, target_serial)?;
                        Ok(self.wait_active_retires(target_serial, deadline))
                    }
                    Err(vk::Result::TIMEOUT) => Ok(false),
                    Err(err) => {
                        let mapped = VulkanError::from_vk("vkWaitSemaphores", err);
                        if matches!(mapped, VulkanError::DeviceLost) { self.mark_and_drain_hardware_lost(shared); }
                        Err(mapped)
                    }
                }
            }
            WaitTarget::Fences(guard) => {
                if !guard.slots.is_empty() {
                    let raw_fences: Vec<vk::Fence> = guard.slots.iter().map(|s| s.raw).collect();
                    // SAFETY: every fence in `raw_fences` is pinned by `guard.slots` (`active_waiters > 0`).
                    let wait_res = unsafe { shared.raw.wait_for_fences(&raw_fences, true, timeout_ns) };
                    drop(guard);
                    match wait_res {
                        Ok(()) => {}
                        Err(vk::Result::TIMEOUT) => return Ok(false),
                        Err(err) => {
                            let mapped = VulkanError::from_vk("vkWaitForFences", err);
                            if matches!(mapped, VulkanError::DeviceLost) { self.mark_and_drain_hardware_lost(shared); }
                            return Err(mapped);
                        }
                    }
                }
                let _ = self.poll_completed_up_to(shared, target_serial)?;
                Ok(self.wait_active_retires(target_serial, deadline))
            }
        }
    }

    /// Keeps `obj` queued without immediate destruction until a confirmed idle drain or device teardown.
    pub(crate) fn defer_retire(&self, shared: &VulkanDeviceShared, obj: RetainedObject) {
        if shared.is_hardware_lost() { release_retained(shared, vec![obj]); return; }
        lock_unpoison(&self.state).retained.push_deferred(obj);
    }

    /// Waits for pending GPU work (including queued `vkQueuePresentKHR`) and destroys every
    /// retired `VkSwapchainKHR` associated with `surface`. If waiting fails with a non-device-loss
    /// error, leaves swapchains safely queued rather than destroying them while present may run.
    pub(crate) fn drain_surface_swapchains(&self, shared: &VulkanDeviceShared, surface: vk::SurfaceKHR) {
        if !super::surface::wait_graphics_queue_idle(shared) { return; }
        let max_serial = {
            let state = lock_unpoison(&self.state);
            state.retained.max_serial_matching(|obj| {
                matches!(obj, RetainedObject::SwapchainGen(r) if r.surface_raw() == surface)
            })
        };
        if !shared.is_hardware_lost() {
            if let Some(serial) = max_serial.filter(|&s| s > 0) {
                self.wait_for_serial(shared, serial, Some(Duration::from_secs(5))).ok();
            }
        }
        let matching = {
            let mut state = lock_unpoison(&self.state);
            state.retained.take_matching(|obj| {
                matches!(obj, RetainedObject::SwapchainGen(r) if r.surface_raw() == surface)
            })
        };
        release_retained(shared, matching);
    }

    /// Drains GPU work and destroys retained objects and sync primitives. Returns `true` when the
    /// queue/device is confirmed idle or hardware-lost (safe to destroy the parent `VkDevice`), or
    /// `false` if waiting failed with a non-device-loss error and live GPU objects were leaked.
    #[must_use]
    pub(crate) fn shutdown(&self, shared: &VulkanDeviceShared) -> bool {
        if !super::surface::wait_graphics_queue_idle(shared) {
            // Non-device-loss idle wait failure: leak pending retained objects (including deferred
            // swapchains + `Arc<VulkanSurfaceHandle>`), semaphores, and fences so neither child
            // handles nor `VkDevice` are destroyed while presentation/GPU work may still run.
            core::mem::forget(lock_unpoison(&self.state).retained.drain_all());
            return false;
        }
        if !shared.is_hardware_lost() {
            let target = self.last_submitted.load(Ordering::Acquire);
            if target > 0 { self.wait_for_serial(shared, target, Some(Duration::from_secs(5))).ok(); }
        }
        let (drained, sem_to_destroy, fences_to_destroy) = {
            let mut state = lock_unpoison(&self.state);
            let drained = state.retained.drain_all();
            let mut sem = None;
            let mut fences = Vec::new();
            match &mut state.backend {
                SyncBackend::Timeline { semaphore, .. } => {
                    if *semaphore != vk::Semaphore::null() {
                        sem = Some(core::mem::replace(semaphore, vk::Semaphore::null()));
                    }
                }
                SyncBackend::FenceRing { free_fences, in_flight } => {
                    fences.extend(free_fences.drain(..).map(|s| s.raw));
                    while let Some((_, s)) = in_flight.pop_front() { fences.push(s.raw); }
                }
            }
            (drained, sem, fences)
        };
        release_retained(shared, drained);
        if let Some(sem) = sem_to_destroy {
            // SAFETY: queue is idle or device lost.
            unsafe { shared.raw.destroy_semaphore(sem) };
        }
        for fence in fences_to_destroy {
            // SAFETY: queue is idle or device lost.
            unsafe { shared.raw.destroy_fence(fence) };
        }
        true
    }

    fn drain_hardware_lost(&self, shared: &VulkanDeviceShared) {
        let drained = lock_unpoison(&self.state).retained.drain_all();
        if !drained.is_empty() { release_retained(shared, drained); }
    }

    fn mark_and_drain_hardware_lost(&self, shared: &VulkanDeviceShared) {
        let drained = {
            let mut state = lock_unpoison(&self.state);
            shared.mark_hardware_lost_locked();
            state.retained.drain_all()
        };
        if !drained.is_empty() { release_retained(shared, drained); }
        shared.notify_hardware_lost();
    }

    fn advance_completed(&self, completed: u64) {
        let mut cur = self.last_completed.load(Ordering::Relaxed);
        while completed > cur {
            match self.last_completed.compare_exchange_weak(cur, completed, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => break,
                Err(obs) => cur = obs,
            }
        }
    }
}

enum WaitTarget {
    Timeline { semaphore: vk::Semaphore },
    Fences(FenceWaitGuard),
}

/// Drops or recycles cycle-free `RetainedObject`s strictly outside any sync or pool mutex.
pub(crate) fn release_retained(shared: &VulkanDeviceShared, resources: Vec<RetainedObject>) {
    for item in resources {
        match item {
            RetainedObject::CommandPool(pool) => shared.recycle_command_pool(pool),
            RetainedObject::UploadSlabPin(slab) => shared.upload_ring.unpin_slab(&shared.raw, &shared.allocator, &slab),
            RetainedObject::Buffer { raw, allocation } => {
                // SAFETY: submission using `raw` has completed (or device is lost).
                unsafe { shared.raw.destroy_buffer(raw) };
                // SAFETY: `alloc` belongs to `shared.allocator` on live `shared.raw`.
                if let Some(alloc) = allocation { unsafe { shared.allocator.free(&shared.raw, alloc) }; }
            }
            RetainedObject::Image { raw, allocation } => {
                // SAFETY: submission using `raw` has completed (or device is lost).
                unsafe { shared.raw.destroy_image(raw) };
                // SAFETY: `alloc` belongs to `shared.allocator` on live `shared.raw`.
                if let Some(alloc) = allocation { unsafe { shared.allocator.free(&shared.raw, alloc) }; }
            }
            RetainedObject::ImageView(view) => {
                // SAFETY: submission using `view` has completed.
                unsafe { shared.raw.destroy_image_view(view) };
            }
            RetainedObject::Sampler(sampler) => {
                // SAFETY: submission using `sampler` has completed.
                unsafe { shared.raw.destroy_sampler(sampler) };
            }
            RetainedObject::DescriptorSet { pool_id, set } => {
                shared.descriptor_arena.free(&shared.raw, pool_id, set);
            }
            RetainedObject::Pipeline(pipe) => {
                // SAFETY: submission using `pipe` has completed.
                unsafe { shared.raw.destroy_pipeline(pipe) };
            }
            RetainedObject::Semaphore(sem) => {
                // SAFETY: submission using `sem` has completed.
                unsafe { shared.raw.destroy_semaphore(sem) };
            }
            RetainedObject::QueryPool(qp) => {
                // SAFETY: submission using `qp` has completed.
                unsafe { shared.raw.destroy_query_pool(qp) };
            }
            RetainedObject::SwapchainGen(retired) => retired.destroy(shared),
            RetainedObject::Callback(cb) => cb(),
        }
    }
}
