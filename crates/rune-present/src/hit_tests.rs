use rune_motion::{Spring, Vec2};

use super::*;

fn card(
    layer_id: u64,
    layer_gen: u32,
    target_id: u64,
    target_gen: u32,
    x: f32,
    w: f32,
    clip: PresentRect,
) -> RetainedLayerDesc {
    RetainedLayerDesc::new(
        RetainedLayerId(layer_id),
        TargetGeneration(layer_gen),
        PresentRect::new(x, 40.0, w, 80.0),
        clip,
    )
    .with_hit_region(HitRegion::new(
        TargetId(target_id),
        TargetGeneration(target_gen),
        PresentRect::new(0.0, 0.0, w, 80.0),
    ))
}

#[test]
fn mid_flight_crossing_respects_painter_order_and_reorder() {
    let vp = PresentRect::new(0.0, 0.0, 600.0, 300.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default()
            .with_refresh_hz(120.0)
            .with_history_capacity(32)
            .with_snap_policy(SnapPolicy::Unsnapped),
        vp,
        2.0,
    );

    // Layer A (back) starts at x=0..100 moving right to x=200..300.
    // Layer B (front) starts at x=200..300 moving left to x=0..100.
    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        2.0,
        vec![
            card(1, 1, 10, 1, 0.0, 100.0, vp),
            card(2, 1, 20, 1, 200.0, 100.0, vp),
        ],
    );
    let f0 = presenter.apply_snapshot(snap, 0.0).unwrap();
    assert!(f0.timing.target_present_s > f0.timing.sample_time_s);
    assert!(presenter.confirm_presented(f0.frame_id, 0.0));

    let spring = Spring::new(0.4, 0.0);
    let patch = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(1),
        target: Vec2::new(200.0, 0.0),
        spring: Some(spring),
    })
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(2),
        target: Vec2::new(-200.0, 0.0),
        spring: Some(spring),
    });
    let _ = presenter.apply_patch(patch, 0.0).unwrap();

    // Advance until A and B overlap around x = 150.
    let frames = presenter.advance_to(0.14);
    let crossing = frames
        .iter()
        .find(|f| {
            let a = f.layer(RetainedLayerId(1)).unwrap().screen_bounds;
            let b = f.layer(RetainedLayerId(2)).unwrap().screen_bounds;
            a.contains(Vec2::new(150.0, 80.0)) && b.contains(Vec2::new(150.0, 80.0))
        })
        .expect("symmetric springs must cross at x=150");
    let t_cross = crossing.timing.sample_time_s;
    assert!(presenter.confirm_presented(crossing.frame_id, t_cross));

    // At the crossing, front-most layer B (TargetId 20) wins both press and release.
    let press = presenter.hit_test(&HitQuery::press(Vec2::new(150.0, 80.0), t_cross));
    match press {
        HitOutcome::Hit(res) => {
            assert_eq!(res.target, TargetId(20));
            assert_eq!(res.frame_id, crossing.frame_id);
            assert_eq!(res.dpi_scale, 2.0);
            assert_eq!(res.trust, HitTimestampTrust::Confirmed);
        }
        other => panic!("expected hit on TargetId(20), got {other:?}"),
    }

    // Reorder layer A in front of layer B mid-flight right after crossing.
    let t_reorder = t_cross + 0.002;
    let reorder = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::Reorder {
        id: RetainedLayerId(1),
        new_index: 1,
    });
    let f_after = presenter.apply_patch(reorder, t_reorder).unwrap().unwrap();
    // Timestamp was clamped monotonically to >= last_sample_time_s (0.14).
    let t_after = f_after.timing.sample_time_s;
    assert!(presenter.confirm_presented(f_after.frame_id, t_after));

    // Delayed release stamped at `t_cross` STILL hits layer B (the frame shown then).
    let old_release = presenter.hit_test(&HitQuery::release(Vec2::new(150.0, 80.0), t_cross));
    assert!(matches!(old_release, HitOutcome::Hit(r) if r.target == TargetId(20)));

    // Release stamped at `t_after` in the shared overlap hits newly front-most layer A.
    let a_bounds = f_after.layer(RetainedLayerId(1)).unwrap().screen_bounds;
    let b_bounds = f_after.layer(RetainedLayerId(2)).unwrap().screen_bounds;
    let overlap = a_bounds
        .intersect(b_bounds)
        .expect("layers still overlap after reorder");
    let probe_x = overlap.x + overlap.w * 0.5;
    let new_release = presenter.hit_test(&HitQuery::release(Vec2::new(probe_x, 80.0), t_after));
    assert!(matches!(new_release, HitOutcome::Hit(r) if r.target == TargetId(10)));
}

