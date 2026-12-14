use bytemuck::Zeroable as _;

use crate::text::ATLAS_SIZE;

use super::classify::{GlyphInstanceClass, classify_glyph_instance};
use super::glyph_pack::{
    COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES,
    GLYPH_PACK_SAVED_BYTES_PER_GLYPH, GlyphPackReasonBucket, GlyphPackRecorder, GlyphPackStats,
    WIDE_INSTANCE_BYTES, classify_logical_instances,
};
use super::{RunKind, RunPipeline, SpanRunPolicy, emit_span_draws};
use crate::render::{
    ClipCurve, Gpu, Instance, KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE, KIND_RADIAL, KIND_RECT,
    NO_CLIP, OFFSCREEN_FORMAT, Offscreen, Renderer, pack_fade, shader_consts,
};

fn gray_glyph(x: f32, uv_x: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, 10.0, 12.0, 16.0],
        fill,
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [uv_x, 24.0, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn rect_inst(x: f32) -> Instance {
    Instance {
        rect: [x, 10.0, 12.0, 16.0],
        fill: [0.2, 0.3, 0.4, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn lcd_atlas_glyph(x: f32) -> Instance {
    Instance {
        radii: [1.0, 0.0, 0.0, 0.0],
        ..gray_glyph(x, 8.0, [1.0; 4])
    }
}

fn outline_glyph(x: f32, mode: f32) -> Instance {
    Instance {
        radii: [x, 20.0, 1.0, 1.5],
        border: [0.0, 0.0, 0.5, mode],
        ..gray_glyph(x, 0.0, [1.0; 4])
    }
}

/// Mirrors `runtime::paint::helpers::glyph_or_image` for color emoji glyphs (`q.color != 0`).
fn color_emoji_image(x: f32) -> Instance {
    Instance {
        rect: [x, 10.0, 16.0, 16.0],
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [
            0.0,
            KIND_IMAGE,
            shader_consts::IMAGE_FLAG_PREMULTIPLIED as f32,
            1.0,
        ],
        uv: [0.0, 0.0, 16.0, 16.0],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

use crate::render::variant::{
    PINNED_SLOT_GLYPH, PINNED_SLOT_GLYPH_ATLAS, PINNED_SLOT_RECT, PINNED_SLOT_SHADOW, PINNED_SLOTS,
};

fn pinned_slots(slots: &[usize]) -> [bool; PINNED_SLOTS] {
    let mut mask = [false; PINNED_SLOTS];
    for &s in slots {
        mask[s] = true;
    }
    mask
}

fn pinned_dx12() -> [bool; PINNED_SLOTS] {
    pinned_slots(&[PINNED_SLOT_RECT, PINNED_SLOT_SHADOW, PINNED_SLOT_GLYPH])
}

fn pinned_atlas() -> [bool; PINNED_SLOTS] {
    pinned_slots(&[
        PINNED_SLOT_RECT,
        PINNED_SLOT_SHADOW,
        PINNED_SLOT_GLYPH,
        PINNED_SLOT_GLYPH_ATLAS,
    ])
}

fn emit_and_record(
    instances: &[Instance],
    pinned: Option<[bool; PINNED_SLOTS]>,
    lcd_pass: bool,
    eligible_window_pass: bool,
    expected_page: u32,
) -> GlyphPackStats {
    let kinds: Vec<RunKind> = instances.iter().map(RunKind::of).collect();
    let mut stats = GlyphPackStats::new();
    let span = 0..instances.len() as u32;
    let span_len = span.len();
    let is_split = emit_span_draws(&kinds, span, pinned, lcd_pass, false, SpanRunPolicy::Standard, |run, slot| {
        stats.record_emitted_draw(instances, run, slot, eligible_window_pass, expected_page);
    });
    if span_len > 0 {
        if is_split {
            stats.split_spans += 1;
        } else {
            stats.unsplit_spans += 1;
        }
    }
    stats
}

#[test]
fn pure_gray_glyph_draw_is_100_percent_eligible_and_counts_104b_savings() {
    let n = 20u64;
    let instances: Vec<Instance> = (0..n)
        .map(|i| {
            let fill = if i < 10 {
                [1.0, 1.0, 1.0, 1.0]
            } else {
                [0.8, 0.9, 1.0, 1.0]
            };
            gray_glyph(i as f32 * 10.0, (i * 12) as f32, fill)
        })
        .collect();

    let stats = emit_and_record(&instances, Some(pinned_dx12()), false, true, 0);

    assert_eq!(stats.emitted_draws, 1);
    assert_eq!(stats.emitted_instances, n);
    assert_eq!(stats.emitted_glyph_instances, n);
    assert_eq!(stats.eligible_gray_glyph_instances, n);
    assert_eq!(stats.eligible_whole_draw_runs, 1);
    assert_eq!(stats.eligible_whole_draw_glyphs, n);
    assert_eq!(stats.eligible_pinned_glyph_runs, 1);
    assert_eq!(stats.eligible_pinned_glyphs, n);
    assert_eq!(stats.non_eligible_glyph_draws, 0);
    assert_eq!(stats.non_eligible_glyph_instances, 0);
    assert_eq!(stats.compact_style_entries, 2);
    assert_eq!(stats.eligible_run_len_histogram, [0, 0, 0, 0, 1, 0, 0, 0]);
    assert_eq!(stats.eligible_glyph_pct(), Some(100.0));
    assert_eq!(
        stats.current_emitted_instance_bytes,
        n * WIDE_INSTANCE_BYTES
    );
    assert_eq!(stats.current_emitted_glyph_bytes, n * WIDE_INSTANCE_BYTES);
    assert_eq!(
        stats.hypothetical_compact_glyph_bytes,
        n * COMPACT_GLYPH_BYTES
    );
    assert_eq!(
        stats.hypothetical_style_table_bytes,
        2 * COMPACT_STYLE_ENTRY_BYTES
    );
    assert_eq!(
        stats.gross_glyph_bytes_saved,
        n * GLYPH_PACK_SAVED_BYTES_PER_GLYPH
    );
    assert_eq!(stats.gross_glyph_bytes_saved, n * 104);
    assert_eq!(stats.net_glyph_bytes_saved(), n * 128 - (n * 24 + 2 * 64),);
    assert_eq!(stats.split_spans, 1);
    assert_eq!(stats.unsplit_spans, 0);

    // Outline-free Vulkan `PinnedGlyphAtlas` also counts under `eligible_pinned_glyph_*`.
    let atlas_stats = emit_and_record(&instances, Some(pinned_atlas()), false, true, 0);
    assert_eq!(atlas_stats.eligible_whole_draw_runs, 1);
    assert_eq!(atlas_stats.eligible_pinned_glyph_runs, 1);
    assert_eq!(atlas_stats.eligible_pinned_glyphs, n);
}

#[test]
fn mixed_shape_and_glyph_draw_is_flagged_mixed_not_whole_draw_eligible() {
    // 250 alternating rect/glyph pairs (500 instances): `emit_span_draws` stays unsplit in 1 draw
    // rather than splitting into 500 draws, so zero whole draws are eligible.
    let pairs = 250u64;
    let mut instances = Vec::with_capacity((pairs * 2) as usize);
    for i in 0..pairs {
        instances.push(rect_inst(i as f32 * 8.0));
        instances.push(gray_glyph(
            i as f32 * 8.0,
            (i % 100) as f32 * 16.0,
            [1.0; 4],
        ));
    }

    let stats = emit_and_record(&instances, Some(pinned_dx12()), false, true, 0);

    assert_eq!(
        stats.emitted_draws, 1,
        "alternating span must stay one unsplit draw"
    );
    assert_eq!(stats.unsplit_spans, 1);
    assert_eq!(stats.split_spans, 0);
    assert_eq!(stats.emitted_instances, pairs * 2);
    assert_eq!(stats.emitted_glyph_instances, pairs);
    assert_eq!(
        stats.eligible_gray_glyph_instances, pairs,
        "individual gray glyphs are tracked separately from whole-draw eligibility",
    );
    assert_eq!(stats.eligible_whole_draw_runs, 0);
    assert_eq!(stats.eligible_whole_draw_glyphs, 0);
    assert_eq!(stats.non_eligible_glyph_draws, 1);
    assert_eq!(stats.non_eligible_glyph_instances, pairs);
    assert_eq!(
        stats.reject_reasons.mixed_with_non_glyph,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: pairs
        },
    );
    assert_eq!(
        stats.reject_reasons.subpixel_lcd,
        GlyphPackReasonBucket::new()
    );
    assert_eq!(
        stats.reject_reasons.color_emoji,
        GlyphPackReasonBucket::new()
    );
    assert_eq!(stats.eligible_glyph_pct(), Some(0.0));
    assert_eq!(stats.current_emitted_glyph_bytes, pairs * 128);
    assert_eq!(stats.hypothetical_compact_glyph_bytes, pairs * 128);
    assert_eq!(stats.gross_glyph_bytes_saved, 0);
}

#[test]
fn splittable_rect_and_glyph_runs_count_only_the_pure_glyph_draw() {
    let mut instances = Vec::new();
    for i in 0..10 {
        instances.push(rect_inst(i as f32 * 10.0));
    }
    for i in 0..12 {
        instances.push(gray_glyph(i as f32 * 10.0, i as f32 * 12.0, [1.0; 4]));
    }
    for i in 0..10 {
        instances.push(rect_inst(i as f32 * 10.0));
    }

    let stats = emit_and_record(&instances, Some(pinned_dx12()), false, true, 0);

    assert_eq!(stats.emitted_draws, 3);
    assert_eq!(stats.emitted_instances, 32);
    assert_eq!(stats.emitted_glyph_instances, 12);
    assert_eq!(stats.eligible_whole_draw_runs, 1);
    assert_eq!(stats.eligible_whole_draw_glyphs, 12);
    assert_eq!(stats.non_eligible_glyph_draws, 0);
    assert_eq!(stats.gross_glyph_bytes_saved, 12 * 104);
    assert_eq!(stats.eligible_glyph_pct(), Some(100.0));
}

#[test]
fn lcd_subpixel_glyphs_are_rejected_under_subpixel_lcd_bucket() {
    // Pure LCD atlas draw on an LCD pass is eligible for `24 B` compact LCD packing.
    let pure_lcd: Vec<Instance> = (0..10).map(|i| lcd_atlas_glyph(i as f32 * 10.0)).collect();
    let stats = emit_and_record(&pure_lcd, Some(pinned_dx12()), true, true, 0);
    assert_eq!(stats.eligible_whole_draw_runs, 1);
    assert_eq!(stats.eligible_whole_draw_glyphs, 10);
    assert_eq!(stats.eligible_gray_glyph_instances, 0);
    assert_eq!(stats.non_eligible_glyph_draws, 0);
    assert_eq!(stats.reject_reasons.subpixel_lcd, GlyphPackReasonBucket::default());
    assert_eq!(stats.gross_glyph_bytes_saved, 10 * GLYPH_PACK_SAVED_BYTES_PER_GLYPH);

    // Pure LCD atlas draw on a non-LCD pass (`lcd_pass == false`) still falls back to wide.
    let stats_non_lcd = emit_and_record(&pure_lcd, Some(pinned_dx12()), false, true, 0);
    assert_eq!(stats_non_lcd.eligible_whole_draw_runs, 0);
    assert_eq!(stats_non_lcd.non_eligible_glyph_draws, 1);
    assert_eq!(
        stats_non_lcd.reject_reasons.subpixel_lcd,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: 10
        },
    );

    // Single LCD glyph inside a 20-glyph non-LCD-pass run disqualifies the whole draw.
    let mut mixed_lcd: Vec<Instance> = (0..19)
        .map(|i| gray_glyph(i as f32 * 10.0, i as f32 * 8.0, [1.0; 4]))
        .collect();
    mixed_lcd.push(lcd_atlas_glyph(190.0));
    let stats_mixed = emit_and_record(&mixed_lcd, Some(pinned_dx12()), false, true, 0);
    assert_eq!(stats_mixed.emitted_draws, 1);
    assert_eq!(stats_mixed.eligible_gray_glyph_instances, 19);
    assert_eq!(stats_mixed.eligible_whole_draw_runs, 0);
    assert_eq!(stats_mixed.non_eligible_glyph_draws, 1);
    assert_eq!(
        stats_mixed.reject_reasons.subpixel_lcd,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: 20
        },
    );

    // Windfoil outline RGB (`OUTLINE_MODE_RGB`) and BGR (`OUTLINE_MODE_BGR`) glyphs both classify
    // as LCD glyphs and land in `subpixel_lcd`.
    let rgb_outline = [outline_glyph(0.0, shader_consts::OUTLINE_MODE_RGB as f32)];
    let stats_rgb = emit_and_record(&rgb_outline, Some(pinned_dx12()), true, true, 0);
    assert_eq!(
        stats_rgb.reject_reasons.subpixel_lcd,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: 1
        }
    );
    let bgr = shader_consts::OUTLINE_MODE_BGR as f32;
    assert!(!outline_glyph(0.0, bgr - 0.51).is_lcd_glyph());
    assert!(outline_glyph(0.0, bgr - 0.5).is_lcd_glyph());
    assert!(outline_glyph(0.0, bgr).is_lcd_glyph());
    assert!(outline_glyph(0.0, bgr + 0.49).is_lcd_glyph());
    assert!(!outline_glyph(0.0, bgr + 0.5).is_lcd_glyph());
    let bgr_outline = [outline_glyph(0.0, bgr)];
    let stats_bgr = emit_and_record(&bgr_outline, Some(pinned_dx12()), true, true, 0);
    assert_eq!(
        stats_bgr.reject_reasons.subpixel_lcd,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: 1
        }
    );
}

#[test]
fn rotated_scaled_outline_and_clipped_fade_glyphs_hit_exact_reason_buckets() {
    // Rotated glyph (`params[0] != 0.0`).
    let rotated = [Instance {
        params: [0.35, KIND_GLYPH, 0.0, 1.0],
        ..gray_glyph(0.0, 8.0, [1.0; 4])
    }];
    let s_rot = emit_and_record(&rotated, Some(pinned_dx12()), false, true, 0);
    assert_eq!(s_rot.eligible_whole_draw_runs, 0);
    assert_eq!(
        s_rot.reject_reasons.rotated_transformed,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: 1
        }
    );

    // Scaled / filtered glyph (`uv[2..4] != 0.0`).
    let scaled = [Instance {
        uv: [8.0, 16.0, 12.0, 16.0],
        ..gray_glyph(0.0, 8.0, [1.0; 4])
    }];
    let s_scaled = emit_and_record(&scaled, Some(pinned_dx12()), false, true, 0);
    assert_eq!(s_scaled.eligible_whole_draw_runs, 0);
    assert_eq!(
        s_scaled.reject_reasons.rotated_transformed,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: 1
        },
    );

    // Non-RGB outline glyph (`radii[3] > 0.0`, grayscale outline mode).
    let outline = [outline_glyph(0.0, 0.0)];
    let s_out = emit_and_record(&outline, Some(pinned_dx12()), false, true, 0);
    assert_eq!(s_out.eligible_whole_draw_runs, 0);
    assert_eq!(
        s_out.reject_reasons.rotated_transformed,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: 1
        }
    );

    // Soft clip-fade glyph (`fade != [0; 4]`) is now eligible for `24 B` compact packing.
    let clip = [0.0, 0.0, 200.0, 100.0];
    let faded = [Instance {
        clip,
        fade: pack_fade([16.0, 0.0, 16.0, 0.0], clip, clip),
        ..gray_glyph(10.0, 8.0, [1.0; 4])
    }];
    let s_fade = emit_and_record(&faded, Some(pinned_dx12()), false, true, 0);
    assert_eq!(s_fade.eligible_whole_draw_runs, 1);
    assert_eq!(s_fade.eligible_whole_draw_glyphs, 1);
    assert_eq!(s_fade.reject_reasons.gradient_clip_fade, GlyphPackReasonBucket::default());

    // Rounded-clip glyph (`fade[3] != 0`) is now eligible for `24 B` compact packing.
    let mut rounded = gray_glyph(10.0, 8.0, [1.0; 4]);
    rounded.clip = clip;
    rounded.round_clip(8.0, ClipCurve::Circular);
    let s_round = emit_and_record(&[rounded], Some(pinned_dx12()), false, true, 0);
    assert_eq!(s_round.eligible_whole_draw_runs, 1);
    assert_eq!(s_round.eligible_whole_draw_glyphs, 1);
    assert_eq!(s_round.reject_reasons.gradient_clip_fade, GlyphPackReasonBucket::default());

    // Gradient mixed with gray glyph hits both `gradient_clip_fade` and `mixed_with_non_glyph`.
    let grad = Instance {
        params: [0.0, KIND_GRADIENT, 0.0, 1.0],
        ..rect_inst(0.0)
    };
    let radial = Instance {
        params: [0.0, KIND_RADIAL, 0.0, 1.0],
        ..rect_inst(20.0)
    };
    let mixed_grad = [grad, gray_glyph(10.0, 8.0, [1.0; 4]), radial];
    let s_grad = emit_and_record(&mixed_grad, Some(pinned_dx12()), false, true, 0);
    assert_eq!(s_grad.eligible_whole_draw_runs, 0);
    assert_eq!(
        s_grad.reject_reasons.gradient_clip_fade,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: 1
        }
    );
    assert_eq!(
        s_grad.reject_reasons.mixed_with_non_glyph,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: 1
        }
    );
}

