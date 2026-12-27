//! Deterministic CPU-boot dithering tests (Part A of #7417).

use std::collections::BTreeSet;

use super::blend;
use super::scroll;
use super::shade::{self, Clip};
use super::{CpuPainter, Report, Scene, Target, paint};
use rune_image::pixels::ImageAtlas;
use rune_paint::{
    Instance, KIND_DASHED, KIND_GRADIENT, KIND_INSET, KIND_RADIAL, KIND_RECT, KIND_SHADOW,
    LayerSpec, NO_CLIP, pack_fade,
};
use rune_text::Atlas;

const DARK_CLEAR: [f32; 4] = [0.04, 0.05, 0.07, 1.0];

fn make_inst(kind: f32, rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, kind, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn paint_once(
    instances: &[Instance],
    size: (u32, u32),
    clear: [f32; 4],
    dither: bool,
    threads: usize,
) -> (Vec<u8>, Report) {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(instances, &atlas, &images, size, clear).dither(dither);
    let mut buf = vec![0u8; size.0 as usize * size.1 as usize * 4];
    let rep = paint(&scene, &mut Target::new(&mut buf, size.0, size.1), threads)
        .expect("cpu_boot paint must succeed");
    (buf, rep)
}

fn px_at(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    [buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]
}

fn assert_premul(buf: &[u8], label: &str) {
    for (idx, px) in buf.chunks_exact(4).enumerate() {
        assert!(
            px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3],
            "{label}: pixel {idx} broke premultiplied invariant: {px:?}",
        );
    }
}

