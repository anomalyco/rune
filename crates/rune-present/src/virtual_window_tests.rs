//! Unit tests for [`VirtualWindowCertificate`] `O(1)` admission, remount-edge bounds,
//! `on_visible_rows` boundary preservation, and presenter `BeginPose` / re-arm validation.

use std::sync::Arc;

use rune_motion::{NodeId, Vec2};

use crate::content::{LayerContentKey, RetainedLayerContent, RetainedLayerSpec};
use crate::geom::{PopulatedRange, PresentRect};
use crate::pose::{
    ArmedPoseLayer, PaintedCoverage, PoseFastPathEffect, PoseFastPathEvent, PoseFastPathState,
    PoseFrameInput, PoseRejectReason, PoseTelemetry, step_pose_fast_path,
};
use crate::types::{
    CompositingMode, DeviceGeneration, FrameId, RetainedLayerId, SceneGeneration, ScrollConfig,
    SurfaceGeneration, TargetGeneration,
};
use crate::virtual_window::{
    POSE_MAX_REARM_COMMITS, POSE_VIRTUAL_REBASE_LIMIT_PT, VirtualWindowCertificate,
};

fn sample_cert() -> VirtualWindowCertificate {
    // 400 rows * 30pt = 12,000pt list inside a 200x150 viewport (`scroll_max_y = 11,850`).
    // Mounted rows: 90..115 -> [2,700, 3,450] (overscan 2.0 vp = 300pt each side around [3,000, 3,150]).
    // `edge_vp = 1.75` -> `edge_pt = 262.5`:
    //   `!needs_window` requires `list_offset >= 2,700 + 262.5 = 2,962.5`
    //   and `list_offset + 150 <= 3,450 - 262.5 = 3,187.5` -> `list_offset <= 3,037.5`!
    VirtualWindowCertificate {
        owner_node: NodeId(10),
        list_node: NodeId(11),
        commit_gen: 3,
        nodes_gen: 5,
        keys_gen: 1,
        layout_gen: 2,
        extents_gen: 2,
        total_rows: 400,
        mounted_start: 90,
        mounted_end: 115,
        content_origin: Vec2::new(20.0, 40.0),
        viewport: PresentRect::new(0.0, 0.0, 320.0, 240.0),
        dpi_scale: 2.0,
        list_top_pt: 0.0,
        list_pad_top_pt: 0.0,
        list_viewport_pt: 150.0,
        scroll_max_y_pt: 11_850.0,
        max_list_offset_pt: 11_850.0,
        edge_pt: 262.5,
        mounted_start_end_pt: 2_700.0,
        mounted_end_start_pt: 3_450.0,
        painted_interval: PopulatedRange::vertical(2_700.0, 3_450.0),
        has_visible_rows_observer: false,
        observed_visible_start: 0,
        observed_visible_end: 0,
        visible_offset_min_pt: f64::NEG_INFINITY,
        visible_offset_max_excl_pt: f64::INFINITY,
        visible_bottom_min_excl_pt: f64::NEG_INFINITY,
        visible_bottom_max_incl_pt: f64::INFINITY,
        offset_min_pt: f64::NEG_INFINITY,
        offset_max_pt: f64::INFINITY,
        offset_min_inclusive: true,
        offset_max_inclusive: true,
        mounted_row_bounds: (90..115)
            .map(|r| ((r as f64) * 30.0, ((r + 1) as f64) * 30.0))
            .collect::<Arc<[(f64, f64)]>>(),
        pinned_headers_len: 0,
        pinned_headers: Default::default(),
    }
}

#[test]
fn certificate_enforces_both_painted_interval_and_remount_edge_bounds() {
    let cert = sample_cert();
    let vp_size = Vec2::new(200.0, 150.0);
    assert!(cert.validate_static(NodeId(10), PresentRect::new(0.0, 0.0, 320.0, 240.0), 2.0));
    assert!(!cert.validate_static(NodeId(99), PresentRect::new(0.0, 0.0, 320.0, 240.0), 2.0));

    // Inside `[2962.5, 3037.5]` (`0.25` vp safe window either side of `3,000.0`) -> admits!
    assert!(cert.admits_scroll_offset(0.0, 3_000.0, vp_size));
    assert!(cert.admits_scroll_offset(0.0, 2_962.5, vp_size));
    assert!(cert.admits_scroll_offset(0.0, 3_037.5, vp_size));

    // Even though `[2700, 3450]` is painted (`2_900 + 150 <= 3_450`), `2_962.0` crosses `edge_pt`
    // (`needs_window == true`) and MUST reject so normal virtual refill runs on time!
    assert!(!cert.admits_scroll_offset(0.0, 2_962.0, vp_size));
    assert!(!cert.admits_scroll_offset(0.0, 3_038.0, vp_size));

    // Conversely, if glyph/leaf culling shrank `painted_interval.max_y` to `3,165.0` (tighter than
    // `3,037.5 + 150 = 3,187.5`), `3,020.0` MUST reject even though `!needs_window` holds!
    let mut tighter_paint = cert.clone();
    tighter_paint.painted_interval = PopulatedRange::vertical(2_700.0, 3_165.0);
    assert!(tighter_paint.admits_scroll_offset(0.0, 3_014.0, vp_size));
    assert!(!tighter_paint.admits_scroll_offset(0.0, 3_020.0, vp_size));

    // Rejects horizontal drift, non-finite, negative/overscrolled, and rebased (`>= 2^17`) offsets.
    assert!(!cert.admits_scroll_offset(4.0, 3_000.0, vp_size));
    assert!(!cert.admits_scroll_offset(0.0, f64::NAN, vp_size));
    assert!(!cert.admits_scroll_offset(0.0, -2.0, vp_size));
    assert!(!cert.admits_scroll_offset(0.0, POSE_VIRTUAL_REBASE_LIMIT_PT, vp_size));
}

