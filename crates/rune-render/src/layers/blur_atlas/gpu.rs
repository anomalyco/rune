//! GPU texture/buffer preparation, atlas-space instance translation (O(pages) capture binds),
//! and composite bind-group management for the batched blur atlas.

use std::mem::size_of;
use std::sync::Arc;

use super::super::plan::{Disposition, rect_of};
use super::super::*;
use super::{
    ATLAS_PARENT_ID, ActiveAtlasTile, AtlasCaptureSlot, AtlasPage, BlurAtlasPipelines,
    BlurAtlasPlan, BlurAtlasQuad, BlurPassUniform, BlurTier, CaptureCmd, atlas_page_size,
    blur_tier, make_blur_quad, make_reduced_quads, make_small_taps,
};

const INITIAL_QUAD_CAP: usize = 64;

impl Renderer {
    /// Ensures lazy blur-atlas pass and composite pipelines exist for every active format.
    pub fn ensure_blur_atlas_pipelines(&mut self, device: &wgpu::Device) {
        let layer_fmt = self.layer_format();
        let main_fmt = self.format;
        let cache = self
            .layers
            .blur_atlas
            .pipelines
            .get_or_insert_with(|| BlurAtlasPipelines::new(device, &self.bind_layout));
        cache.ensure_blur(device, layer_fmt);
        cache.ensure_for_format(device, main_fmt);
        cache.ensure_for_format(device, layer_fmt);
        for fmt in self
            .layers
            .explicit_formats
            .iter()
            .copied()
            .chain(self.extra.iter().map(|&(f, _)| f))
        {
            cache.ensure_for_format(device, fmt);
        }
    }

