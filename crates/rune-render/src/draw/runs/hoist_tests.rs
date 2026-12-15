use super::*;
use crate::{KIND_GLYPH, KIND_IMAGE, KIND_RECT, KIND_SHADOW};

fn make_rect(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii: [0.0; 4],
        fill: [0.2, 0.4, 0.8, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn make_glyph(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii: [0.0; 4],
        fill: [1.0, 1.0, 1.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0, 0.0, w, h],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn count_switches(items: &[ScheduledDrawPayload], is_lcd_pass: bool) -> usize {
    let mut prev = None;
    let mut switches = 0;
    for &p in items {
        let tag = match p {
            ScheduledDrawPayload::Wide { slot, .. } => (0u8, slot as u8, 0u8),
            ScheduledDrawPayload::Compact { is_lcd, unfaded, .. } => {
                (1u8, HoistKey::for_compact(is_lcd, is_lcd_pass, unfaded) as u8, 0u8)
            }
        };
        if prev != Some(tag) {
            switches += 1;
            prev = Some(tag);
        }
    }
    switches
}

#[test]
fn disjoint_alternating_rect_and_compact_glyph_hoists_and_cuts_switches() {
    let mut sched = DisjointHoistScheduler::new();
    let mut out = Vec::new();
    // 8 pairwise-disjoint columns: [RectOpaque, CompactGrayUnfaded] * 8 = 16 draws.
    for i in 0..8u32 {
        let x = (i as f32) * 100.0;
        let rect_box = hoist_instance_bounds(&make_rect(x, 0.0, 30.0, 20.0));
        let glyph_box = hoist_instance_bounds(&make_glyph(x + 40.0, 0.0, 30.0, 20.0));
        sched.push(
            ScheduledDraw::new(
                ScheduledDrawPayload::Wide { start: i * 10, end: i * 10 + 1, slot: RunPipeline::PinnedRectOpaque },
                Some(HoistKey::RectOpaque),
                rect_box,
            ),
            &mut |p| out.push(p),
        );
        sched.push(
            ScheduledDraw::new(
                ScheduledDrawPayload::Compact {
                    wide_start: i * 10 + 1,
                    wide_end: i * 10 + 10,
                    compact_start: i * 9,
                    compact_end: (i + 1) * 9,
                    style_block: 0,
                    is_lcd: false,
                    unfaded: true,
                },
                Some(HoistKey::CompactGrayUnfaded),
                glyph_box,
            ),
            &mut |p| out.push(p),
        );
    }
    sched.finish(&mut |p| out.push(p));

    assert_eq!(out.len(), 16, "must emit every single draw without skipping or duplicating");
    assert_eq!(count_switches(&out, false), 2, "16 alternating disjoint draws collapse to 2 pipeline binds");
    // Verify first 8 are all RectOpaque, last 8 are all Compact with intact compact ranges.
    for (idx, &p) in out[..8].iter().enumerate() {
        assert_eq!(
            p,
            ScheduledDrawPayload::Wide {
                start: (idx as u32) * 10,
                end: (idx as u32) * 10 + 1,
                slot: RunPipeline::PinnedRectOpaque,
            }
        );
    }
    for (idx, &p) in out[8..].iter().enumerate() {
        let i = idx as u32;
        assert_eq!(
            p,
            ScheduledDrawPayload::Compact {
                wide_start: i * 10 + 1,
                wide_end: i * 10 + 10,
                compact_start: i * 9,
                compact_end: (i + 1) * 9,
                style_block: 0,
                is_lcd: false,
                unfaded: true,
            }
        );
    }
}

#[test]
fn side_by_side_chips_hoist_rects_while_keeping_every_text_over_its_badge() {
    let mut sched = DisjointHoistScheduler::new();
    let mut out = Vec::new();
    // 4 chips side-by-side: within each chip, glyph overlaps its own badge rect;
    // across chips, chip i and chip j are strictly disjoint.
    for i in 0..4u32 {
        let x = (i as f32) * 120.0;
        let badge = hoist_instance_bounds(&make_rect(x, 10.0, 80.0, 24.0));
        let label = hoist_instance_bounds(&make_glyph(x + 8.0, 14.0, 64.0, 16.0));
        sched.push(
            ScheduledDraw::new(
                ScheduledDrawPayload::Wide { start: i * 2, end: i * 2 + 1, slot: RunPipeline::PinnedRectFast },
                Some(HoistKey::RectFast),
                badge,
            ),
            &mut |p| out.push(p),
        );
        sched.push(
            ScheduledDraw::new(
                ScheduledDrawPayload::Wide { start: i * 2 + 1, end: i * 2 + 2, slot: RunPipeline::PinnedGlyphAtlas },
                Some(HoistKey::GlyphAtlas),
                label,
            ),
            &mut |p| out.push(p),
        );
    }
    sched.finish(&mut |p| out.push(p));

    assert_eq!(out.len(), 8);
    assert_eq!(count_switches(&out, false), 2);
    // Every chip's badge (2*i) must still precede its label (2*i + 1).
    for i in 0..4u32 {
        let badge_pos = out.iter().position(|p| matches!(p, ScheduledDrawPayload::Wide { start, .. } if *start == i * 2)).unwrap();
        let label_pos = out.iter().position(|p| matches!(p, ScheduledDrawPayload::Wide { start, .. } if *start == i * 2 + 1)).unwrap();
        assert!(badge_pos < label_pos, "chip {i} badge must paint before its overlapping label");
    }
}

#[test]
fn directly_overlapping_rect_glyph_rect_never_reorders() {
    let mut sched = DisjointHoistScheduler::new();
    let mut out = Vec::new();
    let badge = hoist_instance_bounds(&make_rect(10.0, 10.0, 100.0, 30.0));
    let label = hoist_instance_bounds(&make_glyph(20.0, 16.0, 80.0, 18.0));
    let overlay = hoist_instance_bounds(&make_rect(50.0, 12.0, 40.0, 24.0));
    let draws = [
        ScheduledDraw::new(
            ScheduledDrawPayload::Wide { start: 0, end: 1, slot: RunPipeline::PinnedRectFast },
            Some(HoistKey::RectFast),
            badge,
        ),
        ScheduledDraw::new(
            ScheduledDrawPayload::Wide { start: 1, end: 9, slot: RunPipeline::PinnedGlyphAtlas },
            Some(HoistKey::GlyphAtlas),
            label,
        ),
        ScheduledDraw::new(
            ScheduledDrawPayload::Wide { start: 9, end: 10, slot: RunPipeline::PinnedRectFast },
            Some(HoistKey::RectFast),
            overlay,
        ),
    ];
    for d in draws {
        sched.push(d, &mut |p| out.push(p));
    }
    sched.finish(&mut |p| out.push(p));
    assert_eq!(out, vec![draws[0].payload, draws[1].payload, draws[2].payload]);
}

#[test]
fn same_pipeline_overlap_prevents_hoisting_past_blocked_earlier_rect() {
    // R0 -> G0 -> R1 -> R2 where R1 overlaps G0 and R2 overlaps R1 (even though R2 is disjoint from G0).
    let mut sched = DisjointHoistScheduler::new();
    let mut out = Vec::new();
    let r0 = hoist_instance_bounds(&make_rect(0.0, 0.0, 20.0, 20.0));
    let g0 = hoist_instance_bounds(&make_glyph(100.0, 0.0, 40.0, 20.0));
    let r1 = hoist_instance_bounds(&make_rect(110.0, 0.0, 60.0, 20.0)); // overlaps g0 AND r2
    let r2 = hoist_instance_bounds(&make_rect(160.0, 0.0, 40.0, 20.0)); // disjoint from g0, overlaps r1
    assert!(boxes_strictly_disjoint(g0.unwrap(), r2.unwrap()));
    assert!(!boxes_strictly_disjoint(r1.unwrap(), r2.unwrap()));
    let draws = [
        ScheduledDraw::new(ScheduledDrawPayload::Wide { start: 0, end: 1, slot: RunPipeline::PinnedRectOpaque }, Some(HoistKey::RectOpaque), r0),
        ScheduledDraw::new(ScheduledDrawPayload::Wide { start: 1, end: 2, slot: RunPipeline::PinnedGlyphAtlas }, Some(HoistKey::GlyphAtlas), g0),
        ScheduledDraw::new(ScheduledDrawPayload::Wide { start: 2, end: 3, slot: RunPipeline::PinnedRectOpaque }, Some(HoistKey::RectOpaque), r1),
        ScheduledDraw::new(ScheduledDrawPayload::Wide { start: 3, end: 4, slot: RunPipeline::PinnedRectOpaque }, Some(HoistKey::RectOpaque), r2),
    ];
    for d in draws {
        sched.push(d, &mut |p| out.push(p));
    }
    sched.finish(&mut |p| out.push(p));
    assert_eq!(out, vec![draws[0].payload, draws[1].payload, draws[2].payload, draws[3].payload]);
}

#[test]
fn invalid_rotated_slanted_and_barrier_kinds_fail_closed() {
    let mut rotated = make_glyph(10.0, 10.0, 12.0, 16.0);
    rotated.params[0] = 0.5;
    assert!(hoist_instance_bounds(&rotated).is_none());

    let mut slanted = make_rect(10.0, 10.0, 40.0, 20.0);
    slanted.uv = [0.0, 0.0, 0.0, -4.0];
    assert!(hoist_instance_bounds(&slanted).is_none());

    let mut nan_rect = make_rect(f32::NAN, 10.0, 40.0, 20.0);
    assert!(hoist_instance_bounds(&nan_rect).is_none());
    nan_rect.rect[0] = 10.0;
    nan_rect.params[2] = -1.0;
    assert!(hoist_instance_bounds(&nan_rect).is_none());

    // Non-finite uv (glyph), fill, and border (rect & glyph) must fail closed and act as barriers.
    let mut bad_uv_glyph = make_glyph(10.0, 10.0, 12.0, 16.0);
    bad_uv_glyph.uv[0] = f32::NAN;
    assert!(hoist_instance_bounds(&bad_uv_glyph).is_none());
    bad_uv_glyph.uv[0] = 0.0;
    bad_uv_glyph.fill[0] = f32::INFINITY;
    assert!(hoist_instance_bounds(&bad_uv_glyph).is_none());
    bad_uv_glyph.fill[0] = 1.0;
    bad_uv_glyph.border[3] = f32::NEG_INFINITY;
    assert!(hoist_instance_bounds(&bad_uv_glyph).is_none());

    let mut bad_style_rect = make_rect(10.0, 10.0, 40.0, 20.0);
    bad_style_rect.fill[3] = f32::NAN;
    assert!(hoist_instance_bounds(&bad_style_rect).is_none());
    bad_style_rect.fill[3] = 1.0;
    bad_style_rect.border[0] = f32::INFINITY;
    assert!(hoist_instance_bounds(&bad_style_rect).is_none());

    // Non-finite glyph UV in the middle of disjoint rects disables hoisting across it.
    let mut bad_sched = DisjointHoistScheduler::new();
    let mut bad_out = Vec::new();
    let mut bad_mid = make_glyph(100.0, 0.0, 16.0, 16.0);
    bad_mid.uv[1] = f32::NAN;
    let bad_stream = [
        make_rect(0.0, 0.0, 20.0, 20.0),
        bad_mid,
        make_rect(200.0, 0.0, 20.0, 20.0),
    ];
    let src = BoundsSource::Instances(&bad_stream);
    let b0 = ScheduledDraw::new(
        ScheduledDrawPayload::Wide { start: 0, end: 1, slot: RunPipeline::PinnedRectOpaque },
        Some(HoistKey::RectOpaque),
        src.range_bounds(0..1),
    );
    let b1 = ScheduledDraw::new(
        ScheduledDrawPayload::Wide { start: 1, end: 2, slot: RunPipeline::PinnedGlyphAtlas },
        Some(HoistKey::GlyphAtlas),
        src.range_bounds(1..2),
    );
    let b2 = ScheduledDraw::new(
        ScheduledDrawPayload::Wide { start: 2, end: 3, slot: RunPipeline::PinnedRectOpaque },
        Some(HoistKey::RectOpaque),
        src.range_bounds(2..3),
    );
    assert!(b1.hoist_key.is_none(), "non-finite UV must downgrade to barrier");
    for d in [b0, b1, b2] {
        bad_sched.push(d, &mut |p| bad_out.push(p));
    }
    bad_sched.finish(&mut |p| bad_out.push(p));
    assert_eq!(bad_out, vec![b0.payload, b1.payload, b2.payload]);

    let mut shadow = make_rect(10.0, 10.0, 40.0, 20.0);
    shadow.params[1] = KIND_SHADOW;
    assert!(hoist_instance_bounds(&shadow).is_none());

    let mut img = make_rect(10.0, 10.0, 40.0, 20.0);
    img.params[1] = KIND_IMAGE;
    assert!(hoist_instance_bounds(&img).is_none());

    // Touching edges (gap = 0 px) must NOT be treated as disjoint because of +1 px AA apron.
    let left = hoist_instance_bounds(&make_rect(0.0, 0.0, 50.0, 20.0)).unwrap();
    let right = hoist_instance_bounds(&make_glyph(50.0, 0.0, 20.0, 20.0)).unwrap();
    assert!(!boxes_strictly_disjoint(left, right));

    // Barrier between disjoint rects flushes the window and blocks hoisting across it.
    let mut sched = DisjointHoistScheduler::new();
    let mut out = Vec::new();
    let d0 = ScheduledDraw::new(
        ScheduledDrawPayload::Wide { start: 0, end: 1, slot: RunPipeline::PinnedRectOpaque },
        Some(HoistKey::RectOpaque),
        hoist_instance_bounds(&make_rect(0.0, 0.0, 20.0, 20.0)),
    );
    let barrier = ScheduledDraw::new(
        ScheduledDrawPayload::Wide { start: 1, end: 2, slot: RunPipeline::PinnedShadow },
        None,
        None,
    );
    let d2 = ScheduledDraw::new(
        ScheduledDrawPayload::Wide { start: 2, end: 3, slot: RunPipeline::PinnedRectOpaque },
        Some(HoistKey::RectOpaque),
        hoist_instance_bounds(&make_rect(200.0, 0.0, 20.0, 20.0)),
    );
    for d in [d0, barrier, d2] {
        sched.push(d, &mut |p| out.push(p));
    }
    sched.finish(&mut |p| out.push(p));
    assert_eq!(out, vec![d0.payload, barrier.payload, d2.payload]);
}

#[test]
fn run_bounds_fallback_matches_shadow_and_fails_closed_on_invalid_instance() {
    let instances = vec![
        make_rect(0.0, 0.0, 30.0, 20.0),
        make_glyph(80.0, 0.0, 20.0, 16.0),
        make_rect(160.0, 0.0, 30.0, 20.0),
    ];
    let kinds: Vec<RunKind> = instances.iter().map(RunKind::of).collect();
    let mut rbs = Vec::new();
    build_run_bounds(&kinds, &instances, &mut rbs);
    assert_eq!(rbs.len(), 3);
    for idx in 0..3u32 {
        assert_eq!(
            BoundsSource::RunBounds(&rbs).range_bounds(idx..idx + 1),
            BoundsSource::Instances(&instances).range_bounds(idx..idx + 1),
        );
    }

    // Invalid rotated glyph in a run fails closed.
    let mut bad = instances.clone();
    bad[1].params[0] = 0.25;
    build_run_bounds(&kinds, &bad, &mut rbs);
    assert!(BoundsSource::RunBounds(&rbs).range_bounds(1..2).is_none());
    assert!(BoundsSource::RunBounds(&rbs).range_bounds(0..1).is_some());
}
