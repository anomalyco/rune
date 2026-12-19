//! Unit tests for bimodal split-velocity side-panel slides, full-`old` Bloom prefilter soundness,
//! exact scroll-axis preservation, and multi-delta rejection deduplication:
//! 1. Generalized 64-sample `BulkShifted` early bail in `try_same_len_fast_diff` backed by a
//!    complete-`old` 65,536-bit stack Bloom filter (`proves_many_added_bloom`), routing straight
//!    to `middle_union_with_occlude(..., Area::Many)` with exact `changed_general` parity and zero
//!    `Scratch::counts` HashMap allocations.
//! 2. Exact `A×1025, B×1024 -> B×1024, A, C, A×1023` counterexample proving the full-`old` Bloom
//!    filter never misclassifies shifted duplicate runs as `BulkShifted`.
//! 3. Exact scroll preservation under sparse opposite-corner competing glyphs and under vertical
//!    scrolls whose 32 stratified samples see only horizontal/stationary motion.
//! 4. Fixed-capacity `ScrollPlanContext` delta deduplication: two rejected hints never overwrite
//!    the first rejection, and a failed hinted vote collection (`NoCandidate`) never suppresses a
//!    valid full-scan `vote_axis` candidate.
//! 5. Non-regression parity for ordinary single-delta vertical and horizontal `ScrollBlit` frames.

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
/// - 5,000 left-pane instances (`x in [336..1236)`, shifted by `left_dx`),
/// - 5,000 right-pane instances (`x in [1016..1916)`, shifted by `right_dx`).
///
/// With `size = (1920, 1040)`, the combined moving footprint stays within `LOW_UMA_MOST_PCT` (88%)
/// so `InlinePlan::Part` parity can be asserted directly while each pane covers > 45% so no single
/// rigid `ScrollBlit` can pass the dirty-area gate.
fn build_bimodal_two_pane_scene(left_dx: f32, right_dx: f32) -> Vec<Instance> {
    let mut out = Vec::with_capacity(12_000);
    let sidebar_clip = [0.0, 0.0, 320.0, 1040.0];
    for i in 0..2_000usize {
        let x = 12.0 + (i % 20) as f32 * 14.0;
        let y = 12.0 + (i / 20) as f32 * 10.0;
        out.push(mk_glyph(x, y, 100.0 + i as f32, sidebar_clip));
    }
    let left_clip = [320.0, 0.0, 1248.0, 1040.0];
    for i in 0..5_000usize {
        let col = (i % 100) as f32;
        let row = (i / 100) as f32;
        let x = 336.0 + col * 9.0 + left_dx;
        let y = 4.0 + row * 20.4;
        let mut g = mk_glyph(x, y, 10_000.0 + i as f32, left_clip);
        g.rect[3] = 21.0;
        out.push(g);
    }
    let right_clip = [1000.0, 0.0, 1920.0, 1040.0];
    for i in 0..5_000usize {
        let col = (i % 100) as f32;
        let row = (i / 100) as f32;
        let x = 1016.0 + col * 9.0 + right_dx;
        let y = 4.0 + row * 20.4;
        let mut g = mk_glyph(x, y, 20_000.0 + i as f32, right_clip);
        g.rect[3] = 21.0;
        out.push(g);
    }
    assert_eq!(out.len(), 12_000);
    out
}

#[test]
fn bimodal_12k_two_pane_slide_matches_general_with_zero_hashmap_and_no_duplicate_delta_plan() {
    let size = (1920u32, 1040u32);
    let atlas = GlyphAtlas::default();
    let f0 = build_bimodal_two_pane_scene(0.0, 0.0);
    let f1 = build_bimodal_two_pane_scene(-6.0, -12.0);

    // 1. Direct `changed_with_occlude_inline` vs `changed_general_with_most` parity at
    //    `LOW_UMA_MOST_PCT` (88%), asserting exact `InlineArea::Rects` equality and zero
    //    `Scratch::counts` allocations/inserts.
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

    // 2. Full `Damage::plan_with_images_surfaces_scroll_hint_and_most_inline` pipeline:
    //    - produces identical `InlinePlan::Part` rectangles to `changed_general`,
    //    - keeps `Scratch::counts` completely empty (0 HashMap inserts),
    //    - runs `plan_scroll_for_delta` at most once for the winning horizontal delta (never twice).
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
    // Pre-diff probe picks the winning horizontal delta (`-6, 0`) and rejects it once; post-diff
    // `vote_axis(Horizontal)` yields the same winning delta and skips re-running `plan_scroll_for_delta`.
    assert_eq!(
        dmg.scroll.delta_plan_calls, 1,
        "already-rejected winning delta must never run plan_scroll_for_delta a second time (got {})",
        dmg.scroll.delta_plan_calls,
    );
}

