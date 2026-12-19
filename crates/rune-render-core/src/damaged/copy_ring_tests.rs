//! Unit tests for [`CopyRing`] fail-closed ring-age sub-rect copy planning, bounds clamping,
//! area-threshold fallback, and pixel-exactness across 2-buffer and 3-buffer swap-chain rings.

#![forbid(unsafe_code)]

use super::*;

fn preserving(generation: u64, buffer_count: u8) -> CopyRingTarget {
    CopyRingTarget::Preserving {
        generation,
        buffer_count,
    }
}

fn rects_of(plan: CopyPlan) -> Vec<[u32; 4]> {
    match plan {
        CopyPlan::Whole => panic!("expected CopyPlan::SubRects, got CopyPlan::Whole"),
        CopyPlan::SubRects(list) => list.to_vec(),
    }
}

#[test]
fn three_buffer_ring_seeds_first_three_frames_whole_then_copies_union_of_frames_2_to_4() {
    let mut ring = CopyRing::default();
    let target = preserving(1, 3);
    let size = (1920, 1080);

    let r1 = [10, 10, 20, 20];
    let r2 = [100, 20, 24, 24];
    let r3 = [300, 40, 16, 16];
    let r4 = [500, 60, 14, 14];
    let r5 = [700, 80, 18, 18];

    // Frames 1..=3 seed all 3 swap-chain back buffers with full-frame copies.
    assert_eq!(ring.plan_copy(target, size, true, &[r1]), CopyPlan::Whole);
    assert_eq!(ring.seeded_frames(), 1);
    assert!(!ring.is_seeded());

    assert_eq!(ring.plan_copy(target, size, true, &[r2]), CopyPlan::Whole);
    assert_eq!(ring.seeded_frames(), 2);
    assert!(!ring.is_seeded());

    assert_eq!(ring.plan_copy(target, size, true, &[r3]), CopyPlan::Whole);
    assert_eq!(ring.seeded_frames(), 3);
    assert!(ring.is_seeded());

    // Frame 4 lands on back buffer 0 (seeded at frame 1): copies union of frames 2..=4 (not r1).
    let f4 = rects_of(ring.plan_copy(target, size, true, &[r4]));
    assert_eq!(f4, vec![r2, r3, r4]);

    // Frame 5 lands on back buffer 1 (seeded at frame 2): copies union of frames 3..=5 (not r2).
    let f5 = rects_of(ring.plan_copy(target, size, true, &[r5]));
    assert_eq!(f5, vec![r3, r4, r5]);
}

#[test]
fn two_buffer_ring_seeds_first_two_frames_whole_then_copies_union_of_last_two() {
    let mut ring = CopyRing::default();
    let target = preserving(7, 2);
    let size = (800, 600);

    let r1 = [0, 0, 10, 10];
    let r2 = [50, 20, 12, 12];
    let r3 = [100, 40, 14, 14];
    let r4 = [150, 60, 16, 16];

    assert_eq!(ring.plan_copy(target, size, true, &[r1]), CopyPlan::Whole);
    assert_eq!(ring.plan_copy(target, size, true, &[r2]), CopyPlan::Whole);
    assert_eq!(rects_of(ring.plan_copy(target, size, true, &[r3])), vec![r2, r3]);
    assert_eq!(rects_of(ring.plan_copy(target, size, true, &[r4])), vec![r3, r4]);
}

#[test]
fn stationary_spinner_coalesces_across_ring_into_single_subrect() {
    let mut ring = CopyRing::default();
    let target = preserving(3, 3);
    let size = (1920, 1080);
    let spinner = [950, 530, 14, 14];

    for _ in 0..3 {
        assert_eq!(ring.plan_copy(target, size, true, &[spinner]), CopyPlan::Whole);
    }
    for _ in 0..10 {
        assert_eq!(
            rects_of(ring.plan_copy(target, size, true, &[spinner])),
            vec![spinner],
            "identical dirty rects across 3 ring slots must coalesce to 1 copy",
        );
    }
}

