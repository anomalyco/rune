use crate::PositionedItem;
use rune_core::tok::TextStyle;
use rune_font::{F2Dot14, FontRef, GlyphId, GlyphScratch, tags};

use super::{glyph_bounds, run_mark_y_offsets};
use crate::TextSystem;

const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

#[test]
fn adjacent_math_symbols_in_mono_keep_clear_ink_gap() {
    let mut ts = TextSystem::new_local(&[PLEX], ("IBM Plex Mono", "IBM Plex Mono"));
    let text = "∑∫√∞≠≤≥→";
    let scale = 1.5;
    let layout = ts.layout_rich(text, &[], TextStyle::new(13.0, 400.0).mono(), scale, None);

    let mut boxes: Vec<(f32, f32)> = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let font = run.font();
            let font_ref = FontRef::from_index(font.blob.as_ref(), font.index).unwrap();
            let coords: Vec<F2Dot14> = run
                .normalized_coords()
                .iter()
                .map(|c| F2Dot14::from_raw(*c))
                .collect();
            let mut scratch = GlyphScratch::new();
            let mut x = gr.offset();
            for g in gr.glyphs() {
                let [x_min, _, x_max, _] =
                    glyph_bounds(&font_ref, g.id, run.font_size(), &coords, &mut scratch).unwrap();
                boxes.push((x + g.x + x_min, x + g.x + x_max));
                x += g.advance;
            }
        }
    }
    assert_eq!(boxes.len(), text.chars().count());
    for (i, pair) in boxes.windows(2).enumerate() {
        assert!(
            pair[0].1 + 0.5 <= pair[1].0,
            "symbol pair {i} collided: left_max={}, right_min={}",
            pair[0].1,
            pair[1].0
        );
    }
}

#[test]
fn stacked_combining_marks_lift_cleanly_above_earlier_diacritic() {
    let mut ts = TextSystem::with_config(
        crate::FontConfig::new()
            .fonts(&[PLEX])
            .families("IBM Plex Mono", "IBM Plex Mono")
            .system_fonts(false),
    );
    for sample in ["a\u{0308}\u{0304}", "\u{00E4}\u{0304}"] {
        let layout = ts.layout_rich(sample, &[], TextStyle::new(14.0, 400.0).mono(), 1.5, None);
        let mut found_run = false;
        for line in layout.lines() {
            for item in line.items() {
                let PositionedItem::GlyphRun(gr) = item else { continue };
                let ys = run_mark_y_offsets(&gr).expect("stacked marks in IBM Plex Mono should adjust y");
                let run = gr.run();
                let font = run.font();
                let font_ref = FontRef::from_index(font.blob.as_ref(), font.index).unwrap();
                let mut scratch = GlyphScratch::new();
                let glyphs: Vec<_> = gr.glyphs().collect();
                assert_eq!(ys.len(), glyphs.len());
                assert!(glyphs.len() >= 2);
                let last = glyphs.len() - 1;
                let prev_b = glyph_bounds(&font_ref, glyphs[last - 1].id, run.font_size(), &[], &mut scratch).unwrap();
                let mark_b = glyph_bounds(&font_ref, glyphs[last].id, run.font_size(), &[], &mut scratch).unwrap();
                let prev_top = ys[last - 1] - prev_b[3];
                let mark_bot = ys[last] - mark_b[1];
                assert!(
                    mark_bot <= prev_top - 0.5,
                    "stacked mark overlapped for {sample:?}: mark_bot={mark_bot}, prev_top={prev_top}"
                );
                found_run = true;
            }
        }
        assert!(found_run, "expected shaped glyph run for {sample:?}");
    }
}
#[test]
fn box_drawing_characters_are_not_collision_guarded() {
    assert!(!crate::fonts::fallback::is_collision_guarded_symbol('─'));
    assert!(!crate::fonts::fallback::is_collision_guarded_symbol('│'));
    assert!(!crate::fonts::fallback::is_collision_guarded_symbol('┌'));
    assert!(!crate::fonts::fallback::is_collision_guarded_symbol('⣿'));
    assert!(crate::fonts::fallback::is_collision_guarded_symbol('≤'));
    assert!(crate::fonts::fallback::is_collision_guarded_symbol('✂'));
    assert!(crate::fonts::fallback::is_collision_guarded_symbol('⌫'));
    assert!(crate::fonts::fallback::is_collision_guarded_symbol('\u{20E3}'));
}

/// Builds an `mkmk`-free Arabic SFNT font from `PLEX` (keeping `PLEX`'s `GPOS` table so
/// HarfRust does not run fallback mark stacking, while remapping `U+0628`/`U+064E`/`U+0651` to
/// `PLEX`'s `a`/`U+0308`/`U+0304` glyphs for deterministic native RTL `[mark2, mark1, base]`).
fn make_mkmk_free_arabic_plex() -> Vec<u8> {
    remap_plex_cmap(&[(0x0628, 'a'), (0x064E, '\u{0308}'), (0x0651, '\u{0304}')])
}

