use bytemuck::Zeroable;

use super::super::raster::Spawn;
use super::{BlurScratch, Record, plan};
use crate::render::{Instance, KIND_BACKDROP_BLUR, NO_CLIP};

fn blur_instance(rect: [f32; 4], sigma: f32) -> Instance {
    Instance {
        rect,
        radii: [6.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn pattern_pixel(x: u32, y: u32, phase: u32) -> [f32; 4] {
    let checker = ((x / 8) + (y / 8) + phase) % 2 == 0;
    if checker {
        [0.85, 0.18 + (x % 7) as f32 * 0.02, 0.12, 1.0]
    } else {
        [0.10, 0.72, 0.88 - (y % 5) as f32 * 0.03, 1.0]
    }
}

#[test]
fn blur_scratch_matches_fresh_across_level_counts_and_reuses_buffers() {
    let viewport = (320u32, 240u32);
    let mut reused = BlurScratch::default();
    assert_eq!(reused.retained_bytes(), 0);

    // Exercise levels == 0 (synthetic direct level), levels == 1, levels == 2 (sigma = 8), and
    // deep pyramid levels across multiple slots and changing region sizes.
    let mut zero_rec = plan(&blur_instance([16.0, 16.0, 64.0, 48.0], 2.0), viewport).expect("plan");
    zero_rec.levels = 0;
    let small_rec = plan(&blur_instance([24.0, 20.0, 72.0, 56.0], 4.0), viewport).expect("plan");
    let level_two_rec =
        plan(&blur_instance([32.0, 24.0, 96.0, 72.0], 8.0), viewport).expect("plan");
    assert_eq!(
        level_two_rec.levels, 2,
        "sigma=8 should exercise 2-level pyramid"
    );
    let medium_rec = plan(&blur_instance([40.0, 32.0, 120.0, 88.0], 10.0), viewport).expect("plan");
    let deep_rec = plan(&blur_instance([12.0, 12.0, 200.0, 140.0], 24.0), viewport).expect("plan");
    assert!(
        deep_rec.levels >= 3,
        "expected deep pyramid, got {}",
        deep_rec.levels
    );

    let cases: &[(u32, &Record, u32)] = &[
        (10, &zero_rec, 0),
        (10, &deep_rec, 1),
        (25, &level_two_rec, 2),
        (25, &medium_rec, 3),
        (40, &small_rec, 4),
        (40, &zero_rec, 5),
    ];

    for &(inst, rec, phase) in cases {
        reused.begin_frame();
        reused.compute(inst, rec, viewport, &Spawn(2), |x, y| {
            pattern_pixel(x, y, phase)
        });

        let mut fresh = BlurScratch::default();
        fresh.begin_frame();
        fresh.compute(inst, rec, viewport, &Spawn(1), |x, y| {
            pattern_pixel(x, y, phase)
        });

        assert!(reused.current().valid_for(inst.wrapping_add(1)).is_none());
        let got = reused.current().valid_for(inst).expect("reused slot populated");
        let expected = fresh.current().valid_for(inst).expect("fresh slot populated");
        assert_eq!(got.place, expected.place);
        assert_eq!((got.up.w, got.up.h), (expected.up.w, expected.up.h));
        assert_eq!(got.up.px.len(), expected.up.px.len());
        for (idx, (a, b)) in got.up.px.iter().zip(&expected.up.px).enumerate() {
            assert_eq!(
                a, b,
                "inst={inst} levels={} phase={phase} texel={idx} drifted",
                rec.levels,
            );
        }
    }

    // Repeated identical-size computes across many distinct panels reuse the single O(1) slot
    // with zero capacity growth.
    reused.begin_frame();
    reused.compute(100, &medium_rec, viewport, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 6)
    });
    let bytes_after_warm = reused.retained_bytes();
    assert!(bytes_after_warm > 0);
    for phase in 7..15u32 {
        reused.compute(100 + phase, &medium_rec, viewport, &Spawn(1), |x, y| {
            pattern_pixel(x, y, phase)
        });
        assert!(reused.current().valid_for(100 + phase).is_some());
        assert!(reused.current().valid_for(100 + phase - 1).is_none());
    }
    assert_eq!(
        reused.retained_bytes(),
        bytes_after_warm,
        "steady multi-panel backdrop blur computes must stay O(1) without growth",
    );
}

#[test]
fn blur_scratch_trim_unused_hysteresis_idle_drop_and_release_all() {
    let viewport = (384u32, 256u32);
    let large = plan(&blur_instance([8.0, 8.0, 320.0, 200.0], 20.0), viewport).expect("large plan");
    let small = plan(&blur_instance([8.0, 8.0, 48.0, 32.0], 3.0), viewport).expect("small plan");

    let mut scratch = BlurScratch::default();
    scratch.begin_frame();
    scratch.compute(1, &large, viewport, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 0)
    });
    scratch.compute(2, &large, viewport, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 1)
    });
    let burst_bytes = scratch.retained_bytes();
    assert!(burst_bytes > 0);

    // First trim closes the burst window while retaining burst peaks.
    scratch.trim_unused();
    assert!(scratch.retained_bytes() > 0);

    // Next active window runs only one small blur: trim_unused shrinks via 2× hysteresis.
    scratch.begin_frame();
    scratch.compute(1, &small, viewport, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 2)
    });
    scratch.trim_unused();
    let shrunk_bytes = scratch.retained_bytes();
    assert!(
        shrunk_bytes > 0 && shrunk_bytes < burst_bytes,
        "expected 2× shrink: {shrunk_bytes} vs {burst_bytes}",
    );

    // Another active window with no dirty blur (only begin_frame, no compute) drops everything.
    scratch.begin_frame();
    scratch.trim_unused();
    assert_eq!(scratch.retained_bytes(), 0);

    // Rest release_all drops immediately to zero bytes.
    scratch.begin_frame();
    scratch.compute(1, &small, viewport, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 3)
    });
    assert!(scratch.retained_bytes() > 0);
    scratch.release_all();
    assert_eq!(scratch.retained_bytes(), 0);
}

