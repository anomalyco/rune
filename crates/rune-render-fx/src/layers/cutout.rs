//! Inline fast path for leaf `El::cutout_circle` / `El::cutout_circles` scopes.
//!
//! When a cutout layer (or up to [`MAX_INLINE_CUTOUT_HOLES`] nested cutout layers) wraps a single
//! leaf `Kind::Rect` or `Kind::Image` with no children, no native surfaces, and no other layer
//! effects, this module evaluates the cutout(s) and outer layer clip directly in the enclosing
//! render pass via a lazy dedicated WGSL pipeline. That eliminates per-avatar offscreen targets,
//! render passes, slab slots, and `Feature::Isolation` pipeline compilation while leaving
//! `shader.wgsl` and all precompiled `.metallib` / `.dxbc` blobs untouched.

mod pipelines;
mod wgsl;

use std::mem::{offset_of, size_of};

#[cfg(test)]
use bytemuck::Zeroable;

use super::*;
pub use pipelines::{InlineCutoutPipelines, bind_entries};
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub use pipelines::cutout_abi_hash;
pub(crate) use pipelines::compile_wgsl_now;

/// Maximum nested circular cutouts folded into one inline leaf draw.
pub const MAX_INLINE_CUTOUT_HOLES: usize = 4;

/// Role of a planned [`Layer`] in the inline leaf cutout fast path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InlineCutout {
    /// Not handled inline; falls back to normal layer planning.
    #[default]
    None,
    /// Outermost eligible cutout layer owning `Layers::inline_cutouts[slot]`.
    Root(u32),
    /// Inner nested cutout layer absorbed into its ancestor `Root`.
    Child,
    /// A `BlendMode::DstOut` group of plain shapes drawn straight into its parent's target.
    Erase,
}

/// One resolved inline leaf cutout draw prepared during `prepare_layers_inner`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineCutoutDraw {
    /// Index of the opening outermost `Kind::Layer` marker in the frame's `Instance` stream.
    pub layer_instance: u32,
    /// Index of the single leaf `Kind::Rect` or `Kind::Image` instance to draw.
    pub leaf_instance: u32,
    /// Whether `leaf_instance` is `Kind::Image` (`false` for `Kind::Rect`).
    pub leaf_is_image: bool,
    /// Image atlas page index when `leaf_is_image` is `true`, else `0`.
    pub image_page: u32,
    /// Outer cutout layer clip `[x0, y0, x1, y1]` in window device pixels.
    pub layer_clip: [f32; 4],
    /// Outer cutout layer packed fade/rounded-clip words.
    pub layer_fade: [u32; 4],
    /// Number of active circular holes (`1..=MAX_INLINE_CUTOUT_HOLES`).
    pub hole_count: u8,
    /// Circular cutout holes `[cx, cy, r_in, r_out]` in window device pixels.
    pub holes: [[f32; 4]; MAX_INLINE_CUTOUT_HOLES],
}

impl InlineCutoutDraw {
    /// Packs this inline cutout into its 112-byte GPU uniform block.
    #[inline]
    pub fn to_uniforms(&self) -> InlineCutoutUniforms {
        InlineCutoutUniforms {
            layer_clip: self.layer_clip,
            layer_fade: self.layer_fade,
            hole_meta: [u32::from(self.hole_count), 0, 0, 0],
            holes: self.holes,
        }
    }
}

/// GPU uniform block matching `InlineCutoutUniforms` in `wgsl::WGSL`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct InlineCutoutUniforms {
    pub layer_clip: [f32; 4],
    pub layer_fade: [u32; 4],
    pub hole_meta: [u32; 4],
    pub holes: [[f32; 4]; MAX_INLINE_CUTOUT_HOLES],
}

const _: () = {
    assert!(size_of::<InlineCutoutUniforms>() == 112);
    assert!(offset_of!(InlineCutoutUniforms, layer_clip) == 0);
    assert!(offset_of!(InlineCutoutUniforms, layer_fade) == 16);
    assert!(offset_of!(InlineCutoutUniforms, hole_meta) == 32);
    assert!(offset_of!(InlineCutoutUniforms, holes) == 48);
};
crate::pod::impl_pod_zeroable!(InlineCutoutUniforms {
    layer_clip: [f32; 4], layer_fade: [u32; 4], hole_meta: [u32; 4], holes: [[f32; 4]; MAX_INLINE_CUTOUT_HOLES],
});

