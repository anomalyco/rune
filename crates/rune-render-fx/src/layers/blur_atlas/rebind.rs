//! Atlas page, lazy `TileCaptureSlot`, and non-exclusive dedicated output scratch allocation,
//! plus composite bind-group management for sharp `page.texture`, Direct, and Reduced outputs.

use std::mem::size_of;
use std::ops::{Bound, Range, RangeBounds};
use std::sync::Arc;

use rune_alloc::SmallVec;
use rune_core::FxHashSet;

use super::super::*;
use super::{
    ATLAS_PARENT_ID, AtlasCaptureSlot, AtlasPage, BlurAtlasQuad, BlurPassUniform, PageCaptureMode,
    TileCaptureSlot,
};

pub(crate) const INITIAL_QUAD_CAP: usize = 64;
pub(crate) const INITIAL_REDUCED_QUAD_CAP: usize = INITIAL_QUAD_CAP * 3;
/// Byte alignment for every region inside [`PageVertexSlab`], satisfying
/// `rune_gpu::VERTEX_ALIGNMENT`, `rune_gpu::COPY_BUFFER_ALIGNMENT`, and 16-byte `vec4` attribute
/// alignment across DX12, Vulkan, Metal, and WebGPU.
pub(crate) const VERTEX_SLAB_ALIGN: u64 = 16;
const INSTANCE_BYTES: u64 = size_of::<Instance>() as u64;
const QUAD_BYTES: u64 = size_of::<BlurAtlasQuad>() as u64;
/// Threshold above which parent-composite membership switches from linear scan to `FxHashSet`.
const PARENT_HASH_THRESHOLD: usize = 16;

struct ParentBindEnv<'a> {
    device: &'a rune_gpu::Device,
    layout: &'a rune_gpu::BindGroupLayout,
    globals: &'a rune_gpu::Buffer,
    spatial: &'a rune_gpu::Buffer,
    outlines: Option<&'a rune_gpu::Texture>,
    atlas: &'a rune_gpu::Texture,
    sampler: &'a rune_gpu::Sampler,
    slabs: &'a slab::LayerSlabs,
}

fn push_unique_parent(
    needed: &mut SmallVec<(u64, u32), 8>,
    set: &mut FxHashSet<(u64, u32)>,
    key: (u64, u32),
) {
    if set.is_empty() {
        if needed.contains(&key) {
            return;
        }
        if needed.len() >= PARENT_HASH_THRESHOLD {
            set.extend(needed.iter().copied());
            set.insert(key);
        }
        needed.push(key);
    } else if set.insert(key) {
        needed.push(key);
    }
}

/// Inserts missing `(parent_key, BindGroup)` entries for `needed` (already deduplicated; `list`
/// already retained to a subset of `needed` with unique keys). Uses `scratch` only when
/// `list.len() > PARENT_HASH_THRESHOLD`.
fn ensure_parent_composites(
    env: &ParentBindEnv<'_>,
    texture: &rune_gpu::Texture,
    needed: &[(u64, u32)],
    list: &mut Vec<((u64, u32), rune_gpu::BindGroup)>,
    scratch: &mut FxHashSet<(u64, u32)>,
) {
    let existing = list.len();
    if existing >= needed.len() {
        return;
    }
    list.reserve(needed.len() - existing);
    let use_set = existing > PARENT_HASH_THRESHOLD;
    if use_set {
        scratch.clear();
        scratch.extend(list.iter().map(|(k, _)| *k));
    }
    for &key in needed {
        let present = if existing == 0 {
            false
        } else if use_set {
            scratch.contains(&key)
        } else {
            list[..existing].iter().any(|(k, _)| *k == key)
        };
        if present {
            continue;
        }
        let parent_proj = env.slabs.projection_binding(key.1);
        let bg = slab::bind_group(
            env.device,
            env.layout,
            env.globals,
            env.spatial,
            env.outlines,
            env.atlas,
            texture,
            env.sampler,
            parent_proj,
        );
        list.push((key, bg));
    }
}

#[inline]
pub(super) fn scratch_size_fits(have: [u32; 2], need: [u32; 2]) -> bool {
    let have_area = u64::from(have[0]).saturating_mul(u64::from(have[1]));
    let need_area = u64::from(need[0]).saturating_mul(u64::from(need[1]));
    have[0] >= need[0] && have[1] >= need[1] && have_area <= need_area.saturating_mul(2)
}

