//! Unit tests for `ChunkArena` compact `24 B` glyph sub-allocation, VRAM break-even gating,
//! multi-block style packing, heap accounting, reuse/eviction reset, and hit invalidation.

#![forbid(unsafe_code)]

use std::mem::size_of;

use bytemuck::Zeroable as _;

use super::super::{
    ChunkArena, ChunkSlot, DrawChunkRef, MIN_CHUNK_CAP, STALE_EVICT_FRAMES, bucket_capacity,
};
use super::{
    COMPACT_FLAG_HAS_CANDIDATE, COMPACT_FLAG_HAS_LCD_CANDIDATE, COMPACT_FLAG_PACKED_LCD,
    COMPACT_FLAG_PACKED_READY, COMPACT_GLYPH_MIN_COMPACT_CAP, ChunkCompactArena, ChunkCompactSlot,
    MIN_CHUNK_COMPACT_GLYPHS, MIXED_SPATIAL_ID, PendingCompactScratch, RangePool,
    aligned_style_block_stride, compact_saves_vram, style_range_fits_u32_offset,
    uniform_run_spatial_id,
};
use crate::draw::classify::{COMPACT_GLYPH_BYTES, COMPACT_STYLE_ENTRY_BYTES, WIDE_INSTANCE_BYTES};
use crate::draw::compact_glyph::chunks::resolve_chunk_compact_unfaded;
use crate::draw::compact_glyph::{
    COMPACT_STYLE_BLOCK_BYTES, CompactGlyphInstance, CompactGlyphPlan, CompactGlyphRun,
    MIN_COMPACT_GLYPH_RUN,
};
use crate::upload::chunks::layout::should_rebucket_wide_shrink;
use crate::upload::{SpatialUploadState, Uploads};
use crate::{Instance, KIND_GLYPH, KIND_RECT, NO_CLIP, SpatialNode};

