use rune_motion::{Spring, Vec2};

use super::feedback::push_feedback_bounded;
use super::*;

#[test]
fn snapshot_recovery_keeps_live_shared_fences_pinned() {
    let vp = PresentRect::new(0.0, 0.0, 320.0, 240.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);
    let shared = ResourceFence(101);
    let dropped_fence = ResourceFence(202);

    let layer_v1 = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 100.0, 100.0),
        vp,
    )
    .with_resource_fence(shared)
    .with_resource_fence(dropped_fence);

    let _ = presenter
        .apply_snapshot(
            SceneSnapshot::new(
                SceneGeneration(1),
                SurfaceGeneration(1),
                DeviceGeneration(1),
                1,
                vp,
                1.0,
                vec![layer_v1],
            ),
            0.0,
        )
        .unwrap();
    assert_eq!(presenter.active_fence_count(), 2);

    // Surface recreate drops GPU in-flight frames while scene still holds `shared` & `dropped_fence`.
    presenter.notify_surface_changed(SurfaceGeneration(2));
    assert!(presenter.drain_released_fences().is_empty());

    // Authoritative recovery snapshot still references `shared` and drops `dropped_fence`.
    let layer_v2 = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 100.0, 100.0),
        vp,
    )
    .with_resource_fence(shared);
    let _ = presenter
        .apply_snapshot(
            SceneSnapshot::new(
                SceneGeneration(2),
                SurfaceGeneration(2),
                DeviceGeneration(1),
                2,
                vp,
                1.0,
                vec![layer_v2],
            ),
            0.01,
        )
        .unwrap();

    // `shared` MUST NOT appear in released fences; only `dropped_fence` releases!
    assert_eq!(presenter.drain_released_fences(), vec![dropped_fence]);
    assert_eq!(presenter.active_fence_count(), 1);

    // Even if a fence was temporarily unpinned before draining, re-pinning filters it out.
    let rm = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(2),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::Remove {
        id: RetainedLayerId(1),
    });
    let f_rm = presenter.apply_patch(rm, 0.02).unwrap().unwrap();
    assert!(presenter.confirm_presented(f_rm.frame_id, 0.03));
    let readd = ScenePatch::new(
        3,
        SceneGeneration(4),
        SurfaceGeneration(2),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::insert(
        RetainedLayerDesc::new(
            RetainedLayerId(2),
            TargetGeneration(1),
            PresentRect::new(0.0, 0.0, 40.0, 40.0),
            vp,
        )
        .with_resource_fence(shared),
        None,
    ));
    let _ = presenter.apply_patch(readd, 0.04).unwrap();
    assert!(
        !presenter.drain_released_fences().contains(&shared),
        "live re-pinned fence must never be drained as released"
    );
}