/// Returns the next power-of-two capacity when `need` exceeds `cap` or `cap` is at least 4× the
/// rounded floor (`need.max(min_cap).next_power_of_two()`), keeping a hysteresis band.
#[inline]
fn target_buffer_cap(cap: usize, need: usize, min_cap: usize) -> Option<usize> {
    let base = need.max(min_cap).checked_next_power_of_two()?;
    if need > cap || base.checked_mul(4).is_some_and(|lim| cap >= lim) {
        Some(base)
    } else {
        None
    }
}

/// Aligned byte sub-region and element capacity for one stream inside [`PageVertexSlab`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VertexRegion { pub(crate) offset: u64, pub(crate) cap_bytes: u64, pub(crate) cap: usize }

/// Packed layout of the five per-`AtlasPage` vertex streams in a single `VERTEX | COPY_DST` slab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VertexSlabLayout {
    pub(crate) capture: VertexRegion, pub(crate) nested: VertexRegion, pub(crate) direct: VertexRegion,
    pub(crate) reduced: VertexRegion, pub(crate) composite: VertexRegion, pub(crate) total_bytes: u64,
}

/// Per-stream element counts requested for a frame (`None` keeps the current capacity unchanged,
/// avoiding shrink/grow thrash on `PageCaptureMode::Skip` or untouched streams).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PageVertexNeeds {
    pub(crate) capture: Option<usize>, pub(crate) nested: Option<usize>, pub(crate) direct: Option<usize>,
    pub(crate) reduced: Option<usize>, pub(crate) composite: Option<usize>,
}

/// Result of planning the next [`VertexSlabLayout`] against a maximum byte budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlabPlan { Unchanged, Resize(VertexSlabLayout), Overflow }

/// Outcome of ensuring [`PageVertexSlab`] capacity for the current frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlabEnsure { Unchanged, Reallocated, Overflow }

#[inline]
const fn align_up(value: u64, align: u64) -> Option<u64> {
    let rem = value % align;
    if rem == 0 { Some(value) } else { value.checked_add(align - rem) }
}

#[inline]
const fn pack_region(cursor: u64, cap: usize, stride: u64) -> Option<(VertexRegion, u64)> {
    let Some(offset) = align_up(cursor, VERTEX_SLAB_ALIGN) else { return None };
    let Some(cap_bytes) = (cap as u64).checked_mul(stride) else { return None };
    let Some(end) = offset.checked_add(cap_bytes) else { return None };
    Some((VertexRegion { offset, cap_bytes, cap }, end))
}

#[inline]
fn next_region_cap(cap: usize, need: Option<usize>, min_cap: usize, optional: bool) -> Option<usize> {
    let Some(need) = need else { return Some(cap) };
    if optional && cap == 0 && need == 0 { return Some(0); }
    match target_buffer_cap(cap, need, min_cap) {
        Some(next) => Some(next),
        None if need <= cap => Some(cap),
        None => None,
    }
}

#[inline]
fn next_caps(cur: [usize; 5], req: [Option<usize>; 5]) -> Option<[usize; 5]> {
    Some([
        next_region_cap(cur[0], req[0], INITIAL_QUAD_CAP, false)?,
        next_region_cap(cur[1], req[1], INITIAL_QUAD_CAP, true)?,
        next_region_cap(cur[2], req[2], INITIAL_QUAD_CAP, false)?,
        next_region_cap(cur[3], req[3], INITIAL_REDUCED_QUAD_CAP, true)?,
        next_region_cap(cur[4], req[4], INITIAL_QUAD_CAP, false)?,
    ])
}

const MIN_CAP_BYTES: u64 = (INITIAL_QUAD_CAP as u64) * INSTANCE_BYTES;
const MIN_DIR_BYTES: u64 = (INITIAL_QUAD_CAP as u64) * QUAD_BYTES;
const MIN_LAYOUT: VertexSlabLayout = VertexSlabLayout {
    capture: VertexRegion { offset: 0, cap_bytes: MIN_CAP_BYTES, cap: INITIAL_QUAD_CAP },
    nested: VertexRegion { offset: MIN_CAP_BYTES, cap_bytes: 0, cap: 0 },
    direct: VertexRegion { offset: MIN_CAP_BYTES, cap_bytes: MIN_DIR_BYTES, cap: INITIAL_QUAD_CAP },
    reduced: VertexRegion { offset: MIN_CAP_BYTES + MIN_DIR_BYTES, cap_bytes: 0, cap: 0 },
    composite: VertexRegion { offset: MIN_CAP_BYTES + MIN_DIR_BYTES, cap_bytes: MIN_CAP_BYTES, cap: INITIAL_QUAD_CAP },
    total_bytes: MIN_CAP_BYTES + MIN_DIR_BYTES + MIN_CAP_BYTES,
};