#[test]
fn full_old_bloom_counterexample_a1025_b1024_stays_exact_not_bulk_shifted() {
    let size = (1600u32, 1000u32);
    // Exact counterexample: `A×1025, B×1024 -> B×1024, A, C, A×1023`.
    // `B` is translated rigidly from `A` (`rect[0]` shifted by +20 px with identical `rect[2..4]`,
    // `params`, `uv`, `fill`) so the first 64 mismatches pass `looks_like_bulk_shift`!
    // An expanding-window Bloom filter falsely counts `B×1024` + `C` as > MANY misses before `B`
    // enters the window and falsely routes to `BulkShifted` (`Area::Many`). The complete-`old`
    // Bloom filter contains both `A` and `B` up front, records only `1` miss (`C`), and delegates
    // to `changed_general` with exact byte-for-byte parity.
    let a = mk_glyph(40.0, 40.0, 1.0, NO_CLIP);
    let b = mk_glyph(60.0, 40.0, 1.0, NO_CLIP);
    let c = mk_glyph(1560.0, 960.0, 2.0, NO_CLIP);

    let mut old = Vec::with_capacity(MANY * 2 + 1);
    old.resize(MANY + 1, a);
    old.resize(MANY * 2 + 1, b);

    let mut new = Vec::with_capacity(MANY * 2 + 1);
    new.resize(MANY, b);
    new.push(a);
    new.push(c);
    new.resize(MANY * 2 + 1, a);
    assert_eq!(old.len(), new.len());
    assert_eq!(old.len(), MANY * 2 + 1);

    let mut s_fast = Scratch::default();
    let mut s_gen = Scratch::default();
    let fast_area = changed(&old, &new, size, &mut s_fast);
    let gen_area = changed_general(&old, &new, size, &mut s_gen);
    assert_eq!(
        fast_area, gen_area,
        "A×1025, B×1024 -> B×1024, A, C, A×1023 must match changed_general identically",
    );
    // Exact small-edit diff: only one `A` removed and one `C` added (2 tight tiny rects, NOT
    // `BulkShifted` / `Area::Many`).
    assert!(
        matches!(fast_area, Area::Rects(ref r) if r.len() == 2),
        "A×1025, B×1024 -> B×1024, A, C, A×1023 must yield exact 2-rect small-edit diff, got {fast_area:?}",
    );
    // Must delegate to general multiset diff (populating `Scratch::counts`), NOT take `BulkShifted`.
    assert!(
        s_fast.counts_len() > 0,
        "full-old Bloom filter must reject A×1025, B×1024 counterexample and delegate to general diff",
    );
    let (fast_cls, fast_why, _) =
        classify_changed(&old, &new, size, GlyphAtlas::default(), 0, &mut s_fast);
    assert!(matches!(fast_cls, Area::Rects(ref r) if r.len() == 2));
    assert_ne!(fast_why, "many changed", "must not misclassify counterexample as many changed");
}

#[test]
fn sparse_opposite_corner_competing_glyphs_do_not_veto_valid_scroll_blit() {
    let size = (1920u32, 1040u32);
    let atlas = GlyphAtlas::default();

    // Valid vertical scroll (`dy = -24`) covering the central content viewport, paired with 16
    // sparse competing glyphs (8 near top-left `[8..80, 8..40]` and 8 near bottom-right
    // `[1820..1910, 990..1030]`) shifting horizontally by `dx = -10`.
    // The joined bounding box of those 16 tiny competing glyphs spans > 95% of the 1920×1040
    // viewport, yet their actual dirty pixels are tiny (< 1% of viewport), so a valid vertical
    // `ScrollBlit` MUST still succeed!
    let build = |scroll_y: f32, corner_dx: f32| -> Vec<Instance> {
        let vp_clip = [160.0, 60.0, 1760.0, 980.0];
        let mut out = Vec::new();
        out.push(mk_rect(0.0, 0.0, 1920.0, 1040.0, CLEAR, NO_CLIP));
        // Interleave sparse opposite-corner competing glyphs across the stream so stratified
        // samples also encounter them.
        for k in 0..8usize {
            out.push(mk_glyph(20.0 + k as f32 * 8.0 + corner_dx, 12.0, 90_000.0 + k as f32, NO_CLIP));
        }
        for row in 0..42usize {
            let y = 60.0 + row as f32 * 24.0 - scroll_y;
            if y + 24.0 <= 60.0 || y >= 980.0 {
                continue;
            }
            for col in 0..32usize {
                out.push(mk_glyph(180.0 + col as f32 * 48.0, y + 4.0, (row * 64 + col) as f32, vp_clip));
            }
        }
        for k in 0..8usize {
            out.push(mk_glyph(1830.0 + k as f32 * 8.0 + corner_dx, 1004.0, 91_000.0 + k as f32, NO_CLIP));
        }
        out
    };

    let f0 = build(0.0, 0.0);
    let f1 = build(24.0, -10.0);

    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &f0, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    let p1 = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f0), &f1, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    let InlinePlan::ScrollBlit { blit, .. } = p1.plan else {
        panic!("sparse opposite-corner competing glyphs must not veto valid vertical ScrollBlit, got {:?}", p1.plan);
    };
    assert_eq!(blit.delta(), (0, -24));
}

