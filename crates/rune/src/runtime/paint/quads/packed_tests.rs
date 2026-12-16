use super::*;
use crate::render::NO_CLIP;

fn make_glyph_inst(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    u: f32,
    v: f32,
    page: u16,
    lcd: bool,
    fill: [f32; 4],
    cov: f32,
) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii: [lcd as u8 as f32, 0.0, 0.0, 0.0],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, page as f32, cov],
        uv: [u, v, 0.0, 0.0],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

#[test]
fn emit_into_uniform_fast_path_is_bit_identical_to_to_inst() {
    let fill = [0.9, 0.85, 0.8, 1.0];
    let src = vec![
        make_glyph_inst(0.0, -0.0, 8.0, 14.0, 12.0, 24.0, 0, false, fill, 1.25),
        make_glyph_inst(10.0, 20.0, 9.0, 14.0, 48.0, 96.0, 1, true, fill, 1.25),
        make_glyph_inst(22.0, 20.0, 7.0, 14.0, 120.0, 240.0, 2, false, fill, 1.25),
    ];
    let (mut insts, mut pages, mut styles, mut uvs, mut map) = (
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        StyleMap::default(),
    );
    let base_style =
        fill_bufs(&mut insts, &mut pages, &mut styles, &mut uvs, &mut map, &src, &[(0, 100)])
            .unwrap();
    assert!(styles.is_empty() && uvs.is_empty());

    let cached = CachedQuads {
        instances: &insts,
        base_style,
        extra_styles: &styles,
        extra_uvs: &uvs,
        pages: &pages,
        delta: [-0.0, 4.0],
        cull: [8.0, 14.0, 22.0, 20.0],
    };
    let clip = [0.0, 0.0, 400.0, 200.0];
    let fade = [1, 2, 3, 4];
    let mut out = Vec::new();
    let mut cycles = CyclePaint::default();
    let n = cached.emit_into(&mut out, &mut cycles, clip, fade);
    assert_eq!(n, src.len());
    assert_eq!(out.len(), src.len());
    for (idx, (&got, &q)) in out.iter().zip(&insts).enumerate() {
        let expected = cached.to_inst(q, cached.delta[0], cached.delta[1], clip, fade);
        assert_eq!(got.rect.map(f32::to_bits), expected.rect.map(f32::to_bits), "glyph {idx} rect");
        assert_eq!(got.radii.map(f32::to_bits), expected.radii.map(f32::to_bits), "glyph {idx} radii");
        assert_eq!(got.fill.map(f32::to_bits), expected.fill.map(f32::to_bits), "glyph {idx} fill");
        assert_eq!(got.border.map(f32::to_bits), expected.border.map(f32::to_bits), "glyph {idx} border");
        assert_eq!(got.params.map(f32::to_bits), expected.params.map(f32::to_bits), "glyph {idx} params");
        assert_eq!(got.uv.map(f32::to_bits), expected.uv.map(f32::to_bits), "glyph {idx} uv");
        assert_eq!(got.clip.map(f32::to_bits), expected.clip.map(f32::to_bits), "glyph {idx} clip");
        assert_eq!(got.fade, expected.fade, "glyph {idx} fade");
    }
}