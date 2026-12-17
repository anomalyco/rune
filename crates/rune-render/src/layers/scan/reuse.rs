//! Reuse of encoded offscreen layer targets across frames.

use std::num::NonZeroU8;

use super::{Blend, Disposition, Instance, Kind, LayerRenderSig, Layers, Renderer, Target, descriptor, slab};
use crate::hash_bits;

impl Target {
    /// Clears uncached `Disposition::Render` skip-render metadata while preserving
    /// `encode_sync` residency confirmation for already-baked `Disposition::Cached` targets.
    #[inline]
    pub fn clear_uncached_render_reuse(&mut self) {
        self.rendered_sig = None;
        self.rendered_image_mask = 0;
        self.skip_render = false;
    }

    #[inline]
    pub fn invalidate_render_reuse(&mut self) {
        self.clear_uncached_render_reuse();
        self.encode_sync.invalidate();
    }
}

impl Layers {
    #[inline]
    pub fn bump_atlas_content_gen(&mut self) {
        self.atlas_content_gen = self.atlas_content_gen.wrapping_add(1);
        if self.atlas_content_gen == 0 {
            self.atlas_content_gen = 1;
        }
        self.blur_atlas.invalidate_render_reuse();
    }

    /// Bumps both `atlas_structural_gen` and `atlas_content_gen` when a glyph/outline atlas
    /// undergoes a structural mutation (page grow/shrink/reset/rebind/eviction) that invalidates
    /// existing UVs or bind groups.
    #[inline]
    pub fn bump_atlas_structural_gen(&mut self) {
        self.atlas_structural_gen = self.atlas_structural_gen.wrapping_add(1);
        if self.atlas_structural_gen == 0 {
            self.atlas_structural_gen = 1;
        }
        self.bump_atlas_content_gen();
    }