fn rect(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.2, 0.4, 0.6, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn gray_glyph(x: f32, y: f32, page: u32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        fill,
        params: [0.0, KIND_GLYPH, page as f32, 1.0],
        uv: [16.0, 24.0, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn lcd_glyph(x: f32, y: f32, fill: [f32; 4]) -> Instance {
    Instance {
        radii: [1.0, 0.0, 0.0, 0.0],
        ..gray_glyph(x, y, 0, fill)
    }
}

#[test]
fn vram_gate_and_aligned_style_block_stride_math() {
    assert_eq!(WIDE_INSTANCE_BYTES, 128);
    assert_eq!(COMPACT_GLYPH_BYTES, 24);
    assert_eq!(COMPACT_STYLE_ENTRY_BYTES, 64);
    assert_eq!(COMPACT_STYLE_BLOCK_BYTES, 4_096);
    assert_eq!(MIN_CHUNK_COMPACT_GLYPHS, 40);

    // Alignment rounds 4 KiB style block up to `min_uniform_buffer_offset_alignment`.
    assert_eq!(aligned_style_block_stride(0), 4_096);
    assert_eq!(aligned_style_block_stride(4), 4_096);
    assert_eq!(aligned_style_block_stride(256), 4_096);
    assert_eq!(aligned_style_block_stride(4_096), 4_096);
    assert_eq!(aligned_style_block_stride(8_192), 8_192);
    assert_eq!(aligned_style_block_stride(16_384), 16_384);

    // 1 block @ 4 KiB: 39 * 104 = 4,056 <= 4,096 (reject), 40 * 104 = 4,160 > 4,096 (accept).
    assert!(!compact_saves_vram(0, 1, 4_096));
    assert!(!compact_saves_vram(40, 0, 4_096));
    assert!(!compact_saves_vram(40, 1, 0));
    assert!(!compact_saves_vram(39, 1, 4_096));
    assert!(compact_saves_vram(40, 1, 4_096));

    // 2 blocks @ 4 KiB (8,192 B): 78 * 104 = 8,112 <= 8,192 (reject), 79 * 104 = 8,216 > 8,192.
    assert!(!compact_saves_vram(78, 2, 4_096));
    assert!(compact_saves_vram(79, 2, 4_096));

    // 1 block @ 8 KiB alignment (WebGPU/custom high-alignment floor): break-even at 79 glyphs.
    assert!(!compact_saves_vram(78, 1, 8_192));
    assert!(compact_saves_vram(79, 1, 8_192));

    // Dynamic offset `u32` overflow guard.
    assert!(style_range_fits_u32_offset(0, 1, 4_096));
    let max_blocks = (u64::from(u32::MAX) / 4_096) as u32;
    assert!(style_range_fits_u32_offset(0, max_blocks, 4_096));
    assert!(!style_range_fits_u32_offset(0, max_blocks + 1, 4_096));
    assert!(!style_range_fits_u32_offset(u32::MAX, 1, 4_096));
}

#[test]
fn range_pool_alloc_coalesce_tail_trim_and_compaction_threshold() {
    let mut pool = RangePool::default();
    assert!(pool.is_empty());
    assert_eq!(pool.heap_bytes(), 0);

    let a = pool.alloc(16).expect("a");
    let b = pool.alloc(32).expect("b");
    let c = pool.alloc(16).expect("c");
    assert_eq!((a, b, c), (0, 16, 48));
    assert_eq!(pool.total_cap, 64);

    // Best-fit prefers exact 16-slot hole over 32-slot hole.
    pool.free(b, 32);
    pool.free(a, 16); // coalesces with b -> (0, 48)
    assert_eq!(pool.free, vec![(0, 48)]);
    pool.free(c, 16); // tail trim collapses back to 0
    assert!(pool.is_empty());
    assert_eq!(pool.free_len, 0);

    // Fragmentation compaction respects threshold and `outstanding_encoders`.
    let big = pool.alloc(COMPACT_GLYPH_MIN_COMPACT_CAP + 64).expect("big");
    let _sentinel = pool.alloc(16).expect("sentinel");
    assert!(!pool.should_compact(0, COMPACT_GLYPH_MIN_COMPACT_CAP));
    pool.free(big, COMPACT_GLYPH_MIN_COMPACT_CAP + 64);
    assert!(!pool.should_compact(1, COMPACT_GLYPH_MIN_COMPACT_CAP));
    assert!(pool.should_compact(0, COMPACT_GLYPH_MIN_COMPACT_CAP));
}

#[test]
fn pending_scratch_packs_mixed_wide_and_compact_reducing_wide_bytes() {
    let mut insts = Vec::new();
    // 0..2: leading rects (wide)
    insts.push(rect(0.0, 0.0, 100.0, 20.0));
    insts.push(rect(0.0, 20.0, 100.0, 20.0));
    // 2..5: short glyph run on a different atlas page (< MIN_COMPACT_GLYPH_RUN, stays wide)
    for i in 0..3 {
        insts.push(gray_glyph(i as f32 * 8.0, 0.0, 1, [1.0; 4]));
    }
    assert!(3 < MIN_COMPACT_GLYPH_RUN);
    // 5..45: 40 gray glyphs (compact run 0)
    for i in 0..40 {
        insts.push(gray_glyph(i as f32 * 8.0, 10.0, 0, [1.0, 0.9, 0.8, 1.0]));
    }
    // 45..47: separator rects (wide)
    insts.push(rect(0.0, 40.0, 100.0, 20.0));
    insts.push(rect(0.0, 60.0, 100.0, 20.0));
    // 47..71: 24 gray glyphs (compact run 1, same style)
    for i in 0..24 {
        insts.push(gray_glyph(i as f32 * 8.0, 50.0, 0, [1.0, 0.9, 0.8, 1.0]));
    }
    // 71..74: trailing rects (wide)
    insts.push(rect(0.0, 80.0, 100.0, 10.0));
    insts.push(rect(0.0, 90.0, 100.0, 10.0));
    insts.push(rect(0.0, 100.0, 100.0, 10.0));
    assert_eq!(insts.len(), 74);

    let mut plan = CompactGlyphPlan::default();
    let mut scratch = PendingCompactScratch::default();
    let (packed, flags) = scratch.try_pack_chunk(&mut plan, &insts, false, 4_096);
    let (entry_idx, glyph_len, style_blocks, has_lcd) = packed.expect("mixed chunk compacted");
    assert_eq!(entry_idx, 0);
    assert_eq!(glyph_len, 64);
    assert_eq!(style_blocks, 1);
    assert!(!has_lcd);
    assert_ne!(flags & COMPACT_FLAG_HAS_CANDIDATE, 0);
    assert_ne!(flags & COMPACT_FLAG_PACKED_READY, 0);
    assert_eq!(flags & COMPACT_FLAG_HAS_LCD_CANDIDATE, 0);
    assert!(plan.is_empty(), "scratch clears reusable plan after packing");

    let entry = &scratch.entries[0];
    let runs = &scratch.runs[entry.runs.clone()];
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].wide_range(), 5..45);
    assert_eq!(runs[0].compact_start, 0);
    assert_eq!(runs[1].wide_range(), 47..71);
    assert_eq!(runs[1].compact_start, 40);

    // Wide count drops from 74 -> 10 (64 glyphs moved to 24 B compact buffer).
    let wide_len = (insts.len() as u64) - u64::from(glyph_len);
    assert_eq!(wide_len, 10);
    let before_bytes = (insts.len() as u64) * WIDE_INSTANCE_BYTES;
    let after_upload_bytes = wide_len * WIDE_INSTANCE_BYTES
        + u64::from(glyph_len) * COMPACT_GLYPH_BYTES
        + (scratch.styles[entry.styles.clone()].len() as u64) * COMPACT_STYLE_ENTRY_BYTES;
    let after_vram_bytes = wide_len * WIDE_INSTANCE_BYTES
        + u64::from(glyph_len) * COMPACT_GLYPH_BYTES
        + u64::from(style_blocks) * COMPACT_STYLE_BLOCK_BYTES;
    assert_eq!(before_bytes, 9_472);
    assert_eq!(after_upload_bytes, 1_280 + 1_536 + 64);
    assert_eq!(after_vram_bytes, 1_280 + 1_536 + 4_096);
    assert!(after_vram_bytes < before_bytes);

    // Below-threshold chunk (39 glyphs) stays wide so it never adds a 4 KiB style block.
    let small: Vec<Instance> = (0..39)
        .map(|i| gray_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4]))
        .collect();
    let (small_packed, small_flags) = scratch.try_pack_chunk(&mut plan, &small, false, 4_096);
    assert!(small_packed.is_none());
    assert_ne!(small_flags & COMPACT_FLAG_PACKED_READY, 0);
    assert_eq!(small_flags & COMPACT_FLAG_HAS_CANDIDATE, 0);
}

