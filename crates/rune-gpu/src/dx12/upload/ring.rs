//! Persistently mapped `D3D12_HEAP_TYPE_UPLOAD` slab ring (`256 KiB` base, growing
//! geometrically up to `2 MiB`) recycled by completed `u64` serial and pinned by RAII
//! [`UploadSlice`] leases so no slab can be recycled or unmapped while any CPU writer slice is
//! still alive.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_alloc::SmallBuf;

use crate::win_com::d3d12::*;
use crate::win_com::{DXGI_FORMAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

use super::{
    Dx12Buffer, Dx12Texture, StagedTextureWritePlan, align_up, can_skip_non_rtds_init,
    plan_staged_texture_write, resolve_dx12_texture_copy, zero_buffer_uncovered,
};
use crate::dx12::command::{
    LazyInitShadow, RetainedResources, ensure_subresource_initialized_direct,
};
use crate::dx12::readback::BufferMapState;
use crate::dx12::sync::{Dx12SyncState, PendingPreamble, ensure_buffer_submittable};
use crate::dx12::{Dx12CommandBuffer, Dx12Error, borrow_interface_temporarily};
use crate::types;

/// Initial pooled upload slab capacity (`256 KiB`).
pub(super) const BASE_SLAB_BYTES: u64 = 256 * 1024;
/// Maximum pooled upload slab capacity (`2 MiB`).
pub(super) const MAX_SLAB_BYTES: u64 = 2 * 1024 * 1024;
/// Pooled-vs-transient threshold reference (`MAX_SLAB_BYTES`; slices `> UPLOAD_SLAB_SIZE / 2` stay transient).
pub(super) const UPLOAD_SLAB_SIZE: u64 = MAX_SLAB_BYTES;
/// Max completed slabs kept warm across submits, and base-size floor retained across `trim()`.
pub(super) const MAX_RECYCLED_SLABS: usize = 2;
pub(super) const TRIM_RETAIN_SLABS: usize = 1;
/// Maximum retained capacity of `UploadRingInner::staged` recycled from [`StagedUploadGuard`].
pub(super) const STAGED_COPIES_RETAIN_CAP: usize = 256;

/// Returns the next power-of-two pooled slab capacity in `BASE_SLAB_BYTES..=MAX_SLAB_BYTES`
/// covering `needed` and doubling `prev_cap` on same-frame spill without overflowing.
pub(super) const fn slab_capacity_for(needed: u64, prev_cap: u64) -> u64 {
    let floor = if needed > BASE_SLAB_BYTES { needed } else { BASE_SLAB_BYTES };
    let grown = prev_cap.saturating_mul(2);
    let target = if grown > floor { grown } else { floor };
    if target >= MAX_SLAB_BYTES {
        return MAX_SLAB_BYTES;
    }
    match target.checked_next_power_of_two() {
        Some(pow2) if pow2 < MAX_SLAB_BYTES => pow2,
        _ => MAX_SLAB_BYTES,
    }
}

/// Builds a `before -> COPY_DEST` transition barrier borrowing `resource` without `AddRef`.
///
/// # Safety
/// `resource` must remain alive across the synchronous `ResourceBarrier` call consuming the
/// returned barrier, and the returned barrier must be dropped/cleared before `resource` drops.
#[inline]
unsafe fn copy_dest_barrier(
    resource: &ID3D12Resource,
    subresource: u32,
    before: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: caller guarantees `resource` outlives the `ResourceBarrier` call.
                pResource: unsafe { borrow_interface_temporarily(resource) },
                Subresource: subresource,
                StateBefore: before,
                StateAfter: D3D12_RESOURCE_STATE_COPY_DEST,
            }),
        },
    }
}

/// Validates that a source slice of length `data_len` covers every row read by `plan` across
/// `depth` slices starting at `offset`, using checked arithmetic before allocating upload memory.
pub(crate) fn validate_staged_texture_source_len(
    data_len: usize,
    offset: u64,
    depth: u32,
    plan: &StagedTextureWritePlan,
) -> Result<(), Dx12Error> {
    let src_base = usize::try_from(offset)
        .map_err(|_| Dx12Error::InvalidArgument("layout offset overflows usize".into()))?;
    if depth == 0 || plan.height_blocks == 0 {
        return if src_base > data_len {
            Err(Dx12Error::InvalidArgument("write_texture data slice too small".into()))
        } else {
            Ok(())
        };
    }
    let slice_stride = u64::from(plan.src_rows_per_img)
        .checked_mul(u64::from(plan.src_row_stride))
        .ok_or_else(|| Dx12Error::InvalidArgument("source copy slice stride overflow".into()))?;
    let last_slice = u64::from(plan.src_row_stride)
        .checked_mul(u64::from(plan.height_blocks - 1))
        .and_then(|v| v.checked_add(u64::from(plan.dense_row)))
        .ok_or_else(|| Dx12Error::InvalidArgument("source copy end overflow".into()))?;
    let required = slice_stride
        .checked_mul(u64::from(depth - 1))
        .and_then(|v| v.checked_add(last_slice))
        .and_then(|v| offset.checked_add(v))
        .ok_or_else(|| Dx12Error::InvalidArgument("source copy end overflow".into()))?;
    if usize::try_from(required).ok().is_none_or(|end| end > data_len) {
        return Err(Dx12Error::InvalidArgument("write_texture data slice too small".into()));
    }
    Ok(())
}

/// Shared persistently mapped slab backing one or more [`UploadSlice`]s.
pub(crate) struct UploadSlabInner {
    pub(crate) resource: ID3D12Resource,
    mapped: NonNull<u8>,
    size: u64,
    active_leases: AtomicUsize,
}