#[test]
fn vertical_scroll_succeeds_even_when_stratified_samples_hit_horizontal_or_stationary_chrome() {
    let size = (1280u32, 720u32);
    let atlas = GlyphAtlas::default();

    // Place a huge block of 2,000 horizontal-sliding narrow header chips (`dx = -8`, `y in [4..36]`,
    // < 4% of viewport — too small vertically for a horizontal blit, so `(-8, 0)` is rejected)
    // BEFORE a valid 320-instance vertical scroll pane (`dy = -20`, `[80..1200, 60..700]`, ~78% of
    // viewport). The 32 stratified samples land overwhelmingly on the 2,000 horizontal chips (`dy == 0`,
    // zero vertical samples). Post-diff planning must STILL run `Axis::Vertical` and emit the valid
    // `(0, -20)` vertical `ScrollBlit`!
    let build = |chip_dx: f32, scroll_y: f32| -> Vec<Instance> {
        let chip_clip = [0.0, 0.0, 1280.0, 28.0];
        let vp_clip = [80.0, 60.0, 1200.0, 700.0];
        let mut out = Vec::with_capacity(2_800);
        out.push(mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP));
        // 2,400 tiny header chips shifting horizontally by `chip_dx` in a single 14 px top strip
        // (< MIN_BLIT_DIM = 32 px high, < 2% viewport area) so stratified samples see horizontal
        // motion only while `(-8, 0)` fails `MIN_BLIT_DIM` and `Axis::Vertical` must still run.
        for i in 0..2_400usize {
            let x = 20.0 + (i % 120) as f32 * 10.0 + chip_dx;
            out.push(mk_glyph(x, 6.0, 50_000.0 + i as f32, chip_clip));
        }
        // Valid vertical scrolling pane (32 rows × 10 glyphs = 320 instances) covering 78% of viewport.
        for row in 0..34usize {
            let y = 60.0 + row as f32 * 20.0 - scroll_y;
            if y + 20.0 <= 60.0 || y >= 700.0 {
                continue;
            }
            for col in 0..10usize {
                out.push(mk_glyph(100.0 + col as f32 * 108.0, y + 3.0, (row * 32 + col) as f32, vp_clip));
            }
        }
        out
    };

    let f0 = build(0.0, 0.0);
    let f1 = build(-8.0, 20.0);

    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &f0, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    let p1 = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f0), &f1, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    let InlinePlan::ScrollBlit { blit, .. } = p1.plan else {
        panic!(
            "valid vertical scroll must still succeed when 32 stratified samples land on horizontal header chrome, got {:?}",
            p1.plan,
        );
    };
    assert_eq!(blit.delta(), (0, -20));
}