#[test]
fn blur_scratch_caps_oversized_buffers_above_1mib_and_keeps_panel_blurs_warm() {
    let mut scratch = BlurScratch::default();

    // 1. Normal modal/panel blur (< 1 MiB at 8 B/texel) stays warm across compute() and end_frame().
    let panel_vp = (320u32, 240u32);
    let panel_rec = plan(&blur_instance([16.0, 16.0, 160.0, 120.0], 8.0), panel_vp).expect("panel");
    scratch.begin_frame();
    scratch.compute(7, &panel_rec, panel_vp, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 0)
    });
    assert!(scratch.current().valid_for(7).is_some());
    scratch.end_frame();
    assert!(scratch.current().valid_for(7).is_some());
    assert!(scratch.retained_bytes() > 0);

    // 2. Oversized blur whose half-res level (> 1 MiB, > 131,072 [u16; 4] texels) exceeds
    // MAX_RETAINED_BLUR_BUF_BYTES releases intermediates right after compute() while keeping the
    // output slot valid for compositing, then releases the oversized output slot on end_frame().
    let huge_vp = (1152u32, 1024u32);
    let huge_rec = plan(&blur_instance([0.0, 0.0, 1152.0, 1024.0], 4.0), huge_vp).expect("huge");
    assert!(
        (huge_rec.size[0] as usize) * (huge_rec.size[1] as usize) > super::MAX_RETAINED_BLUR_TEXELS,
        "huge blur level 0 must exceed 1 MiB texel cap",
    );
    scratch.begin_frame();
    scratch.compute(9, &huge_rec, huge_vp, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 1)
    });
    assert!(
        scratch
            .down
            .iter()
            .all(|l| l.px.capacity() <= super::MAX_RETAINED_BLUR_TEXELS),
        "down levels > 1 MiB must release immediately after compute",
    );
    assert!(
        scratch.current().valid_for(9).is_some(),
        "output slot must remain valid for raster compositing until end_frame()",
    );
    scratch.end_frame();
    assert!(
        scratch.current().valid_for(9).is_none(),
        "oversized output slot must invalidate on end_frame()",
    );
    assert!(
        scratch.current.blurred.up.px.capacity() <= super::MAX_RETAINED_BLUR_TEXELS,
        "output slot > 1 MiB must release on end_frame()",
    );
}