fn remap_plex_cmap(mapping: &[(u32, char)]) -> Vec<u8> {
    let cm = FontRef::from_data(PLEX).unwrap().cmap().unwrap();
    let gid = |ch| u32::from(cm.map(ch).filter(|&g| g != GlyphId::NOTDEF).unwrap().to_u16());
    let entries: Vec<(u32, u32)> = mapping.iter().map(|&(cp, ch)| (cp, gid(ch))).collect();
    let num = u16::from_be_bytes([PLEX[4], PLEX[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = PLEX[12..12 + num * 16]
        .as_chunks::<16>().0.iter()
        .filter_map(|rec| {
            let tag: [u8; 4] = rec[0..4].try_into().unwrap();
            if matches!(&tag, b"cmap" | b"GSUB") { return None; }
            let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
            let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
            Some((tag, PLEX[off..off + len].to_vec()))
        })
        .collect();
    let sub_len = (16 + 12 * entries.len()) as u32;
    let mut cmap = Vec::with_capacity(12 + sub_len as usize);
    for v in [0u16, 1, 3, 10] { cmap.extend_from_slice(&v.to_be_bytes()); }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    for v in [12u16, 0] { cmap.extend_from_slice(&v.to_be_bytes()); }
    for v in [sub_len, 0, entries.len() as u32] { cmap.extend_from_slice(&v.to_be_bytes()); }
    for (cp, gid) in entries {
        for v in [cp, cp, gid] { cmap.extend_from_slice(&v.to_be_bytes()); }
    }
    tables.push((*b"cmap", cmap));
    tables.sort_by_key(|(tag, _)| *tag);
    let count = tables.len() as u16;
    let mut es = 0u16;
    while (1u16 << (es + 1)) <= count { es += 1; }
    let sr = (1u16 << es) * 16;
    let mut out = vec![0, 1, 0, 0];
    for v in [count, sr, es, count * 16 - sr] { out.extend_from_slice(&v.to_be_bytes()); }
    let mut off = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        for v in [0u32, off as u32, data.len() as u32] { out.extend_from_slice(&v.to_be_bytes()); }
        off += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        out.resize((out.len() + 3) & !3, 0);
    }
    out
}

#[test]
fn rtl_stacked_combining_marks_lift_cleanly_above_earlier_diacritic() {
    let check = |ts: &mut TextSystem, sample: &str, expect_marks_first: bool| {
        let layout = ts.layout_rich(sample, &[], TextStyle::new(14.0, 400.0).mono(), 1.5, None);
        let mut found_rtl_run = false;
        for line in layout.lines() {
            for item in line.items() {
                let PositionedItem::GlyphRun(gr) = item else { continue };
                let run = gr.run();
                if !run.is_rtl() { continue; }
                let glyphs: Vec<_> = gr.glyphs().collect();
                if glyphs.len() < 2 { continue; }
                assert_eq!(super::marks_precede_base(&run), expect_marks_first, "cluster order for {sample:?}");
                let ys = run_mark_y_offsets(&gr).expect("RTL stacked marks should adjust y");
                let font = run.font();
                let font_ref = FontRef::from_index(font.blob.as_ref(), font.index).unwrap();
                let mut scratch = GlyphScratch::new();
                assert_eq!(ys.len(), glyphs.len());
                let drawn: Vec<(f32, [f32; 4])> = glyphs.iter().zip(&ys)
                    .filter_map(|(g, &y)| glyph_bounds(&font_ref, g.id, run.font_size(), &[], &mut scratch).map(|b| (y, b)))
                    .collect();
                assert!(drawn.len() >= 2, "expected at least 2 drawn RTL glyphs for {sample:?}");
                let (outer, inner) = if expect_marks_first {
                    (drawn[0], drawn[1])
                } else {
                    (drawn[drawn.len() - 1], drawn[drawn.len() - 2])
                };
                let mark_bot = outer.0 - outer.1[1];
                let prev_top = inner.0 - inner.1[3];
                assert!(
                    mark_bot <= prev_top - 0.5,
                    "RTL stacked mark overlapped for {sample:?}: mark_bot={mark_bot}, prev_top={prev_top}"
                );
                found_rtl_run = true;
            }
        }
        assert!(found_rtl_run, "expected shaped RTL glyph run for {sample:?}");
    };

    // 1. Native RTL Arabic (`[mark2, mark1, base]`) with an `mkmk`-free synthetic font.
    let mut ts_arabic = TextSystem::with_config(
        crate::FontConfig::new()
            .with_font(make_mkmk_free_arabic_plex())
            .families("IBM Plex Mono", "IBM Plex Mono")
            .system_fonts(false),
    );
    check(&mut ts_arabic, "\u{0628}\u{064E}\u{0651}", true);

    // 2. RLO-overridden Latin RTL (`[base, mark1, mark2]` after HarfRust native-dir flip).
    let mut ts_rlo = TextSystem::with_config(
        crate::FontConfig::new()
            .fonts(&[PLEX])
            .families("IBM Plex Mono", "IBM Plex Mono")
            .system_fonts(false),
    );
    for sample in ["\u{202E}a\u{0308}\u{0304}\u{202C}", "\u{202E}\u{00E4}\u{0304}\u{202C}"] {
        check(&mut ts_rlo, sample, false);
    }
}

#[test]
fn adjacent_emoji_keycaps_keep_clear_ink_gap() {

    use crate::fonts::blob::FontBlob as Blob;

    use crate::fonts::system_fonts::register_blob;
    use crate::fonts_tests::system_fonts::tests::make_test_font;

    // Build a deterministic keycap font where U+20E3 (gid 6) is a zero-advance enclosing box
    // whose outline extends past the digit advance, mimicking Windows Segoe UI Emoji keycaps.
    let mut font_bytes = make_test_font(
        "KeycapTest",
        &['\u{0001}', '\u{0002}', '\u{0003}', '1', '2', '\u{20E3}'],
        false,
    );
    let num_tables = u16::from_be_bytes([font_bytes[4], font_bytes[5]]) as usize;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        if &font_bytes[rec..rec + 4] == b"hmtx" {
            let off = u32::from_be_bytes(font_bytes[rec + 8..rec + 12].try_into().unwrap()) as usize;
            // Zero advanceWidth for gid 6 (U+20E3) so it overflows the preceding digit's advance.
            font_bytes[off + 6 * 4] = 0;
            font_bytes[off + 6 * 4 + 1] = 0;
            break;
        }
    }

    let mut ts = TextSystem::new_local(&[], ("KeycapTest", "KeycapTest"));
    register_blob(&mut ts.font_state.fonts, &mut ts.font_state.family_aliases, Blob::from_vec(font_bytes));
    ts.apply_emoji_family(Some("KeycapTest"));

    let text = "1\u{FE0F}\u{20E3}2\u{FE0F}\u{20E3}";
    let layout = ts.layout_rich(text, &[], TextStyle::new(14.0, 400.0), 1.5, None);

    let mut clusters: Vec<(f32, f32)> = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let font = run.font();
            let font_ref = FontRef::from_index(font.blob.as_ref(), font.index).unwrap();
            let mut scratch = GlyphScratch::new();
            let mut pen_x = gr.offset();
            for cl in run.visual_clusters() {
                let mut left = f32::INFINITY;
                let mut right = f32::NEG_INFINITY;
                let mut gx = pen_x;
                for g in cl.glyphs() {
                    if let Some([x_min, _, x_max, _]) =
                        glyph_bounds(&font_ref, g.id, run.font_size(), &[], &mut scratch)
                    {
                        left = left.min(gx + g.x + x_min);
                        right = right.max(gx + g.x + x_max);
                    }
                    gx += g.advance;
                }
                pen_x += cl.advance();
                if left.is_finite() && right.is_finite() {
                    clusters.push((left, right));
                }
            }
        }
    }
    assert_eq!(clusters.len(), 2, "expected two keycap clusters");
    assert!(
        clusters[0].1 + 0.5 <= clusters[1].0,
        "adjacent keycaps collided: first_max={}, second_min={}",
        clusters[0].1,
        clusters[1].0
    );
}

