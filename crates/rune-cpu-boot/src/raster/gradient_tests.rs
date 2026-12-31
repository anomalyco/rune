use super::super::super::shade::{self, Clip};
use super::super::super::{Scene, Target, blend, paint};
use rune_image::pixels::ImageAtlas;
use rune_paint::{
    Instance, KIND_GRADIENT, KIND_RADIAL, KIND_RECT, NO_CLIP, pack_fade, shader_consts as sc,
};
use rune_text::Atlas;

const CLEAR: [f32; 4] = [0.11, 0.16, 0.22, 1.0];

fn oracle_paint(instances: &[Instance], size: (u32, u32), dither: bool, srgb_blend: bool) -> Vec<u8> {
    let (w, h) = size;
    let clear_px = [
        blend::q(CLEAR[2] * 255.0),
        blend::q(CLEAR[1] * 255.0),
        blend::q(CLEAR[0] * 255.0),
        blend::q(CLEAR[3] * 255.0),
    ];
    let mut out = vec![0u8; (w * h * 4) as usize];
    for px in out.as_chunks_mut::<4>().0 {
        *px = clear_px;
    }
    for inst in instances {
        let Some(kind) = inst.kind() else { continue };
        let b = inst.pixel_bounds(w as i32, h as i32);
        if b[2] <= b[0] || b[3] <= b[1] {
            continue;
        }
        let clip = Clip::of(inst);
        for y in b[1] as u32..b[3] as u32 {
            for x in b[0] as u32..b[2] as u32 {
                let p = [x as f32 + 0.5, y as f32 + 0.5];
                let c = shade::boxes_dithered(inst, kind, p, dither, srgb_blend);
                if c == [0.0; 4] {
                    continue;
                }
                let a = clip.alpha(p);
                if a <= 0.0 {
                    continue;
                }
                let ca = c.map(|v| v * a);
                if ca[0].max(ca[1]).max(ca[2]).max(ca[3]) * 255.0 <= 0.5 {
                    continue;
                }
                let at = (y as usize * w as usize + x as usize) * 4;
                blend::over_rgba(&mut out[at..at + 4], ca);
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn linear_seg(
    rect: [f32; 4],
    radii: [f32; 4],
    c0: [f32; 4],
    c1: [f32; 4],
    t0: f32,
    t1: f32,
    uv: [f32; 4],
    clip: [f32; 4],
    fade: [u32; 4],
) -> Instance {
    Instance {
        rect,
        radii,
        fill: c0,
        border: c1,
        params: [t0, KIND_RADIAL, 0.5, t1],
        uv,
        clip,
        fade,
    }
}

/// Bit-exact parity against the per-pixel `shade::boxes_dithered` oracle across horizontal,
/// reversed-horizontal, vertical, angled, multi-stop (open-bound), hard-stop, slanted, rounded,
/// vertically faded, partially occluded, and dithered linear gradients spanning multiple tiles.
#[test]
fn linear_gradient_row_painting_matches_scalar_oracle_bit_exact() {
    let size = (150, 78); // crosses multiple 64x32 tiles with partial edge tiles
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let off = sc::RADIAL_OPEN_OFFSET;
    let clip = [6.0, 4.0, 144.0, 74.0];
    let vfade = pack_fade([14.0, 0.0, 12.0, 0.0], clip, clip);

    let red = [0.85, 0.15, 0.20, 1.0];
    let green = [0.10, 0.55, 0.30, 0.75];
    let blue = [0.12, 0.25, 0.90, 1.0];
    let clear = [0.0, 0.0, 0.0, 0.0];

    let rect = [3.25, 2.5, 141.5, 71.0];
    let dirs = [
        ("horiz_pos", [1.0 / 141.5, 0.0, 0.0, 0.0]),
        ("horiz_neg", [-1.0 / 141.5, 0.0, 0.0, 0.0]),
        ("vert_pos", [0.0, 1.0 / 71.0, 0.0, 0.0]),
        ("vert_neg", [0.0, -1.0 / 71.0, 0.0, 0.0]),
        ("angled_pos", [0.0045, 0.0062, 0.0, 0.0]),
        ("angled_neg", [-0.0051, 0.0037, 0.0, 0.0]),
        ("angled_steep", [0.0003, -0.011, 0.0, 0.0]),
        ("slanted", [0.005, 0.003, 0.0, 0.25]),
    ];

    for (label, uv) in dirs {
        // 4-segment multi-stop gradient including a hard stop and a transparent endpoint.
        let mut insts = vec![
            linear_seg(rect, [10.0, 6.0, 12.0, 0.0], red, green, 0.0, 0.33 + off, uv, clip, vfade),
            linear_seg(rect, [10.0, 6.0, 12.0, 0.0], green, blue, 0.33 + off, 0.33 + off, uv, clip, vfade),
            linear_seg(rect, [10.0, 6.0, 12.0, 0.0], blue, clear, 0.33 + off, 0.72 + off, uv, clip, vfade),
            linear_seg(rect, [10.0, 6.0, 12.0, 0.0], clear, red, 0.72 + off, 1.0, uv, clip, vfade),
        ];
        // Add a partial opaque occluder to exercise split `seg.vis` runs.
        insts.push(Instance {
            rect: [52.0, 20.0, 28.0, 24.0],
            radii: [0.0; 4],
            fill: [0.4, 0.4, 0.4, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        });

        for dither in [false, true] {
            let expected = oracle_paint(&insts, size, dither, true);
            for threads in [1, 2] {
                let mut got = vec![0u8; expected.len()];
                let scene = Scene::new(&insts, &atlas, &images, size, CLEAR)
                    .srgb_blend(true)
                    .dither(dither);
                paint(&scene, &mut Target::new(&mut got, size.0, size.1), threads)
                    .expect("CPU paints linear gradient");
                assert_eq!(got, expected, "{label} dither={dither} threads={threads}");
            }
        }
    }

    // Dithered two-stop vertical KIND_GRADIENT across multiple tiles (both opaque and translucent).
    let vgrad = [Instance {
        rect: [5.0, 5.0, 138.0, 66.0],
        radii: [8.0; 4],
        fill: [0.08, 0.12, 0.18, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_GRADIENT, 0.5, 1.0],
        uv: [0.18, 0.24, 0.30, 0.85],
        clip,
        fade: vfade,
    }];
    let expected = oracle_paint(&vgrad, size, true, true);
    let mut got = vec![0u8; expected.len()];
    let scene = Scene::new(&vgrad, &atlas, &images, size, CLEAR).srgb_blend(true).dither(true);
    let rep = paint(&scene, &mut Target::new(&mut got, size.0, size.1), 2).expect("paints vgrad");
    assert!(rep.span_px > 0);
    assert_eq!(got, expected, "dithered KIND_GRADIENT parity");
}
