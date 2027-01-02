//! GPU progress tracking (`VulkanSync`), waiter-pinned pooled `VkFence` ring fallback (P0-8),
//! cycle-free `RetainedObject` retirement (P1-4), submission-ordered layout reconciliation (P1-1),
//! mapped-buffer submit rejection (P0-2), and frame-bound swapchain submission (P1-3).

use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use core::time::Duration;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::retire::{CallbackRetireGuard, CallbackRetireTracker, run_sorted_batches};

use super::vk_ffi as vk;
use super::{VulkanError, lock_unpoison, try_lock_unpoison};
use super::allocator::VulkanAllocation;
use super::buffer::UploadSlab;
use super::command::VulkanCommandPool;
use super::device::VulkanDeviceShared;
use super::swapchain::SwapchainRetired;

pub(crate) mod fixup;
mod handles;
pub(crate) mod pending_init;
#[cfg(test)]
mod pending_init_tests;
mod pending_writes;
#[cfg(test)]
mod pending_writes_tests;
pub(crate) mod present_plan;
mod submit;
#[cfg(test)]
mod tests;
mod trim;
#[cfg(test)]
mod trim_tests;
mod write_plan;

pub(crate) use pending_writes::{
    PendingWritesSlot, discard_pending_writes_shared, flush_pending_writes_for_present,
    flush_pending_writes_shared, lock_submit_after_pending_flush, resolve_wait_target,
};
pub(crate) use {present_plan::PresentSignalMode, submit::submit_empty_drain};
pub use submit::{VkExternalSignal, VkExternalWait, VkSubmitError, VulkanQueue, VulkanQueueWait};

/// Cycle-free raw GPU handle kept alive until its submission serial finishes on the GPU (P1-4).
///
/// Raw-handle variants never hold `Arc<VulkanDeviceShared>`; `Callback` is drained on handle drop.
pub enum RetainedObject {
    CommandPool(VulkanCommandPool),
    UploadSlabPin(Arc<UploadSlab>),
    Buffer { raw: vk::Buffer, allocation: Option<VulkanAllocation> },
    Image { raw: vk::Image, allocation: Option<VulkanAllocation> },
    ImageView(vk::ImageView),
    Sampler(vk::Sampler),
    SamplerYcbcrConversion(vk::SamplerYcbcrConversion),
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

