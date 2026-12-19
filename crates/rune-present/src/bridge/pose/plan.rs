//! Single-layer GPU pose arming validation on [`PresentBridge`].

use super::super::PresentBridge;
use super::super::latch::used;
use crate::composite::sample_outer_clip_px;
use crate::frame::PresentedFrame;
use crate::pose::{
    ArmedPoseLayer, POSE_MAX_ARMED_LAYERS, POSE_MAX_CHROME_QUADS, POSE_MAX_STATIONARY_SPANS,
    PoseChromeQuad, PosePlan, PoseRejectReason, compute_pose_projection, evaluate_plan_fade,
    outer_clip_to_integer_scissor, stationary_spans_valid,
};
use crate::types::{CompositingMode, sanitize_scale};

impl PresentBridge {
    /// Validates whether the current committed scene can arm the single-layer GPU pose-only fast
    /// path, returning the initial arming [`PosePlan`] and [`ArmedPoseLayer`] on success.
    #[inline]
    pub fn plan_arm_single_layer(
        &self,
        frame: &PresentedFrame,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
    ) -> Result<(ArmedPoseLayer, PosePlan), PoseRejectReason> {
        if !used() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        self.plan_arm_single_layer_cold(frame, target_size_px, atlas_epoch, binding_epoch)
    }

