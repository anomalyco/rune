//! Regression tests for retained paint & presentation hot-loop optimizations:
//! single-pass content hashing + glyph-page scanning, cached base-stream fingerprinting and
//! skip-resplice, inlined `prev_visual` damage tracking, `CompositeShifts` binary search,
//! reordered multi-layer composition with reusable scratch, and zero-clone `Arc<[T]>` commits.

use std::sync::Arc;

use rune_motion::{NodeId, Vec2};
use rune_paint::{Instance, KIND_GLYPH, KIND_RECT, NO_CLIP};

use crate::bridge::{CapturedLayer, PresentBridge};
use crate::composite::{
    CompositeShift, CompositeShifts, composite_presented_instances, splice_presented_overlay_hits,
};
use crate::content::{
    LayerContentKey, RetainedLayerContent, RetainedLayerSpec, glyph_pages_mask,
    hash_and_scan_retained_content, hash_retained_content,
};
use crate::engine::PresenterEngine;
use crate::pose::PaintedCoverage;
use crate::{
    DamageReason, DeviceGeneration, HitRegion, InlinePresenter, PresentRect, PresenterConfig,
    PresenterFeedback, ResourceFence, RetainedLayerDesc, RetainedLayerId, SceneGeneration,
    ScenePatch, SceneSnapshot, SnapshotReason, StructuralOp, SurfaceGeneration, TargetGeneration,
    TargetId,
};

fn rect_inst(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 0.0],
        ..bytemuck::Zeroable::zeroed()
    }
}

fn glyph_inst(x: f32, page: u32) -> Instance {
    Instance {
        rect: [x, 0.0, 8.0, 12.0],
        clip: NO_CLIP,
        params: [0.0, KIND_GLYPH, page as f32, 0.0],
        ..bytemuck::Zeroable::zeroed()
    }
}

fn make_content(id: u64, z_slot: usize, overlay_slot: usize, inst: Instance) -> RetainedLayerContent {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let insts = vec![inst];
    let (content_hash, pages) =
        hash_and_scan_retained_content(1.0, vp, vp, Vec2::ZERO, &insts, &[], None);
    RetainedLayerContent {
        key: LayerContentKey(id),
        layer_id: RetainedLayerId(id),
        root_node: NodeId(id),
        base_bounds: PresentRect::new(0.0, 0.0, 100.0, 40.0),
        base_clip: vp,
        base_scroll_offset: Vec2::ZERO,
        dpi_scale: 1.0,
        instances: Arc::new(insts),
        marks: None,
        z_slot,
        surface_slot: 0,
        hit_slot: 0,
        wheel_slot: 0,
        help_slot: 0,
        drop_slot: 0,
        overlay_slot,
        overlay_occluders: Vec::new(),
        occluders_overflowed: false,
        targets: Vec::new(),
        wheel_targets: Vec::new(),
        help_targets: Vec::new(),
        overlay_local_rects: vec![PresentRect::new(2.0, 3.0, 20.0, 10.0)],
        glyph_pages_mask: pages,
        painted_coverage: PaintedCoverage::default(),
        virtual_window: None,
        scroll_chrome: None,
        scroll_fade: None,
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        stationary_targets: Default::default(),
        has_stationary_targets: false,
        content_hash,
    }
}

#[test]
fn hash_and_scan_retained_content_matches_separate_hash_and_glyph_mask() {
    let bounds = PresentRect::new(10.0, 20.0, 200.0, 120.0);
    let clip = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let scroll = Vec2::new(0.0, 42.5);
    let instances = vec![
        rect_inst(0.0, 0.0, 100.0, 20.0),
        glyph_inst(12.0, 0),
        glyph_inst(24.0, 5),
        glyph_inst(36.0, 31),
        glyph_inst(48.0, 99), // clamps to bit 31
    ];

    let (combined_hash, combined_mask) =
        hash_and_scan_retained_content(2.0, bounds, clip, scroll, &instances, &[], None);
    assert_eq!(
        combined_hash,
        hash_retained_content(2.0, bounds, clip, scroll, &instances, &[], None)
    );
    assert_ne!(
        combined_hash,
        hash_and_scan_retained_content(2.0, bounds, clip, scroll, &instances, &[[1, 3]], None).0
    );
    let sf = crate::RetainedScrollFadeSpec::default();
    assert_ne!(
        combined_hash,
        hash_and_scan_retained_content(2.0, bounds, clip, scroll, &instances, &[], Some(&sf)).0
    );
    assert_eq!(combined_mask, glyph_pages_mask(&instances));
    assert_eq!(combined_mask, (1 << 0) | (1 << 5) | (1 << 31));

    let (empty_hash, empty_mask) =
        hash_and_scan_retained_content(1.0, bounds, clip, Vec2::ZERO, &[], &[], None);
    assert_eq!(
        empty_hash,
        hash_retained_content(1.0, bounds, clip, Vec2::ZERO, &[], &[], None)
    );
    assert_eq!(empty_mask, 0);
}