#[test]
fn rectangular_clip_and_zero_opacity_fall_through() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);

    // Front layer clipped to left half x=0..150, leaving back layer exposed at x=175.
    let back = card(1, 1, 10, 1, 100.0, 120.0, vp);
    let front = card(
        2,
        1,
        20,
        1,
        100.0,
        120.0,
        PresentRect::new(0.0, 0.0, 150.0, 300.0),
    );
    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![back, front],
    );
    let f0 = presenter.apply_snapshot(snap, 0.0).unwrap();
    presenter.confirm_presented(f0.frame_id, 0.0);

    let left = presenter.hit_test(&HitQuery::press(Vec2::new(125.0, 80.0), 0.0));
    assert!(matches!(left, HitOutcome::Hit(r) if r.target == TargetId(20)));

    let right = presenter.hit_test(&HitQuery::press(Vec2::new(175.0, 80.0), 0.0));
    assert!(matches!(right, HitOutcome::Hit(r) if r.target == TargetId(10)));

    // Fade front layer to opacity 0.0: hit falls through to back layer unless hit_test_invisible.
    let hide = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetOpacity {
        id: RetainedLayerId(2),
        target: 0.0,
        spring: None,
        force_isolated: None,
    });
    let f1 = presenter.apply_patch(hide, 0.01).unwrap().unwrap();
    presenter.confirm_presented(f1.frame_id, 0.01);

    let after_hide = presenter.hit_test(&HitQuery::press(Vec2::new(125.0, 80.0), 0.01));
    assert!(matches!(after_hide, HitOutcome::Hit(r) if r.target == TargetId(10)));
}