fn append_sbix_png_strike(font_bytes: &[u8], ppem: u16, glyphs: &[(u16, u32, u32)]) -> Vec<u8> {
    let num_glyphs = FontRef::from_index(font_bytes, 0)
        .unwrap()
        .maxp()
        .unwrap()
        .num_glyphs as usize;
    let strike_header_len = 4 + (num_glyphs + 1) * 4;
    let mut glyph_offsets = vec![0u32; num_glyphs + 1];
    let mut payload = Vec::new();
    for (gid, off) in glyph_offsets[..num_glyphs].iter_mut().enumerate() {
        *off = (strike_header_len + payload.len()) as u32;
        if let Some(&(_, w, h)) = glyphs.iter().find(|&&(id, _, _)| id as usize == gid) {
            payload.extend_from_slice(&0i16.to_be_bytes());
            payload.extend_from_slice(&0i16.to_be_bytes());
            payload.extend_from_slice(b"png ");
            payload.extend_from_slice(b"\x89PNG\r\n\x1a\n");
            payload.extend_from_slice(&13u32.to_be_bytes());
            payload.extend_from_slice(b"IHDR");
            payload.extend_from_slice(&w.to_be_bytes());
            payload.extend_from_slice(&h.to_be_bytes());
        }
    }
    glyph_offsets[num_glyphs] = (strike_header_len + payload.len()) as u32;

    let mut sbix = Vec::with_capacity(12 + strike_header_len + payload.len());
    sbix.extend_from_slice(&1u16.to_be_bytes());
    sbix.extend_from_slice(&1u16.to_be_bytes());
    sbix.extend_from_slice(&1u32.to_be_bytes());
    sbix.extend_from_slice(&12u32.to_be_bytes());
    sbix.extend_from_slice(&ppem.to_be_bytes());
    sbix.extend_from_slice(&72u16.to_be_bytes());
    for off in glyph_offsets {
        sbix.extend_from_slice(&off.to_be_bytes());
    }
    sbix.extend_from_slice(&payload);

    let num_tables = u16::from_be_bytes([font_bytes[4], font_bytes[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num_tables + 1);
    for rec in font_bytes[12..12 + num_tables * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        if &tag == b"sbix" {
            continue;
        }
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        tables.push((tag, font_bytes[off..off + len].to_vec()));
    }
    tables.push((*b"sbix", sbix));
    tables.sort_by_key(|(tag, _)| *tag);

    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count {
        entry_sel += 1;
    }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&font_bytes[0..4]);
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }
    out
}

