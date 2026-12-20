//! Unit tests for `ChunkArena` content-local bounds caching and `draw::chunks` spatial culling.

#![forbid(unsafe_code)]

use std::mem::size_of;
use std::ops::Range;

use bytemuck::Zeroable;

use super::super::runs::{RunKind, RunPipeline, SpanRunPolicy, emit_span_draws};
use super::{
    BoundsTest, ChunkCull, CullRect, ResolvedSpatial, effective_cull_rect, emit_culled_batch_runs,
    for_each_visible_span, plan_chunk_cull, resolve_spatial, test_local_rect,
};
use crate::upload::chunks::{
    CHUNK_BOUNDS_BLOCK, ChunkArena, LocalBounds, MAX_SAFE_LOCAL_COORD, SHADER_FINITE_EXP_LIMIT,
    STALE_EVICT_FRAMES, compute_chunk_bounds, shader_f32_finite,
};
use crate::{Instance, Kind, MAX_SPATIAL_NODES, NO_CLIP, SpatialNode, variant};

fn rect_inst(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, Kind::Rect.as_f32(), 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn glyph_inst(x: f32, y: f32, w: f32, h: f32, angle: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [angle, Kind::Glyph.as_f32(), 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn emit_spans_for_chunk(
    instances: &[Instance],
    nodes: &[SpatialNode],
    cull_rect: CullRect,
    span: Range<u32>,
) -> (LocalBounds, Vec<LocalBounds>, ChunkCull, Vec<Range<u32>>) {
    let mut blocks = Vec::new();
    let bounds = compute_chunk_bounds(instances, &mut blocks);
    let len = instances.len() as u32;
    let mut cache = None;
    let plan = plan_chunk_cull(len, len, bounds, &blocks, nodes, cull_rect, &mut cache);
    let mut out = Vec::new();
    match plan {
        ChunkCull::Skip => {}
        ChunkCull::DrawAll => {
            if !span.is_empty() {
                out.push(span);
            }
        }
        ChunkCull::Blocks { single, cull } => {
            for_each_visible_span(span, &blocks, single, nodes, cull, &mut cache, |r| {
                out.push(r);
            });
        }
    }
    (bounds, blocks, plan, out)
}

#[test]
fn shader_f32_finite_matches_wgsl_exponent_threshold() {
    assert!(shader_f32_finite(0.0));
    assert!(shader_f32_finite(-0.0));
    assert!(shader_f32_finite(f32::from_bits(1)));
    assert!(shader_f32_finite(f32::MIN_POSITIVE));
    assert!(NO_CLIP.iter().all(|&v| shader_f32_finite(v)));
    assert!(shader_f32_finite(f32::from_bits(SHADER_FINITE_EXP_LIMIT - 1)));
    assert!(!shader_f32_finite(f32::from_bits(SHADER_FINITE_EXP_LIMIT)));
    assert!(!shader_f32_finite(f32::from_bits(
        SHADER_FINITE_EXP_LIMIT | 0x8000_0000
    )));
    assert!(!shader_f32_finite(f32::INFINITY));
    assert!(!shader_f32_finite(f32::NEG_INFINITY));
    assert!(!shader_f32_finite(f32::NAN));
}

#[test]
fn effective_cull_rect_handles_scissor_bound_origin_and_scaling() {
    assert_eq!(
        effective_cull_rect([0.0, 0.0], [800, 600], None, None, true),
        CullRect::Rect([0.0, 0.0, 800.0, 600.0])
    );
    assert_eq!(
        effective_cull_rect(
            [12.0, -4.0],
            [800, 600],
            Some([10, 20, 100, 80]),
            Some([50, 30, 90, 40]),
            true,
        ),
        CullRect::Rect([62.0, 26.0, 122.0, 66.0])
    );
    // Disjoint scissor and bound produce an empty cull rect.
    assert_eq!(
        effective_cull_rect(
            [0.0, 0.0],
            [800, 600],
            Some([0, 0, 20, 20]),
            Some([40, 40, 20, 20]),
            true,
        ),
        CullRect::Empty
    );
    // Scissor strictly outside the viewport also yields empty.
    assert_eq!(
        effective_cull_rect([0.0, 0.0], [100, 100], Some([120, 0, 50, 50]), None, true),
        CullRect::Empty
    );
    // Unscaled == false disables culling completely (framebuffer pixels may not map 1:1).
    assert_eq!(
        effective_cull_rect(
            [5.0, 10.0],
            [400, 300],
            Some([0, 0, 10, 10]),
            Some([0, 0, 0, 0]),
            false,
        ),
        CullRect::Disabled
    );
    // Zero frame size, non-finite/huge origin, and precision-collapsed huge origin fail closed.
    assert_eq!(
        effective_cull_rect([0.0, 0.0], [0, 600], None, None, true),
        CullRect::Disabled
    );
    assert_eq!(
        effective_cull_rect([f32::NAN, 0.0], [100, 100], None, None, true),
        CullRect::Disabled
    );
    assert_eq!(
        effective_cull_rect(
            [f32::from_bits(SHADER_FINITE_EXP_LIMIT), 0.0],
            [100, 100],
            None,
            None,
            true,
        ),
        CullRect::Disabled
    );
    assert_eq!(
        effective_cull_rect([f32::from_bits(0x7000_0000), 0.0], [100, 100], None, None, true),
        CullRect::Disabled
    );
}

#[test]
fn resolve_spatial_matches_wgsl_identity_opacity_and_fail_closed_rules() {
    let cull = [0.0, 0.0, 200.0, 200.0];
    let bogus_zero = SpatialNode {
        offset: [999.0, 999.0],
        opacity: 0.0,
        ..SpatialNode::IDENTITY
    };
    let nodes = [
        bogus_zero,
        SpatialNode {
            offset: [10.0, -5.0],
            opacity: 0.0,
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            offset: [10.0, -5.0],
            opacity: f32::NAN,
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            offset: [10.0, -5.0],
            opacity: -0.25,
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            offset: [f32::NAN, 0.0],
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            offset: [0.0, f32::from_bits(SHADER_FINITE_EXP_LIMIT)],
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            clip: [0.0, 0.0, f32::from_bits(SHADER_FINITE_EXP_LIMIT), 100.0],
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            clip: [0.0, f32::INFINITY, 100.0, 100.0],
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            clip: [50.0, 50.0, 50.0, 100.0],
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            opacity: f32::INFINITY,
            offset: [4.0, 6.0],
            clip: [10.0, 20.0, 30.0, 40.0],
            ..SpatialNode::IDENTITY
        },
    ];
    let identity = ResolvedSpatial::Active {
        offset: [0.0, 0.0],
        cull,
    };
    // Slot 0, out-of-range active slots, and `sid >= 256` all map to identity.
    assert_eq!(resolve_spatial(&nodes, 0, cull), identity);
    assert_eq!(resolve_spatial(&nodes, 50, cull), identity);
    assert_eq!(
        resolve_spatial(&nodes, MAX_SPATIAL_NODES as u16, cull),
        identity
    );
    assert_eq!(resolve_spatial(&nodes, u16::MAX, cull), identity);

    // `!(opacity > 0.0)` (0, NaN, negative) yields empty; `+inf` stays active.
    assert_eq!(resolve_spatial(&nodes, 1, cull), ResolvedSpatial::Empty);
    assert_eq!(resolve_spatial(&nodes, 2, cull), ResolvedSpatial::Empty);
    assert_eq!(resolve_spatial(&nodes, 3, cull), ResolvedSpatial::Empty);
    assert_eq!(
        resolve_spatial(&nodes, 9, cull),
        ResolvedSpatial::Active {
            offset: [4.0, 6.0],
            cull: [9.0, 19.0, 31.0, 41.0],
        }
    );

    // Non-finite or exponent `>= 0x7100_0000` offset/clip fail closed; inverted clip is empty.
    assert_eq!(resolve_spatial(&nodes, 4, cull), ResolvedSpatial::Unbounded);
    assert_eq!(resolve_spatial(&nodes, 5, cull), ResolvedSpatial::Unbounded);
    assert_eq!(resolve_spatial(&nodes, 6, cull), ResolvedSpatial::Unbounded);
    assert_eq!(resolve_spatial(&nodes, 7, cull), ResolvedSpatial::Unbounded);
    assert_eq!(resolve_spatial(&nodes, 8, cull), ResolvedSpatial::Empty);
}

#[test]
fn resolve_spatial_walks_up_to_four_fade_parent_hops_and_stops() {
    let cull = [0.0, 0.0, 200.0, 200.0];
    let with_parent = |parent: u32, clip: [f32; 4], opacity: f32| SpatialNode {
        offset: [0.0, 0.0],
        opacity,
        meta: parent << 8,
        clip,
        fade: [0; 4],
    };
    // Chain: 1 -> 2 -> 3 -> 4 -> 5. Hop 5 has an empty clip and must NOT be evaluated (WGSL cap = 4).
    // Ancestor 2 has opacity 0.0; `eval_spatial` only checks `sn0.opacity`, so node 1 stays active.
    let mut nodes = vec![SpatialNode::IDENTITY; 9];
    nodes[5] = with_parent(0, [0.0, 0.0, 0.0, 0.0], 1.0);
    nodes[4] = with_parent(5, [10.0, 0.0, 190.0, 200.0], 1.0);
    nodes[3] = with_parent(4, [0.0, 20.0, 200.0, 180.0], 1.0);
    nodes[2] = with_parent(3, [0.0, 0.0, 150.0, 200.0], 0.0);
    nodes[1] = with_parent(2, [30.0, 0.0, 200.0, 160.0], 1.0);
    // Node 6 -> 4 where clips are disjoint across hops.
    nodes[6] = with_parent(4, [195.0, 0.0, 200.0, 200.0], 1.0);
    // Cycle 7 <-> 8 terminates in 4 hops without hanging.
    nodes[7] = with_parent(8, [10.0, 10.0, 100.0, 100.0], 1.0);
    nodes[8] = with_parent(7, [20.0, 20.0, 80.0, 80.0], 1.0);

    assert_eq!(
        resolve_spatial(&nodes, 1, cull),
        ResolvedSpatial::Active {
            offset: [0.0, 0.0],
            cull: [29.0, 19.0, 151.0, 161.0],
        }
    );
    // Starting from node 2 reaches hop 5 (depth 3 = node 5), which is empty.
    nodes[2].opacity = 1.0;
    assert_eq!(resolve_spatial(&nodes, 2, cull), ResolvedSpatial::Empty);
    // Disjoint clip intersection across hops returns empty.
    assert_eq!(resolve_spatial(&nodes, 6, cull), ResolvedSpatial::Empty);
    // Cycle terminates with intersected clip.
    assert_eq!(
        resolve_spatial(&nodes, 7, cull),
        ResolvedSpatial::Active {
            offset: [0.0, 0.0],
            cull: [19.0, 19.0, 81.0, 81.0],
        }
    );
    // Non-finite ancestor on hop 2 fails closed when hop 0..1 intersect `cull`.
    nodes[3].clip[0] = f32::NAN;
    assert_eq!(resolve_spatial(&nodes, 1, cull), ResolvedSpatial::Unbounded);
    // Disjoint clip on hop 0 returns empty before touching a `NaN` ancestor.
    nodes[1].clip = [180.0, 0.0, 190.0, 200.0];
    assert_eq!(
        resolve_spatial(&nodes, 1, [0.0, 0.0, 100.0, 200.0]),
        ResolvedSpatial::Empty
    );
}

#[test]
fn translated_chunk_skips_offscreen_and_draws_when_scrolled_into_view() {
    let insts = [rect_inst(10.0, 400.0, 40.0, 20.0).with_spatial_id(1)];
    let cull_rect = effective_cull_rect([0.0, 0.0], [200, 200], None, None, true);
    let mut nodes = [SpatialNode::IDENTITY; 2];

    let (bounds, blocks, plan, spans) = emit_spans_for_chunk(&insts, &nodes, cull_rect, 0..1);
    assert!(blocks.is_empty(), "chunks <= 64 skip block allocation");
    assert!(matches!(bounds, LocalBounds::Bounded { spatial_id: 1, .. }));
    assert_eq!(plan, ChunkCull::Skip);
    assert!(spans.is_empty());

    // Scroll upward by 300 px so `[400, 420]` lands at `[100, 120]`.
    nodes[1].offset = [0.0, -300.0];
    let (_, _, plan_in, spans_in) = emit_spans_for_chunk(&insts, &nodes, cull_rect, 0..1);
    assert_eq!(plan_in, ChunkCull::DrawAll);
    assert_eq!(spans_in, vec![0..1]);

    // Shift back out with a tight partial-damage bound at the top strip.
    let top_strip = effective_cull_rect([0.0, 0.0], [200, 200], None, Some([0, 0, 200, 24]), true);
    let (_, _, plan_out, spans_out) = emit_spans_for_chunk(&insts, &nodes, top_strip, 0..1);
    assert_eq!(plan_out, ChunkCull::Skip);
    assert!(spans_out.is_empty());
}

#[test]
fn mixed_spatial_id_and_ineligible_instances_fail_closed() {
    let cull_rect = CullRect::Rect([0.0, 0.0, 50.0, 50.0]);
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode {
            offset: [1000.0, 0.0],
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            offset: [2000.0, 0.0],
            ..SpatialNode::IDENTITY
        },
    ];
    // Intra-block mixed `spatial_id` fails closed even when both nodes are far offscreen.
    let mixed_small = [
        rect_inst(0.0, 0.0, 10.0, 10.0).with_spatial_id(1),
        rect_inst(0.0, 0.0, 10.0, 10.0).with_spatial_id(2),
    ];
    let (bounds, _, plan, spans) = emit_spans_for_chunk(&mixed_small, &nodes, cull_rect, 0..2);
    assert_eq!(bounds, LocalBounds::Unbounded);
    assert_eq!(plan, ChunkCull::DrawAll);
    assert_eq!(spans, vec![0..2]);

    // Inter-block mixed `spatial_id`: chunk summary is `Unbounded`, uniform blocks still cull.
    let mut mixed_blocks =
        vec![rect_inst(0.0, 0.0, 10.0, 10.0).with_spatial_id(1); CHUNK_BOUNDS_BLOCK];
    mixed_blocks.resize(
        CHUNK_BOUNDS_BLOCK * 2,
        rect_inst(-1990.0, 10.0, 10.0, 10.0).with_spatial_id(2),
    );
    let len = mixed_blocks.len() as u32;
    let (mb, bbs, mplan, mspans) = emit_spans_for_chunk(&mixed_blocks, &nodes, cull_rect, 0..len);
    assert_eq!(mb, LocalBounds::Unbounded);
    assert_eq!(bbs.len(), 2);
    assert!(matches!(mplan, ChunkCull::Blocks { single: None, .. }));
    assert_eq!(mspans, vec![CHUNK_BOUNDS_BLOCK as u32..len]);

    // Non-finite rect, non-finite clip, unknown `params[1]`, `Kind::Layer`, and negative rotated glyph.
    let mut bad_rect = rect_inst(500.0, 500.0, 10.0, 10.0);
    bad_rect.rect[0] = f32::NAN;
    let mut bad_clip = rect_inst(500.0, 500.0, 10.0, 10.0);
    bad_clip.clip[2] = f32::from_bits(SHADER_FINITE_EXP_LIMIT);
    let mut bad_kind = rect_inst(500.0, 500.0, 10.0, 10.0);
    bad_kind.params[1] = 0.25;
    let mut layer = rect_inst(500.0, 500.0, 10.0, 10.0);
    layer.params[1] = Kind::Layer.as_f32();
    let neg_rot_glyph = glyph_inst(500.0, 500.0, -8.0, 12.0, 0.5);
    for inst in [bad_rect, bad_clip, bad_kind, layer, neg_rot_glyph] {
        let (b, _, p, s) = emit_spans_for_chunk(&[inst], &nodes, cull_rect, 0..1);
        assert_eq!(b, LocalBounds::Unbounded);
        assert_eq!(p, ChunkCull::DrawAll);
        assert_eq!(s, vec![0..1]);
    }
}

#[test]
fn subblock_culling_merges_contiguous_visible_blocks_and_respects_range() {
    // 5 blocks of 64 instances = 320 instances stacked vertically at distinct y bands.
    let mut insts = Vec::with_capacity(CHUNK_BOUNDS_BLOCK * 5);
    for b in 0..5usize {
        let y = match b {
            0 => 0.0,   // culled
            1 => 200.0, // visible
            2 => 210.0, // visible (must merge with block 1)
            3 => 600.0, // culled
            _ => 220.0, // visible (separate span)
        };
        for _ in 0..CHUNK_BOUNDS_BLOCK {
            insts.push(rect_inst(10.0, y, 20.0, 10.0));
        }
    }
    let cull_rect = CullRect::Rect([0.0, 195.0, 100.0, 240.0]);
    let len = insts.len() as u32;
    let (_, blocks, plan, spans) = emit_spans_for_chunk(&insts, &[], cull_rect, 0..len);
    assert_eq!(blocks.len(), 5);
    assert!(matches!(plan, ChunkCull::Blocks { single: Some(_), .. }));
    assert_eq!(spans, vec![64..192, 256..320]);

    // Mid-block logical range slice trims cleanly without leaking out-of-range indices.
    let (_, _, _, sliced) = emit_spans_for_chunk(&insts, &[], cull_rect, 80..270);
    assert_eq!(sliced, vec![80..192, 256..270]);

    // Mismatched `chunk_len != slot_len` or truncated `block_bounds` fails closed to `DrawAll`.
    let mut cache = None;
    assert_eq!(
        plan_chunk_cull(
            len - 1,
            len,
            LocalBounds::Empty,
            &blocks,
            &[],
            cull_rect,
            &mut cache,
        ),
        ChunkCull::DrawAll
    );
    assert_eq!(
        plan_chunk_cull(
            len,
            len,
            LocalBounds::Unbounded,
            &blocks[..2],
            &[],
            cull_rect,
            &mut cache,
        ),
        ChunkCull::DrawAll
    );
}

#[test]
fn test_local_rect_distinguishes_culled_partial_contained_and_huge_cancellation() {
    let cull = [0.0, 0.0, 100.0, 100.0];
    assert_eq!(
        test_local_rect([10.0, 10.0, 50.0, 50.0], [0.0, 0.0], cull),
        BoundsTest::Contained
    );
    assert_eq!(
        test_local_rect([95.0, 10.0, 120.0, 50.0], [0.0, 0.0], cull),
        BoundsTest::Partial
    );
    assert_eq!(
        test_local_rect([105.0, 10.0, 120.0, 50.0], [0.0, 0.0], cull),
        BoundsTest::Culled
    );
    // Huge cancelling coordinates widen by the `f32` ULP margin and never falsely cull.
    assert_eq!(
        test_local_rect([1.0e20, 0.0, 1.0e20, 10.0], [-1.0e20, 0.0], cull),
        BoundsTest::Partial
    );
    // Huge non-cancelling offset stays culled.
    assert_eq!(
        test_local_rect([0.0, 0.0, 10.0, 10.0], [1.0e20, 0.0], cull),
        BoundsTest::Culled
    );
}

#[test]
fn chunk_arena_accounts_block_bounds_heap_and_resets_on_reuse_and_eviction() {
    let mut arena = ChunkArena::new(0);
    arena.advance_frame();
    assert_eq!(arena.heap_bytes(), 0);

    // Allocate slot 1 with 150 instances (3 blocks).
    assert!(arena.place_chunk(1, 150, 1).is_some_and(|(_, dirty)| dirty));
    let base_bytes = arena.heap_bytes();
    let insts = vec![rect_inst(500.0, 500.0, 10.0, 10.0); 150];
    {
        let slot = arena.slots.get_mut(&1).expect("slot 1");
        assert_eq!(slot.bounds, LocalBounds::Unbounded);
        assert!(slot.block_bounds.is_empty());
        slot.bounds = compute_chunk_bounds(&insts, &mut slot.block_bounds);
        assert_eq!(slot.block_bounds.len(), 3);
        assert!(matches!(slot.bounds, LocalBounds::Bounded { .. }));
    }
    let expected_cap = arena.slot(1).expect("slot 1").block_bounds.capacity();
    assert_eq!(
        arena.heap_bytes(),
        base_bytes + expected_cap * size_of::<LocalBounds>()
    );

    // Warm hit preserves cached bounds and `block_bounds`.
    assert!(arena.place_chunk(1, 150, 1).is_some_and(|(_, dirty)| !dirty));
    assert_eq!(arena.slot(1).expect("slot 1").block_bounds.len(), 3);

    // In-place revision reuse resets cached bounds to `Unbounded` and clears `block_bounds`
    // (retaining capacity while `len > 64`, releasing capacity back to 0 when shrunk to `<= 64`).
    assert!(arena.place_chunk(1, 100, 2).is_some_and(|(_, dirty)| dirty));
    let reused = arena.slot(1).expect("slot 1");
    assert_eq!(reused.bounds, LocalBounds::Unbounded);
    assert!(reused.block_bounds.is_empty());
    assert_eq!(reused.block_bounds.capacity(), expected_cap);

    assert!(arena.place_chunk(1, 16, 3).is_some_and(|(_, dirty)| dirty));
    let shrunk = arena.slot(1).expect("slot 1");
    assert_eq!(shrunk.bounds, LocalBounds::Unbounded);
    assert!(shrunk.block_bounds.is_empty());
    assert_eq!(shrunk.block_bounds.capacity(), 0);
    assert_eq!(arena.heap_bytes(), base_bytes);

    // Repopulate and evict after `STALE_EVICT_FRAMES` ticks -> `block_bounds` memory is freed.
    {
        let slot = arena.slots.get_mut(&1).expect("slot 1");
        slot.bounds = compute_chunk_bounds(&insts, &mut slot.block_bounds);
    }
    for _ in 0..=STALE_EVICT_FRAMES {
        arena.advance_frame();
    }
    assert_eq!(arena.evict_stale(), 1);
    assert!(arena.slot(1).is_none());
    assert_eq!(arena.heap_bytes(), base_bytes);

    // Idle eviction drops inactive chunks too.
    assert!(arena.place_chunk(2, 128, 1).is_some());
    {
        let slot = arena.slots.get_mut(&2).expect("slot 2");
        slot.bounds = compute_chunk_bounds(&insts[..128], &mut slot.block_bounds);
    }
    arena.advance_frame();
    arena.evict_unused_for_idle();
    assert_eq!(arena.slot_count(), 0);
}

#[test]
fn open_clip_edges_preserve_rect_fast_unshifted_semantics() {
    // An edge at `±1e6` is not shifted by `rect_fast.wgsl`, so an instance past `1e6` with
    // `NO_CLIP` or an open left/right edge must not be falsely clipped empty.
    let mut far_rect = rect_inst(1_500_000.0, 10.0, 20.0, 20.0).with_spatial_id(1);
    far_rect.clip = [-1.0e6, 0.0, 1.0e6, 100.0];
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode {
            offset: [-1_499_990.0, 0.0],
            ..SpatialNode::IDENTITY
        },
    ];
    let cull_rect = CullRect::Rect([0.0, 0.0, 100.0, 100.0]);
    let (b, _, plan, spans) = emit_spans_for_chunk(&[far_rect], &nodes, cull_rect, 0..1);
    assert!(matches!(b, LocalBounds::Bounded { spatial_id: 1, .. }));
    assert_eq!(plan, ChunkCull::DrawAll);
    assert_eq!(spans, vec![0..1]);

    // Inverted local clip (`|edge| < 1e6`) yields `Empty` and skips the chunk.
    let mut inv = rect_inst(10.0, 10.0, 20.0, 20.0).with_spatial_id(1);
    inv.clip = [50.0, 0.0, 50.0, 100.0];
    let (ib, _, iplan, ispans) = emit_spans_for_chunk(&[inv], &nodes, cull_rect, 0..1);
    assert_eq!(ib, LocalBounds::Empty);
    assert_eq!(iplan, ChunkCull::Skip);
    assert!(ispans.is_empty());
}

#[test]
fn large_coordinate_cancellation_fails_closed_for_rect_fast() {
    // At `2^27`, `f32` ULP is 16 px so `x + w` collapses in local space, whereas `rect_fast.wgsl`
    // translates by `offset` first (`x + offset = 0`) and rasterizes `[-1, 5]`.
    assert_eq!(134_217_728.0_f32 + 4.0_f32, 134_217_728.0_f32);
    let far_fast = rect_inst(134_217_728.0, 0.0, 4.0, 4.0).with_spatial_id(1);
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode {
            offset: [-134_217_728.0, 0.0],
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            offset: [-MAX_SAFE_LOCAL_COORD, 0.0],
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            offset: [-1.0, 0.0],
            ..SpatialNode::IDENTITY
        },
    ];
    let cull_rect = CullRect::Rect([0.0, 0.0, 32.0, 32.0]);
    let (b, _, plan, spans) = emit_spans_for_chunk(&[far_fast], &nodes, cull_rect, 0..1);
    assert_eq!(b, LocalBounds::Unbounded);
    assert_eq!(plan, ChunkCull::DrawAll);
    assert_eq!(spans, vec![0..1]);

    // Inside `MAX_SAFE_LOCAL_COORD`, a `Kind::Rect` whose `f32` `x + w` collapses with `grow = 0`
    // also fails closed rather than returning `Empty`.
    assert_eq!(MAX_SAFE_LOCAL_COORD + 0.25_f32, MAX_SAFE_LOCAL_COORD);
    let mut subpx_at_cap = rect_inst(MAX_SAFE_LOCAL_COORD, 0.0, 0.25, 4.0).with_spatial_id(2);
    subpx_at_cap.params[2] = -0.5;
    let (b2, _, p2, s2) = emit_spans_for_chunk(&[subpx_at_cap], &nodes, cull_rect, 0..1);
    assert_eq!(b2, LocalBounds::Unbounded);
    assert_eq!(p2, ChunkCull::DrawAll);
    assert_eq!(s2, vec![0..1]);

    let mut tiny_at_one = rect_inst(1.0, 0.0, 1.0e-10, 4.0).with_spatial_id(3);
    tiny_at_one.params[2] = -0.5;
    let (b3, _, p3, s3) = emit_spans_for_chunk(&[tiny_at_one], &nodes, cull_rect, 0..1);
    assert_eq!(b3, LocalBounds::Unbounded);
    assert_eq!(p3, ChunkCull::DrawAll);
    assert_eq!(s3, vec![0..1]);

    // Expanded quad crossing `MAX_SAFE_LOCAL_COORD` also fails closed.
    let edge = rect_inst(MAX_SAFE_LOCAL_COORD, 0.0, 10.0, 10.0).with_spatial_id(2);
    let (b4, _, p4, s4) = emit_spans_for_chunk(&[edge], &nodes, cull_rect, 0..1);
    assert_eq!(b4, LocalBounds::Unbounded);
    assert_eq!(p4, ChunkCull::DrawAll);
    assert_eq!(s4, vec![0..1]);
}

