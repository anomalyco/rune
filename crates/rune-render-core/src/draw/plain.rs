//! Plain-range and interleaved effect/backdrop-blur draw dispatch on [`Renderer`].

use super::culled::{index_in_runs, range_overlaps_runs};
#[cfg(any(feature = "partial-damage", test))]
use super::culled::{RestoreCulledRuns, take_matching_culled_runs};
use crate::pass::ActivePass;
use crate::{
    EffectBackdropHook, EffectPhase, EffectSite, Instance, Kind, Renderer, effect_mark,
};

impl Renderer {
    /// Draws a layer-free range of instances (plus interleaved native surfaces when `media` is
    /// enabled), stopping at any effect/backdrop-blur slot in `range`.
    #[doc(hidden)]
    pub fn draw_plain(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        range: std::ops::Range<u32>,
        target: Option<usize>,
        include_end: bool,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        #[cfg(any(feature = "partial-damage", test))]
        if target.is_none() && self.uploads.has_active_spatial_nodes() {
            let renderer_id = self.layers.descriptor_commit.renderer_id();
            if let Some(active) = take_matching_culled_runs(renderer_id) {
                let runs = std::sync::Arc::clone(&active.runs);
                let rect_idx = active.rect_idx;
                let _restore = RestoreCulledRuns(Some(active));
                if let Some(rect_runs) = runs.get(rect_idx) {
                    self.draw_plain_culled(pass, format, range, target, include_end, hook, rect_runs);
                    return;
                }
            }
        }
        self.draw_plain_inner(pass, format, range, target, include_end, hook, None);
    }

    /// Like [`Self::draw_plain`], classifying each unculled batch/segment across `range` so wide
    /// and compact pipeline selection matches an unculled draw, while emitting only the sub-ranges
    /// overlapping ascending disjoint `visible_runs` (and skipping off-run effects/blurs).
    #[cfg(any(feature = "partial-damage", test))]
    pub(crate) fn draw_plain_culled(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        range: std::ops::Range<u32>,
        target: Option<usize>,
        include_end: bool,
        hook: &mut EffectBackdropHook<'_>,
        visible_runs: &[std::ops::Range<u32>],
    ) {
        if visible_runs.is_empty() {
            return;
        }
        self.draw_plain_inner(pass, format, range, target, include_end, hook, Some(visible_runs));
    }

    fn draw_plain_inner(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        range: std::ops::Range<u32>,
        target: Option<usize>,
        include_end: bool,
        hook: &mut EffectBackdropHook<'_>,
        visible_runs: Option<&[std::ops::Range<u32>]>,
    ) {
        #[cfg(feature = "media")]
        {
            let mut cursor = range.start;
            if let Some(s) = &self.surfaces {
                for index in 0..s.len() {
                    let before = s.before_instance(index);
                    if before < range.start || before > range.end || (before == range.end && !include_end) {
                        continue;
                    }
                    if visible_runs.is_none_or(|vr| range_overlaps_runs(cursor..before, vr)) {
                        self.draw_with_effects_inner(pass, format, cursor..before, target, hook, visible_runs);
                    }
                    if visible_runs.is_none_or(|vr| vr.iter().any(|r| before >= r.start && before <= r.end)) {
                        match target {
                            None => s.draw_main(pass, index, format, self.layer_blend(target)),
                            Some(_) => s.draw_isolated(pass, index, format, self.layer_blend(target)),
                        }
                    }
                    cursor = before;
                }
            }
            if visible_runs.is_none_or(|vr| range_overlaps_runs(cursor..range.end, vr)) {
                self.draw_with_effects_inner(pass, format, cursor..range.end, target, hook, visible_runs);
            }
        }
        #[cfg(not(feature = "media"))]
        {
            let _ = include_end;
            if visible_runs.is_none_or(|vr| range_overlaps_runs(range.clone(), vr)) {
                self.draw_with_effects_inner(pass, format, range, target, hook, visible_runs);
            }
        }
    }

