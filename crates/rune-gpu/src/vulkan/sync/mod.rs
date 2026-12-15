//! GPU progress tracking (`VulkanSync`), waiter-pinned pooled `VkFence` ring fallback (P0-8),
//! cycle-free `RetainedObject` retirement (P1-4), submission-ordered layout reconciliation (P1-1),
//! mapped-buffer submit rejection (P0-2), and frame-bound swapchain submission (P1-3).

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use core::time::Duration;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ash::vk;

use super::{VulkanError, check_same_device, lock_unpoison};
use super::allocator::VulkanAllocation;
use super::command::{SubresourceTransition, VulkanCommandBuffer, VulkanCommandEncoder, VulkanCommandPool};
use super::device::{TimelineSource, VulkanDeviceShared, VulkanTexture};
use super::readback::{UploadRef, UploadSlab, UploadSliceGuard, VulkanBuffer};
use super::swapchain::{SwapchainRetired, VulkanSurfaceTexture};
use crate::types::{Extent3d, Origin3d};

mod fixup;
#[cfg(test)]
mod tests;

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
        if !resources.is_empty() { self.entries.push_back((serial, resources)); }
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
    Timeline { semaphore: vk::Semaphore, source: TimelineSource },
    FenceRing { free_fences: Vec<Arc<FenceSlot>>, in_flight: VecDeque<(u64, Arc<FenceSlot>)> },
}

struct SyncState {
    backend: SyncBackend,
    retained: RetainedResources,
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
}

impl VulkanSync {
    pub fn new(raw: &ash::Device, timeline: TimelineSource) -> Result<Self, VulkanError> {
        let backend = match timeline {
            TimelineSource::Promoted | TimelineSource::Extension(_) => {
                let mut type_info = vk::SemaphoreTypeCreateInfo::default()
                    .semaphore_type(vk::SemaphoreType::TIMELINE)
                    .initial_value(0);
                let info = vk::SemaphoreCreateInfo::default().push_next(&mut type_info);
                // SAFETY: timeline semaphores were verified enabled on `raw`.
                let semaphore = unsafe { raw.create_semaphore(&info, None) }
                    .map_err(|e| VulkanError::from_vk("vkCreateSemaphore(timeline)", e))?;
                SyncBackend::Timeline { semaphore, source: timeline }
            }
            TimelineSource::None => SyncBackend::FenceRing {
                free_fences: Vec::new(),
                in_flight: VecDeque::new(),
            },
        };
        Ok(Self {
            last_submitted: AtomicU64::new(0),
            last_completed: AtomicU64::new(0),
            state: Mutex::new(SyncState { backend, retained: RetainedResources::default() }),
        })
    }

