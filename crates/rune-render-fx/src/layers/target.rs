//! Offscreen isolated-layer `Target` storage and `Renderer` extension-trait implementations.

use super::fx_ext::LayersEncodeFxExt as _;
use super::*;

/// Which `Globals` uniform buffer `Target::composite` currently binds at `@group(0) @binding(0)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositeGlobalsState {
    /// Bound to `Renderer::globals`.
    Main,
    /// Bound to `Target::composite_globals` (per-layer `ScrollFade::stops`).
    Custom,
    /// Backing buffer was replaced or dropped; `prepare_layers_inner` must rebind `composite`.
    Stale,
}

pub struct Target {
    /// Logical bucket size this 1×1 stand-in target represents while an in-place standalone
    /// `El::shader` leaves its offscreen texture undrawn.
    pub stands_for: Option<[u32; 2]>,
    pub identity: u64,
    pub composite_parent: Option<(u64, u32)>,
    pub composite_slab_gen: u64,
    pub composite_globals: Option<(rune_staging::OwnedBuffer, [u32; 8])>,
    pub composite_globals_state: CompositeGlobalsState,
    pub texture: rune_staging::OwnedTexture,
    pub view: rune_gpu::TextureView,
    pub slab_slot: slab::SlabSlot,
    pub slab_gen: u64,
    pub composite: rune_gpu::BindGroup,
    pub base: rune_gpu::BindGroup,
    /// On-demand bind groups for the image pages this target's own instances draw, indexed by page;
    /// pages not drawn by this target stay `None`.
    pub images: Vec<Option<rune_gpu::BindGroup>>,
    /// On-demand bind groups for secondary glyph atlas pages (`page - 1`) this target's own
    /// instances draw, indexed by secondary page; unused pages stay `None`.
    pub glyphs: Vec<Option<rune_gpu::BindGroup>>,
    /// Sparse `(page_index, version)` pairs for every currently `Some` slot in `images`.
    pub bound_images: Vec<(usize, u64)>,
    /// Sparse `(page_index, version)` pairs for every currently `Some` slot in `glyphs`.
    pub bound_glyphs: Vec<(usize, u64)>,
    /// Deduplicated image page indices drawn directly into this target in the current frame.
    pub needed_images: Vec<usize>,
    /// Deduplicated secondary glyph page indices drawn directly into this target in the current frame.
    pub needed_glyphs: Vec<usize>,
    /// Deduplicated image pages baked into this target's cached raster (`cache.is_some()`); `cached_image_mask` tracks pages `< 64`.
    pub cached_images: Vec<usize>,
    pub cached_image_mask: u64,
    /// Half-open texel bounds `(page, [x0, y0, x1, y1])` baked into this cached raster; empty
    /// while `cached_images` is non-empty means overflow/untracked (fall back to whole-page).
    pub cached_image_rects: Vec<(u32, [u32; 4])>,
    /// True once an image-page/rect upload invalidated this target's cached pixels; cleared on
    /// recycle/rerender, or on the single elided frame that borrows the prior texture.
    pub image_invalidated: bool,
    pub blur: Option<layer_blur::Scratch>,
    pub shader: Option<element_shader::Scratch>,
    /// The node and signature of the cached content, if this target is kept.
    pub cache: Option<(u64, u64)>,
    pub last_used: u64,
    pub content_size: [f32; 2],
    /// Target-local integer `[x0, y0, x1, y1]` where every texel is provably opaque (`alpha == 1`)
    /// and every texel outside it inside `content_size` is strictly transparent (`alpha == 0`).
    pub opaque_rect: Option<[f32; 4]>,
    /// The `Layers::bindings` generation the base bind group was made against.
    pub binding: u64,
    /// Content fingerprint of this target's last uncached render, whether `encode_layers_timed`
    /// has encoded it, its submission/loss/error epochs and image-page bitmask, and whether the
    /// current frame may reuse it without re-rendering.
    pub rendered_sig: Option<scan::LayerRenderSig>,
    pub rendered_image_mask: u64,
    pub rendered_spatial_mask: [u64; 4],
    pub encoded_lost_gen: u64,
    pub encoded_error_gen: u64,
    pub encode_sync: std::sync::Arc<encode::TargetEncodeSync>,
    pub skip_render: bool,
    pub mips_valid: std::sync::atomic::AtomicBool,
    pub child_mip_degraded: std::sync::atomic::AtomicBool,
    pub composite_mip0: Option<rune_gpu::BindGroup>,
    /// Cached render-pass mip-chain views and bind groups; `None` on Metal blit or single-mip targets.
    pub mip_chain: std::sync::Mutex<Option<rune_gpu::mipmap::MipmapChain>>,
    /// Test-only: the outline texture's height the base bind group was made against.
    #[cfg(any(test, feature = "test-hooks"))]
    pub outline_rows: u32,
}

