//! Reuse of encoded offscreen layer targets across frames.

use std::num::NonZeroU8;
use std::sync::atomic::Ordering;

use rune_alloc::SmallVec;

use super::{
    Blend, Disposition, Instance, Kind, LayerRenderSig, Layers, LayersFxSlotExt as _, Target,
    descriptor, slab,
};
use crate::hash_bits;
use crate::layers::cutout::InlineCutout;
use crate::layers::plan::{Layer, bucket_of, rect_of};

mod spatial;
pub(crate) use spatial::target_spatial_stale;

type ComputedSig = (LayerRenderSig, u64, spatial::SpatialMask);

const REUSE_PENDING: u8 = 0;
const REUSE_SKIP: u8 = 1;
const REUSE_OTHER: u8 = 2;
const REUSE_ANCESTOR_SKIP: u8 = 3;
const REUSE_STACK: usize = 16;
const MAX_FULL_SALVAGE_PENDING: usize = 64;
const LARGE_SALVAGE_RADIUS: usize = 16;

/// Arms `t` to encode `sig_and_mask` on this frame, leaving `encode_sync` unconfirmed until submit.
#[inline]
fn arm_target_sig(t: &mut Target, sig_and_mask: Option<ComputedSig>, ctx: descriptor::DescriptorCtx) {
    let (sig, image_mask, spatial_mask) = match sig_and_mask {
        Some((s, m, sm)) => (Some(s), m, sm),
        None => (None, 0, spatial::EMPTY_MASK),
    };
    t.skip_render = false;
    t.rendered_sig = sig;
    t.rendered_image_mask = image_mask;
    t.rendered_spatial_mask = spatial_mask;
    t.encoded_lost_gen = ctx.lost_gen;
    t.encoded_error_gen = ctx.error_gen;
    *t.mips_valid.get_mut() = false;
    *t.child_mip_degraded.get_mut() = false;
    t.encode_sync.invalidate();
}

#[inline]
fn ancestor_marked_skip(plan: &[Layer], states: &[u8], index: usize) -> bool {
    let mut cur = plan[index].parent;
    while let Some(p) = cur {
        if matches!(states[p], REUSE_SKIP | REUSE_ANCESTOR_SKIP) {
            return true;
        }
        cur = plan[p].parent;
    }
    false
}

#[inline]
fn targets_swappable_for_reuse(dst: &Target, src: &Target) -> bool {
    dst.cache.is_none()
        && src.cache.is_none()
        && dst.blur.is_none()
        && src.blur.is_none()
        && dst.shader.is_none()
        && src.shader.is_none()
        && dst.texture.width() == src.texture.width()
        && dst.texture.height() == src.texture.height()
        && dst.texture.format() == src.texture.format()
        && dst.texture.mip_level_count() == src.texture.mip_level_count()
        && dst.texture.sample_count() == src.texture.sample_count()
        && dst.texture.usage() == src.texture.usage()
}

