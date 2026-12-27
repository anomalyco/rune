use super::*;

#[test]
fn ink_spans_do_not_overflow_at_65536() {
    let mut spans: Vec<Span> = (0..65_537)
        .map(|i| {
            let color = if i % 2 == 0 { Color::BLACK } else { Color::WHITE };
            Span::new(i, i + 1).color(color)
        })
        .collect();
    let mut out = Vec::new();
    set_ink_spans(&mut out, &spans);
    assert_eq!(out.len(), 65_537);
    assert_eq!(out[65_534], (65_534, 65_535, 65_535));
    assert_eq!(out[65_535], (65_535, 65_536, 65_536));
    assert_eq!(out[65_536], (65_536, 65_537, 65_537));

    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::BLACK, &spans);
    let mut cursor = 0;
    assert_eq!(ts.ink_at(0, &mut cursor), 1);
    assert_eq!(ts.ink_at(65_535, &mut cursor), 65_536);
    assert_eq!(ts.ink_at(65_536, &mut cursor), 65_537);

    // Emit real glyph quads (direct and cached) for a tiny text whose coloured spans sit past
    // index 65_535, exercising both the overlapping path and rasteriser ink lookups.
    spans.clear();
    spans.resize(65_535, Span::new(0, 0));
    spans.push(Span::new(0, 2).color(Color::BLACK));
    spans.push(Span::new(1, 3).color(Color::WHITE));
    let layout = ts.layout_rich("ABC", &spans, TextStyle::new(14.0, 400.0), 1.0, None);
    ts.set_glyph_inks(Color::BLACK, &spans);

    let mut direct = Vec::new();
    ts.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut direct);
    assert_eq!(direct.len(), 3);
    assert_eq!(direct.iter().map(|q| q.ink).collect::<Vec<_>>(), [65_536, 65_537, 65_537]);
    assert_eq!(spans[direct[0].ink as usize - 1].color, Some(Color::BLACK));
    assert_eq!(spans[direct[1].ink as usize - 1].color, Some(Color::WHITE));
    assert_eq!(spans[direct[2].ink as usize - 1].color, Some(Color::WHITE));

    let mut cached = Vec::new();
    ts.glyphs_in_band_cached(&layout, [0.0, 0.0], 1.0, true, f32::NEG_INFINITY..f32::INFINITY, &mut cached);
    assert_eq!(cached.len(), 3);
    assert_eq!(cached.iter().map(|q| q.ink).collect::<Vec<_>>(), [65_536, 65_537, 65_537]);
}

fn reference_ink_spans(spans: &[Span]) -> Vec<(u32, u32, u32)> {
    let input: Vec<(u32, u32, u32)> = spans
        .iter()
        .enumerate()
        .filter_map(|(i, s)| (s.start < s.end && s.color.is_some()).then_some((s.start, s.end, i as u32 + 1)))
        .collect();
    if input.is_empty() {
        return Vec::new();
    }
    let mut bounds = Vec::with_capacity(input.len() * 2);
    for &(a, b, _) in &input {
        bounds.push(a);
        bounds.push(b);
    }
    bounds.sort_unstable();
    bounds.dedup();
    let mut out: Vec<(u32, u32, u32)> = Vec::new();
    for w in bounds.windows(2) {
        let (a, b) = (w[0], w[1]);
        if let Some(&(_, _, ink)) = input.iter().rev().find(|&&(sa, sb, _)| sa <= a && b <= sb) {
            if let Some(last) = out.last_mut().filter(|l| l.1 == a && l.2 == ink) {
                last.1 = b;
            } else {
                out.push((a, b, ink));
            }
        }
    }
    out
}

#[test]
fn set_ink_spans_matches_reference_on_overlapping_and_unsorted_inputs() {
    let cases = vec![
        vec![
            Span::new(10, 20).color(Color::BLACK),
            Span::new(0, 15).color(Color::WHITE),
            Span::new(4, 12).bold(), // no colour: ignored but occupies span ordinal
            Span::new(5, 12).color(Color::BLACK),
            Span::new(8, 8).color(Color::WHITE), // empty: ignored
            Span::new(12, 18).color(Color::WHITE),
        ],
        vec![
            Span::new(0, 30).color(Color::BLACK),
            Span::new(5, 10).color(Color::WHITE),
            Span::new(15, 20).color(Color::WHITE),
            Span::new(0, 30).color(Color::BLACK), // fully shadows earlier spans
        ],
        vec![
            Span::new(20, 25).color(Color::BLACK),
            Span::new(10, 15).color(Color::WHITE),
            Span::new(0, 5).color(Color::BLACK),
        ],
    ];
    let mut out = Vec::new();
    for spans in cases {
        set_ink_spans(&mut out, &spans);
        assert_eq!(out, reference_ink_spans(&spans));
    }
}

