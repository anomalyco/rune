//! Byte-for-byte pixel parity tests for spatial-node raster fast paths.

use rune_image::pixels::ImageAtlas;
use rune_paint::{
    Instance, KIND_GRADIENT, KIND_RECT, Kind, NO_CLIP, SpatialNode, pack_clip_radii, pack_fade,
};
use rune_text::Atlas;

use crate::{Scene, Target, bin, blend, paint, shade, spatial_node_at};

const CLEAR: [f32; 4] = [0.06, 0.08, 0.12, 1.0];

fn rect(bounds: [f32; 4], fill: [f32; 4], clip: [f32; 4], fade: [u32; 4], radii: [f32; 4]) -> Instance {
    Instance {
        rect: bounds,
        radii,
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade,
    }
}

fn gradient(bounds: [f32; 4], fill: [f32; 4], to: [f32; 4], clip: [f32; 4], fade: [u32; 4], radii: [f32; 4]) -> Instance {
    Instance {
        rect: bounds,
        radii,
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_GRADIENT, 0.0, 1.0],
        uv: to,
        clip,
        fade,
    }
}

fn node(clip: [f32; 4], offset: [f32; 2], opacity: f32, width: [f32; 4], radii: [f32; 4], parent: u16) -> SpatialNode {
    let mut fade = pack_fade(width, clip, clip);
    if radii != [0.0; 4] {
        fade[3] = pack_clip_radii(clip, radii);
    }
    SpatialNode {
        offset,
        opacity,
        meta: u32::from(parent) << 8,
        clip,
        fade,
    }
}

fn scene<'a>(instances: &'a [Instance], nodes: &'a [SpatialNode], atlas: &'a Atlas, images: &'a ImageAtlas, size: (u32, u32), dither: bool, stops: [f32; 2]) -> Scene<'a> {
    Scene::new(instances, atlas, images, size, CLEAR)
        .srgb_blend(true)
        .dither(dither)
        .fade_stops(stops)
        .spatial_nodes(nodes)
}

/// Per-pixel reference for non-glyph box primitives: evaluates the shader box function and
/// `Clip::alpha` directly at every pixel centre, bypassing solid/row-span fast paths.
fn reference_frame(instances: &[Instance], nodes: &[SpatialNode], size: (u32, u32), dither: bool, stops: [f32; 2]) -> Vec<u8> {
    let (w, h) = size;
    let c = CLEAR.map(|v| v.clamp(0.0, 1.0) * 255.0);
    let clear_px = [blend::q(c[2]), blend::q(c[1]), blend::q(c[0]), blend::q(c[3])];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for px in buf.as_chunks_mut::<4>().0 {
        *px = clear_px;
    }
    for raw in instances {
        let Some(kind) = raw.kind() else { continue };
        if !matches!(kind, Kind::Rect | Kind::Gradient) {
            continue;
        }
        let (inst, clip) = if raw.spatial_id() != 0 {
            let sid = raw.spatial_id();
            let sn = spatial_node_at(nodes, sid);
            if sn.opacity <= 0.0 || sn.opacity.is_nan() {
                continue;
            }
            let mut shifted = *raw;
            shifted.translate(sn.offset[0], sn.offset[1]);
            let clip = shade::Clip::of_spatial(nodes, sid, &shifted, stops);
            (shifted, clip)
        } else {
            (*raw, shade::Clip::of_stops(raw, stops))
        };
        for y in 0..h {
            for x in 0..w {
                let p = [x as f32 + 0.5, y as f32 + 0.5];
                let col = shade::boxes_dithered(&inst, kind, p, dither, true);
                if col == [0.0; 4] {
                    continue;
                }
                let a = clip.alpha(p);
                if a > 0.0 {
                    let off = (y as usize * w as usize + x as usize) * 4;
                    blend::over_row(&mut buf[off..off + 4], &blend::Src::new(col.map(|v| v * a)));
                }
            }
        }
    }
    buf
}

fn assert_spatial_parity(name: &str, instances: &[Instance], nodes: &[SpatialNode], size: (u32, u32), dither: bool, stops: [f32; 2]) {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let sc = scene(instances, nodes, &atlas, &images, size, dither, stops);
    let mut got = vec![0u8; (size.0 * size.1 * 4) as usize];
    paint(&sc, &mut Target::new(&mut got, size.0, size.1), 2).expect("spatial paint");
    let want = reference_frame(instances, nodes, size, dither, stops);
    assert_eq!(got, want, "{name}");
}