#[test]
fn composite_shifts_partition_point_matches_multi_splice_semantics() {
    let shifts = CompositeShifts {
        entries: vec![
            CompositeShift { z_slot: 2, surface_slot: 1, inserted: 3 },
            CompositeShift { z_slot: 2, surface_slot: 4, inserted: 2 },
            CompositeShift { z_slot: 6, surface_slot: 2, inserted: 5 },
            CompositeShift { z_slot: 10, surface_slot: 0, inserted: 4 },
        ],
    };

    assert_eq!(shifts.offset_for(0), 0);
    assert_eq!(shifts.offset_for(1), 1);
    assert_eq!(shifts.offset_for(2), 7); // 2 + 3 + 2
    assert_eq!(shifts.offset_for(5), 10);
    assert_eq!(shifts.offset_for(6), 16); // 6 + 3 + 2 + 5
    assert_eq!(shifts.offset_for(10), 24); // 10 + 14

    assert_eq!(shifts.surface_offset_for(0, 2), 2);
    assert_eq!(shifts.surface_offset_for(1, 2), 5);
    assert_eq!(shifts.surface_offset_for(3, 2), 5);
    assert_eq!(shifts.surface_offset_for(4, 2), 7);
    assert_eq!(shifts.surface_offset_for(0, 6), 11); // 6 + (3 + 2)
    assert_eq!(shifts.surface_offset_for(2, 6), 16);

    assert_eq!(shifts.base_index_for(0), Some(0));
    assert_eq!(shifts.base_index_for(1), Some(1));
    assert_eq!(shifts.base_index_for(2), None); // inside z_slot=2 first splice [2..5)
    assert_eq!(shifts.base_index_for(6), None); // inside z_slot=2 second splice [5..7)
    assert_eq!(shifts.base_index_for(7), Some(2));
    assert_eq!(shifts.base_index_for(10), Some(5));
    assert_eq!(shifts.base_index_for(11), None); // inside z_slot=6 splice [11..16)
    assert_eq!(shifts.base_index_for(16), Some(6));

    assert!(shifts.range_is_contiguous(0, 2));
    assert!(!shifts.range_is_contiguous(0, 3)); // split at z_slot=2
    assert!(shifts.range_is_contiguous(2, 6));
    assert!(!shifts.range_is_contiguous(2, 7)); // split at z_slot=6
    assert!(shifts.range_is_contiguous(10, 20));
}

#[test]
fn inlined_prev_visual_tracks_removed_and_same_patch_replaced_layers() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);
    let r1 = PresentRect::new(10.0, 10.0, 60.0, 40.0);
    let r2 = PresentRect::new(120.0, 20.0, 60.0, 40.0);
    let r2_moved = PresentRect::new(200.0, 80.0, 60.0, 40.0);

    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![
            RetainedLayerDesc::new(RetainedLayerId(1), TargetGeneration(1), r1, vp),
            RetainedLayerDesc::new(RetainedLayerId(2), TargetGeneration(1), r2, vp),
        ],
    );
    let _ = presenter.apply_snapshot(snap, 0.0).unwrap();

    // Remove layer 1 AND replace layer 2 at a new rect in the same patch.
    let patch = ScenePatch::new(1, SceneGeneration(2), SurfaceGeneration(1), DeviceGeneration(1))
        .with_structural(StructuralOp::Remove { id: RetainedLayerId(1) })
        .with_structural(StructuralOp::Remove { id: RetainedLayerId(2) })
        .with_structural(StructuralOp::insert(
            RetainedLayerDesc::new(RetainedLayerId(2), TargetGeneration(2), r2_moved, vp),
            None,
        ));
    let f = presenter.apply_patch(patch, 0.016).unwrap().unwrap();
    assert!(
        f.damage
            .iter()
            .any(|d| d.reason == DamageReason::LayerRemoved && d.rect == r1),
        "removed layer must emit LayerRemoved damage for its prior rect: {:?}",
        f.damage
    );
    assert!(
        f.damage
            .iter()
            .any(|d| d.reason == DamageReason::LayerMoved && d.rect == r2)
            && f.damage
                .iter()
                .any(|d| d.reason == DamageReason::LayerMoved && d.rect == r2_moved),
        "same-patch remove+reinsert must emit old+new LayerMoved damage: {:?}",
        f.damage
    );
}