#[test]
fn pending_scratch_splits_multi_block_styles_and_enforces_vram_gate() {
    let mut plan = CompactGlyphPlan::default();
    let mut scratch = PendingCompactScratch::default();

    // 72 glyphs with 65 unique styles spill into 2 style blocks (8,192 B > 72 * 104 = 7,488 B).
    let too_many_styles: Vec<Instance> = (0..72)
        .map(|i| gray_glyph(i as f32 * 8.0, 0.0, 0, [i.min(64) as f32 / 65.0, 0.5, 0.5, 1.0]))
        .collect();
    assert!(
        scratch
            .try_pack_chunk(&mut plan, &too_many_styles, false, 4_096)
            .0
            .is_none(),
        "must reject 2-block chunk when style blocks outweigh 104 B/glyph savings"
    );

    // 100 glyphs with 65 unique styles (2 blocks = 8,192 B < 100 * 104 = 10,400 B) pack cleanly.
    let multi: Vec<Instance> = (0..100)
        .map(|i| gray_glyph(i as f32 * 8.0, 0.0, 0, [i.min(64) as f32 / 65.0, 0.5, 0.5, 1.0]))
        .collect();
    let (packed, _) = scratch.try_pack_chunk(&mut plan, &multi, false, 4_096);
    let (idx, glyph_len, style_blocks, _) = packed.expect("100 glyphs / 2 blocks accepted");
    assert_eq!(glyph_len, 100);
    assert_eq!(style_blocks, 2);
    let entry = &scratch.entries[idx as usize];
    let runs = &scratch.runs[entry.runs.clone()];
    assert!(runs.iter().any(|r| r.style_block == 0));
    assert!(runs.iter().any(|r| r.style_block == 1));
    assert_eq!(entry.styles.len(), 65);

    // Under an 8 KiB dynamic uniform alignment stride, 2 blocks cost 16,384 B > 10,400 B -> reject.
    assert!(
        scratch
            .try_pack_chunk(&mut plan, &multi, false, aligned_style_block_stride(8_192))
            .0
            .is_none()
    );
}

