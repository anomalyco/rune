//! Persistently mapped 4 MiB `D3D12_HEAP_TYPE_UPLOAD` slab ring recycled by completed `u64`
//! serial and pinned by RAII [`UploadSlice`] leases so no slab can be recycled or unmapped while
//! any CPU writer slice is still alive.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::win_com::d3d12::*;
use crate::win_com::{DXGI_FORMAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC, SendCom};

use super::{Dx12Buffer, Dx12Texture, is_full_subresource_slice, resolve_dx12_texture_copy};
use crate::dx12::command::{LazyInitShadow, RetainedResources, ensure_subresource_initialized_direct};
use crate::dx12::readback::BufferMapState;
use crate::dx12::sync::{DrainTracker, ensure_buffer_submittable};
use crate::dx12::{Dx12CommandBuffer, Dx12Error, borrow_interface_temporarily};
use crate::types;

const UPLOAD_SLAB_SIZE: u64 = 4 * 1024 * 1024;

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

/// Exclusive CPU-writable RAII handle into a persistently mapped 4 MiB `UPLOAD` slab.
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
        let align = align.max(1);
        let offset = (self.cursor.checked_add(align - 1)?) & !(align - 1);
        let end = offset.checked_add(size)?;
        if end > self.inner.size {
            return None;
        }
        self.cursor = end;
        self.inner.active_leases.fetch_add(1, Ordering::AcqRel);
        // SAFETY: `offset < end <= self.inner.size` inside persistently mapped `self.inner.mapped`.
        let ptr = unsafe { NonNull::new_unchecked(self.inner.mapped.as_ptr().add(offset as usize)) };
        Some(UploadSlice {
            upload_ref: UploadRef {
                resource: self.inner.resource.clone(),
                offset,
                size,
            },
            slab: Arc::clone(&self.inner),
            ptr,
            len: size as usize,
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
        rows_per_slice: u32,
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
        if !self.copies.is_empty() {
            self.ring.requeue_staged_front(std::mem::take(&mut self.copies));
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

/// Persistently mapped `D3D12_HEAP_TYPE_UPLOAD` slab ring recycled by completed `u64` serial.
pub struct UploadRing {
    inner: Mutex<UploadRingInner>,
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
        })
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
            return Ok(slice);
        }

        for slab in guard.active.iter_mut().rev() {
            if !slab.transient {
                if let Some(slice) = slab.try_alloc(size, align) {
                    return Ok(slice);
                }
            }
        }
        let mut slab = if let Some(mut reused) = guard.recycled.pop() {
            reused.cursor = 0;
            reused.serial = 0;
            reused
        } else {
            guard.total_map_calls += 1;
            UploadSlab::new(device, UPLOAD_SLAB_SIZE, false)?
        };
        let slice = slab
            .try_alloc(size, align)
            .ok_or_else(|| Dx12Error::OutOfMemory("upload slab alloc failed".into()))?;
        guard.active.push(slab);
        Ok(slice)
    }

    pub(crate) fn staged_buffer_destinations(&self) -> Vec<Dx12Buffer> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .staged
            .iter()
            .filter_map(|copy| match copy {
                StagedCopy::Buffer { dst, .. } => Some(dst.clone()),
                StagedCopy::Texture { .. } => None,
            })
            .collect()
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
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .staged
            .push(StagedCopy::Buffer { slice, dst, dst_offset, size });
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
        if dst.heap_type == D3D12_HEAP_TYPE_UPLOAD {
            // Serialize direct host writes against other `write_buffer` calls and queue submits;
            // never hold `submit_lock` across a blocking GPU fence wait.
            let _write_guard = dst.host_write_lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let submit_guard = dst.sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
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
                    let Some(done) = dst.sync.fence.reached(device) else {
                        return Err(Dx12Error::DeviceLost(
                            "device removed during write_buffer".into(),
                        ));
                    };
                    if done < used {
                        drop(leases);
                        drop(map_state);
                        drop(submit_guard);
                        let _ = dst.sync.fence.wait(device, used, None)?;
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
            let upcoming = dst.sync.fence.last_submitted().saturating_add(1);
            ensure_buffer_submittable(dst, upcoming)?;
        }
        let mut slice = self.alloc_upload_slice(device, data.len() as u64, 4)?;
        slice.copy_from_slice(data);
        {
            let _submit_guard = dst.sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            let upcoming = dst.sync.fence.last_submitted().saturating_add(1);
            ensure_buffer_submittable(dst, upcoming)?;
            self.enqueue_staged_buffer_slice(slice, dst.clone(), offset, data.len() as u64);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stage_texture_write(
        &self,
        device: &ID3D12Device,
        dst: &Dx12Texture,
        mip_level: u32,
        origin: types::Origin3d,
        data: &[u8],
        layout: types::TexelCopyBufferLayout,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        if mip_level >= dst.mip_level_count {
            return Err(Dx12Error::InvalidArgument("write_texture mip_level out of range".into()));
        }
        let resolved = resolve_dx12_texture_copy(dst, types::TextureAspect::All)?;
        let ((bw, bh), bpb) = (resolved.block_dim, resolved.bytes_per_block);
        let mip_ext = resolved.mip_extent(dst, mip_level);
        if resolved.requires_full_subresource
            && !is_full_subresource_slice(dst.dimension, mip_ext, origin, size)
        {
            return Err(Dx12Error::InvalidArgument(
                "write_texture depth-stencil copy must cover the full subresource".into(),
            ));
        }
        let end_x = origin.x.checked_add(size.width).ok_or_else(|| {
            Dx12Error::InvalidArgument("write_texture x + width overflow".into())
        })?;
        let end_y = origin.y.checked_add(size.height).ok_or_else(|| {
            Dx12Error::InvalidArgument("write_texture y + height overflow".into())
        })?;
        let end_z = origin.z.checked_add(size.depth_or_array_layers).ok_or_else(|| {
            Dx12Error::InvalidArgument("write_texture z + depth overflow".into())
        })?;
        if end_x > mip_ext.width || end_y > mip_ext.height || end_z > mip_ext.depth_or_array_layers {
            return Err(Dx12Error::InvalidArgument("write_texture region exceeds mip extent".into()));
        }
        if origin.x % bw != 0 || origin.y % bh != 0 || size.width % bw != 0 || size.height % bh != 0
        {
            return Err(Dx12Error::InvalidArgument(
                "write_texture origin/size must align to format block dimensions".into(),
            ));
        }

        let width_blocks = size.width / bw;
        let height_blocks = size.height / bh;
        let dense_row = width_blocks.checked_mul(bpb).ok_or_else(|| {
            Dx12Error::InvalidArgument("write_texture row size overflow".into())
        })?;
        let src_row_stride = layout.bytes_per_row.unwrap_or(dense_row);
        if src_row_stride < dense_row {
            return Err(Dx12Error::InvalidArgument("bytes_per_row smaller than row size".into()));
        }
        let align_mask = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1;
        let dst_row_pitch = (dense_row.checked_add(align_mask).ok_or_else(|| {
            Dx12Error::InvalidArgument("write_texture row pitch overflow".into())
        })?) & !align_mask;
        let src_rows_per_img = layout.rows_per_image.unwrap_or(height_blocks);
        if src_rows_per_img < height_blocks {
            return Err(Dx12Error::InvalidArgument("rows_per_image smaller than height blocks".into()));
        }
        let slice_bytes = u64::from(dst_row_pitch)
            .checked_mul(u64::from(height_blocks))
            .ok_or_else(|| Dx12Error::InvalidArgument("write_texture slice bytes overflow".into()))?;
        let total_bytes = slice_bytes
            .checked_mul(u64::from(size.depth_or_array_layers))
            .ok_or_else(|| Dx12Error::InvalidArgument("write_texture total bytes overflow".into()))?;

        let mut slice = self.alloc_upload_slice(
            device,
            total_bytes,
            u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT),
        )?;
        let src_base = usize::try_from(layout.offset)
            .map_err(|_| Dx12Error::InvalidArgument("layout offset overflows usize".into()))?;
        let copy_len = dense_row as usize;
        for z in 0..size.depth_or_array_layers {
            for y in 0..height_blocks {
                let s_off = src_base
                    .checked_add((z as usize).saturating_mul(src_rows_per_img as usize).saturating_mul(src_row_stride as usize))
                    .and_then(|v| v.checked_add((y as usize).saturating_mul(src_row_stride as usize)))
                    .ok_or_else(|| Dx12Error::InvalidArgument("source copy offset overflow".into()))?;
                let s_end = s_off
                    .checked_add(copy_len)
                    .ok_or_else(|| Dx12Error::InvalidArgument("source copy end overflow".into()))?;
                if s_end > data.len() {
                    return Err(Dx12Error::InvalidArgument("write_texture data slice too small".into()));
                }
                let d_off = ((z * height_blocks + y) as usize) * (dst_row_pitch as usize);
                slice[d_off..d_off + copy_len].copy_from_slice(&data[s_off..s_end]);
            }
        }
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .staged
            .push(StagedCopy::Texture {
            slice,
            dst: dst.clone(),
            mip_level,
            plane: resolved.plane,
            origin,
            size,
            row_pitch: dst_row_pitch,
            rows_per_slice: height_blocks,
            format: resolved.footprint_format,
        });
        Ok(())
    }

    fn requeue_staged_front(&self, mut copies: Vec<StagedCopy>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.staged.is_empty() {
            copies.append(&mut guard.staged);
        }
        guard.staged = copies;
    }

    /// Flushes staged CPU-to-GPU copies onto a direct command list (called under `submit_lock`).
    /// Returned [`StagedUploadGuard`] restores drained copies on drop until `commit` runs.
    pub(crate) fn flush_staged_copies(
        self: &Arc<Self>,
        device: &ID3D12Device,
        drain: &DrainTracker,
        lazy_shadow: &mut LazyInitShadow,
    ) -> Result<Option<(Dx12CommandBuffer, StagedUploadGuard)>, Dx12Error> {
        let copies = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.staged.is_empty() {
                return Ok(None);
            }
            std::mem::take(&mut guard.staged)
        };
        let staged_guard = StagedUploadGuard { ring: Arc::clone(self), copies };
        // SAFETY: create a direct allocator + command list for this upload batch.
        let allocator: ID3D12CommandAllocator =
            unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                .map_err(|e| Dx12Error::from_win("CreateCommandAllocator(upload)", &e))?;
        // SAFETY: create an open direct command list using `allocator`.
        let list: ID3D12GraphicsCommandList =
            unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None) }
                .map_err(|e| Dx12Error::from_win("CreateCommandList(upload)", &e))?;

        let mut retained = RetainedResources::default();
        let record_res = (|| -> Result<(), Dx12Error> {
        for copy in &staged_guard.copies {
            match copy {
                StagedCopy::Buffer { slice, dst, dst_offset, size } => {
                    let (dst_offset, size) = (*dst_offset, *size);
                    lazy_shadow.save_buf_state(dst);
                    dst.transition_on(&list, D3D12_RESOURCE_STATE_COPY_DEST);
                    let (src, src_offset) = (&slice.upload_ref.resource, slice.upload_ref.offset);
                    // SAFETY: valid buffer copy region; `slice` stays pinned in `staged_guard`.
                    unsafe { list.CopyBufferRegion(&dst.resource, dst_offset, src, src_offset, size) };
                    retained.buffers.push(dst.clone());
                }
                StagedCopy::Texture { slice, dst, mip_level, plane, origin, size, row_pitch, rows_per_slice, format } => {
                    let (mip_level, plane, origin, size, row_pitch, rows_per_slice, format) =
                        (*mip_level, *plane, *origin, *size, *row_pitch, *rows_per_slice, *format);
                    let (src, src_offset) = (&slice.upload_ref.resource, slice.upload_ref.offset);
                    if dst.dimension == types::TextureDimension::D3 {
                        ensure_subresource_initialized_direct(&list, dst, mip_level, 0, lazy_shadow, &mut retained)?;
                        lazy_shadow.save_tex_state(dst);
                        let sub = dst.calc_subresource_plane(mip_level, 0, plane);
                        dst.transition_subresource_on(&list, sub, D3D12_RESOURCE_STATE_COPY_DEST);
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
                    } else {
                        let slice_bytes = u64::from(row_pitch) * u64::from(rows_per_slice);
                        let end_layer = origin
                            .z
                            .saturating_add(size.depth_or_array_layers)
                            .min(dst.array_layer_count);
                        for layer in origin.z..end_layer {
                            let layer_idx = layer - origin.z;
                            ensure_subresource_initialized_direct(&list, dst, mip_level, layer, lazy_shadow, &mut retained)?;
                            lazy_shadow.save_tex_state(dst);
                            let sub = dst.calc_subresource_plane(mip_level, layer, plane);
                            dst.transition_subresource_on(&list, sub, D3D12_RESOURCE_STATE_COPY_DEST);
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
                    }
                    retained.textures.push(dst.clone());
                }
            }
        }
        Ok(())
        })();
        if let Err(err) = record_res {
            // SAFETY: close the open upload command list before dropping list then allocator.
            unsafe { list.Close() }.ok();
            return Err(err);
        }
        let drain_marker = drain.record(&list);
        // SAFETY: closing open upload command list prior to submission.
        unsafe { list.Close() }.map_err(|e| Dx12Error::from_win("Close(upload)", &e))?;
        Ok(Some((Dx12CommandBuffer {
            // SAFETY: upload allocator is exclusively owned by this command buffer.
            allocator: Some(unsafe { SendCom::from_wrapper(allocator) }),
            trim_state: None,
            stats: Default::default(),
            // SAFETY: closed upload command list is exclusively owned by this command buffer.
            list: Some(unsafe { SendCom::from_wrapper(list) }),
            drain_marker,
            initial_tex_states: Vec::new(),
            initial_buf_states: Vec::new(),
            lazy_init_ops: Vec::new(),
            retained,
            pending_maps: Vec::new(),
            pending_work_done: Vec::new(),
        }, staged_guard)))
    }

    /// Atomically converts all retained [`UploadSlice`]s in `submitted` into [`UploadSlabPin`]s
    /// and seals active slabs with `active_leases == 0` to `in_flight` under one lock.
    pub(crate) fn seal_submitted_and_active(
        &self,
        submitted: &mut [Dx12CommandBuffer],
        serial: u64,
    ) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for cb in submitted {
            for slice in cb.retained.upload_slices.drain(..) {
                cb.retained.upload_slab_pins.push(slice.into_slab_pin());
            }
        }
        Self::seal_active_locked(&mut guard, serial);
    }

    #[allow(dead_code)]
    pub(crate) fn seal_active_serial(&self, serial: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::seal_active_locked(&mut guard, serial);
    }

    fn seal_active_locked(inner: &mut UploadRingInner, serial: u64) {
        let mut still_active = Vec::new();
        for mut slab in inner.active.drain(..) {
            slab.serial = serial;
            if slab.inner.active_leases.load(Ordering::Acquire) > 0 {
                still_active.push(slab);
            } else {
                inner.in_flight.push_back(slab);
            }
        }
        inner.active = still_active;
    }

    pub(crate) fn retire_up_to(&self, completed: u64) {
        let mut dropped_transients = Vec::new();
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut keep_pinned = VecDeque::new();
            while let Some(slab) = guard.in_flight.pop_front() {
                let leases = slab.inner.active_leases.load(Ordering::Acquire);
                if slab.serial <= completed && leases == 0 {
                    if slab.transient || guard.recycled.len() >= 4 {
                        dropped_transients.push(slab);
                    } else {
                        guard.recycled.push(slab);
                    }
                } else {
                    keep_pinned.push_back(slab);
                }
            }
            guard.in_flight = keep_pinned;

            let mut still_active = Vec::new();
            for slab in std::mem::take(&mut guard.active) {
                let leases = slab.inner.active_leases.load(Ordering::Acquire);
                if slab.serial > 0 && slab.serial <= completed && leases == 0 {
                    if slab.transient || guard.recycled.len() >= 4 {
                        dropped_transients.push(slab);
                    } else {
                        guard.recycled.push(slab);
                    }
                } else {
                    still_active.push(slab);
                }
            }
            guard.active = still_active;
        }
        drop(dropped_transients);
    }

    pub fn stats(&self) -> UploadRingStats {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        UploadRingStats {
            active_slabs: guard.active.len(),
            in_flight_slabs: guard.in_flight.len(),
            recycled_slabs: guard.recycled.len(),
            total_map_calls: guard.total_map_calls,
            total_uploads: guard.total_uploads,
        }
    }
}