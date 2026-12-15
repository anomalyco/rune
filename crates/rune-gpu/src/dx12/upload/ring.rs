//! Persistently mapped 4 MiB `D3D12_HEAP_TYPE_UPLOAD` slab ring recycled by completed `u64` serial.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

use super::resource::{Dx12Buffer, Dx12Texture};
use crate::dx12::sync::DrainTracker;
use crate::dx12::{Dx12CommandBuffer, Dx12Error, borrow_interface_temporarily, map_texture_format};
use crate::types;

const UPLOAD_SLAB_SIZE: u64 = 4 * 1024 * 1024;

/// Reference to a persistently mapped CPU-writable upload slice returned by `alloc_upload_slice`.
#[derive(Clone)]
pub struct UploadRef {
    pub resource: ID3D12Resource,
    pub offset: u64,
    pub size: u64,
}

/// Exclusive CPU-writable handle into a persistently mapped 4 MiB `UPLOAD` slab.
pub struct UploadSlice {
    pub upload_ref: UploadRef,
    ptr: NonNull<u8>,
    len: usize,
}

impl UploadSlice {
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `ptr` is an exclusively bumped subslice inside a persistently mapped `UPLOAD` slab.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` is an exclusively bumped subslice inside a persistently mapped `UPLOAD` slab.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl std::ops::Deref for UploadSlice {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] { self.as_slice() }
}

impl std::ops::DerefMut for UploadSlice {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] { self.as_mut_slice() }
}

struct UploadSlab {
    resource: ID3D12Resource,
    mapped: NonNull<u8>,
    size: u64,
    cursor: u64,
    serial: u64,
    transient: bool,
}

// SAFETY: `mapped` points into `resource`'s persistently mapped `UPLOAD` buffer; freed in `Drop`.
unsafe impl Send for UploadSlab {}
// SAFETY: all access to `UploadSlab` is synchronized by `UploadRing`'s mutex.
unsafe impl Sync for UploadSlab {}

impl Drop for UploadSlab {
    fn drop(&mut self) {
        // SAFETY: `resource` was persistently mapped once at creation on subresource 0.
        unsafe { self.resource.Unmap(0, None) };
    }
}

impl UploadSlab {
    fn new(device: &ID3D12Device, size: u64, transient: bool) -> Result<Self, Dx12Error> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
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
            resource,
            mapped,
            size,
            cursor: 0,
            serial: 0,
            transient,
        })
    }

    fn try_alloc(&mut self, size: u64, align: u64) -> Option<(u64, NonNull<u8>)> {
        let align = align.max(1);
        let offset = (self.cursor + align - 1) & !(align - 1);
        let end = offset.checked_add(size)?;
        if end > self.size {
            return None;
        }
        self.cursor = end;
        // SAFETY: `offset < end <= self.size` inside `self.mapped`.
        let ptr = unsafe { NonNull::new_unchecked(self.mapped.as_ptr().add(offset as usize)) };
        Some((offset, ptr))
    }
}

enum StagedCopy {
    Buffer {
        src: ID3D12Resource,
        src_offset: u64,
        dst: Dx12Buffer,
        dst_offset: u64,
        size: u64,
    },
    Texture {
        src: ID3D12Resource,
        src_offset: u64,
        dst: Dx12Texture,
        mip_level: u32,
        origin: types::Origin3d,
        size: types::Extent3d,
        row_pitch: u32,
        format: DXGI_FORMAT,
    },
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

    /// Suballocates a CPU-writable slice from a persistently mapped `UPLOAD` slab.
    ///
    /// # Safety
    /// The returned `&mut [u8]` is valid until the next `submit()` + `retire_up_to()` recycles
    /// the slab; callers must finish writing to the slice before calling `queue.submit()`.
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
            let (offset, ptr) = slab
                .try_alloc(size, align)
                .ok_or_else(|| Dx12Error::OutOfMemory("transient upload alloc failed".into()))?;
            let resource = slab.resource.clone();
            guard.active.push(slab);
            return Ok(UploadSlice {
                upload_ref: UploadRef { resource, offset, size },
                ptr,
                len: size as usize,
            });
        }

        if let Some(last) = guard.active.last_mut() {
            if !last.transient {
                if let Some((offset, ptr)) = last.try_alloc(size, align) {
                    let resource = last.resource.clone();
                    return Ok(UploadSlice {
                        upload_ref: UploadRef { resource, offset, size },
                        ptr,
                        len: size as usize,
                    });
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
        let (offset, ptr) = slab
            .try_alloc(size, align)
            .ok_or_else(|| Dx12Error::OutOfMemory("upload slab alloc failed".into()))?;
        let resource = slab.resource.clone();
        guard.active.push(slab);
        Ok(UploadSlice {
            upload_ref: UploadRef { resource, offset, size },
            ptr,
            len: size as usize,
        })
    }

    pub(crate) fn stage_buffer_write(
        &self,
        device: &ID3D12Device,
        dst: &Dx12Buffer,
        offset: u64,
        data: &[u8],
    ) -> Result<(), Dx12Error> {
        if offset + data.len() as u64 > dst.size {
            return Err(Dx12Error::InvalidArgument("write_buffer out of bounds".into()));
        }
        // Fast path: directly copy into persistently mapped UPLOAD buffer with zero staging copy!
        if dst.heap_type == D3D12_HEAP_TYPE_UPLOAD {
            if let Some(ptr) = dst.mapped_ptr {
                // SAFETY: `dst` is persistently mapped for `dst.size` bytes and bounds were checked.
                unsafe {
                    ptr::copy_nonoverlapping(data.as_ptr(), ptr.as_ptr().add(offset as usize), data.len());
                }
                return Ok(());
            }
        }
        let mut slice = self.alloc_upload_slice(device, data.len() as u64, 4)?;
        slice.copy_from_slice(data);
        let upload_ref = slice.upload_ref;
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .staged
            .push(StagedCopy::Buffer {
                src: upload_ref.resource,
                src_offset: upload_ref.offset,
                dst: dst.clone(),
                dst_offset: offset,
                size: data.len() as u64,
            });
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
        let (bw, bh) = dst.format.block_dimensions();
        let bpb = dst.format.block_copy_size(None).unwrap_or(4);
        let width_blocks = size.width.div_ceil(bw);
        let height_blocks = size.height.div_ceil(bh);
        let dense_row = width_blocks * bpb;
        let src_row_stride = layout.bytes_per_row.unwrap_or(dense_row);
        let dst_row_pitch =
            (dense_row + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1) & !(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1);
        let src_rows_per_img = layout.rows_per_image.unwrap_or(height_blocks);
        let total_bytes = u64::from(dst_row_pitch) * u64::from(height_blocks) * u64::from(size.depth_or_array_layers);

        let mut slice = self.alloc_upload_slice(
            device,
            total_bytes,
            u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT),
        )?;
        let upload_ref = slice.upload_ref.clone();
        let src_base = layout.offset as usize;
        for z in 0..size.depth_or_array_layers {
            for y in 0..height_blocks {
                let s_off = src_base
                    + (z as usize) * (src_rows_per_img as usize) * (src_row_stride as usize)
                    + (y as usize) * (src_row_stride as usize);
                let d_off = ((z * height_blocks + y) as usize) * (dst_row_pitch as usize);
                let copy_len = dense_row as usize;
                if s_off + copy_len > data.len() {
                    return Err(Dx12Error::InvalidArgument("write_texture data slice too small".into()));
                }
                slice[d_off..d_off + copy_len].copy_from_slice(&data[s_off..s_off + copy_len]);
            }
        }
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .staged
            .push(StagedCopy::Texture {
                src: upload_ref.resource,
                src_offset: upload_ref.offset,
                dst: dst.clone(),
                mip_level,
                origin,
                size,
                row_pitch: dst_row_pitch,
                format: map_texture_format(dst.format),
            });
        Ok(())
    }

    pub(crate) fn flush_staged_copies(
        &self,
        device: &ID3D12Device,
        drain: &DrainTracker,
    ) -> Result<Option<Dx12CommandBuffer>, Dx12Error> {
        let copies: Vec<StagedCopy> = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.staged.is_empty() {
                return Ok(None);
            }
            std::mem::take(&mut guard.staged)
        };
        // SAFETY: create a lightweight direct allocator + list for this upload batch.
        let allocator: ID3D12CommandAllocator = unsafe {
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
        }
        .map_err(|e| Dx12Error::from_win("CreateCommandAllocator(upload)", &e))?;
        // SAFETY: create an open direct command list using `allocator`.
        let list: ID3D12GraphicsCommandList = unsafe {
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
        }
        .map_err(|e| Dx12Error::from_win("CreateCommandList(upload)", &e))?;

        let mut keep_resources: Vec<ID3D12Resource> = Vec::with_capacity(copies.len() * 2);
        for copy in copies {
            match copy {
                StagedCopy::Buffer {
                    src,
                    src_offset,
                    dst,
                    dst_offset,
                    size,
                } => {
                    dst.transition_on(&list, D3D12_RESOURCE_STATE_COPY_DEST);
                    // SAFETY: valid buffer copy region inside live `src` and `dst`.
                    unsafe { list.CopyBufferRegion(&dst.resource, dst_offset, &src, src_offset, size) };
                    keep_resources.push(src);
                    keep_resources.push(dst.resource.clone());
                }
                StagedCopy::Texture {
                    src,
                    src_offset,
                    dst,
                    mip_level,
                    origin,
                    size,
                    row_pitch,
                    format,
                } => {
                    dst.transition_all_on(&list, D3D12_RESOURCE_STATE_COPY_DEST);
                    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                        // SAFETY: `src` is pushed to `keep_resources` and outlives this call.
                        pResource: unsafe { borrow_interface_temporarily(&src) },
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
                    let subresource = dst.calc_subresource(mip_level, 0);
                    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                        // SAFETY: `dst.resource` is pushed to `keep_resources` and outlives this call.
                        pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: subresource,
                        },
                    };
                    // SAFETY: valid placed-footprint-to-subresource copy on open command list.
                    unsafe {
                        list.CopyTextureRegion(&dst_loc, origin.x, origin.y, origin.z, &src_loc, None);
                    }
                    keep_resources.push(src);
                    keep_resources.push(dst.resource.clone());
                }
            }
        }
        let drain_marker = drain.record(&list);
        // SAFETY: closing open upload command list prior to submission.
        unsafe { list.Close() }.map_err(|e| Dx12Error::from_win("Close(upload)", &e))?;
        Ok(Some(Dx12CommandBuffer {
            _allocator: Some(allocator),
            list: Some(list),
            drain_marker,
            _keep: keep_resources,
        }))
    }

    pub(crate) fn seal_active_serial(&self, serial: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let inner = &mut *guard;
        for mut slab in inner.active.drain(..) {
            slab.serial = serial;
            inner.in_flight.push_back(slab);
        }
    }

    pub(crate) fn retire_up_to(&self, completed: u64) {
        let mut dropped_transients = Vec::new();
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            while guard.in_flight.front().is_some_and(|s| s.serial <= completed) {
                if let Some(slab) = guard.in_flight.pop_front() {
                    if slab.transient || guard.recycled.len() >= 4 {
                        dropped_transients.push(slab);
                    } else {
                        guard.recycled.push(slab);
                    }
                }
            }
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