#[test]
fn tested_deltas_preserve_multiple_rejections_and_allow_wider_full_scan_vote_rect() {
    let size = (1920u32, 1040u32);

    // Part (a): Two rejected hints must NEVER overwrite the first rejection and re-run it via `vote_axis`.
    // Interleave `[1 × (-16, 0), 3 × (-8, 0)]` across 400 rounds (`400` glyphs at `-16`, `1,200`
    // glyphs at `-8`) so `collect_hinted_vote_rect` reaches ALL voters for BOTH `(-8, 0)` and
    // `(-16, 0)` well inside the 1,024-probe budget, paired with 43 unmatched bars (> 45% dirty)
    // forcing both candidates to run and fail inside `plan_scroll_for_delta`.
    let build_two_rejected = |dx1: f32, dx2: f32, flip_bars: bool| -> Vec<Instance> {
        let mut out = Vec::with_capacity(1_700);
        let clip1 = [20.0, 0.0, 520.0, 1040.0];
        let clip2 = [540.0, 0.0, 1000.0, 1040.0];
        for r in 0..400usize {
            out.push(mk_glyph(
                564.0 + (r % 20) as f32 * 20.0 + dx2,
                20.0 + (r / 20) as f32 * 48.0,
                5_000.0 + r as f32,
                clip2,
            ));
            for k in 0..3usize {
                let i = r * 3 + k;
                out.push(mk_glyph(
                    40.0 + (i % 40) as f32 * 11.0 + dx1,
                    20.0 + (i / 40) as f32 * 32.0,
                    1_000.0 + i as f32,
                    clip1,
                ));
            }
        }
        let clip_b = [1020.0, 0.0, 1920.0, 1040.0];
        let bar_fill = if flip_bars { [0.65, 0.25, 0.30, 1.0] } else { [0.20, 0.25, 0.30, 1.0] };
        for row in 0..43usize {
            out.push(mk_rect(1020.0, 4.0 + row as f32 * 24.0, 896.0, 12.0, bar_fill, clip_b));
        }
        out
    };
    let a0 = build_two_rejected(0.0, 0.0, false);
    let a1 = build_two_rejected(-8.0, -16.0, true);

    // Pre-diff tests `(-8, 0)` and records its exact rejected `(delta, vote_rect)`.
    let mut s_pre = scroll::ScrollScratch::default();
    let scroll::HintedScrollOutcome::RejectedAfterDelta(vote_rect_neg8) =
        scroll::plan_scroll_hinted(&a0, &a1, 0, 0, -8, 0, size, &[], &mut s_pre)
    else {
        panic!("expected (-8, 0) to run plan_scroll_for_delta and return RejectedAfterDelta");
    };
    assert_eq!(s_pre.delta_plan_calls, 1);

    let mut ctx = scroll::ScrollPlanContext::default();
    ctx.record_tested((-8, 0), vote_rect_neg8);
    let mut s = scroll::ScrollScratch::default();
    let res = scroll::plan_scroll_with_context(&a0, &a1, size, &[], 0, Some((-16, 0)), ctx, &mut s);
    assert!(res.is_none(), "both (-16, 0) and (-8, 0) must be rejected on >45% dirty bars");
    // `(-16, 0)` actually ran `plan_scroll_for_delta` once, and `(-8, 0)` from `vote_axis`
    // matched the recorded `((-8, 0), vote_rect_neg8)` and was NOT re-run!
    assert_eq!(
        s.delta_plan_calls, 1,
        "second rejected hint (-16, 0) must run once and must not overwrite first rejection (-8, 0) (got {} calls)",
        s.delta_plan_calls,
    );

    // Part (b): A failed hinted vote-rect collection (`NoCandidate`, where `plan_scroll_for_delta`
    // never ran) must NOT record the delta as tested or suppress a valid `vote_axis` candidate!
    let size_v = (1280u32, 720u32);
    let vp_clip = [160.0, 48.0, 1260.0, 700.0];
    let build_delayed_scroll = |scroll_y: f32, tag_offset: f32| -> Vec<Instance> {
        let mut out = Vec::with_capacity(1_800);
        out.push(mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP));
        let badge_clip = [4.0, 4.0, 44.0, 44.0];
        for i in 0..600usize {
            out.push(mk_glyph(
                6.0 + (i % 4) as f32 * 8.0,
                6.0 + ((i / 4) % 4) as f32 * 8.0,
                tag_offset + i as f32,
                badge_clip,
            ));
        }
        for row in 0..30usize {
            let y = 48.0 + row as f32 * 24.0 - scroll_y;
            if y + 24.0 <= 48.0 || y >= 700.0 {
                continue;
            }
            for col in 0..24usize {
                out.push(mk_glyph(180.0 + col as f32 * 44.0, y + 3.0, 20_000.0 + (row * 32 + col) as f32, vp_clip));
            }
        }
        out
    };
    let d0 = build_delayed_scroll(0.0, 100.0);
    let d1 = build_delayed_scroll(24.0, 50_000.0);

    let mut s_hint = scroll::ScrollScratch::default();
    let outcome = scroll::plan_scroll_hinted(&d0, &d1, 1, 0, 0, -24, size_v, &[], &mut s_hint);
    assert!(
        matches!(outcome, scroll::HintedScrollOutcome::NoCandidate),
        "long unmatched prefix must yield NoCandidate before running plan_scroll_for_delta",
    );
    assert_eq!(s_hint.delta_plan_calls, 0);

    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &d0, size_v, CLEAR, 1, GlyphAtlas::default(), [0.0; 2], true, &[], &[], 0, true, false,
    );
    let planned = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&d0), &d1, size_v, CLEAR, 1, GlyphAtlas::default(), [0.0; 2], true, &[], &[], 0, true, false,
    );
    let InlinePlan::ScrollBlit { blit, .. } = planned.plan else {
        panic!(
            "failed hinted vote-rect collection (NoCandidate) must not suppress valid vote_axis ScrollBlit, got {:?}",
            planned.plan,
        );
    };
    assert_eq!(blit.delta(), (0, -24));

    // Part (c): Narrow-strip counterexample — 8 matching glyphs in a `< MIN_BLIT_DIM` (14 px tall)
    // strip followed by an unmatched corner badge that exhausts the 1,024-probe resync budget
    // before an index-shifted virtualized vertical list for the SAME delta `(0, -24)`.
    // Pre-diff `plan_scroll_hinted` runs `plan_scroll_for_delta` on the narrow `vote_rect` and
    // rejects it (`MIN_BLIT_DIM`), returning `RejectedAfterDelta(narrow_rect)`. Because
    // `ScrollPlanContext` keys rejections by BOTH `(dx, dy)` and `vote_rect`, post-diff `vote_axis`
    // produces the strictly wider full-screen `vote_rect` for `(0, -24)` and STILL succeeds with
    // `InlinePlan::ScrollBlit`!
    let build_narrow_plus_badge_scroll = |scroll_y: f32, tag_offset: f32| -> Vec<Instance> {
        let mut out = Vec::with_capacity(1_200);
        out.push(mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP));
        // 8 matching glyphs in a single 12 px tall row (`y = 84 -> 60`, height 14 px < MIN_BLIT_DIM = 32).
        for col in 0..8usize {
            out.push(mk_glyph(
                180.0 + col as f32 * 24.0,
                84.0 - scroll_y,
                70_000.0 + col as f32,
                vp_clip,
            ));
        }
        // 60 unmatched corner-badge glyphs (`[4..44, 4..44]`, < 0.2% of viewport): with `votes == 8`,
        // `win == 32` consumes 96 probes/step and exhausts `MAX_HINT_RESYNC_PROBES` (1,024) in 11
        // steps before reaching the index-shifted virtualized list below.
        let badge_clip = [4.0, 4.0, 44.0, 44.0];
        for i in 0..60usize {
            out.push(mk_glyph(
                6.0 + (i % 4) as f32 * 8.0,
                6.0 + ((i / 4) % 4) as f32 * 8.0,
                tag_offset + i as f32,
                badge_clip,
            ));
        }
        // Index-shifted virtualized vertical list (`30` rows × `36` cols = `1,008` visible glyphs,
        // row 0 exits and row 28 enters on `scroll_y = 24.0` -> index offset +36) covering > 70%
        // of the viewport.
        for row in 0..30usize {
            let y = 108.0 + row as f32 * 24.0 - scroll_y;
            if y + 24.0 <= 108.0 || y >= 700.0 {
                continue;
            }
            for col in 0..36usize {
                out.push(mk_glyph(
                    180.0 + col as f32 * 29.0,
                    y + 3.0,
                    80_000.0 + (row * 64 + col) as f32,
                    vp_clip,
                ));
            }
        }
        out
    };
    let n0 = build_narrow_plus_badge_scroll(0.0, 200.0);
    let n1 = build_narrow_plus_badge_scroll(24.0, 90_000.0);

    let mut s_narrow = scroll::ScrollScratch::default();
    let scroll::HintedScrollOutcome::RejectedAfterDelta(narrow_rect) =
        scroll::plan_scroll_hinted(&n0, &n1, 1, 0, 0, -24, size_v, &[], &mut s_narrow)
    else {
        panic!("narrow 8-glyph strip + long badge must reject inside plan_scroll_for_delta");
    };
    assert_eq!(s_narrow.delta_plan_calls, 1);
    assert!(
        narrow_rect[3] - narrow_rect[1] < 32,
        "truncated hinted vote_rect must be narrower than MIN_BLIT_DIM (got {narrow_rect:?})",
    );

    let mut dmg_n = Damage::default();
    let _ = dmg_n.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &n0, size_v, CLEAR, 1, GlyphAtlas::default(), [0.0; 2], true, &[], &[], 0, true, false,
    );
    let planned_n = dmg_n.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&n0), &n1, size_v, CLEAR, 1, GlyphAtlas::default(), [0.0; 2], true, &[], &[], 0, true, false,
    );
    let InlinePlan::ScrollBlit { blit: blit_n, .. } = planned_n.plan else {
        panic!(
            "rejected narrow hinted vote_rect must not suppress wider full-scan ScrollBlit for same delta, got {:?}",
            planned_n.plan,
        );
    };
    assert_eq!(blit_n.delta(), (0, -24));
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

