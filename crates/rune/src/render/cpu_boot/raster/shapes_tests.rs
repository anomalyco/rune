//! Deterministic pixel-equivalence tests for `PreparedSegment`, `PreparedTriangle`, partial
//! occluder culling (`segments.rs`), and plain hard-edge `Clip` fast paths against the scalar
//! `shade::boxes` reference.

use super::super::super::blend;
use super::super::super::shade::{self, Clip};
use super::super::super::{CpuPainter, Scene, Target, paint};
use crate::pixels::ImageAtlas;
use crate::render::{
    Instance, KIND_RECT, KIND_SEGMENT, KIND_TRIANGLE, LayerSpec, NO_CLIP, pack_clip_radii,
};
use crate::text::Atlas;

fn seg_inst(a: [f32; 2], b: [f32; 2], hw: f32, round: bool, fill: [f32; 4], clip: [f32; 4], fade: [u32; 4]) -> Instance {
    let pad = if hw.is_finite() { hw.max(0.5) + 1.0 } else { 2.0 };
    let rect = if a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite() {
        let x0 = a[0].min(b[0]) - pad;
        let y0 = a[1].min(b[1]) - pad;
        let x1 = a[0].max(b[0]) + pad;
        let y1 = a[1].max(b[1]) + pad;
        [x0, y0, x1 - x0, y1 - y0]
    } else {
        [0.0, 0.0, 64.0, 32.0]
    };
    Instance {
        rect,
        radii: [a[0], a[1], b[0], b[1]],
        fill,
        border: [0.0; 4],
        params: [hw, KIND_SEGMENT, if round { 1.0 } else { 0.0 }, 1.0],
        uv: [0.0; 4],
        clip,
        fade,
    }
}

fn tri_inst(a: [f32; 2], b: [f32; 2], c: [f32; 2], aa: u32, fill: [f32; 4], clip: [f32; 4], fade: [u32; 4]) -> Instance {
    let rect = if a.iter().chain(&b).chain(&c).all(|v| v.is_finite()) {
        let x0 = a[0].min(b[0]).min(c[0]) - 1.0;
        let y0 = a[1].min(b[1]).min(c[1]) - 1.0;
        let x1 = a[0].max(b[0]).max(c[0]) + 1.0;
        let y1 = a[1].max(b[1]).max(c[1]) + 1.0;
        if (x1 - x0).is_finite() && (y1 - y0).is_finite() {
            [x0, y0, x1 - x0, y1 - y0]
        } else {
            [0.0, 0.0, 64.0, 32.0]
        }
    } else {
        [0.0, 0.0, 64.0, 32.0]
    };
    Instance {
        rect,
        radii: [a[0], a[1], b[0], b[1]],
        fill,
        border: [0.0; 4],
        params: [aa as f32, KIND_TRIANGLE, 0.0, 1.0],
        uv: [c[0], c[1], 0.0, 0.0],
        clip,
        fade,
    }
}

fn rect_inst(rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: [0; 4],
    }
}

/// Brute-force reference rasterizer using `shade::boxes` and `Clip::alpha` on every pixel inside
/// each instance's `pixel_bounds`, matching `Painter::put` (`depth == 0`) byte for byte.
fn reference_paint(instances: &[Instance], size: (u32, u32), clear: [f32; 4]) -> Vec<u8> {
    let (w, h) = size;
    let c = clear.map(|v| v.clamp(0.0, 1.0) * 255.0);
    let clear_px = [blend::q(c[2]), blend::q(c[1]), blend::q(c[0]), blend::q(c[3])];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for px in buf.as_chunks_mut::<4>().0 {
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
                let col = shade::boxes(i, kind, [px, py], false, true);
                if col == [0.0; 4] {
                    continue;
                }
                let a = clip.alpha([px, py]);
                if a <= 0.0 {
                    continue;
                }
                let out = col.map(|v| v * a);
                if out[0].max(out[1]).max(out[2]).max(out[3]) * 255.0 <= 0.5 {
                    continue;
                }
                let at = ((y * w + x) * 4) as usize;
                blend::over_rgba(&mut buf[at..at + 4], out);
            }
        }
    }
    buf
}