#[test]
fn reordered_many_layers_composite_and_overlay_hits_stay_exact() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);
    let count = 12usize;
    let descs: Vec<RetainedLayerDesc> = (1..=count)
        .map(|i| {
            RetainedLayerDesc::new(
                RetainedLayerId(i as u64),
                TargetGeneration(1),
                PresentRect::new(i as f32 * 10.0, 0.0, 20.0, 20.0),
                vp,
            )
            .with_translation(Vec2::new(i as f32, 0.0))
        })
        .collect();
    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        descs,
    );
    let frame = presenter.apply_snapshot(snap, 0.0).unwrap();

    // Reverse contents order relative to frame.layers (> 8 triggers lazy FxHashMap path).
    let contents: Vec<RetainedLayerContent> = (1..=count)
        .rev()
        .map(|i| make_content(i as u64, 1, 1, rect_inst(i as f32 * 5.0, 0.0, 10.0, 10.0)))
        .collect();
    let base = vec![rect_inst(0.0, 0.0, 4.0, 4.0), rect_inst(99.0, 0.0, 4.0, 4.0)];
    let mut out = Vec::new();
    let mut shifts = CompositeShifts::default();
    composite_presented_instances(&base, None, &frame, &contents, &mut out, None, &mut shifts);
    assert_eq!(out.len(), base.len() + count);
    // Painter order follows `frame.layers` (1..=count) at shared z_slot=1.
    for i in 1..=count {
        assert_eq!(out[i].rect[0], i as f32 * 5.0 + i as f32);
    }

    let base_ov = vec![[0.0, 0.0, 1.0, 1.0], [390.0, 290.0, 400.0, 300.0]];
    let mut out_ov = Vec::new();
    splice_presented_overlay_hits(&base_ov, &frame, &contents, &mut out_ov);
    assert_eq!(out_ov.len(), base_ov.len() + count);
}

#[test]
fn cached_base_fingerprint_skips_resplice_only_when_base_and_frame_match() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, rune_core::time::now());
    let id = RetainedLayerId(7);
    let base_a = rect_inst(1.0, 2.0, 10.0, 10.0);
    let base_b = rect_inst(30.0, 40.0, 10.0, 10.0);
    let ret = rect_inst(5.0, 5.0, 20.0, 20.0);

    let commit_once = |bridge: &mut PresentBridge,
                       instances: &mut Vec<Instance>,
                       marks: &mut Vec<u32>,
                       overlay: &mut Vec<[f32; 4]>,
                       tx: f32,
                       t: f64| {
        bridge.begin_paint(instances, marks, overlay);
        instances.clear();
        instances.push(base_a);
        instances.push(base_b);
        overlay.clear();
        bridge.frame_captures.push(CapturedLayer::Eligible {
            spec: RetainedLayerSpec::new(id).with_translation(Vec2::new(tx, 0.0)),
            content: make_content(id.0, 1, 0, ret),
        });
        let frame = bridge.commit_captures(vp, 1.0, t).unwrap();
        bridge.save_base_and_composite(
            &frame,
            instances,
            marks,
            overlay,
            false,
            core::iter::empty(),
            core::iter::empty(),
            core::iter::empty(),
        );
        frame
    };

    let (mut instances, mut marks, mut overlay) = (Vec::new(), Vec::new(), Vec::new());
    let f1 = commit_once(&mut bridge, &mut instances, &mut marks, &mut overlay, 10.0, 0.0);
    let rev1 = bridge.base_stream_rev();
    assert_eq!(instances.len(), 3);
    assert_eq!(instances[1].rect[0], 15.0);

    // Identical base + identical frame: base_stream_rev stays unchanged and output stays exact.
    let f2 = commit_once(&mut bridge, &mut instances, &mut marks, &mut overlay, 10.0, 0.016);
    assert_eq!(f1.frame_id, f2.frame_id);
    assert_eq!(bridge.base_stream_rev(), rev1);
    assert_eq!(instances.len(), 3);
    assert_eq!(instances[1].rect[0], 15.0);

    // Moving retained pose must NOT skip re-splice even though base stream is unchanged.
    let _ = commit_once(&mut bridge, &mut instances, &mut marks, &mut overlay, 40.0, 0.032);
    assert_eq!(instances.len(), 3);
    assert_eq!(instances[1].rect[0], 45.0);

    // Out-of-band base mutation invalidation forces fresh comparison & re-splice on next commit.
    let rev_before = bridge.base_stream_rev();
    bridge.invalidate_base_fingerprint();
    let _ = commit_once(&mut bridge, &mut instances, &mut marks, &mut overlay, 40.0, 0.048);
    assert_eq!(bridge.base_stream_rev(), rev_before);
    assert_eq!(instances[1].rect[0], 45.0);
}

