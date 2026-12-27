//! Direct Vulkan queue submission (`VulkanQueue`), lazy device-local texture zero-initialization,
//! submission-ordered layout fixups, mapped-buffer rejection, and deferred map scheduling.

use std::sync::Arc;

use rune_alloc::{SmallBuf, SmallVec};

use crate::types::{
    BufferAsyncError, COPY_BYTES_PER_ROW_ALIGNMENT, Extent3d, Origin3d, TextureAspect,
    TextureDimension,
};
use crate::vulkan::buffer::{UploadRef, UploadSlab, UploadSliceGuard, VulkanBuffer};
use crate::vulkan::command::{
    SubresourceTransition, VulkanCommandBuffer, VulkanCommandEncoder,
};
use crate::vulkan::device::{VulkanDeviceShared, VulkanTexture, VulkanTextureInner};
use crate::vulkan::query::QueryStateOp;
use crate::vulkan::swapchain::VulkanSurfaceTexture;
use crate::vulkan::texture::initial_texture_layout;
use crate::vulkan::vk_ffi as vk;
use crate::vulkan::{
    VulkanError, check_same_device, lock_unpoison, state_for_layout, texture_aspect_flags,
};

use super::pending_init::{self, InitTouch, SkippedPendingInits};
use super::pending_writes::{self, ClearPendingSerialGuard, PendingSlot, PendingWrites, WorkDoneCallback};
use super::{RetainedObject, SubmitSignal, fixup, has_stale_swapchain_ref, release_retained_one};

const ZERO_INIT_STRIP_BYTES: u64 = 256 * 1024;
pub(super) const INLINE_SUBMIT_SCRATCH: usize = 8;
const INLINE_DEFERRED_CALLBACKS: usize = 4;

pub(crate) type DeferredCallbacks = SmallBuf<Box<dyn FnOnce()>, INLINE_DEFERRED_CALLBACKS>;

#[derive(Clone, Copy, Debug)]
pub struct VulkanQueueWait {
    pub semaphore: vk::Semaphore,
    pub value: Option<u64>,
    pub stage_mask: vk::PipelineStageFlags,
}

#[derive(Clone)]
pub struct VulkanQueue {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pending_writes: Option<Arc<PendingWrites>>,
}

impl Drop for VulkanQueue {
    fn drop(&mut self) { pending_writes::drop_queue_pending(&self.shared, &mut self.pending_writes); }
}

impl VulkanQueue {
    pub(crate) fn new(shared: Arc<VulkanDeviceShared>) -> Self {
        super::trim::register_device(&shared);
        let pending_writes = Some(shared.pending_writes.attach());
        Self { shared, pending_writes }
    }

    #[inline]
    fn pending(&self) -> &PendingWrites {
        self.pending_writes.as_deref().expect("VulkanQueue pending writes active before Drop")
    }