/// Returns `true` when `t` is an uncached `Disposition::Render` target whose already-encoded
/// contents match `rect` and current renderer generations with a confirmed submission.
pub(crate) fn render_target_confirmed_unchanged(
    renderer: &crate::Renderer,
    fx: &Layers,
    t: &Target,
    rect: [f32; 4],
) -> bool {
    if t.cache.is_some() || t.shader.is_some() || t.blur.is_some() {
        return false;
    }
    let Some(staging) = renderer.uploads.staging.as_ref() else {
        return false;
    };
    let (_, width, height) = bucket_of(rect);
    let format = renderer.layer_format();
    if width == 0
        || height == 0
        || !rect.iter().all(|v| v.is_finite())
        || t.texture.format() != format
        || t.texture.width() < width
        || t.texture.height() < height
    {
        return false;
    }
    let fade_stops = [
        hash_bits::f32_bits(renderer.fade_stops[0]),
        hash_bits::f32_bits(renderer.fade_stops[1]),
    ];
    let core = &renderer.layers;
    let expected_img = core.page_bindings.image_content_hash(t.rendered_image_mask, core.image_content_gen);
    let expected_spatial = spatial::hash_slot_gens(&t.rendered_spatial_mask, renderer.spatial_slot_gens());
    let rect_bits = hash_bits::f32x4_bits(rect);
    let valid = t.rendered_sig.is_some_and(|sig| {
        sig.rect_bits == rect_bits
            && sig.blur_bits == hash_bits::f32_bits(0.0)
            && sig.matches_format_and_srgb(format, renderer.srgb_blend)
            && sig.fade_stops == fade_stops
            && sig.bindings == core.bindings
            && (sig.atlas_gen == 0 || sig.atlas_gen == core.atlas_content_gen)
            && sig.image_gen == expected_img
            && sig.spatial_hash == expected_spatial
    });
    if !valid {
        return false;
    }
    let ctx = descriptor::DescriptorCtx::from_renderer(renderer, staging);
    let unsubmitted_flush = renderer.uploads.unsubmitted_flush.load(Ordering::Acquire);
    let slot = t.slab_slot.index();
    fx.slabs.quad_has_bytes(slot)
        && crate::Renderer::target_render_confirmed(t, slot, ctx, &fx.slabs, unsubmitted_flush)
}

/// Returns `true` when an uncached `Disposition::Render` layer overlapping `first_changed..`
/// has an identical opening marker, exact clipped bounds, matching `LayerRenderSig`, and a
/// confirmed submitted target so `try_keep_touched_layers` can keep the cached layer plan.
pub(super) fn can_keep_unchanged_render_layer(
    renderer: &crate::Renderer,
    index: usize,
    rect: [f32; 4],
    instances: &[Instance],
    viewport: (u32, u32),
    staging: &rune_staging::Staging,
) -> bool {
    let Some(layers) = renderer.layers.fx.layers_ref() else {
        return false;
    };
    let l = layers.plan[index];
    let inst = &instances[l.begin as usize];
    let expected_p3 = if l.fade_stops.is_some() {
        crate::LAYER_FADE_STOPS_PARAM
    } else {
        0.0
    };
    if l.cache.is_some()
        || l.free
        || l.turn.is_some()
        || l.blur != 0.0
        || l.blur_atlas
        || l.hw_bilinear
        || l.mips
        || l.support != 0.0
        || l.shader.is_some()
        || l.mask.is_some()
        || l.motion_blur.is_some()
        || l.scroll_fade_blur.is_some()
        || l.drop_shadow.is_some()
        || l.inline_cutout != InlineCutout::None
        || !l
            .parent
            .is_none_or(|p| p < index && layers.planner.dispositions[p] == Disposition::Inline)
        || inst.params[3].to_bits() != expected_p3.to_bits()
        || inst.is_affine_layer()
        || inst.layer_transform().is_some()
        || inst.clip.map(f32::to_bits) != l.clip.map(f32::to_bits)
        || inst.fade != l.fade
        || inst.radii.map(f32::to_bits) != l.hole.map(f32::to_bits)
        || crate::layers::policy::sanitize_layer_opacity(inst.fill[3]).to_bits()
            != l.opacity.to_bits()
        || inst.layer_blend() != l.blend
        || inst.layer_blend_mode() != l.blend_mode
        || inst.layer_isolated() != l.isolated
        || inst.layer_filter() != l.filter
        || inst.layer_mips() != l.mips
        || crate::layer_blur::sigma(inst.params[2]) != 0.0
        || inst.layer_fade_stops().map(|s| s.map(f32::to_bits))
            != l.fade_stops.map(|s| s.map(f32::to_bits))
    {
        return false;
    }
    let r = inst.rect;
    let r_box = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
    if !r.iter().all(|v| v.is_finite())
        || !r_box[2].is_finite()
        || !r_box[3].is_finite()
        || !(r[2] >= 0.0 && r[3] >= 0.0)
    {
        return false;
    }
    let c = [
        l.clip[0].max(l.limit[0]),
        l.clip[1].max(l.limit[1]),
        l.clip[2].min(l.limit[2]),
        l.clip[3].min(l.limit[3]),
    ];
    if !(c.iter().all(|v| v.is_finite()) && c[2] > c[0] && c[3] > c[1]) {
        return false;
    }
    let raw = [
        r_box[0].max(c[0]).max(-0.0),
        r_box[1].max(c[1]).max(-0.0),
        r_box[2].min(c[2]).min(viewport.0 as f32),
        r_box[3].min(c[3]).min(viewport.1 as f32),
    ];
    if !(raw[2] > raw[0] && raw[3] > raw[1]) {
        return false;
    }
    let vis = [raw[0].floor(), raw[1].floor(), raw[2].ceil(), raw[3].ceil()];
    if vis.map(f32::to_bits) != l.vis.map(f32::to_bits)
        || vis.map(f32::to_bits) != l.edges.map(f32::to_bits)
        || rect_of(vis).map(f32::to_bits) != rect.map(f32::to_bits)
    {
        return false;
    }
    let (_, width, height) = bucket_of(rect);
    let Some(t) = layers.targets.get(index).and_then(Option::as_ref) else {
        return false;
    };
    if width == 0
        || height == 0
        || t.cache.is_some()
        || t.blur.is_some()
        || t.shader.is_some()
        || t.texture.format() != renderer.layer_format()
        || t.texture.mip_level_count() != 1
        || t.texture.width() < width
        || t.texture.height() < height
    {
        return false;
    }
    let Some((sig, image_mask, spatial_mask)) = renderer.compute_layer_render_sig(index, rect, instances) else {
        return false;
    };
    if t.rendered_sig != Some(sig) || t.rendered_image_mask != image_mask || t.rendered_spatial_mask != spatial_mask {
        return false;
    }
    let ctx = descriptor::DescriptorCtx::from_renderer(renderer, staging);
    let unsubmitted_flush = renderer.uploads.unsubmitted_flush.load(Ordering::Acquire);
    crate::Renderer::target_render_confirmed(
        t,
        t.slab_slot.index(),
        ctx,
        &layers.slabs,
        unsubmitted_flush,
    )
}

