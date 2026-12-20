use std::ops::Range;
use std::rc::Rc;

use super::*;
use crate::layout::symbol_spacing::{glyph_bounds_calls, reset_glyph_bounds_calls};

const INTER: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");

/// Builds a local `TextSystem` backed by bundled static `Inter` and `IBM Plex Mono` so
/// `ui-monospace` cannot resolve to a variable system font (such as macOS `SFNSMono.ttf`),
/// while keeping script fallback discovery enabled for RTL Arabic/Hebrew runs.
fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn filter_in_x(quads: &[GlyphQuad], x_band: &Range<f32>) -> Vec<GlyphQuad> {
    quads
        .iter()
        .copied()
        .filter(|q| q.rect[0] <= x_band.end && q.rect[0] + q.rect[2] >= x_band.start)
        .collect()
}

fn assert_quads_draw_bits_eq(actual: &[GlyphQuad], expected: &[GlyphQuad], check_uv: bool, ctx: &str) {
    assert_eq!(actual.len(), expected.len(), "{ctx}: visible quad count mismatch");
    for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(a.rect.map(f32::to_bits), b.rect.map(f32::to_bits), "{ctx}[{i}]: rect");
        if check_uv {
            assert_eq!(a.uv.map(f32::to_bits), b.uv.map(f32::to_bits), "{ctx}[{i}]: uv");
        }
        assert_eq!(a.ink, b.ink, "{ctx}[{i}]: ink");
        assert_eq!(a.byte, b.byte, "{ctx}[{i}]: byte");
        assert_eq!(a.color, b.color, "{ctx}[{i}]: color");
        assert_eq!(a.lcd, b.lcd, "{ctx}[{i}]: lcd");
        assert_eq!(a.outline.is_some(), b.outline.is_some(), "{ctx}[{i}]: outline");
    }
}

#[allow(clippy::too_many_arguments)]
fn assert_horizontal_cull_parity(
    layout: &Rc<BrokenParagraph>,
    spans: &[Span],
    origin: [f32; 2],
    k: f32,
    bytes: bool,
    glide: [f32; 2],
    effect: Option<GlyphEffect>,
    x_band: Range<f32>,
    max_culled_quads: Option<usize>,
    ctx: &str,
) {
    let mut ts_full = local_text_system();
    let mut ts_culled = local_text_system();
    for ts in [&mut ts_full, &mut ts_culled] {
        ts.set_glyph_inks(Color::WHITE, spans);
        ts.set_glide(glide);
        ts.set_glyph_effect(effect);
    }

    let mut full = Vec::new();
    ts_full.glyphs_in_lines(layout, 0..layout.len(), origin, k, bytes, &mut full);

    let mut culled_cold = Vec::new();
    ts_culled.glyphs_in_lines_in_x(
        layout,
        0..layout.len(),
        origin,
        k,
        bytes,
        x_band.clone(),
        &mut culled_cold,
    );
    if let Some(cap) = max_culled_quads {
        assert!(
            culled_cold.len() < cap,
            "{ctx}: expected < {cap} culled quads, got {}",
            culled_cold.len()
        );
    }

    let expected = filter_in_x(&full, &x_band);
    let actual_cold = filter_in_x(&culled_cold, &x_band);
    assert!(!expected.is_empty(), "{ctx}: test window must contain visible glyphs");
    assert_quads_draw_bits_eq(&actual_cold, &expected, false, &format!("{ctx} (cold)"));

    let mut culled_warm = Vec::new();
    ts_full.glyphs_in_lines_in_x(layout, 0..layout.len(), origin, k, bytes, x_band.clone(), &mut culled_warm);
    let actual_warm = filter_in_x(&culled_warm, &x_band);
    assert_quads_draw_bits_eq(&actual_warm, &expected, true, &format!("{ctx} (warm uv)"));
}