const _: () = {
    assert!(VERTEX_SLAB_ALIGN >= rune_gpu::COPY_BUFFER_ALIGNMENT && VERTEX_SLAB_ALIGN >= rune_gpu::VERTEX_ALIGNMENT);
    assert!(VERTEX_SLAB_ALIGN.is_power_of_two() && INSTANCE_BYTES % VERTEX_SLAB_ALIGN == 0 && QUAD_BYTES % VERTEX_SLAB_ALIGN == 0);
    assert!(MIN_LAYOUT.total_bytes == 21_504);
    match VertexSlabLayout::from_caps([INITIAL_QUAD_CAP, 0, INITIAL_QUAD_CAP, 0, INITIAL_QUAD_CAP]) {
        Some(b) => assert!(b.total_bytes == MIN_LAYOUT.total_bytes && b.direct.offset == MIN_LAYOUT.direct.offset && b.composite.offset == MIN_LAYOUT.composite.offset),
        None => assert!(false),
    }
};

impl VertexSlabLayout {
    /// Packs `[capture, nested, direct, reduced, composite]` capacities into `VERTEX_SLAB_ALIGN`-aligned
    /// contiguous byte ranges, returning `None` on overflow.
    #[inline]
    pub(crate) const fn from_caps(caps: [usize; 5]) -> Option<Self> {
        let Some((capture, c1)) = pack_region(0, caps[0], INSTANCE_BYTES) else { return None };
        let Some((nested, c2)) = pack_region(c1, caps[1], INSTANCE_BYTES) else { return None };
        let Some((direct, c3)) = pack_region(c2, caps[2], QUAD_BYTES) else { return None };
        let Some((reduced, c4)) = pack_region(c3, caps[3], QUAD_BYTES) else { return None };
        let Some((composite, c5)) = pack_region(c4, caps[4], INSTANCE_BYTES) else { return None };
        let Some(total_bytes) = align_up(c5, VERTEX_SLAB_ALIGN) else { return None };
        Some(Self { capture, nested, direct, reduced, composite, total_bytes })
    }

    /// Initial layout for a new page (`nested` and `reduced` stay at `0` until first use).
    #[inline]
    pub(crate) fn initial(tile_count: usize, max_bytes: u64) -> Self {
        let quad = tile_count.max(INITIAL_QUAD_CAP).checked_next_power_of_two();
        let inst = tile_count.saturating_mul(2).max(INITIAL_QUAD_CAP).checked_next_power_of_two();
        if let (Some(inst_cap), Some(quad_cap)) = (inst, quad)
            && let Some(layout) = Self::from_caps([inst_cap, 0, quad_cap, 0, quad_cap])
            && layout.total_bytes <= max_bytes
        {
            return layout;
        }
        MIN_LAYOUT
    }

    #[inline]
    pub(crate) const fn caps(&self) -> [usize; 5] {
        [self.capture.cap, self.nested.cap, self.direct.cap, self.reduced.cap, self.composite.cap]
    }

    /// Plans a coordinated grow or 4×-hysteresis shrink across all five streams within `max_bytes`.
    pub(crate) fn plan_next(&self, needs: PageVertexNeeds, max_bytes: u64) -> SlabPlan {
        let cur = self.caps();
        let req = [needs.capture, needs.nested, needs.direct, needs.reduced, needs.composite];
        let Some(caps) = next_caps(cur, req) else { return SlabPlan::Overflow };
        if caps == cur { return SlabPlan::Unchanged; }
        if let Some(next) = Self::from_caps(caps) && next.total_bytes <= max_bytes {
            return SlabPlan::Resize(next);
        }
        // Retry with unrounded floors when power-of-two rounding overshoots `max_bytes`.
        let opt = |c: usize, n: usize, floor: usize| if c == 0 && n == 0 { 0 } else { n.max(floor) };
        let exact = [
            req[0].map_or(cur[0], |n| n.max(INITIAL_QUAD_CAP)),
            req[1].map_or(cur[1], |n| opt(cur[1], n, INITIAL_QUAD_CAP)),
            req[2].map_or(cur[2], |n| n.max(INITIAL_QUAD_CAP)),
            req[3].map_or(cur[3], |n| opt(cur[3], n, INITIAL_REDUCED_QUAD_CAP)),
            req[4].map_or(cur[4], |n| n.max(INITIAL_QUAD_CAP)),
        ];
        match Self::from_caps(exact) {
            Some(next) if next.total_bytes <= max_bytes => {
                if exact == cur { SlabPlan::Unchanged } else { SlabPlan::Resize(next) }
            }
            _ => SlabPlan::Overflow,
        }
    }
}