    #[inline]
    pub fn bump_image_content_gen(&mut self) {
        self.image_content_gen = self.image_content_gen.wrapping_add(1);
        if self.image_content_gen == 0 {
            self.image_content_gen = 1;
        }
        self.bump_all_image_content_versions();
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

    /// Advances only `image_structural_gen` when a structural image-atlas page mutation
    /// (drop, unbind, resize/recreate, compaction, relocation, or ring rotation) already updates
    /// per-page `image_content_gen` separately.
    #[inline]
    pub fn bump_image_structural_gen_only(&mut self) {
        self.image_structural_gen = self.image_structural_gen.wrapping_add(1);
        if self.image_structural_gen == 0 {
            self.image_structural_gen = 1;
        }
    }

    /// Bumps both `image_structural_gen` and `image_content_gen` when the image atlas undergoes a
    /// structural mutation (page drop, unbind, resize/recreate, compaction, relocation, clear, or
    /// prune) that invalidates existing UVs or bind groups.
    #[inline]
    pub fn bump_image_structural_gen(&mut self) {
        self.bump_image_structural_gen_only();
        self.bump_image_content_gen();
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
        let unsubmitted_flush = self.uploads.unsubmitted_flush.load(std::sync::atomic::Ordering::Acquire);
        for index in 0..self.layers.plan.len() {
            let rect = match self.layers.planner.dispositions.get(index).copied() {
                Some(Disposition::Render { rect, cache: None }) => rect,
                Some(Disposition::Cached { .. }) => {
                    if let Some(t) = self.layers.targets.get_mut(index).and_then(Option::as_mut) {
                        t.clear_uncached_render_reuse();
                    }
                    continue;
                }
                _ => {
                    if let Some(t) = self.layers.targets.get_mut(index).and_then(Option::as_mut) {
                        t.invalidate_render_reuse();
                    }
                    continue;
                }
            };
            if self.ancestor_skip_render(index) {
                if let Some(t) = self.layers.targets[index].as_mut() { t.skip_render = true; }
                continue;
            }
            let sig_and_mask = self.compute_layer_render_sig(index, rect, instances);
            let layers = &mut self.layers;
            if let Some(t) = layers.targets[index].as_mut() {
                let (sig, image_mask) = match sig_and_mask { Some((s, m)) => (Some(s), m), None => (None, 0) };
                if sig.is_some()
                    && t.rendered_sig == sig
                    && Self::target_render_confirmed(t, t.slab_slot.index(), ctx, &layers.slabs, unsubmitted_flush)
                {
                    t.skip_render = true;
                } else {
                    t.skip_render = false;
                    t.rendered_sig = sig;
                    t.rendered_image_mask = image_mask;
                    t.encoded_lost_gen = ctx.lost_gen;
                    t.encoded_error_gen = ctx.error_gen;
                    t.encode_sync.invalidate();
                }
            }
        }
    }

    /// Refreshes `skip_render` on the unchanged-layer fast path (`layers_kept == true`) so
    /// already-encoded uncached targets stay skipped while atlas/image/globals mutations or
    /// unconfirmed descriptors (e.g. held/late-submitted encoders) re-upload and re-render.
    fn sync_kept_layer_reuse(&mut self, staging: &rune_staging::Staging) {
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
        for index in 0..self.layers.plan.len() {
            match self.layers.planner.dispositions.get(index).copied() {
                Some(Disposition::Cached { .. }) => {
                    let layers = &mut self.layers;
                    if let Some(t) = layers.targets[index].as_ref() {
                        layers.slabs.reupload_quad_if_unconfirmed(t.slab_slot.index(), ctx, &mut layers.descriptor_commit);
                    }
                }
                Some(Disposition::Render { cache: None, .. }) => {
                    let ancestor_skip = self.ancestor_skip_render(index);
                    let layers = &mut self.layers;
                    let Some(t) = layers.targets[index].as_mut() else { continue; };
                    let slot = t.slab_slot.index();
                    let confirmed = Self::target_render_confirmed(t, slot, ctx, &layers.slabs, unsubmitted_flush);
                    if ancestor_skip {
                        t.skip_render = true;
                    } else {
                        let expected_img = layers.page_bindings.image_content_hash(t.rendered_image_mask, image_gen);
                        let valid = t.rendered_sig.is_some_and(|sig| {
                            sig.matches_format_and_srgb(format, srgb_blend)
                                && sig.fade_stops == fade_stops
                                && sig.bindings == bindings
                                && (sig.atlas_gen == 0 || sig.atlas_gen == atlas_gen)
                                && sig.image_gen == expected_img
                        });
                        if valid && confirmed {
                            t.skip_render = true;
                        } else if valid {
                            t.skip_render = false;
                            t.encoded_lost_gen = ctx.lost_gen;
                            t.encoded_error_gen = ctx.error_gen;
                            t.encode_sync.invalidate();
                        } else {
                            t.invalidate_render_reuse();
                        }
                    }
                    if !t.skip_render {
                        layers.slabs.reupload_projection_if_unconfirmed(slot, ctx, &mut layers.descriptor_commit);
                    }
                    layers.slabs.reupload_quad_if_unconfirmed(slot, ctx, &mut layers.descriptor_commit);
                }
                _ => {}
            }
        }
        let active_pages = self.layers.blur_atlas.active_pages;
        for page_idx in 0..active_pages {
            let slot_idx = self.layers.blur_atlas.pages[page_idx].capture.slab_slot.index();
            let proj_ok = self.layers.slabs.projection_is_submitted(slot_idx, ctx);
            let page = &mut self.layers.blur_atlas.pages[page_idx];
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
                self.layers.slabs.reupload_projection_if_unconfirmed(
                    slot_idx,
                    ctx,
                    &mut self.layers.descriptor_commit,
                );
            } else {
                page.invalidate_render_reuse();
                self.layers.slabs.reupload_projection_if_unconfirmed(
                    slot_idx,
                    ctx,
                    &mut self.layers.descriptor_commit,
                );
            }
            for ts in self.layers.blur_atlas.pages[page_idx].tile_slots.iter().flatten() {
                if self.layers.blur_atlas.pages[page_idx].capture_mode != super::blur_atlas::PageCaptureMode::Skip {
                    self.layers.slabs.reupload_projection_if_unconfirmed(
                        ts.slab_slot.index(),
                        ctx,
                        &mut self.layers.descriptor_commit,
                    );
                }
            }
        }
        self.layers.slabs.flush_cached(staging, ctx, &mut self.layers.descriptor_commit);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersScanReuseFxExt {
    fn update_layer_render_reuse(&mut self, p0: &[Instance], p1: &rune_staging::Staging);
    fn sync_kept_layer_reuse(&mut self, p0: &rune_staging::Staging);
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
    ) -> Option<(LayerRenderSig, u64)> {
        let l = self.layers.plan[index];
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
        for (child_idx, child) in self.layers.plan.iter().enumerate().skip(index + 1) {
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
            let disp = self.layers.planner.dispositions.get(child_idx).copied()?;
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
        let slice = &instances[start..end];
        let mut image_mask = 0u64;
        let mut has_glyph = false;
        for inst in slice {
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
        hash_bits::mix_words(
            &mut h1,
            &mut h2,
            &[
                child_h1 as u32,
                (child_h1 >> 32) as u32,
                child_h2 as u32,
                (child_h2 >> 32) as u32,
            ],
        );
        let flags = NonZeroU8::new(
            0x80 | u8::from(l.blend == Blend::PlusLighter)
                | LayerRenderSig::format_and_srgb_bits(self.layer_format(), self.srgb_blend),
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
                hash: (h1, h2),
            },
            image_mask,
        ))
    }

    fn ancestor_skip_render(&self, index: usize) -> bool {
        let mut cur = self.layers.plan[index].parent;
        while let Some(p) = cur {
            if self
                .layers
                .targets
                .get(p)
                .and_then(Option::as_ref)
                .is_some_and(|t| t.skip_render)
            {
                return true;
            }
            cur = self.layers.plan[p].parent;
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
            && !unsubmitted_flush
            && !ctx.device_lost
            && t.encoded_lost_gen == ctx.lost_gen
            && t.encoded_error_gen == ctx.error_gen
            && slabs.projection_is_submitted(slot, ctx)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersScanReusePrivFxExt {
    fn compute_layer_render_sig(&self, p0: usize, p1: [f32; 4], p2: &[Instance]) -> Option<(LayerRenderSig, u64)>;
    fn ancestor_skip_render(&self, p0: usize) -> bool;
    fn target_render_confirmed(p0: &Target, p1: u32, p2: descriptor::DescriptorCtx, p3: &slab::LayerSlabs, p4: bool) -> bool;
}

#[cfg(test)]
#[path = "reuse_tests.rs"]
mod tests;