#[test]
fn snapshot_and_layer_desc_share_arc_hit_regions_and_fences_zero_clone() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);
    let regions: Arc<[HitRegion]> = Arc::from([HitRegion::new(
        TargetId(1),
        TargetGeneration(1),
        PresentRect::new(0.0, 0.0, 50.0, 20.0),
    )]);
    let fences: Arc<[ResourceFence]> = Arc::from([ResourceFence(1), ResourceFence(2)]);
    let desc = RetainedLayerDesc::new(RetainedLayerId(1), TargetGeneration(1), vp, vp)
        .with_hit_regions(Arc::clone(&regions))
        .with_resource_fences(Arc::clone(&fences));
    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![desc],
    );
    let _ = presenter.apply_snapshot(snap, 0.0).unwrap();

    let exported = presenter.snapshot_at(1, 0.0);
    assert!(Arc::ptr_eq(&exported.layers[0].hit_regions, &regions));
    assert!(Arc::ptr_eq(&exported.layers[0].resource_fences, &fences));
}
#[test]
fn gpu_draw_pose_invalidates_saved_composited_so_unchanged_commit_recomputes_scroll() {
    use crate::{PopulatedRange, PropertyUpdate, ScrollConfig};

    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, rune_core::time::now());
    let id = RetainedLayerId(11);
    let base_a = rect_inst(0.0, 0.0, 10.0, 10.0);
    let base_b = rect_inst(300.0, 0.0, 10.0, 10.0);
    let ret = rect_inst(10.0, 100.0, 80.0, 20.0);
    let pop = PopulatedRange::vertical(0.0, 600.0);
    let scroll_cfg = ScrollConfig::vertical(pop, 0.0);

    let make_pose_content = || {
        let mut content = make_content(id.0, 1, 0, ret);
        content.base_bounds = vp;
        content.base_clip = vp;
        content.painted_coverage = PaintedCoverage::proven(
            pop,
            PresentRect::new(0.0, 0.0, 400.0, 600.0),
            false,
            0,
            false,
        );
        content
    };

    let (mut instances, mut marks, mut overlay) = (Vec::new(), Vec::new(), Vec::new());

    // Frame 1: initial commit & composite at scroll_y = 0.0 -> ret.rect[1] == 100.0.
    bridge.begin_paint(&mut instances, &mut marks, &mut overlay);
    instances.push(base_a);
    instances.push(base_b);
    bridge.frame_captures.push(CapturedLayer::Eligible {
        spec: RetainedLayerSpec::new(id).with_scroll(scroll_cfg),
        content: make_pose_content(),
    });
    let f1 = bridge.commit_captures(vp, 1.0, 0.0).unwrap();
    bridge.save_base_and_composite(
        &f1,
        &mut instances,
        &mut marks,
        &mut overlay,
        false,
        core::iter::empty(),
        core::iter::empty(),
        core::iter::empty(),
    );
    assert_eq!(instances[1].rect[1], 100.0);

    // Arm the single-layer GPU pose fast path and advance scroll via GPU-only DrawPose.
    let (armed, _arm_plan) = bridge
        .plan_arm_single_layer(&f1, [400, 300], 1, 1)
        .expect("layer must arm for GPU pose");
    let _ = bridge.commit_armed_pose(armed);
    let f2 = bridge
        .send_property(
            PropertyUpdate::ScrollDelta {
                id,
                delta: Vec2::new(0.0, 60.0),
            },
            0.016,
        )
        .unwrap();
    assert_ne!(f2.frame_id, f1.frame_id);

    // GPU-only DrawPose advances `last_composited_frame_id` to `f2.frame_id` WITHOUT modifying
    // CPU `instances` (which still hold pre-scroll `rect[1] == 100.0`).
    let plan = bridge
        .try_begin_pose_frame(0.016, vp, 1.0, [400, 300], 1, 1, &mut overlay)
        .expect("pose frame must emit DrawPose");
    bridge.note_pose_submit_succeeded(plan.encoded_frame_id);
    assert_eq!(bridge.last_composited_frame_id(), Some(f2.frame_id));
    assert_eq!(instances[1].rect[1], 100.0);

    // Next unchanged commit shares the exact same base stream and `f2.frame_id`: it MUST NOT
    // skip CPU composition and restore pre-scroll pixels (`100.0`); it must composite `40.0`.
    bridge.begin_paint(&mut instances, &mut marks, &mut overlay);
    instances.clear();
    instances.push(base_a);
    instances.push(base_b);
    overlay.clear();
    bridge.frame_captures.push(CapturedLayer::Eligible {
        spec: RetainedLayerSpec::new(id).with_scroll(scroll_cfg),
        content: make_pose_content(),
    });
    let f3 = bridge.commit_captures(vp, 1.0, 0.032).unwrap();
    assert_eq!(f3.frame_id, f2.frame_id);
    bridge.save_base_and_composite(
        &f3,
        &mut instances,
        &mut marks,
        &mut overlay,
        false,
        core::iter::empty(),
        core::iter::empty(),
        core::iter::empty(),
    );
    assert_eq!(
        instances[1].rect[1], 40.0,
        "unchanged commit after GPU-only DrawPose must recomposite scrolled pose instead of restoring pre-scroll CPU instances"
    );
}