#[test]
fn bitmap_keycaps_with_narrow_outline_and_wider_strike_keep_clear_ink_gap() {

    use crate::fonts::blob::FontBlob as Blob;

    use super::glyph_x_bounds;
    use crate::fonts::system_fonts::register_blob;
    use crate::fonts_tests::system_fonts::tests::make_test_font;

    // Hybrid font where U+20E3 (gid 6) has BOTH a narrow TrueType outline AND a much wider
    // embedded `sbix` PNG strike (1.6 em wide at ppem 100), so paint renders the wider bitmap.
    let base_bytes = make_test_font(
        "BitmapKeycapTest",
        &['\u{0001}', '\u{0002}', '\u{0003}', '1', '2', '\u{20E3}'],
        false,
    );
    let font_bytes = append_sbix_png_strike(&base_bytes, 100, &[(6, 160, 100)]);

    let check_ref = FontRef::from_index(&font_bytes, 0).unwrap();
    let mut check_scratch = GlyphScratch::new();
    let [ox_min, _, ox_max, _] =
        glyph_bounds(&check_ref, 6, 21.0, &[], &mut check_scratch).expect("keycap glyph has an outline");
    let (bx_min, bx_max) =
        glyph_x_bounds(&check_ref, 6, 21.0, &[], false, true, &mut check_scratch)
            .expect("bitmap bounds must resolve");
    assert!(
        (bx_max - bx_min) > (ox_max - ox_min) + 10.0,
        "bitmap strike bounds ({bx_min}..{bx_max}) must reflect wider strike over outline ({ox_min}..{ox_max})"
    );

    let mut ts = TextSystem::new_local(&[], ("BitmapKeycapTest", "BitmapKeycapTest"));
    register_blob(
        &mut ts.font_state.fonts,
        &mut ts.font_state.family_aliases,
        Blob::from_vec(font_bytes),
    );
    ts.apply_emoji_family(Some("BitmapKeycapTest"));

    let text = "1\u{FE0F}\u{20E3}2\u{FE0F}\u{20E3}";
    let layout = ts.layout_rich(text, &[], TextStyle::new(14.0, 400.0), 1.5, None);

    let mut clusters: Vec<(f32, f32)> = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let font = run.font();
            let font_ref = FontRef::from_index(font.blob.as_ref(), font.index).unwrap();
            let mut scratch = GlyphScratch::new();
            let has_colr = font_ref.table_data(tags::COLR).is_some();
            let has_bitmap = font_ref.table_data(tags::SBIX).is_some()
                || font_ref.table_data(tags::CBDT).is_some();
            let mut pen_x = gr.offset();
            for cl in run.visual_clusters() {
                let mut left = f32::INFINITY;
                let mut right = f32::NEG_INFINITY;
                let mut gx = pen_x;
                for g in cl.glyphs() {
                    if let Some((x_min, x_max)) = glyph_x_bounds(
                        &font_ref,
                        g.id,
                        run.font_size(),
                        &[],
                        has_colr,
                        has_bitmap,
                        &mut scratch,
                    ) {
                        left = left.min(gx + g.x + x_min);
                        right = right.max(gx + g.x + x_max);
                    }
                    gx += g.advance;
                }
                pen_x += cl.advance();
                if left.is_finite() && right.is_finite() {
                    clusters.push((left, right));
                }
            }
        }
    }
    assert_eq!(clusters.len(), 2, "expected two bitmap keycap clusters");
    assert!(
        clusters[0].1 + 0.5 <= clusters[1].0,
        "adjacent bitmap keycaps collided: first_max={}, second_min={}",
        clusters[0].1,
        clusters[1].0
    );
}

/// Reference full-scan `merge_symbol_spacing` evaluating `glyph_x_bounds` on every non-whitespace
/// cluster on every line, used to verify bit-identical output of the lazy implementation.
fn reference_merge_symbol_spacing(
    layout: &crate::BrokenParagraph,
    text: &str,
    scale: f32,
    exact: &mut Vec<(std::ops::Range<usize>, f32)>,
    base_at: impl Fn(usize) -> f32,
) {
    use super::{MIN_SYMBOL_GAP_EM, OVERLAP_EPS_PX, glyph_x_bounds, has_whitespace_between};

    if text.is_ascii()
        || !scale.is_finite()
        || scale <= 0.0
        || !text.chars().any(crate::fonts::fallback::is_collision_guarded_symbol)
    {
        return;
    }
    let mut clusters: Vec<(std::ops::Range<usize>, f32, f32, f32, bool)> = Vec::new();
    let mut extras: Vec<(std::ops::Range<usize>, f32)> = Vec::new();
    for line in layout.lines() {
        clusters.clear();
        for item in line.items() {
            let PositionedItem::GlyphRun(glyph_run) = item else { continue };
            let run = glyph_run.run();
            let font_size = run.font_size();
            if crate::is_hidden_size(font_size) || font_size <= 0.0 {
                continue;
            }
            let font = run.font();
            let Ok(font_ref) = FontRef::from_index(font.blob.as_ref(), font.index) else {
                continue;
            };
            let coords: Vec<F2Dot14> = run
                .normalized_coords()
                .iter()
                .map(|c| F2Dot14::from_raw(*c))
                .collect();
            let mut scratch = GlyphScratch::new();
            let has_colr = font_ref.table_data(tags::COLR).is_some();
            let has_bitmap = font_ref.table_data(tags::SBIX).is_some()
                || font_ref.table_data(tags::CBDT).is_some();
            let mut pen_x = glyph_run.offset();
            for cl in run.visual_clusters() {
                let range = cl.text_range();
                let adv = cl.advance();
                let slice = text.get(range.clone()).unwrap_or_default();
                let is_ws = slice.is_empty() || slice.chars().all(char::is_whitespace);
                let mut ink_left = f32::INFINITY;
                let mut ink_right = f32::NEG_INFINITY;
                let mut gx = pen_x;
                if !is_ws {
                    for g in cl.glyphs() {
                        if let Some((x_min, x_max)) = glyph_x_bounds(
                            &font_ref,
                            g.id,
                            font_size,
                            &coords,
                            has_colr,
                            has_bitmap,
                            &mut scratch,
                        ) {
                            ink_left = ink_left.min(gx + g.x + x_min);
                            ink_right = ink_right.max(gx + g.x + x_max);
                        }
                        gx += g.advance;
                    }
                }
                pen_x += adv;
                if !is_ws && ink_left.is_finite() && ink_right.is_finite() && ink_left < ink_right {
                    clusters.push((
                        range,
                        ink_left,
                        ink_right,
                        font_size,
                        slice.chars().any(crate::fonts::fallback::is_collision_guarded_symbol),
                    ));
                }
            }
        }
        for pair in clusters.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if (!a.4 && !b.4)
                || a.0.is_empty()
                || a.0 == b.0
                || !text.is_char_boundary(a.0.start)
                || !text.is_char_boundary(a.0.end)
                || has_whitespace_between(text, &a.0, &b.0)
            {
                continue;
            }
            let min_gap = (MIN_SYMBOL_GAP_EM * a.3.min(b.3)).max(1.0);
            let overlap = (a.2 + min_gap) - b.1;
            if overlap > OVERLAP_EPS_PX {
                let current = exact
                    .iter()
                    .rev()
                    .find(|(r, _)| r.contains(&a.0.start))
                    .map_or_else(|| base_at(a.0.start), |(_, v)| *v);
                extras.push((a.0.clone(), current + overlap / scale));
            }
        }
    }
    if !extras.is_empty() {
        exact.extend(extras);
    }
}

