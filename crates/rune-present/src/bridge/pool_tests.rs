//! Unit tests for `PresentBridge`'s `Arc<Vec<Instance>>` & capture-buffer recycle pools,
//! `CommittedLayerMeta::hit_regions` capacity reuse, and `rest()` cleanup.

use std::collections::HashSet;
use std::sync::Arc;

use rune_motion::{NodeId, Vec2};
use rune_paint::{Instance, KIND_RECT, NO_CLIP};

use super::{CapturedLayer, PresentBridge};
use crate::content::{RetainedLayerContent, RetainedLayerSpec, RetainedTargetBinding};
use crate::geom::PresentRect;
use crate::pose::PaintedCoverage;
use crate::types::{RetainedLayerId, TargetId};

fn rect_inst(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 0.0],
        ..bytemuck::Zeroable::zeroed()
    }
}

fn push_pooled_capture(
    bridge: &mut PresentBridge,
    layer_id: RetainedLayerId,
    frame_idx: usize,
    inst_count: usize,
    target_count: usize,
    with_marks: bool,
) {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let key = bridge.alloc_content_key();
    let mut inst_arc = bridge.take_pooled_instance_arc(inst_count);
    {
        let vec = Arc::make_mut(&mut inst_arc);
        for j in 0..inst_count {
            vec.push(rect_inst(
                (frame_idx as f32) + j as f32,
                j as f32 * 4.0,
                20.0,
                10.0,
            ));
        }
    }
    let marks = with_marks.then(|| {
        let mut mark_arc = bridge.take_pooled_mark_arc(inst_count);
        Arc::make_mut(&mut mark_arc).resize(inst_count, frame_idx as u32);
        mark_arc
    });
    let mut targets = bridge.take_pooled_targets(target_count);
    for t in 0..target_count {
        let node_id = NodeId(100 + t as u64);
        let target = TargetId(node_id.0);
        let generation = bridge.target_generation_for(target);
        targets.push(RetainedTargetBinding {
            target,
            generation,
            node_id,
            local_rect: PresentRect::new(0.0, (frame_idx + t) as f32, 80.0, 20.0),
        });
    }
    let mut wheel_targets = bridge.take_pooled_wheel_targets(2);
    wheel_targets.push((NodeId(200), PresentRect::new(0.0, 0.0, 400.0, 300.0)));
    let mut help_targets = bridge.take_pooled_help_targets(2);
    help_targets.push((
        NodeId(201),
        PresentRect::new(4.0, 4.0, 40.0, 16.0),
        0,
        None,
    ));
    let mut overlay_local_rects = bridge.take_pooled_overlay_local_rects(2);
    overlay_local_rects.push(PresentRect::new(8.0, 8.0, 32.0, 12.0));
    let mut overlay_occluders = bridge.take_pooled_overlay_occluders();
    overlay_occluders.push(PresentRect::new(0.0, 0.0, 10.0, 10.0));

    let content = RetainedLayerContent {
        key,
        layer_id,
        root_node: NodeId(layer_id.0),
        base_bounds: PresentRect::new(0.0, 0.0, 400.0, 300.0),
        base_clip: vp,
        base_scroll_offset: Vec2::ZERO,
        dpi_scale: 1.0,
        instances: inst_arc,
        marks,
        z_slot: 0,
        surface_slot: 0,
        hit_slot: 0,
        wheel_slot: 0,
        help_slot: 0,
        drop_slot: 0,
        overlay_slot: 0,
        overlay_occluders,
        occluders_overflowed: false,
        targets,
        wheel_targets,
        help_targets,
        overlay_local_rects,
        glyph_pages_mask: 0,
        painted_coverage: PaintedCoverage::default(),
        virtual_window: None,
        scroll_chrome: None,
        content_hash: (frame_idx as u64).wrapping_add(1),
    };
    bridge.frame_captures.push(CapturedLayer::Eligible {
        spec: Box::new(RetainedLayerSpec::new(layer_id)),
        content: Box::new(content),
    });
}