#[test]
fn certificate_with_header_offset_and_visible_rows_observer_stops_at_row_boundary() {
    // List starts below a 50pt static header (`list_top_pt = 50.0`), with 80pt tall bands inside a
    // 150pt viewport. At `scroll_y = 65.0` -> `list_offset = 15.0` (`[15, 165]` intersects bands
    // `0` `[0, 80]`, `1` `[80, 160]`, and `2` `[160, 240]` -> `visible_range = 0..3`).
    let mut cert = sample_cert();
    cert.mounted_start = 0;
    cert.mounted_end = 10;
    cert.mounted_row_bounds = (0..10)
        .map(|r| ((r as f64) * 80.0, ((r + 1) as f64) * 80.0))
        .collect::<Arc<[(f64, f64)]>>();
    cert.list_top_pt = 50.0;
    cert.mounted_start_end_pt = 0.0;
    cert.mounted_end_start_pt = 800.0;
    cert.painted_interval = PopulatedRange::vertical(0.0, 850.0);
    cert.has_visible_rows_observer = true;
    cert.observed_visible_start = 0;
    cert.observed_visible_end = 3;
    cert.visible_offset_min_pt = f64::NEG_INFINITY;
    cert.visible_offset_max_excl_pt = 80.0 - 1e-7;
    cert.visible_bottom_min_excl_pt = 160.0 + 1e-7;
    cert.visible_bottom_max_incl_pt = 240.0 - 1e-7;

    let vp_size = Vec2::new(200.0, 150.0);
    assert!(cert.admits_scroll_offset(0.0, 65.0, vp_size));
    assert!(cert.admits_scroll_offset(0.0, 129.5, vp_size));
    assert!(!cert.admits_scroll_offset(0.0, 59.0, vp_size));
    assert!(!cert.admits_scroll_offset(0.0, 130.5, vp_size));
}