#[test]
fn streaming_run_mark_y_matches_reference_across_ltr_rtl_and_emitters() {
    use super::RunMarkY;

    let mut ts_plex = TextSystem::with_config(
        crate::FontConfig::new()
            .fonts(&[PLEX])
            .families("IBM Plex Mono", "IBM Plex Mono")
            .system_fonts(false),
    );
    let mut ts_arabic = TextSystem::with_config(
        crate::FontConfig::new()
            .with_font(make_mkmk_free_arabic_plex())
            .families("IBM Plex Mono", "IBM Plex Mono")
            .system_fonts(false),
    );
    let style = TextStyle::new(14.0, 400.0).mono();
    let samples: &[(&str, bool, bool)] = &[
        ("Hello world — ordinary prose 123", false, false),
        ("e\u{0301} a\u{0308}", false, false),
        ("a\u{0308}\u{0304}", false, true),
        ("\u{00E4}\u{0304}", false, true),
        ("a\u{0323}\u{0327}", false, false),
        ("hello\u{200B}world\u{200D}test\u{FE0F}end", false, false),
        ("line1\r\nline2\rline3", false, false),
        ("\u{202E}a\u{0308}\u{0304}\u{202C}", false, false),
        ("\u{202E}\u{00E4}\u{0304}\u{202C}", false, false),
        ("\u{0628}\u{064E}\u{0651}", true, true),
    ];

    let mut direct = Vec::new();
    let mut cached = Vec::new();
    let mut path_glyphs = Vec::new();
    for &(sample, use_arabic, check_path_ys) in samples {
        let ts = if use_arabic { &mut ts_arabic } else { &mut ts_plex };
        let layout = ts.layout_rich(sample, &[], style, 1.5, None);
        let mut line0_expected_ys = Vec::new();
        for (li, line) in layout.lines().enumerate() {
            for item in line.items() {
                let PositionedItem::GlyphRun(gr) = item else { continue };
                let reference = run_mark_y_offsets(&gr);
                let mut mark_y = RunMarkY::new(&gr);
                let mut streamed = Vec::new();
                let mut expected = Vec::new();
                for (gi, g) in gr.glyphs().enumerate() {
                    streamed.push(mark_y.next_y(&gr, g).to_bits());
                    let exp = reference.as_ref().and_then(|ys| ys.get(gi).copied()).unwrap_or(g.y);
                    expected.push(exp.to_bits());
                    if li == 0 {
                        line0_expected_ys.push(exp);
                    }
                }
                assert_eq!(streamed, expected, "RunMarkY mismatch vs run_mark_y_offsets on {sample:?}");
            }
        }
        direct.clear();
        cached.clear();
        ts.glyphs_in_lines(&layout, 0..layout.len(), [0.0, 0.0], 1.0, false, &mut direct);
        ts.glyphs_in_lines_cached(&layout, 0..layout.len(), [0.0, 0.0], 1.0, false, &mut cached);
        assert_eq!(direct.len(), cached.len(), "direct vs cached quad count mismatch on {sample:?}");
        for (d, c) in direct.iter().zip(&cached) {
            assert_eq!(
                d.rect.map(f32::to_bits),
                c.rect.map(f32::to_bits),
                "direct vs cached quad rect mismatch on {sample:?}"
            );
        }
        ts.path_glyphs_for_layout(&layout, 1.0, &mut path_glyphs);
        if check_path_ys {
            assert_eq!(path_glyphs.len(), line0_expected_ys.len(), "path glyph count on {sample:?}");
            for (pg, exp_y) in path_glyphs.iter().zip(&line0_expected_ys) {
                assert_eq!(
                    pg.pen_offset[1].to_bits(),
                    exp_y.to_bits(),
                    "path glyph y offset mismatch on {sample:?}"
                );
            }
        }
    }
}

