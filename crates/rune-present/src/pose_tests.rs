//! Unit tests for the Phase 1 GPU pose-only retained scroll fast path:
//! - Explicit state machine (`Full -> Armed -> PosePending -> Armed`, `Reconcile`, failure retirement)
//! - Painted coverage interval `[a, b)` -> `[a, b - h]` and exact rejection telemetry
//! - Ambiguous outer/inner clip provenance detection (`normalize_outer_clip_checked`)
//! - Integer vs fractional hardware scissor conversion (`outer_clip_to_integer_scissor`)
//! - Projection math relative to `base_scroll_offset` (`projection.z == 0.0`, snap policy)
//! - Encoded pose ID lifecycle (never re-querying "latest" at settle; retiring on submit failure)

use bytemuck::Zeroable as _;
use rune_motion::{NodeId, Vec2};
use rune_paint::{Instance, KIND_LAYER, KIND_RECT, NO_CLIP};

use crate::bridge::PresentBridge;
use crate::composite::normalize_outer_clip_checked;
use crate::content::{LayerContentKey, RetainedLayerContent, RetainedLayerSpec};
use crate::frame::{FrameStatus, LayerSample};
use crate::geom::{ClampedEdges, PopulatedRange, PresentRect};
use crate::pose::{
    ArmedPoseLayer, ClipProvenance, POSE_MAX_RETAINED_INSTANCES, POSE_PROJECTION_UNIFORM_BYTES,
    PaintedCoverage, PoseFastPathEffect, PoseFastPathEvent, PoseFastPathState, PoseFrameInput,
    PoseRejectReason, PoseTelemetry, compute_pose_projection_from_base,
    outer_clip_to_integer_scissor, slice_has_layers_or_effects, step_pose_fast_path,
};
use crate::types::{
    CompositingMode, DeviceGeneration, FrameId, RetainedLayerId, SceneGeneration, ScrollConfig,
    SurfaceGeneration, TargetGeneration,
};