#[test]
fn color_emoji_glyph_is_rejected_without_false_eligibility() {
    // Short text span `"Hi 🚀!"` stays unsplit (`runs=3, len=5 < 3*8`): 4 gray glyphs + 1 color
    // emoji `Kind::Image` in one draw.
    let mixed_emoji = [
        gray_glyph(0.0, 0.0, [1.0; 4]),
        gray_glyph(10.0, 12.0, [1.0; 4]),
        color_emoji_image(20.0),
        gray_glyph(38.0, 24.0, [1.0; 4]),
        gray_glyph(48.0, 36.0, [1.0; 4]),
    ];
    let stats = emit_and_record(&mixed_emoji, Some(pinned_dx12()), false, true, 0);
    assert_eq!(stats.emitted_draws, 1);
    assert_eq!(stats.emitted_instances, 5);
    assert_eq!(stats.emitted_glyph_instances, 4);
    assert_eq!(stats.eligible_gray_glyph_instances, 4);
    assert_eq!(stats.eligible_whole_draw_runs, 0);
    assert_eq!(stats.eligible_whole_draw_glyphs, 0);
    assert_eq!(stats.non_eligible_glyph_draws, 1);
    assert_eq!(stats.non_eligible_glyph_instances, 4);
    assert_eq!(
        stats.reject_reasons.color_emoji,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: 4
        }
    );
    assert_eq!(
        stats.reject_reasons.mixed_with_non_glyph,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: 4
        },
    );
    assert_eq!(stats.gross_glyph_bytes_saved, 0);

    // Standalone color emoji draw (`Kind::Image`, 0 `Kind::Glyph`) never counts as eligible glyph.
    let solo_emoji = [color_emoji_image(0.0)];
    let solo = emit_and_record(&solo_emoji, Some(pinned_dx12()), false, true, 0);
    assert_eq!(solo.emitted_draws, 1);
    assert_eq!(solo.emitted_instances, 1);
    assert_eq!(solo.emitted_glyph_instances, 0);
    assert_eq!(solo.eligible_whole_draw_runs, 0);
    assert_eq!(solo.non_eligible_glyph_draws, 0);
    assert_eq!(solo.eligible_glyph_pct(), None);
}

