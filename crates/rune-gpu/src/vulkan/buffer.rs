//! Concrete `VulkanBuffer` allocation, accessors, and cycle-free GPU retirement (P1-4).
//!
//! Persistently mapped upload-ring types live in `upload_ring` and are re-exported here; CPU
//! mapping and mapped-range lease guards live in `readback`.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use super::allocator::{AllocationKind, MemoryClass, VulkanAllocation};
use super::buffer_hazard::{
    ACCESS_COMPUTE_SHADER, ACCESS_DRAW_INDIRECT, ACCESS_FRAGMENT_SHADER, ACCESS_SHADER_WRITE,
    ACCESS_TRANSFER, ACCESS_TRANSFER_WRITE, ACCESS_VERTEX_INPUT, ACCESS_VERTEX_SHADER,
    AccessGuard, BufferAccessState, PreTransferBarrier, filter_shader_access,
};
use super::command::VulkanCommandEncoder;
use super::copy_check::BufferSpan;
use super::descriptors::VulkanBindGroup;
use super::device::VulkanDeviceShared;
use super::readback::{BufferMapState, MapAsyncCb};
use super::sync::RetainedObject;
use super::vk_ffi as vk;
use super::{VulkanError, lock_unpoison};
use crate::types::{
    BufferAsyncError, BufferDescriptor, BufferUsages, COPY_BUFFER_ALIGNMENT, Label, MapMode,
};

#[path = "upload_ring.rs"]
pub(super) mod upload_ring;
pub use self::upload_ring::{UploadRef, UploadRing, UploadSlab, UploadSliceGuard};

pub(crate) struct VulkanBufferInner {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::Buffer,
    pub(crate) allocation: Option<VulkanAllocation>,
    pub(crate) size: u64,
    pub(crate) usage: BufferUsages,
    pub(crate) map_state: Mutex<BufferMapState>,
    /// Pending `map_async` / `map_buffer_on_submit` callback keyed by `MapGeneration`.
    /// Lock order: `map_state` -> `pending_map_cb` (never held while invoking or dropping the cb).
    pub(crate) pending_map_cb: Mutex<Option<(u64, MapAsyncCb)>>,
    /// Lock-free mirror of `map_state.is_mapped_or_pending()`, updated with `Ordering::Release`
    /// strictly while holding `map_state` and read with `Ordering::Acquire` in `submit_inner`.
    pub(crate) mapped_or_pending: AtomicBool,
    pub(crate) destroyed: AtomicBool,
    pub(crate) last_used_serial: AtomicU64,
    pub(crate) access: BufferAccessState,
    _live: super::query::VkLive,
}

impl AsRef<BufferAccessState> for VulkanBufferInner {
    #[inline]
    fn as_ref(&self) -> &BufferAccessState {
        &self.access
    }
}

/// Per-encoder RAII guard holding one buffer's unsubmitted access bit counts until committed on
/// successful submission or canceled on drop/discard (never drops `Arc` during `commit`).
pub(crate) type RecordedBufferAccess = AccessGuard<VulkanBufferInner>;

#[inline]
pub(crate) fn sync_map_flag(flag: &AtomicBool, state: &BufferMapState) {
    flag.store(state.is_mapped_or_pending(), Ordering::Release);
}

impl VulkanBufferInner {
    pub(crate) fn mark_used(&self, serial: u64) {
        if self.last_used_serial.load(Ordering::Relaxed) < serial {
            self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
        }
    }

