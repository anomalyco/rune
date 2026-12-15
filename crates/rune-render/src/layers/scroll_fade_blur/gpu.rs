//! GPU target lifecycle, progressive strip encoding, and composite drawing for
//! `ScrollFade::blur`.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use super::super::descriptor::{DescriptorSlot, QUAD_BYTES, SCROLL_FADE_BLUR_UNIFORM_BYTES};
use super::super::plan::{Disposition, Planned, bucket_of};
use super::super::{Target, slab};
use super::{
    ScrollFadeBlurPipelines, ScrollFadeBlurUniforms,
    ScrollFadeExemptRange, StripGeometry, StripLayout,
};
use crate::{BlendMode, Instance, Kind, LayerSpec, Renderer};

/// Content fingerprint of one active blurred strip's captured source + Pass 1 blur output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StripRenderSig {
    cap_rect: [u32; 4],
    tmp_rect: [u32; 4],
    edge_dir: [u32; 4],
    curve: [u32; 2],
    format: rune_gpu::TextureFormat,
    srgb_blend: bool,
    fade_stops: [u32; 2],
    bindings: u64,
    atlas_gen: u64,
    image_gen: u64,
    exempt_hash: u64,
    len: u32,
    hash: (u64, u64),
}

/// GPU textures, uniform buffers, and bind groups for one active blurred strip.
pub struct StripTarget {
    pub src: Target,
    pub tmp: rune_staging::OwnedTexture,
    pub tmp_view: rune_gpu::TextureView,
    pass1_uniform: rune_staging::OwnedBuffer,
    pub pass1_bind: rune_gpu::BindGroup,
    pass2_uniform: rune_staging::OwnedBuffer,
    pub pass2_bind: rune_gpu::BindGroup,
    pub composite: rune_gpu::BindGroup,
    composite_parent: Option<(u64, u32)>,
    composite_slab_gen: u64,
    pub quad: rune_staging::OwnedBuffer,
    pass1_cache: DescriptorSlot<SCROLL_FADE_BLUR_UNIFORM_BYTES>,
    pass2_cache: DescriptorSlot<SCROLL_FADE_BLUR_UNIFORM_BYTES>,
    quad_cache: DescriptorSlot<QUAD_BYTES>,
    pub geom: StripGeometry,
    /// Cached composite bind groups for isolated child layers overlapping this strip (`src` slab slot).
    /// Entries track `(child_idx, target_identity, used_custom_globals, bind_group)`.
    pub child_composites: Vec<(usize, u64, bool, rune_gpu::BindGroup)>,
    child_composites_slab_gen: u64,
    rendered_sig: Option<StripRenderSig>,
    pub encoded: AtomicBool,
    pub skip_render: bool,
}

impl StripTarget {
    fn invalidate_render_reuse(&mut self) {
        self.rendered_sig = None;
        self.skip_render = false;
        self.encoded.store(false, Ordering::Release);
    }

    fn forget_descriptors(&mut self) {
        self.pass1_cache.invalidate();
        self.pass2_cache.invalidate();
        self.quad_cache.invalidate();
    }

    #[inline]
    pub fn descriptors_confirmed(&self, ctx: super::super::descriptor::DescriptorCtx) -> bool {
        self.pass1_cache.is_confirmed_for(ctx)
            && self.pass2_cache.is_confirmed_for(ctx)
            && self.quad_cache.is_confirmed_for(ctx)
    }

    fn src_bytes(&self) -> u64 {
        crate::residency::texture_logical_bytes(&self.src.texture)
    }

    fn tmp_bytes(&self) -> u64 {
        crate::residency::texture_logical_bytes(&self.tmp)
            .saturating_add(self.pass1_uniform.size())
            .saturating_add(self.pass2_uniform.size())
            .saturating_add(self.quad.size())
    }

    fn total_bytes(&self) -> u64 {
        self.src_bytes().saturating_add(self.tmp_bytes())
    }
}

/// Active scroll-fade-blur state for one `Kind::Layer` scope this frame.
pub struct ActiveScrollFadeBlur {
    pub layer_index: usize,
    pub layout: StripLayout,
    pub strips: [Option<StripTarget>; 4],
    pub exempt_ranges: Vec<ScrollFadeExemptRange>,
}

