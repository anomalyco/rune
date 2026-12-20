//! Unit tests for `draw::chunks` painter-order segment dispatch with compact `24 B` glyph runs,
//! mid-chunk `range` slicing, and 64-instance sub-block spatial culling.

#![forbid(unsafe_code)]

use std::ops::Range;

use bytemuck::Zeroable as _;

use super::super::chunks::{ChunkCull, CullRect, ResolvedSpatial, plan_chunk_cull};
use super::super::runs::{RunKind, RunPipeline, SpanRunPolicy, emit_span_draws};
use super::CompactGlyphRun;
use super::chunks::{ChunkDrawOp, FailedCompactFormats, for_each_chunk_draw_op};
use crate::upload::chunks::{LocalBounds, compute_chunk_bounds};
use crate::{Instance, KIND_GLYPH, KIND_RECT, NO_CLIP, SpatialNode, variant};

fn rect(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 10.0, 10.0],
        fill: [0.3, 0.5, 0.7, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn glyph(x: f32, y: f32, is_lcd: bool) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        fill: [1.0; 4],
        radii: [if is_lcd { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [4.0, 8.0, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn collect_ops(
    kinds: &[RunKind],
    span: Range<u32>,
    runs: &[CompactGlyphRun],
    pinned_ready: Option<[bool; variant::PINNED_SLOTS]>,
    cull: ChunkCull,
    block_bounds: &[LocalBounds],
    nodes: &[SpatialNode],
) -> Vec<ChunkDrawOp> {
    let mut cache: Option<(u16, ResolvedSpatial)> = None;
    let mut out = Vec::new();
    for_each_chunk_draw_op(
        kinds,
        span,
        runs,
        pinned_ready,
        false,
        false,
        SpanRunPolicy::Standard,
        cull,
        block_bounds,
        nodes,
        &mut cache,
        |op| out.push(op),
    );
    out
}

fn make_run(
    wide: Range<u32>,
    compact_start: u32,
    style_block: u32,
    is_lcd: bool,
    unfaded: bool,
) -> CompactGlyphRun {
    CompactGlyphRun {
        wide_start: wide.start,
        wide_end: wide.end,
        compact_start,
        style_block,
        page: 0,
        is_lcd,
        unfaded,
    }
}

#[test]
fn mixed_wide_and_compact_preserves_painter_order_and_packed_wide_offsets() {
    // 0..10 wide, 10..40 compact (30), 40..50 wide, 50..90 compact (40), 90..100 wide.
    let mut insts = Vec::with_capacity(100);
    for i in 0..100 {
        if (10..40).contains(&i) || (50..90).contains(&i) {
            insts.push(glyph(i as f32, 0.0, false));
        } else {
            insts.push(rect(i as f32, 0.0));
        }
    }
    let kinds: Vec<RunKind> = insts.iter().map(RunKind::of).collect();
    let runs = [
        make_run(10..40, 0, 0, false, true),
        make_run(50..90, 30, 0, false, true),
    ];

    let ops = collect_ops(&kinds, 0..100, &runs, None, ChunkCull::DrawAll, &[], &[]);
    assert_eq!(
        ops,
        vec![
            ChunkDrawOp::Wide {
                wide_range: 0..10,
                logical_run: 0..10,
                full_run: 0..10,
                pipe_slot: RunPipeline::General,
            },
            ChunkDrawOp::Compact {
                run_idx: 0,
                logical_range: 10..40,
                compact_range: 0..30,
            },
            ChunkDrawOp::Wide {
                wide_range: 10..20,
                logical_run: 40..50,
                full_run: 40..50,
                pipe_slot: RunPipeline::General,
            },
            ChunkDrawOp::Compact {
                run_idx: 1,
                logical_range: 50..90,
                compact_range: 30..70,
            },
            ChunkDrawOp::Wide {
                wide_range: 20..30,
                logical_run: 90..100,
                full_run: 90..100,
                pipe_slot: RunPipeline::General,
            },
        ]
    );
}

#[test]
fn mid_chunk_range_slicing_maps_exact_wide_and_compact_subranges() {
    let kinds = vec![RunKind::of(&rect(0.0, 0.0)); 100];
    let runs = [
        make_run(10..40, 0, 0, false, true),
        make_run(50..90, 30, 1, false, true),
    ];

    // Start mid-run 0, end mid-run 1.
    let mid = collect_ops(&kinds, 25..65, &runs, None, ChunkCull::DrawAll, &[], &[]);
    assert_eq!(
        mid,
        vec![
            ChunkDrawOp::Compact {
                run_idx: 0,
                logical_range: 25..40,
                compact_range: 15..30,
            },
            ChunkDrawOp::Wide {
                wide_range: 10..20,
                logical_run: 40..50,
                full_run: 40..50,
                pipe_slot: RunPipeline::General,
            },
            ChunkDrawOp::Compact {
                run_idx: 1,
                logical_range: 50..65,
                compact_range: 30..45,
            },
        ]
    );

    // Strictly inside run 0.
    assert_eq!(
        collect_ops(&kinds, 12..18, &runs, None, ChunkCull::DrawAll, &[], &[]),
        vec![ChunkDrawOp::Compact {
            run_idx: 0,
            logical_range: 12..18,
            compact_range: 2..8,
        }]
    );

    // Strictly between run 0 and run 1.
    assert_eq!(
        collect_ops(&kinds, 42..48, &runs, None, ChunkCull::DrawAll, &[], &[]),
        vec![ChunkDrawOp::Wide {
            wide_range: 12..18,
            logical_run: 42..48,
            full_run: 42..48,
            pipe_slot: RunPipeline::General,
        }]
    );

    // Strictly after all runs.
    assert_eq!(
        collect_ops(&kinds, 95..100, &runs, None, ChunkCull::DrawAll, &[], &[]),
        vec![ChunkDrawOp::Wide {
            wide_range: 25..30,
            logical_run: 95..100,
            full_run: 95..100,
            pipe_slot: RunPipeline::General,
        }]
    );
}

#[test]
fn sub_block_culling_intersects_compact_run_and_preserves_full_run_classification() {
    // 4 blocks of 64 instances = 256 logical instances:
    //   block 0 (0..64):   visible (y = 10)
    //   block 1 (64..128): culled  (y = 2_000)
    //   block 2 (128..192): visible (y = 20)
    //   block 3 (192..256): culled  (y = 3_000)
    // Compact run 0 covers 0..20 (in block 0, skips 20 wide instances).
    // Wide segment 20..100 crosses blocks 0 (visible) and 1 (culled): `full_run` must still reflect
    // unculled `20..100` classification!
    // Compact run 1 covers 100..220 (straddles culled block 1, visible block 2, culled block 3).
    let mut insts = Vec::with_capacity(256);
    for i in 0..256 {
        let y = match i / 64 {
            0 => 10.0,
            1 => 2_000.0,
            2 => 20.0,
            _ => 3_000.0,
        };
        if i < 20 || (100..220).contains(&i) {
            insts.push(glyph((i % 32) as f32 * 4.0, y, false).with_spatial_id(1));
        } else {
            insts.push(rect((i % 32) as f32 * 4.0, y).with_spatial_id(1));
        }
    }
    let kinds: Vec<RunKind> = insts.iter().map(RunKind::of).collect();
    let mut blocks = Vec::new();
    let bounds = compute_chunk_bounds(&insts, &mut blocks);
    assert_eq!(blocks.len(), 4);
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode {
            offset: [0.0, 0.0],
            clip: [0.0, 0.0, 500.0, 100.0],
            ..SpatialNode::IDENTITY
        },
    ];
    let cull_rect = CullRect::Rect([0.0, 0.0, 500.0, 100.0]);
    let mut cache = None;
    let plan = plan_chunk_cull(256, 256, bounds, &blocks, &nodes, cull_rect, &mut cache);
    assert!(matches!(plan, ChunkCull::Blocks { .. }));

    let runs = [
        make_run(0..20, 0, 0, false, true),
        make_run(100..220, 20, 0, false, true),
    ];
    let mut pinned = [false; variant::PINNED_SLOTS];
    pinned[variant::PINNED_SLOT_RECT_FAST] = true;
    pinned[variant::PINNED_SLOT_RECT] = true;

    let mut expected_wide_full = Vec::new();
    emit_span_draws(
        &kinds,
        20..100,
        Some(pinned),
        false,
        false,
        SpanRunPolicy::Standard,
        |r, slot| expected_wide_full.push((r, slot)),
    );
    assert_eq!(expected_wide_full.len(), 1);
    let (exp_full, exp_slot) = expected_wide_full[0].clone();
    assert_eq!(exp_full, 20..100);

    let ops = collect_ops(&kinds, 0..256, &runs, Some(pinned), plan, &blocks, &nodes);
    assert_eq!(
        ops,
        vec![
            ChunkDrawOp::Compact {
                run_idx: 0,
                logical_range: 0..20,
                compact_range: 0..20,
            },
            ChunkDrawOp::Wide {
                wide_range: 0..44,
                logical_run: 20..64,
                full_run: exp_full,
                pipe_slot: exp_slot,
            },
            ChunkDrawOp::Compact {
                run_idx: 1,
                logical_range: 128..192,
                compact_range: 48..112,
            },
        ]
    );
}

#[test]
fn adjacent_multi_block_and_lcd_runs_stay_distinct_and_skip_emits_nothing() {
    let mut insts = Vec::new();
    for i in 0..40 {
        insts.push(glyph(i as f32, 0.0, false));
    }
    for i in 40..80 {
        insts.push(glyph(i as f32, 0.0, true));
    }
    let kinds: Vec<RunKind> = insts.iter().map(RunKind::of).collect();
    let runs = [
        make_run(0..40, 0, 0, false, true),
        make_run(40..80, 40, 1, true, false),
    ];

    let ops = collect_ops(&kinds, 0..80, &runs, None, ChunkCull::DrawAll, &[], &[]);
    assert_eq!(
        ops,
        vec![
            ChunkDrawOp::Compact {
                run_idx: 0,
                logical_range: 0..40,
                compact_range: 0..40,
            },
            ChunkDrawOp::Compact {
                run_idx: 1,
                logical_range: 40..80,
                compact_range: 40..80,
            },
        ]
    );
    assert_eq!(runs[0].style_block, 0);
    assert_eq!(runs[1].style_block, 1);
    assert!(!runs[0].is_lcd && runs[0].unfaded);
    assert!(runs[1].is_lcd && !runs[1].unfaded);

    assert!(collect_ops(&kinds, 0..80, &runs, None, ChunkCull::Skip, &[], &[]).is_empty());
    assert!(collect_ops(&kinds, 10..10, &runs, None, ChunkCull::DrawAll, &[], &[]).is_empty());
}

#[test]
fn failed_compact_formats_tracks_extra_and_lcd_gray_failures_and_clears() {
    use rune_gpu::TextureFormat;

    let primary = TextureFormat::Bgra8Unorm;
    let hdr = TextureFormat::Rgba16Float;
    let rgba = TextureFormat::Rgba8Unorm;

    let mut failed = FailedCompactFormats::default();
    assert_eq!(failed.heap_bytes(), 0);
    assert!(!failed.has_extra(primary, [hdr]));
    assert!(!failed.has_lcd_gray(primary, [hdr]));

    failed.record_extra(hdr);
    failed.record_extra(hdr); // deduplicated
    assert!(failed.heap_bytes() >= std::mem::size_of::<TextureFormat>());
    assert!(failed.has_extra(primary, [hdr]));
    assert!(!failed.has_extra(primary, [rgba]));
    assert!(failed.has_extra(hdr, []));
    failed.clear_extra(hdr);
    assert!(!failed.has_extra(primary, [hdr]));

    // LCD-gray failures only block secondary (`fmt != primary`) formats.
    failed.record_lcd_gray(primary);
    assert!(!failed.has_lcd_gray(primary, [primary, hdr]));
    failed.record_lcd_gray(hdr);
    assert!(failed.has_lcd_gray(primary, [hdr]));
    assert!(!failed.has_lcd_gray(primary, [rgba]));
    failed.clear_lcd_gray(hdr);
    assert!(!failed.has_lcd_gray(primary, [hdr]));

    failed.record_extra(rgba);
    failed.record_lcd_gray(hdr);
    failed.clear_all();
    assert!(!failed.has_extra(primary, [rgba]));
    assert!(!failed.has_lcd_gray(primary, [hdr]));
}
