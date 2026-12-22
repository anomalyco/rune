//! Concrete `VulkanBuffer` allocation, accessors, and cycle-free GPU retirement (P1-4).
//!
//! Persistently mapped upload-ring types live in `upload_ring` and are re-exported here; CPU
//! mapping and mapped-range lease guards live in `readback`.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use super::allocator::{AllocationKind, MemoryClass, VulkanAllocation};
use super::device::VulkanDeviceShared;
use super::readback::BufferMapState;
use super::sync::RetainedObject;
use super::vk_ffi as vk;
use super::{VulkanError, lock_unpoison};
use crate::types::{BufferDescriptor, BufferUsages, COPY_BUFFER_ALIGNMENT, Label, MapMode};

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
    /// Lock-free mirror of `map_state.is_mapped_or_pending()`, updated with `Ordering::Release`
    /// strictly while holding `map_state` and read with `Ordering::Acquire` in `submit_inner`.
    pub(crate) mapped_or_pending: AtomicBool,
    pub(crate) destroyed: AtomicBool,
    pub(crate) last_used_serial: AtomicU64,
    _live: super::query::VkLive,
}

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
}

impl Drop for VulkanBufferInner {
    fn drop(&mut self) {
        let used = self.last_used_serial.load(Ordering::Acquire);
        let obj = RetainedObject::Buffer {
            raw: self.raw,
            allocation: self.allocation.take(),
        };
        self.shared.sync.retire_at(&self.shared, used, obj);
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
                mapped_or_pending,
                destroyed: AtomicBool::new(false),
                last_used_serial: AtomicU64::new(0),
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
        let mut state = lock_unpoison(&self.inner.map_state);
        state.unmap().ok();
        self.inner.sync_mapped_or_pending(&state);
    }
}
