use rune_motion::{Decay, Spring, Vec2};

use crate::machine::Seq;

use super::*;

#[test]
fn isolated_group_opacity_never_bleeds_overlapping_children() {
    // Opaque red behind opaque blue inside a 0.5-opacity group over transparent black.
    let red = [1.0, 0.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];
    let isolated = composite_isolated_premul([0.0; 4], &[red, blue], 0.5);
    assert!((isolated[0] - 0.0).abs() < 1e-6, "red must not leak through opaque blue");
    assert!((isolated[2] - 0.5).abs() < 1e-6);
    assert!((isolated[3] - 0.5).abs() < 1e-6);

    // Contrast against naive child-alpha multiply, which wrongly leaks red = 0.25 and alpha = 0.75.
    let naive_r: f32 = 0.0 + 0.5 * (1.0 - 0.5);
    assert!((naive_r - 0.25).abs() < 1e-6);

    let vp = PresentRect::new(0.0, 0.0, 300.0, 300.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);
    let layer = RetainedLayerDesc::new(
        RetainedLayerId(1),
        TargetGeneration(1),
        PresentRect::new(10.0, 10.0, 100.0, 100.0),
        vp,
    )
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
    assert_eq!(sample.compositing, CompositingMode::IsolatedGroup { group_opacity: 0.5 });
    assert_eq!(sample.child_opacity_scale(), 1.0);
    assert!(sample.requires_isolation_target());
}

#[test]
fn spring_retarget_preserves_position_and_velocity_and_damage_clears_old_ink() {
    let vp = PresentRect::new(0.0, 0.0, 1000.0, 400.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default().with_refresh_hz(120.0).with_snap_policy(SnapPolicy::Unsnapped),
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
    let p1 = ScenePatch::new(1, SceneGeneration(2), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(1),
            target: Vec2::new(400.0, 0.0),
            spring: Some(sp),
        });
    let _ = presenter.apply_patch(p1, 0.0).unwrap();
    let mid_frames = presenter.advance_to(0.10);
    let before = mid_frames.last().unwrap().layer(RetainedLayerId(1)).unwrap();
    let t_mid = mid_frames.last().unwrap().timing.sample_time_s;
    assert!(before.translation.x > 50.0 && before.translation.x < 350.0);
    assert!(before.translation_velocity.x > 100.0);

    // Retarget back toward 0.0 mid-motion: position and velocity must stay continuous at `t_mid`.
    let p2 = ScenePatch::new(2, SceneGeneration(3), SurfaceGeneration(1), DeviceGeneration(1))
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
    let p3 = ScenePatch::new(3, SceneGeneration(4), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(1),
            target: Vec2::new(700.0, 0.0),
            spring: None,
        });
    let f_jump = presenter.apply_patch(p3, t_mid + 0.01).unwrap().unwrap();
    assert_eq!(f_jump.damage.len(), 2);
    assert!(f_jump.total_damage_area() < 8_000.0);

    // Removing the layer emits old-ink damage so no ghost pixels remain.
    let p4 = ScenePatch::new(4, SceneGeneration(5), SurfaceGeneration(1), DeviceGeneration(1))
        .with_structural(StructuralOp::Remove { id: RetainedLayerId(1) });
    let f_rm = presenter.apply_patch(p4, t_mid + 0.02).unwrap().unwrap();
    assert_eq!(f_rm.damage.len(), 1);
    assert_eq!(f_rm.damage[0].reason, DamageReason::LayerRemoved);
    assert_eq!(f_rm.damage[0].rect, PresentRect::new(700.0, 20.0, 60.0, 60.0));
}