fn assert_matches_reference(instances: &[Instance], size: (u32, u32), clear: [f32; 4], label: &str) {
    let blank = reference_paint(&[], size, clear);
    let expected = reference_paint(instances, size, clear);
    assert_ne!(expected, blank, "{label}: test scene must actually paint non-clear pixels");
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(instances, &atlas, &images, size, clear).srgb_blend(true);
    let mut actual_1 = vec![0u8; (size.0 * size.1 * 4) as usize];
    paint(&scene, &mut Target::new(&mut actual_1, size.0, size.1), 1).expect("1-thread paint");
    assert_eq!(actual_1, expected, "{label}: 1-thread output drifted from shade::boxes reference");

    let mut actual_4 = vec![0u8; (size.0 * size.1 * 4) as usize];
    let mut painter = CpuPainter::new(4);
    painter.paint(&scene, &mut Target::new(&mut actual_4, size.0, size.1)).expect("4-thread painter");
    assert_eq!(actual_4, expected, "{label}: 4-thread CpuPainter output drifted from reference");
}

#[test]
fn prepared_segments_match_reference_bit_for_bit() {
    let size = (140, 80);
    let clear = [0.08, 0.1, 0.14, 1.0];
    let rounded_clip = [30.0, 15.0, 110.0, 65.0];
    let rounded_fade = [0, 0, 0, pack_clip_radii(rounded_clip, [8.0, 4.0, 10.0, 6.0])];
    let soft_fade = [
        u32::from(rune_paint::f32_to_f16_bits(6.0))
            | (u32::from(rune_paint::f32_to_f16_bits(4.0)) << 16),
        0,
        0,
        0,
    ];
    let instances = vec![
        // Horizontal (both directions, round & butt, hairline, 1px, thick, translucent)
        seg_inst([4.0, 8.0], [130.0, 8.0], 0.25, false, [0.9, 0.2, 0.1, 1.0], NO_CLIP, [0; 4]),
        seg_inst([130.0, 14.3], [4.0, 14.3], 0.5, true, [0.2, 0.8, 0.3, 1.0], NO_CLIP, [0; 4]),
        seg_inst([10.0, 22.0], [120.0, 22.0], 3.5, false, [0.1, 0.3, 0.7, 0.7], NO_CLIP, [0; 4]),
        seg_inst([120.0, 32.0], [10.0, 32.0], 4.2, true, [0.6, 0.4, 0.1, 0.8], [20.0, 25.0, 105.0, 45.0], [0; 4]),
        // Vertical (both directions, round & butt)
        seg_inst([18.5, 2.0], [18.5, 76.0], 0.5, false, [1.0, 1.0, 1.0, 1.0], NO_CLIP, [0; 4]),
        seg_inst([28.0, 75.0], [28.0, 5.0], 2.75, true, [0.4, 0.1, 0.6, 0.6], NO_CLIP, [0; 4]),
        // Diagonal (45 deg, shallow, steep, thick & hairline)
        seg_inst([2.0, 2.0], [136.0, 78.0], 0.5, true, [0.95, 0.85, 0.2, 1.0], NO_CLIP, [0; 4]),
        seg_inst([135.0, 3.0], [5.0, 77.0], 0.3, false, [0.2, 0.9, 0.9, 1.0], NO_CLIP, [0; 4]),
        seg_inst([8.0, 68.0], [128.0, 12.0], 5.0, true, [0.5, 0.2, 0.4, 0.65], NO_CLIP, [0; 4]),
        seg_inst([45.0, 4.0], [61.0, 76.0], 3.2, false, [0.3, 0.6, 0.2, 0.75], NO_CLIP, [0; 4]),
        // Degenerate / short (< SEGMENT_MIN_LEN), zero weight, negative hw
        seg_inst([70.0, 40.0], [70.0, 40.0], 4.5, true, [1.0, 0.3, 0.5, 1.0], NO_CLIP, [0; 4]),
        seg_inst([85.0, 40.0], [85.0, 40.0], 4.5, false, [1.0, 0.3, 0.5, 1.0], NO_CLIP, [0; 4]),
        seg_inst([95.0, 40.0], [95.0, 40.0], 0.3, true, [0.3, 0.8, 1.0, 1.0], NO_CLIP, [0; 4]),
        seg_inst([10.0, 50.0], [100.0, 50.0], 0.0, true, [1.0, 1.0, 1.0, 1.0], NO_CLIP, [0; 4]),
        // Clipped with rounded clip and soft fade
        seg_inst([10.0, 10.0], [130.0, 70.0], 4.0, true, [0.8, 0.5, 0.2, 0.9], rounded_clip, rounded_fade),
        seg_inst([10.0, 60.0], [130.0, 60.0], 2.0, false, [0.2, 0.5, 0.8, 0.9], [25.0, 40.0, 115.0, 75.0], soft_fade),
        // Extreme zoomed-in offscreen endpoints crossing the viewport
        seg_inst([-500_000.0, -250_000.0], [500_140.0, 250_080.0], 2.5, true, [0.9, 0.9, 0.9, 0.8], NO_CLIP, [0; 4]),
        seg_inst([-1_000_000.0, 42.25], [1_000_000.0, 42.25], 1.25, false, [0.4, 0.8, 0.4, 0.8], NO_CLIP, [0; 4]),
    ];
    assert_matches_reference(&instances, size, clear, "prepared_segments");
}