    #[inline]
    pub(crate) fn is_mapped_or_pending(&self) -> bool {
        self.mapped_or_pending.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn is_destroyed(&self) -> bool {
        self.destroyed.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn sync_mapped_or_pending(&self, guard: &MutexGuard<'_, BufferMapState>) {
        sync_map_flag(&self.mapped_or_pending, guard);
    }

    /// Extracts the stored pending map callback (optionally matching `expected_gen`).
    /// Callers must hold `map_state` and invoke or drop the returned callback outside all locks.
    pub(crate) fn take_pending_map_cb(&self, expected_gen: Option<u64>) -> Option<MapAsyncCb> {
        let mut slot = lock_unpoison(&self.pending_map_cb);
        if expected_gen.is_none_or(|g| slot.as_ref().is_some_and(|(stored, _)| *stored == g)) {
            slot.take().map(|(_, cb)| cb)
        } else {
            None
        }
    }
}

impl Drop for VulkanBufferInner {
    fn drop(&mut self) {
        let cancelled = self
            .pending_map_cb
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .map(|(_, cb)| cb);
        let used = self.last_used_serial.load(Ordering::Acquire);
        let obj = RetainedObject::Buffer {
            raw: self.raw,
            allocation: self.allocation.take(),
        };
        self.shared.sync.retire_at(&self.shared, used, obj);
        if let Some(cb) = cancelled {
            cb(Err(BufferAsyncError));
        }
    }
}

/// Concrete Vulkan GPU buffer with generation-tagged sound CPU mapping and lease guards.
#[derive(Clone)]
pub struct VulkanBuffer {
    pub(crate) inner: Arc<VulkanBufferInner>,
}

impl VulkanBuffer {
    pub(crate) fn new(
        shared: &Arc<VulkanDeviceShared>,
        desc: &BufferDescriptor<Label<'_>>,
    ) -> Result<Self, VulkanError> {
        if desc.usage.is_empty() {
            return Err(VulkanError::InvalidArgument(
                "buffer usage must not be empty",
            ));
        }
        if !BufferUsages::all().contains(desc.usage) {
            return Err(VulkanError::InvalidArgument(
                "buffer usage contains unknown bits",
            ));
        }
        if desc
            .usage
            .contains(BufferUsages::MAP_READ | BufferUsages::MAP_WRITE)
        {
            return Err(VulkanError::InvalidArgument(
                "buffer cannot combine MAP_READ and MAP_WRITE",
            ));
        }
        if desc.size > shared.limits.max_buffer_size {
            return Err(VulkanError::InvalidArgument(
                "buffer size exceeds max_buffer_size",
            ));
        }
        if desc.mapped_at_creation && !desc.size.is_multiple_of(COPY_BUFFER_ALIGNMENT) {
            return Err(VulkanError::InvalidArgument(
                "mapped_at_creation buffer size must be 4-byte aligned",
            ));
        }
        let size = desc.size;
        let vk_size = size.max(4);
        let class = if desc.usage.contains(BufferUsages::MAP_READ) {
            MemoryClass::HostReadback
        } else if desc.usage.contains(BufferUsages::MAP_WRITE) || desc.mapped_at_creation {
            MemoryClass::HostUpload
        } else {
            MemoryClass::GpuOnly
        };
        let info = vk::BufferCreateInfo {
            size: vk_size,
            usage: super::buffer_usage_to_vk(desc.usage),
            sharing_mode: vk::SharingMode::EXCLUSIVE,
            ..Default::default()
        };
        // SAFETY: `info` has positive size and valid Vulkan buffer usage flags.
        let raw = unsafe { shared.raw.create_buffer(&info) }
            .map_err(|e| VulkanError::from_vk("vkCreateBuffer", e))?;
        // SAFETY: `raw` is a live `VkBuffer` on `shared.raw`.
        let reqs = unsafe { shared.raw.get_buffer_memory_requirements(raw) };
        // SAFETY: `shared.raw` owns `shared.allocator` and `raw`.
        let alloc = match unsafe {
            shared
                .allocator
                .allocate(&shared.raw, reqs, class, AllocationKind::Buffer(raw))
        } {
            Ok(a) => a,
            Err(err) => {
                // SAFETY: destroy unbound buffer on allocation failure.
                unsafe { shared.raw.destroy_buffer(raw) };
                return Err(err);
            }
        };
        // SAFETY: `alloc` satisfies `reqs` for `raw`.
        if let Err(err) = unsafe {
            shared
                .raw
                .bind_buffer_memory(raw, alloc.memory(), alloc.offset())
        } {
            // SAFETY: destroy unbound buffer before freeing memory.
            unsafe { shared.raw.destroy_buffer(raw) };
            // SAFETY: `alloc` came from `shared.allocator` on live `shared.raw`.
            unsafe { shared.allocator.free(&shared.raw, alloc) };
            return Err(VulkanError::from_vk("vkBindBufferMemory", err));
        }
        let mut map_state = BufferMapState::default();
        if desc.mapped_at_creation {
            let map_gen = map_state.begin_map(MapMode::Write, 0..size, size, 0)?;
            let _ = map_state.try_complete(map_gen, 0)?;
        }
        let mapped_or_pending = AtomicBool::new(map_state.is_mapped_or_pending());
        Ok(Self {
            inner: Arc::new(VulkanBufferInner {
                shared: Arc::clone(shared),
                raw,
                allocation: Some(alloc),
                size,
                usage: desc.usage,
                map_state: Mutex::new(map_state),
                pending_map_cb: Mutex::new(None),
                mapped_or_pending,
                destroyed: AtomicBool::new(false),
                last_used_serial: AtomicU64::new(0),
                access: BufferAccessState::default(),
                _live: super::query::VkLive::new(&shared.counters.buffers),
            }),
        })
    }

    #[must_use]
    pub fn raw(&self) -> vk::Buffer {
        self.inner.raw
    }

    #[must_use]
    pub fn size(&self) -> u64 {
        self.inner.size
    }

    #[must_use]
    pub fn usage(&self) -> BufferUsages {
        self.inner.usage
    }

    #[must_use]
    pub fn is_dedicated_allocation(&self) -> bool {
        self.inner
            .allocation
            .as_ref()
            .is_some_and(VulkanAllocation::is_dedicated)
    }

    pub fn destroy(&self) {
        self.inner.destroyed.store(true, Ordering::Release);
        let cancelled = {
            let mut state = lock_unpoison(&self.inner.map_state);
            let was_pending = matches!(*state, BufferMapState::Pending { .. });
            state.unmap().ok();
            self.inner.sync_mapped_or_pending(&state);
            if was_pending { self.inner.take_pending_map_cb(None) } else { None }
        };
        if let Some(cb) = cancelled {
            cb(Err(BufferAsyncError));
        }
    }
}

#[inline]
pub(crate) fn pre_transfer_vk_flags(
    barrier: PreTransferBarrier,
) -> (vk::PipelineStageFlags, vk::AccessFlags) {
    let mut stages = vk::PipelineStageFlags::empty();
    if (barrier.src_stages & ACCESS_DRAW_INDIRECT) != 0 {
        stages |= vk::PipelineStageFlags::DRAW_INDIRECT;
    }
    if (barrier.src_stages & ACCESS_VERTEX_INPUT) != 0 {
        stages |= vk::PipelineStageFlags::VERTEX_INPUT;
    }
    if (barrier.src_stages & ACCESS_VERTEX_SHADER) != 0 {
        stages |= vk::PipelineStageFlags::VERTEX_SHADER;
    }
    if (barrier.src_stages & ACCESS_FRAGMENT_SHADER) != 0 {
        stages |= vk::PipelineStageFlags::FRAGMENT_SHADER;
    }
    if (barrier.src_stages & ACCESS_COMPUTE_SHADER) != 0 {
        stages |= vk::PipelineStageFlags::COMPUTE_SHADER;
    }
    if (barrier.src_stages & ACCESS_TRANSFER) != 0 {
        stages |= vk::PipelineStageFlags::TRANSFER;
    }
    let mut access = vk::AccessFlags::empty();
    if (barrier.src_writes & ACCESS_SHADER_WRITE) != 0 {
        access |= vk::AccessFlags::SHADER_WRITE;
    }
    if (barrier.src_writes & ACCESS_TRANSFER_WRITE) != 0 {
        access |= vk::AccessFlags::TRANSFER_WRITE;
    }
    (stages, access)
}

impl VulkanCommandEncoder {
    #[inline]
    pub(crate) fn flush_pending_transfer_barrier(&mut self) {
        if self.pending_transfer.clear() {
            self.emit_transfer_write_barrier();
            self.record_cmd(1);
        }
    }

    pub(crate) fn note_buffer_access(&mut self, buffer: &VulkanBuffer, bits: u32, in_batch: bool) {
        let bits = bits as u8;
        if bits == 0 {
            return;
        }
        let key = Arc::as_ptr(&buffer.inner).addr();
        let batch_gen = self.pre_transfer.batch_gen();
        match self.uses.buffer_access.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut e) => {
                e.get_mut().record(bits, in_batch, batch_gen);
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(RecordedBufferAccess::new(
                    Arc::clone(&buffer.inner),
                    bits,
                    in_batch,
                    batch_gen,
                ));
            }
        }
    }

