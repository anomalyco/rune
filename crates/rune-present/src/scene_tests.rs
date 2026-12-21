use rune_motion::{Decay, Spring, Vec2};

use rune_core::machine::Seq;

use super::*;

#[test]
fn isolated_group_opacity_never_bleeds_overlapping_children_and_preserves_hdr() {
    // Opaque red behind opaque blue inside a 0.5-opacity group over transparent black.
    let red = [1.0, 0.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];
    let isolated = composite_isolated_premul([0.0; 4], &[red, blue], 0.5);
    assert!(
        (isolated[0] - 0.0).abs() < 1e-6,
        "red must not leak through opaque blue"
    );
    assert!((isolated[2] - 0.5).abs() < 1e-6);
    assert!((isolated[3] - 0.5).abs() < 1e-6);

    // Contrast against naive child-alpha multiply, which wrongly leaks red = 0.25 and alpha = 0.75.
    let naive_r: f32 = 0.0 + 0.5 * (1.0 - 0.5);
    assert!((naive_r - 0.25).abs() < 1e-6);

    // HDR RGB (> 1.0) remains unclamped while out-of-range alpha clamps into [0, 1].
    let hdr = composite_isolated_premul([0.0; 4], &[[4.0, 2.0, 0.0, 1.5]], 0.5);
    assert!((hdr[0] - 2.0).abs() < 1e-6);
    assert!((hdr[1] - 1.0).abs() < 1e-6);
    assert!((hdr[3] - 0.5).abs() < 1e-6);

    let vp = PresentRect::new(0.0, 0.0, 300.0, 300.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);
    let layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(10.0, 10.0, 100.0, 100.0),
        vp,
    )
    .with_content_id(42)
    .with_opacity(0.5);
    let f = presenter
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
    let sample = f.layer(RetainedLayerId(1)).unwrap();
    assert_eq!(sample.content_id, Some(42));
    assert_eq!(
        sample.compositing,
        CompositingMode::IsolatedGroup { group_opacity: 0.5 }
    );
    assert_eq!(sample.child_opacity_scale(), 1.0);
    assert!(sample.requires_isolation_target());
}

#[test]
fn spring_retarget_preserves_position_and_velocity_and_damage_clears_old_ink() {
    let vp = PresentRect::new(0.0, 0.0, 1000.0, 400.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default()
            .with_refresh_hz(120.0)
            .with_snap_policy(SnapPolicy::Unsnapped),
        vp,
        1.0,
    );
    let layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 20.0, 60.0, 60.0),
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
    assert_eq!(f0.damage.len(), 1);
    assert_eq!(f0.damage[0].reason, DamageReason::FullReset);

    // Move rightward with a smooth spring.
    let sp = Spring::new(0.5, 0.0);
    let p1 = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(1),
        target: Vec2::new(400.0, 0.0),
        spring: Some(sp),
    });
    let _ = presenter.apply_patch(p1, 0.0).unwrap();
    let mid_frames = presenter.advance_to(0.10);
    let before = mid_frames
        .last()
        .unwrap()
        .layer(RetainedLayerId(1))
        .unwrap();
    let t_mid = mid_frames.last().unwrap().timing.sample_time_s;
    assert!(before.translation.x > 50.0 && before.translation.x < 350.0);
    assert!(before.translation_velocity.x > 100.0);

    // Retarget back toward 0.0 mid-motion: position and velocity must stay continuous at `t_mid`.
    let p2 = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(1),
        target: Vec2::new(0.0, 0.0),
        spring: Some(sp),
    });
    let f_retarget = presenter.apply_patch(p2, t_mid).unwrap().unwrap();
    let after = f_retarget.layer(RetainedLayerId(1)).unwrap();
    assert!((after.translation.x - before.translation.x).abs() < 1e-3);
    assert!((after.translation_velocity.x - before.translation_velocity.x).abs() < 1e-2);

    // Disjoint jump emits two separate damage rects (old uncovered ink + new ink), not full screen.
    let p3 = ScenePatch::new(
        3,
        SceneGeneration(4),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(1),
        target: Vec2::new(700.0, 0.0),
        spring: None,
    });
    let f_jump = presenter.apply_patch(p3, t_mid + 0.01).unwrap().unwrap();
    assert_eq!(f_jump.damage.len(), 2);
    assert!(f_jump.total_damage_area() < 8_000.0);

    // Removing the layer emits old-ink damage so no ghost pixels remain.
    let p4 = ScenePatch::new(
        4,
        SceneGeneration(5),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::Remove {
        id: RetainedLayerId(1),
    });
    let f_rm = presenter.apply_patch(p4, t_mid + 0.02).unwrap().unwrap();
    assert_eq!(f_rm.damage.len(), 1);
    assert_eq!(f_rm.damage[0].reason, DamageReason::LayerRemoved);
    assert_eq!(
        f_rm.damage[0].rect,
        PresentRect::new(700.0, 20.0, 60.0, 60.0)
    );
}