/// Full WGSL source (`clip.wgsl` + inline cutout leaf shader).
pub fn source() -> String {
    crate::fx_wgsl::clip_with(wgsl::WGSL)
}

#[inline]
fn layer_is_plain_cutout(l: &Layer) -> bool {
    l.planned == Planned::Inline
        && l.hole[3] > 0.0
        && l.hole.iter().all(|v| v.is_finite())
        && l.cache.is_none()
        && l.shader.is_none()
        && l.mask.is_none()
        && l.motion_blur.is_none()
        && l.scroll_fade_blur.is_none()
        && l.drop_shadow.is_none()
        && l.render_effect.is_none()
        && l.fade_stops.is_none()
        && l.opacity == 1.0
        && l.blend == Blend::SourceOver
        && l.blend_mode.is_normal()
        && !l.isolated
        && l.filter.is_linear()
        && !l.mips
        && l.blur == 0.0
        && l.turn.is_none()
}

#[inline]
fn is_plain_erase_kind(kind: Option<Kind>) -> bool {
    matches!(
        kind,
        Some(
            Kind::Rect
                | Kind::Shadow
                | Kind::Inset
                | Kind::Gradient
                | Kind::Segment
                | Kind::Triangle
                | Kind::Dashed
                | Kind::Radial
        )
    )
}

/// Whether `l` is a plain `BlendMode::DstOut` group of textureless shapes that can erase its
/// parent's offscreen target directly without allocating a target or pass of its own.
///
/// With `opacity == 1.0` and `SourceOver` children, sequential `DstOut` matches isolated `DstOut`
/// because `1 - (a + b * (1 - a)) == (1 - a) * (1 - b)`.
fn layer_only_erases(l: &Layer, instances: &[Instance], has_surface: bool) -> bool {
    if l.inline_cutout != InlineCutout::None
        || l.blend_mode != BlendMode::DstOut
        || l.planned != Planned::Inline
        || l.parent.is_none()
        || l.hole[3] != 0.0
        || l.cache.is_some()
        || l.shader.is_some()
        || l.mask.is_some()
        || l.motion_blur.is_some()
        || l.scroll_fade_blur.is_some()
        || l.drop_shadow.is_some()
        || l.render_effect.is_some()
        || l.fade_stops.is_some()
        || l.opacity != 1.0
        || l.blend != Blend::SourceOver
        || l.isolated
        || !l.filter.is_linear()
        || l.mips
        || l.blur != 0.0
        || l.turn.is_some()
        || l.fade != [0; 4]
        || !is_scissor_clip(l.clip, l.fade)
        || has_surface
    {
        return false;
    }
    let begin = l.begin as usize;
    let end = l.end as usize;
    let Some(start) = begin.checked_add(1) else {
        return false;
    };
    if !instances.get(begin).is_some_and(|open| open.spatial_id() == 0) {
        return false;
    }
    instances
        .get(start..end)
        .is_some_and(|inside| !inside.is_empty() && inside.iter().all(|i| is_plain_erase_kind(i.kind())))
}