#[test]
fn run_mark_y_avoids_outline_bounds_on_ordinary_text_and_invisible_controls() {
    use super::{glyph_bounds_calls, reset_glyph_bounds_calls};
    use crate::fonts_tests::system_fonts::tests::make_test_font;

    let chars: Vec<char> = ('\u{0001}'..='\u{0003}')
        .chain(' '..='~')
        .chain(['é', 'ü', '—', '日', '本', '語', 'の', '直', '骨', '角', '😀', '🎉', '🚀'])
        .collect();
    let font = make_test_font("MarkYPerfTest", &chars, false);
    let mut ts = TextSystem::with_config(
        crate::FontConfig::new()
            .with_font(font)
            .families("MarkYPerfTest", "MarkYPerfTest")
            .system_fonts(false),
    );
    let style = TextStyle::new(14.0, 400.0);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let mut quads = Vec::new();

    for sample in [
        "The quick brown fox jumps over the lazy dog — café résumé.".repeat(6),
        "日本語のテスト 直骨角 ".repeat(12),
        "😀🎉🚀 ".repeat(20),
        "Hello\r\nworld\r\nordinary lines\r\n".repeat(6),
        "\u{200B}Leading invisible control followed by ordinary prose".to_string(),
    ] {
        let layout = ts.layout_rich(&sample, &[], style, 1.5, None);
        quads.clear();
        reset_glyph_bounds_calls();
        ts.glyphs_in_lines(&layout, 0..layout.len(), [0.0, 0.0], 1.0, false, &mut quads);
        assert_eq!(glyph_bounds_calls(), 0, "glyphs_in_lines inspected outlines on {sample:?}");

        quads.clear();
        reset_glyph_bounds_calls();
        ts.glyphs_in_band_cached(&layout, [0.0, 0.0], 1.0, false, all.clone(), &mut quads);
        assert_eq!(glyph_bounds_calls(), 0, "glyphs_in_band_cached inspected outlines on {sample:?}");
    }

    // Mid-run invisible zero-advance controls (`U+200B`, `U+200D`, `U+FE0F`, `\r`) in real
    // IBM Plex Mono (where the space glyph has an empty outline) must never trigger outline
    // inspection on the surrounding 250 base glyphs (at most 1 cached empty-gid probe per run,
    // and 0 on cached replay).
    let mut ts_plex = TextSystem::with_config(
        crate::FontConfig::new()
            .fonts(&[PLEX])
            .families("IBM Plex Mono", "IBM Plex Mono")
            .system_fonts(false),
    );
    let with_controls = format!(
        "{}\u{200B}{}\u{200D}{}\u{FE0F}{}\r\n{}",
        "a".repeat(50),
        "b".repeat(50),
        "c".repeat(50),
        "d".repeat(50),
        "e".repeat(50),
    );
    let layout = ts_plex.layout_rich(&with_controls, &[], style.mono(), 1.5, None);
    quads.clear();
    reset_glyph_bounds_calls();
    ts_plex.glyphs_in_lines(&layout, 0..layout.len(), [0.0, 0.0], 1.0, false, &mut quads);
    assert!(
        glyph_bounds_calls() <= 1,
        "mid-run invisible controls must not evaluate base outlines: got {}",
        glyph_bounds_calls()
    );
    quads.clear();
    reset_glyph_bounds_calls();
    ts_plex.glyphs_in_band_cached(&layout, [0.0, 0.0], 1.0, false, all.clone(), &mut quads);
    assert!(glyph_bounds_calls() <= 1);
    quads.clear();
    reset_glyph_bounds_calls();
    ts_plex.glyphs_in_band_cached(&layout, [0.0, 0.0], 1.0, false, all, &mut quads);
    assert_eq!(glyph_bounds_calls(), 0, "cached replay must do 0 outline calls");
}

#[test]
fn merge_symbol_spacing_skips_prose_and_matches_reference_lazily() {
    use super::{glyph_bounds_calls, merge_symbol_spacing, reset_glyph_bounds_calls};
    use crate::fonts_tests::system_fonts::tests::make_test_font;

    let chars: Vec<char> = ('\u{0001}'..='\u{0003}')
        .chain(' '..='~')
        .chain(['⌘', '✓', '→', '≥', '✅', '“', '”', '‘', '’', '—', '•', '…', 'é'])
        .collect();
    let font = make_test_font("GuardPerfTest", &chars, false);
    let mut ts = TextSystem::with_config(
        crate::FontConfig::new()
            .with_font(font)
            .families("GuardPerfTest", "GuardPerfTest")
            .system_fonts(false),
    );
    let style = TextStyle::new(14.0, 400.0);

    // 1. 500+ char non-ASCII prose with smart quotes, dashes, and bullets -> 0 glyph_bounds calls.
    let prose = "“Hello” — ‘world’ • café… ".repeat(24);
    assert!(prose.chars().count() >= 500);
    reset_glyph_bounds_calls();
    let _ = ts.layout_rich(&prose, &[], style, 1.5, Some(220.0));
    assert_eq!(glyph_bounds_calls(), 0, "non-ASCII prose must not inspect glyph outlines");

    // 2. 500+ char prose with whitespace-isolated `→`, `≥`, `✅` -> 0 glyph_bounds calls.
    let isolated = "alpha → beta ≥ gamma ✅ delta ".repeat(20);
    assert!(isolated.chars().count() >= 500);
    reset_glyph_bounds_calls();
    let _ = ts.layout_rich(&isolated, &[], style, 1.5, Some(220.0));
    assert_eq!(glyph_bounds_calls(), 0, "whitespace-isolated symbols must not inspect outlines");

    // 3. 500+ char paragraph with one non-isolated pair -> <= 3 glyph_bounds calls and bit-exact
    // parity against the naive full-scan reference.
    let tail = "ordinary prose words without guarded symbols ".repeat(12);
    for sample in [format!("Press ⌘K {tail}"), format!("[✓] Completed {tail}")] {
        assert!(sample.chars().count() >= 500);
        reset_glyph_bounds_calls();
        let layout = ts.layout_rich(&sample, &[], style, 1.5, Some(220.0));
        let calls = glyph_bounds_calls();
        assert!(
            calls <= 3,
            "expected <= 3 glyph_bounds calls for single guarded pair in 500+ chars, got {calls}"
        );

        let mut actual = Vec::new();
        let mut expected = Vec::new();
        merge_symbol_spacing(&layout, &sample, 1.5, &mut actual, |_| 0.0);
        reference_merge_symbol_spacing(&layout, &sample, 1.5, &mut expected, |_| 0.0);
        assert_eq!(actual.len(), expected.len(), "adjustment count mismatch for {sample:?}");
        for (a, e) in actual.iter().zip(&expected) {
            assert_eq!(a.0, e.0);
            assert_eq!(a.1.to_bits(), e.1.to_bits());
        }
    }

    // 4. Multi-symbol adjacent math run in IBM Plex Mono matches reference bit-for-bit.
    let mut ts_plex = TextSystem::new_local(&[PLEX], ("IBM Plex Mono", "IBM Plex Mono"));
    let math = "∑∫√∞≠≤≥→";
    let layout = ts_plex.layout_rich(math, &[], TextStyle::new(13.0, 400.0).mono(), 1.5, None);
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    merge_symbol_spacing(&layout, math, 1.5, &mut actual, |_| 0.0);
    reference_merge_symbol_spacing(&layout, math, 1.5, &mut expected, |_| 0.0);
    assert_eq!(actual.len(), expected.len());
    for (a, e) in actual.iter().zip(&expected) {
        assert_eq!(a.0, e.0);
        assert_eq!(a.1.to_bits(), e.1.to_bits());
    }
}