fn rect_inst(x: f32, y: f32, w: f32, h: f32, clip: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.2, 0.5, 0.9, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

fn sample_for(
    id: RetainedLayerId,
    bounds: PresentRect,
    clip: PresentRect,
    scroll_offset: Vec2,
    populated: PopulatedRange,
    has_active_motion: bool,
) -> LayerSample {
    LayerSample {
        id,
        content_id: Some(7),
        local_bounds: bounds,
        clip_rect: clip,
        screen_bounds: bounds,
        visible_bounds: bounds.intersect(clip),
        populated_scroll: Some(populated),
        translation: Vec2::ZERO,
        snapped_translation: Vec2::ZERO,
        translation_velocity: Vec2::ZERO,
        scroll_offset,
        snapped_scroll_offset: scroll_offset,
        scroll_velocity: Vec2::ZERO,
        compositing: CompositingMode::Direct,
        opacity: 1.0,
        generation: TargetGeneration(1),
        clamped_edges: ClampedEdges::NONE,
        has_active_motion,
        pinned_for_composition: false,
    }
}

fn armed_layer(painted: PopulatedRange) -> ArmedPoseLayer {
    let bounds = PresentRect::new(0.0, 0.0, 240.0, 160.0);
    ArmedPoseLayer {
        layer_id: RetainedLayerId(1),
        layer_generation: TargetGeneration(1),
        root_node: NodeId(42),
        content_key: LayerContentKey(7),
        scene_gen: SceneGeneration(1),
        surface_gen: SurfaceGeneration(1),
        device_gen: DeviceGeneration(1),
        viewport: PresentRect::new(0.0, 0.0, 320.0, 240.0),
        dpi_scale: 2.0,
        base_bounds: bounds,
        prefix_end: 2,
        retained_len: 12,
        total_instances: 16,
        base_scroll_offset: Vec2::ZERO,
        painted_coverage: PaintedCoverage::proven(
            painted,
            PresentRect::from_edges(0.0, painted.min_y, 240.0, painted.max_y),
            false,
            0,
            false,
        ),
        virtual_window: None,
        scroll_chrome: None,
        scroll_fade: None,
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        atlas_epoch: 10,
        binding_epoch: 20,
        last_frame_id: FrameId(1),
        last_scroll_offset: Vec2::ZERO,
        last_translation: Vec2::ZERO,
    }
}

#[test]
fn state_machine_full_armed_pending_submit_and_coverage_reconcile() {
    let mut state = PoseFastPathState::Full;
    let mut tel = PoseTelemetry::default();
    let painted = PopulatedRange::vertical(0.0, 480.0); // viewport h=160 -> valid offsets [0, 320]
    let armed = armed_layer(painted);

    assert_eq!(
        step_pose_fast_path(&mut state, PoseFastPathEvent::Arm(armed.clone()), &mut tel),
        PoseFastPathEffect::None
    );
    assert!(matches!(state, PoseFastPathState::Armed(_)));

    // Steady scroll inside painted coverage: offsets 40, 120, 320 (exact edge).
    for (idx, offset_y) in [40.0f32, 120.0, 320.0].into_iter().enumerate() {
        let fid = FrameId(10 + idx as u64);
        let sample = sample_for(
            RetainedLayerId(1),
            armed.base_bounds,
            armed.viewport,
            Vec2::new(0.0, offset_y),
            painted,
            false,
        );
        let eff = step_pose_fast_path(
            &mut state,
            PoseFastPathEvent::BeginPose(PoseFrameInput {
                frame_id: fid,
                scene_gen: armed.scene_gen,
                surface_gen: armed.surface_gen,
                device_gen: armed.device_gen,
                viewport: armed.viewport,
                dpi_scale: armed.dpi_scale,
                target_size_px: [640, 480],
                atlas_epoch: armed.atlas_epoch,
                binding_epoch: armed.binding_epoch,
                sample,
            }),
            &mut tel,
        );
        let PoseFastPathEffect::DrawPose(plan) = eff else {
            panic!("expected DrawPose for offset {offset_y}, got {eff:?}");
        };
        assert_eq!(plan.encoded_frame_id, fid);
        assert_eq!(plan.prefix_end, 2);
        assert_eq!(plan.retained_start, 2);
        assert_eq!(plan.retained_end, 14);
        assert_eq!(plan.total_instances, 16);
        // At 2.0x DPI, scroll down by offset_y shifts content by dy_px = -offset_y * 2,
        // so projection.xy = (-dx_px, -dy_px) = (0.0, +offset_y * 2.0) and projection.z == 0.0!
        assert_eq!(plan.projection, [0.0, offset_y * 2.0, 0.0, 0.0]);
        assert_eq!(plan.scissor_px, [0, 0, 480, 320]);
        assert!(matches!(state, PoseFastPathState::PosePending { .. }));

        assert_eq!(
            step_pose_fast_path(
                &mut state,
                PoseFastPathEvent::SubmitSucceeded {
                    encoded_frame_id: fid
                },
                &mut tel,
            ),
            PoseFastPathEffect::None
        );
        assert!(matches!(state, PoseFastPathState::Armed(_)));
    }

    assert_eq!(tel.pose_only_frames, 3);
    assert_eq!(tel.pose_only_16b_writes, 3);
    assert_eq!(
        tel.pose_only_bytes_written,
        3 * POSE_PROJECTION_UNIFORM_BYTES
    );
    assert_eq!(tel.rejected_total, 0);

    // Scrolling past painted coverage (offset 340 > 480 - 160 = 320) transitions to Reconcile!
    let sample_oob = sample_for(
        RetainedLayerId(1),
        armed.base_bounds,
        armed.viewport,
        Vec2::new(0.0, 340.0),
        PopulatedRange::vertical(0.0, 800.0),
        false,
    );
    let eff = step_pose_fast_path(
        &mut state,
        PoseFastPathEvent::BeginPose(PoseFrameInput {
            frame_id: FrameId(20),
            scene_gen: armed.scene_gen,
            surface_gen: armed.surface_gen,
            device_gen: armed.device_gen,
            viewport: armed.viewport,
            dpi_scale: armed.dpi_scale,
            target_size_px: [640, 480],
            atlas_epoch: armed.atlas_epoch,
            binding_epoch: armed.binding_epoch,
            sample: sample_oob,
        }),
        &mut tel,
    );
    assert_eq!(
        eff,
        PoseFastPathEffect::RequestFullCommit {
            authoritative_offset: Some(Vec2::new(0.0, 340.0)),
            residual_delta: Vec2::ZERO,
            reason: PoseRejectReason::OutsidePaintedCoverage,
        }
    );
    assert!(matches!(
        state,
        PoseFastPathState::Reconcile {
            reason: PoseRejectReason::OutsidePaintedCoverage,
            ..
        }
    ));
    assert_eq!(
        tel.rejection_count(PoseRejectReason::OutsidePaintedCoverage),
        1
    );

    // Full commit clears Reconcile -> Full.
    assert_eq!(
        step_pose_fast_path(&mut state, PoseFastPathEvent::CommittedFull, &mut tel),
        PoseFastPathEffect::None
    );
    assert_eq!(state, PoseFastPathState::Full);
}

#[test]
fn submit_failure_and_mismatched_pose_id_retire_encoded_id_never_settling_wrong_frame() {
    let mut state = PoseFastPathState::Full;
    let mut tel = PoseTelemetry::default();
    let painted = PopulatedRange::vertical(0.0, 480.0);
    let armed = armed_layer(painted);
    let _ = step_pose_fast_path(&mut state, PoseFastPathEvent::Arm(armed.clone()), &mut tel);

    let sample = sample_for(
        RetainedLayerId(1),
        armed.base_bounds,
        armed.viewport,
        Vec2::new(0.0, 48.0),
        painted,
        false,
    );
    let eff = step_pose_fast_path(
        &mut state,
        PoseFastPathEvent::BeginPose(PoseFrameInput {
            frame_id: FrameId(77),
            scene_gen: armed.scene_gen,
            surface_gen: armed.surface_gen,
            device_gen: armed.device_gen,
            viewport: armed.viewport,
            dpi_scale: armed.dpi_scale,
            target_size_px: [640, 480],
            atlas_epoch: armed.atlas_epoch,
            binding_epoch: armed.binding_epoch,
            sample,
        }),
        &mut tel,
    );
    assert!(matches!(eff, PoseFastPathEffect::DrawPose(p) if p.encoded_frame_id == FrameId(77)));

    // Submitting a different/stale frame ID MUST retire the encoded ID (77), never settle it.
    let eff_mismatch = step_pose_fast_path(
        &mut state,
        PoseFastPathEvent::SubmitSucceeded {
            encoded_frame_id: FrameId(99),
        },
        &mut tel,
    );
    assert_eq!(
        eff_mismatch,
        PoseFastPathEffect::RetireEncodedPose {
            encoded_frame_id: FrameId(77),
            release_gpu: true,
        }
    );
    assert_eq!(state, PoseFastPathState::Full);
    assert_eq!(tel.pose_only_frames, 0);
    assert_eq!(tel.rejection_count(PoseRejectReason::SubmitFailed), 1);

    // Re-arm and test explicit SubmitFailed retirement.
    let _ = step_pose_fast_path(&mut state, PoseFastPathEvent::Arm(armed.clone()), &mut tel);
    let _ = step_pose_fast_path(
        &mut state,
        PoseFastPathEvent::BeginPose(PoseFrameInput {
            frame_id: FrameId(78),
            scene_gen: armed.scene_gen,
            surface_gen: armed.surface_gen,
            device_gen: armed.device_gen,
            viewport: armed.viewport,
            dpi_scale: armed.dpi_scale,
            target_size_px: [640, 480],
            atlas_epoch: armed.atlas_epoch,
            binding_epoch: armed.binding_epoch,
            sample,
        }),
        &mut tel,
    );
    let eff_fail = step_pose_fast_path(
        &mut state,
        PoseFastPathEvent::SubmitFailed {
            encoded_frame_id: FrameId(78),
            reason: PoseRejectReason::SurfaceOrDeviceLost,
        },
        &mut tel,
    );
    assert_eq!(
        eff_fail,
        PoseFastPathEffect::RetireEncodedPose {
            encoded_frame_id: FrameId(78),
            release_gpu: true,
        }
    );
    assert_eq!(state, PoseFastPathState::Full);
    assert_eq!(tel.pose_only_frames, 0);
    assert_eq!(
        tel.rejection_count(PoseRejectReason::SurfaceOrDeviceLost),
        1
    );
}

#[test]
fn clip_provenance_and_integer_scissor_reject_ambiguous_soft_and_fractional_clips() {
    // 1. Open outer clip with hard inner clip -> proven fixed rect; inner clip preserved.
    let mut open_insts = [
        rect_inst(10.0, 20.0, 100.0, 40.0, NO_CLIP),
        rect_inst(10.0, 20.0, 100.0, 40.0, [15.0, 25.0, 90.0, 55.0]),
    ];
    assert_eq!(
        normalize_outer_clip_checked(&mut open_insts, [0.0, 0.0, 200.0, 200.0], true),
        ClipProvenance::ProvenFixedRect
    );
    assert_eq!(open_insts[1].clip, [15.0, 25.0, 90.0, 55.0]);

    // 2. Non-zero fade (soft/rounded clip) -> AmbiguousOuterClip.
    let mut soft = [rect_inst(10.0, 20.0, 100.0, 40.0, NO_CLIP)];
    soft[0].fade = [1, 0, 0, 0];
    assert_eq!(
        normalize_outer_clip_checked(&mut soft, [0.0, 0.0, 200.0, 200.0], true),
        ClipProvenance::AmbiguousOuterClip
    );

    // 3. Closed outer clip where an instance also has a tighter inner clip touching the outer edge
    //    -> AmbiguousOuterClip (cannot separate inner vs outer clip provenance safely).
    let mut ambiguous = [rect_inst(0.0, 0.0, 200.0, 200.0, [0.0, 20.0, 150.0, 200.0])];
    assert_eq!(
        normalize_outer_clip_checked(&mut ambiguous, [0.0, 0.0, 200.0, 200.0], false),
        ClipProvenance::AmbiguousOuterClip
    );

    // 4. Integer vs fractional hardware scissor conversion.
    assert_eq!(
        outer_clip_to_integer_scissor([10.0, 20.0, 210.0, 180.0], [320, 240]),
        Ok([10, 20, 200, 160])
    );
    // Tiny float round-trip noise from (px / 1.5) * 1.5 is tolerated.
    assert_eq!(
        outer_clip_to_integer_scissor([10.001, 19.999, 210.0, 180.0], [320, 240]),
        Ok([10, 20, 200, 160])
    );
    // Genuine fractional outer clip declines so hardware scissor never diverges from clip_alpha.
    assert_eq!(
        outer_clip_to_integer_scissor([10.35, 20.0, 210.0, 180.0], [320, 240]),
        Err(PoseRejectReason::FractionalOuterClip)
    );
    assert_eq!(
        outer_clip_to_integer_scissor([320.0, 240.0, 400.0, 300.0], [320, 240]),
        Err(PoseRejectReason::EmptyOrClippedOut)
    );
}

#[test]
fn static_validations_reject_budget_layers_epochs_and_preserve_relative_projection() {
    let cov = PaintedCoverage::proven(
        PopulatedRange::vertical(0.0, 500.0),
        PresentRect::new(0.0, 0.0, 200.0, 500.0),
        false,
        0,
        false,
    );
    assert_eq!(
        cov.validate_direct_pose(POSE_MAX_RETAINED_INSTANCES + 1),
        Err(PoseRejectReason::ResourceBudgetExceeded)
    );
    assert_eq!(
        PaintedCoverage {
            enclosing_layer_depth: 1,
            ..cov
        }
        .validate_direct_pose(10),
        Err(PoseRejectReason::EnclosingLayer)
    );
    assert_eq!(
        PaintedCoverage {
            has_inner_layers_or_effects: true,
            ..cov
        }
        .validate_direct_pose(10),
        Err(PoseRejectReason::InnerLayersOrEffects)
    );
    assert_eq!(
        PaintedCoverage {
            has_pose_blocking_descendants: true,
            ..cov
        }
        .validate_direct_pose(10),
        Err(PoseRejectReason::UnsupportedSubtree)
    );
    let layer_inst = Instance {
        params: [0.0, KIND_LAYER, 0.0, 1.0],
        ..Instance::zeroed()
    };
    assert!(slice_has_layers_or_effects(&[layer_inst]));

    // Projection is ALWAYS computed relative to `base_scroll_offset`, keeping `z == 0.0`.
    let sample_moving = sample_for(
        RetainedLayerId(1),
        PresentRect::new(0.0, 0.0, 200.0, 100.0),
        PresentRect::new(0.0, 0.0, 200.0, 100.0),
        Vec2::new(0.0, 110.5),
        PopulatedRange::vertical(0.0, 500.0),
        true,
    );
    let proj_moving = compute_pose_projection_from_base(&sample_moving, Vec2::new(0.0, 100.0), 1.5);
    assert_eq!(proj_moving, [0.0, 15.75, 0.0, 0.0]);
    assert_eq!(proj_moving[2], 0.0);

    // Settled pose rounds strictly to whole device pixels.
    let mut sample_settled = sample_moving;
    sample_settled.has_active_motion = false;
    let proj_settled =
        compute_pose_projection_from_base(&sample_settled, Vec2::new(0.0, 100.0), 1.5);
    assert_eq!(proj_settled, [0.0, 16.0, 0.0, 0.0]);
}

#[test]
fn bridge_encoded_pose_id_never_settles_latest_when_newer_frame_was_published() {
    let epoch = rune_core::time::now();
    let vp = PresentRect::new(0.0, 0.0, 300.0, 200.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, epoch);
    let spec = RetainedLayerSpec::new(RetainedLayerId(9)).with_scroll(ScrollConfig::vertical(
        PopulatedRange::vertical(0.0, 600.0),
        0.0,
    ));
    let insts: std::sync::Arc<Vec<Instance>> = vec![rect_inst(0.0, 0.0, 200.0, 600.0, NO_CLIP)].into();
    let content = RetainedLayerContent {
        key: LayerContentKey(1),
        layer_id: RetainedLayerId(9),
        root_node: NodeId(9),
        base_bounds: PresentRect::new(0.0, 0.0, 200.0, 200.0),
        base_clip: vp,
        base_scroll_offset: Vec2::ZERO,
        dpi_scale: 1.0,
        instances: insts,
        marks: None,
        z_slot: 0,
        surface_slot: 0,
        hit_slot: 0,
        wheel_slot: 0,
        help_slot: 0,
        drop_slot: 0,
        overlay_slot: 0,
        overlay_occluders: Vec::new(),
        occluders_overflowed: false,
        targets: Vec::new(),
        wheel_targets: Vec::new(),
        help_targets: Vec::new(),
        overlay_local_rects: Vec::new(),
        glyph_pages_mask: 0,
        painted_coverage: PaintedCoverage::proven(
            PopulatedRange::vertical(0.0, 600.0),
            PresentRect::new(0.0, 0.0, 200.0, 600.0),
            false,
            0,
            false,
        ),
        virtual_window: None,
        scroll_chrome: None,
        scroll_fade: None,
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        stationary_targets: Default::default(),
        has_stationary_targets: false,
        content_hash: 1,
    };
    bridge
        .frame_captures
        .push(crate::bridge::CapturedLayer::Eligible { spec, content });
    let f1 = bridge.commit_captures(vp, 1.0, 0.0).unwrap();
    let mut inst_buf = Vec::new();
    let mut marks = Vec::new();
    let mut ov = Vec::new();
    bridge.save_base_and_composite(
        &f1,
        &mut inst_buf,
        &mut marks,
        &mut ov,
        false,
        std::iter::empty(),
        std::iter::empty(),
        std::iter::empty(),
    );
    assert!(!bridge.already_attempted_arm_for_current_rev());
    bridge.mark_arm_attempted_for_current_rev();
    assert!(bridge.already_attempted_arm_for_current_rev());
    let (armed, _) = bridge.plan_arm_single_layer(&f1, [300, 200], 1, 1).unwrap();
    let _ = bridge.commit_armed_pose(armed);

    // Advance scroll to publish f2, begin pose for f2, then simulate another property update f3
    // arriving before f2 settles: settling with f2's exact encoded ID settles f2, NOT f3!
    let f2 = bridge
        .send_property(
            crate::PropertyUpdate::ScrollDelta {
                id: RetainedLayerId(9),
                delta: Vec2::new(0.0, 40.0),
            },
            0.016,
        )
        .unwrap();
    let plan2 = bridge
        .try_begin_pose_frame(0.016, vp, 1.0, [300, 200], 1, 1, &mut ov)
        .unwrap();
    assert_eq!(plan2.encoded_frame_id, f2.frame_id);
    assert!(
        bridge.take_pose_burst_hover_refresh(),
        "pose frame must mark burst hover refresh"
    );
    assert!(
        !bridge.take_pose_burst_hover_refresh(),
        "burst hover refresh consumes once"
    );

    let f3 = bridge
        .send_property(
            crate::PropertyUpdate::ScrollDelta {
                id: RetainedLayerId(9),
                delta: Vec2::new(0.0, 20.0),
            },
            0.032,
        )
        .unwrap();
    assert_ne!(f3.frame_id, f2.frame_id);

    bridge.note_pose_submit_succeeded(plan2.encoded_frame_id);
    bridge.note_host_frame_encoded_for_id(plan2.encoded_frame_id, Some(10), Some(100), Some(epoch));
    assert!(bridge.apply_drawable_outcome(
        100,
        crate::timing::presented::PresentedOutcome::Presented(Some(epoch)),
    ));
    assert_eq!(
        bridge.frame_status(f2.frame_id),
        Some(FrameStatus::Confirmed)
    );
    assert_eq!(
        bridge.frame_status(f3.frame_id),
        Some(FrameStatus::Submitted)
    );
}

#[test]
fn too_short_painted_interval_never_collapses_into_false_viewport_coverage() {
    // Viewport is 200x160, but only [0, 80] was proven painted on vertical scrolling axis Y.
    // Even though PopulatedRange::offset_bounds collapses max_y onto min_y = 0.0,
    // `covers_scroll_offset` MUST reject because 0.0 + 160.0 > 80.0!
    let short_y = PaintedCoverage::proven(
        PopulatedRange::vertical(0.0, 80.0),
        PresentRect::new(0.0, 0.0, 200.0, 80.0),
        true,
        0,
        false,
    );
    assert!(
        !short_y.covers_scroll_offset(Vec2::ZERO, Vec2::new(200.0, 160.0)),
        "80pt painted vertical interval must never claim to cover a 160pt viewport"
    );

    // Symmetrically on horizontal scrolling axis X: [0, 90] cannot cover a 200pt wide viewport.
    let short_x = PaintedCoverage::proven(
        PopulatedRange::horizontal(0.0, 90.0),
        PresentRect::new(0.0, 0.0, 90.0, 160.0),
        true,
        0,
        false,
    );
    assert!(!short_x.covers_scroll_offset(Vec2::ZERO, Vec2::new(200.0, 160.0)));

    // Once the full 160pt vertical viewport fits ([0, 160]), offset 0.0 is covered while 1.0 is not.
    let exact_y = PaintedCoverage::proven(
        PopulatedRange::vertical(0.0, 160.0),
        PresentRect::new(0.0, 0.0, 200.0, 160.0),
        false,
        0,
        false,
    );
    assert!(exact_y.covers_scroll_offset(Vec2::ZERO, Vec2::new(200.0, 160.0)));
    assert!(!exact_y.covers_scroll_offset(Vec2::new(0.0, 1.0), Vec2::new(200.0, 160.0)));

    // 2D `scroll_axes` (`X | Y`) paired with `PopulatedRange::vertical(0, 480)` (X pinned at [0, 0])
    // must admit vertical offsets in [0, 320] while still rejecting horizontal offsets != 0.
    let two_axis_vertical_pop = PaintedCoverage::proven(
        PopulatedRange::vertical(0.0, 480.0),
        PresentRect::new(0.0, 0.0, 200.0, 480.0),
        false,
        0,
        false,
    )
    .with_scroll_axes(true, true);
    assert!(
        two_axis_vertical_pop.covers_scroll_offset(Vec2::new(0.0, 120.0), Vec2::new(200.0, 160.0))
    );
    assert!(
        !two_axis_vertical_pop.covers_scroll_offset(Vec2::new(4.0, 120.0), Vec2::new(200.0, 160.0))
    );

    // Arming a bridge whose captured layer has an incomplete [0, 80] painted interval on a 160pt
    // viewport MUST fail at `plan_arm_single_layer` with `OutsidePaintedCoverage`!
    let epoch = rune_core::time::now();
    let vp = PresentRect::new(0.0, 0.0, 300.0, 240.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, epoch);
    let spec = RetainedLayerSpec::new(RetainedLayerId(19)).with_scroll(ScrollConfig::vertical(
        PopulatedRange::vertical(0.0, 600.0),
        0.0,
    ));
    let content = RetainedLayerContent {
        key: LayerContentKey(1),
        layer_id: RetainedLayerId(19),
        root_node: NodeId(19),
        base_bounds: PresentRect::new(0.0, 0.0, 200.0, 160.0),
        base_clip: vp,
        base_scroll_offset: Vec2::ZERO,
        dpi_scale: 1.0,
        instances: vec![rect_inst(0.0, 0.0, 200.0, 80.0, NO_CLIP)].into(),
        marks: None,
        z_slot: 0,
        surface_slot: 0,
        hit_slot: 0,
        wheel_slot: 0,
        help_slot: 0,
        drop_slot: 0,
        overlay_slot: 0,
        overlay_occluders: Vec::new(),
        occluders_overflowed: false,
        targets: Vec::new(),
        wheel_targets: Vec::new(),
        help_targets: Vec::new(),
        overlay_local_rects: Vec::new(),
        glyph_pages_mask: 0,
        painted_coverage: short_y,
        virtual_window: None,
        scroll_chrome: None,
        scroll_fade: None,
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        stationary_targets: Default::default(),
        has_stationary_targets: false,
        content_hash: 2,
    };
    bridge
        .frame_captures
        .push(crate::bridge::CapturedLayer::Eligible { spec, content });
    let f1 = bridge.commit_captures(vp, 1.0, 0.0).unwrap();
    let mut inst_buf = Vec::new();
    let mut marks = Vec::new();
    let mut ov = Vec::new();
    bridge.save_base_and_composite(
        &f1,
        &mut inst_buf,
        &mut marks,
        &mut ov,
        false,
        std::iter::empty(),
        std::iter::empty(),
        std::iter::empty(),
    );
    assert_eq!(
        bridge.plan_arm_single_layer(&f1, [300, 240], 1, 1),
        Err(PoseRejectReason::OutsidePaintedCoverage)
    );
}

#[test]
fn open_capture_note_unpainted_narrows_above_below_overlap_and_straddle_spans() {
    use crate::bridge::OpenRetainedCapture;
    use crate::pose::POSE_AXIS_Y;
    use crate::types::LayerTraits;

    let make_cap = || OpenRetainedCapture {
        node_index: 1,
        root_node: NodeId(1),
        spec: RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 1000.0),
            200.0,
        )),
        layer_depth: 0,
        inst_start: 0,
        surface_start: 0,
        hit_start: 0,
        wheel_start: 0,
        help_start: 0,
        drop_start: 0,
        overlay_start: 0,
        shader_start: 0,
        mask_start: 0,
        material_start: 0,
        base_bounds: PresentRect::new(20.0, 40.0, 200.0, 160.0),
        base_clip: PresentRect::new(0.0, 0.0, 320.0, 240.0),
        outer_clip_px: [40.0, 80.0, 440.0, 400.0],
        cull_rect_px: NO_CLIP,
        dpi_scale: 2.0,
        baked_scroll_offset: Vec2::new(0.0, 200.0), // visible local Y = [200, 360]
        proven_interval: PopulatedRange::vertical(0.0, 1000.0),
        scroll_axes_mask: POSE_AXIS_Y,
        culled_any: false,
        fixed_viewport_box: true,
        children_active: true,
        cycles_active: true,
        budget_exceeded: false,
        early_traits: LayerTraits::SUPPORTED_2D,
        has_pose_blocking_descendants: false,
        early_fallback: None,
        duplicate_id: false,
        stationary: Default::default(),
        scroll_fade: None,
    };

    // 1. Omitted bands above [0, 90] and below [640, 1000] narrow proven_interval to [90, 640].
    let mut cap = make_cap();
    cap.note_unpainted_local([10.0, 0.0, 190.0, 90.0]);
    cap.note_unpainted_local([10.0, 640.0, 190.0, 1000.0]);
    assert!(cap.culled_any);
    assert_eq!(cap.proven_interval, PopulatedRange::vertical(90.0, 640.0));

    // 2. Unpainted region straddling the entire visible viewport [150, 500] collapses interval!
    let mut straddle = make_cap();
    straddle.note_unpainted_local([0.0, 150.0, 200.0, 500.0]);
    assert_eq!(
        straddle.proven_interval.min_y, straddle.proven_interval.max_y,
        "straddling unpainted span must collapse interval so no offset can pass covers_scroll_offset"
    );

    // 3. Unpainted hole strictly inside the visible viewport [240, 280] also collapses interval!
    let mut hole = make_cap();
    hole.note_unpainted_local([0.0, 240.0, 200.0, 280.0]);
    assert_eq!(hole.proven_interval.min_y, hole.proven_interval.max_y);

    // 4. Off-axis box horizontally outside a purely vertical scroller [250..320] does not falsely shrink Y.
    let mut off_x = make_cap();
    off_x.note_unpainted_local([250.0, 400.0, 320.0, 500.0]);
    assert!(!off_x.culled_any);
    assert_eq!(off_x.proven_interval, PopulatedRange::vertical(0.0, 1000.0));
}