#[test]
fn style_table_cap_pass_eligibility_and_invalid_glyph_checks() {
    // Exactly `COMPACT_MAX_STYLES` (64) distinct styles fits; 65 overflows the 4 KiB style block.
    let at_cap: Vec<Instance> = (0..COMPACT_MAX_STYLES)
        .map(|i| gray_glyph(i as f32 * 8.0, 0.0, [i as f32 / 100.0, 0.5, 0.5, 1.0]))
        .collect();
    let s_cap = emit_and_record(&at_cap, Some(pinned_dx12()), false, true, 0);
    assert_eq!(s_cap.eligible_whole_draw_runs, 1);
    assert_eq!(s_cap.compact_style_entries, COMPACT_MAX_STYLES as u64);
    assert_eq!(
        s_cap.hypothetical_style_table_bytes,
        (COMPACT_MAX_STYLES as u64) * 64
    );

    let mut over_cap = at_cap;
    over_cap.push(gray_glyph(600.0, 0.0, [0.99, 0.5, 0.5, 1.0]));
    let s_over = emit_and_record(&over_cap, Some(pinned_dx12()), false, true, 0);
    assert_eq!(s_over.eligible_whole_draw_runs, 0);
    assert_eq!(
        s_over.reject_reasons.style_table_overflow,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: (COMPACT_MAX_STYLES + 1) as u64
        },
    );

    // Offscreen layer / non-plain pass disqualifies even a pure gray-glyph run.
    let plain = [gray_glyph(0.0, 8.0, [1.0; 4]); 8];
    let s_layer = emit_and_record(&plain, None, false, false, 0);
    assert_eq!(s_layer.eligible_whole_draw_runs, 0);
    assert_eq!(
        s_layer.reject_reasons.non_plain_pass,
        GlyphPackReasonBucket {
            draws: 1,
            glyphs: 8
        }
    );

    // Overflow atlas page (`params[2] == 1.0`) matches `expected_page == 1`, rejects `0`.
    let page1 = Instance {
        params: [0.0, KIND_GLYPH, 1.0, 1.0],
        ..gray_glyph(0.0, 8.0, [1.0; 4])
    };
    assert!(matches!(
        classify_glyph_instance(&page1, Some(1)),
        GlyphInstanceClass::EligibleGrayGlyph(_)
    ));
    assert_eq!(
        classify_glyph_instance(&page1, Some(0)),
        GlyphInstanceClass::InvalidOrOtherGlyph
    );

    // Negative gamma (atlas fill), fractional UV, out-of-range UV, NaN, and non-zero border fail.
    let bad_cases = [
        Instance {
            params: [0.0, KIND_GLYPH, 0.0, -1.0],
            ..gray_glyph(0.0, 8.0, [1.0; 4])
        },
        Instance {
            uv: [8.5, 16.0, 0.0, 0.0],
            ..gray_glyph(0.0, 8.0, [1.0; 4])
        },
        Instance {
            uv: [ATLAS_SIZE as f32, 0.0, 0.0, 0.0],
            ..gray_glyph(0.0, 8.0, [1.0; 4])
        },
        Instance {
            rect: [f32::NAN, 0.0, 10.0, 10.0],
            ..gray_glyph(0.0, 8.0, [1.0; 4])
        },
        Instance {
            border: [1.0, 0.0, 0.0, 0.0],
            ..gray_glyph(0.0, 8.0, [1.0; 4])
        },
        Instance {
            params: [0.0, KIND_GLYPH, u32::MAX as f32, 1.0],
            ..gray_glyph(0.0, 8.0, [1.0; 4])
        },
    ];
    for bad in &bad_cases {
        assert_eq!(
            classify_glyph_instance(bad, Some(0)),
            GlyphInstanceClass::InvalidOrOtherGlyph
        );
        let s_bad = emit_and_record(&[*bad], Some(pinned_dx12()), false, true, 0);
        assert_eq!(s_bad.eligible_whole_draw_runs, 0);
        assert_eq!(
            s_bad.reject_reasons.invalid_or_other_glyph,
            GlyphPackReasonBucket {
                draws: 1,
                glyphs: 1
            },
        );
    }
}