#[test]
fn prefers_confirmed_over_predicted_with_lag_bound_and_skips_discarded_frames() {
    let vp = PresentRect::new(0.0, 0.0, 500.0, 200.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default()
            .with_refresh_hz(120.0)
            .with_max_confirm_lag_s(0.050),
        vp,
        1.0,
    );

    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![card(1, 1, 10, 1, 0.0, 100.0, vp)],
    );
    let f1 = presenter.apply_snapshot(snap, 0.0).unwrap();
    let t1_pred = f1.display_time_s();
    assert!((t1_pred - 1.0 / 120.0).abs() < 1e-6);

    // Before predicted scanout deadline: never hit a future unpresented frame.
    assert_eq!(
        presenter.hit_test(&HitQuery::press(Vec2::new(50.0, 80.0), 0.002)),
        HitOutcome::Rejected(HitRejectReason::NoPresentedFrame)
    );
    // Explicit future frame_hint is rejected.
    assert_eq!(
        presenter
            .hit_test(&HitQuery::press(Vec2::new(50.0, 80.0), 0.002).with_frame_hint(f1.frame_id)),
        HitOutcome::Rejected(HitRejectReason::FutureFrameHint {
            frame_id: f1.frame_id,
            event_time_s: 0.002,
            frame_time_s: t1_pred,
        })
    );

    // At predicted scanout before confirmation: confirmed_only rejects; default tags Predicted.
    assert_eq!(
        presenter.hit_test(&HitQuery::press(Vec2::new(50.0, 80.0), t1_pred).confirmed_only()),
        HitOutcome::Rejected(HitRejectReason::UnconfirmedFrameOnly)
    );
    assert!(matches!(
        presenter.hit_test(&HitQuery::press(Vec2::new(50.0, 80.0), t1_pred)),
        HitOutcome::Hit(r) if r.frame_id == f1.frame_id && r.trust == HitTimestampTrust::Predicted
    ));

    // Confirm f1 at t=0.010, then submit unconfirmed f2 moved to x=200 at t=0.016.
    assert!(presenter.confirm_presented(f1.frame_id, 0.010));
    assert_eq!(
        presenter.frame_status(f1.frame_id),
        Some(FrameStatus::Confirmed)
    );
    let move_f2 = ScenePatch::new(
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
    let f2 = presenter.apply_patch(move_f2, 0.016).unwrap().unwrap();

    // At t=0.030 (lag 20ms <= 50ms), f1 (Confirmed) still wins over unconfirmed f2!
    let hit_f1 = presenter.hit_test(&HitQuery::press(Vec2::new(50.0, 80.0), 0.030));
    assert!(matches!(
        hit_f1,
        HitOutcome::Hit(r) if r.frame_id == f1.frame_id && r.trust == HitTimestampTrust::Confirmed
    ));
    let miss_future_pos = presenter.hit_test(&HitQuery::press(Vec2::new(250.0, 80.0), 0.030));
    assert_eq!(
        miss_future_pos,
        HitOutcome::Miss {
            frame_id: f1.frame_id,
            trust: HitTimestampTrust::Confirmed
        }
    );

    // At t=0.080 (lag 70ms > 50ms max_confirm_lag_s), newer submitted f2 wins as Predicted!
    let hit_f2_stale_lag = presenter.hit_test(&HitQuery::press(Vec2::new(250.0, 80.0), 0.080));
    assert!(matches!(
        hit_f2_stale_lag,
        HitOutcome::Hit(r) if r.frame_id == f2.frame_id && r.trust == HitTimestampTrust::Predicted
    ));
    // With confirmed_only(), stale confirmed f1 still wins over unconfirmed f2.
    let hit_f1_only =
        presenter.hit_test(&HitQuery::press(Vec2::new(50.0, 80.0), 0.080).confirmed_only());
    assert!(matches!(
        hit_f1_only,
        HitOutcome::Hit(r) if r.frame_id == f1.frame_id && r.trust == HitTimestampTrust::Confirmed
    ));

    // Discard f2: explicit frame_hint returns FrameDiscarded; confirming later fails; timestamp
    // query falls back to confirmed f1 even past max_confirm_lag_s.
    assert!(presenter.mark_discarded(f2.frame_id));
    assert_eq!(
        presenter.frame_status(f2.frame_id),
        Some(FrameStatus::Discarded)
    );
    assert!(!presenter.confirm_presented(f2.frame_id, 0.022));
    assert_eq!(
        presenter
            .hit_test(&HitQuery::press(Vec2::new(250.0, 80.0), 0.080).with_frame_hint(f2.frame_id)),
        HitOutcome::Rejected(HitRejectReason::FrameDiscarded {
            frame_id: f2.frame_id
        })
    );
    assert!(matches!(
        presenter.hit_test(&HitQuery::press(Vec2::new(50.0, 80.0), 0.080)),
        HitOutcome::Hit(r) if r.frame_id == f1.frame_id && r.trust == HitTimestampTrust::Confirmed
    ));
}

