//! Unchanged layer-plan reuse validation (`Renderer::can_keep_unchanged_layers`).

use super::LayersScanSuperFxExt as _;
use super::super::fx_ext::{LayersBlurAtlasPlanFxExt as _, LayersDescriptorFxExt as _};
use super::super::plan::{bucket_of, rect_of};
use super::*;

mod stationary;

#[inline]
fn intersect_clip(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

#[inline]
fn clip_non_empty(c: [f32; 4]) -> bool {
    c.iter().all(|v| v.is_finite()) && c[2] > c[0] && c[3] > c[1]
}

#[inline]
fn rect_covers(outer: [f32; 4], inner: [f32; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
}

#[inline]
fn floor_ceil_rect(c: [f32; 4]) -> [f32; 4] {
    [c[0].floor(), c[1].floor(), c[2].ceil(), c[3].ceil()]
}

impl LayersScanKeepFxExt for crate::Renderer {

    /// Returns `true` when the cached layer plan, targets, and pipelines remain valid for a
    /// same-length frame whose changed instances did not touch any layer scope.
    fn can_keep_unchanged_layers(
        &self,
        instance_len: usize,
        viewport: (u32, u32),
        staging: &rune_staging::Staging,
    ) -> bool {
        self.can_keep_unchanged_layers_inner(instance_len, viewport, staging, false)
    }

    /// Reuses the cached layer plan in `O(#layers)` when `same_layer_structure` holds and every
    /// layer overlapping `first_changed..` is a pure `Disposition::Inline` scissor scope whose
    /// marker remains inline and visibly intersects its effective clip. Updates moved inline
    /// scissor clips in `O(#layers)` when the entire plan is inline-only, and fails closed on
    /// any structural, offscreen, blur, mask, opacity, blend, transform, cutout, or `Skip` change.
    fn try_keep_inline_only_layers(
        &mut self,
        instances: &[Instance],
        viewport: (u32, u32),
        staging: &rune_staging::Staging,
        first_changed: usize,
    ) -> bool {
        let all_inline = self.layers.fx.layers_ref().is_some_and(|fx| {
            !fx.plan.is_empty()
                && fx.planner.dispositions.len() == fx.plan.len()
                && fx
                    .planner
                    .dispositions
                    .iter()
                    .all(|&d| d == Disposition::Inline)
        });
        if !self.can_keep_unchanged_layers_inner(instances.len(), viewport, staging, all_inline) {
            return false;
        }
        let Some(layers) = self.layers.fx.layers_ref() else {
            return false;
        };
        let viewport_changed = self.layers.viewport != viewport
            || layers.plan_guard.is_some_and(|g| g.viewport != viewport);
        if viewport_changed && !all_inline {
            return false;
        }
        let check_from = if viewport_changed { 0 } else { first_changed };
        if all_inline
            && (self.layers.hazards.has_shader
                || self.layers.hazards.non_finite
                || !self.layers.hazards.entries.is_empty()
                || !self.layers.hazards.scopes.is_empty()
                || !self.layers.blur_cohort.is_empty()
                || layers.blur_atlas.has_active()
                || !layers.scroll_fade_blur.active.is_empty()
                || !layers.drop_shadow.active.is_empty()
                || !layers.tiled.active.is_empty()
                || !layers.inline_cutouts.is_empty()
                || layers.targets.iter().any(Option::is_some))
        {
            return false;
        }
        // Match `scan_layer_instance`'s `.max(-l.support)` with `support == 0.0` (`-0.0`).
        let old_vp_clip = [-0.0, -0.0, self.layers.viewport.0 as f32, self.layers.viewport.1 as f32];
        let vp_clip = [-0.0, -0.0, viewport.0 as f32, viewport.1 as f32];
        let mut any_clip_changed = false;
        let mut any_vis_changed = false;
        // Preorder DFS guarantees `parent < child`, so one parent-first pass computes effective
        // clips in `O(#layers)` with zero heap allocation up to 64 layers.
        const INLINE_CLIP_STACK: usize = 64;
        let mut eff_stack = [NO_CLIP; INLINE_CLIP_STACK];
        let mut eff_overflow: Vec<[f32; 4]> = Vec::new();
        let mut vis_stack = [[0.0; 4]; INLINE_CLIP_STACK];
        let mut vis_overflow: Vec<[f32; 4]> = Vec::new();
        for (i, l) in layers.plan.iter().enumerate() {
            if (l.end as usize) < check_from {
                continue;
            }
            if layers.planner.dispositions[i] != Disposition::Inline
                || l.planned != Planned::Inline
                || l.begin >= l.end
                || (l.end as usize) >= instances.len()
            {
                return false;
            }
            let inst = &instances[l.begin as usize];
            let end_inst = &instances[l.end as usize];
            if end_inst.kind() != Some(Kind::LayerEnd)
                || !crate::upload::occlude::is_pure_inline_layer_marker(inst)
                || !clip_non_empty(inst.clip)
                || !is_scissor_clip(inst.clip, inst.fade)
            {
                return false;
            }
            let clip_changed = inst.clip.map(f32::to_bits) != l.clip.map(f32::to_bits);
            if clip_changed {
                if !all_inline {
                    return false;
                }
                any_clip_changed = true;
            }
            let limit = match l.parent {
                None => NO_CLIP,
                Some(p) => {
                    if p >= i || (layers.plan[p].end as usize) < check_from {
                        return false;
                    }
                    if p < INLINE_CLIP_STACK {
                        eff_stack[p]
                    } else {
                        eff_overflow[p - INLINE_CLIP_STACK]
                    }
                }
            };
            let my_eff = intersect_clip(inst.clip, limit);
            if i < INLINE_CLIP_STACK {
                eff_stack[i] = my_eff;
            } else {
                let idx = i - INLINE_CLIP_STACK;
                if eff_overflow.len() <= idx {
                    eff_overflow.resize(idx + 1, NO_CLIP);
                }
                eff_overflow[idx] = my_eff;
            }
            let eff = intersect_clip(my_eff, vp_clip);
            if !clip_non_empty(eff) {
                return false;
            }
            // `scan_layer_instance` initializes `edges` from `inst.rect` and only grows it via
            // child unions. Requiring `inst.rect` itself to intersect `eff` guarantees `vis` is
            // non-empty, so `prepare_layers_inner` would keep `Disposition::Inline` (never `Skip`).
            let r = inst.rect;
            let r_box = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
            if !r.iter().all(|v| v.is_finite())
                || !(r[2] > 0.0 && r[3] > 0.0)
                || !(r_box[2] > eff[0]
                    && r_box[0] < eff[2]
                    && r_box[3] > eff[1]
                    && r_box[1] < eff[3])
            {
                return false;
            }
            let exact_vis = if l.free
                || l.cache.is_some()
                || l.support != 0.0
                || !r_box[2].is_finite()
                || !r_box[3].is_finite()
            {
                None
            } else if rect_covers(r_box, eff) {
                let v = floor_ceil_rect(eff);
                clip_non_empty(v).then_some(v)
            } else if (l.end as usize) < first_changed {
                let old_eff = intersect_clip(intersect_clip(l.clip, l.limit), old_vp_clip);
                let integral = eff.iter().all(|v| v.fract() == 0.0)
                    && old_eff.iter().all(|v| v.fract() == 0.0);
                let preserved = integral
                    && (eff[0] >= old_eff[0] || l.vis[0] > old_eff[0])
                    && (eff[1] >= old_eff[1] || l.vis[1] > old_eff[1])
                    && (eff[2] <= old_eff[2] || l.vis[2] < old_eff[2])
                    && (eff[3] <= old_eff[3] || l.vis[3] < old_eff[3]);
                preserved
                    .then(|| intersect_clip(l.vis, eff))
                    .filter(|&v| clip_non_empty(v))
            } else {
                None
            };
            let Some(v) = exact_vis else {
                return false;
            };
            if v.map(f32::to_bits) != l.vis.map(f32::to_bits)
                || v.map(f32::to_bits) != l.edges.map(f32::to_bits)
            {
                any_vis_changed = true;
            }
            if i < INLINE_CLIP_STACK {
                vis_stack[i] = v;
            } else {
                let idx = i - INLINE_CLIP_STACK;
                if vis_overflow.len() <= idx {
                    vis_overflow.resize(idx + 1, [0.0; 4]);
                }
                vis_overflow[idx] = v;
            }
        }
        if any_clip_changed || viewport_changed || any_vis_changed {
            let fx = self.layers.fx.layers_mut().unwrap();
            for i in 0..fx.plan.len() {
                let l = fx.plan[i];
                if (l.end as usize) < check_from {
                    continue;
                }
                let clip = instances[l.begin as usize].clip;
                let limit = match l.parent {
                    None => NO_CLIP,
                    Some(p) => {
                        let pl = fx.plan[p];
                        intersect_clip(pl.clip, pl.limit)
                    }
                };
                let vis = if i < INLINE_CLIP_STACK {
                    vis_stack[i]
                } else {
                    vis_overflow[i - INLINE_CLIP_STACK]
                };
                fx.plan[i].clip = clip;
                fx.plan[i].limit = limit;
                fx.plan[i].vis = vis;
                fx.plan[i].edges = vis;
            }
        }
        if viewport_changed {
            self.layers.viewport = viewport;
            let guard = self.layer_plan_guard_with_lost(instances.len(), viewport, staging.lost());
            self.layers.fx.layers_mut().unwrap().plan_guard = Some(guard);
        }
        true
    }

    /// Reuses the cached layer plan when `layers_touched` matches pure inline scissor scopes,
    /// plain translated elided `Disposition::Cached` layers, unchanged confirmed
    /// `Disposition::Render { cache: None }` or `Disposition::ScrollFadeBlur` layers, or
    /// stationary elided `Disposition::Tiled` layers.
    fn try_keep_touched_layers(
        &mut self,
        instances: &[Instance],
        viewport: (u32, u32),
        staging: &rune_staging::Staging,
        first_changed: usize,
    ) -> bool {
        self.try_keep_inline_only_layers(instances, viewport, staging, first_changed)
            || self.try_keep_translated_cached_layers(instances, viewport, staging, first_changed)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersScanKeepFxExt {
    fn can_keep_unchanged_layers(&self, p0: usize, p1: (u32, u32), p2: &rune_staging::Staging) -> bool;
    fn try_keep_inline_only_layers(&mut self, p0: &[Instance], p1: (u32, u32), p2: &rune_staging::Staging, p3: usize) -> bool;
    fn try_keep_touched_layers(&mut self, p0: &[Instance], p1: (u32, u32), p2: &rune_staging::Staging, p3: usize) -> bool;
}

impl LayersScanKeepPrivFxExt for crate::Renderer {
    /// Reuses the cached layer plan when `same_layer_structure` holds, the viewport is unchanged,
    /// and every layer overlapping `first_changed..` is a stationary `Inline`, elided `Tiled`,
    /// unchanged confirmed `Render { cache: None }` or `ScrollFadeBlur`, or a plain elided
    /// `Cached` layer translating within `<= 1 px` of `Target::content_size` and its prior rect
    /// in the same allocation bucket. Fails closed without mutating `self`.
    fn try_keep_translated_cached_layers(
        &mut self,
        instances: &[Instance],
        viewport: (u32, u32),
        staging: &rune_staging::Staging,
        first_changed: usize,
    ) -> bool {
        if self.layers.viewport != viewport
            || !self.can_keep_unchanged_layers_inner(instances.len(), viewport, staging, false)
        {
            return false;
        }
        let Some(layers) = self.layers.fx.layers_ref() else {
            return false;
        };
        let vp_clip = [-0.0_f32, -0.0_f32, viewport.0 as f32, viewport.1 as f32];
        const MOVED_STACK: usize = 16;
        type MovedCached = (usize, (u64, u64), [f32; 4], [f32; 4], [f32; 4]);
        let mut moved_stack = [(0usize, (0u64, 0u64), [0.0; 4], [0.0; 4], [0.0; 4]); MOVED_STACK];
        let mut moved_len = 0usize;
        let mut moved_overflow: Vec<MovedCached> = Vec::new();
        let mut sfb_updates = stationary::SfbHazardUpdates::new();
        let mut any_kept = false;
        let mut verified_end = 0u32;
        for (i, l) in layers.plan.iter().enumerate() {
            if (l.end as usize) < first_changed || (l.begin < verified_end && l.end < verified_end) {
                continue;
            }
            if l.begin >= l.end
                || (l.end as usize) >= instances.len()
                || l.planned != Planned::Inline
            {
                return false;
            }
            let inst = &instances[l.begin as usize];
            let end_inst = &instances[l.end as usize];
            if inst.kind() != Some(Kind::Layer) || end_inst.kind() != Some(Kind::LayerEnd) {
                return false;
            }
            match layers.planner.dispositions[i] {
                Disposition::Inline => {
                    if !crate::upload::occlude::is_pure_inline_layer_marker(inst)
                        || l.free
                        || l.cache.is_some()
                        || l.support != 0.0
                        || inst.clip.map(f32::to_bits) != l.clip.map(f32::to_bits)
                        || !clip_non_empty(inst.clip)
                        || !is_scissor_clip(inst.clip, inst.fade)
                    {
                        return false;
                    }
                    let eff = intersect_clip(intersect_clip(l.clip, l.limit), vp_clip);
                    if !clip_non_empty(eff) {
                        return false;
                    }
                    let r = inst.rect;
                    let r_box = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
                    if !r.iter().all(|v| v.is_finite())
                        || !r_box[2].is_finite()
                        || !r_box[3].is_finite()
                        || !(r[2] > 0.0 && r[3] > 0.0)
                        || !rect_covers(r_box, eff)
                    {
                        return false;
                    }
                    let v = floor_ceil_rect(eff);
                    if !clip_non_empty(v)
                        || v.map(f32::to_bits) != l.vis.map(f32::to_bits)
                        || v.map(f32::to_bits) != l.edges.map(f32::to_bits)
                    {
                        return false;
                    }
                    any_kept = true;
                }
                Disposition::Cached {
                    rect: old_rect,
                    cache: Some(key),
                } => {
                    if l.begin + 1 != l.end
                        || l.cache != Some(key)
                        || l.free
                        || l.turn.is_some()
                        || l.blur != 0.0
                        || l.support != 0.0
                        || l.hole != [0.0; 4]
                        || l.shader.is_some()
                        || l.mask.is_some()
                        || l.motion_blur.is_some()
                        || l.scroll_fade_blur.is_some()
                        || l.drop_shadow.is_some()
                        || l.render_effect.is_some()
                        || l.fade_stops.is_some()
                        || !l.parent.is_none_or(|p| {
                            p < i && layers.planner.dispositions[p] == Disposition::Inline
                        })
                        || inst.params[3] != 1.0
                        || (unpack_u64_f32(inst.radii), unpack_u64_f32(inst.uv)) != key
                        || inst.clip.map(f32::to_bits) != l.clip.map(f32::to_bits)
                        || inst.fade != l.fade
                        || policy::sanitize_layer_opacity(inst.fill[3]).to_bits()
                            != l.opacity.to_bits()
                        || inst.layer_blend() != l.blend
                        || inst.layer_blend_mode() != l.blend_mode
                        || inst.layer_isolated() != l.isolated
                        || inst.layer_filter() != l.filter
                        || inst.layer_mips() != l.mips
                        || layer_blur::sigma(inst.params[2]) != 0.0
                        || inst.layer_transform().is_some()
                        || inst.layer_fade_stops().is_some()
                    {
                        return false;
                    }
                    let r = inst.rect;
                    if !r.iter().all(|v| v.is_finite()) {
                        return false;
                    }
                    let e = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
                    if !e[2].is_finite() || !e[3].is_finite() || !(e[2] > e[0] && e[3] > e[1]) {
                        return false;
                    }
                    let Some(content_size) = layers
                        .targets
                        .get(i)
                        .and_then(Option::as_ref)
                        .filter(|t| t.cache == Some(key) && crate::layers::filter::target_cache_ready(t))
                        .map(|t| t.content_size)
                    else {
                        return false;
                    };
                    let new_edges = floor_ceil_rect(e);
                    let new_rect = rect_of(new_edges);
                    if !(new_rect[2] > 0.0 && new_rect[3] > 0.0)
                        || !(content_size[0] > 0.0 && content_size[1] > 0.0)
                        || !content_size.iter().all(|v| v.is_finite())
                        || (new_rect[2] - content_size[0]).abs() > 1.0
                        || (new_rect[3] - content_size[1]).abs() > 1.0
                        || (new_rect[2] - old_rect[2]).abs() > 1.0
                        || (new_rect[3] - old_rect[3]).abs() > 1.0
                        || bucket_of(new_rect).0 != bucket_of(old_rect).0
                    {
                        return false;
                    }
                    let c = intersect_clip(l.clip, l.limit);
                    if !clip_non_empty(c) {
                        return false;
                    }
                    let raw_vis = intersect_clip(intersect_clip(e, c), vp_clip);
                    if !clip_non_empty(raw_vis) {
                        return false;
                    }
                    let new_vis = floor_ceil_rect(raw_vis);
                    if !clip_non_empty(new_vis) {
                        return false;
                    }
                    any_kept = true;
                    if new_rect.map(f32::to_bits) != old_rect.map(f32::to_bits)
                        || new_edges.map(f32::to_bits) != l.edges.map(f32::to_bits)
                        || new_vis.map(f32::to_bits) != l.vis.map(f32::to_bits)
                    {
                        let entry = (i, key, new_rect, new_edges, new_vis);
                        if moved_len < MOVED_STACK {
                            moved_stack[moved_len] = entry;
                            moved_len += 1;
                        } else {
                            moved_overflow.push(entry);
                        }
                    }
                }
                Disposition::Render { rect, cache: None } => {
                    if !super::reuse::can_keep_unchanged_render_layer(
                        self, i, rect, instances, viewport, staging,
                    ) {
                        return false;
                    }
                    verified_end = l.end;
                    any_kept = true;
                }
                Disposition::ScrollFadeBlur { rect } => {
                    match stationary::can_keep_stationary_scroll_fade_blur(
                        self, layers, i, rect, instances, vp_clip, first_changed,
                    ) {
                        Some(stationary::ScrollFadeKeep::Unchanged) => verified_end = l.end,
                        Some(stationary::ScrollFadeKeep::InteriorChanged(u)) => sfb_updates.push(u),
                        None => return false,
                    }
                    any_kept = true;
                }
                Disposition::Tiled { rect } => {
                    if !stationary::can_keep_stationary_tiled_layer(
                        self, layers, i, rect, inst, vp_clip,
                    ) {
                        return false;
                    }
                    any_kept = true;
                }
                _ => return false,
            }
        }
        if !any_kept {
            return false;
        }
        sfb_updates.apply(&mut self.layers.hazards);
        let ctx = self.descriptor_ctx(staging);
        let stamp = self.layers.fx.layers_ref().unwrap().frame_stamp;
        for &(i, key, new_rect, new_edges, new_vis) in
            moved_stack[..moved_len].iter().chain(&moved_overflow)
        {
            {
                let fx = self.layers.fx.layers_mut().unwrap();
                fx.plan[i].edges = new_edges;
                fx.plan[i].vis = new_vis;
                fx.planner.dispositions[i] = Disposition::Cached {
                    rect: new_rect,
                    cache: Some(key),
                };
                if let Some(t) = fx.targets[i].as_mut() {
                    t.last_used = stamp;
                }
            }
            self.write_layer_quad(i, new_rect, true, ctx);
        }
        true
    }

    fn all_active_formats_satisfy(
        &self,
        mut check: impl FnMut(rune_gpu::TextureFormat) -> bool,
    ) -> bool {
        check(self.layer_format())
            && check(self.format)
            && self.extra.iter().all(|(f, _)| check(*f))
            && self.layers.explicit_formats.iter().all(|f| check(*f))
    }

    fn can_keep_unchanged_layers_inner(
        &self,
        instance_len: usize,
        viewport: (u32, u32),
        staging: &rune_staging::Staging,
        ignore_guard_viewport: bool,
    ) -> bool {
        let Some(layers) = self.layers.fx.layers_ref() else {
            return false;
        };
        let core = &self.layers;
        let ctx = self.descriptor_ctx(staging);
        let has_retained_effects = !core.pending_masks.is_empty()
            || !core.pending_scroll_fade_blurs.is_empty()
            || !layers.tiled.active.is_empty()
            || !layers.inline_cutouts.is_empty()
            || layers.blur_atlas.has_active();
        if layers.plan.is_empty()
            || layers.targets.len() != layers.plan.len()
            || layers.planner.dispositions.len() != layers.plan.len()
            || !core.pending_shaders.is_empty()
            || !core.pending_motion_blurs.is_empty()
            || !core.pending_drop_shadows.is_empty()
            || !core.pending_render_effects.is_empty()
            || !core.pending_masks.is_sorted_by_key(|m| m.layer_instance)
            || !core
                .pending_scroll_fade_blurs
                .is_sorted_by_key(|m| m.layer_instance)
            || (has_retained_effects && ctx.device_lost)
            || self.breakers.checking()
            || core
                .element_shaders
                .as_ref()
                .is_some_and(element_shader::Cache::checking)
            || layers.has_pending_cache_renders()
            || layers.tiled.has_deferred_resize()
            || !layers.plan_guard.is_some_and(|g| {
                let expected =
                    self.layer_plan_guard_with_lost(instance_len, viewport, staging.lost());
                g == expected
                    || (ignore_guard_viewport && g.matches_ignoring_viewport(expected))
            })
        {
            return false;
        }
        let any_plus_lighter = layers.plan.iter().any(|l| l.blend == Blend::PlusLighter);
        let [vw_bits, vh_bits] = [(viewport.0 as f32).to_bits(), (viewport.1 as f32).to_bits()];
        let srgb_bits = (self.srgb_blend as u8 as f32).to_bits();
        let dither_bits = (self.dither_mask() as f32).to_bits();
        let stops_valid = |t: &Target, stops: Option<[f32; 2]>| match stops {
            None => t.composite_globals_state == CompositeGlobalsState::Main,
            Some(s) => {
                t.composite_globals_state == CompositeGlobalsState::Custom
                    && t.composite_globals.as_ref().is_some_and(|(_, c)| {
                        *c != [u32::MAX; 8]
                            && [c[0], c[1], c[3], c[4], c[6], c[7]]
                                == [vw_bits, vh_bits, dither_bits, srgb_bits, s[0].to_bits(), s[1].to_bits()]
                    })
            }
        };
        let unsubmitted_flush = (layers.blur_atlas.has_active()
            || !layers.scroll_fade_blur.active.is_empty())
            && self.uploads.unsubmitted_flush.load(std::sync::atomic::Ordering::Acquire);
        let mut checked_blur_pages = 0u64;
        let mut any_target = false;
        let mut tiled_count = 0usize;
        let mut sfb_count = 0usize;
        for (i, l) in layers.plan.iter().enumerate() {
            if l.shader.is_some()
                || l.motion_blur.is_some()
                || l.drop_shadow.is_some()
                || l.render_effect.is_some()
                || (l.mask.is_some() && l.scroll_fade_blur.is_some())
            {
                return false;
            }
            let disp = layers.planner.dispositions[i];
            match disp {
                Disposition::Skip | Disposition::Inline => continue,
                Disposition::InlineErase if layers.blend_pipelines.iter().any(|&(f, m, _)| f == self.layer_format() && m == BlendMode::DstOut) => continue,
                Disposition::InlineErase => return false,
                Disposition::InlineCutout(slot) => {
                    let Some(cutout_cache) = layers.cutout.as_ref() else {
                        return false;
                    };
                    if l.fade_stops.is_some()
                        || !cutout_cache.is_confirmed_for(ctx)
                        || layers
                            .inline_cutouts
                            .get(slot as usize)
                            .is_none_or(|d| d.layer_instance != l.begin)
                        || !self.all_active_formats_satisfy(|fmt| cutout_cache.get(fmt).is_some())
                    {
                        return false;
                    }
                    continue;
                }
                Disposition::Render { cache: Some(_), .. }
                | Disposition::Cached { cache: None, .. } => return false,
                Disposition::BlurAtlas { .. } => {
                    if l.fade_stops.is_some()
                        || !self.can_keep_blur_atlas_layer(i, ctx, unsubmitted_flush, &mut checked_blur_pages)
                    {
                        return false;
                    }
                    any_target = true;
                }
                Disposition::Tiled { .. } => {
                    if l.mask.is_some() || l.scroll_fade_blur.is_some() || l.fade_stops.is_some() {
                        return false;
                    }
                    let Some(al) = layers.tiled.get(i) else {
                        return false;
                    };
                    if !al.complete
                        || al.tiles.is_empty()
                        || l.cache != Some((al.node, al.sig))
                        || !al.tiles.iter().all(|tile| {
                            !tile.needs_render
                                && tile.target.cache == Some((al.node, al.sig))
                                && tile.target.binding == core.bindings
                                && layers.slabs.quad_has_bytes(tile.target.slab_slot.index())
                                && layers
                                    .slabs
                                    .quad_is_confirmed(tile.target.slab_slot.index(), ctx)
                        })
                    {
                        return false;
                    }
                    tiled_count += 1;
                    any_target = true;
                }
                Disposition::ScrollFadeBlur { .. } => {
                    let Some(sfb_idx) = l.scroll_fade_blur else {
                        return false;
                    };
                    let Some(draw) = core.pending_scroll_fade_blurs.get(sfb_idx) else {
                        return false;
                    };
                    if l.mask.is_some() || l.fade_stops.is_some() || draw.layer_instance != l.begin
                    {
                        return false;
                    }
                    let Some(active) = layers.scroll_fade_blur.get(i) else {
                        return false;
                    };
                    if !active.strips.iter().any(Option::is_some)
                        || active.exempt_ranges != draw.exempt_ranges
                        || !active.strips.iter().flatten().all(|st| {
                            st.skip_render
                                && st.src.binding == core.bindings
                                && st.composite_binding == core.bindings
                                && st.sync_confirmed(ctx, unsubmitted_flush)
                                && layers
                                    .slabs
                                    .projection_is_confirmed(st.src.slab_slot.index(), ctx)
                                && st.descriptors_confirmed(ctx)
                        })
                    {
                        return false;
                    }
                    let Some(pipelines) = layers.scroll_fade_blur.pipelines.as_ref() else {
                        return false;
                    };
                    if pipelines.get_pass1(self.layer_format()).is_none()
                        || !self.all_active_formats_satisfy(|fmt| {
                            pipelines.get_pass2(fmt, l.blend_mode).is_some()
                                && pipelines.get_pass2(fmt, BlendMode::Normal).is_some()
                                && (!any_plus_lighter
                                    || pipelines.get_pass2(fmt, BlendMode::PlusLighter).is_some())
                        })
                    {
                        return false;
                    }
                    sfb_count += 1;
                    any_target = true;
                }
                Disposition::Cached {
                    cache: Some(key), ..
                } => {
                    if l.scroll_fade_blur.is_some() {
                        return false;
                    }
                    any_target = true;
                    if !layers.targets[i].as_ref().is_some_and(|t| {
                        t.cache == Some(key)
                            && crate::layers::filter::target_cache_ready(t)
                            && stops_valid(t, l.fade_stops)
                            && layers.slabs.quad_has_bytes(t.slab_slot.index())
                    }) {
                        return false;
                    }
                }
                Disposition::Render { cache: None, .. } => {
                    if l.scroll_fade_blur.is_some() {
                        return false;
                    }
                    any_target = true;
                    if !layers.targets[i].as_ref().is_some_and(|t| {
                        let slot = t.slab_slot.index();
                        t.cache.is_none()
                            && t.shader.is_none()
                            && stops_valid(t, l.fade_stops)
                            && layers.slabs.projection_has_bytes(slot)
                            && layers.slabs.quad_has_bytes(slot)
                            && (l.blur == 0.0
                                || (t
                                    .blur
                                    .as_ref()
                                    .is_some_and(|bl| layers.blur_pool.ready_for(bl))
                                    && layers.slabs.projection_is_confirmed(slot, ctx)))
                    }) {
                        return false;
                    }
                }
            }
            if let Some(mask_idx) = l.mask {
                let Some(mask_cache) = layers.mask.as_ref() else {
                    return false;
                };
                if !mask_cache.is_confirmed_for(ctx)
                    || core
                        .pending_masks
                        .get(mask_idx)
                        .is_none_or(|m| m.layer_instance != l.begin)
                    || !self.all_active_formats_satisfy(|fmt| {
                        mask_cache.get(fmt, l.blend_mode).is_some()
                            && mask_cache.get(fmt, BlendMode::Normal).is_some()
                            && (!any_plus_lighter
                                || mask_cache.get(fmt, BlendMode::PlusLighter).is_some())
                    })
                {
                    return false;
                }
            }
            let uses_standard_composite =
                l.mask.is_none() && !matches!(disp, Disposition::ScrollFadeBlur { .. });
            if (l.blend == Blend::PlusLighter && core.additive.is_none())
                || (l.blur > 0.0 && layers.blur.is_none())
                || (uses_standard_composite
                    && l.uses_filtered_composite()
                    && layers.filtered_affine.as_ref().is_none_or(crate::layers::filter::FilteredAffinePipelines::is_unavailable))
                || (l.mips
                    && matches!(disp, Disposition::Render { .. } | Disposition::Cached { .. })
                    && (layers.mipmap_gen.is_none() || layers.mip_sampler.is_none()))
                || (uses_standard_composite
                    && !l.uses_filtered_composite()
                    && matches!(
                        l.turn,
                        Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_))
                    )
                    && layers.affine.is_none())
                || (uses_standard_composite
                    && !l.uses_filtered_composite()
                    && !l.blend_mode.is_normal()
                    && layers.blend_pipelines.is_empty())
            {
                return false;
            }
        }
        if tiled_count != layers.tiled.active.len()
            || sfb_count != layers.scroll_fade_blur.active.len()
        {
            return false;
        }
        if !any_target {
            return true;
        }
        let has_fmt = |f| layers.pipelines.iter().any(|(pf, _)| *pf == f);
        has_fmt(self.layer_format())
            && has_fmt(self.format)
            && self.extra.iter().all(|(f, _)| has_fmt(*f))
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersScanKeepPrivFxExt {
    fn all_active_formats_satisfy(&self, p0: impl FnMut(rune_gpu::TextureFormat) -> bool) -> bool;
    fn can_keep_unchanged_layers_inner(&self, p0: usize, p1: (u32, u32), p2: &rune_staging::Staging, p3: bool) -> bool;
    fn try_keep_translated_cached_layers(&mut self, p0: &[Instance], p1: (u32, u32), p2: &rune_staging::Staging, p3: usize) -> bool;
}

#[cfg(test)]
#[path = "keep_tests.rs"]
mod keep_tests;