#[test]
fn trimmed_vote_axis_early_filter_postplan_gate_and_suffix_occluder_veto() {
    let size = (1280u32, 720u32);
    let atlas = GlyphAtlas::default();
    let vp_clip = [80.0, 60.0, 1200.0, 660.0];

    // 1. Trimmed `vote_axis` with 500 identical prefix + 500 identical suffix instances matches
    //    the un-padded scroll plan bit-for-bit.
    let build_scroll = |scroll_y: f32, pad: bool| -> Vec<Instance> {
        let mut out = Vec::new();
        out.push(mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP));
        if pad {
            for k in 0..500usize {
                out.push(mk_glyph((k % 80) as f32 * 14.0, (k / 80) as f32 * 8.0, 10_000.0 + k as f32, NO_CLIP));
            }
        }
        for row in 0..24usize {
            let y = 60.0 + row as f32 * 24.0 - scroll_y;
            if y + 24.0 <= 60.0 || y >= 660.0 { continue; }
            for col in 0..8usize {
                out.push(mk_glyph(100.0 + col as f32 * 130.0, y + 4.0, (row * 16 + col) as f32, vp_clip));
            }
        }
        if pad {
            for k in 0..500usize {
                out.push(mk_glyph((k % 80) as f32 * 14.0, 668.0 + (k / 80) as f32 * 8.0, 20_000.0 + k as f32, NO_CLIP));
            }
        }
        out
    };
    let (u0, u1) = (build_scroll(0.0, false), build_scroll(24.0, false));
    let (p0, p1) = (build_scroll(0.0, true), build_scroll(24.0, true));
    let mut su = scroll::ScrollScratch::default();
    let mut sp_s = scroll::ScrollScratch::default();
    let ru = scroll::plan_scroll(&u0, &u1, size, &[], 0, None, &mut su).expect("unpadded");
    let rp = scroll::plan_scroll(&p0, &p1, size, &[], 0, None, &mut sp_s).expect("padded");
    assert_eq!((ru.blit, ru.draw, ru.present), (rp.blit, rp.draw, rp.present));

    // 2. `vote_axis` filters out `>= 8` candidates smaller than `MIN_BLIT_DIM` (32 px) or `< 1/6`
    //    viewport area before calling `plan_scroll_for_delta` (`delta_plan_calls == 0`).
    let mut t0 = vec![mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP)];
    let mut t1 = t0.clone();
    for k in 0..16usize {
        t0.push(mk_glyph(40.0 + k as f32 * 10.0, 100.0, 30_000.0 + k as f32, NO_CLIP));
        t1.push(mk_glyph(40.0 + k as f32 * 10.0 + 16.0, 100.0, 30_000.0 + k as f32, NO_CLIP));
    }
    let mut st = scroll::ScrollScratch::default();
    assert!(scroll::plan_scroll(&t0, &t1, size, &[], 0, None, &mut st).is_none());
    assert_eq!(st.delta_plan_calls, 0, "tiny < MIN_BLIT_DIM candidate must be filtered before plan_scroll_for_delta");

    // Larger-area (< 1/6 viewport, e.g. 200x200 = 40k < 153.6k) candidate also rejected early.
    let mut m0 = vec![mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP)];
    let mut m1 = m0.clone();
    for k in 0..16usize {
        let (x, y) = (100.0 + (k % 4) as f32 * 50.0, 100.0 + (k / 4) as f32 * 50.0);
        m0.push(mk_glyph(x, y, 40_000.0 + k as f32, NO_CLIP));
        m1.push(mk_glyph(x, y + 16.0, 40_000.0 + k as f32, NO_CLIP));
    }
    let mut sm = scroll::ScrollScratch::default();
    assert!(scroll::plan_scroll(&m0, &m1, size, &[], 0, None, &mut sm).is_none());
    assert_eq!(sm.delta_plan_calls, 0, "< 1/6 viewport candidate must be filtered before plan_scroll_for_delta");

    // 3. Unhinted bounded `InlineArea::Rects` non-scroll frame (`~30%` damage, `>= 64` changed)
    //    skips `vote_axis` (`vote_axis_calls == 0`), while hinted/All-or-Many still allow it.
    let mut r0 = vec![mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP)];
    let mut r1 = r0.clone();
    let box_clip = [0.0, 0.0, 640.0, 400.0]; // 256k / 921.6k = ~27.8% (in [16.7%, 60%))
    for k in 0..80usize {
        let (x, y) = (10.0 + (k % 10) as f32 * 60.0, 10.0 + (k / 10) as f32 * 45.0);
        r0.push(mk_rect(x, y, 50.0, 35.0, [0.2, 0.3, 0.4, 1.0], box_clip));
        r1.push(mk_rect(x, y, 50.0, 35.0, [0.5, 0.3, 0.4, 1.0], box_clip));
    }
    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &r0, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    dmg.scroll.vote_axis_calls = 0;
    let out = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&r0), &r1, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    assert!(matches!(out.plan, InlinePlan::Part { .. }));
    assert_eq!(dmg.scroll.vote_axis_calls, 0, "unhinted bounded Rects non-scroll must skip vote_axis");
    // Control: with scrolling_hint = true on the same >= 1/6-viewport Rects frame, vote_axis still runs.
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(Some(&r0), &r1, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true);
    assert!(dmg.scroll.vote_axis_calls > 0, "hinted bounded Rects frame must still probe vote_axis");

    // 4. Disjoint opaque suffix occluders (e.g. a footer below `sp.blit.dst`) fast-accept without
    //    running `classify_changed`, while an interior suffix occluder intersecting `sp.blit.dst`
    //    still vetoes `FastAccept` and emits `ScrollBlit` post-diff when it wins.
    let mut base0 = vec![mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP)];
    let mut base1 = base0.clone();
    let full_clip = [0.0, 0.0, 1280.0, 640.0];
    for row in 0..20usize {
        for col in 0..6usize {
            let x = 20.0 + col as f32 * 200.0;
            let y0 = 24.0 + row as f32 * 30.0;
            base0.push(mk_rect(x, y0, 180.0, 24.0, [0.2 + (row as f32) * 0.02, 0.3, 0.5, 1.0], full_clip));
            base1.push(mk_rect(x, y0 - 24.0, 180.0, 24.0, [0.2 + (row as f32) * 0.02, 0.3, 0.5, 1.0], full_clip));
        }
    }
    let footer = mk_rect(0.0, 640.0, 1280.0, 80.0, [0.1, 0.1, 0.1, 1.0], NO_CLIP);
    let (mut f0, mut f1) = (base0.clone(), base1.clone());
    f0.push(footer);
    f1.push(footer);
    let mut sf = scroll::ScrollScratch::default();
    let sp = scroll::plan_scroll(&f0, &f1, size, &[], 0, Some((0, -24)), &mut sf).expect("footer scroll");
    assert!(scroll::should_fast_accept_scroll(&sp, &f1[1..f1.len() - 1], 0, -24, size, true));
    let mut dmg_f = Damage::default();
    let _ = dmg_f.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &f0, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    let pf = dmg_f.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f0), &f1, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );
    assert!(
        dmg_f.scratch.suffix_occluders.is_empty()
            && dmg_f.scratch.diffs.is_empty()
            && dmg_f.scratch.counts_len() == 0,
        "disjoint footer occluder must fast-accept without running classify_changed",
    );
    assert!(matches!(pf.plan, InlinePlan::ScrollBlit { .. }), "disjoint footer scroll must emit ScrollBlit, got {:?}", pf.plan);

    let badge = mk_rect(560.0, 260.0, 160.0, 120.0, [0.1, 0.1, 0.1, 1.0], NO_CLIP);
    let (mut b0, mut b1) = (base0, base1);
    b0.push(badge);
    b1.push(badge);
    let mut sb = scroll::ScrollScratch::default();
    let sp_b = scroll::plan_scroll(&b0, &b1, size, &[], 0, Some((0, -24)), &mut sb).expect("badge scroll");
    assert!(scroll::should_fast_accept_scroll(&sp_b, &b1[1..b1.len() - 1], 0, -24, size, true));
    let mut dmg_b = Damage::default();
    let _ = dmg_b.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &b0, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    let pb = dmg_b.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&b0), &b1, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );
    assert!(
        !dmg_b.scratch.suffix_occluders.is_empty()
            && (!dmg_b.scratch.diffs.is_empty() || dmg_b.scratch.counts_len() > 0),
        "overlapping interior suffix occluder must veto pre-diff FastAccept and run classify_changed",
    );
    assert!(matches!(pb.plan, InlinePlan::ScrollBlit { .. }), "badge occluder scroll must still emit ScrollBlit post-diff, got {:?}", pb.plan);
}