#[test]
fn pooled_instance_arcs_and_capture_vecs_reuse_capacity_and_clear_on_rest() {
    let epoch = rune_core::time::now();
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, epoch);
    let id = RetainedLayerId(1);

    let mut inst_ptrs = HashSet::new();
    let mut mark_ptrs = HashSet::new();
    let mut target_ptrs = HashSet::new();
    let mut scratch_hit_ptrs = HashSet::new();

    for frame in 0..12 {
        push_pooled_capture(&mut bridge, id, frame, 64, 8, true);
        let emitted = bridge.commit_captures(vp, 1.0, frame as f64 * 0.016);
        assert!(emitted.is_some());
        let live = &bridge.contents[0];
        if frame >= 2 {
            inst_ptrs.insert(live.instances.as_ptr() as usize);
            mark_ptrs.insert(live.marks.as_ref().unwrap().as_ptr() as usize);
            target_ptrs.insert(live.targets.as_ptr() as usize);
            scratch_hit_ptrs.insert(bridge.capture_pool.scratch_hit_regions.as_ptr() as usize);
            assert_eq!(
                bridge.pooled_instance_arc_count(),
                1,
                "steady-state streaming should recycle exactly one displaced instance Arc"
            );
        }
    }

    assert_eq!(
        inst_ptrs.len(),
        2,
        "steady-state frames must ping-pong across 2 pooled Arc<Vec<Instance>> buffers (got {})",
        inst_ptrs.len()
    );
    assert_eq!(
        mark_ptrs.len(),
        2,
        "steady-state frames must ping-pong across 2 pooled Arc<Vec<u32>> mark buffers"
    );
    assert_eq!(
        target_ptrs.len(),
        2,
        "steady-state frames must ping-pong across 2 pooled targets Vecs"
    );
    assert_eq!(
        scratch_hit_ptrs.len(),
        1,
        "scratch_hit_regions must reuse its Vec buffer in place across commits"
    );
    // Steady unchanged hit regions share one Arc<[HitRegion]> across snapshot & patch commits.
    push_pooled_capture(&mut bridge, id, 11, 64, 8, true);
    let _ = bridge.commit_captures(vp, 1.0, 0.25);
    let unchanged_arc = Arc::clone(&bridge.committed.get(&id).unwrap().hit_regions);
    push_pooled_capture(&mut bridge, id, 11, 64, 8, true);
    let _ = bridge.commit_captures(vp, 1.0, 0.266);
    assert!(
        Arc::ptr_eq(&unchanged_arc, &bridge.committed.get(&id).unwrap().hit_regions),
        "unchanged hit_regions must share the same Arc<[HitRegion]> without reallocating"
    );

    // An external Arc clone pins the live buffer so displacement must NOT mutate or recycle it.
    let pinned = Arc::clone(&bridge.contents[0].instances);
    let pinned_ptr = pinned.as_ptr() as usize;
    let pinned_first = pinned[0].rect;
    push_pooled_capture(&mut bridge, id, 99, 64, 8, true);
    let _ = bridge.commit_captures(vp, 1.0, 2.0);
    assert_eq!(pinned[0].rect, pinned_first, "shared Arc buffer must never be mutated");
    assert_eq!(
        bridge.pooled_instance_arc_count(),
        0,
        "shared displaced Arc (strong_count > 1) must not enter the recycle pool"
    );
    assert_ne!(bridge.contents[0].instances.as_ptr() as usize, pinned_ptr);
    drop(pinned);

    // Next commit displaces a uniquely-owned buffer back into the pool, then `rest()` clears it.
    push_pooled_capture(&mut bridge, id, 100, 64, 8, true);
    let _ = bridge.commit_captures(vp, 1.0, 2.1);
    assert_eq!(bridge.pooled_instance_arc_count(), 1);
    let bytes_before_rest = bridge.approx_heap_bytes();
    let dropped_bridge = bridge.rest(false);
    assert!(!dropped_bridge, "live retained layer keeps bridge active on soft rest");
    assert_eq!(
        bridge.pooled_instance_arc_count(),
        0,
        "rest() must clear pooled Arc<Vec<Instance>> buffers"
    );
    assert!(
        bridge.approx_heap_bytes() < bytes_before_rest,
        "rest() must release pooled heap bytes"
    );
}

