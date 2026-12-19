//! GPU target lifecycle, progressive strip encoding, and composite drawing for
//! `ScrollFade::blur`.

use std::ops::Range;
use std::sync::atomic::Ordering;

use super::super::descriptor::{DescriptorCtx, DescriptorSlot, QUAD_BYTES, SCROLL_FADE_BLUR_UNIFORM_BYTES};
use super::super::plan::{Disposition, Planned};
use super::super::{LayersFxSlotExt as _, Target, filter, slab};
use super::{
    ChildCompositeSpec, ScrollFadeBlurPipelines, ScrollFadeBlurUniforms, ScrollFadeExemptRange,
    StripGeometry, StripLayout, strip_bucket, strip_sync_confirmed, trim_child_composites,
};
pub use super::{ChildComposite, ChildCompositeKey, scissor_for_rect};
#[cfg(not(target_arch = "wasm32"))]
use crate::effect_warm::hooks::EffectWarmHooks2FxExt as _;
use crate::layers::LayersPrivFxExt as _;
use crate::layers::fx_ext::LayersBindingsRebindFxExt as _;
use crate::{BlendMode, Instance, Kind, LayerSpec};

/// Content fingerprint of one active blurred strip's captured source + Pass 1 blur output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StripRenderSig {
    cap_rect: [u32; 4],
    tmp_rect: [u32; 4],
    edge_dir: [u32; 4],
    valid_bounds: [u32; 4],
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
    pub composite_binding: u64,
    composite_slab_gen: u64,
    pub quad: rune_staging::OwnedBuffer,
    pass1_cache: DescriptorSlot<SCROLL_FADE_BLUR_UNIFORM_BYTES>,
    pass2_cache: DescriptorSlot<SCROLL_FADE_BLUR_UNIFORM_BYTES>,
    quad_cache: DescriptorSlot<QUAD_BYTES>,
    pub geom: StripGeometry,
    /// Cached composite bind groups for direct isolated child layers overlapping this strip.
    pub child_composites: Vec<ChildComposite>,
    rendered_sig: Option<StripRenderSig>,
    pub skip_render: bool,
}

impl StripTarget {
    fn invalidate_render_reuse(&mut self) {
        self.rendered_sig = None;
        self.skip_render = false;
        self.src.encode_sync.invalidate();
    }

    fn forget_descriptors(&mut self) {
        self.pass1_cache.invalidate();
        self.pass2_cache.invalidate();
        self.quad_cache.invalidate();
    }

    #[inline]
    pub fn sync_confirmed(&self, ctx: DescriptorCtx, unsubmitted_flush: bool) -> bool {
        strip_sync_confirmed(
            &self.src.encode_sync,
            self.src.encoded_lost_gen,
            self.src.encoded_error_gen,
            ctx,
            unsubmitted_flush,
        )
    }

    #[inline]
    pub fn render_confirmed(&self, ctx: DescriptorCtx, slabs: &slab::LayerSlabs, unsubmitted_flush: bool) -> bool {
        self.sync_confirmed(ctx, unsubmitted_flush)
            && slabs.projection_is_confirmed(self.src.slab_slot.index(), ctx)
            && self.pass1_cache.is_confirmed_for(ctx)
    }