#[test]
fn scroll_clamps_to_populated_range_and_reconciles_without_double_apply() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 400.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default().with_refresh_hz(120.0).with_prefetch_refill_s(0.050),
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

    // Step 1: presenter scrolls +70 px; app reads ScrollReport R1.
    let d1 = ScenePatch::new(1, SceneGeneration(2), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::ScrollDelta {
            id: RetainedLayerId(1),
            delta: Vec2::new(0.0, 70.0),
        });
    let _ = presenter.apply_patch(d1, 0.01).unwrap();
    let r1 = presenter
        .drain_feedback()
        .into_iter()
        .find_map(|fb| match fb {
            PresenterFeedback::ScrollUpdated(r) => Some(r),
            _ => None,
        })
        .expect("must emit ScrollReport after delta");
    assert!((r1.presented_offset.y - 1470.0).abs() < 1e-3);
    assert!((r1.cumulative_presenter_delta[1] - 70.0).abs() < 1e-6);

    // Step 2: while app is stalled processing R1, presenter scrolls another +50 px (now 1520).
    let d2 = ScenePatch::new(2, SceneGeneration(3), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::ScrollDelta {
            id: RetainedLayerId(1),
            delta: Vec2::new(0.0, 50.0),
        });
    let f_mid = presenter.apply_patch(d2, 0.02).unwrap().unwrap();
    assert!((f_mid.layer(RetainedLayerId(1)).unwrap().scroll_offset.y - 1520.0).abs() < 1e-3);

    // Step 3: app commits R1 (1470) PLUS a +10 px layout anchor shift => 1480.
    // Exact reconciled offset MUST be 1480 + (120 - 70) = 1530 (NOT 1480 + 120 = 1600!).
    let corr = ScrollCommitCorrection::reconcile_from(&r1, Vec2::new(0.0, 1480.0));
    let commit = ScenePatch::new(3, SceneGeneration(4), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::ScrollCommit { id: RetainedLayerId(1), correction: corr });
    let f_rec = presenter.apply_patch(commit, 0.03).unwrap().unwrap();
    assert!(
        (f_rec.layer(RetainedLayerId(1)).unwrap().scroll_offset.y - 1530.0).abs() < 1e-3,
        "must not double-apply acked scroll delta"
    );

    // Step 4: fast upward fling (-12,000 px/s -> 600 px in 50 ms) MUST clamp strictly at min_y=1000.
    let _ = presenter.drain_feedback();
    let fling = ScenePatch::new(4, SceneGeneration(5), SurfaceGeneration(1), DeviceGeneration(1))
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
    assert!(saw_prefetch, "fast fling near populated edge must emit a PrefetchHint");
    let last = presenter.latest_frame().unwrap().layer(RetainedLayerId(1)).unwrap();
    assert!((last.scroll_offset.y - 1000.0).abs() < 1e-3);
    assert_eq!(last.scroll_velocity.y, 0.0);
    assert!(presenter.is_idle(), "clamped momentum must settle with zero idle wakeups");

    // Step 5: stale acked_seq is ignored; AuthoritativeJump overrides cleanly.
    let stale_corr = ScrollCommitCorrection {
        committed_offset: Vec2::new(0.0, 1900.0),
        acked_presenter_delta: [0.0, 0.0],
        acked_seq: 0,
        mode: ScrollCommitMode::Reconcile,
    };
    let p_stale = ScenePatch::new(5, SceneGeneration(6), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::ScrollCommit {
            id: RetainedLayerId(1),
            correction: stale_corr,
        });
    let f_stale = presenter.apply_patch(p_stale, 0.21).unwrap().unwrap();
    assert!((f_stale.layer(RetainedLayerId(1)).unwrap().scroll_offset.y - 1000.0).abs() < 1e-3);

    let jump = ScenePatch::new(6, SceneGeneration(7), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::ScrollCommit {
            id: RetainedLayerId(1),
            correction: ScrollCommitCorrection::authoritative_jump(Vec2::new(0.0, 1750.0), r1.seq),
        });
    let f_jump = presenter.apply_patch(jump, 0.22).unwrap().unwrap();
    assert!((f_jump.layer(RetainedLayerId(1)).unwrap().scroll_offset.y - 1750.0).abs() < 1e-3);
}