#[test]
fn trimmed_vote_axis_suppresses_stationary_prefix_edge_twins() {
    let size = (1280u32, 720u32);
    let twin_clip = [0.0, 0.0, 500.0, 720.0];
    let legit_clip = [520.0, 0.0, 1230.0, 720.0];
    let margin_clip = [1240.0, 0.0, 1280.0, 720.0];

    let mut old = vec![mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP)];
    // Unrelated prefix entries stay excluded by the Bloom prefilter + sorted lookup.
    for k in 0..16usize {
        old.push(mk_glyph(1250.0, 10.0 + k as f32 * 8.0, 70_000.0 + k as f32, margin_clip));
    }
    // 9 stationary prefix twins sitting at the shifted destination (`y - 24`) of the 9 middle
    // decoys below; without edge-twin suppression those 9 decoys would vote for `(0, -24)` across
    // ~202k px (> 1/6 viewport) and outvote the 8 legitimate `(0, 40)` movers.
    for k in 0..9usize {
        let x = 20.0 + (k % 3) as f32 * 200.0;
        let y = 80.0 + (k / 3) as f32 * 240.0;
        old.push(mk_glyph(x, y - 24.0, 50_000.0 + k as f32, twin_clip));
    }
    let mut new = old.clone();

    // 9 decoy middle items: `old_mid` at `y`, `new_mid` at `y - 24` (identical to prefix twin).
    for k in 0..9usize {
        let x = 20.0 + (k % 3) as f32 * 200.0;
        let y = 80.0 + (k / 3) as f32 * 240.0;
        old.push(mk_glyph(x, y, 50_000.0 + k as f32, twin_clip));
        new.push(mk_glyph(x, y - 24.0, 50_000.0 + k as f32, twin_clip));
    }
    // 8 legitimate middle movers with `dy = +40` across ~330k px (> 1/6 viewport) and no twin.
    for k in 0..8usize {
        let x = 540.0 + (k % 4) as f32 * 220.0;
        let y = 80.0 + (k / 4) as f32 * 480.0;
        old.push(mk_glyph(x, y, 60_000.0 + k as f32, legit_clip));
        new.push(mk_glyph(x, y + 40.0, 60_000.0 + k as f32, legit_clip));
    }

    let mut s = scroll::ScrollScratch::default();
    let plan = scroll::plan_scroll(&old, &new, size, &[], 0, None, &mut s)
        .expect("8 legitimate movers must win once 9 stationary prefix twins are suppressed");
    assert_eq!(plan.blit.delta(), (0, 40));
}