#[test]
fn packed_f16_levels_match_scalar_f16_bit_for_bit_and_sync_cpu_blur_gauge() {
    use super::super::raster::{f16, f16_bits_to_f32x4, f32_to_f16_bits_rtz, f32x4_to_f16_bits};

    let samples: &[[f32; 4]] = &[
        [0.0, -0.0, 1.0, -1.0],
        [0.123_456_79, -0.246_913_58, 1.750_123, 12.345_678],
        [6.103_515_6e-5, 3.051_757_8e-5, 5.960_464_5e-8, 2.0e-8],
        [-6.103_515_6e-5, -3.051_757_8e-5, -5.960_464_5e-8, -2.0e-8],
        [1.0 + 1.0 / 2048.0, -(1.0 + 1.0 / 2048.0), 0.500_244_14, 65504.0],
    ];
    for &v in samples {
        let packed = f32x4_to_f16_bits(v);
        assert_eq!(packed, v.map(f32_to_f16_bits_rtz), "F16C/scalar pack mismatch for {v:?}");
        let unpacked = f16_bits_to_f32x4(packed);
        assert_eq!(
            unpacked.map(f32::to_bits),
            v.map(f16).map(f32::to_bits),
            "packed binary16 roundtrip must be 0-ULP identical to f16 for {v:?}",
        );
    }

    assert_eq!(super::CPU_BLUR_GAUGE.kind(), procwatch::GaugeKind::Heap);
    let viewport = (320u32, 240u32);
    let panel = plan(&blur_instance([16.0, 16.0, 160.0, 120.0], 8.0), viewport).expect("panel");
    {
        let mut scratch = BlurScratch::default();
        scratch.begin_frame();
        scratch.compute(3, &panel, viewport, &Spawn(1), |x, y| pattern_pixel(x, y, 0));
        scratch.end_frame();
        if procwatch::gauges_enabled() {
            assert_eq!(
                scratch.gauge.bytes(),
                scratch.retained_bytes(),
                "end_frame() must sync CPU_BLUR_GAUGE lease to retained bytes",
            );
            assert!(super::CPU_BLUR_GAUGE.get() >= scratch.retained_bytes() as i64);
        }
        scratch.trim_unused();
        if procwatch::gauges_enabled() {
            assert_eq!(scratch.gauge.bytes(), scratch.retained_bytes());
        }
        scratch.release_all();
        if procwatch::gauges_enabled() {
            assert_eq!(scratch.gauge.bytes(), 0);
        }
        // Re-populate then drop to verify RAII Lease cleanup without underflow.
        scratch.begin_frame();
        scratch.compute(4, &panel, viewport, &Spawn(1), |x, y| pattern_pixel(x, y, 1));
        scratch.end_frame();
        if procwatch::gauges_enabled() {
            assert!(scratch.gauge.bytes() > 0);
        }
    }
    assert!(super::CPU_BLUR_GAUGE.get() >= 0);
}

#[test]
fn blur_scoped_tile_partitioning_matches_single_thread_and_partial_updates() {
    use super::super::{CpuPainter, Scene, Target, paint};
    use crate::pixels::ImageAtlas;
    use crate::render::KIND_RECT;
    use crate::text::Atlas;

    let size = (512u32, 320u32); // 8x10 = 80 tiles
    let stride = size.0 as usize * 4;
    let clear = [0.06, 0.08, 0.12, 1.0];
    let rect = |r: [f32; 4], fill: [f32; 4]| Instance {
        rect: r,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };

    let build_scene = |badge_color: [f32; 4], bg_color: [f32; 4], extra_blurs: bool| -> Vec<Instance> {
        let mut out = vec![rect([0.0, 0.0, 512.0, 320.0], clear)];
        // High-contrast striped background across the full viewport.
        for col in 0..32u32 {
            let fill = if col % 2 == 0 { bg_color } else { [0.16, 0.24, 0.42, 1.0] };
            out.push(rect([col as f32 * 16.0, 0.0, 16.0, 320.0], fill));
        }
        // Small 40x35 floating BackdropBlur ("pill") touching only a handful of tiles.
        out.push(blur_instance([220.0, 240.0, 40.0, 35.0], 6.0));
        out.push(rect([220.0, 240.0, 40.0, 35.0], [0.22, 0.26, 0.34, 0.45]));
        if extra_blurs {
            // Second overlapping blur + third disjoint blur in top-right corner.
            out.push(blur_instance([248.0, 248.0, 44.0, 36.0], 5.0));
            out.push(rect([248.0, 248.0, 44.0, 36.0], [0.35, 0.18, 0.20, 0.35]));
            out.push(blur_instance([424.0, 16.0, 64.0, 40.0], 4.0));
            out.push(rect([424.0, 16.0, 64.0, 40.0], [0.15, 0.32, 0.28, 0.40]));
        }
        // Post-blur foreground overlays on non-blur tiles (top-left) and over the blur pill.
        out.push(rect([12.0, 12.0, 96.0, 40.0], badge_color));
        out.push(rect([230.0, 250.0, 20.0, 15.0], [0.95, 0.85, 0.20, 1.0]));
        out
    };

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(4);
    let mut live_buf = vec![0u8; stride * size.1 as usize];

    let frames = [
        ([0.85, 0.20, 0.25, 1.0], [0.78, 0.32, 0.18, 1.0], false), // frame 0: full frame, single small blur
        ([0.20, 0.85, 0.40, 1.0], [0.78, 0.32, 0.18, 1.0], false), // frame 1: dirty ONLY non-blur top-left tiles
        ([0.20, 0.85, 0.40, 1.0], [0.22, 0.65, 0.82, 1.0], false), // frame 2: dirty blur + non-blur tiles
        ([0.90, 0.55, 0.15, 1.0], [0.22, 0.65, 0.82, 1.0], true),  // frame 3: cascading + disjoint blurs
        ([0.35, 0.30, 0.90, 1.0], [0.22, 0.65, 0.82, 1.0], true),  // frame 4: non-blur edit with 3 blurs live
    ];

    for (idx, &(badge, bg, extra)) in frames.iter().enumerate() {
        let insts = build_scene(badge, bg, extra);
        let scene = Scene::new(&insts, &atlas, &images, size, clear).srgb_blend(true);
        painter
            .paint(&scene, &mut Target::new(&mut live_buf, size.0, size.1))
            .expect("live painter paint");

        let mut ref_1 = vec![0u8; stride * size.1 as usize];
        let mut ref_4 = vec![0u8; stride * size.1 as usize];
        paint(&scene, &mut Target::new(&mut ref_1, size.0, size.1), 1).expect("1-thread ref");
        paint(&scene, &mut Target::new(&mut ref_4, size.0, size.1), 4).expect("4-thread ref");
        assert_eq!(ref_4, ref_1, "frame {idx}: 4-thread blur-scoped raster diverged from 1-thread");
        assert_eq!(live_buf, ref_1, "frame {idx}: incremental CpuPainter diverged from 1-thread ref");
    }
}