#[test]
fn excludes_unsupported_phase1_traits_and_pins_composing_subtree() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);
    let cases = [
        (1, LayerTraits::SUPPORTED_2D.with_backdrop_blur(), FallbackReason::BackdropBlur),
        (2, LayerTraits::SUPPORTED_2D.with_composing_ime(), FallbackReason::ComposingIme),
        (3, LayerTraits::SUPPORTED_2D.with_external_surface(), FallbackReason::ExternalSurface),
        (4, LayerTraits::SUPPORTED_2D.with_projective_3d(), FallbackReason::Projective3D),
        (5, LayerTraits::SUPPORTED_2D.with_sticky_overlap(), FallbackReason::StickyOverlap),
        (6, LayerTraits::SUPPORTED_2D.with_live_reflow(), FallbackReason::LiveReflow),
        (7, LayerTraits::SUPPORTED_2D.with_non_rectangular_clip(), FallbackReason::NonRectangularClip),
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

    // Pinned layer stays frozen in place even when translation patch targets x=200.
    let p = ScenePatch::new(1, SceneGeneration(2), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::SetTranslation {
            id: RetainedLayerId(99),
            target: Vec2::new(200.0, 0.0),
            spring: Some(Spring::new(0.3, 0.0)),
        });
    let f_pinned = presenter.apply_patch(p, 0.0).unwrap().unwrap();
    assert_eq!(f_pinned.layer(RetainedLayerId(99)).unwrap().translation, Vec2::ZERO);
    assert!(presenter.is_idle(), "frozen pinned layer must not burn animation wakes");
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
    batch.push_property(PropertyUpdate::ScrollDelta { id, delta: Vec2::new(0.0, 12.0) });
    batch.push_property(PropertyUpdate::ScrollDelta { id, delta: Vec2::new(0.0, 18.0) });
    // Intervening AuthoritativeJump acts as a scroll barrier so subsequent delta stays after it.
    batch.push_property(PropertyUpdate::ScrollCommit {
        id,
        correction: ScrollCommitCorrection::authoritative_jump(Vec2::ZERO, 1),
    });
    batch.push_property(PropertyUpdate::ScrollDelta { id, delta: Vec2::new(0.0, 5.0) });
    // Structural reorder cannot be dropped or reordered past earlier ops.
    batch.push_structural(StructuralOp::Reorder { id, new_index: 0 });
    // Property followed by Remove drops only the superseded pre-remove property.
    batch.push_property(PropertyUpdate::SetOpacity {
        id,
        target: 0.4,
        spring: None,
        force_isolated: None,
    });
    batch.push_structural(StructuralOp::Remove { id });

    let patch = batch.finish(1, SceneGeneration(2), SurfaceGeneration(1), DeviceGeneration(1));
    assert_eq!(patch.coalesced_count, 3);
    assert_eq!(
        patch.ops,
        vec![
            PatchOp::Property(PropertyUpdate::SetTranslation {
                id,
                target: Vec2::new(25.0, 0.0),
                spring: None,
            }),
            PatchOp::Property(PropertyUpdate::ScrollDelta { id, delta: Vec2::new(0.0, 30.0) }),
            PatchOp::Property(PropertyUpdate::ScrollCommit {
                id,
                correction: ScrollCommitCorrection::authoritative_jump(Vec2::ZERO, 1),
            }),
            PatchOp::Property(PropertyUpdate::ScrollDelta { id, delta: Vec2::new(0.0, 5.0) }),
            PatchOp::Structural(StructuralOp::Reorder { id, new_index: 0 }),
            PatchOp::Structural(StructuralOp::Remove { id }),
        ]
    );
}