#[test]
fn never_extrapolates_press_release_and_clamps_captured_move() {
    let vp = PresentRect::new(0.0, 0.0, 800.0, 400.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default()
            .with_max_extrapolation_s(0.016)
            .with_snap_policy(SnapPolicy::Unsnapped),
        vp,
        1.0,
    );

    let scroll_cfg = ScrollConfig::vertical(PopulatedRange::vertical(1000.0, 2600.0), 2150.0);
    let list_layer = RetainedLayerDesc::new(
        RetainedLayerId(5),
        TargetGeneration(2),
        PresentRect::new(0.0, 0.0, 300.0, 400.0),
        vp,
    )
    .with_scroll(scroll_cfg)
    .with_hit_region(HitRegion::new(
        TargetId(50),
        TargetGeneration(3),
        PresentRect::new(0.0, 2200.0, 300.0, 100.0),
    ));

    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![list_layer],
    );
    let f0 = presenter.apply_snapshot(snap, 0.0).unwrap();
    assert!(presenter.confirm_presented(f0.frame_id, 0.0));

    let capture = CapturedGesture {
        target: TargetId(50),
        target_generation: TargetGeneration(3),
        layer: RetainedLayerId(5),
        layer_generation: TargetGeneration(2),
        stationary: false,
    };
    // Zero velocity -> CapturedMove returns base Confirmed trust (NOT Extrapolated!).
    assert!(matches!(
        presenter.hit_test(&HitQuery::captured_move(Vec2::new(20.0, 60.0), 0.010, capture)),
        HitOutcome::Hit(r) if r.trust == HitTimestampTrust::Confirmed
    ));

    // Start fast downward fling (12,000 px/s) near the bottom of PopulatedRange (max scroll = 2200).
    let fling = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollImpulse {
        id: RetainedLayerId(5),
        velocity: Vec2::new(0.0, 12_000.0),
        decay: None,
    });
    let f = presenter.apply_patch(fling, 0.0).unwrap().unwrap();
    assert!(presenter.confirm_presented(f.frame_id, 0.0));

    // At t=0.0, scroll_offset.y = 2150 -> row y=2200..2300 is at screen y=50..150.
    // Query Press, Release, Hover 50ms later: MUST NOT extrapolate!
    for q in [
        HitQuery::press(Vec2::new(20.0, 60.0), 0.050),
        HitQuery::release(Vec2::new(20.0, 60.0), 0.050),
        HitQuery::hover(Vec2::new(20.0, 60.0), 0.050),
    ] {
        match presenter.hit_test(&q) {
            HitOutcome::Hit(res) => {
                assert_eq!(res.trust, HitTimestampTrust::Confirmed);
                assert!((res.local_point.y - 10.0).abs() < 1e-3);
            }
            other => panic!("expected unextrapolated confirmed hit, got {other:?}"),
        }
    }

    // CapturedMove 50ms later: clamped to max_extrapolation_s = 0.016 AND scroll clamped to 2200!
    match presenter.hit_test(&HitQuery::captured_move(
        Vec2::new(20.0, 60.0),
        0.050,
        capture,
    )) {
        HitOutcome::Hit(res) => {
            assert_eq!(
                res.trust,
                HitTimestampTrust::Extrapolated {
                    clamped_dt_s: 0.016,
                    was_clamped: true,
                    base_confirmed: true,
                }
            );
            assert!((res.local_point.y - 60.0).abs() < 1e-3);
        }
        other => panic!("expected clamped extrapolated hit, got {other:?}"),
    }

    // Offscreen captured drag stays alive when `with_captured_local_rect` is supplied.
    let scroll_away = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollCommit {
        id: RetainedLayerId(5),
        correction: ScrollCommitCorrection::authoritative_jump(Vec2::new(0.0, 1000.0), 1),
    });
    let f_away = presenter.apply_patch(scroll_away, 0.060).unwrap().unwrap();
    assert!(presenter.confirm_presented(f_away.frame_id, 0.060));
    assert!(matches!(
        presenter.hit_test(&HitQuery::captured_move(
            Vec2::new(20.0, 60.0),
            0.065,
            capture
        )),
        HitOutcome::Miss { .. }
    ));
    let offscreen = presenter.hit_test(
        &HitQuery::captured_move(Vec2::new(20.0, 60.0), 0.065, capture)
            .with_captured_local_rect(PresentRect::new(0.0, 2200.0, 300.0, 100.0)),
    );
    assert!(matches!(
        offscreen,
        HitOutcome::Hit(r) if r.target == TargetId(50) && (r.local_point.y - (60.0 - 1200.0)).abs() < 1e-3
    ));
}

