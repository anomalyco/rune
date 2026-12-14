//! Unit tests for bimodal split-velocity side-panel slides:
//! 1. Generalized 64-sample `BulkShifted` early bail in `try_same_len_fast_diff` routing straight
//!    to `middle_union_with_occlude(..., Area::Many)` with exact `changed_general` parity and zero
//!    `Scratch::counts` HashMap allocations.
//! 2. Pre/post-diff scroll coordination carrying rejected `tested_delta`, `skip_vertical` (`dy == 0`),
//!    and early bimodal-voter rejection (`>= 45%` competing moving panes) so post-diff planning
//!    executes zero `vote_axis` and zero duplicate `plan_scroll_for_delta` calls.
//! 3. Non-regression parity for ordinary single-delta vertical and horizontal `ScrollBlit` frames.

use bytemuck::Zeroable;

use super::*;
use crate::render::{KIND_GLYPH, KIND_RECT, NO_CLIP};

const CLEAR: [f32; 4] = [0.06, 0.07, 0.09, 1.0];

fn mk_rect(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

fn mk_glyph(x: f32, y: f32, tag: f32, clip: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, 7.0, 12.0],
        fill: [tag, 0.8, 0.9, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

/// Builds a 12,000-instance two-pane frame:
/// - 2,000 stationary prefix chrome/sidebar instances (`x in [0..320)`),
/// - 5,000 left-pane instances (`x in [340..1100)`, shifted by `left_dx`, `~48%` viewport area),
/// - 5,000 right-pane instances (`x in [1120..1900)`, shifted by `right_dx`, `~48%` viewport area).
///
/// With `size = (1920, 1040)`, both moving panes independently cover `> 45%` (`MAX_DIRTY_PCT_NUM`)
/// of the viewport when sliding at competing velocities (`left_dx = -6`, `right_dx = -12`), while
/// keeping a narrower combined bounding footprint if shifted inside a low-UMA partial-damage cap
/// (`LOW_UMA_MOST_PCT = 88%`) so `InlinePlan::Part` parity can be asserted directly!
fn build_bimodal_two_pane_scene(left_dx: f32, right_dx: f32) -> Vec<Instance> {
    let mut out = Vec::with_capacity(12_000);
    // 2,000 stationary prefix instances inside the left sidebar `[0..320, 0..1040]`.
    let sidebar_clip = [0.0, 0.0, 320.0, 1040.0];
    for i in 0..2_000usize {
        let x = 12.0 + (i % 20) as f32 * 14.0;
        let y = 12.0 + (i / 20) as f32 * 10.0;
        out.push(mk_glyph(x, y, 100.0 + i as f32, sidebar_clip));
    }
    // 5,000 left-pane instances covering `[340..1100, 16..1024]` (~760 x 1008 = 766,080 px²; ~38.4%
    // or with x in [336..1140], y in [8..1032] => 804 x 1024 = 823,296 px² / 1,996,800 = 41.2%).
    // Make left pane `[336..1236, 4..1036]` (900 x 1032 = 928,800 px² = 46.5% > 45%) and right
    // pane `[1016..1916, 4..1036]` (900 x 1032 = 928,800 px² = 46.5% > 45%) while keeping the
    // stationary left sidebar `[0..336)` untouched so the union `[324..1916, 4..1036]` covers
    // ~82.3% <= `LOW_UMA_MOST_PCT` (88%) -> `InlinePlan::Part`!
    let left_clip = [320.0, 0.0, 1248.0, 1040.0];
    for i in 0..5_000usize {
        let col = (i % 100) as f32;
        let row = (i / 100) as f32;
        let x = 336.0 + col * 9.0 + left_dx;
        let y = 4.0 + row * 20.4;
        out.push(mk_glyph(x, y, 10_000.0 + i as f32, left_clip));
    }
    let right_clip = [1000.0, 0.0, 1920.0, 1040.0];
    for i in 0..5_000usize {
        let col = (i % 100) as f32;
        let row = (i / 100) as f32;
        let x = 1016.0 + col * 9.0 + right_dx;
        let y = 4.0 + row * 20.4;
        out.push(mk_glyph(x, y, 20_000.0 + i as f32, right_clip));
    }
    assert_eq!(out.len(), 12_000);
    out
}

#[test]
fn bimodal_12k_two_pane_slide_matches_general_with_zero_hashmap_and_zero_scroll_fallback() {
    let size = (1920u32, 1040u32);
    let atlas = GlyphAtlas::default();
    let f0 = build_bimodal_two_pane_scene(0.0, 0.0);
    let f1 = build_bimodal_two_pane_scene(-6.0, -12.0);

    // 1. Direct `changed_with_occlude_inline` vs `changed_general` parity at `LOW_UMA_MOST_PCT`
    //    (88%), asserting exact `InlineArea::Rects` equality AND zero `Scratch::counts` inserts!
    let mut s_fast = Scratch::default();
    let mut s_gen = Scratch::default();
    let (fast_area, fast_unchanged) =
        changed_with_occlude_inline(&f0, &f1, size, &mut s_fast, true, 0, LOW_UMA_MOST_PCT);
    let (gen_area, gen_unchanged) =
        diff::changed_general_with_most(&f0, &f1, size, &mut s_gen, LOW_UMA_MOST_PCT);
    assert_eq!(fast_unchanged, gen_unchanged);
    assert_eq!(
        fast_area, gen_area,
        "bimodal BulkShifted early bail must match changed_general rectangle-for-rectangle",
    );
    assert!(
        matches!(fast_area, InlineArea::Rects(r) if !r.is_empty()),
        "82% bimodal slide under LOW_UMA_MOST_PCT (88%) must produce partial InlineArea::Rects, got {fast_area:?}",
    );
    assert_eq!(
        (s_fast.counts_capacity(), s_fast.counts_len()),
        (0, 0),
        "BulkShifted fast path must not allocate or insert into Scratch::counts",
    );
    assert!(
        s_fast.counts_is_empty(),
        "Scratch::counts must stay completely empty on bimodal BulkShifted frames",
    );

    // 2. Full `Damage::plan_with_images_surfaces_scroll_hint_and_most_inline` pipeline:
    //    - produces identical `InlinePlan::Part` rectangles to `changed_general`,
    //    - keeps `Scratch::counts` completely empty (0 HashMap inserts),
    //    - runs ZERO `vote_axis` calls AND ZERO duplicate `plan_scroll_for_delta` calls!
    let mut dmg = Damage::default();
    let p0 = dmg.plan_with_images_surfaces_scroll_hint_and_most_inline(
        None,
        &f0,
        size,
        CLEAR,
        1,
        atlas,
        [0.0; 2],
        true,
        &[],
        &[],
        0,
        true,
        false,
        LOW_UMA_MOST_PCT,
    );
    assert!(matches!(p0.plan, InlinePlan::All("no previous frame")));
    dmg.scroll.vote_axis_calls = 0;
    dmg.scroll.delta_plan_calls = 0;

    let p1 = dmg.plan_with_images_surfaces_scroll_hint_and_most_inline(
        Some(&f0),
        &f1,
        size,
        CLEAR,
        1,
        atlas,
        [0.0; 2],
        true,
        &[],
        &[],
        0,
        true,
        false,
        LOW_UMA_MOST_PCT,
    );
    let InlinePlan::Part { draw, present } = p1.plan else {
        panic!("expected InlinePlan::Part for bimodal 12k slide, got {:?}", p1.plan);
    };
    let InlineArea::Rects(expected_rects) = gen_area else {
        panic!("expected InlineArea::Rects from changed_general, got {gen_area:?}");
    };
    let expected_draw = expected_rects.map(|r| [r[0], r[1], r[2] - r[0], r[3] - r[1]]);
    let expected_present = expected_rects.map(|r| r.map(|v| v as i32));
    assert_eq!(draw, expected_draw, "InlinePlan::Part draw must match changed_general");
    assert_eq!(present, expected_present, "InlinePlan::Part present must match changed_general");
    assert_eq!(
        (dmg.scratch.counts_capacity(), dmg.scratch.counts_len()),
        (0, 0),
        "Damage pipeline must keep Scratch::counts unallocated and empty",
    );
    assert_eq!(
        dmg.scroll.vote_axis_calls, 0,
        "bimodal early rejection must skip O(N log N) vote_axis completely",
    );
    assert_eq!(
        dmg.scroll.delta_plan_calls, 0,
        "bimodal early rejection must execute zero plan_scroll_for_delta calls",
    );
}

#[test]
fn rejected_horizontal_probe_skips_vertical_axis_and_never_retests_same_delta() {
    let size = (1920u32, 1040u32);
    let atlas = GlyphAtlas::default();

    // Build a horizontal slide where ONE dominant delta (`dx = -8`) wins the O(1) probe
    // (non-bimodal: second pane is smaller than 45%, e.g., ~36% moving at `dx = -16` plus a large
    // ~20% static overlay/unmatched region so `plan_scroll_for_delta` rejects `dx = -8` on the
    // 45% dirty-area gate in pre-diff planning).
    // Post-diff planning must:
    // - skip `Axis::Vertical` because sampled `dy == 0`,
    // - NEVER re-run `plan_scroll_for_delta` on the already-rejected `(-8, 0)`!
    let build = |dx_a: f32, flip_b: bool| -> Vec<Instance> {
        let mut out = Vec::with_capacity(1_850);
        // Stationary prefix (400 instances).
        for i in 0..400usize {
            out.push(mk_glyph(
                8.0 + (i % 16) as f32 * 10.0,
                8.0 + (i / 16) as f32 * 14.0,
                50.0 + i as f32,
                NO_CLIP,
            ));
        }
        // Dominant pane: 1,400 instances shifting horizontally by `dx_a` across `[240..1000, 20..1020]`.
        let clip_a = [220.0, 0.0, 1020.0, 1040.0];
        for i in 0..1_400usize {
            let x = 240.0 + (i % 70) as f32 * 10.5 + dx_a;
            let y = 20.0 + (i / 70) as f32 * 48.0;
            out.push(mk_glyph(x, y, 5_000.0 + i as f32, clip_a));
        }
        // 43 full-width unmatched bars in `[1020..1916, 4..1024]` (vertical gap 10 px <= 16 px
        // `near` threshold -> coalesces into a single ~46.0% dirty block > 45% `MAX_DIRTY_PCT_NUM`).
        // Color flips between frames so `FlatResized` and `Stationary` cannot absorb them.
        let clip_b = [1020.0, 0.0, 1920.0, 1040.0];
        let bar_fill = if flip_b { [0.65, 0.25, 0.30, 1.0] } else { [0.20, 0.25, 0.30, 1.0] };
        for row in 0..43usize {
            let y = 4.0 + row as f32 * 24.0;
            out.push(mk_rect(1020.0, y, 896.0, 12.0, bar_fill, clip_b));
        }
        out
    };

    let f0 = build(0.0, false);
    let f1 = build(-8.0, true);

    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_surfaces_scroll_hint_and_most_inline(
        None, &f0, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false, LOW_UMA_MOST_PCT,
    );
    dmg.scroll.vote_axis_calls = 0;
    dmg.scroll.delta_plan_calls = 0;

    let p1 = dmg.plan_with_images_surfaces_scroll_hint_and_most_inline(
        Some(&f0), &f1, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false, LOW_UMA_MOST_PCT,
    );
    assert!(
        !matches!(p1.plan, InlinePlan::ScrollBlit { .. }),
        "pane with >45% unmatched right half must not emit ScrollBlit",
    );
    assert!(
        dmg.scroll.vote_axis_calls <= 1,
        "horizontal-only probe (dy == 0) must skip Axis::Vertical and run at most Axis::Horizontal (got {})",
        dmg.scroll.vote_axis_calls,
    );
    assert_eq!(
        dmg.scroll.delta_plan_calls, 1,
        "post-diff planning must never re-run plan_scroll_for_delta on already-rejected (-8, 0) (got {})",
        dmg.scroll.delta_plan_calls,
    );
}

#[test]
fn single_delta_vertical_and_horizontal_scroll_blits_still_succeed_identically() {
    let size = (1280u32, 720u32);
    let atlas = GlyphAtlas::default();

    // 1. Ordinary vertical scroll (`dy = -24`).
    let build_vertical = |scroll_y: f32| -> Vec<Instance> {
        let vp_clip = [260.0, 48.0, 1260.0, 700.0];
        let mut out = Vec::new();
        out.push(mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP));
        out.push(mk_rect(0.0, 0.0, 260.0, 720.0, [0.08, 0.09, 0.11, 1.0], NO_CLIP));
        out.push(mk_rect(260.0, 0.0, 1020.0, 48.0, [0.10, 0.11, 0.13, 1.0], NO_CLIP));
        for row in 0..40usize {
            let y = 48.0 + row as f32 * 20.0 - scroll_y;
            if y + 20.0 <= 48.0 || y >= 700.0 {
                continue;
            }
            let r_ch = 0.12 + (row % 17) as f32 * 0.04;
            out.push(mk_rect(272.0, y + 2.0, 960.0, 16.0, [r_ch, 0.18, 0.24, 1.0], vp_clip));
            for col in 0..40usize {
                out.push(mk_glyph(280.0 + col as f32 * 22.0, y + 3.0, (row * 64 + col) as f32, vp_clip));
            }
        }
        out
    };
    let v0 = build_vertical(0.0);
    let v1 = build_vertical(24.0);
    let ref_v = scroll::plan_scroll_full_scan_reference(&v0, &v1, size, &[])
        .expect("vertical reference scroll must succeed");
    let mut dmg_v = Damage::default();
    let _ = dmg_v.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &v0, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    let pv = dmg_v.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&v0), &v1, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );
    let InlinePlan::ScrollBlit { blit, draw, present } = pv.plan else {
        panic!("expected vertical ScrollBlit, got {:?}", pv.plan);
    };
    assert_eq!(blit, ref_v.blit);
    assert_eq!(draw, ref_v.draw);
    assert_eq!(present, ref_v.present);
    assert_eq!(blit.delta(), (0, -24));

    // 2. Ordinary horizontal single-delta slide (`dx = -16`).
    let build_horizontal = |shift_x: f32| -> Vec<Instance> {
        let vp_clip = [220.0, 40.0, 1260.0, 700.0];
        let mut out = Vec::new();
        out.push(mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP));
        out.push(mk_rect(0.0, 0.0, 220.0, 720.0, [0.08, 0.09, 0.11, 1.0], NO_CLIP));
        for row in 0..28usize {
            let y = 52.0 + row as f32 * 22.0;
            for col in 0..48usize {
                let x = 240.0 + col as f32 * 20.0 + shift_x;
                out.push(mk_glyph(x, y, (row * 64 + col) as f32, vp_clip));
            }
        }
        out
    };
    let h0 = build_horizontal(0.0);
    let h1 = build_horizontal(-16.0);
    let ref_h = scroll::plan_scroll_full_scan_reference(&h0, &h1, size, &[])
        .expect("horizontal reference scroll must succeed");
    let mut dmg_h = Damage::default();
    let _ = dmg_h.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &h0, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    let ph = dmg_h.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&h0), &h1, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );
    let InlinePlan::ScrollBlit { blit, draw, present } = ph.plan else {
        panic!("expected horizontal ScrollBlit, got {:?}", ph.plan);
    };
    assert_eq!(blit, ref_h.blit);
    assert_eq!(draw, ref_h.draw);
    assert_eq!(present, ref_h.present);
    assert_eq!(blit.delta(), (-16, 0));
}
