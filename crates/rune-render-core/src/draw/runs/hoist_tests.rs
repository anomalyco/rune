use super::*;
use crate::{KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE, KIND_RECT, KIND_SHADOW, KIND_TRIANGLE};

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

#[test]
fn general_wide_rect_and_short_glyphs_hoist_with_compact_glyphs_and_coalesce() {
    for with_short_glyphs in [false, true] {
        let mut instances = Vec::new();
        let mut cards = Vec::with_capacity(24);
        for card in 0..24u32 {
            let x = (card % 6) as f32 * 240.0;
            let y = (card / 6) as f32 * 60.0;
            let wide_start = instances.len() as u32;
            instances.push(make_rect(x, y, 220.0, 44.0));
            if with_short_glyphs {
                for s in 0..3u32 {
                    let mut g = make_glyph(x + 8.0 + (s as f32) * 14.0, y + 4.0, 12.0, 14.0);
                    g.radii[3] = 1.0; // OutlineGlyph: distinct hoist group from compact AtlasGlyph
                    instances.push(g);
                }
            }
            let wide_end = instances.len() as u32;
            let compact_wide_start = wide_end;
            for g in 0..24u32 {
                instances.push(make_glyph(
                    x + 8.0 + (g % 12) as f32 * 16.0,
                    y + 20.0 + (g / 12) as f32 * 10.0,
                    12.0,
                    8.0,
                ));
            }
            let compact_wide_end = instances.len() as u32;
            cards.push((
                wide_start..wide_end,
                compact_wide_start..compact_wide_end,
                card * 24..(card + 1) * 24,
            ));
        }

        let kinds: Vec<RunKind> = instances.iter().map(RunKind::of).collect();
        let mut rbs = Vec::new();
        build_run_bounds(&kinds, &instances, &mut rbs);
        let inst_src = BoundsSource::Instances(&instances);
        let rb_src = BoundsSource::RunBounds(&rbs);

        let mut unhoisted = Vec::with_capacity(48);
        let mut sched = DisjointHoistScheduler::new();
        let mut scheduled = Vec::with_capacity(48);
        for (wide, compact_wide, compact_range) in &cards {
            assert_eq!(
                HoistKey::for_wide_run(RunPipeline::General, &kinds, wide.clone(), false),
                Some(HoistKey::General),
                "with_short_glyphs={with_short_glyphs}: pure Rect/Glyph General run must hoist",
            );
            let w_inst_b = inst_src.range_bounds(wide.clone());
            let w_rb_b = rb_src.range_bounds(wide.clone());
            assert!(w_inst_b.is_some());
            assert_eq!(w_rb_b, w_inst_b, "RunBounds must match Instances bit-for-bit on General wide run");

            let c_inst_b = inst_src.range_bounds(compact_wide.clone());
            let c_rb_b = rb_src.range_bounds(compact_wide.clone());
            assert!(c_inst_b.is_some());
            assert_eq!(c_rb_b, c_inst_b, "RunBounds must match Instances bit-for-bit on Compact run");

            let wide_payload = ScheduledDrawPayload::Wide {
                start: wide.start,
                end: wide.end,
                slot: RunPipeline::General,
            };
            let compact_payload = ScheduledDrawPayload::Compact {
                wide_start: compact_wide.start,
                wide_end: compact_wide.end,
                compact_start: compact_range.start,
                compact_end: compact_range.end,
                style_block: 0,
                is_lcd: false,
                unfaded: true,
            };
            unhoisted.push(wide_payload);
            unhoisted.push(compact_payload);
            sched.push(
                ScheduledDraw::new(wide_payload, Some(HoistKey::General), w_rb_b),
                &mut |p| scheduled.push(p),
            );
            sched.push(
                ScheduledDraw::new(compact_payload, Some(HoistKey::CompactGrayUnfaded), c_rb_b),
                &mut |p| scheduled.push(p),
            );
        }
        sched.finish(&mut |p| scheduled.push(p));

        assert_eq!(count_switches(&unhoisted, false), 48);
        assert_eq!(scheduled.len(), 48);
        assert!(
            count_switches(&scheduled, false) <= 6,
            "with_short_glyphs={with_short_glyphs}: expected 48 -> <= 6 pipeline switches, got {}",
            count_switches(&scheduled, false),
        );
        for (card_idx, (wide, compact_wide, _)) in cards.iter().enumerate() {
            let w_pos = scheduled
                .iter()
                .position(|p| matches!(p, ScheduledDrawPayload::Wide { start, .. } if *start == wide.start))
                .unwrap();
            let c_pos = scheduled
                .iter()
                .position(|p| matches!(p, ScheduledDrawPayload::Compact { wide_start, .. } if *wide_start == compact_wide.start))
                .unwrap();
            assert!(w_pos < c_pos, "card {card_idx} Wide run must precede its overlapping Compact run");
        }

        let mut coalescer = ContiguousDrawCoalescer::new();
        let mut coalesced = Vec::new();
        for p in scheduled {
            if let Some(ready) = coalescer.push(p) {
                coalesced.push(ready);
            }
        }
        if let Some(last) = coalescer.finish() {
            coalesced.push(last);
        }
        assert!(
            coalesced.len() <= 27,
            "with_short_glyphs={with_short_glyphs}: contiguous Compact draws must coalesce (got {} draws)",
            coalesced.len(),
        );
        assert!(count_switches(&coalesced, false) <= 6);
        let compact_glyphs: u32 = coalesced
            .iter()
            .filter_map(|p| match *p {
                ScheduledDrawPayload::Compact { compact_start, compact_end, .. } => {
                    Some(compact_end - compact_start)
                }
                ScheduledDrawPayload::Wide { .. } => None,
            })
            .sum();
        assert_eq!(compact_glyphs, 24 * 24);
    }
}