#[test]
fn set_ink_spans_overlap_path_scales_linearly() {
    let measure = |n: usize| -> usize {
        let spans: Vec<Span> = (0..n)
            .map(|i| {
                let c = if i % 2 == 0 { Color::BLACK } else { Color::WHITE };
                Span::new(i * 2, i * 2 + 16).color(c)
            })
            .collect();
        let mut out = Vec::new();
        let _ = crate::layout::span_map::take_span_scan_steps();
        set_ink_spans(&mut out, &spans);
        let steps = crate::layout::span_map::take_span_scan_steps();
        assert_eq!(out.first().unwrap().0, 0);
        assert_eq!(out.last().unwrap().1, (n * 2 + 14) as u32);
        steps
    };

    let s200 = measure(200);
    let s400 = measure(400);
    assert!(
        s400 <= 400 * 12,
        "expected linear sweep steps for 400 overlapping ink spans, got {s400} (s200={s200})"
    );
    assert!(
        s400 * 10 <= s200 * 25,
        "doubling overlapping ink spans should scale ~2x, not ~4x (s200={s200}, s400={s400})"
    );
}

#[test]
fn place_and_atlas_quad_canonicalize_negative_zero_y() {
    let glyph = AtlasGlyph::new(0, 1, 1, 8, 10, 0, 0, false);
    for skia in [false, true] {
        let ([fx_rest, fy_rest], sub_rest) = place([0.0, -0.25], 16.0, [0.0, 0.0], skia);
        let ([fx_neg, fy_neg], sub_neg) = place([0.0, -0.25], 16.0, [0.0, -0.05], skia);
        assert_eq!(fx_rest.to_bits(), fx_neg.to_bits());
        assert_eq!(fy_rest.to_bits(), 0.0f32.to_bits());
        assert_eq!(fy_neg.to_bits(), 0.0f32.to_bits());
        assert_eq!(sub_rest, sub_neg);

        let q_rest = atlas_quad(glyph, fx_rest, fy_rest, 0, 0);
        let q_neg = atlas_quad(glyph, fx_neg, fy_neg, 0, 0);
        assert_eq!(q_rest.rect.map(f32::to_bits), q_neg.rect.map(f32::to_bits));
        assert_eq!(q_neg.rect[1].to_bits(), 0.0f32.to_bits());
    }
    let q_direct = atlas_quad(glyph, 0.0, -0.0, 0, 0);
    assert_eq!(q_direct.rect[1].to_bits(), 0.0f32.to_bits());
}