    #[inline]
    pub fn descriptors_confirmed(&self, ctx: DescriptorCtx) -> bool {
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
    #[cfg(any(test, feature = "test-hooks"))]
    pub child_bind_creates: u64,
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
    w > 0 && h > 0 && want[0] > 0 && want[1] > 0
        && tex.format() == format
        && w >= want[0]
        && h >= want[1]
        && u64::from(w) * u64::from(h) <= u64::from(want[0]).saturating_mul(u64::from(want[1])).saturating_mul(2)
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

impl LayersScrollFadeBlurGpuFxExt for crate::Renderer {
    /// Ensures Pass 1 and Pass 2 pipelines exist for active scroll-fade-blur layers.
    fn ensure_scroll_fade_blur_pipelines(
        &mut self,
        device: &rune_gpu::Device,
        plus_lighter: bool,
    ) {
        const _: () = assert!(BlendMode::COUNT <= 16);
        let mut mode_bits = 0u16;
        let Some(fx) = self.layers.fx.layers_ref() else {
            return;
        };
        for l in &fx.plan {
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
        let need_warmed = fx.scroll_fade_blur.pipelines.is_none();
        #[cfg(not(target_arch = "wasm32"))]
        let warmed = if need_warmed {
            self.harvest_warmed_scroll_fade_blur()
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        let warmed: Option<ScrollFadeBlurPipelines> = { let _ = need_warmed; None };
        let cache = self
            .layers
            .fx
            .layers_or_init()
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

    /// Materializes strip targets for every `Disposition::ScrollFadeBlur` layer, reuses fitting
    /// strips from the previous frame, and immediately drops any unused strips (e.g. when an edge
    /// returns to strength `0`).
    fn prepare_scroll_fade_blurs(
        &mut self,
        device: &rune_gpu::Device,
        staging: &rune_staging::Staging,
        instances: &[Instance],
    ) {
        let Some(fx) = self.layers.fx.layers_mut() else {
            return;
        };
        let mut old_strips: Vec<StripTarget> = std::mem::take(&mut fx.scroll_fade_blur.active)
            .into_iter()
            .flat_map(|a| a.strips.into_iter().flatten())
            .collect();
        if self.layers.pending_scroll_fade_blurs.is_empty() || fx.scroll_fade_blur.pipelines.is_none() {
            // Drop any old strips immediately when no scroll-fade blur is active.
            return;
        }
        let layer_fmt = self.layer_format();
        let max_dim = self.max_texture_dim;
        let viewport_valid = self.layers.viewport.0 > 0 && self.layers.viewport.1 > 0 && max_dim > 0;
        self.layers.encode_tracker.prune_finished();
        let unsubmitted_flush = self.uploads.unsubmitted_flush.load(Ordering::Acquire);
        let ctx = self.descriptor_ctx(staging);
        let mut next_active = Vec::new();
        #[cfg(any(test, feature = "test-hooks"))]
        let mut child_bind_creates = 0u64;
        let plan_len = self.layers.fx.layers_ref().unwrap().plan.len();
        for index in 0..plan_len {
            let l = {
                let fx = self.layers.fx.layers_mut().unwrap();
                if !matches!(fx.planner.dispositions.get(index), Some(Disposition::ScrollFadeBlur { .. })) {
                    continue;
                }
                if !viewport_valid {
                    fx.planner.dispositions[index] = Disposition::Inline;
                    continue;
                }
                fx.plan[index]
            };
            let Some(sfb_idx) = l.scroll_fade_blur else { continue };
            let Some(draw) = self.layers.pending_scroll_fade_blurs.get(sfb_idx).cloned() else { continue };
            let layout = StripLayout::from_draw(&draw);
            if layout.active_count() == 0 {
                self.layers.fx.layers_mut().unwrap().planner.dispositions[index] = Disposition::Inline;
                continue;
            }
            let mut buckets: [Option<([u32; 2], [u32; 2], [u32; 2])>; 4] = [None; 4];
            let mut dims_fit = true;
            for edge in 0..4 {
                let Some(geom) = layout.strips[edge] else { continue };
                match (strip_bucket(geom.cap_rect, max_dim), strip_bucket(geom.tmp_rect, max_dim)) {
                    (Some((cb, ce)), Some((tb, _))) => buckets[edge] = Some((cb, ce, tb)),
                    _ => { dims_fit = false; break; }
                }
            }
            if !dims_fit {
                self.layers.fx.layers_mut().unwrap().planner.dispositions[index] = Disposition::Inline;
                continue;
            }
            let mut strips: [Option<StripTarget>; 4] = [None, None, None, None];
            let mut all_fit = true;
            for edge in 0..4 {
                let Some(geom) = layout.strips[edge] else { continue };
                let Some((cap_bucket, cap_ext, tmp_bucket)) = buckets[edge] else { continue };
                let p1 = geom.pass1_uniforms(draw.clip_rect);
                let sig = self.compute_strip_render_sig(index, &geom, p1.valid_bounds, &draw.exempt_ranges, instances);
                let fits = |st: &StripTarget| {
                    !st.src.encode_sync.has_unsubmitted()
                        && !st.src.encode_sync.has_unsubmitted_readers()
                        && strip_bucket_fits(&st.src.texture, cap_bucket, layer_fmt)
                        && strip_bucket_fits(&st.tmp, tmp_bucket, layer_fmt)
                };
                let reused = sig
                    .and_then(|s| old_strips.iter().position(|st| fits(st) && st.rendered_sig == Some(s) && st.src.encode_sync.is_confirmed()))
                    .or_else(|| old_strips.iter().position(|st| fits(st) && st.geom.edge == edge))
                    .or_else(|| old_strips.iter().position(fits));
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
                        None => { all_fit = false; break; }
                    },
                };
                let fx = self.layers.fx.layers_mut().unwrap();
                if let Some(sig) = sig
                    && st.rendered_sig == Some(sig)
                    && st.render_confirmed(ctx, &fx.slabs, unsubmitted_flush)
                {
                    st.skip_render = true;
                } else {
                    st.skip_render = false;
                    st.rendered_sig = sig;
                    st.src.encoded_lost_gen = ctx.lost_gen;
                    st.src.encoded_error_gen = ctx.error_gen;
                    st.src.encode_sync.invalidate();
                    let proj = [geom.cap_rect[0], geom.cap_rect[1], cap_ext[0] as f32, cap_ext[1] as f32];
                    fx.slabs.write_projection_cached(st.src.slab_slot.index(), proj, ctx, &mut self.layers.descriptor_commit);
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

                // Reuse cached projection-rebound composites for direct materialized child layers
                // overlapping this strip's capture rect, evicting unused or stale entries in place.
                for entry in &mut st.child_composites { entry.used = false; }
                let bindings = self.layers.bindings;
                let slab_gen = fx.slabs.generation();
                let src_slot = st.src.slab_slot.index();
                let src_proj = fx.slabs.projection_binding(src_slot);
                for child_idx in (index + 1)..fx.plan.len() {
                    let c = fx.plan[child_idx];
                    if c.begin >= l.end {
                        break;
                    }
                    let disp = fx.planner.dispositions[child_idx];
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
                            fx.planner.dispositions[pi],
                            Disposition::Render { .. } | Disposition::Cached { .. } | Disposition::ScrollFadeBlur { .. }
                        ) {
                            break;
                        }
                        p = fx.plan[pi].parent;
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
                    if let Some(tc) = fx.targets[child_idx].as_ref() {
                        let spec = ChildCompositeSpec::for_target(
                            tc, c.fade_stops, &self.globals, bindings, slab_gen, src_slot, src_proj,
                            &self.image_sampler, fx.mip_sampler.as_ref(), &self.bind_layout,
                        );
                        if let Some(entry) = st.child_composites.iter_mut().find(|e| !e.used && e.key.matches(&spec)) {
                            entry.child_idx = child_idx;
                            entry.used = true;
                        } else {
                            let (bind_group, bind_group_mip0) = filter::composite_bind_groups(
                                device, &self.bind_layout, spec.globals, &self.spatial_buf, self.uber.outlines(),
                                &self.atlas, &tc.texture, &self.image_sampler, fx.mip_sampler.as_ref(), src_proj,
                            );
                            #[cfg(any(test, feature = "test-hooks"))]
                            { child_bind_creates += 1; }
                            st.child_composites.push(ChildComposite {
                                child_idx, key: ChildCompositeKey::from_spec(&spec), bind_group, bind_group_mip0, used: true,
                            });
                        }
                    }
                }
                st.child_composites.retain(|e| e.used);
                trim_child_composites(&mut st.child_composites);
                strips[edge] = Some(st);
            }
            if !all_fit {
                old_strips.extend(strips.into_iter().flatten());
                self.layers.fx.layers_mut().unwrap().planner.dispositions[index] = Disposition::Inline;
                continue;
            }
            next_active.push(ActiveScrollFadeBlur {
                layer_index: index,
                layout,
                strips,
                exempt_ranges: draw.exempt_ranges,
            });
        }
        let fx = self.layers.fx.layers_mut().unwrap();
        #[cfg(any(test, feature = "test-hooks"))]
        { fx.scroll_fade_blur.child_bind_creates += child_bind_creates; }
        fx.scroll_fade_blur.active = next_active;
        // Any remaining entries in `old_strips` drop right here, releasing VRAM immediately.
    }

    /// Rebinds each active strip's composite bind group to its nearest materialized parent layer.
    fn rebind_scroll_fade_blur_composites(&mut self, device: &rune_gpu::Device) {
        let Some((slab_gen, active_len)) = self
            .layers
            .fx
            .layers_ref()
            .filter(|fx| !fx.scroll_fade_blur.active.is_empty())
            .map(|fx| (fx.slabs.generation(), fx.scroll_fade_blur.active.len()))
        else {
            return;
        };
        let bindings = self.layers.bindings;
        #[cfg(any(test, feature = "test-hooks"))]
        let mut child_bind_creates = 0u64;
        for i in 0..active_len {
            let parent = {
                let fx = self.layers.fx.layers_ref().unwrap();
                let layer_index = fx.scroll_fade_blur.active[i].layer_index;
                fx.plan[layer_index].parent
            };
            let parent_info = self.layer_target(parent).and_then(|p| {
                self.layers.fx.layers_ref().unwrap().targets[p]
                    .as_ref()
                    .map(|t| (t.identity, t.slab_slot.index()))
            });
            let outlines = self.uber.outlines();
            let (layout, main_globals, spatial, atlas, sampler) = (&self.bind_layout, &*self.globals, &*self.spatial_buf, &self.atlas, &self.image_sampler);
            let layers = self.layers.fx.layers_mut().unwrap();
            let (plan, slabs, targets, mip_sampler) = (&layers.plan, &layers.slabs, &layers.targets, layers.mip_sampler.as_ref());
            let parent_proj = parent_info.and_then(|(_, slot)| slabs.projection_binding(slot));
            for st in layers.scroll_fade_blur.active[i].strips.iter_mut().flatten() {
                if st.composite_parent != parent_info
                    || st.composite_binding != bindings
                    || (parent_info.is_some() && st.composite_slab_gen != slab_gen)
                {
                    st.composite = slab::bind_group(device, layout, main_globals, spatial, outlines, atlas, &st.tmp, sampler, parent_proj);
                    st.composite_parent = parent_info;
                    st.composite_binding = bindings;
                    st.composite_slab_gen = slab_gen;
                }
                let src_slot = st.src.slab_slot.index();
                let src_proj = slabs.projection_binding(src_slot);
                st.child_composites.retain_mut(|entry| {
                    let Some(tc) = targets.get(entry.child_idx).and_then(Option::as_ref) else { return false };
                    let fade_stops = plan.get(entry.child_idx).and_then(|l| l.fade_stops);
                    let spec = ChildCompositeSpec::for_target(
                        tc, fade_stops, main_globals, bindings, slab_gen, src_slot, src_proj, sampler, mip_sampler, layout,
                    );
                    if !entry.key.matches(&spec) {
                        (entry.bind_group, entry.bind_group_mip0) = filter::composite_bind_groups(device, layout, spec.globals, spatial, outlines, atlas, &tc.texture, sampler, mip_sampler, src_proj);
                        entry.key = ChildCompositeKey::from_spec(&spec);
                        #[cfg(any(test, feature = "test-hooks"))]
                        { child_bind_creates += 1; }
                    }
                    true
                });
                trim_child_composites(&mut st.child_composites);
            }
        }
        #[cfg(any(test, feature = "test-hooks"))]
        { self.layers.fx.layers_mut().unwrap().scroll_fade_blur.child_bind_creates += child_bind_creates; }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersScrollFadeBlurGpuFxExt {
    fn ensure_scroll_fade_blur_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool);
    fn prepare_scroll_fade_blurs(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: &[Instance]);
    fn rebind_scroll_fade_blur_composites(&mut self, p0: &rune_gpu::Device);
}

impl LayersScrollFadeBlurGpuPrivFxExt for crate::Renderer {

    fn make_strip_target(
        &mut self,
        device: &rune_gpu::Device,
        cap_bucket: [u32; 2],
        tmp_bucket: [u32; 2],
        geom: StripGeometry,
    ) -> Option<StripTarget> {
        let max_dim = self.max_texture_dim;
        if cap_bucket[0] == 0 || cap_bucket[1] == 0 || tmp_bucket[0] == 0 || tmp_bucket[1] == 0
            || cap_bucket[0] > max_dim || cap_bucket[1] > max_dim
            || tmp_bucket[0] > max_dim || tmp_bucket[1] > max_dim
        {
            return None;
        }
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
        let pipelines = self.layers.fx.layers_ref()?.scroll_fade_blur.pipelines.as_ref()?;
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
            &self.spatial_buf,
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
            composite_binding: self.layers.bindings,
            composite_slab_gen: src_slab_gen,
            quad,
            pass1_cache: DescriptorSlot::new(),
            pass2_cache: DescriptorSlot::new(),
            quad_cache: DescriptorSlot::new(),
            geom,
            child_composites: Vec::new(),
            rendered_sig: None,
            skip_render: false,
        })
    }

    fn compute_strip_render_sig(
        &self,
        layer_index: usize,
        geom: &StripGeometry,
        valid_bounds: [f32; 4],
        exempt: &[ScrollFadeExemptRange],
        instances: &[Instance],
    ) -> Option<StripRenderSig> {
        let fx = self.layers.fx.layers_ref()?;
        let l = fx.plan[layer_index];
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
        for (child_idx, child) in fx.plan.iter().enumerate().skip(layer_index + 1) {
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
            let disp = fx.planner.dispositions.get(child_idx).copied()?;
            let (tag, dr) = match disp {
                Disposition::Skip => (0u32, [0.0; 4]),
                Disposition::Inline => (1u32, [0.0; 4]),
                Disposition::InlineCutout(_) => (5u32, [0.0; 4]),
                Disposition::Render { rect, cache: None } => (2u32, rect),
                _ => return None,
            };
            let r = crate::hash_bits::f32x4_bits(dr);
            crate::hash_bits::mix_words(
                &mut child_h1,
                &mut child_h2,
                &[tag, r[0], r[1], r[2], r[3], crate::hash_bits::f32_bits(child.blur)],
            );
        }
        let slice = &instances[start..end];
        let has_images = slice.iter().any(|i| i.kind() == Some(Kind::Image));
        let (mut h1, mut h2) = crate::hash_bits::hash_instances(slice);
        crate::hash_bits::mix_words(
            &mut h1,
            &mut h2,
            &[child_h1 as u32, (child_h1 >> 32) as u32, child_h2 as u32, (child_h2 >> 32) as u32],
        );
        Some(StripRenderSig {
            cap_rect: crate::hash_bits::f32x4_bits(geom.cap_rect),
            tmp_rect: crate::hash_bits::f32x4_bits(geom.tmp_rect),
            edge_dir: crate::hash_bits::f32x4_bits(geom.edge_dir),
            valid_bounds: crate::hash_bits::f32x4_bits(valid_bounds),
            curve: [
                crate::hash_bits::f32_bits(geom.strip_width_px),
                crate::hash_bits::f32_bits(geom.sigma_edge_px),
            ],
            format: self.layer_format(),
            srgb_blend: self.srgb_blend,
            fade_stops: [
                crate::hash_bits::f32_bits(self.fade_stops[0]),
                crate::hash_bits::f32_bits(self.fade_stops[1]),
            ],
            bindings: self.layers.bindings,
            atlas_gen: self.layers.atlas_content_gen,
            image_gen: if has_images { self.layers.image_content_gen } else { 0 },
            exempt_hash: hash_exempt(exempt),
            len: slice.len() as u32,
            hash: (h1, h2),
        })
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersScrollFadeBlurGpuPrivFxExt {
    fn make_strip_target(&mut self, p0: &rune_gpu::Device, p1: [u32; 2], p2: [u32; 2], p3: StripGeometry) -> Option<StripTarget>;
    fn compute_strip_render_sig(&self, p0: usize, p1: &StripGeometry, p2: [f32; 4], p3: &[ScrollFadeExemptRange], p4: &[Instance]) -> Option<StripRenderSig>;
}
