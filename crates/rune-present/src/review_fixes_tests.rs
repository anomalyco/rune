//! Regression tests for frame selection, scroll reporting, and lossless resource fence queuing:
//! - `select_slot` newest eligible `FrameId` preference over earlier late host deadlines.
//! - `ScrollReport` emission whenever internal `sample.moved` is true inside `Reconcile`,
//!   `ScrollImpulse`, and `apply_delta`.
//! - Lossless released GPU `ResourceFence` overflow, backpressure, and bounded batch draining
//!   past `4,096` tokens on both `InlinePresenter` and native `ThreadedPresenter`.

use rune_motion::Vec2;

use super::feedback::{MAX_RELEASED_FENCES, PresenterFeedback};
use super::frame::PresenterConfig;
use super::geom::{PopulatedRange, PresentRect};
use super::inline::InlinePresenter;
use super::patch::{
    PropertyUpdate, ScenePatch, SceneSnapshot, ScrollCommitCorrection, ScrollReport, StructuralOp,
};
use super::query::{HitOutcome, HitQuery, HitRejectReason, HitTimestampTrust};
use super::types::{
    DeviceGeneration, HitRegion, ResourceFence, RetainedLayerDesc, RetainedLayerId,
    SceneGeneration, ScrollConfig, SurfaceGeneration, TargetGeneration, TargetId,
};

fn simple_card_desc(id: u64, target: u64, x: f32, vp: PresentRect) -> RetainedLayerDesc {
    RetainedLayerDesc::new(
        RetainedLayerId(id),
        TargetGeneration(1),
        PresentRect::new(x, 20.0, 100.0, 60.0),
        vp,
    )
    .with_hit_region(HitRegion::new(
        TargetId(target),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 100.0, 60.0),
    ))
}

fn scroll_reports(feedback: Vec<PresenterFeedback>) -> Vec<ScrollReport> {
    feedback
        .into_iter()
        .filter_map(|item| match item {
            PresenterFeedback::ScrollUpdated(r) => Some(r),
            _ => None,
        })
        .collect()
}

#[test]
fn select_slot_picks_newest_eligible_frame_id_over_earlier_late_target() {
    let vp = PresentRect::new(0.0, 0.0, 500.0, 200.0);
    let mut presenter =
        InlinePresenter::new(PresenterConfig::default().with_refresh_hz(120.0), vp, 1.0);

    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![simple_card_desc(1, 10, 0.0, vp)],
    );
    let f1 = presenter.apply_snapshot(snap, 0.0).unwrap();
    // Stamp an unusually late host predicted deadline onto the earlier frame f1.
    assert!(presenter.set_frame_target_present(f1.frame_id, 0.040));

    // Newer frame f2 moves the card to x=200 and gets an earlier eligible deadline (0.025).
    let move_patch = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(1),
        target: Vec2::new(200.0, 0.0),
        spring: None,
    });
    let f2 = presenter.apply_patch(move_patch, 0.010).unwrap().unwrap();
    assert!(presenter.set_frame_target_present(f2.frame_id, 0.025));
    assert!(f2.frame_id > f1.frame_id);

    // At t=0.020 neither frame reached its predicted deadline yet -> rejected (never hits future).
    assert_eq!(
        presenter.hit_test(&HitQuery::press(Vec2::new(250.0, 50.0), 0.020)),
        HitOutcome::Rejected(HitRejectReason::NoPresentedFrame)
    );

    // At t=0.050 BOTH f1 (0.040) and f2 (0.025) are eligible. Newer FrameId f2 MUST win and f1's
    // late host target must NOT mask f2!
    let hit_f2 = presenter.hit_test(&HitQuery::press(Vec2::new(250.0, 50.0), 0.050));
    assert!(
        matches!(hit_f2, HitOutcome::Hit(r) if r.frame_id == f2.frame_id && r.trust == HitTimestampTrust::Predicted),
        "expected newer FrameId f2 to win over earlier late-target f1, got {hit_f2:?}"
    );
    let miss_old = presenter.hit_test(&HitQuery::press(Vec2::new(50.0, 50.0), 0.050));
    assert_eq!(
        miss_old,
        HitOutcome::Miss {
            frame_id: f2.frame_id,
            trust: HitTimestampTrust::Predicted
        }
    );

    // Same ordering invariant holds among Confirmed frames if f1 had a late confirmed timestamp.
    assert!(presenter.confirm_presented(f1.frame_id, 0.045));
    assert!(presenter.confirm_presented(f2.frame_id, 0.030));
    let hit_conf = presenter.hit_test(&HitQuery::press(Vec2::new(250.0, 50.0), 0.050));
    assert!(
        matches!(hit_conf, HitOutcome::Hit(r) if r.frame_id == f2.frame_id && r.trust == HitTimestampTrust::Confirmed),
        "expected newer confirmed FrameId f2 to win, got {hit_conf:?}"
    );
}