/// Builds a rasterizable synthetic ligature font by cloning `IBMPlexMono-Regular.ttf`'s real
/// `glyf`/`loca` outlines on non-empty GIDs `4..=15`, overriding `hmtx` advances for ligature
/// GIDs `12..=15` (`1400`/`2100` at 1000 UPEM), and installing `cmap` + `GSUB` `liga`
/// (`ab`->12, `abc`->13, `אב`->14, `אבג`->15).
fn build_rasterizable_ligature_sfnt() -> Vec<u8> {
    const BASE: &[u8] = include_bytes!("../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
    let b16 = |v: &mut Vec<u8>, s: &[u16]| for &x in s { v.extend_from_slice(&x.to_be_bytes()); };
    let b32 = |v: &mut Vec<u8>, s: &[u32]| for &x in s { v.extend_from_slice(&x.to_be_bytes()); };
    let num = u16::from_be_bytes([BASE[4], BASE[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = BASE[12..12 + num * 16]
        .as_chunks::<16>()
        .0
        .iter()
        .filter_map(|rec| {
            let tag: [u8; 4] = rec[0..4].try_into().unwrap();
            if matches!(&tag, b"DSIG" | b"GDEF" | b"GPOS" | b"GSUB" | b"cmap" | b"meta" | b"name") {
                return None;
            }
            let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
            let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
            Some((tag, BASE[off..off + len].to_vec()))
        })
        .collect();
    for (tag, data) in &mut tables {
        if tag == b"hmtx" {
            for (gid, adv) in [(12usize, 1400u16), (13, 2100), (14, 1400), (15, 2100)] {
                data[gid * 4..gid * 4 + 2].copy_from_slice(&adv.to_be_bytes());
            }
        } else if tag == b"post" && data.len() >= 16 {
            data[12..16].copy_from_slice(&0u32.to_be_bytes());
        }
    }
    let mut cmap = Vec::new();
    b16(&mut cmap, &[0, 1, 3, 10]);
    b32(&mut cmap, &[12]);
    b16(&mut cmap, &[12, 0]);
    b32(&mut cmap, &[52, 0, 3, 0x20, 0x20, 1, 0x61, 0x64, 4, 0x05D0, 0x05D3, 8]);
    let mut gsub = Vec::new();
    b16(&mut gsub, &[1, 0, 10, 42, 56, 3]);
    for t in [b"DFLT", b"hebr", b"latn"] { gsub.extend_from_slice(t); b16(&mut gsub, &[20]); }
    b16(&mut gsub, &[4, 0, 0, 0xFFFF, 1, 0, 1]);
    gsub.extend_from_slice(b"liga");
    b16(&mut gsub, &[
        8, 0, 1, 0, 1, 4, 4, 0, 1, 8, 1, 10, 2, 18, 38, 1, 2, 4, 8,
        2, 6, 14, 13, 3, 5, 6, 12, 2, 5,
        2, 6, 14, 15, 3, 9, 10, 14, 2, 9,
    ]);
    let (mut name, mut strs) = (Vec::new(), Vec::new());
    let recs = [(1u16, "SynthLigRender"), (2, "Regular"), (4, "SynthLigRender"), (6, "SynthLigRender")];
    b16(&mut name, &[0, recs.len() as u16, 6 + 12 * recs.len() as u16]);
    for (id, s) in recs {
        let at = strs.len() as u16;
        for u in s.encode_utf16() { b16(&mut strs, &[u]); }
        b16(&mut name, &[3, 1, 0x0409, id, strs.len() as u16 - at, at]);
    }
    name.extend_from_slice(&strs);
    tables.extend([(*b"GSUB", gsub), (*b"cmap", cmap), (*b"name", name)]);
    tables.sort_by_key(|(tag, _)| *tag);
    let count = tables.len() as u16;
    let mut es = 0u16;
    while (1u16 << (es + 1)) <= count { es += 1; }
    let sr = (1u16 << es) * 16;
    let (mut out, mut off) = (vec![0u8, 1, 0, 0], 12 + tables.len() * 16);
    b16(&mut out, &[count, sr, es, count * 16 - sr]);
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        b32(&mut out, &[0, off as u32, data.len() as u32]);
        off += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        out.resize((out.len() + 3) & !3, 0);
    }
    out
}

#[test]
fn multi_span_ltr_and_rtl_ligatures_emit_matching_quad_positions_direct_and_cached() {
    use crate::engine::{
        AnalysisMode, BaseDirection, BreakParams, EngineScratch, FamilyStack, LineBreakConfig, SpanInput,
    };

    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .with_font(build_rasterizable_ligature_sfnt())
            .families("SynthLigRender", "SynthLigRender")
            .system_fonts(false),
    );
    let fam = ts.font_state.fonts.family_id("SynthLigRender").expect("SynthLigRender registered");
    let mut scratch = EngineScratch::new();
    let base = SpanInput::plain(FamilyStack::from_slice(&[fam]), 10.0);

    let emit_rects = |ts: &mut TextSystem, scratch: &mut EngineScratch, text: &str, split: Option<usize>, dir: BaseDirection| {
        let overrides = split.map_or_else(Vec::new, |sb| {
            let mut sp = base.clone();
            sp.span_id = 1;
            sp.range = sb..text.len();
            vec![sp]
        });
        let shaped = scratch.shape_paragraph(
            text, &base, &overrides, &[], &[], dir, AnalysisMode::default(),
            LineBreakConfig::default(), false, &ts.font_state.fonts,
        );
        let bp = scratch.break_paragraph(shaped, &BreakParams::default());
        let mut direct = Vec::new();
        ts.glyphs_for_layout(&bp, 1.0, [0.0, 0.0], true, &mut direct);
        let mut cached = Vec::new();
        ts.glyphs_in_band_cached(&bp, [0.0, 0.0], 1.0, true, f32::NEG_INFINITY..f32::INFINITY, &mut cached);
        let to_rects = |qs: &[GlyphQuad]| -> Vec<[u32; 4]> {
            qs.iter().map(|q| q.rect.map(f32::to_bits)).collect()
        };
        let d_rects = to_rects(&direct);
        let c_rects = to_rects(&cached);
        assert_eq!(d_rects, c_rects, "direct and cached render paths must emit identical quads for {text:?} split={split:?}");
        (direct, d_rects)
    };

    // LTR 2-glyph (`dabd`, split at 2 -> final `d` must paint 20 px after first `d`, not 13 px)
    // and 3-glyph (`dabcd`, split at 2 and 3 -> final `d` 27 px after first `d`).
    let (u_l2_q, u_l2) = emit_rects(&mut ts, &mut scratch, "dabd", None, BaseDirection::Ltr);
    assert_eq!(u_l2_q.len(), 3);
    assert_eq!(u_l2_q[2].rect[0] - u_l2_q[0].rect[0], 20.0);
    let (s_l2_q, s_l2) = emit_rects(&mut ts, &mut scratch, "dabd", Some(2), BaseDirection::Ltr);
    assert_eq!(s_l2, u_l2);
    assert_eq!(s_l2_q[2].rect[0] - s_l2_q[0].rect[0], 20.0);

    let (u_l3_q, u_l3) = emit_rects(&mut ts, &mut scratch, "dabcd", None, BaseDirection::Ltr);
    assert_eq!(u_l3_q.len(), 3);
    assert_eq!(u_l3_q[2].rect[0] - u_l3_q[0].rect[0], 27.0);
    for sb in [2, 3] {
        let (_, s_l3) = emit_rects(&mut ts, &mut scratch, "dabcd", Some(sb), BaseDirection::Ltr);
        assert_eq!(s_l3, u_l3);
    }

    // RTL 2-glyph (`דאבד`, split at 4) and 3-glyph (`דאבגד`, split at 4 and 6).
    let rtl2 = "\u{05D3}\u{05D0}\u{05D1}\u{05D3}";
    let (u_r2_q, u_r2) = emit_rects(&mut ts, &mut scratch, rtl2, None, BaseDirection::Rtl);
    assert_eq!(u_r2_q.len(), 3);
    assert_eq!(u_r2_q[2].rect[0] - u_r2_q[0].rect[0], 20.0);
    let (_, s_r2) = emit_rects(&mut ts, &mut scratch, rtl2, Some(4), BaseDirection::Rtl);
    assert_eq!(s_r2, u_r2);

    let rtl3 = "\u{05D3}\u{05D0}\u{05D1}\u{05D2}\u{05D3}";
    let (u_r3_q, u_r3) = emit_rects(&mut ts, &mut scratch, rtl3, None, BaseDirection::Rtl);
    assert_eq!(u_r3_q.len(), 3);
    assert_eq!(u_r3_q[2].rect[0] - u_r3_q[0].rect[0], 27.0);
    for sb in [4, 6] {
        let (_, s_r3) = emit_rects(&mut ts, &mut scratch, rtl3, Some(sb), BaseDirection::Rtl);
        assert_eq!(s_r3, u_r3);
    }
}

#[test]
fn external_glyph_run_builder_and_invalid_input_guards() {
    let mut ts = TextSystem::default();
    let empty_blob = FontBlob::from_static(&[]);
    let invalid_blob = FontBlob::from_static(b"not-a-font");
    let glyphs = [
        ExternalGlyph { glyph_id: 1, pos: [0.0, 12.0] },
        ExternalGlyph { glyph_id: 2, pos: [f32::NAN, 12.0] },
        ExternalGlyph { glyph_id: 3, pos: [8.0, f32::INFINITY] },
    ];
    let run = ExternalGlyphRun::new(&invalid_blob, 16.0, &glyphs)
        .face_index(2)
        .normalized_coords(&[0, 8192])
        .fake_bold(true)
        .skew_degrees(200);
    assert_eq!(run.face_index, 2);
    assert_eq!(run.normalized_coords, &[0, 8192]);
    assert!(run.fake_bold);
    assert_eq!(run.skew_degrees, 63);

    let mut out = Vec::new();
    ts.glyphs_for_external_run(&ExternalGlyphRun::new(&empty_blob, 16.0, &glyphs), [0.0, 0.0], &mut out);
    ts.glyphs_for_external_run(&ExternalGlyphRun::new(&invalid_blob, 0.0, &glyphs), [0.0, 0.0], &mut out);
    ts.glyphs_for_external_run(&ExternalGlyphRun::new(&invalid_blob, -4.0, &glyphs), [0.0, 0.0], &mut out);
    ts.glyphs_for_external_run(&ExternalGlyphRun::new(&invalid_blob, f32::NAN, &glyphs), [0.0, 0.0], &mut out);
    ts.glyphs_for_external_run(&ExternalGlyphRun::new(&invalid_blob, 16.0, &[]), [0.0, 0.0], &mut out);
    ts.glyphs_for_external_run(&run, [f32::NAN, 0.0], &mut out);
    ts.glyphs_for_external_run(&run, [0.0, 0.0], &mut out);
    assert!(out.is_empty());
}

#[test]
fn external_glyph_run_unhinted_subpixel_y_skew_x_and_fake_bold() {
    const PLEX: &[u8] = include_bytes!("../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
    let blob = FontBlob::from_static(PLEX);
    let fr = rune_font::FontRef::from_index(PLEX, 0).expect("parse bundled font");
    let gid = fr.cmap().expect("cmap").map('H').expect("glyph H").to_u16();
    let mut ts = TextSystem::default();

    let emit = |ts: &mut TextSystem, pos: [f32; 2], skew_x: f32, bold: bool, sub_y: bool| {
        let g = [ExternalGlyph { glyph_id: gid, pos }];
        let run = ExternalGlyphRun::new(&blob, 24.0, &g)
            .unhinted(true)
            .subpixel_y(sub_y)
            .skew_x(skew_x)
            .fake_bold(bold);
        let mut out = Vec::new();
        ts.glyphs_for_external_run(&run, [0.0, 0.0], &mut out);
        assert_eq!(out.len(), 1, "expected 1 quad for H");
        out[0]
    };

    // Quarter-pixel Y produces distinct atlas entries when subpixel_y is true, and hits cache on repeat.
    let q0 = emit(&mut ts, [10.0, 30.0], 0.0, false, true);
    let q0_again = emit(&mut ts, [10.0, 30.0], 0.0, false, true);
    let q_half_y = emit(&mut ts, [10.0, 30.5], 0.0, false, true);
    assert_eq!(q0.uv, q0_again.uv, "reusing FontBlob must hit glyph atlas cache");
    assert_ne!(q0.uv, q_half_y.uv, "quarter-px Y phase 0.5 must get its own atlas mask");

    // Signed float skew_x distinguishes -0.25 (right lean) from +0.25 (left lean) and 0.0.
    let q_neg = emit(&mut ts, [10.0, 30.0], -0.25, false, true);
    let q_pos = emit(&mut ts, [10.0, 30.0], 0.25, false, true);
    assert_ne!(q_neg.uv, q_pos.uv);
    assert_ne!(q_neg.uv, q0.uv);
    assert!(q_neg.rect[0] > q_pos.rect[0], "negative skew_x must lean right: neg={:?} pos={:?}", q_neg.rect, q_pos.rect);

    // Symmetric fake bold widens the glyph mask compared to regular.
    let q_bold = emit(&mut ts, [10.0, 30.0], 0.0, true, true);
    assert_ne!(q_bold.uv, q0.uv);
    assert!(q_bold.rect[2] >= q0.rect[2], "fake bold must not narrow glyph");

    // Out-of-range face_index (> u16::MAX) is ignored cleanly without tripping GlyphKey debug_assert.
    let mut bad = Vec::new();
    let g = [ExternalGlyph { glyph_id: gid, pos: [0.0, 20.0] }];
    ts.glyphs_for_external_run(&ExternalGlyphRun::new(&blob, 24.0, &g).face_index(u32::MAX), [0.0, 0.0], &mut bad);
    assert!(bad.is_empty());
    assert_eq!(std::mem::size_of::<crate::atlas::GlyphKey>(), 32);
}