#[test]
fn trimmed_vote_axis_accepts_old_mid_below_min_with_matching_prefix_voter() {
    let size = (1280u32, 720u32);
    let bg = mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP);
    let edge_voter = mk_glyph(20.0, 80.0, 80_000.0, NO_CLIP);

    // Prefix length 2 (`bg`, `edge_voter`), leaving `old_mid.len() == 7 < MIN_SCROLL_VOTES` while
    // `old.len() == 9 >= MIN_SCROLL_VOTES`. The 8th `new_mid` item matches `edge_voter` at `dy = 40`.
    let mut old = vec![bg, edge_voter];
    let mut new = vec![bg, edge_voter, mk_glyph(20.0, 120.0, 80_000.0, NO_CLIP)];
    for k in 1..8usize {
        let x = 200.0 + ((k - 1) % 4) as f32 * 300.0;
        let y = 200.0 + ((k - 1) / 4) as f32 * 400.0;
        old.push(mk_glyph(x, y, 80_000.0 + k as f32, NO_CLIP));
        new.push(mk_glyph(x, y + 40.0, 80_000.0 + k as f32, NO_CLIP));
    }

    let mut s = scroll::ScrollScratch::default();
    let plan = scroll::plan_scroll(&old, &new, size, &[], 0, None, &mut s)
        .expect("7 old_mid movers + 1 matching old-prefix voter must reach 8 votes");
    let ref_plan = scroll::plan_scroll_full_scan_reference(&old, &new, size, &[])
        .expect("full-scan reference must also accept 7 + 1 votes");
    assert_eq!(plan.blit.delta(), (0, 40));
    assert_eq!((plan.blit, plan.draw, plan.present), (ref_plan.blit, ref_plan.draw, ref_plan.present));
}