#[test]
fn pool_is_bounded_and_prev_content_hits_live_contents_on_second_frame() {
    let epoch = rune_core::time::now();
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, epoch);

    // Frame 1: commit 12 distinct layers so all 12 live in `bridge.contents`.
    for i in 1..=12u64 {
        push_pooled_capture(&mut bridge, RetainedLayerId(i), i as usize, 16, 2, false);
    }
    let _ = bridge.commit_captures(vp, 1.0, 0.0);

    // Frame 2 before commit: `prev_content` must hit `bridge.contents` immediately on frame 2.
    assert!(
        bridge.prev_content(RetainedLayerId(1)).is_some(),
        "prev_content must resolve frame-1 live contents on frame 2 for zero-copy reuse"
    );

    // Frame 2: replace all 12 layers with new captures -> pool caps strictly at 2 buffers.
    for i in 1..=12u64 {
        push_pooled_capture(&mut bridge, RetainedLayerId(i), 100 + i as usize, 16, 2, false);
    }
    let _ = bridge.commit_captures(vp, 1.0, 0.016);
    assert_eq!(
        bridge.pooled_instance_arc_count(),
        2,
        "free_instance_arcs must stay bounded at MAX_POOLED_BUFFERS (2)"
    );

    // Active TrimUnused must clear the capture pool while preserving live layers.
    let bytes_before_trim = bridge.approx_heap_bytes();
    bridge.trim_unused();
    assert_eq!(bridge.pooled_instance_arc_count(), 0);
    assert_eq!(bridge.contents.len(), 12);
    assert!(bridge.approx_heap_bytes() < bytes_before_trim);

    // Unmount all layers and rest(true): bridge clears pool and returns true to drop itself.
    let _ = bridge.commit_captures(vp, 1.0, 0.032);
    let _ = bridge.commit_captures(vp, 1.0, 0.048);
    assert!(bridge.rest(true));
    assert_eq!(bridge.pooled_instance_arc_count(), 0);
}

#[test]
fn pool_enforces_byte_cap_zero_min_cap_and_rejects_oversized_buffers_for_tiny_layers() {
    let epoch = rune_core::time::now();
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, epoch);
    let big_id = RetainedLayerId(10);

    // Retire one 2,000-instance (~256 KiB) buffer into the 512 KiB pool.
    push_pooled_capture(&mut bridge, big_id, 0, 2_000, 4, false);
    let _ = bridge.commit_captures(vp, 1.0, 0.0);
    push_pooled_capture(&mut bridge, big_id, 1, 2_000, 4, false);
    let _ = bridge.commit_captures(vp, 1.0, 0.016);
    assert_eq!(bridge.pooled_instance_arc_count(), 1);

    // Exact-size `min_cap == 0` must short-circuit without consuming warm pooled capacity.
    let empty_arc = bridge.take_pooled_instance_arc(0);
    assert_eq!(empty_arc.capacity(), 0);
    assert_eq!(bridge.pooled_instance_arc_count(), 1);

    // A tiny 2-instance layer must NOT pin the retired 2,000-instance buffer.
    let tiny_arc = bridge.take_pooled_instance_arc(2);
    assert!(
        tiny_arc.capacity() <= 64,
        "tiny layer must not pin a 2,000-instance buffer (got cap={})",
        tiny_arc.capacity()
    );
    assert_eq!(
        bridge.pooled_instance_arc_count(),
        1,
        "declined large buffer stays pooled for large sibling layers"
    );

    // Retiring 6 x 2,000-instance (~1.5 MiB) layers must stay strictly within MAX_POOL_BYTES.
    for i in 1..=6u64 {
        push_pooled_capture(&mut bridge, RetainedLayerId(i), i as usize, 2_000, 1, false);
    }
    let _ = bridge.commit_captures(vp, 1.0, 0.032);
    for i in 1..=6u64 {
        push_pooled_capture(
            &mut bridge,
            RetainedLayerId(i),
            100 + i as usize,
            2_000,
            1,
            false,
        );
    }
    let _ = bridge.commit_captures(vp, 1.0, 0.048);
    assert!(
        bridge.capture_pool.approx_heap_bytes() <= super::pool::MAX_POOL_BYTES + 4096,
        "pool retained bytes ({}) must stay bounded by MAX_POOL_BYTES ({})",
        bridge.capture_pool.approx_heap_bytes(),
        super::pool::MAX_POOL_BYTES,
    );
    assert!(
        bridge.pooled_instance_arc_count() <= 2,
        "at most two buffers fit inside MAX_POOLED_BUFFERS cap (got {})",
        bridge.pooled_instance_arc_count()
    );

    // A single buffer exceeding MAX_POOL_BYTES must be dropped immediately, not pooled.
    let over_cap_instances = super::pool::MAX_POOL_BYTES / core::mem::size_of::<Instance>() + 128;
    let mut big_bridge = PresentBridge::new(vp, 1.0, true, false, epoch);
    push_pooled_capture(
        &mut big_bridge,
        RetainedLayerId(99),
        0,
        over_cap_instances,
        1,
        false,
    );
    let _ = big_bridge.commit_captures(vp, 1.0, 0.064);
    push_pooled_capture(
        &mut big_bridge,
        RetainedLayerId(99),
        1,
        over_cap_instances,
        1,
        false,
    );
    let _ = big_bridge.commit_captures(vp, 1.0, 0.080);
    assert_eq!(
        big_bridge.pooled_instance_arc_count(),
        0,
        "buffers exceeding MAX_POOL_BYTES must be released immediately"
    );
}

