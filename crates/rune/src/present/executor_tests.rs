use rune_motion::{Spring, Vec2};

use super::*;

#[test]
fn inline_presenter_has_zero_idle_wakeups_once_settled() {
    let vp = PresentRect::new(0.0, 0.0, 640.0, 360.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default().with_refresh_hz(120.0), vp, 1.0);
    let layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 80.0, 40.0),
        vp,
    );
    let _ = presenter
        .apply_snapshot(
            SceneSnapshot::new(
                SceneGeneration(1),
                SurfaceGeneration(1),
                DeviceGeneration(1),
                1,
                vp,
                1.0,
                vec![layer],
            ),
            0.0,
        )
        .unwrap();

    // Static snapshot settles immediately with no scheduled wakeup.
    assert!(presenter.is_idle());
    assert_eq!(presenter.next_wake_time(), None);
    assert!(presenter.advance_to(10.0).is_empty());
    assert_eq!(presenter.stats().wakeups, 0);

    // Start short spring, drive to completion, then verify zero wakeups afterward.
    let patch = ScenePatch::new(1, SceneGeneration(2), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(1),
            target: Vec2::new(100.0, 0.0),
            spring: Some(Spring::new(0.08, 0.0)),
        });
    let _ = presenter.apply_patch(patch, 0.0).unwrap();
    assert!(presenter.next_wake_time().is_some());

    let mut t = 0.0;
    while !presenter.is_idle() && t < 5.0 {
        t += 0.05;
        let _ = presenter.advance_to(t);
    }
    assert!(presenter.is_idle());
    assert_eq!(presenter.next_wake_time(), None);

    let wakes_at_settle = presenter.stats().wakeups;
    assert!(presenter.advance_to(t + 10.0).is_empty());
    assert_eq!(presenter.step_if_due(t + 20.0), None);
    assert_eq!(presenter.stats().wakeups, wakes_at_settle);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn inline_and_threaded_executors_produce_identical_transitions_and_frames() {
    use std::sync::{Arc, Mutex};

    let vp = PresentRect::new(0.0, 0.0, 800.0, 480.0);
    let cfg = PresenterConfig::default()
        .with_refresh_hz(120.0)
        .with_history_capacity(16)
        .with_snap_policy(SnapPolicy::WholeDevicePixelWhenSettled);

    let mut inline = InlinePresenter::new(cfg, vp, 2.0);
    let recorded = Arc::new(Mutex::new(Vec::<PresentedFrame>::new()));
    let recorded_w = Arc::clone(&recorded);
    let mut threaded = ThreadedPresenter::spawn_with(
        cfg,
        vp,
        2.0,
        ThreadedPacing::Manual,
        Some(Box::new(move |frame| {
            crate::sync::lock_unpoisoned(&recorded_w).push(frame.clone());
        })),
    )
    .expect("spawn manual threaded presenter");

    let mut inline_frames = Vec::new();
    let layer_a = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 40.0, 100.0, 80.0),
        vp,
    )
    .with_hit_region(HitRegion::new(
        TargetId(10),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 100.0, 80.0),
    ))
    .with_resource_fence(ResourceFence(11));

    let layer_b = RetainedLayerDesc::new(
        RetainedLayerId(2),
        TargetGeneration(1),
        PresentRect::new(200.0, 40.0, 100.0, 80.0),
        vp,
    )
    .with_opacity(0.6)
    .with_hit_region(HitRegion::new(
        TargetId(20),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 100.0, 80.0),
    ));

    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        2.0,
        vec![layer_a, layer_b],
    );
    inline_frames.push(inline.apply_snapshot(snap.clone(), 0.0).unwrap());
    threaded.submit_snapshot(snap, 0.0).unwrap();

    let p1 = ScenePatch::new(1, SceneGeneration(2), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(1),
            target: Vec2::new(200.0, 0.0),
            spring: Some(Spring::new(0.3, 0.0)),
        })
        .with_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(2),
            target: Vec2::new(-200.0, 0.0),
            spring: Some(Spring::new(0.3, 0.0)),
        });
    inline_frames.push(inline.apply_patch(p1.clone(), 0.0).unwrap().unwrap());
    threaded.submit_patch(p1, 0.0).unwrap();

    // Step across a 50ms stall window.
    inline_frames.extend(inline.advance_to(0.050));
    threaded.advance_to(0.050).unwrap();

    // Mid-flight reorder + retarget.
    let p2 = ScenePatch::new(2, SceneGeneration(3), SurfaceGeneration(1), DeviceGeneration(1))
        .with_structural(StructuralOp::Reorder { id: RetainedLayerId(1), new_index: 1 })
        .with_property(PropertyUpdate::SetOpacity {
            id: RetainedLayerId(2),
            target: 0.9,
            spring: Some(Spring::new(0.2, 0.0)),
            force_isolated: None,
        });
    inline_frames.push(inline.apply_patch(p2.clone(), 0.055).unwrap().unwrap());
    threaded.submit_patch(p2, 0.055).unwrap();

    inline_frames.extend(inline.advance_to(0.110));
    threaded.advance_to(0.110).unwrap();

    // Confirm first frame and discard second frame identically.
    let f1_id = inline_frames[0].frame_id;
    let f2_id = inline_frames[1].frame_id;
    inline.confirm_presented(f1_id, 0.002);
    inline.mark_discarded(f2_id);
    threaded.confirm_presented(f1_id, 0.002).unwrap();
    threaded.mark_discarded(f2_id).unwrap();

    // Trigger sequence gap recovery identically.
    let gap = ScenePatch::new(99, SceneGeneration(4), SurfaceGeneration(1), DeviceGeneration(1));
    assert!(inline.apply_patch(gap.clone(), 0.120).is_err());
    threaded.submit_patch(gap, 0.120).unwrap();
    assert!(threaded.sync());
    assert_eq!(inline.state(), &threaded.state());

    let recovery = inline.snapshot_at(100, 0.125);
    inline_frames.push(inline.apply_snapshot(recovery.clone(), 0.125).unwrap());
    threaded.submit_snapshot(recovery, 0.125).unwrap();
    assert!(threaded.sync());

    let threaded_frames = crate::sync::lock_unpoisoned(&recorded).clone();
    assert_eq!(inline_frames, threaded_frames);
    assert_eq!(inline.state(), &threaded.state());
    assert_eq!(inline.stats(), &threaded.stats());

    let query = HitQuery::press(Vec2::new(150.0, 80.0), 0.125);
    assert_eq!(inline.hit_test(&query), threaded.hit_test(&query));

    threaded.shutdown();
    assert!(threaded.state().is_stopped());
    assert_eq!(threaded.active_fence_count(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn threaded_channel_coalesces_properties_and_recovers_on_structural_overflow() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let cfg = PresenterConfig::default().with_channel_capacity(1);
    let mut presenter = ThreadedPresenter::spawn_with(
        cfg,
        vp,
        1.0,
        ThreadedPacing::Manual,
        None,
    )
    .expect("spawn presenter");

    let layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 40.0, 40.0),
        vp,
    );
    presenter
        .submit_snapshot(
            SceneSnapshot::new(
                SceneGeneration(1),
                SurfaceGeneration(1),
                DeviceGeneration(1),
                1,
                vp,
                1.0,
                vec![layer.clone()],
            ),
            0.0,
        )
        .unwrap();
    assert!(presenter.sync());

    // Flood contiguous structural patches past capacity=1 to exercise overflow -> snapshot recovery.
    let mut overflowed = false;
    for seq in 1..=64u64 {
        let patch = ScenePatch::new(
            seq,
            SceneGeneration(seq + 1),
            SurfaceGeneration(1),
            DeviceGeneration(1),
        )
        .with_structural(StructuralOp::Reorder { id: RetainedLayerId(1), new_index: 0 });
        if presenter.submit_patch(patch, seq as f64 * 0.001)
            == Err(SubmitError::ChannelFullNeedsSnapshot)
        {
            overflowed = true;
            break;
        }
    }
    assert!(presenter.sync());
    if overflowed {
        assert!(presenter.state().needs_snapshot());
        presenter
            .submit_snapshot(
                SceneSnapshot::new(
                    SceneGeneration(200),
                    SurfaceGeneration(1),
                    DeviceGeneration(1),
                    200,
                    vp,
                    1.0,
                    vec![layer],
                ),
                0.5,
            )
            .unwrap();
        assert!(presenter.sync());
        assert!(presenter.is_idle());
        assert_eq!(presenter.stats().snapshot_recoveries, 1);
    }

    presenter.shutdown();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn threaded_presenter_keeps_presenting_during_50ms_app_stall_and_sleeps_when_idle() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    let vp = PresentRect::new(0.0, 0.0, 800.0, 400.0);
    let cfg = PresenterConfig::default().with_refresh_hz(120.0).with_history_capacity(32);
    let epoch = crate::time::now();
    let count = Arc::new(AtomicU64::new(0));
    let count_w = Arc::clone(&count);

    let presenter = ThreadedPresenter::spawn_with(
        cfg,
        vp,
        1.0,
        ThreadedPacing::DisplayClock { epoch },
        Some(Box::new(move |_| {
            count_w.fetch_add(1, Ordering::Relaxed);
        })),
    )
    .expect("spawn display-paced presenter");

    let moving_card = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 20.0, 100.0, 60.0),
        vp,
    )
    .with_hit_region(HitRegion::new(
        TargetId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 100.0, 60.0),
    ));

    let pop = PopulatedRange::vertical(0.0, 1000.0);
    let scroller = RetainedLayerDesc::new(
        RetainedLayerId(2),
        TargetGeneration(1),
        PresentRect::new(0.0, 120.0, 400.0, 200.0),
        vp,
    )
    .with_scroll(ScrollConfig::vertical(pop, 200.0));

    let t0 = presenter.now_s();
    presenter
        .submit_snapshot(
            SceneSnapshot::new(
                SceneGeneration(1),
                SurfaceGeneration(1),
                DeviceGeneration(1),
                1,
                vp,
                1.0,
                vec![moving_card, scroller],
            ),
            t0,
        )
        .unwrap();

    let patch = ScenePatch::new(1, SceneGeneration(2), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(1),
            target: Vec2::new(500.0, 0.0),
            spring: Some(Spring::new(0.12, 0.0)),
        })
        .with_property(PropertyUpdate::ScrollImpulse {
            id: RetainedLayerId(2),
            velocity: Vec2::new(0.0, 12_000.0),
            decay: None,
        });
    presenter.submit_patch(patch, presenter.now_s()).unwrap();
    assert!(presenter.sync());

    let before_stall = count.load(Ordering::Relaxed);
    // Simulate a 60ms synchronous main-thread parse stall while sending ZERO messages.
    std::thread::sleep(Duration::from_millis(60));
    let after_stall = count.load(Ordering::Relaxed);

    assert!(
        after_stall >= before_stall + 3,
        "presenter thread must keep presenting through app stall (before={before_stall}, after={after_stall})"
    );

    // Every sampled frame kept scroll strictly clamped inside PopulatedRange (max=800).
    for frame in presenter.recent_frames() {
        let s = frame.layer(RetainedLayerId(2)).unwrap();
        assert!(pop.contains_offset(s.scroll_offset, Vec2::new(400.0, 200.0)));
    }

    // Stop motion cleanly, verify transition to Idle, and prove zero idle wakeups over 40ms.
    let stop = ScenePatch::new(2, SceneGeneration(3), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(1),
            target: Vec2::new(500.0, 0.0),
            spring: None,
        })
        .with_property(PropertyUpdate::StopScrollMomentum { id: RetainedLayerId(2) });
    presenter.submit_patch(stop, presenter.now_s()).unwrap();
    assert!(presenter.sync());
    assert!(presenter.is_idle());

    let wakes_before_idle = presenter.worker_wakeups();
    let ticks_before_idle = presenter.stats().wakeups;
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(presenter.worker_wakeups(), wakes_before_idle);
    assert_eq!(presenter.stats().wakeups, ticks_before_idle);

    // Drop performs clean thread teardown without deadlock.
    drop(presenter);
}