#[test]
fn general_barriers_fail_closed_and_coalescer_respects_boundaries() {
    for barrier in [
        RunKind::Shadow,
        RunKind::Image,
        RunKind::FastImage,
        RunKind::FastImageLarge,
        RunKind::ImageLarge,
        RunKind::Triangle,
        RunKind::Other,
        RunKind::Unknown,
    ] {
        assert_eq!(HoistKey::for_wide_run(RunPipeline::General, &[barrier], 0..1, false), None);
        assert_eq!(
            HoistKey::for_wide_run(RunPipeline::General, &[RunKind::RectFast, barrier], 0..2, false),
            None
        );
    }

    let mut shadow = make_rect(100.0, 0.0, 30.0, 20.0);
    shadow.params[1] = KIND_SHADOW;
    let mut image = make_rect(100.0, 0.0, 30.0, 20.0);
    image.params[1] = KIND_IMAGE;
    let mut triangle = make_rect(100.0, 0.0, 30.0, 20.0);
    triangle.params[1] = KIND_TRIANGLE;
    let mut gradient = make_rect(100.0, 0.0, 30.0, 20.0);
    gradient.params[1] = KIND_GRADIENT;
    let mut rotated_glyph = make_glyph(100.0, 0.0, 14.0, 16.0);
    rotated_glyph.params[0] = 0.25;
    let mut slanted_rect = make_rect(100.0, 0.0, 30.0, 20.0);
    slanted_rect.uv = [0.0, 0.0, 0.0, -3.0];

    for barrier_inst in [shadow, image, triangle, gradient, rotated_glyph, slanted_rect] {
        let stream = [
            make_rect(0.0, 0.0, 30.0, 20.0),
            barrier_inst,
            make_rect(200.0, 0.0, 30.0, 20.0),
        ];
        let kinds: Vec<RunKind> = stream.iter().map(RunKind::of).collect();
        let mut rbs = Vec::new();
        build_run_bounds(&kinds, &stream, &mut rbs);
        for src in [BoundsSource::Instances(&stream), BoundsSource::RunBounds(&rbs)] {
            let mut sched = DisjointHoistScheduler::new();
            let mut out = Vec::new();
            let draws: Vec<ScheduledDraw> = (0..3u32)
                .map(|i| {
                    let key = HoistKey::for_wide_run(RunPipeline::General, &kinds, i..i + 1, false);
                    let bounds = key.and_then(|_| src.range_bounds(i..i + 1));
                    ScheduledDraw::new(
                        ScheduledDrawPayload::Wide { start: i, end: i + 1, slot: RunPipeline::General },
                        key,
                        bounds,
                    )
                })
                .collect();
            assert_eq!(draws[0].hoist_key, Some(HoistKey::General));
            assert!(draws[1].hoist_key.is_none(), "barrier must fail closed");
            assert_eq!(draws[2].hoist_key, Some(HoistKey::General));
            for d in &draws {
                sched.push(*d, &mut |p| out.push(p));
            }
            sched.finish(&mut |p| out.push(p));
            assert_eq!(out, vec![draws[0].payload, draws[1].payload, draws[2].payload]);
        }
    }

    let c0 = ScheduledDrawPayload::Compact {
        wide_start: 1, wide_end: 25, compact_start: 0, compact_end: 24,
        style_block: 0, is_lcd: false, unfaded: true,
    };
    let c1 = ScheduledDrawPayload::Compact {
        wide_start: 26, wide_end: 50, compact_start: 24, compact_end: 48,
        style_block: 0, is_lcd: false, unfaded: true,
    };
    assert_eq!(
        try_merge_contiguous(c0, c1),
        Some(ScheduledDrawPayload::Compact {
            wide_start: 1, wide_end: 50, compact_start: 0, compact_end: 48,
            style_block: 0, is_lcd: false, unfaded: true,
        })
    );
    let c_gap = ScheduledDrawPayload::Compact {
        wide_start: 26, wide_end: 50, compact_start: 25, compact_end: 49,
        style_block: 0, is_lcd: false, unfaded: true,
    };
    let c_style = ScheduledDrawPayload::Compact {
        wide_start: 26, wide_end: 50, compact_start: 24, compact_end: 48,
        style_block: 1, is_lcd: false, unfaded: true,
    };
    let c_lcd = ScheduledDrawPayload::Compact {
        wide_start: 26, wide_end: 50, compact_start: 24, compact_end: 48,
        style_block: 0, is_lcd: true, unfaded: true,
    };
    let c_fade = ScheduledDrawPayload::Compact {
        wide_start: 26, wide_end: 50, compact_start: 24, compact_end: 48,
        style_block: 0, is_lcd: false, unfaded: false,
    };
    assert_eq!(try_merge_contiguous(c0, c_gap), None);
    assert_eq!(try_merge_contiguous(c0, c_style), None);
    assert_eq!(try_merge_contiguous(c0, c_lcd), None);
    assert_eq!(try_merge_contiguous(c0, c_fade), None);

    let w_gen0 = ScheduledDrawPayload::Wide { start: 0, end: 4, slot: RunPipeline::General };
    let w_gen1 = ScheduledDrawPayload::Wide { start: 4, end: 8, slot: RunPipeline::General };
    let w_gen_gap = ScheduledDrawPayload::Wide { start: 5, end: 8, slot: RunPipeline::General };
    let w_rect = ScheduledDrawPayload::Wide { start: 4, end: 8, slot: RunPipeline::PinnedRectFast };
    let w_lcd0 = ScheduledDrawPayload::Wide { start: 0, end: 4, slot: RunPipeline::Lcd };
    let w_lcd1 = ScheduledDrawPayload::Wide { start: 4, end: 8, slot: RunPipeline::Lcd };
    assert_eq!(
        try_merge_contiguous(w_gen0, w_gen1),
        Some(ScheduledDrawPayload::Wide { start: 0, end: 8, slot: RunPipeline::General })
    );
    assert_eq!(try_merge_contiguous(w_gen0, w_gen_gap), None);
    assert_eq!(try_merge_contiguous(w_gen0, w_rect), None);
    assert_eq!(try_merge_contiguous(w_lcd0, w_lcd1), None, "RunPipeline::Lcd must never coalesce");
    assert_eq!(try_merge_contiguous(w_gen0, c0), None);
}

