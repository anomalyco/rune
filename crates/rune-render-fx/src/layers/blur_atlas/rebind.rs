//! Atlas page, lazy `TileCaptureSlot`, and non-exclusive dedicated output scratch allocation,
//! plus composite bind-group management for sharp `page.texture`, Direct, and Reduced outputs.

use std::mem::size_of;
use std::sync::Arc;

use rune_alloc::{SmallBuf, SmallVec};

use super::super::*;
use super::{
    ATLAS_PARENT_ID, AtlasCaptureSlot, AtlasPage, BlurAtlasQuad, BlurPassUniform, PageCaptureMode,
    TileCaptureSlot,
};

const INITIAL_QUAD_CAP: usize = 64;

#[inline]
pub(super) fn scratch_size_fits(have: [u32; 2], need: [u32; 2]) -> bool {
    let have_area = u64::from(have[0]).saturating_mul(u64::from(have[1]));
    let need_area = u64::from(need[0]).saturating_mul(u64::from(need[1]));
    have[0] >= need[0] && have[1] >= need[1] && have_area <= need_area.saturating_mul(2)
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

        let mut needed_parents: SmallVec<(u64, u32), 8> = SmallVec::new();
        for page_idx in 0..active_pages {
            needed_parents.clear();
            let tile_count = fx.blur_atlas.pages[page_idx].tiles.len();
            for ti in 0..tile_count {
                let layer_idx = fx.blur_atlas.pages[page_idx].tiles[ti].layer_index;
                let mut cur = fx.plan[layer_idx].parent;
                while let Some(p) = cur {
                    if let Some((pp_idx, _)) = fx.blur_atlas.lookup(p) {
                        let slab_idx = fx.blur_atlas.pages[pp_idx]
                            .capture
                            .slab_slot
                            .index();
                        let key = (ATLAS_PARENT_ID, slab_idx);
                        if !needed_parents.contains(&key) {
                            needed_parents.push(key);
                        }
                        break;
                    }
                    if let Some(pt) = fx.targets.get(p).and_then(Option::as_ref) {
                        let key = (pt.identity, pt.slab_slot.index());
                        if !needed_parents.contains(&key) {
                            needed_parents.push(key);
                        }
                        break;
                    }
                    cur = fx.plan[p].parent;
                }
            }

            let needs_main_rebind = fx.blur_atlas.pages[page_idx].composite_binding != bindings;
            let needs_parent_rebind = needs_main_rebind
                || fx.blur_atlas.pages[page_idx].composite_slab_gen != slab_gen;
            if needs_main_rebind {
                let bg = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    &self.spatial_buf,
                    self.uber.outlines(),
                    &self.atlas,
                    &fx.blur_atlas.pages[page_idx].texture,
                    &self.image_sampler,
                    None,
                );
                let page = &mut fx.blur_atlas.pages[page_idx];
                page.main_composite = bg;
                page.composite_binding = bindings;
            }
            if needs_parent_rebind {
                let page = &mut fx.blur_atlas.pages[page_idx];
                page.parent_composites.clear();
                page.direct_parent_composites.clear();
                page.reduced_parent_composites.clear();
                page.composite_slab_gen = slab_gen;
            } else {
                let page = &mut fx.blur_atlas.pages[page_idx];
                page.parent_composites.retain(|(k, _)| needed_parents.contains(k));
                page.direct_parent_composites.retain(|(k, _)| needed_parents.contains(k));
                page.reduced_parent_composites.retain(|(k, _)| needed_parents.contains(k));
            }
            for &key in &needed_parents {
                if fx.blur_atlas.pages[page_idx]
                    .parent_composites
                    .iter()
                    .any(|(k, _)| *k == key)
                {
                    continue;
                }
                let parent_proj = fx.slabs.projection_binding(key.1);
                let bg = slab::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    &self.spatial_buf,
                    self.uber.outlines(),
                    &self.atlas,
                    &fx.blur_atlas.pages[page_idx].texture,
                    &self.image_sampler,
                    parent_proj,
                );
                fx.blur_atlas.pages[page_idx]
                    .parent_composites
                    .push((key, bg));
            }

            // Direct composite bind groups (`ScratchPool::primary` when exclusive, else `page.direct_scratch`).
            let exclusive = fx.blur_atlas.pages[page_idx].pool_exclusive;
            let has_direct = fx.blur_atlas.pages[page_idx].direct_count > 0;
            if has_direct {
                let src_gen = if exclusive {
                    primary_gen
                } else {
                    fx.blur_atlas.pages[page_idx].direct_scratch_gen
                };
                let stale = needs_main_rebind
                    || fx.blur_atlas.pages[page_idx].direct_main_composite.is_none()
                    || fx.blur_atlas.pages[page_idx].direct_comp_uses_pool != exclusive
                    || fx.blur_atlas.pages[page_idx].direct_comp_gen != src_gen;
                if stale {
                    let bg = {
                        let dtex = if exclusive {
                            fx.blur_pool.primary_texture()
                        } else {
                            fx.blur_atlas.pages[page_idx]
                                .direct_scratch
                                .as_ref()
                                .map(|(t, _)| t.as_ref())
                        };
                        dtex.map(|t| {
                            Self::bind_group(
                                device,
                                &self.bind_layout,
                                &self.globals,
                                &self.spatial_buf,
                                self.uber.outlines(),
                                &self.atlas,
                                t,
                                &self.image_sampler,
                                None,
                            )
                        })
                    };
                    if let Some(bg) = bg {
                        let page = &mut fx.blur_atlas.pages[page_idx];
                        page.direct_main_composite = Some(bg);
                        page.direct_parent_composites.clear();
                        page.direct_comp_gen = src_gen;
                        page.direct_comp_uses_pool = exclusive;
                    }
                }
                let to_add = {
                    let dtex = if exclusive {
                        fx.blur_pool.primary_texture()
                    } else {
                        fx.blur_atlas.pages[page_idx]
                            .direct_scratch
                            .as_ref()
                            .map(|(t, _)| t.as_ref())
                    };
                    let mut out: SmallBuf<((u64, u32), rune_gpu::BindGroup), 4> = SmallBuf::new();
                    if let Some(t) = dtex {
                        for &key in &needed_parents {
                            if !fx.blur_atlas.pages[page_idx]
                                .direct_parent_composites
                                .iter()
                                .any(|(k, _)| *k == key)
                            {
                                let parent_proj = fx.slabs.projection_binding(key.1);
                                out.push((
                                    key,
                                    slab::bind_group(
                                        device,
                                        &self.bind_layout,
                                        &self.globals,
                                        &self.spatial_buf,
                                        self.uber.outlines(),
                                        &self.atlas,
                                        t,
                                        &self.image_sampler,
                                        parent_proj,
                                    ),
                                ));
                            }
                        }
                    }
                    out
                };
                if !to_add.is_empty() {
                    fx.blur_atlas.pages[page_idx]
                        .direct_parent_composites
                        .extend(to_add);
                }
            } else {
                let page = &mut fx.blur_atlas.pages[page_idx];
                page.direct_main_composite = None;
                page.direct_parent_composites.clear();
                page.direct_comp_gen = 0;
                page.direct_comp_uses_pool = false;
            }

            // Reduced composite bind groups (`ScratchPool::work` when exclusive, else `page.reduced_scratch`).
            let has_reduced = fx.blur_atlas.pages[page_idx].reduced_count > 0;
            if has_reduced {
                let src_gen = if exclusive {
                    work_gen
                } else {
                    fx.blur_atlas.pages[page_idx].reduced_scratch_gen
                };
                let stale = needs_main_rebind
                    || fx.blur_atlas.pages[page_idx].reduced_main_composite.is_none()
                    || fx.blur_atlas.pages[page_idx].reduced_comp_uses_pool != exclusive
                    || fx.blur_atlas.pages[page_idx].reduced_comp_gen != src_gen;
                if stale {
                    let bg = {
                        let rtex = if exclusive {
                            fx.blur_pool.work_texture()
                        } else {
                            fx.blur_atlas.pages[page_idx]
                                .reduced_scratch
                                .as_ref()
                                .map(|(t, _)| t.as_ref())
                        };
                        rtex.map(|t| {
                            Self::bind_group(
                                device,
                                &self.bind_layout,
                                &self.globals,
                                &self.spatial_buf,
                                self.uber.outlines(),
                                &self.atlas,
                                t,
                                &self.image_sampler,
                                None,
                            )
                        })
                    };
                    if let Some(bg) = bg {
                        let page = &mut fx.blur_atlas.pages[page_idx];
                        page.reduced_main_composite = Some(bg);
                        page.reduced_parent_composites.clear();
                        page.reduced_comp_gen = src_gen;
                        page.reduced_comp_uses_pool = exclusive;
                    }
                }
                let to_add = {
                    let rtex = if exclusive {
                        fx.blur_pool.work_texture()
                    } else {
                        fx.blur_atlas.pages[page_idx]
                            .reduced_scratch
                            .as_ref()
                            .map(|(t, _)| t.as_ref())
                    };
                    let mut out: SmallBuf<((u64, u32), rune_gpu::BindGroup), 4> = SmallBuf::new();
                    if let Some(t) = rtex {
                        for &key in &needed_parents {
                            if !fx.blur_atlas.pages[page_idx]
                                .reduced_parent_composites
                                .iter()
                                .any(|(k, _)| *k == key)
                            {
                                let parent_proj = fx.slabs.projection_binding(key.1);
                                out.push((
                                    key,
                                    slab::bind_group(
                                        device,
                                        &self.bind_layout,
                                        &self.globals,
                                        &self.spatial_buf,
                                        self.uber.outlines(),
                                        &self.atlas,
                                        t,
                                        &self.image_sampler,
                                        parent_proj,
                                    ),
                                ));
                            }
                        }
                    }
                    out
                };
                if !to_add.is_empty() {
                    fx.blur_atlas.pages[page_idx]
                        .reduced_parent_composites
                        .extend(to_add);
                }
            } else {
                let page = &mut fx.blur_atlas.pages[page_idx];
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
        let pass_uniforms = std::array::from_fn(|_| {
            rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
                label: Some("blur atlas pass uniform"),
                size: size_of::<BlurPassUniform>() as u64,
                usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }))
        });
        let pipelines = fx
            .blur_atlas
            .pipelines
            .as_ref()
            .expect("breaker-validated blur atlas pipelines");
        let atlas_binds = [
            pipelines.bind_blur_input(device, "blur atlas direct h", &view, &pass_uniforms[0]),
            pipelines.bind_blur_input(device, "blur atlas red pre", &view, &pass_uniforms[1]),
        ];
        let quad_cap = tile_count.max(INITIAL_QUAD_CAP).next_power_of_two();
        let inst_cap = (tile_count * 2).max(INITIAL_QUAD_CAP).next_power_of_two();
        let capture_instances = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("blur atlas capture instances"),
            size: (inst_cap * size_of::<Instance>()) as u64,
            usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let nested_quads = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("blur atlas nested quads"),
            size: (INITIAL_QUAD_CAP * size_of::<Instance>()) as u64,
            usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let direct_quads = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("blur atlas direct quads"),
            size: (quad_cap * size_of::<BlurAtlasQuad>()) as u64,
            usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let reduced_quads = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("blur atlas reduced quads"),
            size: (quad_cap * 3 * size_of::<BlurAtlasQuad>()) as u64,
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
            nested_quads,
            nested_quads_cap: INITIAL_QUAD_CAP,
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
            atlas_binds,
            primary_v_bind: None,
            primary_gen: 0,
            work_h_bind: None,
            work_gen: 0,
            direct_quads,
            direct_quads_cap: quad_cap,
            reduced_quads,
            reduced_quads_cap: quad_cap * 3,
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