#[test]
fn begin_pose_and_bridge_rearm_gate_virtual_window_certificate_cleanly() {
    let cert = sample_cert();
    let bounds = PresentRect::new(20.0, 40.0, 200.0, 150.0);
    let armed = ArmedPoseLayer {
        layer_id: RetainedLayerId(1),
        layer_generation: TargetGeneration(1),
        root_node: NodeId(10),
        content_key: LayerContentKey(1),
        scene_gen: SceneGeneration(1),
        surface_gen: SurfaceGeneration(1),
        device_gen: DeviceGeneration(1),
        viewport: cert.viewport,
        dpi_scale: cert.dpi_scale,
        base_bounds: bounds,
        prefix_end: 1,
        retained_len: 10,
        total_instances: 12,
        base_scroll_offset: Vec2::new(0.0, 3_000.0),
        painted_coverage: PaintedCoverage::proven(
            cert.painted_interval,
            PresentRect::from_edges(0.0, 2_700.0, 200.0, 3_450.0),
            true,
            0,
            false,
        ),
        virtual_window: Some(cert.clone()),
        scroll_chrome: None,
        scroll_fade: None,
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        atlas_epoch: 1,
        binding_epoch: 1,
        last_frame_id: FrameId(1),
        last_scroll_offset: Vec2::new(0.0, 3_000.0),
        last_translation: Vec2::ZERO,
    };

    let mut state = PoseFastPathState::Full;
    let mut tel = PoseTelemetry::default();
    assert_eq!(
        step_pose_fast_path(&mut state, PoseFastPathEvent::Arm(armed.clone()), &mut tel),
        PoseFastPathEffect::None
    );

    let make_input = |fid: u64, off_y: f32| PoseFrameInput {
        frame_id: FrameId(fid),
        scene_gen: SceneGeneration(1),
        surface_gen: SurfaceGeneration(1),
        device_gen: DeviceGeneration(1),
        viewport: cert.viewport,
        dpi_scale: cert.dpi_scale,
        target_size_px: [640, 480],
        atlas_epoch: 1,
        binding_epoch: 1,
        sample: crate::frame::LayerSample {
            id: RetainedLayerId(1),
            content_id: Some(1),
            generation: TargetGeneration(1),
            local_bounds: bounds,
            screen_bounds: bounds,
            clip_rect: cert.viewport,
            visible_bounds: Some(bounds),
            translation: Vec2::ZERO,
            snapped_translation: Vec2::ZERO,
            translation_velocity: Vec2::ZERO,
            scroll_offset: Vec2::new(0.0, off_y),
            snapped_scroll_offset: Vec2::new(0.0, off_y),
            scroll_velocity: Vec2::ZERO,
            populated_scroll: Some(PopulatedRange::vertical(0.0, 12_000.0)),
            clamped_edges: crate::geom::ClampedEdges::NONE,
            opacity: 1.0,
            compositing: CompositingMode::Direct,
            has_active_motion: false,
            pinned_for_composition: false,
        },
    };

    assert!(matches!(
        step_pose_fast_path(
            &mut state,
            PoseFastPathEvent::BeginPose(make_input(2, 3_025.0)),
            &mut tel,
        ),
        PoseFastPathEffect::DrawPose(_)
    ));
    let _ = step_pose_fast_path(
        &mut state,
        PoseFastPathEvent::SubmitSucceeded {
            encoded_frame_id: FrameId(2),
        },
        &mut tel,
    );

    assert_eq!(
        step_pose_fast_path(
            &mut state,
            PoseFastPathEvent::BeginPose(make_input(3, 3_045.0)),
            &mut tel,
        ),
        PoseFastPathEffect::RequestFullCommit {
            authoritative_offset: Some(Vec2::new(0.0, 3_045.0)),
            residual_delta: Vec2::ZERO,
            reason: PoseRejectReason::OutsidePaintedCoverage,
        }
    );

    let vp = cert.viewport;
    let mut bridge =
        crate::bridge::PresentBridge::new(vp, 2.0, true, false, rune_core::time::now());
    let spec = RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(ScrollConfig::vertical(
        PopulatedRange::vertical(0.0, 12_000.0),
        3_000.0,
    ));
    let inst = rune_paint::Instance {
        rect: [40.0, 80.0, 400.0, 60.0],
        clip: rune_paint::NO_CLIP,
        params: [0.0, rune_paint::KIND_RECT, 0.0, 0.0],
        ..bytemuck::Zeroable::zeroed()
    };
    let content = RetainedLayerContent {
        key: LayerContentKey(1),
        layer_id: RetainedLayerId(1),
        root_node: NodeId(10),
        base_bounds: bounds,
        base_clip: vp,
        base_scroll_offset: Vec2::new(0.0, 3_000.0),
        dpi_scale: 2.0,
        instances: vec![inst].into(),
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
        painted_coverage: armed.painted_coverage,
        virtual_window: Some(cert.clone()),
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
    let f1 = bridge.commit_captures(vp, 2.0, 0.0).unwrap();
    let (mut ib, mut mb, mut ob) = (Vec::new(), Vec::new(), Vec::new());
    bridge.save_base_and_composite(
        &f1,
        &mut ib,
        &mut mb,
        &mut ob,
        false,
        core::iter::empty(),
        core::iter::empty(),
        core::iter::empty(),
    );
    let (armed_b, _) = bridge.plan_arm_single_layer(&f1, [640, 480], 1, 1).unwrap();
    let _ = bridge.commit_armed_pose(armed_b);
    assert!(!bridge.wants_lazy_pose_arm());

    let _ = bridge.send_property(
        crate::patch::PropertyUpdate::ScrollDelta {
            id: RetainedLayerId(1),
            delta: Vec2::new(0.0, 50.0),
        },
        0.016,
    );
    let mut ov = Vec::new();
    assert_eq!(
        bridge.try_begin_pose_frame(0.016, vp, 2.0, [640, 480], 1, 1, &mut ov),
        Err(PoseRejectReason::OutsidePaintedCoverage)
    );
    assert!(
        bridge.wants_lazy_pose_arm(),
        "OutsidePaintedCoverage handoff must arm bounded same-gesture re-arm"
    );

    for step in 1..=POSE_MAX_REARM_COMMITS {
        bridge.save_base_and_composite(
            &f1,
            &mut ib,
            &mut mb,
            &mut ob,
            false,
            core::iter::empty(),
            core::iter::empty(),
            core::iter::empty(),
        );
        assert!(
            bridge.wants_lazy_pose_arm(),
            "step {step} <= POSE_MAX_REARM_COMMITS must remain pending"
        );
    }
    bridge.save_base_and_composite(
        &f1,
        &mut ib,
        &mut mb,
        &mut ob,
        false,
        core::iter::empty(),
        core::iter::empty(),
        core::iter::empty(),
    );
    assert!(
        !bridge.wants_lazy_pose_arm(),
        "must expire cleanly to Idle after POSE_MAX_REARM_COMMITS commits"
    );
}

#[test]
fn certificate_enforces_scroll_threshold_interval_open_and_closed_bounds() {
    let vp_size = Vec2::new(200.0, 150.0);

    // Open upper bound (`y < 3_010.0`, e.g. `on_near_top(3_010.0)` true or detached `stick_bottom`).
    let mut cert_open_hi = sample_cert();
    cert_open_hi.offset_max_pt = 3_010.0;
    cert_open_hi.offset_max_inclusive = false;
    assert!(cert_open_hi.admits_scroll_offset(0.0, 3_009.999, vp_size));
    assert!(!cert_open_hi.admits_scroll_offset(0.0, 3_010.0, vp_size));
    // Whole-pixel snapped companion at `3_010.0` stays geometrically valid while raw `3_009.6` is `< 3_010.0`.
    assert!(cert_open_hi.admits_scroll_offset(0.0, 3_009.6, vp_size));
    assert!(cert_open_hi.admits_visual_scroll_offset(0.0, 3_010.0, vp_size));

    // Closed lower bound (`y >= 2_990.0`, e.g. `on_near_top(2_990.0)` false).
    let mut cert_closed_lo = sample_cert();
    cert_closed_lo.offset_min_pt = 2_990.0;
    cert_closed_lo.offset_min_inclusive = true;
    assert!(cert_closed_lo.admits_scroll_offset(0.0, 2_990.0, vp_size));
    assert!(!cert_closed_lo.admits_scroll_offset(0.0, 2_989.999, vp_size));
}
#[test]
fn composite_straddling_rounded_inner_layer_and_offset_fade_wrap_slice_once_without_corruption() {
    use std::sync::Arc;

    use rune_paint::{Instance, Kind, LayerSpec, NO_CLIP, pack_clip_radii, pack_fade};

    use crate::composite::append_sampled_layer_instances;
    use crate::frame::LayerSample;
    use crate::geom::ClampedEdges;
    use crate::virtual_window::ScrollThresholdBounds;

    let card_clip = [10.0f32, -8.0, 190.0, 28.0];
    let mut inner_begin = Instance::begin_layer(
        [10.0, -8.0, 180.0, 36.0],
        card_clip,
        LayerSpec {
            opacity: 0.5,
            ..LayerSpec::default()
        },
    );
    inner_begin.fade[3] = pack_clip_radii(card_clip, [8.0; 4]);
    let fill_a = Instance {
        rect: [10.0, -8.0, 180.0, 36.0],
        clip: NO_CLIP,
        fill: [0.8, 0.2, 0.3, 1.0],
        params: [0.0, rune_paint::KIND_RECT, 0.0, 1.0],
        ..bytemuck::Zeroable::zeroed()
    };
    let faded_glyph = Instance {
        rect: [16.0, -4.0, 80.0, 16.0],
        clip: [16.0, 1.0, 160.0, 20.0],
        fill: [1.0; 4],
        params: [0.0, rune_paint::KIND_RECT, 0.0, 1.0],
        fade: pack_fade(
            [0.0, 24.0, 0.0, 0.0],
            [16.0, 0.0, 160.0, 20.0],
            [16.0, 1.0, 160.0, 20.0],
        ),
        ..bytemuck::Zeroable::zeroed()
    };
    let orig_fade = faded_glyph.fade;
    assert_ne!(
        orig_fade[2] & 0x7f00,
        0,
        "top fade has non-zero 7-bit offset"
    );
    let inner_end = Instance::end_layer();
    // Top-level straddling faded quad + balanced inner rounded-clip opacity layer.
    let raw_slice = vec![faded_glyph, inner_begin, fill_a, inner_end];

    let vp = PresentRect::new(0.0, 0.0, 220.0, 160.0);
    let bounds = PresentRect::new(0.0, 0.0, 200.0, 150.0);
    let content = RetainedLayerContent {
        key: LayerContentKey(9),
        layer_id: RetainedLayerId(9),
        root_node: NodeId(9),
        base_bounds: bounds,
        base_clip: vp,
        base_scroll_offset: Vec2::ZERO,
        dpi_scale: 1.0,
        instances: Arc::new(raw_slice),
        marks: Some(Arc::new(vec![11, 22, 22, 22])),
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
        painted_coverage: PaintedCoverage::default(),
        virtual_window: None,
        scroll_chrome: None,
        scroll_fade: None,
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        stationary_targets: Default::default(),
        has_stationary_targets: false,
        content_hash: 9,
    };

    let make_sample = |compositing| LayerSample {
        id: RetainedLayerId(9),
        content_id: Some(9),
        generation: TargetGeneration(1),
        local_bounds: bounds,
        screen_bounds: bounds,
        clip_rect: vp,
        visible_bounds: Some(bounds),
        translation: Vec2::ZERO,
        snapped_translation: Vec2::ZERO,
        translation_velocity: Vec2::ZERO,
        scroll_offset: Vec2::ZERO,
        snapped_scroll_offset: Vec2::ZERO,
        scroll_velocity: Vec2::ZERO,
        populated_scroll: Some(PopulatedRange::vertical(0.0, 600.0)),
        clamped_edges: ClampedEdges::NONE,
        opacity: 1.0,
        compositing,
        has_active_motion: false,
        pinned_for_composition: false,
    };

    let assert_balanced = |slice: &[Instance]| {
        let mut depth = 0i32;
        let mut opens = 0usize;
        for inst in slice {
            match inst.kind() {
                Some(Kind::Layer) => {
                    depth += 1;
                    opens += 1;
                }
                Some(Kind::LayerEnd) => {
                    depth -= 1;
                    assert!(depth >= 0, "unmatched Kind::LayerEnd");
                }
                _ => {}
            }
        }
        assert_eq!(depth, 0, "unclosed Kind::Layer scope");
        opens
    };

    // 1. Direct compositing wraps ONLY the straddling inner scope (1 outer + 1 inner = 2 total
    //    opens), leaving the non-straddling leading `faded_glyph` unwrapped outside `Kind::Layer`.
    let (mut direct_out, mut direct_marks) = (Vec::new(), Vec::new());
    let n_direct = append_sampled_layer_instances(
        &make_sample(CompositingMode::Direct),
        &content,
        vp,
        1.0,
        &mut direct_out,
        Some(&mut direct_marks),
    );
    assert_eq!(n_direct, 6);
    assert_eq!(direct_marks.len(), 6);
    assert_eq!(assert_balanced(&direct_out), 2);
    assert_eq!(
        direct_out[0].fade, orig_fade,
        "non-straddling faded quad stays unwrapped with zero double-quantization drift"
    );
    assert_eq!(direct_out[1].kind(), Some(Kind::Layer));
    assert_eq!(direct_out[1].clip, [0.0, 0.0, 200.0, 150.0]);
    assert_eq!(
        direct_out[2].clip, card_clip,
        "inner rounded layer keeps original corner centers"
    );
    assert_eq!(direct_out[2].fade[3], inner_begin.fade[3]);

    // 2. IsolatedGroup already wraps in an outer layer with `outer_clip_px`: emits NO extra layer.
    let mut iso_out = Vec::new();
    let n_iso = append_sampled_layer_instances(
        &make_sample(CompositingMode::IsolatedGroup { group_opacity: 0.5 }),
        &content,
        vp,
        1.0,
        &mut iso_out,
        None,
    );
    assert_eq!(n_iso, 6);
    assert_eq!(assert_balanced(&iso_out), 2);

    // 3. Non-virtual `ScrollThresholdBounds` on `PaintedCoverage` enforces open/closed bounds in
    //    `step_pose_fast_path`.
    let tb = ScrollThresholdBounds {
        scroll_max_y_pt: 500.0,
        min_pt: f64::NEG_INFINITY,
        max_pt: 80.0,
        min_inclusive: true,
        max_inclusive: false,
    };
    assert!(tb.admits(79.7));
    assert!(!tb.admits(80.0));
    let non_virt_armed = ArmedPoseLayer {
        layer_id: RetainedLayerId(9),
        layer_generation: TargetGeneration(1),
        root_node: NodeId(9),
        content_key: LayerContentKey(9),
        scene_gen: SceneGeneration(1),
        surface_gen: SurfaceGeneration(1),
        device_gen: DeviceGeneration(1),
        viewport: vp,
        dpi_scale: 1.0,
        base_bounds: bounds,
        prefix_end: 0,
        retained_len: 1,
        total_instances: 1,
        base_scroll_offset: Vec2::new(0.0, 80.0),
        painted_coverage: PaintedCoverage::proven(
            PopulatedRange::vertical(0.0, 600.0),
            PresentRect::new(0.0, 0.0, 200.0, 600.0),
            false,
            0,
            false,
        )
        .with_scroll_axes(false, true)
        .with_fixed_viewport_box(true)
        .with_threshold_bounds(tb),
        virtual_window: None,
        scroll_chrome: None,
        scroll_fade: None,
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        atlas_epoch: 1,
        binding_epoch: 1,
        last_frame_id: FrameId(1),
        last_scroll_offset: Vec2::new(0.0, 79.7),
        last_translation: Vec2::ZERO,
    };
    let mut state = PoseFastPathState::Full;
    let mut tel = PoseTelemetry::default();
    assert_eq!(
        step_pose_fast_path(&mut state, PoseFastPathEvent::Arm(non_virt_armed), &mut tel),
        PoseFastPathEffect::None
    );
    let mut crossing_sample = make_sample(CompositingMode::Direct);
    crossing_sample.scroll_offset = Vec2::new(0.0, 80.2);
    crossing_sample.snapped_scroll_offset = Vec2::new(0.0, 80.0);
    let eff = step_pose_fast_path(
        &mut state,
        PoseFastPathEvent::BeginPose(PoseFrameInput {
            frame_id: FrameId(2),
            scene_gen: SceneGeneration(1),
            surface_gen: SurfaceGeneration(1),
            device_gen: DeviceGeneration(1),
            viewport: vp,
            dpi_scale: 1.0,
            target_size_px: [220, 160],
            atlas_epoch: 1,
            binding_epoch: 1,
            sample: crossing_sample,
        }),
        &mut tel,
    );
    assert!(matches!(
        eff,
        PoseFastPathEffect::RequestFullCommit {
            reason: PoseRejectReason::OutsidePaintedCoverage,
            ..
        }
    ));
}

#[test]
fn visible_range_at_and_slide_observed_visible_cover_overscan_and_fail_closed() {
    let mut cert = sample_cert();
    cert.has_visible_rows_observer = true;
    cert.observed_visible_start = 100;
    cert.observed_visible_end = 105;
    cert.visible_offset_min_pt = 3_000.0;
    cert.visible_offset_max_excl_pt = 3_030.0;
    cert.visible_bottom_min_excl_pt = 3_120.0;
    cert.visible_bottom_max_incl_pt = 3_150.0;
    let vp_size = Vec2::new(200.0, 150.0);

    // Mounted rows 90..115 (30pt each -> [2700, 3450]); safe window is [2962.5, 3037.5].
    assert_eq!(cert.visible_range_at(3_000.0), Some((100, 105)));
    assert_eq!(cert.visible_range_at(3_035.0), Some((101, 107)));
    assert_eq!(cert.visible_range_at(2_965.0), Some((98, 104)));
    assert!(cert.can_slide_visible_range_at(3_035.0));
    assert!(cert.can_slide_visible_range_at(2_965.0));
    assert!(!cert.preserves_visible_range_at(3_035.0));
    assert!(cert.admits_scroll_offset_with_slide(0.0, 3_035.0, vp_size, true));
    assert!(!cert.admits_scroll_offset_with_slide(0.0, 3_035.0, vp_size, false));

    // Slide to (101, 107) in O(1): strict admission now succeeds at 3_035.0 and stays bounded.
    assert!(cert.slide_observed_visible(101, 107));
    assert_eq!((cert.observed_visible_start, cert.observed_visible_end), (101, 107));
    assert!(cert.preserves_visible_range_at(3_035.0));
    assert!(cert.admits_scroll_offset(0.0, 3_035.0, vp_size));
    assert!(!cert.preserves_visible_range_at(3_000.0));

    // Fail-closed: needs_window_at (2_962.0 / 3_038.0), viewport_uncovered_at (2_650.0),
    // OutsidePaintedCoverage, rebase limit, and threshold observer crossings.
    assert_eq!(cert.visible_range_at(2_962.0), None);
    assert_eq!(cert.visible_range_at(3_038.0), None);
    assert_eq!(cert.visible_range_at(2_650.0), None);
    assert_eq!(cert.visible_range_at(POSE_VIRTUAL_REBASE_LIMIT_PT), None);
    assert!(!cert.can_slide_visible_range_at(2_962.0));
    assert!(!cert.can_slide_visible_range_at(3_038.0));

    let mut tighter = cert.clone();
    tighter.painted_interval = PopulatedRange::vertical(2_700.0, 3_170.0);
    assert_eq!(tighter.visible_range_at(3_035.0), None);
    assert!(!tighter.can_slide_visible_range_at(3_035.0));

    let mut bounded = cert.clone();
    bounded.offset_max_pt = 3_020.0;
    bounded.offset_max_inclusive = false;
    assert_eq!(bounded.visible_range_at(3_035.0), Some((101, 107)));
    assert!(!bounded.can_slide_visible_range_at(3_035.0));

    // Never widens beyond [mounted_start, mounted_end) or missing table.
    assert!(!cert.slide_observed_visible(89, 105));
    assert!(!cert.slide_observed_visible(101, 116));
    assert!(!cert.slide_observed_visible(108, 105));
    assert_eq!((cert.observed_visible_start, cert.observed_visible_end), (101, 107));

    let mut no_bounds = cert.clone();
    no_bounds.mounted_row_bounds = Arc::from([]);
    assert_eq!(no_bounds.visible_range_at(3_035.0), None);
    assert!(!no_bounds.can_slide_visible_range_at(3_035.0));
    assert!(!no_bounds.slide_observed_visible(100, 105));

    // Exact f64 precision regression: ten 20.1f32 rows sum to 201.00000381469727 in f64 (whereas
    // f32 truncates to 201.0). Row 9 must remain visible at exact offset 201.0 without f32 drift!
    let row_h = f64::from(20.1f32);
    let mut sum = 0.0_f64;
    let exact_bounds: Arc<[(f64, f64)]> = (0..30)
        .map(|_| {
            let top = sum;
            sum += row_h;
            (top, sum)
        })
        .collect();
    let mut f64_cert = sample_cert();
    f64_cert.total_rows = 30;
    f64_cert.mounted_start = 0;
    f64_cert.mounted_end = 30;
    f64_cert.list_viewport_pt = 100.0;
    f64_cert.scroll_max_y_pt = sum - 100.0;
    f64_cert.max_list_offset_pt = sum - 100.0;
    f64_cert.mounted_start_end_pt = 0.0;
    f64_cert.mounted_end_start_pt = sum;
    f64_cert.painted_interval = PopulatedRange::vertical(0.0, sum as f32);
    f64_cert.has_visible_rows_observer = true;
    f64_cert.mounted_row_bounds = exact_bounds;
    assert!(
        f64_cert.mounted_row_bounds[9].1 > 201.0,
        "10 * f64::from(20.1f32) must exceed 201.0 in exact f64"
    );
    assert_eq!(f64_cert.visible_range_at(201.0), Some((9, 15)));
    assert_eq!(f64_cert.visible_range_at(f64_cert.mounted_row_bounds[9].1), Some((10, 15)));
    assert!(f64_cert.slide_observed_visible_at(10, 15, f64_cert.mounted_row_bounds[9].1, f64_cert.mounted_row_bounds[9].1));
    assert!(f64_cert.preserves_visible_range_at(f64_cert.mounted_row_bounds[9].1));
}

#[test]
fn arm_attempt_state_machine_deferred_allows_same_rev_while_failed_suppresses_until_advance() {
    use crate::bridge::{ArmAttemptEvent, ArmAttemptState, PresentBridge, step_arm_attempt};

    // 1. Pure state machine transitions.
    let mut st = ArmAttemptState::default();
    assert_eq!(st, ArmAttemptState::Untried);
    step_arm_attempt(&mut st, ArmAttemptEvent::Deferred { rev: 5 });
    assert_eq!(st, ArmAttemptState::Deferred { rev: 5 });
    step_arm_attempt(&mut st, ArmAttemptEvent::Armed { rev: 5 });
    assert_eq!(st, ArmAttemptState::Armed { rev: 5 });
    step_arm_attempt(&mut st, ArmAttemptEvent::Reset);
    assert_eq!(st, ArmAttemptState::Untried);
    step_arm_attempt(&mut st, ArmAttemptEvent::Failed { rev: 5 });
    assert_eq!(st, ArmAttemptState::Failed { rev: 5 });
    step_arm_attempt(&mut st, ArmAttemptEvent::Failed { rev: 0 });
    assert_eq!(st, ArmAttemptState::Untried);

    // 2. PresentBridge integration: Deferred never blocks same base_stream_rev, while Failed
    //    suppresses retries until base_stream_rev advances.
    let vp = PresentRect::new(0.0, 0.0, 320.0, 240.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, rune_core::time::now());
    let content = RetainedLayerContent {
        key: LayerContentKey(1),
        layer_id: RetainedLayerId(7),
        root_node: NodeId(7),
        base_bounds: PresentRect::new(0.0, 0.0, 200.0, 150.0),
        base_clip: PresentRect::new(0.0, 0.0, 200.0, 150.0),
        base_scroll_offset: Vec2::ZERO,
        dpi_scale: 1.0,
        instances: Arc::new(Vec::new()),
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
        painted_coverage: PaintedCoverage::default(),
        virtual_window: None,
        scroll_chrome: None,
        scroll_fade: None,
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        stationary_targets: Default::default(),
        has_stationary_targets: false,
        content_hash: 1,
    };
    let spec = RetainedLayerSpec::new(RetainedLayerId(7))
        .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 1_000.0), 0.0));
    let commit_rev = |b: &mut PresentBridge, hash: u64| {
        let mut c = content.clone();
        c.content_hash = hash;
        b.frame_captures.push(crate::bridge::CapturedLayer::Eligible {
            spec: spec.clone(),
            content: c,
        });
        let frame = b.commit_captures(vp, 1.0, 0.0).expect("frame");
        let (mut inst, mut marks, mut ov) = (Vec::new(), Vec::new(), Vec::new());
        b.save_base_and_composite(
            &frame,
            &mut inst,
            &mut marks,
            &mut ov,
            false,
            core::iter::empty(),
            core::iter::empty(),
            core::iter::empty(),
        );
    };

    assert!(bridge.already_attempted_arm_for_current_rev(), "rev 0 cannot arm yet");
    commit_rev(&mut bridge, 1);
    let rev1 = bridge.base_stream_rev();
    assert!(rev1 > 0);
    assert!(!bridge.already_attempted_arm_for_current_rev());

    // Transient deferral at rev1 must NOT block a subsequent settled attempt at rev1.
    bridge.note_arm_deferred_for_current_rev();
    assert_eq!(bridge.arm_attempt_state(), ArmAttemptState::Deferred { rev: rev1 });
    assert!(!bridge.already_attempted_arm_for_current_rev());

    // Structural failure at rev1 suppresses retry at rev1, then clears once rev advances.
    bridge.note_arm_failed_for_current_rev();
    assert_eq!(bridge.arm_attempt_state(), ArmAttemptState::Failed { rev: rev1 });
    assert!(bridge.already_attempted_arm_for_current_rev());

    commit_rev(&mut bridge, 2);
    let rev2 = bridge.base_stream_rev();
    assert!(rev2 > rev1);
    assert!(!bridge.already_attempted_arm_for_current_rev());

    // Armed at rev2 suppresses duplicate arming at rev2.
    bridge.mark_arm_attempted_for_current_rev();
    assert_eq!(bridge.arm_attempt_state(), ArmAttemptState::Armed { rev: rev2 });
    assert!(bridge.already_attempted_arm_for_current_rev());
}