#[inline]
fn make_vertex_slab_buffer(device: &rune_gpu::Device, size: u64) -> rune_staging::OwnedBuffer {
    rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("blur atlas vertex slab"),
        size,
        usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }))
}

/// Owns a single `VERTEX | COPY_DST` [`rune_staging::OwnedBuffer`] backing all five vertex streams
/// of an [`AtlasPage`] (`capture`, `nested`, `direct`, `reduced`, and `composite`).
pub(crate) struct PageVertexSlab { buffer: rune_staging::OwnedBuffer, pub(crate) layout: VertexSlabLayout }

impl PageVertexSlab {
    #[inline]
    pub(crate) fn new(device: &rune_gpu::Device, tile_count: usize) -> Self {
        let layout = VertexSlabLayout::initial(tile_count, device.limits().max_buffer_size.min(u64::from(u32::MAX)));
        Self { buffer: make_vertex_slab_buffer(device, layout.total_bytes), layout }
    }

    #[inline] pub(crate) fn buffer(&self) -> &rune_gpu::Buffer { &self.buffer }
    #[inline] pub(crate) fn size(&self) -> u64 { self.buffer().size() }

    /// Reallocates the slab once when any updated stream grows or crosses its 4× shrink floor.
    #[inline]
    pub(crate) fn ensure(&mut self, device: &rune_gpu::Device, needs: PageVertexNeeds) -> SlabEnsure {
        self.ensure_with_limit(device, needs, device.limits().max_buffer_size.min(u64::from(u32::MAX)))
    }

    /// Like [`Self::ensure`], clamping the byte budget to `max_bytes` (and `device.limits()`).
    pub(crate) fn ensure_with_limit(&mut self, device: &rune_gpu::Device, needs: PageVertexNeeds, max_bytes: u64) -> SlabEnsure {
        let limit = max_bytes.min(device.limits().max_buffer_size.min(u64::from(u32::MAX)));
        match self.layout.plan_next(needs, limit) {
            SlabPlan::Unchanged => SlabEnsure::Unchanged,
            SlabPlan::Overflow => SlabEnsure::Overflow,
            SlabPlan::Resize(next) => {
                // `OwnedBuffer::drop` leaves native refcounted handles to in-flight encoders and defers
                // WebGPU destruction past active tracked encoders on `wasm32`.
                self.buffer = make_vertex_slab_buffer(device, next.total_bytes);
                self.layout = next;
                SlabEnsure::Reallocated
            }
        }
    }

    #[inline]
    fn check_region(&self, region: VertexRegion, stride: u64, count: usize) -> Option<u64> {
        if count > region.cap { return None; }
        let byte_len = (count as u64).checked_mul(stride)?;
        if byte_len > region.cap_bytes || region.offset.checked_add(byte_len).is_none_or(|end| end > self.buffer().size()) { return None; }
        Some(region.offset)
    }

    #[inline]
    fn write_region<T: bytemuck::Pod>(&self, staging: &rune_staging::Staging, region: VertexRegion, data: &[T]) -> bool {
        if data.is_empty() { return true; }
        let Some(offset) = self.check_region(region, size_of::<T>() as u64, data.len()) else { return false };
        staging.write_buffer(self.buffer(), offset, bytemuck::cast_slice(data));
        true
    }

    #[inline]
    pub(super) fn write_reduced_parts(&self, s: &rune_staging::Staging, parts: [&[BlurAtlasQuad]; 3]) -> bool {
        let Some(total) = parts[0].len().checked_add(parts[1].len()).and_then(|n| n.checked_add(parts[2].len())) else { return false };
        if total == 0 { return true; }
        let Some(mut off) = self.check_region(self.layout.reduced, QUAD_BYTES, total) else { return false };
        let buffer = self.buffer();
        for part in parts {
            if !part.is_empty() { let b = bytemuck::cast_slice(part); s.write_buffer(buffer, off, b); off += b.len() as u64; }
        }
        true
    }

    #[inline] pub(super) fn write_capture(&self, s: &rune_staging::Staging, d: &[Instance]) -> bool { self.write_region(s, self.layout.capture, d) }
    #[inline] pub(super) fn write_nested(&self, s: &rune_staging::Staging, d: &[Instance]) -> bool { self.write_region(s, self.layout.nested, d) }
    #[inline] pub(super) fn write_direct(&self, s: &rune_staging::Staging, d: &[BlurAtlasQuad]) -> bool { self.write_region(s, self.layout.direct, d) }
    #[inline] pub(super) fn write_reduced(&self, s: &rune_staging::Staging, d: &[BlurAtlasQuad]) -> bool { self.write_region(s, self.layout.reduced, d) }
    #[inline] pub(super) fn write_composite(&self, s: &rune_staging::Staging, d: &[Instance]) -> bool { self.write_region(s, self.layout.composite, d) }