impl Target {
    /// Clears uncached `Disposition::Render` skip-render metadata while preserving
    /// `encode_sync` residency confirmation for already-baked `Disposition::Cached` targets.
    #[inline]
    pub fn clear_uncached_render_reuse(&mut self) {
        self.rendered_sig = None;
        self.rendered_image_mask = 0;
        self.rendered_spatial_mask = spatial::EMPTY_MASK;
        self.skip_render = false;
    }

    #[inline]
    pub fn invalidate_render_reuse(&mut self) {
        self.clear_uncached_render_reuse();
        *self.mips_valid.get_mut() = false;
        *self.child_mip_degraded.get_mut() = false;
        self.encode_sync.invalidate();
    }
}

impl Layers {
    #[inline]
    pub(crate) fn on_image_content_bump(&mut self) {
        for t in self.targets.iter_mut().flatten() {
            if t.rendered_sig.is_some_and(|s| s.image_gen != 0) {
                t.invalidate_render_reuse();
            }
        }
        for p in &mut self.blur_atlas.pages {
            if p.rendered_image_mask != 0 {
                p.invalidate_render_reuse();
            }
        }
        self.scroll_fade_blur.invalidate_image_reuse();
    }

    #[inline]
    pub fn invalidate_all_render_reuse(&mut self) {
        for t in self.targets.iter_mut().flatten() {
            t.invalidate_render_reuse();
        }
        self.blur_atlas.invalidate_render_reuse();
        self.scroll_fade_blur.invalidate_render_reuse();
        self.drop_shadow.invalidate_render_reuse();
    }
}