#[test]
fn spatial_rect_gradient_span_fast_paths_match_per_pixel_reference() {
    let size = (160, 112);
    let hard = [8.0, 8.0, 152.0, 104.0];
    let base = [SpatialNode::IDENTITY, node(hard, [3.0, -2.0], 1.0, [0.0; 4], [0.0; 4], 0)];
    // Plain opaque/translucent rects, rounded rects, bordered rects with per-side widths, and
    // linear gradients (dithered and undithered) under a folded hard spatial clip.
    let insts = vec![
        rect([20.0, 12.0, 80.0, 30.0], [0.9, 0.2, 0.15, 1.0], NO_CLIP, [0; 4], [0.0; 4]).with_spatial_id(1),
        rect([44.0, 28.0, 90.0, 44.0], [0.15, 0.7, 0.35, 0.55], NO_CLIP, [0; 4], [0.0; 4]).with_spatial_id(1),
        rect([110.0, 18.0, 34.0, 34.0], [0.1, 0.3, 0.9, 1.0], NO_CLIP, [0; 4], [10.0, 4.0, 18.0, 6.0]).with_spatial_id(1),
        {
            let mut i = rect([16.0, 56.0, 96.0, 40.0], [0.85, 0.8, 0.1, 0.8], NO_CLIP, [0; 4], [6.0; 4]);
            i.params[0] = 3.0;
            i.params[2] = 1.0;
            i.border = [0.05, 0.05, 0.9, 1.0];
            i
        }.with_spatial_id(1),
        {
            let mut i = rect([22.0, 62.0, 130.0, 52.0], [0.1, 0.1, 0.1, 1.0], NO_CLIP, [0; 4], [0.0; 4]);
            i.params[0] = 1.0;
            i.uv = [2.0, 0.0, 4.0, 2.0];
            i.border = [0.2, 0.2, 0.9, 1.0];
            i
        }.with_spatial_id(1),
        gradient([122.0, 58.0, 28.0, 44.0], [0.95, 0.1, 0.2, 0.9], [0.1, 0.4, 0.95, 0.7], NO_CLIP, [0; 4], [8.0, 0.0, 8.0, 2.0]).with_spatial_id(1),
    ];
    for dither in [true, false] {
        assert_spatial_parity("folded hard clip rect/gradient", &insts, &base, size, dither, [0.0; 2]);
    }
    // Non-folded spatial clips: faded/rounded/opacity nodes exercise the spatial mask chain.
    let nodes = vec![
        SpatialNode::IDENTITY,
        node(hard, [2.5, 1.25], 1.0, [0.0, 26.0, 0.0, 22.0], [0.0; 4], 0),
        node([12.0, 12.0, 150.0, 100.0], [-1.5, 3.5], 0.85, [28.0, 0.0, 24.0, 0.0], [14.0, 4.0, 10.0, 2.0], 0),
    ];
    let mut insts2 = insts.clone();
    let mut nested = rect([30.0, 36.0, 102.0, 54.0], [0.2, 0.9, 0.75, 0.9], NO_CLIP, [0; 4], [9.0; 4]).with_spatial_id(2);
    nested.params[0] = 2.0;
    nested.border = [0.9, 0.4, 0.1, 0.95];
    insts2.push(nested);
    insts2.push(gradient([44.0, 28.0, 86.0, 64.0], [0.9, 0.9, 0.9, 0.95], [0.1, 0.1, 0.4, 0.3], NO_CLIP, [0; 4], [12.0, 2.0, 6.0, 8.0]).with_spatial_id(2));
    for dither in [true, false] {
        assert_spatial_parity("non-folded spatial fade/round clip", &insts2, &nodes, size, dither, [0.0; 2]);
    }
}