/// Identifies cutout scopes wrapping a single leaf `Kind::Rect` or `Kind::Image` (up to
/// [`MAX_INLINE_CUTOUT_HOLES`] nested circular holes) and marks them for inline rendering.
pub fn detect_inline_cutouts(
    plan: &mut [Layer],
    instances: &[Instance],
    surface_positions: &[u32],
    out: &mut Vec<InlineCutoutDraw>,
) {
    out.clear();
    let len = plan.len();
    for index in 0..len {
        if plan[index].inline_cutout != InlineCutout::None || !layer_is_plain_cutout(&plan[index]) {
            continue;
        }
        if plan[index].parent.is_some_and(|p| plan[p].blend == Blend::PlusLighter) {
            continue;
        }
        let outer_begin = plan[index].begin;
        let outer_end = plan[index].end;
        if outer_end <= outer_begin + 1 {
            continue;
        }
        if !surface_positions.is_empty() {
            let pos = surface_positions.partition_point(|&b| b <= outer_begin);
            if surface_positions.get(pos).is_some_and(|&b| b <= outer_end) {
                continue;
            }
        }
        let mut holes = [[0.0f32; 4]; MAX_INLINE_CUTOUT_HOLES];
        let mut hole_count = 0usize;
        let mut cur = index;
        let mut matched_leaf: Option<(u32, bool, u32)> = None;
        loop {
            holes[hole_count] = plan[cur].hole;
            hole_count += 1;
            let cur_begin = plan[cur].begin;
            let cur_end = plan[cur].end;
            if cur_end == cur_begin + 2 {
                let leaf_idx = cur_begin + 1;
                if let Some(leaf) = instances.get(leaf_idx as usize) {
                    match leaf.kind() {
                        Some(Kind::Rect) => matched_leaf = Some((leaf_idx, false, 0)),
                        Some(Kind::Image) => {
                            let page = leaf.params[0].max(0.0) as u32;
                            matched_leaf = Some((leaf_idx, true, page));
                        }
                        _ => {}
                    }
                }
                break;
            }
            if hole_count >= MAX_INLINE_CUTOUT_HOLES {
                break;
            }
            let next = cur + 1;
            if next >= len {
                break;
            }
            let nl = &plan[next];
            if nl.parent == Some(cur)
                && nl.begin == cur_begin + 1
                && nl.end == cur_end - 1
                && nl.clip == NO_CLIP
                && nl.fade == [0; 4]
                && layer_is_plain_cutout(nl)
            {
                cur = next;
                continue;
            }
            break;
        }
        if let Some((leaf_instance, leaf_is_image, image_page)) = matched_leaf {
            let slot = out.len() as u32;
            out.push(InlineCutoutDraw {
                layer_instance: outer_begin,
                leaf_instance,
                leaf_is_image,
                image_page,
                layer_clip: plan[index].clip,
                layer_fade: plan[index].fade,
                hole_count: hole_count as u8,
                holes,
            });
            plan[index].inline_cutout = InlineCutout::Root(slot);
            for child in (index + 1)..=cur {
                plan[child].inline_cutout = InlineCutout::Child;
            }
        }
    }
}

impl LayersCutoutFxExt for crate::Renderer {
    /// Marks eligible `BlendMode::DstOut` plain-shape groups (`InlineCutout::Erase`) after layer
    /// feature checks have confirmed isolation and compiled the fixed-function blend pipelines.
    fn detect_inline_erases(&mut self, device: &rune_gpu::Device, instances: &[Instance]) {
        // `blend_pipelines` is built from the full uber shader with `"vs"`, except on Windows DX12
        // WARP where `PINNED_SLOT_LAYER` only draws `Kind::Layer`.
        if matches!(self.uber, variant::Uber::FlatCore)
            || self.vertex_entry != "vs"
            || self.uses_warp_pinned_layer_composite(device, self.layer_format())
        {
            return;
        }
        #[cfg(feature = "media")]
        let surfaces = self.surfaces.as_ref();
        let Some(fx) = self.layers.fx.layers_mut() else {
            return;
        };
        for l in &mut fx.plan {
            if l.blend_mode != BlendMode::DstOut || l.inline_cutout != InlineCutout::None {
                continue;
            }
            #[cfg(feature = "media")]
            let has_surface = surfaces.is_some_and(|s| {
                (0..s.len()).any(|i| {
                    let b = s.before_instance(i);
                    b > l.begin && b <= l.end
                })
            });
            #[cfg(not(feature = "media"))]
            let has_surface = false;
            if layer_only_erases(l, instances, has_surface) {
                l.inline_cutout = InlineCutout::Erase;
            }
        }
    }

