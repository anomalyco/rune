//! Concrete DX12 GPU buffer resource: persistently mapped committed `UPLOAD`/`READBACK` buffers
//! and placed or committed `DEFAULT` buffers with state tracking.

#![allow(unsafe_code)]

use std::ops::Deref;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::win_com::d3d12::*;
use crate::win_com::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC, DxWrapper};

use super::{Dx12MemoryAllocator, HeapClass, PlacedAllocation};
use crate::dx12::device::Dx12Live;
use crate::dx12::readback::{ActiveMapLeases, BufferMapSlot, BufferMapState};
use crate::dx12::sync::Dx12SyncState;
use crate::dx12::{Dx12Error, borrow_interface_temporarily, set_debug_name};
use crate::error_hub::ErrorHub;
use crate::types;

#[doc(hidden)]
pub struct Dx12BufferInner {
    pub resource: ID3D12Resource,
    pub(crate) base_offset: u64,
    pub gpu_va: u64,
    size: u64,
    pub usage: types::BufferUsages,
    pub(crate) heap_type: D3D12_HEAP_TYPE,
    pub(crate) needs_zero_init: AtomicBool,
    pub(crate) destroyed: AtomicBool,
    pub(crate) mapped_ptr: Option<NonNull<u8>>,
    pub(crate) creation_staging: Mutex<Option<super::UploadSlice>>,
    pub(crate) last_used_serial: AtomicU64,
    pub(crate) state: Mutex<D3D12_RESOURCE_STATES>,
    pub(crate) map_state: BufferMapSlot,
    pub(crate) map_leases: Mutex<ActiveMapLeases>,
    pub(crate) map_gen: AtomicU64,
    pub(crate) host_write_lock: Mutex<()>,
    pub(crate) sync: Weak<Dx12SyncState>,
    /// Weak so `ErrorHub` callbacks capturing buffers or bind groups cannot form a cycle.
    pub(crate) hub: Weak<ErrorHub>,
    _placed: Option<PlacedAllocation>,
    upload_slice: Option<super::UploadSlice>,
    _live: Option<Dx12Live>,
}

// SAFETY: `mapped_ptr` points into `resource`'s persistently mapped host memory (unmapped in
// `Drop`, or owned by `upload_slice`'s `UploadSlabInner` when ring-backed); every other field is
// `Send + Sync` or synchronized via `Mutex` / atomics.
unsafe impl Send for Dx12BufferInner {}
// SAFETY: access to `mapped_ptr` is synchronized via `BufferMapState`, `ActiveMapLeases`, and
// `host_write_lock`; every other mutable field is wrapped in `Mutex` or an atomic.
unsafe impl Sync for Dx12BufferInner {}