#[test]
fn pending_scratch_tracks_lcd_fade_and_spatial_ids() {
    let mut plan = CompactGlyphPlan::default();
    let mut scratch = PendingCompactScratch::default();

    let lcd_chunk: Vec<Instance> = (0..48)
        .map(|i| {
            let mut g = lcd_glyph(i as f32 * 8.0, 0.0, [1.0; 4]).with_spatial_id(3);
            if i == 10 {
                g.fade = [0x4000, 0, 0, 0];
            }
            g
        })
        .collect();

    // With LCD disallowed, chunk stays wide and retains HAS_LCD_CANDIDATE without PACKED_LCD.
    let (no_lcd, flags_no_lcd) = scratch.try_pack_chunk(&mut plan, &lcd_chunk, false, 4_096);
    assert!(no_lcd.is_none());
    assert_ne!(flags_no_lcd & COMPACT_FLAG_HAS_CANDIDATE, 0);
    assert_ne!(flags_no_lcd & COMPACT_FLAG_HAS_LCD_CANDIDATE, 0);
    assert_ne!(flags_no_lcd & COMPACT_FLAG_PACKED_READY, 0);
    assert_eq!(flags_no_lcd & COMPACT_FLAG_PACKED_LCD, 0);

    // With LCD allowed, chunk packs as one faded LCD run sharing normalized spatial_id 3.
    let (with_lcd, flags_lcd) = scratch.try_pack_chunk(&mut plan, &lcd_chunk, true, 4_096);
    let (idx, glyph_len, style_blocks, has_lcd) = with_lcd.expect("LCD chunk packed");
    assert_eq!((glyph_len, style_blocks, has_lcd), (48, 1, true));
    assert_ne!(flags_lcd & COMPACT_FLAG_PACKED_LCD, 0);
    let entry = &scratch.entries[idx as usize];
    assert!(entry.has_lcd);
    let run = scratch.runs[entry.runs.start];
    assert!(run.is_lcd);
    assert!(!run.unfaded);
    assert_eq!(scratch.run_spatial_ids[entry.runs.start], 3);

    // Out-of-range spatial_id (>= 256) normalizes to 0; mixed slots collapse to MIXED_SPATIAL_ID.
    let g_sid = |sid: u16| CompactGlyphInstance {
        style_index: u32::from(sid) << 8,
        ..CompactGlyphInstance::default()
    };
    assert_eq!(uniform_run_spatial_id(&[g_sid(0), g_sid(300)]), 0);
    assert_eq!(uniform_run_spatial_id(&[g_sid(5), g_sid(5)]), 5);
    assert_eq!(
        uniform_run_spatial_id(&[g_sid(1), g_sid(2)]),
        MIXED_SPATIAL_ID
    );
}