    /// Marks eligible leaf cutout layers in `self.layers.plan` before isolation feature checks.
    fn detect_inline_cutouts(&mut self, instances: &[Instance]) {
        let Some(fx) = self.layers.fx.layers_mut() else {
            return;
        };
        let has_candidate = fx.plan.iter().any(|l| {
            l.inline_cutout == InlineCutout::None
                && layer_is_plain_cutout(l)
                && l.end > l.begin.saturating_add(1)
        });
        if !has_candidate {
            fx.inline_cutouts.clear();
            #[cfg(feature = "media")]
            if self.surfaces.as_ref().is_none_or(|s| s.is_empty())
                && let Some(c) = fx.cutout.as_mut()
            {
                drop_shadow::clear_media_before(&mut c.media_before);
            }
            return;
        }
        #[cfg(feature = "media")]
        {
            let mut fallback = Vec::new();
            let buf = match fx.cutout.as_mut() {
                Some(c) => &mut c.media_before,
                None => &mut fallback,
            };
            match &self.surfaces {
                Some(s) if !s.is_empty() => {
                    drop_shadow::collect_sorted_surface_befores(s.len(), |i| s.before_instance(i), buf);
                }
                _ => drop_shadow::clear_media_before(buf),
            }
            detect_inline_cutouts(&mut fx.plan, instances, buf.as_slice(), &mut fx.inline_cutouts);
        }
        #[cfg(not(feature = "media"))]
        detect_inline_cutouts(&mut fx.plan, instances, &[], &mut fx.inline_cutouts);
    }

    /// Ensures the lazy inline cutout pipeline exists for every active target format when this
    /// frame contains at least one inline leaf cutout.
    fn ensure_inline_cutout_pipelines(&mut self, device: &rune_gpu::Device) {
        if self.layers.fx.layers_ref().is_none_or(|fx| fx.inline_cutouts.is_empty()) {
            return;
        }
        let main_fmt = self.format;
        let layer_fmt = self.layer_format();
        let cache = self
            .layers
            .fx
            .layers_or_init()
            .cutout
            .get_or_insert_with(|| InlineCutoutPipelines::new_with_key(device, &self.bind_layout, Some(self.uber_key)));
        cache.ensure(device, main_fmt);
        cache.ensure(device, layer_fmt);
        for fmt in self
            .layers
            .explicit_formats
            .iter()
            .copied()
            .chain(self.extra.iter().map(|&(f, _)| f))
        {
            cache.ensure(device, fmt);
        }
    }

    /// Uploads uniform blocks for this frame's inline leaf cutouts.
    fn upload_inline_cutouts(&mut self, device: &rune_gpu::Device, staging: &rune_staging::Staging) {
        if self.layers.fx.layers_ref().is_some_and(|fx| fx.cutout.is_some() && !fx.inline_cutouts.is_empty()) {
            let in_flight = self.uploads.unsubmitted_flush.load(std::sync::atomic::Ordering::Acquire)
                || self.uploads.outstanding_encoders.load(std::sync::atomic::Ordering::Acquire) > 0;
            let ctx = self.descriptor_ctx(staging);
            let core = &mut self.layers;
            if let Some(layers) = core.fx.layers_mut()
                && let Some(cache) = layers.cutout.as_mut()
            {
                cache.upload_with_shrink(
                    device,
                    staging,
                    &layers.inline_cutouts,
                    ctx,
                    &mut core.descriptor_commit,
                    !in_flight,
                );
            }
        }
    }

