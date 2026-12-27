use super::{Ranges, Segment, row_segments};
use super::super::{f16, f16x4};

fn seg(y1: u32, tag: u32) -> Segment {
    Segment {
        y1,
        solid: (tag, tag + 1),
        whole: (tag as f32, tag as f32 + 1.0),
        vis: Ranges { runs: [(0, 0); 8], len: 0 },
        faded: false,
    }
}

/// Checks `next()` and `fold()` agree and match `expected`, and verifies `FusedIterator`.
fn assert_rows(segs: &[Segment], rows: std::ops::Range<u32>, expected: &[(u32, u32)]) {
    let mut iter = row_segments(segs, rows.clone());
    let mut via_next = Vec::new();
    for (y, s) in iter.by_ref() {
        via_next.push((y, s.solid.0));
    }
    assert!(iter.next().is_none(), "SegmentRows must remain exhausted (FusedIterator)");
    assert_eq!(via_next, expected, "next() mismatch for rows={rows:?}");

    let mut via_fold = Vec::new();
    row_segments(segs, rows.clone()).for_each(|(y, s)| via_fold.push((y, s.solid.0)));
    assert_eq!(via_fold, expected, "fold()/for_each() mismatch for rows={rows:?}");
}

#[test]
fn row_segments_walks_contiguous_segments_and_handles_edge_cases() {
    let segs = [seg(3, 10), seg(6, 20), seg(10, 30)];
    assert_rows(
        &segs,
        1..9,
        &[(1, 10), (2, 10), (3, 20), (4, 20), (5, 20), (6, 30), (7, 30), (8, 30)],
    );

    // Empty and inverted row ranges yield nothing.
    assert_rows(&segs, 4..4, &[]);
    #[allow(clippy::reversed_empty_ranges)]
    assert_rows(&segs, 8..3, &[]);

    // Empty segment slice never panics even when row range is non-empty.
    assert_rows(&[], 0..5, &[]);

    // Truncated segment slice stops cleanly at the last segment's y1 without panicking.
    let short = [seg(2, 1), seg(4, 2)];
    assert_rows(&short, 0..10, &[(0, 1), (1, 1), (2, 2), (3, 2)]);

    // Leading stale segments (y1 <= start) and duplicate y1 boundaries are skipped.
    let with_stale_and_dup = [seg(2, 1), seg(5, 2), seg(5, 3), seg(9, 4)];
    assert_rows(&with_stale_and_dup, 4..7, &[(4, 2), (5, 4), (6, 4)]);

    // Upper bound at u32::MAX must not overflow.
    let near_max = [seg(u32::MAX, 7)];
    assert_rows(
        &near_max,
        (u32::MAX - 2)..u32::MAX,
        &[(u32::MAX - 2, 7), (u32::MAX - 1, 7)],
    );
}