// SAFETY: `mapped` points into `resource`'s persistently mapped `UPLOAD` buffer; unmapped only in
// `Drop` once all `Arc<UploadSlabInner>` clones (including every `UploadSlice`) have dropped.
unsafe impl Send for UploadSlabInner {}
// SAFETY: disjoint bump subranges are written by `UploadSlice`s while `active_leases` prevents
// reuse or unmap until every slice drops.
unsafe impl Sync for UploadSlabInner {}

impl Drop for UploadSlabInner {
    fn drop(&mut self) {
        // SAFETY: `resource` was persistently mapped once at creation on subresource 0.
        unsafe { self.resource.Unmap(0, None) };
    }
}

/// Reference to a persistently mapped CPU-writable upload slice returned by `alloc_upload_slice`.
#[derive(Clone)]
pub struct UploadRef {
    pub resource: ID3D12Resource,
    pub offset: u64,
    pub size: u64,
}

/// Exclusive CPU-writable RAII handle into a persistently mapped `UPLOAD` slab.
///
/// Pins its backing `UploadSlabInner` via an `Arc` and lease counter so the slab cannot be
/// recycled or unmapped while this slice is still alive.
pub struct UploadSlice {
    pub upload_ref: UploadRef,
    slab: Arc<UploadSlabInner>,
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: `UploadSlice` owns exclusive access to its disjoint byte subrange inside `self.slab`.
unsafe impl Send for UploadSlice {}
// SAFETY: `&UploadSlice` exposes only shared `&[u8]` reads over its disjoint byte subrange.
unsafe impl Sync for UploadSlice {}

/// Keeps an [`UploadSlabInner`] alive and mapped through GPU execution after its owning
/// [`UploadSlice`]'s CPU writer lease has been released at queue submission time.
pub(crate) struct UploadSlabPin(#[allow(dead_code)] Arc<UploadSlabInner>);

impl UploadSlice {
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.slab` keeps the persistent mapping alive and this subrange is exclusive.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `self.slab` keeps the persistent mapping alive and `&mut self` grants exclusivity.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    pub(crate) fn as_non_null(&self) -> NonNull<u8> {
        self.ptr
    }

    /// Releases this slice's active CPU lease while returning an [`UploadSlabPin`] that keeps
    /// the backing upload slab alive until the owning submission completes on the GPU.
    #[inline]
    pub(crate) fn into_slab_pin(self) -> UploadSlabPin {
        let pin = UploadSlabPin(Arc::clone(&self.slab));
        drop(self);
        pin
    }
}

impl std::ops::Deref for UploadSlice {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl std::ops::DerefMut for UploadSlice {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl Drop for UploadSlice {
    fn drop(&mut self) {
        self.slab.active_leases.fetch_sub(1, Ordering::Release);
    }
}

struct UploadSlab {
    inner: Arc<UploadSlabInner>,
    cursor: u64,
    serial: u64,
    transient: bool,
}

impl UploadSlab {
    fn new(device: &ID3D12Device, size: u64, transient: bool) -> Result<Self, Dx12Error> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut raw: Option<ID3D12Resource> = None;
        // SAFETY: committed `UPLOAD` buffer permanently in `GENERIC_READ`.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut raw,
            )
        }
        .map_err(|e| Dx12Error::from_win("CreateCommittedResource(UploadSlab)", &e))?;
        let resource = raw.ok_or_else(|| Dx12Error::OutOfMemory("null UploadSlab".into()))?;
        let mut ptr_raw = ptr::null_mut();
        let read_none = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: persistent CPU write mapping for the lifetime of this slab.
        unsafe { resource.Map(0, Some(&read_none), Some(&mut ptr_raw)) }
            .map_err(|e| Dx12Error::from_win("Map(UploadSlab)", &e))?;
        let mapped = NonNull::new(ptr_raw.cast::<u8>())
            .ok_or_else(|| Dx12Error::OutOfMemory("Map(UploadSlab) returned null".into()))?;
        Ok(Self {
            inner: Arc::new(UploadSlabInner {
                resource,
                mapped,
                size,
                active_leases: AtomicUsize::new(0),
            }),
            cursor: 0,
            serial: 0,
            transient,
        })
    }

    fn try_alloc(&mut self, size: u64, align: u64) -> Option<UploadSlice> {
        let len = usize::try_from(size).ok()?;
        let offset = align_up(self.cursor, align)?;
        let offset_usize = usize::try_from(offset).ok()?;
        let end = offset.checked_add(size)?;
        if end > self.inner.size {
            return None;
        }
        self.cursor = end;
        self.inner.active_leases.fetch_add(1, Ordering::AcqRel);
        // SAFETY: `offset < end <= self.inner.size` inside persistently mapped `self.inner.mapped`.
        let ptr = unsafe { NonNull::new_unchecked(self.inner.mapped.as_ptr().add(offset_usize)) };
        Some(UploadSlice {
            upload_ref: UploadRef {
                resource: self.inner.resource.clone(),
                offset,
                size,
            },
            slab: Arc::clone(&self.inner),
            ptr,
            len,
        })
    }
}

enum StagedCopy {
    Buffer {
        slice: UploadSlice,
        dst: Dx12Buffer,
        dst_offset: u64,
        size: u64,
    },
    Texture {
        slice: UploadSlice,
        dst: Dx12Texture,
        mip_level: u32,
        plane: u32,
        origin: types::Origin3d,
        size: types::Extent3d,
        row_pitch: u32,
        slice_bytes: u64,
        format: DXGI_FORMAT,
    },
}

/// Owns drained staged uploads until `ExecuteCommandLists` succeeds, restoring them to the front
/// of [`UploadRing`]'s FIFO queue on drop while keeping every `UploadSlice` lease pinned.
pub(crate) struct StagedUploadGuard {
    ring: Arc<UploadRing>,
    copies: Vec<StagedCopy>,
}

impl StagedUploadGuard {
    /// Transfers pinned [`UploadSlice`] leases into `retained` once executed, disarming rollback.
    pub(crate) fn commit(mut self, retained: &mut RetainedResources) {
        for copy in self.copies.drain(..) {
            let slice = match copy {
                StagedCopy::Buffer { slice, .. } | StagedCopy::Texture { slice, .. } => slice,
            };
            retained.upload_slices.push(slice);
        }
    }
}

impl Drop for StagedUploadGuard {
    fn drop(&mut self) {
        let copies = std::mem::take(&mut self.copies);
        if !copies.is_empty() {
            self.ring.requeue_staged_front(copies);
        } else if copies.capacity() > 0 {
            self.ring.recycle_staged_vec(copies);
        }
    }
}

/// Statistics for the persistently mapped upload ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadRingStats {
    pub active_slabs: usize,
    pub in_flight_slabs: usize,
    pub recycled_slabs: usize,
    pub total_map_calls: u64,
    pub total_uploads: u64,
}

struct UploadRingInner {
    active: Vec<UploadSlab>,
    in_flight: VecDeque<UploadSlab>,
    recycled: Vec<UploadSlab>,
    staged: Vec<StagedCopy>,
    total_map_calls: u64,
    total_uploads: u64,
}

struct ZeroBufferSlot {
    resource: ID3D12Resource,
    /// `true` until the submission that records the one-time `256 KiB` zero-fill copy and
    /// `COPY_DEST -> COPY_SOURCE` barrier succeeds through `ExecuteCommandLists`.
    needs_init: Arc<AtomicBool>,
}

/// Persistently mapped `D3D12_HEAP_TYPE_UPLOAD` slab ring recycled by completed `u64` serial.
pub struct UploadRing {
    inner: Mutex<UploadRingInner>,
    /// Lazily created `ZERO_BUFFER_CHUNK`-byte `DEFAULT` buffer explicitly zero-filled once before
    /// its first GPU read and then used read-only for buffer and texture zero-initialization.
    zero_buffer: Mutex<Option<ZeroBufferSlot>>,
    /// Fast-path mirror indicating a cached `zero_buffer` still needs its one-time zero-fill
    /// (updated strictly under `zero_buffer` so steady-state submits avoid locking).
    zero_buffer_uninit: AtomicBool,
    /// Mirrors `!inner.staged.is_empty()` (updated strictly under `inner`).
    has_staged: AtomicBool,
    /// Mirrors `!inner.active.is_empty() || !inner.in_flight.is_empty()` (updated strictly under
    /// `inner`) so steady-state submits and reaps without uploads skip locking `inner`.
    has_active_or_in_flight: AtomicBool,
    /// Mirrors `!inner.in_flight.is_empty() || inner.active.iter().any(|s| s.serial > 0)` (updated
    /// strictly under `inner`) so idle trim ignores unsubmitted (`serial == 0`) active slabs.
    has_in_flight: AtomicBool,
    #[cfg(test)]
    last_barrier_calls: AtomicUsize,
    #[cfg(test)]
    last_barrier_count: AtomicUsize,
}

impl UploadRing {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(UploadRingInner {
                active: Vec::new(),
                in_flight: VecDeque::new(),
                recycled: Vec::new(),
                staged: Vec::new(),
                total_map_calls: 0,
                total_uploads: 0,
            }),
            zero_buffer: Mutex::new(None),
            zero_buffer_uninit: AtomicBool::new(false),
            has_staged: AtomicBool::new(false),
            has_active_or_in_flight: AtomicBool::new(false),
            has_in_flight: AtomicBool::new(false),
            #[cfg(test)]
            last_barrier_calls: AtomicUsize::new(0),
            #[cfg(test)]
            last_barrier_count: AtomicUsize::new(0),
        })
    }

    /// Returns a cloned handle to the shared `ZERO_BUFFER_CHUNK`-byte `DEFAULT` buffer and its
    /// per-allocation `needs_init` flag, lazily creating it once per ring.
    pub(super) fn get_or_create_zero_buffer(
        &self,
        device: &ID3D12Device,
    ) -> Result<(ID3D12Resource, Arc<AtomicBool>), Dx12Error> {
        let mut guard = self.zero_buffer.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = guard.as_ref() {
            return Ok((slot.resource.clone(), Arc::clone(&slot.needs_init)));
        }
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: super::zero::ZERO_BUFFER_CHUNK,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut raw: Option<ID3D12Resource> = None;
        // SAFETY: committed `DEFAULT` buffer created with `D3D12_HEAP_FLAG_NONE` (D3D12 notes
        // omitting `CREATE_NOT_ZEROED` is only "almost always" zeroed, so callers still explicitly
        // zero-fill via `init_zero_buffer_if_needed` + `COPY_DEST -> COPY_SOURCE` barrier before
        // the first GPU read). Initial state `D3D12_RESOURCE_STATE_COMMON` avoids
        // `CREATERESOURCE_STATE_IGNORED` (#1328), and buffers decay back to `COMMON` at the end of
        // every `ExecuteCommandLists` call.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut raw,
            )
        }
        .map_err(|e| Dx12Error::from_win("CreateCommittedResource(ZeroBuffer)", &e))?;
        let resource = raw.ok_or_else(|| Dx12Error::OutOfMemory("null ZeroBuffer".into()))?;
        let needs_init = Arc::new(AtomicBool::new(true));
        *guard = Some(ZeroBufferSlot {
            resource: resource.clone(),
            needs_init: Arc::clone(&needs_init),
        });
        self.zero_buffer_uninit.store(true, Ordering::Release);
        Ok((resource, needs_init))
    }

    /// Returns `(resource, needs_init)` when a cached `DEFAULT` zero buffer exists and still
    /// needs its one-time zero-fill (neither committed nor already staged in `shadow`).
    pub(crate) fn uninit_zero_buffer(
        &self,
        shadow: &LazyInitShadow,
    ) -> Option<(ID3D12Resource, Arc<AtomicBool>)> {
        if !self.zero_buffer_uninit.load(Ordering::Acquire) {
            return None;
        }
        let guard = self.zero_buffer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = guard.as_ref() else {
            self.zero_buffer_uninit.store(false, Ordering::Release);
            return None;
        };
        if !slot.needs_init.load(Ordering::Acquire) {
            self.zero_buffer_uninit.store(false, Ordering::Release);
            return None;
        }
        if shadow.has_pending_zero_init(&slot.needs_init) {
            return None;
        }
        Some((slot.resource.clone(), Arc::clone(&slot.needs_init)))
    }

    /// Clears the fast-path uninitialized flag after `LazyInitShadowGuard::commit` when `flag`
    /// still identifies the cached zero buffer.
    pub(crate) fn clear_zero_buffer_uninit_if_matches(&self, flag: &Arc<AtomicBool>) {
        let guard = self.zero_buffer.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_none_or(|slot| Arc::ptr_eq(&slot.needs_init, flag)) {
            self.zero_buffer_uninit.store(false, Ordering::Release);
        }
    }

    /// Drops the cached `DEFAULT` zero buffer outside its mutex (used on device loss).
    pub(crate) fn release_zero_buffer(&self) {
        let dropped = {
            let mut guard = self.zero_buffer.lock().unwrap_or_else(|e| e.into_inner());
            self.zero_buffer_uninit.store(false, Ordering::Release);
            guard.take()
        };
        drop(dropped);
    }

    #[inline]
    pub(crate) fn has_staged(&self) -> bool { self.has_staged.load(Ordering::Acquire) }

    #[inline]
    pub(crate) fn has_in_flight(&self) -> bool { self.has_in_flight.load(Ordering::Acquire) }

    #[inline]
    fn sync_active_or_in_flight(&self, inner: &UploadRingInner) {
        self.has_active_or_in_flight
            .store(!inner.active.is_empty() || !inner.in_flight.is_empty(), Ordering::Release);
        self.has_in_flight.store(
            !inner.in_flight.is_empty() || inner.active.iter().any(|s| s.serial > 0),
            Ordering::Release,
        );
    }

    pub(crate) fn alloc_upload_slice(
        &self,
        device: &ID3D12Device,
        size: u64,
        align: u64,
    ) -> Result<UploadSlice, Dx12Error> {
        if size == 0 {
            return Err(Dx12Error::InvalidArgument("upload slice size must be non-zero".into()));
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.total_uploads += 1;
        if size > UPLOAD_SLAB_SIZE / 2 {
            let mut slab = UploadSlab::new(device, size.max(256), true)?;
            guard.total_map_calls += 1;
            let slice = slab
                .try_alloc(size, align)
                .ok_or_else(|| Dx12Error::OutOfMemory("transient upload alloc failed".into()))?;
            guard.active.push(slab);
            self.has_active_or_in_flight.store(true, Ordering::Release);
            return Ok(slice);
        }

        for slab in guard.active.iter_mut().rev() {
            if !slab.transient {
                if let Some(slice) = slab.try_alloc(size, align) {
                    return Ok(slice);
                }
            }
        }
        let reused_pos = guard
            .recycled
            .iter()
            .enumerate()
            .filter(|(_, s)| s.inner.size >= size)
            .min_by_key(|(_, s)| s.inner.size)
            .map(|(idx, _)| idx);
        let mut slab = if let Some(pos) = reused_pos {
            let mut reused = guard.recycled.swap_remove(pos);
            reused.cursor = 0;
            reused.serial = 0;
            reused
        } else {
            let prev_cap = guard
                .active
                .iter()
                .filter(|s| !s.transient)
                .map(|s| s.inner.size)
                .max()
                .unwrap_or(0);
            let fresh = UploadSlab::new(device, slab_capacity_for(size, prev_cap), false)?;
            guard.total_map_calls += 1;
            fresh
        };
        let slice = slab
            .try_alloc(size, align)
            .ok_or_else(|| Dx12Error::OutOfMemory("upload slab alloc failed".into()))?;
        guard.active.push(slab);
        self.has_active_or_in_flight.store(true, Ordering::Release);
        Ok(slice)
    }

    /// Visits every staged buffer-copy destination in FIFO order without allocating or cloning
    /// handles. Callers locking `dst.map_state` inside `f` must hold `Dx12SyncState::submit_lock`
    /// to serialize against `Dx12Buffer::unmap`.
    pub(crate) fn try_for_each_staged_buffer_destination<E, F>(&self, mut f: F) -> Result<(), E>
    where
        F: FnMut(&Dx12Buffer) -> Result<(), E>,
    {
        if !self.has_staged() {
            return Ok(());
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for copy in &guard.staged {
            if let StagedCopy::Buffer { dst, .. } = copy {
                f(dst)?;
            }
        }
        Ok(())
    }

    pub(crate) fn enqueue_staged_buffer_slice(
        &self,
        slice: UploadSlice,
        dst: Dx12Buffer,
        dst_offset: u64,
        size: u64,
    ) {
        if size == 0 {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.staged.push(StagedCopy::Buffer { slice, dst, dst_offset, size });
        self.has_staged.store(true, Ordering::Release);
    }

    pub(crate) fn stage_buffer_write(
        &self,
        device: &ID3D12Device,
        dst: &Dx12Buffer,
        offset: u64,
        data: &[u8],
    ) -> Result<(), Dx12Error> {
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or_else(|| Dx12Error::InvalidArgument("write_buffer offset overflow".into()))?;
        if end > dst.size() {
            return Err(Dx12Error::InvalidArgument("write_buffer out of bounds".into()));
        }
        let sync = dst.upgrade_sync()?;
        if dst.heap_type == D3D12_HEAP_TYPE_UPLOAD {
            // Serialize direct host writes against other `write_buffer` calls and queue submits;
            // never hold `submit_lock` across a blocking GPU fence wait.
            let _write_guard = dst.host_write_lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let submit_guard = sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
                let map_state = dst.map_state.lock().unwrap_or_else(|e| e.into_inner());
                if *map_state != BufferMapState::Unmapped {
                    return Err(Dx12Error::InvalidArgument(
                        "cannot write_buffer into an UPLOAD buffer while mapped".into(),
                    ));
                }
                let leases = dst.map_leases.lock().unwrap_or_else(|e| e.into_inner());
                if !leases.is_empty() {
                    return Err(Dx12Error::InvalidArgument(
                        "cannot write_buffer while mapped range views are active".into(),
                    ));
                }
                let used = dst.last_used_serial.load(Ordering::Acquire);
                if used > 0 {
                    let Some(done) = sync.fence.reached(device) else {
                        return Err(Dx12Error::DeviceLost(
                            "device removed during write_buffer".into(),
                        ));
                    };
                    if done < used {
                        drop(leases);
                        drop(map_state);
                        drop(submit_guard);
                        let _ = sync.fence.wait(device, used, None)?;
                        continue;
                    }
                }
                if let Some(ptr) = dst.mapped_ptr {
                    // SAFETY: bounds checked with `checked_add`, serialized by `host_write_lock`
                    // and `submit_lock`, verified unmapped with zero active view leases, and GPU
                    // has reached `last_used_serial`.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            data.as_ptr(),
                            ptr.as_ptr().add(offset as usize),
                            data.len(),
                        );
                    }
                    return Ok(());
                }
                break;
            }
        }
        {
            let upcoming = sync.fence.last_submitted().saturating_add(1);
            ensure_buffer_submittable(dst, upcoming)?;
        }
        let mut slice = self.alloc_upload_slice(device, data.len() as u64, 4)?;
        slice.copy_from_slice(data);
        self.enqueue_checked_buffer_slice(&sync, dst, offset, slice)
    }

    /// Releases an [`UploadSlice`] guaranteed never to have been referenced by any command list or
    /// staged copy: transient slabs are removed from `active` and dropped strictly outside
    /// `self.inner`, and tail allocations on pooled slabs rewind `cursor`.
    pub(crate) fn reclaim_unused_slice(&self, slice: UploadSlice) {
        let slab_arc = Arc::clone(&slice.slab);
        let slice_offset = slice.upload_ref.offset;
        let slice_end = slice_offset.saturating_add(slice.upload_ref.size);
        let mut dropped: Option<UploadSlab> = None;
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // `slab_arc` keeps `UploadSlabInner` and its `ID3D12Resource` alive while `guard` is
            // held; dropping `slice` here only decrements `active_leases` atomically.
            drop(slice);
            if let Some(pos) = guard.active.iter().position(|s| Arc::ptr_eq(&s.inner, &slab_arc)) {
                let slab = &mut guard.active[pos];
                if slab.transient && slab.inner.active_leases.load(Ordering::Acquire) == 0 {
                    dropped = Some(guard.active.swap_remove(pos));
                    self.sync_active_or_in_flight(&guard);
                } else if !slab.transient && slab.cursor == slice_end {
                    slab.cursor = slice_offset;
                }
            }
        }
        drop(dropped);
        drop(slab_arc);
    }

    /// Commits a caller-filled [`UploadSlice`] into `dst` at drop time without allocating or
    /// copying for `DEFAULT`/`READBACK` buffers. `UPLOAD`-heap destinations copy directly under
    /// `host_write_lock` because D3D12 forbids `CopyBufferRegion` into `GENERIC_READ` upload heaps,
    /// then immediately reclaim the unused staging slice.
    pub(crate) fn commit_buffer_write_slice(
        &self,
        device: &ID3D12Device,
        sync: &Dx12SyncState,
        dst: &Dx12Buffer,
        offset: u64,
        slice: UploadSlice,
    ) -> Result<(), Dx12Error> {
        let size = slice.upload_ref.size;
        let Some(end) = offset.checked_add(size) else {
            self.reclaim_unused_slice(slice);
            return Err(Dx12Error::InvalidArgument("write_buffer offset overflow".into()));
        };
        if end > dst.size() {
            self.reclaim_unused_slice(slice);
            return Err(Dx12Error::InvalidArgument("write_buffer out of bounds".into()));
        }
        if dst.heap_type == D3D12_HEAP_TYPE_UPLOAD {
            let res = if dst.mapped_ptr.is_some() {
                self.stage_buffer_write(device, dst, offset, &slice)
            } else {
                Err(Dx12Error::InvalidArgument(
                    "cannot write_buffer into an unmapped UPLOAD buffer".into(),
                ))
            };
            self.reclaim_unused_slice(slice);
            return res;
        }
        self.enqueue_checked_buffer_slice(sync, dst, offset, slice)
    }

    fn enqueue_checked_buffer_slice(
        &self,
        sync: &Dx12SyncState,
        dst: &Dx12Buffer,
        offset: u64,
        slice: UploadSlice,
    ) -> Result<(), Dx12Error> {
        let size = slice.upload_ref.size;
        let rejected = {
            let _submit_guard = sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            let upcoming = sync.fence.last_submitted().saturating_add(1);
            match ensure_buffer_submittable(dst, upcoming) {
                Ok(()) => {
                    self.enqueue_staged_buffer_slice(slice, dst.clone(), offset, size);
                    return Ok(());
                }
                Err(err) => err,
            }
        };
        self.reclaim_unused_slice(slice);
        Err(rejected)
    }

    /// Stages a texture upload for the requested `aspect` and aligns multi-layer array slice
    /// strides to 512 bytes.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stage_texture_write(
        &self,
        device: &ID3D12Device,
        dst: &Dx12Texture,
        mip_level: u32,
        origin: types::Origin3d,
        aspect: types::TextureAspect,
        data: &[u8],
        layout: types::TexelCopyBufferLayout,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        if mip_level >= dst.mip_level_count {
            return Err(Dx12Error::InvalidArgument("write_texture mip_level out of range".into()));
        }
        let resolved = resolve_dx12_texture_copy(dst, aspect)?;
        let plan = plan_staged_texture_write(
            dst.format, dst.dimension, dst.size, dst.mip_level_count, dst.sample_count,
            mip_level, origin, layout, size, resolved,
        )?;
        if size.width == 0 || size.height == 0 || size.depth_or_array_layers == 0 {
            return Ok(());
        }
        validate_staged_texture_source_len(
            data.len(),
            layout.offset,
            size.depth_or_array_layers,
            &plan,
        )?;
        let mut slice = self.alloc_upload_slice(
            device,
            plan.total_bytes,
            u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT),
        )?;
        let copy_len = plan.dense_row as usize;
        let src_slice_stride = u64::from(plan.src_rows_per_img) * u64::from(plan.src_row_stride);
        for z in 0..size.depth_or_array_layers {
            for y in 0..plan.height_blocks {
                let s_off = u64::from(z)
                    .checked_mul(src_slice_stride)
                    .and_then(|v| layout.offset.checked_add(v))
                    .and_then(|v| v.checked_add(u64::from(y) * u64::from(plan.src_row_stride)))
                    .and_then(|v| usize::try_from(v).ok())
                    .ok_or_else(|| Dx12Error::InvalidArgument("source copy offset overflow".into()))?;
                let s_end = s_off
                    .checked_add(copy_len)
                    .ok_or_else(|| Dx12Error::InvalidArgument("source copy end overflow".into()))?;
                if s_end > data.len() {
                    return Err(Dx12Error::InvalidArgument("write_texture data slice too small".into()));
                }
                let d_off = (u64::from(z) * plan.slice_bytes + u64::from(y) * u64::from(plan.dst_row_pitch)) as usize;
                slice[d_off..d_off + copy_len].copy_from_slice(&data[s_off..s_end]);
            }
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.staged.push(StagedCopy::Texture {
            slice,
            dst: dst.clone(),
            mip_level,
            plane: plan.plane,
            origin,
            size,
            row_pitch: plan.dst_row_pitch,
            slice_bytes: plan.slice_bytes,
            format: plan.footprint_format,
        });
        self.has_staged.store(true, Ordering::Release);
        Ok(())
    }

    fn recycle_staged_vec(&self, mut copies: Vec<StagedCopy>) {
        copies.clear();
        if copies.capacity() > STAGED_COPIES_RETAIN_CAP {
            copies.shrink_to(STAGED_COPIES_RETAIN_CAP);
        }
        if copies.capacity() == 0 {
            return;
        }
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.staged.is_empty() && guard.staged.capacity() < copies.capacity() {
                std::mem::swap(&mut guard.staged, &mut copies);
            }
        }
        drop(copies);
    }

    fn requeue_staged_front(&self, mut copies: Vec<StagedCopy>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.staged.is_empty() {
            copies.append(&mut guard.staged);
        }
        self.has_staged.store(!copies.is_empty(), Ordering::Release);
        guard.staged = copies;
    }

    /// Flushes staged CPU-to-GPU copies into `preamble` (called under `submit_lock`), opening
    /// a direct command list only when at least one staged copy is queued.
    /// Returned [`StagedUploadGuard`] restores drained copies on drop until `commit` runs.
    pub(crate) fn flush_staged_copies(
        self: &Arc<Self>,
        sync: &Dx12SyncState,
        preamble: &mut PendingPreamble<'_>,
        lazy_shadow: &mut LazyInitShadow,
    ) -> Result<Option<StagedUploadGuard>, Dx12Error> {
        let copies = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.staged.is_empty() {
                return Ok(None);
            }
            self.has_staged.store(false, Ordering::Release);
            std::mem::take(&mut guard.staged)
        };
        let staged_guard = StagedUploadGuard { ring: Arc::clone(self), copies };
        let device = &sync.device;
        let (list, scratch) = preamble.get_or_open(
            "CreateCommandAllocator(upload)",
            "CreateCommandList(upload)",
        )?;
        let mut commands = 0u32;
        // Run texture lazy-init clears first (they emit their own direct transitions on `list`) so
        // every remaining `COPY_DEST` transition can be collected and emitted in one batch.
        for copy in &staged_guard.copies {
            let StagedCopy::Texture { dst, mip_level, origin, size, .. } = copy else { continue };
            let (mip_level, origin, size) = (*mip_level, *origin, *size);
            let skip_clear = can_skip_non_rtds_init(
                dst, false, dst.size.mip_level_size(mip_level, dst.dimension), origin, size,
            );
            let layers = if dst.dimension == types::TextureDimension::D3 {
                0..1
            } else {
                origin.z..origin.z.saturating_add(size.depth_or_array_layers).min(dst.array_layer_count)
            };
            for layer in layers {
                commands = commands.saturating_add(ensure_subresource_initialized_direct(
                    device, self, list, dst, mip_level, layer, skip_clear, lazy_shadow, &mut scratch.retained,
                )?);
            }
        }
        scratch.raw_barriers.clear();
        for copy in &staged_guard.copies {
            match copy {
                StagedCopy::Buffer { dst, .. } => {
                    if let Some(before) = dst.take_copy_dest_transition(lazy_shadow) {
                        // SAFETY: `dst` stays owned by `staged_guard.copies` across `ResourceBarrier`.
                        scratch.raw_barriers.push(unsafe {
                            copy_dest_barrier(&dst.resource, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, before)
                        });
                    }
                }
                StagedCopy::Texture { dst, mip_level, plane, origin, size, .. } => {
                    let layers = if dst.dimension == types::TextureDimension::D3 {
                        0..1
                    } else {
                        origin.z..origin.z.saturating_add(size.depth_or_array_layers).min(dst.array_layer_count)
                    };
                    for layer in layers {
                        let sub = dst.calc_subresource_plane(*mip_level, layer, *plane);
                        if let Some(before) = dst.take_subresource_copy_dest_transition(sub, lazy_shadow) {
                            // SAFETY: `dst` stays owned by `staged_guard.copies` across `ResourceBarrier`.
                            scratch.raw_barriers.push(unsafe {
                                copy_dest_barrier(&dst.resource, sub, before)
                            });
                        }
                    }
                }
            }
        }
        let barrier_count = scratch.raw_barriers.len();
        if barrier_count != 0 {
            // SAFETY: valid deduplicated `COPY_DEST` barrier batch (repeated writes to the same
            // resource/subresource observe `COPY_DEST` on subsequent visits); cleared immediately
            // so no borrowed `ManuallyDrop` COM pointer lingers.
            unsafe { list.ResourceBarrier(&scratch.raw_barriers) };
            scratch.raw_barriers.clear();
        }
        #[cfg(test)]
        {
            self.last_barrier_calls.store(usize::from(barrier_count != 0), Ordering::Release);
            self.last_barrier_count.store(barrier_count, Ordering::Release);
        }
        for copy in &staged_guard.copies {
            match copy {
                StagedCopy::Buffer { slice, dst, dst_offset, size } => {
                    let (dst_offset, size) = (*dst_offset, *size);
                    if lazy_shadow.buffer_needs_zero(dst) {
                        commands = commands.saturating_add(zero_buffer_uncovered(
                            device, self, list, dst, dst_offset, size, lazy_shadow, &mut scratch.retained,
                        )?);
                        lazy_shadow.mark_buffer_zeroed(dst);
                    }
                    let (src, src_offset) = (&slice.upload_ref.resource, slice.upload_ref.offset);
                    // SAFETY: valid buffer copy region; `slice` stays pinned in `staged_guard`.
                    unsafe { list.CopyBufferRegion(&dst.resource, dst_offset, src, src_offset, size) };
                    commands = commands.saturating_add(1);
                    scratch.retained.buffers.push(dst.clone());
                }
                StagedCopy::Texture { slice, dst, mip_level, plane, origin, size, row_pitch, slice_bytes, format } => {
                    let (mip_level, plane, origin, size, row_pitch, slice_bytes, format) =
                        (*mip_level, *plane, *origin, *size, *row_pitch, *slice_bytes, *format);
                    let (src, src_offset) = (&slice.upload_ref.resource, slice.upload_ref.offset);
                    if dst.dimension == types::TextureDimension::D3 {
                        let sub = dst.calc_subresource_plane(mip_level, 0, plane);
                        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                            // SAFETY: `src` is pinned by `slice` in `staged_guard` until commit.
                            pResource: unsafe { borrow_interface_temporarily(src) },
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                    Offset: src_offset,
                                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                        Format: format,
                                        Width: size.width,
                                        Height: size.height,
                                        Depth: size.depth_or_array_layers,
                                        RowPitch: row_pitch,
                                    },
                                },
                            },
                        };
                        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                            // SAFETY: `dst` is kept in `retained.textures`.
                            pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
                        };
                        // SAFETY: valid 3D placed-footprint copy on open command list.
                        unsafe {
                            list.CopyTextureRegion(&dst_loc, origin.x, origin.y, origin.z, &src_loc, None);
                        }
                        commands = commands.saturating_add(1);
                    } else {
                        let end_layer = origin
                            .z
                            .saturating_add(size.depth_or_array_layers)
                            .min(dst.array_layer_count);
                        for layer in origin.z..end_layer {
                            let layer_idx = layer - origin.z;
                            let sub = dst.calc_subresource_plane(mip_level, layer, plane);
                            let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                                // SAFETY: `src` is pinned by `slice` in `staged_guard` until commit.
                                pResource: unsafe { borrow_interface_temporarily(src) },
                                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                        Offset: src_offset + u64::from(layer_idx) * slice_bytes,
                                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                            Format: format,
                                            Width: size.width,
                                            Height: size.height,
                                            Depth: 1,
                                            RowPitch: row_pitch,
                                        },
                                    },
                                },
                            };
                            let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                                // SAFETY: `dst` is kept in `retained.textures`.
                                pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
                                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
                            };
                            // SAFETY: valid per-array-layer copy on open command list.
                            unsafe {
                                list.CopyTextureRegion(&dst_loc, origin.x, origin.y, 0, &src_loc, None);
                            }
                        }
                        commands = commands.saturating_add(end_layer.saturating_sub(origin.z));
                    }
                    scratch.retained.textures.push(dst.clone());
                }
            }
        }
        preamble.add_commands(commands);
        Ok(Some(staged_guard))
    }

    /// Atomically converts all retained [`UploadSlice`]s in `submitted` into [`UploadSlabPin`]s
    /// and seals active slabs with `active_leases == 0` to `in_flight` under one lock.
    pub(crate) fn seal_submitted_and_active<const N: usize>(
        &self,
        submitted: &mut SmallBuf<Dx12CommandBuffer, N>,
        serial: u64,
    ) {
        let has_slices =
            submitted.iter().any(|cb| !cb.scratch.retained.upload_slices.is_empty());
        if !has_slices && !self.has_active_or_in_flight.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if has_slices {
            for cb in submitted.iter_mut() {
                let retained = &mut cb.scratch.retained;
                for slice in retained.upload_slices.drain(..) {
                    retained.upload_slab_pins.push(slice.into_slab_pin());
                }
            }
        }
        Self::seal_active_locked(&mut guard, serial);
        self.sync_active_or_in_flight(&guard);
    }

    #[allow(dead_code)]
    pub(crate) fn seal_active_serial(&self, serial: u64) {
        if !self.has_active_or_in_flight.load(Ordering::Acquire) { return; }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::seal_active_locked(&mut guard, serial);
        self.sync_active_or_in_flight(&guard);
    }

    fn seal_active_locked(inner: &mut UploadRingInner, serial: u64) {
        for slab in inner.active.extract_if(.., |slab| {
            slab.serial = serial;
            slab.inner.active_leases.load(Ordering::Acquire) == 0
        }) {
            inner.in_flight.push_back(slab);
        }
    }

    #[inline]
    fn retire_slab(slab: UploadSlab, recycled: &mut Vec<UploadSlab>, dropped: &mut SmallBuf<UploadSlab, 4>) {
        if slab.transient {
            dropped.push(slab);
        } else if recycled.len() < MAX_RECYCLED_SLABS {
            recycled.push(slab);
        } else if slab.inner.size <= BASE_SLAB_BYTES
            && let Some(pos) = recycled.iter().position(|s| s.inner.size > BASE_SLAB_BYTES)
        {
            dropped.push(std::mem::replace(&mut recycled[pos], slab));
        } else {
            dropped.push(slab);
        }
    }

    /// Drops grown (`> BASE_SLAB_BYTES`) and excess base-size completed recycled slabs beyond
    /// [`TRIM_RETAIN_SLABS`] outside `self.inner`.
    pub(crate) fn trim(&self) { self.trim_to(TRIM_RETAIN_SLABS); }

    /// Drops grown (`> BASE_SLAB_BYTES`) and excess base-size completed recycled slabs beyond
    /// `retain` strictly outside `self.inner`.
    pub(crate) fn trim_to(&self, retain: usize) {
        let mut dropped: SmallBuf<UploadSlab, 4> = SmallBuf::new();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.recycled.len() > 4 { dropped.reserve(guard.recycled.len()); }
        let mut kept_base = 0usize;
        for slab in guard.recycled.extract_if(.., |slab| {
            if slab.inner.size > BASE_SLAB_BYTES || kept_base >= retain {
                true
            } else {
                kept_base += 1;
                false
            }
        }) {
            dropped.push(slab);
        }
        if guard.recycled.is_empty() { guard.recycled.shrink_to_fit(); }
        drop(guard); drop(dropped);
    }

    pub(crate) fn retire_up_to(&self, completed: u64) {
        if !self.has_active_or_in_flight.load(Ordering::Acquire) { return; }
        let mut dropped_transients: SmallBuf<UploadSlab, 4> = SmallBuf::new();
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let inner = &mut *guard;
            // Reserve before popping so OOM cannot drop a slab under `self.inner`
            // (count by `serial` only; `UploadSlice::drop` may zero `active_leases` concurrently).
            let max_drop = inner.in_flight.iter().filter(|s| s.serial <= completed).count()
                + inner.active.iter().filter(|s| s.serial > 0 && s.serial <= completed).count();
            if max_drop > 4 { dropped_transients.reserve(max_drop); }
            for _ in 0..inner.in_flight.len() {
                let Some(slab) = inner.in_flight.pop_front() else { break };
                if slab.serial <= completed && slab.inner.active_leases.load(Ordering::Acquire) == 0 {
                    Self::retire_slab(slab, &mut inner.recycled, &mut dropped_transients);
                } else {
                    inner.in_flight.push_back(slab);
                }
            }
            for slab in inner.active.extract_if(.., |slab| {
                slab.serial > 0 && slab.serial <= completed
                    && slab.inner.active_leases.load(Ordering::Acquire) == 0
            }) {
                Self::retire_slab(slab, &mut inner.recycled, &mut dropped_transients);
            }
            self.sync_active_or_in_flight(inner);
        }
        drop(dropped_transients);
    }

    pub fn stats(&self) -> UploadRingStats {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        UploadRingStats {
            active_slabs: g.active.len(), in_flight_slabs: g.in_flight.len(),
            recycled_slabs: g.recycled.len(), total_map_calls: g.total_map_calls, total_uploads: g.total_uploads,
        }
    }

    #[cfg(test)]
    pub(super) fn staged_buf_for_test(&self) -> (usize, usize) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (guard.staged.capacity(), guard.staged.as_ptr().addr())
    }

    #[cfg(test)]
    pub(super) fn drop_empty_guard_with_capacity_for_test(self: &Arc<Self>, cap: usize) -> usize {
        drop(StagedUploadGuard { ring: Arc::clone(self), copies: Vec::with_capacity(cap) });
        self.staged_buf_for_test().0
    }

    #[cfg(test)]
    pub(super) fn last_barrier_batch_for_test(&self) -> (usize, usize) {
        (self.last_barrier_calls.load(Ordering::Acquire), self.last_barrier_count.load(Ordering::Acquire))
    }

    #[cfg(test)]
    pub(crate) fn queue_state_for_test(&self) -> (usize, usize, Vec<u64>, Vec<u64>) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (
            g.active.capacity(), g.in_flight.capacity(),
            g.active.iter().map(|s| s.serial).collect(), g.in_flight.iter().map(|s| s.serial).collect(),
        )
    }
}

#[cfg(test)]
#[path = "ring_grow_tests.rs"]
mod ring_grow_tests;