#[test]
fn snapshot_recovery_carries_over_motion_and_fences_scroll_epochs() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 400.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default()
            .with_refresh_hz(120.0)
            .with_snap_policy(SnapPolicy::Unsnapped),
        vp,
        1.0,
    );
    let pop = PopulatedRange::vertical(0.0, 2000.0);
    let layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 400.0, 400.0),
        vp,
    )
    .with_scroll(ScrollConfig::vertical(pop, 200.0));
    let _ = presenter
        .apply_snapshot(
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
    let _ = presenter.drain_feedback();

    // Start spring translation to x=300 and scroll momentum downward.
    let p1 = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(1),
        target: Vec2::new(300.0, 0.0),
        spring: Some(Spring::new(0.5, 0.0)),
    })
    .with_property(PropertyUpdate::ScrollImpulse {
        id: RetainedLayerId(1),
        velocity: Vec2::new(0.0, 1200.0),
        decay: None,
    });
    let _ = presenter.apply_patch(p1, 0.0).unwrap();
    let _ = presenter.advance_to(0.05);
    let pre = *presenter
        .latest_frame()
        .unwrap()
        .layer(RetainedLayerId(1))
        .unwrap();
    let old_report = presenter
        .drain_feedback()
        .into_iter()
        .rev()
        .find_map(|fb| match fb {
            PresenterFeedback::ScrollUpdated(r) => Some(r),
            _ => None,
        })
        .unwrap();

    // Matching (id, generation) snapshot carries over active spring & scroll momentum.
    presenter.notify_channel_overflow();
    let same_gen_snap = SceneSnapshot::new(
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        10,
        vp,
        1.0,
        vec![layer.with_translation(Vec2::new(300.0, 0.0))],
    );
    let rec = presenter.apply_snapshot(same_gen_snap, 0.05).unwrap();
    assert!(
        presenter.state().is_animating(),
        "carried-over motion must stay Animating"
    );
    let post = rec.layer(RetainedLayerId(1)).unwrap();
    assert!((post.translation.x - pre.translation.x).abs() < 1e-2);
    assert!(post.translation_velocity.x > 10.0);
    assert!(post.scroll_velocity.y > 10.0);

    // Bumped generation resets scroll with a fresh scroll_epoch; stale pre-snapshot ack rejected!
    let bumped = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(2),
        PresentRect::new(0.0, 0.0, 400.0, 400.0),
        vp,
    )
    .with_scroll(ScrollConfig::vertical(pop, 500.0));
    let _ = presenter.drain_feedback();
    let _ = presenter
        .apply_snapshot(
            SceneSnapshot::new(
                SceneGeneration(4),
                SurfaceGeneration(1),
                DeviceGeneration(1),
                20,
                vp,
                1.0,
                vec![bumped],
            ),
            0.06,
        )
        .unwrap();
    let new_report = presenter
        .drain_feedback()
        .into_iter()
        .find_map(|fb| match fb {
            PresenterFeedback::ScrollUpdated(r) => Some(r),
            _ => None,
        })
        .unwrap();
    assert!(new_report.scroll_epoch > old_report.scroll_epoch);

    let stale_ack = ScenePatch::new(
        20,
        SceneGeneration(5),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollCommit {
        id: RetainedLayerId(1),
        correction: ScrollCommitCorrection::reconcile_from(&old_report, Vec2::new(0.0, 100.0)),
    });
    let f_stale = presenter.apply_patch(stale_ack, 0.07).unwrap().unwrap();
    assert!((f_stale.layer(RetainedLayerId(1)).unwrap().scroll_offset.y - 500.0).abs() < 1e-3);

    // Valid post-snapshot ack in the new scroll_epoch is accepted.
    let valid_ack = ScenePatch::new(
        21,
        SceneGeneration(6),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollCommit {
        id: RetainedLayerId(1),
        correction: ScrollCommitCorrection::reconcile_from(&new_report, Vec2::new(0.0, 540.0)),
    });
    let f_ok = presenter.apply_patch(valid_ack, 0.08).unwrap().unwrap();
    assert!((f_ok.layer(RetainedLayerId(1)).unwrap().scroll_offset.y - 540.0).abs() < 1e-3);
}

