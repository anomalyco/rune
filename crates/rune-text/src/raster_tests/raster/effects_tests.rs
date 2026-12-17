use crate::raster::effects::*;
use crate::{ATLAS_SIZE, TextStyle, TextSystem};

#[test]
fn blur_alpha_expands_bounds_and_preserves_mass() {
    // 4×4 solid white block in a 4×4 buffer.
    let src = vec![255u8; 16];
    let (dst, bw, bh, rad) = blur_alpha(&src, 4, 4, 2.0).expect("blur succeeds");
    assert_eq!(rad, 6);
    assert_eq!((bw, bh), (16, 16));
    assert_eq!(dst.len(), (bw * bh) as usize);

    // Centre stays bright; outer ring has non-zero falloff strictly below centre.
    let center = dst[(8 * bw + 8) as usize];
    let ring = dst[(2 * bw + 8) as usize];
    assert!(center > 100, "blurred centre should remain bright, got {center}");
    assert!(ring > 0 && ring < center, "blurred halo should taper off smoothly, got ring={ring}, center={center}");

    // Total mass is conserved within integer rounding tolerance.
    let src_sum: f64 = src.iter().map(|&v| v as f64).sum();
    let dst_sum: f64 = dst.iter().map(|&v| v as f64).sum();
    assert!((dst_sum - src_sum).abs() < src_sum * 0.05, "blur mass drifted: src={src_sum} dst={dst_sum}");
}

#[test]
fn stroked_glyph_expands_bounds_and_caches_in_atlas() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(24.0, 600.0);
    let layout = ts.layout_rich("H", &[], style, 1.0, None);

    let mut fill_quads = Vec::new();
    ts.glyphs_for_layout(&layout, 1.0, [40.0, 40.0], false, &mut fill_quads);
    assert_eq!(fill_quads.len(), 1);
    let f = fill_quads[0].rect;

    ts.set_glyph_effect(Some(GlyphEffect::Stroke { width_px: 3.0 }));
    let mut stroke_quads = Vec::new();
    let before_raster = ts.atlas.rasterized();
    ts.glyphs_for_layout(&layout, 1.0, [40.0, 40.0], false, &mut stroke_quads);
    let after_first = ts.atlas.rasterized();
    assert_eq!(stroke_quads.len(), 1);
    assert_eq!(after_first, before_raster + 1, "first stroke rasterizes once into atlas");

    // Second emission hits the atlas cache without rasterizing again.
    stroke_quads.clear();
    ts.glyphs_for_layout(&layout, 1.0, [40.0, 40.0], false, &mut stroke_quads);
    assert_eq!(ts.atlas.rasterized(), after_first, "repeated stroke must hit atlas cache");
    ts.set_glyph_effect(None);

    let s = stroke_quads[0].rect;
    assert!(s[0] < f[0], "stroke left {} should extend left of fill {}", s[0], f[0]);
    assert!(s[1] < f[1], "stroke top {} should extend above fill {}", s[1], f[1]);
    assert!(s[0] + s[2] > f[0] + f[2], "stroke right should extend past fill right");
    assert!(s[1] + s[3] > f[1] + f[3], "stroke bottom should extend past fill bottom");
    assert!(!stroke_quads[0].lcd, "stroke mask is grayscale, not LCD");

    // Atlas page contains non-zero stroke pixels at the placed UV.
    let page = ts.atlas.page_data(stroke_quads[0].atlas_page()).expect("page exists");
    let uv = stroke_quads[0].atlas_uv();
    let mut lit = 0usize;
    for row in 0..s[3] as u32 {
        let off = ((uv[1] as u32 + row) * ATLAS_SIZE + uv[0] as u32) as usize;
        lit += page[off..off + s[2] as usize].iter().filter(|&&v| v > 0).count();
    }
    assert!(lit > 40, "stroke atlas mask must contain non-zero coverage pixels (lit={lit})");
}

#[test]
fn blurred_shadow_expands_bounds_beyond_hard_shadow_and_caches() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(24.0, 600.0);
    let layout = ts.layout_rich("O", &[], style, 1.0, None);

    ts.set_glyph_effect(Some(GlyphEffect::Shadow { stroke_px: 0.0, blur_px: 0.0 }));
    let mut hard = Vec::new();
    ts.glyphs_for_layout(&layout, 1.0, [40.0, 40.0], false, &mut hard);
    assert_eq!(hard.len(), 1);

    ts.set_glyph_effect(Some(GlyphEffect::Shadow { stroke_px: 0.0, blur_px: 8.0 }));
    let before = ts.atlas.rasterized();
    let mut soft = Vec::new();
    ts.glyphs_for_layout(&layout, 1.0, [40.0, 40.0], false, &mut soft);
    let after = ts.atlas.rasterized();
    assert_eq!(soft.len(), 1);
    assert_eq!(after, before + 1);

    // Repeating at the same blur hits the atlas cache.
    soft.clear();
    ts.glyphs_for_layout(&layout, 1.0, [40.0, 40.0], false, &mut soft);
    assert_eq!(ts.atlas.rasterized(), after);
    ts.set_glyph_effect(None);

    let hr = hard[0].rect;
    let sr = soft[0].rect;
    assert!(sr[2] > hr[2] + 10.0, "blurred shadow width {} must exceed hard shadow {}", sr[2], hr[2]);
    assert!(sr[3] > hr[3] + 10.0, "blurred shadow height {} must exceed hard shadow {}", sr[3], hr[3]);
}