#[test]
fn spatial_nested_clip_chain_and_local_fade_parity() {
    let size = (180, 128);
    let mut nodes = vec![
        SpatialNode::IDENTITY,
        node([6.0, 6.0, 168.0, 116.0], [2.0, -3.0], 1.0, [0.0, 18.0, 0.0, 14.0], [0.0; 4], 0),
    ];
    nodes.push(node([18.0, 12.0, 132.0, 100.0], [-4.0, 6.0], 0.9, [12.0, 0.0, 10.0, 0.0], [7.0; 4], 1));
    nodes.push(node([26.0, 20.0, 110.0, 80.0], [1.5, 2.5], 0.8, [0.0, 8.0, 0.0, 8.0], [0.0; 4], 2));
    let local_clip = [10.0, 16.0, 160.0, 112.0];
    let local_fade = pack_fade([0.0, 10.0, 0.0, 10.0], local_clip, local_clip);
    let insts = vec![
        rect([14.0, 18.0, 140.0, 92.0], [0.75, 0.25, 0.85, 0.85], local_clip, local_fade, [6.0; 4]).with_spatial_id(3),
        {
            let mut i = gradient([20.0, 24.0, 128.0, 76.0], [0.95, 0.35, 0.15, 0.9], [0.15, 0.55, 0.95, 0.6], local_clip, local_fade, [0.0; 4]);
            i.params[0] = 2.0;
            i.border = [0.7, 0.7, 0.15, 0.8];
            i
        }
        .with_spatial_id(3),
        rect([36.0, 44.0, 84.0, 44.0], [0.2, 0.9, 0.4, 0.5], local_clip, [0; 4], [11.0, 0.0, 3.0, 0.0]).with_spatial_id(2),
    ];
    for dither in [true, false] {
        assert_spatial_parity("nested spatial chain + local fade", &insts, &nodes, size, dither, [0.0; 2]);
    }
    // Odd-dimensional fractional offsets and fractional software (dx=0,dy=0,linear=false) soft rect.
    let mut soft = rect([22.0, 22.0, 114.0, 74.0], [0.4, 0.6, 0.9, 0.7], NO_CLIP, [0; 4], [5.0; 4]).with_spatial_id(1);
    soft.params[2] = 3.25;
    assert_spatial_parity("fractional offset soft rounded rect", &[soft], &nodes[..2], size, true, [0.0; 2]);
}

#[test]
fn spatial_clip_spans_and_vertical_alpha_match_clip_alpha() {
    let mut nodes = vec![
        SpatialNode::IDENTITY,
        node([7.0, 9.0, 150.0, 110.0], [1.25, -0.5], 1.0, [0.0, 20.0, 0.0, 16.0], [0.0; 4], 0),
    ];
    nodes.push(node([15.5, 13.0, 132.0, 92.0], [0.0, 0.0], 0.75, [18.0, 0.0, 22.0, 0.0], [9.0, 0.0, 5.0, 0.0], 1));
    let stops = [0.0; 2];
    let local = [5.0, 7.0, 160.0, 116.0];
    let local_fade = pack_fade([0.0, 12.0, 0.0, 0.0], local, local);
    for sid in [0u16, 1, 2] {
        for local_clip in [(NO_CLIP, [0; 4], [0.0; 4]), (local, local_fade, [8.0, 4.0, 12.0, 0.0])] {
            let mut i = rect([10.0, 12.0, 120.0, 80.0], [0.7, 0.4, 0.2, 0.9], local_clip.0, local_clip.1, local_clip.2);
            if sid != 0 {
                i = i.with_spatial_id(sid);
            }
            let clip = shade::Clip::of_spatial(&nodes, sid, &i, stops);
            for (y, _) in (0..120u32).map(|y| (y, ())) {
                let py = y as f32 + 0.5;
                let whole = bin::clip_span(&clip, py);
                let (span, row_alpha) = bin::clip_row_span(&clip, py);
                assert_eq!(row_alpha.to_bits(), clip.vertical_alpha(py).to_bits(), "sid={sid} y={y}");
                for x in 0..164u32 {
                    let p = [x as f32 + 0.5, py];
                    let a = clip.alpha(p);
                    if whole.0 <= p[0] && p[0] <= whole.1 {
                        assert_eq!(a.to_bits(), 1.0f32.to_bits(), "whole sid={sid} x={x} y={y} a={a}");
                    }
                    if span.0 <= p[0] && p[0] <= span.1 {
                        assert_eq!(a.to_bits(), row_alpha.to_bits(), "row sid={sid} x={x} y={y} a={a} row={row_alpha}");
                    }
                }
            }
        }
    }
}

#[test]
fn spatial_solid_rect_uses_span_fast_path_not_per_pixel_shading() {
    let size = (128u32, 96u32);
    let nodes = vec![
        SpatialNode::IDENTITY,
        node([4.0, 4.0, 120.0, 88.0], [1.5, -2.5], 1.0, [0.0; 4], [0.0; 4], 0),
    ];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    for fill in [[0.2, 0.7, 0.4, 1.0], [0.2, 0.7, 0.4, 0.6]] {
        let insts = vec![
            rect([12.0, 12.0, 96.0, 64.0], fill, NO_CLIP, [0; 4], [0.0; 4]).with_spatial_id(1),
        ];
        let sc = scene(&insts, &nodes, &atlas, &images, size, true, [0.0; 2]);
        let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
        let report = paint(&sc, &mut Target::new(&mut buf, size.0, size.1), 1).expect("spatial paint");
        let total = u64::from(size.0) * u64::from(size.1);
        assert!(report.span_px > total / 3, "solid interior should route through spans: {:?}", report);
        assert!(report.shaded_px < total / 20, "only edges should shade per pixel: {:?}", report);
    }
}
