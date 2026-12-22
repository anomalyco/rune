use std::ops::Range;

use rune_core::color::Color;

use super::*;
use crate::atlas::GlyphKey;
use crate::atlas::fill::{COVERAGE_LCD_BGR, Fill, OutlineEpochState, Residency};
use crate::atlas::place::{Face, Placed};
use crate::fonts::blob::{FontBlob, FontData};
use crate::raster::windfoil::FaceKind;

const INTER: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");

type QuadBits = (
    [u32; 4],
    [u32; 2],
    u32,
    u32,
    u32,
    Option<([u32; 2], u32, u32, u32, u32, u32, u32)>,
    bool,
);

fn quad_bits(q: &GlyphQuad) -> QuadBits {
    (
        q.rect.map(f32::to_bits),
        q.uv.map(f32::to_bits),
        q.ink,
        q.byte,
        q.color,
        q.outline.map(|o| {
            (
                o.pen.map(f32::to_bits),
                o.scale.to_bits(),
                o.zoom.to_bits(),
                o.record,
                o.hint,
                o.radius.to_bits(),
                o.coverage,
            )
        }),
        q.lcd,
    )
}

fn setup_ts(
    mode: FontSmoothing,
    support: outline::Support,
    order: SubpixelOrder,
    glide: [f32; 2],
    base: Color,
    spans: &[Span],
) -> TextSystem {
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    ts.raster.respect_user_smoothing = false;
    ts.atlas.outlines.set_support(support);
    ts.set_subpixel_order(order);
    ts.set_font_smoothing(mode);
    ts.set_emit(outline::Emit::Atlas);
    ts.set_glide(glide);
    ts.set_glyph_inks(base, spans);
    ts
}

fn emit_reference_push_glyph(
    ts: &mut TextSystem,
    layout: &BrokenParagraph,
    origin: [f32; 2],
    k: f32,
    bytes: bool,
    offset: Option<&dyn Fn(&LineView<'_>, u32) -> [f32; 2]>,
    out: &mut Vec<GlyphQuad>,
) {
    let glide = ts.raster.glide;
    let mut table = Vec::new();
    let mut coords = Vec::new();
    let mut cursor = 0usize;
    for line in layout.lines() {
        line_glyph_bytes(&line, &mut table);
        let mut gi = 0usize;
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            if crate::is_hidden_size(gr.run().font_size()) {
                gi += gr.glyphs().count();
                continue;
            }
            let face = super::super::face_of(&gr, &mut coords);
            let shift_x = gr.mono_shift_px();
            let baseline = (origin[1] + face.baseline * k).round();
            let mut mark_y = crate::layout::symbol_spacing::RunMarkY::new(&gr);
            let mut glyphs = gr.positioned_glyphs();
            while let Some((rel, g)) = glyphs.next_with_pen() {
                let cluster_byte = table[gi];
                gi += 1;
                let ink = if ts.raster.ink_spans.is_empty() {
                    0u32
                } else {
                    ts.ink_at(cluster_byte, &mut cursor)
                };
                let byte = if bytes { cluster_byte } else { 0u32 };
                let px = if k == 1.0 {
                    origin[0] + (rel + (g.x + shift_x))
                } else {
                    origin[0] + (rel + (g.x + shift_x)) * k
                };
                let gy = mark_y.next_y(&gr, g);
                let at = [px, baseline + gy * k];
                if let Some(f) = offset {
                    let [dx, dy] = f(&line, cluster_byte).map(|d| d * k);
                    ts.raster.glide = [glide[0] + dx, glide[1] + dy];
                }
                ts.push_glyph(&face, &coords, g.id, at, k, ink, byte, out);
            }
        }
    }
    ts.raster.glide = glide;
}

fn filter_x(quads: &[GlyphQuad], band: &Range<f32>) -> Vec<GlyphQuad> {
    quads
        .iter()
        .copied()
        .filter(|q| q.rect[0] <= band.end && q.rect[0] + q.rect[2] >= band.start)
        .collect()
}

