//! Renderer-side scope and custom-draw exclusion context for precision [`prefix::UploadPrefixProof`]
//! validation in `write_instances`.

#![forbid(unsafe_code)]

use crate::Instance;

use super::Renderer;
use super::prefix::{self, PrefixExclusionRanges, PrefixScopeContext};

impl Renderer {
    /// Collects exact sorted, disjoint custom layer draw intervals from `self.layers`, returning
    /// `None` (hull fallback) on capacity overflow.
    fn collect_custom_draw_ranges(&self) -> PrefixExclusionRanges {
        let mut out = PrefixExclusionRanges::EMPTY;
        for l in &self.layers.plan {
            if l.shader.is_some()
                || l.mask.is_some()
                || l.motion_blur.is_some()
                || l.scroll_fade_blur.is_some()
                || l.drop_shadow.is_some()
            {
                out.push(l.begin as usize, l.end as usize + 1);
            }
        }
        let ly = &self.layers;
        for d in &ly.pending_shaders {
            out.push(d.layer_instance as usize, d.layer_instance as usize + 1);
        }
        for d in &ly.pending_masks {
            out.push(d.layer_instance as usize, d.layer_instance as usize + 1);
        }
        for d in &ly.pending_motion_blurs {
            out.push(d.layer_instance as usize, d.layer_instance as usize + 1);
        }
        for d in &ly.pending_scroll_fade_blurs {
            out.push(d.layer_instance as usize, d.layer_instance as usize + 1);
        }
        for d in &ly.pending_drop_shadows {
            out.push(d.layer_instance as usize, d.layer_instance as usize + 1);
        }
        for d in &ly.pending_render_effects {
            out.push(d.layer_instance as usize, d.layer_instance as usize + 1);
        }
        for d in &ly.pending_backdrop_filters {
            out.push(d.instance as usize, d.instance as usize + 1);
        }
        for d in &ly.effect_backdrops.pending {
            out.push(d.at as usize, d.at as usize + 1);
        }
        out.finalize();
        out
    }

    /// Collects exact sorted, disjoint baseline `Kind::Effect` / `Kind::BackdropBlur` intervals
    /// widened to any enclosing top-level `(begin, end + 1)` layer scope. Fails closed (overflow)
    /// whenever the baseline batch or scope tables are not synchronized with `held_len`.
    fn collect_baseline_effect_ranges(
        &self,
        held_len: usize,
        baseline_top_scopes: Option<&[(u32, u32)]>,
    ) -> PrefixExclusionRanges {
        let mut out = PrefixExclusionRanges::EMPTY;
        if !self.uploads.batched
            || self.count as usize != held_len
            || (self.backdrop_used && self.effects.is_empty())
            || (!self.layers.plan.is_empty() && baseline_top_scopes.is_none())
        {
            out.mark_overflow();
            return out;
        }
        let scopes = baseline_top_scopes.unwrap_or(&[]);
        for &(at, _) in &self.effects {
            let pos = scopes.partition_point(|&(_, end)| end < at);
            if let Some(&(begin, end)) = scopes.get(pos)
                && begin <= at
            {
                out.push(begin as usize, end as usize + 1);
            } else {
                out.push(at as usize, at as usize + 1);
            }
        }
        out.finalize();
        out
    }

    /// Validates an optional [`prefix::UploadPrefixProof`] against the current shadow baseline,
    /// renderer environment, and exact disjoint custom-draw / effect scope exclusions.
    pub(super) fn validate_upload_prefix(
        &self,
        proof: Option<&prefix::UploadPrefixProof>,
        is_ui: bool,
        shadow_view: Option<(&[Instance], Option<u64>)>,
        prefix_env: Option<&prefix::PrefixEnv>,
        instances: &[Instance],
    ) -> prefix::PrefixDecision {
        let Some(env) = prefix_env else {
            return prefix::PrefixDecision::NoCandidate;
        };
        let baseline_top_scopes =
            shadow_view.and_then(|(held, _)| self.layers.top_scopes_for(held.len()));
        let custom_ranges = self.collect_custom_draw_ranges();
        let effect_ranges = shadow_view
            .map(|(held, _)| self.collect_baseline_effect_ranges(held.len(), baseline_top_scopes));
        let effect_slice = effect_ranges.as_ref().and_then(|r| r.as_exact_slice());
        let baseline_layer_free = effect_slice.is_some()
            && shadow_view.is_some_and(|(held, _)| self.count as usize == held.len())
            && !self.uploads.has_layers
            && !self.uploads.flat_layers_active
            && self.layers.plan_is_empty();
        let ctx = PrefixScopeContext {
            custom_ranges: custom_ranges.as_exact_slice(),
            effect_ranges: effect_slice,
            baseline_layer_free,
        };
        prefix::validate_prefix_proof_with_context(
            proof,
            is_ui,
            shadow_view,
            self.uploads.shadow_stamp.as_ref(),
            env,
            baseline_top_scopes,
            Some(&ctx),
            instances,
            self.uploads.strict_prefix_check,
        )
    }
}