#[test]
fn post_composition_overlay_append_does_not_accumulate_across_unchanged_frames() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, rune_core::time::now());
    let id = RetainedLayerId(12);
    let base_a = rect_inst(1.0, 2.0, 10.0, 10.0);
    let base_b = rect_inst(30.0, 40.0, 10.0, 10.0);
    let ret = rect_inst(5.0, 5.0, 20.0, 20.0);
    let tooltip = rect_inst(200.0, 150.0, 60.0, 24.0);

    let (mut instances, mut marks, mut overlay) = (Vec::new(), Vec::new(), Vec::new());

    for frame_idx in 0..4 {
        bridge.begin_paint(&mut instances, &mut marks, &mut overlay);
        instances.clear();
        instances.push(base_a);
        instances.push(base_b);
        overlay.clear();
        bridge.frame_captures.push(CapturedLayer::Eligible {
            spec: RetainedLayerSpec::new(id),
            content: make_content(id.0, 1, 0, ret),
        });
        let frame = bridge
            .commit_captures(vp, 1.0, frame_idx as f64 * 0.016)
            .unwrap();
        bridge.save_base_and_composite(
            &frame,
            &mut instances,
            &mut marks,
            &mut overlay,
            false,
            core::iter::empty(),
            core::iter::empty(),
            core::iter::empty(),
        );
        assert_eq!(
            instances.len(),
            3,
            "post-composition overlays must never accumulate across unchanged frames (frame {frame_idx})"
        );
        assert_eq!(overlay.len(), 1);
        // Simulate `finish/frame.rs` appending a post-composition tooltip + overlay hit.
        instances.push(tooltip);
        overlay.push([200.0, 150.0, 260.0, 174.0]);
    }
}

#[test]
fn mix_bytes_length_framing_prevents_padding_and_zero_collisions() {
    let hash = |bytes: &[u8]| {
        let (mut a, mut b) = (0xcbf2_9ce4_8422_2325_u64, 0x517c_c1b7_2722_0a95_u64);
        crate::bridge::host_hit::mix_bytes(&mut a, &mut b, bytes);
        (a, b)
    };
    assert_ne!(hash(&[0x41]), hash(&[0x41, 0x80, 0, 0, 0, 0, 0, 0]));
    assert_ne!(hash(&[0x41]), hash(&[0x41, 0, 0, 0, 0, 0, 0, 0]));
    assert_ne!(hash(&[]), hash(&[0u8; 8]));
    assert_ne!(hash(&[0u8; 8]), hash(&[0u8; 16]));
}