#[test]
fn scroll_reports_emit_when_internal_sample_moved_in_reconcile_impulse_and_delta() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let pop = PopulatedRange::vertical(0.0, 5000.0);
    let make_presenter = || {
        let mut p =
            InlinePresenter::new(PresenterConfig::default().with_refresh_hz(120.0), vp, 1.0);
        let layer = RetainedLayerDesc::new(
            RetainedLayerId(1),
            TargetGeneration(1),
            PresentRect::new(0.0, 0.0, 400.0, 300.0),
            vp,
        )
        .with_scroll(ScrollConfig::vertical(pop, 1000.0));
        let snap = SceneSnapshot::new(
            SceneGeneration(1),
            SurfaceGeneration(1),
            DeviceGeneration(1),
            1,
            vp,
            1.0,
            vec![layer],
        );
        let _ = p.apply_snapshot(snap, 0.0);
        let fling = ScenePatch::new(
            1,
            SceneGeneration(2),
            SurfaceGeneration(1),
            DeviceGeneration(1),
        )
        .with_property(PropertyUpdate::ScrollImpulse {
            id: RetainedLayerId(1),
            velocity: Vec2::new(0.0, 1200.0),
            decay: None,
        });
        let _ = p.apply_patch(fling, 0.0).unwrap();
        let _ = p.drain_feedback();
        p
    };

    // 1. ScrollDelta(0, 0) arriving at t=0.050 after momentum moved internally must emit ScrollReport.
    let mut p_delta = make_presenter();
    let zero_delta = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollDelta {
        id: RetainedLayerId(1),
        delta: Vec2::ZERO,
    });
    let _ = p_delta.apply_patch(zero_delta, 0.050).unwrap();
    let reports = scroll_reports(p_delta.drain_feedback());
    assert!(
        reports
            .iter()
            .any(|r| r.presented_offset.y > 1000.0 && r.cumulative_presenter_delta[1] > 0.0),
        "apply_delta must report internal momentum sample movement: {reports:?}"
    );

    // 2. ScrollImpulse(0, 0) arriving at t=0.050 (stopping active momentum via replacement impulse)
    //    must report the internal momentum advancement captured before replacing momentum.
    let mut p_imp = make_presenter();
    let zero_impulse = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollImpulse {
        id: RetainedLayerId(1),
        velocity: Vec2::ZERO,
        decay: None,
    });
    let _ = p_imp.apply_patch(zero_impulse, 0.050).unwrap();
    let reports = scroll_reports(p_imp.drain_feedback());
    assert!(
        reports
            .iter()
            .any(|r| r.presented_offset.y > 1000.0 && r.cumulative_presenter_delta[1] > 0.0),
        "ScrollImpulse must report internal momentum sample movement: {reports:?}"
    );

    // 3. ScrollCommit(Reconcile) arriving at t=0.050 (unclamped!) after internal sample movement
    //    must emit ScrollReport carrying the advanced cumulative delta.
    let mut p_rec = make_presenter();
    let base_report = ScrollReport {
        layer: RetainedLayerId(1),
        scroll_epoch: 1,
        seq: 0,
        presented_offset: Vec2::new(0.0, 1000.0),
        cumulative_presenter_delta: [0.0, 0.0],
        velocity: Vec2::ZERO,
        clamped_edges: super::geom::ClampedEdges::NONE,
    };
    let reconcile = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollCommit {
        id: RetainedLayerId(1),
        correction: ScrollCommitCorrection::reconcile_from(&base_report, Vec2::new(0.0, 1000.0)),
    });
    let _ = p_rec.apply_patch(reconcile, 0.050).unwrap();
    let reports = scroll_reports(p_rec.drain_feedback());
    assert!(
        reports
            .iter()
            .any(|r| r.presented_offset.y > 1000.0 && r.cumulative_presenter_delta[1] > 0.0),
        "Reconcile must report internal momentum sample movement: {reports:?}"
    );
}

