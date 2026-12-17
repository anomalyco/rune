use super::*;

#[test]
fn lcd_mean_lut_matches_original_expression_bit_for_bit() {
    let mut pow = Pow::default();
    for e in [0.0f32, 0.5, 0.72, 1.0, 1.4, 1.8, 2.2, 8.0] {
        let idx = pow.index(e);
        pow.ensure_lcd_mean(idx, e);
        let lut = pow.tables[idx].lcd_mean.as_deref().expect("lcd mean table built");
        for r in [0u8, 1, 2, 63, 127, 128, 254, 255] {
            for g in [0u8, 1, 64, 127, 128, 254, 255] {
                for b in [0u8, 1, 127, 128, 254, 255] {
                    let original = ((r as f32 + g as f32 + b as f32)
                        / shader_consts::OUTLINE_SUBPIXEL_STRIDE
                        / 255.0)
                        .powf(e);
                    let got = lut[r as usize + g as usize + b as usize];
                    assert_eq!(got.to_bits(), original.to_bits(), "e={e} rgb=({r},{g},{b})");
                }
            }
        }
        // Verify every single sum 0..=765 is bit-exact.
        for sum in 0..LCD_MEAN_ENTRIES {
            let r = sum.min(255) as u8;
            let g = (sum - usize::from(r)).min(255) as u8;
            let b = (sum - usize::from(r) - usize::from(g)) as u8;
            let original = ((r as f32 + g as f32 + b as f32)
                / shader_consts::OUTLINE_SUBPIXEL_STRIDE
                / 255.0)
                .powf(e);
            assert_eq!(lut[sum].to_bits(), original.to_bits(), "e={e} sum={sum}");
        }
    }
}

#[test]
fn lcd_mean_lut_reuses_warm_entries_without_rebuilding() {
    let mut pow = Pow::default();
    for e in [1.0f32, 1.4, 1.8, 2.2] {
        let idx = pow.index(e);
        pow.ensure_lcd_mean(idx, e);
    }
    assert_eq!(pow.lcd_mean_builds, 4);
    // Repeated lookups for cached exponents perform zero rebuilds (0 warm powf calls).
    for _ in 0..100 {
        for e in [1.0f32, 1.4, 1.8, 2.2] {
            let idx = pow.index(e);
            pow.ensure_lcd_mean(idx, e);
        }
    }
    assert_eq!(pow.lcd_mean_builds, 4);
    // Trimming at rest keeps tables bounded to POW_REST_CAP and releases spare box.
    for k in 0..20 {
        let e = 0.5 + k as f32 * 0.1;
        let idx = pow.index(e);
        pow.ensure_lcd_mean(idx, e);
    }
    assert_eq!(pow.len(), POW_TABLES);
    pow.trim_rest();
    assert!(pow.len() <= POW_REST_CAP);
    assert!(pow.spare_lcd.is_none());
}

#[test]
fn cpu_boot_outline_bgr_matches_swapped_rgb_and_bgr_atlas() {
    use super::super::super::{CpuPainter, Scene, Target};
    use rune_core::tok::TextStyle;
    use rune_image::pixels::ImageAtlas;
    use rune_paint::{KIND_GLYPH, NO_CLIP};
    use rune_text::{FontSmoothing, SubpixelOrder, TextSystem, note_dual_source, outline};

    note_dual_source(true);
    let mut text = TextSystem::default();
    text.set_respect_user_font_smoothing(false);
    text.atlas.outlines.set_support(outline::Support::Drawn);
    text.set_font_smoothing(FontSmoothing::WindfoilRgb);
    text.set_emit(outline::Emit::Outline);

    let style = TextStyle::new(16.0, 400.0);
    let mut rgb_quads = Vec::new();
    text.glyphs("Hemp", style, 1.0, [4.0, 22.0], &mut rgb_quads);
    assert!(!rgb_quads.is_empty());

    assert!(text.set_subpixel_order(SubpixelOrder::Bgr));
    let mut bgr_quads = Vec::new();
    text.glyphs("Hemp", style, 1.0, [4.0, 22.0], &mut bgr_quads);
    assert_eq!(bgr_quads.len(), rgb_quads.len());

    text.set_emit(outline::Emit::Atlas);
    let mut atlas_quads = Vec::new();
    text.glyphs("Hemp", style, 1.0, [4.0, 22.0], &mut atlas_quads);
    assert_eq!(atlas_quads.len(), bgr_quads.len());

    let to_outline_insts = |quads: &[rune_text::GlyphQuad]| -> Vec<Instance> {
        quads
            .iter()
            .map(|q| {
                let o = q.outline.expect("outline quad");
                Instance {
                    rect: q.rect,
                    radii: [o.pen[0], o.pen[1], o.scale, o.zoom],
                    fill: [1.0, 1.0, 1.0, 1.0],
                    border: [o.record as f32, o.hint as f32, o.radius, o.coverage as f32],
                    params: [0.0, KIND_GLYPH, 0.0, 1.0],
                    uv: [0.0; 4],
                    clip: NO_CLIP,
                    fade: [0; 4],
                }
            })
            .collect()
    };
    let to_atlas_insts = |quads: &[rune_text::GlyphQuad]| -> Vec<Instance> {
        quads
            .iter()
            .map(|q| {
                let uv = q.atlas_uv();
                Instance {
                    rect: q.rect,
                    radii: [q.lcd as u8 as f32, 0.0, 0.0, 0.0],
                    fill: [1.0, 1.0, 1.0, 1.0],
                    border: [0.0; 4],
                    params: [0.0, KIND_GLYPH, q.atlas_page() as f32, 1.0],
                    uv: [uv[0], uv[1], 0.0, 0.0],
                    clip: NO_CLIP,
                    fade: [0; 4],
                }
            })
            .collect()
    };

    let size = (96u32, 36u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let images = ImageAtlas::default();
    let render = |insts: &[Instance]| -> Vec<u8> {
        let mut painter = CpuPainter::new(1);
        let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
        let scene = Scene::new(insts, &text.atlas, &images, size, clear);
        painter.paint(&scene, &mut Target::new(&mut buf, size.0, size.1)).expect("cpu_boot paint");
        buf
    };

    let rgb_px = render(&to_outline_insts(&rgb_quads));
    let bgr_px = render(&to_outline_insts(&bgr_quads));
    let atlas_px = render(&to_atlas_insts(&atlas_quads));

    let mut saw_asymmetric = false;
    for ((r, b), a) in rgb_px
        .as_chunks::<4>()
        .0
        .iter()
        .zip(bgr_px.as_chunks::<4>().0)
        .zip(atlas_px.as_chunks::<4>().0)
    {
        // Target buffer is BGRA: [0]=B, [1]=G, [2]=R, [3]=A.
        assert_eq!(b[2], r[0], "BGR outline R must equal RGB outline B");
        assert_eq!(b[1], r[1], "BGR outline G must equal RGB outline G");
        assert_eq!(b[0], r[2], "BGR outline B must equal RGB outline R");
        for ch in 0..3 {
            assert!(
                b[ch].abs_diff(a[ch]) <= 1,
                "BGR outline {b:?} must match resting BGR atlas {a:?} within 8-bit quantization",
            );
        }
        if b[0].abs_diff(b[2]) >= 16 {
            saw_asymmetric = true;
        }
    }
    assert!(saw_asymmetric, "expected asymmetric LCD subpixel edges in rendered BGR outline");
}