#[test]
fn text_scan_flags_guarded_symbol_has_zero_false_negatives() {
    let mut buf = [0u8; 4];
    for cp in 0u32..=0x10_FFFF {
        let Some(ch) = char::from_u32(cp) else { continue };
        if crate::fonts::fallback::is_collision_guarded_symbol(ch) {
            let s = ch.encode_utf8(&mut buf);
            assert!(
                crate::layout::shape::prepare::TextScanFlags::scan(s).may_have_guarded_symbol,
                "TextScanFlags::may_have_guarded_symbol missed U+{cp:04X}"
            );
        }
    }
    for ch in ['“', '”', '‘', '’', '–', '—', '…', '•', '€', 'é', '日', '😀'] {
        let s = ch.encode_utf8(&mut buf);
        assert!(
            !crate::layout::shape::prepare::TextScanFlags::scan(s).may_have_guarded_symbol,
            "unexpected guarded-symbol flag for U+{:04X}",
            ch as u32
        );
    }
}

#[test]
fn run_mark_y_matches_reference_under_negative_tracking() {
    use super::{RunMarkY, glyph_bounds_calls, reset_glyph_bounds_calls};

    let mut ts = TextSystem::with_config(
        crate::FontConfig::new()
            .fonts(&[PLEX])
            .families("IBM Plex Mono", "IBM Plex Mono")
            .system_fonts(false),
    );
    let neg_style = TextStyle::new(14.0, 400.0).mono().tracking(-20.0);

    // 1. Ordinary text under negative tracking (`g.advance < 0.0`) must treat every glyph as a
    // base glyph, matching `run_mark_y_offsets` (`None`) with 0 `glyph_bounds` calls.
    let layout = ts.layout_rich("abcd", &[], neg_style, 1.5, None);
    let mut saw_negative_advance = false;
    reset_glyph_bounds_calls();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let mut mark_y = RunMarkY::new(&gr);
            for g in gr.glyphs() {
                if g.advance < 0.0 {
                    saw_negative_advance = true;
                }
                assert_eq!(mark_y.next_y(&gr, g).to_bits(), g.y.to_bits());
            }
            assert!(run_mark_y_offsets(&gr).is_none());
        }
    }
    assert!(saw_negative_advance, "expected negative glyph advance under -20.0 tracking");
    assert_eq!(glyph_bounds_calls(), 0, "negative-advance base glyphs must not invoke glyph_bounds");

    // 2. Stacked marks following a negatively-tracked base glyph match `run_mark_y_offsets`.
    let stacked = ts.layout_rich("a\u{0308}\u{0304}b", &[], neg_style, 1.5, None);
    for line in stacked.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let reference = run_mark_y_offsets(&gr);
            let mut mark_y = RunMarkY::new(&gr);
            let streamed: Vec<u32> = gr.glyphs().map(|g| mark_y.next_y(&gr, g).to_bits()).collect();
            let expected: Vec<u32> = gr
                .glyphs()
                .enumerate()
                .map(|(gi, g)| reference.as_ref().and_then(|ys| ys.get(gi).copied()).unwrap_or(g.y).to_bits())
                .collect();
            assert_eq!(streamed, expected, "RunMarkY mismatch under negative tracking with stacked marks");
        }
    }
}

#[test]
fn guarded_symbol_followed_by_space_combining_mark_is_not_skipped() {
    use super::{guarded_symbol_span, merge_symbol_spacing};

    let sample = "\u{2192} \u{0301}";
    assert_eq!(
        guarded_symbol_span(sample),
        Some(0..'\u{2192}'.len_utf8()),
        "space + combining mark after guarded symbol must not be treated as whitespace-isolated"
    );

    let mut ts = TextSystem::with_config(
        crate::FontConfig::new()
            .fonts(&[PLEX])
            .families("IBM Plex Mono", "IBM Plex Mono")
            .system_fonts(false),
    );
    let style = TextStyle::new(14.0, 400.0).mono();
    for text in [sample, " \u{2192} \u{0301} "] {
        let layout = ts.layout_rich(text, &[], style, 1.5, None);
        let mut actual = Vec::new();
        let mut expected = Vec::new();
        merge_symbol_spacing(&layout, text, 1.5, &mut actual, |_| 0.0);
        reference_merge_symbol_spacing(&layout, text, 1.5, &mut expected, |_| 0.0);
        assert_eq!(actual.len(), expected.len(), "count mismatch for {text:?}");
        for (a, e) in actual.iter().zip(&expected) {
            assert_eq!(a.0, e.0);
            assert_eq!(a.1.to_bits(), e.1.to_bits());
        }
    }
}