#[test]
fn rejects_stale_removed_recycled_targets_and_generations_and_evicted_history() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut presenter =
        InlinePresenter::new(PresenterConfig::default().with_history_capacity(2), vp, 1.0);

    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![card(1, 1, 10, 1, 20.0, 100.0, vp)],
    );
    let f1 = presenter.apply_snapshot(snap, 0.010).unwrap();
    presenter.confirm_presented(f1.frame_id, 0.010);

    // Recycle TargetId(10) with generation 2 on the same layer.
    let recycle = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::ReplaceHitRegions {
        id: RetainedLayerId(1),
        generation: TargetGeneration(1),
        hit_regions: std::sync::Arc::from([HitRegion::new(
            TargetId(10),
            TargetGeneration(2),
            PresentRect::new(0.0, 0.0, 100.0, 80.0),
        )]),
    });
    let f2 = presenter.apply_patch(recycle, 0.020).unwrap().unwrap();
    presenter.confirm_presented(f2.frame_id, 0.020);

    // Delayed click targeting historical f1 hits old TargetGeneration(1) -> rejected as stale!
    assert_eq!(
        presenter.hit_test(&HitQuery::release(Vec2::new(50.0, 80.0), 0.012)),
        HitOutcome::Rejected(HitRejectReason::StaleTargetGeneration {
            target: TargetId(10),
            expected: TargetGeneration(1),
            current: TargetGeneration(2),
        })
    );

    // Historical inspection policy still sees raw f1 geometry when explicitly opted in.
    assert!(matches!(
        presenter.hit_test(
            &HitQuery::release(Vec2::new(50.0, 80.0), 0.012)
                .with_staleness(HitStalenessPolicy::AllowHistorical)
        ),
        HitOutcome::Hit(r) if r.target_generation == TargetGeneration(1)
    ));

    // Remove layer completely: querying f2 rejects as LayerRemoved.
    let remove = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::Remove {
        id: RetainedLayerId(1),
    });
    let f3 = presenter.apply_patch(remove, 0.030).unwrap().unwrap();
    presenter.confirm_presented(f3.frame_id, 0.030);

    assert_eq!(
        presenter.hit_test(&HitQuery::release(Vec2::new(50.0, 80.0), 0.022)),
        HitOutcome::Rejected(HitRejectReason::LayerRemoved {
            layer: RetainedLayerId(1),
            expected: TargetGeneration(1),
        })
    );

    // Ring capacity is 2 -> f1 (0.010) was evicted when f3 (0.030) was pushed.
    assert_eq!(presenter.history_len(), 2);
    assert_eq!(
        presenter.hit_test(&HitQuery::press(Vec2::new(50.0, 80.0), 0.010)),
        HitOutcome::Rejected(HitRejectReason::HistoryEvicted {
            event_time_s: 0.010,
            oldest_time_s: 0.020,
        })
    );

    // Non-finite point/time rejected.
    assert_eq!(
        presenter.hit_test(&HitQuery::press(Vec2::new(f32::NAN, 10.0), 0.030)),
        HitOutcome::Rejected(HitRejectReason::InvalidInput)
    );

    // Surface and device generation mismatch rejected.
    assert_eq!(
        presenter.hit_test(
            &HitQuery::press(Vec2::new(50.0, 80.0), 0.030)
                .with_expected_surface(SurfaceGeneration(9))
        ),
        HitOutcome::Rejected(HitRejectReason::StaleSurfaceGeneration {
            expected: SurfaceGeneration(9),
            actual: SurfaceGeneration(1),
        })
    );
    assert_eq!(
        presenter.hit_test(
            &HitQuery::press(Vec2::new(50.0, 80.0), 0.030)
                .with_expected_device(DeviceGeneration(4))
        ),
        HitOutcome::Rejected(HitRejectReason::StaleDeviceGeneration {
            expected: DeviceGeneration(4),
            actual: DeviceGeneration(1),
        })
    );
}