#[test]
fn unsorted_composite_shifts_struct_literal_stays_sound() {
    let unsorted = CompositeShifts {
        entries: vec![
            CompositeShift { z_slot: 10, surface_slot: 0, inserted: 3 },
            CompositeShift { z_slot: 2, surface_slot: 1, inserted: 4 },
        ],
    };
    assert!(!unsorted.range_is_contiguous(0, 5));
    assert!(!unsorted.range_is_contiguous(8, 12));
    assert!(unsorted.range_is_contiguous(3, 9));
    assert_eq!(unsorted.offset_for(5), 9); // 5 + 4
    assert_eq!(unsorted.offset_for(10), 17); // 10 + 4 + 3
    assert_eq!(unsorted.surface_offset_for(0, 2), 2);
    assert_eq!(unsorted.surface_offset_for(1, 2), 6);
}

#[test]
fn drain_feedback_and_fences_into_splits_fences_reuses_scratch_and_matches_drain_feedback() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let make_snap = || {
        let layer_fences: Arc<[ResourceFence]> =
            Arc::from([ResourceFence(20), ResourceFence(10)]);
        let desc = RetainedLayerDesc::new(RetainedLayerId(1), TargetGeneration(1), vp, vp)
            .with_resource_fences(Arc::clone(&layer_fences));
        SceneSnapshot::new(
            SceneGeneration(1),
            SurfaceGeneration(1),
            DeviceGeneration(1),
            1,
            vp,
            1.0,
            vec![desc],
        )
    };

    let mut engine = PresenterEngine::new(PresenterConfig::default(), vp, 1.0, false);
    let mut reference = PresenterEngine::new(PresenterConfig::default(), vp, 1.0, false);
    let mut feedback = Vec::with_capacity(16);
    let mut fences = Vec::with_capacity(16);
    feedback.push(PresenterFeedback::SnapshotRequested {
        reason: SnapshotReason::Explicit,
    });
    fences.push(ResourceFence(999));
    let (fb_ptr, fb_cap) = (feedback.as_ptr(), feedback.capacity());
    let (fn_ptr, fn_cap) = (fences.as_ptr(), fences.capacity());

    // Idle drain clears stale caller entries without reallocating either buffer.
    engine.drain_feedback_and_fences_into(&mut feedback, &mut fences);
    assert!(feedback.is_empty());
    assert!(fences.is_empty());
    assert_eq!((feedback.as_ptr(), feedback.capacity()), (fb_ptr, fb_cap));
    assert_eq!((fences.as_ptr(), fences.capacity()), (fn_ptr, fn_cap));

    let _ = engine.apply_snapshot(make_snap(), 0.0).unwrap();
    engine.handle_channel_overflow();
    engine.shutdown();
    let _ = reference.apply_snapshot(make_snap(), 0.0).unwrap();
    reference.handle_channel_overflow();
    reference.shutdown();

    engine.drain_feedback_and_fences_into(&mut feedback, &mut fences);
    assert_eq!(
        feedback,
        vec![PresenterFeedback::SnapshotRequested {
            reason: SnapshotReason::ChannelOverflow { expected_seq: 1 },
        }]
    );
    assert_eq!(fences, vec![ResourceFence(10), ResourceFence(20)]);
    assert_eq!(feedback.as_ptr(), fb_ptr);
    assert_eq!(fences.as_ptr(), fn_ptr);

    let mut expected = feedback.clone();
    expected.push(PresenterFeedback::ResourcesReleased {
        fences: fences.clone(),
    });
    assert_eq!(reference.drain_feedback(), expected);

    // Subsequent idle drain clears both buffers while retaining their warm allocations.
    engine.drain_feedback_and_fences_into(&mut feedback, &mut fences);
    assert!(feedback.is_empty());
    assert!(fences.is_empty());
    assert_eq!(feedback.as_ptr(), fb_ptr);
    assert_eq!(fences.as_ptr(), fn_ptr);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn threaded_presenter_publish_scratch_delivers_feedback_and_fences_across_turns() {
    use crate::{ThreadedPacing, ThreadedPresenter};

    let mut scratch: Vec<u32> = Vec::with_capacity(200);
    scratch.extend(0..150);
    crate::worker::reset_publish_scratch(&mut scratch);
    assert!(scratch.is_empty());
    assert_eq!(scratch.capacity(), 64);

    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut threaded = ThreadedPresenter::spawn_with(
        PresenterConfig::default(),
        vp,
        1.0,
        ThreadedPacing::Manual,
        None,
    )
    .expect("spawn manual threaded presenter");

    let layer_fences: Arc<[ResourceFence]> = Arc::from([ResourceFence(7), ResourceFence(3)]);
    let desc = RetainedLayerDesc::new(RetainedLayerId(1), TargetGeneration(1), vp, vp)
        .with_resource_fences(Arc::clone(&layer_fences));
    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![desc],
    );
    threaded.submit_snapshot(snap, 0.0).unwrap();
    assert!(threaded.sync());
    assert!(threaded.drain_feedback().is_empty());

    threaded
        .notify_surface_changed(SurfaceGeneration(2))
        .unwrap();
    assert!(threaded.sync());
    assert_eq!(
        threaded.drain_feedback(),
        vec![PresenterFeedback::SnapshotRequested {
            reason: SnapshotReason::SurfaceChanged {
                surface_gen: SurfaceGeneration(2),
            },
        }]
    );

    threaded.shutdown();
    assert_eq!(
        threaded.drain_released_fences(),
        vec![ResourceFence(3), ResourceFence(7)]
    );
    assert!(threaded.drain_feedback().is_empty());
}

