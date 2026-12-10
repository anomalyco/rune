//! Shared growable GPU slabs for isolated layer target `projection` uniforms and `quad` vertices.
//!
//! Instead of allocating two separate tiny `wgpu::Buffer`s (16 B uniform + 128 B vertex) per
//! [`super::Target`], every target acquires a stable [`SlabSlot`] index into one shared
//! `projection` uniform buffer (slots aligned to `min_uniform_buffer_offset_alignment`) and one
//! shared `quad` vertex buffer (128 B per slot). Writes accumulate in CPU mirrors during
//! `prepare_layers_inner` and flush in at most two `staging.write_buffer` calls per frame.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::{Arc, Mutex};

use crate::render::{Globals, Instance};

/// Byte size of one isolated layer's `vec4<f32>` projection uniform (`[x, y, w, h]`).
pub(in crate::render::layers) const PROJ_BYTES: u64 = 16;

/// Byte stride of one isolated layer's composite quad vertex (`Instance`, 128 bytes).
pub(in crate::render::layers) const QUAD_STRIDE: u64 = std::mem::size_of::<Instance>() as u64;

/// Initial slot capacity allocated on the first isolated layer target (16 slots = 4 KiB
/// projection slab at 256 B alignment + 2 KiB quad vertex slab).
pub(in crate::render::layers) const INITIAL_CAPACITY: u32 = 16;

/// Hard upper bound on slab slots (16 Mi slots), preventing `u32` power-of-two or byte-size overflow.
const MAX_SLAB_CAPACITY: u32 = 1 << 24;

/// Computes the byte stride between consecutive projection uniform slots so every slot offset
/// satisfies both `min_uniform_buffer_offset_alignment` (guaranteed power-of-two by WebGPU) and
/// `wgpu::COPY_BUFFER_ALIGNMENT` (4 B), while holding at least [`PROJ_BYTES`] (16 B).
#[inline]
pub(in crate::render::layers) const fn align_projection_stride(min_uniform_align: u32) -> u64 {
    let raw = min_uniform_align as u64;
    let align = if raw < wgpu::COPY_BUFFER_ALIGNMENT {
        wgpu::COPY_BUFFER_ALIGNMENT
    } else {
        raw
    };
    let pow2 = if align.is_power_of_two() {
        align
    } else {
        align.next_power_of_two()
    };
    PROJ_BYTES.next_multiple_of(pow2)
}

/// Computes the byte offset of `slot` in the shared projection uniform slab.
#[inline]
pub(in crate::render::layers) const fn projection_offset(slot: u32, proj_stride: u64) -> u64 {
    (slot as u64) * proj_stride
}

/// Computes the byte offset of `slot` in the shared composite quad vertex slab.
#[inline]
pub(in crate::render::layers) const fn quad_offset(slot: u32) -> u64 {
    (slot as u64) * QUAD_STRIDE
}

/// Computes the next power-of-two slot capacity `>= needed` and `>= INITIAL_CAPACITY`.
#[inline]
pub(in crate::render::layers) const fn next_slab_capacity(needed: u32) -> u32 {
    let clamped = if needed < INITIAL_CAPACITY {
        INITIAL_CAPACITY
    } else if needed > MAX_SLAB_CAPACITY {
        MAX_SLAB_CAPACITY
    } else {
        needed
    };
    clamped.next_power_of_two()
}

#[derive(Default)]
struct SlotPoolState {
    next: u32,
    free: BinaryHeap<Reverse<u32>>,
}

#[derive(Default)]
struct SlotPool {
    state: Mutex<SlotPoolState>,
}

/// RAII lease on one slot index in [`LayerSlabs`]. Dropping the owning [`super::Target`] returns
/// the slot to the pool's min-heap freelist so live targets stay densely packed near slot 0.
pub(in crate::render::layers) struct SlabSlot {
    index: u32,
    pool: Arc<SlotPool>,
}

impl SlabSlot {
    #[inline]
    pub(in crate::render::layers) fn index(&self) -> u32 {
        self.index
    }
}

impl Drop for SlabSlot {
    fn drop(&mut self) {
        let mut st = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
        st.free.push(Reverse(self.index));
    }
}

