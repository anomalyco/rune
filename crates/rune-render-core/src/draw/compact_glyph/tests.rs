//! Pure CPU unit tests for incremental `CompactGlyphPlan::pack_from`, non-glyph dirty bypass
//! soundness (including `< MIN_COMPACT_GLYPH_RUN` glyph and layer removal), and prefix-aware
//! `CompactGlyphGpu` delta-shadow synchronization.

#![forbid(unsafe_code)]

use std::ops::Range;

use bytemuck::Zeroable as _;

use super::gpu::diff_and_sync_glyph_shadow;
use super::{
    COMPACT_MAX_STYLES, CompactGlyphInstance, CompactGlyphPlan, DrawSegment, MIN_COMPACT_GLYPH_RUN,
    WIDE_COALESCE_MAX_SKIPPED, WIDE_COALESCE_MIN_HOLES, WIDE_COALESCE_MIN_SPAN,
    affects_compact_plan, can_bypass_compact_for_shadow_spans, for_each_draw_segment,
    has_compact_glyph_candidate, has_compact_lcd_candidate, should_coalesce_wide_span,
    span_overlaps_ranges,
};
use crate::upload::block_hash::diff_shadow_with;
use crate::{Instance, KIND_GLYPH, KIND_IMAGE, KIND_RECT, LayerSpec, NO_CLIP, shader_consts};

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

fn lcd_glyph(x: f32, y: f32) -> Instance {
    Instance {
        radii: [1.0, 0.0, 0.0, 0.0],
        ..gray_glyph(x, y, 0, [1.0; 4])
    }
}

fn rect_inst(x: f32, y: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, 16.0, 16.0],
        fill,
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn image_inst(x: f32, y: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, 16.0, 16.0],
        fill,
        params: [
            0.0,
            KIND_IMAGE,
            shader_consts::IMAGE_FLAG_PREMULTIPLIED as f32,
            1.0,
        ],
        uv: [0.0, 0.0, 16.0, 16.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn layer_begin() -> Instance {
    Instance::begin_layer([0.0, 0.0, 128.0, 64.0], NO_CLIP, LayerSpec::default())
}

fn layer_end() -> Instance {
    Instance::end_layer()
}

fn palette_color(id: usize) -> [f32; 4] {
    [
        ((id % 17) as f32) / 16.0,
        (((id / 17) % 13) as f32) / 12.0,
        (((id / 221) % 7) as f32) / 6.0,
        1.0,
    ]
}

fn assert_plan_bit_identical(actual: &CompactGlyphPlan, expected: &CompactGlyphPlan, ctx: &str) {
    assert_eq!(actual.runs, expected.runs, "{ctx}: runs diverged");
    assert_eq!(
        actual.style_blocks, expected.style_blocks,
        "{ctx}: style_blocks diverged"
    );
    assert_eq!(
        bytemuck::cast_slice::<CompactGlyphInstance, u8>(&actual.glyphs),
        bytemuck::cast_slice::<CompactGlyphInstance, u8>(&expected.glyphs),
        "{ctx}: glyphs bytes diverged"
    );
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&actual.styles),
        bytemuck::cast_slice::<_, u8>(&expected.styles),
        "{ctx}: styles bytes diverged"
    );
}

fn assert_pack_from_matches_fresh(
    plan: &mut CompactGlyphPlan,
    next: &[Instance],
    first_dirty: usize,
    ctx: &str,
) -> usize {
    let prev_glyphs = plan.glyphs.clone();
    let retained = plan.pack_from(next, first_dirty);
    let mut fresh = CompactGlyphPlan::default();
    fresh.pack(next);
    assert_plan_bit_identical(plan, &fresh, ctx);
    assert!(
        retained <= plan.glyphs.len() && retained <= prev_glyphs.len(),
        "{ctx}: retained_glyphs {retained} out of range (new={}, prev={})",
        plan.glyphs.len(),
        prev_glyphs.len(),
    );
    assert_eq!(
        bytemuck::cast_slice::<CompactGlyphInstance, u8>(&plan.glyphs[..retained]),
        bytemuck::cast_slice::<CompactGlyphInstance, u8>(&prev_glyphs[..retained]),
        "{ctx}: retained prefix bytes did not match previous plan"
    );
    retained
}

