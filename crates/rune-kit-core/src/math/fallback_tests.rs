use rune::Color;
use rune::text::fonts::blob::FontBlob;

use super::*;

#[derive(Clone, Copy)]
enum TestFontKind {
    /// Simple rectangular outline covering `(50, y_min)..=(950, 800)` on `upem = 1000`.
    Outline { y_min: i16 },
    /// Mapped glyph with a zero-length (empty) `glyf` entry.
    EmptyOutline,
    /// `hvgl`-only face with no `glyf`/`CFF `/`CFF2` table.
    HvglOnly,
    /// Colour face carrying a `COLR` table alongside `glyf`.
    Color,
}

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_i16(buf: &mut Vec<u8>, v: i16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn build_cmap_format4(chars: &[char]) -> Vec<u8> {
    let mut sorted: Vec<u16> = chars.iter().map(|&c| u16::try_from(c as u32).expect("BMP char")).collect();
    sorted.sort_unstable();
    sorted.dedup();
    let seg_count = sorted.len() + 1;
    let seg_count_x2 = (seg_count * 2) as u16;
    let mut sub = Vec::new();
    push_u16(&mut sub, 4); // format
    push_u16(&mut sub, 0); // length placeholder
    push_u16(&mut sub, 0); // language
    push_u16(&mut sub, seg_count_x2);
    push_u16(&mut sub, 0); // searchRange
    push_u16(&mut sub, 0); // entrySelector
    push_u16(&mut sub, 0); // rangeShift
    for &cp in &sorted {
        push_u16(&mut sub, cp); // endCode
    }
    push_u16(&mut sub, 0xFFFF);
    push_u16(&mut sub, 0); // reservedPad
    for &cp in &sorted {
        push_u16(&mut sub, cp); // startCode
    }
    push_u16(&mut sub, 0xFFFF);
    for &cp in &sorted {
        // Map every listed codepoint to glyph ID 1.
        let delta = 1u16.wrapping_sub(cp);
        push_u16(&mut sub, delta);
    }
    push_u16(&mut sub, 1); // 0xFFFF -> 0
    for _ in 0..seg_count {
        push_u16(&mut sub, 0); // idRangeOffset
    }
    let len = sub.len() as u16;
    sub[2..4].copy_from_slice(&len.to_be_bytes());

    let mut cmap = Vec::new();
    push_u16(&mut cmap, 0); // version
    push_u16(&mut cmap, 1); // numTables
    push_u16(&mut cmap, 3); // platformID = Windows
    push_u16(&mut cmap, 1); // encodingID = Unicode BMP
    push_u32(&mut cmap, 12); // offset
    cmap.extend_from_slice(&sub);
    cmap
}

fn build_rect_glyf(y_min: i16) -> Vec<u8> {
    let x_min: i16 = 50;
    let x_max: i16 = 950;
    let y_max: i16 = 800;
    let mut g = Vec::new();
    push_i16(&mut g, 1); // numberOfContours
    push_i16(&mut g, x_min);
    push_i16(&mut g, y_min);
    push_i16(&mut g, x_max);
    push_i16(&mut g, y_max);
    push_u16(&mut g, 3); // endPtsOfContours[0]
    push_u16(&mut g, 0); // instructionLength
    // 4 on-curve points with 16-bit signed delta x and y (flag = 0x01).
    g.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
    // x deltas: 50, +900, 0, -900 (clockwise in y-up: (50,y_min)->(50,800)->(950,800)->(950,y_min))
    for dx in [x_min, 0, x_max - x_min, 0] {
        push_i16(&mut g, dx);
    }
    // y deltas: y_min, +(800 - y_min), 0, -(800 - y_min)
    for dy in [y_min, y_max - y_min, 0, y_min - y_max] {
        push_i16(&mut g, dy);
    }
    while g.len() % 2 != 0 {
        g.push(0);
    }
    g
}

fn build_test_ttf(chars: &[char], kind: TestFontKind) -> FontBlob {
    let y_min = match kind {
        TestFontKind::Outline { y_min } => y_min,
        _ => -100,
    };
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
    head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm
    head[36..38].copy_from_slice(&50i16.to_be_bytes());
    head[38..40].copy_from_slice(&y_min.to_be_bytes());
    head[40..42].copy_from_slice(&950i16.to_be_bytes());
    head[42..44].copy_from_slice(&800i16.to_be_bytes());
    // indexToLocFormat = 0 (short offsets, /2) at bytes 50..52 (already 0).

    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&880i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-120i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&2u16.to_be_bytes()); // numberOfHMetrics

    let mut maxp = vec![0u8; 32];
    maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&2u16.to_be_bytes()); // numGlyphs (.notdef + gid 1)
    maxp[6..8].copy_from_slice(&4u16.to_be_bytes()); // maxPoints
    maxp[8..10].copy_from_slice(&1u16.to_be_bytes()); // maxContours

    let mut hmtx = Vec::new();
    for _ in 0..2 {
        push_u16(&mut hmtx, 1000);
        push_i16(&mut hmtx, 50);
    }

    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"cmap", build_cmap_format4(chars)),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"maxp", maxp),
    ];

    match kind {
        TestFontKind::HvglOnly => {
            tables.push((*b"hvgl", vec![0u8; 16]));
        }
        TestFontKind::EmptyOutline => {
            let mut loca = Vec::new();
            for _ in 0..3 {
                push_u16(&mut loca, 0);
            }
            tables.push((*b"glyf", Vec::new()));
            tables.push((*b"loca", loca));
        }
        TestFontKind::Outline { y_min } => {
            let glyf = build_rect_glyf(y_min);
            let mut loca = Vec::new();
            push_u16(&mut loca, 0); // gid 0 start
            push_u16(&mut loca, 0); // gid 1 start (gid 0 empty)
            push_u16(&mut loca, (glyf.len() / 2) as u16); // gid 1 end
            tables.push((*b"glyf", glyf));
            tables.push((*b"loca", loca));
        }
        TestFontKind::Color => {
            let glyf = build_rect_glyf(-100);
            let mut loca = Vec::new();
            push_u16(&mut loca, 0);
            push_u16(&mut loca, 0);
            push_u16(&mut loca, (glyf.len() / 2) as u16);
            tables.push((*b"COLR", vec![0u8; 16]));
            tables.push((*b"glyf", glyf));
            tables.push((*b"loca", loca));
        }
    }

    // SFNT table directory must be sorted by tag for binary search.
    tables.sort_by_key(|(tag, _)| *tag);
    let num = tables.len() as u16;
    let mut out = Vec::new();
    push_u32(&mut out, 0x0001_0000);
    push_u16(&mut out, num);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);

    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        push_u32(&mut out, 0); // checksum
        push_u32(&mut out, offset as u32);
        push_u32(&mut out, data.len() as u32);
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    FontBlob::from_vec(out)
}