#[test]
fn patch_batch_preserves_flip_fade_in_barriers_and_sanitizes_nan_scroll_deltas() {
    let id = RetainedLayerId(1);
    let sp = Spring::new(0.25, 0.0);
    let mut batch = PatchBatch::new();

    // FLIP pattern: instant jump to 100 followed by spring back to 0 must NOT collapse!
    batch.push_property(PropertyUpdate::SetTranslation {
        id,
        target: Vec2::new(100.0, 0.0),
        spring: None,
    });
    batch.push_property(PropertyUpdate::SetTranslation {
        id,
        target: Vec2::ZERO,
        spring: Some(sp),
    });

    // Fade-in pattern: instant opacity 0 followed by spring to 1 must NOT collapse!
    batch.push_property(PropertyUpdate::SetOpacity {
        id,
        target: 0.0,
        spring: None,
        force_isolated: None,
    });
    batch.push_property(PropertyUpdate::SetOpacity {
        id,
        target: 1.0,
        spring: Some(sp),
        force_isolated: None,
    });

    // PopulatedRange is a mutual barrier with ScrollDelta.
    batch.push_property(PropertyUpdate::ScrollDelta {
        id,
        delta: Vec2::new(0.0, 20.0),
    });
    batch.push_property(PropertyUpdate::SetPopulatedRange {
        id,
        populated: PopulatedRange::vertical(0.0, 900.0),
    });
    batch.push_property(PropertyUpdate::ScrollDelta {
        id,
        delta: Vec2::new(0.0, 15.0),
    });
    // Non-finite delta is sanitized to 0 instead of poisoning the preceding 15.0!
    batch.push_property(PropertyUpdate::ScrollDelta {
        id,
        delta: Vec2::new(f32::NAN, f32::INFINITY),
    });

    // Pinned is a mutual barrier with Translation.
    batch.push_property(PropertyUpdate::SetPinnedForComposition { id, pinned: true });
    batch.push_property(PropertyUpdate::SetTranslation {
        id,
        target: Vec2::new(50.0, 0.0),
        spring: None,
    });

    let patch = batch.finish(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    );
    assert_eq!(patch.ops.len(), 9);
    assert_eq!(
        patch.ops[0],
        PatchOp::Property(PropertyUpdate::SetTranslation {
            id,
            target: Vec2::new(100.0, 0.0),
            spring: None,
        })
    );
    assert_eq!(
        patch.ops[1],
        PatchOp::Property(PropertyUpdate::SetTranslation {
            id,
            target: Vec2::ZERO,
            spring: Some(sp),
        })
    );
    assert_eq!(
        patch.ops[2],
        PatchOp::Property(PropertyUpdate::SetOpacity {
            id,
            target: 0.0,
            spring: None,
            force_isolated: None,
        })
    );
    assert_eq!(
        patch.ops[3],
        PatchOp::Property(PropertyUpdate::SetOpacity {
            id,
            target: 1.0,
            spring: Some(sp),
            force_isolated: None,
        })
    );
    assert_eq!(
        patch.ops[6],
        PatchOp::Property(PropertyUpdate::ScrollDelta {
            id,
            delta: Vec2::new(0.0, 15.0)
        })
    );
}

#[test]
fn in_place_content_changes_emit_damage_and_unsupported_reinsert_removes_stale_layer() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);
    let rect = PresentRect::new(20.0, 20.0, 100.0, 80.0);
    let layer = RetainedLayerDesc::new(RetainedLayerId(1), TargetGeneration(1), rect, vp)
        .with_resource_fence(ResourceFence(1));
    let _ = presenter
        .apply_snapshot(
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

    // UpdateResourceFences on identical bounds emits LayerContentChanged damage.
    let p_fence = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::UpdateResourceFences {
        id: RetainedLayerId(1),
        fences: std::sync::Arc::from([ResourceFence(2)]),
    });
    let f1 = presenter.apply_patch(p_fence, 0.01).unwrap().unwrap();
    assert_eq!(f1.damage.len(), 1);
    assert_eq!(f1.damage[0].reason, DamageReason::LayerContentChanged);
    assert_eq!(f1.damage[0].rect, rect);

    // Same-bounds re-Insert also emits LayerContentChanged damage.
    let p_reinsert = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::insert(layer, None));
    let f2 = presenter.apply_patch(p_reinsert, 0.02).unwrap().unwrap();
    assert_eq!(f2.damage.len(), 1);
    assert_eq!(f2.damage[0].reason, DamageReason::LayerContentChanged);

    // Re-inserting same ID with unsupported BackdropBlur removes the stale retained layer!
    let unsupported = RetainedLayerDesc::new(RetainedLayerId(1), TargetGeneration(2), rect, vp)
        .with_traits(LayerTraits::SUPPORTED_2D.with_backdrop_blur());
    let p_fb = ScenePatch::new(
        3,
        SceneGeneration(4),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::insert(unsupported, None));
    let f3 = presenter.apply_patch(p_fb, 0.03).unwrap().unwrap();
    assert!(
        f3.layers.is_empty(),
        "stale retained layer must be removed on fallback"
    );
    assert_eq!(f3.damage.len(), 1);
    assert_eq!(f3.damage[0].reason, DamageReason::LayerRemoved);
}