#[test]
fn fractional_shift_skips_vote_axis_and_backoff_resets_on_scroll_blit() {
    let size = (1280u32, 720u32);
    let atlas = GlyphAtlas::default();
    let vp_clip = [0.0, 0.0, 1280.0, 720.0];

    let mut frac0 = vec![mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP)];
    let mut frac1 = frac0.clone();
    for k in 0..120usize {
        let (x, y) = (20.0 + (k % 10) as f32 * 100.0, 40.0 + (k / 10) as f32 * 40.0);
        frac0.push(mk_glyph(x, y, 1_000.0 + k as f32, vp_clip));
        frac1.push(mk_glyph(x, y - 12.25, 1_000.0 + k as f32, vp_clip));
    }
    assert_eq!(
        scroll::detect_fast_scroll_delta_probe(&frac0, &frac1, 1, 0, size),
        scroll::FastScrollDelta::FractionalShift,
    );
    assert_eq!(scroll::detect_fast_scroll_delta(&frac0, &frac1, 1, 0, size), None);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &frac0, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    dmg.scroll.vote_axis_calls = 0;
    let pf = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&frac0), &frac1, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );
    assert!(!matches!(pf.plan, InlinePlan::ScrollBlit { .. }));
    assert_eq!(dmg.scroll.vote_axis_calls, 0, "fractional shift must skip vote_axis");

    // Non-scroll bounded `~28%` frames with `scrolling_hint = true` probe twice, then back off 4, 8, 16.
    let mut r0 = vec![mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP)];
    let mut r1 = r0.clone();
    let box_clip = [0.0, 0.0, 640.0, 400.0];
    for k in 0..80usize {
        let (x, y) = (10.0 + (k % 10) as f32 * 60.0, 10.0 + (k / 10) as f32 * 45.0);
        r0.push(mk_rect(x, y, 50.0, 35.0, [0.2, 0.3, 0.4, 1.0], box_clip));
        r1.push(mk_rect(x, y, 50.0, 35.0, [0.5, 0.3, 0.4, 1.0], box_clip));
    }
    let step_fail = |dmg: &mut Damage, flip: bool| -> usize {
        let before = dmg.scroll.vote_axis_calls;
        let (prev, next) = if flip { (&r1, &r0) } else { (&r0, &r1) };
        let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
            Some(prev), next, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
        );
        dmg.scroll.vote_axis_calls - before
    };
    assert_eq!(step_fail(&mut dmg, false), 2);
    assert_eq!(step_fail(&mut dmg, true), 2);
    for (idx, skip) in [(2usize, 4usize), (6, 8), (14, 16)] {
        for k in 0..skip {
            assert_eq!(step_fail(&mut dmg, (idx + k) % 2 == 1), 0, "cooldown skip {skip} step {k}");
        }
        assert_eq!(step_fail(&mut dmg, (idx + skip) % 2 == 1), 2, "probe after skip {skip}");
    }

    // A clean integer vertical ScrollBlit still succeeds mid-cooldown via O(1) preplan, resets
    // backoff, and pins `vote_axis` to the vertical axis (1 call) on the next hinted non-scroll.
    let mut s0 = vec![mk_rect(0.0, 0.0, 1280.0, 720.0, CLEAR, NO_CLIP)];
    let mut s1 = s0.clone();
    let scroll_clip = [0.0, 0.0, 1280.0, 640.0];
    for row in 0..20usize {
        for col in 0..6usize {
            let (x, y) = (20.0 + col as f32 * 200.0, 24.0 + row as f32 * 30.0);
            s0.push(mk_rect(x, y, 180.0, 24.0, [0.2 + (row as f32) * 0.02, 0.3, 0.5, 1.0], scroll_clip));
            s1.push(mk_rect(x, y - 24.0, 180.0, 24.0, [0.2 + (row as f32) * 0.02, 0.3, 0.5, 1.0], scroll_clip));
        }
    }
    let ps = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&s0), &s1, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, true,
    );
    assert!(matches!(ps.plan, InlinePlan::ScrollBlit { blit, .. } if blit.delta() == (0, -24)));
    assert_eq!(step_fail(&mut dmg, false), 1, "backoff must reset and vertical prev_delta must vote 1 axis");
    assert_eq!(step_fail(&mut dmg, true), 2, "failed pinned-axis vote must clear last_delta so next probe checks both axes");
    assert_eq!(step_fail(&mut dmg, false), 0);

    // `note_whole` and `reset` both clear backoff and pinned axis.
    dmg.note_whole(size, CLEAR, 1, atlas, [0.0; 2]);
    assert_eq!(step_fail(&mut dmg, false), 2);
    assert_eq!(step_fail(&mut dmg, true), 2);
    assert_eq!(step_fail(&mut dmg, false), 0);
    dmg.reset();
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &r0, size, CLEAR, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    assert_eq!(step_fail(&mut dmg, false), 2);
}
