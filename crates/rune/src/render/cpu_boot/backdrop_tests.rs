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

    let cases: &[(usize, &Record, u32)] = &[
        (0, &zero_rec, 0),
        (0, &deep_rec, 1),
        (1, &level_two_rec, 2),
        (1, &medium_rec, 3),
        (0, &small_rec, 4),
        (0, &zero_rec, 5),
    ];

    for &(slot, rec, phase) in cases {
        reused.begin_frame();
        reused.compute(slot, rec, viewport, &Spawn(2), |x, y| {
            pattern_pixel(x, y, phase)
        });

        let mut fresh = BlurScratch::default();
        fresh.begin_frame();
        fresh.compute(slot, rec, viewport, &Spawn(1), |x, y| {
            pattern_pixel(x, y, phase)
        });

        let got = reused.results()[slot].get().expect("reused slot populated");
        let expected = fresh.results()[slot].get().expect("fresh slot populated");
        assert_eq!(got.place, expected.place);
        assert_eq!((got.up.w, got.up.h), (expected.up.w, expected.up.h));
        assert_eq!(got.up.px.len(), expected.up.px.len());
        for (idx, (a, b)) in got.up.px.iter().zip(&expected.up.px).enumerate() {
            assert_eq!(
                a.map(f32::to_bits),
                b.map(f32::to_bits),
                "slot={slot} levels={} phase={phase} texel={idx} drifted",
                rec.levels,
            );
        }
    }

    // Repeated identical-size computes must retain stable capacity with zero growth.
    reused.begin_frame();
    reused.compute(0, &medium_rec, viewport, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 6)
    });
    let bytes_after_warm = reused.retained_bytes();
    assert!(bytes_after_warm > 0);
    for phase in 7..11 {
        reused.begin_frame();
        reused.compute(0, &medium_rec, viewport, &Spawn(1), |x, y| {
            pattern_pixel(x, y, phase)
        });
    }
    assert_eq!(
        reused.retained_bytes(),
        bytes_after_warm,
        "steady backdrop blur computes must reuse all buffers without growth",
    );
}

#[test]
fn blur_scratch_trim_unused_hysteresis_idle_drop_and_release_all() {
    let viewport = (384u32, 256u32);
    let large = plan(&blur_instance([8.0, 8.0, 320.0, 200.0], 20.0), viewport).expect("large plan");
    let small = plan(&blur_instance([8.0, 8.0, 48.0, 32.0], 3.0), viewport).expect("small plan");

    let mut scratch = BlurScratch::default();
    scratch.begin_frame();
    scratch.compute(0, &large, viewport, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 0)
    });
    scratch.compute(1, &large, viewport, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 1)
    });
    let burst_bytes = scratch.retained_bytes();
    assert!(burst_bytes > 0);

    // First trim closes the burst window while retaining burst peaks.
    scratch.trim_unused();
    assert!(scratch.retained_bytes() > 0);

    // Next active window runs only one small blur: trim_unused shrinks via 2× hysteresis.
    scratch.begin_frame();
    scratch.compute(0, &small, viewport, &Spawn(1), |x, y| {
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
    scratch.compute(0, &small, viewport, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 3)
    });
    assert!(scratch.retained_bytes() > 0);
    scratch.release_all();
    assert_eq!(scratch.retained_bytes(), 0);
}

#[test]
fn blur_scratch_caps_oversized_buffers_above_4mib_and_keeps_panel_blurs_warm() {
    let mut scratch = BlurScratch::default();

    // 1. Normal modal/panel blur (< 4 MiB) stays warm across compute() and end_frame().
    let panel_vp = (320u32, 240u32);
    let panel_rec = plan(&blur_instance([16.0, 16.0, 160.0, 120.0], 8.0), panel_vp).expect("panel");
    scratch.begin_frame();
    scratch.compute(0, &panel_rec, panel_vp, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 0)
    });
    assert!(scratch.cache.capacity() > 0);
    assert!(scratch.results()[0].get().is_some());
    scratch.end_frame();
    assert!(scratch.results()[0].get().is_some());
    assert!(scratch.retained_bytes() > 0);

    // 2. Oversized blur whose pixel cache (> 4 MiB) and half-res level (> 4 MiB) exceed
    // MAX_RETAINED_BLUR_BUF_BYTES releases intermediates right after compute() while keeping the
    // output slot valid for compositing, then releases the oversized output slot on end_frame().
    let huge_vp = (1152u32, 1024u32);
    let huge_rec = plan(&blur_instance([0.0, 0.0, 1152.0, 1024.0], 4.0), huge_vp).expect("huge");
    scratch.begin_frame();
    scratch.compute(0, &huge_rec, huge_vp, &Spawn(1), |x, y| {
        pattern_pixel(x, y, 1)
    });
    assert_eq!(
        scratch.cache.capacity(),
        0,
        "cache > 4 MiB must release immediately after compute"
    );
    assert!(
        scratch
            .down
            .iter()
            .all(|l| l.px.capacity() <= super::MAX_RETAINED_BLUR_TEXELS),
        "down levels > 4 MiB must release immediately after compute",
    );
    assert!(
        scratch.results()[0].get().is_some(),
        "output slot must remain valid for raster compositing until end_frame()",
    );
    scratch.end_frame();
    assert!(
        scratch
            .results()
            .iter()
            .all(|s| s.blurred.up.px.capacity() <= super::MAX_RETAINED_BLUR_TEXELS),
        "output slots > 4 MiB must release on end_frame()",
    );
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