#[test]
fn presented_frame_ring_and_presenter_count_evictions_on_capacity_overflow() {
    let vp = PresentRect::new(0.0, 0.0, 300.0, 200.0);
    let cap = 3usize;
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default()
            .with_refresh_hz(60.0)
            .with_history_capacity(cap),
        vp,
        1.0,
    );
    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![card(1, 1, 10, 1, 0.0, 80.0, vp)],
    );

    // Harvest every emitted frame and mirror them into a standalone PresentedFrameRing.
    let mut ring = PresentedFrameRing::new(cap, 0.0, 0.25, true);
    let f1 = presenter.apply_snapshot(snap, 0.0).unwrap();
    assert!(ring.push(std::sync::Arc::clone(&f1)).is_none());
    assert_eq!(ring.evictions(), 0);
    assert_eq!(presenter.history_evictions(), 0);
    assert_eq!(presenter.stats().history_evictions, 0);

    let patch = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(1),
        target: Vec2::new(150.0, 0.0),
        spring: Some(Spring::new(0.4, 0.0)),
    });
    let f2 = presenter.apply_patch(patch, 0.010).unwrap().unwrap();
    let t3 = presenter.next_wake_time().unwrap();
    let f3 = presenter.sample_at(t3).unwrap();
    assert!(ring.push(std::sync::Arc::clone(&f2)).is_none());
    assert!(ring.push(std::sync::Arc::clone(&f3)).is_none());
    assert_eq!(ring.len(), cap);
    assert_eq!(ring.evictions(), 0);
    assert_eq!(presenter.history_evictions(), 0);
    assert_eq!(presenter.stats().history_evictions, 0);

    // Pushing capacity + 1 increments evictions by 1 even though every frame was harvested.
    let t4 = presenter.next_wake_time().unwrap();
    let f4 = presenter.sample_at(t4).unwrap();
    let evicted = ring.push(std::sync::Arc::clone(&f4));
    assert_eq!(evicted.map(|f| f.frame_id), Some(f1.frame_id));
    assert_eq!(ring.evictions(), 1);
    assert_eq!(presenter.history_len(), cap);
    assert_eq!(presenter.history_evictions(), 1);
    assert_eq!(presenter.stats().history_evictions, 1);

    let t5 = presenter.next_wake_time().unwrap();
    let f5 = presenter.sample_at(t5).unwrap();
    assert_eq!(
        ring.push(std::sync::Arc::clone(&f5)).map(|f| f.frame_id),
        Some(f2.frame_id)
    );
    assert_eq!(ring.evictions(), 2);
    assert_eq!(presenter.history_evictions(), 2);
    assert_eq!(presenter.stats().history_evictions, 2);
}