impl Describe for Target {
    /// What the plan reads about it: its size, what it keeps and what it costs, with no handle.
    fn held(&self) -> Held {
        Held {
            size: self.stands_for.unwrap_or([self.texture.width(), self.texture.height()]),
            bytes: <Renderer as LayersFxExt>::target_bytes(self),
            cache: self.cache.filter(|_| filter::target_cache_ready(self)),
            last_used: self.last_used,
            content: self.content_size,
            mipped: self.texture.mip_level_count() > 1,
        }
    }
}

impl LayersFxExt for crate::Renderer {
    fn target_bytes(t: &Target) -> u64 {
        let bpp = u64::from(t.texture.format().block_copy_size(None).unwrap());
        let mut bytes = crate::mip_chain_bytes(t.texture.width(), t.texture.height(), t.texture.mip_level_count(), 1, bpp);
        if let Some(shader) = &t.shader {
            bytes += shader.bytes();
        }
        if t.composite_globals.is_some() {
            bytes += std::mem::size_of::<Globals>() as u64;
        }
        bytes
    }

    /// Whether layer `index` needs a target of its own to draw as asked, while planning.
    fn isolates(&self, index: usize) -> bool {
        let Some(fx) = self.layers.fx.layers_ref() else { return false };
        let l = &fx.plan[index];
        if matches!(l.inline_cutout, cutout::InlineCutout::Root(_) | cutout::InlineCutout::Child) {
            return false;
        }
        let additive_parent = l.parent.is_some_and(|p| fx.plan[p].blend == Blend::PlusLighter);
        let scopes_blend = fx.plan[index + 1..]
            .iter()
            .take_while(|c| c.begin < l.end)
            .any(|c| c.parent == Some(index) && c.planned != Planned::Hidden && !c.blend_mode.is_normal());
        l.isolated || scopes_blend || !l.blend_mode.is_normal() || spec_isolates(l.cache.is_some(), l.shader.is_some() || l.mask.is_some() || l.motion_blur.is_some() || l.scroll_fade_blur.is_some() || l.drop_shadow.is_some() || l.render_effect.is_some() || l.fade_stops.is_some(), l.opacity, l.blend, additive_parent, l.blur, l.fade, l.clip, l.turn.is_some(), l.hole)
    }