#[test]
fn scaled_viewport_disables_culling_for_clipped_rotated_glyph() {
    // A rotated glyph at `x = 150` misses `[70, 85]` in 1:1 space (yielding `LocalBounds::Empty`),
    // but on a half-width scaled target WGSL skips vertex clipping and rasterizes it at `x = 75`
    // inside framebuffer-space clip `[70, 85]`.
    let mut rot = glyph_inst(150.0, 10.0, 10.0, 10.0, 0.4);
    rot.clip = [70.0, 0.0, 85.0, 40.0];
    let scaled_cull =
        effective_cull_rect([0.0, 0.0], [200, 100], Some([0, 0, 10, 10]), None, false);
    assert_eq!(scaled_cull, CullRect::Disabled);
    let (bounds, _, plan, spans) = emit_spans_for_chunk(&[rot], &[], scaled_cull, 0..1);
    assert_eq!(bounds, LocalBounds::Empty);
    assert_eq!(plan, ChunkCull::DrawAll);
    assert_eq!(spans, vec![0..1]);
}

#[test]
fn subblock_culling_preserves_unculled_pipeline_classification() {
    // 64 offscreen fast rects (block 0) + 1 visible fast rect (idx 64) + 1 visible gradient (65).
    let mut insts = vec![rect_inst(0.0, -500.0, 20.0, 10.0); CHUNK_BOUNDS_BLOCK];
    insts.push(rect_inst(10.0, 20.0, 20.0, 10.0));
    let mut grad = rect_inst(10.0, 20.0, 20.0, 10.0);
    grad.params[1] = Kind::Gradient.as_f32();
    insts.push(grad);

    let mut kinds = vec![RunKind::RectFast; CHUNK_BOUNDS_BLOCK + 1];
    kinds.push(RunKind::Other);
    let len = kinds.len() as u32;

    let mut ready = [false; variant::PINNED_SLOTS];
    ready[variant::PINNED_SLOT_RECT_FAST] = true;

    let collect_raw = |span: Range<u32>| {
        let mut out = Vec::new();
        emit_span_draws(
            &kinds,
            span,
            Some(ready),
            false,
            false,
            SpanRunPolicy::Standard,
            |run, slot| out.push((run, slot)),
        );
        out
    };
    assert_eq!(
        collect_raw(0..len),
        vec![(0..65, RunPipeline::PinnedRectFast), (65..66, RunPipeline::General)]
    );
    // Re-running the heuristic directly on the shortened visible range would downgrade idx 64.
    assert_eq!(collect_raw(64..66), vec![(64..66, RunPipeline::General)]);

    let mut blocks = Vec::new();
    let bounds = compute_chunk_bounds(&insts, &mut blocks);
    let mut cache = None;
    let cull_rect = CullRect::Rect([0.0, 0.0, 100.0, 100.0]);
    let plan = plan_chunk_cull(len, len, bounds, &blocks, &[], cull_rect, &mut cache);
    assert!(matches!(plan, ChunkCull::Blocks { .. }));

    let mut culled = Vec::new();
    emit_culled_batch_runs(
        &kinds,
        0..len,
        Some(ready),
        false,
        false,
        SpanRunPolicy::Standard,
        plan,
        &blocks,
        &[],
        &mut cache,
        |sub_run, full_run, slot| culled.push((sub_run, full_run.clone(), slot)),
    );
    assert_eq!(
        culled,
        vec![
            (64..65, 0..65, RunPipeline::PinnedRectFast),
            (65..66, 65..66, RunPipeline::General),
        ]
    );

    // LCD pass: preserve `full_run` so `resolve_lcd` still observes an offscreen non-LCD glyph.
    let mut lcd_kinds = vec![RunKind::LcdGlyph; CHUNK_BOUNDS_BLOCK];
    lcd_kinds.push(RunKind::Rect);
    let mut lcd_insts = vec![glyph_inst(10.0, 20.0, 8.0, 12.0, 0.0); CHUNK_BOUNDS_BLOCK];
    lcd_insts.push(rect_inst(0.0, -500.0, 20.0, 10.0));
    let mut lcd_blocks = Vec::new();
    let lcd_bounds = compute_chunk_bounds(&lcd_insts, &mut lcd_blocks);
    let lcd_len = lcd_kinds.len() as u32;
    let lcd_plan = plan_chunk_cull(lcd_len, lcd_len, lcd_bounds, &lcd_blocks, &[], cull_rect, &mut cache);
    let mut lcd_out = Vec::new();
    emit_culled_batch_runs(
        &lcd_kinds,
        0..lcd_len,
        None,
        true,
        false,
        SpanRunPolicy::Standard,
        lcd_plan,
        &lcd_blocks,
        &[],
        &mut cache,
        |sub_run, full_run, slot| lcd_out.push((sub_run, full_run.clone(), slot)),
    );
    assert_eq!(lcd_out, vec![(0..64, 0..65, RunPipeline::Lcd)]);
}