#[test]
fn resolve_chunk_compact_unfaded_handles_spatial_fade_opacity_and_mixed() {
    let mut uploads = Uploads::default();
    let mut sp = SpatialUploadState::new();
    let plain = SpatialNode {
        offset: [4.0, -8.0],
        ..SpatialNode::IDENTITY
    };
    let faded = SpatialNode {
        fade: [0x4000, 0, 0, 0],
        ..SpatialNode::IDENTITY
    };
    let translucent = SpatialNode {
        opacity: 0.5,
        ..SpatialNode::IDENTITY
    };
    let _ = sp.update(&[SpatialNode::IDENTITY, plain, faded, translucent]);
    uploads.spatial = Some(Box::new(sp));
    assert!(uploads.spatial_fast_path_blocks().1);

    // Faded glyph run itself never uses the unfaded pipeline.
    assert!(!resolve_chunk_compact_unfaded(false, false, 0, &uploads));
    assert!(!resolve_chunk_compact_unfaded(false, true, 1, &uploads));
    // When no spatial slot blocks unfaded, even mixed-slot runs stay unfaded.
    assert!(resolve_chunk_compact_unfaded(true, false, MIXED_SPATIAL_ID, &uploads));
    // With an unsafe spatial slot active, safe slots stay unfaded while unsafe/mixed downgrade.
    assert!(resolve_chunk_compact_unfaded(true, true, 0, &uploads));
    assert!(resolve_chunk_compact_unfaded(true, true, 1, &uploads));
    assert!(!resolve_chunk_compact_unfaded(true, true, 2, &uploads));
    assert!(!resolve_chunk_compact_unfaded(true, true, 3, &uploads));
    assert!(!resolve_chunk_compact_unfaded(true, true, MIXED_SPATIAL_ID, &uploads));
}