#[test]
fn f16_rounds_toward_zero_and_matches_f16x4() {
    let samples = [
        0.0f32,
        -0.0,
        1.0,
        0.5,
        0.25,
        1.0 / 3.0,
        2.0 / 3.0,
        0.9999999,
        -0.9999999,
        6.103_515_6e-5, // smallest positive normal f16 (2^-14)
        3.051_757_8e-5, // subnormal f16 (2^-15)
        1.0e-6,         // deep subnormal
        1.0e-8,         // truncates to 0
        -3.5e-5,
    ];
    for &v in &samples {
        let got = f16(v);
        assert!(got.abs() <= v.abs(), "f16({v}) = {got} must round toward zero");
        // Verify bit-exact match with IEEE f16 truncation toward zero for normals/subnormals.
        let h = rune_paint::f32_to_f16_bits(got);
        assert_eq!(rune_paint::f16_bits_to_f32(h), got, "f16({v}) = {got} must be exactly representable as f16");
    }
    // Specifically verify a value halfway between two f16s truncates toward zero (not nearest-even).
    // Between 1.0 (0x3c00) and 1.0 + 2^-10 (0x3c01), 1.0 + 0.75 * 2^-10 must truncate to 1.0.
    let between = 1.0 + 0.75 / 1024.0;
    assert_eq!(f16(between), 1.0);
    assert_eq!(f16(-between), -1.0);

    // f16x4 must agree bit-for-bit with scalar f16 on every lane.
    for chunk in samples.chunks(4) {
        let lane = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0.0),
            *chunk.get(2).unwrap_or(&0.0),
            *chunk.get(3).unwrap_or(&0.0),
        ];
        assert_eq!(f16x4(lane), lane.map(f16), "f16x4 disagreed with scalar f16 on {lane:?}");
    }
}
#[test]
fn f16x4_matches_scalar_rtz_across_boundaries_subnormals_and_specials() {
    let assert_lane_parity = |lane: [f32; 4]| {
        let got = f16x4(lane);
        let want = lane.map(f16);
        // Bit-exact parity for all finite, zero, signed-zero, and infinite values; NaN is
        // checked via `is_nan()` because `simd128` arithmetic does not mandate identical payloads.
        for ch in 0..4 {
            if want[ch].is_nan() {
                assert!(got[ch].is_nan(), "expected NaN for {:#010x}", lane[ch].to_bits());
            } else {
                assert_eq!(
                    got[ch].to_bits(),
                    want[ch].to_bits(),
                    "f16x4 mismatch for {:#010x} ({}): got {:#010x}, want {:#010x}",
                    lane[ch].to_bits(),
                    lane[ch],
                    got[ch].to_bits(),
                    want[ch].to_bits(),
                );
            }
        }
    };

    // Exhaustive binary16 values (including ±0, all subnormals, normals, ±Inf, NaNs).
    for base in (0u32..65_536).step_by(4) {
        assert_lane_parity([
            rune_paint::f16_bits_to_f32(base as u16),
            rune_paint::f16_bits_to_f32((base + 1) as u16),
            rune_paint::f16_bits_to_f32((base + 2) as u16),
            rune_paint::f16_bits_to_f32((base + 3) as u16),
        ]);
    }

    // Rounding-tie / RTZ boundary values around 0, 2^-24, 2^-14, 1.0, F16_MAX, and non-finites.
    let edges: [u32; 32] = [
        0x0000_0000, 0x8000_0000, 0x0000_0001, 0x8000_0001,
        0x3300_0000, 0xb300_0000, 0x337f_ffff, 0x3380_0000,
        0xb380_0000, 0x3380_0001, 0x387f_ffff, 0x3880_0000,
        0xb880_0000, 0x3880_0001, 0x3f80_0000, 0x3f80_1000,
        0x3f80_1fff, 0x3f80_2000, 0xbf80_1000, 0x477f_dfff,
        0x477f_e000, 0x477f_e001, 0x477f_ffff, 0x4780_0000,
        0xc77f_e001, 0x7f7f_ffff, 0xff7f_ffff, 0x7f80_0000,
        0xff80_0000, 0x7f80_0001, 0x7fc0_0000, 0xffff_ffff,
    ];
    for chunk in edges.chunks_exact(4) {
        assert_lane_parity([
            f32::from_bits(chunk[0]),
            f32::from_bits(chunk[1]),
            f32::from_bits(chunk[2]),
            f32::from_bits(chunk[3]),
        ]);
    }
    assert_eq!(f16x4([-0.0, f32::from_bits(0xb300_0000), 0.0, 1.0])[0].to_bits(), 0x8000_0000);
    assert_eq!(f16x4([-0.0, f32::from_bits(0xb300_0000), 0.0, 1.0])[1].to_bits(), 0x8000_0000);
}