    #[inline]
    fn slice_region(&self, region: VertexRegion, stride: u64, start: u64, end: u64) -> Option<rune_gpu::BufferSlice<'_>> {
        if start >= end || end > region.cap as u64 { return None; }
        let byte_start = region.offset.checked_add(start.checked_mul(stride)?)?;
        let byte_end = region.offset.checked_add(end.checked_mul(stride)?)?;
        let region_end = region.offset.checked_add(region.cap_bytes)?;
        let buffer = self.buffer();
        if byte_end > region_end || byte_end > buffer.size() { return None; }
        Some(buffer.slice(byte_start..byte_end))
    }

    #[inline]
    pub(crate) fn capture_slice<R: RangeBounds<u32>>(&self, range: R) -> Option<rune_gpu::BufferSlice<'_>> {
        let start = match range.start_bound() {
            Bound::Included(&s) => u64::from(s), Bound::Excluded(&s) => u64::from(s).checked_add(1)?, Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(&e) => u64::from(e).checked_add(1)?, Bound::Excluded(&e) => u64::from(e), Bound::Unbounded => self.layout.capture.cap as u64,
        };
        self.slice_region(self.layout.capture, INSTANCE_BYTES, start, end)
    }

    #[inline] pub(crate) fn nested_slice(&self, idx: u32) -> Option<rune_gpu::BufferSlice<'_>> { let s = u64::from(idx); self.slice_region(self.layout.nested, INSTANCE_BYTES, s, s.checked_add(1)?) }
    #[inline] pub(crate) fn direct_slice(&self, count: u32) -> Option<rune_gpu::BufferSlice<'_>> { self.slice_region(self.layout.direct, QUAD_BYTES, 0, u64::from(count)) }
    #[inline] pub(crate) fn reduced_slice(&self, r: Range<u32>) -> Option<rune_gpu::BufferSlice<'_>> { self.slice_region(self.layout.reduced, QUAD_BYTES, u64::from(r.start), u64::from(r.end)) }
    #[inline] pub(crate) fn composite_slice(&self, r: Range<u32>) -> Option<rune_gpu::BufferSlice<'_>> { self.slice_region(self.layout.composite, INSTANCE_BYTES, u64::from(r.start), u64::from(r.end)) }
}

/// Shrinks `v` with 4× hysteresis once its capacity reaches 4× its rounded floor.
#[inline]
pub(super) fn trim_vec_cap<T>(v: &mut Vec<T>, min_cap: usize) {
    let Some(target) = v.len().max(min_cap).checked_next_power_of_two() else {
        return;
    };
    if target.checked_mul(4).is_some_and(|lim| v.capacity() >= lim) {
        v.shrink_to(target);
    }
}

impl LayersBlurAtlasRebindFxExt for crate::Renderer {

