//! Pure transition function of the pose fast-path state machine ([`PoseFastPathState`]):
//! arming, per-frame admission, GPU submit settlement, and invalidation.

use rune_motion::Vec2;

use super::{
    ArmedPoseLayer, POSE_MAX_CHROME_QUADS, PoseChromeQuad, PoseFastPathEffect, PoseFastPathEvent,
    PoseFastPathState, PoseFrameInput, PosePlan, PoseRejectReason, PoseSubmit, PoseTelemetry,
    compute_pose_projection_from_base, evaluate_plan_fade, outer_clip_to_integer_scissor,
};
use crate::composite::sample_outer_clip_px;
use crate::types::{CompositingMode, FrameId, sanitize_scale};

/// Pure explicit state-machine transition for the Phase 1 GPU pose-only retained scroll fast path.
pub fn step_pose_fast_path(
    state: &mut PoseFastPathState,
    event: PoseFastPathEvent,
    telemetry: &mut PoseTelemetry,
) -> PoseFastPathEffect {
    match event {
        PoseFastPathEvent::Arm(armed) => {
            if let Err(reason) = armed
                .painted_coverage
                .validate_direct_pose(armed.retained_len as usize)
            {
                telemetry.record_rejected(reason);
                *state = PoseFastPathState::Full;
                return PoseFastPathEffect::ReleaseGpuBindings;
            }
            let Some(suffix_shift) = armed.retained_len.checked_add(u32::from(armed.fade_count()))
            else {
                telemetry.record_rejected(PoseRejectReason::ResourceBudgetExceeded);
                *state = PoseFastPathState::Full;
                return PoseFastPathEffect::ReleaseGpuBindings;
            };
            if let Some(chrome) = &armed.scroll_chrome
                && let Err(reason) = chrome.build_pose_quads(
                    armed.prefix_end,
                    suffix_shift,
                    armed.total_instances,
                    armed.last_scroll_offset.y,
                )
            {
                telemetry.record_rejected(reason);
                *state = PoseFastPathState::Full;
                return PoseFastPathEffect::ReleaseGpuBindings;
            }
            *state = PoseFastPathState::Armed(armed);
            PoseFastPathEffect::None
        }
        PoseFastPathEvent::BeginPose(input) => {
            let armed = match core::mem::replace(state, PoseFastPathState::Full) {
                PoseFastPathState::Armed(a) => a,
                PoseFastPathState::PosePending { plan, .. } => {
                    telemetry.record_rejected(PoseRejectReason::SubmitFailed);
                    return PoseFastPathEffect::RetireEncodedPose {
                        encoded_frame_id: plan.encoded_frame_id,
                        release_gpu: true,
                    };
                }
                prev @ (PoseFastPathState::Full | PoseFastPathState::Reconcile { .. }) => {
                    *state = prev;
                    telemetry.record_rejected(PoseRejectReason::NoArmedLayer);
                    return PoseFastPathEffect::RequestFullCommit {
                        authoritative_offset: None,
                        residual_delta: Vec2::ZERO,
                        reason: PoseRejectReason::NoArmedLayer,
                    };
                }
            };
            if let Err(reason) = validate_pose_input(&armed, &input) {
                telemetry.record_rejected(reason);
                let auth = (reason == PoseRejectReason::OutsidePaintedCoverage)
                    .then_some(input.sample.snapped_scroll_offset);
                *state = if let Some(offset) = auth {
                    PoseFastPathState::Reconcile {
                        authoritative_offset: offset,
                        residual_delta: Vec2::ZERO,
                        reason,
                    }
                } else {
                    PoseFastPathState::Full
                };
                return PoseFastPathEffect::RequestFullCommit {
                    authoritative_offset: auth,
                    residual_delta: Vec2::ZERO,
                    reason,
                };
            }
            let Some(outer_clip_px) =
                sample_outer_clip_px(&input.sample, input.viewport, input.dpi_scale)
            else {
                telemetry.record_rejected(PoseRejectReason::EmptyOrClippedOut);
                *state = PoseFastPathState::Full;
                return PoseFastPathEffect::RequestFullCommit {
                    authoritative_offset: None,
                    residual_delta: Vec2::ZERO,
                    reason: PoseRejectReason::EmptyOrClippedOut,
                };
            };
            let scissor_px =
                match outer_clip_to_integer_scissor(outer_clip_px, input.target_size_px) {
                    Ok(s) => s,
                    Err(reason) => {
                        telemetry.record_rejected(reason);
                        *state = PoseFastPathState::Full;
                        return PoseFastPathEffect::RequestFullCommit {
                            authoritative_offset: None,
                            residual_delta: Vec2::ZERO,
                            reason,
                        };
                    }
                };
            let Some(suffix_shift) = armed.retained_len.checked_add(u32::from(armed.fade_count()))
            else {
                telemetry.record_rejected(PoseRejectReason::ResourceBudgetExceeded);
                *state = PoseFastPathState::Full;
                return PoseFastPathEffect::RequestFullCommit {
                    authoritative_offset: None,
                    residual_delta: Vec2::ZERO,
                    reason: PoseRejectReason::ResourceBudgetExceeded,
                };
            };
            let (chrome, chrome_count) = match &armed.scroll_chrome {
                Some(sc) => match sc.build_pose_quads(
                    armed.prefix_end,
                    suffix_shift,
                    armed.total_instances,
                    input.sample.scroll_offset.y,
                ) {
                    Ok((quads, count, _)) => (quads, count),
                    Err(reason) => {
                        telemetry.record_rejected(reason);
                        *state = PoseFastPathState::Full;
                        return PoseFastPathEffect::RequestFullCommit {
                            authoritative_offset: None,
                            residual_delta: Vec2::ZERO,
                            reason,
                        };
                    }
                },
                None => ([PoseChromeQuad::default(); POSE_MAX_CHROME_QUADS], 0),
            };
            let (fade_count, fade_quads, rows_scissor_top_px) =
                evaluate_plan_fade(armed.scroll_fade, input.sample.scroll_offset.y, scissor_px);
            let projection = compute_pose_projection_from_base(
                &input.sample,
                armed.base_scroll_offset,
                input.dpi_scale,
            );
            let plan = PosePlan {
                encoded_frame_id: input.frame_id,
                layer_id: armed.layer_id,
                content_key: armed.content_key,
                prefix_end: armed.prefix_end,
                retained_start: armed.prefix_end,
                retained_end: armed.prefix_end.saturating_add(armed.retained_len),
                total_instances: armed.total_instances,
                projection,
                scissor_px,
                chrome_count,
                chrome,
                stationary_span_count: armed.stationary_span_count,
                stationary_spans: armed.stationary_spans,
                fade_count,
                fade_quads,
                rows_scissor_top_px,
            };
            *state = PoseFastPathState::PosePending {
                armed,
                plan,
                target_scroll_offset: input.sample.scroll_offset,
                target_translation: input.sample.snapped_translation,
            };
            PoseFastPathEffect::DrawPose(plan)
        }
        PoseFastPathEvent::SubmitSucceeded { encoded_frame_id } => {
            settle_pose_submit(state, encoded_frame_id, None, telemetry)
        }
        PoseFastPathEvent::SubmitSucceededWithStats {
            encoded_frame_id,
            submit,
        } => settle_pose_submit(state, encoded_frame_id, Some(submit), telemetry),
        PoseFastPathEvent::SubmitFailed {
            encoded_frame_id,
            reason,
        } => {
            telemetry.record_rejected(reason);
            let retire_id = match &*state {
                PoseFastPathState::PosePending { plan, .. } => plan.encoded_frame_id,
                _ => encoded_frame_id,
            };
            *state = PoseFastPathState::Full;
            PoseFastPathEffect::RetireEncodedPose {
                encoded_frame_id: retire_id,
                release_gpu: true,
            }
        }
        PoseFastPathEvent::Invalidate {
            reason,
            authoritative_offset,
            residual_delta,
        } => {
            telemetry.record_rejected(reason);
            let pending_id = match &*state {
                PoseFastPathState::PosePending { plan, .. } => Some(plan.encoded_frame_id),
                _ => None,
            };
            *state = match authoritative_offset {
                Some(offset) => PoseFastPathState::Reconcile {
                    authoritative_offset: offset,
                    residual_delta,
                    reason,
                },
                None => PoseFastPathState::Full,
            };
            if let Some(encoded_frame_id) = pending_id {
                PoseFastPathEffect::RetireEncodedPose {
                    encoded_frame_id,
                    release_gpu: true,
                }
            } else {
                PoseFastPathEffect::ReleaseGpuBindings
            }
        }
        PoseFastPathEvent::CommittedFull => {
            *state = PoseFastPathState::Full;
            PoseFastPathEffect::None
        }
    }
}