    /// `draw_instances`, split after each effect slot in `range` so `hook` runs at its place.
    pub fn draw_with_effects(&self, pass: &mut ActivePass<'_, '_>, format: rune_gpu::TextureFormat, range: std::ops::Range<u32>, target: Option<usize>, hook: &mut EffectBackdropHook<'_>) {
        self.draw_with_effects_inner(pass, format, range, target, hook, None);
    }

    fn draw_with_effects_inner(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        range: std::ops::Range<u32>,
        target: Option<usize>,
        hook: &mut EffectBackdropHook<'_>,
        visible_runs: Option<&[std::ops::Range<u32>]>,
    ) {
        let first = self.effects.partition_point(|(at, _)| *at < range.start);
        let end_idx = first + self.effects[first..].partition_point(|(at, _)| *at < range.end);
        let mut cursor = range.start;
        let mut i = first;
        while i < end_idx {
            let (at, instance) = &self.effects[i];
            if visible_runs.is_none_or(|vr| range_overlaps_runs(cursor..*at + 1, vr)) {
                let unscaled = pass.is_unscaled_viewport();
                self.draw_instances_inner(pass, format, cursor..*at + 1, target, range.end, unscaled, visible_runs);
            }
            cursor = *at + 1;
            if visible_runs.is_some_and(|vr| !index_in_runs(*at, vr)) {
                i += 1;
                continue;
            }
            if instance.kind() == Some(Kind::BackdropBlur) {
                self.draw_backdrop_blur(pass, format, *at, instance, target, range.end);
                i += 1;
                continue;
            }
            let (origin, size) = self.target_frame(target);
            let draw_cfg = self.effect_backdrop_at(*at);
            // A partial frame: a slot whose reach (bleed included) misses the rectangle it redraws
            // keeps its pixels.
            if draw_cfg.and_then(|d| d.rect_px).is_none()
                && let Some([bx, by, bw, bh]) = pass.bound()
            {
                let b = instance.layer_bounds();
                let (x0, y0, x1, y1) = (b[0] - origin[0], b[1] - origin[1], b[2] - origin[0], b[3] - origin[1]);
                if x1 <= bx as f32 || x0 >= bx.saturating_add(bw) as f32 || y1 <= by as f32 || y0 >= by.saturating_add(bh) as f32 {
                    i += 1;
                    continue;
                }
            }
            // Scissor to the slot's clip rectangle (and, for opted-in bounded backdrop slots, its
            // clipped screen-space copy rect so shaders can never sample stale uncopied texels).
            let outer = pass.scissor();
            let Some((scissor, copy_px)) = rune_paint::backdrop_math::slot_scissor(
                instance,
                draw_cfg,
                origin,
                size,
                outer,
                pass.bound(),
            ) else {
                i += 1;
                continue;
            };
            // Coalesce consecutive disjoint bounded slots sharing a planned batch into ONE
            // `ActivePass::split`, running all `EffectPhase::Backdrop` hooks before drawing each
            // member (and any clean intervening draws) in painter order.
            if instance.params[0] != 0.0
                && let Some(first_copy) = copy_px
                && let Some(batch_id) = self.effect_backdrop_batch_at(*at)
                && i + 1 < end_idx
                && self.effect_backdrop_batch_at(self.effects[i + 1].0) == Some(batch_id)
            {
                let mut members: Vec<(u32, &Instance, [u32; 4])> = Vec::with_capacity(4);
                let mut copy_rects: Vec<[f32; 4]> = Vec::with_capacity(4);
                members.push((*at, instance, scissor));
                copy_rects.push(first_copy);
                let mut j = i + 1;
                while j < end_idx {
                    let (nat, ninst) = &self.effects[j];
                    if ninst.kind() == Some(Kind::BackdropBlur)
                        || ninst.params[0] == 0.0
                        || self.effect_backdrop_batch_at(*nat) != Some(batch_id)
                    {
                        break;
                    }
                    let ndraw = self.effect_backdrop_at(*nat);
                    let in_bound = ndraw.and_then(|d| d.rect_px).is_some() || match pass.bound() {
                        Some([bx, by, bw, bh]) => {
                            let b = ninst.layer_bounds();
                            let (x0, y0, x1, y1) = (b[0] - origin[0], b[1] - origin[1], b[2] - origin[0], b[3] - origin[1]);
                            !(x1 <= bx as f32 || x0 >= bx.saturating_add(bw) as f32 || y1 <= by as f32 || y0 >= by.saturating_add(bh) as f32)
                        }
                        None => true,
                    };
                    if in_bound
                        && visible_runs.is_none_or(|vr| index_in_runs(*nat, vr))
                        && let Some((nscissor, Some(ncopy))) = rune_paint::backdrop_math::slot_scissor(
                            ninst,
                            ndraw,
                            origin,
                            size,
                            outer,
                            pass.bound(),
                        )
                    {
                        members.push((*nat, ninst, nscissor));
                        copy_rects.push(ncopy);
                    }
                    j += 1;
                }
                let backdrop = pass.split_for_backdrop_batch(
                    self,
                    &members,
                    format,
                    origin,
                    size,
                    target.is_some(),
                    Some(&copy_rects),
                    hook,
                );
                for (m_idx, &(mat, minstance, mscissor)) in members.iter().enumerate() {
                    if m_idx > 0 {
                        if visible_runs.is_none_or(|vr| range_overlaps_runs(cursor..mat + 1, vr)) {
                            let unscaled = pass.is_unscaled_viewport();
                            self.draw_instances_inner(pass, format, cursor..mat + 1, target, range.end, unscaled, visible_runs);
                        }
                        cursor = mat + 1;
                    }
                    pass.set_scissor(Some(mscissor), size);
                    hook(EffectPhase::Draw(pass), &EffectSite {
                        index: mat,
                        instance: minstance,
                        mark: effect_mark(minstance),
                        data: minstance.uv,
                        scale: minstance.params[3],
                        opacity: minstance.fill[3],
                        slant: minstance.border[2],
                        format,
                        origin,
                        size,
                        scissor: mscissor,
                        in_layer: target.is_some(),
                        srgb_blend: self.srgb_blend,
                        backdrop,
                        fade_stops: self.fade_stops,
                    });
                    pass.reset_render_state();
                    pass.mark_translucent();
                    pass.set_viewport(0.0, 0.0, size[0] as f32, size[1] as f32, 0.0, 1.0);
                    pass.set_scissor(outer, size);
                }
                i = j;
                continue;
            }
            let copy_single = copy_px.map(|r| [r]);
            let backdrop = if instance.params[0] != 0.0 {
                pass.split_for_backdrop(
                    self,
                    *at,
                    instance,
                    format,
                    origin,
                    size,
                    target.is_some(),
                    scissor,
                    copy_single.as_ref().map(|r| &r[..]),
                    hook,
                )
            } else {
                None
            };
            pass.set_scissor(Some(scissor), size);
            hook(EffectPhase::Draw(pass), &EffectSite { index: *at, instance, mark: effect_mark(instance), data: instance.uv, scale: instance.params[3],
                opacity: instance.fill[3], slant: instance.border[2], format, origin, size, scissor, in_layer: target.is_some(), srgb_blend: self.srgb_blend, backdrop, fade_stops: self.fade_stops });
            pass.reset_render_state();
            pass.mark_translucent();
            pass.set_viewport(0.0, 0.0, size[0] as f32, size[1] as f32, 0.0, 1.0);
            pass.set_scissor(outer, size);
            i += 1;
        }
        if visible_runs.is_none_or(|vr| range_overlaps_runs(cursor..range.end, vr)) {
            let unscaled = pass.is_unscaled_viewport();
            self.draw_instances_inner(pass, format, cursor..range.end, target, range.end, unscaled, visible_runs);
        }
    }
}