    /// Rebinds blur-atlas composite bind groups for the main pass, isolated parent `Target`s,
    /// and outer `BlurAtlas` parent capture slots — covering sharp `page.texture`, Direct output
    /// (`ScratchPool::primary` or `page.direct_scratch`), and Reduced output (`ScratchPool::work`
    /// or `page.reduced_scratch`).
    fn rebind_blur_atlas_composites(&mut self, device: &rune_gpu::Device) {
        let bindings = self.layers.bindings;
        let Some(fx) = self.layers.fx.layers_mut() else {
            return;
        };
        if !fx.blur_atlas.has_active() {
            return;
        }
        let slab_gen = fx.slabs.generation();
        let primary_gen = fx.blur_pool.primary_gen();
        let work_gen = fx.blur_pool.work_gen();
        let active_pages = fx.blur_atlas.active_pages;
        let blur_pool = &fx.blur_pool;
        let plan = &fx.plan;
        let targets = &fx.targets;
        let env = ParentBindEnv {
            device,
            layout: &self.bind_layout,
            globals: &self.globals,
            spatial: &self.spatial_buf,
            outlines: self.uber.outlines(),
            atlas: &self.atlas,
            sampler: &self.image_sampler,
            slabs: &fx.slabs,
        };

        let mut needed_parents: SmallVec<(u64, u32), 8> = SmallVec::new();
        let mut parent_set: FxHashSet<(u64, u32)> = FxHashSet::default();
        for page_idx in 0..active_pages {
            needed_parents.clear();
            parent_set.clear();
            for tile in &fx.blur_atlas.pages[page_idx].tiles {
                let mut cur = plan[tile.layer_index].parent;
                while let Some(p) = cur {
                    if let Some((pp_idx, _)) = fx.blur_atlas.lookup(p) {
                        let slab_idx = fx.blur_atlas.pages[pp_idx].capture.slab_slot.index();
                        push_unique_parent(&mut needed_parents, &mut parent_set, (ATLAS_PARENT_ID, slab_idx));
                        break;
                    }
                    if let Some(pt) = targets.get(p).and_then(Option::as_ref) {
                        push_unique_parent(&mut needed_parents, &mut parent_set, (pt.identity, pt.slab_slot.index()));
                        break;
                    }
                    cur = plan[p].parent;
                }
            }

            let page = &mut fx.blur_atlas.pages[page_idx];
            let needs_main_rebind = page.composite_binding != bindings;
            let needs_parent_rebind = needs_main_rebind || page.composite_slab_gen != slab_gen;
            if needs_main_rebind {
                page.main_composite = Self::bind_group(
                    env.device,
                    env.layout,
                    env.globals,
                    env.spatial,
                    env.outlines,
                    env.atlas,
                    &page.texture,
                    env.sampler,
                    None,
                );
                page.composite_binding = bindings;
            }
            if needs_parent_rebind {
                page.parent_composites.clear();
                page.direct_parent_composites.clear();
                page.reduced_parent_composites.clear();
                page.composite_slab_gen = slab_gen;
            } else if !parent_set.is_empty() {
                page.parent_composites.retain(|(k, _)| parent_set.contains(k));
                page.direct_parent_composites.retain(|(k, _)| parent_set.contains(k));
                page.reduced_parent_composites.retain(|(k, _)| parent_set.contains(k));
            } else {
                page.parent_composites.retain(|(k, _)| needed_parents.contains(k));
                page.direct_parent_composites.retain(|(k, _)| needed_parents.contains(k));
                page.reduced_parent_composites.retain(|(k, _)| needed_parents.contains(k));
            }
            ensure_parent_composites(&env, &page.texture, &needed_parents, &mut page.parent_composites, &mut parent_set);

            // Direct composite bind groups (`ScratchPool::primary` when exclusive, else `page.direct_scratch`).
            let exclusive = page.pool_exclusive;
            if page.direct_count > 0 {
                let src_gen = if exclusive { primary_gen } else { page.direct_scratch_gen };
                let stale = needs_main_rebind
                    || page.direct_main_composite.is_none()
                    || page.direct_comp_uses_pool != exclusive
                    || page.direct_comp_gen != src_gen;
                if stale {
                    let dtex = if exclusive {
                        blur_pool.primary_texture()
                    } else {
                        page.direct_scratch.as_ref().map(|(t, _)| t.as_ref())
                    };
                    if let Some(t) = dtex {
                        page.direct_main_composite = Some(Self::bind_group(
                            env.device,
                            env.layout,
                            env.globals,
                            env.spatial,
                            env.outlines,
                            env.atlas,
                            t,
                            env.sampler,
                            None,
                        ));
                        page.direct_parent_composites.clear();
                        page.direct_comp_gen = src_gen;
                        page.direct_comp_uses_pool = exclusive;
                    }
                }
                if page.direct_parent_composites.len() < needed_parents.len() {
                    let dtex = if exclusive {
                        blur_pool.primary_texture()
                    } else {
                        page.direct_scratch.as_ref().map(|(t, _)| t.as_ref())
                    };
                    if let Some(t) = dtex {
                        ensure_parent_composites(&env, t, &needed_parents, &mut page.direct_parent_composites, &mut parent_set);
                    }
                }
            } else {
                page.direct_main_composite = None;
                page.direct_parent_composites.clear();
                page.direct_comp_gen = 0;
                page.direct_comp_uses_pool = false;
            }

            // Reduced composite bind groups (`ScratchPool::work` when exclusive, else `page.reduced_scratch`).
            if page.reduced_count > 0 {
                let src_gen = if exclusive { work_gen } else { page.reduced_scratch_gen };
                let stale = needs_main_rebind
                    || page.reduced_main_composite.is_none()
                    || page.reduced_comp_uses_pool != exclusive
                    || page.reduced_comp_gen != src_gen;
                if stale {
                    let rtex = if exclusive {
                        blur_pool.work_texture()
                    } else {
                        page.reduced_scratch.as_ref().map(|(t, _)| t.as_ref())
                    };
                    if let Some(t) = rtex {
                        page.reduced_main_composite = Some(Self::bind_group(
                            env.device,
                            env.layout,
                            env.globals,
                            env.spatial,
                            env.outlines,
                            env.atlas,
                            t,
                            env.sampler,
                            None,
                        ));
                        page.reduced_parent_composites.clear();
                        page.reduced_comp_gen = src_gen;
                        page.reduced_comp_uses_pool = exclusive;
                    }
                }
                if page.reduced_parent_composites.len() < needed_parents.len() {
                    let rtex = if exclusive {
                        blur_pool.work_texture()
                    } else {
                        page.reduced_scratch.as_ref().map(|(t, _)| t.as_ref())
                    };
                    if let Some(t) = rtex {
                        ensure_parent_composites(&env, t, &needed_parents, &mut page.reduced_parent_composites, &mut parent_set);
                    }
                }
            } else {
                page.reduced_main_composite = None;
                page.reduced_parent_composites.clear();
                page.reduced_comp_gen = 0;
                page.reduced_comp_uses_pool = false;
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersBlurAtlasRebindFxExt {
    fn rebind_blur_atlas_composites(&mut self, p0: &rune_gpu::Device);
}

impl LayersBlurAtlasRebindSuperFxExt for crate::Renderer {
    fn make_blur_scratch_tex(
        device: &rune_gpu::Device,
        label: &'static str,
        size: [u32; 2],
        format: rune_gpu::TextureFormat,
    ) -> (rune_staging::OwnedTexture, rune_gpu::TextureView) {
        let tex = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some(label),
            size: rune_gpu::Extent3d {
                width: size[0].max(1),
                height: size[1].max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }));
        let view = tex.create_view(&Default::default());
        (tex, view)
    }

    fn make_tile_capture_slot(&mut self, device: &rune_gpu::Device) -> TileCaptureSlot {
        let fx = self.layers.fx.layers_or_init();
        let slab_slot = fx.slabs.alloc_slot(device);
        let slab_gen = fx.slabs.generation();
        let proj = fx.slabs.projection_binding(slab_slot.index());
        let base = bindings::base_bind_group(
            device,
            &self.bind_layout,
            &self.globals,
            &self.spatial_buf,
            self.uber.outlines(),
            &self.atlas,
            &self.stand_in,
            &self.image_sampler,
            proj,
        );
        TileCaptureSlot {
            slab_slot,
            slab_gen,
            binding: self.layers.bindings,
            base,
            images: Vec::new(),
            bound_images: Vec::new(),
            needed_images: Vec::new(),
        }
    }

    fn make_atlas_page(
        &mut self,
        device: &rune_gpu::Device,
        depth: u16,
        tex_size: [u32; 2],
        active_size: [u32; 2],
        format: rune_gpu::TextureFormat,
        tile_count: usize,
    ) -> AtlasPage {
        let texture = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("blur atlas"),
            size: rune_gpu::Extent3d {
                width: tex_size[0],
                height: tex_size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }));
        let view = texture.create_view(&Default::default());
        let fx = self.layers.fx.layers_or_init();
        let slab_slot = fx.slabs.alloc_slot(device);
        let slab_gen = fx.slabs.generation();
        let proj = fx.slabs.projection_binding(slab_slot.index());
        let capture_base = bindings::base_bind_group(
            device,
            &self.bind_layout,
            &self.globals,
            &self.spatial_buf,
            self.uber.outlines(),
            &self.atlas,
            &self.stand_in,
            &self.image_sampler,
            proj,
        );
        let capture = AtlasCaptureSlot {
            slab_slot,
            slab_gen,
            binding: self.layers.bindings,
            base: capture_base,
            images: Vec::new(),
            glyphs: Vec::new(),
            bound_images: Vec::new(),
            bound_glyphs: Vec::new(),
            needed_images: Vec::new(),
            needed_glyphs: Vec::new(),
        };
        let pass_uniform_stride = crate::layer_blur::packed_uniform_stride(
            size_of::<BlurPassUniform>() as u64,
            device.limits().min_uniform_buffer_offset_alignment,
        );
        let pass_uniforms = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("blur atlas pass uniforms"),
            size: (crate::layer_blur::UNIFORM_SLOTS as u64) * pass_uniform_stride,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let pipelines = fx
            .blur_atlas
            .pipelines
            .as_ref()
            .expect("breaker-validated blur atlas pipelines");
        let atlas_binds = [
            pipelines.bind_blur_input_at(device, "blur atlas direct h", &view, &pass_uniforms, 0),
            pipelines.bind_blur_input_at(
                device,
                "blur atlas red pre",
                &view,
                &pass_uniforms,
                crate::layer_blur::uniform_slot_offset(1, pass_uniform_stride),
            ),
        ];
        let vertices = PageVertexSlab::new(device, tile_count);
        let main_composite = Self::bind_group(
            device,
            &self.bind_layout,
            &self.globals,
            &self.spatial_buf,
            self.uber.outlines(),
            &self.atlas,
            &texture,
            &self.image_sampler,
            None,
        );
        fx.allocations += 1;
        AtlasPage {
            depth,
            format,
            texture,
            view,
            active_size,
            pool_exclusive: true,
            direct_scratch: None,
            direct_scratch_gen: 0,
            reduced_scratch: None,
            reduced_scratch_bind: None,
            reduced_scratch_gen: 0,
            capture,
            tile_slots: Vec::new(),
            vertices,
            capture_cmds: Vec::new(),
            capture_mode: PageCaptureMode::Full,
            skip_blur: false,
            capture_valid: false,
            capture_cmds_full: false,
            occupied_tiles: Vec::new(),
            cohort_layout: Vec::new(),
            direct_extent: [0, 0],
            direct_count: 0,
            reduced_extent: [0, 0],
            reduced_count: 0,
            pass_uniforms,
            pass_uniform_stride,
            atlas_binds,
            primary_v_bind: None,
            primary_gen: 0,
            work_h_bind: None,
            work_gen: 0,
            main_composite,
            parent_composites: Vec::new(),
            direct_main_composite: None,
            direct_parent_composites: Vec::new(),
            direct_comp_gen: 0,
            direct_comp_uses_pool: false,
            reduced_main_composite: None,
            reduced_parent_composites: Vec::new(),
            reduced_comp_gen: 0,
            reduced_comp_uses_pool: false,
            composite_binding: self.layers.bindings,
            composite_slab_gen: slab_gen,
            tiles: Vec::with_capacity(tile_count),
            last_direct_quads: Vec::new(),
            last_direct_extent: [0, 0],
            last_reduced_quads: Vec::new(),
            last_reduced_extent: [0, 0],
            last_composite_quads: Vec::new(),
            last_tier_mask: 0,
            rendered_fade_stops: [0; 2],
            rendered_image_mask: 0,
            encoded_lost_gen: 0,
            encoded_error_gen: 0,
            encode_sync: Arc::new(super::super::encode::TargetEncodeSync::default()),
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersBlurAtlasRebindSuperFxExt {
    fn make_blur_scratch_tex(p0: &rune_gpu::Device, p1: &'static str, p2: [u32; 2], p3: rune_gpu::TextureFormat) -> (rune_staging::OwnedTexture, rune_gpu::TextureView);
    fn make_tile_capture_slot(&mut self, p0: &rune_gpu::Device) -> TileCaptureSlot;
    fn make_atlas_page(&mut self, p0: &rune_gpu::Device, p1: u16, p2: [u32; 2], p3: [u32; 2], p4: rune_gpu::TextureFormat, p5: usize) -> AtlasPage;
}

#[cfg(test)]
mod tests {
    use super::{target_buffer_cap, trim_vec_cap};

    #[test]
    fn target_buffer_cap_hysteresis_and_bounds() {
        assert_eq!(target_buffer_cap(64, 64, 64), None);
        assert_eq!(target_buffer_cap(64, 65, 64), Some(128));
        assert_eq!(target_buffer_cap(16, 20, 64), Some(64));
        assert_eq!(target_buffer_cap(64, 0, 64), None);
        assert_eq!(target_buffer_cap(255, 64, 64), None);
        assert_eq!(target_buffer_cap(256, 64, 64), Some(64));
        assert_eq!(target_buffer_cap(256, 65, 64), None);
        assert_eq!(target_buffer_cap(256, 0, 64), Some(64));
        assert_eq!(target_buffer_cap(192, 0, 192), None);
        assert_eq!(target_buffer_cap(1024, 3, 192), Some(256));
        assert_eq!(target_buffer_cap(64, usize::MAX, 64), None);
        assert_eq!(target_buffer_cap(usize::MAX, (usize::MAX >> 1) + 1, 64), None);
        for need in [64, 128, 64, 128] {
            assert_eq!(target_buffer_cap(128, need, 64), None);
        }
    }

    #[test]
    fn trim_vec_cap_hysteresis() {
        let mut v: Vec<u64> = Vec::with_capacity(1024);
        v.extend(0..10);
        trim_vec_cap(&mut v, 64);
        assert!((64..256).contains(&v.capacity()) && v.len() == 10);
        let mut mid: Vec<u64> = Vec::with_capacity(128);
        let kept = mid.capacity();
        trim_vec_cap(&mut mid, 64);
        assert_eq!(mid.capacity(), kept);
    }
}