#[test]
fn presented_frame_ring_eviction_priority_prefers_older_confirmed_over_submitted() {
    let vp = PresentRect::new(0.0, 0.0, 300.0, 200.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default()
            .with_refresh_hz(60.0)
            .with_history_capacity(16),
        vp,
        1.0,
    );
    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![card(1, 1, 10, 1, 0.0, 80.0, vp)],
    );
    let f1 = presenter.apply_snapshot(snap, 0.0).unwrap();
    let patch = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(1),
        target: Vec2::new(200.0, 0.0),
        spring: Some(Spring::new(0.6, 0.0)),
    });
    let f2 = presenter.apply_patch(patch, 0.010).unwrap().unwrap();
    let mut frames = vec![f1, f2];
    while frames.len() < 7 {
        let t = presenter.next_wake_time().unwrap();
        frames.push(presenter.sample_at(t).unwrap());
    }

    let mut ring = PresentedFrameRing::new(4, 0.0, 0.25, true);
    assert!(ring.push(std::sync::Arc::clone(&frames[0])).is_none());
    assert!(ring.confirm(frames[0].frame_id, 0.010));
    assert!(ring.push(std::sync::Arc::clone(&frames[1])).is_none());
    assert!(ring.confirm(frames[1].frame_id, 0.020));
    assert!(ring.push(std::sync::Arc::clone(&frames[2])).is_none());
    assert!(ring.push(std::sync::Arc::clone(&frames[3])).is_none());
    assert!(ring.discard(frames[3].frame_id));

    // 1. Oldest Discarded (f3) is evicted before older Confirmed (f0) and Submitted (f2).
    assert_eq!(
        ring.push(std::sync::Arc::clone(&frames[4])).map(|f| f.frame_id),
        Some(frames[3].frame_id)
    );
    // 2. Oldest older Confirmed (f0) is evicted before pending Submitted (f2) or newest Confirmed (f1).
    assert_eq!(
        ring.push(std::sync::Arc::clone(&frames[5])).map(|f| f.frame_id),
        Some(frames[0].frame_id)
    );
    assert_eq!(ring.status_of(frames[1].frame_id), Some(FrameStatus::Confirmed));
    assert_eq!(ring.status_of(frames[2].frame_id), Some(FrameStatus::Submitted));
    // 3. With only the newest Confirmed (f1) remaining, oldest Submitted (f2) is evicted; f1 survives.
    assert_eq!(
        ring.push(std::sync::Arc::clone(&frames[6])).map(|f| f.frame_id),
        Some(frames[2].frame_id)
    );
    assert_eq!(ring.status_of(frames[1].frame_id), Some(FrameStatus::Confirmed));
    assert_eq!(ring.status_of(frames[4].frame_id), Some(FrameStatus::Submitted));
    assert_eq!(ring.status_of(frames[5].frame_id), Some(FrameStatus::Submitted));
    assert_eq!(ring.status_of(frames[6].frame_id), Some(FrameStatus::Submitted));
    assert!(ring.get(frames[0].frame_id).is_none());
    assert!(ring.get(frames[2].frame_id).is_none());
    assert!(ring.get(frames[3].frame_id).is_none());
}