#[test]
fn timeline_5000_instance_buffer_recycles_without_reallocating_and_clears_on_rest() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        assert_eq!(super::pool::MAX_POOL_BYTES, 4 << 20);
        let epoch = rune_core::time::now();
        let vp = PresentRect::new(0.0, 0.0, 1200.0, 800.0);
        let mut bridge = PresentBridge::new(vp, 1.0, true, false, epoch);
        let id = RetainedLayerId(42);
        let mut inst_ptrs = HashSet::new();

        for frame in 0..10 {
            push_pooled_capture(&mut bridge, id, frame, 5_000, 8, false);
            let emitted = bridge.commit_captures(vp, 1.0, frame as f64 * 0.016);
            assert!(emitted.is_some());
            if frame >= 2 {
                inst_ptrs.insert(bridge.contents[0].instances.as_ptr() as usize);
                assert_eq!(
                    bridge.pooled_instance_arc_count(),
                    1,
                    "5,000-instance (~640 KiB) timeline buffer must recycle on native desktop",
                );
            }
        }
        assert_eq!(
            inst_ptrs.len(),
            2,
            "5,000-instance scroll frames must ping-pong across 2 warm buffers without reallocating (got {})",
            inst_ptrs.len(),
        );

        let bytes_before_rest = bridge.approx_heap_bytes();
        assert!(!bridge.rest(false));
        assert_eq!(
            bridge.pooled_instance_arc_count(),
            0,
            "rest() must release recycled 5,000-instance buffer back to 0 B",
        );
        assert_eq!(bridge.capture_pool.approx_heap_bytes(), 0);
        assert!(bridge.approx_heap_bytes() < bytes_before_rest);
    }
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!(super::pool::MAX_POOL_BYTES, 512 << 10);
}

#[test]
fn displaced_same_owner_timeline_recycles_immediately_and_heap_bytes_include_committed_and_aux() {
    let epoch = rune_core::time::now();
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, epoch);

    push_pooled_capture(&mut bridge, RetainedLayerId(1), 0, 128, 16, false);
    if let Some(CapturedLayer::Eligible { content, .. }) = bridge.frame_captures.last_mut() {
        content.painted_coverage.fixed_viewport_box = true;
    }
    let _ = bridge.commit_captures(vp, 1.0, 0.0);
    assert!(bridge.prev_contents.is_empty());

    // Switching tabs replaces owner_slot 0 with a new RetainedLayerId(2) timeline capture:
    // old tab 1 must recycle immediately instead of pinning in `prev_contents`.
    push_pooled_capture(&mut bridge, RetainedLayerId(2), 1, 128, 16, false);
    if let Some(CapturedLayer::Eligible { content, .. }) = bridge.frame_captures.last_mut() {
        content.painted_coverage.fixed_viewport_box = true;
    }
    let _ = bridge.commit_captures(vp, 1.0, 0.016);
    assert!(
        bridge.prev_contents.is_empty(),
        "displaced same-owner timeline tab must recycle instead of staging in prev_contents"
    );
    assert_eq!(bridge.pooled_instance_arc_count(), 1);

    let before_aux = bridge.approx_heap_bytes();
    bridge.base_overlay_hits.reserve(256);
    bridge.chrome_paint_spans.reserve(128);
    assert!(
        bridge.approx_heap_bytes() > before_aux,
        "approx_heap_bytes must account for base_overlay_hits and chrome_paint_spans"
    );
}