#[test]
fn prepared_triangles_match_reference_across_all_aa_masks_and_seams() {
    let size = (140, 80);
    let clear = [0.05, 0.07, 0.09, 1.0];
    let rounded_clip = [32.0, 16.0, 108.0, 64.0];
    let rounded_fade = [0, 0, 0, pack_clip_radii(rounded_clip, [6.0; 4])];
    let mut instances = Vec::new();

    // All 8 AA edge-flag combinations (0..=7) across CW and CCW windings.
    for aa in 0u32..8 {
        let ox = (aa % 4) as f32 * 33.0 + 4.0;
        let oy = (aa / 4) as f32 * 38.0 + 3.0;
        let col = [0.15 + (aa as f32) * 0.1, 0.7 - (aa as f32) * 0.06, 0.4, 0.85];
        if aa.is_multiple_of(2) {
            instances.push(tri_inst([ox, oy + 2.0], [ox + 28.0, oy + 9.0], [ox + 7.0, oy + 31.0], aa, col, NO_CLIP, [0; 4]));
        } else {
            instances.push(tri_inst([ox, oy + 2.0], [ox + 7.0, oy + 31.0], [ox + 28.0, oy + 9.0], aa, col, NO_CLIP, [0; 4]));
        }
    }

    // Two adjacent triangles sharing a diagonal hard edge (watertight seam).
    let (p0, p1, p2, p3) = ([40.2, 18.7], [98.6, 12.3], [104.1, 66.8], [35.4, 61.2]);
    instances.push(tri_inst(p0, p1, p2, 0b101, [0.2, 0.5, 0.9, 0.6], NO_CLIP, [0; 4]));
    instances.push(tri_inst(p2, p3, p0, 0b101, [0.2, 0.5, 0.9, 0.6], NO_CLIP, [0; 4]));

    // Thin diagonal sliver, zero-area collinear, zero-length vertex, rounded clip, offscreen vertex.
    instances.push(tri_inst([2.0, 74.0], [136.0, 6.0], [137.0, 8.0], 0b111, [0.9, 0.3, 0.2, 1.0], NO_CLIP, [0; 4]));
    instances.push(tri_inst([10.0, 10.0], [50.0, 30.0], [90.0, 50.0], 0b111, [1.0, 1.0, 1.0, 1.0], NO_CLIP, [0; 4]));
    instances.push(tri_inst([20.0, 20.0], [20.0, 20.0], [40.0, 35.0], 0, [1.0, 0.0, 0.0, 1.0], NO_CLIP, [0; 4]));
    instances.push(tri_inst([25.0, 10.0], [120.0, 20.0], [65.0, 75.0], 0b111, [0.8, 0.2, 0.6, 0.7], rounded_clip, rounded_fade));
    instances.push(tri_inst([-200_000.0, -100_000.0], [200_120.0, 20.0], [40.0, 200_080.0], 0b111, [0.1, 0.4, 0.2, 0.5], NO_CLIP, [0; 4]));

    assert_matches_reference(&instances, size, clear, "prepared_triangles");
}