#[test]
fn resize_generation_change_and_whole_frame_reset_seeding() {
    let mut ring = CopyRing::default();
    let target = preserving(1, 3);
    let size = (1000, 800);
    let r = [20, 20, 16, 16];

    // Seed and confirm sub-rect mode is active.
    for _ in 0..3 {
        assert_eq!(ring.plan_copy(target, size, true, &[r]), CopyPlan::Whole);
    }
    assert_eq!(rects_of(ring.plan_copy(target, size, true, &[r])), vec![r]);

    // 1. Resize resets seeding: next 3 frames must copy whole, frame 4 resumes sub-rects.
    let resized = (1280, 720);
    let a = [10, 10, 10, 10];
    let b = [40, 10, 10, 10];
    let c = [70, 10, 10, 10];
    let d = [100, 10, 10, 10];
    assert_eq!(ring.plan_copy(target, resized, true, &[a]), CopyPlan::Whole);
    assert_eq!(ring.seeded_frames(), 1);
    assert_eq!(ring.plan_copy(target, resized, true, &[b]), CopyPlan::Whole);
    assert_eq!(ring.plan_copy(target, resized, true, &[c]), CopyPlan::Whole);
    assert_eq!(rects_of(ring.plan_copy(target, resized, true, &[d])), vec![b, c, d]);

    // 2. Swap-chain generation change (reconfigure / rebind) resets seeding.
    let gen2 = preserving(2, 3);
    assert_eq!(ring.plan_copy(gen2, resized, true, &[a]), CopyPlan::Whole);
    assert_eq!(ring.seeded_frames(), 1);
    assert_eq!(ring.plan_copy(gen2, resized, true, &[b]), CopyPlan::Whole);
    assert_eq!(ring.plan_copy(gen2, resized, true, &[c]), CopyPlan::Whole);
    assert_eq!(rects_of(ring.plan_copy(gen2, resized, true, &[d])), vec![b, c, d]);

    // 3. Buffer-count change (3 -> 2) resets seeding.
    let two_buf = preserving(2, 2);
    assert_eq!(ring.plan_copy(two_buf, resized, true, &[a]), CopyPlan::Whole);
    assert_eq!(ring.seeded_frames(), 1);
    assert_eq!(ring.plan_copy(two_buf, resized, true, &[b]), CopyPlan::Whole);
    assert_eq!(rects_of(ring.plan_copy(two_buf, resized, true, &[c])), vec![b, c]);

    // 4. Whole redraw (`partial == false`) clears history and re-seeds the other back buffers:
    //    frame W copies whole to BB_k (`seeded = 1`), frames W+1..W+2 copy whole to the remaining
    //    2 back buffers, and frame W+3 copies union of W+1..=W+3.
    let target3 = preserving(5, 3);
    for _ in 0..3 {
        assert_eq!(ring.plan_copy(target3, resized, true, &[a]), CopyPlan::Whole);
    }
    assert_eq!(rects_of(ring.plan_copy(target3, resized, true, &[a])), vec![a]);

    assert_eq!(ring.plan_copy(target3, resized, false, &[a]), CopyPlan::Whole);
    assert_eq!(ring.seeded_frames(), 1);
    assert_eq!(ring.plan_copy(target3, resized, true, &[b]), CopyPlan::Whole);
    assert_eq!(ring.seeded_frames(), 2);
    assert_eq!(ring.plan_copy(target3, resized, true, &[c]), CopyPlan::Whole);
    assert_eq!(ring.seeded_frames(), 3);
    assert_eq!(rects_of(ring.plan_copy(target3, resized, true, &[d])), vec![b, c, d]);

    // 5. Explicit `reset()` (unarmed / failed / disarmed draw) requires all 3 frames whole again.
    ring.reset();
    assert_eq!(ring.seeded_frames(), 0);
    assert_eq!(ring.plan_copy(target3, resized, true, &[a]), CopyPlan::Whole);
    assert_eq!(ring.plan_copy(target3, resized, true, &[b]), CopyPlan::Whole);
    assert_eq!(ring.plan_copy(target3, resized, true, &[c]), CopyPlan::Whole);
    assert_eq!(rects_of(ring.plan_copy(target3, resized, true, &[d])), vec![b, c, d]);
}