#[test]
fn pack_from_matches_full_pack_across_targeted_boundaries() {
    // 1. Multi-run scene: run A (0..10), rect (10), run B (11..21), rect (21), 4-glyph tail (22..26), rect (26).
    let mut scene = Vec::new();
    for i in 0..10 {
        scene.push(gray_glyph(i as f32 * 8.0, 0.0, 0, [1.0, 1.0, 1.0, 1.0]));
    }
    scene.push(rect_inst(0.0, 16.0, [0.2, 0.2, 0.2, 1.0]));
    for i in 0..10 {
        scene.push(gray_glyph(i as f32 * 8.0, 24.0, 0, [0.5, 0.8, 1.0, 1.0]));
    }
    scene.push(rect_inst(0.0, 40.0, [0.3, 0.3, 0.3, 1.0]));
    for i in 0..4 {
        scene.push(gray_glyph(i as f32 * 8.0, 48.0, 0, [0.9, 0.7, 0.4, 1.0]));
    }
    scene.push(rect_inst(0.0, 64.0, [0.1, 0.1, 0.1, 1.0]));

    let mut plan = CompactGlyphPlan::default();
    plan.pack(&scene);
    assert_eq!(plan.runs.len(), 2);

    // 1a. Edit at exact `run[0].wide_end` (index 10): replacing separator rect with glyph merges 0..21 into ONE run.
    let mut merged = scene.clone();
    merged[10] = gray_glyph(80.0, 0.0, 0, [1.0, 1.0, 1.0, 1.0]);
    let retained = assert_pack_from_matches_fresh(&mut plan, &merged, 10, "merge at wide_end");
    assert_eq!(retained, 0);
    assert_eq!(plan.runs.len(), 1);
    assert_eq!(plan.runs[0].wide_range(), 0..21);

    // 1b. Restore separator at 10, then extend the < 8-glyph tail (22..26) at index 26..30 so it merges into a new run.
    assert_pack_from_matches_fresh(&mut plan, &scene, 10, "split back at 10");
    let mut tail_grow = scene.clone();
    tail_grow[26] = gray_glyph(32.0, 48.0, 0, [0.9, 0.7, 0.4, 1.0]);
    for i in 5..8 {
        tail_grow.push(gray_glyph(i as f32 * 8.0, 48.0, 0, [0.9, 0.7, 0.4, 1.0]));
    }
    let retained =
        assert_pack_from_matches_fresh(&mut plan, &tail_grow, 26, "sub-threshold tail merge");
    assert_eq!(retained, 20, "runs A and B (20 glyphs) must be retained");
    assert_eq!(plan.runs.len(), 3);
    assert_eq!(plan.runs[2].wide_range(), 22..30);

    // 2. Layer/LayerEnd between `kept_run.wide_end` and `first_dirty` must track exact `layer_depth`.
    let mut layered = Vec::new();
    for i in 0..10 {
        layered.push(gray_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4]));
    }
    layered.push(layer_begin()); // index 10
    for i in 0..12 {
        layered.push(gray_glyph(i as f32 * 8.0, 16.0, 0, [0.8, 0.8, 0.8, 1.0]));
    }
    layered.push(layer_end()); // index 23
    for i in 0..10 {
        layered.push(gray_glyph(i as f32 * 8.0, 32.0, 0, [0.6, 0.9, 0.6, 1.0]));
    }
    plan.pack(&layered);
    assert_eq!(plan.runs.len(), 2);

    // Edit inside the nested layer (index 15): run 0 (0..10) kept, resuming at 10 replays `layer_begin` -> depth 1!
    let mut layered_mid = layered.clone();
    layered_mid[15] = gray_glyph(40.0, 16.0, 0, [0.2, 0.4, 0.9, 1.0]);
    let retained =
        assert_pack_from_matches_fresh(&mut plan, &layered_mid, 15, "edit inside nested layer");
    assert_eq!(retained, 20);
    assert_eq!(plan.runs.len(), 2);

    // Remove layer_begin (index 10) and layer_end (index 23): exposes nested glyphs.
    let mut unlayered = layered.clone();
    unlayered[10] = rect_inst(0.0, 12.0, [0.1; 4]);
    unlayered[23] = rect_inst(0.0, 28.0, [0.1; 4]);
    assert_pack_from_matches_fresh(&mut plan, &unlayered, 10, "layer removal");
    assert_eq!(plan.runs.len(), 3);

    // 3. 64-style block overflow: 64 distinct styles (0..64) + 16 distinct styles (64..80).
    let mut blocks: Vec<Instance> = (0..80)
        .map(|i| gray_glyph(i as f32 * 8.0, 0.0, 0, palette_color(i)))
        .collect();
    plan.pack(&blocks);
    assert_eq!(plan.runs.len(), 2);
    assert_eq!(plan.style_blocks, 2);

    // 3a. Edit at exact split boundary `64` to reuse style 0: must absorb into block 0 as ONE run (0..72 -> 0..80).
    let mut absorbed = blocks.clone();
    for g in &mut absorbed[64..80] {
        g.fill = palette_color(0);
    }
    let retained =
        assert_pack_from_matches_fresh(&mut plan, &absorbed, 64, "absorb style at 64 boundary");
    assert_eq!(retained, 0);
    assert_eq!(plan.runs.len(), 1);
    assert_eq!(plan.style_blocks, 1);

    // 3b. Restore 64+16, then shrink tail inside block 1 (first_dirty = 70) below MIN_COMPACT_GLYPH_RUN.
    plan.pack(&blocks);
    let mut shrunk_tail = blocks.clone();
    for slot in &mut shrunk_tail[70..80] {
        *slot = rect_inst(0.0, 0.0, [0.5; 4]);
    }
    let retained = assert_pack_from_matches_fresh(
        &mut plan,
        &shrunk_tail,
        70,
        "shrink block 1 below threshold",
    );
    assert_eq!(retained, 64);
    assert_eq!(plan.runs.len(), 1);
    assert_eq!(plan.style_blocks, 1);
    assert_eq!(plan.styles.len(), COMPACT_MAX_STYLES);

    // 3c. Rollback-to-block-1 case: block 0 has 60 styles (0..60), rect (60), 9 new styles (61..70) -> block 1.
    // Then edit index 65..70 to rects so block 1 disappears and styles.len() truncates back to 60!
    let mut rollback_scene = Vec::new();
    for i in 0..60 {
        rollback_scene.push(gray_glyph(i as f32 * 8.0, 0.0, 0, palette_color(i)));
    }
    rollback_scene.push(rect_inst(0.0, 16.0, [0.1; 4]));
    for i in 60..69 {
        rollback_scene.push(gray_glyph(i as f32 * 8.0, 24.0, 0, palette_color(i)));
    }
    plan.pack(&rollback_scene);
    assert_eq!(plan.style_blocks, 2);
    assert_eq!(plan.styles.len(), COMPACT_MAX_STYLES + 9);

    let mut rollback_trimmed = rollback_scene.clone();
    for slot in &mut rollback_trimmed[65..70] {
        *slot = rect_inst(0.0, 24.0, [0.2; 4]);
    }
    let retained = assert_pack_from_matches_fresh(
        &mut plan,
        &rollback_trimmed,
        65,
        "rollback block 1 truncation back to 60 styles",
    );
    assert_eq!(retained, 60);
    assert_eq!(plan.style_blocks, 1);
    assert_eq!(plan.styles.len(), 60);

    // 4. Appending directly onto the end of the final run (`first_dirty == prev_len == wide_end`) merges cleanly.
    let mut append_base: Vec<Instance> = (0..10)
        .map(|i| gray_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4]))
        .collect();
    plan.pack(&append_base);
    for i in 10..15 {
        append_base.push(gray_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4]));
    }
    // Even if caller passes `append_base.len()` instead of `10`, `packed_len` clamps it to `10`.
    assert_pack_from_matches_fresh(
        &mut plan,
        &append_base,
        append_base.len(),
        "tail append merge",
    );
    assert_eq!(plan.runs.len(), 1);
    assert_eq!(plan.runs[0].wide_range(), 0..15);

    // 5. Truncating below MIN_COMPACT_GLYPH_RUN clears cleanly; calling `pack_from` after `clear()` repacks.
    blocks.truncate(MIN_COMPACT_GLYPH_RUN - 1);
    assert_pack_from_matches_fresh(&mut plan, &blocks, blocks.len(), "truncate below min");
    assert!(plan.is_empty());
    plan.clear();
    assert_pack_from_matches_fresh(&mut plan, &scene, 20, "pack_from after clear");
}