    /// Stages an external binary or timeline `VkSemaphore` wait (e.g. `vk_sync_fd.rs` `SYNC_FD`)
    /// consumed by the next submission (including automatic pending-write flushes).
    pub fn queue_add_wait_semaphore(&self, semaphore: vk::Semaphore, value: Option<u64>, stage_mask: vk::PipelineStageFlags) {
        self.shared.pending_writes.push_wait(VulkanQueueWait { semaphore, value, stage_mask });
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
        pending_writes::write_buffer(&self.shared, self.pending(), buffer, offset, data)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn write_texture(
        &self, dst: &VulkanTexture, mip_level: u32, origin: Origin3d, data: &[u8],
        bytes_per_row: u32, rows_per_image: u32, extent: Extent3d,
    ) -> Result<u64, VulkanError> {
        self.write_texture_aspect(dst, mip_level, origin, TextureAspect::All, data, bytes_per_row, rows_per_image, extent)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn write_texture_aspect(
        &self, dst: &VulkanTexture, mip_level: u32, origin: Origin3d, aspect: TextureAspect,
        data: &[u8], bytes_per_row: u32, rows_per_image: u32, extent: Extent3d,
    ) -> Result<u64, VulkanError> {
        pending_writes::write_texture(&self.shared, self.pending(), dst, mip_level, origin, aspect, data, bytes_per_row, rows_per_image, extent)
    }

    /// Atomically submits `command_buffers` with cross-device validation (P0-5), mapped-buffer
    /// rejection (P0-2), submission-ordered layout fixups (P1-1), and cycle-free retirement (P1-4).
    pub fn submit(&self, mut cbs: Vec<VulkanCommandBuffer>) -> Result<u64, VulkanError> {
        let (res, callbacks) = self.submit_inner(&mut cbs, &mut [], false);
        drop(cbs);
        run_callbacks(callbacks);
        res
    }

    /// Single-command-buffer fast path for [`Self::submit`] avoiding a 1-element `Vec` allocation.
    pub fn submit_one(&self, cb: VulkanCommandBuffer) -> Result<u64, VulkanError> {
        let mut cbs = [cb];
        let (res, callbacks) = self.submit_inner(&mut cbs, &mut [], false);
        drop(cbs);
        run_callbacks(callbacks);
        res
    }

    /// Frame-bound submission pairing `target`'s acquire-wait and present-signal semaphores
    /// strictly to this submission (P0-7, P1-3).
    pub fn submit_for_surface(&self, cbs: Vec<VulkanCommandBuffer>, target: &mut VulkanSurfaceTexture) -> Result<u64, VulkanError> {
        self.submit_for_surfaces(cbs, &mut [target])
    }

    /// Frame-bound submission pairing touched swapchain targets' semaphores to this submission (P0-2).
    pub fn submit_for_surfaces(&self, cbs: Vec<VulkanCommandBuffer>, targets: &mut [&mut VulkanSurfaceTexture]) -> Result<u64, VulkanError> {
        let (res, callbacks) = self.submit_for_surfaces_deferred(cbs, targets);
        run_callbacks(callbacks);
        res
    }

    /// Like [`Self::submit_for_surfaces`], but returns immediate user callbacks (rejected/failed
    /// deferred maps and device-lost notification) so callers can drop surface-slot locks first.
    pub(crate) fn submit_for_surfaces_deferred(
        &self, cbs: Vec<VulkanCommandBuffer>, targets: &mut [&mut VulkanSurfaceTexture],
    ) -> (Result<u64, VulkanError>, DeferredCallbacks) {
        self.submit_for_surfaces_with_mode(cbs, targets, true)
    }

    /// Like [`Self::submit_for_surfaces_deferred`], letting intermediate multi-submit batches
    /// (`signal_present = false`) consume each target's acquire semaphore without signaling its
    /// present semaphore until the frame is actually presented.
    pub(crate) fn submit_for_surfaces_with_mode(
        &self,
        mut cbs: Vec<VulkanCommandBuffer>,
        targets: &mut [&mut VulkanSurfaceTexture],
        signal_present: bool,
    ) -> (Result<u64, VulkanError>, DeferredCallbacks) {
        for t in targets.iter() {
            if let Err(err) = check_same_device(&self.shared, &t.generation.device) {
                return (Err(err), fail_cbs(&mut cbs));
            }
        }
        let result = self.submit_inner(&mut cbs, targets, signal_present);
        drop(cbs);
        result
    }

    fn submit_inner(
        &self,
        command_buffers: &mut [VulkanCommandBuffer],
        surface_targets: &mut [&mut VulkanSurfaceTexture],
        signal_present: bool,
    ) -> (Result<u64, VulkanError>, DeferredCallbacks) {
        let (res, callbacks) = submit_shared(
            &self.shared, self.pending(), command_buffers, surface_targets, signal_present, false,
        );
        (res.map(|opt| opt.unwrap_or_else(|| self.shared.sync.last_submitted_serial())), callbacks)
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + Send + Sync + 'static) {
        pending_writes::on_submitted_work_done(&self.shared, self.pending(), callback);
    }
}

pub(super) fn submit_shared(
    shared: &Arc<VulkanDeviceShared>,
    pending_writes: &PendingWrites,
    command_buffers: &mut [VulkanCommandBuffer],
    surface_targets: &mut [&mut VulkanSurfaceTexture],
    signal_present: bool,
    only_if_pending: bool,
) -> (Result<Option<u64>, VulkanError>, DeferredCallbacks) {
    if pending_writes::is_device_lost(shared) {
        let mut callbacks = fail_cbs(command_buffers);
        if shared.pending_writes.has_pending() {
            pending_writes::extend_callbacks(&mut callbacks, pending_writes.discard(shared));
        }
        return (Err(VulkanError::DeviceLost), callbacks);
    }
    let same_device = command_buffers.iter().try_for_each(|cb| {
        check_same_device(shared, &cb.shared)?;
        cb.uses
            .deferred_maps
            .iter()
            .try_for_each(|(buf, _, _, _)| check_same_device(shared, &buf.inner.shared))
    });
    if let Err(err) = same_device {
        return (Err(err), fail_cbs(command_buffers));
    }

    // Declared before `submit_guard` so Rust's LIFO drop order releases `submit_lock` strictly
    // before dropping any encoder, preamble, `init_cb`, `pending_cb`, `pending_inits`,
    // `retained`, or `extra_slabs` (including on early `Err` returns and panic unwinds). Callers
    // drop `command_buffers` after `submit_shared` returns (also strictly outside `submit_lock`).
    let mut pending_inits: SmallBuf<Arc<VulkanTextureInner>, INLINE_SUBMIT_SCRATCH> = SmallBuf::new();
    let (mut init_encoder, mut init_cb): (Option<VulkanCommandEncoder>, Option<VulkanCommandBuffer>) = (None, None);
    let (mut pending_enc, mut pending_cb): (Option<VulkanCommandEncoder>, Option<VulkanCommandBuffer>) = (None, None);
    let (mut discarded_pending, mut pending_work_done): (Option<PendingSlot>, Vec<WorkDoneCallback>) = (None, Vec::new());
    let mut preambles: SmallBuf<Option<VulkanCommandBuffer>, INLINE_SUBMIT_SCRATCH> = SmallBuf::new();
    let mut deferred_encoders: SmallBuf<VulkanCommandEncoder, INLINE_SUBMIT_SCRATCH> = SmallBuf::new();
    let mut retained: SmallBuf<RetainedObject, INLINE_SUBMIT_SCRATCH> = SmallBuf::new();
    let mut extra_slabs: SmallBuf<Arc<UploadSlab>, INLINE_SUBMIT_SCRATCH> = SmallBuf::new();
    let submit_guard = lock_unpoison(&shared.submit_lock);

    if pending_writes::is_device_lost(shared) {
        let (slot, done) = pending_writes::take_discard_locked(shared, pending_writes);
        (discarded_pending, pending_work_done) = (slot, done);
        drop((submit_guard, discarded_pending));
        return (Err(VulkanError::DeviceLost), fail_with_work_done(command_buffers, pending_work_done));
    }
    // P0-2: reject submission if ANY referenced buffer (direct or via bind group) is mapped/pending.
    // Checked before taking `pending_writes` so a rejected user CB leaves staged writes intact.
    let has_mapped = command_buffers.iter().any(|cb| {
        cb.uses.buffers.iter().any(|b| b.inner.is_mapped_or_pending())
            || cb.uses.bind_groups.iter().any(|bg| {
                bg.inner.bound_buffers.iter().any(|b| b.inner.is_mapped_or_pending())
            })
    });
    if has_mapped {
        drop(submit_guard);
        return (Err(VulkanError::BufferMapped), fail_cbs(command_buffers));
    }
    if command_buffers.iter().any(has_stale_swapchain_ref) {
        drop(submit_guard);
        return (Err(VulkanError::InvalidArgument("command buffer references a swapchain surface texture that is no longer active")), fail_cbs(command_buffers));
    }

    let mut pending_guard = ClearPendingSerialGuard::disarmed(&shared.pending_writes);
    let pending_reserved = match pending_writes::take_and_finish_pending(
        shared, pending_writes, &mut pending_enc, &mut pending_cb, &mut pending_work_done, &mut pending_guard,
    ) {
        Ok(reserved) => reserved,
        Err(err) => {
            drop((pending_guard, submit_guard));
            return (Err(err), fail_with_work_done(command_buffers, pending_work_done));
        }
    };
    if only_if_pending && pending_cb.is_none() {
        drop((pending_guard, submit_guard));
        return (Ok(None), SmallBuf::new());
    }

    {
        let mut guard = lock_unpoison(&shared.pending_init_textures);
        if !guard.is_empty() {
            pending_inits.extend(guard.drain(..).filter_map(|w| w.upgrade()));
        }
    }
    let pending_offset = usize::from(pending_cb.is_some());
    let has_image_transitions = pending_cb.as_ref().is_some_and(|cb| !cb.uses.image_transitions.is_empty())
        || command_buffers.iter().any(|cb| !cb.uses.image_transitions.is_empty());
    let skipped_inits = if !pending_inits.is_empty() && has_image_transitions {
        pending_init::collect_skipped_pending_inits(
            pending_inits.iter().map(|t| Arc::as_ptr(t).addr()),
            pending_cb.iter().chain(command_buffers.iter()).map(|cb| {
                (
                    cb.uses.has_raw_vk_cmd(),
                    cb.uses.image_transitions.iter().map(|tr| InitTouch {
                        tex_key: Arc::as_ptr(&tr.texture.inner).addr(),
                        first_use_full_overwrite: tr.first_use_full_overwrite,
                    }),
                )
            }),
        )
    } else {
        SkippedPendingInits::empty()
    };
    let needs_init_cb = !pending_inits.is_empty()
        && (skipped_inits.is_empty()
            || pending_inits.iter().any(|t| !skipped_inits.contains(Arc::as_ptr(t).addr())));
    // P1-1: build optional lazy-init CB, interleaved per-CB layout fixup preambles, and sync signal.
    let prepared = (|| {
        if needs_init_cb {
            init_cb = Some(build_pending_texture_init_cb(shared, &pending_inits, &skipped_inits, &mut init_encoder)?);
        }
        let has_buffer_checks = pending_cb.iter().chain(command_buffers.iter()).any(|cb| cb.uses.has_transfer_writes);
        if has_image_transitions || has_buffer_checks {
            fixup::build_interleaved_layout_fixups(
                shared, pending_cb.as_ref(), command_buffers, &skipped_inits, &mut preambles, &mut deferred_encoders,
            )?;
        }
        shared.sync.prepare_submit(&shared.raw)
    })();
    let (serial, signal) = match prepared {
        Ok(pair) => pair,
        Err(err) => {
            restore_pending_inits(shared, &pending_inits);
            pending_writes::restore_pending_on_err(
                shared, pending_writes, &mut pending_cb, &mut pending_work_done, &mut pending_guard, pending_reserved, &err,
            );
            drop((pending_guard, submit_guard));
            return (Err(err), fail_with_work_done(command_buffers, pending_work_done));
        }
    };

    let preamble_count = preambles.iter().filter(|p| p.is_some()).count();
    let mut raw_cbs: SmallVec<vk::CommandBuffer, INLINE_SUBMIT_SCRATCH> = SmallVec::with_capacity(
        command_buffers.len() + pending_offset + preamble_count + usize::from(init_cb.is_some()),
    );
    if let Some(ref mut icb) = init_cb {
        push_raw_cb(&mut raw_cbs, &mut extra_slabs, &mut retained, None, icb, true);
    }
    if let Some(ref mut pcb) = pending_cb {
        // Keep `pcb.pool` attached until `vkQueueSubmit` succeeds so recoverable failures can restore it intact.
        let pre = preambles.get_mut(0).and_then(Option::as_mut);
        push_raw_cb(&mut raw_cbs, &mut extra_slabs, &mut retained, pre, pcb, false);
    }
    for (idx, cb) in command_buffers.iter_mut().enumerate() {
        let pre = preambles.get_mut(idx + pending_offset).and_then(Option::as_mut);
        push_raw_cb(&mut raw_cbs, &mut extra_slabs, &mut retained, pre, cb, true);
    }
    for slab in shared.upload_ring.seal_pending_pins_iter(&extra_slabs) {
        retained.push(RetainedObject::UploadSlabPin(slab));
    }

    let staged_waits = shared.pending_writes.take_waits();
        let wait_cap = staged_waits.len() + surface_targets.len().saturating_mul(2);
        let mut wait_sems: SmallVec<vk::Semaphore, INLINE_SUBMIT_SCRATCH> =
            SmallVec::with_capacity(wait_cap);
        let mut wait_stages: SmallVec<vk::PipelineStageFlags, INLINE_SUBMIT_SCRATCH> =
            SmallVec::with_capacity(wait_cap);
        let mut wait_vals: SmallVec<u64, INLINE_SUBMIT_SCRATCH> = SmallVec::with_capacity(wait_cap);
        let mut has_timeline_wait = false;
        for w in &staged_waits {
            wait_sems.push(w.semaphore);
            wait_stages.push(w.stage_mask);
            wait_vals.push(w.value.unwrap_or(0));
            has_timeline_wait |= w.value.is_some();
        }
        let sig_cap = if signal_present { surface_targets.len() } else { 0 } + 1;
        let mut sig_sems: SmallVec<vk::Semaphore, INLINE_SUBMIT_SCRATCH> =
            SmallVec::with_capacity(sig_cap);
        let mut sig_vals: SmallVec<u64, INLINE_SUBMIT_SCRATCH> = SmallVec::with_capacity(sig_cap);
        for target in surface_targets.iter() {
            if !target.acquire_consumed {
                wait_sems.push(target.acquire_semaphore());
                wait_stages.push(vk::PipelineStageFlags::ALL_COMMANDS);
                wait_vals.push(0);
            }
            if signal_present {
                let present_sem = target.present_semaphore();
                if target.present_signaled && !target.presented {
                    wait_sems.push(present_sem);
                    wait_stages.push(vk::PipelineStageFlags::TOP_OF_PIPE);
                    wait_vals.push(0);
                }
                sig_sems.push(present_sem);
                sig_vals.push(0);
            }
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
        let mut tl_info = vk::TimelineSemaphoreSubmitInfo {
            wait_semaphore_value_count: wait_vals.len() as u32,
            p_wait_semaphore_values: wait_vals.as_ptr(),
            signal_semaphore_value_count: sig_vals.len() as u32,
            p_signal_semaphore_values: sig_vals.as_ptr(),
            ..Default::default()
        };
        let mut submit_info = vk::SubmitInfo {
            wait_semaphore_count: wait_sems.len() as u32,
            p_wait_semaphores: wait_sems.as_ptr(),
            p_wait_dst_stage_mask: wait_stages.as_ptr(),
            command_buffer_count: raw_cbs.len() as u32,
            p_command_buffers: raw_cbs.as_ptr(),
            signal_semaphore_count: sig_sems.len() as u32,
            p_signal_semaphores: sig_sems.as_ptr(),
            ..Default::default()
        };
        if needs_timeline {
            // SAFETY: `submit_info` and `tl_info` have Vulkan headers and stay live across `vkQueueSubmit`.
            unsafe { vk::push_next(&mut submit_info, &mut tl_info) };
        }

    let submit_res = {
        let _q_guard = lock_unpoison(&shared.queue_lock);
        // SAFETY: serialized by `queue_lock`; all handles are live and verified on this device.
        unsafe { shared.raw.queue_submit(shared.graphics_queue, &[submit_info], fence) }
    };

    match submit_res {
        Ok(()) => {
            // Commit per-subresource global layouts and stamp `last_used_serial` ONLY on success!
            if let Some(ref mut icb) = init_cb {
                icb.uses.mark_all_used(serial);
            }
            if let Some(ref mut pcb) = pending_cb {
                apply_final_image_states(&pcb.uses.image_transitions);
                pcb.uses.mark_all_used(serial);
                if let Some(pool) = pcb.pool.take() { retained.push(RetainedObject::CommandPool(pool)); }
            }
            let mut immediate_fail_maps: DeferredCallbacks = SmallBuf::new();
            let mut has_work_done = false;
            for cb in command_buffers.iter_mut() {
                apply_final_image_states(&cb.uses.image_transitions);
                for op in &cb.uses.query_ops {
                    match op {
                        QueryStateOp::Reset { query_set, range } => query_set.apply_reset(range),
                        QueryStateOp::Write { query_set, index } => query_set.apply_write(*index),
                    }
                }
                cb.uses.mark_all_used(serial);
                for (buf, mode, range, callback) in cb.uses.deferred_maps.drain(..) {
                    match buf.schedule_map_at_locked(serial, mode, range, callback) {
                        Ok(obj) => retained.push(obj),
                        Err(fail) => immediate_fail_maps.push(fail),
                    }
                }
                has_work_done |= !cb.uses.work_done.is_empty();
            }
            if !pending_work_done.is_empty() || has_work_done {
                // Drain after every CB's deferred maps so map callbacks fire before work-done, and
                // fire earlier deferred queue callbacks ahead of newer CB-attached ones.
                for done in pending_work_done.drain(..) { retained.push(RetainedObject::Callback(done)); }
                for cb in command_buffers.iter_mut() {
                    for done in cb.uses.work_done.drain(..) { retained.push(RetainedObject::Callback(done)); }
                }
            }
            for target in surface_targets.iter_mut() {
                target.record_submit_consumption(serial, signal_present);
            }
            if pending_reserved != 0 && serial > pending_reserved {
                shared.pending_writes.record_remap(pending_reserved, serial, shared.sync.last_completed_serial());
            }
            shared.sync.commit_submit(signal, retained.into_vec());
            drop((pending_guard, submit_guard));
            // Drop all scratch/resource containers strictly outside `submit_lock` and pool locks.
            drop((extra_slabs, deferred_encoders, preambles, pending_cb, pending_enc, discarded_pending, pending_work_done, init_cb, init_encoder, pending_inits));
            (Ok(Some(serial)), immediate_fail_maps)
        }
        Err(err) => {
            shared.sync.rollback_submit(signal);
            restore_pending_inits(shared, &pending_inits);
            let mapped = VulkanError::from_vk("vkQueueSubmit", err);
            let is_lost = matches!(mapped, VulkanError::DeviceLost);
            if is_lost { shared.mark_hardware_lost_locked(); } else { shared.record_error(); }
            if !is_lost && !pending_writes::is_device_lost(shared) {
                shared.pending_writes.restore_waits_front(staged_waits);
            }
            pending_writes::restore_pending_on_err(
                shared, pending_writes, &mut pending_cb, &mut pending_work_done, &mut pending_guard, pending_reserved, &mapped,
            );
            // P1-5 & P1-6: release `submit_lock` BEFORE dropping failed resources or running callbacks.
            drop((pending_guard, submit_guard));
            for item in retained { release_retained_one(shared, item); }
            drop((extra_slabs, deferred_encoders, preambles, pending_cb, pending_enc, discarded_pending, init_cb, init_encoder, pending_inits));
            let mut callbacks = fail_with_work_done(command_buffers, pending_work_done);
            if is_lost {
                let shared = Arc::clone(shared);
                callbacks.push(Box::new(move || shared.notify_hardware_lost()));
            }
            (Err(mapped), callbacks)
        }
    }
}

fn push_raw_cb(
    raw_cbs: &mut SmallVec<vk::CommandBuffer, INLINE_SUBMIT_SCRATCH>,
    extra_slabs: &mut SmallBuf<Arc<UploadSlab>, INLINE_SUBMIT_SCRATCH>,
    retained: &mut SmallBuf<RetainedObject, INLINE_SUBMIT_SCRATCH>,
    preamble: Option<&mut VulkanCommandBuffer>,
    cb: &mut VulkanCommandBuffer,
    take_pool: bool,
) {
    if let Some(pre) = preamble {
        raw_cbs.push(pre.raw);
        if let Some(pool) = pre.pool.take() { retained.push(RetainedObject::CommandPool(pool)); }
    }
    raw_cbs.push(cb.raw);
    extra_slabs.extend(cb.uses.upload_slabs.iter().cloned());
    if take_pool { if let Some(pool) = cb.pool.take() { retained.push(RetainedObject::CommandPool(pool)); } }
}

fn fail_with_work_done(command_buffers: &mut [VulkanCommandBuffer], done: Vec<WorkDoneCallback>) -> DeferredCallbacks {
    let mut callbacks = fail_cbs(command_buffers);
    pending_writes::extend_callbacks(&mut callbacks, done);
    callbacks
}

fn restore_pending_inits(
    shared: &VulkanDeviceShared,
    inits: &SmallBuf<Arc<VulkanTextureInner>, INLINE_SUBMIT_SCRATCH>,
) {
    if !inits.is_empty() {
        lock_unpoison(&shared.pending_init_textures).extend(inits.iter().map(Arc::downgrade));
    }
}

pub(super) fn run_callbacks(callbacks: DeferredCallbacks) {
    for callback in callbacks {
        callback();
    }
}

fn fail_cbs(command_buffers: &mut [VulkanCommandBuffer]) -> DeferredCallbacks {
    let mut callbacks: DeferredCallbacks = SmallBuf::new();
    for cb in command_buffers {
        cb.uses.work_done.clear();
        for (_, _, _, callback) in cb.uses.deferred_maps.drain(..) {
            callbacks.push(Box::new(move || callback(Err(BufferAsyncError))));
        }
    }
    callbacks
}

fn build_pending_texture_init_cb(
    shared: &Arc<VulkanDeviceShared>,
    textures: &SmallBuf<Arc<VulkanTextureInner>, INLINE_SUBMIT_SCRATCH>,
    skipped: &SkippedPendingInits,
    deferred_encoder: &mut Option<VulkanCommandEncoder>,
) -> Result<VulkanCommandBuffer, VulkanError> {
    debug_assert!(deferred_encoder.is_none());
    let enc = deferred_encoder.insert(VulkanCommandEncoder::new(shared)?);
    let mut zero_buf: Option<UploadRef> = None;
    for tex in textures {
        if !skipped.is_empty() && skipped.contains(Arc::as_ptr(tex).addr()) {
            continue;
        }
        let range = vk::ImageSubresourceRange {
            aspect_mask: texture_aspect_flags(tex.format, TextureAspect::All),
            base_mip_level: 0,
            level_count: tex.mip_level_count,
            base_array_layer: 0,
            layer_count: tex.array_layer_count,
        };
        let to_dst = vk::ImageMemoryBarrier {
            src_access_mask: vk::AccessFlags::empty(),
            dst_access_mask: vk::AccessFlags::TRANSFER_WRITE,
            old_layout: vk::ImageLayout::UNDEFINED,
            new_layout: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
            image: tex.raw,
            subresource_range: range,
            ..Default::default()
        };
        // SAFETY: `tex` is kept alive in `enc.uses.textures` and `enc.active` is recording.
        unsafe {
            enc.pipeline_barrier_raw(
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                &[],
                &[],
                &[to_dst],
            );
        }
        if tex.format.is_depth_stencil_format() {
            let val = vk::ClearDepthStencilValue { depth: 0.0, stencil: 0 };
            // SAFETY: depth/stencil image is in `TRANSFER_DST_OPTIMAL` and retained below.
            unsafe {
                shared.raw.cmd_clear_depth_stencil_image(
                    enc.active,
                    tex.raw,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &val,
                    &[range],
                );
            }
            enc.record_cmd(1);
        } else if tex.format.is_compressed() {
            record_compressed_zero_init(shared, enc, tex, &mut zero_buf)?;
        } else if tex.format.is_multi_planar_format() {
            return Err(VulkanError::Unsupported(
                "multi-planar textures cannot be lazily zero-initialized",
            ));
        } else {
            let val = vk::ClearColorValue { uint32: [0; 4] };
            // SAFETY: color image is in `TRANSFER_DST_OPTIMAL` and retained below.
            unsafe {
                shared.raw.cmd_clear_color_image(
                    enc.active,
                    tex.raw,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &val,
                    &[range],
                );
            }
            enc.record_cmd(1);
        }
        let init_layout = initial_texture_layout(tex.usage);
        if init_layout != vk::ImageLayout::TRANSFER_DST_OPTIMAL {
            let dst = state_for_layout(init_layout);
            let to_init = vk::ImageMemoryBarrier {
                src_access_mask: vk::AccessFlags::TRANSFER_WRITE,
                dst_access_mask: dst.access,
                old_layout: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                new_layout: init_layout,
                src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                image: tex.raw,
                subresource_range: range,
                ..Default::default()
            };
            // SAFETY: `tex` is retained below and transitions into its seeded `init_layout`.
            unsafe {
                enc.pipeline_barrier_raw(
                    vk::PipelineStageFlags::TRANSFER,
                    dst.stage,
                    &[],
                    &[],
                    &[to_init],
                );
            }
        }
        enc.uses.textures.push(VulkanTexture { inner: Arc::clone(tex) });
    }
    let mut cb = enc.finish_in_place()?;
    cb.uses.image_transitions.clear();
    Ok(cb)
}

fn record_compressed_zero_init(
    shared: &Arc<VulkanDeviceShared>,
    enc: &mut VulkanCommandEncoder,
    tex: &VulkanTextureInner,
    zero_buf: &mut Option<UploadRef>,
) -> Result<(), VulkanError> {
    let (bw, bh) = tex.format.block_dimensions();
    let block_bytes = u64::from(tex.format.block_copy_size(None).unwrap_or(16).max(1));
    let is_3d = tex.dimension == TextureDimension::D3;
    let mut regions: SmallVec<vk::BufferImageCopy, 4> = SmallVec::new();
    for mip in 0..tex.mip_level_count {
        let mip_ext = tex.extent.mip_level_size(mip, tex.dimension);
        let blocks_x = mip_ext.width.div_ceil(bw);
        let blocks_y = mip_ext.height.div_ceil(bh);
        let row_bytes = u64::from(blocks_x).saturating_mul(block_bytes).max(1);
        if zero_buf.as_ref().is_none_or(|b| b.size < row_bytes) {
            let strip_size = ZERO_INIT_STRIP_BYTES.max(row_bytes);
            let (uref, mut slice) = shared.upload_ring.alloc_slice(
                &shared.raw,
                &shared.allocator,
                strip_size,
                u64::from(COPY_BYTES_PER_ROW_ALIGNMENT),
            )?;
            slice.fill(0);
            slice.flush()?;
            enc.uses.upload_slabs.push(Arc::clone(&uref.slab));
            *zero_buf = Some(uref);
        }
        let uref = zero_buf.as_ref().expect("allocated above");
        let rows_per_strip = u32::try_from((uref.size / row_bytes).max(1)).unwrap_or(u32::MAX);
        let slices = if is_3d {
            mip_ext.depth_or_array_layers.max(1)
        } else {
            tex.array_layer_count.max(1)
        };
        regions.clear();
        for z in 0..slices {
            let mut by = 0u32;
            while by < blocks_y {
                let chunk_rows = (blocks_y - by).min(rows_per_strip);
                let y = by * bh;
                let h = (chunk_rows * bh).min(mip_ext.height.saturating_sub(y));
                regions.push(vk::BufferImageCopy {
                    buffer_offset: uref.offset,
                    buffer_row_length: 0,
                    buffer_image_height: 0,
                    image_subresource: vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: mip,
                        base_array_layer: if is_3d { 0 } else { z },
                        layer_count: 1,
                    },
                    image_offset: vk::Offset3D { x: 0, y: y as i32, z: if is_3d { z as i32 } else { 0 } },
                    image_extent: vk::Extent3D { width: mip_ext.width, height: h, depth: 1 },
                });
                by += chunk_rows;
            }
        }
        if !regions.is_empty() {
            // SAFETY: `uref` is zeroed, flushed, and pinned; `tex.raw` is in `TRANSFER_DST_OPTIMAL`.
            unsafe {
                shared.raw.cmd_copy_buffer_to_image(
                    enc.active,
                    uref.buffer,
                    tex.raw,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &regions,
                );
            }
            enc.record_cmd(1);
        }
    }
    Ok(())
}

/// Submits an empty batch waiting on signaled binary `wait_sems` at `TOP_OF_PIPE` to consume them
/// on discarded, dropped, or early-rejected swapchain frames (`VUID-00067`).
pub(crate) fn submit_empty_drain(
    dev: &VulkanDeviceShared,
    wait_sems: &[vk::Semaphore],
) -> Result<u64, VulkanError> {
    let wait_stages: SmallVec<vk::PipelineStageFlags, INLINE_SUBMIT_SCRATCH> =
        core::iter::repeat_n(vk::PipelineStageFlags::TOP_OF_PIPE, wait_sems.len()).collect();
    let wait_vals: SmallVec<u64, INLINE_SUBMIT_SCRATCH> =
        core::iter::repeat_n(0, wait_sems.len()).collect();
    let (res, hardware_lost) = {
        let _sub = lock_unpoison(&dev.submit_lock);
        match dev.sync.prepare_submit(&dev.raw) {
            Err(err) => {
                let lost = matches!(err, VulkanError::DeviceLost);
                if lost { dev.mark_hardware_lost_locked(); }
                (Err(err), lost)
            }
            Ok((serial, signal)) => {
                let mut sig_sems: SmallVec<vk::Semaphore, INLINE_SUBMIT_SCRATCH> = SmallVec::new();
                let mut sig_vals: SmallVec<u64, INLINE_SUBMIT_SCRATCH> = SmallVec::new();
                let fence = match &signal {
                    SubmitSignal::Timeline { semaphore, value } => {
                        sig_sems.push(*semaphore);
                        sig_vals.push(*value);
                        vk::Fence::null()
                    }
                    SubmitSignal::Fence { slot, .. } => slot.raw,
                };
                let mut tl = vk::TimelineSemaphoreSubmitInfo {
                    wait_semaphore_value_count: wait_vals.len() as u32,
                    p_wait_semaphore_values: wait_vals.as_ptr(),
                    signal_semaphore_value_count: sig_vals.len() as u32,
                    p_signal_semaphore_values: sig_vals.as_ptr(),
                    ..Default::default()
                };
                let mut info = vk::SubmitInfo {
                    wait_semaphore_count: wait_sems.len() as u32,
                    p_wait_semaphores: wait_sems.as_ptr(),
                    p_wait_dst_stage_mask: wait_stages.as_ptr(),
                    signal_semaphore_count: sig_sems.len() as u32,
                    p_signal_semaphores: sig_sems.as_ptr(),
                    ..Default::default()
                };
                if matches!(signal, SubmitSignal::Timeline { .. }) {
                    // SAFETY: `info`, `tl`, and wait/signal slices stay live across `vkQueueSubmit`.
                    unsafe { vk::push_next(&mut info, &mut tl) };
                }
                let q_res = {
                    let _q = lock_unpoison(&dev.queue_lock);
                    // SAFETY: minimal empty submit consuming signaled acquire/present semaphores.
                    unsafe { dev.raw.queue_submit(dev.graphics_queue, &[info], fence) }
                };
                match q_res {
                    Ok(()) => {
                        dev.sync.commit_submit(signal, Vec::new());
                        (Ok(serial), false)
                    }
                    Err(err) => {
                        dev.sync.rollback_submit(signal);
                        let mapped = VulkanError::from_vk("vkQueueSubmit", err);
                        let lost = matches!(mapped, VulkanError::DeviceLost);
                        if lost { dev.mark_hardware_lost_locked(); }
                        (Err(mapped), lost)
                    }
                }
            }
        }
    };
    if hardware_lost {
        dev.notify_hardware_lost();
    }
    res
}

fn apply_final_image_states(transitions: &[SubresourceTransition]) {
    for tr in transitions {
        let idx = tr.texture.inner.subresource_index(tr.mip, tr.layer);
        if let Some(slot) = lock_unpoison(&tr.texture.inner.subresource_states).get_mut(idx) {
            *slot = tr.final_state;
        }
        if let Some(valid) = tr.final_valid_aspects {
            tr.texture.inner.set_transient_valid_aspects(tr.mip, tr.layer, valid);
        }
    }
}