/// Per-renderer scroll-fade-blur pipelines and active strip targets.
#[derive(Default)]
pub struct ScrollFadeBlurState {
    pub pipelines: Option<ScrollFadeBlurPipelines>,
    pub active: Vec<ActiveScrollFadeBlur>,
}

impl ScrollFadeBlurState {
    #[inline]
    pub fn has_targets(&self) -> bool {
        self.active.iter().any(|a| a.strips.iter().any(Option::is_some))
    }

    /// Drops all active strip targets immediately while keeping compiled pipelines warm.
    pub fn release_targets(&mut self) {
        self.active.clear();
    }

    /// Drops both compiled pipelines and active strip targets (format switch / device drop).
    pub fn clear_all(&mut self) {
        self.active.clear();
        self.pipelines = None;
    }

    pub fn invalidate_render_reuse(&mut self) {
        for a in &mut self.active {
            for st in a.strips.iter_mut().flatten() {
                st.invalidate_render_reuse();
            }
        }
    }

    pub fn forget_descriptors(&mut self) {
        for a in &mut self.active {
            for st in a.strips.iter_mut().flatten() {
                st.forget_descriptors();
            }
        }
    }

    pub fn invalidate_image_reuse(&mut self) {
        for a in &mut self.active {
            for st in a.strips.iter_mut().flatten() {
                if st.rendered_sig.is_some_and(|s| s.image_gen != 0) {
                    st.invalidate_render_reuse();
                }
            }
        }
    }

    pub fn all_targets_mut(&mut self) -> impl Iterator<Item = &mut Target> {
        self.active.iter_mut().flat_map(|a| a.strips.iter_mut().flatten().map(|st| &mut st.src))
    }

    pub fn get(&self, layer_index: usize) -> Option<&ActiveScrollFadeBlur> {
        self.active.iter().find(|a| a.layer_index == layer_index)
    }

    pub fn collect_residency(
        &self,
        layers_out: &mut crate::residency::OwnerResidency,
        blur_out: &mut crate::residency::OwnerResidency,
    ) -> u64 {
        let mut count = 0u64;
        for a in &self.active {
            for st in a.strips.iter().flatten() {
                count += 1;
                let sb = st.src_bytes();
                let tb = st.tmp_bytes();
                layers_out.add_pinned(sb, sb, 1);
                blur_out.add_pinned(tb, tb, 4);
            }
        }
        count
    }

    pub fn add_layer_stats(&self, stats: &mut crate::LayerStats) {
        for a in &self.active {
            for st in a.strips.iter().flatten() {
                stats.targets += 1;
                stats.bytes += st.total_bytes();
                if !st.skip_render {
                    // Pass 0 (source capture into `src`) + Pass 1 (fade-axis blur into `tmp`).
                    stats.extra_passes += 2;
                }
            }
        }
    }
}

fn rect_overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    a[2] > b[0] && a[0] < b[2] && a[3] > b[1] && a[1] < b[3]
}

fn strip_bucket_fits(tex: &rune_gpu::Texture, want: [u32; 2], format: rune_gpu::TextureFormat) -> bool {
    let (w, h) = (tex.width(), tex.height());
    tex.format() == format
        && w >= want[0]
        && h >= want[1]
        && u64::from(w) * u64::from(h) <= 2 * u64::from(want[0]) * u64::from(want[1])
}

/// Calls `f` on every sub-range of `range` not excluded by `exempt` (optionally filtered by
/// `edge_bit`). Assumes `exempt` is sorted by `start` and non-overlapping.
pub fn for_each_non_exempt_span(
    range: Range<u32>,
    exempt: &[ScrollFadeExemptRange],
    edge_bit: Option<u8>,
    mut f: impl FnMut(Range<u32>),
) {
    if range.is_empty() {
        return;
    }
    if exempt.is_empty() {
        f(range);
        return;
    }
    let mut cursor = range.start;
    for ex in exempt {
        if let Some(bit) = edge_bit
            && (ex.edge_mask & bit) == 0
        {
            continue;
        }
        if ex.end <= cursor {
            continue;
        }
        if ex.start >= range.end {
            break;
        }
        if ex.start > cursor {
            f(cursor..ex.start);
        }
        cursor = cursor.max(ex.end);
    }
    if cursor < range.end {
        f(cursor..range.end);
    }
}