#[test]
fn chunk_arena_compact_heap_reuse_eviction_and_hit_invalidation() {
    let mut arena = ChunkArena::new(0);
    arena.advance_frame();
    assert_eq!(arena.heap_bytes(), 0);
    assert!(!arena.has_any_compact());
    assert_eq!(arena.compact_gpu_generation(), 0);

    // Place chunk 1 (wide cap 128) and chunk 2 (wide cap 16, stays wide-only).
    assert!(arena.place_chunk(1, 100, 1).is_some_and(|(_, d)| d));
    assert!(arena.place_chunk(2, 8, 1).is_some_and(|(_, d)| d));
    let base_heap = arena.heap_bytes();

    // Attach compact allocation to chunk 1.
    let mut ca = Box::new(ChunkCompactArena::new(7));
    let goff = ca.glyphs.alloc(bucket_capacity(80)).expect("glyphs");
    let soff = ca.styles.alloc(1).expect("styles");
    let mut cslot = Box::new(ChunkCompactSlot::new(goff, 80, bucket_capacity(80), soff, 1, true));
    cslot.runs.push(CompactGlyphRun {
        wide_start: 10,
        wide_end: 90,
        compact_start: 0,
        style_block: 0,
        page: 0,
        is_lcd: true,
        unfaded: true,
    });
    cslot.run_spatial_ids.push(1);
    let expected_cslot_heap = size_of::<ChunkCompactSlot>() + cslot.heap_bytes();
    let expected_ca_heap = size_of::<ChunkCompactArena>() + ca.heap_bytes();
    arena.compact = Some(ca);
    {
        let s1 = arena.slots.get_mut(&1).expect("slot 1");
        s1.compact = Some(cslot);
        s1.compact_flags = COMPACT_FLAG_HAS_CANDIDATE
            | COMPACT_FLAG_HAS_LCD_CANDIDATE
            | COMPACT_FLAG_PACKED_READY
            | COMPACT_FLAG_PACKED_LCD;
        assert_eq!(s1.wide_len(), 20);
        assert_eq!(s1.compact_glyph_len(), 80);
        assert_eq!(s1.compact_style_blocks(), 1);
        assert!(s1.has_compact_lcd());
    }
    assert!(arena.has_any_compact());
    assert_eq!(arena.compact_gpu_generation(), 7);
    assert_eq!(arena.heap_bytes(), base_heap + expected_ca_heap + expected_cslot_heap);

    // Hit matching reacts to compact_ready and allow_lcd transitions accurately.
    let dummy100 = vec![rect(0.0, 0.0, 4.0, 4.0); 100];
    let dummy8 = vec![rect(0.0, 0.0, 4.0, 4.0); 8];
    let r1 = DrawChunkRef { chunk_id: 1, revision: 1, spatial_id: 1, instances: &dummy100 };
    let r2 = DrawChunkRef { chunk_id: 2, revision: 1, spatial_id: 0, instances: &dummy8 };
    assert!(arena.is_hit_for_compact(&r1, true, true));
    assert!(!arena.is_hit_for_compact(&r1, true, false), "LCD chunk must unpack when LCD off");
    assert!(!arena.is_hit_for_compact(&r1, false, false), "compact chunk must unpack when unready");
    assert!(arena.is_hit_for_compact(&r2, false, false));
    assert!(arena.is_hit_for_compact(&r2, true, true));

    // Warm hit preserves compact state; in-place reuse clears it and frees empty compact arena.
    assert_eq!(arena.place_chunk(1, 100, 1).map(|x| x.1), Some(false));
    assert!(arena.slot(1).expect("s1").compact.is_some());
    assert_eq!(arena.place_chunk(1, 50, 2).map(|x| x.1), Some(true));
    assert!(arena.slot(1).expect("s1").compact.is_none());
    assert_eq!(arena.slot(1).expect("s1").compact_flags, 0);
    assert!(!arena.has_any_compact());
    assert_eq!(arena.heap_bytes(), base_heap);

    // Unready slot with HAS_CANDIDATE misses once compact_ready flips true, then stays hit when
    // already evaluated as non-saving (`PACKED_READY` without `HAS_CANDIDATE`).
    let dummy50 = vec![rect(0.0, 0.0, 4.0, 4.0); 50];
    let r1_v2 = DrawChunkRef { chunk_id: 1, revision: 2, spatial_id: 0, instances: &dummy50 };
    arena.slots.get_mut(&1).expect("s1").compact_flags = COMPACT_FLAG_HAS_CANDIDATE;
    assert!(arena.is_hit_for_compact(&r1_v2, false, false));
    assert!(!arena.is_hit_for_compact(&r1_v2, true, false));
    arena.slots.get_mut(&1).expect("s1").compact_flags = COMPACT_FLAG_PACKED_READY;
    assert!(arena.is_hit_for_compact(&r1_v2, true, false));

    // `invalidate_compact_slots` clears only compacted slots' epochs while leaving wide-only warm.
    let mut ca2 = Box::new(ChunkCompactArena::new(9));
    let goff2 = ca2.glyphs.alloc(64).expect("g2");
    let soff2 = ca2.styles.alloc(1).expect("s2");
    arena.compact = Some(ca2);
    arena.slots.get_mut(&1).expect("s1").compact =
        Some(Box::new(ChunkCompactSlot::new(goff2, 48, 64, soff2, 1, false)));
    arena.invalidate_compact_slots(10);
    assert_eq!(arena.compact_gpu_generation(), 10);
    assert!(arena.slot(1).expect("s1").compact.is_none());
    assert_eq!(arena.slot(1).expect("s1").epoch, 0);
    assert_eq!(arena.slot(2).expect("s2").epoch, arena.epoch());

    // `evict_stale` frees compact ranges and drops empty `ChunkCompactArena`.
    let ca3 = arena.compact.as_deref_mut().expect("ca3");
    let goff3 = ca3.glyphs.alloc(64).expect("g3");
    let soff3 = ca3.styles.alloc(1).expect("s3");
    arena.slots.get_mut(&1).expect("s1").compact =
        Some(Box::new(ChunkCompactSlot::new(goff3, 48, 64, soff3, 1, false)));
    for _ in 0..=STALE_EVICT_FRAMES {
        arena.advance_frame();
        assert_eq!(arena.place_chunk(2, 8, 1).map(|x| x.1), Some(false));
    }
    assert_eq!(arena.evict_stale(), 1);
    assert!(arena.slot(1).is_none());
    assert!(!arena.has_any_compact());
    assert!(arena.compact.is_none());
    assert_eq!(arena.heap_bytes(), base_heap + arena.wide.heap_bytes());
}