#[test]
fn scroll_clamps_to_populated_range_and_reconciles_without_double_apply() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 400.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default()
            .with_refresh_hz(120.0)
            .with_prefetch_refill_s(0.050),
        vp,
        1.0,
    );
    // Populated contiguous range [1000, 2600], viewport height 400 -> valid scroll offset [1000, 2200].
    let pop = PopulatedRange::vertical(1000.0, 2600.0);
    let list = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 400.0, 400.0),
        vp,
    )
    .with_scroll(ScrollConfig::vertical(pop, 1400.0).with_decay(Decay::IOS_NORMAL));
    let _ = presenter
        .apply_snapshot(
            SceneSnapshot::new(
                SceneGeneration(1),
                SurfaceGeneration(1),
                DeviceGeneration(1),
                1,
                vp,
                1.0,
                vec![list],
            ),
            0.0,
        )
        .unwrap();
    let r0 = presenter
        .drain_feedback()
        .into_iter()
        .find_map(|fb| match fb {
            PresenterFeedback::ScrollUpdated(r) => Some(r),
            _ => None,
        })
        .expect("initial snapshot scroll layer emits initial epoch report");
    assert_eq!(r0.scroll_epoch, 1);
    assert!((r0.presented_offset.y - 1400.0).abs() < 1e-3);

    // Step 1: presenter scrolls +70 px; app reads ScrollReport R1.
    let d1 = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollDelta {
        id: RetainedLayerId(1),
        delta: Vec2::new(0.0, 70.0),
    });
    let _ = presenter.apply_patch(d1, 0.01).unwrap();
    let r1 = presenter
        .drain_feedback()
        .into_iter()
        .rev()
        .find_map(|fb| match fb {
            PresenterFeedback::ScrollUpdated(r) => Some(r),
            _ => None,
        })
        .expect("must emit ScrollReport after delta");
    assert!((r1.presented_offset.y - 1470.0).abs() < 1e-3);
    assert!((r1.cumulative_presenter_delta[1] - 70.0).abs() < 1e-6);

    // Step 2: while app is stalled processing R1, presenter scrolls another +50 px (now 1520).
    let d2 = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollDelta {
        id: RetainedLayerId(1),
        delta: Vec2::new(0.0, 50.0),
    });
    let f_mid = presenter.apply_patch(d2, 0.02).unwrap().unwrap();
    assert!((f_mid.layer(RetainedLayerId(1)).unwrap().scroll_offset.y - 1520.0).abs() < 1e-3);

    // Step 3: app commits R1 (1470) PLUS a +10 px layout anchor shift => 1480.
    // Exact reconciled offset MUST be 1480 + (120 - 70) = 1530 (NOT 1480 + 120 = 1600!).
    let corr = ScrollCommitCorrection::reconcile_from(&r1, Vec2::new(0.0, 1480.0));
    let commit = ScenePatch::new(
        3,
        SceneGeneration(4),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollCommit {
        id: RetainedLayerId(1),
        correction: corr,
    });
    let f_rec = presenter.apply_patch(commit, 0.03).unwrap().unwrap();
    assert!(
        (f_rec.layer(RetainedLayerId(1)).unwrap().scroll_offset.y - 1530.0).abs() < 1e-3,
        "must not double-apply acked scroll delta"
    );

    // Step 4: fast upward fling (-12,000 px/s -> 600 px in 50 ms) MUST clamp strictly at min_y=1000.
    let _ = presenter.drain_feedback();
    let fling = ScenePatch::new(
        4,
        SceneGeneration(5),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollImpulse {
        id: RetainedLayerId(1),
        velocity: Vec2::new(0.0, -12_000.0),
        decay: None,
    });
    let _ = presenter.apply_patch(fling, 0.04).unwrap();
    let frames = presenter.advance_to(0.20);
    let mut saw_prefetch = false;
    for frame in &frames {
        let s = frame.layer(RetainedLayerId(1)).unwrap();
        assert!(
            pop.contains_offset(s.scroll_offset, Vec2::new(400.0, 400.0)),
            "scroll offset {:?} escaped PopulatedRange (blank checkerboard)",
            s.scroll_offset
        );
        if !frame.prefetch_hints.is_empty() {
            saw_prefetch = true;
        }
    }
    assert!(
        saw_prefetch,
        "fast fling near populated edge must emit a PrefetchHint"
    );
    let last = *presenter
        .latest_frame()
        .unwrap()
        .layer(RetainedLayerId(1))
        .unwrap();
    assert!((last.scroll_offset.y - 1000.0).abs() < 1e-3);
    assert_eq!(last.scroll_velocity.y, 0.0);
    assert!(
        presenter.is_idle(),
        "clamped momentum must settle with zero idle wakeups"
    );

    // Step 5: stale acked_seq is ignored; AuthoritativeJump overrides, advances epoch, and reports.
    let stale_corr = ScrollCommitCorrection {
        committed_offset: Vec2::new(0.0, 1900.0),
        acked_presenter_delta: [0.0, 0.0],
        scroll_epoch: r1.scroll_epoch,
        acked_seq: 0,
        mode: ScrollCommitMode::Reconcile,
    };
    let p_stale = ScenePatch::new(
        5,
        SceneGeneration(6),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollCommit {
        id: RetainedLayerId(1),
        correction: stale_corr,
    });
    let f_stale = presenter.apply_patch(p_stale, 0.21).unwrap().unwrap();
    assert!((f_stale.layer(RetainedLayerId(1)).unwrap().scroll_offset.y - 1000.0).abs() < 1e-3);

    let _ = presenter.drain_feedback();
    let jump = ScenePatch::new(
        6,
        SceneGeneration(7),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::ScrollCommit {
        id: RetainedLayerId(1),
        correction: ScrollCommitCorrection::authoritative_jump(Vec2::new(0.0, 1750.0), r1.seq),
    });
    let f_jump = presenter.apply_patch(jump, 0.22).unwrap().unwrap();
    assert!((f_jump.layer(RetainedLayerId(1)).unwrap().scroll_offset.y - 1750.0).abs() < 1e-3);
    let post_jump = presenter
        .drain_feedback()
        .into_iter()
        .find_map(|fb| match fb {
            PresenterFeedback::ScrollUpdated(r) => Some(r),
            _ => None,
        })
        .expect("AuthoritativeJump must emit a fresh post-jump ScrollReport");
    assert!(post_jump.scroll_epoch > r1.scroll_epoch);
    assert_eq!(post_jump.cumulative_presenter_delta, [0.0, 0.0]);
}