    #[inline]
    fn add_layer_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if let Some(h) = hooks::get() {
            (h.add_layer_format)(self, device, format);
        }
    }

    fn add_layer_format_impl(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.layers.fx.layers_ref().is_some_and(|fx| fx.pipelines.iter().any(|(f, _)| *f == format)) { return; }
        // On Windows DX12 WARP, route layer composites through shipped `PINNED_SLOT_LAYER`
        // (`uber.fs-k8.dxbc`) so `fragment_kind == 8.0` avoids the monolithic Windfoil uber JIT
        // register clobber. Otherwise, with the standard `"vs"` vertex entry, the layer composite
        // pipeline for `format` is identical to the renderer's own main or `extra` uber pipeline;
        // clone instead of compiling a duplicate.
        let pipeline = if let Some(pinned) = self.warp_pinned_layer_composite(
            device,
            format,
            "layer composite",
            crate::blend_state(Blend::SourceOver),
        ) {
            pinned
        } else {
            let reused = if self.vertex_entry == "vs" {
                if format == self.format {
                    Some(self.pipeline.clone())
                } else {
                    self.extra.iter().find(|(f, _)| *f == format).map(|(_, p)| p.clone())
                }
            } else {
                None
            };
            reused.unwrap_or_else(|| {
                self.cached_uber_pipeline(device, format, "vs", Blend::SourceOver)
            })
        };
        self.layers.fx.layers_or_init().pipelines.push((format, pipeline));
        hooks::ensure_shader_layer_formats(self, device, format);
        self.ensure_blend_modes_for_format(device, format);
    }

    /// Total Gaussian blur render passes encoded by the current frame's prepared layers
    /// (individual `Disposition::Render` layer blurs plus batched `BlurAtlas` H/V passes).
    fn blur_passes(&self) -> usize {
        let Some(fx) = self.layers.fx.layers_ref() else { return 0 };
        let mut passes = fx.blur_atlas.blur_passes();
        for (index, t) in fx.targets.iter().enumerate() {
            let Some(t) = t else { continue };
            if matches!(fx.planner.dispositions.get(index), Some(Disposition::Render { .. }))
                && !t.skip_render
                && let Some(blur) = t.blur.as_ref()
            {
                passes += blur.passes();
            }
        }
        passes
    }

    /// Nearest materialized offscreen parent composite key `(parent_identity, slab_slot)`,
    /// matching either an enclosing `Target` or an enclosing `BlurAtlas` tile hosting non-plain
    /// child layers.
    fn layer_parent_key(&self, mut layer: Option<usize>) -> Option<(u64, u32)> {
        let fx = self.layers.fx.layers_ref()?;
        while let Some(index) = layer {
            if let Some(t) = fx.targets.get(index).and_then(Option::as_ref) {
                return Some((t.identity, t.slab_slot.index()));
            }
            if let Some(slot) = fx.blur_atlas.tile_slab_slot_for(index) {
                return Some((blur_atlas::ATLAS_PARENT_ID, slot));
            }
            layer = fx.plan[index].parent;
        }
        None
    }

    fn layer_blend(&self, target: Option<usize>) -> Blend {
        let Some(p) = target else { return Blend::SourceOver };
        self.layers.fx.layers_ref().map_or(Blend::SourceOver, |fx| fx.plan[p].blend)
    }

    #[cfg(feature = "media")]
    fn position_layer_surfaces(&self, queue: &rune_gpu::Queue) {
        let Some(s) = &self.surfaces else { return };
        let fx = self.layers.fx.layers_ref();
        for index in 0..s.len() {
            let before = s.before_instance(index);
            let layer = fx.and_then(|fx| fx.plan.iter().rposition(|l| before > l.begin && before <= l.end));
            let bounds = self.layer_target(layer).map_or(
                [0.0, 0.0, self.layers.viewport.0 as f32, self.layers.viewport.1 as f32],
                |p| fx.and_then(|fx| fx.planner.dispositions.get(p)).map_or([0.0; 4], |d| d.rect()));
            // prepare_surfaces may precede prepare on the first frame.
            if bounds[2] > 0.0 && bounds[3] > 0.0 { s.target(queue, index, bounds); }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersFxExt {
    fn target_bytes(p0: &Target) -> u64;
    fn isolates(&self, p0: usize) -> bool;
    fn add_layer_format(&mut self, p0: &rune_gpu::Device, p1: rune_gpu::TextureFormat);
    fn add_layer_format_impl(&mut self, p0: &rune_gpu::Device, p1: rune_gpu::TextureFormat);
    fn blur_passes(&self) -> usize;
    fn layer_parent_key(&self, p0: Option<usize>) -> Option<(u64, u32)>;
    fn layer_blend(&self, p0: Option<usize>) -> Blend;
    #[cfg(feature = "media")]
    fn position_layer_surfaces(&self, p0: &rune_gpu::Queue);
}

impl LayersPrivFxExt for crate::Renderer {
    /// A target of `size`, backed by a slot in the shared projection and quad buffer slabs.
    fn make_target(&mut self, device: &rune_gpu::Device, size: [u32; 2]) -> Target {
        self.make_target_with_mips(device, size, false)
    }

    fn make_target_with_mips(&mut self, device: &rune_gpu::Device, size: [u32; 2], mips: bool) -> Target {
        let (width, height) = (size[0], size[1]);
        let mip_level_count = if mips { crate::layer_mip_level_count(width, height) } else { 1 };
        let texture = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("isolated group"), size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count, sample_count: 1, dimension: rune_gpu::TextureDimension::D2,
            format: self.layer_format(), usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        }));
        let view = if mip_level_count > 1 {
            texture.create_view(&rune_gpu::TextureViewDescriptor { base_mip_level: 0, mip_level_count: Some(1), ..Default::default() })
        } else {
            texture.create_view(&Default::default())
        };
        let fx = self.layers.fx.layers_or_init();
        if mip_level_count > 1 && fx.mip_sampler.is_none() { fx.mip_sampler = Some(filter::create_mip_sampler(device)); }
        let slab_slot = fx.slabs.alloc_slot(device);
        let slab_gen = fx.slabs.generation();
        let proj_binding = fx.slabs.projection_binding(slab_slot.index());
        let base = bindings::base_bind_group(device, &self.bind_layout, &self.globals, &self.spatial_buf, self.uber.outlines(), &self.atlas, &self.stand_in, &self.image_sampler, proj_binding);
        let (composite, composite_mip0) = filter::composite_bind_groups(device, &self.bind_layout, &self.globals, &self.spatial_buf, self.uber.outlines(), &self.atlas, &texture, &self.image_sampler, fx.mip_sampler.as_ref(), None);
        fx.allocations += 1;
        let identity = fx.allocations;
        crate::build_obs::emit_layer_target_allocated(size, texture.format(), false);
        Target { stands_for: None, texture, view, slab_slot, slab_gen,
            identity, composite_parent: None, composite_slab_gen: slab_gen,
            composite_globals: None, composite_globals_state: CompositeGlobalsState::Main,
            base, composite, images: Vec::new(), glyphs: Vec::new(),
            bound_images: Vec::new(), bound_glyphs: Vec::new(), needed_images: Vec::new(), needed_glyphs: Vec::new(), cached_images: Vec::new(), cached_image_mask: 0, cached_image_rects: Vec::new(), image_invalidated: false,
            blur: None, shader: None,
            cache: None, last_used: 0, content_size: [0.0; 2], opaque_rect: None, binding: self.layers.bindings,
            rendered_sig: None, rendered_image_mask: 0, rendered_spatial_mask: [0; 4], encoded_lost_gen: 0, encoded_error_gen: 0,
            encode_sync: std::sync::Arc::new(encode::TargetEncodeSync::default()), skip_render: false, mips_valid: std::sync::atomic::AtomicBool::new(false), child_mip_degraded: std::sync::atomic::AtomicBool::new(false), composite_mip0, mip_chain: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "test-hooks"))]
            outline_rows: self.uber.outlines().map_or(0, rune_gpu::Texture::height) }
    }

    fn layer_target(&self, mut layer: Option<usize>) -> Option<usize> {
        let fx = self.layers.fx.layers_ref()?;
        while let Some(index) = layer {
            if fx.targets[index].is_some() { return Some(index); }
            layer = fx.plan[index].parent;
        }
        None
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersPrivFxExt {
    fn make_target(&mut self, p0: &rune_gpu::Device, p1: [u32; 2]) -> Target;
    fn make_target_with_mips(&mut self, p0: &rune_gpu::Device, p1: [u32; 2], p2: bool) -> Target;
    fn layer_target(&self, p0: Option<usize>) -> Option<usize>;
}
