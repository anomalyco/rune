use crate::raster::subpixel::*;
use crate::{FontSmoothing, GlyphQuad, TextStyle, TextSystem, note_dual_source, outline};

fn push_padded_bytes(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(data);
    let rem = data.len() & 3;
    if rem != 0 {
        out.resize(out.len() + (4 - rem), 0);
    }
}

fn encode_xsettings(little: bool, records: &[(&str, XSettingVal<'_>)]) -> Vec<u8> {
    let put_u16 = |out: &mut Vec<u8>, v: u16| {
        out.extend_from_slice(&if little { v.to_le_bytes() } else { v.to_be_bytes() });
    };
    let put_u32 = |out: &mut Vec<u8>, v: u32| {
        out.extend_from_slice(&if little { v.to_le_bytes() } else { v.to_be_bytes() });
    };
    let mut out = Vec::new();
    out.push(if little { b'l' } else { b'B' });
    out.extend_from_slice(&[0, 0, 0]);
    put_u32(&mut out, 1); // serial
    put_u32(&mut out, records.len() as u32);
    for (name, val) in records {
        let kind = match val {
            XSettingVal::Int(_) => 0u8,
            XSettingVal::Str(_) => 1u8,
            XSettingVal::Color(_) => 2u8,
        };
        out.push(kind);
        out.push(0);
        put_u16(&mut out, name.len() as u16);
        push_padded_bytes(&mut out, name.as_bytes());
        put_u32(&mut out, 42); // last-change-serial
        match val {
            XSettingVal::Int(i) => put_u32(&mut out, *i as u32),
            XSettingVal::Str(s) => {
                put_u32(&mut out, s.len() as u32);
                push_padded_bytes(&mut out, s.as_bytes());
            }
            XSettingVal::Color(c) => {
                for &ch in c {
                    put_u16(&mut out, ch);
                }
            }
        }
    }
    out
}

enum XSettingVal<'a> {
    Int(i32),
    Str(&'a str),
    Color([u16; 4]),
}

fn read_atlas_lcd_bytes(text: &TextSystem, quad: &GlyphQuad) -> Vec<u8> {
    let page = quad.atlas_page();
    let [ux, uy] = quad.atlas_uv();
    let w = quad.rect[2].round() as u32 * 3;
    let h = quad.rect[3].round() as u32;
    let data = text.atlas.page_data(page).expect("atlas page present");
    let stride = crate::ATLAS_SIZE as usize;
    let mut out = Vec::with_capacity((w * h) as usize);
    for row in 0..h {
        let start = (uy as u32 + row) as usize * stride + ux as usize;
        out.extend_from_slice(&data[start..start + w as usize]);
    }
    out
}

#[test]
fn default_order_and_predicates() {
    assert_eq!(SubpixelOrder::default(), SubpixelOrder::Rgb);
    assert!(!SubpixelOrder::Rgb.is_bgr());
    assert!(SubpixelOrder::Rgb.allows_lcd());
    assert!(SubpixelOrder::Bgr.is_bgr());
    assert!(SubpixelOrder::Bgr.allows_lcd());
    assert!(!SubpixelOrder::Flat.is_bgr());
    assert!(!SubpixelOrder::Flat.allows_lcd());
}

#[test]
fn swap_lcd_bgr_swaps_r_and_b_leaving_g_and_mean_unchanged() {
    let original = vec![
        10, 128, 240, // pixel 0
        255, 64, 0,   // pixel 1
        33, 33, 33,   // pixel 2 (neutral)
        7, 199, 123,  // pixel 3
    ];
    let mut swapped = original.clone();
    swap_lcd_bgr(&mut swapped);
    assert_eq!(
        swapped,
        vec![
            240, 128, 10,
            0, 64, 255,
            33, 33, 33,
            123, 199, 7,
        ]
    );
    for (rgb, bgr) in original.as_chunks::<3>().0.iter().zip(swapped.as_chunks::<3>().0) {
        assert_eq!(bgr[0], rgb[2], "R channel receives right subpixel");
        assert_eq!(bgr[1], rgb[1], "G channel stays identical");
        assert_eq!(bgr[2], rgb[0], "B channel receives left subpixel");
        let sum_rgb = u16::from(rgb[0]) + u16::from(rgb[1]) + u16::from(rgb[2]);
        let sum_bgr = u16::from(bgr[0]) + u16::from(bgr[1]) + u16::from(bgr[2]);
        assert_eq!(sum_rgb, sum_bgr, "grayscale average is preserved");
    }
    // Involution: swapping twice restores original bytes.
    swap_lcd_bgr(&mut swapped);
    assert_eq!(swapped, original);

    // Empty and trailing non-multiple-of-3 bytes do not panic and remain untouched.
    let mut empty: [u8; 0] = [];
    swap_lcd_bgr(&mut empty);
    let mut ragged = [1u8, 2, 3, 99, 100];
    swap_lcd_bgr(&mut ragged);
    assert_eq!(ragged, [3, 2, 1, 99, 100]);
}

#[test]
fn windows_dwrite_and_spi_detection_parsing() {
    assert_eq!(from_dwrite_pixel_geometry(DWRITE_GEOMETRY_FLAT), SubpixelOrder::Flat);
    assert_eq!(from_dwrite_pixel_geometry(DWRITE_GEOMETRY_RGB), SubpixelOrder::Rgb);
    assert_eq!(from_dwrite_pixel_geometry(DWRITE_GEOMETRY_BGR), SubpixelOrder::Bgr);
    assert_eq!(from_dwrite_pixel_geometry(-1), SubpixelOrder::Flat);
    assert_eq!(from_dwrite_pixel_geometry(99), SubpixelOrder::Flat);

    assert_eq!(from_windows_orientation(WINDOWS_ORIENTATION_BGR), Some(SubpixelOrder::Bgr));
    assert_eq!(from_windows_orientation(WINDOWS_ORIENTATION_RGB), Some(SubpixelOrder::Rgb));
    assert_eq!(from_windows_orientation(2), None);

    // Disabled font smoothing or non-ClearType falls back to Flat.
    assert_eq!(from_windows_smoothing(false, WINDOWS_SMOOTHING_CLEARTYPE, WINDOWS_ORIENTATION_BGR), SubpixelOrder::Flat);
    assert_eq!(from_windows_smoothing(true, 1, WINDOWS_ORIENTATION_BGR), SubpixelOrder::Flat);
    assert_eq!(from_windows_smoothing(true, WINDOWS_SMOOTHING_CLEARTYPE, WINDOWS_ORIENTATION_BGR), SubpixelOrder::Bgr);
    assert_eq!(from_windows_smoothing(true, WINDOWS_SMOOTHING_CLEARTYPE, WINDOWS_ORIENTATION_RGB), SubpixelOrder::Rgb);
    assert_eq!(from_windows_smoothing(true, WINDOWS_SMOOTHING_CLEARTYPE, 42), SubpixelOrder::Rgb);
}

#[test]
fn linux_fontconfig_xft_and_xsettings_parsing() {
    assert_eq!(from_fontconfig_rgba(FC_RGBA_UNKNOWN), None);
    assert_eq!(from_fontconfig_rgba(FC_RGBA_RGB), Some(SubpixelOrder::Rgb));
    assert_eq!(from_fontconfig_rgba(FC_RGBA_BGR), Some(SubpixelOrder::Bgr));
    assert_eq!(from_fontconfig_rgba(FC_RGBA_VRGB), Some(SubpixelOrder::Flat));
    assert_eq!(from_fontconfig_rgba(FC_RGBA_VBGR), Some(SubpixelOrder::Flat));
    assert_eq!(from_fontconfig_rgba(FC_RGBA_NONE), Some(SubpixelOrder::Flat));
    assert_eq!(from_fontconfig_rgba(99), None);

    assert_eq!(parse_rgba_name("rgb"), Some(SubpixelOrder::Rgb));
    assert_eq!(parse_rgba_name("  RGB\t"), Some(SubpixelOrder::Rgb));
    assert_eq!(parse_rgba_name("bgr"), Some(SubpixelOrder::Bgr));
    assert_eq!(parse_rgba_name("BGR\n"), Some(SubpixelOrder::Bgr));
    assert_eq!(parse_rgba_name("vrgb"), Some(SubpixelOrder::Flat));
    assert_eq!(parse_rgba_name("VBGR"), Some(SubpixelOrder::Flat));
    assert_eq!(parse_rgba_name("none"), Some(SubpixelOrder::Flat));
    assert_eq!(parse_rgba_name("unknown"), None);
    assert_eq!(parse_rgba_name(""), None);
    assert_eq!(parse_rgba_name("pentile"), None);

    assert_eq!(parse_xft_rgba("Xft.dpi: 144\nXft.antialias: 1\nXft.rgba: bgr\n"), Some(SubpixelOrder::Bgr));
    assert_eq!(parse_xft_rgba("Xft.rgba: rgb\n  Xft.rgba: vrgb\n"), Some(SubpixelOrder::Flat));
    assert_eq!(parse_xft_rgba("Xft.rgba: bgr\nXft.rgba: unknown\n"), Some(SubpixelOrder::Bgr));
    assert_eq!(parse_xft_rgba("Xft.dpi: 96\n"), None);

    for little in [true, false] {
        let blob = encode_xsettings(
            little,
            &[
                ("Xft/Antialias", XSettingVal::Int(1)),
                ("Net/ThemeName", XSettingVal::Str("Adwaita")),
                ("Net/Color", XSettingVal::Color([1, 2, 3, 4])),
                ("Xft/RGBA", XSettingVal::Str("bgr")),
            ],
        );
        assert_eq!(parse_xsettings_rgba(&blob), Some(SubpixelOrder::Bgr), "little={little}");

        let flat_blob = encode_xsettings(little, &[("Xft/RGBA", XSettingVal::Str("vbgr"))]);
        assert_eq!(parse_xsettings_rgba(&flat_blob), Some(SubpixelOrder::Flat), "little={little}");

        let rgb_blob = encode_xsettings(little, &[("Xft/RGBA", XSettingVal::Str("RGB"))]);
        assert_eq!(parse_xsettings_rgba(&rgb_blob), Some(SubpixelOrder::Rgb), "little={little}");

        let missing = encode_xsettings(little, &[("Xft/HintStyle", XSettingVal::Str("hintslight"))]);
        assert_eq!(parse_xsettings_rgba(&missing), None, "little={little}");
    }

    // Malformed / adversarial inputs return None without panicking or spinning.
    assert_eq!(parse_xsettings_rgba(&[]), None);
    assert_eq!(parse_xsettings_rgba(&[b'x'; 24]), None);
    let mut huge_count = vec![b'l', 0, 0, 0, 1, 0, 0, 0];
    huge_count.extend_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(parse_xsettings_rgba(&huge_count), None);
    let mut bad_kind = encode_xsettings(true, &[("Xft/Antialias", XSettingVal::Int(1))]);
    bad_kind[12] = 99;
    assert_eq!(parse_xsettings_rgba(&bad_kind), None);
    let truncated = encode_xsettings(true, &[("Xft/RGBA", XSettingVal::Str("bgr"))]);
    assert_eq!(parse_xsettings_rgba(&truncated[..truncated.len() - 4]), None);
}

#[test]
fn windfoil_rgb_vs_bgr_swaps_outer_channels_and_separates_caches() {
    note_dual_source(true);
    let mut text = TextSystem::default();
    let _changed = text.set_respect_user_font_smoothing(false);
    text.atlas.outlines.set_support(outline::Support::Drawn);
    text.set_font_smoothing(FontSmoothing::WindfoilRgb);
    assert_eq!(text.subpixel_order(), SubpixelOrder::Rgb);
    assert_eq!(text.smoothing, FontSmoothing::WindfoilRgb);
    assert!(text.atlas.lcd);

    let style = TextStyle::new(15.0, 400.0);
    let layout = text.layout_rich("Hemp", &[], style, 1.0, None);

    // 1. Emit under RGB (queued GPU fills).
    let emit_rgb = text.emit_key();
    let mut rgb_quads = Vec::new();
    text.glyphs_in_lines_cached(&layout, 0..layout.len(), [10.0, 20.0], 1.0, false, &mut rgb_quads);
    assert!(!rgb_quads.is_empty());
    assert!(rgb_quads.iter().all(|q| q.lcd), "RGB WindfoilRgb quads must be LCD masks");

    // Materialize the queued RGB fills using the exact same `outline::fill_mask` coverage.
    let rgb_fills = text.atlas.take_cpu_fills();
    assert!(!rgb_fills.is_empty(), "RGB WindfoilRgb queues GPU/CPU outline fills");
    let mut rgb_masks = std::collections::HashMap::new();
    for (page, queued) in rgb_fills {
        for q in queued {
            let [x, y, w, h] = q.rect;
            let mut bytes = Vec::with_capacity((w * h) as usize);
            outline::fill_mask(&text.atlas.outlines, &q.fill, [0, 0], w, h, &mut bytes);
            rgb_masks.insert((page, x, y, w, h), bytes);
        }
    }

    // 2. Switch to BGR: emit_key must change and cached replay must NOT reuse RGB atlas slots.
    assert!(text.set_subpixel_order(SubpixelOrder::Bgr));
    assert!(!text.set_subpixel_order(SubpixelOrder::Bgr), "re-setting same order is a no-op");
    let emit_bgr = text.emit_key();
    assert_ne!(emit_rgb, emit_bgr, "emit_key must separate RGB and BGR orders");
    assert_eq!(text.smoothing, FontSmoothing::WindfoilRgb);
    assert!(text.atlas.lcd);

    let mut bgr_quads = Vec::new();
    text.glyphs_in_lines_cached(&layout, 0..layout.len(), [10.0, 20.0], 1.0, false, &mut bgr_quads);
    assert_eq!(bgr_quads.len(), rgb_quads.len());
    assert!(!text.atlas.has_pending_fills(), "BGR WindfoilRgb masks upload pre-swapped bytes");

    let mut saw_asymmetric_pixel = false;
    for (rq, bq) in rgb_quads.iter().zip(&bgr_quads) {
        assert!(bq.lcd, "BGR WindfoilRgb quad must remain an LCD mask");
        assert_eq!(rq.rect, bq.rect, "BGR glyph quad bounds match RGB");
        assert_ne!(rq.uv, bq.uv, "BGR must occupy a separate atlas slot from RGB");

        let r_uv = rq.atlas_uv();
        let rw = rq.rect[2].round() as u32 * 3;
        let rh = rq.rect[3].round() as u32;
        let rgb_bytes = rgb_masks
            .get(&(rq.atlas_page(), r_uv[0] as u32, r_uv[1] as u32, rw, rh))
            .expect("RGB mask recorded");
        let bgr_bytes = read_atlas_lcd_bytes(&text, bq);
        assert_eq!(bgr_bytes.len(), rgb_bytes.len());

        for (r_px, b_px) in rgb_bytes.as_chunks::<3>().0.iter().zip(bgr_bytes.as_chunks::<3>().0) {
            assert_eq!(b_px[0], r_px[2], "BGR R slot must hold RGB B coverage");
            assert_eq!(b_px[1], r_px[1], "BGR G slot must stay equal to RGB G coverage");
            assert_eq!(b_px[2], r_px[0], "BGR B slot must hold RGB R coverage");
            if r_px[0] != r_px[2] {
                saw_asymmetric_pixel = true;
            }
        }
    }
    assert!(saw_asymmetric_pixel, "expected asymmetric subpixel edge coverage in test glyph");

    // 3. Switching back to RGB hits the originally cached RGB atlas slots.
    assert!(text.set_subpixel_order(SubpixelOrder::Rgb));
    let mut rgb_again = Vec::new();
    text.glyphs_in_lines_cached(&layout, 0..layout.len(), [10.0, 20.0], 1.0, false, &mut rgb_again);
    for (first, second) in rgb_quads.iter().zip(&rgb_again) {
        assert_eq!(first.uv, second.uv, "switching back to RGB reuses cached RGB slot");
    }

    // 4. Flat falls back to grayscale twin (`WindfoilChromium`) and clears `atlas.lcd`.
    assert!(text.set_subpixel_order(SubpixelOrder::Flat));
    assert_eq!(text.smoothing, FontSmoothing::WindfoilChromium);
    assert!(!text.atlas.lcd);
    assert_eq!(text.font_smoothing(), FontSmoothing::WindfoilRgb, "requested mode stays WindfoilRgb");

    // 5. Explicit override is not clobbered by host/monitor detection updates.
    assert!(!text.set_detected_subpixel_order(SubpixelOrder::Rgb));
    assert_eq!(text.subpixel_order(), SubpixelOrder::Flat);
}

#[test]
fn moving_windfoil_rgb_outline_uses_bgr_subpixel_coverage_matching_atlas() {
    note_dual_source(true);
    let mut text = TextSystem::default();
    let _changed = text.set_respect_user_font_smoothing(false);
    text.atlas.outlines.set_support(outline::Support::Drawn);
    text.set_font_smoothing(FontSmoothing::WindfoilRgb);
    text.set_emit(outline::Emit::Outline);

    let style = TextStyle::new(16.0, 400.0);
    let mut rgb_out = Vec::new();
    text.glyphs("Hemp", style, 1.0, [4.0, 20.0], &mut rgb_out);
    assert!(!rgb_out.is_empty());
    assert!(rgb_out.iter().all(|q| q.outline.expect("outline quad").coverage == 2));

    assert!(text.set_subpixel_order(SubpixelOrder::Bgr));
    let mut bgr_out = Vec::new();
    text.glyphs("Hemp", style, 1.0, [4.0, 20.0], &mut bgr_out);
    assert_eq!(bgr_out.len(), rgb_out.len());
    for (rq, bq) in rgb_out.iter().zip(&bgr_out) {
        let ro = rq.outline.expect("rgb outline");
        let bo = bq.outline.expect("bgr outline");
        assert_eq!(bo.coverage, 4, "moving outline on BGR must emit BGR subpixel mode (4), not grayscale");
        assert_eq!(bq.rect, rq.rect);
        assert_eq!(bo.pen, ro.pen);
        assert_eq!(bo.scale, ro.scale);
        assert_eq!(bo.zoom, ro.zoom);
        assert_eq!(bo.record, ro.record);
        assert_eq!(bo.hint, ro.hint);
        assert_eq!(bo.radius, ro.radius);
    }

    // Resting BGR atlas masks at the exact same placement must match BGR outline subpixel ordering.
    text.set_emit(outline::Emit::Atlas);
    let mut bgr_atlas = Vec::new();
    text.glyphs("Hemp", style, 1.0, [4.0, 20.0], &mut bgr_atlas);
    assert_eq!(bgr_atlas.len(), bgr_out.len());

    let mut saw_asymmetric = false;
    for (bq, aq) in bgr_out.iter().zip(&bgr_atlas) {
        assert!(aq.lcd, "resting BGR quad must be an LCD atlas mask");
        assert_eq!(aq.rect, bq.rect, "resting BGR atlas rect must match moving outline rect");
        let bo = bq.outline.expect("bgr outline");
        let atlas_bytes = read_atlas_lcd_bytes(&text, aq);
        let w = aq.rect[2].round() as u32;
        let h = aq.rect[3].round() as u32;
        let hw = 0.5 / bo.zoom;
        let third = 2.0 * hw / 3.0;

        for py_i in 0..h {
            for px_i in 0..w {
                let sx = bq.rect[0] + px_i as f32 + 0.5;
                let sy = bq.rect[1] + py_i as f32 + 0.5;
                let local = [(sx - bo.pen[0]) / bo.zoom, (bo.pen[1] - sy) / bo.zoom];
                let cov = |dx: f32| {
                    outline::coverage(
                        &text.atlas.outlines,
                        bo.record,
                        bo.hint,
                        [local[0] + dx, local[1]],
                        bo.scale,
                        bo.radius,
                        hw,
                    )
                };
                // RGB samples (-third, 0, +third); BGR flips sign to (+third, 0, -third).
                let rgb_c = [cov(-third), cov(0.0), cov(third)];
                let bgr_c = [cov(third), cov(0.0), cov(-third)];
                assert_eq!(bgr_c[0], rgb_c[2]);
                assert_eq!(bgr_c[1], rgb_c[1]);
                assert_eq!(bgr_c[2], rgb_c[0]);

                let idx = ((py_i * w + px_i) * 3) as usize;
                let expected = [atlas_bytes[idx], atlas_bytes[idx + 1], atlas_bytes[idx + 2]];
                let got = bgr_c.map(|v| (v * 255.0).round() as u8);
                for ch in 0..3 {
                    assert!(
                        got[ch].abs_diff(expected[ch]) <= 1,
                        "BGR outline vs atlas mismatch at ({px_i},{py_i}) ch={ch}: outline={got:?} atlas={expected:?}",
                    );
                }
                if expected[0].abs_diff(expected[2]) >= 16 {
                    saw_asymmetric = true;
                }
            }
        }
    }
    assert!(saw_asymmetric, "expected asymmetric subpixel edge coverage comparing BGR outline vs atlas");
}

#[test]
fn detected_subpixel_order_respects_headless_flag() {
    let mut text = TextSystem::default();
    assert_eq!(text.subpixel_order(), SubpixelOrder::Rgb);
    assert!(text.set_detected_subpixel_order(SubpixelOrder::Bgr));
    assert_eq!(text.subpixel_order(), SubpixelOrder::Bgr);
    assert!(text.set_respect_user_font_smoothing(false));
    assert_eq!(text.subpixel_order(), SubpixelOrder::Rgb, "headless ignores detected host order");
    assert!(text.set_respect_user_font_smoothing(true));
    assert_eq!(text.subpixel_order(), SubpixelOrder::Bgr, "live restores detected host order");
}

#[cfg(target_os = "windows")]
#[test]
fn cleartype_bgr_swaps_r_and_b_and_separates_cache_keys() {
    note_dual_source(true);
    let mut text = TextSystem::default();
    let _changed = text.set_respect_user_font_smoothing(false);
    text.atlas.outlines.set_support(outline::Support::Drawn);
    text.set_font_smoothing(FontSmoothing::ClearType);
    if text.smoothing != FontSmoothing::ClearType {
        return; // DirectWrite unavailable on this host.
    }

    let style = TextStyle::new(15.0, 400.0);
    let layout = text.layout_rich("Hemp", &[], style, 1.0, None);

    let mut rgb_quads = Vec::new();
    text.glyphs_in_lines_cached(&layout, 0..layout.len(), [10.0, 20.0], 1.0, false, &mut rgb_quads);
    assert!(!rgb_quads.is_empty());
    assert!(rgb_quads.iter().all(|q| q.lcd));

    assert!(text.set_subpixel_order(SubpixelOrder::Bgr));
    let mut bgr_quads = Vec::new();
    text.glyphs_in_lines_cached(&layout, 0..layout.len(), [10.0, 20.0], 1.0, false, &mut bgr_quads);
    assert_eq!(bgr_quads.len(), rgb_quads.len());

    let mut saw_asymmetric = false;
    for (rq, bq) in rgb_quads.iter().zip(&bgr_quads) {
        assert!(bq.lcd);
        assert_ne!(rq.uv, bq.uv, "ClearType BGR must not reuse RGB atlas slot");
        let rgb_bytes = read_atlas_lcd_bytes(&text, rq);
        let bgr_bytes = read_atlas_lcd_bytes(&text, bq);
        assert_eq!(rgb_bytes.len(), bgr_bytes.len());
        for (r_px, b_px) in rgb_bytes.as_chunks::<3>().0.iter().zip(bgr_bytes.as_chunks::<3>().0) {
            assert_eq!(b_px[0], r_px[2]);
            assert_eq!(b_px[1], r_px[1]);
            assert_eq!(b_px[2], r_px[0]);
            if r_px[0] != r_px[2] {
                saw_asymmetric = true;
            }
        }
    }
    assert!(saw_asymmetric, "expected asymmetric ClearType subpixel coverage");

    // Flat falls back to DirectWrite grayscale.
    assert!(text.set_subpixel_order(SubpixelOrder::Flat));
    assert_eq!(text.smoothing, FontSmoothing::DirectWrite);
    assert!(!text.atlas.lcd);
}

#[test]
fn windfoil_bgr_masks_only_queues_and_matches_sync_fill() {
    note_dual_source(true);
    let style = TextStyle::new(15.0, 400.0);
    let sample = "Hemp Quick Brown 12345";

    let mut queued = TextSystem::default();
    let _c1 = queued.set_respect_user_font_smoothing(false);
    queued.atlas.outlines.set_support(outline::Support::MasksOnly);
    queued.set_font_smoothing(FontSmoothing::WindfoilRgb);
    assert!(queued.set_subpixel_order(SubpixelOrder::Bgr));
    assert_eq!(queued.smoothing, FontSmoothing::WindfoilRgb);
    assert!(queued.atlas.lcd);

    let mut sync = TextSystem::default();
    let _c2 = sync.set_respect_user_font_smoothing(false);
    sync.atlas.outlines.set_support(outline::Support::Drawn);
    sync.set_font_smoothing(FontSmoothing::WindfoilRgb);
    assert!(sync.set_subpixel_order(SubpixelOrder::Bgr));

    let mut rgb = TextSystem::default();
    let _c3 = rgb.set_respect_user_font_smoothing(false);
    rgb.atlas.outlines.set_support(outline::Support::MasksOnly);
    rgb.set_font_smoothing(FontSmoothing::WindfoilRgb);

    let lq = queued.layout_rich(sample, &[], style, 1.0, None);
    let ls = sync.layout_rich(sample, &[], style, 1.0, None);
    let lr = rgb.layout_rich(sample, &[], style, 1.0, None);

    let mut q_quads = Vec::new();
    let mut s_quads = Vec::new();
    let mut r_quads = Vec::new();
    for glide in [[0.0f32, 0.0], [0.25, 0.25]] {
        queued.set_glide(glide);
        sync.set_glide(glide);
        rgb.set_glide(glide);
        queued.glyphs_in_lines_cached(&lq, 0..lq.len(), [10.0, 20.0], 1.0, false, &mut q_quads);
        sync.glyphs_in_lines_cached(&ls, 0..ls.len(), [10.0, 20.0], 1.0, false, &mut s_quads);
        rgb.glyphs_in_lines_cached(&lr, 0..lr.len(), [10.0, 20.0], 1.0, false, &mut r_quads);
    }
    queued.set_glide([0.0; 2]);
    sync.set_glide([0.0; 2]);
    rgb.set_glide([0.0; 2]);

    assert!(!q_quads.is_empty());
    assert_eq!(q_quads.len(), s_quads.len());
    assert_eq!(q_quads.len(), r_quads.len());
    assert!(queued.atlas.has_pending_fills(), "MasksOnly BGR WindfoilRgb must queue fills");
    assert!(!sync.atlas.has_pending_fills(), "Drawn BGR WindfoilRgb fills synchronously");

    let drain_cpu = |ts: &mut TextSystem, expect_bgr: bool| {
        let pages = ts.atlas.take_cpu_fills();
        assert!(!pages.is_empty());
        let mut flat = Vec::new();
        for (page, fills) in pages {
            for f in fills {
                assert!(f.fill.is_lcd());
                assert_eq!(f.fill.is_lcd_bgr(), expect_bgr);
                flat.push((page, f));
            }
        }
        let only_fills: Vec<_> = flat.iter().map(|(_, f)| *f).collect();
        for group in outline::share_rows(&only_fills) {
            let mut outs: Vec<Vec<u8>> = group.iter().map(|_| Vec::new()).collect();
            outline::fill_shared::<outline::F4>(&ts.atlas.outlines, &only_fills, &group, &mut outs, None);
            for (&idx, bytes) in group.iter().zip(&outs) {
                let (page, qf) = &flat[idx as usize];
                ts.atlas.write_cpu_fill(*page, qf.rect, bytes);
            }
        }
    };
    drain_cpu(&mut queued, true);
    drain_cpu(&mut rgb, false);
    assert!(!queued.atlas.has_pending_fills());

    let mut saw_asymmetric = false;
    for ((qq, sq), rq) in q_quads.iter().zip(&s_quads).zip(&r_quads) {
        assert!(qq.lcd && sq.lcd && rq.lcd);
        assert_eq!(qq.rect, sq.rect);
        let q_bytes = read_atlas_lcd_bytes(&queued, qq);
        let s_bytes = read_atlas_lcd_bytes(&sync, sq);
        let r_bytes = read_atlas_lcd_bytes(&rgb, rq);
        assert_eq!(q_bytes, s_bytes, "queued MasksOnly BGR mask must match sync BGR bit-for-bit");
        for (b_px, r_px) in q_bytes.as_chunks::<3>().0.iter().zip(r_bytes.as_chunks::<3>().0) {
            assert_eq!(b_px[0], r_px[2]);
            assert_eq!(b_px[1], r_px[1]);
            assert_eq!(b_px[2], r_px[0]);
            if r_px[0] != r_px[2] {
                saw_asymmetric = true;
            }
        }
    }
    assert!(saw_asymmetric, "expected asymmetric subpixel edges");

    // Defensive GPU take_fills() must never hand BGR coverage=5 to the GPU fill shader:
    // it flushes queued BGR fills to CPU shadow and returns no GPU fills.
    let mut gpu_guard = TextSystem::default();
    let _c4 = gpu_guard.set_respect_user_font_smoothing(false);
    gpu_guard.atlas.outlines.set_support(outline::Support::MasksOnly);
    gpu_guard.set_font_smoothing(FontSmoothing::WindfoilRgb);
    assert!(gpu_guard.set_subpixel_order(SubpixelOrder::Bgr));
    let lg = gpu_guard.layout_rich(sample, &[], style, 1.0, None);
    let mut g_quads = Vec::new();
    gpu_guard.glyphs_in_lines_cached(&lg, 0..lg.len(), [10.0, 20.0], 1.0, false, &mut g_quads);
    assert!(gpu_guard.atlas.has_pending_fills());
    assert!(gpu_guard.atlas.take_fills().is_empty(), "GPU take_fills must not emit BGR mode 5");
    assert!(!gpu_guard.atlas.has_pending_fills());
    for (gq, sq) in g_quads.iter().zip(&s_quads[..g_quads.len()]) {
        assert_eq!(read_atlas_lcd_bytes(&gpu_guard, gq), read_atlas_lcd_bytes(&sync, sq));
    }
}

#[test]
fn flush_cpu_only_fills_lands_pending_bgr_masks_before_gpu_page_upload() {
    note_dual_source(true);
    let style = TextStyle::new(15.0, 400.0);
    let sample = "Hemp Quick Brown 12345";

    let mut sync = TextSystem::default();
    let _cs = sync.set_respect_user_font_smoothing(false);
    sync.atlas.outlines.set_support(outline::Support::Drawn);
    sync.set_font_smoothing(FontSmoothing::WindfoilRgb);
    assert!(sync.set_subpixel_order(SubpixelOrder::Bgr));
    let ls = sync.layout_rich(sample, &[], style, 1.0, None);
    let mut s_quads = Vec::new();
    sync.glyphs_in_lines_cached(&ls, 0..ls.len(), [10.0, 20.0], 1.0, false, &mut s_quads);
    assert!(!s_quads.is_empty());

    // 1. CPU-backed handover: flushing pending BGR fills writes texels and dirties page 0 BEFORE
    //    GPU page upload (`take_dirty_rect`), leaving zero pending fills.
    let mut cpu_handover = TextSystem::default();
    let _c1 = cpu_handover.set_respect_user_font_smoothing(false);
    cpu_handover.atlas.outlines.set_support(outline::Support::MasksOnly);
    cpu_handover.set_font_smoothing(FontSmoothing::WindfoilRgb);
    assert!(cpu_handover.set_subpixel_order(SubpixelOrder::Bgr));
    let l1 = cpu_handover.layout_rich(sample, &[], style, 1.0, None);
    let mut q1 = Vec::new();
    cpu_handover.glyphs_in_lines_cached(&l1, 0..l1.len(), [10.0, 20.0], 1.0, false, &mut q1);
    assert!(cpu_handover.atlas.has_pending_fills());
    assert!(!cpu_handover.atlas.page_needs_upload(0));

    assert!(cpu_handover.atlas.flush_cpu_only_fills());
    assert!(!cpu_handover.atlas.has_pending_fills());
    assert!(cpu_handover.atlas.page_needs_upload(0), "flushed BGR masks must dirty page 0 before GPU upload");
    let (x0, y0, x1, y1) = cpu_handover
        .atlas
        .take_dirty_rect(0)
        .expect("page 0 dirty rect must be present for frame-1 GPU upload");
    for (gq, sq) in q1.iter().zip(&s_quads) {
        let [ux, uy] = gq.atlas_uv();
        let w = gq.rect[2].round() as u32 * 3;
        let h = gq.rect[3].round() as u32;
        assert!(ux as u32 >= x0 && ux as u32 + w <= x1 && uy as u32 >= y0 && uy as u32 + h <= y1);
        assert_eq!(read_atlas_lcd_bytes(&cpu_handover, gq), read_atlas_lcd_bytes(&sync, sq));
    }
    assert!(cpu_handover.atlas.take_fills().is_empty());

    // 2. Mixed queue: BGR flushes to CPU/dirty page while RGB fills stay queued for GPU `FillPass`.
    let mut mixed = TextSystem::default();
    let _c2 = mixed.set_respect_user_font_smoothing(false);
    mixed.atlas.outlines.set_support(outline::Support::MasksOnly);
    mixed.set_font_smoothing(FontSmoothing::WindfoilRgb);
    assert!(mixed.set_subpixel_order(SubpixelOrder::Bgr));
    let lb = mixed.layout_rich(sample, &[], style, 1.0, None);
    let mut qb = Vec::new();
    mixed.glyphs_in_lines_cached(&lb, 0..lb.len(), [10.0, 20.0], 1.0, false, &mut qb);
    assert!(mixed.set_subpixel_order(SubpixelOrder::Rgb));
    let lr = mixed.layout_rich("RGB Tail", &[], style, 1.0, None);
    let mut qr = Vec::new();
    mixed.glyphs_in_lines_cached(&lr, 0..lr.len(), [10.0, 44.0], 1.0, false, &mut qr);
    assert!(!qr.is_empty());
    assert!(mixed.atlas.has_pending_fills());
    assert!(!mixed.atlas.page_needs_upload(0));

    assert!(mixed.atlas.flush_cpu_only_fills());
    assert!(mixed.atlas.page_needs_upload(0), "BGR portion must dirty page 0");
    assert!(mixed.atlas.has_pending_fills(), "RGB fills must remain queued for GPU FillPass");
    assert!(mixed.atlas.take_dirty_rect(0).is_some());
    for (gq, sq) in qb.iter().zip(&s_quads) {
        assert_eq!(read_atlas_lcd_bytes(&mixed, gq), read_atlas_lcd_bytes(&sync, sq));
    }
    let gpu_fills = mixed.atlas.take_fills();
    assert!(!gpu_fills.is_empty());
    assert!(gpu_fills.iter().all(|(_, fs)| fs.iter().all(|q| !q.fill.is_lcd_bgr())));

    // 3. GPU-backed sparse atlas: flushing BGR stages sparse uploads before `drain_sparse_uploads`.
    let mut sparse_gpu = TextSystem::default();
    let _c3 = sparse_gpu.set_respect_user_font_smoothing(false);
    sparse_gpu.atlas.set_backing(crate::AtlasBacking::Gpu);
    sparse_gpu.atlas.outlines.set_support(outline::Support::MasksOnly);
    sparse_gpu.set_font_smoothing(FontSmoothing::WindfoilRgb);
    assert!(sparse_gpu.set_subpixel_order(SubpixelOrder::Bgr));
    let lg = sparse_gpu.layout_rich(sample, &[], style, 1.0, None);
    let mut qg = Vec::new();
    sparse_gpu.glyphs_in_lines_cached(&lg, 0..lg.len(), [10.0, 20.0], 1.0, false, &mut qg);
    assert!(sparse_gpu.atlas.has_pending_fills());
    assert!(!sparse_gpu.atlas.page_needs_upload(0));

    assert!(sparse_gpu.atlas.flush_cpu_only_fills());
    assert!(!sparse_gpu.atlas.has_pending_fills());
    assert!(sparse_gpu.atlas.page_needs_upload(0));
    let mut scratch = Vec::new();
    let mut uploads = 0usize;
    let mut nonzero = false;
    sparse_gpu.atlas.drain_sparse_uploads(0, false, &mut scratch, |_, _, _, _, bytes| {
        uploads += 1;
        nonzero |= bytes.iter().any(|&b| b != 0);
    });
    assert!(uploads > 0 && nonzero, "sparse GPU drain must upload flushed BGR masks on frame 1");
    let page_alpha = sparse_gpu.atlas.read_page_alpha(0);
    let stride = crate::ATLAS_SIZE as usize;
    for (gq, sq) in qg.iter().zip(&s_quads) {
        let [ux, uy] = gq.atlas_uv();
        let w = gq.rect[2].round() as u32 * 3;
        let h = gq.rect[3].round() as u32;
        let mut got = Vec::with_capacity((w * h) as usize);
        for row in 0..h {
            let start = (uy as u32 + row) as usize * stride + ux as usize;
            got.extend_from_slice(&page_alpha[start..start + w as usize]);
        }
        assert_eq!(got, read_atlas_lcd_bytes(&sync, sq));
    }
}

#[test]
fn flush_all_fills_on_cpu_drains_gray_and_rgb_windfoil_masks_into_sparse_gpu_atlas() {
    note_dual_source(true);
    let style = TextStyle::new(15.0, 400.0);

    // Both grayscale (WindfoilChromium) and subpixel RGB (WindfoilRgb) masks queue as
    // Residency::Pending under Support::Drawn, then flush completely on CPU when
    // flush_all_fills_on_cpu() runs (bypassing GPU FillPass for DeviceType::Cpu adapters).
    for smoothing in [FontSmoothing::WindfoilChromium, FontSmoothing::WindfoilRgb] {
        let mut ts = TextSystem::default();
        let _c = ts.set_respect_user_font_smoothing(false);
        ts.atlas.set_backing(crate::AtlasBacking::Gpu);
        ts.atlas.outlines.set_support(outline::Support::Drawn);
        ts.set_font_smoothing(smoothing);
        let layout = ts.layout_rich("Software WARP 012345", &[], style, 1.0, None);
        let mut quads = Vec::new();
        ts.glyphs_in_lines_cached(&layout, 0..layout.len(), [4.0, 18.0], 1.0, false, &mut quads);
        assert!(!quads.is_empty());
        assert!(ts.atlas.has_pending_fills(), "{smoothing:?} must queue pending fills before flush");
        assert!(!ts.atlas.page_needs_upload(0));

        assert!(ts.atlas.flush_all_fills_on_cpu(), "{smoothing:?} must flush all fills on CPU");
        assert!(!ts.atlas.has_pending_fills(), "{smoothing:?} must leave zero pending fills for GPU FillPass");
        assert!(ts.atlas.page_needs_upload(0), "{smoothing:?} CPU flush must dirty page 0 for sparse upload");
        assert!(ts.atlas.take_fills().is_empty(), "GPU FillPass must receive zero fills after CPU flush");

        let mut scratch = Vec::new();
        let mut uploads = 0usize;
        let mut nonzero = false;
        ts.atlas.drain_sparse_uploads(0, false, &mut scratch, |_, _, _, _, bytes| {
            uploads += 1;
            nonzero |= bytes.iter().any(|&b| b != 0);
        });
        assert!(uploads > 0 && nonzero, "{smoothing:?} sparse upload must contain non-zero CPU-filled masks");
    }
}