pub fn is_range_exempt(range: Range<u32>, exempt: &[ScrollFadeExemptRange], edge_bit: Option<u8>) -> bool {
    exempt.iter().any(|ex| {
        edge_bit.is_none_or(|b| (ex.edge_mask & b) != 0) && ex.start <= range.start && ex.end >= range.end
    })
}

fn hash_exempt(exempt: &[ScrollFadeExemptRange]) -> u64 {
    use std::hash::Hasher;
    let mut h = rune_motion::Fx::default();
    h.write_usize(exempt.len());
    for ex in exempt {
        h.write_u32(ex.start);
        h.write_u32(ex.end);
        h.write_u8(ex.edge_mask);
    }
    h.finish()
}

pub fn scissor_for_rect(
    rect: [f32; 4],
    origin: [f32; 2],
    size: [u32; 2],
    outer: Option<[u32; 4]>,
) -> Option<[u32; 4]> {
    let cx0 = rect[0].max(origin[0]);
    let cy0 = rect[1].max(origin[1]);
    let cx1 = rect[2].min(origin[0] + size[0] as f32);
    let cy1 = rect[3].min(origin[1] + size[1] as f32);
    if !(cx1 > cx0 && cy1 > cy0) {
        return None;
    }
    let mut x0 = ((cx0 - origin[0]).floor().clamp(0.0, size[0] as f32)) as u32;
    let mut y0 = ((cy0 - origin[1]).floor().clamp(0.0, size[1] as f32)) as u32;
    let mut x1 = ((cx1 - origin[0]).ceil().clamp(0.0, size[0] as f32)) as u32;
    let mut y1 = ((cy1 - origin[1]).ceil().clamp(0.0, size[1] as f32)) as u32;
    if let Some([ox, oy, ow, oh]) = outer {
        x0 = x0.max(ox);
        y0 = y0.max(oy);
        x1 = x1.min(ox + ow);
        y1 = y1.min(oy + oh);
    }
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

impl Renderer {
    /// Ensures Pass 1 and Pass 2 pipelines exist for active scroll-fade-blur layers.
    pub fn ensure_scroll_fade_blur_pipelines(
        &mut self,
        device: &rune_gpu::Device,
        plus_lighter: bool,
    ) {
        const _: () = assert!(BlendMode::COUNT <= 16);
        let mut mode_bits = 0u16;
        for l in &self.layers.plan {
            if l.planned != Planned::Hidden && l.scroll_fade_blur.is_some() {
                mode_bits |= 1u16 << l.blend_mode.as_u8();
            }
        }
        if mode_bits == 0 {
            return;
        }
        mode_bits |= 1u16 << BlendMode::Normal.as_u8();
        if plus_lighter {
            mode_bits |= 1u16 << BlendMode::PlusLighter.as_u8();
        }
        let layer_fmt = self.layer_format();
        let main_fmt = self.format;
        #[cfg(not(target_arch = "wasm32"))]
        let warmed = if self.layers.scroll_fade_blur.pipelines.is_none() {
            self.harvest_warmed_scroll_fade_blur()
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        let warmed: Option<ScrollFadeBlurPipelines> = None;
        let cache = self
            .layers
            .scroll_fade_blur
            .pipelines
            .get_or_insert_with(|| {
                warmed.unwrap_or_else(|| ScrollFadeBlurPipelines::new(device, &self.bind_layout, self.uber_key))
            });
        cache.ensure_pass1(device, layer_fmt);
        for mode in BlendMode::ALL {
            if (mode_bits & (1u16 << mode.as_u8())) == 0 {
                continue;
            }
            cache.ensure_pass2(device, main_fmt, mode);
            cache.ensure_pass2(device, layer_fmt, mode);
            for fmt in self.layers.explicit_formats.iter().copied().chain(self.extra.iter().map(|&(f, _)| f)) {
                cache.ensure_pass2(device, fmt, mode);
            }
        }
    }

    fn make_strip_target(
        &mut self,
        device: &rune_gpu::Device,
        cap_bucket: [u32; 2],
        tmp_bucket: [u32; 2],
        geom: StripGeometry,
    ) -> Option<StripTarget> {
        let src = self.make_target(device, cap_bucket);
        let fmt = self.layer_format();
        let tmp = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("scroll fade blur strip"),
            size: rune_gpu::Extent3d { width: tmp_bucket[0], height: tmp_bucket[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: fmt,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }));
        let tmp_view = tmp.create_view(&Default::default());
        let pass1_uniform = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("scroll fade blur pass1 uniforms"),
            size: std::mem::size_of::<ScrollFadeBlurUniforms>() as u64,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let pass2_uniform = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("scroll fade blur pass2 uniforms"),
            size: std::mem::size_of::<ScrollFadeBlurUniforms>() as u64,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let pipelines = self.layers.scroll_fade_blur.pipelines.as_ref()?;
        let pass1_bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("scroll fade blur pass1"),
            layout: &pipelines.pass1_bind_layout,
            entries: &[
                rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(&src.view) },
                rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::Sampler(&self.image_sampler) },
                rune_gpu::BindGroupEntry { binding: 2, resource: pass1_uniform.as_entire_binding() },
            ],
        });
        let pass2_bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("scroll fade blur pass2"),
            layout: &pipelines.pass2_uniform_layout,
            entries: &[rune_gpu::BindGroupEntry { binding: 0, resource: pass2_uniform.as_entire_binding() }],
        });
        let composite = Self::bind_group(
            device,
            &self.bind_layout,
            &self.globals,
            self.uber.outlines(),
            &self.atlas,
            &tmp,
            &self.image_sampler,
            None,
        );
        let quad = rune_staging::OwnedBuffer::from(Self::instance_buffer(device, 1));
        let src_slab_gen = src.slab_gen;
        Some(StripTarget {
            src,
            tmp,
            tmp_view,
            pass1_uniform,
            pass1_bind,
            pass2_uniform,
            pass2_bind,
            composite,
            composite_parent: None,
            composite_slab_gen: src_slab_gen,
            quad,
            pass1_cache: DescriptorSlot::new(),
            pass2_cache: DescriptorSlot::new(),
            quad_cache: DescriptorSlot::new(),
            geom,
            child_composites: Vec::new(),
            child_composites_slab_gen: src_slab_gen,
            rendered_sig: None,
            encoded: AtomicBool::new(false),
            skip_render: false,
        })
    }

    fn compute_strip_render_sig(
        &self,
        layer_index: usize,
        geom: &StripGeometry,
        exempt: &[ScrollFadeExemptRange],
        instances: &[Instance],
    ) -> Option<StripRenderSig> {
        let l = self.layers.plan[layer_index];
        let start = (l.begin as usize).checked_add(1)?;
        let end = l.end as usize;
        if start > end || end > instances.len() {
            return None;
        }
        let ef = self.effects.partition_point(|(at, _)| *at <= l.begin);
        if self.effects.get(ef).is_some_and(|(at, _)| *at < l.end) {
            return None;
        }
        #[cfg(feature = "media")]
        if let Some(s) = &self.surfaces
            && (0..s.len()).any(|k| {
                let before = s.before_instance(k);
                before > l.begin && before <= l.end
            })
        {
            return None;
        }
        let (mut child_h1, mut child_h2) = (0xcbf2_9ce4_8422_2325u64, 0x9e37_79b9_7f4a_7c15u64);
        for (child_idx, child) in self.layers.plan.iter().enumerate().skip(layer_index + 1) {
            if child.begin >= l.end {
                break;
            }
            if child.cache.is_some()
                || child.shader.is_some()
                || child.mask.is_some()
                || child.motion_blur.is_some()
                || child.drop_shadow.is_some()
                || child.scroll_fade_blur.is_some()
                || child.fade_stops.is_some()
            {
                return None;
            }
            let disp = self.layers.planner.dispositions.get(child_idx).copied()?;
            let (tag, dr) = match disp {
                Disposition::Skip => (0u32, [0.0; 4]),
                Disposition::Inline => (1u32, [0.0; 4]),
                Disposition::InlineCutout(_) => (5u32, [0.0; 4]),
                Disposition::Render { rect, cache: None } => (2u32, rect),
                _ => return None,
            };
            let r = crate::damaged::f32x4_bits(dr);
            crate::damaged::mix_words(
                &mut child_h1,
                &mut child_h2,
                &[tag, r[0], r[1], r[2], r[3], crate::damaged::f32_bits(child.blur)],
            );
        }
        let slice = &instances[start..end];
        let has_images = slice.iter().any(|i| i.kind() == Some(Kind::Image));
        let (mut h1, mut h2) = crate::damaged::hash_instances(slice);
        crate::damaged::mix_words(
            &mut h1,
            &mut h2,
            &[child_h1 as u32, (child_h1 >> 32) as u32, child_h2 as u32, (child_h2 >> 32) as u32],
        );
        Some(StripRenderSig {
            cap_rect: crate::damaged::f32x4_bits(geom.cap_rect),
            tmp_rect: crate::damaged::f32x4_bits(geom.tmp_rect),
            edge_dir: crate::damaged::f32x4_bits(geom.edge_dir),
            curve: [
                crate::damaged::f32_bits(geom.strip_width_px),
                crate::damaged::f32_bits(geom.sigma_edge_px),
            ],
            format: self.layer_format(),
            srgb_blend: self.srgb_blend,
            fade_stops: [
                crate::damaged::f32_bits(self.fade_stops[0]),
                crate::damaged::f32_bits(self.fade_stops[1]),
            ],
            bindings: self.layers.bindings,
            atlas_gen: self.layers.atlas_content_gen,
            image_gen: if has_images { self.layers.image_content_gen } else { 0 },
            exempt_hash: hash_exempt(exempt),
            len: slice.len() as u32,
            hash: (h1, h2),
        })
    }

    /// Materializes strip targets for every `Disposition::ScrollFadeBlur` layer, reuses fitting
    /// strips from the previous frame, and immediately drops any unused strips (e.g. when an edge
    /// returns to strength `0`).
    pub fn prepare_scroll_fade_blurs(
        &mut self,
        device: &rune_gpu::Device,
        staging: &rune_staging::Staging,
        instances: &[Instance],
    ) {
        let mut old_strips: Vec<StripTarget> = std::mem::take(&mut self.layers.scroll_fade_blur.active)
            .into_iter()
            .flat_map(|a| a.strips.into_iter().flatten())
            .collect();
        if self.layers.pending_scroll_fade_blurs.is_empty() || self.layers.scroll_fade_blur.pipelines.is_none() {
            // Drop any old strips immediately when no scroll-fade blur is active.
            return;
        }
        let layer_fmt = self.layer_format();
        let max_dim = self.max_texture_dim;
        let ctx = self.descriptor_ctx(staging);
        let mut next_active = Vec::new();
        for index in 0..self.layers.plan.len() {
            if !matches!(self.layers.planner.dispositions.get(index), Some(Disposition::ScrollFadeBlur { .. })) {
                continue;
            }
            let l = self.layers.plan[index];
            let Some(sfb_idx) = l.scroll_fade_blur else { continue };
            let Some(draw) = self.layers.pending_scroll_fade_blurs.get(sfb_idx).cloned() else { continue };
            let layout = draw.strip_layout();
            if layout.active_count() == 0 {
                self.layers.planner.dispositions[index] = Disposition::Inline;
                continue;
            }
            let dims_fit = layout.strips.iter().flatten().all(|geom| {
                let cap_wh = [geom.cap_rect[2] - geom.cap_rect[0], geom.cap_rect[3] - geom.cap_rect[1]];
                let tmp_wh = [geom.tmp_rect[2] - geom.tmp_rect[0], geom.tmp_rect[3] - geom.tmp_rect[1]];
                let (cap_bucket, cw, ch) = bucket_of([0.0, 0.0, cap_wh[0], cap_wh[1]]);
                let (tmp_bucket, tw, th) = bucket_of([0.0, 0.0, tmp_wh[0], tmp_wh[1]]);
                cw > 0 && ch > 0 && tw > 0 && th > 0
                    && cap_bucket[0] <= max_dim && cap_bucket[1] <= max_dim
                    && tmp_bucket[0] <= max_dim && tmp_bucket[1] <= max_dim
            });
            if !dims_fit {
                self.layers.planner.dispositions[index] = Disposition::Inline;
                continue;
            }
            let mut strips: [Option<StripTarget>; 4] = [None, None, None, None];
            let mut all_fit = true;
            for edge in 0..4 {
                let Some(geom) = layout.strips[edge] else { continue };
                let cap_wh = [geom.cap_rect[2] - geom.cap_rect[0], geom.cap_rect[3] - geom.cap_rect[1]];
                let tmp_wh = [geom.tmp_rect[2] - geom.tmp_rect[0], geom.tmp_rect[3] - geom.tmp_rect[1]];
                let (cap_bucket, _, _) = bucket_of([0.0, 0.0, cap_wh[0], cap_wh[1]]);
                let (tmp_bucket, _, _) = bucket_of([0.0, 0.0, tmp_wh[0], tmp_wh[1]]);
                let reused = old_strips.iter().position(|st| {
                    strip_bucket_fits(&st.src.texture, cap_bucket, layer_fmt)
                        && strip_bucket_fits(&st.tmp, tmp_bucket, layer_fmt)
                });
                let mut st = match reused {
                    Some(pos) => {
                        let mut st = old_strips.swap_remove(pos);
                        st.geom = geom;
                        if st.src.binding != self.layers.bindings {
                            st.forget_descriptors();
                        }
                        self.rebind_if_stale(device, &mut st.src);
                        st
                    }
                    None => match self.make_strip_target(device, cap_bucket, tmp_bucket, geom) {
                        Some(st) => st,
                        None => {
                            all_fit = false;
                            break;
                        }
                    },
                };
                let sig = self.compute_strip_render_sig(index, &geom, &draw.exempt_ranges, instances);
                if let Some(sig) = sig
                    && st.rendered_sig == Some(sig)
                    && st.encoded.load(Ordering::Acquire)
                    && self.layers.slabs.projection_is_confirmed(st.src.slab_slot.index(), ctx)
                    && st.pass1_cache.is_confirmed_for(ctx)
                {
                    st.skip_render = true;
                } else {
                    st.skip_render = false;
                    st.rendered_sig = sig;
                    st.encoded.store(false, Ordering::Release);
                    let proj = [geom.cap_rect[0], geom.cap_rect[1], cap_wh[0], cap_wh[1]];
                    self.layers.slabs.write_projection_cached(st.src.slab_slot.index(), proj, ctx, &mut self.layers.descriptor_commit);
                    let p1 = geom.pass1_uniforms(draw.clip_rect);
                    self.layers.descriptor_commit.write_pod(&mut st.pass1_cache, staging, &st.pass1_uniform, &p1, ctx);
                }
                let p2 = geom.pass2_uniforms(draw.clip_rect);
                self.layers.descriptor_commit.write_pod(&mut st.pass2_cache, staging, &st.pass2_uniform, &p2, ctx);
                let vis_rect = [
                    geom.vis_rect[0],
                    geom.vis_rect[1],
                    geom.vis_rect[2] - geom.vis_rect[0],
                    geom.vis_rect[3] - geom.vis_rect[1],
                ];
                let mut quad = Instance::begin_layer(
                    vis_rect,
                    l.clip,
                    LayerSpec { opacity: l.opacity, blend: l.blend, ..Default::default() },
                );
                quad.fade = l.fade;
                self.layers.descriptor_commit.write_pod(&mut st.quad_cache, staging, &st.quad, &quad, ctx);

                // Prepare projection-rebound composites for any direct materialized child layers
                // overlapping this strip's capture rect.
                st.child_composites.clear();
                for child_idx in (index + 1)..self.layers.plan.len() {
                    let c = self.layers.plan[child_idx];
                    if c.begin >= l.end {
                        break;
                    }
                    let disp = self.layers.planner.dispositions[child_idx];
                    if !matches!(disp, Disposition::Render { .. } | Disposition::Cached { .. }) {
                        continue;
                    }
                    // Only bind direct materialized children (no materialized layer between `index` and `child_idx`).
                    let mut p = c.parent;
                    let mut direct = false;
                    while let Some(pi) = p {
                        if pi == index {
                            direct = true;
                            break;
                        }
                        if matches!(
                            self.layers.planner.dispositions[pi],
                            Disposition::Render { .. } | Disposition::Cached { .. } | Disposition::ScrollFadeBlur { .. }
                        ) {
                            break;
                        }
                        p = self.layers.plan[pi].parent;
                    }
                    if !direct {
                        continue;
                    }
                    let r = disp.rect();
                    let (rx, ry) = (c.motion_blur_reach[0].max(0.0), c.motion_blur_reach[1].max(0.0));
                    let [dsl, dst, dsr, dsb] = c.drop_shadow_reach.map(|v| v.max(0.0));
                    let child_bounds = [
                        r[0] - rx - dsl,
                        r[1] - ry - dst,
                        r[0] + r[2] + rx + dsr,
                        r[1] + r[3] + ry + dsb,
                    ];
                    if !rect_overlaps(child_bounds, geom.cap_rect) {
                        continue;
                    }
                    if let Some(tc) = self.layers.targets[child_idx].as_ref() {
                        let src_proj = self.layers.slabs.projection_binding(st.src.slab_slot.index());
                        let want_custom = c.fade_stops.is_some() && tc.composite_globals.is_some();
                        let globals_buf = if want_custom {
                            tc.composite_globals.as_ref().map_or(&self.globals, |(b, _)| b)
                        } else {
                            &self.globals
                        };
                        let bg = slab::bind_group(
                            device,
                            &self.bind_layout,
                            globals_buf,
                            self.uber.outlines(),
                            &self.atlas,
                            &tc.texture,
                            &self.image_sampler,
                            src_proj,
                        );
                        st.child_composites.push((child_idx, tc.identity, want_custom, bg));
                    }
                }
                st.child_composites_slab_gen = self.layers.slabs.generation();
                strips[edge] = Some(st);
            }
            if !all_fit {
                old_strips.extend(strips.into_iter().flatten());
                self.layers.planner.dispositions[index] = Disposition::Inline;
                continue;
            }
            next_active.push(ActiveScrollFadeBlur {
                layer_index: index,
                layout,
                strips,
                exempt_ranges: draw.exempt_ranges,
            });
        }
        self.layers.scroll_fade_blur.active = next_active;
        // Any remaining entries in `old_strips` drop right here, releasing VRAM immediately.
    }

    /// Rebinds each active strip's composite bind group to its nearest materialized parent layer.
    pub fn rebind_scroll_fade_blur_composites(&mut self, device: &rune_gpu::Device) {
        if self.layers.scroll_fade_blur.active.is_empty() {
            return;
        }
        let slab_gen = self.layers.slabs.generation();
        for i in 0..self.layers.scroll_fade_blur.active.len() {
            let layer_index = self.layers.scroll_fade_blur.active[i].layer_index;
            let parent = self.layer_target(self.layers.plan[layer_index].parent);
            let parent_info = parent.and_then(|p| {
                self.layers.targets[p]
                    .as_ref()
                    .map(|t| (t.identity, t.slab_slot.index()))
            });
            let outlines = self.uber.outlines();
            let layers = &mut self.layers;
            let plan = &layers.plan;
            let slabs = &layers.slabs;
            let targets = &layers.targets;
            let parent_proj = parent_info.and_then(|(_, slot)| slabs.projection_binding(slot));
            for st in layers.scroll_fade_blur.active[i].strips.iter_mut().flatten() {
                if st.composite_parent != parent_info
                    || (parent_info.is_some() && st.composite_slab_gen != slab_gen)
                {
                    st.composite = slab::bind_group(
                        device,
                        &self.bind_layout,
                        &self.globals,
                        outlines,
                        &self.atlas,
                        &st.tmp,
                        &self.image_sampler,
                        parent_proj,
                    );
                    st.composite_parent = parent_info;
                    st.composite_slab_gen = slab_gen;
                }
                let slab_stale = st.child_composites_slab_gen != slab_gen;
                let src_proj = slabs.projection_binding(st.src.slab_slot.index());
                for (child_idx, _, used_custom, bg) in &mut st.child_composites {
                    if let Some(tc) = targets[*child_idx].as_ref() {
                        let want_custom =
                            plan[*child_idx].fade_stops.is_some() && tc.composite_globals.is_some();
                        if !slab_stale && *used_custom == want_custom {
                            continue;
                        }
                        let globals_buf = if want_custom {
                            tc.composite_globals.as_ref().map_or(&self.globals, |(b, _)| b)
                        } else {
                            &self.globals
                        };
                        *bg = slab::bind_group(
                            device,
                            &self.bind_layout,
                            globals_buf,
                            outlines,
                            &self.atlas,
                            &tc.texture,
                            &self.image_sampler,
                            src_proj,
                        );
                        *used_custom = want_custom;
                    }
                }
                st.child_composites_slab_gen = slab_gen;
            }
        }
    }

}