#[test]
fn stationary_spans_validation_composite_and_hit_order() {
    use crate::pose::{POSE_MAX_STATIONARY_SPANS, stationary_spans_valid};
    assert!(stationary_spans_valid(&[[0; 2]; POSE_MAX_STATIONARY_SPANS], 0, 2, 10));
    assert!(stationary_spans_valid(&[[2, 4], [4, 7], [9, 10], [0, 0]], 3, 2, 10));
    assert!(!stationary_spans_valid(&[[3, 3], [0, 0], [0, 0], [0, 0]], 1, 2, 10));
    assert!(!stationary_spans_valid(&[[2, 5], [4, 7], [0, 0], [0, 0]], 2, 2, 10));
    assert!(!stationary_spans_valid(&[[6, 8], [2, 4], [0, 0], [0, 0]], 2, 2, 10));
    assert!(!stationary_spans_valid(&[[1, 4], [0, 0], [0, 0], [0, 0]], 1, 2, 10));
    assert!(!stationary_spans_valid(&[[2, 11], [0, 0], [0, 0], [0, 0]], 1, 2, 10));
    assert!(!stationary_spans_valid(&[[2, 3], [3, 4], [4, 5], [5, 6]], 5, 2, 10));

    let vp = PresentRect::new(0.0, 0.0, 200.0, 150.0);
    let insts = vec![rect_inst(0.0, 100.0, 100.0, 20.0), rect_inst(0.0, 10.0, 100.0, 20.0)];
    let mut content = make_content(1, 0, 0, insts[0]);
    content.instances = Arc::new(insts);
    content.base_bounds = vp;
    content.base_clip = vp;
    content.stationary_span_count = 1;
    content.stationary_spans[0] = [1, 2];
    content.overlay_local_rects = vec![
        PresentRect::new(0.0, 60.0, 40.0, 10.0),
        PresentRect::new(0.0, 5.0, 40.0, 10.0),
    ];
    content.stationary_targets.count = 1;
    content.stationary_targets.overlay[0] = [1, 2];

    let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);
    let desc = RetainedLayerDesc::new(RetainedLayerId(1), TargetGeneration(1), vp, vp)
        .with_scroll(crate::types::ScrollConfig::vertical(
            crate::geom::PopulatedRange::vertical(0.0, 400.0),
            50.0,
        ))
        .with_hit_region(HitRegion::new(
            TargetId(10),
            TargetGeneration(1),
            PresentRect::new(0.0, 60.0, 100.0, 20.0),
        ))
        .with_hit_region(
            HitRegion::new(
                TargetId(11),
                TargetGeneration(1),
                PresentRect::new(0.0, 0.0, 100.0, 20.0),
            )
            .with_stationary(true),
        );
    let snap = SceneSnapshot::new(
        SceneGeneration(1),
        SurfaceGeneration(1),
        DeviceGeneration(1),
        1,
        vp,
        1.0,
        vec![desc],
    );
    let frame = presenter.apply_snapshot(snap, 0.0).unwrap();
    let contents = [content];
    let mut out = Vec::new();
    let mut shifts = CompositeShifts::default();
    composite_presented_instances(&[], None, &frame, &contents, &mut out, None, &mut shifts);
    assert_eq!(out[0].rect[1], 50.0, "scrolling instance shifts by -50");
    assert_eq!(out[1].rect[1], 10.0, "stationary instance skips scroll translation");

    let mut out_ov = Vec::new();
    splice_presented_overlay_hits(&[], &frame, &contents, &mut out_ov);
    assert_eq!(out_ov, vec![[0.0, 10.0, 40.0, 20.0], [0.0, 5.0, 40.0, 15.0]]);

    let stat_hit = frame.hit_order.iter().find(|h| h.target == TargetId(11)).expect("stat hit");
    let scroll_hit = frame.hit_order.iter().find(|h| h.target == TargetId(10)).expect("scroll hit");
    assert_eq!(stat_hit.clipped_rect.y, 0.0);
    assert_eq!(scroll_hit.clipped_rect.y, 10.0);
}

