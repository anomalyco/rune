//! Opt-in bounded sub-rectangle backdrop copies and disjoint-slot split coalescing for
//! `El::effect_backdrop(true)` slots (`EffectBackdropDraw`).
//!
//! Ordinary `El::effect_backdrop(true)` slots emit no entry in `Renderer`'s sparse side-table
//! and keep full-target unbatched copies by default. Slots that opt into
//! `El::effect_backdrop_bounded(true)` or `El::effect_backdrop_rect(...)` clamp BOTH the
//! backdrop copy (`ActivePass::split`) AND `EffectPhase::Draw` to the slot's clipped
//! device-pixel copy rect so shaders can never sample stale uncopied texels. Consecutive
//! bounded slots that also opt into `El::effect_backdrop_coalesce(true)` coalesce into one
//! `ActivePass::split` whenever their clipped rects are pairwise disjoint and intervening draws
//! do not write into any batch member's rect.

#[cfg(feature = "media")]
use rune_alloc::SmallVec;

use crate::{Instance, Kind};
use rune_paint::backdrop_math::plan_effect_backdrop_batches_into;
pub use rune_paint::backdrop_math::{
    EffectBackdropDraw, EffectBackdropInput, EffectBackdropState, MAX_EFFECT_BACKDROP_BATCH,
    PlannedEffectBackdrop, plan_effect_backdrop_batches, slot_scissor, slot_unclipped_rect_px,
};

impl EffectBackdropFxExt for crate::Renderer {
    fn set_effect_backdrops(&mut self, draws: &[EffectBackdropDraw]) {
        if self.layers.effect_backdrops.pending.as_slice() == draws {
            return;
        }
        self.layers.effect_backdrops.pending.clear();
        self.layers.effect_backdrops.pending.extend_from_slice(draws);
        if !self.layers.effect_backdrops.pending.is_sorted_by_key(|d| d.at) {
            rune_core::sort::small_sort_unstable_by(
                &mut self.layers.effect_backdrops.pending,
                |a, b| a.at < b.at,
            );
        }
    }

    #[inline]
    fn effect_backdrop_at(&self, at: u32) -> Option<&EffectBackdropDraw> {
        let pending = &self.layers.effect_backdrops.pending;
        if pending.is_empty() {
            return None;
        }
        let idx = pending.binary_search_by_key(&at, |d| d.at).ok()?;
        pending.get(idx)
    }

    #[inline]
    fn effect_backdrop_batch_at(&self, at: u32) -> Option<u32> {
        let planned = &self.layers.effect_backdrops.planned;
        if planned.is_empty() {
            return None;
        }
        let idx = planned.binary_search_by_key(&at, |p| p.at).ok()?;
        Some(planned[idx].batch)
    }

    /// Pre-plans coalesced `ActivePass::split` batches for bounded `El::effect_backdrop_coalesce(true)`
    /// slots while `instances` are in hand during `prepare_inner_impl`. Zero work and zero
    /// allocations when no slot opts into coalescing.
    fn prepare_effect_backdrops(&mut self, instances: &[Instance], (vw, vh): (u32, u32)) {
        self.layers.effect_backdrops.planned.clear();
        if vw == 0
            || vh == 0
            || self.effects.is_empty()
            || !self.layers.effect_backdrops.pending.iter().any(|d| d.coalesce)
        {
            return;
        }
        const INLINE_EFFECT_INPUTS: usize = 8;
        let mut inline_inputs = [EffectBackdropInput {
            at: 0,
            target: None,
            region_px: [0.0; 4],
            coalesce: false,
        }; INLINE_EFFECT_INPUTS];
        let mut inline_len = 0usize;
        let mut spilled_inputs: Vec<EffectBackdropInput> = Vec::new();
        for &(at, ref inst) in &self.effects {
            if inst.kind() != Some(Kind::Effect) || inst.params[0] == 0.0 {
                continue;
            }
            let Some(draw) = self.effect_backdrop_at(at) else { continue };
            if !draw.coalesce {
                continue;
            }
            let Some((target, inline_clip)) = self.effect_target(at) else { continue };
            let (origin, size) = self.target_frame(target);
            let outer = inline_clip.and_then(|ic| {
                if !ic.iter().all(|v| v.is_finite()) || !origin.iter().all(|v| v.is_finite()) {
                    return None;
                }
                let edge = |v: f32, o: f32, max: u32| ((v - o).clamp(0.0, max as f32) as u32).min(max);
                let x0 = edge(ic[0].floor(), origin[0], size[0]);
                let y0 = edge(ic[1].floor(), origin[1], size[1]);
                let x1 = edge(ic[2].ceil(), origin[0], size[0]);
                let y1 = edge(ic[3].ceil(), origin[1], size[1]);
                (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
            });
            if inline_clip.is_some() && outer.is_none() {
                continue;
            }
            let Some((_, Some(region_px))) = slot_scissor(inst, Some(draw), origin, size, outer, None) else {
                continue;
            };
            let item = EffectBackdropInput {
                at,
                target,
                region_px,
                coalesce: true,
            };
            if !spilled_inputs.is_empty() {
                spilled_inputs.push(item);
            } else if inline_len < INLINE_EFFECT_INPUTS {
                inline_inputs[inline_len] = item;
                inline_len += 1;
            } else {
                spilled_inputs.reserve(INLINE_EFFECT_INPUTS * 2);
                spilled_inputs.extend_from_slice(&inline_inputs);
                spilled_inputs.push(item);
            }
        }
        let inputs: &[EffectBackdropInput] = if spilled_inputs.is_empty() {
            &inline_inputs[..inline_len]
        } else {
            &spilled_inputs
        };
        if inputs.len() < 2 {
            return;
        }
        #[cfg(feature = "media")]
        let surface_positions: SmallVec<u32, 8> = self
            .surfaces
            .as_ref()
            .map(|s| (0..s.len()).map(|i| s.before_instance(i)).collect())
            .unwrap_or_default();
        #[cfg(not(feature = "media"))]
        let surface_positions: [u32; 0] = [];
        let fx = self.layers.fx.as_deref();
        let planned = &mut self.layers.effect_backdrops.planned;
        let mut batch_id = 0u32;
        plan_effect_backdrop_batches_into(
            inputs,
            instances,
            &surface_positions,
            &|begin| fx.and_then(|b| b.layer_step_at(begin)),
            &mut |group| {
                if group.len() < 2 {
                    return;
                }
                for &idx in group {
                    planned.push(PlannedEffectBackdrop { at: inputs[idx].at, batch: batch_id });
                }
                batch_id = batch_id.saturating_add(1);
            },
        );
        if !self.layers.effect_backdrops.planned.is_sorted_by_key(|p| p.at) {
            rune_core::sort::small_sort_unstable_by(
                &mut self.layers.effect_backdrops.planned,
                |a, b| a.at < b.at,
            );
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait EffectBackdropFxExt {
    fn set_effect_backdrops(&mut self, p0: &[EffectBackdropDraw]);
    fn effect_backdrop_at(&self, p0: u32) -> Option<&EffectBackdropDraw>;
    fn effect_backdrop_batch_at(&self, p0: u32) -> Option<u32>;
    fn prepare_effect_backdrops(&mut self, p0: &[Instance], p1: (u32, u32));
}

#[cfg(test)]
#[path = "effect_backdrop_tests.rs"]
mod tests;