fn settle_pose_submit(
    state: &mut PoseFastPathState,
    encoded_frame_id: FrameId,
    explicit_submit: Option<PoseSubmit>,
    telemetry: &mut PoseTelemetry,
) -> PoseFastPathEffect {
    match core::mem::replace(state, PoseFastPathState::Full) {
        PoseFastPathState::PosePending {
            mut armed,
            plan,
            target_scroll_offset,
            target_translation,
        } if plan.encoded_frame_id == encoded_frame_id => {
            let has_chrome = armed.scroll_chrome.is_some();
            let submit = explicit_submit.unwrap_or_else(|| {
                let changed_quads = if let Some(sc) = &armed.scroll_chrome {
                    let prev_inst = sc
                        .evaluate(sc.logical_scroll_y_for_sample(armed.last_scroll_offset.y))
                        .and_then(|e| e.thumb_instance);
                    let cur_inst = plan.chrome_quads().first().map(|q| q.instance);
                    match (prev_inst, cur_inst) {
                        (Some(a), Some(b)) if bytemuck::bytes_of(&a) != bytemuck::bytes_of(&b) => 1,
                        (None, Some(_)) => 1,
                        _ => 0,
                    }
                } else {
                    0
                };
                PoseSubmit::with_chrome_quads(true, changed_quads)
            });
            armed.last_frame_id = encoded_frame_id;
            armed.last_scroll_offset = target_scroll_offset;
            armed.last_translation = target_translation;
            *state = PoseFastPathState::Armed(armed);
            telemetry.record_admitted_submit(submit, has_chrome);
            PoseFastPathEffect::None
        }
        PoseFastPathState::PosePending { plan, .. } => {
            telemetry.record_rejected(PoseRejectReason::SubmitFailed);
            *state = PoseFastPathState::Full;
            PoseFastPathEffect::RetireEncodedPose {
                encoded_frame_id: plan.encoded_frame_id,
                release_gpu: true,
            }
        }
        prev => {
            *state = prev;
            PoseFastPathEffect::None
        }
    }
}