#[test]
fn band_glyphs_exceed_and_clear_inline_masks_work_at_boundaries() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).mono();
    let text = "0123456789abcdef".repeat(32); // 512 ASCII glyphs
    let layout = ts.layout_rich(&text, &[], style, 1.0, None);

    assert!(!band_glyphs_exceed(&layout, 0..0, 0));
    assert!(!band_glyphs_exceed(&layout, 5..10, 0));
    assert!(!band_glyphs_exceed(&layout, 0..layout.len(), 512));
    assert!(band_glyphs_exceed(&layout, 0..layout.len(), 511));

    // Populate inline masks then verify `clear_inline_masks` resets them cleanly.
    let mut out = Vec::new();
    ts.set_glyph_inks(Color::WHITE, &[]);
    ts.glyphs_in_lines_cached(&layout, 0..layout.len(), [0.0, 0.0], 1.0, false, &mut out);
    assert!(layout.has_inline_mask_stamp());
    layout.clear_inline_masks();
    assert!(!layout.has_inline_mask_stamp());
}

#[test]
fn hex_88k_start_mid_tail_has_zero_ulp_parity_and_under_256_quads() {
    let mut ts = local_text_system();
    // 16pt mono at 2.0x makes 90,112 hex digits wider than 1.6M px so origin[0] = -1.6M hits the tail.
    let style = TextStyle::new(16.0, 400.0).mono();
    let hex = "0123456789abcdef".repeat(88 * 64);
    assert_eq!(hex.len(), 90_112);
    let layout = ts.layout_rich(&hex, &[], style, 2.0, None);
    assert!(band_glyphs_exceed(&layout, 0..layout.len(), 4096));
    assert!(
        layout.width() > 1_610_000.0,
        "expected 88 KiB 16pt@2x line width > 1.61M px, got {}",
        layout.width()
    );

    let x_band = 0.0..760.0;
    let tail_edge = -(layout.width() - 400.0);
    for (label, origin) in [
        ("start", [0.0, 32.0]),
        ("mid", [-750_000.0, 32.0]),
        ("tail_-1.6M", [-1_600_000.0, 32.0]),
        ("tail_edge", [tail_edge, 32.0]),
    ] {
        assert_horizontal_cull_parity(
            &layout,
            &[],
            origin,
            1.0,
            false,
            [0.0, 0.0],
            None,
            x_band.clone(),
            Some(256),
            label,
        );
    }
}

#[test]
fn multi_span_colors_fractional_k_glide_and_effects_match_zero_ulp() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).mono();
    let text = "0123456789abcdef".repeat(400); // 6,400 chars
    let spans = vec![
        Span::new(0, 2_000).color(Color { r: 0.95, g: 0.3, b: 0.2, a: 1.0 }),
        Span::new(2_000, 4_200).color(Color { r: 0.2, g: 0.85, b: 0.45, a: 1.0 }),
        Span::new(4_200, 6_400).color(Color { r: 0.3, g: 0.55, b: 0.98, a: 1.0 }),
    ];
    let layout = ts.layout_rich(&text, &spans, style, 1.0, None);
    let mid_x = -(layout.width() * 0.48);

    // Multi-span colours + cluster bytes.
    assert_horizontal_cull_parity(
        &layout,
        &spans,
        [mid_x, 24.0],
        1.0,
        true,
        [0.0, 0.0],
        None,
        0.0..320.0,
        Some(256),
        "spans+bytes",
    );

    // Fractional k (1.25x, 1.5x) and subpixel glides.
    for (k, glide) in [(1.25, [0.35, -0.25]), (1.5, [-0.4, 0.25])] {
        let origin = [-(layout.width() * 0.5 * k), 28.0];
        assert_horizontal_cull_parity(
            &layout,
            &spans,
            origin,
            k,
            false,
            glide,
            None,
            0.0..360.0,
            Some(256),
            &format!("k={k} glide={glide:?}"),
        );
    }

    // Stroke and blurred Shadow effects.
    for (label, fx) in [
        ("stroke", GlyphEffect::Stroke { width_px: 3.0 }),
        ("shadow", GlyphEffect::Shadow { stroke_px: 1.5, blur_px: 6.0 }),
    ] {
        assert_horizontal_cull_parity(
            &layout,
            &[],
            [mid_x, 36.0],
            1.0,
            false,
            [0.0, 0.0],
            Some(fx),
            0.0..320.0,
            Some(256),
            label,
        );
    }
}

