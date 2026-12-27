//! Bit-exact pixel-equivalence tests for Wave C2.3 provably invisible pixel skips:
//! - `Bins::first` opaque tile coverage on viewport-clipped right/bottom edge tiles
//! - `Kind::Shadow` cutout-hole skipping & flat exterior rows
//! - Blurred `Kind::Inset` `ShadowRow` reuse, lit-interior skip & flat exterior spans
//! - Sharp `Kind::Inset` hollow-interior skip & collapsed constant-fill span fast paths
//! - Vertical linear `Kind::Radial` row-constant span fast path
//! - `Kind::Dashed` zero-coverage ring interior/exterior skips (leaving decorations untouched)

use std::f32::consts::FRAC_PI_2;

use super::bin::Bins;
use super::blend;
use super::raster::f16x4;
use super::shade::{self, Clip};
use super::{CpuPainter, Report, Scene, Target, paint};
use rune_image::pixels::ImageAtlas;
use rune_paint::{
    Instance, KIND_BACKDROP_BLUR, KIND_DASHED, KIND_INSET, KIND_RADIAL, KIND_RECT, KIND_SHADOW,
    LayerSpec, NO_CLIP, pack_clip_radii, pack_fade,
};
use rune_text::Atlas;

const CLEAR: [f32; 4] = [0.12, 0.18, 0.24, 1.0];

fn rect_inst(rect: [f32; 4], fill: [f32; 4], radii: [f32; 4], clip: [f32; 4], fade: [u32; 4]) -> Instance {
    Instance {
        rect,
        radii,
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade,
    }
}

fn shadow_inst(rect: [f32; 4], radii: [f32; 4], fill: [f32; 4], sigma: f32, uv: [f32; 4], clip: [f32; 4], fade: [u32; 4]) -> Instance {
    Instance {
        rect,
        radii,
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_SHADOW, sigma, 1.0],
        uv,
        clip,
        fade,
    }
}

#[allow(clippy::too_many_arguments)]
fn inset_inst(
    rect: [f32; 4],
    radii: [f32; 4],
    fill: [f32; 4],
    spread: f32,
    sigma: f32,
    offset: [f32; 2],
    clip: [f32; 4],
    fade: [u32; 4],
) -> Instance {
    Instance {
        rect,
        radii,
        fill,
        border: [0.0; 4],
        params: [spread, KIND_INSET, sigma, 1.0],
        uv: [offset[0], offset[1], 0.0, 0.0],
        clip,
        fade,
    }
}

#[allow(clippy::too_many_arguments)]
fn dashed_inst(
    rect: [f32; 4],
    radii: [f32; 4],
    fill: [f32; 4],
    border: [f32; 4],
    bw: f32,
    soft: f32,
    uv: [f32; 4],
    clip: [f32; 4],
    fade: [u32; 4],
) -> Instance {
    Instance {
        rect,
        radii,
        fill,
        border,
        params: [bw, KIND_DASHED, soft, 1.0],
        uv,
        clip,
        fade,
    }
}

/// Brute-force per-pixel reference rasterizer for `TOP` box primitives: no tile-edge culling,
/// no `ShadowRow`, no hole skipping, no flat-span fill, no dashed interior skip.
fn ref_paint_top(instances: &[Instance], size: (u32, u32), clear: [f32; 4]) -> Vec<u8> {
    let (w, h) = size;
    let c = clear.map(|v| v.clamp(0.0, 1.0) * 255.0);
    let clear_px = [blend::q(c[2]), blend::q(c[1]), blend::q(c[0]), blend::q(c[3])];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for px in buf.chunks_exact_mut(4) {
        px.copy_from_slice(&clear_px);
    }
    for i in instances {
        let Some(kind) = i.kind() else { continue };
        let b = i.pixel_bounds(w as i32, h as i32);
        if b[2] <= b[0] || b[3] <= b[1] {
            continue;
        }
        let clip = Clip::of(i);
        for y in b[1] as u32..b[3] as u32 {
            let py = y as f32 + 0.5;
            for x in b[0] as u32..b[2] as u32 {
                let px = x as f32 + 0.5;
                let col = shade::boxes(i, kind, [px, py]);
                if col == [0.0; 4] {
                    continue;
                }
                let a = clip.alpha([px, py]);
                if a <= 0.0 {
                    continue;
                }
                let src = col.map(|v| v * a);
                if src[0].max(src[1]).max(src[2]).max(src[3]) * 255.0 <= 0.5 {
                    continue;
                }
                let at = ((y * w + x) * 4) as usize;
                blend::over_rgba(&mut buf[at..at + 4], src);
            }
        }
    }
    buf
}

/// Brute-force `Rgba16Float` layer reference rasterizer for `depth > 0` parity checks.
fn ref_paint_in_layer(
    inner: &[Instance],
    opacity: f32,
    layer_clip: [f32; 4],
    layer_fade: [u32; 4],
    size: (u32, u32),
    clear: [f32; 4],
) -> Vec<u8> {
    let (w, h) = size;
    let mut scratch = vec![[0.0f32; 4]; (w * h) as usize];
    for i in inner {
        let Some(kind) = i.kind() else { continue };
        let b = i.pixel_bounds(w as i32, h as i32);
        if b[2] <= b[0] || b[3] <= b[1] {
            continue;
        }
        let clip = Clip::of(i);
        for y in b[1] as u32..b[3] as u32 {
            let py = y as f32 + 0.5;
            for x in b[0] as u32..b[2] as u32 {
                let px = x as f32 + 0.5;
                let col = shade::boxes(i, kind, [px, py]);
                if col == [0.0; 4] {
                    continue;
                }
                let a = clip.alpha([px, py]);
                if a <= 0.0 {
                    continue;
                }
                let src = f16x4(col.map(|v| v * a));
                let k = 1.0 - src[3];
                let d = &mut scratch[(y * w + x) as usize];
                *d = f16x4(std::array::from_fn(|ch| src[ch] + d[ch] * k));
            }
        }
    }
    let c = clear.map(|v| v.clamp(0.0, 1.0) * 255.0);
    let clear_px = [blend::q(c[2]), blend::q(c[1]), blend::q(c[0]), blend::q(c[3])];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for px in buf.chunks_exact_mut(4) {
        px.copy_from_slice(&clear_px);
    }
    let layer_inst = Instance {
        clip: layer_clip,
        fade: layer_fade,
        ..rect_inst([0.0, 0.0, w as f32, h as f32], [0.0, 0.0, 0.0, opacity], [0.0; 4], layer_clip, layer_fade)
    };
    let lclip = Clip::of(&layer_inst);
    for y in 0..h {
        let py = y as f32 + 0.5;
        for x in 0..w {
            let s = scratch[(y * w + x) as usize];
            if s == [0.0; 4] {
                continue;
            }
            let a = lclip.alpha([x as f32 + 0.5, py]);
            let src = s.map(|v| v * opacity * a);
            if src == [0.0; 4] || src[0].max(src[1]).max(src[2]).max(src[3]) * 255.0 <= 0.5 {
                continue;
            }
            let at = ((y * w + x) * 4) as usize;
            blend::over_rgba(&mut buf[at..at + 4], src);
        }
    }
    buf
}