fn ref_paint(instances: &[Instance], size: (u32, u32), clear: [f32; 4], dither: bool) -> Vec<u8> {
    let (w, h) = size;
    let c8 = clear.map(|v| v.clamp(0.0, 1.0) * 255.0);
    let clear_px = [blend::q(c8[2]), blend::q(c8[1]), blend::q(c8[0]), blend::q(c8[3])];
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
                let col = shade::boxes_dithered(i, kind, [px, py], dither, true);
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

#[test]
fn scene_defaults_to_dither_on_and_breaks_dark_translucent_plateaus() {
    let size = (128, 64);
    let grad = Instance {
        uv: [0.07, 0.09, 0.13, 0.30],
        ..make_inst(KIND_GRADIENT, [0.0, 0.0, 128.0, 64.0], [0.06, 0.08, 0.12, 0.25])
    };
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let default_scene = Scene::new(std::slice::from_ref(&grad), &atlas, &images, size, DARK_CLEAR);
    assert!(default_scene.dither, "Scene::new must default to dither == true");

    let mut default_px = vec![0u8; (size.0 * size.1 * 4) as usize];
    paint(&default_scene, &mut Target::new(&mut default_px, size.0, size.1), 1).expect("default");
    let (off_px, _) = paint_once(&[grad], size, DARK_CLEAR, false, 1);
    let (on_px, _) = paint_once(&[grad], size, DARK_CLEAR, true, 1);

    assert_eq!(default_px, on_px);
    assert_ne!(off_px, on_px);

    let off_row: BTreeSet<[u8; 4]> = (16..112).map(|x| px_at(&off_px, size.0, x, 32)).collect();
    let on_row: BTreeSet<[u8; 4]> = (16..112).map(|x| px_at(&on_px, size.0, x, 32)).collect();
    assert_eq!(off_row.len(), 1, "undithered gradient row should be a flat plateau");
    assert!(on_row.len() >= 3, "dithered gradient row should break plateau, got {}", on_row.len());
}

#[test]
fn all_kinds_invariants_equal_stops_opacity_premul_and_zero_leakage() {
    let size = (64, 64);
    let clear = [0.0; 4];

    // Opaque vertical gradient keeps alpha == 255 strictly and dithers RGB.
    let op_grad = Instance {
        uv: [0.15, 0.25, 0.35, 1.0],
        ..make_inst(KIND_GRADIENT, [0.0, 0.0, 64.0, 64.0], [0.10, 0.20, 0.30, 1.0])
    };
    let (op_off, _) = paint_once(&[op_grad], size, clear, false, 1);
    let (op_on, _) = paint_once(&[op_grad], size, clear, true, 1);
    assert_ne!(op_off, op_on);
    for y in 4..60 {
        for x in 4..60 {
            assert_eq!(px_at(&op_on, size.0, x, y)[3], 255);
        }
    }

    // Equal-stop vertical gradient and flat rect stay byte-identical.
    let eq_grad = Instance {
        uv: [0.12, 0.18, 0.24, 0.6],
        ..make_inst(KIND_GRADIENT, [4.0, 4.0, 56.0, 56.0], [0.12, 0.18, 0.24, 0.6])
    };
    assert_eq!(paint_once(&[eq_grad], size, clear, false, 1).0, paint_once(&[eq_grad], size, clear, true, 1).0);
    let rect = make_inst(KIND_RECT, [4.0, 4.0, 56.0, 56.0], [0.1, 0.2, 0.3, 0.5]);
    assert_eq!(paint_once(&[rect], size, clear, false, 1).0, paint_once(&[rect], size, clear, true, 1).0);

    // Bordered gradient dithers only the border ring; flat interior fill stays exact.
    let bw_grad = Instance {
        border: [0.10, 0.20, 0.30, 0.80],
        uv: [0.20, 0.30, 0.40, 0.90],
        params: [8.0, KIND_GRADIENT, 0.0, 1.0],
        ..make_inst(KIND_GRADIENT, [4.0, 4.0, 56.0, 56.0], [0.15, 0.20, 0.25, 0.60])
    };
    let (bw_off, _) = paint_once(&[bw_grad], size, clear, false, 1);
    let (bw_on, _) = paint_once(&[bw_grad], size, clear, true, 1);
    assert_ne!(bw_off, bw_on);
    for y in 18..46 {
        for x in 18..46 {
            assert_eq!(px_at(&bw_off, size.0, x, y), px_at(&bw_on, size.0, x, y));
        }
    }

    // Dashed gradient border dithers; equal-stop dashed and text decoration (`uv[3] > 0.5`) do not.
    let dashed = Instance {
        border: [0.20, 0.30, 0.40, 0.90],
        uv: [12.0, 4.0, 0.0, 0.0],
        params: [6.0, KIND_DASHED, 0.0, 1.0],
        ..make_inst(KIND_DASHED, [4.0, 4.0, 56.0, 56.0], [0.10, 0.20, 0.30, 0.80])
    };
    assert_ne!(paint_once(&[dashed], size, clear, false, 1).0, paint_once(&[dashed], size, clear, true, 1).0);
    let dashed_eq = Instance { border: dashed.fill, ..dashed };
    assert_eq!(paint_once(&[dashed_eq], size, clear, false, 1).0, paint_once(&[dashed_eq], size, clear, true, 1).0);
    let deco = Instance { uv: [8.0, 4.0, 0.0, 1.0], params: [4.0, KIND_DASHED, 0.0, 1.0], ..dashed };
    assert_eq!(paint_once(&[deco], size, clear, false, 1).0, paint_once(&[deco], size, clear, true, 1).0);

    // Radial, angled linear, and conic gradients dither; equal stops match; open stops do not leak.
    for uv in [[32.0, 32.0, 32.0, 32.0], [1.0 / 64.0, 0.0, 0.0, 0.0], [32.0, 32.0, -1.0, 0.0]] {
        let rad = Instance {
            border: [0.20, 0.30, 0.40, 0.90],
            uv,
            ..make_inst(KIND_RADIAL, [0.0, 0.0, 64.0, 64.0], [0.10, 0.20, 0.30, 0.80])
        };
        let (r_off, _) = paint_once(&[rad], size, clear, false, 1);
        let (r_on, _) = paint_once(&[rad], size, clear, true, 1);
        assert_ne!(r_off, r_on, "radial uv={uv:?} should dither");
        assert_premul(&r_on, "radial");
        let rad_eq = Instance { border: rad.fill, ..rad };
        assert_eq!(paint_once(&[rad_eq], size, clear, false, 1).0, paint_once(&[rad_eq], size, clear, true, 1).0);
    }
    let open_rad = Instance {
        border: [0.20, 0.30, 0.40, 0.90],
        params: [2.25, KIND_RADIAL, 0.0, 2.75],
        uv: [1.0 / 64.0, 0.0, 0.0, 0.0],
        ..make_inst(KIND_RADIAL, [0.0, 0.0, 64.0, 64.0], [0.10, 0.20, 0.30, 0.80])
    };
    let (open_on, _) = paint_once(&[open_rad], size, clear, true, 1);
    for y in 0..64 {
        for x in (0..16).chain(48..64) {
            assert_eq!(px_at(&open_on, size.0, x, y), [0, 0, 0, 0]);
        }
    }

    // Soft shadow dithers and keeps premul + zero outside bounds; crisp shadows (`<= 0.5`) do not.
    let s_size = (96, 96);
    let soft = Instance {
        params: [0.0, KIND_SHADOW, 4.0, 1.0],
        ..make_inst(KIND_SHADOW, [24.0, 24.0, 48.0, 48.0], [0.10, 0.20, 0.30, 0.50])
    };
    let (sh_off, _) = paint_once(&[soft], s_size, clear, false, 1);
    let (sh_on, _) = paint_once(&[soft], s_size, clear, true, 1);
    assert_ne!(sh_off, sh_on);
    assert_premul(&sh_on, "soft shadow");
    assert_eq!(px_at(&sh_on, s_size.0, 0, 0), [0, 0, 0, 0]);
    for sigma in [0.5, 0.25] {
        let crisp = Instance { params: [0.0, KIND_SHADOW, sigma, 1.0], ..soft };
        assert_eq!(paint_once(&[crisp], s_size, clear, false, 1).0, paint_once(&[crisp], s_size, clear, true, 1).0);
    }

    // Blurred inset (`>= 0.3`) dithers and keeps premul; sharp inset (`< 0.3`) stays exact.
    let inset_blur = Instance {
        params: [0.0, KIND_INSET, 3.0, 1.0],
        ..make_inst(KIND_INSET, [4.0, 4.0, 56.0, 56.0], [0.10, 0.15, 0.20, 0.60])
    };
    let (in_off, _) = paint_once(&[inset_blur], size, clear, false, 1);
    let (in_on, _) = paint_once(&[inset_blur], size, clear, true, 1);
    assert_ne!(in_off, in_on);
    assert_premul(&in_on, "blurred inset");
    let inset_sharp = Instance { params: [0.0, KIND_INSET, 0.2, 1.0], ..inset_blur };
    assert_eq!(paint_once(&[inset_sharp], size, clear, false, 1).0, paint_once(&[inset_sharp], size, clear, true, 1).0);
}

#[test]
fn span_fast_paths_match_reference_bit_exact_and_layers_suppress_dither() {
    let size = (128, 96);
    let clip = [8.0, 8.0, 120.0, 88.0];
    let vfade = pack_fade([20.0, 0.0, 20.0, 0.0], clip, clip);

    let grad = Instance {
        uv: [0.08, 0.10, 0.14, 0.35],
        clip,
        fade: vfade,
        ..make_inst(KIND_GRADIENT, [4.0, 4.0, 120.0, 88.0], [0.05, 0.07, 0.11, 0.25])
    };
    let soft_shadow = Instance {
        params: [0.0, KIND_SHADOW, 3.0, 1.0],
        clip,
        fade: vfade,
        ..make_inst(KIND_SHADOW, [16.0, 16.0, 96.0, 64.0], [0.05, 0.10, 0.15, 0.45])
    };
    let hole_shadow = Instance {
        radii: [8.0, 8.0, 8.0, 4.0],
        uv: [16.0, 12.0, 64.0, 40.0],
        ..soft_shadow
    };
    // Faint raw alpha under a vertical fade clip so `zero_gate(raw)` differs from `zero_gate(flat)`.
    let faint_shadow = Instance {
        params: [0.0, KIND_SHADOW, 2.0, 1.0],
        clip,
        fade: pack_fade([32.0, 0.0, 32.0, 0.0], clip, clip),
        ..make_inst(KIND_SHADOW, [8.0, 8.0, 112.0, 80.0], [0.008, 0.008, 0.008, 0.008])
    };
    let inset = Instance {
        params: [0.0, KIND_INSET, 2.5, 1.0],
        uv: [0.0, 20.0, 0.0, 0.0],
        clip,
        fade: vfade,
        ..make_inst(KIND_INSET, [4.0, 4.0, 120.0, 88.0], [0.08, 0.04, 0.04, 0.50])
    };
    let radial = Instance {
        border: [0.16, 0.22, 0.28, 0.70],
        uv: [64.0, 48.0, 60.0, 44.0],
        ..make_inst(KIND_RADIAL, [4.0, 4.0, 120.0, 88.0], [0.08, 0.12, 0.16, 0.60])
    };

    for (label, inst) in [("grad", grad), ("shadow", soft_shadow), ("inset", inset)] {
        let (got, rep) = paint_once(&[inst], size, DARK_CLEAR, true, 1);
        assert!(rep.span_px > 0, "{label}: expected span_px > 0 when dithered");
        assert_eq!(got, ref_paint(&[inst], size, DARK_CLEAR, true), "{label} parity mismatch");
    }

    let scene_insts = [grad, soft_shadow, hole_shadow, faint_shadow, inset, radial];
    for dither in [false, true] {
        let expected = ref_paint(&scene_insts, size, DARK_CLEAR, dither);
        for threads in [1, 2] {
            let (got, rep) = paint_once(&scene_insts, size, DARK_CLEAR, dither, threads);
            assert!(rep.span_px > 0);
            assert_eq!(got, expected, "parity mismatch dither={dither} threads={threads}");
        }
    }

    // Isolated `depth > 0` layer (`f16x4` scratch) keeps flat layers exact and dithers flagged
    // layers once at the `depth == 0` composite (#10317).
    let flat_layered = [
        Instance::begin_layer(
            [0.0, 0.0, 128.0, 96.0],
            NO_CLIP,
            LayerSpec { opacity: 0.75, ..LayerSpec::default() },
        ),
        make_inst(KIND_RECT, [8.0, 8.0, 64.0, 48.0], [0.2, 0.3, 0.4, 1.0]),
        Instance::end_layer(),
    ];
    let (flat_off, _) = paint_once(&flat_layered, size, DARK_CLEAR, false, 1);
    let (flat_on, flat_rep) = paint_once(&flat_layered, size, DARK_CLEAR, true, 1);
    assert!(flat_rep.isolated_layers >= 1);
    assert_eq!(flat_on, flat_off, "flat isolated layers must stay undithered");

    let layered = [
        Instance::begin_layer(
            [0.0, 0.0, 128.0, 96.0],
            NO_CLIP,
            LayerSpec { opacity: 0.75, ..LayerSpec::default() },
        ),
        grad,
        soft_shadow,
        inset,
        radial,
        Instance::end_layer(),
    ];
    let (lay_off, _) = paint_once(&layered, size, DARK_CLEAR, false, 1);
    let (lay_on, lay_rep) = paint_once(&layered, size, DARK_CLEAR, true, 1);
    assert!(lay_rep.isolated_layers >= 1);
    assert_ne!(lay_on, lay_off, "gradient/shadow isolated layer must dither on 8-bit composite");

    // Flipping `dither` on a retained `CpuPainter` repaints all tiles instead of keeping stale ones.
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    painter
        .paint(&Scene::new(&[grad], &atlas, &images, size, DARK_CLEAR).dither(false), &mut Target::new(&mut buf, size.0, size.1))
        .expect("off frame");
    painter
        .paint(&Scene::new(&[grad], &atlas, &images, size, DARK_CLEAR).dither(true), &mut Target::new(&mut buf, size.0, size.1))
        .expect("on frame");
    assert_eq!(buf, paint_once(&[grad], size, DARK_CLEAR, true, 1).0);
}

#[test]
fn integer_translation_is_grain_stable_and_stationary_shadow_does_not_smear() {
    let size = (128, 128);
    let base = [
        Instance {
            uv: [0.08, 0.12, 0.16, 0.40],
            ..make_inst(KIND_GRADIENT, [10.0, 12.0, 48.0, 40.0], [0.05, 0.09, 0.13, 0.30])
        },
        Instance {
            params: [0.0, KIND_SHADOW, 2.0, 1.0],
            ..make_inst(KIND_SHADOW, [14.0, 16.0, 40.0, 32.0], [0.0, 0.0, 0.0, 0.45])
        },
        Instance {
            params: [0.0, KIND_INSET, 2.0, 1.0],
            ..make_inst(KIND_INSET, [10.0, 12.0, 48.0, 40.0], [0.10, 0.05, 0.05, 0.40])
        },
        Instance {
            border: [0.18, 0.24, 0.30, 0.60],
            uv: [24.0, 20.0, 24.0, 20.0],
            ..make_inst(KIND_RADIAL, [10.0, 12.0, 48.0, 40.0], [0.08, 0.12, 0.16, 0.50])
        },
    ];
    let (dx, dy) = (19u32, 27u32);
    let shifted: Vec<Instance> = base
        .iter()
        .map(|i| {
            let mut m = *i;
            m.translate(dx as f32, dy as f32);
            m
        })
        .collect();
    let (p0, _) = paint_once(&base, size, DARK_CLEAR, true, 1);
    let (p1, _) = paint_once(&shifted, size, DARK_CLEAR, true, 1);
    for y in 0..64 {
        for x in 0..72 {
            assert_eq!(px_at(&p0, size.0, x, y), px_at(&p1, size.0, x + dx, y + dy));
        }
    }

    // `rows_alike` rejects stationary soft shadows when dithering is enabled, keeping crisp/empty ones.
    let rail = Instance {
        params: [0.0, KIND_SHADOW, 4.0, 1.0],
        ..make_inst(KIND_SHADOW, [0.0, -64.0, 40.0, 448.0], [0.0, 0.0, 0.0, 0.35])
    };
    let band = [0.0, 64.0, 64.0, 128.0];
    assert!(scroll::rows_alike(&rail, band, false));
    assert!(!scroll::rows_alike(&rail, band, true));
    assert!(scroll::rows_alike(&Instance { params: [0.0, KIND_SHADOW, 0.5, 1.0], ..rail }, band, true));
    assert!(scroll::rows_alike(&Instance { fill: [0.0; 4], ..rail }, band, true));

    // End-to-end scrolling list overlaid with a stationary soft shadow: `ScrollBlit` runs and stays exact.
    let s_size = (384, 320);
    let clip = [0.0, 32.0, 384.0, 320.0];
    let build = |scroll_y: f32| -> Vec<Instance> {
        let mut out = vec![
            make_inst(KIND_RECT, [0.0, 0.0, 384.0, 320.0], DARK_CLEAR),
            make_inst(KIND_RECT, [0.0, 0.0, 384.0, 32.0], [0.11, 0.13, 0.17, 1.0]),
        ];
        for row in 0..48u32 {
            let y = 38.0 + row as f32 * 36.0 - scroll_y;
            let fill = [
                0.16 + ((row * 29) % 60) as f32 / 100.0,
                0.20 + ((row * 43) % 55) as f32 / 100.0,
                0.24 + ((row * 61) % 55) as f32 / 100.0,
                1.0,
            ];
            out.push(Instance { clip, ..make_inst(KIND_RECT, [8.0, y, 368.0, 28.0], fill) });
            out.push(Instance {
                clip,
                uv: [fill[0] * 0.5, fill[1] * 0.5, fill[2] * 0.5, 0.55],
                ..make_inst(KIND_GRADIENT, [16.0, y + 6.0, 140.0, 12.0], [fill[0] * 0.4, fill[1] * 0.4, fill[2] * 0.4, 0.45])
            });
        }
        out.push(rail);
        out
    };

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; (s_size.0 * s_size.1 * 4) as usize];
    let mut scroll_y = 256.0f32;
    let first = build(scroll_y);
    painter
        .paint(&Scene::new(&first, &atlas, &images, s_size, DARK_CLEAR).dither(true), &mut Target::new(&mut buf, s_size.0, s_size.1))
        .expect("initial scroll frame");
    assert_eq!(buf, paint_once(&first, s_size, DARK_CLEAR, true, 1).0);

    for step in 0..4u32 {
        scroll_y += 16.0;
        let insts = build(scroll_y);
        let painted = painter
            .paint(&Scene::new(&insts, &atlas, &images, s_size, DARK_CLEAR).dither(true), &mut Target::new(&mut buf, s_size.0, s_size.1))
            .expect("scroll step");
        assert!(painted.scrolled.is_some(), "step {step}: expected ScrollBlit for moving rows");
        assert_eq!(buf, paint_once(&insts, s_size, DARK_CLEAR, true, 1).0, "step {step}: stationary shadow smeared");
    }
}