#[test]
fn dense_occluders_and_translucent_layer_match_reference() {
    let size = (128, 64);
    let clear = [0.06, 0.06, 0.08, 1.0];
    let mut instances = Vec::new();
    // Deterministic LCG generating 600 overlapping segments, triangles, and > 48 opaque rects
    // inside the same 64x32 tiles so MAX_TILE_OCCLUDERS truncation and MIN_OCCLUDER_PX filtering
    // are both exercised.
    let mut seed = 0x1234_5678_9abc_def0u64;
    let mut next_f = |lo: f32, hi: f32| -> f32 {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let u = ((seed >> 40) as f32) / ((1u32 << 24) as f32);
        lo + (hi - lo) * u
    };
    for k in 0..600u32 {
        let col = [next_f(0.1, 0.9), next_f(0.1, 0.9), next_f(0.1, 0.9), if k.is_multiple_of(5) { 1.0 } else { 0.65 }];
        let pm = [col[0] * col[3], col[1] * col[3], col[2] * col[3], col[3]];
        match k % 6 {
            0 => {
                // Opaque rect larger than MIN_OCCLUDER_PX (triggers > MAX_TILE_OCCLUDERS)
                let x = next_f(0.0, 96.0);
                let y = next_f(0.0, 44.0);
                instances.push(rect_inst([x, y, next_f(10.0, 26.0), next_f(10.0, 18.0)], [col[0], col[1], col[2], 1.0], NO_CLIP));
            }
            1 => {
                // Tiny opaque rect smaller than MIN_OCCLUDER_PX
                let x = next_f(0.0, 120.0);
                let y = next_f(0.0, 58.0);
                instances.push(rect_inst([x, y, next_f(0.8, 5.0), next_f(0.8, 5.0)], [col[0], col[1], col[2], 1.0], NO_CLIP));
            }
            2 | 3 => {
                let a = [next_f(-10.0, 138.0), next_f(-10.0, 74.0)];
                let b = [next_f(-10.0, 138.0), next_f(-10.0, 74.0)];
                instances.push(seg_inst(a, b, next_f(0.25, 3.0), k.is_multiple_of(2), pm, NO_CLIP, [0; 4]));
            }
            _ => {
                let a = [next_f(0.0, 128.0), next_f(0.0, 64.0)];
                let b = [a[0] + next_f(-24.0, 24.0), a[1] + next_f(-20.0, 20.0)];
                let c = [a[0] + next_f(-24.0, 24.0), a[1] + next_f(-20.0, 20.0)];
                instances.push(tri_inst(a, b, c, k & 7, pm, NO_CLIP, [0; 4]));
            }
        }
    }
    assert_matches_reference(&instances, size, clear, "dense_mixed_occluders");

    // Also verify prepared segments & triangles inside an f16 translucent layer match across
    // 1-thread and 4-thread paints without panics or drift.
    let mut layered = Vec::with_capacity(10);
    layered.push(Instance::begin_layer([0.0, 0.0, 128.0, 64.0], NO_CLIP, LayerSpec { opacity: 0.6, ..LayerSpec::default() }));
    layered.push(seg_inst([6.0, 16.0], [120.0, 16.0], 2.0, false, [0.9, 0.2, 0.2, 1.0], NO_CLIP, [0; 4]));
    layered.push(seg_inst([8.0, 8.0], [120.0, 56.0], 3.0, true, [0.2, 0.8, 0.3, 0.8], NO_CLIP, [0; 4]));
    layered.push(tri_inst([20.0, 52.0], [64.0, 10.0], [108.0, 52.0], 0b111, [0.2, 0.4, 0.9, 0.75], NO_CLIP, [0; 4]));
    layered.push(Instance::end_layer());
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(&layered, &atlas, &images, size, clear).srgb_blend(true);
    let (mut b1, mut b4) = (vec![0u8; 128 * 64 * 4], vec![0u8; 128 * 64 * 4]);
    paint(&scene, &mut Target::new(&mut b1, size.0, size.1), 1).expect("1-thread layer");
    paint(&scene, &mut Target::new(&mut b4, size.0, size.1), 4).expect("4-thread layer");
    assert_eq!(b1, b4, "translucent layer paint must be thread-count deterministic");
    assert_ne!(b1, vec![0u8; b1.len()]);
}

#[test]
fn non_finite_inputs_fall_back_without_panic() {
    let size = (64, 32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let instances = [
        seg_inst([f32::NAN, 4.0], [32.0, 4.0], 1.0, true, [1.0; 4], NO_CLIP, [0; 4]),
        seg_inst([4.0, 8.0], [f32::INFINITY, 8.0], 1.0, false, [1.0; 4], NO_CLIP, [0; 4]),
        seg_inst([4.0, 12.0], [40.0, 12.0], f32::NAN, true, [1.0; 4], NO_CLIP, [0; 4]),
        tri_inst([f32::NAN, 0.0], [20.0, 0.0], [10.0, 20.0], 7, [1.0; 4], NO_CLIP, [0; 4]),
        tri_inst([-2.0e38, 0.0], [2.0e38, 0.0], [0.0, 2.0e38], 7, [1.0; 4], NO_CLIP, [0; 4]),
    ];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(&instances, &atlas, &images, size, clear).srgb_blend(true);
    let mut out = vec![0u8; 64 * 32 * 4];
    paint(&scene, &mut Target::new(&mut out, size.0, size.1), 1).expect("non-finite fallback");
}