fn make_lcd_atlas_glyph(x: f32, y: f32, w: f32, h: f32) -> Instance {
    let mut g = make_glyph(x, y, w, h);
    g.radii = [1.0, 0.0, 0.0, 0.0];
    g.uv = [0.0; 4];
    g
}

fn make_outline_glyph(x: f32, y: f32, w: f32, h: f32, pen: [f32; 2], mode: u32) -> Instance {
    let mut g = make_glyph(x, y, w, h);
    g.radii = [pen[0], pen[1], 0.02, 1.0];
    g.border = [1.0, 0.0, 0.0, mode as f32];
    g.uv = [0.0; 4];
    g
}

#[test]
fn disjoint_lcd_compact_lcd_atlas_and_real_outline_glyphs_hoist_and_coalesce() {
    // 1. 8 disjoint columns of [RectOpaque, LcdAtlas, OutlineGlyph] produce finite, matching
    //    bounds under both `BoundsSource::Instances` and `BoundsSource::RunBounds`, and hoist.
    let mut wide_instances = Vec::with_capacity(24);
    for i in 0..8u32 {
        let x = (i as f32) * 100.0;
        let y = 0.0;
        wide_instances.push(make_rect(x, y, 20.0, 20.0));
        wide_instances.push(make_lcd_atlas_glyph(x + 30.0, y, 16.0, 20.0));
        wide_instances.push(make_outline_glyph(x + 60.0, y, 16.0, 20.0, [x + 2.0, y + 12.0], 0));
    }
    let wide_kinds: Vec<RunKind> = wide_instances.iter().map(RunKind::of).collect();
    let mut wide_rbs = Vec::new();
    build_run_bounds(&wide_kinds, &wide_instances, &mut wide_rbs);
    assert_eq!(wide_rbs.len(), 24);
    let wide_inst_src = BoundsSource::Instances(&wide_instances);
    let wide_rb_src = BoundsSource::RunBounds(&wide_rbs);

    let mut wide_sched = DisjointHoistScheduler::new();
    let mut wide_out = Vec::with_capacity(24);
    for i in 0..8u32 {
        let base = i * 3;
        assert_eq!(wide_kinds[base as usize], RunKind::RectOpaqueFlat);
        assert_eq!(wide_kinds[(base + 1) as usize], RunKind::LcdGlyph);
        assert_eq!(wide_kinds[(base + 2) as usize], RunKind::OutlineGlyph);

        let entries = [
            (base, RunPipeline::PinnedRectOpaque, HoistKey::RectOpaque),
            (base + 1, RunPipeline::Lcd, HoistKey::LcdAtlas),
            (base + 2, RunPipeline::PinnedGlyph, HoistKey::Glyph),
        ];
        for (idx, slot, expected_key) in entries {
            let key = HoistKey::for_wide_run(slot, &wide_kinds, idx..idx + 1, true);
            assert_eq!(key, Some(expected_key));
            let bi = wide_inst_src
                .range_bounds(idx..idx + 1)
                .expect("disjoint rect, LCD atlas, and outline glyph must yield bounds");
            let br = wide_rb_src
                .range_bounds(idx..idx + 1)
                .expect("RunBounds must match Instances for LCD atlas and outline glyphs");
            assert!(bi.iter().all(|v| v.is_finite()));
            assert_eq!(br, bi);
            wide_sched.push(
                ScheduledDraw::new(
                    ScheduledDrawPayload::Wide { start: idx, end: idx + 1, slot },
                    key,
                    Some(br),
                ),
                &mut |p| wide_out.push(p),
            );
        }
    }
    wide_sched.finish(&mut |p| wide_out.push(p));
    assert_eq!(wide_out.len(), 24);
    assert_eq!(
        count_switches(&wide_out, true),
        5,
        "24 alternating disjoint [RectOpaque, LcdAtlas, OutlineGlyph] draws should hoist to 5 switches",
    );

    // RGB and BGR Windfoil outline glyphs, negative finite pen coords, zero outline scale, and
    // negative-zero atlas `radii[0]` also produce finite bounds; RGB/BGR outlines map to LcdUber.
    let rgb_outline = make_outline_glyph(
        10.0,
        20.0,
        14.0,
        18.0,
        [12.0, 32.0],
        shader_consts::OUTLINE_MODE_RGB,
    );
    let bgr_outline = make_outline_glyph(
        40.0,
        20.0,
        14.0,
        18.0,
        [42.0, 32.0],
        shader_consts::OUTLINE_MODE_BGR,
    );
    for inst in [rgb_outline, bgr_outline] {
        let kind = RunKind::of(&inst);
        assert_eq!(kind, RunKind::LcdOutlineGlyph);
        assert_eq!(
            HoistKey::for_wide_run(RunPipeline::Lcd, &[kind], 0..1, true),
            Some(HoistKey::LcdUber),
        );
        let b = hoist_instance_bounds(&inst).expect("RGB/BGR outline glyph must yield bounds");
        assert!(b.iter().all(|v| v.is_finite()));
    }
    let neg_pen = make_outline_glyph(0.0, 0.0, 12.0, 16.0, [-4.0, -2.0], 0);
    assert!(hoist_instance_bounds(&neg_pen).is_some());
    let mut zero_scale = neg_pen;
    zero_scale.radii[2] = 0.0;
    assert!(hoist_instance_bounds(&zero_scale).is_some());
    let mut neg_zero_atlas = make_lcd_atlas_glyph(10.0, 10.0, 12.0, 16.0);
    neg_zero_atlas.radii[0] = -0.0;
    assert!(hoist_instance_bounds(&neg_zero_atlas).is_some());

    // 2. 8 disjoint [RectOpaque, CompactLcdUnfaded] columns hoist to 2 pipeline switches and
    //    coalesce all 8 contiguous CompactLcdUnfaded segments into 1 GPU draw call.
    let mut lcd_sched = DisjointHoistScheduler::new();
    let mut lcd_scheduled = Vec::with_capacity(16);
    let compact_key = HoistKey::for_compact(true, true, true);
    assert_eq!(compact_key, HoistKey::CompactLcdUnfaded);
    for i in 0..8u32 {
        let x = (i as f32) * 100.0;
        let rect_box = hoist_instance_bounds(&make_rect(x, 0.0, 30.0, 20.0));
        let glyph_box = hoist_instance_bounds(&make_lcd_atlas_glyph(x + 40.0, 0.0, 30.0, 20.0));
        assert!(glyph_box.is_some(), "LCD atlas glyph must yield hoist bounds");
        lcd_sched.push(
            ScheduledDraw::new(
                ScheduledDrawPayload::Wide {
                    start: i * 10,
                    end: i * 10 + 1,
                    slot: RunPipeline::PinnedRectOpaque,
                },
                Some(HoistKey::RectOpaque),
                rect_box,
            ),
            &mut |p| lcd_scheduled.push(p),
        );
        lcd_sched.push(
            ScheduledDraw::new(
                ScheduledDrawPayload::Compact {
                    wide_start: i * 10 + 1,
                    wide_end: i * 10 + 10,
                    compact_start: i * 9,
                    compact_end: (i + 1) * 9,
                    style_block: 0,
                    is_lcd: true,
                    unfaded: true,
                },
                Some(compact_key),
                glyph_box,
            ),
            &mut |p| lcd_scheduled.push(p),
        );
    }
    lcd_sched.finish(&mut |p| lcd_scheduled.push(p));
    assert_eq!(lcd_scheduled.len(), 16);
    assert_eq!(count_switches(&lcd_scheduled, true), 2);

    let mut coalescer = ContiguousDrawCoalescer::new();
    let mut coalesced = Vec::new();
    for p in lcd_scheduled {
        if let Some(ready) = coalescer.push(p) {
            coalesced.push(ready);
        }
    }
    if let Some(last) = coalescer.finish() {
        coalesced.push(last);
    }
    assert_eq!(count_switches(&coalesced, true), 2);
    let compact_draws: Vec<ScheduledDrawPayload> = coalesced
        .iter()
        .copied()
        .filter(|p| matches!(p, ScheduledDrawPayload::Compact { .. }))
        .collect();
    assert_eq!(
        compact_draws,
        vec![ScheduledDrawPayload::Compact {
            wide_start: 1,
            wide_end: 80,
            compact_start: 0,
            compact_end: 72,
            style_block: 0,
            is_lcd: true,
            unfaded: true,
        }],
    );

    // 3. Malformed glyph `radii` and `params[3]` all fail closed to `None`.
    let bad_radii = [
        [10.0, 12.0, 0.02, -0.5],
        [10.0, 12.0, 0.02, f32::NAN],
        [10.0, 12.0, 0.02, f32::INFINITY],
        [10.0, 12.0, -0.01, 1.0],
        [10.0, 12.0, f32::NAN, 1.0],
        [10.0, 12.0, f32::INFINITY, 1.0],
        [f32::NAN, 12.0, 0.02, 1.0],
        [-0.5, 0.0, 0.0, 0.0],
        [0.25, 0.0, 0.0, 0.0],
        [shader_consts::FLAG_ON_THRESHOLD, 0.0, 0.0, 0.0],
        [f32::NAN, 0.0, 0.0, 0.0],
        [f32::INFINITY, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [1.0, -0.25, 0.0, 0.0],
        [0.0, f32::NAN, 0.0, 0.0],
        [0.0, 0.0, 0.5, 0.0],
        [1.0, 0.0, -1.0, 0.0],
        [0.0, 0.0, f32::NAN, 0.0],
    ];
    for radii in bad_radii {
        let mut g = make_lcd_atlas_glyph(10.0, 10.0, 12.0, 16.0);
        g.radii = radii;
        assert!(
            hoist_instance_bounds(&g).is_none(),
            "malformed glyph radii {radii:?} must fail closed",
        );
    }
    let mut bad_run = wide_instances.clone();
    bad_run[1].radii[0] = shader_consts::FLAG_ON_THRESHOLD;
    let mut bad_rbs = Vec::new();
    build_run_bounds(&wide_kinds, &bad_run, &mut bad_rbs);
    assert!(BoundsSource::RunBounds(&bad_rbs).range_bounds(1..2).is_none());
    for bad_gamma in [-1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut lcd = make_lcd_atlas_glyph(10.0, 10.0, 12.0, 16.0);
        lcd.params[3] = bad_gamma;
        assert!(hoist_instance_bounds(&lcd).is_none());
        let mut outline = make_outline_glyph(10.0, 10.0, 12.0, 16.0, [12.0, 22.0], 0);
        outline.params[3] = bad_gamma;
        assert!(hoist_instance_bounds(&outline).is_none());
    }

    // 4. Overlapping [RectOpaque, LcdAtlas, RectOpaque] must not reorder or coalesce past overlap.
    let ov_r0 = hoist_instance_bounds(&make_rect(10.0, 10.0, 80.0, 24.0)).unwrap();
    let ov_lcd = hoist_instance_bounds(&make_lcd_atlas_glyph(20.0, 14.0, 60.0, 16.0)).unwrap();
    let ov_r1 = hoist_instance_bounds(&make_rect(30.0, 12.0, 40.0, 20.0)).unwrap();
    assert!(!boxes_strictly_disjoint(ov_r0, ov_lcd));
    assert!(!boxes_strictly_disjoint(ov_lcd, ov_r1));
    let ov_draws = [
        ScheduledDraw::new(
            ScheduledDrawPayload::Wide { start: 0, end: 1, slot: RunPipeline::PinnedRectOpaque },
            Some(HoistKey::RectOpaque),
            Some(ov_r0),
        ),
        ScheduledDraw::new(
            ScheduledDrawPayload::Wide { start: 1, end: 2, slot: RunPipeline::Lcd },
            Some(HoistKey::LcdAtlas),
            Some(ov_lcd),
        ),
        ScheduledDraw::new(
            ScheduledDrawPayload::Wide { start: 2, end: 3, slot: RunPipeline::PinnedRectOpaque },
            Some(HoistKey::RectOpaque),
            Some(ov_r1),
        ),
    ];
    let mut ov_sched = DisjointHoistScheduler::new();
    let mut ov_out = Vec::new();
    for d in ov_draws {
        ov_sched.push(d, &mut |p| ov_out.push(p));
    }
    ov_sched.finish(&mut |p| ov_out.push(p));
    assert_eq!(ov_out, vec![ov_draws[0].payload, ov_draws[1].payload, ov_draws[2].payload]);
    let mut ov_coalescer = ContiguousDrawCoalescer::new();
    let mut ov_coalesced = Vec::new();
    for p in ov_out {
        if let Some(ready) = ov_coalescer.push(p) {
            ov_coalesced.push(ready);
        }
    }
    if let Some(last) = ov_coalescer.finish() {
        ov_coalesced.push(last);
    }
    assert_eq!(ov_coalesced, vec![ov_draws[0].payload, ov_draws[1].payload, ov_draws[2].payload]);
}

fn lazy_fixture(idx: u32, kind: u8) -> ScheduledDraw {
    let (x, w) = ((idx * 20) as f32, |slot| ScheduledDrawPayload::Wide { start: idx, end: idx + 1, slot });
    let b = Some([x, 0.0, x + 10.0, 10.0]);
    match kind {
        0 => ScheduledDraw::new(w(RunPipeline::PinnedRectOpaque), Some(HoistKey::RectOpaque), b),
        1 => ScheduledDraw::new(w(RunPipeline::PinnedGlyphAtlas), Some(HoistKey::GlyphAtlas), b),
        2 => ScheduledDraw::new(w(RunPipeline::PinnedRectOpaque), Some(HoistKey::RectOpaque), Some([0.0, 0.0, 1000.0, 10.0])),
        3 => ScheduledDraw::new(w(RunPipeline::PinnedShadow), None, None),
        _ => ScheduledDraw::new(
            ScheduledDrawPayload::Compact {
                wide_start: idx, wide_end: idx + 1, compact_start: idx, compact_end: idx + 1,
                style_block: u32::from(kind - 4), is_lcd: false, unfaded: true,
            },
            Some(HoistKey::CompactGrayUnfaded),
            b,
        ),
    }
}

fn run_lazy_on(sched: &mut DisjointHoistScheduler, draws: &[ScheduledDraw], resolves: &std::cell::Cell<usize>) -> Vec<ScheduledDrawPayload> {
    let mut out = Vec::new();
    let mut resolve = |payload| {
        resolves.set(resolves.get() + 1);
        draws.iter().copied().find(|d| d.payload == payload).unwrap()
    };
    for &d in draws {
        sched.push_lazy(d.payload, &mut resolve, &mut |p| out.push(p));
    }
    sched.finish_lazy(&mut |p| out.push(p));
    out
}

#[test]
fn lazy_scheduler_defers_first_two_draws_and_matches_eager_for_three_plus() {
    let run_pair = |draws: &[ScheduledDraw]| {
        let (mut es, mut eo, mut ls, mut lo) = (DisjointHoistScheduler::new(), Vec::new(), DisjointHoistScheduler::new(), Vec::new());
        for &d in draws { es.push(d, &mut |p| eo.push(p)); }
        es.finish(&mut |p| eo.push(p));
        let resolves = std::cell::Cell::new(0usize);
        let mut resolve = |payload: ScheduledDrawPayload| {
            resolves.set(resolves.get() + 1);
            draws.iter().copied().find(|d| d.payload == payload).unwrap()
        };
        for (i, &d) in draws.iter().enumerate() {
            ls.push_lazy(d.payload, &mut resolve, &mut |p| lo.push(p));
            assert_eq!(resolves.get(), if i < 2 { 0 } else { i + 1 });
        }
        ls.finish_lazy(&mut |p| lo.push(p));
        (eo, lo, resolves.get())
    };

    assert_eq!(run_pair(&[]), (Vec::new(), Vec::new(), 0));
    for a in 0..4u8 {
        let d1 = [lazy_fixture(0, a)];
        let (e, l, n) = run_pair(&d1);
        assert_eq!((l.as_slice(), e.as_slice(), n), (&[d1[0].payload][..], &[d1[0].payload][..], 0));
        for b in 0..4u8 {
            let d2 = [lazy_fixture(0, a), lazy_fixture(1, b)];
            let (e, l, n) = run_pair(&d2);
            assert_eq!((l.as_slice(), e.as_slice(), n), (&[d2[0].payload, d2[1].payload][..], &[d2[0].payload, d2[1].payload][..], 0));
            for c in 0..4u8 {
                let d3 = [lazy_fixture(0, a), lazy_fixture(1, b), lazy_fixture(2, c)];
                let (e, l, n) = run_pair(&d3);
                assert_eq!((l, n), (e, 3));
                for d in 0..4u8 {
                    let d4 = [lazy_fixture(0, a), lazy_fixture(1, b), lazy_fixture(2, c), lazy_fixture(3, d)];
                    let (e, l, n) = run_pair(&d4);
                    assert_eq!((l, n), (e, 4));
                }
            }
        }
    }

    let hoists = [lazy_fixture(0, 0), lazy_fixture(1, 1), lazy_fixture(2, 0)];
    let (e, l, n) = run_pair(&hoists);
    assert_eq!(l, vec![hoists[0].payload, hoists[2].payload, hoists[1].payload]);
    assert_eq!((l, n), (e, 3));

    let long: Vec<ScheduledDraw> = [0, 4, 5, 4, 1, 0, 3, 2, 0, 1, 0, 5]
        .into_iter()
        .enumerate()
        .map(|(i, k)| lazy_fixture(i as u32, k))
        .collect();
    let (e, l, n) = run_pair(&long);
    assert_eq!((l, n), (e, long.len()));
}

#[test]
fn lazy_scheduler_reuse_resets_state_and_respects_carried_last_key() {
    let (rect, glyph) = (|i| lazy_fixture(i, 0), |i| lazy_fixture(i, 1));
    let resolves = std::cell::Cell::new(0usize);
    let mut sched = DisjointHoistScheduler::new();

    // Materialize a 3-draw interval whose last emitted draw has key `GlyphAtlas`.
    let first = [rect(0), glyph(1), rect(2)];
    assert_eq!(run_lazy_on(&mut sched, &first, &resolves), vec![first[0].payload, first[2].payload, first[1].payload]);
    assert_eq!(resolves.get(), 3);

    // Reusing after `finish_lazy` resets both deferred state and `last_key`.
    resolves.set(0);
    let second = [rect(3), glyph(4)];
    assert_eq!(run_lazy_on(&mut sched, &second, &resolves), vec![second[0].payload, second[1].payload]);
    assert_eq!(run_lazy_on(&mut sched, &[glyph(5)], &resolves), vec![glyph(5).payload]);
    assert!(run_lazy_on(&mut sched, &[], &resolves).is_empty());
    assert_eq!(resolves.get(), 0);

    // An eager `push`+`finish` leaves `last_key = Some(RectOpaque)`, preventing deferral until reset.
    let mut eager_out = Vec::new();
    sched.push(rect(6), &mut |p| eager_out.push(p));
    sched.finish(&mut |p| eager_out.push(p));
    let pair = [glyph(7), rect(8)];
    assert_eq!(run_lazy_on(&mut sched, &pair, &resolves), vec![pair[1].payload, pair[0].payload]);
    assert_eq!(resolves.get(), 2);

    resolves.set(0);
    assert_eq!(run_lazy_on(&mut sched, &pair, &resolves), vec![pair[0].payload, pair[1].payload]);
    assert_eq!(resolves.get(), 0);
}