/// Independent exact-`f64` reference oracle modeling WGSL `base_vs` / `rect_fast` / `eval_spatial`
/// directly without calling `Instance::quad_bounds` or `shader_f32_finite`.
fn oracle_instance_may_hit(inst: &Instance, nodes: &[SpatialNode], cull_rect: CullRect) -> bool {
    let finite_vs = |v: f32| (v.to_bits() & 0x7F80_0000) < 0x7100_0000;
    let cull = match cull_rect {
        CullRect::Empty => return false,
        CullRect::Disabled => return true,
        CullRect::Rect(c) => c,
    };
    let Some(kind) = inst.kind() else {
        return true;
    };
    if !inst.rect.iter().all(|&v| finite_vs(v)) || !inst.clip.iter().all(|&v| finite_vs(v)) {
        return true;
    }
    let (rx, ry, rw, rh) = (
        f64::from(inst.rect[0]),
        f64::from(inst.rect[1]),
        f64::from(inst.rect[2]),
        f64::from(inst.rect[3]),
    );
    let (mut x0, mut y0, mut x1, mut y1) = match kind {
        Kind::Rect => {
            if !finite_vs(inst.params[2]) || inst.uv[2] < 0.0 {
                return true;
            }
            let g = 1.0 + f64::from(inst.params[2]) * 2.0;
            (rx - g, ry - g, rx + rw + g, ry + rh + g)
        }
        Kind::Shadow => {
            if !finite_vs(inst.params[2]) || inst.uv[2] < 0.0 {
                return true;
            }
            let g = 1.0 + f64::from(inst.params[2]) * 3.0;
            (rx - g, ry - g, rx + rw + g, ry + rh + g)
        }
        Kind::Image => (rx - 1.0, ry - 1.0, rx + rw + 1.0, ry + rh + 1.0),
        Kind::Glyph => {
            let angle = inst.params[0];
            if angle == 0.0 {
                (rx, ry, rx + rw, ry + rh)
            } else {
                if !finite_vs(angle) || rw < 0.0 || rh < 0.0 {
                    return true;
                }
                let (s, c) = f64::from(angle).sin_cos();
                let cx = rx + rw * 0.5;
                let cy = ry + rh * 0.5;
                let hw = (c.abs() * rw + s.abs() * rh) * 0.5;
                let hh = (s.abs() * rw + c.abs() * rh) * 0.5;
                (cx - hw, cy - hh, cx + hw, cy + hh)
            }
        }
        _ => return true,
    };
    if x1 <= x0 || y1 <= y0 {
        return false;
    }
    let c = inst.clip;
    let xl0 = c[0].abs() < 1.0e6;
    let yl0 = c[1].abs() < 1.0e6;
    let xl1 = c[2].abs() < 1.0e6;
    let yl1 = c[3].abs() < 1.0e6;
    if (xl0 && xl1 && c[2] <= c[0]) || (yl0 && yl1 && c[3] <= c[1]) {
        return false;
    }
    if xl0 {
        x0 = x0.max(f64::from(c[0]) - 0.5);
    }
    if yl0 {
        y0 = y0.max(f64::from(c[1]) - 0.5);
    }
    if xl1 {
        x1 = x1.min(f64::from(c[2]) + 0.5);
    }
    if yl1 {
        y1 = y1.min(f64::from(c[3]) + 0.5);
    }
    if x1 <= x0 || y1 <= y0 {
        return false;
    }
    let raw_sid = inst.spatial_id();
    let (ox, oy, eff) = if raw_sid == 0 || usize::from(raw_sid) >= MAX_SPATIAL_NODES {
        (0.0, 0.0, cull)
    } else if let Some(&sn0) = nodes.get(usize::from(raw_sid)) {
        if sn0.opacity.is_nan() || sn0.opacity <= 0.0 {
            return false;
        }
        if !finite_vs(sn0.offset[0]) || !finite_vs(sn0.offset[1]) {
            return true;
        }
        let mut eff = cull;
        let mut cur = usize::from(raw_sid);
        for _ in 0..4 {
            let sn = nodes.get(cur).copied().unwrap_or(SpatialNode::IDENTITY);
            if !sn.clip.iter().all(|&v| finite_vs(v)) {
                return true;
            }
            if sn.clip[2] <= sn.clip[0] || sn.clip[3] <= sn.clip[1] {
                return false;
            }
            eff = [
                eff[0].max(f64::from(sn.clip[0]) - 0.5),
                eff[1].max(f64::from(sn.clip[1]) - 0.5),
                eff[2].min(f64::from(sn.clip[2]) + 0.5),
                eff[3].min(f64::from(sn.clip[3]) + 0.5),
            ];
            if !(eff[2] > eff[0] && eff[3] > eff[1]) {
                return false;
            }
            let parent = ((sn.meta >> 8) & 0xFF) as usize;
            if parent == 0 {
                break;
            }
            cur = parent;
        }
        (f64::from(sn0.offset[0]), f64::from(sn0.offset[1]), eff)
    } else {
        (0.0, 0.0, cull)
    };
    x1 + ox > eff[0] && x0 + ox < eff[2] && y1 + oy > eff[1] && y0 + oy < eff[3]
}