#[test]
fn pack_from_differential_fuzz_bit_identical_to_fresh_pack() {
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut next_u64 = || -> u64 {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let make_inst = |r: u64, idx: usize| -> Instance {
        match r % 16 {
            0..=9 => {
                let page = ((r >> 4) % 2) as u32;
                let style_id = ((r >> 8) % 74) as usize;
                gray_glyph(idx as f32 * 8.0, 0.0, page, palette_color(style_id))
            }
            10..=11 => rect_inst(idx as f32 * 8.0, 0.0, [0.3, 0.4, 0.5, 1.0]),
            12 => lcd_glyph(idx as f32 * 8.0, 0.0),
            13 => image_inst(idx as f32 * 8.0, 0.0, [1.0; 4]),
            14 => layer_begin(),
            _ => layer_end(),
        }
    };

    let mut scene = Vec::new();
    let mut plan = CompactGlyphPlan::default();
    for step in 0..400usize {
        let prev_scene = scene.clone();
        let op = next_u64() % 10;
        match op {
            0..=4 if !scene.is_empty() => {
                // Edit a contiguous run of 1..=14 slots anywhere in the scene.
                let start = (next_u64() as usize) % scene.len();
                let count = (1 + ((next_u64() as usize) % 14)).min(scene.len() - start);
                let burst_glyph = (next_u64() % 3) != 0;
                let burst_page = ((next_u64() >> 3) % 2) as u32;
                let burst_style = ((next_u64() >> 6) % 74) as usize;
                for i in start..start + count {
                    scene[i] = if burst_glyph {
                        gray_glyph(
                            i as f32 * 8.0,
                            0.0,
                            burst_page,
                            palette_color((burst_style + (i - start) / 2) % 74),
                        )
                    } else {
                        make_inst(next_u64(), i)
                    };
                }
            }
            5..=6 => {
                // Append a burst of 1..=24 instances (capped at 320).
                let add = 1 + ((next_u64() as usize) % 24);
                let target = (scene.len() + add).min(320);
                let burst_glyph = (next_u64() % 2) == 0;
                let burst_style = ((next_u64() >> 4) % 74) as usize;
                while scene.len() < target {
                    let i = scene.len();
                    scene.push(if burst_glyph {
                        gray_glyph(i as f32 * 8.0, 0.0, 0, palette_color(burst_style))
                    } else {
                        make_inst(next_u64(), i)
                    });
                }
            }
            7 if !scene.is_empty() => {
                // Truncate tail.
                let new_len = (next_u64() as usize) % scene.len();
                scene.truncate(new_len);
            }
            8 if scene.len() < 300 => {
                // Insert a layer or rect or glyph in the middle.
                let pos = if scene.is_empty() {
                    0
                } else {
                    (next_u64() as usize) % (scene.len() + 1)
                };
                scene.insert(pos, make_inst(next_u64(), pos));
            }
            _ => {
                // Full regeneration or clear.
                let len = (next_u64() as usize) % 120;
                scene = (0..len).map(|i| make_inst(next_u64(), i)).collect();
            }
        }

        let shared = prev_scene.len().min(scene.len());
        let exact_first_dirty = (0..shared)
            .find(|&i| bytemuck::bytes_of(&prev_scene[i]) != bytemuck::bytes_of(&scene[i]))
            .unwrap_or(shared);
        // Randomly pass exact `first_dirty` or a conservative earlier lower bound.
        let passed_dirty = if (next_u64() % 4) == 0 {
            exact_first_dirty.saturating_sub((next_u64() as usize) % 12)
        } else {
            exact_first_dirty
        };
        assert_pack_from_matches_fresh(
            &mut plan,
            &scene,
            passed_dirty,
            &format!("fuzz step {step} (dirty={passed_dirty}, exact={exact_first_dirty})"),
        );
    }
}

#[test]
fn non_glyph_dirty_bypass_and_removal_soundness() {
    // 1. `span_overlaps_ranges` boundary checks.
    let ranges = [10u32..20, 30..40];
    assert!(!span_overlaps_ranges(&[], &(0..10)));
    assert!(!span_overlaps_ranges(&ranges, &(5..5)));
    assert!(!span_overlaps_ranges(&ranges, &(0..10)));
    assert!(span_overlaps_ranges(&ranges, &(0..11)));
    assert!(span_overlaps_ranges(&ranges, &(12..18)));
    assert!(span_overlaps_ranges(&ranges, &(19..25)));
    assert!(!span_overlaps_ranges(&ranges, &(20..30)));
    assert!(span_overlaps_ranges(&ranges, &(20..31)));
    assert!(!span_overlaps_ranges(&ranges, &(40..50)));

    // 2. End-to-end shadow diff + bypass checks with real `block_hash::diff_shadow_with`.
    // Layout:
    //   0: rect (hover target)
    //   1: image (tint target)
    //   2..12: 10 gray glyphs (compacted -> wide_skipped = [2..12])
    //   12: rect separator
    //   13..16: 3 gray glyphs (< MIN_COMPACT_GLYPH_RUN -> NOT in wide_skipped)
    //   16: layer_begin (NOT in wide_skipped)
    //   17..29: 12 gray glyphs inside layer (NOT in wide_skipped)
    //   29: layer_end (NOT in wide_skipped)
    let mut base = Vec::new();
    base.push(rect_inst(0.0, 0.0, [0.2, 0.2, 0.2, 1.0]));
    base.push(image_inst(20.0, 0.0, [1.0; 4]));
    for i in 0..10 {
        base.push(gray_glyph(i as f32 * 8.0, 20.0, 0, [1.0; 4]));
    }
    base.push(rect_inst(0.0, 36.0, [0.3, 0.3, 0.3, 1.0]));
    for i in 0..3 {
        base.push(gray_glyph(i as f32 * 8.0, 52.0, 0, [0.9; 4]));
    }
    base.push(layer_begin());
    for i in 0..12 {
        base.push(gray_glyph(i as f32 * 8.0, 68.0, 0, [0.8; 4]));
    }
    base.push(layer_end());

    let mut plan = CompactGlyphPlan::default();
    plan.pack(&base);
    let wide_skipped: Vec<Range<u32>> = plan.runs.iter().map(|r| r.wide_range()).collect();
    assert_eq!(wide_skipped, vec![2..12]);

    let run_bypass_check = |next: &[Instance], compact_synced: bool| -> bool {
        let mut held = base.clone();
        let prev_len = held.len();
        let mut dirty_spans = Vec::new();
        let (diff, _) = diff_shadow_with(&mut held, next, true, None, 0, |start, slice| {
            dirty_spans.push(start..start + slice.len());
        });
        can_bypass_compact_for_shadow_spans(
            prev_len,
            next,
            dirty_spans,
            &wide_skipped,
            diff.rebatch,
            compact_synced,
            !wide_skipped.is_empty(),
        )
    };

    // 2a. Hover color + clip update on rect (0) and tint on image (1): MUST bypass!
    let mut hover = base.clone();
    hover[0].fill = [0.4, 0.5, 0.9, 1.0];
    hover[0].clip = [0.0, 0.0, 100.0, 100.0];
    hover[1].fill = [0.9, 0.9, 0.9, 0.8];
    assert!(run_bypass_check(&hover, true));
    // Unsynced compact state must NOT bypass even for non-glyph hover edits.
    assert!(!run_bypass_check(&hover, false));

    // 2b. Mutating a glyph inside `wide_skipped` (index 5): must NOT bypass.
    let mut glyph_move = base.clone();
    glyph_move[5].rect[0] += 2.0;
    assert!(!run_bypass_check(&glyph_move, true));

    // 2c. Removing a glyph inside `wide_skipped` (replacing index 5 with a Rect): must NOT bypass.
    let mut glyph_remove = base.clone();
    glyph_remove[5] = rect_inst(40.0, 20.0, [0.5; 4]);
    assert!(!run_bypass_check(&glyph_remove, true));

    // 2d. CRITICAL: Removing a `< MIN_COMPACT_GLYPH_RUN` glyph NOT in `wide_skipped` (index 14 -> Rect):
    // `diff.rebatch` catches the `Kind::Glyph -> Kind::Rect` transition so bypass returns false!
    let mut short_glyph_remove = base.clone();
    short_glyph_remove[14] = rect_inst(8.0, 52.0, [0.5; 4]);
    assert!(!affects_compact_plan(&short_glyph_remove[14]));
    assert!(!run_bypass_check(&short_glyph_remove, true));

    // 2e. CRITICAL: Removing `Layer` (index 16) / `LayerEnd` (index 29) NOT in `wide_skipped`:
    // replacing with `Rect` exposes 12 nested gray glyphs; `diff.rebatch` MUST reject bypass!
    let mut layer_remove = base.clone();
    layer_remove[16] = rect_inst(0.0, 64.0, [0.1; 4]);
    layer_remove[29] = rect_inst(0.0, 84.0, [0.1; 4]);
    assert!(!run_bypass_check(&layer_remove, true));

    // 2f. Adding a glyph on top of a Rect (index 12 -> Glyph): must NOT bypass.
    let mut glyph_add = base.clone();
    glyph_add[12] = gray_glyph(0.0, 36.0, 0, [1.0; 4]);
    assert!(!run_bypass_check(&glyph_add, true));

    // 2g. Appending or truncating even non-glyph rects changes length: must NOT bypass.
    let mut appended = base.clone();
    appended.push(rect_inst(0.0, 100.0, [0.2; 4]));
    assert!(!run_bypass_check(&appended, true));
    let mut truncated = base.clone();
    truncated.pop();
    assert!(!run_bypass_check(&truncated, true));
}

#[test]
fn upload_delta_prefix_skip_and_shadow_sync() {
    let make_g = |i: usize, x: f32, style: u32| CompactGlyphInstance {
        rect: [x, 0.0, 8.0, 12.0],
        uv_origin: [(i % 256) as u16, 4],
        style_index: style,
    };

    let mut prev = Vec::new();
    let base: Vec<CompactGlyphInstance> = (0..120).map(|i| make_g(i, i as f32 * 8.0, 0)).collect();

    // 1. `!use_shadow` (initial / recreated / SyncedIdle): full upload + populate shadow.
    assert_eq!(
        diff_and_sync_glyph_shadow(&base, &mut prev, false, 100),
        Some(0..120)
    );
    assert_eq!(prev, base);

    // 2. Identical frame with full prefix retained: zero upload range.
    assert_eq!(
        diff_and_sync_glyph_shadow(&base, &mut prev, true, 120),
        None
    );
    assert_eq!(prev, base);

    // 3. Tail edit [108..112] with `retained_glyphs = 100`: uploads ONLY 108..112 and syncs shadow.
    let mut edited = base.clone();
    for g in &mut edited[108..112] {
        g.rect[0] += 3.0;
        g.style_index = 2;
    }
    assert_eq!(
        diff_and_sync_glyph_shadow(&edited, &mut prev, true, 100),
        Some(108..112)
    );
    assert_eq!(prev, edited);

    // 4. Pure append (120 -> 135) with `retained_glyphs = 120`: uploads ONLY 120..135.
    let mut grown = edited.clone();
    for i in 120..135 {
        grown.push(make_g(i, i as f32 * 8.0, 1));
    }
    assert_eq!(
        diff_and_sync_glyph_shadow(&grown, &mut prev, true, 120),
        Some(120..135)
    );
    assert_eq!(prev, grown);

    // 5. Edit + grow (135 -> 142, retained = 100, edited at 130): uploads 130..142.
    let mut edit_grow = grown.clone();
    edit_grow[130].rect[1] = 16.0;
    for i in 135..142 {
        edit_grow.push(make_g(i, i as f32 * 8.0, 3));
    }
    assert_eq!(
        diff_and_sync_glyph_shadow(&edit_grow, &mut prev, true, 100),
        Some(130..142)
    );
    assert_eq!(prev, edit_grow);

    // 6. Pure shrink (142 -> 90, retained = 90): uploads nothing, truncates shadow to 90.
    let shrunk = edit_grow[..90].to_vec();
    assert_eq!(
        diff_and_sync_glyph_shadow(&shrunk, &mut prev, true, 90),
        None
    );
    assert_eq!(prev, shrunk);

    // 7. Edit + shrink (90 -> 80, retained = 60, edited [70..74]): uploads ONLY 70..74, truncates to 80.
    let mut edit_shrink = shrunk[..80].to_vec();
    for g in &mut edit_shrink[70..74] {
        g.uv_origin[1] = 32;
    }
    assert_eq!(
        diff_and_sync_glyph_shadow(&edit_shrink, &mut prev, true, 60),
        Some(70..74)
    );
    assert_eq!(prev, edit_shrink);

    // 8. Oversized `retained_glyphs` clamps safely to `shared`.
    assert_eq!(
        diff_and_sync_glyph_shadow(&edit_shrink, &mut prev, true, 999),
        None
    );
    assert_eq!(prev, edit_shrink);

    // 9. Empty slice clears shadow without upload.
    assert_eq!(diff_and_sync_glyph_shadow(&[], &mut prev, false, 0), None);
    assert!(prev.is_empty());
}

#[test]
fn should_coalesce_wide_span_enforces_span_holes_fragments_and_waste_caps() {
    assert_eq!(WIDE_COALESCE_MIN_SPAN, 512);
    assert_eq!(WIDE_COALESCE_MIN_HOLES, 4);
    assert_eq!(WIDE_COALESCE_MAX_SKIPPED, 256);

    // 1. Small span (< 512) never coalesces even with many small holes.
    let small_holes = [10u32..20, 40..50, 70..80, 100..110, 130..140];
    assert!(!should_coalesce_wide_span(&(0..511), &small_holes));

    // 2. Large span with < 4 holes does not coalesce.
    let three_holes = [10u32..30, 100..120, 200..220];
    assert!(!should_coalesce_wide_span(&(0..600), &three_holes));

    // 3. Large span covered by >= 4 adjacent holes (0 wide slots) must NOT coalesce.
    let adjacent = [0u32..150, 150..300, 300..450, 450..600];
    assert!(!should_coalesce_wide_span(&(0..600), &adjacent));

    // 4. Large span with >= 4 adjacent holes and only 2 wide fragments does not coalesce.
    let two_frags = [10u32..30, 30..50, 50..70, 70..90];
    assert!(!should_coalesce_wide_span(&(0..600), &two_frags));

    // 5. Exact 25% waste boundary on 512-slot span: 128 skipped coalesces, 129 does NOT.
    let at_25_pct = [10u32..42, 100..132, 200..232, 300..332]; // 4 * 32 = 128
    assert!(should_coalesce_wide_span(&(0..512), &at_25_pct));
    let over_25_pct = [10u32..43, 100..132, 200..232, 300..332]; // 129 > 512 / 4
    assert!(!should_coalesce_wide_span(&(0..512), &over_25_pct));

    // 6. Strict 256-slot (32 KiB) cap on huge 65,536-instance span: 256 coalesces, 257 does NOT.
    let at_32kib = [10u32..74, 200..264, 400..464, 600..664]; // 4 * 64 = 256
    assert!(should_coalesce_wide_span(&(0..65_536), &at_32kib));
    let over_32kib = [10u32..75, 200..264, 400..464, 600..664]; // 257 > 256
    assert!(!should_coalesce_wide_span(&(0..65_536), &over_32kib));

    // 7. Leading overlap clamped at span.start counts only inside-span skipped slots.
    assert!(should_coalesce_wide_span(
        &(10..600),
        &[0u32..20, 40..60, 80..100, 120..140]
    ));

    // 8. Empty ranges and out-of-span holes are ignored.
    let empties = [10u32..10, 40..40, 80..80, 120..120];
    assert!(!should_coalesce_wide_span(&(0..600), &empties));
    let outside = [0u32..20, 30..50, 60..80, 90..110, 800..850];
    assert!(!should_coalesce_wide_span(&(200..750), &outside));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn compact_lifecycle_state_machine_transitions_and_cancels_in_flight_builds() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use super::{CompactGlyphBuilding, CompactGlyphState, CompactLifecycleEvent, WorkerDrain};

    let mut state = CompactGlyphState::default();
    assert!(!state.is_active() && !state.is_building() && !state.is_unsupported());

    // Inactive -> Building -> ResetToInactive cancels worker and returns to Inactive.
    let cancel1 = Arc::new(AtomicBool::new(false));
    let job1 = Box::new(CompactGlyphBuilding::test_stub(
        CompactGlyphPlan::default(),
        Arc::clone(&cancel1),
    ));
    assert!(
        state
            .step(CompactLifecycleEvent::BuildStarted(job1))
            .is_empty()
    );
    assert!(state.is_building() && !cancel1.load(Ordering::Acquire));
    assert!(!state.reset_to_inactive());
    assert!(
        cancel1.load(Ordering::Acquire),
        "reset_to_inactive must cancel in-flight build"
    );
    assert!(!state.is_building() && !state.is_unsupported());

    // Building -> UberChanged { supported: true } cancels stale worker and returns to Inactive.
    let cancel2 = Arc::new(AtomicBool::new(false));
    let job2 = Box::new(CompactGlyphBuilding::test_stub(
        CompactGlyphPlan::default(),
        Arc::clone(&cancel2),
    ));
    assert!(
        state
            .step(CompactLifecycleEvent::BuildStarted(job2))
            .is_empty()
    );
    assert!(
        state
            .step(CompactLifecycleEvent::UberChanged { supported: true })
            .is_empty()
    );
    assert!(cancel2.load(Ordering::Acquire));
    assert!(!state.is_building() && !state.is_unsupported());

    // Building -> Failed transitions to Unsupported and cancels; Unsupported stays sticky across
    // ResetToInactive and BuildStarted until UberChanged { supported: true }.
    let cancel3 = Arc::new(AtomicBool::new(false));
    let job3 = Box::new(CompactGlyphBuilding::test_stub(
        CompactGlyphPlan::default(),
        Arc::clone(&cancel3),
    ));
    assert!(
        state
            .step(CompactLifecycleEvent::BuildStarted(job3))
            .is_empty()
    );
    assert!(state.step(CompactLifecycleEvent::Failed).is_empty());
    assert!(cancel3.load(Ordering::Acquire));
    assert!(state.is_unsupported());
    assert!(!state.reset_to_inactive());
    assert!(state.is_unsupported());

    let cancel4 = Arc::new(AtomicBool::new(false));
    let job4 = Box::new(CompactGlyphBuilding::test_stub(
        CompactGlyphPlan::default(),
        Arc::clone(&cancel4),
    ));
    assert!(
        state
            .step(CompactLifecycleEvent::BuildStarted(job4))
            .is_empty()
    );
    assert!(
        cancel4.load(Ordering::Acquire),
        "ignored BuildStarted in Unsupported cancels job"
    );
    assert!(state.is_unsupported());

    assert!(
        state
            .step(CompactLifecycleEvent::UberChanged { supported: true })
            .is_empty()
    );
    assert!(!state.is_unsupported() && !state.is_building() && !state.is_active());

    // WorkerDrain joins every queued handle on Drop.
    let ran = Arc::new(AtomicBool::new(false));
    let ran_t = Arc::clone(&ran);
    let handle = std::thread::spawn(move || {
        ran_t.store(true, Ordering::Release);
    });
    let mut drain = WorkerDrain::default();
    drain.push_and_reap(handle);
    drop(drain);
    assert!(
        ran.load(Ordering::Acquire),
        "WorkerDrain::drop must join queued threads"
    );
}

#[test]
fn single_pass_style_hash_handles_64_style_block_wrap_and_rollback_identically() {
    // 62 styles in run 0 + 5 new styles in run 1 (length 8 -> exceeds 64 slots mid-run before
    // MIN_COMPACT_GLYPH_RUN so run 1 rolls back and opens block 1 cleanly), followed by a 70-style
    // run that splits across blocks 1 and 2, plus repeated MRU hits across every style.
    let mut scene = Vec::new();
    for i in 0..62usize {
        scene.push(gray_glyph(i as f32 * 8.0, 0.0, 0, [i as f32 / 64.0, 0.25, 0.5, 1.0]));
    }
    // Re-hit styles 0..62 in reverse to exercise open-addressed hash probes and MRU updates.
    for i in (0..62usize).rev() {
        scene.push(gray_glyph(i as f32 * 8.0, 14.0, 0, [i as f32 / 64.0, 0.25, 0.5, 1.0]));
    }
    scene.push(rect_inst(0.0, 28.0, [0.2, 0.2, 0.2, 1.0]));
    // 8 glyphs with 5 brand-new styles: block 0 only has 2 free slots, so rollback must move the
    // whole 8-glyph run to block 1.
    for i in 0..8usize {
        let s = i.min(4);
        scene.push(gray_glyph(i as f32 * 8.0, 42.0, 0, [0.9, s as f32 / 8.0, 0.1, 1.0]));
    }
    let split_edit_idx = scene.len();
    scene.push(rect_inst(0.0, 56.0, [0.2, 0.2, 0.2, 1.0]));
    for i in 0..72usize {
        scene.push(gray_glyph(i as f32 * 8.0, 70.0, 0, [0.1, 0.2, i as f32 / 72.0, 1.0]));
    }

    let mut plan = CompactGlyphPlan::default();
    plan.pack(&scene);
    assert_eq!(plan.runs.len(), 4);
    assert_eq!((plan.runs[0].wide_range(), plan.runs[0].style_block), (0..124, 0));
    assert_eq!((plan.runs[1].wide_range(), plan.runs[1].style_block), (125..133, 1));
    assert_eq!(plan.runs[2].style_block, 1);
    assert_eq!(plan.runs[3].style_block, 2);
    assert!(plan.runs.iter().all(|r| r.unfaded));
    assert_eq!(plan.style_blocks, 3);
    // Verify every glyph's style_index resolves back to the exact instance fill color.
    for run in &plan.runs {
        let base = (run.style_block as usize) * COMPACT_MAX_STYLES;
        for rel in 0..run.len() as usize {
            let inst = &scene[run.wide_start as usize + rel];
            let g = plan.glyphs[run.compact_start as usize + rel];
            assert_eq!(plan.styles[base + g.style_index as usize].fill, inst.fill);
        }
    }

    // Incremental pack_from right at the block-1/2 boundary must reconstruct StyleBlockTable identically.
    let mut edited = scene.clone();
    edited[split_edit_idx + 2].fill = [0.42, 0.42, 0.42, 1.0];
    let retained = assert_pack_from_matches_fresh(
        &mut plan,
        &edited,
        split_edit_idx + 2,
        "hash table resume after block-1 rollback",
    );
    assert_eq!(retained, 124 + 8 + 72);
}

#[test]
fn in_place_scissor_kind_layer_compacts_glyphs_and_rolls_back_blend_children() {
    let scissor_clip = [0.0, 40.0, 400.0, 600.0];
    let inline_begin = |clip: [f32; 4]| {
        Instance::begin_layer([clip[0], clip[1], clip[2] - clip[0], clip[3] - clip[1]], clip, LayerSpec::default())
    };
    let mut scene = Vec::new();
    for i in 0..10 {
        scene.push(gray_glyph(i as f32 * 8.0, 10.0, 0, [1.0; 4]));
    }
    // 1. In-place integer-scissor Kind::Layer (e.g. scrolled timeline viewport): MUST compact!
    scene.push(inline_begin(scissor_clip)); // 10
    for i in 0..14 {
        scene.push(gray_glyph(i as f32 * 8.0, 60.0, 0, [0.9, 0.9, 0.95, 1.0]));
    }
    scene.push(rect_inst(0.0, 80.0, [0.2; 4])); // 25
    // Nested in-place Kind::Layer inside outer scissor layer: MUST compact too!
    scene.push(inline_begin([16.0, 100.0, 380.0, 560.0])); // 26
    for i in 0..12 {
        scene.push(gray_glyph(16.0 + i as f32 * 8.0, 120.0, 0, [0.7, 0.85, 1.0, 1.0]));
    }
    scene.push(layer_end()); // 39
    scene.push(layer_end()); // 40
    // Non-in-place layers (opacity < 1, blur > 0, fractional clip, NO_CLIP) MUST stay wide.
    scene.push(Instance::begin_layer(
        [0.0, 0.0, 200.0, 80.0],
        scissor_clip,
        LayerSpec { opacity: 0.75, ..LayerSpec::default() },
    ));
    for i in 0..10 {
        scene.push(gray_glyph(i as f32 * 8.0, 200.0, 0, [1.0; 4]));
    }
    scene.push(layer_end());
    scene.push(Instance::begin_layer(
        [0.0, 0.0, 200.0, 80.0],
        [0.5, 40.0, 400.0, 600.0],
        LayerSpec::default(),
    ));
    for i in 0..10 {
        scene.push(gray_glyph(i as f32 * 8.0, 240.0, 0, [1.0; 4]));
    }
    scene.push(layer_end());

    let mut plan = CompactGlyphPlan::default();
    plan.pack(&scene);
    assert_eq!(plan.runs.len(), 3, "root + outer inline layer + nested inline layer must compact");
    assert_eq!(plan.runs[0].wide_range(), 0..10);
    assert_eq!(plan.runs[1].wide_range(), 11..25);
    assert_eq!(plan.runs[2].wide_range(), 27..39);

    // 2. Incremental `pack_from` inside the open outer in-place layer retains both root and outer
    //    leading runs (`10 + 14 = 24` glyphs) and matches a fresh pack bit-for-bit.
    let mut scrolled = scene.clone();
    scrolled[28].rect[1] += 12.0;
    let retained = assert_pack_from_matches_fresh(
        &mut plan,
        &scrolled,
        28,
        "incremental scroll edit inside nested in-place layer",
    );
    assert_eq!(retained, 24);

    // 3. Direct child `Kind::Layer` with non-normal `BlendMode` forces its enclosing inline scope
    //    offscreen (`scopes_blend`), rolling back parent runs identically on both fresh & `pack_from`.
    let mut with_blend = scene.clone();
    with_blend[26] = Instance::begin_layer([16.0, 100.0, 364.0, 460.0], [16.0, 100.0, 380.0, 560.0], LayerSpec::default())
        .with_blend_mode(rune_core::BlendMode::Multiply);
    let retained_blend = assert_pack_from_matches_fresh(
        &mut plan,
        &with_blend,
        26,
        "non-normal BlendMode child rolls back enclosing inherited inline layer",
    );
    assert_eq!(retained_blend, 0, "inherited inline layer rollback must repack from scratch");
    assert_eq!(plan.runs.len(), 1, "only root run survives when enclosing inline layer isolates");
    assert_eq!(plan.runs[0].wide_range(), 0..10);
}

#[test]
fn inline_only_glyph_scene_without_root_glyphs_activates_compact_and_lcd() {
    let clip = [0.0, 40.0, 400.0, 600.0];
    let inline_begin =
        Instance::begin_layer([0.0, 40.0, 400.0, 560.0], clip, LayerSpec::default());

    // Pure inline-layer gray glyph scene with ZERO root-depth glyphs.
    let mut gray_only = vec![rect_inst(0.0, 0.0, [0.1; 4]), inline_begin];
    for i in 0..12 {
        gray_only.push(gray_glyph(i as f32 * 8.0, 60.0, 0, [0.95; 4]));
    }
    gray_only.push(layer_end());

    assert!(has_compact_glyph_candidate(&gray_only));
    assert!(!has_compact_lcd_candidate(&gray_only));
    let mut plan = CompactGlyphPlan::default();
    plan.pack(&gray_only);
    assert_eq!(plan.runs.len(), 1);
    assert_eq!(plan.runs[0].wide_range(), 2..14);
    let mut segs = Vec::new();
    for_each_draw_segment(2..14, &plan.runs, |s| segs.push(s));
    assert_eq!(
        segs,
        vec![DrawSegment::Compact {
            wide: 2..14,
            compact: 0..12,
            style_block: 0,
            is_lcd: false,
            unfaded: true,
        }]
    );

    // Pure inline-layer LCD glyph scene with ZERO root-depth glyphs activates LCD pre-check too.
    let mut lcd_only = vec![inline_begin];
    for i in 0..10 {
        lcd_only.push(lcd_glyph(i as f32 * 8.0, 60.0));
    }
    lcd_only.push(layer_end());
    assert!(has_compact_glyph_candidate(&lcd_only));
    assert!(has_compact_lcd_candidate(&lcd_only));
    plan.pack_with_lcd(&lcd_only, true);
    assert_eq!(plan.runs.len(), 1);
    assert!(plan.runs[0].is_lcd);
    assert_eq!(plan.runs[0].wide_range(), 1..11);

    // A non-normal BlendMode direct child inside the only inline scope disqualifies activation.
    let mut with_blend = gray_only.clone();
    let end_idx = with_blend.len() - 1;
    with_blend.insert(
        end_idx,
        Instance::begin_layer([0.0, 40.0, 100.0, 40.0], clip, LayerSpec::default())
            .with_blend_mode(rune_core::BlendMode::Multiply),
    );
    with_blend.insert(end_idx + 1, layer_end());
    assert!(!has_compact_glyph_candidate(&with_blend));
    plan.pack(&with_blend);
    assert!(plan.is_empty());
}

#[test]
fn supports_compact_glyphs_for_gates_linux_vulkan_adreno_and_limits() {
    use rune_gpu::{AdapterInfo, Backend, DeviceType, Limits, present_policy::QUALCOMM_VENDOR_ID};

    let ok_limits = Limits::defaults();
    let mut turnip = AdapterInfo::new(DeviceType::IntegratedGpu, Backend::Vulkan);
    turnip.name = "Turnip Adreno (TM) 750".into();
    turnip.vendor = QUALCOMM_VENDOR_ID;
    turnip.driver = "Vulkan".into();

    assert!(!super::pipeline::supports_compact_glyphs_for(&turnip, &ok_limits, true));
    assert!(super::pipeline::supports_compact_glyphs_for(&turnip, &ok_limits, false));

    let mut non_qcom = AdapterInfo::new(DeviceType::DiscreteGpu, Backend::Vulkan);
    non_qcom.vendor = 0x1002;
    non_qcom.driver = "Vulkan".into();
    assert!(super::pipeline::supports_compact_glyphs_for(&non_qcom, &ok_limits, true));

    let mut small_ubo = ok_limits.clone();
    small_ubo.max_uniform_buffer_binding_size = super::COMPACT_STYLE_BLOCK_BYTES - 1;
    assert!(!super::pipeline::supports_compact_glyphs_for(&non_qcom, &small_ubo, true));
}