    pub(crate) fn note_bind_group_buffers(&mut self, group: &VulkanBindGroup, is_compute: bool) {
        for (buf, &raw) in group.inner.bound_buffers.iter().zip(&group.inner.bound_buffer_access) {
            let bits = filter_shader_access(raw, is_compute);
            if bits != 0 {
                self.note_buffer_access(buf, bits, false);
            }
        }
    }

    #[inline]
    pub(crate) fn note_transfer_read(&mut self, buffer: &VulkanBuffer) {
        self.note_buffer_access(buffer, ACCESS_TRANSFER, false);
        self.pre_transfer.on_transfer_read();
    }

    pub(crate) fn ensure_pre_transfer_buffer_barrier(&mut self, dst: &VulkanBuffer) {
        let key = Arc::as_ptr(&dst.inner).addr();
        let batch_gen = self.pre_transfer.batch_gen();
        let self_skip = self
            .uses
            .buffer_access
            .get(&key)
            .map_or(0, |e| e.self_skip(batch_gen));
        let completed = self.shared.sync.last_completed_serial();
        let needed = dst.inner.access.active_bits(completed, self_skip);
        if let Some(barrier) = self.pre_transfer.plan_barrier(needed) {
            let (stages, access) = pre_transfer_vk_flags(barrier);
            self.emit_pre_transfer_barrier(stages, access);
        }
        let cov = self.pre_transfer.entry_coverage();
        match self.uses.buffer_access.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut e) => {
                e.get_mut().record_first_write_coverage(cov);
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                let mut guard = RecordedBufferAccess::new(Arc::clone(&dst.inner), 0, false, batch_gen);
                guard.record_first_write_coverage(cov);
                e.insert(guard);
            }
        }
        self.uses.has_transfer_writes = true;
    }

    #[inline]
    pub(crate) fn prepare_buffer_transfer(
        &mut self,
        src: BufferSpan,
        dst: BufferSpan,
        dst_buf: &VulkanBuffer,
    ) {
        if self.pending_transfer.needs_flush_before(src, dst) {
            self.flush_pending_transfer_barrier();
        }
        self.ensure_pre_transfer_buffer_barrier(dst_buf);
    }

    pub(crate) fn finish_buffer_copy(
        &mut self,
        src: Option<&VulkanBuffer>,
        src_span: BufferSpan,
        dst: &VulkanBuffer,
        dst_span: BufferSpan,
    ) {
        let immediate = dst.usage().contains(BufferUsages::MAP_READ);
        if let Some(s) = src {
            self.note_buffer_access(s, ACCESS_TRANSFER, !immediate);
        }
        self.note_buffer_access(dst, ACCESS_TRANSFER | ACCESS_TRANSFER_WRITE, !immediate);
        if immediate {
            self.emit_transfer_write_barrier();
            self.record_cmd(1);
        } else {
            self.pending_transfer.record(src_span, dst_span);
        }
    }
}