impl Drop for Dx12BufferInner {
    fn drop(&mut self) {
        if self.mapped_ptr.is_some() && self.upload_slice.is_none() {
            // SAFETY: subresource 0 was persistently mapped once in `Dx12Buffer::new`; ring-backed
            // slices delegate `Unmap` to `UploadSlabInner::drop`.
            unsafe { self.resource.Unmap(0, None) };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufferHeapPlan {
    Readback,
    UploadCommitted,
    UploadRing,
    Default,
}

/// Pure `COPY_SRC` buffers created with `mapped_at_creation: true` are single-upload staging
/// buffers (never GPU-written or re-mapped), so placing them directly on `D3D12_HEAP_TYPE_UPLOAD`
/// avoids a `DEFAULT` VRAM allocation and an extra `CopyBufferRegion` on `unmap()`. Sizes up to
/// half a 2 MiB [`super::UploadRing`] slab suballocate from the ring to skip per-buffer
/// `CreateCommittedResource`/`Map`/`Unmap` syscalls; larger ones use a committed `UPLOAD` resource
/// without holding the ring lock across resource creation.
fn select_buffer_heap_plan(
    usage: types::BufferUsages,
    mapped_at_creation: bool,
    aligned_size: u64,
) -> BufferHeapPlan {
    if usage.contains(types::BufferUsages::MAP_READ) {
        BufferHeapPlan::Readback
    } else if usage.contains(types::BufferUsages::MAP_WRITE) {
        BufferHeapPlan::UploadCommitted
    } else if mapped_at_creation && usage == types::BufferUsages::COPY_SRC {
        if aligned_size <= super::ring::UPLOAD_SLAB_SIZE / 2 {
            BufferHeapPlan::UploadRing
        } else {
            BufferHeapPlan::UploadCommitted
        }
    } else {
        BufferHeapPlan::Default
    }
}

/// Concrete zero-vtable DX12 GPU buffer.
///
/// Shares synchronization and COM state inside `Arc<Dx12BufferInner>` (1 `Arc` for `DEFAULT` and
/// staging-only buffers; `MAP_READ`/`MAP_WRITE` buffers also allocate a decoupled `Arc` for map
/// state so queued map callbacks never retain `ID3D12Resource`), keeping `aligned_size` inline
/// (16 bytes total) so
/// cloned handles can override it independently in tests.
#[derive(Clone)]
pub struct Dx12Buffer {
    pub(crate) aligned_size: u64,
    pub(crate) inner: Arc<Dx12BufferInner>,
}

impl Deref for Dx12Buffer {
    type Target = Dx12BufferInner;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl Dx12Buffer {
    pub(crate) fn new(
        device: &ID3D12Device,
        allocator: &Arc<Dx12MemoryAllocator>,
        sync: &Arc<Dx12SyncState>,
        desc: &types::BufferDescriptor<types::Label<'_>>,
    ) -> Result<Self, Dx12Error> {
        let aligned_size = if desc.usage.contains(types::BufferUsages::UNIFORM) {
            (desc.size.max(4).saturating_add(255)) & !255
        } else {
            desc.size.max(4)
        };
        let plan = select_buffer_heap_plan(desc.usage, desc.mapped_at_creation, aligned_size);
        let (heap_type, initial_state) = match plan {
            BufferHeapPlan::Readback => (D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST),
            BufferHeapPlan::UploadCommitted | BufferHeapPlan::UploadRing => {
                (D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)
            }
            BufferHeapPlan::Default => (D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON),
        };
        let (resource, base_offset, placed, upload_slice, mapped_ptr) =
            if plan == BufferHeapPlan::UploadRing {
                let mut slice = sync.upload_ring.alloc_upload_slice(
                    device,
                    aligned_size,
                    u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT),
                )?;
                // Recycled upload slabs retain prior bytes; zero-fill to uphold
                // `mapped_at_creation` zero-initialization across all callers.
                slice.as_mut_slice().fill(0);
                let resource = slice.upload_ref.resource.clone();
                let base_offset = slice.upload_ref.offset;
                let mapped_ptr = Some(slice.as_non_null());
                (resource, base_offset, None, Some(slice), mapped_ptr)
            } else {
                let mut flags = D3D12_RESOURCE_FLAG_NONE;
                if desc.usage.contains(types::BufferUsages::STORAGE)
                    && heap_type == D3D12_HEAP_TYPE_DEFAULT
                {
                    flags |= D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
                }
                let rdesc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Alignment: 0,
                    Width: aligned_size,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_UNKNOWN,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: flags,
                };
                let (resource, placed) = if heap_type == D3D12_HEAP_TYPE_DEFAULT {
                    allocator.alloc_default_resource(device, HeapClass::Buffers, &rdesc, initial_state, None, true)?
                } else {
                    let hp = D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() };
                    let mut raw: Option<ID3D12Resource> = None;
                    // SAFETY: valid committed host-visible buffer descriptor.
                    unsafe {
                        device.CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rdesc, initial_state, None, &mut raw)
                    }
                    .map_err(|e| Dx12Error::from_win("CreateCommittedResource(host buffer)", &e))?;
                    (raw.ok_or_else(|| Dx12Error::OutOfMemory("null host buffer".into()))?, None)
                };
                set_debug_name(&resource, desc.label);

                let mapped_ptr = if heap_type != D3D12_HEAP_TYPE_DEFAULT {
                    let zero_len = if desc.mapped_at_creation
                        && desc.usage == types::BufferUsages::COPY_SRC
                    {
                        usize::try_from(aligned_size)
                            .ok()
                            .filter(|&n| n <= isize::MAX as usize)
                            .ok_or_else(|| {
                                Dx12Error::OutOfMemory("staging buffer exceeds address space".into())
                            })?
                    } else {
                        0
                    };
                    let mut ptr_raw = ptr::null_mut();
                    let read_range = if heap_type == D3D12_HEAP_TYPE_UPLOAD {
                        Some(D3D12_RANGE { Begin: 0, End: 0 })
                    } else {
                        None
                    };
                    // SAFETY: committed `UPLOAD`/`READBACK` buffer supports persistent CPU mapping.
                    unsafe { resource.Map(0, read_range.as_ref().map(ptr::from_ref), Some(&mut ptr_raw)) }
                        .map_err(|e| Dx12Error::from_win("Map(persistent buffer)", &e))?;
                    let mapped = NonNull::new(ptr_raw.cast::<u8>());
                    if zero_len > 0 {
                        if let Some(base) = mapped {
                            // SAFETY: `resource` was just mapped for `aligned_size` writable bytes
                            // (`<= isize::MAX`) and is uniquely owned; omitting `CREATE_NOT_ZEROED`
                            // is only "almost always" zeroed, so zero-fill explicitly to match the
                            // prior `mapped_at_creation` staging guarantee.
                            unsafe { ptr::write_bytes(base.as_ptr(), 0, zero_len) };
                        }
                    }
                    mapped
                } else {
                    None
                };
                (resource, 0, placed, None, mapped_ptr)
            };
        // SAFETY: live D3D12 buffer has a constant GPU virtual address for its lifetime.
        let gpu_va = unsafe { resource.GetGPUVirtualAddress() } + base_offset;
        let is_recycled = placed.as_ref().is_some_and(|p| p.recycled);
        let staging_size = if is_recycled { aligned_size } else { desc.size.max(4) };
        let creation_staging = if desc.mapped_at_creation && heap_type == D3D12_HEAP_TYPE_DEFAULT {
            let mut slice = sync.upload_ring.alloc_upload_slice(device, staging_size, 4)?;
            slice.as_mut_slice().fill(0);
            Some(slice)
        } else {
            None
        };
        let initial_map_state = if desc.mapped_at_creation
            && (mapped_ptr.is_some() || creation_staging.is_some())
        {
            BufferMapState::Mapped { mode: types::MapMode::Write, range: 0..desc.size }
        } else {
            BufferMapState::Unmapped
        };
        let is_mappable =
            desc.usage.intersects(types::BufferUsages::MAP_READ | types::BufferUsages::MAP_WRITE);
        let inner = Arc::new(Dx12BufferInner {
            resource,
            base_offset,
            gpu_va,
            size: desc.size,
            usage: desc.usage,
            heap_type,
            needs_zero_init: AtomicBool::new(
                heap_type == D3D12_HEAP_TYPE_DEFAULT && !desc.mapped_at_creation && is_recycled,
            ),
            destroyed: AtomicBool::new(false),
            mapped_ptr,
            creation_staging: Mutex::new(creation_staging),
            last_used_serial: AtomicU64::new(0),
            state: Mutex::new(initial_state),
            map_state: BufferMapSlot::new(initial_map_state, is_mappable && mapped_ptr.is_some()),
            map_leases: Mutex::new(ActiveMapLeases::default()),
            map_gen: AtomicU64::new(0),
            host_write_lock: Mutex::new(()),
            sync: Arc::downgrade(sync),
            hub: Weak::new(),
            _placed: placed,
            upload_slice,
            _live: None,
        });
        Ok(Self { aligned_size, inner })
    }