#[test]
fn resource_fences_stay_pinned_until_last_referencing_frame_evicts() {
    let vp = PresentRect::new(0.0, 0.0, 200.0, 200.0);
    let mut presenter = InlinePresenter::new(
        PresenterConfig::default().with_history_capacity(2),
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
    assert_eq!(presenter.active_fence_count(), 1);

    // Removing the layer unpins from scene, but frame 1 in the ring still holds the fence!
    let rm = ScenePatch::new(1, SceneGeneration(2), SurfaceGeneration(1), DeviceGeneration(1))
        .with_structural(StructuralOp::Remove { id: RetainedLayerId(1) });
    let _ = presenter.apply_patch(rm, 0.01).unwrap();
    assert_eq!(presenter.active_fence_count(), 1);
    assert!(presenter.drain_released_fences().is_empty());

    // Push frame 3 to evict frame 1 (capacity 2): fence finally releases!
    let noop = ScenePatch::new(2, SceneGeneration(3), SurfaceGeneration(1), DeviceGeneration(1));
    let _ = presenter.apply_patch(noop, 0.02).unwrap();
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
    let stale_attempt = crate::machine::Attempt(live_attempt.0.wrapping_add(99));

    // Stale timer attempt changes nothing.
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

    // Sequence gap transitions to NeedsSnapshot and rejects further incremental patches.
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

    let gap = ScenePatch::new(5, SceneGeneration(2), SurfaceGeneration(1), DeviceGeneration(1));
    assert_eq!(
        presenter.apply_patch(gap, 0.01),
        Err(PatchApplyError::NeedsSnapshot(SnapshotReason::SequenceGap { expected: 1, got: 5 }))
    );
    assert!(presenter.state().needs_snapshot());

    // Recover with authoritative snapshot at seq 6.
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

    // Device loss requires newer device generation snapshot; older snapshots are rejected.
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
fn device_scale_snapping_preserves_fixed_layout_size_and_reports_heap_gauge() {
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
    .with_translation(Vec2::new(1.37, 2.71));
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
    // At 2x scale, settled whole device pixel lands on 0.5 pt increments while width/height stay fixed.
    assert!((sample.snapped_translation.x * 2.0 - (sample.snapped_translation.x * 2.0).round()).abs() < 1e-5);
    assert!((sample.snapped_translation.y * 2.0 - (sample.snapped_translation.y * 2.0).round()).abs() < 1e-5);
    assert_eq!(sample.screen_bounds.w, 123.5);
    assert_eq!(sample.screen_bounds.h, 45.0);

    if procwatch::gauges_enabled() {
        let gauges = procwatch::gauges();
        assert!(gauges.iter().any(|(name, bytes)| *name == "rune.present.scene" && *bytes > 0));
        assert!(gauges.iter().any(|(name, bytes)| *name == "rune.present.history" && *bytes > 0));
    }
}
#[test]
fn property_only_patch_coalescing_preserves_structural_and_generation_barriers() {
    let id = RetainedLayerId(1);
    let mut p1 = ScenePatch::new(1, SceneGeneration(2), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::SetTranslation {
            id,
            target: Vec2::new(10.0, 0.0),
            spring: None,
        });
    let p2 = ScenePatch::new(2, SceneGeneration(3), SurfaceGeneration(1), DeviceGeneration(1))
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

    // Structural op cannot be coalesced away.
    let p3_struct = ScenePatch::new(3, SceneGeneration(4), SurfaceGeneration(1), DeviceGeneration(1))
        .with_structural(StructuralOp::Reorder { id, new_index: 0 });
    assert!(p1.try_coalesce_property_only(p3_struct).is_err());

    // Non-contiguous sequence rejected.
    let p4_gap = ScenePatch::new(4, SceneGeneration(5), SurfaceGeneration(1), DeviceGeneration(1))
        .with_property(PropertyUpdate::SetOpacity {
            id,
            target: 0.5,
            spring: None,
            force_isolated: None,
        });
    assert!(p1.try_coalesce_property_only(p4_gap).is_err());

    // Mismatched surface generation rejected.
    let p3_surf = ScenePatch::new(3, SceneGeneration(4), SurfaceGeneration(2), DeviceGeneration(1))
        .with_property(PropertyUpdate::SetOpacity {
            id,
            target: 0.5,
            spring: None,
            force_isolated: None,
        });
    assert!(p1.try_coalesce_property_only(p3_surf).is_err());
}