impl LayersScanReuseFxExt for crate::Renderer {

    fn update_layer_render_reuse(
        &mut self,
        instances: &[Instance],
        staging: &rune_staging::Staging,
    ) {
        let ctx = self.descriptor_ctx(staging);
        self.layers.encode_tracker.prune_finished();
        let unsubmitted_flush = self.uploads.unsubmitted_flush.load(Ordering::Acquire);
        let Some(plan_len) = self.layers.fx.layers_ref().map(|fx| fx.plan.len()) else {
            return;
        };
        let mut states: SmallVec<u8, REUSE_STACK> = SmallVec::with_capacity(plan_len);
        let mut sigs: SmallVec<Option<ComputedSig>, REUSE_STACK> = SmallVec::with_capacity(plan_len);
        let mut pending_count = 0usize;
        let mut has_salvageable = false;
        // Pass 1: claim in-place confirmed hits and ancestor-skipped slots without overwriting
        // mismatched targets yet so shifted siblings can salvage them in Pass 2.
        for index in 0..plan_len {
            let rect = {
                let fx = self.layers.fx.layers_mut().unwrap();
                match fx.planner.dispositions.get(index).copied() {
                    Some(Disposition::Render { rect, cache: None }) => rect,
                    Some(Disposition::Cached { .. }) => {
                        if let Some(t) = fx.targets.get_mut(index).and_then(Option::as_mut) {
                            t.clear_uncached_render_reuse();
                        }
                        states.push(REUSE_OTHER);
                        sigs.push(None);
                        continue;
                    }
                    _ => {
                        if let Some(t) = fx.targets.get_mut(index).and_then(Option::as_mut) {
                            t.invalidate_render_reuse();
                        }
                        states.push(REUSE_OTHER);
                        sigs.push(None);
                        continue;
                    }
                }
            };
            let ancestor_skip = {
                let fx = self.layers.fx.layers_ref().unwrap();
                ancestor_marked_skip(&fx.plan, &states, index)
            };
            if ancestor_skip {
                if let Some(t) = self.layers.fx.layers_mut().unwrap().targets[index].as_mut() {
                    t.skip_render = true;
                }
                states.push(REUSE_SKIP);
                sigs.push(None);
                continue;
            }
            let sig_and_mask = self.compute_layer_render_sig(index, rect, instances);
            let layers = self.layers.fx.layers_mut().unwrap();
            if let Some(t) = layers.targets[index].as_mut() {
                if let Some((sig, image_mask, spatial_mask)) = sig_and_mask
                    && t.rendered_sig == Some(sig)
                    && t.rendered_image_mask == image_mask
                    && t.rendered_spatial_mask == spatial_mask
                    && Self::target_render_confirmed(t, t.slab_slot.index(), ctx, &layers.slabs, unsubmitted_flush)
                {
                    t.skip_render = true;
                    states.push(REUSE_SKIP);
                    sigs.push(None);
                } else {
                    if t.rendered_sig.is_some() && t.encode_sync.is_confirmed() {
                        has_salvageable = true;
                    }
                    pending_count += 1;
                    states.push(REUSE_PENDING);
                    sigs.push(sig_and_mask);
                }
            } else {
                states.push(REUSE_OTHER);
                sigs.push(None);
            }
        }
        if pending_count == 0 {
            return;
        }
        // Pass 2: swap matching confirmed targets across unclaimed `Render { cache: None }` slots
        // (e.g. ordinal shifts when a header layer appears or disappears). Each slot is marked
        // `REUSE_SKIP` immediately after swapping so two siblings never alias one physical target.
        let core = &mut self.layers;
        let layers = core.fx.layers_mut().unwrap();
        if has_salvageable && pending_count >= 2 {
            let bounded = pending_count > MAX_FULL_SALVAGE_PENDING;
            for index in 0..plan_len {
                if states[index] != REUSE_PENDING {
                    continue;
                }
                if ancestor_marked_skip(&layers.plan, &states, index) {
                    states[index] = REUSE_ANCESTOR_SKIP;
                    continue;
                }
                let Some((sig, image_mask, spatial_mask)) = sigs[index] else {
                    continue;
                };
                let Some(dst_t) = layers.targets[index].as_ref() else {
                    continue;
                };
                let (lo, hi) = if bounded {
                    (
                        index.saturating_sub(LARGE_SALVAGE_RADIUS),
                        index.saturating_add(LARGE_SALVAGE_RADIUS + 1).min(plan_len),
                    )
                } else {
                    (0, plan_len)
                };
                let donor = (lo..hi).find(|&src| {
                    src != index
                        && matches!(states[src], REUSE_PENDING | REUSE_ANCESTOR_SKIP)
                        && layers.targets[src].as_ref().is_some_and(|src_t| {
                            src_t.rendered_sig == Some(sig)
                                && src_t.rendered_image_mask == image_mask
                                && src_t.rendered_spatial_mask == spatial_mask
                                && targets_swappable_for_reuse(dst_t, src_t)
                                && Self::target_render_confirmed(
                                    src_t,
                                    src_t.slab_slot.index(),
                                    ctx,
                                    &layers.slabs,
                                    unsubmitted_flush,
                                )
                        })
                });
                if let Some(src) = donor {
                    layers.targets.swap(index, src);
                    if let Some(t) = layers.targets[index].as_mut() {
                        t.skip_render = true;
                    }
                    states[index] = REUSE_SKIP;
                }
            }
        }
        // Pass 3: invalidate displaced ancestor-skipped targets (refreshing their projection so a
        // later `sync_kept_layer_reuse` re-render never reuses a sibling's texture or rect) and
        // arm remaining unresolved targets for fresh encoding.
        for index in 0..plan_len {
            match states[index] {
                REUSE_ANCESTOR_SKIP => {
                    if let Some(t) = layers.targets[index].as_mut() {
                        t.invalidate_render_reuse();
                        t.skip_render = true;
                        if let Some(Disposition::Render { rect, .. }) =
                            layers.planner.dispositions.get(index).copied()
                        {
                            layers.slabs.write_projection_cached(
                                t.slab_slot.index(),
                                rect,
                                ctx,
                                &mut core.descriptor_commit,
                            );
                        }
                    }
                }
                REUSE_PENDING => {
                    if let Some(t) = layers.targets[index].as_mut() {
                        arm_target_sig(t, sigs[index], ctx);
                    }
                }
                _ => {}
            }
        }
    }