#[test]
fn excludes_unsupported_phase1_traits_and_pins_composing_subtree() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);
    let cases = [
        (
            1,
            LayerTraits::SUPPORTED_2D.with_backdrop_blur(),
            FallbackReason::BackdropBlur,
        ),
        (
            2,
            LayerTraits::SUPPORTED_2D.with_composing_ime(),
            FallbackReason::ComposingIme,
        ),
        (
            3,
            LayerTraits::SUPPORTED_2D.with_external_surface(),
            FallbackReason::ExternalSurface,
        ),
        (
            4,
            LayerTraits::SUPPORTED_2D.with_projective_3d(),
            FallbackReason::Projective3D,
        ),
        (
            5,
            LayerTraits::SUPPORTED_2D.with_sticky_overlap(),
            FallbackReason::StickyOverlap,
        ),
        (
            6,
            LayerTraits::SUPPORTED_2D.with_live_reflow(),
            FallbackReason::LiveReflow,
        ),
        (
            7,
            LayerTraits::SUPPORTED_2D.with_non_rectangular_clip(),
            FallbackReason::NonRectangularClip,
        ),
    ];
    let mut layers: Vec<RetainedLayerDesc> = cases
        .iter()
        .map(|&(id, traits, _)| {
            RetainedLayerDesc::new(
                RetainedLayerId(id),
                TargetGeneration(1),
                PresentRect::new(0.0, 0.0, 50.0, 50.0),
                vp,
            )
            .with_traits(traits)
        })
        .collect();
    layers.push(
        RetainedLayerDesc::new(
            RetainedLayerId(99),
            TargetGeneration(1),
            PresentRect::new(10.0, 10.0, 50.0, 50.0),
            vp,
        )
        .with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 500.0),
            40.0,
        ))
        .with_pinned_for_composition(true),
    );
    let frame = presenter
        .apply_snapshot(
            SceneSnapshot::new(
                SceneGeneration(1),
                SurfaceGeneration(1),
                DeviceGeneration(1),
                1,
                vp,
                1.0,
                layers,
            ),
            0.0,
        )
        .unwrap();
    assert_eq!(frame.layers.len(), 1);
    assert_eq!(frame.layers[0].id, RetainedLayerId(99));
    assert_eq!(presenter.stats().fallback_layers, 7);

    let fb_reasons: Vec<FallbackReason> = presenter
        .drain_feedback()
        .into_iter()
        .filter_map(|f| match f {
            PresenterFeedback::LayerFallback(r) => Some(r.reason),
            _ => None,
        })
        .collect();
    let expected: Vec<FallbackReason> = cases.iter().map(|c| c.2).collect();
    assert_eq!(fb_reasons, expected);

    // Pinned layer stays frozen in place for translation AND ScrollCommit.
    let p = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(99),
        target: Vec2::new(200.0, 0.0),
        spring: Some(Spring::new(0.3, 0.0)),
    })
    .with_property(PropertyUpdate::ScrollCommit {
        id: RetainedLayerId(99),
        correction: ScrollCommitCorrection::authoritative_jump(Vec2::new(0.0, 200.0), 1),
    });
    let f_pinned = presenter.apply_patch(p, 0.0).unwrap().unwrap();
    let s = f_pinned.layer(RetainedLayerId(99)).unwrap();
    assert_eq!(s.translation, Vec2::ZERO);
    assert!((s.scroll_offset.y - 40.0).abs() < 1e-3);
    assert!(
        presenter.is_idle(),
        "frozen pinned layer must not burn animation wakes"
    );
}