fn assert_draw_bits(actual: &[GlyphQuad], expected: &[GlyphQuad], check_uv: bool, ctx: &str) {
    assert_eq!(actual.len(), expected.len(), "{ctx}: quad count mismatch");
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

#[test]
fn resting_atlas_run_matches_push_glyph_across_modes_and_multi_ink() {
    // First glyph starts at `ink = 0` backed by transparent zero RGBA `[0, 0, 0, 0]`, then transitions
    // across distinct luminance buckets and back to `ink = 0` inside the same run.
    let zero_rgba = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
    let text = "aaAA bbBB ccCC ddDD eeEE aaAA
0123456789 ffi";
    let spans = [
        Span::new(2, 4).color(Color::WHITE),
        Span::new(5, 9).color(Color { r: 0.25, g: 0.25, b: 0.25, a: 1.0 }),
        Span::new(10, 14).color(Color { r: 0.5, g: 0.5, b: 0.5, a: 1.0 }),
        Span::new(15, 19).color(Color { r: 0.75, g: 0.75, b: 0.75, a: 1.0 }),
        Span::new(20, 22).bold(),
        Span::new(22, 24).italic(),
        Span::new(30, 35).color(Color::WHITE),
    ];
    let origin = [2.35f32, 4.6f32];
    let x_band = 18.0f32..92.0f32;
    let offset = |_line: &LineView<'_>, byte: u32| -> [f32; 2] {
        [((byte % 5) as f32 - 2.0) * 0.25, ((byte % 3) as f32 - 1.0) * 0.125]
    };
    let configs = [
        (FontSmoothing::Windfoil, outline::Support::Drawn, SubpixelOrder::Rgb),
        (FontSmoothing::Windfoil, outline::Support::Unavailable, SubpixelOrder::Rgb),
        (FontSmoothing::WindfoilChromium, outline::Support::Drawn, SubpixelOrder::Rgb),
        (FontSmoothing::WindfoilRgb, outline::Support::Drawn, SubpixelOrder::Rgb),
        (FontSmoothing::WindfoilRgb, outline::Support::Drawn, SubpixelOrder::Bgr),
        (FontSmoothing::On, outline::Support::Unavailable, SubpixelOrder::Rgb),
        (FontSmoothing::Off, outline::Support::Unavailable, SubpixelOrder::Rgb),
        (FontSmoothing::DirectWrite, outline::Support::Unavailable, SubpixelOrder::Rgb),
        (FontSmoothing::ClearType, outline::Support::Drawn, SubpixelOrder::Rgb),
    ];
    let style = TextStyle::new(14.0, 400.0);
    let mut layout_ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let layout = layout_ts.layout_rich(text, &spans, style, 1.0, None);
    let range = 0..layout.len();

    crate::raster::support::with_dual_source_for_test(true, || {
        for (mode, support, order) in configs {
            for glide in [[0.0f32, 0.0], [0.25, -0.375]] {
                for k in [1.0f32, 1.25] {
                    let mut ts_ref = setup_ts(mode, support, order, glide, zero_rgba, &spans);
                    let mut ts_lines = setup_ts(mode, support, order, glide, zero_rgba, &spans);
                    let mut ts_cached = setup_ts(mode, support, order, glide, zero_rgba, &spans);
                    let mut ts_x = setup_ts(mode, support, order, glide, zero_rgba, &spans);

                    let mut exp = Vec::new();
                    emit_reference_push_glyph(&mut ts_ref, &layout, origin, k, true, None, &mut exp);
                    assert!(!exp.is_empty());
                    assert_eq!(exp[0].ink, 0);
                    let exp_bits: Vec<QuadBits> = exp.iter().map(quad_bits).collect();

                    let mut lines_cold = Vec::new();
                    let mut lines_warm = Vec::new();
                    ts_lines.glyphs_in_lines(&layout, range.clone(), origin, k, true, &mut lines_cold);
                    ts_lines.glyphs_in_lines(&layout, range.clone(), origin, k, true, &mut lines_warm);
                    assert_eq!(lines_cold.iter().map(quad_bits).collect::<Vec<_>>(), exp_bits, "lines cold {mode:?} {glide:?} {k}");
                    assert_eq!(lines_warm.iter().map(quad_bits).collect::<Vec<_>>(), exp_bits, "lines warm {mode:?} {glide:?} {k}");
                    assert_eq!(ts_lines.atlas.map.len(), ts_ref.atlas.map.len(), "atlas map len {mode:?} {glide:?} {k}");

                    layout.clear_inline_masks();
                    let mut cached_cold = Vec::new();
                    let mut cached_warm = Vec::new();
                    ts_cached.glyphs_in_lines_cached(&layout, range.clone(), origin, k, true, &mut cached_cold);
                    ts_cached.glyphs_in_lines_cached(&layout, range.clone(), origin, k, true, &mut cached_warm);
                    assert_eq!(cached_cold.iter().map(quad_bits).collect::<Vec<_>>(), exp_bits, "cached cold {mode:?} {glide:?} {k}");
                    assert_eq!(cached_warm.iter().map(quad_bits).collect::<Vec<_>>(), exp_bits, "cached warm {mode:?} {glide:?} {k}");

                    let mut in_x_cold = Vec::new();
                    let mut in_x_warm = Vec::new();
                    ts_x.glyphs_in_lines_in_x(&layout, range.clone(), origin, k, true, x_band.clone(), &mut in_x_cold);
                    ts_ref.glyphs_in_lines_in_x(&layout, range.clone(), origin, k, true, x_band.clone(), &mut in_x_warm);
                    let exp_x = filter_x(&exp, &x_band);
                    assert!(!exp_x.is_empty());
                    assert_draw_bits(&filter_x(&in_x_cold, &x_band), &exp_x, false, "in_x cold");
                    assert_draw_bits(&filter_x(&in_x_warm, &x_band), &exp_x, true, "in_x warm");
                }
            }
        }
    });

    // Per-cluster offsets vary `raster.glide` per glyph; verify 0-ULP parity and glide restoration.
    for mode in [FontSmoothing::Windfoil, FontSmoothing::On, FontSmoothing::DirectWrite] {
        let glide = [0.125f32, -0.25];
        let mut ts_ref = setup_ts(mode, outline::Support::Drawn, SubpixelOrder::Rgb, glide, zero_rgba, &spans);
        let mut ts_off = setup_ts(mode, outline::Support::Drawn, SubpixelOrder::Rgb, glide, zero_rgba, &spans);
        let mut exp = Vec::new();
        let mut got = Vec::new();
        emit_reference_push_glyph(&mut ts_ref, &layout, origin, 1.0, true, Some(&offset), &mut exp);
        ts_off.glyphs_in_lines_with_offsets(&layout, range.clone(), origin, 1.0, true, &mut got, Some(&offset));
        assert_eq!(got.iter().map(quad_bits).collect::<Vec<_>>(), exp.iter().map(quad_bits).collect::<Vec<_>>());
        assert_eq!(ts_off.raster.glide.map(f32::to_bits), glide.map(f32::to_bits));
    }

    // `glyph_effect` bypasses `ResolvedAtlasRun` and matches direct `push_glyph`.
    let mut ts_fx_ref = setup_ts(FontSmoothing::Windfoil, outline::Support::Drawn, SubpixelOrder::Rgb, [0.0; 2], zero_rgba, &spans);
    let mut ts_fx_run = setup_ts(FontSmoothing::Windfoil, outline::Support::Drawn, SubpixelOrder::Rgb, [0.0; 2], zero_rgba, &spans);
    ts_fx_ref.set_glyph_effect(Some(GlyphEffect::Stroke { width_px: 1.5 }));
    ts_fx_run.set_glyph_effect(Some(GlyphEffect::Stroke { width_px: 1.5 }));
    let mut fx_exp = Vec::new();
    let mut fx_got = Vec::new();
    emit_reference_push_glyph(&mut ts_fx_ref, &layout, origin, 1.0, true, None, &mut fx_exp);
    ts_fx_run.glyphs_in_lines(&layout, range.clone(), origin, 1.0, true, &mut fx_got);
    assert_eq!(fx_got.iter().map(quad_bits).collect::<Vec<_>>(), fx_exp.iter().map(quad_bits).collect::<Vec<_>>());
    assert!(!fx_got.is_empty());

    // Empty and completely x-culled runs leave the atlas untouched.
    let mut ts_empty = setup_ts(FontSmoothing::Windfoil, outline::Support::Drawn, SubpixelOrder::Rgb, [0.0; 2], zero_rgba, &[]);
    let empty_layout = ts_empty.layout_rich("", &[], style, 1.0, None);
    let mut out = Vec::new();
    ts_empty.glyphs_in_lines(&empty_layout, 0..empty_layout.len(), origin, 1.0, false, &mut out);
    ts_empty.glyphs_in_lines_in_x(&layout, range, origin, 1.0, false, 10_000.0..10_100.0, &mut out);
    assert!(out.is_empty());
    assert!(ts_empty.atlas.map.is_empty());
    assert!(!ts_empty.atlas.has_pending_fills());
}