    pub(crate) fn take_completed_batches(&mut self, completed_serial: u64) -> Vec<(u64, Vec<RetainedObject>)> {
        let mut out = Vec::new();
        while self.entries.front().is_some_and(|&(s, _)| s <= completed_serial) {
            if let Some(entry) = self.entries.pop_front() { out.push(entry); }
        }
        out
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
    Timeline { semaphore: vk::Semaphore },
    FenceRing { free_fences: Vec<Arc<FenceSlot>>, in_flight: VecDeque<(u64, Arc<FenceSlot>)> },
}

struct SyncState {
    backend: SyncBackend,
    retired_framebuffers: Vec<(u64, vk::Framebuffer)>,
    retired_image_views: Vec<(u64, vk::ImageView)>,
    retained: RetainedResources,
}

type CompletedPoll<'a> = (u64, Vec<(u64, Vec<RetainedObject>)>, Option<CallbackRetireGuard<'a>>, Option<InFlightGuard<'a>>);

pub(crate) enum SubmitSignal {
    Timeline { semaphore: vk::Semaphore, value: u64 },
    Fence { slot: Arc<FenceSlot>, serial: u64 },
}

/// Per-device GPU timeline and resource retirement coordinator.
pub struct VulkanSync {
    last_submitted: AtomicU64,
    last_completed: AtomicU64,
    // Count of retired framebuffers currently queued in `state.retired_framebuffers` or mid-destroy
    // under `fb_destroy_lock`, letting steady-state polls and view drops skip `fb_destroy_lock`.
    retired_fb_in_flight: AtomicUsize,
    // Count of retired `VkImageView`s queued in `state.retired_image_views` or mid-destroy under
    // `iv_destroy_lock`; keeps steady-state polls and swapchain drains lock-free when zero.
    retired_iv_in_flight: AtomicUsize,
    // Serializes draining + `vkDestroyImageView` / `vkDestroyFramebuffer` outside `state` so
    // concurrent `VkSwapchainKHR` / `VkImageView` teardown waits for mid-flight child destroys.
    // Lock order: `iv_destroy_lock` -> `fb_destroy_lock` -> `state` (never held across callbacks
    // or nested with `FramebufferCache::state`).
    iv_destroy_lock: Mutex<()>,
    fb_destroy_lock: Mutex<()>,
    state: Mutex<SyncState>,
    callback_retires: CallbackRetireTracker,
    handles: handles::HandleCounts,
    trim: trim::TrimState,
}

impl VulkanSync {
    /// Creates a `VulkanSync` in `FenceRing` fallback mode without issuing Vulkan calls.
    #[must_use]
    pub fn new_fence_ring() -> Self {
        let backend = SyncBackend::FenceRing { free_fences: Vec::new(), in_flight: VecDeque::new() };
        Self { last_submitted: AtomicU64::new(0), last_completed: AtomicU64::new(0), retired_fb_in_flight: AtomicUsize::new(0), retired_iv_in_flight: AtomicUsize::new(0), iv_destroy_lock: Mutex::new(()), fb_destroy_lock: Mutex::new(()), state: Mutex::new(SyncState { backend, retired_framebuffers: Vec::new(), retired_image_views: Vec::new(), retained: RetainedResources::default() }), callback_retires: CallbackRetireTracker::default(), handles: handles::HandleCounts::new(), trim: trim::TrimState::new() }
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
        Ok(Self { last_submitted: AtomicU64::new(0), last_completed: AtomicU64::new(0), retired_fb_in_flight: AtomicUsize::new(0), retired_iv_in_flight: AtomicUsize::new(0), iv_destroy_lock: Mutex::new(()), fb_destroy_lock: Mutex::new(()), state: Mutex::new(SyncState { backend: SyncBackend::Timeline { semaphore }, retired_framebuffers: Vec::new(), retired_image_views: Vec::new(), retained: RetainedResources::default() }), callback_retires: CallbackRetireTracker::default(), handles: handles::HandleCounts::new(), trim: trim::TrimState::new() })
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

    /// Publishes `last_submitted` after `vkQueueSubmit` succeeds (P1-5); returns if prior callback-free work existed.
    pub(crate) fn commit_submit(&self, signal: SubmitSignal, retained: Vec<RetainedObject>) -> bool {
        let mut state = lock_unpoison(&self.state);
        let had_prior = state.has_callback_free_work();
        let serial = match signal {
            SubmitSignal::Timeline { value, .. } => value,
            SubmitSignal::Fence { slot, serial } => {
                if let SyncBackend::FenceRing { in_flight, .. } = &mut state.backend { in_flight.push_back((serial, slot)); }
                serial
            }
        };
        state.retained.push(serial, retained);
        self.last_submitted.store(serial, Ordering::Release); self.trim.cancel(serial);
        had_prior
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
        let immediate = if serial == 0 || shared.is_hardware_lost() {
            Some((obj, None))
        } else {
            let mut state = lock_unpoison(&self.state);
            if self.last_completed.load(Ordering::Acquire) >= serial || shared.is_hardware_lost() {
                let guard = matches!(obj, RetainedObject::Callback(_))
                    .then(|| self.callback_retires.begin(serial));
                Some((obj, guard))
            } else {
                state.retained.push(serial, vec![obj]);
                None
            }
        };
        if let Some((item, _guard)) = immediate {
            if matches!(item, RetainedObject::SwapchainGen(_)) {
                self.flush_views_and_framebuffers(shared, (!shared.is_hardware_lost()).then_some(serial));
            }
            release_retained_one(shared, item);
        }
    }

    /// Enqueues a retired `VkFramebuffer` without invoking `vkDestroyFramebuffer` (safe to call
    /// while holding `FramebufferCache::state`). Returns `true` when `fb` is already eligible for
    /// immediate destruction via [`Self::flush_framebuffers`] once the caller releases its lock.
    pub(crate) fn enqueue_framebuffer_retire(
        &self,
        serial: u64,
        fb: vk::Framebuffer,
        is_lost: impl FnOnce() -> bool,
    ) -> bool {
        let mut state = lock_unpoison(&self.state);
        state.retired_framebuffers.push((serial, fb));
        self.retired_fb_in_flight.fetch_add(1, Ordering::Release);
        serial == 0 || is_lost() || self.last_completed.load(Ordering::Acquire) >= serial
    }

    /// Destroys queued `VkFramebuffer`s eligible at or before `max_serial` (or all queued entries
    /// when `max_serial` is `None` or the device is hardware-lost). Must not be called while
    /// holding `FramebufferCache::state` or `self.state`.
    pub(crate) fn flush_framebuffers(&self, shared: &VulkanDeviceShared, max_serial: Option<u64>) {
        self.flush_framebuffers_with(max_serial, || shared.is_hardware_lost(), |fb| {
            // SAFETY: submission referencing `fb` has completed (or queue is idle / device is lost).
            unsafe { shared.raw.destroy_framebuffer(fb) };
        });
    }

    pub(crate) fn flush_framebuffers_with(
        &self,
        max_serial: Option<u64>,
        is_lost: impl Fn() -> bool,
        mut destroy_fb: impl FnMut(vk::Framebuffer),
    ) {
        if self.retired_fb_in_flight.load(Ordering::Acquire) == 0 { return; }
        let _destroy_guard = lock_unpoison(&self.fb_destroy_lock);
        let ready = {
            let mut state = lock_unpoison(&self.state);
            take_or_drain(&mut state.retired_framebuffers, max_serial, &self.last_completed, &is_lost)
        };
        if !ready.is_empty() {
            let _dec = InFlightGuard(&self.retired_fb_in_flight, ready.len());
            for fb in ready { destroy_fb(fb); }
        }
    }

    /// Destroys queued `VkImageView`s eligible at or before `max_serial` (or all when `None` or
    /// lost), flushing dependent framebuffers before any view and serializing against swapchains.
    pub(crate) fn flush_image_views_with(
        &self,
        max_serial: Option<u64>,
        is_lost: impl Fn() -> bool,
        destroy_fb: impl FnMut(vk::Framebuffer),
        mut destroy_view: impl FnMut(vk::ImageView),
    ) {
        if self.retired_iv_in_flight.load(Ordering::Acquire) == 0 { return; }
        let _iv_guard = lock_unpoison(&self.iv_destroy_lock);
        let ready = {
            let mut state = lock_unpoison(&self.state);
            take_or_drain(&mut state.retired_image_views, max_serial, &self.last_completed, &is_lost)
        };
        if !ready.is_empty() {
            let _dec = InFlightGuard(&self.retired_iv_in_flight, ready.len());
            // Pop `ready` first so any framebuffer enqueued ahead of a popped view is destroyed first.
            self.flush_framebuffers_with(max_serial, &is_lost, destroy_fb);
            for iv in ready { destroy_view(iv); }
        }
    }

    fn flush_views_and_framebuffers(&self, shared: &VulkanDeviceShared, max_serial: Option<u64>) {
        self.flush_image_views_with(
            max_serial,
            || shared.is_hardware_lost(),
            |fb| {
                // SAFETY: submission referencing `fb` completed (or queue is idle / device is lost).
                unsafe { shared.raw.destroy_framebuffer(fb) };
            },
            |iv| {
                // SAFETY: submission using `iv` completed (or queue is idle / device is lost) and
                // every dependent framebuffer queued at `<= max_serial` was already destroyed.
                unsafe { shared.raw.destroy_image_view(iv) };
            },
        );
        self.flush_framebuffers(shared, max_serial);
    }

    /// Retires a `VkImageView`, serialized against both `vkDestroyFramebuffer` and `vkDestroySwapchainKHR`.
    pub(crate) fn retire_image_view_at(&self, shared: &VulkanDeviceShared, serial: u64, view: vk::ImageView) {
        let immediate = {
            let mut state = lock_unpoison(&self.state);
            state.retired_image_views.push((serial, view));
            self.retired_iv_in_flight.fetch_add(1, Ordering::Release);
            serial == 0 || shared.is_hardware_lost() || self.last_completed.load(Ordering::Acquire) >= serial
        };
        if immediate {
            self.flush_views_and_framebuffers(shared, (!shared.is_hardware_lost()).then_some(serial));
        }
    }

    #[cfg(test)]
    pub(crate) fn retire_image_view_at_with(
        &self,
        serial: u64,
        view: vk::ImageView,
        is_lost: impl Fn() -> bool,
        destroy_fb: impl FnMut(vk::Framebuffer),
        destroy_view: impl FnMut(vk::ImageView),
    ) {
        let immediate = {
            let mut state = lock_unpoison(&self.state);
            state.retired_image_views.push((serial, view));
            self.retired_iv_in_flight.fetch_add(1, Ordering::Release);
            serial == 0 || is_lost() || self.last_completed.load(Ordering::Acquire) >= serial
        };
        if immediate {
            self.flush_image_views_with((!is_lost()).then_some(serial), is_lost, destroy_fb, destroy_view);
        }
    }

    #[cfg(test)]
    pub(crate) fn drain_completed_for_test(
        &self,
        completed: u64,
        mut destroy_fb: impl FnMut(vk::Framebuffer),
        mut destroy_view: impl FnMut(vk::ImageView),
    ) {
        let batches = {
            let mut state = lock_unpoison(&self.state);
            self.advance_completed(completed);
            state.retained.take_completed_batches(completed)
        };
        self.flush_image_views_with(Some(completed), || false, &mut destroy_fb, &mut destroy_view);
        self.flush_framebuffers_with(Some(completed), || false, destroy_fb);
        for (_, batch) in batches {
            for item in batch {
                if let RetainedObject::ImageView(view) = item { destroy_view(view); }
            }
        }
    }

    pub fn poll_completed(&self, shared: &VulkanDeviceShared) -> Result<u64, VulkanError> {
        self.poll_completed_up_to(shared, u64::MAX)
    }

    pub fn poll_completed_up_to(&self, shared: &VulkanDeviceShared, max_serial: u64) -> Result<u64, VulkanError> { self.poll_completed_inner(shared, max_serial, true).map(Option::unwrap_or_default) }
    fn poll_completed_inner(&self, shared: &VulkanDeviceShared, max_serial: u64, run_callbacks: bool) -> Result<Option<u64>, VulkanError> {
        if shared.is_hardware_lost() {
            if run_callbacks { self.drain_hardware_lost(shared); }
            return Err(VulkanError::DeviceLost);
        }

        let poll_res: Result<CompletedPoll<'_>, (VulkanError, Vec<RetainedObject>)> = {
            let Some(mut state) = (if run_callbacks { Some(lock_unpoison(&self.state)) } else { try_lock_unpoison(&self.state) }) else { return Ok(None); };
            let Some(max_serial) = (if run_callbacks { Some(max_serial) } else { state.retained.trim_reap_cap().map(|cap| max_serial.min(cap)) }) else { return Ok(Some(self.last_completed.load(Ordering::Acquire))); };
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
                    let batches = state.retained.take_completed_batches(capped);
                    let guard = batches.iter().find(|(_, b)| b.iter().any(|o| matches!(o, RetainedObject::Callback(_)))).map(|(s, _)| self.callback_retires.begin(*s));
                    let reap_guard = self.trim.begin_reap(!batches.is_empty()); Ok((capped, batches, guard, reap_guard))
                }
                Err(err) => {
                    let drained = if run_callbacks && matches!(err, VulkanError::DeviceLost) {
                        shared.mark_hardware_lost_locked();
                        state.retained.drain_all()
                    } else {
                        Vec::new()
                    };
                    Err((err, drained))
                }
            }
        };
        let (completed, to_release, retire_guard, reap_guard) = match poll_res {
            Ok(tuple) => tuple,
            Err((err, drained)) => {
                if run_callbacks && matches!(err, VulkanError::DeviceLost) { self.flush_views_and_framebuffers(shared, None); }
                if !drained.is_empty() { release_retained(shared, drained); }
                if run_callbacks && matches!(err, VulkanError::DeviceLost) { shared.notify_hardware_lost(); }
                return Err(err);
            }
        };
        self.flush_views_and_framebuffers(shared, Some(completed));
        run_sorted_batches(retire_guard, to_release, |b| b.iter().any(|o| matches!(o, RetainedObject::Callback(_))), |b| release_retained(shared, b)); drop(reap_guard);
        if run_callbacks { self.finish_pending_trim(shared); } Ok(Some(completed))
    }

    pub fn wait_for_serial(
        &self, shared: &VulkanDeviceShared, target_serial: u64, timeout: Option<Duration>,
    ) -> Result<bool, VulkanError> {
        let deadline = timeout.and_then(|d| rune_core::time::now().checked_add(d));
        if !self.wait_for_serial_fence_only(shared, target_serial, timeout)? { return Ok(false); }
        Ok(target_serial == 0 || self.callback_retires.wait(target_serial, deadline))
    }

    /// Waits for GPU completion through `target_serial` and reaps locally ready objects without
    /// blocking on callbacks already executing on other threads (safe under internal surface locks).
    pub(crate) fn wait_for_serial_fence_only(
        &self, shared: &VulkanDeviceShared, target_serial: u64, timeout: Option<Duration>,
    ) -> Result<bool, VulkanError> {
        if shared.is_lost() {
            if shared.is_hardware_lost() { self.drain_hardware_lost(shared); }
            return Err(VulkanError::DeviceLost);
        }
        if target_serial == 0 || self.last_completed.load(Ordering::Acquire) >= target_serial {
            let _ = self.poll_completed_up_to(shared, target_serial)?;
            return Ok(true);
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
                    Ok(()) => { let _ = self.poll_completed_up_to(shared, target_serial)?; Ok(true) }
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
                Ok(true)
            }
        }
    }

    /// Keeps `obj` queued without immediate destruction until a confirmed idle drain or device teardown.
    pub(crate) fn defer_retire(&self, shared: &VulkanDeviceShared, obj: RetainedObject) {
        let immediate = if shared.is_hardware_lost() {
            Some(obj)
        } else {
            let mut state = lock_unpoison(&self.state);
            if shared.is_hardware_lost() { Some(obj) } else { state.retained.push_deferred(obj); None }
        };
        if let Some(item) = immediate {
            if matches!(item, RetainedObject::SwapchainGen(_)) {
                self.flush_views_and_framebuffers(shared, None);
            }
            release_retained_one(shared, item);
        }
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
                self.wait_for_serial_fence_only(shared, serial, Some(Duration::from_secs(5))).ok();
            } else if self.retired_iv_in_flight.load(Ordering::Acquire) > 0
                || self.retired_fb_in_flight.load(Ordering::Acquire) > 0
            {
                self.poll_completed(shared).ok();
            }
        }
        let matching = {
            let mut state = lock_unpoison(&self.state);
            state.retained.take_matching(|obj| {
                matches!(obj, RetainedObject::SwapchainGen(r) if r.surface_raw() == surface)
            })
        };
        if !matching.is_empty() {
            let cap = (!shared.is_hardware_lost())
                .then_some(self.last_completed.load(Ordering::Acquire).max(max_serial.unwrap_or(0)));
            self.flush_views_and_framebuffers(shared, cap);
            release_retained(shared, matching);
        }
    }

    /// Drains GPU work and destroys retained objects and sync primitives. Returns `true` when the
    /// queue/device is confirmed idle or hardware-lost (safe to destroy the parent `VkDevice`), or
    /// `false` if waiting failed with a non-device-loss error and live GPU objects were leaked.
    #[must_use]
    pub(crate) fn shutdown(&self, shared: &VulkanDeviceShared) -> bool {
        self.trim.unregister();
        if !super::surface::wait_graphics_queue_idle(shared) {
            // Non-device-loss idle wait failure: leak pending retained objects (including deferred
            // swapchains + `Arc<VulkanSurfaceHandle>`), framebuffers, semaphores, and fences so
            // neither child handles nor `VkDevice` are destroyed while work may still run.
            let mut state = lock_unpoison(&self.state);
            core::mem::forget(state.retained.drain_all());
            state.retired_framebuffers.clear();
            state.retired_image_views.clear();
            self.retired_fb_in_flight.store(0, Ordering::Release);
            self.retired_iv_in_flight.store(0, Ordering::Release);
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
        self.flush_views_and_framebuffers(shared, None);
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
        self.flush_views_and_framebuffers(shared, None);
        if !drained.is_empty() { release_retained(shared, drained); }
    }

    fn mark_and_drain_hardware_lost(&self, shared: &VulkanDeviceShared) {
        let drained = {
            let mut state = lock_unpoison(&self.state);
            shared.mark_hardware_lost_locked();
            state.retained.drain_all()
        };
        self.flush_views_and_framebuffers(shared, None);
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

/// Drops or recycles a single cycle-free `RetainedObject` strictly outside any sync or pool mutex.
pub(crate) fn release_retained_one(shared: &VulkanDeviceShared, item: RetainedObject) {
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
        RetainedObject::SamplerYcbcrConversion(conv) => {
            // SAFETY: submission using `conv` and dependent samplers/views has completed.
            unsafe { shared.raw.destroy_sampler_ycbcr_conversion(conv) };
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

struct InFlightGuard<'a>(&'a AtomicUsize, usize);
impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) { self.0.fetch_sub(self.1, Ordering::Release); }
}

fn take_or_drain<T: Copy>(
    queue: &mut Vec<(u64, T)>,
    max_serial: Option<u64>,
    last_completed: &AtomicU64,
    is_lost: &impl Fn() -> bool,
) -> Vec<T> {
    match max_serial {
        Some(cap) if !is_lost() => {
            if queue.is_empty() { return Vec::new(); }
            let ceiling = cap.min(last_completed.load(Ordering::Acquire));
            let mut ready = Vec::new();
            queue.retain(|&(serial, handle)| {
                if serial <= ceiling { ready.push(handle); false } else { true }
            });
            ready
        }
        _ => queue.drain(..).map(|(_, handle)| handle).collect(),
    }
}

#[inline]
pub(crate) fn is_stale_swapchain_inner(inner: &super::device::VulkanTextureInner) -> bool {
    inner.swapchain_frame.as_ref().is_some_and(|(_, live)| !live.load(Ordering::Acquire))
}

pub(crate) fn has_stale_swapchain_ref(cb: &super::command::VulkanCommandBuffer) -> bool {
    let stale_v = |v: &super::descriptors::VulkanTextureView| v.inner.texture.as_ref().is_some_and(|t| is_stale_swapchain_inner(t));
    cb.uses.textures.iter().any(|t| is_stale_swapchain_inner(&t.inner))
        || cb.uses.image_transitions.iter().any(|tr| is_stale_swapchain_inner(&tr.texture.inner))
        || cb.uses.views.iter().any(stale_v)
        || cb.uses.bind_groups.iter().any(|bg| bg.inner.bound_view_layouts.iter().any(|(v, _)| stale_v(v)))
}

/// Drops or recycles cycle-free `RetainedObject`s strictly outside any sync or pool mutex.
pub(crate) fn release_retained(shared: &VulkanDeviceShared, resources: Vec<RetainedObject>) {
    for item in resources { release_retained_one(shared, item); }
}