#[test]
fn patch_batch_coalesces_properties_without_dropping_structural_ops() {
    let mut batch = PatchBatch::new();
    let id = RetainedLayerId(1);
    batch.push_property(PropertyUpdate::SetTranslation {
        id,
        target: Vec2::new(10.0, 0.0),
        spring: None,
    });
    batch.push_property(PropertyUpdate::SetTranslation {
        id,
        target: Vec2::new(25.0, 0.0),
        spring: None,
    });
    batch.push_property(PropertyUpdate::ScrollDelta {
        id,
        delta: Vec2::new(0.0, 12.0),
    });
    batch.push_property(PropertyUpdate::ScrollDelta {
        id,
        delta: Vec2::new(0.0, 18.0),
    });
    // Intervening AuthoritativeJump acts as a scroll barrier so subsequent delta stays after it.
    batch.push_property(PropertyUpdate::ScrollCommit {
        id,
        correction: ScrollCommitCorrection::authoritative_jump(Vec2::ZERO, 1),
    });
    batch.push_property(PropertyUpdate::ScrollDelta {
        id,
        delta: Vec2::new(0.0, 5.0),
    });
    batch.push_structural(StructuralOp::Reorder { id, new_index: 0 });
    batch.push_property(PropertyUpdate::SetOpacity {
        id,
        target: 0.4,
        spring: None,
        force_isolated: None,
    });
    batch.push_structural(StructuralOp::Remove { id });

    let patch = batch.finish(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    );
    assert_eq!(patch.coalesced_count, 3);
    assert_eq!(
        patch.ops,
        vec![
            PatchOp::Property(PropertyUpdate::SetTranslation {
                id,
                target: Vec2::new(25.0, 0.0),
                spring: None,
            }),
            PatchOp::Property(PropertyUpdate::ScrollDelta {
                id,
                delta: Vec2::new(0.0, 30.0)
            }),
            PatchOp::Property(PropertyUpdate::ScrollCommit {
                id,
                correction: ScrollCommitCorrection::authoritative_jump(Vec2::ZERO, 1),
            }),
            PatchOp::Property(PropertyUpdate::ScrollDelta {
                id,
                delta: Vec2::new(0.0, 5.0)
            }),
            PatchOp::Structural(StructuralOp::Reorder { id, new_index: 0 }),
            PatchOp::Structural(StructuralOp::Remove { id }),
        ]
    );
}