#[test]
fn windfoil_atlas_miss_uses_cached_face_kind_and_outline_without_sfnt_parse() {
    let cached_bad = FontBlob::from_static(&[0u8; 4]);
    let face = Face {
        font: FontData::new(cached_bad.clone(), 0),
        size: 14.0,
        coords_key: 0,
        skew: 0,
        bold: false,
        baseline: 11.0,
    };
    let texels = [[1u32, 2, 3, 4]; 4];
    let okey = outline::Key { font: cached_bad.id(), index: 0, glyph: 7, coords: 0, skew: 0, hinted: 0 };

    for mode in [FontSmoothing::Windfoil, FontSmoothing::WindfoilChromium] {
        let mut r = crate::raster::RasterState::empty();
        r.respect_user_smoothing = false;
        r.apple.set_pipeline(if mode == FontSmoothing::Windfoil {
            ApplePipeline::SMOOTHED
        } else {
            ApplePipeline::UNSMOOTHED
        });
        r.face_kinds.insert((cached_bad.id(), 0), FaceKind::Plain);
        r.apple.metrics.insert((cached_bad.id(), 0, 0), None);
        let mut atlas = Atlas::new();
        atlas.outlines.set_support(outline::Support::Drawn);
        assert!(matches!(
            atlas.outlines.insert_glyph_texels(okey, &texels, [1.0, -2.0, 9.0, 10.0], 1000.0),
            outline::Found::Outline(_)
        ));
        let mut run = r.prepare_atlas_run(mode, &face, 1.0);
        let at = [3.25f32, 11.0];
        let pen = place(at, run.font_size(), r.glide, run.quarter_pens());
        let mut out = Vec::new();
        assert!(matches!(
            r.push_glyph_atlas_run(&mut atlas, &mut run, &face, &[], 7, at, pen, 0, 0, &mut out),
            Placed::Atlas(_, _)
        ));
        assert_eq!(out.len(), 1);
        assert!(atlas.has_pending_fills());

        // Second subpixel phase misses `atlas.map` yet hits both `run.face_kind` and cached outline.
        let at2 = [3.5f32, 11.0];
        let pen2 = place(at2, run.font_size(), r.glide, run.quarter_pens());
        assert!(matches!(
            r.push_glyph_atlas_run(&mut atlas, &mut run, &face, &[], 7, at2, pen2, 0, 1, &mut out),
            Placed::Atlas(_, _)
        ));
        assert_eq!(out.len(), 2);
    }

    // Uncached invalid font returns `Placed::Other` and does not pollute `face_kinds`.
    let bad = FontBlob::from_static(&[0u8; 4]);
    let bad_face = Face { font: FontData::new(bad.clone(), 0), ..face };
    let mut r = crate::raster::RasterState::empty();
    r.respect_user_smoothing = false;
    let mut atlas = Atlas::new();
    let mut out = Vec::new();
    let placed = r.push_glyph_atlas(&mut atlas, FontSmoothing::WindfoilChromium, &bad_face, &[], 1, [0.0, 0.0], 1.0, 0, 0, &mut out);
    assert!(matches!(placed, Placed::Other));
    assert!(out.is_empty());
    assert!(!r.face_kinds.contains_key(&(bad.id(), 0)));
}