    #[inline]
    pub fn size(&self) -> u64 {
        self.size
    }

    #[inline]
    pub fn usage(&self) -> types::BufferUsages {
        self.usage
    }

    pub fn destroy(&self) {
        // Set `destroyed` before `destroy_buffer()` clears `mapped_or_pending` so a concurrent
        // `ensure_buffer_submittable` observing `!is_mapped_or_pending()` cannot miss destruction.
        self.destroyed.store(true, Ordering::Release);
        self.destroy_buffer();
    }

    /// Returns the currently committed D3D12 resource state of this buffer (updated on `submit`).
    pub fn committed_state(&self) -> D3D12_RESOURCE_STATES {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    pub(crate) fn upgrade_sync(&self) -> Result<Arc<Dx12SyncState>, Dx12Error> {
        self.sync
            .upgrade()
            .ok_or_else(|| Dx12Error::DeviceLost("DX12 device already dropped".into()))
    }

    /// Verifies that this buffer was created on the device owning `expected`.
    ///
    /// Comparing raw `Weak`/`Arc` pointers is atomic-free and ABA-safe because `self.sync` keeps
    /// its `Arc` control block alive while `expected` holds a live strong reference.
    #[inline]
    pub(crate) fn check_device(
        &self,
        expected: &Arc<Dx12SyncState>,
        op: &str,
    ) -> Result<(), Dx12Error> {
        if ptr::eq(self.sync.as_ptr(), Arc::as_ptr(expected)) {
            Ok(())
        } else {
            Err(Dx12Error::InvalidArgument(format!(
                "{op} buffer belongs to a different device"
            )))
        }
    }

    /// Validates device ownership, `COPY_DST` usage, 4-byte alignment, and bounds for a queue
    /// `write_buffer` call.
    pub(crate) fn check_write(
        &self,
        expected: &Arc<Dx12SyncState>,
        offset: u64,
        size: u64,
    ) -> Result<(), Dx12Error> {
        self.check_device(expected, "write_buffer")?;
        if !self.usage.contains(types::BufferUsages::COPY_DST) {
            return Err(Dx12Error::InvalidArgument(
                "write_buffer destination lacks COPY_DST".into(),
            ));
        }
        if !offset.is_multiple_of(types::COPY_BUFFER_ALIGNMENT)
            || !size.is_multiple_of(types::COPY_BUFFER_ALIGNMENT)
        {
            return Err(Dx12Error::InvalidArgument(
                "write_buffer offset and size must be 4-byte aligned".into(),
            ));
        }
        let end = offset
            .checked_add(size)
            .ok_or_else(|| Dx12Error::InvalidArgument("write_buffer offset overflow".into()))?;
        if end > self.size() {
            return Err(Dx12Error::InvalidArgument("write_buffer out of bounds".into()));
        }
        Ok(())
    }

    /// Validates device ownership, distinctness, heap compatibility, `COPY_SRC`/`COPY_DST` usage,
    /// 4-byte alignment, and bounds for `copy_buffer_to_buffer`.
    pub(crate) fn check_copy_to(
        &self,
        src_offset: u64,
        dst: &Self,
        dst_offset: u64,
        size: u64,
        expected: &Arc<Dx12SyncState>,
    ) -> Result<(), Dx12Error> {
        self.check_device(expected, "copy_buffer_to_buffer source")?;
        dst.check_device(expected, "copy_buffer_to_buffer destination")?;
        if self.identity() == dst.identity()
            || (dst.heap_type != D3D12_HEAP_TYPE_UPLOAD
                && ptr::eq(self.resource.as_raw(), dst.resource.as_raw()))
        {
            return Err(Dx12Error::InvalidArgument(
                "copy_buffer_to_buffer source and destination must be distinct buffers".into(),
            ));
        }
        if self.heap_type == D3D12_HEAP_TYPE_READBACK {
            return Err(Dx12Error::InvalidArgument(
                "copy_buffer_to_buffer source cannot reside on a READBACK heap".into(),
            ));
        }
        if dst.heap_type == D3D12_HEAP_TYPE_UPLOAD {
            return Err(Dx12Error::InvalidArgument(
                "copy_buffer_to_buffer destination cannot reside on an UPLOAD heap".into(),
            ));
        }
        if !self.usage.contains(types::BufferUsages::COPY_SRC) {
            return Err(Dx12Error::InvalidArgument(
                "copy_buffer_to_buffer source lacks COPY_SRC usage".into(),
            ));
        }
        if !dst.usage.contains(types::BufferUsages::COPY_DST) {
            return Err(Dx12Error::InvalidArgument(
                "copy_buffer_to_buffer destination lacks COPY_DST usage".into(),
            ));
        }
        if !src_offset.is_multiple_of(types::COPY_BUFFER_ALIGNMENT)
            || !dst_offset.is_multiple_of(types::COPY_BUFFER_ALIGNMENT)
            || !size.is_multiple_of(types::COPY_BUFFER_ALIGNMENT)
        {
            return Err(Dx12Error::InvalidArgument(
                "copy_buffer_to_buffer offsets and size must be 4-byte aligned".into(),
            ));
        }
        let src_end = src_offset
            .checked_add(size)
            .ok_or_else(|| Dx12Error::InvalidArgument("copy src range overflow".into()))?;
        let dst_end = dst_offset
            .checked_add(size)
            .ok_or_else(|| Dx12Error::InvalidArgument("copy dst range overflow".into()))?;
        if src_end > self.size() || dst_end > dst.size() {
            return Err(Dx12Error::InvalidArgument("copy_buffer_to_buffer out of bounds".into()));
        }
        Ok(())
    }

    /// Validates device ownership, heap compatibility, `COPY_DST` usage, 4-byte alignment, and
    /// bounds for `clear_buffer`, returning the resolved byte length to clear.
    pub(crate) fn check_clear(
        &self,
        expected: &Arc<Dx12SyncState>,
        offset: u64,
        size: Option<u64>,
    ) -> Result<u64, Dx12Error> {
        self.check_device(expected, "clear_buffer")?;
        if self.heap_type == D3D12_HEAP_TYPE_UPLOAD {
            return Err(Dx12Error::InvalidArgument(
                "clear_buffer destination cannot reside on an UPLOAD heap".into(),
            ));
        }
        if !self.usage.contains(types::BufferUsages::COPY_DST) {
            return Err(Dx12Error::InvalidArgument(
                "clear_buffer destination lacks COPY_DST usage".into(),
            ));
        }
        if offset > self.size() {
            return Err(Dx12Error::InvalidArgument("clear_buffer range out of bounds".into()));
        }
        let len = size.unwrap_or(self.size() - offset);
        if !offset.is_multiple_of(types::COPY_BUFFER_ALIGNMENT)
            || !len.is_multiple_of(types::COPY_BUFFER_ALIGNMENT)
        {
            return Err(Dx12Error::InvalidArgument(
                "clear_buffer offset and size must be 4-byte aligned".into(),
            ));
        }
        let end = offset
            .checked_add(len)
            .ok_or_else(|| Dx12Error::InvalidArgument("clear_buffer range overflow".into()))?;
        if end > self.size() {
            return Err(Dx12Error::InvalidArgument("clear_buffer range out of bounds".into()));
        }
        Ok(len)
    }

    /// Validates device ownership, required GPU-read `usage`, and non-`READBACK` heap placement
    /// for pass-bound buffers (index and indirect argument buffers).
    pub(crate) fn check_pass_input(
        &self,
        expected: &Arc<Dx12SyncState>,
        required: types::BufferUsages,
        kind: &str,
        usage_name: &str,
    ) -> Result<(), Dx12Error> {
        self.check_device(expected, kind)?;
        if !self.usage.contains(required) {
            return Err(Dx12Error::InvalidArgument(format!(
                "{kind} buffer lacks {usage_name} usage"
            )));
        }
        if self.heap_type == D3D12_HEAP_TYPE_READBACK {
            return Err(Dx12Error::InvalidArgument(format!(
                "{kind} buffer cannot reside on a READBACK heap"
            )));
        }
        Ok(())
    }

    pub(crate) fn attach_export(&mut self, hub: &Arc<ErrorHub>, live: Dx12Live) {
        let inner =
            Arc::get_mut(&mut self.inner).expect("newly created Dx12Buffer is uniquely owned");
        inner.hub = Arc::downgrade(hub);
        inner._live = Some(live);
    }

    #[inline]
    pub(crate) fn identity(&self) -> usize {
        Arc::as_ptr(&self.inner).addr()
    }

    /// Advances `self.state` to `D3D12_RESOURCE_STATE_COPY_DEST` for a `DEFAULT` buffer,
    /// snapshotting the prior state into `shadow` and returning `Some(prev)` when a barrier is
    /// needed before copying.
    pub(crate) fn take_copy_dest_transition(
        &self,
        shadow: &mut crate::dx12::command::LazyInitShadow,
    ) -> Option<D3D12_RESOURCE_STATES> {
        if self.heap_type != D3D12_HEAP_TYPE_DEFAULT {
            return None;
        }
        let mut cur = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let prev = *cur;
        if prev == D3D12_RESOURCE_STATE_COPY_DEST {
            return None;
        }
        shadow.save_buf_state_snapshot(self, prev);
        *cur = D3D12_RESOURCE_STATE_COPY_DEST;
        Some(prev)
    }

    pub(crate) fn transition_on(
        &self,
        list: &ID3D12GraphicsCommandList,
        target: D3D12_RESOURCE_STATES,
    ) {
        if self.heap_type != D3D12_HEAP_TYPE_DEFAULT {
            return;
        }
        let mut cur = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if *cur == target {
            if target == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                let barrier = D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                            // SAFETY: `self.resource` outlives this synchronous `ResourceBarrier` call.
                            pResource: unsafe { borrow_interface_temporarily(&self.resource) },
                        }),
                    },
                };
                // SAFETY: valid UAV barrier on open command list.
                unsafe { list.ResourceBarrier(&[barrier]) };
            }
            return;
        }
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: `self.resource` outlives this synchronous `ResourceBarrier` call.
                    pResource: unsafe { borrow_interface_temporarily(&self.resource) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: *cur,
                    StateAfter: target,
                }),
            },
        };
        // SAFETY: valid state transition barrier on open command list.
        unsafe { list.ResourceBarrier(&[barrier]) };
        *cur = target;
    }
}

#[cfg(test)]
#[path = "resource_tests.rs"]
mod tests;