#[test]
fn resource_fences_decouple_gpu_in_flight_lifetime_from_idle_hit_history() {
    let vp = PresentRect::new(0.0, 0.0, 200.0, 200.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default()
            .with_history_capacity(16)
            .with_max_in_flight_gpu_frames(3),
        vp,
        1.0,
    );
    let fence = ResourceFence(777);
    let layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 50.0, 50.0),
        vp,
    )
    .with_resource_fence(fence);
    let _f1 = presenter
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
    assert_eq!(presenter.active_fence_count(), 1);

    // Removing the layer unpins from scene, while GPU frame 1 remains in flight.
    let rm = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::Remove {
        id: RetainedLayerId(1),
    });
    let f2 = presenter.apply_patch(rm, 0.01).unwrap().unwrap();
    assert_eq!(presenter.active_fence_count(), 1);
    assert!(presenter.drain_released_fences().is_empty());

    // Confirming f2 retires older GPU frame 1 immediately, even though f1 stays in the 16-slot ring!
    assert!(presenter.confirm_presented(f2.frame_id, 0.02));
    assert_eq!(presenter.history_len(), 2);
    assert_eq!(presenter.active_fence_count(), 0);
    assert_eq!(presenter.drain_released_fences(), vec![fence]);
}

#[test]
fn full_snapshot_recovery_and_stale_attempt_fencing() {
    let mut seq = Seq::default();
    let mut state = PresentState::Uninitialized;
    let effects = step_present(
        &mut seq,
        &mut state,
        PresentEvent::ApplySnapshot {
            snapshot_gen: SceneGeneration(1),
            surface_gen: SurfaceGeneration(1),
            device_gen: DeviceGeneration(1),
            next_seq: 1,
            has_motion: true,
            now_s: 0.0,
            interval_s: 1.0 / 120.0,
        },
    );
    assert!(!effects.is_empty());
    let (live_attempt, _) = state.next_wake().unwrap();
    let stale_attempt = rune_core::machine::Attempt(live_attempt.0.wrapping_add(99));

    let stale_effects = step_present(
        &mut seq,
        &mut state,
        PresentEvent::Tick {
            attempt: stale_attempt,
            now_s: 0.01,
            frame_id: FrameId(2),
            still_moving: false,
            interval_s: 1.0 / 120.0,
        },
    );
    assert!(stale_effects.is_empty());
    assert!(state.is_animating());

    let vp = PresentRect::new(0.0, 0.0, 320.0, 240.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 2.0);
    let snap1 = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        2.0,
        vec![],
    );
    let _ = presenter.apply_snapshot(snap1, 0.0).unwrap();

    let gap = ScenePatch::new(
        5,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    );
    assert_eq!(
        presenter.apply_patch(gap, 0.01),
        Err(PatchApplyError::NeedsSnapshot(
            SnapshotReason::SequenceGap {
                expected: 1,
                got: 5
            }
        ))
    );
    assert!(presenter.state().needs_snapshot());

    let snap2 = SceneSnapshot::new(
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        6,
        vp,
        2.0,
        vec![],
    );
    assert!(presenter.apply_snapshot(snap2, 0.02).is_some());
    assert!(presenter.is_idle());
    assert_eq!(presenter.stats().snapshot_recoveries, 1);

    presenter.notify_device_lost(DeviceGeneration(2));
    assert!(presenter.state().needs_snapshot());
    let stale_snap = SceneSnapshot::new(
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        7,
        vp,
        2.0,
        vec![],
    );
    assert!(presenter.apply_snapshot(stale_snap, 0.03).is_none());
    let recovered = SceneSnapshot::new(
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(2),
        7,
        vp,
        2.0,
        vec![],
    );
    assert!(presenter.apply_snapshot(recovered, 0.04).is_some());
    assert_eq!(presenter.stats().snapshot_recoveries, 2);
}