#[test]
fn take_fills_retains_inner_capacity_defers_unbacked_and_trims() {
    let mk_key = |g: u32| GlyphKey::new(1, 0, g, 14.0f32.to_bits(), 0, 0, 0, 0, 0, 0, false);
    let mk_fill = |record: u32, coverage: u32| Fill {
        record,
        hint: 0,
        scale: 1.0,
        radius: 0.0,
        pen: [0.0; 2],
        coverage,
    };

    let mut atlas = Atlas::new();
    atlas.outlines = outline::OutlineStore::from_texels(vec![[0; 4], [1, 0, 0, 0]]);
    for g in 0u32..128 {
        assert!(atlas.reserve(mk_key(g), 8, 8, 0, 0, mk_fill(1, 0)).is_some());
    }
    let cap_peak = atlas.fills[0].capacity();
    assert!(cap_peak >= 128);
    assert!(atlas.has_pending_fills());

    let drained = atlas.take_fills();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].0, 0);
    assert_eq!(drained[0].1.len(), 128);
    assert!(!atlas.has_pending_fills());
    assert!(atlas.fills[0].is_empty());
    assert!(atlas.fills[0].capacity() >= cap_peak);

    // A repeat drain with retained empty inner queues must return empty and keep `idle_trims`.
    atlas.outline_epoch = OutlineEpochState::Settled { idle_trims: 1 };
    assert!(atlas.take_fills().is_empty());
    assert_eq!(atlas.outline_epoch, OutlineEpochState::Settled { idle_trims: 1 });

    // `trim_unused` shrinks retained empty queue capacity back toward the floor; `release_masks` frees it.
    atlas.trim_unused();
    assert!(atlas.fills[0].capacity() < cap_peak);
    assert!(atlas.fills[0].capacity() >= 16);
    atlas.release_masks();
    assert!(atlas.fills.is_empty());

    // `take_cpu_fills` drains CPU-backed entries, defers unbacked GPU entries, and evicts unbacked BGR.
    atlas.outlines = outline::OutlineStore::from_texels(vec![[0; 4], [1, 0, 0, 0]]);
    let k_cpu = mk_key(200);
    let k_gpu = mk_key(201);
    let k_bgr = mk_key(202);
    assert!(atlas.reserve(k_cpu, 8, 8, 0, 0, mk_fill(1, 0)).is_some());
    assert!(atlas.reserve(k_gpu, 8, 8, 0, 0, mk_fill(5, 0)).is_some());
    assert!(atlas.reserve(k_bgr, 24, 8, 0, 0, mk_fill(5, COVERAGE_LCD_BGR)).is_some());
    let cap_before_cpu = atlas.fills[0].capacity();

    let cpu = atlas.take_cpu_fills();
    assert_eq!(cpu.len(), 1);
    assert_eq!(cpu[0].1.len(), 1);
    assert_eq!(cpu[0].1[0].fill.record, 1);
    assert!(matches!(atlas.map.get(&k_cpu), Some(Residency::Uploaded(_))));
    assert!(matches!(atlas.map.get(&k_gpu), Some(Residency::Pending(..))));
    assert!(!atlas.map.contains_key(&k_bgr));
    assert_eq!(atlas.fills[0], [k_gpu]);
    assert!(atlas.has_pending_fills());
    assert!(atlas.fills[0].capacity() >= cap_before_cpu);

    let gpu = atlas.take_fills();
    assert_eq!(gpu.len(), 1);
    assert_eq!(gpu[0].1.len(), 1);
    assert_eq!(gpu[0].1[0].fill.record, 5);
    assert!(matches!(atlas.map.get(&k_gpu), Some(Residency::Filled(..))));
    assert!(!atlas.has_pending_fills());
    assert!(atlas.fills[0].capacity() >= cap_before_cpu);
}