#[test]
fn released_resource_fences_are_lossless_past_4096_with_backpressure_and_batch_drain() {
    let total: usize = MAX_RELEASED_FENCES + 1104; // 5,200 unique fences
    let vp = PresentRect::new(0.0, 0.0, 200.0, 200.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default().with_max_in_flight_gpu_frames(1),
        vp,
        1.0,
    );

    let all_fences: Vec<ResourceFence> = (1..=(total as u64)).map(ResourceFence).collect();
    let layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 100.0, 100.0),
        vp,
    )
    .with_resource_fences(all_fences.clone());
    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![layer],
    );
    let f1 = presenter.apply_snapshot(snap, 0.0).unwrap();

    // Remove the layer and retire f1 without draining fences yet -> all 5,200 release at once.
    let remove = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::Remove {
        id: RetainedLayerId(1),
    });
    let _ = presenter.apply_patch(remove, 0.01).unwrap();
    presenter.retire_gpu_frame(f1.frame_id);

    assert!(
        presenter.has_fence_backpressure(),
        "overflow past 4,096 must signal backpressure instead of dropping tokens"
    );
    assert_eq!(presenter.pending_released_fence_count(), total);

    // Secondary bounded batch drain must return every single unique token without loss.
    let mut drained = Vec::new();
    loop {
        let batch = presenter.drain_released_fences_batch(1024);
        if batch.is_empty() {
            break;
        }
        assert!(batch.len() <= 1024);
        drained.extend(batch);
    }
    assert!(!presenter.has_fence_backpressure());
    assert_eq!(presenter.pending_released_fence_count(), 0);
    assert_eq!(drained, all_fences);

    // Re-insert + release 5,200 again, then re-pin fence 5,200 (in overflow!) before drain_all.
    let layer2 = RetainedLayerDesc::new(
        RetainedLayerId(2),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 100.0, 100.0),
        vp,
    )
    .with_resource_fences(all_fences.clone());
    let p_ins = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::Insert {
        layer: Box::new(layer2),
        index: None,
    });
    let f2 = presenter.apply_patch(p_ins, 0.02).unwrap().unwrap();
    let p_rem = ScenePatch::new(
        3,
        SceneGeneration(4),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::Remove {
        id: RetainedLayerId(2),
    });
    let _ = presenter.apply_patch(p_rem, 0.03).unwrap();
    presenter.retire_gpu_frame(f2.frame_id);
    assert!(presenter.has_fence_backpressure());

    let repinned = ResourceFence(total as u64);
    let p_repin = ScenePatch::new(
        4,
        SceneGeneration(5),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::Insert {
        layer: Box::new(
            RetainedLayerDesc::new(
                RetainedLayerId(3),
                TargetGeneration(1),
                PresentRect::new(0.0, 0.0, 50.0, 50.0),
                vp,
            )
            .with_resource_fence(repinned),
        ),
        index: None,
    });
    let _ = presenter.apply_patch(p_repin, 0.04).unwrap();
    let full = presenter.drain_released_fences();
    assert_eq!(full.len(), total - 1);
    assert!(!full.contains(&repinned));
    assert!(!presenter.has_fence_backpressure());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn threaded_presenter_released_fences_are_lossless_past_4096() {
    use super::threaded::{ThreadedPacing, ThreadedPresenter};

    let total: usize = MAX_RELEASED_FENCES + 512;
    let vp = PresentRect::new(0.0, 0.0, 200.0, 200.0);
    let mut presenter = ThreadedPresenter::spawn_with(
        PresenterConfig::default().with_max_in_flight_gpu_frames(1),
        vp,
        1.0,
        ThreadedPacing::Manual,
        None,
    )
    .unwrap();
    let expected: Vec<ResourceFence> = (1..=(total as u64)).map(ResourceFence).collect();
    let desc = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 100.0, 100.0),
        vp,
    )
    .with_resource_fences(expected.clone());
    presenter
        .submit_snapshot(
            SceneSnapshot::new(
                SceneGeneration(1),
                SurfaceGeneration(1),
                DeviceGeneration(1),
                1,
                vp,
                1.0,
                vec![desc],
            ),
            0.0,
        )
        .unwrap();
    assert!(presenter.sync());
    let f1 = presenter.latest_frame().unwrap().frame_id;
    presenter
        .submit_patch(
            ScenePatch::new(
                1,
                SceneGeneration(2),
                SurfaceGeneration(1),
                DeviceGeneration(1),
            )
            .with_structural(StructuralOp::Remove {
                id: RetainedLayerId(1),
            }),
            0.01,
        )
        .unwrap();
    presenter.retire_gpu_frame(f1).unwrap();
    assert!(presenter.sync());

    assert!(presenter.has_fence_backpressure());
    assert_eq!(presenter.pending_released_fence_count(), total);
    let got = presenter.drain_released_fences();
    assert_eq!(got, expected);
    assert!(!presenter.has_fence_backpressure());
    presenter.shutdown();
}

