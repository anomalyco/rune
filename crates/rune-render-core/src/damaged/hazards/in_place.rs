//! The renderer's in-place damage checks: non-spatial blockers, patched-slot checks, and the
//! armed and explicit rect checks that collect this frame's `BackdropBlur` hazards and compare
//! them (and the retained frame's hazards) against the dirty rects.

use super::{
    ArmedPrefixState, BlurHazard, BlurPrefix, FrameRenderMode, check_hazards_for_rects,
    check_patched_slots, f32_bits, f32x4_bits, max_blur_prefix_len, padded_edges_to_i32,
    prefix_matches_blurs,
};
use crate::damaged::cull::{effect_pixel_bounds, rect_union, u32_rect_to_i32};
use crate::damaged::{DamageState, INSTANCE_WORDS, Instance, Kind, MAX_RECTS, Renderer, lock};

impl Renderer {
    /// Clamps the armed `BackdropBlur` prefix check at `first_dirty_image` so an in-place
    /// `Pixels` update painted at or before a blur forces a whole-frame redraw when its rect
    /// overlaps that blur's `+3σ` sample region.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn note_armed_dirty_image(&self, instances: &[Instance], first_dirty_image: Option<usize>) {
        if first_dirty_image.is_some() {
            lock(&self.damage).record_armed_prefix_with_dirty_image(instances, first_dirty_image);
        }
    }

    fn hazard_render_mode(
        &self,
        size: (u32, u32),
        dst_copy_src: bool,
        allow_layer_redraw: bool,
    ) -> FrameRenderMode {
        FrameRenderMode {
            viewport_matches: self.layers.viewport == size,
            dst_copy_src,
            srgb_blend: self.srgb_blend,
            fade_stops: [f32_bits(self.fade_stops[0]), f32_bits(self.fade_stops[1])],
            allow_layer_redraw,
        }
    }

    /// Non-spatial blockers that always disallow retained partial redraw regardless of dirty rects.
    pub fn non_spatial_in_place(&self, slots: bool) -> Result<(), &'static str> {
        let blocked_effect = self
            .effects
            .iter()
            .any(|(_, i)| i.kind() != Some(Kind::BackdropBlur) && (!slots || i.params[0] != 0.0));
        if blocked_effect {
            return Err("effect");
        }
        #[cfg(feature = "media")]
        if self.surfaces.as_ref().is_some_and(|s| s.blocks_in_place()) {
            return Err("surface");
        }
        Ok(())
    }

    fn check_surface_hazards_for_rects(
        &self,
        rects: &[[i32; 4]],
        check_removed: bool,
    ) -> Result<(), &'static str> {
        #[cfg(not(feature = "media"))]
        {
            let _ = (rects, check_removed);
            Ok(())
        }
        #[cfg(feature = "media")]
        {
            let Some(s) = &self.surfaces else {
                return Ok(());
            };
            let changed = s.changed_before_instances();
            if !changed.is_empty() && !self.layers.plan.is_empty() {
                let sorted = changed.len() > 8 && changed.is_sorted();
                for l in &self.layers.plan {
                    let hit = if sorted {
                        let p = changed.partition_point(|&b| b <= l.begin);
                        p < changed.len() && changed[p] <= l.end
                    } else {
                        changed.iter().any(|&b| b > l.begin && b <= l.end)
                    };
                    if !hit {
                        continue;
                    }
                    if l.cache.is_some()
                        || l.blur > 0.0
                        || l.turn.is_some()
                        || l.shader.is_some()
                        || l.mask.is_some()
                        || l.motion_blur.is_some()
                        || l.scroll_fade_blur.is_some()
                        || l.drop_shadow.is_some()
                    {
                        return Err("surface");
                    }
                }
            }
            let covered = |sr: &[u32; 4]| {
                let r_i32 = [sr[0] as i32, sr[1] as i32, sr[2] as i32, sr[3] as i32];
                r_i32[2] <= r_i32[0] || r_i32[3] <= r_i32[1] || super::rect_covers(rects, &r_i32)
            };
            if !s.active_damage_rects().iter().all(covered) {
                return Err("surface");
            }
            if check_removed && !s.removed_damage_rects().iter().all(covered) {
                return Err("surface");
            }
            Ok(())
        }
    }

    /// Checks non-spatial blockers and `slots` against `instances` and active non-in-place layers.
    pub fn check_cycle_slots(
        &self,
        slots_ok: bool,
        slots: &[u32],
        instances: &[Instance],
    ) -> Result<(), &'static str> {
        self.non_spatial_in_place(slots_ok)?;
        check_patched_slots(slots, instances, None, &self.layers.hazards)
    }

    fn collect_blur_hazards(
        &self,
        size: (u32, u32),
        prev_pyramid: Option<(Option<u64>, usize)>,
        out: &mut Vec<BlurHazard>,
    ) -> Result<(), &'static str> {
        out.clear();
        let mut any_blur = false;
        let single_batch = self.is_backdrop_blur_single_batch();
        let w = size.0.min(i32::MAX as u32) as i32;
        let h = size.1.min(i32::MAX as u32) as i32;
        for &(at, ref inst) in &self.effects {
            if inst.kind() != Some(Kind::BackdropBlur) {
                continue;
            }
            let Some((target, _inline_clip)) = self.effect_target(at) else {
                continue;
            };
            any_blur = true;
            if !inst.rect.iter().all(|v| v.is_finite())
                || !inst.clip.iter().all(|v| v.is_finite())
                || !inst.params[0].is_finite()
                || inst.params[0] < 0.0
            {
                return Err("backdrop blur");
            }
            let enclosing = self
                .layers
                .enclosing_layer_sig_for_instance(at)
                .ok_or("backdrop blur")?;
            let Some(plan) = rune_paint::backdrop_math::plan_region(inst, self.layers.viewport) else {
                continue;
            };
            let clipped_rect = [
                inst.rect[0].max(inst.clip[0]),
                inst.rect[1].max(inst.clip[1]),
                (inst.rect[0] + inst.rect[2]).min(inst.clip[2]),
                (inst.rect[1] + inst.rect[3]).min(inst.clip[3]),
            ];
            let mut rect_bounds =
                padded_edges_to_i32(clipped_rect, 1.0, size).ok_or("backdrop blur")?;
            let mut bounds = padded_edges_to_i32(plan.region, 1.0, size).ok_or("backdrop blur")?;
            bounds = rect_union(bounds, effect_pixel_bounds(inst, w, h));
            if let Some(layer_idx) = target {
                let screen_rect = self
                    .layers
                    .transform_edges_to_screen(layer_idx, clipped_rect, true)
                    .ok_or("backdrop blur")?;
                rect_bounds = rect_union(
                    rect_bounds,
                    padded_edges_to_i32(screen_rect, 1.0, size).ok_or("backdrop blur")?,
                );
                let screen_edges = self
                    .layers
                    .transform_edges_to_screen(layer_idx, plan.region, true)
                    .ok_or("backdrop blur")?;
                let screen_bounds =
                    padded_edges_to_i32(screen_edges, 1.0, size).ok_or("backdrop blur")?;
                bounds = rect_union(bounds, screen_bounds);
            }
            let mut instance_words = [0u32; INSTANCE_WORDS];
            instance_words.copy_from_slice(bytemuck::cast_slice(std::slice::from_ref(inst)));
            let prepared = self.has_backdrop_blur_at(at);
            let cache_eligible = target.is_none() && single_batch && prepared;
            let pyramid_cached = cache_eligible
                && prev_pyramid.is_some_and(|(epoch, dirty_from)| {
                    (at as usize) < dirty_from
                        && epoch.is_some_and(|e| self.has_cached_backdrop_blur(at, self.format, e))
                });
            out.push(BlurHazard {
                at,
                rect_bounds,
                bounds,
                instance_words,
                region_bits: f32x4_bits(plan.region),
                has_fade: inst.fade != [0; 4],
                prepared,
                is_root: target.is_none(),
                enclosing,
                cache_eligible,
                pyramid_cached,
            });
        }
        if (any_blur && self.layers.viewport != size) || (!any_blur && self.has_backdrop_blur()) {
            return Err("backdrop blur");
        }
        Ok(())
    }

    pub fn check_i32_rects_in_place(
        &self,
        slots: bool,
        rects: &[[i32; 4]],
        size: (u32, u32),
        first_changed: Option<usize>,
    ) -> Result<(), &'static str> {
        self.non_spatial_in_place(slots)?;
        self.check_surface_hazards_for_rects(rects, true)?;
        let surface_first = self.first_changed_surface_before();
        let first_changed = match (first_changed, surface_first) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        let mut d = lock(&self.damage);
        let mut curr_blurs = std::mem::take(&mut d.hazard_scratch.blurs);
        let mode = self.hazard_render_mode(size, true, true);
        let hint = BlurPrefix {
            first_changed,
            allow_seed_halo: false,
        };
        let prev = d.retained.as_current().map(|k| &k.hazards);
        let prev_pyramid = prev.map(|p| (p.pyramid_epoch, p.pyramid_dirty_from));
        let res = self
            .collect_blur_hazards(size, prev_pyramid, &mut curr_blurs)
            .and_then(|()| {
                check_hazards_for_rects(prev, &curr_blurs, &self.layers.hazards, rects, mode, hint)
            });
        curr_blurs.clear();
        d.hazard_scratch.blurs = curr_blurs;
        d.sync_gauge();
        res
    }

    pub fn check_u32_rects_in_place(
        &self,
        slots: bool,
        rects: &[[u32; 4]],
        size: (u32, u32),
        first_changed: Option<usize>,
    ) -> Result<(), &'static str> {
        let count = rects.len().min(MAX_RECTS);
        let mut buf = [[0i32; 4]; MAX_RECTS];
        for (dst, &src) in buf[..count].iter_mut().zip(&rects[..count]) {
            *dst = u32_rect_to_i32(src);
        }
        self.check_i32_rects_in_place(slots, &buf[..count], size, first_changed)
    }

    /// Validates `d.armed` against non-spatial blockers, current frame hazards, and (when the
    /// retained texture is current) previous frame hazards. Snapshots hazards and the active blur
    /// instance prefix on catch-up whole frames, and updates the stored prefix when a partial
    /// frame changes instances before the last active blur.
    pub fn check_armed_in_place(
        &self,
        d: &mut DamageState,
        slots: bool,
        dst: &rune_gpu::Texture,
    ) -> Result<(), &'static str> {
        if d.scroll_blit.is_some() && slots {
            return Err("effect");
        }
        self.non_spatial_in_place(slots)?;
        let dst_size = (dst.width(), dst.height());
        let dst_copy_src = dst.usage().contains(rune_gpu::TextureUsages::COPY_SRC);
        let armed_count = d.armed.len().min(MAX_RECTS);
        let mut count = armed_count;
        let mut buf = [[0i32; 4]; MAX_RECTS + 2];
        for (dst, &src) in buf[..armed_count].iter_mut().zip(&d.armed[..armed_count]) {
            *dst = u32_rect_to_i32(src);
        }
        self.check_surface_hazards_for_rects(&buf[..armed_count], d.retained.is_current())?;
        if let Some(blit) = d.scroll_blit {
            buf[count] = blit.dst_rect_i32();
            buf[count + 1] = blit.src_rect_i32();
            #[cfg(feature = "media")]
            if self
                .surfaces
                .as_ref()
                .is_some_and(|s| s.any_draw_overlaps_i32(&buf[count..count + 2]))
            {
                return Err("surface");
            }
            count += 2;
        }
        let surface_first = self.first_changed_surface_before();
        let mut scratch = std::mem::take(&mut d.hazard_scratch);
        let mode = self.hazard_render_mode(dst_size, dst_copy_src, d.scroll_blit.is_none());
        let mut verified_prefix = false;
        let prev_pyramid = d.retained.as_current().map(|k| {
            let dirty_from = surface_first.map_or(k.hazards.pyramid_dirty_from, |sf| {
                k.hazards.pyramid_dirty_from.min(sf)
            });
            (k.hazards.pyramid_epoch, dirty_from)
        });
        let res = self
            .collect_blur_hazards(dst_size, prev_pyramid, &mut scratch.blurs)
            .and_then(|()| {
                let prev = d.retained.as_current().map(|k| &k.hazards);
                let hint = match (prev, scratch.state) {
                    (Some(p), ArmedPrefixState::Unchanged { common, count })
                        if count == self.count
                            && prefix_matches_blurs(&p.prefix, &scratch.blurs) =>
                    {
                        verified_prefix = true;
                        let eff = surface_first.map_or(common, |sf| common.min(sf));
                        BlurPrefix {
                            first_changed: Some(eff),
                            allow_seed_halo: false,
                        }
                    }
                    (Some(_), ArmedPrefixState::Changed { common, count })
                        if count == self.count
                            && prefix_matches_blurs(&scratch.pending_prefix, &scratch.blurs) =>
                    {
                        verified_prefix = true;
                        let eff = surface_first.map_or(common, |sf| common.min(sf));
                        BlurPrefix {
                            first_changed: Some(eff),
                            allow_seed_halo: false,
                        }
                    }
                    (None, ArmedPrefixState::Seed { count })
                        if count == self.count
                            && prefix_matches_blurs(&scratch.pending_prefix, &scratch.blurs) =>
                    {
                        verified_prefix = true;
                        BlurPrefix {
                            first_changed: surface_first,
                            allow_seed_halo: surface_first.is_none(),
                        }
                    }
                    _ => BlurPrefix::NONE,
                };
                check_hazards_for_rects(
                    prev,
                    &scratch.blurs,
                    &self.layers.hazards,
                    &buf[..count],
                    mode,
                    hint,
                )
            });
        if res.is_ok()
            && let Some((k, is_current)) = d.retained.as_allocated_mut()
        {
            let keep_len = max_blur_prefix_len(&scratch.blurs);
            if !is_current {
                k.hazards
                    .replace_from(&mut scratch.blurs, &self.layers.hazards.entries, mode);
                if verified_prefix {
                    std::mem::swap(&mut k.hazards.prefix, &mut scratch.pending_prefix);
                    k.hazards.prefix.truncate(keep_len);
                } else {
                    k.hazards.prefix.clear();
                }
            } else {
                if k.hazards.layers != self.layers.hazards.entries {
                    k.hazards.layers.clear();
                    k.hazards
                        .layers
                        .extend_from_slice(&self.layers.hazards.entries);
                }
                if let Some(sf) = surface_first {
                    k.hazards.pyramid_dirty_from = k.hazards.pyramid_dirty_from.min(sf);
                }
                if let ArmedPrefixState::Changed { common, .. } = scratch.state {
                    std::mem::swap(&mut k.hazards.blurs, &mut scratch.blurs);
                    k.hazards.pyramid_dirty_from = k.hazards.pyramid_dirty_from.min(common);
                    if verified_prefix {
                        std::mem::swap(&mut k.hazards.prefix, &mut scratch.pending_prefix);
                        k.hazards.prefix.truncate(keep_len);
                    } else {
                        k.hazards.prefix.clear();
                        k.hazards.pyramid_epoch = None;
                    }
                } else if !verified_prefix {
                    k.hazards.prefix.clear();
                    k.hazards.pyramid_epoch = None;
                }
            }
        }
        #[cfg(feature = "media")]
        if res.is_ok()
            && d.runs.is_some()
            && self
                .surfaces
                .as_ref()
                .is_some_and(|s| s.any_draw_overlaps_i32(&buf[..armed_count]))
        {
            let old_runs = d.runs.take();
            d.scratch.stash_runs(old_runs);
        }
        scratch.blurs.clear();
        scratch.reset_armed();
        d.hazard_scratch = scratch;
        d.sync_gauge();
        res
    }
}