#[test]
fn rtl_arabic_hebrew_stacked_marks_and_inline_box_match_zero_ulp() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).mono();

    // 1. RTL Arabic & Hebrew runs with Direction::Rtl.
    for (label, chunk) in [
        ("rtl_arabic", "مرحبا بالعالم ١٢٣ "),
        ("rtl_hebrew", "שלום עולם אבג "),
    ] {
        let content = chunk.repeat(260);
        let layout = ts.layout_rich_with(
            &content,
            &[],
            style,
            1.0,
            None,
            RichLayoutOptions::new().direction(Direction::Rtl),
        );
        let mid_x = -(layout.width() * 0.5);
        assert_horizontal_cull_parity(
            &layout,
            &[],
            [mid_x, 24.0],
            1.0,
            true,
            [0.0, 0.0],
            None,
            0.0..280.0,
            Some(256),
            label,
        );
    }

    // 2. Stacked combining marks (`RunMarkY::skip` must preserve 0-ULP mark stacking without
    //    inspecting outlines for skipped offscreen marks).
    let marked = "a\u{0308}\u{0304} ".repeat(500);
    let mark_layout = ts.layout_rich(&marked, &[], style, 1.5, None);
    let mark_mid = -(mark_layout.width() * 0.5);

    reset_glyph_bounds_calls();
    let mut full_marks = Vec::new();
    let mut ts_full = local_text_system();
    ts_full.set_glyph_inks(Color::WHITE, &[]);
    ts_full.glyphs_in_lines(&mark_layout, 0..mark_layout.len(), [mark_mid, 30.0], 1.0, false, &mut full_marks);
    let full_calls = glyph_bounds_calls();

    reset_glyph_bounds_calls();
    let mut culled_marks = Vec::new();
    let mut ts_culled = local_text_system();
    ts_culled.set_glyph_inks(Color::WHITE, &[]);
    ts_culled.glyphs_in_lines_in_x(
        &mark_layout,
        0..mark_layout.len(),
        [mark_mid, 30.0],
        1.0,
        false,
        0.0..240.0,
        &mut culled_marks,
    );
    let culled_calls = glyph_bounds_calls();
    assert!(
        culled_calls <= full_calls,
        "skipped offscreen marks must not trigger extra outline inspections (culled={culled_calls}, full={full_calls})"
    );
    assert!(culled_marks.len() < 256, "expected < 256 mark quads, got {}", culled_marks.len());
    let x_band = 0.0..240.0;
    let exp_marks = filter_in_x(&full_marks, &x_band);
    let act_marks = filter_in_x(&culled_marks, &x_band);
    assert!(!exp_marks.is_empty());
    assert_quads_draw_bits_eq(&act_marks, &exp_marks, false, "stacked_marks");

    // 3. Mid-run InlineBox splitting the line into multiple GlyphRuns with shifted offsets.
    let prefix = "abcd1234".repeat(250);
    let suffix = "wxyz5678".repeat(250);
    let split_at = prefix.len() as u32;
    let combined = format!("{prefix}{suffix}");
    let inline_boxes = [InlineBoxRun {
        at: split_at,
        slot: InlineBox::new(48.0, 16.0),
        child: 0,
    }];
    let input = TextInput {
        inline_boxes: &inline_boxes,
        ..TextInput::plain(&combined, &[], style)
    };
    let box_layout = ts.layout_input(&input, 1.0, None, Alignment::Start, Keep::Cached);
    let around_box = -(box_layout.width() * 0.5 - 120.0);
    assert_horizontal_cull_parity(
        &box_layout,
        &[],
        [around_box, 24.0],
        1.0,
        true,
        [0.0, 0.0],
        None,
        0.0..260.0,
        Some(256),
        "mid_run_inline_box",
    );
}