#[test]
fn byte_to_unorm_matches_runtime_division_bit_for_bit() {
    for b in 0u8..=255 {
        assert_eq!(
            super::BYTE_TO_UNORM[b as usize].to_bits(),
            (b as f32 / 255.0).to_bits(),
            "BYTE_TO_UNORM[{b}] drifted from runtime division",
        );
    }
}

fn synthetic_blurred(w: u32, h: u32, origin: [f32; 2]) -> super::Blurred {
    use super::super::raster::f32x4_to_f16_bits;

    let alphas = [0.0f32, 0.25, 0.5, 0.75, 0.99, 1.0];
    let mut px = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let rgba = if y % 4 == 0 && x % 2 == 0 {
                // Exact 0 and 2/255 pair hits the fx = 0.25 rounding midpoint on odd widths.
                [0.0, 0.5, 0.25, 0.5]
            } else if y % 4 == 0 {
                [2.0 / 255.0, 0.5, 0.75, 1.0]
            } else {
                let a = alphas[((x * 5 + y * 3) as usize) % alphas.len()];
                let r = a * (((x * 37 + y * 13 + 7) % 101) as f32 / 100.0);
                let g = a * (((x * 19 + y * 41 + 3) % 101) as f32 / 100.0);
                let b = a * (((x * 29 + y * 17 + 11) % 101) as f32 / 100.0);
                [r, g, b, a]
            };
            px.push(f32x4_to_f16_bits(rgba));
        }
    }
    super::Blurred {
        up: super::Level { w, h, px, peak_px: (w * h) as usize },
        place: [origin[0], origin[1], w as f32 * 2.0, h as f32 * 2.0],
    }
}