#[test]
fn commit_captures_retains_frame_captures_and_scratch_vec_capacities_across_commits() {
    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, rune_core::time::now());

    // Frame 0 (snapshot): warms frame_captures, scratch_eligible, scratch_next_order.
    push_pooled_capture(&mut bridge, RetainedLayerId(1), 0, 32, 4, false);
    push_pooled_capture(&mut bridge, RetainedLayerId(2), 0, 32, 4, false);
    let _ = bridge.commit_captures(vp, 1.0, 0.0);
    let cap_captures = bridge.frame_captures.capacity();
    let cap_eligible = bridge.capture_pool.scratch_eligible.capacity();
    let cap_order = bridge.capture_pool.scratch_next_order.capacity();
    assert!(cap_captures >= 2, "frame_captures must retain capacity via drain(..)");
    assert!(cap_eligible >= 2, "scratch_eligible must retain capacity");
    assert!(cap_order >= 2 || bridge.committed_order.capacity() >= 2);

    // Frame 1 (patch): warms scratch_live_ids and reuses existing capacities.
    push_pooled_capture(&mut bridge, RetainedLayerId(1), 1, 32, 4, false);
    push_pooled_capture(&mut bridge, RetainedLayerId(2), 1, 32, 4, false);
    let _ = bridge.commit_captures(vp, 1.0, 0.016);
    let cap_live = bridge.capture_pool.scratch_live_ids.capacity();
    assert!(cap_live >= 2, "scratch_live_ids must retain capacity");
    assert_eq!(bridge.frame_captures.capacity(), cap_captures);
    assert_eq!(bridge.capture_pool.scratch_eligible.capacity(), cap_eligible);

    // Frame 2 (steady patch): capacities remain warm with zero drops or reallocations.
    let cap_order_before = bridge.capture_pool.scratch_next_order.capacity();
    push_pooled_capture(&mut bridge, RetainedLayerId(1), 2, 32, 4, false);
    push_pooled_capture(&mut bridge, RetainedLayerId(2), 2, 32, 4, false);
    let _ = bridge.commit_captures(vp, 1.0, 0.032);
    assert_eq!(bridge.frame_captures.capacity(), cap_captures);
    assert_eq!(bridge.capture_pool.scratch_eligible.capacity(), cap_eligible);
    assert_eq!(bridge.capture_pool.scratch_live_ids.capacity(), cap_live);
    assert!(cap_order_before >= 2 && bridge.capture_pool.scratch_next_order.capacity() >= 2);

    // Full idle rest releases all pooled commit scratch back to zero.
    bridge.contents.clear();
    bridge.committed.clear();
    let _ = bridge.rest(true);
    assert_eq!(bridge.capture_pool.scratch_eligible.capacity(), 0);
    assert_eq!(bridge.capture_pool.scratch_live_ids.capacity(), 0);
    assert_eq!(bridge.capture_pool.scratch_next_order.capacity(), 0);
}