    #[cold]
    #[inline(never)]
    fn plan_arm_single_layer_cold(
        &self,
        frame: &PresentedFrame,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
    ) -> Result<(ArmedPoseLayer, PosePlan), PoseRejectReason> {
        if self.contents.is_empty() || frame.layers.is_empty() {
            return Err(if !self.last_fallback_poses.is_empty() {
                PoseRejectReason::UnsupportedSubtree
            } else {
                PoseRejectReason::NoArmedLayer
            });
        }
        if self.contents.len() > POSE_MAX_ARMED_LAYERS || frame.layers.len() > POSE_MAX_ARMED_LAYERS
        {
            return Err(PoseRejectReason::MultipleRetainedLayers);
        }
        let content = &self.contents[0];
        let sample = &frame.layers[0];
        if sample.id != content.layer_id {
            return Err(PoseRejectReason::GenerationMismatch);
        }
        if sample.compositing != CompositingMode::Direct {
            return Err(PoseRejectReason::NonDirectCompositing);
        }
        if !sample.is_visible() {
            return Err(PoseRejectReason::EmptyOrClippedOut);
        }
        if content.painted_coverage.fixed_viewport_box
            && (sample.snapped_translation.x != 0.0 || sample.snapped_translation.y != 0.0)
        {
            return Err(PoseRejectReason::NonDirectCompositing);
        }
        content
            .painted_coverage
            .validate_direct_pose(content.instances.len())?;
        if sample.populated_scroll.is_some()
            && !content
                .painted_coverage
                .covers_scroll_offset(sample.snapped_scroll_offset, sample.local_bounds.size())
        {
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }
        if !content
            .painted_coverage
            .threshold_bounds
            .admits(f64::from(sample.scroll_offset.y))
        {
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }
        if let Some(cert) = &content.virtual_window {
            if !cert.validate_static(content.root_node, frame.viewport, frame.dpi_scale) {
                return Err(PoseRejectReason::GenerationMismatch);
            }
            let vp_size = sample.local_bounds.size();
            if !cert.admits_scroll_offset(
                f64::from(sample.scroll_offset.x),
                f64::from(sample.scroll_offset.y),
                vp_size,
            ) || !cert.admits_visual_scroll_offset(
                f64::from(sample.snapped_scroll_offset.x),
                f64::from(sample.snapped_scroll_offset.y),
                vp_size,
            ) {
                return Err(PoseRejectReason::OutsidePaintedCoverage);
            }
        }
        let Some(outer_clip_px) = sample_outer_clip_px(sample, frame.viewport, frame.dpi_scale)
        else {
            return Err(PoseRejectReason::EmptyOrClippedOut);
        };
        let scissor_px = outer_clip_to_integer_scissor(outer_clip_px, target_size_px)?;
        if content.scroll_fade.is_some() && !content.painted_coverage.fixed_viewport_box {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }
        let (fade_count, fade_quads, rows_scissor_top_px) =
            evaluate_plan_fade(content.scroll_fade, sample.scroll_offset.y, scissor_px);
        let prefix_end = content.z_slot.min(self.base_instances.len());
        let retained_len = content.instances.len();
        let Some(total) = self
            .base_instances
            .len()
            .checked_add(retained_len)
            .and_then(|v| v.checked_add(usize::from(fade_count)))
        else {
            return Err(PoseRejectReason::ResourceBudgetExceeded);
        };
        let (Ok(prefix_u32), Ok(retained_u32), Ok(total_u32)) = (
            u32::try_from(prefix_end),
            u32::try_from(retained_len),
            u32::try_from(total),
        ) else {
            return Err(PoseRejectReason::ResourceBudgetExceeded);
        };
        let (Some(suffix_shift), Some(retained_end)) = (
            retained_u32.checked_add(u32::from(fade_count)),
            prefix_u32.checked_add(retained_u32),
        ) else {
            return Err(PoseRejectReason::ResourceBudgetExceeded);
        };
        let (chrome, chrome_count) = match &content.scroll_chrome {
            Some(sc) => {
                if let Some(base_slot) = sc.base_thumb_slot {
                    let Some(actual) = self.base_instances.get(base_slot as usize) else {
                        return Err(PoseRejectReason::UnsupportedSubtree);
                    };
                    if sc
                        .thumb_template
                        .is_none_or(|t| bytemuck::bytes_of(&t) != bytemuck::bytes_of(actual))
                    {
                        return Err(PoseRejectReason::UnsupportedSubtree);
                    }
                }
                let (quads, count, _) = sc.build_pose_quads(
                    prefix_u32,
                    suffix_shift,
                    total_u32,
                    sample.scroll_offset.y,
                )?;
                (quads, count)
            }
            None => ([PoseChromeQuad::default(); POSE_MAX_CHROME_QUADS], 0),
        };
        if content.stationary_span_count as usize > POSE_MAX_STATIONARY_SPANS
            || !stationary_spans_valid(
                &content.stationary_spans,
                content.stationary_span_count,
                0,
                retained_u32,
            )
            || (content.stationary_span_count > 0 && !content.painted_coverage.fixed_viewport_box)
        {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }
        let stationary_span_count = content.stationary_span_count;
        let mut stationary_spans = [[0u32; 2]; POSE_MAX_STATIONARY_SPANS];
        for (dst, &[s, e]) in stationary_spans
            .iter_mut()
            .zip(content.stationary_spans())
        {
            let (Some(sa), Some(ea)) = (prefix_u32.checked_add(s), prefix_u32.checked_add(e))
            else {
                return Err(PoseRejectReason::ResourceBudgetExceeded);
            };
            *dst = [sa, ea];
        }
        let projection = compute_pose_projection(sample, content, frame.dpi_scale);
        let armed = ArmedPoseLayer {
            layer_id: content.layer_id,
            layer_generation: sample.generation,
            root_node: content.root_node,
            content_key: content.key,
            scene_gen: frame.scene_gen,
            surface_gen: frame.surface_gen,
            device_gen: frame.device_gen,
            viewport: frame.viewport,
            dpi_scale: sanitize_scale(frame.dpi_scale),
            base_bounds: content.base_bounds,
            prefix_end: prefix_u32,
            retained_len: retained_u32,
            total_instances: total_u32,
            base_scroll_offset: content.base_scroll_offset,
            painted_coverage: content.painted_coverage,
            virtual_window: content.virtual_window.clone(),
            scroll_chrome: content.scroll_chrome,
            scroll_fade: content.scroll_fade,
            stationary_span_count,
            stationary_spans,
            atlas_epoch,
            binding_epoch,
            last_frame_id: frame.frame_id,
            last_scroll_offset: sample.scroll_offset,
            last_translation: sample.snapped_translation,
        };
        let plan = PosePlan {
            encoded_frame_id: frame.frame_id,
            layer_id: content.layer_id,
            content_key: content.key,
            prefix_end: prefix_u32,
            retained_start: prefix_u32,
            retained_end,
            total_instances: total_u32,
            projection,
            scissor_px,
            chrome_count,
            chrome,
            stationary_span_count,
            stationary_spans,
            fade_count,
            fade_quads,
            rows_scissor_top_px,
        };
        Ok((armed, plan))
    }
}