#[test]
fn blurred_row_matches_level_sample_zero_ulp_for_non_pow2_extents() {
    assert!(super::BlurredRow::new(&super::Blurred::default(), 0.5).is_none());

    for &w in &[1u32, 2, 3, 5, 7, 13, 14, 24, 31, 48, 49, 64] {
        for &h in &[1u32, 3, 7] {
            for &origin in &[[0.0f32, 0.0], [10.0, 4.0], [10.75, 2.25]] {
                let b = synthetic_blurred(w, h, origin);
                let max_x = (w as i32) * 2 + 12;
                let max_y = (h as i32) * 2 + 6;
                for y in -2..=max_y {
                    let py = y as f32 + 0.5;
                    let mut row = super::BlurredRow::new(&b, py).expect("non-empty blurred");
                    for x in -2..=max_x {
                        let px = x as f32 + 0.5;
                        let uv = [(px - b.place[0]) / b.place[2], (py - b.place[1]) / b.place[3]];
                        let got = row.sample(px);
                        let want = b.up.sample(uv);
                        assert_eq!(
                            got.map(f32::to_bits),
                            want.map(f32::to_bits),
                            "BlurredRow drifted at w={w} h={h} origin={origin:?} ({px}, {py})",
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn backdrop_interior_rejects_degenerate_and_non_finite_rects() {
    assert!(super::interior(&blur_instance([4.0, 4.0, 20.0, 16.0], 4.0)).is_some());
    for rect in [
        [4.0, 4.0, 0.0, 16.0],
        [4.0, 4.0, 20.0, 0.0],
        [4.0, 4.0, -5.0, 16.0],
        [f32::NAN, 4.0, 20.0, 16.0],
        [4.0, 4.0, f32::INFINITY, 16.0],
        [f32::MAX, 0.0, f32::MAX, 16.0],
    ] {
        assert!(super::interior(&blur_instance(rect, 4.0)).is_none(), "rect={rect:?}");
    }
    for radii in [[f32::NAN, 0.0, 0.0, 0.0], [0.0, f32::NEG_INFINITY, 0.0, 0.0]] {
        let inst = Instance { radii, ..blur_instance([4.0, 4.0, 20.0, 16.0], 4.0) };
        assert!(super::interior(&inst).is_none(), "radii={radii:?}");
    }
}

#[test]
fn backdrop_segments_match_scalar_oracle_across_geometry_clips_filters_and_depths() {
    use super::super::Scene;
    use super::super::bin::Bins;
    use super::super::blend::lerp_rgba;
    use super::super::raster::{f16x4, run_backdrop_tile_test};
    use super::super::shade::Clip;
    use crate::color_matrix::ColorMatrix;
    use crate::pixels::ImageAtlas;
    use crate::render::{BACKDROP_FILTER_PARAM, BackdropFilterDraw, pack_clip_radii, pack_fade};
    use crate::text::Atlas;

    let (w, h) = (64u32, 32u32);
    let slot = super::BlurredSlot {
        valid: true,
        instance: 0,
        blurred: synthetic_blurred(31, 15, [0.0, 0.0]),
    };
    let mut seed_bgra = vec![0u8; (w * h * 4) as usize];
    for (idx, byte) in seed_bgra.iter_mut().enumerate() {
        *byte = ((idx * 53 + 17) & 0xff) as u8;
    }
    let seed_layer: Vec<[f32; 4]> = (0..(w * h) as usize)
        .map(|idx| {
            f16x4([
                ((idx * 17 + 11) % 256) as f32 / 255.0,
                ((idx * 31 + 23) % 256) as f32 / 255.0,
                ((idx * 43 + 5) % 256) as f32 / 255.0,
                0.75,
            ])
        })
        .collect();

    let clip_r = [6.0, 4.0, 56.0, 28.0];
    let clip_f = [4.0, 2.0, 60.0, 30.0];
    let mut combo_fade = pack_fade([0.0, 9.0, 0.0, 9.0], clip_r, clip_r);
    combo_fade[3] = pack_clip_radii(clip_r, [8.0; 4]);
    let shapes: &[(&str, [f32; 4], [f32; 4], [f32; 4], [u32; 4])] = &[
        ("sharp", [4.0, 3.0, 52.0, 24.0], [0.0; 4], NO_CLIP, [0; 4]),
        ("round-uniform", [4.0, 3.0, 52.0, 24.0], [8.0; 4], NO_CLIP, [0; 4]),
        ("round-asym", [4.0, 3.0, 52.0, 24.0], [10.0, 4.0, 12.0, 6.0], NO_CLIP, [0; 4]),
        ("cont-uniform", [4.0, 3.0, 52.0, 24.0], [-8.0; 4], NO_CLIP, [0; 4]),
        ("cont-midline", [4.0, 3.0, 52.0, 25.0], [-12.5, 0.0, -6.0, 0.0], NO_CLIP, [0; 4]),
        ("mixed-radii", [4.0, 3.0, 52.0, 24.0], [0.0, -12.0, 7.0, -4.0], NO_CLIP, [0; 4]),
        ("fractional", [5.3, 4.7, 46.4, 19.2], [5.5, 3.25, -4.5, 2.0], NO_CLIP, [0; 4]),
        ("clip-round-pos", [2.0, 1.0, 58.0, 28.0], [0.0; 4], clip_r, [0, 0, 0, pack_clip_radii(clip_r, [9.0; 4])]),
        ("clip-round-neg", [2.0, 1.0, 58.0, 28.0], [0.0; 4], clip_r, [0, 0, 0, pack_clip_radii(clip_r, [-8.0; 4])]),
        ("scroll-fade-v", [2.0, 1.0, 58.0, 28.0], [4.0; 4], clip_f, pack_fade([0.0, 9.0, 0.0, 9.0], clip_f, clip_f)),
        ("scroll-fade-4", [2.0, 1.0, 58.0, 28.0], [4.0; 4], clip_f, pack_fade([8.0, -9.0, 6.0, 7.0], clip_f, clip_f)),
        ("clip-round-fade", [2.0, 1.0, 58.0, 28.0], [4.0; 4], clip_r, combo_fade),
    ];
    let opacities = [0.0f32, 0.5 / 255.0, 0.001, 1.0 / 255.0, 0.37, 254.6 / 255.0, 1.0];
    let filters = [
        None,
        Some(ColorMatrix::saturate(1.4).then(ColorMatrix::brightness(0.9))),
        Some(ColorMatrix::sepia(0.8)),
    ];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let norm = |v: f32| if v == 0.0 { 0u32 } else { v.to_bits() };

    for &(label, rect, radii, clip_rect, fade) in shapes {
        for &opacity in &opacities {
            for &filter in &filters {
                for &srgb_blend in &[true, false] {
                    if filter.is_none() && !srgb_blend {
                        continue;
                    }
                    let inst = Instance {
                        rect,
                        radii,
                        fill: [0.0, 0.0, 0.0, opacity],
                        params: [4.0, KIND_BACKDROP_BLUR, if filter.is_some() { BACKDROP_FILTER_PARAM } else { 0.0 }, 1.0],
                        clip: clip_rect,
                        fade,
                        ..Instance::zeroed()
                    };
                    let insts = [inst];
                    let filter_draws = filter.map(|m| [BackdropFilterDraw::new(0, m)]);
                    let mut scene = Scene::new(&insts, &atlas, &images, (w, h), [0.0; 4]).srgb_blend(srgb_blend);
                    if let Some(ref draws) = filter_draws {
                        scene = scene.backdrop_filters(draws);
                    }
                    let bins = Bins::of(&scene);
                    let clip = Clip::of(&inst);

                    let mut want_bgra = seed_bgra.clone();
                    let mut want_layer = seed_layer.clone();
                    for y in 0..h {
                        for x in 0..w {
                            let (col, cov) = super::composite(
                                &slot.blurred, &inst, &clip, [x as f32 + 0.5, y as f32 + 0.5], filter, srgb_blend,
                            );
                            if cov > 0.0 {
                                let idx = (y * w + x) as usize;
                                if cov * 255.0 > 0.5 {
                                    lerp_rgba(&mut want_bgra[idx * 4..idx * 4 + 4], col, cov);
                                }
                                let d = &mut want_layer[idx];
                                let src = f16x4(col.map(|v| v * cov));
                                let keep = 1.0 - cov;
                                *d = f16x4(std::array::from_fn(|ch| src[ch] + d[ch] * keep));
                            }
                        }
                    }

                    let mut got_bgra = seed_bgra.clone();
                    let (rep0, cap0) = run_backdrop_tile_test(&scene, &bins, &slot, 0, &mut got_bgra, None, 16);
                    assert!(cap0 >= 16, "{label} opacity={opacity}: depth 0 dropped Scratch::segs");
                    assert_eq!(got_bgra, want_bgra, "{label} opacity={opacity} srgb={srgb_blend} depth 0 drifted");
                    if label == "sharp" && opacity == 1.0 && filter.is_none() {
                        assert!(rep0.span_px > 0, "sharp interior must take span fast path");
                    }
                    if label == "sharp" && opacity == 0.5 / 255.0 && filter.is_none() {
                        assert_eq!(got_bgra, seed_bgra, "steps(cov) == 0 must skip depth 0 writes");
                    }

                    let mut scratch_bgra = seed_bgra.clone();
                    let mut got_layer = seed_layer.clone();
                    let (_, cap1) = run_backdrop_tile_test(
                        &scene, &bins, &slot, 0, &mut scratch_bgra, Some(&mut got_layer), 16,
                    );
                    assert!(cap1 >= 16, "{label} opacity={opacity}: depth 1 dropped Scratch::segs");
                    for (px_idx, (got, want)) in got_layer.iter().zip(&want_layer).enumerate() {
                        assert_eq!(
                            got.map(norm),
                            want.map(norm),
                            "{label} opacity={opacity} srgb={srgb_blend} depth 1 px {px_idx} drifted",
                        );
                    }
                    if label == "sharp" && opacity == 0.5 / 255.0 && filter.is_none() {
                        assert_ne!(got_layer, seed_layer, "depth > 0 must not skip sub-half-step cov");
                    }
                }
            }
        }
    }
}

#[test]
fn backdrop_foreground_opaque_rect_culls_occluded_pixels_and_matches_oracle() {
    use super::super::blend::opaque;
    use super::super::{Scene, Target, paint};
    use crate::pixels::ImageAtlas;
    use crate::render::KIND_RECT;
    use crate::text::Atlas;

    let size = (128u32, 64u32);
    let bytes = (size.0 * size.1 * 4) as usize;
    let rect = |r: [f32; 4], fill: [f32; 4]| Instance {
        rect: r,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let mut base = Vec::new();
    for col in 0..16u32 {
        let fill = if col % 2 == 0 { [0.85, 0.15, 0.2, 1.0] } else { [0.1, 0.75, 0.3, 1.0] };
        base.push(rect([col as f32 * 8.0, 0.0, 8.0, 64.0], fill));
    }
    base.push(blur_instance([8.0, 6.0, 112.0, 52.0], 4.0));

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let run = |insts: &[Instance]| {
        let mut buf = vec![0u8; bytes];
        let scene = Scene::new(insts, &atlas, &images, size, [0.0; 4]).srgb_blend(true);
        let rep = paint(&scene, &mut Target::new(&mut buf, size.0, size.1), 1).expect("paint");
        (buf, rep)
    };

    let (base_buf, rep_base) = run(&base);
    assert!(rep_base.span_px > 0);

    // Partial opaque cover spanning all four tiles (32x16 per tile >= MIN_OCCLUDER_PX).
    let partial_fill = [0.2, 0.4, 0.8, 1.0];
    let mut partial = base.clone();
    partial.push(rect([32.0, 16.0, 64.0, 32.0], partial_fill));
    let mut partial_almost = base.clone();
    partial_almost.push(rect([32.0, 16.0, 64.0, 32.0], [0.2, 0.4, 0.8, 254.0 / 255.0]));
    let (partial_buf, rep_partial) = run(&partial);
    let (_, rep_partial_almost) = run(&partial_almost);
    let mut want_partial = base_buf;
    let cover_px = opaque(partial_fill);
    for y in 16..48usize {
        for x in 32..96usize {
            want_partial[(y * 128 + x) * 4..(y * 128 + x) * 4 + 4].copy_from_slice(&cover_px);
        }
    }
    assert_eq!(partial_buf, want_partial, "partial opaque occluder changed rendered pixels");
    assert!(
        rep_partial.span_px < rep_partial_almost.span_px,
        "partial opaque occluder must cull covered blur interior: {} vs {}",
        rep_partial.span_px,
        rep_partial_almost.span_px,
    );

    // Full opaque cover strictly enclosing the blur culls every blur edge and interior pixel.
    let full_fill = [0.15, 0.25, 0.55, 1.0];
    let mut full = base.clone();
    full.push(rect([0.0, 0.0, 128.0, 64.0], full_fill));
    let mut full_almost = base;
    full_almost.push(rect([0.0, 0.0, 128.0, 64.0], [0.15, 0.25, 0.55, 254.0 / 255.0]));
    let (full_buf, rep_full) = run(&full);
    let (_, rep_full_almost) = run(&full_almost);
    let full_px = opaque(full_fill);
    assert!(full_buf.as_chunks::<4>().0.iter().all(|&p| p == full_px));
    assert_eq!(rep_full.shaded_px, 0, "fully occluded blur must shade 0 edge pixels");
    assert!(
        rep_full.span_px < rep_full_almost.span_px,
        "fully occluded blur must cull interior spans: {} vs {}",
        rep_full.span_px,
        rep_full_almost.span_px,
    );
}

#[test]
fn backdrop_clip_boundary_one_ulp_matches_scalar_oracle() {
    use super::super::Scene;
    use super::super::bin::Bins;
    use super::super::blend::lerp_rgba;
    use super::super::raster::{f16x4, f32x4_to_f16_bits, run_backdrop_tile_test};
    use super::super::shade::Clip;
    use crate::pixels::ImageAtlas;
    use crate::render::{pack_clip_radii, pack_fade};
    use crate::text::Atlas;

    let (w, h) = (24u32, 24u32);
    let (bw, bh) = (12u32, 12u32);
    let black = f32x4_to_f16_bits([0.0, 0.0, 0.0, 1.0]);
    let slot = super::BlurredSlot {
        valid: true,
        instance: 0,
        blurred: super::Blurred {
            up: super::Level {
                w: bw,
                h: bh,
                px: vec![black; (bw * bh) as usize],
                peak_px: (bw * bh) as usize,
            },
            place: [0.0, 0.0, w as f32, h as f32],
        },
    };
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let round_h = [3.7, 0.0, 20.0, 24.0];
    let round_v = [0.0, 3.7, 24.0, 20.0];
    let edge_up = f32::from_bits(10.5_f32.to_bits() + 1);
    let fade_h = [edge_up, 0.0, 24.0, 24.0];
    let fade_v = [0.0, edge_up, 24.0, 24.0];
    let cases: &[(&str, [f32; 4], [f32; 4], [u32; 4], (u32, u32))] = &[
        // Enclosing rect: (19, 10) sits inside unpadded `seg.solid` (fast interior span).
        ("round-right-interior", [0.0, 0.0, 24.0, 24.0], round_h, [0, 0, 0, pack_clip_radii(round_h, [4.0; 4])], (19, 10)),
        // Flush right edge: (19, 10) sits in `composite_edge` inside unpadded `seg.whole`.
        ("round-right-edge", [0.0, 0.0, 20.0, 24.0], round_h, [0, 0, 0, pack_clip_radii(round_h, [4.0; 4])], (19, 10)),
        // Transposed bottom edge: (10, 19) sits inside unpadded `seg.solid` via `c[3] - 0.5`.
        ("round-bottom-interior", [0.0, 0.0, 24.0, 24.0], round_v, [0, 0, 0, pack_clip_radii(round_v, [4.0; 4])], (10, 19)),
        // Linear fade edges where `c + 9.0 == 19.5` in f32 yet `(19.5 - c) / 9.0 < 1.0`.
        ("fade-left-interior", [0.0, 0.0, 24.0, 24.0], fade_h, pack_fade([-9.0, 0.0, 0.0, 0.0], fade_h, fade_h), (19, 10)),
        ("fade-top-interior", [0.0, 0.0, 24.0, 24.0], fade_v, pack_fade([0.0, -9.0, 0.0, 0.0], fade_v, fade_v), (10, 19)),
    ];

    for &(label, rect, clip_rect, fade, (probe_x, probe_y)) in cases {
        let inst = Instance {
            rect,
            radii: [0.0; 4],
            fill: [0.0, 0.0, 0.0, 0.5],
            params: [4.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
            clip: clip_rect,
            fade,
            ..Instance::zeroed()
        };
        let insts = [inst];
        let scene = Scene::new(&insts, &atlas, &images, (w, h), [1.0; 4]);
        let bins = Bins::of(&scene);
        let clip = Clip::of(&inst);
        let probe_alpha = clip.alpha([probe_x as f32 + 0.5, probe_y as f32 + 0.5]);
        assert!(
            probe_alpha < 1.0,
            "{label}: probe ({probe_x}, {probe_y}) must have scalar clip.alpha < 1.0, got {probe_alpha:?}",
        );

        let mut want_bgra = vec![255u8; (w * h * 4) as usize];
        let mut want_layer = vec![f16x4([1.0, 1.0, 1.0, 1.0]); (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let (col, cov) = super::composite(
                    &slot.blurred, &inst, &clip, [x as f32 + 0.5, y as f32 + 0.5], None, false,
                );
                if cov > 0.0 {
                    let idx = (y * w + x) as usize;
                    if cov * 255.0 > 0.5 {
                        lerp_rgba(&mut want_bgra[idx * 4..idx * 4 + 4], col, cov);
                    }
                    let d = &mut want_layer[idx];
                    let src = f16x4(col.map(|v| v * cov));
                    let keep = 1.0 - cov;
                    *d = f16x4(std::array::from_fn(|ch| src[ch] + d[ch] * keep));
                }
            }
        }
        let off = ((probe_y * w + probe_x) * 4) as usize;
        assert_eq!(
            &want_bgra[off..off + 4],
            &[128, 128, 128, 255],
            "{label}: oracle at ({probe_x}, {probe_y}) must round to 128, not 127",
        );

        let mut got_bgra = vec![255u8; (w * h * 4) as usize];
        let (rep, _) = run_backdrop_tile_test(&scene, &bins, &slot, 0, &mut got_bgra, None, 0);
        assert!(rep.span_px > 0, "{label}: strict interior must still use the span fast path");
        assert_eq!(
            &got_bgra[off..off + 4],
            &want_bgra[off..off + 4],
            "{label}: probe ({probe_x}, {probe_y}) diverged from scalar oracle",
        );
        assert_eq!(got_bgra, want_bgra, "{label}: depth 0 rect diverged from scalar oracle");

        let mut scratch_bgra = vec![255u8; (w * h * 4) as usize];
        let mut got_layer = vec![f16x4([1.0, 1.0, 1.0, 1.0]); (w * h) as usize];
        let _ = run_backdrop_tile_test(
            &scene, &bins, &slot, 0, &mut scratch_bgra, Some(&mut got_layer), 0,
        );
        for (px_idx, (got, want)) in got_layer.iter().zip(&want_layer).enumerate() {
            assert_eq!(
                got.map(f32::to_bits),
                want.map(f32::to_bits),
                "{label}: depth 1 px {px_idx} diverged from scalar oracle",
            );
        }
    }
}