#[test]
fn invalid_offset_bounds_fail_closed_without_clamping() {
    let vp = Vec2::new(200.0, 150.0);
    for bad in [-1.0, f64::NAN, f64::INFINITY] {
        for field in 0..3 {
            let mut cert = sample_cert();
            cert.has_visible_rows_observer = true;
            match field {
                0 => cert.max_list_offset_pt = bad,
                1 => cert.scroll_max_y_pt = bad,
                _ => cert.list_viewport_pt = bad,
            }
            assert!(!cert.preserves_visible_range_at(3_000.0));
            assert_eq!(cert.visible_range_at(3_000.0), None);
            assert!(!cert.can_slide_visible_range_at(3_000.0));
            assert!(!cert.slide_observed_visible(100, 105));
            assert!(!cert.slide_observed_visible_at(100, 105, 3_000.0, 3_000.0));
            assert!(!cert.admits_visual_scroll_offset_with_slide(0.0, 3_000.0, vp, true));
            assert!(!cert.admits_scroll_offset_with_slide(0.0, 3_000.0, vp, true));
        }
    }

    let mut zero_vp = sample_cert();
    zero_vp.has_visible_rows_observer = true;
    zero_vp.list_viewport_pt = 0.0;
    assert!(!zero_vp.preserves_visible_range_at(3_000.0));
    assert_eq!(zero_vp.visible_range_at(3_000.0), None);
    assert!(!zero_vp.can_slide_visible_range_at(3_000.0));
    assert!(!zero_vp.slide_observed_visible(100, 105));
    assert!(!zero_vp.admits_visual_scroll_offset_with_slide(0.0, 3_000.0, vp, true));

    let mut valid = sample_cert();
    valid.has_visible_rows_observer = true;
    assert!(!valid.preserves_visible_range_at(f64::NAN));
    assert!(!valid.preserves_visible_range_at(f64::INFINITY));
}

#[test]
fn certificate_validates_pinned_headers_bounds_and_slice() {
    let mut cert = sample_cert();
    let vp = PresentRect::new(0.0, 0.0, 320.0, 240.0);
    cert.pinned_headers_len = 2;
    cert.pinned_headers = [0, 40, 0, 0];
    assert_eq!(cert.pinned_headers(), &[0, 40]);
    assert!(cert.validate_static(NodeId(10), vp, 2.0));

    let mut oob = cert.clone();
    oob.pinned_headers[1] = 400;
    assert!(!oob.validate_static(NodeId(10), vp, 2.0));

    let mut too_many = cert.clone();
    too_many.pinned_headers_len = (crate::pose::POSE_MAX_STATIONARY_SPANS as u8) + 1;
    assert!(!too_many.validate_static(NodeId(10), vp, 2.0));
}
