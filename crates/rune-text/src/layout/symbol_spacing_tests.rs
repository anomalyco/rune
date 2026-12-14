use parley::PositionedLayoutItem;
use rune_core::tok::TextStyle;
use skrifa::instance::NormalizedCoord;
use skrifa::{FontRef, MetadataProvider};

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
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let font = run.font();
            let font_ref = FontRef::from_index(font.data.as_ref(), font.index).unwrap();
            let coords: Vec<NormalizedCoord> = run
                .normalized_coords()
                .iter()
                .map(|c| NormalizedCoord::from_bits(c.to_bits()))
                .collect();
            let outlines = font_ref.outline_glyphs();
            let mut x = gr.offset();
            for g in gr.glyphs() {
                let [x_min, _, x_max, _] =
                    glyph_bounds(&outlines, g.id, run.font_size(), &coords).unwrap();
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
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let ys = run_mark_y_offsets(&gr).expect("stacked marks in IBM Plex Mono should adjust y");
                let run = gr.run();
                let font = run.font();
                let font_ref = FontRef::from_index(font.data.as_ref(), font.index).unwrap();
                let outlines = font_ref.outline_glyphs();
                let glyphs: Vec<_> = gr.glyphs().collect();
                assert_eq!(ys.len(), glyphs.len());
                assert!(glyphs.len() >= 2);
                let last = glyphs.len() - 1;
                let prev_b = glyph_bounds(&outlines, glyphs[last - 1].id, run.font_size(), &[]).unwrap();
                let mark_b = glyph_bounds(&outlines, glyphs[last].id, run.font_size(), &[]).unwrap();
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
    let cm = FontRef::new(PLEX).unwrap().charmap();
    let entries = [
        (0x0628u32, cm.map('a').unwrap().to_u32()),
        (0x064Eu32, cm.map('\u{0308}').unwrap().to_u32()),
        (0x0651u32, cm.map('\u{0304}').unwrap().to_u32()),
    ];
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
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let run = gr.run();
                if !run.is_rtl() { continue; }
                let glyphs: Vec<_> = gr.glyphs().collect();
                if glyphs.len() < 2 { continue; }
                assert_eq!(super::marks_precede_base(run), expect_marks_first, "cluster order for {sample:?}");
                let ys = run_mark_y_offsets(&gr).expect("RTL stacked marks should adjust y");
                let font = run.font();
                let font_ref = FontRef::from_index(font.data.as_ref(), font.index).unwrap();
                let outlines = font_ref.outline_glyphs();
                assert_eq!(ys.len(), glyphs.len());
                let drawn: Vec<(f32, [f32; 4])> = glyphs.iter().zip(&ys)
                    .filter_map(|(g, &y)| glyph_bounds(&outlines, g.id, run.font_size(), &[]).map(|b| (y, b)))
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
    use std::sync::Arc;

    use parley::fontique::Blob;

    use crate::fonts::system_fonts::register_blob;
    use crate::fonts::system_fonts::tests::make_test_font;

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
    register_blob(&mut ts.font_cx.collection, &mut ts.family_aliases, Blob::new(Arc::new(font_bytes)));
    ts.apply_emoji_family(Some("KeycapTest"));

    let text = "1\u{FE0F}\u{20E3}2\u{FE0F}\u{20E3}";
    let layout = ts.layout_rich(text, &[], TextStyle::new(14.0, 400.0), 1.5, None);

    let mut clusters: Vec<(f32, f32)> = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let font = run.font();
            let font_ref = FontRef::from_index(font.data.as_ref(), font.index).unwrap();
            let outlines = font_ref.outline_glyphs();
            let mut pen_x = gr.offset();
            for cl in run.visual_clusters() {
                let mut left = f32::INFINITY;
                let mut right = f32::NEG_INFINITY;
                let mut gx = pen_x;
                for g in cl.glyphs() {
                    if let Some([x_min, _, x_max, _]) =
                        glyph_bounds(&outlines, g.id, run.font_size(), &[])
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
    use skrifa::raw::TableProvider;

    let num_glyphs = FontRef::from_index(font_bytes, 0)
        .unwrap()
        .maxp()
        .unwrap()
        .num_glyphs() as usize;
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
    use std::sync::Arc;

    use parley::fontique::Blob;
    use skrifa::Tag;

    use super::glyph_x_bounds;
    use crate::fonts::system_fonts::register_blob;
    use crate::fonts::system_fonts::tests::make_test_font;

    // Hybrid font where U+20E3 (gid 6) has BOTH a narrow TrueType outline AND a much wider
    // embedded `sbix` PNG strike (1.6 em wide at ppem 100), so paint renders the wider bitmap.
    let base_bytes = make_test_font(
        "BitmapKeycapTest",
        &['\u{0001}', '\u{0002}', '\u{0003}', '1', '2', '\u{20E3}'],
        false,
    );
    let font_bytes = append_sbix_png_strike(&base_bytes, 100, &[(6, 160, 100)]);

    let check_ref = FontRef::from_index(&font_bytes, 0).unwrap();
    let check_outlines = check_ref.outline_glyphs();
    let [ox_min, _, ox_max, _] =
        glyph_bounds(&check_outlines, 6, 21.0, &[]).expect("keycap glyph has an outline");
    let (bx_min, bx_max) =
        glyph_x_bounds(&check_ref, &check_outlines, 6, 21.0, &[], false, true)
            .expect("bitmap bounds must resolve");
    assert!(
        (bx_max - bx_min) > (ox_max - ox_min) + 10.0,
        "bitmap strike bounds ({bx_min}..{bx_max}) must reflect wider strike over outline ({ox_min}..{ox_max})"
    );

    let mut ts = TextSystem::new_local(&[], ("BitmapKeycapTest", "BitmapKeycapTest"));
    register_blob(
        &mut ts.font_cx.collection,
        &mut ts.family_aliases,
        Blob::new(Arc::new(font_bytes)),
    );
    ts.apply_emoji_family(Some("BitmapKeycapTest"));

    let text = "1\u{FE0F}\u{20E3}2\u{FE0F}\u{20E3}";
    let layout = ts.layout_rich(text, &[], TextStyle::new(14.0, 400.0), 1.5, None);

    let mut clusters: Vec<(f32, f32)> = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let font = run.font();
            let font_ref = FontRef::from_index(font.data.as_ref(), font.index).unwrap();
            let outlines = font_ref.outline_glyphs();
            let has_colr = font_ref.table_data(Tag::new(b"COLR")).is_some();
            let has_bitmap = font_ref.table_data(Tag::new(b"sbix")).is_some()
                || font_ref.table_data(Tag::new(b"CBDT")).is_some();
            let mut pen_x = gr.offset();
            for cl in run.visual_clusters() {
                let mut left = f32::INFINITY;
                let mut right = f32::NEG_INFINITY;
                let mut gx = pen_x;
                for g in cl.glyphs() {
                    if let Some((x_min, x_max)) = glyph_x_bounds(
                        &font_ref,
                        &outlines,
                        g.id,
                        run.font_size(),
                        &[],
                        has_colr,
                        has_bitmap,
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