    /// Refreshes `skip_render` on the unchanged-layer fast path (`layers_kept == true`) so
    /// already-encoded uncached targets stay skipped while atlas/image/spatial/globals mutations
    /// re-render and re-seed their unconfirmed signature so reuse recovers once submitted.
    fn sync_kept_layer_reuse(&mut self, instances: &[Instance], staging: &rune_staging::Staging) {
        let format = self.layer_format();
        let srgb_blend = self.srgb_blend;
        let fade_stops = [
            hash_bits::f32_bits(self.fade_stops[0]),
            hash_bits::f32_bits(self.fade_stops[1]),
        ];
        let bindings = self.layers.bindings;
        let atlas_gen = self.layers.atlas_content_gen;
        let image_gen = self.layers.image_content_gen;
        let ctx = self.descriptor_ctx(staging);
        self.layers.encode_tracker.prune_finished();
        let unsubmitted_flush = self.uploads.unsubmitted_flush.load(std::sync::atomic::Ordering::Acquire);
        let Some(plan_len) = self.layers.fx.layers_ref().map(|fx| fx.plan.len()) else {
            return;
        };
        for index in 0..plan_len {
            let disp = self.layers.fx.layers_ref().unwrap().planner.dispositions.get(index).copied();
            match disp {
                Some(Disposition::Cached { .. }) => {
                    let core = &mut self.layers;
                    let layers = core.fx.layers_mut().unwrap();
                    if let Some(t) = layers.targets[index].as_ref() {
                        layers.slabs.reupload_quad_if_unconfirmed(t.slab_slot.index(), ctx, &mut core.descriptor_commit);
                    }
                }
                Some(Disposition::Render { rect, cache: None }) => {
                    let ancestor_skip = self.ancestor_skip_render(index);
                    let mut reseed = false;
                    let core = &mut self.layers;
                    let layers = core.fx.layers_mut().unwrap();
                    let Some(t) = layers.targets[index].as_mut() else { continue; };
                    let slot = t.slab_slot.index();
                    let confirmed = Self::target_render_confirmed(t, slot, ctx, &layers.slabs, unsubmitted_flush);
                    if ancestor_skip {
                        t.skip_render = true;
                    } else {
                        let expected_img = core.page_bindings.image_content_hash(t.rendered_image_mask, image_gen);
                        let expected_spatial = spatial::hash_slot_gens(&t.rendered_spatial_mask, self.uploads.spatial_slot_gens());
                        let valid = t.rendered_sig.is_some_and(|sig| {
                            sig.matches_format_and_srgb(format, srgb_blend)
                                && sig.fade_stops == fade_stops
                                && sig.bindings == bindings
                                && (sig.atlas_gen == 0 || sig.atlas_gen == atlas_gen)
                                && sig.image_gen == expected_img
                                && sig.spatial_hash == expected_spatial
                        });
                        if valid && confirmed {
                            t.skip_render = true;
                        } else if valid {
                            let cur = t.rendered_sig.map(|s| (s, t.rendered_image_mask, t.rendered_spatial_mask));
                            arm_target_sig(t, cur, ctx);
                        } else {
                            t.invalidate_render_reuse();
                            reseed = true;
                        }
                    }
                    if !t.skip_render {
                        layers.slabs.reupload_projection_if_unconfirmed(slot, ctx, &mut core.descriptor_commit);
                    }
                    layers.slabs.reupload_quad_if_unconfirmed(slot, ctx, &mut core.descriptor_commit);
                    if reseed {
                        let sig_and_mask = self.compute_layer_render_sig(index, rect, instances);
                        if let Some(t) = self.layers.fx.layers_mut().unwrap().targets[index].as_mut() {
                            arm_target_sig(t, sig_and_mask, ctx);
                        }
                    }
                }
                _ => {}
            }
        }
        let core = &mut self.layers;
        let fx = core.fx.layers_mut().unwrap();
        let active_pages = fx.blur_atlas.active_pages;
        for page_idx in 0..active_pages {
            let slot_idx = fx.blur_atlas.pages[page_idx].capture.slab_slot.index();
            let proj_ok = fx.slabs.projection_is_submitted(slot_idx, ctx);
            let page = &mut fx.blur_atlas.pages[page_idx];
            let valid = page.capture_valid
                && page.rendered_fade_stops == fade_stops
                && page.composite_binding == bindings;
            let confirmed = valid
                && proj_ok
                && page.encode_sync.is_confirmed()
                && !unsubmitted_flush
                && !ctx.device_lost
                && page.encoded_lost_gen == ctx.lost_gen
                && page.encoded_error_gen == ctx.error_gen;
            if confirmed {
                page.capture_mode = super::blur_atlas::PageCaptureMode::Skip;
                page.skip_blur = true;
            } else if valid {
                page.capture_mode = super::blur_atlas::PageCaptureMode::Full;
                page.skip_blur = false;
                page.encoded_lost_gen = ctx.lost_gen;
                page.encoded_error_gen = ctx.error_gen;
                page.encode_sync.invalidate();
                fx.slabs.reupload_projection_if_unconfirmed(
                    slot_idx,
                    ctx,
                    &mut core.descriptor_commit,
                );
            } else {
                page.invalidate_render_reuse();
                fx.slabs.reupload_projection_if_unconfirmed(
                    slot_idx,
                    ctx,
                    &mut core.descriptor_commit,
                );
            }
            for ts in fx.blur_atlas.pages[page_idx].tile_slots.iter().flatten() {
                if fx.blur_atlas.pages[page_idx].capture_mode != super::blur_atlas::PageCaptureMode::Skip {
                    fx.slabs.reupload_projection_if_unconfirmed(
                        ts.slab_slot.index(),
                        ctx,
                        &mut core.descriptor_commit,
                    );
                }
            }
        }
        fx.slabs.flush_cached(staging, ctx, &mut core.descriptor_commit);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersScanReuseFxExt {
    fn update_layer_render_reuse(&mut self, p0: &[Instance], p1: &rune_staging::Staging);
    fn sync_kept_layer_reuse(&mut self, p0: &[Instance], p1: &rune_staging::Staging);
}

impl LayersScanReusePrivFxExt for crate::Renderer {
    /// Computes the exact content fingerprint for an uncached isolated `Disposition::Render`
    /// layer, returning `None` when effects, native surfaces, custom shaders/masks/motion blur,
    /// or nested caches require a fresh offscreen render every frame.
    fn compute_layer_render_sig(
        &self,
        index: usize,
        rect: [f32; 4],
        instances: &[Instance],
    ) -> Option<ComputedSig> {
        let fx = self.layers.fx.layers_ref()?;
        let l = fx.plan[index];
        if l.cache.is_some()
            || !l.blur.is_finite()
            || l.shader.is_some()
            || l.mask.is_some()
            || l.motion_blur.is_some()
            || l.scroll_fade_blur.is_some()
            || l.drop_shadow.is_some()
            || !rect.iter().all(|v| v.is_finite())
        {
            return None;
        }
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
        for (child_idx, child) in fx.plan.iter().enumerate().skip(index + 1) {
            if child.begin >= l.end {
                break;
            }
            if child.cache.is_some()
                || !child.blur.is_finite()
                || child.shader.is_some()
                || child.mask.is_some()
                || child.motion_blur.is_some()
                || child.scroll_fade_blur.is_some()
                || child.drop_shadow.is_some()
            {
                return None;
            }
            // Fold each descendant's settled disposition, rect, effective blur sigma, and blend
            // mode (after breaker fallbacks and ancestor clip/support clamping) so changes to
            // breaker health or enclosing filter support invalidate the parent even when raw
            // instance bytes are unchanged.
            let disp = fx.planner.dispositions.get(child_idx).copied()?;
            let (disp_tag, disp_rect) = match disp {
                Disposition::Skip => (0u32, [0.0; 4]),
                Disposition::Inline => (1u32, [0.0; 4]),
                Disposition::InlineCutout(_) => (5u32, [0.0; 4]),
                Disposition::Render { rect, cache: None } => (2u32, rect),
                Disposition::Render { cache: Some(_), .. }
                | Disposition::Cached { .. }
                | Disposition::Tiled { .. }
                | Disposition::ScrollFadeBlur { .. }
                | Disposition::BlurAtlas { .. } => return None,
            };
            if !disp_rect.iter().all(|v| v.is_finite()) {
                return None;
            }
            let r = hash_bits::f32x4_bits(disp_rect);
            let words = [
                disp_tag,
                r[0],
                r[1],
                r[2],
                r[3],
                hash_bits::f32_bits(child.blur),
                u32::from(child.blend == Blend::PlusLighter)
                    | (u32::from(child.blend_mode.as_u8()) << 1),
            ];
            hash_bits::mix_words(&mut child_h1, &mut child_h2, &words);
        }
        let active_spatial = self.active_spatial_nodes();
        let mut spatial_mask = spatial::EMPTY_MASK;
        let opening_sid = instances[l.begin as usize].spatial_id();
        if opening_sid != 0 && !spatial::record_chain(opening_sid, active_spatial, &mut spatial_mask) {
            return None;
        }
        let slice = &instances[start..end];
        let mut image_mask = 0u64;
        let mut has_glyph = false;
        for inst in slice {
            let sid = inst.spatial_id();
            if sid != 0 && !spatial::record_chain(sid, active_spatial, &mut spatial_mask) {
                return None;
            }
            match inst.kind() {
                Some(Kind::Image) => {
                    image_mask |= 1u64 << (inst.params[0] as usize).min(63);
                }
                Some(Kind::Glyph) | None => {
                    has_glyph = true;
                }
                _ => {}
            }
        }
        let (mut h1, mut h2) = hash_bits::hash_instances(slice);
        hash_bits::mix_words(&mut h1, &mut h2, &[child_h1 as u32, (child_h1 >> 32) as u32, child_h2 as u32, (child_h2 >> 32) as u32]);
        let spatial_hash = if spatial::is_empty(&spatial_mask) {
            0
        } else {
            spatial::mix_and_hash(opening_sid, &spatial_mask, active_spatial, self.spatial_slot_gens(), &mut h1, &mut h2)
        };
        let flags = NonZeroU8::new(
            0x80 | u8::from(l.blend == Blend::PlusLighter)
                | LayerRenderSig::format_and_srgb_bits(self.layer_format(), self.srgb_blend)
                | (u8::from(l.mips) << 5),
        )
        .expect("0x80 sentinel is non-zero");
        Some((
            LayerRenderSig {
                rect_bits: hash_bits::f32x4_bits(rect),
                blur_bits: hash_bits::f32_bits(l.blur),
                flags,
                fade_stops: [
                    hash_bits::f32_bits(self.fade_stops[0]),
                    hash_bits::f32_bits(self.fade_stops[1]),
                ],
                bindings: self.layers.bindings,
                atlas_gen: if has_glyph { self.layers.atlas_content_gen } else { 0 },
                image_gen: self
                    .layers
                    .page_bindings
                    .image_content_hash(image_mask, self.layers.image_content_gen),
                len: slice.len() as u32,
                spatial_hash,
                hash: (h1, h2),
            },
            image_mask,
            spatial_mask,
        ))
    }

    fn ancestor_skip_render(&self, index: usize) -> bool {
        let Some(fx) = self.layers.fx.layers_ref() else { return false };
        let mut cur = fx.plan[index].parent;
        while let Some(p) = cur {
            if fx
                .targets
                .get(p)
                .and_then(Option::as_ref)
                .is_some_and(|t| t.skip_render)
            {
                return true;
            }
            cur = fx.plan[p].parent;
        }
        false
    }

    /// Marks uncached isolated targets whose exact encoded content fingerprint matches this
    /// frame (and their nested uncached descendants) with `skip_render = true` so fading or
    /// transforming unchanged control trees reuse their existing offscreen texture.
    #[inline]
    fn target_render_confirmed(
        t: &Target,
        slot: u32,
        ctx: descriptor::DescriptorCtx,
        slabs: &slab::LayerSlabs,
        unsubmitted_flush: bool,
    ) -> bool {
        t.encode_sync.is_confirmed()
            && crate::layers::filter::target_cache_ready(t)
            && !unsubmitted_flush
            && !ctx.device_lost
            && t.encoded_lost_gen == ctx.lost_gen
            && t.encoded_error_gen == ctx.error_gen
            && slabs.projection_is_submitted(slot, ctx)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersScanReusePrivFxExt {
    fn compute_layer_render_sig(&self, p0: usize, p1: [f32; 4], p2: &[Instance]) -> Option<ComputedSig>;
    fn ancestor_skip_render(&self, p0: usize) -> bool;
    fn target_render_confirmed(p0: &Target, p1: u32, p2: descriptor::DescriptorCtx, p3: &slab::LayerSlabs, p4: bool) -> bool;
}

#[cfg(test)]
#[path = "reuse_tests.rs"]
mod tests;
