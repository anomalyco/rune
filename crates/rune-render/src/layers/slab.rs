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

use super::descriptor::{DescriptorCommit, DescriptorCtx, SlotMeta};
use crate::{Globals, Instance};

mod maintenance;
mod storage;

use storage::{AllocatedSlab, expand_dirty};

/// Byte size of one isolated layer's `vec4<f32>` projection uniform (`[x, y, w, h]`).
pub const PROJ_BYTES: u64 = 16;

/// Byte stride of one isolated layer's composite quad vertex (`Instance`, 128 bytes).
pub const QUAD_STRIDE: u64 = std::mem::size_of::<Instance>() as u64;

/// Initial slot capacity allocated on the first isolated layer target (16 slots = 4 KiB
/// projection slab at 256 B alignment + 2 KiB quad vertex slab).
pub const INITIAL_CAPACITY: u32 = 16;

/// Hard upper bound on slab slots (16 Mi slots), preventing `u32` power-of-two or byte-size overflow.
const MAX_SLAB_CAPACITY: u32 = 1 << 24;

/// Computes the byte stride between consecutive projection uniform slots so every slot offset
/// satisfies both `min_uniform_buffer_offset_alignment` (guaranteed power-of-two by WebGPU) and
/// `wgpu::COPY_BUFFER_ALIGNMENT` (4 B), while holding at least [`PROJ_BYTES`] (16 B).
#[inline]
pub const fn align_projection_stride(min_uniform_align: u32) -> u64 {
    let raw = min_uniform_align as u64;
    let align = if raw < rune_gpu::COPY_BUFFER_ALIGNMENT {
        rune_gpu::COPY_BUFFER_ALIGNMENT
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
pub const fn projection_offset(slot: u32, proj_stride: u64) -> u64 {
    (slot as u64) * proj_stride
}

/// Computes the byte offset of `slot` in the shared composite quad vertex slab.
#[inline]
pub const fn quad_offset(slot: u32) -> u64 {
    (slot as u64) * QUAD_STRIDE
}

/// Computes the next power-of-two slot capacity `>= needed` and `>= INITIAL_CAPACITY`.
#[inline]
pub const fn next_slab_capacity(needed: u32) -> u32 {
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
pub struct SlabSlot {
    index: u32,
    pool: Arc<SlotPool>,
}

impl SlabSlot {
    #[inline]
    pub fn index(&self) -> u32 {
        self.index
    }
}

impl Drop for SlabSlot {
    fn drop(&mut self) {
        let mut st = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
        st.free.push(Reverse(self.index));
    }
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
pub struct LayerSlabs {
    storage: SlabStorage,
    /// Incremented whenever `projection` is allocated, grown, or cleared so targets whose
    /// `base` / page / parented-`composite` bind groups point to an earlier buffer rebind.
    generation: u64,
    pool: Arc<SlotPool>,
}

impl LayerSlabs {
    /// Allocates the lowest available slot index, creating or growing both GPU slabs if needed.
    pub fn alloc_slot(&mut self, device: &rune_gpu::Device) -> SlabSlot {
        let (index, reused) = {
            let mut st = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(Reverse(idx)) = st.free.pop() {
                (idx, true)
            } else {
                let idx = st.next;
                debug_assert!(st.next < MAX_SLAB_CAPACITY, "layer slab slot overflow");
                st.next = st.next.saturating_add(1);
                (idx, false)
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
            SlabStorage::Allocated(alloc) => {
                if reused {
                    alloc.reset_slot(index);
                }
            }
        }
        SlabSlot { index, pool: Arc::clone(&self.pool) }
    }

    /// Stages a target's `[x, y, w, h]` projection uniform unless those exact bytes are proven
    /// resident on the GPU for this physical slab slot with zero conflicting outstanding writers.
    #[inline]
    pub fn write_projection_cached(
        &mut self,
        slot: u32,
        rect: [f32; 4],
        ctx: DescriptorCtx,
        commit: &mut DescriptorCommit,
    ) {
        let SlabStorage::Allocated(alloc) = &mut self.storage else {
            debug_assert!(false, "write_projection_cached called with empty LayerSlabs");
            return;
        };
        let idx = slot as usize;
        if idx >= alloc.proj_values.len() {
            debug_assert!(false, "write_projection_cached slot out of bounds");
            return;
        }
        if ctx.device_lost {
            alloc.write_projection_device_lost_cold(idx, slot, rect, commit);
            return;
        }
        let same = alloc.proj_meta[idx].is_valid_for(ctx)
            && alloc.proj_values[idx].map(f32::to_bits) == rect.map(f32::to_bits);
        if same && alloc.proj_meta[idx].is_confirmed_for(ctx) {
            commit.note(false);
            return;
        }
        if !same {
            alloc.proj_values[idx] = rect;
            alloc.proj_meta[idx].stage_new_value(ctx);
        }
        expand_dirty(&mut alloc.proj_dirty, slot);
        commit.note(true);
    }

    /// Stages a target's 128-byte composite quad instance unless those exact bytes are proven
    /// resident on the GPU for this physical slab slot with zero conflicting outstanding writers.
    #[inline]
    pub fn write_quad_cached(
        &mut self,
        slot: u32,
        quad: &Instance,
        ctx: DescriptorCtx,
        commit: &mut DescriptorCommit,
    ) {
        let SlabStorage::Allocated(alloc) = &mut self.storage else {
            debug_assert!(false, "write_quad_cached called with empty LayerSlabs");
            return;
        };
        let idx = slot as usize;
        if idx >= alloc.quad_values.len() {
            debug_assert!(false, "write_quad_cached slot out of bounds");
            return;
        }
        if ctx.device_lost {
            alloc.write_quad_device_lost_cold(idx, slot, quad, commit);
            return;
        }
        let same = alloc.quad_meta[idx].is_valid_for(ctx)
            && bytemuck::bytes_of(&alloc.quad_values[idx]) == bytemuck::bytes_of(quad);
        if same && alloc.quad_meta[idx].is_confirmed_for(ctx) {
            commit.note(false);
            return;
        }
        if !same {
            alloc.quad_values[idx] = *quad;
            alloc.quad_meta[idx].stage_new_value(ctx);
        }
        expand_dirty(&mut alloc.quad_dirty, slot);
        commit.note(true);
    }

    /// Marks a populated projection slot dirty for re-upload when a kept layer plan still has an
    /// unconfirmed projection descriptor (e.g. held unsubmitted or late-submitted conflicting encoder).
    #[inline]
    pub fn reupload_projection_if_unconfirmed(
        &mut self,
        slot: u32,
        ctx: DescriptorCtx,
        commit: &mut DescriptorCommit,
    ) {
        let SlabStorage::Allocated(alloc) = &mut self.storage else { return };
        let idx = slot as usize;
        if idx >= alloc.proj_meta.len()
            || !alloc.proj_meta[idx].has_bytes()
            || alloc.proj_meta[idx].is_confirmed_for(ctx)
        {
            return;
        }
        if ctx.device_lost {
            alloc.proj_meta[idx].mark_unconfirmed_bytes();
        } else if !alloc.proj_meta[idx].is_valid_for(ctx) {
            alloc.proj_meta[idx].stage_new_value(ctx);
        }
        expand_dirty(&mut alloc.proj_dirty, slot);
        commit.note(true);
    }

    /// Marks a populated quad slot dirty for re-upload when a kept layer plan still has an
    /// unconfirmed quad descriptor.
    #[inline]
    pub fn reupload_quad_if_unconfirmed(
        &mut self,
        slot: u32,
        ctx: DescriptorCtx,
        commit: &mut DescriptorCommit,
    ) {
        let SlabStorage::Allocated(alloc) = &mut self.storage else { return };
        let idx = slot as usize;
        if idx >= alloc.quad_meta.len()
            || !alloc.quad_meta[idx].has_bytes()
            || alloc.quad_meta[idx].is_confirmed_for(ctx)
        {
            return;
        }
        if ctx.device_lost {
            alloc.quad_meta[idx].mark_unconfirmed_bytes();
        } else if !alloc.quad_meta[idx].is_valid_for(ctx) {
            alloc.quad_meta[idx].stage_new_value(ctx);
        }
        expand_dirty(&mut alloc.quad_dirty, slot);
        commit.note(true);
    }

    #[inline]
    pub fn projection_has_bytes(&self, slot: u32) -> bool {
        matches!(&self.storage, SlabStorage::Allocated(a) if a.proj_meta.get(slot as usize).is_some_and(SlotMeta::has_bytes))
    }

    #[inline]
    pub fn quad_has_bytes(&self, slot: u32) -> bool {
        matches!(&self.storage, SlabStorage::Allocated(a) if a.quad_meta.get(slot as usize).is_some_and(SlotMeta::has_bytes))
    }

    #[inline]
    pub fn projection_is_confirmed(&self, slot: u32, ctx: DescriptorCtx) -> bool {
        matches!(&self.storage, SlabStorage::Allocated(a) if a.proj_meta.get(slot as usize).is_some_and(|m| m.is_confirmed_for(ctx)))
    }

    #[inline]
    pub fn quad_is_confirmed(&self, slot: u32, ctx: DescriptorCtx) -> bool {
        matches!(&self.storage, SlabStorage::Allocated(a) if a.quad_meta.get(slot as usize).is_some_and(|m| m.is_confirmed_for(ctx)))
    }

    #[inline]
    pub fn projection_is_submitted(&self, slot: u32, ctx: DescriptorCtx) -> bool {
        matches!(&self.storage, SlabStorage::Allocated(a) if a.proj_meta.get(slot as usize).is_some_and(|m| m.is_submitted_for(ctx)))
    }

    /// Resets cached identity for a recycled physical target/slot while retaining `SlotSync`.
    #[inline]
    pub fn reset_slot(&mut self, slot: u32) {
        if let SlabStorage::Allocated(alloc) = &mut self.storage {
            alloc.reset_slot(slot);
        }
    }

    /// Invalidates confirmation for one physical slot while retaining cached bytes and `SlotSync`.
    #[inline]
    pub fn invalidate_slot(&mut self, slot: u32) {
        if let SlabStorage::Allocated(alloc) = &mut self.storage {
            let idx = slot as usize;
            if idx < alloc.proj_meta.len() {
                alloc.proj_meta[idx].invalidate();
                alloc.quad_meta[idx].invalidate();
            }
        }
    }

    /// Invalidates confirmation on every slab slot while retaining cached bytes and `SlotSync`.
    pub fn invalidate_all(&mut self) {
        if let SlabStorage::Allocated(alloc) = &mut self.storage {
            for m in &mut alloc.proj_meta {
                m.invalidate();
            }
            for m in &mut alloc.quad_meta {
                m.invalidate();
            }
        }
    }

    /// Flushes dirty projection uniforms and composite quad vertices into the shared GPU slabs
    /// in at most two `staging.write_buffer` calls and records every slot inside each flushed
    /// range into `commit` so coalesced neighbor/gap writes stay tracked across held encoders.
    pub fn flush_cached(
        &mut self,
        staging: &rune_staging::Staging,
        ctx: DescriptorCtx,
        commit: &mut DescriptorCommit,
    ) {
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
                alloc.proj_meta[slot as usize].record_flushed_write(ctx, commit);
            }
            staging.write_buffer(
                &alloc.projection,
                projection_offset(lo, alloc.proj_stride),
                &alloc.proj_upload,
            );
        }
        if let Some((lo, hi)) = alloc.quad_dirty.take() {
            let slice: &[u8] = bytemuck::cast_slice(&alloc.quad_values[lo as usize..=hi as usize]);
            for slot in lo..=hi {
                alloc.quad_meta[slot as usize].record_flushed_write(ctx, commit);
            }
            staging.write_buffer(&alloc.quad, quad_offset(lo), slice);
        }
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn write_projection(&mut self, slot: u32, rect: [f32; 4]) {
        let mut commit = DescriptorCommit::default();
        self.write_projection_cached(
            slot, rect, DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: true }, &mut commit,
        );
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn write_quad(&mut self, slot: u32, quad: &Instance) {
        let mut commit = DescriptorCommit::default();
        self.write_quad_cached(
            slot, quad, DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: true }, &mut commit,
        );
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn flush(&mut self, staging: &rune_staging::Staging) {
        let mut commit = DescriptorCommit::default();
        self.flush_cached(
            staging, DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: true }, &mut commit,
        );
    }

    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    pub fn proj_stride(&self) -> u64 {
        match &self.storage {
            SlabStorage::Empty => 0,
            SlabStorage::Allocated(alloc) => alloc.proj_stride,
        }
    }

    #[inline]
    pub fn projection_binding(&self, slot: u32) -> Option<(&rune_gpu::Buffer, u64)> {
        match &self.storage {
            SlabStorage::Allocated(alloc) => {
                Some((&*alloc.projection, projection_offset(slot, alloc.proj_stride)))
            }
            SlabStorage::Empty => {
                debug_assert!(false, "layer projection slab allocated while targets live");
                None
            }
        }
    }

    #[inline]
    pub fn quad_slice(&self, slot: u32) -> Option<rune_gpu::BufferSlice<'_>> {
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
    pub fn buffer_bytes(&self) -> (u64, u64) {
        match &self.storage {
            SlabStorage::Empty => (0, 0),
            SlabStorage::Allocated(alloc) => (alloc.projection.size(), alloc.quad.size()),
        }
    }

    /// Drops both GPU slabs and all CPU mirrors once zero targets remain in any pool.
    pub fn clear(&mut self) {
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

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn capacity(&self) -> u32 {
        match &self.storage {
            SlabStorage::Empty => 0,
            SlabStorage::Allocated(alloc) => alloc.capacity,
        }
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn live_slots(&self) -> u32 {
        let st = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
        st.next.saturating_sub(st.free.len() as u32)
    }
}

/// Builds the uber group-0 bind group with binding 3 pointing to an optional `(buffer, offset)`
/// 16-byte projection slice (or `globals`'s trailing stand-in slot when `target` is `None`).
#[allow(clippy::too_many_arguments)]
pub fn bind_group(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    globals: &rune_gpu::Buffer,
    outlines: Option<&rune_gpu::Texture>,
    atlas: &rune_gpu::Texture,
    images: &rune_gpu::Texture,
    image_sampler: &rune_gpu::Sampler,
    target: Option<(&rune_gpu::Buffer, u64)>,
) -> rune_gpu::BindGroup {
    bind_group_inner(device, layout, globals, outlines, atlas, images, image_sampler, target, false, 0)
}

/// Like [`bind_group`], but binds `@binding(6)` (`images_plain`) through the image texture's plain
/// non-sRGB view for `mip` when supported by `device`. Callers must pass an aliasable image
/// texture created by `Renderer::image_texture` or `Renderer::block_image_texture`, never a layer target.
#[allow(clippy::too_many_arguments)]
pub(crate) fn image_bind_group_mip(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    globals: &rune_gpu::Buffer,
    outlines: Option<&rune_gpu::Texture>,
    atlas: &rune_gpu::Texture,
    images: &rune_gpu::Texture,
    image_sampler: &rune_gpu::Sampler,
    target: Option<(&rune_gpu::Buffer, u64)>,
    mip: u32,
) -> rune_gpu::BindGroup {
    bind_group_inner(device, layout, globals, outlines, atlas, images, image_sampler, target, true, mip)
}

#[allow(clippy::too_many_arguments)]
fn bind_group_inner(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    globals: &rune_gpu::Buffer,
    outlines: Option<&rune_gpu::Texture>,
    atlas: &rune_gpu::Texture,
    images: &rune_gpu::Texture,
    image_sampler: &rune_gpu::Sampler,
    target: Option<(&rune_gpu::Buffer, u64)>,
    alias_plain: bool,
    mip: u32,
) -> rune_gpu::BindGroup {
    let atlas_view = atlas.create_view(&Default::default());
    let image_view = crate::pipelines::descriptors::sampled_image_view_mip(images, mip);
    let image_plain = crate::pipelines::descriptors::plain_image_view_mip(device, images, alias_plain, mip);
    let outline_view = outlines.map(|t| t.create_view(&Default::default()));
    let (buffer, offset) = target.unwrap_or_else(|| {
        debug_assert!(globals.size() >= std::mem::size_of::<Globals>() as u64 + PROJ_BYTES);
        (globals, globals.size() - PROJ_BYTES)
    });
    let entries = [
        rune_gpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
        rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::TextureView(&atlas_view) },
        rune_gpu::BindGroupEntry { binding: 2, resource: rune_gpu::BindingResource::TextureView(&image_view) },
        rune_gpu::BindGroupEntry {
            binding: 3,
            resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                buffer,
                offset,
                size: std::num::NonZeroU64::new(PROJ_BYTES),
            }),
        },
        rune_gpu::BindGroupEntry { binding: 4, resource: rune_gpu::BindingResource::Sampler(image_sampler) },
        rune_gpu::BindGroupEntry { binding: 6, resource: rune_gpu::BindingResource::TextureView(&image_plain) },
        rune_gpu::BindGroupEntry {
            binding: 5,
            resource: rune_gpu::BindingResource::TextureView(outline_view.as_ref().unwrap_or(&atlas_view)),
        },
    ];
    let count = if outline_view.is_some() { 7 } else { 6 };
    device.create_bind_group(&rune_gpu::BindGroupDescriptor { label: None, layout, entries: &entries[..count] })
}