#[test]
fn large_area_at_or_above_60_percent_collapses_to_single_whole_copy_and_recovers_after_aging() {
    let mut ring = CopyRing::default();
    let target = preserving(1, 3);
    let size = (100, 100); // viewport = 10_000 px; 60% = 6_000 px
    let small = [0, 0, 10, 10];

    for _ in 0..3 {
        assert_eq!(ring.plan_copy(target, size, true, &[small]), CopyPlan::Whole);
    }

    // Strictly below 60% (`5_900 px` = 59%): stays SubRects.
    let under_60 = [0, 0, 100, 59];
    assert_eq!(
        rects_of(ring.plan_copy(target, size, true, &[under_60])),
        vec![under_60],
    );

    // Exactly 60% (`6_000 px`): stays SubRects (matching `damage::exceeds_most_pct`'s `> 60%`).
    let exact_60 = [0, 0, 100, 60];
    assert_eq!(
        rects_of(ring.plan_copy(target, size, true, &[exact_60])),
        vec![exact_60],
    );

    // Strictly above 60% (`6_100 px` = 61%): collapses to Whole.
    let over_60 = [0, 0, 100, 61];
    assert_eq!(ring.plan_copy(target, size, true, &[over_60]), CopyPlan::Whole);

    // Next 2 frames still have `over_60` in the 3-frame ring so the other 2 back buffers
    // also get Whole copies instead of risking stale pixels!
    assert_eq!(ring.plan_copy(target, size, true, &[small]), CopyPlan::Whole);
    assert_eq!(ring.plan_copy(target, size, true, &[small]), CopyPlan::Whole);

    // Once `over_60` ages out of the 3-frame ring (all 3 back buffers have seen it),
    // sub-rect copying resumes cleanly.
    assert_eq!(
        rects_of(ring.plan_copy(target, size, true, &[small])),
        vec![small],
    );

    // Two disjoint rects whose sum exceeds 60% (`3_500 + 3_500 = 7_000 px`) collapse to Whole.
    let top_band = [0, 0, 100, 35];
    let bot_band = [0, 65, 100, 35];
    assert_eq!(
        ring.plan_copy(target, size, true, &[top_band, bot_band]),
        CopyPlan::Whole,
    );
}

#[test]
fn non_preserving_and_invalid_targets_always_copy_whole() {
    let mut ring = CopyRing::default();
    let size = (1920, 1080);
    let r = [10, 10, 14, 14];

    // NonPreserving always copies whole and never seeds.
    for _ in 0..10 {
        assert_eq!(
            ring.plan_copy(CopyRingTarget::NonPreserving, size, true, &[r]),
            CopyPlan::Whole,
        );
        assert_eq!(ring.seeded_frames(), 0);
    }

    // Invalid generation (`0`), buffer_count (`0`, `1`, `MAX_RING_BUFFERS + 1`), or zero size
    // fail closed to Whole.
    let bad_targets = [
        preserving(0, 3),
        preserving(1, 0),
        preserving(1, 1),
        preserving(1, (MAX_RING_BUFFERS + 1) as u8),
    ];
    for bad in bad_targets {
        for _ in 0..5 {
            assert_eq!(ring.plan_copy(bad, size, true, &[r]), CopyPlan::Whole);
            assert_eq!(ring.seeded_frames(), 0);
        }
    }
    assert_eq!(ring.plan_copy(preserving(1, 3), (0, 100), true, &[r]), CopyPlan::Whole);
    assert_eq!(ring.plan_copy(preserving(1, 3), (100, 0), true, &[r]), CopyPlan::Whole);

    // Switching from seeded Preserving to NonPreserving resets seeding.
    let valid = preserving(1, 3);
    for _ in 0..3 {
        assert_eq!(ring.plan_copy(valid, size, true, &[r]), CopyPlan::Whole);
    }
    assert!(ring.is_seeded());
    assert_eq!(
        ring.plan_copy(CopyRingTarget::NonPreserving, size, true, &[r]),
        CopyPlan::Whole,
    );
    assert!(!ring.is_seeded());
}

#[test]
fn bounds_clamping_to_dst_size_and_empty_fail_closed() {
    let mut ring = CopyRing::default();
    let target = preserving(1, 2);
    let size = (200, 100);

    // Seed 2 buffers.
    assert_eq!(ring.plan_copy(target, size, true, &[[0, 0, 10, 10]]), CopyPlan::Whole);
    assert_eq!(ring.plan_copy(target, size, true, &[[190, 90, 50, 40]]), CopyPlan::Whole);

    // Frame 3: oversized rect crossing right/bottom edges + u32::MAX overflow + fully out-of-bounds
    // + zero-area rect -> all clamped strictly within `(200, 100)`.
    let plan = ring.plan_copy(
        target,
        size,
        true,
        &[
            [180, 80, u32::MAX, u32::MAX],
            [200, 0, 20, 20],
            [0, 100, 20, 20],
            [10, 10, 0, 10],
            [10, 10, 10, 0],
        ],
    );
    let rects = rects_of(plan);
    // Frame 2 clamped to `[190, 90, 10, 10]` is contained in frame 3 `[180, 80, 20, 20]`.
    assert_eq!(rects, vec![[180, 80, 20, 20]]);
    for [x, y, w, h] in rects {
        assert!(w > 0 && h > 0);
        assert!(x + w <= size.0 && y + h <= size.1);
    }

    // All-out-of-bounds or empty rect slice fails closed to Whole and resets seeding to 1.
    assert_eq!(
        ring.plan_copy(target, size, true, &[[200, 100, 10, 10], [5, 5, 0, 10]]),
        CopyPlan::Whole,
    );
    assert_eq!(ring.seeded_frames(), 1);
    assert_eq!(ring.plan_copy(target, size, true, &[]), CopyPlan::Whole);
    assert_eq!(ring.seeded_frames(), 1);
}