    /// Draws an inline leaf cutout directly into `pass` using the existing frame instance buffer.
    fn draw_inline_cutout(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        slot: u32,
        target: Option<usize>,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else {
            debug_assert!(false, "prepared inline cutout pipeline cache");
            return;
        };
        let Some(cache) = fx.cutout.as_ref() else {
            debug_assert!(false, "prepared inline cutout pipeline cache");
            return;
        };
        let Some(pipeline) = cache.get(format) else {
            debug_assert!(false, "prepared inline cutout pipeline for format");
            return;
        };
        let Some(draw) = fx.inline_cutouts.get(slot as usize) else {
            debug_assert!(false, "valid inline cutout slot");
            return;
        };
        let bind = match (draw.leaf_is_image, target) {
            (true, Some(index)) => {
                let t = fx.targets[index].as_ref().unwrap();
                t.images
                    .get(draw.image_page as usize)
                    .and_then(Option::as_ref)
                    .unwrap_or(&t.base)
            }
            (true, None) => self
                .images
                .get(draw.image_page as usize)
                .and_then(Option::as_ref)
                .map_or(&self.bind_group, |(_, b)| b),
            (false, Some(index)) => &fx.targets[index].as_ref().unwrap().base,
            (false, None) => &self.bind_group,
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.set_bind_group(1, &cache.bind_group, &[cache.dynamic_offset(slot as usize)]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        pass.draw(0..4, draw.leaf_instance..draw.leaf_instance + 1);
    }

    /// Draws an inline leaf cutout inside a scroll-fade-blur strip render pass.
    fn draw_inline_cutout_strip(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        slot: u32,
        target: &Target,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else {
            return;
        };
        let Some(cache) = fx.cutout.as_ref() else {
            return;
        };
        let Some(pipeline) = cache.get(format) else {
            return;
        };
        let Some(draw) = fx.inline_cutouts.get(slot as usize) else {
            return;
        };
        let bind = if draw.leaf_is_image {
            target
                .images
                .get(draw.image_page as usize)
                .and_then(Option::as_ref)
                .unwrap_or(&target.base)
        } else {
            &target.base
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.set_bind_group(1, &cache.bind_group, &[cache.dynamic_offset(slot as usize)]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        pass.draw(0..4, draw.leaf_instance..draw.leaf_instance + 1);
    }

    /// Draws an inline leaf cutout inside a blur-atlas Pass 0 capture using the hosting tile's
    /// `TileCaptureSlot` projection.
    fn draw_inline_cutout_into_atlas(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        slot: u32,
        tile: &super::blur_atlas::TileCaptureSlot,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else {
            return;
        };
        let Some(cache) = fx.cutout.as_ref() else {
            return;
        };
        let Some(pipeline) = cache.get(format) else {
            return;
        };
        let Some(draw) = fx.inline_cutouts.get(slot as usize) else {
            return;
        };
        let bind = if draw.leaf_is_image {
            tile.images
                .get(draw.image_page as usize)
                .and_then(Option::as_ref)
                .unwrap_or(&tile.base)
        } else {
            &tile.base
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.set_bind_group(1, &cache.bind_group, &[cache.dynamic_offset(slot as usize)]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        self.frame_draw_counters.add_draws(1);
        pass.draw(0..4, draw.leaf_instance..draw.leaf_instance + 1);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersCutoutFxExt {
    fn detect_inline_erases(&mut self, p0: &rune_gpu::Device, p1: &[Instance]);
    fn detect_inline_cutouts(&mut self, p0: &[Instance]);
    fn ensure_inline_cutout_pipelines(&mut self, p0: &rune_gpu::Device);
    fn upload_inline_cutouts(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging);
    fn draw_inline_cutout(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: u32, p3: Option<usize>);
    fn draw_inline_cutout_strip(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: u32, p3: &Target);
    fn draw_inline_cutout_into_atlas(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: u32, p3: &super::blur_atlas::TileCaptureSlot);
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{KIND_IMAGE, KIND_LAYER, KIND_RECT};

    fn make_layer(begin: u32, end: u32, parent: Option<usize>, hole: [f32; 4]) -> Layer {
        Layer {
            begin,
            end,
            parent,
            edges: [0.0, 0.0, 24.0, 24.0],
            vis: [0.0, 0.0, 24.0, 24.0],
            clip: NO_CLIP,
            limit: NO_CLIP,
            fade: [0; 4],
            opacity: 1.0,
            blend: Blend::SourceOver,
            blend_mode: BlendMode::Normal,
            isolated: false, filter: crate::LayerFilter::Linear, mips: false,
            blur: 0.0,
            blur_atlas: false,
            shader: None,
            mask: None,
            motion_blur: None,
            motion_blur_reach: [0.0; 2],
            scroll_fade_blur: None,
            drop_shadow: None,
            drop_shadow_reach: [0.0; 4],
            render_effect: None,
            render_effect_reach: [0.0; 4],
            fade_stops: None,
            support: 0.0,
            cache: None,
            cached_hit: false,
            planned: Planned::Inline,
            turn: None,
            free: false,
            hw_bilinear: false,
            frame: [0.0, 0.0, 24.0, 24.0],
            hole,
            inline_cutout: InlineCutout::None, dither: Default::default(),
        }
    }

    fn leaf_rect() -> Instance {
        Instance {
            rect: [0.0, 0.0, 24.0, 24.0],
            radii: [12.0; 4],
            fill: [1.0, 0.0, 0.0, 1.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
    }

    fn leaf_image(page: f32) -> Instance {
        Instance {
            rect: [0.0, 0.0, 24.0, 24.0],
            radii: [12.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            params: [page, KIND_IMAGE, 1.0, 0.0],
            uv: [0.0, 0.0, 24.0, 24.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
    }

    fn layer_open(hole: [f32; 4]) -> Instance {
        Instance {
            rect: [0.0, 0.0, 24.0, 24.0],
            radii: hole,
            fill: [0.0, 0.0, 0.0, 1.0],
            params: [0.0, KIND_LAYER, 0.0, 0.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
    }

    #[derive(Clone, Copy)]
    struct DummyTarget(Held);
    impl Describe for DummyTarget {
        fn held(&self) -> Held {
            self.0
        }
    }

    #[test]
    fn single_leaf_rect_and_nested_image_cutouts_promote_inline() {
        let h0 = [20.0, 20.0, 4.0, 5.0];
        let h1 = [4.0, 4.0, 3.0, 4.0];
        let instances = [
            layer_open(h0),
            leaf_rect(),
            Instance::end_layer(),
            layer_open(h0),
            layer_open(h1),
            leaf_image(2.0),
            Instance::end_layer(),
            Instance::end_layer(),
        ];
        let mut plan = vec![
            make_layer(0, 2, None, h0),
            make_layer(3, 7, None, h0),
            make_layer(4, 6, Some(1), h1),
        ];
        let mut draws = Vec::new();
        detect_inline_cutouts(&mut plan, &instances, &[], &mut draws);
        assert_eq!(draws.len(), 2);
        assert_eq!(plan[0].inline_cutout, InlineCutout::Root(0));
        assert_eq!(plan[1].inline_cutout, InlineCutout::Root(1));
        assert_eq!(plan[2].inline_cutout, InlineCutout::Child);
        assert_eq!((draws[0].leaf_instance, draws[0].leaf_is_image, draws[0].hole_count), (1, false, 1));
        assert_eq!((draws[1].leaf_instance, draws[1].leaf_is_image, draws[1].image_page, draws[1].hole_count), (5, true, 2, 2));

        // Planner::decide routes inline cutouts without requiring isolation or allocating targets.
        let slots: [Option<DummyTarget>; 3] = [None, None, None];
        let pools = Pools { slots: &slots, retained: &[], spare: &[], bpp: 4 };
        let mut planner = Planner::default();
        planner.decide(&plan, &pools, 64 * 1024, false, 2048, 4096);
        assert_eq!(
            planner.dispositions,
            vec![Disposition::InlineCutout(0), Disposition::InlineCutout(1), Disposition::Skip]
        );
        assert!(planner.moves.is_empty());
    }

    #[test]
    fn multi_primitive_surfaces_and_excess_holes_fall_back_to_isolation() {
        let h = [12.0, 12.0, 4.0, 5.0];
        // Container with two primitives (e.g. parent + child): must stay isolated.
        let multi = [layer_open(h), leaf_rect(), leaf_rect(), Instance::end_layer()];
        let mut plan = vec![make_layer(0, 3, None, h)];
        let mut draws = Vec::new();
        detect_inline_cutouts(&mut plan, &multi, &[], &mut draws);
        assert!(draws.is_empty());
        assert_eq!(plan[0].inline_cutout, InlineCutout::None);

        // Single leaf with native surface inside scope: must stay isolated.
        let single = [layer_open(h), leaf_rect(), Instance::end_layer()];
        let mut plan_surf = vec![make_layer(0, 2, None, h)];
        detect_inline_cutouts(&mut plan_surf, &single, &[1], &mut draws);
        assert!(draws.is_empty());
        assert_eq!(plan_surf[0].inline_cutout, InlineCutout::None);

        // Single leaf with opacity < 1.0 or blur > 0.0: must stay isolated.
        let mut plan_blur = vec![make_layer(0, 2, None, h)];
        plan_blur[0].blur = 2.0;
        detect_inline_cutouts(&mut plan_blur, &single, &[], &mut draws);
        assert!(draws.is_empty());

        // Five nested cutout holes (> MAX_INLINE_CUTOUT_HOLES): outer falls back to isolation.
        let mut five = Vec::new();
        for _ in 0..5 {
            five.push(layer_open(h));
        }
        five.push(leaf_rect());
        for _ in 0..5 {
            five.push(Instance::end_layer());
        }
        let mut plan_five = vec![
            make_layer(0, 10, None, h),
            make_layer(1, 9, Some(0), h),
            make_layer(2, 8, Some(1), h),
            make_layer(3, 7, Some(2), h),
            make_layer(4, 6, Some(3), h),
        ];
        detect_inline_cutouts(&mut plan_five, &five, &[], &mut draws);
        assert_eq!(plan_five[0].inline_cutout, InlineCutout::None);
        // Inner 4 holes can still fold inline inside the isolated outermost layer.
        assert_eq!(plan_five[1].inline_cutout, InlineCutout::Root(0));
    }

    #[test]
    fn inline_erase_accepts_only_plain_dst_out_shape_groups() {
        let mut erase = make_layer(1, 4, Some(0), [0.0; 4]);
        erase.blend_mode = BlendMode::DstOut;
        let open = layer_open([0.0; 4]);
        let list = [open, open, leaf_rect(), leaf_rect(), Instance::end_layer()];
        assert!(layer_only_erases(&erase, &list, false));

        // Integer-aligned square clip is an exact hardware scissor.
        let clipped = Layer { clip: [2.0, 4.0, 20.0, 22.0], ..erase };
        assert!(layer_only_erases(&clipped, &list, false));

        // Textured children, glyphs, nested layers, native surfaces, empty scopes, and root scopes stay isolated.
        assert!(!layer_only_erases(&erase, &[open, open, leaf_rect(), leaf_image(0.0), Instance::end_layer()], false));
        let glyph = Instance { params: [0.0, Kind::Glyph.as_f32(), 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
        assert!(!layer_only_erases(&erase, &[open, open, leaf_rect(), glyph, Instance::end_layer()], false));
        assert!(!layer_only_erases(&erase, &[open, open, open, leaf_rect(), Instance::end_layer()], false));
        assert!(!layer_only_erases(&erase, &list, true));
        assert!(!layer_only_erases(&Layer { end: 2, ..erase }, &list, false));
        assert!(!layer_only_erases(&Layer { parent: None, ..erase }, &list, false));

        // Opening marker attached to a spatial node stays isolated.
        let spatial_list = [open, open.with_spatial_id(1), leaf_rect(), leaf_rect(), Instance::end_layer()];
        assert!(!layer_only_erases(&erase, &spatial_list, false));

        // Any composite attribute beyond plain unit-opacity DstOut stays isolated.
        for rejected in [
            Layer { blend_mode: BlendMode::Normal, ..erase },
            Layer { blend_mode: BlendMode::DstIn, ..erase },
            Layer { blend: Blend::PlusLighter, ..erase },
            Layer { opacity: 0.5, ..erase },
            Layer { blur: 2.0, ..erase },
            Layer { fade: [1, 0, 0, 0], ..erase },
            Layer { fade: [0, 0, 0, 1], ..erase },
            Layer { hole: [12.0, 12.0, 4.0, 6.0], ..erase },
            Layer { isolated: true, ..erase },
            Layer { filter: LayerFilter::Nearest, ..erase },
            Layer { mips: true, ..erase },
            Layer { clip: [0.5, 0.0, 10.0, 10.0], ..erase },
            Layer { planned: Planned::Hidden, ..erase },
            Layer { cache: Some((1, 2)), ..erase },
            Layer { shader: Some(0), ..erase },
            Layer { mask: Some(0), ..erase },
        ] {
            assert!(!layer_only_erases(&rejected, &list, false), "must reject {rejected:?}");
        }

        // Planner promotes InlineCutout::Erase only when its direct parent is Disposition::Render.
        let mut parent = make_layer(0, 5, None, [0.0; 4]);
        parent.opacity = 0.5;
        let mut child = erase;
        child.inline_cutout = InlineCutout::Erase;
        let slots: [Option<DummyTarget>; 2] = [None, None];
        let pools = Pools { slots: &slots, retained: &[], spare: &[], bpp: 4 };
        let mut planner = Planner::default();
        planner.decide(&[parent, child], &pools, 64 << 20, true, 4096, 8192);
        assert!(matches!(planner.dispositions[0], Disposition::Render { .. }));
        assert_eq!(planner.dispositions[1], Disposition::InlineErase);

        // When isolation is off (breaker), both fall back to Inline.
        planner.decide(&[parent, child], &pools, 64 << 20, false, 4096, 8192);
        assert_eq!(planner.dispositions, vec![Disposition::Inline, Disposition::Inline]);
    }
}