#[test]
fn bridge_wake_deadline_and_advance_to_handle_large_timestamps() {
    use std::sync::Arc;

    use rune_motion::{Decay, NodeId};

    use super::bridge::{CapturedLayer, PresentBridge};
    use super::content::{LayerContentKey, RetainedLayerContent, RetainedLayerSpec};
    use super::pose::PaintedCoverage;

    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let pop = PopulatedRange::vertical(0.0, 5_000.0);

    let make_inline = |start_s: f64| {
        let mut p = InlinePresenter::new(
            PresenterConfig::default()
                .with_refresh_hz(120.0)
                .with_max_catchup_ticks(16),
            vp,
            1.0,
        );
        let layer = RetainedLayerDesc::new(RetainedLayerId(1), TargetGeneration(1), vp, vp)
            .with_scroll(ScrollConfig::vertical(pop, 1_000.0));
        let snap = SceneSnapshot::new(
            SceneGeneration(1),
            SurfaceGeneration(1),
            DeviceGeneration(1),
            1,
            vp,
            1.0,
            vec![layer],
        );
        let _ = p.apply_snapshot(snap, start_s);
        let fling = ScenePatch::new(
            1,
            SceneGeneration(2),
            SurfaceGeneration(1),
            DeviceGeneration(1),
        )
        .with_property(PropertyUpdate::ScrollImpulse {
            id: RetainedLayerId(1),
            velocity: Vec2::new(0.0, 1_200.0),
            decay: Some(Decay::IOS_NORMAL),
        });
        let _ = p.apply_patch(fling, start_s).unwrap();
        p
    };

    // At 1e15 s the 120 Hz step is below 1 ULP while decay still exceeds 1 ULP, so due_s repeats.
    let mut stalled = make_inline(1e15);
    assert_eq!(stalled.next_wake_time(), Some(1e15));
    assert_eq!(stalled.advance_to(1e15).len(), 1);
    assert_eq!(stalled.advance_to(1e15 + 1e4).len(), 2);
    assert!(stalled.is_idle());

    let mut to_max = make_inline(1e15);
    assert_eq!(to_max.advance_to(f64::MAX).len(), 2);
    assert!(to_max.is_idle());

    for t in [1e20, f64::MAX] {
        let mut p = make_inline(t);
        assert!(p.advance_to(t).len() <= 1);
        assert!(p.advance_to(f64::NAN).is_empty());

        let mut bridge = PresentBridge::new(vp, 1.0, true, false, rune_core::time::now());
        let content = RetainedLayerContent {
            key: LayerContentKey(1),
            layer_id: RetainedLayerId(7),
            root_node: NodeId(7),
            base_bounds: vp,
            base_clip: vp,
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
            content_hash: 1,
        };
        let spec = RetainedLayerSpec::new(RetainedLayerId(7))
            .with_scroll(ScrollConfig::vertical(pop, 1_000.0))
            .with_scroll_impulse(1, Vec2::new(0.0, 1_200.0));
        bridge.frame_captures.push(CapturedLayer::Eligible {
            spec: Box::new(spec),
            content: Box::new(content),
        });
        let _ = bridge.commit_captures(vp, 1.0, t);
        assert_eq!(bridge.next_wake_deadline(), None);
    }
}