#[test]
fn captured_move_on_stationary_target_skips_scroll_offset_and_extrapolation() {
    let vp = PresentRect::new(0.0, 0.0, 800.0, 400.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default()
            .with_max_extrapolation_s(0.016)
            .with_snap_policy(SnapPolicy::Unsnapped),
        vp,
        1.0,
    );
    let header_rect = PresentRect::new(0.0, 0.0, 300.0, 40.0);
    let clipped_header_rect = PresentRect::new(0.0, 5.0, 300.0, 30.0);
    let scroll_cfg = ScrollConfig::vertical(PopulatedRange::vertical(0.0, 2000.0), 100.0);
    let visible_layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(10.0, 20.0, 300.0, 360.0),
        vp,
    )
    .with_scroll(scroll_cfg)
    .with_hit_region(HitRegion::new(TargetId(10), TargetGeneration(1), header_rect).with_stationary(true))
    .with_hit_region(HitRegion::new(TargetId(11), TargetGeneration(1), PresentRect::new(0.0, 150.0, 300.0, 60.0)));
    // Clip starts below `clipped_header_rect` so TargetId(20) is absent from `hit_order` and
    // exercises the `captured_local_rect` fallback reconstruction path.
    let clipped_layer = RetainedLayerDesc::new(
        RetainedLayerId(2),
        TargetGeneration(1),
        PresentRect::new(350.0, 20.0, 300.0, 360.0),
        PresentRect::new(350.0, 80.0, 300.0, 300.0),
    )
    .with_scroll(scroll_cfg)
    .with_hit_region(
        HitRegion::new(TargetId(20), TargetGeneration(1), clipped_header_rect).with_stationary(true),
    );
    let snap = SceneSnapshot::new(
        SceneGeneration(1), SurfaceGeneration(1), DeviceGeneration(1), 1, vp, 1.0,
        vec![visible_layer, clipped_layer],
    );
    let f0 = presenter.apply_snapshot(snap, 0.0).unwrap();
    assert!(presenter.confirm_presented(f0.frame_id, 0.0));
    let press = presenter.hit_test(&HitQuery::press(Vec2::new(25.0, 35.0), 0.0));
    let HitOutcome::Hit(hit) = press else { panic!("expected stationary press hit, got {press:?}"); };
    assert!(hit.stationary);
    assert_eq!(hit.target, TargetId(10));

    let fling = ScenePatch::new(1, SceneGeneration(2), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::ScrollImpulse {
            id: RetainedLayerId(1),
            velocity: Vec2::new(0.0, 12_000.0),
            decay: None,
        })
        .with_property(PropertyUpdate::ScrollImpulse {
            id: RetainedLayerId(2),
            velocity: Vec2::new(0.0, 12_000.0),
            decay: None,
        });
    let f1 = presenter.apply_patch(fling, 0.0).unwrap().unwrap();
    assert!(presenter.confirm_presented(f1.frame_id, 0.0));

    let stat_cap = CapturedGesture {
        target: TargetId(10), target_generation: TargetGeneration(1),
        layer: RetainedLayerId(1), layer_generation: TargetGeneration(1), stationary: true,
    };
    match presenter.hit_test(&HitQuery::captured_move(Vec2::new(25.0, 35.0), 0.050, stat_cap)) {
        HitOutcome::Hit(res) => {
            assert_eq!(res.trust, HitTimestampTrust::Confirmed);
            assert!(res.stationary);
            assert!((res.local_point.y - 15.0).abs() < 1e-3, "got {}", res.local_point.y);
        }
        other => panic!("expected stationary hit without scroll extrapolation, got {other:?}"),
    }
    let scroll_cap = CapturedGesture {
        target: TargetId(11), target_generation: TargetGeneration(1),
        layer: RetainedLayerId(1), layer_generation: TargetGeneration(1), stationary: false,
    };
    match presenter.hit_test(&HitQuery::captured_move(Vec2::new(25.0, 80.0), 0.050, scroll_cap)) {
        HitOutcome::Hit(res) => {
            assert!(!res.stationary);
            assert!(matches!(res.trust, HitTimestampTrust::Extrapolated { .. }));
            assert!((res.local_point.y - (10.0 + 192.0)).abs() < 1e-3, "got {}", res.local_point.y);
        }
        other => panic!("expected extrapolated scrolling hit, got {other:?}"),
    }
    for flag in [true, false] {
        let clip_cap = CapturedGesture {
            target: TargetId(20), target_generation: TargetGeneration(1),
            layer: RetainedLayerId(2), layer_generation: TargetGeneration(1), stationary: flag,
        };
        let q = HitQuery::captured_move(Vec2::new(365.0, 40.0), 0.050, clip_cap)
            .with_captured_local_rect(clipped_header_rect);
        match presenter.hit_test(&q) {
            HitOutcome::Hit(res) => {
                assert_eq!(res.trust, HitTimestampTrust::Confirmed);
                assert!(res.stationary);
                // 40.0 - (screen_bounds.y = 20.0 + local_rect.y = 5.0) = 15.0 (no -100 scroll).
                assert!((res.local_point.y - 15.0).abs() < 1e-3, "flag={flag}: got {}", res.local_point.y);
            }
            other => panic!("flag={flag}: expected stationary fallback hit, got {other:?}"),
        }
    }
}