fn paint_cpu(instances: &[Instance], size: (u32, u32), clear: [f32; 4], threads: usize) -> (Vec<u8>, Report) {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(instances, &atlas, &images, size, clear).srgb_blend(true).dither(false);
    let mut out = vec![0u8; (size.0 * size.1 * 4) as usize];
    let report = paint(&scene, &mut Target::new(&mut out, size.0, size.1), threads).expect("CPU paints scene");
    (out, report)
}

fn assert_matches_ref(label: &str, instances: &[Instance], size: (u32, u32), clear: [f32; 4]) -> Report {
    let expected = ref_paint_top(instances, size, clear);
    let (got1, rep1) = paint_cpu(instances, size, clear, 1);
    assert_eq!(got1, expected, "{label}: 1-thread output drifted from brute-force reference");
    let (got2, _) = paint_cpu(instances, size, clear, 2);
    assert_eq!(got2, expected, "{label}: 2-thread output drifted from brute-force reference");
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(instances, &atlas, &images, size, clear).srgb_blend(true).dither(false);
    let mut painter = CpuPainter::new(2);
    let mut retained = vec![0u8; (size.0 * size.1 * 4) as usize];
    painter
        .paint(&scene, &mut Target::new(&mut retained, size.0, size.1))
        .expect("CpuPainter paints scene");
    assert_eq!(retained, expected, "{label}: CpuPainter output drifted from brute-force reference");
    rep1
}

#[test]
fn clipped_edge_tiles_cover_and_cull_exact_odd_viewports() {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    for size in [(1u32, 1u32), (30, 20), (65, 33), (101, 53), (192, 108)] {
        let (w, h) = (size.0 as f32, size.1 as f32);
        let instances = [
            rect_inst([0.0, 0.0, w, h], [0.9, 0.1, 0.1, 1.0], [0.0; 4], NO_CLIP, [0; 4]),
            rect_inst([0.0, 0.0, w, h], [0.15, 0.45, 0.85, 1.0], [0.0; 4], NO_CLIP, [0; 4]),
        ];
        let scene = Scene::new(&instances, &atlas, &images, size, CLEAR).srgb_blend(true).dither(false);
        let bins = Bins::of(&scene);
        assert!(
            bins.covered.iter().all(|&c| c),
            "all tiles including right/bottom clipped edges must be covered for {size:?}: {:?}",
            bins.covered,
        );
        assert_eq!(
            bins.culled,
            bins.tile_count(),
            "earlier fullscreen rect must be culled in every tile for {size:?}",
        );
        let rep = assert_matches_ref("fullscreen odd viewport", &instances, size, CLEAR);
        assert_eq!(rep.cleared, 0, "no tile should clear when all tiles are covered for {size:?}");
    }

    // Right-only opaque panel on (101, 53) covers only column 1 (x: 64..101), not column 0.
    let size = (101, 53);
    let right_only = [
        rect_inst([0.0, 0.0, 101.0, 53.0], [0.8, 0.2, 0.2, 1.0], [0.0; 4], NO_CLIP, [0; 4]),
        rect_inst([64.0, 0.0, 37.0, 53.0], [0.2, 0.7, 0.3, 1.0], [0.0; 4], NO_CLIP, [0; 4]),
    ];
    let bins = Bins::of(&Scene::new(&right_only, &atlas, &images, size, CLEAR).srgb_blend(true));
    assert_eq!(bins.covered, vec![true, true, true, true]);
    assert_eq!(bins.tile(1), &[1], "right-top clipped tile should cull instance 0");
    assert_eq!(bins.tile(3), &[1], "bottom-right clipped corner tile should cull instance 0");
    assert_matches_ref("right edge panel", &right_only, size, CLEAR);

    // Stopping 0.1 px short of right or bottom edge must NOT mark the clipped edge tile covered.
    for (label, r) in [
        ("short right edge", [0.0, 0.0, 100.9, 53.0]),
        ("short bottom edge", [0.0, 0.0, 101.0, 52.9]),
    ] {
        let inst = [
            rect_inst([0.0, 0.0, 101.0, 53.0], [0.9, 0.2, 0.1, 0.5], [0.0; 4], NO_CLIP, [0; 4]),
            rect_inst(r, [0.1, 0.6, 0.9, 1.0], [0.0; 4], NO_CLIP, [0; 4]),
        ];
        let bins = Bins::of(&Scene::new(&inst, &atlas, &images, size, CLEAR).srgb_blend(true));
        assert!(!bins.covered[3], "{label}: bottom-right tile must NOT be covered");
        assert_matches_ref(label, &inst, size, CLEAR);
    }

    // Rounded corner clipping bottom-right edge tile must NOT mark that tile covered.
    let rounded = [
        rect_inst([0.0, 0.0, 101.0, 53.0], [0.9, 0.3, 0.1, 0.6], [0.0; 4], NO_CLIP, [0; 4]),
        rect_inst([0.0, 0.0, 101.0, 53.0], [0.2, 0.3, 0.8, 1.0], [0.0, 0.0, 12.0, 0.0], NO_CLIP, [0; 4]),
    ];
    let bins = Bins::of(&Scene::new(&rounded, &atlas, &images, size, CLEAR).srgb_blend(true));
    assert!(!bins.covered[3], "rounded bottom-right corner tile must not be covered");
    assert!(bins.covered[0], "unaffected top-left tile remains covered");
    assert_matches_ref("rounded bottom-right tile", &rounded, size, CLEAR);
}