#[test]
fn clipped_base_with_stacked_marks_crossing_band_edge_and_certified_bounds() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0).mono();
    let sample = format!("{}a\u{0308}\u{0304}\u{0301}{}", "x".repeat(40), "y".repeat(40));
    let layout = ts.layout_rich(&sample, &[], style, 1.5, None);

    // Inspect certified head-derived bounds on the run and verify non-finite/non-positive fallback.
    let line0 = layout.get(0).expect("line 0");
    let gr = line0
        .items()
        .find_map(|item| match item {
            PositionedItem::GlyphRun(gr) => Some(gr),
            _ => None,
        })
        .expect("glyph run");
    let (xb_lo, xb_hi) = certified_run_x_limits(&gr, 1.0, 0.0, &(100.0..200.0))
        .expect("embedded IBM Plex Mono must yield certified head bounds");
    assert!(xb_lo < 100.0 && xb_hi > 200.0, "certified bounds must enclose x_band: {xb_lo}..{xb_hi}");
    assert!(certified_run_x_limits(&gr, 0.0, 0.0, &(100.0..200.0)).is_none());
    assert!(certified_run_x_limits(&gr, 1.0, 0.0, &(f32::NEG_INFINITY..200.0)).is_none());

    // Sweep x_band across the exact band/apron edge around the stacked-mark cluster so clipped
    // bases and marks crossing the band boundary preserve 0-ULP mark Y placement at every step.
    let cluster_x = layout.width() * 0.5;
    for step in -20..=20 {
        let edge = cluster_x + (step as f32) * 2.0;
        let x_band = edge..(edge + 120.0);
        assert_horizontal_cull_parity(
            &layout,
            &[],
            [0.0, 32.0],
            1.0,
            false,
            [0.0, 0.0],
            None,
            x_band,
            None,
            &format!("mark_edge_step_{step}"),
        );
    }

    // Plain ASCII lines with zero combining marks never inspect font outlines while skipping.
    let ascii = "0123456789abcdef".repeat(300);
    let ascii_layout = ts.layout_rich(&ascii, &[], style, 1.0, None);
    let mut ts_ascii = local_text_system();
    ts_ascii.set_glyph_inks(Color::WHITE, &[]);
    let mut out = Vec::new();
    reset_glyph_bounds_calls();
    ts_ascii.glyphs_in_lines_in_x(&ascii_layout, 0..1, [-1000.0, 24.0], 1.0, false, 0.0..200.0, &mut out);
    assert_eq!(glyph_bounds_calls(), 0, "skipping non-zero-advance ASCII bases must do zero outline inspections");
}