fn count_ink_pixels(rgba: &[u8]) -> usize {
    rgba.as_chunks::<4>().0.iter().filter(|px| px[3] > 0).count()
}

fn render_rgba(tex: &str, body_pt: f32, scale: f32) -> Option<(u32, u32, Vec<u8>)> {
    let bytes = eval_wire_for_proof(tex)?;
    let dl = wire::decode(&bytes)?;
    let key = MathKey::new(tex, body_pt, Color::WHITE, scale);
    raster::rasterize_bytes_for_key(&dl, &key)
}

#[test]
fn cjk_equation_renders_with_fallback_font_and_expands_descender_without_clipping() {
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    raster::clear_font_store();

    let blob = build_test_ttf(&['切', '向'], TestFontKind::Outline { y_min: -200 });
    raster::set_test_fallback_blobs(vec![blob], false);
    assert_eq!(raster::fallback_face_count(), 1);

    // Issue #11736 repro: F_{\mathrm{切向}}=-mg\sin\theta
    let (w, h, rgba) = render_rgba(r"F_{\mathrm{切向}}=-mg\sin\theta", 14.0, 2.0)
        .expect("CJK subscript equation rasterizes with fallback font");
    assert!(w > 0 && h > 0);
    assert!(count_ink_pixels(&rgba) > 100);

    // Pure CJK glyph with y_min = -0.20 em at large body_pt (where 0.20 em > 2 pt margin):
    // RaTeX reports depth = 0.0 for `\text{切}`, so the rasterizer must expand canvas depth and
    // keep the bottom pixel row clear while drawing ink below the baseline.
    let bytes = eval_wire_for_proof(r"\text{切}").expect("eval_wire");
    let dl = wire::decode(&bytes).expect("decode");
    assert_eq!(dl.depth, 0.0);
    let body_pt = 24.0;
    let scale = 2.0;
    let rast = raster::rasterize(&dl, body_pt, Color::WHITE, scale).expect("rasterize");
    let (em_pt, _, _) = raster::resolve_params(body_pt, Color::WHITE, scale).expect("params");
    let unexpanded_h = (dl.height + dl.depth) * em_pt + 2.0 * rast.margin_pt;
    assert!(
        rast.height_pt > unexpanded_h + 0.15 * em_pt,
        "expected expanded height for -0.20 em descender: got {} vs unexpanded {}",
        rast.height_pt,
        unexpanded_h
    );
    assert!(
        (rast.baseline_pt - (rast.margin_pt + dl.height * em_pt)).abs() < 1e-3,
        "baseline_pt must stay anchored when only depth expands"
    );
    let key = MathKey::new(r"\text{切}", body_pt, Color::WHITE, scale);
    let (cw, ch, crgba) = raster::rasterize_bytes_for_key(&dl, &key).expect("rgba");
    assert!(count_ink_pixels(&crgba) > 200);
    let last_row = &crgba[((ch - 1) * cw * 4) as usize..];
    assert_eq!(count_ink_pixels(last_row), 0, "bottom margin row must not clip CJK descender");

    // Unmapped CJK glyph still returns None (TeX source fallback, never a blank hole).
    assert!(render_rgba(r"F_{\mathrm{漢}}=0", 14.0, 2.0).is_none());
    // Emoji is not CJK and still returns None.
    assert!(render_rgba(r"\text{😀}", 14.0, 2.0).is_none());

    // Clearing FontStore releases cached fallback faces too.
    raster::clear_font_store();
    assert_eq!(raster::fallback_face_count(), 0);
}