    #[must_use] pub fn uses_timeline_semaphore(&self) -> bool {
        matches!(lock_unpoison(&self.state).backend, SyncBackend::Timeline { .. })
    }

    #[must_use] pub fn last_submitted_serial(&self) -> u64 { self.last_submitted.load(Ordering::Acquire) }
    #[must_use] pub fn last_completed_serial(&self) -> u64 { self.last_completed.load(Ordering::Acquire) }

    /// Prepares the next serial without publishing `last_submitted` yet (P1-5). Caller MUST hold
    /// `submit_lock`. Only reuses pooled `FenceSlot`s with `active_waiters == 0` (P0-8).
    pub(crate) fn prepare_submit(&self, raw: &ash::Device) -> Result<(u64, SubmitSignal), VulkanError> {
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
                    let f = unsafe { raw.create_fence(&vk::FenceCreateInfo::default(), None) }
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
            if self.last_completed.load(Ordering::Acquire) >= serial {
                Some(obj)
            } else {
                state.retained.push(serial, vec![obj]);
                None
            }
        };
        if let Some(item) = immediate {
            release_retained(shared, vec![item]);
        }
    }

    pub fn poll_completed(&self, shared: &VulkanDeviceShared) -> Result<u64, VulkanError> {
        if shared.is_hardware_lost() {
            let drained = lock_unpoison(&self.state).retained.drain_all();
            release_retained(shared, drained);
            return Err(VulkanError::DeviceLost);
        }

        let poll_res: Result<(u64, Vec<RetainedObject>), VulkanError> = {
            let mut state = lock_unpoison(&self.state);
            let completed_res: Result<u64, VulkanError> = match &mut state.backend {
                SyncBackend::Timeline { semaphore, source } => {
                    query_timeline_value(&shared.raw, *semaphore, source)
                }
                SyncBackend::FenceRing { free_fences, in_flight } => {
                    let mut done = self.last_completed.load(Ordering::Acquire);
                    let mut err_out = None;
                    while let Some(&(serial, ref slot)) = in_flight.front() {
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
                        Some(e) => Err(e),
                        None => Ok(done),
                    }
                }
            };
            match completed_res {
                Ok(completed) => {
                    self.advance_completed(completed);
                    let batch = state.retained.take_completed(completed);
                    Ok((completed, batch))
                }
                Err(err) => {
                    if matches!(err, VulkanError::DeviceLost) {
                        shared.mark_hardware_lost_locked();
                    }
                    Err(err)
                }
            }
        };
        let (completed, to_release) = match poll_res {
            Ok(pair) => pair,
            Err(err) => {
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
        if shared.is_lost() { return Err(VulkanError::DeviceLost); }
        if target_serial == 0 || self.last_completed.load(Ordering::Acquire) >= target_serial {
            let _ = self.poll_completed(shared)?;
            return Ok(true);
        }
        let timeout_ns = timeout
            .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(u64::MAX);

        let wait_target = {
            let state = lock_unpoison(&self.state);
            match &state.backend {
                SyncBackend::Timeline { semaphore, source } => WaitTarget::Timeline {
                    semaphore: *semaphore,
                    promoted: matches!(source, TimelineSource::Promoted),
                },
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
            WaitTarget::Timeline { semaphore, promoted } => {
                let sems = [semaphore];
                let vals = [target_serial];
                let info = vk::SemaphoreWaitInfo::default().semaphores(&sems).values(&vals);
                let res = if promoted {
                    // SAFETY: `semaphore` is a live timeline semaphore on `shared.raw`.
                    unsafe { shared.raw.wait_semaphores(&info, timeout_ns) }
                } else {
                    let state = lock_unpoison(&self.state);
                    match &state.backend {
                        SyncBackend::Timeline { source: TimelineSource::Extension(ext), .. } => {
                            // SAFETY: `VK_KHR_timeline_semaphore` extension loader is live.
                            unsafe { ext.wait_semaphores(&info, timeout_ns) }
                        }
                        _ => Ok(()),
                    }
                };
                match res {
                    Ok(()) => { let _ = self.poll_completed(shared)?; Ok(true) }
                    Err(vk::Result::TIMEOUT) => Ok(false),
                    Err(err) => {
                        let mapped = VulkanError::from_vk("vkWaitSemaphores", err);
                        if matches!(mapped, VulkanError::DeviceLost) { shared.mark_lost(); }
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
                            if matches!(mapped, VulkanError::DeviceLost) { shared.mark_lost(); }
                            return Err(mapped);
                        }
                    }
                }
                let _ = self.poll_completed(shared)?;
                Ok(true)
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
            unsafe { shared.raw.destroy_semaphore(sem, None) };
        }
        for fence in fences_to_destroy {
            // SAFETY: queue is idle or device lost.
            unsafe { shared.raw.destroy_fence(fence, None) };
        }
        true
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
    Timeline { semaphore: vk::Semaphore, promoted: bool },
    Fences(FenceWaitGuard),
}

fn query_timeline_value(raw: &ash::Device, sem: vk::Semaphore, source: &TimelineSource) -> Result<u64, VulkanError> {
    let res = match source {
        // SAFETY: `sem` is a live timeline semaphore on `raw` (Vulkan 1.2+).
        TimelineSource::Promoted => unsafe { raw.get_semaphore_counter_value(sem) },
        // SAFETY: `sem` is a live timeline semaphore on `raw` via `VK_KHR_timeline_semaphore`.
        TimelineSource::Extension(ext) => unsafe { ext.get_semaphore_counter_value(sem) },
        TimelineSource::None => return Ok(0),
    };
    res.map_err(|e| VulkanError::from_vk("vkGetSemaphoreCounterValue", e))
}

/// Drops or recycles cycle-free `RetainedObject`s strictly outside any sync or pool mutex.
pub(crate) fn release_retained(shared: &VulkanDeviceShared, resources: Vec<RetainedObject>) {
    for item in resources {
        match item {
            RetainedObject::CommandPool(pool) => shared.recycle_command_pool(pool),
            RetainedObject::UploadSlabPin(slab) => shared.upload_ring.unpin_slab(&shared.raw, &shared.allocator, &slab),
            RetainedObject::Buffer { raw, allocation } => {
                // SAFETY: submission using `raw` has completed (or device is lost).
                unsafe { shared.raw.destroy_buffer(raw, None) };
                if let Some(alloc) = allocation { shared.allocator.free(&shared.raw, alloc); }
            }
            RetainedObject::Image { raw, allocation } => {
                // SAFETY: submission using `raw` has completed (or device is lost).
                unsafe { shared.raw.destroy_image(raw, None) };
                if let Some(alloc) = allocation { shared.allocator.free(&shared.raw, alloc); }
            }
            RetainedObject::ImageView(view) => {
                // SAFETY: submission using `view` has completed.
                unsafe { shared.raw.destroy_image_view(view, None) };
            }
            RetainedObject::Sampler(sampler) => {
                // SAFETY: submission using `sampler` has completed.
                unsafe { shared.raw.destroy_sampler(sampler, None) };
            }
            RetainedObject::DescriptorSet { pool_id, set } => {
                shared.descriptor_arena.free(&shared.raw, pool_id, set);
            }
            RetainedObject::Pipeline(pipe) => {
                // SAFETY: submission using `pipe` has completed.
                unsafe { shared.raw.destroy_pipeline(pipe, None) };
            }
            RetainedObject::Semaphore(sem) => {
                // SAFETY: submission using `sem` has completed.
                unsafe { shared.raw.destroy_semaphore(sem, None) };
            }
            RetainedObject::QueryPool(qp) => {
                // SAFETY: submission using `qp` has completed.
                unsafe { shared.raw.destroy_query_pool(qp, None) };
            }
            RetainedObject::SwapchainGen(retired) => retired.destroy(shared),
            RetainedObject::Callback(cb) => cb(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct VulkanQueueWait {
    pub semaphore: vk::Semaphore,
    pub value: Option<u64>,
    pub stage_mask: vk::PipelineStageFlags,
}

#[derive(Clone)]
pub struct VulkanQueue {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pending_waits: Arc<Mutex<Vec<VulkanQueueWait>>>,
}

impl VulkanQueue {
    pub(crate) fn new(shared: Arc<VulkanDeviceShared>) -> Self {
        Self {
            shared,
            pending_waits: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Stages an external binary or timeline `VkSemaphore` wait (e.g. `vk_sync_fd.rs` `SYNC_FD`)
    /// consumed by the next submission.
    pub fn queue_add_wait_semaphore(&self, semaphore: vk::Semaphore, value: Option<u64>, stage_mask: vk::PipelineStageFlags) {
        lock_unpoison(&self.pending_waits).push(VulkanQueueWait { semaphore, value, stage_mask });
    }

    /// Alias matching the unified Vulkan interop API.
    pub fn add_vk_wait_semaphore(&self, semaphore: vk::Semaphore, value: Option<u64>, stage_mask: vk::PipelineStageFlags) {
        self.queue_add_wait_semaphore(semaphore, value, stage_mask);
    }

    /// Nanoseconds per GPU timestamp tick reported by `VkPhysicalDeviceLimits::timestampPeriod`.
    #[must_use]
    pub fn get_timestamp_period(&self) -> f32 {
        self.shared.physical_properties.timestamp_period
    }

    pub fn alloc_upload_slice(&self, size: u64, align: u64) -> Result<(UploadRef, UploadSliceGuard<'_>), VulkanError> {
        self.shared.upload_ring.alloc_slice(&self.shared.raw, &self.shared.allocator, size, align)
    }

    pub fn write_buffer(&self, buffer: &VulkanBuffer, offset: u64, data: &[u8]) -> Result<u64, VulkanError> {
        check_same_device(&self.shared, &buffer.inner.shared)?;
        if data.is_empty() { return Ok(self.shared.sync.last_submitted_serial()); }
        let (uref, mut slice) = self.alloc_upload_slice(data.len() as u64, 4)?;
        slice.copy_from_slice(data);
        slice.flush()?;
        let mut enc = VulkanCommandEncoder::new(&self.shared)?;
        enc.copy_upload_to_buffer(&uref, buffer, offset, uref.size)?;
        self.submit(vec![enc.finish()?])
    }

    #[allow(clippy::too_many_arguments)]
    pub fn write_texture(
        &self, dst: &VulkanTexture, mip_level: u32, origin: Origin3d, data: &[u8],
        bytes_per_row: u32, rows_per_image: u32, extent: Extent3d,
    ) -> Result<u64, VulkanError> {
        check_same_device(&self.shared, &dst.inner.shared)?;
        if data.is_empty() { return Ok(self.shared.sync.last_submitted_serial()); }
        let (uref, mut slice) = self.alloc_upload_slice(data.len() as u64, 16)?;
        slice.copy_from_slice(data);
        slice.flush()?;
        let mut enc = VulkanCommandEncoder::new(&self.shared)?;
        enc.copy_upload_to_texture(&uref, bytes_per_row, rows_per_image, dst, mip_level, origin, extent)?;
        self.submit(vec![enc.finish()?])
    }

    /// Atomically submits `command_buffers` with cross-device validation (P0-5), mapped-buffer
    /// rejection (P0-2), submission-ordered layout fixups (P1-1), and cycle-free retirement (P1-4).
    pub fn submit(&self, cbs: Vec<VulkanCommandBuffer>) -> Result<u64, VulkanError> { self.submit_inner(cbs, &mut []) }

    /// Frame-bound submission pairing `target`'s acquire-wait and present-signal semaphores
    /// strictly to this submission (P0-7, P1-3).
    pub fn submit_for_surface(&self, cbs: Vec<VulkanCommandBuffer>, target: &mut VulkanSurfaceTexture) -> Result<u64, VulkanError> {
        self.submit_for_surfaces(cbs, &mut [target])
    }

    /// Frame-bound submission pairing touched swapchain targets' semaphores to this submission (P0-2).
    pub fn submit_for_surfaces(&self, cbs: Vec<VulkanCommandBuffer>, targets: &mut [&mut VulkanSurfaceTexture]) -> Result<u64, VulkanError> {
        for t in targets.iter() { check_same_device(&self.shared, &t.generation.device)?; }
        self.submit_inner(cbs, targets)
    }

    fn submit_inner(
        &self, mut command_buffers: Vec<VulkanCommandBuffer>, surface_targets: &mut [&mut VulkanSurfaceTexture],
    ) -> Result<u64, VulkanError> {
        if self.shared.is_lost() || self.shared.error_hub.is_destroyed_or_lost() { return Err(VulkanError::DeviceLost); }
        for cb in &command_buffers { check_same_device(&self.shared, &cb.shared)?; }

        let submit_guard = lock_unpoison(&self.shared.submit_lock);

        // P0-2: reject submission if ANY referenced buffer (direct or via bind group) is mapped/pending.
        for cb in &command_buffers {
            for buf in &cb.uses.buffers {
                if lock_unpoison(&buf.inner.map_state).is_mapped_or_pending() {
                    return Err(VulkanError::BufferMapped);
                }
            }
            for bg in &cb.uses.bind_groups {
                for buf in &bg.inner.bound_buffers {
                    if lock_unpoison(&buf.inner.map_state).is_mapped_or_pending() {
                        return Err(VulkanError::BufferMapped);
                    }
                }
            }
        }

        // P1-1: build per-CB interleaved preamble fixups reconciling both pre-submit global state
        // and intra-batch transitions across command buffers.
        let mut preambles = fixup::build_interleaved_layout_fixups(&self.shared, &command_buffers)?;
        let (serial, signal) = self.shared.sync.prepare_submit(&self.shared.raw)?;

        let preamble_count = preambles.iter().filter(|p| p.is_some()).count();
        let mut raw_cbs = Vec::with_capacity(command_buffers.len() + preamble_count);
        let mut retained: Vec<RetainedObject> = Vec::new();
        let mut extra_slabs: Vec<Arc<UploadSlab>> = Vec::new();
        for (pre_slot, cb) in preambles.iter_mut().zip(command_buffers.iter_mut()) {
            if let Some(mut pre) = pre_slot.take() {
                raw_cbs.push(pre.raw);
                if let Some(pool) = pre.pool.take() { retained.push(RetainedObject::CommandPool(pool)); }
            }
            raw_cbs.push(cb.raw);
            extra_slabs.extend(cb.uses.upload_slabs.iter().cloned());
            if let Some(pool) = cb.pool.take() { retained.push(RetainedObject::CommandPool(pool)); }
        }
        for slab in self.shared.upload_ring.seal_pending_pins(&extra_slabs) {
            retained.push(RetainedObject::UploadSlabPin(slab));
        }

        let staged_waits = core::mem::take(&mut *lock_unpoison(&self.pending_waits));
        let mut wait_sems = Vec::with_capacity(staged_waits.len() + 1);
        let mut wait_stages = Vec::with_capacity(staged_waits.len() + 1);
        let mut wait_vals = Vec::with_capacity(staged_waits.len() + 1);
        let mut has_timeline_wait = false;
        for w in &staged_waits {
            wait_sems.push(w.semaphore);
            wait_stages.push(w.stage_mask);
            wait_vals.push(w.value.unwrap_or(0));
            has_timeline_wait |= w.value.is_some();
        }
        let mut sig_sems = Vec::with_capacity(2);
        let mut sig_vals = Vec::with_capacity(2);
        for target in surface_targets.iter() {
            if !target.acquire_consumed { wait_sems.push(target.acquire_semaphore()); wait_stages.push(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT); wait_vals.push(0); }
            sig_sems.push(target.present_semaphore()); sig_vals.push(0);
        }

        let fence = match &signal {
            SubmitSignal::Timeline { semaphore, value } => {
                sig_sems.push(*semaphore);
                sig_vals.push(*value);
                vk::Fence::null()
            }
            SubmitSignal::Fence { slot, .. } => slot.raw,
        };
        let needs_timeline = has_timeline_wait || matches!(signal, SubmitSignal::Timeline { .. });
        let mut tl_info = vk::TimelineSemaphoreSubmitInfo::default()
            .wait_semaphore_values(&wait_vals)
            .signal_semaphore_values(&sig_vals);
        let mut submit_info = vk::SubmitInfo::default()
            .wait_semaphores(&wait_sems)
            .wait_dst_stage_mask(&wait_stages)
            .command_buffers(&raw_cbs)
            .signal_semaphores(&sig_sems);
        if needs_timeline { submit_info = submit_info.push_next(&mut tl_info); }

        let submit_res = {
            let _q_guard = lock_unpoison(&self.shared.queue_lock);
            // SAFETY: serialized by `queue_lock`; all handles are live and verified on this device.
            unsafe { self.shared.raw.queue_submit(self.shared.graphics_queue, &[submit_info], fence) }
        };

        match submit_res {
            Ok(()) => {
                // Commit per-subresource global layouts and stamp `last_used_serial` ONLY on success!
                let mut post_maps = Vec::new();
                for cb in &mut command_buffers {
                    apply_final_image_states(&cb.uses.image_transitions);
                    for op in &cb.uses.query_ops {
                        match op {
                            super::query::QueryStateOp::Reset { query_set, range } => query_set.apply_reset(range),
                            super::query::QueryStateOp::Write { query_set, index } => query_set.apply_write(*index),
                        }
                    }
                    cb.uses.mark_all_used(serial);
                    for done in cb.uses.work_done.drain(..) {
                        retained.push(RetainedObject::Callback(done));
                    }
                    post_maps.append(&mut cb.uses.deferred_maps);
                }
                for target in surface_targets.iter_mut() { target.record_submit_consumption(serial); }
                self.shared.sync.commit_submit(signal, retained);
                drop(submit_guard);
                for (buf, mode, range, cb) in post_maps {
                    buf.map_async_range(mode, range, cb);
                }
                // Drop `command_buffers` (and their `EncoderUses` Arcs) strictly outside `submit_lock`!
                drop(command_buffers);
                Ok(serial)
            }
            Err(err) => {
                self.shared.sync.rollback_submit(signal);
                let mapped = VulkanError::from_vk("vkQueueSubmit", err);
                let is_lost = matches!(mapped, VulkanError::DeviceLost);
                if is_lost { self.shared.mark_hardware_lost_locked(); } else { self.shared.record_error(); }
                // P1-5 & P1-6: release `submit_lock` BEFORE dropping failed resources or firing lost callbacks!
                drop(submit_guard);
                release_retained(&self.shared, retained);
                drop(command_buffers);
                if is_lost { self.shared.notify_hardware_lost(); }
                Err(mapped)
            }
        }
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + Send + Sync + 'static) {
        let serial = self.shared.sync.last_submitted_serial();
        self.shared.sync.retire_at(&self.shared, serial, RetainedObject::Callback(Box::new(callback)));
    }
}

fn apply_final_image_states(transitions: &[SubresourceTransition]) {
    for tr in transitions {
        let idx = tr.texture.inner.subresource_index(tr.mip, tr.layer);
        if let Some(slot) = lock_unpoison(&tr.texture.inner.subresource_states).get_mut(idx) {
            *slot = tr.final_state;
        }
    }
}