#[inline]
fn valid_range(valid: &[bool]) -> Option<(u32, u32)> {
    let lo = valid.iter().position(|&v| v)?;
    let hi = valid.iter().rposition(|&v| v)?;
    Some((lo as u32, hi as u32))
}

#[inline]
fn expand_dirty(dirty: &mut Option<(u32, u32)>, slot: u32) {
    *dirty = Some(match *dirty {
        Some((lo, hi)) => (lo.min(slot), hi.max(slot)),
        None => (slot, slot),
    });
}

struct AllocatedSlab {
    projection: wgpu::Buffer,
    quad: wgpu::Buffer,
    proj_stride: u64,
    capacity: u32,
    proj_values: Vec<[f32; 4]>,
    proj_valid: Vec<bool>,
    proj_dirty: Option<(u32, u32)>,
    proj_upload: Vec<u8>,
    quad_values: Vec<Instance>,
    quad_valid: Vec<bool>,
    quad_dirty: Option<(u32, u32)>,
}

impl AllocatedSlab {
    fn create(device: &wgpu::Device, proj_stride: u64, capacity: u32) -> Self {
        let (projection, quad) = create_slab_buffers(device, proj_stride, capacity);
        Self {
            projection,
            quad,
            proj_stride,
            capacity,
            proj_values: vec![[0.0; 4]; capacity as usize],
            proj_valid: vec![false; capacity as usize],
            proj_dirty: None,
            proj_upload: Vec::new(),
            quad_values: vec![bytemuck::Zeroable::zeroed(); capacity as usize],
            quad_valid: vec![false; capacity as usize],
            quad_dirty: None,
        }
    }

    fn grow(&mut self, device: &wgpu::Device, new_cap: u32) {
        let (projection, quad) = create_slab_buffers(device, self.proj_stride, new_cap);
        self.projection = projection;
        self.quad = quad;
        self.capacity = new_cap;
        self.proj_values.resize(new_cap as usize, [0.0; 4]);
        self.proj_valid.resize(new_cap as usize, false);
        self.quad_values.resize(new_cap as usize, bytemuck::Zeroable::zeroed());
        self.quad_valid.resize(new_cap as usize, false);
        self.mark_all_valid_dirty();
    }

    fn mark_all_valid_dirty(&mut self) {
        if let Some((lo, hi)) = valid_range(&self.proj_valid) {
            expand_dirty(&mut self.proj_dirty, lo);
            expand_dirty(&mut self.proj_dirty, hi);
        }
        if let Some((lo, hi)) = valid_range(&self.quad_valid) {
            expand_dirty(&mut self.quad_dirty, lo);
            expand_dirty(&mut self.quad_dirty, hi);
        }
    }
}

fn create_slab_buffers(
    device: &wgpu::Device,
    proj_stride: u64,
    capacity: u32,
) -> (wgpu::Buffer, wgpu::Buffer) {
    let proj_size = u64::from(capacity).saturating_mul(proj_stride);
    let quad_size = u64::from(capacity).saturating_mul(QUAD_STRIDE);
    let projection = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("layer projection slab"),
        size: proj_size,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let quad = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("layer quad slab"),
        size: quad_size,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    (projection, quad)
}

/// Explicit backing-storage state for [`LayerSlabs`], making half-allocated states unrepresentable.
#[derive(Default)]
enum SlabStorage {
    #[default]
    Empty,
    Allocated(AllocatedSlab),
}

/// Shared growable uniform (`projection`) and vertex (`quad`) buffer slabs owned by `Layers`.
#[derive(Default)]
pub(in crate::render::layers) struct LayerSlabs {
    storage: SlabStorage,
    /// Incremented whenever `projection` is allocated, grown, or cleared so targets whose
    /// `base` / page / parented-`composite` bind groups point to an earlier buffer rebind.
    generation: u64,
    pool: Arc<SlotPool>,
}