#[test]
fn set_populated_clamp_and_stop_momentum_emit_accurate_scroll_reports() {
    let vp = PresentRect::new(0.0, 0.0, 300.0, 200.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);
    let layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 300.0, 200.0),
        vp,
    )
    .with_scroll(ScrollConfig::vertical(
        PopulatedRange::vertical(0.0, 1000.0),
        600.0,
    ));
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
    let _ = presenter.drain_feedback();

    // Shrinking PopulatedRange to [0, 500] clamps offset 600 -> 300, adjusts delta by -300, emits report.
    let shrink = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetPopulatedRange {
        id: RetainedLayerId(1),
        populated: PopulatedRange::vertical(0.0, 500.0),
    });
    let _ = presenter.apply_patch(shrink, 0.01).unwrap();
    let r_clamp = presenter
        .drain_feedback()
        .into_iter()
        .find_map(|fb| match fb {
            PresenterFeedback::ScrollUpdated(r) => Some(r),
            _ => None,
        })
        .expect("set_populated clamp must emit ScrollReport");
    assert!((r_clamp.presented_offset.y - 300.0).abs() < 1e-3);
    assert!((r_clamp.cumulative_presenter_delta[1] - (-300.0)).abs() < 1e-6);

    // Start upward momentum, then stop after 10ms: stop must report final offset movement!
    let fling = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollImpulse {
        id: RetainedLayerId(1),
        velocity: Vec2::new(0.0, -2000.0),
        decay: None,
    });
    let _ = presenter.apply_patch(fling, 0.02).unwrap();
    let _ = presenter.drain_feedback();

    let stop = ScenePatch::new(
        3,
        SceneGeneration(4),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::StopScrollMomentum {
        id: RetainedLayerId(1),
    });
    let _ = presenter.apply_patch(stop, 0.03).unwrap();
    let r_stop = presenter
        .drain_feedback()
        .into_iter()
        .find_map(|fb| match fb {
            PresenterFeedback::ScrollUpdated(r) => Some(r),
            _ => None,
        })
        .expect("StopScrollMomentum after coasting must report final offset");
    assert!(r_stop.presented_offset.y < 300.0);

    // Verify GPU timing percentile recording.
    presenter.record_gpu_ms(1.2);
    presenter.record_gpu_ms(2.4);
    assert!(presenter.stats().gpu_p50_ms().is_some());
    assert!(presenter.stats().gpu_p99_ms().unwrap() >= 2.4 - 1e-6);
}