#[test]
fn fractional_origin_dithered_scroll_matches_fresh_paint() {
    let old_y = 32.500_004_f32;
    let new_y = old_y + 64.0;
    assert_eq!(new_y, 96.5, "expected f32 rounding to turn 32.500004 + 64 into exact 96.5");
    assert_ne!((64.5_f32 - old_y).floor(), (128.5_f32 - new_y).floor());

    let shadow_at = |x: f32, y: f32| Instance {
        params: [0.0, KIND_SHADOW, 4.0, 1.0],
        ..make_inst(KIND_SHADOW, [x, y, 64.0, 64.0], [0.0, 0.0, 0.0, 0.45])
    };
    assert!(!scroll::dither_shift_exact(&shadow_at(16.0, new_y), &shadow_at(16.0, old_y), 0, 64));
    let far = 16_777_216.0_f32;
    assert_eq!(far + 1.0, far);
    assert!(!scroll::dither_shift_exact(&shadow_at(16.0, far + 1.0), &shadow_at(16.0, far), 0, 1));
    assert!(scroll::dither_shift_exact(&shadow_at(12.5, 96.0), &shadow_at(12.5, 32.0), 0, 64));
    assert!(scroll::dither_shift_exact(&shadow_at(16.0, 32.0), &shadow_at(16.0, -32.0), 0, 64));

    let size = (384, 320);
    let clip = [0.0, 0.0, 384.0, 320.0];
    let build = |offset_y: f32| -> Vec<Instance> {
        let mut out = vec![make_inst(KIND_RECT, [0.0, 0.0, 384.0, 320.0], DARK_CLEAR)];
        for row in 0..24u32 {
            let y = -128.0 + row as f32 * 24.0 + offset_y;
            let fill = [0.12 + row as f32 * 0.03, 0.20, 0.28, 1.0];
            out.push(Instance { clip, ..make_inst(KIND_RECT, [0.0, y, 384.0, 18.0], fill) });
        }
        out.push(Instance { clip, ..shadow_at(16.0, old_y + offset_y) });
        out
    };

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let first = build(0.0);
    painter
        .paint(
            &Scene::new(&first, &atlas, &images, size, DARK_CLEAR).dither(true),
            &mut Target::new(&mut buf, size.0, size.1),
        )
        .expect("initial frame");
    assert_eq!(buf, paint_once(&first, size, DARK_CLEAR, true, 1).0);

    let shifted = build(64.0);
    let painted = painter
        .paint(
            &Scene::new(&shifted, &atlas, &images, size, DARK_CLEAR).dither(true),
            &mut Target::new(&mut buf, size.0, size.1),
        )
        .expect("scrolled frame");
    assert_eq!(painted.scrolled.map(|(_, d)| d), Some((0, 64)), "expected dy=64 ScrollBlit");
    assert_eq!(
        buf,
        paint_once(&shifted, size, DARK_CLEAR, true, 1).0,
        "fractional-origin shadow drifted across ScrollBlit",
    );
}