#[test]
fn replace_hit_regions_keeps_live_layer_generation_and_rejects_removed_or_recycled_targets() {
    use crate::query::{HitOutcome, HitQuery, HitRejectReason};
    use crate::types::TargetGeneration;

    let vp = PresentRect::new(0.0, 0.0, 400.0, 300.0);
    let mut bridge = PresentBridge::new(vp, 1.0, true, false, rune_core::time::now());
    let layer_id = RetainedLayerId(1);
    let root_node = NodeId(1);
    let t_keep = TargetId(10);
    let t_drop = TargetId(20);
    let t_add = TargetId(30);

    let push_layer =
        |bridge: &mut PresentBridge, targets: &[(TargetId, PresentRect)], hash: u64| {
            let mut bindings = Vec::with_capacity(targets.len());
            for &(tid, rect) in targets {
                let generation = bridge.target_generation_for(tid);
                bindings.push(RetainedTargetBinding {
                    target: tid,
                    generation,
                    node_id: NodeId(tid.0),
                    local_rect: rect,
                });
            }
            let content = RetainedLayerContent {
                layer_id,
                root_node,
                key: bridge.alloc_content_key(),
                base_bounds: vp,
                base_clip: vp,
                base_scroll_offset: Vec2::ZERO,
                dpi_scale: 1.0,
                z_slot: 0,
                surface_slot: 0,
                hit_slot: 0,
                wheel_slot: 0,
                help_slot: 0,
                drop_slot: 0,
                overlay_slot: 0,
                instances: Arc::new(Vec::new()),
                marks: None,
                targets: bindings,
                wheel_targets: Vec::new(),
                help_targets: Vec::new(),
                overlay_local_rects: Vec::new(),
                overlay_occluders: Vec::new(),
                occluders_overflowed: false,
                glyph_pages_mask: 0,
                painted_coverage: PaintedCoverage::default(),
                virtual_window: None,
                scroll_chrome: None,
                content_hash: hash,
            };
            bridge.frame_captures.push(CapturedLayer::Eligible {
                spec: Box::new(RetainedLayerSpec::new(layer_id)),
                content: Box::new(content),
            });
        };

    // Frame 1: live layer with `t_keep` and `t_drop`, confirmed on scanout.
    push_layer(
        &mut bridge,
        &[
            (t_keep, PresentRect::new(10.0, 10.0, 120.0, 24.0)),
            (t_drop, PresentRect::new(10.0, 44.0, 120.0, 24.0)),
        ],
        1,
    );
    let f1 = bridge.commit_captures(vp, 1.0, 0.010).expect("f1");
    assert!(bridge.confirm_presented(f1.frame_id, 0.010));

    // Frame 2: `t_keep` stays live, `t_drop` is removed, `t_add` is inserted.
    // Leave Frame 2 `Submitted` (unconfirmed, in flight on GPU).
    push_layer(
        &mut bridge,
        &[
            (t_keep, PresentRect::new(10.0, 10.0, 120.0, 24.0)),
            (t_add, PresentRect::new(10.0, 78.0, 120.0, 24.0)),
        ],
        2,
    );
    let f2 = bridge.commit_captures(vp, 1.0, 0.020).expect("f2");
    assert_ne!(f2.frame_id, f1.frame_id);

    // Unchanged `t_keep` must still hit against confirmed `f1` (no StaleLayerGeneration blackout).
    match bridge.hit_test_presented(&HitQuery::hover(Vec2::new(40.0, 20.0), 0.020)) {
        HitOutcome::Hit(hit) => {
            assert_eq!(hit.target, t_keep);
            assert_eq!(hit.frame_id, f1.frame_id);
        }
        other => panic!("expected Hit on unchanged live target t_keep, got {other:?}"),
    }

    // Removed `t_drop` must still be rejected as TargetRemoved against confirmed `f1`.
    assert_eq!(
        bridge.hit_test_presented(&HitQuery::hover(Vec2::new(40.0, 54.0), 0.020)),
        HitOutcome::Rejected(HitRejectReason::TargetRemoved {
            target: t_drop,
            expected: TargetGeneration(1),
        })
    );

    // Frame 3: re-adding `t_drop` allocates a strictly newer TargetGeneration so a historical
    // query targeting `f1` rejects `t_drop` with StaleTargetGeneration.
    push_layer(
        &mut bridge,
        &[
            (t_keep, PresentRect::new(10.0, 10.0, 120.0, 24.0)),
            (t_drop, PresentRect::new(10.0, 44.0, 120.0, 24.0)),
        ],
        3,
    );
    let f3 = bridge.commit_captures(vp, 1.0, 0.030).expect("f3");
    assert!(bridge.confirm_presented(f3.frame_id, 0.030));
    assert_eq!(
        bridge.hit_test_presented(&HitQuery::release(Vec2::new(40.0, 54.0), 0.012)),
        HitOutcome::Rejected(HitRejectReason::StaleTargetGeneration {
            target: t_drop,
            expected: TargetGeneration(1),
            current: TargetGeneration(2),
        })
    );
}