#[test]
fn empty_frame_and_disabled_recorder_have_zero_overhead_and_clean_summary() {
    let empty: [Instance; 0] = [];
    let stats = emit_and_record(&empty, Some(pinned_dx12()), false, true, 0);
    assert_eq!(stats, GlyphPackStats::default());
    assert_eq!(stats.eligible_glyph_pct(), None);
    assert_eq!(stats.net_glyph_bytes_saved(), 0);
    assert!(stats.format_summary().contains("(n/a)"));

    // Logical counts match pre-cull inputs.
    let logical = classify_logical_instances(&[
        gray_glyph(0.0, 0.0, [1.0; 4]),
        lcd_atlas_glyph(12.0),
        rect_inst(24.0),
    ]);
    assert_eq!(logical.instances, 3);
    assert_eq!(logical.glyph_instances, 2);
    assert_eq!(logical.eligible_gray_glyph_instances, 1);
    assert_eq!(logical.eligible_lcd_glyph_instances, 1);

    // Recorder starts cleanly with empty counters and zero-cost toggle.
    let recorder = GlyphPackRecorder::default();
    recorder.set_enabled(false);
    assert!(!recorder.is_enabled());
    assert_eq!(recorder.snapshot(), GlyphPackStats::default());
    recorder.set_enabled(true);
    assert!(recorder.is_enabled());
    let mut local = GlyphPackStats::new();
    local.record_emitted_draw(
        &[gray_glyph(0.0, 0.0, [1.0; 4])],
        0..1,
        RunPipeline::PinnedGlyph,
        true,
        0,
    );
    recorder.merge(&local);
    let taken = recorder.take();
    assert_eq!(taken.eligible_whole_draw_glyphs, 1);
    assert_eq!(recorder.snapshot(), GlyphPackStats::default());
}