#[test]
fn device_scale_snapping_preserves_fixed_layout_size_scroll_snap_and_heap_gauge() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default().with_snap_policy(SnapPolicy::WholeDevicePixelWhenSettled),
        vp,
        2.0,
    );
    let layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(10.0, 10.0, 123.5, 45.0),
        vp,
    )
    .with_translation(Vec2::new(1.37, 2.71))
    .with_scroll(ScrollConfig::vertical(
        PopulatedRange::vertical(0.0, 400.0),
        12.37,
    ));
    let frame = presenter
        .apply_snapshot(
            SceneSnapshot::new(
                SceneGeneration(1),
                SurfaceGeneration(1),
                DeviceGeneration(1),
                1,
                vp,
                2.0,
                vec![layer],
            ),
            0.0,
        )
        .unwrap();
    let sample = frame.layer(RetainedLayerId(1)).unwrap();
    assert!(
        (sample.snapped_translation.x * 2.0 - (sample.snapped_translation.x * 2.0).round()).abs()
            < 1e-5
    );
    assert!(
        (sample.snapped_translation.y * 2.0 - (sample.snapped_translation.y * 2.0).round()).abs()
            < 1e-5
    );
    assert!(
        (sample.snapped_scroll_offset.y * 2.0 - (sample.snapped_scroll_offset.y * 2.0).round())
            .abs()
            < 1e-5
    );
    assert_eq!(sample.screen_bounds.w, 123.5);
    assert_eq!(sample.screen_bounds.h, 45.0);

    if procwatch::gauges_enabled() {
        let gauges = procwatch::gauges();
        assert!(
            gauges
                .iter()
                .any(|(name, bytes)| *name == "rune.present.scene" && *bytes > 0)
        );
        assert!(
            gauges
                .iter()
                .any(|(name, bytes)| *name == "rune.present.history" && *bytes > 0)
        );
    }
}

#[test]
fn property_only_patch_coalescing_preserves_structural_and_generation_barriers() {
    let id = RetainedLayerId(1);
    let mut p1 = ScenePatch::new(
        1,
        SceneGeneration(2),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id,
        target: Vec2::new(10.0, 0.0),
        spring: None,
    });
    let p2 = ScenePatch::new(
        2,
        SceneGeneration(3),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetTranslation {
        id,
        target: Vec2::new(40.0, 0.0),
        spring: None,
    });
    assert_eq!(p1.try_coalesce_property_only(p2), Ok(1));
    assert_eq!(p1.seq, 1);
    assert_eq!(p1.end_seq, 2);
    assert_eq!(p1.scene_gen, SceneGeneration(3));
    assert_eq!(p1.ops.len(), 1);

    // Inverted range (end_seq < seq) rejected.
    let mut p3_inv = ScenePatch::new(
        3,
        SceneGeneration(4),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    );
    p3_inv.end_seq = 2;
    assert!(p1.try_coalesce_property_only(p3_inv).is_err());

    // Structural op cannot be coalesced away.
    let p3_struct = ScenePatch::new(
        3,
        SceneGeneration(4),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_structural(StructuralOp::Reorder { id, new_index: 0 });
    assert!(p1.try_coalesce_property_only(p3_struct).is_err());

    // Non-contiguous sequence rejected.
    let p4_gap = ScenePatch::new(
        4,
        SceneGeneration(5),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetOpacity {
        id,
        target: 0.5,
        spring: None,
        force_isolated: None,
    });
    assert!(p1.try_coalesce_property_only(p4_gap).is_err());

    // Mismatched surface generation rejected.
    let p3_surf = ScenePatch::new(
        3,
        SceneGeneration(4),
        SurfaceGeneration(2),
        DeviceGeneration(1),
    )
    .with_property(PropertyUpdate::SetOpacity {
        id,
        target: 0.5,
        spring: None,
        force_isolated: None,
    });
    assert!(p1.try_coalesce_property_only(p3_surf).is_err());
}