#[test]
fn cjk_fallback_rejects_hvgl_only_color_and_empty_outline_faces() {
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for kind in [TestFontKind::HvglOnly, TestFontKind::Color, TestFontKind::EmptyOutline] {
        raster::clear_font_store();
        raster::set_test_fallback_blobs(vec![build_test_ttf(&['切'], kind)], false);
        assert!(render_rgba(r"\text{切}", 14.0, 2.0).is_none());
    }
    raster::clear_font_store();
}

#[test]
fn cjk_equations_use_installed_system_fallback_when_available() {
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    raster::clear_font_store();

    let samples = [
        r"F_{\mathrm{切向}}=-mg\sin\theta",
        r"\text{速度} = \frac{\text{距离}}{\text{时间}}",
        r"x + \text{日本語} + y",
        r"\text{한글} + 1",
        r"\text{（注：值，如上。）}",
    ];
    for tex in samples {
        let rendered = render_rgba(tex, 14.0, 2.0);
        if let Some((w, h, rgba)) = &rendered {
            assert!(*w > 0 && *h > 0, "{tex}: empty bitmap");
            assert!(count_ink_pixels(rgba) > 50, "{tex}: missing ink");
        }
        #[cfg(target_os = "macos")]
        if rune::text::fonts::system_fonts::system_fonts_enabled() {
            assert!(rendered.is_some(), "{tex}: expected macOS system CJK fallback to render");
        }
    }

    raster::clear_font_store();
    assert_eq!(raster::fallback_face_count(), 0);
}