fn validate_pose_input(
    armed: &ArmedPoseLayer,
    input: &PoseFrameInput,
) -> Result<(), PoseRejectReason> {
    if input.sample.id != armed.layer_id
        || input.sample.generation != armed.layer_generation
        || input.sample.content_id != Some(armed.content_key.0)
        || input.scene_gen < armed.scene_gen
        || input.surface_gen != armed.surface_gen
        || input.device_gen != armed.device_gen
    {
        return Err(PoseRejectReason::GenerationMismatch);
    }
    let scale = sanitize_scale(input.dpi_scale);
    if input.viewport != armed.viewport || scale.to_bits() != armed.dpi_scale.to_bits() {
        return Err(PoseRejectReason::ViewportOrDpiChanged);
    }
    let expected_target_px = [
        (armed.viewport.w * armed.dpi_scale).round().max(0.0) as u32,
        (armed.viewport.h * armed.dpi_scale).round().max(0.0) as u32,
    ];
    if input.target_size_px == [0, 0] || input.target_size_px != expected_target_px {
        return Err(PoseRejectReason::ViewportOrDpiChanged);
    }
    if input.atlas_epoch != armed.atlas_epoch || input.binding_epoch != armed.binding_epoch {
        return Err(PoseRejectReason::AtlasOrBindingChanged);
    }
    if input.sample.compositing != CompositingMode::Direct {
        return Err(PoseRejectReason::NonDirectCompositing);
    }
    if !input.sample.is_visible() {
        return Err(PoseRejectReason::EmptyOrClippedOut);
    }
    if armed.painted_coverage.fixed_viewport_box
        && (input.sample.snapped_translation.x != 0.0 || input.sample.snapped_translation.y != 0.0)
    {
        return Err(PoseRejectReason::NonDirectCompositing);
    }
    armed
        .painted_coverage
        .validate_direct_pose(armed.retained_len as usize)?;
    if let Some(populated) = input.sample.populated_scroll {
        let vp_size = input.sample.local_bounds.size();
        if !populated.contains_offset(input.sample.snapped_scroll_offset, vp_size)
            || !armed
                .painted_coverage
                .covers_scroll_offset(input.sample.snapped_scroll_offset, vp_size)
        {
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }
    }
    if !armed
        .painted_coverage
        .threshold_bounds
        .admits(f64::from(input.sample.scroll_offset.y))
    {
        return Err(PoseRejectReason::OutsidePaintedCoverage);
    }
    armed.validate_virtual_sample(input)?;
    Ok(())
}