    fn make_atlas_page(
        &mut self,
        device: &wgpu::Device,
        depth: u16,
        tex_size: [u32; 2],
        active_size: [u32; 2],
        format: wgpu::TextureFormat,
        tile_count: usize,
    ) -> AtlasPage {
        let texture = rune_staging::OwnedTexture::from(device.create_texture(&wgpu::TextureDescriptor {
            label: Some("blur atlas"),
            size: wgpu::Extent3d {
                width: tex_size[0],
                height: tex_size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }));
        let view = texture.create_view(&Default::default());
        let slab_slot = self.layers.slabs.alloc_slot(device);
        let slab_gen = self.layers.slabs.generation();
        let proj = self.layers.slabs.projection_binding(slab_slot.index());
        let capture_base = slab::bind_group(
            device,
            &self.bind_layout,
            &self.globals,
            self.uber.outlines(),
            &self.atlas,
            &self.atlas,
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
            rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("blur atlas pass uniform"),
                size: size_of::<BlurPassUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }))
        });
        let pipelines = self
            .layers
            .blur_atlas
            .pipelines
            .as_ref()
            .expect("prepared blur atlas pipelines");
        let atlas_binds = [
            pipelines.bind_blur_input(device, "blur atlas direct h", &view, &pass_uniforms[0]),
            pipelines.bind_blur_input(device, "blur atlas red pre", &view, &pass_uniforms[2]),
        ];
        let quad_cap = tile_count.max(INITIAL_QUAD_CAP).next_power_of_two();
        let inst_cap = (tile_count * 2).max(INITIAL_QUAD_CAP).next_power_of_two();
        let capture_instances = rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur atlas capture instances"),
            size: (inst_cap * size_of::<Instance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let nested_quads = rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur atlas nested quads"),
            size: (INITIAL_QUAD_CAP * size_of::<Instance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let direct_quads = rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur atlas direct quads"),
            size: (quad_cap * size_of::<BlurAtlasQuad>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let reduced_quads = rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur atlas reduced quads"),
            size: (quad_cap * 4 * size_of::<BlurAtlasQuad>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let composite_quads = rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur atlas composite quads"),
            size: (quad_cap * size_of::<Instance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let main_composite = Self::bind_group(
            device,
            &self.bind_layout,
            &self.globals,
            self.uber.outlines(),
            &self.atlas,
            &texture,
            &self.image_sampler,
            None,
        );
        self.layers.allocations += 1;
        AtlasPage {
            depth,
            format,
            texture,
            view,
            active_size,
            capture,
            capture_instances,
            capture_instances_cap: inst_cap,
            nested_quads,
            nested_quads_cap: INITIAL_QUAD_CAP,
            capture_cmds: Vec::new(),
            direct_extent: [0, 0],
            direct_count: 0,
            reduced_extent: [0, 0],
            reduced_count: 0,
            pass_uniforms,
            atlas_binds,
            primary_binds: None,
            primary_gen: 0,
            work_bind: None,
            work_gen: 0,
            direct_quads,
            direct_quads_cap: quad_cap,
            reduced_quads,
            reduced_quads_cap: quad_cap * 4,
            composite_quads,
            composite_quads_cap: quad_cap,
            main_composite,
            parent_composites: Vec::new(),
            composite_binding: self.layers.bindings,
            composite_slab_gen: self.layers.slabs.generation(),
            tiles: Vec::with_capacity(tile_count),
            rendered_sig: None,
            rendered_fade_stops: [0; 2],
            rendered_image_mask: 0,
            encoded_lost_gen: 0,
            encoded_error_gen: 0,
            encode_sync: Arc::new(super::super::encode::TargetEncodeSync::default()),
            skip_render: false,
        }
    }

    /// Materializes or reuses atlas pages (with bounded logarithmic growth hysteresis), uploads
    /// translated atlas-space capture instances, blur quads, composite quads, and updates static
    /// skip-render state for the frame's [`BlurAtlasPlan`].
    pub fn prepare_blur_atlas(
        &mut self,
        device: &wgpu::Device,
        staging: &rune_staging::Staging,
        instances: &[Instance],
        plan: BlurAtlasPlan,
    ) {
        if plan.is_empty() {
            if self.layers.blur_atlas.has_targets() {
                self.layers.blur_atlas.release_targets();
            }
            return;
        }
        self.ensure_blur_atlas_pipelines(device);
        let layer_fmt = self.layer_format();
        let max_dim = self.max_texture_dim;
        let viewport = self.layers.viewport;

        self.layers.blur_atlas.pages.truncate(plan.pages.len());
        let mut page_reused = vec![false; plan.pages.len()];
        for (page_idx, packed) in plan.pages.iter().enumerate() {
            let need = packed.size;
            let have = self
                .layers
                .blur_atlas
                .pages
                .get(page_idx)
                .filter(|p| p.format == layer_fmt)
                .map(|p| [p.texture.width(), p.texture.height()]);
            let want = atlas_page_size(have, need, max_dim, viewport);
            if have == Some(want) {
                let p = &mut self.layers.blur_atlas.pages[page_idx];
                p.depth = packed.depth;
                p.active_size = need;
                page_reused[page_idx] = true;
            } else {
                let new_page = self.make_atlas_page(
                    device,
                    packed.depth,
                    want,
                    need,
                    layer_fmt,
                    packed.tiles.len(),
                );
                if page_idx < self.layers.blur_atlas.pages.len() {
                    self.layers.blur_atlas.pages[page_idx] = new_page;
                } else {
                    self.layers.blur_atlas.pages.push(new_page);
                }
            }
        }
        self.layers.blur_atlas.active_pages = plan.pages.len();

        self.layers.blur_atlas.layer_map.clear();
        self.layers.blur_atlas.layer_map.resize(self.layers.plan.len(), None);

        let ctx = self.descriptor_ctx(staging);
        self.layers.encode_tracker.prune_finished();
        let unsubmitted_flush = self
            .uploads
            .unsubmitted_flush
            .load(std::sync::atomic::Ordering::Acquire);
        let mut layer_sigs: Vec<Option<(u64, u64)>> = vec![None; self.layers.plan.len()];
        let mut capture_inst_scratch: Vec<Instance> = Vec::new();
        let mut nested_quad_scratch: Vec<Instance> = Vec::new();
        let mut capture_cmd_scratch: Vec<CaptureCmd> = Vec::new();
        let mut direct_scratch: Vec<BlurAtlasQuad> = Vec::new();
        let mut red_pre: Vec<BlurAtlasQuad> = Vec::new();
        let mut red_h: Vec<BlurAtlasQuad> = Vec::new();
        let mut red_v: Vec<BlurAtlasQuad> = Vec::new();
        let mut red_rec: Vec<BlurAtlasQuad> = Vec::new();
        let mut comp_scratch: Vec<Instance> = Vec::new();
        let mut active_tiles: Vec<ActiveAtlasTile> = Vec::new();

        for (page_idx, packed) in plan.pages.iter().enumerate() {
            let (sig, image_mask, fade_stops) =
                self.compute_page_sig(packed, instances, &layer_sigs);
            for tile in &packed.tiles {
                layer_sigs[tile.layer_index] = Some(sig);
            }

            let page_w = packed.size[0] as f32;
            let page_h = packed.size[1] as f32;
            let page_slab_idx = self.layers.blur_atlas.pages[page_idx]
                .capture
                .slab_slot
                .index();
            self.layers.slabs.write_projection_cached(
                page_slab_idx,
                [0.0, 0.0, page_w, page_h],
                ctx,
                &mut self.layers.descriptor_commit,
            );
            let proj_submitted =
                page_reused[page_idx] && self.layers.slabs.projection_is_submitted(page_slab_idx, ctx);

            capture_inst_scratch.clear();
            nested_quad_scratch.clear();
            capture_cmd_scratch.clear();
            direct_scratch.clear();
            red_pre.clear();
            red_h.clear();
            red_v.clear();
            red_rec.clear();
            comp_scratch.clear();
            active_tiles.clear();

            let mut cur_bind = BatchBind::Image(0);
            for (slot_idx, tile) in packed.tiles.iter().enumerate() {
                let l = self.layers.plan[tile.layer_index];
                let rect = match self.layers.planner.dispositions[tile.layer_index] {
                    Disposition::BlurAtlas { rect } => rect,
                    _ => rect_of(l.edges),
                };
                let tier = blur_tier(l.blur, tile.size);
                let full_rect = [
                    tile.atlas_pos[0] as f32,
                    tile.atlas_pos[1] as f32,
                    tile.size[0] as f32,
                    tile.size[1] as f32,
                ];
                if tier == BlurTier::Direct {
                    direct_scratch.push(make_blur_quad(full_rect, full_rect, l.blur));
                }

                let mut quad = Instance::begin_layer(
                    rect,
                    l.clip,
                    LayerSpec { opacity: l.opacity, blend: Blend::SourceOver, ..Default::default() },
                );
                quad.fade = l.fade;
                quad.radii = l.hole;
                quad.uv = full_rect;
                if tier == BlurTier::Small {
                    let (w0, border) = make_small_taps(l.blur);
                    quad.params[2] = w0;
                    quad.border = border;
                } else {
                    quad.params[2] = 0.0;
                }
                comp_scratch.push(quad);
                active_tiles.push(ActiveAtlasTile {
                    layer_index: tile.layer_index,
                    rect,
                    atlas_pos: tile.atlas_pos,
                    size: tile.size,
                    tier,
                    composite_quad: quad,
                });

                let dx = tile.atlas_pos[0] as f32 - rect[0];
                let dy = tile.atlas_pos[1] as f32 - rect[1];
                let tile_scissor = [tile.atlas_pos[0], tile.atlas_pos[1], tile.size[0], tile.size[1]];
                self.collect_tile_capture_range(
                    instances,
                    l.begin + 1..l.end,
                    dx,
                    dy,
                    packed.size,
                    tile_scissor,
                    tile_scissor,
                    &mut cur_bind,
                    &mut capture_inst_scratch,
                    &mut nested_quad_scratch,
                    &mut capture_cmd_scratch,
                );
                self.layers.blur_atlas.layer_map[tile.layer_index] =
                    Some((page_idx as u16, slot_idx as u32));
            }

            for &(tile_slot, red_pos, red_size) in &packed.reduced_tiles {
                let tile = packed.tiles[tile_slot];
                let sigma = self.layers.plan[tile.layer_index].blur;
                let full_rect = [
                    tile.atlas_pos[0] as f32,
                    tile.atlas_pos[1] as f32,
                    tile.size[0] as f32,
                    tile.size[1] as f32,
                ];
                let red_rect = [
                    red_pos[0] as f32,
                    red_pos[1] as f32,
                    red_size[0] as f32,
                    red_size[1] as f32,
                ];
                let [p, h, v, r] = make_reduced_quads(full_rect, red_rect, sigma);
                red_pre.push(p);
                red_h.push(h);
                red_v.push(v);
                red_rec.push(r);
            }

            let pool_primary_gen = self.layers.blur_pool.primary_gen();
            let pool_work_gen = self.layers.blur_pool.work_gen();
            let page = &mut self.layers.blur_atlas.pages[page_idx];
            let can_skip = page_reused[page_idx]
                && proj_submitted
                && page.rendered_sig == Some(sig)
                && page.rendered_fade_stops == fade_stops
                && page.encode_sync.is_confirmed()
                && !unsubmitted_flush
                && !ctx.device_lost
                && page.encoded_lost_gen == ctx.lost_gen
                && page.encoded_error_gen == ctx.error_gen;

            page.tiles.clear();
            page.tiles.extend_from_slice(&active_tiles);
            page.capture_cmds.clear();
            page.capture_cmds.extend_from_slice(&capture_cmd_scratch);

            if comp_scratch.len() > page.composite_quads_cap {
                let next_cap = comp_scratch.len().next_power_of_two();
                page.composite_quads = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("blur atlas composite quads"),
                    size: (next_cap * size_of::<Instance>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }).into();
                page.composite_quads_cap = next_cap;
            }
            if !comp_scratch.is_empty() {
                staging.write_buffer(&page.composite_quads, 0, bytemuck::cast_slice(&comp_scratch));
            }

            page.direct_extent = packed.direct_extent.unwrap_or([0, 0]);
            page.direct_count = direct_scratch.len() as u32;
            page.reduced_extent = packed.reduced_extent.unwrap_or([0, 0]);
            page.reduced_count = red_pre.len() as u32;

            if can_skip {
                page.skip_render = true;
                continue;
            }
            page.skip_render = false;
            page.rendered_sig = Some(sig);
            page.rendered_fade_stops = fade_stops;
            page.rendered_image_mask = image_mask;
            page.encoded_lost_gen = ctx.lost_gen;
            page.encoded_error_gen = ctx.error_gen;
            page.encode_sync.invalidate();

            if capture_inst_scratch.len() > page.capture_instances_cap {
                let next_cap = capture_inst_scratch.len().next_power_of_two();
                page.capture_instances = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("blur atlas capture instances"),
                    size: (next_cap * size_of::<Instance>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }).into();
                page.capture_instances_cap = next_cap;
            }
            if !capture_inst_scratch.is_empty() {
                staging.write_buffer(
                    &page.capture_instances,
                    0,
                    bytemuck::cast_slice(&capture_inst_scratch),
                );
            }
            if nested_quad_scratch.len() > page.nested_quads_cap {
                let next_cap = nested_quad_scratch.len().next_power_of_two();
                page.nested_quads = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("blur atlas nested quads"),
                    size: (next_cap * size_of::<Instance>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }).into();
                page.nested_quads_cap = next_cap;
            }
            if !nested_quad_scratch.is_empty() {
                staging.write_buffer(
                    &page.nested_quads,
                    0,
                    bytemuck::cast_slice(&nested_quad_scratch),
                );
            }

            if !direct_scratch.is_empty() {
                if direct_scratch.len() > page.direct_quads_cap {
                    let next_cap = direct_scratch.len().next_power_of_two();
                    page.direct_quads = device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("blur atlas direct quads"),
                        size: (next_cap * size_of::<BlurAtlasQuad>()) as u64,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }).into();
                    page.direct_quads_cap = next_cap;
                }
                staging.write_buffer(&page.direct_quads, 0, bytemuck::cast_slice(&direct_scratch));
                let dh = BlurPassUniform {
                    config: [page.direct_extent[0] as f32, page.direct_extent[1] as f32, 0.0, 0.0],
                };
                let dv = BlurPassUniform { config: [page_w, page_h, 1.0, 0.0] };
                staging.write_buffer(&page.pass_uniforms[0], 0, bytemuck::bytes_of(&dh));
                staging.write_buffer(&page.pass_uniforms[1], 0, bytemuck::bytes_of(&dv));
            }

            if !red_pre.is_empty() {
                let total_red = red_pre.len() * 4;
                if total_red > page.reduced_quads_cap {
                    let next_cap = total_red.next_power_of_two();
                    page.reduced_quads = device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("blur atlas reduced quads"),
                        size: (next_cap * size_of::<BlurAtlasQuad>()) as u64,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }).into();
                    page.reduced_quads_cap = next_cap;
                }
                let qbytes = size_of::<BlurAtlasQuad>() as u64;
                let rlen = red_pre.len() as u64;
                staging.write_buffer(&page.reduced_quads, 0, bytemuck::cast_slice(&red_pre));
                staging.write_buffer(&page.reduced_quads, rlen * qbytes, bytemuck::cast_slice(&red_h));
                staging.write_buffer(&page.reduced_quads, 2 * rlen * qbytes, bytemuck::cast_slice(&red_v));
                staging.write_buffer(&page.reduced_quads, 3 * rlen * qbytes, bytemuck::cast_slice(&red_rec));

                let rw = page.reduced_extent[0] as f32;
                let rh = page.reduced_extent[1] as f32;
                let u_pre = BlurPassUniform { config: [rw, rh, 2.0, 0.0] };
                let u_rh = BlurPassUniform { config: [rw, rh, 0.0, 0.0] };
                let u_rv = BlurPassUniform { config: [rw, rh, 1.0, 0.0] };
                let u_rec = BlurPassUniform { config: [page_w, page_h, 3.0, 0.0] };
                staging.write_buffer(&page.pass_uniforms[2], 0, bytemuck::bytes_of(&u_pre));
                staging.write_buffer(&page.pass_uniforms[3], 0, bytemuck::bytes_of(&u_rh));
                staging.write_buffer(&page.pass_uniforms[4], 0, bytemuck::bytes_of(&u_rv));
                staging.write_buffer(&page.pass_uniforms[5], 0, bytemuck::bytes_of(&u_rec));
            }

            let need_primary = page.direct_count > 0 || page.reduced_count > 0;
            let need_work = page.reduced_count > 0;
            let pipelines = self
                .layers
                .blur_atlas
                .pipelines
                .as_ref()
                .expect("prepared blur atlas pipelines");
            if need_primary {
                if page.primary_binds.is_none() || page.primary_gen != pool_primary_gen {
                    let pv = self
                        .layers
                        .blur_pool
                        .primary_view()
                        .expect("blur scratch pool primary prepared for blur atlas");
                    page.primary_binds = Some([
                        pipelines.bind_blur_input(device, "blur atlas direct v", pv, &page.pass_uniforms[1]),
                        pipelines.bind_blur_input(device, "blur atlas red h", pv, &page.pass_uniforms[3]),
                        pipelines.bind_blur_input(device, "blur atlas red rec", pv, &page.pass_uniforms[5]),
                    ]);
                    page.primary_gen = pool_primary_gen;
                }
            } else {
                page.primary_binds = None;
                page.primary_gen = 0;
            }
            if need_work {
                if page.work_bind.is_none() || page.work_gen != pool_work_gen {
                    let wv = self
                        .layers
                        .blur_pool
                        .work_view()
                        .expect("blur scratch pool work prepared for blur atlas");
                    page.work_bind = Some(pipelines.bind_blur_input(
                        device,
                        "blur atlas red v",
                        wv,
                        &page.pass_uniforms[4],
                    ));
                    page.work_gen = pool_work_gen;
                }
            } else {
                page.work_bind = None;
                page.work_gen = 0;
            }
        }
        #[cfg(any(test, feature = "test-hooks"))]
        self.layers.watch_peak();
    }

    /// Rebinds blur-atlas composite bind groups for the main pass, isolated parent `Target`s,
    /// and outer `BlurAtlas` parent capture slots.
    pub fn rebind_blur_atlas_composites(&mut self, device: &wgpu::Device) {
        if !self.layers.blur_atlas.has_active() {
            return;
        }
        let bindings = self.layers.bindings;
        let slab_gen = self.layers.slabs.generation();
        let active_pages = self.layers.blur_atlas.active_pages;
        for page_idx in 0..active_pages {
            let mut needed_parents: Vec<(u64, u32)> = Vec::new();
            let tile_count = self.layers.blur_atlas.pages[page_idx].tiles.len();
            for ti in 0..tile_count {
                let layer_idx = self.layers.blur_atlas.pages[page_idx].tiles[ti].layer_index;
                let mut cur = self.layers.plan[layer_idx].parent;
                while let Some(p) = cur {
                    if let Some((pp_idx, _)) = self.layers.blur_atlas.lookup(p) {
                        let slab_idx = self.layers.blur_atlas.pages[pp_idx]
                            .capture
                            .slab_slot
                            .index();
                        let key = (ATLAS_PARENT_ID, slab_idx);
                        if !needed_parents.contains(&key) {
                            needed_parents.push(key);
                        }
                        break;
                    }
                    if let Some(pt) = self.layers.targets.get(p).and_then(Option::as_ref) {
                        let key = (pt.identity, pt.slab_slot.index());
                        if !needed_parents.contains(&key) {
                            needed_parents.push(key);
                        }
                        break;
                    }
                    cur = self.layers.plan[p].parent;
                }
            }
            let needs_main_rebind = self.layers.blur_atlas.pages[page_idx].composite_binding != bindings;
            let needs_parent_rebind = needs_main_rebind
                || self.layers.blur_atlas.pages[page_idx].composite_slab_gen != slab_gen;
            if needs_main_rebind {
                let bg = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &self.atlas,
                    &self.layers.blur_atlas.pages[page_idx].texture,
                    &self.image_sampler,
                    None,
                );
                let page = &mut self.layers.blur_atlas.pages[page_idx];
                page.main_composite = bg;
                page.composite_binding = bindings;
            }
            if needs_parent_rebind {
                self.layers.blur_atlas.pages[page_idx].parent_composites.clear();
                self.layers.blur_atlas.pages[page_idx].composite_slab_gen = slab_gen;
            } else {
                self.layers.blur_atlas.pages[page_idx]
                    .parent_composites
                    .retain(|(k, _)| needed_parents.contains(k));
            }
            for key in needed_parents {
                if self.layers.blur_atlas.pages[page_idx]
                    .parent_composites
                    .iter()
                    .any(|(k, _)| *k == key)
                {
                    continue;
                }
                let parent_proj = self.layers.slabs.projection_binding(key.1);
                let bg = slab::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &self.atlas,
                    &self.layers.blur_atlas.pages[page_idx].texture,
                    &self.image_sampler,
                    parent_proj,
                );
                self.layers.blur_atlas.pages[page_idx]
                    .parent_composites
                    .push((key, bg));
            }
        }
    }
}