#[test]
fn shadow_absent_draws_record_unmeasured_without_misclassification() {
    let kinds = [
        RunKind::Rect,
        RunKind::AtlasGlyph,
        RunKind::LcdGlyph,
        RunKind::OutlineGlyph,
    ];
    let mut stats = GlyphPackStats::new();
    stats.record_shadow_absent_draw(&kinds, 0..4);
    assert_eq!(stats.emitted_draws, 1);
    assert_eq!(stats.emitted_instances, 4);
    assert_eq!(
        stats.current_emitted_instance_bytes,
        4 * WIDE_INSTANCE_BYTES
    );
    assert_eq!(stats.unmeasured_shadow_absent_draws, 1);
    assert_eq!(stats.unmeasured_shadow_absent_instances, 4);
    assert_eq!(stats.unmeasured_shadow_absent_glyphs, 3);
    assert_eq!(stats.emitted_glyph_instances, 0);
    assert_eq!(stats.eligible_whole_draw_runs, 0);
    assert_eq!(stats.eligible_whole_draw_glyphs, 0);
    assert_eq!(stats.non_eligible_glyph_draws, 0);
    assert_eq!(stats.non_eligible_glyph_instances, 0);
    assert_eq!(stats.eligible_glyph_pct(), None);
    assert!(stats.format_summary().contains("unmeasured=1/3"));

    // Empty range is a no-op.
    let before = stats;
    stats.record_shadow_absent_draw(&kinds, 2..2);
    assert_eq!(stats, before);
}