#[test]
fn chunk_arena_all_compact_slot_is_active_with_zero_wide_buffer() {
    let mut arena = ChunkArena::new(0);
    arena.advance_frame();
    let mut ca = Box::new(ChunkCompactArena::new(1));
    let goff = ca.glyphs.alloc(64).expect("g");
    let soff = ca.styles.alloc(1).expect("s");
    arena.compact = Some(ca);
    let mut slot = ChunkSlot::empty(0, 64, 0, 1, 1, 1);
    slot.compact = Some(Box::new(ChunkCompactSlot::new(goff, 64, 64, soff, 1, false)));
    assert_eq!(slot.wide_len(), 0);
    arena.slots.insert(42, slot);
    arena.active = true;
    assert!(arena.is_active());
    assert!(arena.has_nonempty_slot(42));
    assert!(arena.buffer.is_none());
    assert!(arena.has_any_compact());
    assert!(arena.buffer_residency().is_none());
    arena.advance_frame();
    arena.evict_unused_for_idle();
    assert!(!arena.has_nonempty_slot(42));
    assert!(!arena.has_any_compact());
    assert!(arena.compact.is_none());
}

#[test]
fn wide_shrink_rebucket_reclaims_oversized_slices_with_boundary_hysteresis() {
    // 1,000-instance mixed chunk (cap 1,024 = 128 KiB) compacted after background compile.
    assert!(should_rebucket_wide_shrink(40, 1_024));
    assert!(should_rebucket_wide_shrink(200, 1_024));
    assert!(should_rebucket_wide_shrink(400, 1_024));
    // Boundary hysteresis avoids oscillating on single-instance edits (512 * 7 / 8 = 448).
    assert!(!should_rebucket_wide_shrink(460, 1_024));
    assert!(!should_rebucket_wide_shrink(512, 1_024));
    assert!(!should_rebucket_wide_shrink(64, 128));
    // 4x bucket drops always shrink, even for small mixed chunks.
    assert!(should_rebucket_wide_shrink(2, 64));
    assert!(should_rebucket_wide_shrink(20, 128));
    // Already at minimum bucket or full release (wide_len == 0 handled separately).
    assert!(!should_rebucket_wide_shrink(8, MIN_CHUNK_CAP));
    assert!(!should_rebucket_wide_shrink(0, 128));
    assert!(!should_rebucket_wide_shrink(128, 128));
    assert!(!should_rebucket_wide_shrink(200, 128));

    // Two adjacent chunks shrinking together coalesce before re-allocating right-sized buckets.
    let mut pool = RangePool::default();
    let a = pool.alloc(1_024).expect("a");
    let b = pool.alloc(1_024).expect("b");
    assert_eq!(pool.total_cap, 2_048);
    pool.free(a, 1_024);
    pool.free(b, 1_024);
    assert_eq!(pool.total_cap, 0);
    let a2 = pool.alloc(bucket_capacity(40)).expect("a2");
    let b2 = pool.alloc(bucket_capacity(40)).expect("b2");
    assert_eq!((a2, b2, pool.total_cap), (0, 64, 128));
}