#[test]
fn armed_scroll_chrome_rejects_non_finite_and_negative_inputs() {
    use bytemuck::Zeroable as _;
    use rune_motion::NodeId;
    use rune_paint::{Instance, KIND_RECT, NO_CLIP};

    use super::pose::{ArmedScrollChrome, VerticalNativeChromeSpec};

    let template = Instance {
        rect: [214.0, 6.0, 4.0, 44.0],
        fill: [0.2, 0.5, 0.9, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let base = ArmedScrollChrome {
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
        overlay: true,
        track_node: NodeId(100),
        slot_node: NodeId(101),
        thumb_node: NodeId(102),
        press_node: NodeId(103),
        base_thumb_slot: Some(2),
        thumb_template: Some(template),
    };
    assert!(base.evaluate(0.0).is_some());

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for field in 0..23 {
            let mut c = base;
            match field {
                0 => c.spec.viewport_size[0] = bad,
                1 => c.spec.viewport_size[1] = bad,
                2 => c.spec.max_scroll[0] = bad,
                3 => c.spec.max_scroll[1] = bad,
                4 => c.spec.strip_width = bad,
                5 => c.spec.thumb_width = bad,
                6 => c.spec.widest_width = bad,
                7 => c.spec.edge_gap = bad,
                8 => c.spec.top_offset = bad,
                9 => c.spec.end_offset = bad,
                10 => c.spec.inset = bad,
                11 => c.spec.min_thumb = bad,
                12 => c.spec.clear_border = bad,
                13 => c.spec.device_pixels = bad,
                14 => c.pinh_dxy[0] = bad,
                15 => c.pinh_dxy[1] = bad,
                16 => c.pinh_rigid[0] = bad,
                17 => c.pinh_rigid[1] = bad,
                18 => c.hit_clip_pt[0] = bad,
                19 => c.hit_clip_pt[1] = bad,
                20 => c.hit_clip_pt[2] = bad,
                21 => c.hit_clip_pt[3] = bad,
                _ => c.dpi_scale = bad,
            }
            assert!(c.evaluate(0.0).is_none(), "field {field} bad={bad}");
        }
        let mut ox = base;
        ox.outer_origin[0] = f64::from(bad);
        assert!(ox.evaluate(0.0).is_none());
        let mut oy = base;
        oy.outer_origin[1] = f64::from(bad);
        assert!(oy.evaluate(0.0).is_none());
    }

    for field in 0..3 {
        let mut c = base;
        match field {
            0 => c.spec.viewport_size[0] = -1.0,
            1 => c.spec.viewport_size[1] = -1.0,
            _ => c.spec.device_pixels = -1.0,
        }
        assert!(c.evaluate(0.0).is_none());
    }

    let mut overflow_origin = base;
    overflow_origin.outer_origin = [1e300, 0.0];
    assert!(overflow_origin.evaluate(0.0).is_none());

    let mut non_finite_arm = base;
    non_finite_arm.arm_base_scroll_y = 10.0;
    non_finite_arm.arm_logical_scroll_y = f32::NAN;
    assert_eq!(non_finite_arm.logical_scroll_y_for_sample(10.0), 10.0);
    non_finite_arm.arm_logical_scroll_y = f32::INFINITY;
    assert_eq!(non_finite_arm.logical_scroll_y_for_sample(10.0), 10.0);
    non_finite_arm.arm_base_scroll_y = f32::NAN;
    non_finite_arm.arm_logical_scroll_y = 5.0;
    assert_eq!(non_finite_arm.logical_scroll_y_for_sample(10.0), 10.0);
    non_finite_arm.arm_base_scroll_y = 10.0;
    non_finite_arm.arm_logical_scroll_y = 10.000_05;
    assert_eq!(non_finite_arm.logical_scroll_y_for_sample(10.0), 10.000_05);
}

#[test]
fn surface_counts_failed_saturates_at_u64_max() {
    use super::timing::surface_stats::SurfaceCounts;

    let counts = SurfaceCounts {
        occluded: u64::MAX,
        timeouts: 10,
        outdated: u64::MAX,
        ..SurfaceCounts::default()
    };
    assert_eq!(counts.failed(), u64::MAX);
}