#[test]
fn overlapping_alpha_before_and_after_clipped_edge_opaque_tiles() {
    let size = (101, 53);
    let instances = [
        rect_inst([0.0, 0.0, 101.0, 53.0], [0.6, 0.1, 0.2, 0.6], [0.0; 4], NO_CLIP, [0; 4]),
        rect_inst([50.0, 10.0, 51.0, 43.0], [0.1, 0.4, 0.2, 0.45], [6.0; 4], NO_CLIP, [0; 4]),
        // Opaque panel covering right edge column (tiles 1 and 3).
        rect_inst([64.0, 0.0, 37.0, 53.0], [0.2, 0.25, 0.3, 1.0], [0.0; 4], NO_CLIP, [0; 4]),
        // Translucent overlay drawn AFTER the opaque panel across the tile seam.
        rect_inst([48.0, 16.0, 53.0, 37.0], [0.35, 0.2, 0.45, 0.5], [8.0; 4], NO_CLIP, [0; 4]),
    ];
    assert_matches_ref("overlapping alpha on clipped edge tiles", &instances, size, CLEAR);
}

#[test]
fn blurred_inset_shadow_spans_and_negative_spread_match_reference() {
    let size = (137, 99);
    let cases: &[(&str, Instance)] = &[
        (
            "positive spread + offset + circular radii",
            inset_inst([10.0, 8.0, 118.0, 82.0], [10.0; 4], [0.05, 0.08, 0.14, 0.75], 6.0, 4.0, [4.0, 6.0], NO_CLIP, [0; 4]),
        ),
        (
            "zero spread + continuous corners",
            inset_inst([6.25, 7.5, 122.5, 84.0], [-12.0, 8.0, -10.0, 6.0], [0.2, 0.1, 0.3, 0.85], 0.0, 3.0, [-3.0, 2.5], NO_CLIP, [0; 4]),
        ),
        (
            "negative spread -10",
            inset_inst([8.0, 8.0, 120.0, 82.0], [8.0; 4], [0.3, 0.05, 0.1, 0.9], -10.0, 5.0, [2.0, -4.0], NO_CLIP, [0; 4]),
        ),
        (
            "negative spread -24 + square corners",
            inset_inst([12.0, 10.0, 110.0, 76.0], [0.0; 4], [0.1, 0.25, 0.2, 0.7], -24.0, 6.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "huge positive spread collapsing inner box (all zero-lit exterior rows)",
            inset_inst([8.0, 6.0, 120.0, 86.0], [6.0; 4], [0.2, 0.3, 0.5, 0.8], 80.0, 4.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "large vertical offset creating flat exterior rows",
            inset_inst([8.0, 6.0, 120.0, 86.0], [0.0; 4], [0.4, 0.2, 0.1, 0.8], 4.0, 2.0, [0.0, 48.0], NO_CLIP, [0; 4]),
        ),
        (
            "minimum blurred sigma 0.3",
            inset_inst([14.5, 12.25, 108.0, 72.0], [4.0, 12.0, 0.0, 8.0], [0.5, 0.4, 0.1, 0.95], 3.0, 0.3, [1.5, -1.5], NO_CLIP, [0; 4]),
        ),
    ];
    for &(label, inst) in cases {
        let rep = assert_matches_ref(label, &[inst], size, CLEAR);
        if label.contains("collapsing inner box") || label.contains("flat exterior rows") {
            assert!(rep.span_px > 0, "{label}: flat exterior rows should emit span_px > 0");
        }
    }

    // Large blurred inset shadow skips its wide lit interior (wasted interior shader evals -> 0).
    let large = inset_inst([0.0, 0.0, 192.0, 128.0], [0.0; 4], [0.0, 0.0, 0.0, 0.8], 0.0, 2.0, [0.0, 0.0], NO_CLIP, [0; 4]);
    let rep = assert_matches_ref("large blurred inset skips lit interior", &[large], (192, 128), CLEAR);
    assert!(
        rep.shaded_px < (192 * 128) / 2,
        "lit interior must be skipped/span-filled, got shaded_px={}",
        rep.shaded_px,
    );
}

#[test]
fn sharp_inset_shadow_branch_remains_bit_exact() {
    let size = (101, 73);
    let cases = [
        inset_inst([8.0, 8.0, 84.0, 56.0], [0.0; 4], [0.1, 0.15, 0.25, 0.85], 6.0, 0.0, [3.0, 4.0], NO_CLIP, [0; 4]),
        inset_inst([10.5, 9.25, 80.0, 54.0], [10.0; 4], [0.4, 0.1, 0.2, 0.75], -4.0, 0.2, [-2.0, 3.0], NO_CLIP, [0; 4]),
        inset_inst([6.0, 6.0, 88.0, 60.0], [-10.0; 4], [0.2, 0.3, 0.1, 0.9], 2.0, 0.29, [1.0, -2.0], NO_CLIP, [0; 4]),
    ];
    assert_matches_ref("sharp inset branch untouched", &cases, size, CLEAR);
}

#[test]
fn outer_shadow_cutout_hole_skip_and_flat_exterior_rows_match_reference() {
    let size = (151, 113);
    let cases: &[(&str, Instance)] = &[
        (
            "square hole",
            shadow_inst([16.0, 16.0, 118.0, 80.0], [8.0; 4], [0.05, 0.05, 0.1, 0.75], 4.0, [14.0, 12.0, 90.0, 56.0], NO_CLIP, [0; 4]),
        ),
        (
            "circular rounded hole + fractional offset",
            shadow_inst([14.25, 15.5, 120.0, 82.0], [10.0, 10.0, 10.0, 12.0], [0.2, 0.1, 0.05, 0.8], 5.0, [18.5, 16.25, 82.0, 48.0], NO_CLIP, [0; 4]),
        ),
        (
            "continuous negative-radius hole",
            shadow_inst([16.0, 16.0, 118.0, 80.0], [6.0, 6.0, 6.0, -10.0], [0.1, 0.2, 0.3, 0.85], 3.5, [20.0, 18.0, 78.0, 44.0], NO_CLIP, [0; 4]),
        ),
        (
            "degenerate zero-height hole falls back safely",
            shadow_inst([16.0, 16.0, 118.0, 80.0], [8.0; 4], [0.15, 0.15, 0.2, 0.7], 4.0, [12.0, 12.0, 60.0, 0.0], NO_CLIP, [0; 4]),
        ),
    ];
    for &(label, inst) in cases {
        assert_matches_ref(label, &[inst], size, CLEAR);
    }

    // Large holed shadow: exterior rows above/below hole emit flat spans and hole interior is skipped.
    let holed = shadow_inst(
        [10.0, 10.0, 172.0, 108.0],
        [0.0; 4],
        [0.0, 0.0, 0.0, 0.75],
        3.0,
        [24.0, 24.0, 124.0, 60.0],
        NO_CLIP,
        [0; 4],
    );
    let rep = assert_matches_ref("large holed shadow", &[holed], (192, 128), CLEAR);
    assert!(rep.span_px > 0, "exterior rows above/below hole must still use flat spans");
    let hole_area = 124u64 * 60;
    assert!(
        rep.shaded_px < 192 * 128 - hole_area,
        "hole interior pixels must be skipped, got shaded_px={}",
        rep.shaded_px,
    );
}

#[test]
fn dashed_borders_skip_zero_ring_and_decorations_untouched() {
    let size = (139, 97);
    let fill = [0.85, 0.25, 0.2, 0.95];
    let border = [0.2, 0.55, 0.9, 0.95];
    let cases: &[(&str, Instance)] = &[
        (
            "zero border width",
            dashed_inst([10.0, 10.0, 118.0, 76.0], [8.0; 4], fill, border, 0.0, 0.5, [8.0, 4.0, 0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "square dashed border",
            dashed_inst([8.0, 8.0, 122.0, 80.0], [0.0; 4], fill, border, 3.0, 0.5, [8.0, 5.0, 2.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "rounded + asymmetric continuous dashed border",
            dashed_inst([9.5, 7.25, 120.0, 82.0], [14.0, -10.0, 12.0, -8.0], fill, border, 5.0, 1.0, [10.0, 6.0, 3.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "dotted text decoration (uv[3] == 1.0)",
            dashed_inst([12.0, 20.0, 110.0, 12.0], [0.0; 4], fill, [0.0; 4], 2.0, 0.5, [6.0, 2.0, 1.0, 1.0], NO_CLIP, [0; 4]),
        ),
        (
            "dashed text decoration (uv[3] == 2.0)",
            dashed_inst([12.0, 44.0, 110.0, 12.0], [0.0; 4], fill, [0.0; 4], 2.0, 0.5, [10.0, 6.0, 1.5, 2.0], NO_CLIP, [0; 4]),
        ),
        (
            "wavy text decoration (uv[3] == 3.0)",
            dashed_inst([12.0, 66.0, 110.0, 16.0], [0.0; 4], fill, [0.0; 4], 1.5, 0.5, [12.0, 3.0, 0.5, 3.0], NO_CLIP, [0; 4]),
        ),
    ];
    for &(label, inst) in cases {
        let rep = assert_matches_ref(label, &[inst], size, CLEAR);
        if label == "zero border width" {
            assert_eq!(rep.shaded_px, 0, "zero-width dashed border must shade 0 pixels");
        }
        if label.contains("text decoration") {
            assert!(rep.shaded_px > 0, "{label}: decoration branch must still shade pixels");
        }
    }

    // Hollow dashed border skips its large interior before calling `ring_arc`.
    let hollow = dashed_inst([4.0, 4.0, 184.0, 120.0], [10.0; 4], fill, border, 3.0, 0.5, [10.0, 6.0, 0.0, 0.0], NO_CLIP, [0; 4]);
    let rep = assert_matches_ref("hollow dashed border skips interior", &[hollow], (192, 128), CLEAR);
    assert!(
        rep.shaded_px < (192 * 128) / 4,
        "hollow dashed border interior must be skipped, got shaded_px={}",
        rep.shaded_px,
    );
}

#[test]
fn nested_clips_and_fades_match_reference() {
    let size = (115, 79);
    let rclip = [14.0, 10.0, 104.0, 72.0];
    let rfade = [0, 0, 0, pack_clip_radii(rclip, [14.0, -10.0, 12.0, 8.0])];
    let sclip = [6.0, 6.0, 109.0, 75.0];
    let sfade = pack_fade([10.0, 8.0, 12.0, 8.0], sclip, sclip);
    let instances = [
        rect_inst([0.0, 0.0, 115.0, 79.0], [0.18, 0.22, 0.28, 1.0], [0.0; 4], NO_CLIP, [0; 4]),
        shadow_inst([12.0, 10.0, 92.0, 58.0], [8.0; 4], [0.05, 0.05, 0.08, 0.8], 4.0, [14.0, 12.0, 64.0, 34.0], rclip, rfade),
        inset_inst([10.0, 8.0, 96.0, 64.0], [10.0; 4], [0.1, 0.2, 0.4, 0.8], -4.0, 3.5, [3.0, -2.0], sclip, sfade),
        dashed_inst([16.0, 12.0, 84.0, 56.0], [8.0; 4], [0.9, 0.3, 0.2, 0.9], [0.2, 0.8, 0.4, 0.9], 3.0, 0.5, [8.0, 4.0, 1.0, 0.0], rclip, rfade),
    ];
    assert_matches_ref("nested rounded & faded clips", &instances, size, CLEAR);

    // Nested Show::Flat scissor layer clipping an opaque rect at a viewport edge must stay exact.
    let flat_layer_scene = [
        rect_inst([0.0, 0.0, 115.0, 79.0], [0.7, 0.2, 0.2, 1.0], [0.0; 4], NO_CLIP, [0; 4]),
        Instance::begin_layer([0.0, 0.0, 115.0, 79.0], [64.0, 32.0, 115.0, 79.0], LayerSpec::default()),
        rect_inst([0.0, 0.0, 115.0, 79.0], [0.1, 0.6, 0.3, 1.0], [0.0; 4], NO_CLIP, [0; 4]),
        Instance::end_layer(),
    ];
    let direct_scissor = [
        rect_inst([0.0, 0.0, 115.0, 79.0], [0.7, 0.2, 0.2, 1.0], [0.0; 4], NO_CLIP, [0; 4]),
        rect_inst([64.0, 32.0, 51.0, 47.0], [0.1, 0.6, 0.3, 1.0], [0.0; 4], NO_CLIP, [0; 4]),
    ];
    let (got, _) = paint_cpu(&flat_layer_scene, size, CLEAR, 2);
    let expected = ref_paint_top(&direct_scissor, size, CLEAR);
    assert_eq!(got, expected, "flat scissor layer over bottom-right edge tile must match direct scissor");
}

#[test]
fn isolated_opacity_layer_and_quarter_turn_transforms_preserve_exact_pixels() {
    // 1. Isolated opacity layer (depth > 0, Rgba16Float): blurred inset shadow's `SHADOW_INSIDE`
    //    must blend exact f16 values rather than skipping as if depth == 0.
    let size = (109, 77);
    let opacity = 0.65;
    let inner = [
        shadow_inst([12.0, 10.0, 84.0, 56.0], [8.0; 4], [0.08, 0.08, 0.12, 0.85], 3.5, [12.0, 10.0, 60.0, 36.0], NO_CLIP, [0; 4]),
        inset_inst([8.0, 8.0, 92.0, 60.0], [8.0; 4], [0.3, 0.15, 0.45, 0.9], 2.0, 3.0, [2.0, 3.0], NO_CLIP, [0; 4]),
        dashed_inst([10.0, 10.0, 88.0, 56.0], [6.0; 4], [0.9, 0.5, 0.1, 0.9], [0.1, 0.7, 0.9, 0.9], 3.0, 0.5, [8.0, 4.0, 0.0, 0.0], NO_CLIP, [0; 4]),
    ];
    let mut layered = vec![Instance::begin_layer(
        [0.0, 0.0, size.0 as f32, size.1 as f32],
        NO_CLIP,
        LayerSpec { opacity, ..LayerSpec::default() },
    )];
    layered.extend_from_slice(&inner);
    layered.push(Instance::end_layer());
    let expected = ref_paint_in_layer(&inner, opacity, NO_CLIP, [0; 4], size, CLEAR);
    let (got, _) = paint_cpu(&layered, size, CLEAR, 2);
    assert_eq!(got, expected, "isolated opacity layer (depth > 0) must match f16 reference bit-for-bit");

    // 2. Quarter-turned layer (90° transform) overlapping clipped right/bottom edge tiles on (101, 53).
    //    An opaque box inside a turned layer must NOT mark window tiles covered.
    let tsize = (101, 53);
    let red = [0.9, 0.15, 0.15, 1.0];
    let green = [0.15, 0.8, 0.25, 1.0];
    let pivot = [76.0, 36.0];
    let turned_scene = [
        rect_inst([0.0, 0.0, 101.0, 53.0], [0.1, 0.1, 0.3, 0.8], [0.0; 4], NO_CLIP, [0; 4]),
        Instance::begin_layer([60.0, 28.0, 32.0, 16.0], NO_CLIP, LayerSpec::default()).turned(FRAC_PI_2, pivot),
        rect_inst([60.0, 28.0, 16.0, 16.0], red, [0.0; 4], NO_CLIP, [0; 4]),
        rect_inst([76.0, 28.0, 16.0, 16.0], green, [0.0; 4], NO_CLIP, [0; 4]),
        Instance::end_layer(),
    ];
    let direct_turned = [
        rect_inst([0.0, 0.0, 101.0, 53.0], [0.1, 0.1, 0.3, 0.8], [0.0; 4], NO_CLIP, [0; 4]),
        rect_inst([68.0, 20.0, 16.0, 16.0], red, [0.0; 4], NO_CLIP, [0; 4]),
        rect_inst([68.0, 36.0, 16.0, 16.0], green, [0.0; 4], NO_CLIP, [0; 4]),
    ];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let bins = Bins::of(&Scene::new(&turned_scene, &atlas, &images, tsize, CLEAR).srgb_blend(true));
    assert!(
        bins.covered.iter().all(|&c| !c),
        "opaque boxes inside a turned layer must not mark window tiles covered",
    );
    let (got_turned, _) = paint_cpu(&turned_scene, tsize, CLEAR, 2);
    let expected_turned = ref_paint_top(&direct_turned, tsize, CLEAR);
    assert_eq!(got_turned, expected_turned, "90-degree turned layer on clipped edge tile must match direct pixels");
}

#[test]
fn backdrop_blur_reads_prevent_edge_tile_culling() {
    let size = (101, 53);
    let mut instances = Vec::new();
    // High-contrast vertical stripes before the blur.
    for x in (0..size.0).step_by(8) {
        let fill = if (x / 8) % 2 == 0 { [0.9, 0.1, 0.1, 1.0] } else { [0.1, 0.85, 0.2, 1.0] };
        instances.push(rect_inst([x as f32, 0.0, 8.0, size.1 as f32], fill, [0.0; 4], NO_CLIP, [0; 4]));
    }
    // Backdrop blur confined to the bottom-right clipped edge tile (tile 3: x 64..101, y 32..53).
    instances.push(Instance {
        rect: [72.0, 38.0, 24.0, 12.0],
        radii: [3.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [2.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    });
    // Opaque rect AFTER the blur covering the entire bottom row (tiles 2 and 3) except leaving the
    // blur visible only via its region dependency: tile 3 is `quiet` and MUST NOT be culled!
    instances.push(rect_inst([0.0, 32.0, 101.0, 21.0], [0.2, 0.2, 0.8, 1.0], [0.0; 4], NO_CLIP, [0; 4]));

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(&instances, &atlas, &images, size, CLEAR).srgb_blend(true).dither(false);
    let bins = Bins::of(&scene);
    assert!(bins.quiet[3], "blur-read bottom-right edge tile must be marked quiet");
    assert!(
        !bins.covered[3],
        "post-blur opaque rect must NOT cull pre-blur instances on a quiet blur-read edge tile",
    );
    // Tile 2 (x: 0..64, y: 32..53) is outside the blur's sampled region (x >= 72 - 6 = 66) so it
    // CAN still be covered by the bottom-edge opaque rect!
    if !bins.quiet[2] {
        assert!(bins.covered[2], "non-quiet bottom clipped edge tile should still be covered");
    }

    // Verify blur reads the stripes BEFORE it when the post-blur rect does not overwrite the blur.
    let mut blur_visible = instances[..instances.len() - 1].to_vec();
    // Add an opaque cover only on the left bottom tile (0..64, 32..53), leaving tile 3 showing blur.
    blur_visible.push(rect_inst([0.0, 32.0, 64.0, 21.0], [0.2, 0.2, 0.8, 1.0], [0.0; 4], NO_CLIP, [0; 4]));
    let (px1, _) = paint_cpu(&blur_visible, size, CLEAR, 1);
    let (px2, _) = paint_cpu(&blur_visible, size, CLEAR, 2);
    assert_eq!(px1, px2, "1-thread and 2-thread backdrop blur on odd viewport must match bit-for-bit");
    // Sample at the green/red stripe boundary (x=80) inside the blur rect [72..96]: with sigma=2,
    // x=84 sits 4 px (2σ) deep inside the 8 px red stripe [80..88], whereas x=80 mixes both stripes.
    let sample = ((44 * size.0 + 80) * 4) as usize;
    let bgra = &px1[sample..sample + 4];
    // Blurred mix of red ([0.9, 0.1, 0.1]) and green ([0.1, 0.85, 0.2]) stripes has both R and G > 50.
    assert!(
        bgra[1] > 50 && bgra[2] > 50,
        "backdrop blur on bottom-right clipped edge tile must read pre-blur stripes, got BGRA={bgra:?}",
    );
}

#[test]
fn asymmetric_continuous_corner_midline_pixel_equivalence() {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    // 65x65 rect at (0, 0) in a 65x33 viewport with top-right continuous radius -32.5 and
    // bottom-right 0: at pixel (64.5, 32.5) `y == mid_y`, where `sd_rounded` selects the upper
    // continuous corner (~0.735 coverage), so `Solid::span` must NOT mark tile 3 opaque.
    let size = (65, 33);
    let bg = rect_inst([0.0, 0.0, 65.0, 65.0], [0.9, 0.15, 0.1, 0.6], [0.0; 4], NO_CLIP, [0; 4]);
    let fg = rect_inst([0.0, 0.0, 65.0, 65.0], [0.1, 0.45, 0.9, 1.0], [0.0, -32.5, 0.0, 0.0], NO_CLIP, [0; 4]);
    let instances = [bg, fg];
    let scene = Scene::new(&instances, &atlas, &images, size, CLEAR).srgb_blend(true).dither(false);
    let bins = Bins::of(&scene);
    assert!(
        !bins.covered[3],
        "asymmetric continuous top-right corner must NOT mark clipped bottom-right tile (64, 32) covered",
    );
    assert_matches_ref("65x65 asymmetric continuous top-right (-32.5, 0) in 65x33", &instances, size, CLEAR);

    for (label, radii) in [
        ("top-left -32.5", [-32.5, 0.0, 0.0, 0.0]),
        ("bottom-right -32.5", [0.0, 0.0, -32.5, 0.0]),
        ("bottom-left -32.5", [0.0, 0.0, 0.0, -32.5]),
        ("mixed asymmetric continuous", [-32.5, -10.0, 0.0, -20.0]),
    ] {
        let inst = [
            bg,
            rect_inst([0.0, 0.0, 65.0, 65.0], [0.1, 0.45, 0.9, 1.0], radii, NO_CLIP, [0; 4]),
        ];
        assert_matches_ref(label, &inst, (65, 65), CLEAR);
    }
}

#[test]
fn continuous_corner_shadow_hole_exterior_bound_pixel_equivalence() {
    // 300x300 cutout hole at (10.3, 20.01) with continuous radius -80: polynomial overshoot near
    // `u = ±1` yields reference hole factor ~0.888 at (132.5, 19.5), outside `hy0 - 0.5`.
    // The padded exterior bound must route row y=19 through the exact hole shader.
    let size = (324, 340);
    let inst = shadow_inst(
        [0.0, 0.0, 324.0, 340.0],
        [12.0, 12.0, 12.0, -80.0],
        [0.8, 0.2, 0.1, 0.95],
        10.0,
        [10.3, 20.01, 300.0, 300.0],
        NO_CLIP,
        [0; 4],
    );
    assert_matches_ref("300x300 continuous -80 shadow hole at (10.3, 20.01)", &[inst], size, CLEAR);
}

#[allow(clippy::too_many_arguments)]
fn radial_inst(
    rect: [f32; 4],
    radii: [f32; 4],
    fill: [f32; 4],
    border: [f32; 4],
    t_bounds: [f32; 2],
    uv: [f32; 4],
    clip: [f32; 4],
    fade: [u32; 4],
) -> Instance {
    Instance {
        rect,
        radii,
        fill,
        border,
        params: [t_bounds[0], KIND_RADIAL, 0.0, t_bounds[1]],
        uv,
        clip,
        fade,
    }
}

#[test]
fn sharp_inset_shadow_hole_skip_and_collapsed_fill_match_reference() {
    let size = (137, 99);
    let rclip = [14.0, 10.0, 122.0, 88.0];
    let rfade = [0, 0, 0, pack_clip_radii(rclip, [14.0, -10.0, 12.0, 8.0])];
    let sclip = [8.0, 6.0, 129.0, 93.0];
    let sfade = pack_fade([10.0, 8.0, 12.0, 8.0], sclip, sclip);
    let cases: &[(&str, Instance)] = &[
        (
            "ring_in spread 0.5 rounded",
            inset_inst([8.0, 6.0, 120.0, 86.0], [8.0; 4], [0.1, 0.12, 0.16, 0.85], 0.5, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "ring_in spread 0.5 square",
            inset_inst([8.0, 6.0, 120.0, 86.0], [0.0; 4], [0.2, 0.1, 0.25, 0.8], 0.5, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "asymmetric continuous + circular + offset",
            inset_inst([10.5, 9.25, 116.0, 80.0], [-14.0, 8.0, -10.0, 0.0], [0.3, 0.15, 0.1, 0.9], 2.0, 0.2, [6.0, -4.0], NO_CLIP, [0; 4]),
        ),
        (
            "tiny sub-pixel radii",
            inset_inst([12.0, 10.0, 112.0, 78.0], [0.25; 4], [0.15, 0.25, 0.35, 0.75], 0.5, 0.0, [1.0, 1.0], NO_CLIP, [0; 4]),
        ),
        (
            "non-dyadic fractional square origin",
            inset_inst([10.3, 20.01, 100.0, 60.0], [0.0; 4], [0.5; 4], 0.5, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "negative spread square and rounded",
            inset_inst([10.0, 10.0, 114.0, 76.0], [0.0, 10.0, 0.0, 10.0], [0.4, 0.2, 0.1, 0.8], -4.0, 0.0, [2.0, -3.0], NO_CLIP, [0; 4]),
        ),
        (
            "collapsed spread >= half rounded",
            inset_inst([8.0, 6.0, 120.0, 86.0], [8.0; 4], [0.2, 0.3, 0.5, 0.8], 80.0, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "collapsed spread 1e4 square",
            inset_inst([8.0, 6.0, 120.0, 86.0], [0.0; 4], [0.15, 0.4, 0.2, 0.9], 1.0e4, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "collapsed non-dyadic square fallback",
            inset_inst([10.3, 20.01, 100.0, 60.0], [0.0; 4], [0.5; 4], 80.0, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "collapsed half with oversized circular radii",
            inset_inst([40.0, 24.0, 40.0, 40.0], [100.0; 4], [0.6, 0.2, 0.3, 0.9], 20.0, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "collapsed half with oversized continuous radii",
            inset_inst([40.0, 24.0, 40.0, 40.0], [-100.0; 4], [0.2, 0.6, 0.3, 0.9], 20.0, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "rounded clip",
            inset_inst([6.0, 6.0, 124.0, 86.0], [10.0; 4], [0.1, 0.2, 0.4, 0.85], 4.0, 0.0, [3.0, 2.0], rclip, rfade),
        ),
        (
            "soft fade clip",
            inset_inst([6.0, 6.0, 124.0, 86.0], [8.0; 4], [0.3, 0.2, 0.1, 0.85], 80.0, 0.0, [0.0, 0.0], sclip, sfade),
        ),
        (
            "zero fill",
            inset_inst([8.0, 8.0, 120.0, 80.0], [8.0; 4], [0.0; 4], 0.5, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "negative infinity sigma stays sharp",
            inset_inst([8.0, 8.0, 120.0, 80.0], [8.0; 4], [0.25, 0.15, 0.45, 0.8], 1.5, f32::NEG_INFINITY, [0.0, 0.0], NO_CLIP, [0; 4]),
        ),
    ];
    for &(label, inst) in cases {
        assert_matches_ref(label, &[inst], size, CLEAR);
    }

    // Odd partial-tile viewport with asymmetric continuous corners across midline.
    let mid = inset_inst([0.0, 0.0, 65.0, 65.0], [-32.5, 0.0, 0.0, 0.0], [0.2, 0.5, 0.8, 0.9], 0.5, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]);
    assert_matches_ref("sharp inset odd viewport midline", &[mid], (65, 33), CLEAR);

    // Isolated opacity layer (depth > 0), including non-dyadic fractional square fallback.
    let inner = [
        inset_inst([8.0, 8.0, 92.0, 60.0], [8.0; 4], [0.3, 0.15, 0.45, 0.9], 0.5, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        inset_inst([10.3, 20.01, 80.0, 40.0], [0.0; 4], [0.5; 4], 0.5, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]),
        inset_inst([12.0, 12.0, 80.0, 50.0], [6.0; 4], [0.1, 0.3, 0.5, 0.7], 60.0, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]),
    ];
    let lsize = (109, 77);
    let mut layered = vec![Instance::begin_layer(
        [0.0, 0.0, lsize.0 as f32, lsize.1 as f32],
        NO_CLIP,
        LayerSpec { opacity: 0.65, ..LayerSpec::default() },
    )];
    layered.extend_from_slice(&inner);
    layered.push(Instance::end_layer());
    let (got, _) = paint_cpu(&layered, lsize, CLEAR, 2);
    assert_eq!(got, ref_paint_in_layer(&inner, 0.65, NO_CLIP, [0; 4], lsize, CLEAR));

    // Large hollow ring_in skips its interior; collapsed box takes the span fast path.
    let hollow = inset_inst([4.0, 4.0, 184.0, 120.0], [8.0; 4], [0.1, 0.1, 0.15, 0.8], 0.5, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]);
    let rep_hollow = assert_matches_ref("large sharp inset skips hollow interior", &[hollow], (192, 128), CLEAR);
    assert!(
        rep_hollow.shaded_px < (192 * 128) / 4,
        "hollow sharp inset interior must be skipped, got shaded_px={}",
        rep_hollow.shaded_px,
    );
    let collapsed = inset_inst([4.0, 4.0, 184.0, 120.0], [8.0; 4], [0.2, 0.3, 0.5, 0.8], 1.0e4, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]);
    let rep_collapsed = assert_matches_ref("collapsed sharp inset uses span path", &[collapsed], (192, 128), CLEAR);
    assert!(
        rep_collapsed.span_px > (192 * 128) / 2,
        "collapsed sharp inset must span-fill its interior, got span_px={}",
        rep_collapsed.span_px,
    );
}

#[test]
fn sharp_inset_overflowing_rounded_geometry_matches_reference() {
    let r = 2.0_f32.powi(66);
    let fill = [0.8, 0.2, 0.3, 1.0];
    let collapsed = inset_inst([-r, -r / 2.0, 4.0 * r, 2.0 * r], [r; 4], fill, r, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]);
    assert_eq!(shade::boxes(&collapsed, rune_paint::Kind::Inset, [0.5, 0.5]), [0.0; 4]);
    let rep_collapsed = assert_matches_ref("sharp inset overflow collapsed at (0.5, 0.5)", &[collapsed], (1, 1), CLEAR);
    assert_eq!(rep_collapsed.span_px, 0);

    let hollow = inset_inst([-r, -r / 2.0, 4.0 * r, 2.0 * r], [r; 4], fill, r * 0.25, 0.0, [0.0, 0.0], NO_CLIP, [0; 4]);
    let rep_hollow = assert_matches_ref("sharp inset overflow hollow at (0.5, 0.5)", &[hollow], (4, 4), CLEAR);
    assert_eq!(rep_hollow.span_px, 0);
}

#[test]
fn vertical_radial_linear_gradient_row_span_matches_reference() {
    let size = (139, 97);
    let rclip = [16.0, 12.0, 124.0, 86.0];
    let rfade = [0, 0, 0, pack_clip_radii(rclip, [14.0, -10.0, 12.0, 8.0])];
    let sclip = [8.0, 6.0, 131.0, 91.0];
    let sfade = pack_fade([0.0, 14.0, 0.0, 14.0], sclip, sclip);
    let fill = [0.15, 0.25, 0.55, 0.9];
    let border = [0.85, 0.55, 0.15, 0.9];
    let cases: &[(&str, Instance)] = &[
        (
            "vertical square",
            radial_inst([8.0, 8.0, 122.0, 80.0], [0.0; 4], fill, border, [0.0, 1.0], [0.0, 1.0 / 80.0, 0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "vertical reversed rounded",
            radial_inst([8.0, 8.0, 122.0, 80.0], [12.0, 4.0, 16.0, 0.0], fill, border, [0.0, 1.0], [0.0, -1.0 / 80.0, 0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "vertical open stops",
            radial_inst([8.0, 8.0, 122.0, 80.0], [8.0; 4], fill, border, [2.25, 2.75], [0.0, 1.0 / 80.0, 0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "vertical rounded clip",
            radial_inst([6.0, 6.0, 126.0, 84.0], [10.0; 4], fill, border, [0.0, 1.0], [0.0, 1.0 / 84.0, 0.0, 0.0], rclip, rfade),
        ),
        (
            "vertical soft fade clip",
            radial_inst([6.0, 6.0, 126.0, 84.0], [6.0; 4], fill, border, [0.0, 1.0], [0.0, 1.0 / 84.0, 0.0, 0.0], sclip, sfade),
        ),
        (
            "vertical slanted stays exact",
            radial_inst([12.0, 8.0, 114.0, 80.0], [6.0; 4], fill, border, [0.0, 1.0], [0.0, 1.0 / 80.0, 0.0, -0.25], NO_CLIP, [0; 4]),
        ),
        (
            "vertical zero stops",
            radial_inst([8.0, 8.0, 122.0, 80.0], [0.0; 4], [0.0; 4], [0.0; 4], [0.0, 1.0], [0.0, 1.0 / 80.0, 0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "angled linear unchanged",
            radial_inst([8.0, 8.0, 122.0, 80.0], [8.0; 4], fill, border, [0.0, 1.0], [1.0 / 122.0, 1.0 / 80.0, 0.0, 0.0], NO_CLIP, [0; 4]),
        ),
        (
            "true radial unchanged",
            radial_inst([8.0, 8.0, 122.0, 80.0], [8.0; 4], fill, border, [0.0, 1.0], [60.0, 40.0, 50.0, 35.0], NO_CLIP, [0; 4]),
        ),
    ];
    for &(label, inst) in cases {
        assert_matches_ref(label, &[inst], size, CLEAR);
    }

    // Isolated opacity layer (depth > 0).
    let inner = [radial_inst([8.0, 8.0, 92.0, 60.0], [8.0; 4], fill, border, [0.0, 1.0], [0.0, 1.0 / 60.0, 0.0, 0.0], NO_CLIP, [0; 4])];
    let lsize = (109, 77);
    let mut layered = vec![Instance::begin_layer(
        [0.0, 0.0, lsize.0 as f32, lsize.1 as f32],
        NO_CLIP,
        LayerSpec { opacity: 0.7, ..LayerSpec::default() },
    )];
    layered.extend_from_slice(&inner);
    layered.push(Instance::end_layer());
    let (got, _) = paint_cpu(&layered, lsize, CLEAR, 2);
    assert_eq!(got, ref_paint_in_layer(&inner, 0.7, NO_CLIP, [0; 4], lsize, CLEAR));

    // Large vertical linear KIND_RADIAL emits row spans instead of per-pixel shading.
    let big = radial_inst([4.0, 4.0, 184.0, 120.0], [8.0; 4], fill, border, [0.0, 1.0], [0.0, 1.0 / 120.0, 0.0, 0.0], NO_CLIP, [0; 4]);
    let rep = assert_matches_ref("large vertical radial uses row spans", &[big], (192, 128), CLEAR);
    assert!(
        rep.span_px > (192 * 128) / 2,
        "vertical KIND_RADIAL interior must use put_span, got span_px={}",
        rep.span_px,
    );

    // Dithering stays active when enabled (does not take the flat row-span path).
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let dsize = (64, 64);
    let drad = [radial_inst([0.0, 0.0, 64.0, 64.0], [0.0; 4], [0.10, 0.20, 0.30, 0.80], [0.20, 0.30, 0.40, 0.90], [0.0, 1.0], [0.0, 1.0 / 64.0, 0.0, 0.0], NO_CLIP, [0; 4])];
    let mut off = vec![0u8; (dsize.0 * dsize.1 * 4) as usize];
    let mut on = vec![0u8; (dsize.0 * dsize.1 * 4) as usize];
    let sc_off = Scene::new(&drad, &atlas, &images, dsize, [0.0; 4]).srgb_blend(true).dither(false);
    let sc_on = Scene::new(&drad, &atlas, &images, dsize, [0.0; 4]).srgb_blend(true).dither(true);
    paint(&sc_off, &mut Target::new(&mut off, dsize.0, dsize.1), 1).expect("CPU paints undithered");
    paint(&sc_on, &mut Target::new(&mut on, dsize.0, dsize.1), 1).expect("CPU paints dithered");
    assert_ne!(off, on, "vertical KIND_RADIAL must still dither when Scene::dither(true)");
}