impl LayerSlabs {
    /// Allocates the lowest available slot index, creating or growing both GPU slabs if needed.
    pub(in crate::render::layers) fn alloc_slot(&mut self, device: &wgpu::Device) -> SlabSlot {
        let index = {
            let mut st = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(Reverse(idx)) = st.free.pop() {
                idx
            } else {
                let idx = st.next;
                debug_assert!(st.next < MAX_SLAB_CAPACITY, "layer slab slot overflow");
                st.next = st.next.saturating_add(1);
                idx
            }
        };
        let needed = index.saturating_add(1);
        match &mut self.storage {
            SlabStorage::Empty => {
                let stride =
                    align_projection_stride(device.limits().min_uniform_buffer_offset_alignment);
                let new_cap = next_slab_capacity(needed);
                self.storage = SlabStorage::Allocated(AllocatedSlab::create(device, stride, new_cap));
                self.generation = self.generation.wrapping_add(1);
            }
            SlabStorage::Allocated(alloc) if needed > alloc.capacity => {
                let new_cap = next_slab_capacity(needed);
                alloc.grow(device, new_cap);
                self.generation = self.generation.wrapping_add(1);
            }
            SlabStorage::Allocated(_) => {}
        }
        SlabSlot { index, pool: Arc::clone(&self.pool) }
    }

    /// Stages a target's `[x, y, w, h]` projection uniform in the CPU mirror for batched flush.
    #[inline]
    pub(in crate::render::layers) fn write_projection(&mut self, slot: u32, rect: [f32; 4]) {
        let SlabStorage::Allocated(alloc) = &mut self.storage else {
            debug_assert!(false, "write_projection called with empty LayerSlabs");
            return;
        };
        let idx = slot as usize;
        if idx >= alloc.proj_values.len() {
            debug_assert!(false, "write_projection slot out of bounds");
            return;
        }
        if alloc.proj_valid[idx]
            && alloc.proj_values[idx].map(f32::to_bits) == rect.map(f32::to_bits)
        {
            return;
        }
        alloc.proj_values[idx] = rect;
        alloc.proj_valid[idx] = true;
        expand_dirty(&mut alloc.proj_dirty, slot);
    }

    /// Stages a target's 128-byte composite quad instance in the CPU mirror for batched flush.
    #[inline]
    pub(in crate::render::layers) fn write_quad(&mut self, slot: u32, quad: &Instance) {
        let SlabStorage::Allocated(alloc) = &mut self.storage else {
            debug_assert!(false, "write_quad called with empty LayerSlabs");
            return;
        };
        let idx = slot as usize;
        if idx >= alloc.quad_values.len() {
            debug_assert!(false, "write_quad slot out of bounds");
            return;
        }
        if alloc.quad_valid[idx]
            && bytemuck::bytes_of(&alloc.quad_values[idx]) == bytemuck::bytes_of(quad)
        {
            return;
        }
        alloc.quad_values[idx] = *quad;
        alloc.quad_valid[idx] = true;
        expand_dirty(&mut alloc.quad_dirty, slot);
    }

    /// Marks every populated projection and quad slot dirty so the next `flush` re-uploads them
    /// (called when `Staging` lost writes from an unsubmitted dropped draw encoder).
    pub(in crate::render::layers) fn mark_all_dirty(&mut self) {
        if let SlabStorage::Allocated(alloc) = &mut self.storage {
            alloc.mark_all_valid_dirty();
        }
    }

    /// Flushes dirty projection uniforms and composite quad vertices into the shared GPU slabs
    /// in at most two `staging.write_buffer` calls.
    pub(in crate::render::layers) fn flush(&mut self, staging: &rune_staging::Staging) {
        let SlabStorage::Allocated(alloc) = &mut self.storage else {
            return;
        };
        if let Some((lo, hi)) = alloc.proj_dirty.take() {
            let stride = alloc.proj_stride as usize;
            let count = (hi - lo + 1) as usize;
            let byte_len = count * stride;
            alloc.proj_upload.clear();
            alloc.proj_upload.resize(byte_len, 0);
            for slot in lo..=hi {
                let dst_off = (slot - lo) as usize * stride;
                alloc.proj_upload[dst_off..dst_off + PROJ_BYTES as usize]
                    .copy_from_slice(bytemuck::bytes_of(&alloc.proj_values[slot as usize]));
            }
            staging.write_buffer(
                &alloc.projection,
                projection_offset(lo, alloc.proj_stride),
                &alloc.proj_upload,
            );
        }
        if let Some((lo, hi)) = alloc.quad_dirty.take() {
            let slice: &[u8] = bytemuck::cast_slice(&alloc.quad_values[lo as usize..=hi as usize]);
            staging.write_buffer(&alloc.quad, quad_offset(lo), slice);
        }
    }