#[test]
fn priority_feedback_eviction_preserves_snapshot_requested() {
    use std::collections::VecDeque;

    let mut q = VecDeque::new();
    push_feedback_bounded(
        &mut q,
        PresenterFeedback::SnapshotRequested {
            reason: SnapshotReason::Explicit,
        },
        8,
    );
    for seq in 1..=64u64 {
        push_feedback_bounded(
            &mut q,
            PresenterFeedback::ScrollUpdated(ScrollReport {
                layer: RetainedLayerId(1),
                scroll_epoch: 1,
                seq,
                presented_offset: Vec2::ZERO,
                cumulative_presenter_delta: [0.0, 0.0],
                velocity: Vec2::ZERO,
                clamped_edges: ClampedEdges::NONE,
            }),
            8,
        );
    }
    assert_eq!(q.len(), 8);
    assert!(
        q.iter()
            .any(|f| matches!(f, PresenterFeedback::SnapshotRequested { .. })),
        "low-priority scroll reports must never evict SnapshotRequested"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn worker_panic_wakes_sync_and_disconnects_without_hanging() {
    let vp = PresentRect::new(0.0, 0.0, 200.0, 200.0);
    let presenter = ThreadedPresenter::spawn_with(
        PresenterConfig::default(),
        vp,
        1.0,
        ThreadedPacing::Manual,
        Some(Box::new(|_| {
            panic!("simulated observer panic");
        })),
    )
    .expect("spawn presenter");

    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![],
    );
    presenter.submit_snapshot(snap, 0.0).unwrap();

    // RAII WorkerExitGuard ensures sync() wakes promptly and returns false instead of hanging.
    assert!(!presenter.sync());
    assert!(presenter.state().is_stopped());
    let next = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    );
    assert_eq!(
        presenter.submit_patch(next, 0.01),
        Err(SubmitError::Disconnected)
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn threaded_presenter_emits_one_frame_per_consecutive_patch_burst() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Condvar, Mutex};

    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
    let gate_w = Arc::clone(&gate);
    let emitted = Arc::new(AtomicU64::new(0));
    let emitted_w = Arc::clone(&emitted);

    let mut presenter = ThreadedPresenter::spawn_with(
        PresenterConfig::default().with_channel_capacity(16),
        vp,
        1.0,
        ThreadedPacing::Manual,
        Some(Box::new(move |frame| {
            emitted_w.fetch_add(1, Ordering::Relaxed);
            if frame.frame_id == FrameId(1) {
                let mut st = rune_core::sync::lock_unpoisoned(&gate_w.0);
                st.0 = true;
                gate_w.1.notify_all();
                while !st.1 {
                    st = gate_w.1.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            }
        })),
    )
    .expect("spawn presenter");

    let layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 50.0, 50.0),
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
                vec![layer],
            ),
            0.0,
        )
        .unwrap();
    {
        let mut st = rune_core::sync::lock_unpoisoned(&gate.0);
        while !st.0 {
            st = gate.1.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    // Queue 5 consecutive patches while worker is parked.
    for seq in 1..=5u64 {
        let p = ScenePatch::new(
            seq,
            SceneGeneration(seq + 1),
            SurfaceGeneration(1),
            DeviceGeneration(1),
        )
        .with_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(1),
            target: Vec2::new(seq as f32 * 10.0, 0.0),
            spring: None,
        });
        presenter.submit_patch(p, seq as f64 * 0.001).unwrap();
    }
    {
        let mut st = rune_core::sync::lock_unpoisoned(&gate.0);
        st.1 = true;
        gate.1.notify_all();
    }
    assert!(presenter.sync());

    // Snapshot (1) + ONE coalesced batch frame for all 5 patches (1) == 2 frames total!
    assert_eq!(emitted.load(Ordering::Relaxed), 2);
    let last = presenter.latest_frame().unwrap();
    assert!((last.layer(RetainedLayerId(1)).unwrap().translation.x - 50.0).abs() < 1e-3);
    presenter.shutdown();
}

#[test]
fn inline_presenter_frees_evicted_frames_without_retaining_ring_deltas() {
    use std::sync::Arc;

    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut presenter =
        InlinePresenter::new(PresenterConfig::default().with_history_capacity(8), vp, 1.0);
    let layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 50.0, 50.0),
        vp,
    );
    let f0 = presenter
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
    let weak_first = Arc::downgrade(&f0);
    drop(f0);

    let mut weak_mid = None;
    let mut weak_last = None;
    for seq in 1..=1_000u64 {
        let patch = ScenePatch::new(
            seq,
            SceneGeneration(seq + 1),
            SurfaceGeneration(1),
            DeviceGeneration(1),
        )
        .with_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(1),
            target: Vec2::new((seq % 200) as f32, 0.0),
            spring: None,
        });
        let frame = presenter
            .apply_patch(patch, seq as f64 * 0.008)
            .unwrap()
            .unwrap();
        if seq == 500 {
            weak_mid = Some(Arc::downgrade(&frame));
        }
        if seq == 1_000 {
            weak_last = Some(Arc::downgrade(&frame));
        }
    }

    assert_eq!(presenter.history_len(), 8);
    assert!(
        weak_first.upgrade().is_none(),
        "initial evicted frame must be freed when ring deltas are disabled"
    );
    assert!(
        weak_mid.unwrap().upgrade().is_none(),
        "mid-run evicted frame must be freed after 1,000 inline frames"
    );
    assert!(
        weak_last.as_ref().unwrap().upgrade().is_some(),
        "latest frame remains retained in bounded history ring"
    );

    presenter.shutdown();
    assert!(
        weak_last.unwrap().upgrade().is_none(),
        "shutdown releases final retained frame"
    );
}