#[test]
fn settled_scroll_offset_half_pixel_tie_matches_pixel_snap_round() {
    let policy = SnapPolicy::WholeDevicePixelWhenSettled;
    let s1 = policy.snap_scroll_offset(Vec2::new(0.0, 220.5), 1.0, false);
    assert_eq!(s1.x.to_bits(), 0.0f32.to_bits());
    assert_eq!(s1.y, 220.0);
    let s2 = policy.snap_scroll_offset(Vec2::new(0.0, 110.25), 2.0, false);
    assert_eq!(s2.x.to_bits(), 0.0f32.to_bits());
    assert_eq!(s2.y, 110.0);

    let vp = PresentRect::new(0.0, 0.0, 300.0, 300.0);
    let pop = PopulatedRange::vertical(0.0, 1_000.0);
    for (dpi, initial_y, expected_snapped_y) in [(1.0f32, 220.5f32, 220.0f32), (2.0, 110.25, 110.0)] {
        let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, dpi);
        let layer = RetainedLayerDesc::new(RetainedLayerId(1), TargetGeneration(1), vp, vp)
            .with_scroll(ScrollConfig::vertical(pop, initial_y));
        let frame = presenter
            .apply_snapshot(
                SceneSnapshot::new(
                    SceneGeneration(1),
                    SurfaceGeneration(1),
                    DeviceGeneration(1),
                    1,
                    vp,
                    dpi,
                    vec![layer],
                ),
                0.0,
            )
            .unwrap();
        let sample = &frame.layers[0];
        assert_eq!(sample.snapped_scroll_offset.y, expected_snapped_y);
        assert_eq!(
            compute_pose_projection_from_base(sample, Vec2::ZERO, dpi),
            [0.0, 220.0, 0.0, 0.0],
            "settled half-pixel scroll at dpi={dpi} must yield dy_px == -220.0",
        );
    }
}