#[test]
fn overlapping_adjacent_and_more_than_max_rects_coalesce_disjointly() {
    let mut ring = CopyRing::default();
    let target = preserving(1, 3);
    let size = (1000, 1000);

    for _ in 0..3 {
        assert_eq!(ring.plan_copy(target, size, true, &[[0, 0, 4, 4]]), CopyPlan::Whole);
    }

    // Feed 12 disjoint small rects across 3 frames (exceeding MAX_RECTS = 8).
    let f1 = [[10, 10, 8, 8], [30, 10, 8, 8], [50, 10, 8, 8], [70, 10, 8, 8]];
    let f2 = [[10, 50, 8, 8], [30, 50, 8, 8], [50, 50, 8, 8], [70, 50, 8, 8]];
    let f3 = [[10, 90, 8, 8], [30, 90, 8, 8], [50, 90, 8, 8], [70, 90, 8, 8]];
    assert!(matches!(ring.plan_copy(target, size, true, &f1), CopyPlan::SubRects(_)));
    assert!(matches!(ring.plan_copy(target, size, true, &f2), CopyPlan::SubRects(_)));
    let merged = rects_of(ring.plan_copy(target, size, true, &f3));

    assert!(merged.len() <= MAX_RECTS);
    // Every input rect from frames f1..=f3 must be completely covered by some merged rect.
    for [ix, iy, iw, ih] in f1.into_iter().chain(f2).chain(f3) {
        let covered = merged.iter().any(|&[mx, my, mw, mh]| {
            mx <= ix && my <= iy && mx + mw >= ix + iw && my + mh >= iy + ih
        });
        assert!(covered, "input rect [{ix},{iy},{iw},{ih}] not covered by {merged:?}");
    }
    // Output rects must be pairwise disjoint.
    for a in 0..merged.len() {
        for b in a + 1..merged.len() {
            let ra = [merged[a][0], merged[a][1], merged[a][0] + merged[a][2], merged[a][1] + merged[a][3]];
            let rb = [merged[b][0], merged[b][1], merged[b][0] + merged[b][2], merged[b][1] + merged[b][3]];
            assert!(!rects_touch_or_overlap(ra, rb), "merged rects overlap: {ra:?} vs {rb:?}");
        }
    }
}