#[test]
fn vertical_scroll_fade_spans_match_scalar_oracle_and_preserve_non_occlusion() {
    use std::borrow::Cow;

    use bytemuck::Zeroable;

    use super::super::lcd_mean_exact;
    use super::super::super::{Scene, Target, blend, paint, shade};
    use rune_image::pixels::ImageAtlas;
    use rune_paint::LCD_MEAN_EPSILON;
    use rune_paint::{Instance, KIND_GLYPH, KIND_GRADIENT, KIND_RECT, LayerSpec, NO_CLIP, pack_fade};
    use rune_text::Atlas;

    let size = (192u32, 128u32);
    let stride = size.0 as usize * 4;
    let clear = [0.08, 0.10, 0.14, 1.0];
    let clip_rect = [16.0, 16.0, 176.0, 112.0];
    let fade = pack_fade([0.0, 28.0, 0.0, 28.0], clip_rect, clip_rect);

    // 1. Rect + Gradient + non-occluding opaque rect inside vertical ScrollFade strip:
    //    `back_rect` sits under `front_rect` inside the top fade band; `front_rect` has fill
    //    alpha 1.0 but is faded by ScrollFade, so `back_rect` must show through without occlusion.
    let back_rect = Instance {
        rect: [20.0, 16.0, 152.0, 96.0],
        fill: [0.90, 0.25, 0.20, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let front_rect = Instance {
        rect: [24.0, 16.0, 144.0, 96.0],
        fill: [0.15, 0.65, 0.85, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: clip_rect,
        fade,
        ..Instance::zeroed()
    };
    let grad_rect = Instance {
        rect: [24.0, 16.0, 144.0, 96.0],
        fill: [0.20, 0.40, 0.70, 0.55],
        uv: [0.75, 0.30, 0.25, 0.55],
        params: [0.0, KIND_GRADIENT, 0.0, 1.0],
        clip: clip_rect,
        fade,
        ..Instance::zeroed()
    };

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let rect_insts = [back_rect, front_rect, grad_rect];
    let scene = Scene::new(&rect_insts, &atlas, &images, size, clear).srgb_blend(true).dither(false);
    let mut got = vec![0u8; stride * size.1 as usize];
    let rep = paint(&scene, &mut Target::new(&mut got, size.0, size.1), 2).expect("paint fade scene");
    assert!(rep.span_px > 0, "vertical ScrollFade bands must execute row-constant span fast paths");

    let clear_u8 = [
        blend::q(clear[2] * 255.0),
        blend::q(clear[1] * 255.0),
        blend::q(clear[0] * 255.0),
        blend::q(clear[3] * 255.0),
    ];
    let mut expected = vec![0u8; stride * size.1 as usize];
    for px in expected.as_chunks_mut::<4>().0 {
        *px = clear_u8;
    }
    for inst in &rect_insts {
        let clip = shade::Clip::of(inst);
        let kind = inst.kind().expect("valid kind");
        for y in 0..size.1 {
            for x in 0..size.0 {
                let p = [x as f32 + 0.5, y as f32 + 0.5];
                let c = shade::boxes(inst, kind, p);
                if c == [0.0; 4] { continue; }
                let a = clip.alpha(p);
                if a > 0.0 {
                    let at = (y as usize * size.0 as usize + x as usize) * 4;
                    blend::over_rgba(&mut expected[at..at + 4], c.map(|v| v * a));
                }
            }
        }
    }
    for (idx, (g, e)) in got.iter().zip(&expected).enumerate() {
        assert!(
            g.abs_diff(*e) <= 1,
            "vertical ScrollFade rect/gradient byte {idx} drifted: got={g} expected={e}",
        );
    }

    // 2. Grayscale glyph (depth 0 & depth 1 inside opacity Layer) + LCD glyph across vertical
    //    ScrollFade: verify exact / <= 1 LSB parity against direct per-pixel scalar math.
    let side = rune_text::ATLAS_SIZE as usize;
    let mut mask_page = vec![0u8; side * 64];
    for y in 0..48usize {
        for x in 0..192usize {
            let v = (((x * 37 + y * 53) % 251) as u8).saturating_add(4);
            mask_page[y * side + x] = if (x + y) % 5 == 0 { 0 } else { v };
        }
    }
    let glyph_gray = Instance {
        rect: [24.0, 16.0, 48.0, 48.0],
        fill: [0.92, 0.86, 0.72, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.4],
        uv: [0.0, 0.0, 0.0, 0.0],
        clip: clip_rect,
        fade,
        ..Instance::zeroed()
    };
    let glyph_lcd = Instance {
        rect: [80.0, 16.0, 48.0, 48.0],
        radii: [1.0, 0.0, 0.0, 0.0],
        fill: [0.85, 0.90, 0.96, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.4],
        uv: [0.0, 0.0, 0.0, 0.0],
        clip: clip_rect,
        fade,
        ..Instance::zeroed()
    };
    let mut layer_begin = Instance::begin_layer(
        [16.0, 16.0, 160.0, 96.0],
        clip_rect,
        LayerSpec { opacity: 0.75, ..LayerSpec::default() },
    );
    layer_begin.fade = fade;
    let layer_glyph = Instance {
        rect: [24.0, 68.0, 48.0, 40.0],
        fill: [0.75, 0.95, 0.45, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0, 0.0, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let glyph_insts = [glyph_gray, glyph_lcd, layer_begin, layer_glyph, Instance::end_layer()];

    let mut g_scene = Scene::new(&glyph_insts, &atlas, &images, size, clear).srgb_blend(true).lcd(true);
    g_scene.glyph_pages = std::iter::once(Cow::Borrowed(mask_page.as_slice())).collect();
    let mut g_got = vec![0u8; stride * size.1 as usize];
    paint(&g_scene, &mut Target::new(&mut g_got, size.0, size.1), 2).expect("paint fade glyphs");

    let mut g_single = vec![0u8; stride * size.1 as usize];
    paint(&g_scene, &mut Target::new(&mut g_single, size.0, size.1), 1).expect("single-thread fade glyphs");
    assert_eq!(g_got, g_single, "multi-thread vertical-fade glyphs+layers must match single-thread bit-for-bit");

    let clip = shade::Clip::of(&glyph_gray);
    let pow_lut: [f32; 256] = std::array::from_fn(|c| (c as f32 / 255.0).powf(1.4));
    for y in 16..64u32 {
        for x in 24..72u32 {
            let mut ref_px = clear_u8;
            let v = mask_page[(y as usize - 16) * side + (x as usize - 24)];
            if v != 0 {
                let cov = pow_lut[v as usize];
                let a = clip.alpha([x as f32 + 0.5, y as f32 + 0.5]);
                let c = glyph_gray.fill.map(|f| f * cov * a);
                if c[0].max(c[1]).max(c[2]).max(c[3]) * 255.0 > 0.5 {
                    blend::over_rgba(&mut ref_px, c);
                }
            }
            let at = (y as usize * size.0 as usize + x as usize) * 4;
            for ch in 0..4 {
                assert!(
                    g_got[at + ch].abs_diff(ref_px[ch]) <= 1,
                    "fade grayscale glyph ({x},{y}) ch={ch}: got={} ref={}",
                    g_got[at + ch],
                    ref_px[ch],
                );
            }
        }
    }

    // Verify LCD subpixel glyph region `(80..128, 16..64)` bit-for-bit against scalar `over_lcd`.
    for y in 16..64u32 {
        for x in 80..128u32 {
            let mut ref_px = clear_u8;
            let tx = (x as usize - 80) * 3;
            let ty = y as usize - 16;
            let c3 = [mask_page[ty * side + tx], mask_page[ty * side + tx + 1], mask_page[ty * side + tx + 2]];
            if c3 != [0; 3] {
                let sum = c3[0] as usize + c3[1] as usize + c3[2] as usize;
                let mean = lcd_mean_exact(sum, 1.4);
                if mean >= LCD_MEAN_EPSILON {
                    let a = clip.alpha([x as f32 + 0.5, y as f32 + 0.5]);
                    let f = glyph_lcd.fill.map(|v| v * a);
                    let kc = c3.map(|v| pow_lut[v as usize]);
                    blend::over_lcd(
                        &mut ref_px,
                        [f[0] * kc[0], f[1] * kc[1], f[2] * kc[2], f[3] * mean],
                        kc.map(|v| f[3] * v),
                    );
                }
            }
            let at = (y as usize * size.0 as usize + x as usize) * 4;
            assert_eq!(
                &g_got[at..at + 4],
                &ref_px,
                "fade LCD glyph ({x},{y}) diverged from scalar over_lcd",
            );
        }
    }

    // Verify depth-1 opacity-layer grayscale glyph region `(24..72, 68..108)` against scalar f16x4 + clip.
    let l_clip = shade::Clip::of(&layer_begin);
    for y in 68..108u32 {
        for x in 24..72u32 {
            let mut ref_px = clear_u8;
            let v = mask_page[(y as usize - 68) * side + (x as usize - 24)];
            if v != 0 {
                let cov = v as f32 / 255.0;
                let s = f16x4(layer_glyph.fill.map(|f| f * cov));
                let a = l_clip.alpha([x as f32 + 0.5, y as f32 + 0.5]);
                let c = s.map(|ch| ch * 0.75 * a);
                if c[0].max(c[1]).max(c[2]).max(c[3]) * 255.0 > 0.5 {
                    blend::over_rgba(&mut ref_px, c);
                }
            }
            let at = (y as usize * size.0 as usize + x as usize) * 4;
            for ch in 0..4 {
                assert!(
                    g_got[at + ch].abs_diff(ref_px[ch]) <= 1,
                    "fade layer glyph ({x},{y}) ch={ch}: got={} ref={}",
                    g_got[at + ch],
                    ref_px[ch],
                );
            }
        }
    }
}