#[test]
fn stationary_spans_cursor_handles_multi_span_untranslated_and_unsorted() {
    let vp = PresentRect::new(0.0, 0.0, 200.0, 150.0);
    let base_insts: Vec<Instance> = (0..10)
        .map(|i| rect_inst(0.0, 60.0 + i as f32 * 5.0, 80.0, 4.0))
        .collect();
    let base_overlays: Vec<PresentRect> = (0..10)
        .map(|i| PresentRect::new(0.0, 60.0 + i as f32 * 5.0, 40.0, 4.0))
        .collect();
    let cases = [
        (50.0f32, 4u8, [[1, 3], [3, 4], [6, 8], [9, 10]], [[0, 0], [1, 3], [3, 3], [7, 9]]),
        (50.0, 5, [[0, 2], [2, 3], [5, 7], [8, 10]], [[0, 1], [1, 1], [4, 6], [9, 10]]),
        (0.0, 2, [[1, 4], [6, 9], [0, 0], [0, 0]], [[2, 5], [7, 8], [0, 0], [0, 0]]),
        (50.0, 2, [[6, 8], [1, 3], [0, 0], [0, 0]], [[5, 7], [2, 3], [0, 0], [0, 0]]),
        (50.0, 2, [[1, 6], [2, 4], [0, 0], [0, 0]], [[2, 6], [4, 8], [0, 0], [0, 0]]),
        (50.0, 2, [[5, 2], [2, 4], [0, 0], [0, 0]], [[4, 1], [8, 10], [0, 0], [0, 0]]),
    ];
    for (scroll_y, count, spans, ov_spans) in cases {
        let mut content = make_content(1, 0, 0, base_insts[0]);
        content.instances = Arc::new(base_insts.clone());
        content.base_bounds = vp;
        content.base_clip = vp;
        content.stationary_span_count = count;
        content.stationary_spans = spans;
        content.overlay_local_rects = base_overlays.clone();
        content.stationary_targets.count = count;
        content.stationary_targets.overlay = ov_spans;
        let mut presenter = InlinePresenter::new(PresenterConfig::default(), vp, 1.0);
        let desc = RetainedLayerDesc::new(RetainedLayerId(1), TargetGeneration(1), vp, vp)
            .with_scroll(crate::types::ScrollConfig::vertical(
                crate::geom::PopulatedRange::vertical(0.0, 400.0),
                scroll_y,
            ));
        let snap = SceneSnapshot::new(
            SceneGeneration(1),
            SurfaceGeneration(1),
            DeviceGeneration(1),
            1,
            vp,
            1.0,
            vec![desc],
        );
        let frame = presenter.apply_snapshot(snap, 0.0).unwrap();
        let contents = [content];
        let mut out = Vec::new();
        let mut shifts = CompositeShifts::default();
        composite_presented_instances(&[], None, &frame, &contents, &mut out, None, &mut shifts);
        let mut out_ov = Vec::new();
        splice_presented_overlay_hits(&[], &frame, &contents, &mut out_ov);
        assert_eq!(out.len(), 10);
        assert_eq!(out_ov.len(), 10);
        let n = (count as usize).min(spans.len());
        for i in 0..10usize {
            let u = i as u32;
            let base_y = 60.0 + i as f32 * 5.0;
            let stat_inst = spans[..n].iter().any(|&[s, e]| (s..e).contains(&u));
            let stat_ov = ov_spans[..n].iter().any(|&[s, e]| (s..e).contains(&u));
            assert_eq!(out[i].rect[1], if stat_inst { base_y } else { base_y - scroll_y });
            let oy = if stat_ov { base_y } else { base_y - scroll_y };
            assert_eq!(out_ov[i], [0.0, oy, 40.0, oy + 4.0]);
        }
    }
}