/// End-to-end software framebuffer simulation proving 100% pixel-exact parity between
/// `CopyRing` sub-rect copies and full-frame copies across both 2-buffer and 3-buffer
/// sequential swap chains through seeding, small moves, overlapping rects, >60% bursts,
/// whole redraws, priming `note_whole`, and mid-stream resizes.
#[test]
fn simulated_swapchain_ring_matches_kept_framebuffer_pixel_for_pixel() {
    for buffer_count in [2u8, 3u8] {
        let mut ring = CopyRing::default();
        let mut width = 64u32;
        let mut height = 48u32;
        let mut gen_id = 1u64;
        let mut kept = vec![0u32; (width * height) as usize];
        // Initialize back buffers with poison pixels (`0xDEAD_BEEF`) to catch ANY unseeded pixel!
        let mut swapchain = vec![vec![0xDEAD_BEEFu32; (width * height) as usize]; usize::from(buffer_count)];
        let mut bb_idx = 0usize;
        let mut subrect_frames = 0u32;

        let apply_copy = |src: &[u32], dst: &mut [u32], w: u32, h: u32, plan: CopyPlan| {
            match plan {
                CopyPlan::Whole => dst.copy_from_slice(src),
                CopyPlan::SubRects(rects) => {
                    for &[rx, ry, rw, rh] in rects.as_slice() {
                        assert!(rx + rw <= w && ry + rh <= h);
                        for y in ry..ry + rh {
                            let row = (y * w) as usize;
                            dst[row + rx as usize..row + (rx + rw) as usize]
                                .copy_from_slice(&src[row + rx as usize..row + (rx + rw) as usize]);
                        }
                    }
                }
            }
        };

        let paint_rect = |fb: &mut [u32], w: u32, h: u32, [rx, ry, rw, rh]: [u32; 4], color: u32| {
            let x1 = rx.saturating_add(rw).min(w);
            let y1 = ry.saturating_add(rh).min(h);
            for y in ry.min(h)..y1 {
                for x in rx.min(w)..x1 {
                    fb[(y * w + x) as usize] = color;
                }
            }
        };

        // Frame 0: priming whole draw directly to BB0.
        kept.fill(100);
        swapchain[bb_idx].copy_from_slice(&kept);
        ring.note_whole(preserving(gen_id, buffer_count), (width, height));
        assert_eq!(swapchain[bb_idx], kept);
        bb_idx = (bb_idx + 1) % usize::from(buffer_count);

        for frame in 1u32..=60 {
            // Mid-stream resize at frame 30 (with fresh poisoned swapchain buffers).
            if frame == 30 {
                width = 80;
                height = 40;
                gen_id += 1;
                kept = vec![frame * 17; (width * height) as usize];
                swapchain = vec![vec![0xBAD0_0000u32; (width * height) as usize]; usize::from(buffer_count)];
                bb_idx = 0;
            }

            let target = preserving(gen_id, buffer_count);
            let color = 0x1000 + frame;

            let (partial, rects): (bool, Vec<[u32; 4]>) = match frame {
                // Whole redraws (catch-up or full scene change).
                1 | 15 | 30 | 45 => {
                    kept.fill(color);
                    (false, vec![[0, 0, width, height]])
                }
                // Large >60% partial damage burst.
                22 => {
                    let big = [0, 0, width, (height * 3) / 4];
                    paint_rect(&mut kept, width, height, big, color);
                    (true, vec![big])
                }
                // Unarmed/reset fault injection right before frame 40.
                40 => {
                    ring.reset();
                    let r = [4, 4, 8, 8];
                    paint_rect(&mut kept, width, height, r, color);
                    (true, vec![r])
                }
                // Moving + overlapping + clamped partial damage rects.
                _ => {
                    let x = (frame * 7) % (width - 6);
                    let y = (frame * 5) % (height - 6);
                    let r1 = [x, y, 8, 8]; // may overhang right/bottom edge to test clamping
                    let r2 = [(frame * 3) % 20, 2, 5, 5];
                    paint_rect(&mut kept, width, height, r1, color);
                    paint_rect(&mut kept, width, height, r2, color ^ 0xFF);
                    (true, vec![r1, r2])
                }
            };

            let plan = ring.plan_copy(target, (width, height), partial, &rects);
            if matches!(plan, CopyPlan::SubRects(_)) {
                subrect_frames += 1;
            }
            apply_copy(&kept, &mut swapchain[bb_idx], width, height, plan);
            assert_eq!(
                swapchain[bb_idx], kept,
                "buffer_count={buffer_count} frame={frame} bb={bb_idx} plan={plan:?} had stale pixel!",
            );
            bb_idx = (bb_idx + 1) % usize::from(buffer_count);
        }

        assert!(
            subrect_frames >= 30,
            "buffer_count={buffer_count}: expected steady sub-rect frames, got {subrect_frames}",
        );
    }
}

#[test]
fn kept_draw_escalates_preserving_whole_copy_only() {
    use super::super::KeptDraw;
    let pres = preserving(1, 3);
    let mut list = RectList::new();
    assert!(list.try_push([0, 0, 8, 8]));
    let sub = CopyPlan::SubRects(list);

    assert_eq!(
        kept_draw_for(true, true, pres, &CopyPlan::Whole),
        KeptDraw::PartialWholePresent
    );
    assert_eq!(kept_draw_for(true, true, pres, &sub), KeptDraw::Partial);
    assert_eq!(kept_draw_for(true, true, CopyRingTarget::NonPreserving, &CopyPlan::Whole), KeptDraw::Partial);
    assert_eq!(kept_draw_for(true, false, pres, &CopyPlan::Whole), KeptDraw::Partial);
    assert_eq!(kept_draw_for(false, true, pres, &CopyPlan::Whole), KeptDraw::Whole);
    assert_eq!(kept_draw_for(false, true, pres, &sub), KeptDraw::Whole);
    assert_eq!(
        kept_draw_for(false, false, pres, &CopyPlan::Whole),
        KeptDraw::Whole
    );
    assert_eq!(kept_draw_for(false, true, CopyRingTarget::NonPreserving, &CopyPlan::Whole), KeptDraw::Whole);
}