#[test]
fn certified_run_x_limits_cache_matches_cold_and_handles_collisions() {
    assert_eq!(
        super::lines::SYNTHETIC_OBLIQUE_TAN.to_bits(),
        f32::from(crate::SYNTHETIC_OBLIQUE).to_radians().tan().abs().to_bits(),
    );

    let mut ts = local_text_system();
    let band = 100.0..260.0;
    for style in [
        TextStyle::new(14.0, 400.0),
        TextStyle::new(14.0, 400.0).italic(),
        TextStyle::new(14.0, 400.0).mono(),
        TextStyle::new(14.0, 400.0).mono().italic(),
    ] {
        let layout = ts.layout_rich("Hello 0123", &[], style, 1.5, None);
        let gr = layout
            .get(0)
            .expect("line 0")
            .items()
            .find_map(|item| match item {
                PositionedItem::GlyphRun(gr) => Some(gr),
                _ => None,
            })
            .expect("glyph run");
        let cold = certified_run_x_limits(&gr, 1.25, 3.0, &band).expect("cold certified bounds");
        let warm = certified_run_x_limits(&gr, 1.25, 3.0, &band).expect("warm certified bounds");
        assert_eq!((warm.0.to_bits(), warm.1.to_bits()), (cold.0.to_bits(), cold.1.to_bits()));

        let run = gr.run();
        let font = run.font();
        let fr = rune_font::FontRef::from_index(font.blob.as_ref(), font.index).expect("sfnt");
        let head = fr.head().expect("head");
        let ppem = run.font_size() * 1.25;
        let scale = ppem / f32::from(head.units_per_em);
        let skew_pad = if run.synthesis().skew().is_some() {
            f32::from(head.y_min.unsigned_abs().max(head.y_max.unsigned_abs()))
                * scale
                * f32::from(crate::SYNTHETIC_OBLIQUE).to_radians().tan().abs()
        } else {
            0.0
        };
        let bold_pad = if gr.synth_bold() { 0.08 * ppem + 2.0 } else { 0.0 };
        let pad = 3.0 + skew_pad + bold_pad + 4.0;
        let exp = (
            band.start - ((f32::from(head.x_max) * scale).max(0.0) + pad),
            band.end + ((-f32::from(head.x_min) * scale).max(0.0) + pad),
        );
        assert_eq!((cold.0.to_bits(), cold.1.to_bits()), (exp.0.to_bits(), exp.1.to_bits()));
    }

    // Distinct `(blob_id, index)` keys colliding into the same direct-mapped slot never alias.
    let id_a = 0x1000_0001u64;
    let id_b = id_a + 32;
    assert_eq!(super::lines::run_x_limit_slot(id_a, 0), super::lines::run_x_limit_slot(id_b, 0));
    assert_eq!(super::lines::run_x_limit_slot(id_a, 0), super::lines::run_x_limit_slot(id_a, 32));

    let inter_meta = super::lines::run_x_limit_meta(id_a, 0, INTER).expect("Inter meta");
    assert_eq!(super::lines::run_x_limit_meta(id_a, 0, &[]), Some(inter_meta));

    let plex_meta = super::lines::run_x_limit_meta(id_b, 0, PLEX).expect("Plex meta");
    assert_ne!(inter_meta, plex_meta);
    assert_eq!(super::lines::run_x_limit_meta(id_b, 0, &[]), Some(plex_meta));
    assert_eq!(super::lines::run_x_limit_meta(id_a, 0, INTER), Some(inter_meta));

    // Same `blob_id` with colliding face index and ineligible/colour faces return `None`.
    assert_eq!(super::lines::run_x_limit_meta(id_a, 32, INTER), None);
    assert_eq!(super::lines::run_x_limit_meta(id_a, 0, INTER), Some(inter_meta));

    let mut colr_sfnt = vec![0x00, 0x01, 0x00, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    colr_sfnt.extend_from_slice(b"COLR");
    colr_sfnt.extend_from_slice(&0u32.to_be_bytes());
    colr_sfnt.extend_from_slice(&28u32.to_be_bytes());
    colr_sfnt.extend_from_slice(&4u32.to_be_bytes());
    colr_sfnt.extend_from_slice(&[0u8; 4]);
    assert_eq!(super::lines::run_x_limit_meta(0x1000_0003, 0, &colr_sfnt), None);
    assert_eq!(super::lines::run_x_limit_meta(0x1000_0005, 0, &[0u8; 4]), None);

    // Extreme blob IDs (`0` and `u64::MAX`) are valid keys, not empty-slot sentinels.
    assert_eq!(super::lines::run_x_limit_meta(0, 0, INTER), Some(inter_meta));
    assert_eq!(super::lines::run_x_limit_meta(u64::MAX, 0, PLEX), Some(plex_meta));
}