#[test]
fn incremental_scene_index_matches_ops_and_clear_shrinks_registries() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 400.0);
    let (tg, sf, dv) = (
        TargetGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
    );
    let make = |id| {
        let hit = HitRegion::new(TargetId(id), tg, vp).with_stationary(true);
        RetainedLayerDesc::new(RetainedLayerId(id), tg, vp, vp).with_hit_region(hit)
    };
    let mut s = CommittedScene::new(vp, 1.0, SnapPolicy::Unsnapped, 0.0);
    let (mut f, mut rel) = (FenceTracker::default(), Vec::new());
    let ins = |id, index| StructuralOp::Insert {
        layer: Box::new(make(id)),
        index,
    };
    let reo = |id, new_index| StructuralOp::Reorder {
        id: RetainedLayerId(id),
        new_index,
    };
    let rem = |id| StructuralOp::Remove {
        id: RetainedLayerId(id),
    };
    let dirty = |id, c| StructuralOp::MarkContentDirty {
        id: RetainedLayerId(id),
        content_id: Some(c),
    };
    let steps: [(StructuralOp, &[u64], &[u64]); 16] = [
        (ins(1, None), &[1], &[]),
        (ins(2, None), &[1, 2], &[]),
        (ins(3, Some(1)), &[1, 3, 2], &[]),
        (ins(4, Some(0)), &[4, 1, 3, 2], &[]),
        (ins(5, Some(99)), &[4, 1, 3, 2, 5], &[]),
        (ins(1, Some(1)), &[4, 1, 3, 2, 5], &[]),
        (ins(2, Some(0)), &[2, 4, 1, 3, 5], &[]),
        (ins(2, None), &[4, 1, 3, 5, 2], &[]),
        (reo(4, 3), &[1, 3, 5, 4, 2], &[]),
        (reo(2, 1), &[1, 2, 3, 5, 4], &[]),
        (reo(3, 2), &[1, 2, 3, 5, 4], &[]),
        (reo(1, 99), &[2, 3, 5, 4, 1], &[]),
        (rem(2), &[3, 5, 4, 1], &[2]),
        (rem(4), &[3, 5, 1], &[2, 4]),
        (rem(1), &[3, 5], &[1, 2, 4, 9]),
        (rem(9), &[3, 5], &[1, 2, 4, 9]),
    ];
    for (step, (op, want, gone)) in steps.into_iter().enumerate() {
        let (seq, tag) = (step as u64 + 1, (step as u64 + 1) * 100);
        let mut p = ScenePatch::new(seq, SceneGeneration(seq), sf, dv).with_structural(op);
        for (i, &id) in want.iter().enumerate() {
            p = p.with_structural(dirty(id, tag + i as u64));
        }
        for &id in gone {
            p = p.with_structural(dirty(id, u64::MAX));
        }
        assert!(s.apply_patch(p, 0.0, &mut f, &mut rel).fallbacks.is_empty());
        let got = s.snapshot_at(seq + 1, 0.0).layers;
        assert_eq!(got.len(), want.len());
        for (i, &id) in want.iter().enumerate() {
            assert_eq!((got[i].id.0, got[i].content_id), (id, Some(tag + i as u64)));
        }
    }
    let mut load = |scene: &mut CommittedScene, ids: &[u64], sg| {
        let ls = ids.iter().map(|&id| make(id)).collect();
        let sn = SceneSnapshot::new(SceneGeneration(sg), sf, dv, 1, vp, 1.0, ls);
        assert!(scene.install_snapshot(sn, 0.0, &mut f, &mut rel).is_empty());
    };
    let (big, small): (Vec<u64>, Vec<u64>) = ((0..512).collect(), (0..16).collect());
    load(&mut s, &big, 100);
    let mut base = CommittedScene::new(vp, 1.0, SnapPolicy::Unsnapped, 0.0);
    load(&mut base, &small, 1);
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::Arc;
        let (ptr, g0) = (Arc::as_ptr(s.targets_arc()), s.targets_gen());
        load(&mut s, &[7], 101);
        assert_eq!(Arc::as_ptr(s.targets_arc()), ptr);
        assert_eq!(s.targets_gen(), g0.wrapping_add(1));
        assert!(s.targets().approx_heap_bytes() <= 64 * 32);
        let held = Arc::clone(s.targets_arc());
        load(&mut s, &[99], 102);
        assert!(!Arc::ptr_eq(&held, s.targets_arc()));
        assert!(held.check_layer(RetainedLayerId(7), tg).is_ok());
        assert!(s.targets().check_layer(RetainedLayerId(99), tg).is_ok());
        assert!(s.targets().check_layer(RetainedLayerId(7), tg).is_err());
        load(&mut s, &big, 103);
    }
    assert!(s.targets().approx_heap_bytes() >= 512 * 32);
    s.clear(&mut f, &mut rel);
    base.clear(&mut f, &mut rel);
    assert_eq!(s.layer_count(), 0);
    assert!(s.targets().approx_heap_bytes() <= 64 * 32);
    assert!(s.approx_heap_bytes() <= base.approx_heap_bytes() + 64 * 48);
    assert!(base.targets().approx_heap_bytes() > 0);
}