#[test]
fn armed_scroll_chrome_evaluates_thumb_quads_hit_rects_and_separate_telemetry() {
    use crate::pose::{
        ArmedScrollChrome, POSE_CHROME_QUAD_BYTES, PoseSubmit, VerticalNativeChromeSpec,
    };

    for scale in [1.0f32, 1.5, 2.0] {
        let template = rect_inst(
            (214.0 * scale).round(),
            (6.0 * scale).round(),
            (4.0 * scale).round(),
            (44.0 * scale).round(),
            NO_CLIP,
        );
        let chrome = ArmedScrollChrome {
            spec: VerticalNativeChromeSpec {
                viewport_size: [220.0, 160.0],
                max_scroll: [0.0, 320.0],
                strip_width: 8.0,
                thumb_width: 4.0,
                widest_width: 4.0,
                edge_gap: 2.0,
                top_offset: 0.0,
                end_offset: 0.0,
                inset: 4.0,
                min_thumb: 32.0,
                clear_border: 2.0,
                device_pixels: scale,
                gutter: false,
                centered: false,
                thumb_only: false,
                rtl: false,
            },
            outer_origin: [0.0, 0.0],
            pinh_dxy: [0.0, 0.0],
            pinh_rigid: [0.0, 0.0],
            hit_clip_pt: NO_CLIP,
            dpi_scale: scale,
            arm_logical_scroll_y: 0.0,
            arm_base_scroll_y: 0.0,
            overlay: true,
            track_node: NodeId(100),
            slot_node: NodeId(101),
            thumb_node: NodeId(102),
            press_node: NodeId(103),
            base_thumb_slot: Some(2), // z_slot == prefix_end == 2 -> gpu_slot = 2 + 12 = 14 (in suffix 14..16)
            thumb_template: Some(template),
        };

        let mut armed = armed_layer(PopulatedRange::vertical(0.0, 480.0));
        armed.dpi_scale = scale;
        armed.scroll_chrome = Some(chrome);

        let mut state = PoseFastPathState::Full;
        let mut tel = PoseTelemetry::default();
        assert_eq!(
            step_pose_fast_path(&mut state, PoseFastPathEvent::Arm(armed.clone()), &mut tel),
            PoseFastPathEffect::None
        );

        let bounds = PresentRect::new(0.0, 0.0, 240.0, 160.0);
        let target_px = [
            (320.0 * scale).round() as u32,
            (240.0 * scale).round() as u32,
        ];
        let s1 = sample_for(
            RetainedLayerId(1),
            bounds,
            bounds,
            Vec2::new(0.0, 160.0),
            PopulatedRange::vertical(0.0, 480.0),
            false,
        );
        let effect = step_pose_fast_path(
            &mut state,
            PoseFastPathEvent::BeginPose(PoseFrameInput {
                frame_id: FrameId(2),
                scene_gen: SceneGeneration(1),
                surface_gen: SurfaceGeneration(1),
                device_gen: DeviceGeneration(1),
                viewport: PresentRect::new(0.0, 0.0, 320.0, 240.0),
                dpi_scale: scale,
                target_size_px: target_px,
                atlas_epoch: 10,
                binding_epoch: 20,
                sample: s1,
            }),
            &mut tel,
        );
        let PoseFastPathEffect::DrawPose(plan) = effect else {
            panic!("expected DrawPose, got {effect:?}");
        };
        assert_eq!(plan.chrome_count, 1);
        assert_eq!(plan.chrome_quads()[0].slot, 14, "suffix slot 2 + 12 = 14");
        assert!(
            plan.chrome_quads()[0].instance.rect[1] > template.rect[1],
            "thumb Y moved down at 50% scroll"
        );

        let _ = step_pose_fast_path(
            &mut state,
            PoseFastPathEvent::SubmitSucceededWithStats {
                encoded_frame_id: FrameId(2),
                submit: PoseSubmit::with_chrome_quads(true, 1),
            },
            &mut tel,
        );
        assert_eq!(tel.pose_only_frames, 1);
        assert_eq!(tel.pose_only_16b_writes, 1);
        assert_eq!(tel.pose_only_bytes_written, POSE_PROJECTION_UNIFORM_BYTES);
        assert_eq!(tel.pose_chrome_frames, 1);
        assert_eq!(tel.pose_chrome_quad_writes, 1);
        assert_eq!(tel.pose_chrome_bytes_written, POSE_CHROME_QUAD_BYTES);
        assert_eq!(
            tel.total_pose_payload_bytes(),
            POSE_PROJECTION_UNIFORM_BYTES + POSE_CHROME_QUAD_BYTES
        );

        // Unchanged chrome frame accounts 16 B projection + 0 B chrome!
        let _ = step_pose_fast_path(
            &mut state,
            PoseFastPathEvent::BeginPose(PoseFrameInput {
                frame_id: FrameId(3),
                scene_gen: SceneGeneration(1),
                surface_gen: SurfaceGeneration(1),
                device_gen: DeviceGeneration(1),
                viewport: PresentRect::new(0.0, 0.0, 320.0, 240.0),
                dpi_scale: scale,
                target_size_px: target_px,
                atlas_epoch: 10,
                binding_epoch: 20,
                sample: s1,
            }),
            &mut tel,
        );
        let _ = step_pose_fast_path(
            &mut state,
            PoseFastPathEvent::SubmitSucceededWithStats {
                encoded_frame_id: FrameId(3),
                submit: PoseSubmit::PROJECTION_ONLY,
            },
            &mut tel,
        );
        assert_eq!(
            tel.pose_only_bytes_written,
            2 * POSE_PROJECTION_UNIFORM_BYTES
        );
        assert_eq!(tel.pose_chrome_frames, 2);
        assert_eq!(tel.pose_chrome_quad_writes, 1);
        assert_eq!(tel.pose_chrome_bytes_written, POSE_CHROME_QUAD_BYTES);
    }

    // Slot out-of-bounds (`base_thumb_slot = 99` -> `gpu_slot = 111 >= 16`) rejects fail-closed!
    let mut bad_armed = armed_layer(PopulatedRange::vertical(0.0, 480.0));
    bad_armed.scroll_chrome = Some(ArmedScrollChrome {
        spec: VerticalNativeChromeSpec {
            viewport_size: [220.0, 160.0],
            max_scroll: [0.0, 320.0],
            strip_width: 8.0,
            thumb_width: 4.0,
            widest_width: 4.0,
            edge_gap: 2.0,
            top_offset: 0.0,
            end_offset: 0.0,
            inset: 4.0,
            min_thumb: 32.0,
            clear_border: 2.0,
            device_pixels: 1.0,
            gutter: false,
            centered: false,
            thumb_only: false,
            rtl: false,
        },
        outer_origin: [0.0, 0.0],
        pinh_dxy: [0.0, 0.0],
        pinh_rigid: [0.0, 0.0],
        hit_clip_pt: NO_CLIP,
        dpi_scale: 1.0,
        arm_logical_scroll_y: 0.0,
        arm_base_scroll_y: 0.0,
        overlay: false,
        track_node: NodeId(100),
        slot_node: NodeId(101),
        thumb_node: NodeId(102),
        press_node: NodeId(103),
        base_thumb_slot: Some(99),
        thumb_template: Some(rect_inst(214.0, 6.0, 4.0, 44.0, NO_CLIP)),
    });
    let mut s_bad = PoseFastPathState::Full;
    let mut t_bad = PoseTelemetry::default();
    assert_eq!(
        step_pose_fast_path(&mut s_bad, PoseFastPathEvent::Arm(bad_armed), &mut t_bad),
        PoseFastPathEffect::ReleaseGpuBindings
    );
    assert_eq!(
        t_bad.rejection_count(PoseRejectReason::UnsupportedSubtree),
        1
    );
}
