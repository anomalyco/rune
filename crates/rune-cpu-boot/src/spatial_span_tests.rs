//! Byte-for-byte pixel parity tests for spatial-node raster fast paths.

use rune_image::pixels::ImageAtlas;
use rune_paint::{
    Instance, KIND_GRADIENT, KIND_RECT, Kind, LayerSpec, NO_CLIP, STOP_FADE_BIAS, SpatialNode,
    pack_clip_radii, pack_fade,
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
        if !(inst.rect[2] > 0.0 && inst.rect[3] > 0.0) {
            continue;
        }
        // Box kinds draw nothing outside their rect plus the soft/AA edge margin.
        let margin = 2.0 + inst.params[2].max(0.0);
        let x0 = ((inst.rect[0] - margin).floor().max(0.0) as u32).min(w);
        let y0 = ((inst.rect[1] - margin).floor().max(0.0) as u32).min(h);
        let x1 = ((inst.rect[0] + inst.rect[2] + margin).ceil().max(0.0) as u32).min(w);
        let y1 = ((inst.rect[1] + inst.rect[3] + margin).ceil().max(0.0) as u32).min(h);
        for y in y0..y1 {
            for x in x0..x1 {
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

fn pack_stops(a: (u32, u32), b: (u32, u32), c: (u32, u32)) -> [f32; 2] {
    [
        (a.0 | (a.1 << 8) | (b.0 << 16)) as f32,
        (b.1 | (c.0 << 8) | (c.1 << 16)) as f32,
    ]
}

#[test]
fn spatial_opacity_edges_including_layer_composite_above_one() {
    let size = (64u32, 32u32);
    for opacity in [1.25f32, 2.0, 0.0, -0.5, f32::NAN] {
        let nodes = vec![
            SpatialNode::IDENTITY,
            node([0.0, 0.0, 64.0, 32.0], [0.5, -0.25], opacity, [0.0; 4], [0.0; 4], 0),
        ];
        let insts = vec![
            rect([4.0, 4.0, 40.0, 20.0], [0.25, 0.5, 0.75, 0.8], NO_CLIP, [0; 4], [4.0; 4]).with_spatial_id(1),
        ];
        assert_spatial_parity("spatial opacity edge", &insts, &nodes, size, true, [0.0; 2]);
        assert_spatial_parity("spatial opacity edge undithered", &insts, &nodes, size, false, [0.0; 2]);
    }

    // A spatial Kind::Layer composite must not clamp spatial opacity > 1.0 via
    // composite_row_by/over_bgra8_row_by's row-opacity clamp: opacity 2.0 doubles the
    // premultiplied child colour (steps clamp per channel), rather than producing opacity 1.
    let nodes = vec![
        SpatialNode::IDENTITY,
        node([0.0, 0.0, 64.0, 32.0], [0.0, 0.0], 2.0, [0.0; 4], [0.0; 4], 0),
    ];
    let begin = Instance::begin_layer([4.0, 4.0, 48.0, 24.0], NO_CLIP, LayerSpec::default()).with_spatial_id(1);
    let child = rect([4.0, 4.0, 48.0, 24.0], [0.25, 0.5, 0.75, 1.0], NO_CLIP, [0; 4], [0.0; 4]);
    let insts = vec![begin, child, Instance::end_layer()];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let sc = scene(&insts, &nodes, &atlas, &images, size, false, [0.0; 2]);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    paint(&sc, &mut Target::new(&mut buf, size.0, size.1), 1).expect("spatial layer paint");
    let off = (16usize * size.0 as usize + 20) * 4;
    assert_eq!(
        &buf[off..off + 4],
        &[255, 255, 128, 255],
        "spatial opacity 2.0 must not clamp to 1.0 in layer composite"
    );
}

#[test]
fn spatial_four_hop_chain_with_stops_and_continuous_radii_parity() {
    let size = (160u32, 112u32);
    let stops = pack_stops((50, 10), (100, 20), (150, 30));
    let mut nodes = vec![SpatialNode::IDENTITY];
    nodes.push(node([6.0, 6.0, 150.0, 100.0], [1.5, -2.5], 1.0, [0.0, 16.0, 0.0, 16.0], [0.0; 4], 0));
    nodes.push(node(
        [14.0, 10.0, 138.0, 94.0],
        [-1.0, 2.0],
        0.95,
        [STOP_FADE_BIAS + 20.0, 0.0, 0.0, STOP_FADE_BIAS + 18.0],
        [0.0; 4],
        1,
    ));
    nodes.push(node([20.0, 16.0, 126.0, 84.0], [0.5, 0.5], 0.9, [0.0; 4], [-10.0, -4.0, -8.0, -6.0], 2));
    nodes.push(node([26.0, 20.0, 112.0, 74.0], [1.0, -1.0], 0.85, [0.0, 8.0, 0.0, 8.0], [0.0; 4], 3));
    let local_clip = [10.0, 12.0, 150.0, 100.0];
    let local_fade = pack_fade([STOP_FADE_BIAS + 18.0, 0.0, STOP_FADE_BIAS + 22.0, 0.0], local_clip, local_clip);
    let mut inst = rect(
        [16.0, 18.0, 136.0, 86.0],
        [0.8, 0.35, 0.25, 0.85],
        local_clip,
        local_fade,
        [-5.0; 4],
    )
    .with_spatial_id(4);
    inst.params[0] = 2.0;
    inst.border = [0.2, 0.9, 0.4, 0.8];
    let mut grad = gradient(
        [22.0, 24.0, 110.0, 62.0],
        [0.9, 0.5, 0.2, 0.9],
        [0.1, 0.4, 0.9, 0.6],
        local_clip,
        [0; 4],
        [-3.0, -6.0, -9.0, -2.0],
    )
    .with_spatial_id(4);
    grad.params[0] = 2.5;
    grad.border = [0.3, 0.4, 0.9, 0.7];
    let insts = [inst, grad];
    for dither in [true, false] {
        assert_spatial_parity("4-hop spatial chain + stops + continuous radii", &insts, &nodes, size, dither, stops);
    }
}

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn rnd_u32(state: &mut u64, bound: u32) -> u32 {
    ((splitmix(state) >> 32) % u64::from(bound)) as u32
}

fn rnd_f32(state: &mut u64, lo: f32, hi: f32) -> f32 {
    let u = (splitmix(state) >> 40) as f32 / 16_777_216.0;
    lo + u * (hi - lo)
}

fn random_radii(state: &mut u64, max: f32) -> [f32; 4] {
    let sign = if rnd_u32(state, 5) == 0 { -1.0 } else { 1.0 };
    std::array::from_fn(|_| if rnd_u32(state, 3) == 0 { 0.0 } else { rnd_f32(state, 1.0, max) * sign })
}

fn random_case(seed: u64, size: (u32, u32)) -> (Vec<Instance>, Vec<SpatialNode>) {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let mut st = seed;
    let mut nodes = vec![SpatialNode::IDENTITY];
    const NODES: usize = 24;
    for i in 0..NODES {
        let parent = if i > 0 && rnd_u32(&mut st, 4) != 0 {
            (rnd_u32(&mut st, i as u32) + 1) as u16
        } else {
            0
        };
        let x0 = rnd_f32(&mut st, -8.0, w * 0.5);
        let y0 = rnd_f32(&mut st, -8.0, h * 0.5);
        let x1 = rnd_f32(&mut st, x0 + 8.0, w + 8.0);
        let y1 = rnd_f32(&mut st, y0 + 8.0, h + 8.0);
        let width = match rnd_u32(&mut st, 5) {
            0 => [0.0; 4],
            1 => {
                let s = if rnd_u32(&mut st, 4) == 0 { -1.0 } else { 1.0 };
                std::array::from_fn(|_| rnd_f32(&mut st, 0.0, 26.0) * s)
            }
            2 => [0.0, rnd_f32(&mut st, 4.0, 24.0), 0.0, rnd_f32(&mut st, 4.0, 24.0)],
            3 => [rnd_f32(&mut st, 4.0, 24.0), 0.0, rnd_f32(&mut st, 4.0, 24.0), 0.0],
            _ => std::array::from_fn(|_| rnd_f32(&mut st, 0.0, 18.0)),
        };
        let radii = if rnd_u32(&mut st, 3) == 0 { random_radii(&mut st, 12.0) } else { [0.0; 4] };
        let opacity = match rnd_u32(&mut st, 10) {
            0 => 0.0,
            1 => rnd_f32(&mut st, 1.0, 1.3),
            2 => f32::NAN,
            _ => rnd_f32(&mut st, 0.25, 1.0),
        };
        let offset = [rnd_f32(&mut st, -12.0, 12.0), rnd_f32(&mut st, -12.0, 12.0)];
        nodes.push(node([x0, y0, x1, y1], offset, opacity, width, radii, parent));
    }

    let mut insts = Vec::with_capacity(500);
    for _ in 0..500 {
        let x = rnd_f32(&mut st, -10.0, w - 2.0);
        let y = rnd_f32(&mut st, -10.0, h - 2.0);
        let rw = rnd_f32(&mut st, 4.0, 46.0);
        let rh = rnd_f32(&mut st, 4.0, 38.0);
        let a = rnd_f32(&mut st, 0.15, 1.0);
        let fill = [rnd_f32(&mut st, 0.0, a), rnd_f32(&mut st, 0.0, a), rnd_f32(&mut st, 0.0, a), a];
        let ba = rnd_f32(&mut st, 0.1, 1.0);
        let border = [rnd_f32(&mut st, 0.0, ba), rnd_f32(&mut st, 0.0, ba), rnd_f32(&mut st, 0.0, ba), ba];
        let local_clip = if rnd_u32(&mut st, 2) == 0 {
            NO_CLIP
        } else {
            let cx0 = rnd_f32(&mut st, -6.0, w * 0.6);
            let cy0 = rnd_f32(&mut st, -6.0, h * 0.6);
            [cx0, cy0, rnd_f32(&mut st, cx0 + 6.0, w + 6.0), rnd_f32(&mut st, cy0 + 6.0, h + 6.0)]
        };
        let local_fade = if rnd_u32(&mut st, 3) == 0 {
            let widths = std::array::from_fn(|_| {
                if rnd_u32(&mut st, 4) == 0 { 0.0 } else { let s = if rnd_u32(&mut st, 5) == 0 { -1.0 } else { 1.0 }; rnd_f32(&mut st, 1.0, 20.0) * s }
            });
            pack_fade(widths, local_clip, local_clip)
        } else {
            [0; 4]
        };
        let radii = if rnd_u32(&mut st, 3) == 0 { random_radii(&mut st, 10.0) } else { [0.0; 4] };
        let gradient_kind = rnd_u32(&mut st, 2) == 0;
        let mut i = if gradient_kind {
            let to = [
                rnd_f32(&mut st, 0.0, 1.0),
                rnd_f32(&mut st, 0.0, 1.0),
                rnd_f32(&mut st, 0.0, 1.0),
                rnd_f32(&mut st, 0.1, 1.0),
            ];
            gradient([x, y, rw, rh], fill, to, local_clip, local_fade, radii)
        } else {
            rect([x, y, rw, rh], fill, local_clip, local_fade, radii)
        };
        if rnd_u32(&mut st, 3) == 0 {
            i.params[0] = rnd_f32(&mut st, 0.5, 3.0);
            i.border = border;
            if !gradient_kind {
                i.uv = if rnd_u32(&mut st, 3) == 0 {
                    std::array::from_fn(|_| rnd_f32(&mut st, 0.0, 2.0))
                } else {
                    [0.0; 4]
                };
            }
        }
        i.params[2] = rnd_f32(&mut st, 0.0, 2.5);
        i.params[3] = rnd_f32(&mut st, 0.2, 1.0);
        if rnd_u32(&mut st, 5) != 0 {
            let sid = 1 + rnd_u32(&mut st, NODES as u32) as u16;
            i = i.with_spatial_id(sid);
        }
        insts.push(i);
    }
    (insts, nodes)
}

#[test]
fn spatial_seeded_randomized_differential_parity() {
    let size = (64u32, 48u32);
    let (insts, nodes) = random_case(0x5eed_1234_9abc_def0, size);
    for dither in [true, false] {
        assert_spatial_parity("seeded random spatial primitives", &insts, &nodes, size, dither, [0.0; 2]);
    }
    let stops = pack_stops((40, 8), (90, 22), (150, 35));
    let (insts2, nodes2) = random_case(0x0bad_f00d_cafe_1234, size);
    for dither in [true, false] {
        assert_spatial_parity("seeded random spatial primitives with stops", &insts2, &nodes2, size, dither, stops);
    }
}

#[test]
fn non_spatial_rounded_clip_tile_splits_at_corner_band() {
    let clip_rect = [4.0, 4.0, 56.0, 56.0];
    let mut fade = [0; 4];
    fade[3] = pack_clip_radii(clip_rect, [12.0; 4]);
    let inst = rect([4.0, 4.0, 56.0, 56.0], [1.0; 4], clip_rect, fade, [0.0; 4]);
    let clip = shade::Clip::of_stops(&inst, [0.0; 2]);
    let tile = [0, 0, 64, 32];
    assert!(
        crate::raster::single_segment_summary_for_test(tile, None, &clip).is_none(),
        "rounded clip must stay out of single-segment fast path"
    );
    assert!(
        crate::raster::segment_count_for_test(tile, None, &clip) > 1,
        "tile crossing a rounded clip corner band must split into multiple segments"
    );
    let corner = bin::clip_span(&clip, 6.5);
    let middle = bin::clip_span(&clip, 24.5);
    assert!(middle.1 - middle.0 > corner.1 - corner.0);
}