#[test]
fn renderer_records_emitted_and_upload_telemetry_across_shadow_hashes_and_empty_baselines() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.set_compact_glyphs_enabled(false);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let target = Offscreen::new(device, 128, 64);

    let glyphs: Vec<Instance> = (0..12)
        .map(|i| gray_glyph(i as f32 * 8.0, i as f32 * 8.0, [1.0; 4]))
        .collect();

    // 1. Disabled (`Baseline::Shadow` via `prepare_ui`): zero counters recorded.
    renderer.set_glyph_pack_telemetry(false);
    renderer.prepare_ui(device, queue, &mut text.atlas, &glyphs, (128, 64));
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(queue, enc);
    assert_eq!(renderer.glyph_pack_stats(), GlyphPackStats::default());

    // 2. Enabled on unchanged `Baseline::Shadow` UI frame: 0 upload bytes written, 12 eligible
    //    gray glyphs classified as one whole draw (`unmeasured_shadow_absent_draws == 0`).
    renderer.set_glyph_pack_telemetry(true);
    renderer.prepare_ui(device, queue, &mut text.atlas, &glyphs, (128, 64));
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(queue, enc);
    let unchanged = renderer.take_glyph_pack_stats();
    assert_eq!(
        unchanged.actual_upload_spans, 0,
        "unchanged UI frame writes zero spans"
    );
    assert_eq!(
        unchanged.actual_upload_bytes, 0,
        "unchanged UI frame writes zero bytes"
    );
    assert_eq!(unchanged.logical.instances, 12);
    assert_eq!(unchanged.logical.glyph_instances, 12);
    assert_eq!(unchanged.logical.eligible_gray_glyph_instances, 12);
    assert_eq!(unchanged.emitted_draws, 1);
    assert_eq!(unchanged.eligible_whole_draw_runs, 1);
    assert_eq!(unchanged.eligible_whole_draw_glyphs, 12);
    assert_eq!(unchanged.unmeasured_shadow_absent_draws, 0);
    assert_eq!(unchanged.gross_glyph_bytes_saved, 12 * 104);
    assert!(unchanged.cpu_instances_cap_bytes >= 12 * WIDE_INSTANCE_BYTES);
    assert!(unchanged.gpu_instances_cap_bytes >= 12 * WIDE_INSTANCE_BYTES);

    // 3. Changed mixed `Baseline::Shadow` UI frame: records uploaded bytes and flags mixed draw.
    let mixed = [
        rect_inst(0.0),
        gray_glyph(12.0, 0.0, [1.0; 4]),
        color_emoji_image(24.0),
        gray_glyph(40.0, 8.0, [1.0; 4]),
    ];
    renderer.prepare_ui(device, queue, &mut text.atlas, &mixed, (128, 64));
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(queue, enc);
    let mixed_stats = renderer.take_glyph_pack_stats();
    assert!(mixed_stats.actual_upload_spans >= 1);
    assert_eq!(mixed_stats.actual_upload_bytes, 4 * WIDE_INSTANCE_BYTES);
    assert_eq!(mixed_stats.emitted_glyph_instances, 2);
    assert_eq!(mixed_stats.eligible_whole_draw_runs, 0);
    assert_eq!(mixed_stats.non_eligible_glyph_draws, 1);
    assert_eq!(mixed_stats.unmeasured_shadow_absent_draws, 0);
    assert_eq!(mixed_stats.reject_reasons.mixed_with_non_glyph.draws, 1);
    assert_eq!(mixed_stats.reject_reasons.color_emoji.draws, 1);

    // 4. `Baseline::Hashes` (non-UI `prepare` demotes `Shadow` -> `Hashes`): emitted draws must
    //    be recorded as unmeasured rather than falsely eligible or mixed, while hash-diff upload
    //    bytes and logical counts still record accurately.
    renderer.prepare(device, queue, &mut text.atlas, &glyphs, (128, 64));
    assert!(
        renderer.last_instances().is_none(),
        "non-UI prepare uses Baseline::Hashes"
    );
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(queue, enc);
    let hashes_changed = renderer.take_glyph_pack_stats();
    assert_eq!(hashes_changed.actual_upload_spans, 1);
    assert_eq!(hashes_changed.actual_upload_bytes, 12 * WIDE_INSTANCE_BYTES);
    assert_eq!(hashes_changed.logical.glyph_instances, 12);
    assert_eq!(hashes_changed.emitted_draws, 1);
    assert_eq!(hashes_changed.unmeasured_shadow_absent_draws, 1);
    assert_eq!(hashes_changed.unmeasured_shadow_absent_instances, 12);
    assert_eq!(hashes_changed.unmeasured_shadow_absent_glyphs, 12);
    assert_eq!(hashes_changed.eligible_whole_draw_runs, 0);
    assert_eq!(hashes_changed.non_eligible_glyph_draws, 0);
    assert_eq!(hashes_changed.eligible_glyph_pct(), None);

    // Repeating the same `Baseline::Hashes` frame skips GPU upload (`0 B`) and stays unmeasured.
    renderer.prepare(device, queue, &mut text.atlas, &glyphs, (128, 64));
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(queue, enc);
    let hashes_unchanged = renderer.take_glyph_pack_stats();
    assert_eq!(hashes_unchanged.actual_upload_spans, 0);
    assert_eq!(hashes_unchanged.actual_upload_bytes, 0);
    assert_eq!(hashes_unchanged.unmeasured_shadow_absent_draws, 1);
    assert_eq!(hashes_unchanged.unmeasured_shadow_absent_glyphs, 12);

    // 5. `Baseline::Empty` (empty frame after forgetting instances): zero emitted draws.
    renderer.prepare(device, queue, &mut text.atlas, &[], (128, 64));
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(queue, enc);
    let empty_stats = renderer.take_glyph_pack_stats();
    assert_eq!(empty_stats.emitted_draws, 0);
    assert_eq!(empty_stats.emitted_glyph_instances, 0);
    assert_eq!(empty_stats.unmeasured_shadow_absent_draws, 0);
    assert_eq!(empty_stats.eligible_glyph_pct(), None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn glyph_pack_upload_telemetry_matches_staging_across_skip_partial_repair_patched_and_toggle() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let size = (256u32, 128u32);
    let target = Offscreen::new(device, size.0, size.1);

    // 48 > MIN_COMPACT_GLYPH_RUN (8) and > NATIVE_WIDE_HOLE_COALESCE_MAX (32), so flanking rects
    // split cleanly around the compact glyph run rather than coalescing across it.
    const COMPACT_RUN: usize = 48;
    let make_glyphs = |dx: f32| -> Vec<Instance> {
        (0..COMPACT_RUN)
            .map(|i| gray_glyph(i as f32 * 4.0 + dx, (i % 8) as f32 * 8.0, [1.0; 4]))
            .collect()
    };
    let check_step = |label: &str, stats: &GlyphPackStats, before: u64, after: u64| {
        let staged = after - before;
        let accounted = stats.actual_upload_bytes
            + stats.compact_upload_bytes
            + stats.compact_style_upload_bytes;
        assert_eq!(
            accounted, staged,
            "{label}: wide({}) + compact({}) + style({}) != staging delta({staged})",
            stats.actual_upload_bytes, stats.compact_upload_bytes, stats.compact_style_upload_bytes
        );
        assert_eq!(stats.actual_upload_bytes, stats.actual_upload_instances * WIDE_INSTANCE_BYTES);
        assert_eq!(stats.compact_upload_bytes, stats.compact_upload_glyphs * COMPACT_GLYPH_BYTES);
    };
    let run_ui = |r: &mut Renderer, atlas: &mut crate::text::Atlas, insts: &[Instance], label: &str| {
        let before = r.uploads.stats().bytes;
        r.prepare_ui(device, queue, atlas, insts, size);
        let after = r.uploads.stats().bytes;
        let stats = r.take_glyph_pack_stats();
        check_step(label, &stats, before, after);
        stats
    };
    let run_non_ui = |r: &mut Renderer, atlas: &mut crate::text::Atlas, insts: &[Instance], label: &str| {
        let before = r.uploads.stats().bytes;
        let _ = r.prepare_with_precision(device, queue, atlas, insts, size, true);
        let after = r.uploads.stats().bytes;
        let stats = r.take_glyph_pack_stats();
        check_step(label, &stats, before, after);
        stats
    };

    // Warm frame 0 (uploads Globals, sets first_frame_submitted, and activates compact glyphs).
    let frame0 = make_glyphs(0.0);
    renderer.prepare_ui(device, queue, &mut text.atlas, &frame0, size);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(queue, enc);
    if !renderer.compact_glyphs.is_active() {
        renderer.prepare_ui(device, queue, &mut text.atlas, &frame0, size);
        if renderer.compact_glyphs.is_building() {
            renderer.wait_compact_glyphs();
            renderer.prepare_ui(device, queue, &mut text.atlas, &frame0, size);
        }
    }
    assert!(renderer.compact_glyphs.is_active());
    renderer.set_glyph_pack_telemetry(true);
    let _ = renderer.take_glyph_pack_stats();

    // (a) Pure-compact scroll: wide buffer writes skipped completely (0 spans, 0 B).
    let stats = run_ui(&mut renderer, &mut text.atlas, &make_glyphs(4.0), "a: pure-compact scroll");
    assert_eq!((stats.actual_upload_spans, stats.actual_upload_instances, stats.actual_upload_bytes), (0, 0, 0));
    assert_eq!((stats.compact_upload_glyphs, stats.compact_style_upload_bytes), (COMPACT_RUN as u64, 0));

    // (b) Partially skipped & split wide span: [rect, rect, <48 compact glyphs>, rect, rect].
    let mut frame_b = Vec::with_capacity(COMPACT_RUN + 4);
    frame_b.extend([rect_inst(0.0), rect_inst(16.0)]);
    frame_b.extend(make_glyphs(10.0));
    frame_b.extend([rect_inst(220.0), rect_inst(236.0)]);
    let stats = run_ui(&mut renderer, &mut text.atlas, &frame_b, "b: partial skip split");
    assert_eq!((stats.actual_upload_spans, stats.actual_upload_instances), (2, 4));
    assert_eq!(stats.compact_upload_glyphs, COMPACT_RUN as u64);

    // (c) Compact-exit repair: replacing slot 9 with a rect shrinks 2..9 below MIN_COMPACT_GLYPH_RUN
    //     so 1 dirty slot + 7 repaired wide slots upload (2 spans, 8 wide instances).
    let mut frame_c = frame_b;
    frame_c[9] = rect_inst(90.0);
    let stats = run_ui(&mut renderer, &mut text.atlas, &frame_c, "c: compact-exit repair");
    assert_eq!((stats.actual_upload_spans, stats.actual_upload_instances), (2, 8));

    // (d) Patched loop fast-path: non-compact slot writes wide; compact slot skips wide.
    let mut frame_d = frame_c;
    renderer.next_instances(7, None, &frame_d);
    renderer.prepare_ui(device, queue, &mut text.atlas, &frame_d, size);
    let _ = renderer.take_glyph_pack_stats();

    frame_d[0].rect[0] += 1.0;
    renderer.next_instances(7, Some(vec![0]), &frame_d);
    let stats = run_ui(&mut renderer, &mut text.atlas, &frame_d, "d1: patched non-compact");
    assert!(renderer.uploads.patched);
    assert_eq!((stats.actual_upload_spans, stats.actual_upload_instances), (1, 1));
    assert_eq!((stats.compact_upload_glyphs, stats.compact_style_upload_bytes), (0, 0));

    frame_d[20].rect[0] += 1.0;
    renderer.next_instances(7, Some(vec![20]), &frame_d);
    let stats = run_ui(&mut renderer, &mut text.atlas, &frame_d, "d2: patched compact skip");
    assert!(renderer.uploads.patched);
    assert_eq!((stats.actual_upload_spans, stats.actual_upload_instances), (0, 0));
    assert_eq!((stats.compact_upload_glyphs, stats.compact_style_upload_bytes), (1, 0));

    // (e) Non-UI `Baseline::Hashes` compact skip (`byte_source = true` avoids globals write).
    let stats = run_non_ui(&mut renderer, &mut text.atlas, &make_glyphs(12.0), "e: non-UI Hashes compact skip");
    assert!(renderer.last_instances().is_none());
    assert_eq!((stats.actual_upload_spans, stats.actual_upload_bytes), (0, 0));
    assert_eq!(stats.compact_upload_glyphs, COMPACT_RUN as u64);

    // (f) Direct wide hash-diff paths (`diff_non_ui_with` and UI `Hashes` `diff_with_hashes_with`).
    let mut rects_f: Vec<Instance> = (0..12).map(|i| rect_inst(i as f32 * 10.0)).collect();
    let stats = run_non_ui(&mut renderer, &mut text.atlas, &rects_f, "f0: leave compact to rects");
    assert_eq!((stats.actual_upload_spans, stats.actual_upload_instances, stats.compact_upload_glyphs), (1, 12, 0));

    rects_f[0].rect[0] += 5.0;
    let stats = run_non_ui(&mut renderer, &mut text.atlas, &rects_f, "f1: non-UI Hashes direct wide");
    assert_eq!((stats.actual_upload_spans, stats.actual_upload_instances, stats.compact_upload_glyphs), (1, 12, 0));

    rects_f[1].rect[0] += 5.0;
    let stats = run_ui(&mut renderer, &mut text.atlas, &rects_f, "f2: UI Hashes direct wide");
    assert_eq!((stats.actual_upload_spans, stats.actual_upload_instances, stats.compact_upload_glyphs), (1, 12, 0));

    // (g) Toggle compact glyphs OFF (full wide upload) and back ON (full wide skip + compact).
    let frame_g = make_glyphs(20.0);
    renderer.set_compact_glyphs_enabled(false);
    let stats = run_ui(&mut renderer, &mut text.atlas, &frame_g, "g1: compact toggled off");
    assert_eq!((stats.actual_upload_spans, stats.actual_upload_instances), (1, COMPACT_RUN as u64));
    assert_eq!((stats.compact_upload_glyphs, stats.compact_style_upload_bytes), (0, 0));

    renderer.set_compact_glyphs_enabled(true);
    let stats = run_ui(&mut renderer, &mut text.atlas, &frame_g, "g2: compact toggled back on");
    assert!(renderer.compact_glyphs.is_active());
    assert_eq!((stats.actual_upload_spans, stats.actual_upload_bytes), (0, 0));
    assert_eq!((stats.compact_upload_glyphs, stats.compact_style_upload_bytes), (COMPACT_RUN as u64, COMPACT_STYLE_ENTRY_BYTES));
}