#[test]
fn run_mark_y_skips_gpos_mark_mkmk_and_thai_runs() {
    use super::{RunMarkY, glyph_bounds_calls, reset_glyph_bounds_calls};
    const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");

    // 1. Inter has both GPOS `mark` and `mkmk` for Latin: combining-mark runs skip `RunMarkY`,
    //    while ASCII + UI-punct runs keep `has_mark_pos() == false` to match ASCII fast paths.
    let mut ts_inter = TextSystem::with_config(
        crate::FontConfig::new().fonts(&[INTER]).families("Inter", "Inter").system_fonts(false),
    );
    let style = TextStyle::new(14.0, 400.0);
    // Use `q` so NFC/ccmp cannot fold the marks into a single precomposed glyph (unlike `a` -> `ǟ`).
    let marked = ts_inter.layout_rich("q\u{0308}\u{0304}", &[], style, 1.5, None);
    reset_glyph_bounds_calls();
    for line in marked.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            assert!(gr.glyphs().any(|g| g.advance == 0.0), "expected uncomposed zero-advance mark");
            assert!(gr.run().raw().has_mark_pos(), "Inter Latin mark+mkmk run must set flag");
            assert!(run_mark_y_offsets(&gr).is_none());
            let mut my = RunMarkY::new(&gr);
            for g in gr.glyphs() { assert_eq!(my.next_y(&gr, g).to_bits(), g.y.to_bits()); }
        }
    }
    assert_eq!(glyph_bounds_calls(), 0);
    let plain = ts_inter.layout_rich("hello \u{2014} world\u{200B}", &[], style, 1.5, None);
    for line in plain.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            assert!(!gr.run().raw().has_mark_pos(), "ASCII/UI-punct run must not set flag");
        }
    }

    // 2. Thai runs skip `RunMarkY` even without GPOS `mkmk` (covers GSUB/AAT/PUA Thai fonts and
    //    decomposed SARA AM `U+0E33` -> `U+0E4D` + `U+0E32`).
    let thai_font = remap_plex_cmap(&[
        (0x0E0E, 'g'), (0x0E1B, '\u{00E4}'), (0x0E32, 'a'), (0x0E33, 'a'),
        (0x0E38, '\u{0323}'), (0x0E49, '\u{0304}'), (0x0E4D, '\u{0308}'),
    ]);
    let mut ts_thai = TextSystem::with_config(
        crate::FontConfig::new().with_font(thai_font).families("IBM Plex Mono", "IBM Plex Mono").system_fonts(false),
    );
    reset_glyph_bounds_calls();
    for sample in ["\u{0E1B}\u{0E49}", "\u{0E0E}\u{0E38}", "\u{0E1B}\u{0E33}"] {
        let layout = ts_thai.layout_rich(sample, &[], style.mono(), 1.5, None);
        for line in layout.lines() {
            for item in line.items() {
                let PositionedItem::GlyphRun(gr) = item else { continue };
                assert!(gr.run().raw().has_mark_pos(), "Thai run must set flag for {sample:?}");
                assert!(run_mark_y_offsets(&gr).is_none(), "Thai run must not adjust y for {sample:?}");
                let mut my = RunMarkY::new(&gr);
                for g in gr.glyphs() { assert_eq!(my.next_y(&gr, g).to_bits(), g.y.to_bits()); }
            }
        }
    }
    assert_eq!(glyph_bounds_calls(), 0);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_thai_fonts_preserve_shaped_mark_positions() {
    use super::RunMarkY;
    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    let fonts_dir = std::path::PathBuf::from(windir).join("Fonts");
    let words = [
        "ป้า", "ป่า", "ปู่", "ฝ่า", "ฟ้า", "เป็น", "เก็บ", "ปี่", "ปิ่น", "ฝึก", "ฟื้น", "ปั้น",
        "กิ้ง", "ที่นั่ง", "น้ำ", "ป้ำ", "ฟ่ำ", "ฬ่อ", "จุฬา", "ป๊อป", "ฟิล์ม", "ผู้ใหญ่",
        "กตัญญู", "ฐูป", "ฎุ", "ฏู", "ปฏิบัติ", "สิทธิ์", "ปำ",
    ];
    let mut path_glyphs = Vec::new();
    for (file, family) in [("tahoma.ttf", "Tahoma"), ("LeelawUI.ttf", "Leelawadee UI")] {
        let Ok(bytes) = std::fs::read(fonts_dir.join(file)) else { continue };
        let fr = FontRef::from_data(&bytes).unwrap();
        let plan = rune_font::ShapePlan::new(&fr, tags::THAI, None, rune_font::Direction::Ltr, &[], &[]).unwrap();
        assert!(plan.has_mark_positioning(), "{file} should expose GPOS mark+mkmk for thai");
        let mut ts = TextSystem::with_config(
            crate::FontConfig::new().with_font(bytes).families(family, family).system_fonts(false),
        );
        let style = TextStyle::new(14.0, 400.0);
        for word in words {
            let layout = ts.layout_rich(word, &[], style, 1.5, None);
            let mut shaped_ys = Vec::new();
            for line in layout.lines() {
                for item in line.items() {
                    let PositionedItem::GlyphRun(gr) = item else { continue };
                    assert!(gr.run().raw().has_mark_pos(), "{file}: {word}");
                    assert!(run_mark_y_offsets(&gr).is_none(), "{file}: {word}");
                    let mut my = RunMarkY::new(&gr);
                    for g in gr.glyphs() {
                        assert_eq!(my.next_y(&gr, g).to_bits(), g.y.to_bits(), "{file}: {word}");
                        shaped_ys.push(g.y.to_bits());
                    }
                }
            }
            path_glyphs.clear();
            ts.path_glyphs_for_layout(&layout, 1.0, &mut path_glyphs);
            let emitted: Vec<u32> = path_glyphs.iter().map(|p| p.pen_offset[1].to_bits()).collect();
            assert_eq!(emitted, shaped_ys, "{file}: emitted y drifted for {word}");
        }
    }
}