#[test]
fn chunk_and_block_culling_never_drops_oracle_visible_instances() {
    let mut seed = 0x5EED_CAFE_1234_5678u64;
    let mut next_u32 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 16) as u32
    };
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode {
            offset: [12.5, -180.25],
            clip: [10.0, 10.0, 300.0, 220.0],
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            offset: [-40.0, 60.0],
            meta: 1 << 8,
            clip: [0.0, 0.0, 180.0, 150.0],
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            opacity: 0.0,
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            offset: [f32::NAN, 0.0],
            ..SpatialNode::IDENTITY
        },
        SpatialNode {
            clip: [0.0, 0.0, f32::from_bits(SHADER_FINITE_EXP_LIMIT), 100.0],
            ..SpatialNode::IDENTITY
        },
    ];
    let cull_rects = [
        CullRect::Empty,
        CullRect::Disabled,
        effective_cull_rect([0.0, 0.0], [320, 240], None, Some([20, 20, 120, 80]), true),
        effective_cull_rect([16.0, -8.0], [320, 240], Some([0, 0, 160, 120]), None, true),
    ];
    let sids = [0u16, 1, 2, 3, 4, 5, 19, MAX_SPATIAL_NODES as u16];
    for len in [1usize, 17, 64, 65, 130, 260] {
        for mix in [false, true] {
            let chunk_sid = sids[(next_u32() as usize) % sids.len()];
            let mut insts = Vec::with_capacity(len);
            for i in 0..len {
                let sid = if mix {
                    sids[(next_u32() as usize) % sids.len()]
                } else {
                    chunk_sid
                };
                let x = ((next_u32() % 800) as f32) - 200.0;
                let y = ((next_u32() % 800) as f32) - 200.0;
                let w = ((next_u32() % 60) as f32) + 1.0;
                let h = ((next_u32() % 60) as f32) + 1.0;
                let mut inst = match next_u32() % 4 {
                    0 => rect_inst(x, y, w, h),
                    1 => glyph_inst(x, y, w, h, 0.35),
                    2 => {
                        let mut s = rect_inst(x, y, w, h);
                        s.params = [0.0, Kind::Shadow.as_f32(), 4.0, 1.0];
                        s
                    }
                    _ => {
                        let mut g = rect_inst(x, y, w, h);
                        g.params[1] = Kind::Image.as_f32();
                        g
                    }
                };
                if next_u32() % 9 == 0 {
                    inst.clip = [x + 2.0, y + 2.0, x + w * 0.5, y + h * 0.5];
                } else if next_u32() % 29 == 0 {
                    inst.clip = [x, y, x, y];
                }
                if mix && i == len / 2 {
                    inst.rect[1] = f32::INFINITY;
                }
                insts.push(inst.with_spatial_id(sid));
            }
            let lo = (next_u32() as usize % len) as u32;
            let hi = lo + ((next_u32() as usize % (len - lo as usize)) as u32) + 1;
            for &cull_rect in &cull_rects {
                let (_, _, _, spans) = emit_spans_for_chunk(&insts, &nodes, cull_rect, lo..hi);
                for win in spans.windows(2) {
                    assert!(win[0].start < win[0].end);
                    assert!(win[0].end < win[1].start, "adjacent spans must merge");
                }
                if let Some(last) = spans.last() {
                    assert!(last.start < last.end);
                    assert!(spans[0].start >= lo && last.end <= hi);
                }
                for idx in lo..hi {
                    if oracle_instance_may_hit(&insts[idx as usize], &nodes, cull_rect) {
                        assert!(
                            spans.iter().any(|r| r.contains(&idx)),
                            "dropped visible instance {idx} (len={len}, mix={mix}, cull={cull_rect:?})"
                        );
                    }
                }
            }
        }
    }
}