    #[inline]
    pub(in crate::render::layers) fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    pub(in crate::render::layers) fn proj_stride(&self) -> u64 {
        match &self.storage {
            SlabStorage::Empty => 0,
            SlabStorage::Allocated(alloc) => alloc.proj_stride,
        }
    }

    #[inline]
    pub(in crate::render::layers) fn projection_binding(&self, slot: u32) -> Option<(&wgpu::Buffer, u64)> {
        match &self.storage {
            SlabStorage::Allocated(alloc) => {
                Some((&alloc.projection, projection_offset(slot, alloc.proj_stride)))
            }
            SlabStorage::Empty => {
                debug_assert!(false, "layer projection slab allocated while targets live");
                None
            }
        }
    }

    #[inline]
    pub(in crate::render::layers) fn quad_slice(&self, slot: u32) -> Option<wgpu::BufferSlice<'_>> {
        match &self.storage {
            SlabStorage::Allocated(alloc) => {
                let start = quad_offset(slot);
                Some(alloc.quad.slice(start..start + QUAD_STRIDE))
            }
            SlabStorage::Empty => {
                debug_assert!(false, "layer quad slab allocated while targets live");
                None
            }
        }
    }

    /// Logical GPU bytes held by `(projection_slab, quad_slab)` (`0` when unallocated).
    #[inline]
    pub(in crate::render::layers) fn buffer_bytes(&self) -> (u64, u64) {
        match &self.storage {
            SlabStorage::Empty => (0, 0),
            SlabStorage::Allocated(alloc) => (alloc.projection.size(), alloc.quad.size()),
        }
    }

    /// Releases temporary CPU upload scratch while live targets remain resident.
    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::render::layers) fn shrink_scratch(&mut self) {
        if let SlabStorage::Allocated(alloc) = &mut self.storage {
            alloc.proj_upload = Vec::new();
        }
    }

    /// Drops both GPU slabs and all CPU mirrors once zero targets remain in any pool.
    pub(in crate::render::layers) fn clear(&mut self) {
        {
            let st = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
            debug_assert_eq!(
                st.next as usize,
                st.free.len(),
                "LayerSlabs::clear called with live slab slots",
            );
        }
        self.storage = SlabStorage::Empty;
        self.generation = self.generation.wrapping_add(1);
        self.pool = Arc::new(SlotPool::default());
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(in crate::render::layers) fn capacity(&self) -> u32 {
        match &self.storage {
            SlabStorage::Empty => 0,
            SlabStorage::Allocated(alloc) => alloc.capacity,
        }
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(in crate::render::layers) fn live_slots(&self) -> u32 {
        let st = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
        st.next.saturating_sub(st.free.len() as u32)
    }
}

/// Builds the uber group-0 bind group with binding 3 pointing to an optional `(buffer, offset)`
/// 16-byte projection slice (or `globals`'s trailing stand-in slot when `target` is `None`).
#[allow(clippy::too_many_arguments)]
pub(in crate::render::layers) fn bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    globals: &wgpu::Buffer,
    outlines: Option<&wgpu::Texture>,
    atlas: &wgpu::Texture,
    images: &wgpu::Texture,
    image_sampler: &wgpu::Sampler,
    target: Option<(&wgpu::Buffer, u64)>,
) -> wgpu::BindGroup {
    let atlas_view = atlas.create_view(&Default::default());
    let image_view = images.create_view(&Default::default());
    let outline_view = outlines.map(|t| t.create_view(&Default::default()));
    debug_assert!(globals.size() >= std::mem::size_of::<Globals>() as u64 + PROJ_BYTES);
    let fallback_offset = globals.size() - PROJ_BYTES;
    let (buffer, offset) = target.unwrap_or((globals, fallback_offset));
    let entries = [
        wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&atlas_view) },
        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&image_view) },
        wgpu::BindGroupEntry {
            binding: 3,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer,
                offset,
                size: std::num::NonZeroU64::new(PROJ_BYTES),
            }),
        },
        wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(image_sampler) },
        wgpu::BindGroupEntry {
            binding: 5,
            resource: wgpu::BindingResource::TextureView(outline_view.as_ref().unwrap_or(&atlas_view)),
        },
    ];
    let count = if outline_view.is_some() { 6 } else { 5 };
    device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries: &entries[..count] })
}
