//! Atlas page, lazy `TileCaptureSlot`, and non-exclusive dedicated output scratch allocation,
//! plus composite bind-group management for sharp `page.texture`, Direct, and Reduced outputs.

use std::mem::size_of;
use std::sync::Arc;

use rune_alloc::SmallVec;
use rune_core::FxHashSet;

use super::super::*;
use super::{
    ATLAS_PARENT_ID, AtlasCaptureSlot, AtlasPage, BlurAtlasQuad, BlurPassUniform, PageCaptureMode,
    TileCaptureSlot,
};

pub(super) const INITIAL_QUAD_CAP: usize = 64;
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

#[inline]
fn make_vertex_buffer<T>(device: &rune_gpu::Device, cap: usize, label: &'static str) -> rune_staging::OwnedBuffer {
    rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some(label),
        size: cap.saturating_mul(size_of::<T>()) as u64,
        usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }))
}

/// Grows or shrinks (4× hysteresis) a vertex buffer only when the caller is about to overwrite it.
#[inline]
pub(super) fn resize_vertex_buffer<T>(
    device: &rune_gpu::Device,
    buf: &mut rune_staging::OwnedBuffer,
    cap: &mut usize,
    need: usize,
    min_cap: usize,
    label: &'static str,
) {
    let Some(next_cap) = target_buffer_cap(*cap, need, min_cap) else {
        return;
    };
    *buf = make_vertex_buffer::<T>(device, next_cap, label);
    *cap = next_cap;
}

/// Lazily allocates an optional vertex buffer on the first non-empty write, then applies the same
/// 4× grow/shrink hysteresis as [`resize_vertex_buffer`].
#[inline]
pub(super) fn resize_opt_vertex_buffer<'a, T>(
    device: &rune_gpu::Device,
    buf: &'a mut Option<rune_staging::OwnedBuffer>,
    cap: &mut usize,
    need: usize,
    min_cap: usize,
    label: &'static str,
) -> Option<&'a rune_staging::OwnedBuffer> {
    if need == 0 {
        if let Some(existing) = buf.as_mut() {
            resize_vertex_buffer::<T>(device, existing, cap, 0, min_cap, label);
        }
        return None;
    }
    match buf {
        Some(existing) => resize_vertex_buffer::<T>(device, existing, cap, need, min_cap, label),
        None => {
            let next_cap = target_buffer_cap(0, need, min_cap)?;
            *buf = Some(make_vertex_buffer::<T>(device, next_cap, label));
            *cap = next_cap;
        }
    }
    buf.as_ref()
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
        let quad_cap = tile_count.max(INITIAL_QUAD_CAP).next_power_of_two();
        let inst_cap = (tile_count * 2).max(INITIAL_QUAD_CAP).next_power_of_two();
        let capture_instances = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("blur atlas capture instances"),
            size: (inst_cap * size_of::<Instance>()) as u64,
            usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let direct_quads = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("blur atlas direct quads"),
            size: (quad_cap * size_of::<BlurAtlasQuad>()) as u64,
            usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let composite_quads = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("blur atlas composite quads"),
            size: (quad_cap * size_of::<Instance>()) as u64,
            usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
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
            capture_instances,
            capture_instances_cap: inst_cap,
            nested_quads: None,
            nested_quads_cap: 0,
            capture_cmds: Vec::new(),
            capture_mode: PageCaptureMode::Full,
            skip_blur: false,
            capture_valid: false,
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
            direct_quads,
            direct_quads_cap: quad_cap,
            reduced_quads: None,
            reduced_quads_cap: 0,
            composite_quads,
            composite_quads_cap: quad_cap,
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
