//! GPU tiled `El::cache` parity, LRU eviction, budget fallback, and over-budget routing tests.

use super::*;

#[test]
fn gpu_tiled_el_cache_matches_uncached_across_seam_and_reuses_on_scroll() {
    const W: u32 = 640;
    const H: u32 = 640;
    fn view(&(cached, scroll_y): &(bool, f32), _: &mut crate::Cx<(bool, f32)>) -> crate::El {
        let mut sheet = crate::el()
            .absolute(0.0, -scroll_y)
            .size(640.0, 6000.0)
            .motion(crate::Spring::NONE)
            .opacity(0.75)
            .fill(crate::Color { r: 0.15, g: 0.25, b: 0.45, a: 1.0 })
            // Spans the vertical x=512 tile seam and horizontal y=512 tile seam.
            .child(crate::el().absolute(480.0, 480.0).size(80.0, 80.0).fill(crate::Color { r: 0.9, g: 0.3, b: 0.1, a: 1.0 }))
            // Overlapping translucent rect verifying single-pass group opacity across seams.
            .child(crate::el().absolute(496.0, 496.0).size(48.0, 48.0).fill(crate::Color { r: 0.1, g: 0.85, b: 0.4, a: 0.5 }))
            // Band in row 2 (y = 1024..1536) revealed on scroll.
            .child(crate::el().absolute(20.0, 1050.0).size(600.0, 120.0).fill(crate::Color { r: 0.95, g: 0.8, b: 0.1, a: 1.0 }));
        if cached {
            sheet = sheet.cache();
        }
        crate::el()
            .size(W as f32, H as f32)
            .fill(crate::Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 })
            .child(sheet)
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let out_cached = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let out_ref = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let mut renderer = Renderer::new(&gpu.device, fmt);
    let mut ref_renderer = Renderer::new(&gpu.device, fmt);

    let mut rt = crate::Runtime::new((true, 0.0), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    let mut rt_ref = crate::Runtime::new((false, 0.0), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    rt.set_srgb_blend(true);
    rt_ref.set_srgb_blend(true);

    // Frame 1: cold 640x6000 cached layer (642x6002 with 1 px rect AA pad) in 640x640 viewport
    // -> 2x2 = 4 tiles: 512x512 + 130x512 (rounded to 192x512 64-px bucket) per row.
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    assert!(
        renderer.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })),
        "oversized cache must use Disposition::Tiled: {:?}",
        renderer.layers_fx().planner.dispositions,
    );
    let s1 = renderer.layer_stats();
    let row_bytes = (512u64 + 192) * 512 * 4;
    assert_eq!(s1.targets, 4);
    assert_eq!(s1.bytes, 2 * row_bytes, "must allocate only visible 2x2 tiles");
    assert_eq!(s1.extra_passes, 4);

    // Pixel parity vs uncached reference, including directly across x=511/512 and y=511/512 seams.
    rt_ref.frame(0.0);
    ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_ref, &mut rt_ref);
    let px_c = out_cached.read(&gpu.device);
    let px_r = out_ref.read(&gpu.device);
    for y in [10u32, 490, 511, 512, 520, 620] {
        for x in [10u32, 490, 511, 512, 520, 620] {
            let at = ((y * W + x) * 4) as usize;
            for c in 0..4 {
                assert!(
                    px_c[at + c].abs_diff(px_r[at + c]) <= 2,
                    "seam/parity mismatch at ({x},{y}) ch={c}: tiled={} ref={}",
                    px_c[at + c],
                    px_r[at + c],
                );
            }
        }
    }

    // Frame 2: warm static frame hits all 4 tiles with zero GPU raster passes & elides children.
    let allocs_after_f1 = s1.allocations;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let (_, _, _, elided) = find_cache_marker(&rt.instances).expect("marker present");
    assert!(elided, "warm tiled frame must elide subtree");
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    assert_eq!(renderer.layer_stats().allocations, allocs_after_f1);

    // Frame 3: small scroll inside rows 0..2 reuses all 4 tiles with zero raster passes.
    rt.update(|s, tx| { s.1 = 100.0; tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    assert_eq!(renderer.layer_stats().allocations, allocs_after_f1);

    // Frame 4: scroll revealing row 2 (y = 1023..1535) rasterizes ONLY the 2 new row-2 tiles.
    rt.update(|s, tx| { s.1 = 450.0; tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    let s4 = renderer.layer_stats();
    assert_eq!(s4.extra_passes, 2, "only row 2 (2 tiles) should rasterize");
    assert_eq!(s4.targets, 6);
    assert_eq!(s4.bytes, 3 * row_bytes);

    rt_ref.update(|s, tx| { s.1 = 450.0; tx.motion(crate::Spring::NONE); });
    rt_ref.frame(1.0 / 60.0);
    ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_ref, &mut rt_ref);
    let px_c4 = out_cached.read(&gpu.device);
    let px_r4 = out_ref.read(&gpu.device);
    let band_at = ((610 * W + 100) * 4) as usize; // world y = 1060 inside yellow row-2 band
    for c in 0..4 {
        assert!(
            px_c4[band_at + c].abs_diff(px_r4[band_at + c]) <= 2,
            "row-2 band mismatch ch={c}: tiled={} ref={}",
            px_c4[band_at + c],
            px_r4[band_at + c],
        );
    }
}

#[test]
fn gpu_tiled_el_cache_evicts_lru_and_recycles_within_tight_budget() {
    // 500x12000 expands to 502x12002 with 1 px `GROW_RECT_PAD`, fitting in a single 512x512
    // column/row tile bucket per 512 px scroll step inside the 500x500 viewport.
    const W: u32 = 500;
    const H: u32 = 500;
    fn view(scroll_y: &f32, _: &mut crate::Cx<f32>) -> crate::El {
        crate::el().size(W as f32, H as f32).child(
            crate::el()
                .absolute(0.0, -*scroll_y)
                .size(W as f32, 12_000.0)
                .motion(crate::Spring::NONE)
                .cache()
                .fill(crate::Color { r: 0.2, g: 0.5, b: 0.8, a: 1.0 }),
        )
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let out = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let mut renderer = Renderer::new(&gpu.device, fmt);
    let budget = 3 * 512 * 512 * 4; // 3 full SDR tiles max (3 MiB)
    renderer.set_cache_budget(budget);
    let mut rt = crate::Runtime::new(0.0f32, view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    rt.set_srgb_blend(true);

    let mut allocs_at_cap = 0u64;
    for row in 0..6u32 {
        rt.update(|y, tx| { *y = (row * 512) as f32; tx.motion(crate::Spring::NONE); });
        rt.frame(1.0 / 60.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
        assert!(
            renderer.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })),
            "row {row}: oversized cache must use Disposition::Tiled",
        );
        let stats = renderer.layer_stats();
        assert!(stats.bytes <= budget, "row {row}: bytes {} exceeded budget {budget}", stats.bytes);
        assert!(stats.targets <= 3, "row {row}: targets {} exceeded 3", stats.targets);
        if row == 2 {
            allocs_at_cap = stats.allocations;
        } else if row > 2 {
            assert_eq!(
                stats.allocations, allocs_at_cap,
                "row {row}: scrolling past budget must recycle exact 512x512 tile textures with zero new allocations",
            );
        }
    }
}

#[test]
fn gpu_tiled_el_cache_falls_back_when_visible_tiles_exceed_budget() {
    const W: u32 = 512;
    const H: u32 = 800; // requires 2 rows = 2 MiB at 4 B/px SDR
    fn view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        crate::el().size(W as f32, H as f32).child(
            crate::el()
                .size(512.0, 8000.0)
                .cache()
                .fill(crate::Color { r: 0.7, g: 0.2, b: 0.3, a: 1.0 }),
        )
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let out = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let mut renderer = Renderer::new(&gpu.device, fmt);
    renderer.set_cache_budget(512 * 512 * 4); // 1 MiB < 2 MiB needed for visible tiles
    let mut rt = crate::Runtime::new((), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    rt.set_srgb_blend(true);

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out, &mut rt);
    assert!(
        !renderer.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })),
        "over-budget visible tile set must fall back cleanly",
    );
    assert!(rt.text.atlas.resident_caches.is_empty());
    assert!(rt.text.atlas.resident_cache_tiles.is_empty());
    let px = out.read(&gpu.device);
    let mid = ((600 * W + 256) * 4) as usize;
    assert_eq!(px[mid + 3], 255, "fallback must still draw visible lower pixels");
    assert!(px[mid + 2] > px[mid + 1], "fallback must preserve red-dominant BGRA fill");
}

#[test]
fn subpixel_phase_hashing_applies_to_4096_or_smaller_tileable_el_cache() {
    fn view(&(ox, oy): &(f32, f32), _: &mut crate::Cx<(f32, f32)>) -> crate::El {
        crate::el().size(1600.0, 1200.0).child(
            crate::el()
                .absolute(ox, oy)
                .size(1600.0, 3000.0)
                .motion(crate::Spring::NONE)
                .pixel_snap(false)
                .cache()
                .fill(crate::Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 })
                .child(
                    crate::el()
                        .absolute(16.0, 520.0)
                        .size(120.0, 80.0)
                        .fill(crate::Color { r: 0.9, g: 0.2, b: 0.1, a: 1.0 }),
                ),
        )
    }

    let mut rt = crate::Runtime::new((0.0f32, 0.0f32), view, (1600.0, 1200.0), crate::Env::new(true, 1.0));
    rt.frame(0.0);
    let (_, _, sig_zero, _) = find_cache_marker(&rt.instances).expect("1600x3000 cache marker");

    rt.update(|p, tx| { *p = (-12.0, -250.0); tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    let (_, _, sig_int, _) = find_cache_marker(&rt.instances).expect("after int scroll");
    assert_eq!(sig_int, sig_zero, "integer scroll must preserve <= 4096 px tileable signature");

    rt.update(|p, tx| { *p = (-12.0, -250.5); tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    let (_, _, sig_frac_y, _) = find_cache_marker(&rt.instances).expect("after frac y");
    assert_ne!(sig_frac_y, sig_zero, "fractional Y phase must change <= 4096 px tileable signature");

    rt.update(|p, tx| { *p = (-12.0, -512.5); tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    let (_, _, sig_same_phase, _) = find_cache_marker(&rt.instances).expect("after same-phase scroll");
    assert_eq!(sig_same_phase, sig_frac_y, "integer step at same fractional phase must preserve signature");

    rt.update(|p, tx| { *p = (-12.25, -250.0); tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    let (_, _, sig_frac_x, _) = find_cache_marker(&rt.instances).expect("after frac x");
    assert_ne!(sig_frac_x, sig_zero, "fractional X phase must change <= 4096 px tileable signature");
}

#[test]
fn gpu_over_budget_2048_to_4096_panes_route_to_tiled_within_default_sdr_budget() {
    const W: u32 = 1600;
    const H: u32 = 1200;
    const DEFAULT_SDR_BUDGET: u64 = 16 * 1024 * 1024;
    fn view(&(cached, pane_w, pane_h, scroll_y): &(bool, f32, f32, f32), _: &mut crate::Cx<(bool, f32, f32, f32)>) -> crate::El {
        let mut sheet = crate::el()
            .absolute(0.0, -scroll_y)
            .size(pane_w, pane_h)
            .motion(crate::Spring::NONE)
            .opacity(0.8)
            .fill(crate::Color { r: 0.14, g: 0.24, b: 0.44, a: 1.0 })
            .child(crate::el().absolute(480.0, 480.0).size(80.0, 80.0).fill(crate::Color { r: 0.9, g: 0.3, b: 0.1, a: 1.0 }))
            .child(crate::el().absolute(496.0, 496.0).size(48.0, 48.0).fill(crate::Color { r: 0.1, g: 0.85, b: 0.4, a: 0.5 }))
            .child(crate::el().absolute(40.0, 1600.0).size(600.0, 120.0).fill(crate::Color { r: 0.95, g: 0.8, b: 0.1, a: 1.0 }));
        if cached {
            sheet = sheet.cache();
        }
        crate::el()
            .size(W as f32, H as f32)
            .fill(crate::Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 })
            .child(sheet)
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let out_cached = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let out_ref = crate::render::Offscreen::with_format(&gpu.device, W, H, fmt);
    let mut renderer = Renderer::new(&gpu.device, fmt);
    let mut ref_renderer = Renderer::new(&gpu.device, fmt);
    assert_eq!(renderer.cache_budget(), DEFAULT_SDR_BUDGET);

    // 1. 1600x3000 (4.8M px, 19.09 MiB monolithic > 16 MiB) in 1600x1200 viewport -> Tiled (9.75 MiB).
    let mut rt = crate::Runtime::new((true, 1600.0, 3000.0, 0.0), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    let mut rt_ref = crate::Runtime::new((false, 1600.0, 3000.0, 0.0), view, (W as f32, H as f32), crate::Env::new(true, 1.0));
    rt.set_srgb_blend(true);
    rt_ref.set_srgb_blend(true);

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    assert!(
        renderer.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })),
        "1600x3000 pane must route to Disposition::Tiled: {:?}",
        renderer.layers_fx().planner.dispositions,
    );
    let s1 = renderer.layer_stats();
    assert!(s1.bytes <= DEFAULT_SDR_BUDGET, "1600x3000 tiles {} exceeded 16 MiB", s1.bytes);
    assert!(s1.targets <= MAX_RETAINED_TARGETS);
    assert_eq!(s1.targets, 12);
    assert_eq!(s1.extra_passes, 12);

    rt_ref.frame(0.0);
    ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_ref, &mut rt_ref);
    let px_c = out_cached.read(&gpu.device);
    let px_r = out_ref.read(&gpu.device);
    for y in [10u32, 490, 511, 512, 520, 1100] {
        for x in [10u32, 490, 511, 512, 520, 1550] {
            let at = ((y * W + x) * 4) as usize;
            for c in 0..4 {
                assert!(
                    px_c[at + c].abs_diff(px_r[at + c]) <= 2,
                    "1600x3000 parity mismatch at ({x},{y}) ch={c}: tiled={} ref={}",
                    px_c[at + c],
                    px_r[at + c],
                );
            }
        }
    }

    // Warm unchanged frame elides children with zero raster passes or allocations.
    let allocs_f1 = s1.allocations;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(find_cache_marker(&rt.instances).expect("marker").3, "warm tiled 1600x3000 must elide");
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    assert_eq!(renderer.layer_stats().allocations, allocs_f1);

    // Scrolling into row 3 rasterizes only the 4 newly visible tiles and stays <= 16 MiB.
    rt.update(|s, tx| { s.3 = 600.0; tx.motion(crate::Spring::NONE); });
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_cached, &mut rt);
    let s3 = renderer.layer_stats();
    assert_eq!(s3.extra_passes, 4, "only newly exposed row-3 tiles should rasterize");
    assert!(s3.bytes <= DEFAULT_SDR_BUDGET);
    rt_ref.update(|s, tx| { s.3 = 600.0; tx.motion(crate::Spring::NONE); });
    rt_ref.frame(1.0 / 60.0);
    ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_ref, &mut rt_ref);
    let px_c3 = out_cached.read(&gpu.device);
    let px_r3 = out_ref.read(&gpu.device);
    let band_at = ((1050 * W + 200) * 4) as usize;
    for c in 0..4 {
        assert!(px_c3[band_at + c].abs_diff(px_r3[band_at + c]) <= 2);
    }

    // 2. 2880x1800 (5.18M px, 20.84 MiB monolithic > 16 MiB) clipped inside 1440x900 -> Tiled (6 MiB).
    let (rw, rh) = (1440u32, 900u32);
    let out_r = crate::render::Offscreen::with_format(&gpu.device, rw, rh, fmt);
    let mut ren_r = Renderer::new(&gpu.device, fmt);
    let mut rt_r = crate::Runtime::new((true, 2880.0, 1800.0, 0.0), view, (rw as f32, rh as f32), crate::Env::new(true, 1.0));
    rt_r.set_srgb_blend(true);
    rt_r.frame(0.0);
    ren_r.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_r, &mut rt_r);
    assert!(
        ren_r.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })),
        "clipped 2880x1800 pane must route to Disposition::Tiled",
    );
    let sr = ren_r.layer_stats();
    assert!(sr.bytes <= DEFAULT_SDR_BUDGET, "2880x1800 clipped tiles {} exceeded 16 MiB", sr.bytes);
    assert_eq!(sr.targets, 6);
    rt_r.invalidate();
    rt_r.frame(1.0 / 60.0);
    assert!(find_cache_marker(&rt_r.instances).expect("marker").3, "warm 2880x1800 must elide");
    ren_r.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out_r, &mut rt_r);
    assert_eq!(ren_r.layer_stats().extra_passes, 0);
}

#[test]
fn gpu_monolithic_tiled_transitions_and_budget_contention_stay_within_cap() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let fmt = rune_gpu::TextureFormat::Bgra8Unorm;

    // Part 1: Monolithic -> Tiled -> Monolithic transition cleanup under default 16 MiB SDR.
    const W1: u32 = 1600;
    const H1: u32 = 1024;
    const DEFAULT_SDR_BUDGET: u64 = 16 * 1024 * 1024;
    fn grow_view(pane_h: &f32, _: &mut crate::Cx<f32>) -> crate::El {
        crate::el().size(W1 as f32, H1 as f32).child(
            crate::el()
                .size(1600.0, *pane_h)
                .motion(crate::Spring::NONE)
                .cache()
                .fill(crate::Color { r: 0.2, g: 0.4, b: 0.7, a: 1.0 }),
        )
    }
    let out1 = crate::render::Offscreen::with_format(&gpu.device, W1, H1, fmt);
    let mut ren1 = Renderer::new(&gpu.device, fmt);
    let mut rt1 = crate::Runtime::new(1024.0f32, grow_view, (W1 as f32, H1 as f32), crate::Env::new(true, 1.0));
    rt1.set_srgb_blend(true);

    // Frame 1: 1600x1024 fits monolithically (~6.9 MiB <= 16 MiB).
    rt1.frame(0.0);
    ren1.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out1, &mut rt1);
    assert!(ren1.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Render { cache: Some(_), .. })));
    assert!(ren1.layers_fx().tiled.active.is_empty());
    assert!(rt1.text.atlas.resident_cache_tiles.is_empty());

    // Frame 2: Grow to 1600x3000 -> routes to Tiled and drops stale monolithic entry from `retained`.
    rt1.update(|h, tx| { *h = 3000.0; tx.motion(crate::Spring::NONE); });
    rt1.frame(1.0 / 60.0);
    ren1.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out1, &mut rt1);
    assert!(ren1.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })));
    assert!(ren1.layers_fx().retained.is_empty(), "stale monolithic target must be dropped on mono->tiled transition");
    assert!(!rt1.text.atlas.resident_cache_tiles.is_empty());
    assert!(ren1.layer_stats().bytes <= DEFAULT_SDR_BUDGET);

    // Frame 3: Shrink back to 1600x1024 -> transitions cleanly back to monolithic and drops tiles.
    rt1.update(|h, tx| { *h = 1024.0; tx.motion(crate::Spring::NONE); });
    rt1.frame(1.0 / 60.0);
    ren1.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out1, &mut rt1);
    assert!(ren1.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Render { cache: Some(_), .. })));
    assert!(ren1.layers_fx().tiled.active.is_empty() && ren1.layers_fx().tiled.retained.is_empty());
    assert!(rt1.text.atlas.resident_cache_tiles.is_empty());
    assert!(ren1.layer_stats().bytes <= DEFAULT_SDR_BUDGET);

    // Part 2: Multi-layer contention + elided warm-tile preservation when sibling disappears.
    const W2: u32 = 1024;
    const H2: u32 = 500;
    const CONTENTION_BUDGET: u64 = 8 * 1024 * 1024;
    fn contention_view(show_a: &bool, _: &mut crate::Cx<bool>) -> crate::El {
        let mut root = crate::el().size(W2 as f32, H2 as f32);
        if *show_a {
            root = root.child(
                crate::el()
                    .key("pane-a")
                    .absolute(0.0, 0.0)
                    .size(1000.0, 1000.0)
                    .cache()
                    .fill(crate::Color { r: 0.15, g: 0.25, b: 0.65, a: 1.0 }),
            );
        }
        root.child(
            crate::el()
                .key("pane-b")
                .absolute(0.0, 0.0)
                .size(1000.0, 1200.0)
                .cache()
                .fill(crate::Color { r: 0.2, g: 0.8, b: 0.3, a: 1.0 }),
        )
    }
    let out2 = crate::render::Offscreen::with_format(&gpu.device, W2, H2, fmt);
    let mut ren2 = Renderer::new(&gpu.device, fmt);
    ren2.set_cache_budget(CONTENTION_BUDGET);
    let mut rt2 = crate::Runtime::new(true, contention_view, (W2 as f32, H2 as f32), crate::Env::new(true, 1.0));
    rt2.set_srgb_blend(true);

    // Frame 1: A claims 4 MiB monolithic; B (4.75 MiB mono > 4 MiB remaining) routes to 2 MiB tiles.
    rt2.frame(0.0);
    ren2.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out2, &mut rt2);
    assert!(ren2.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Render { cache: Some(_), .. })));
    assert!(ren2.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })));
    assert!(ren2.layer_stats().bytes <= CONTENTION_BUDGET);

    // Frame 2: Warm hit keeps A monolithic Cached (never routed to tiling) and B Tiled with 0 passes.
    rt2.invalidate();
    rt2.frame(1.0 / 60.0);
    ren2.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out2, &mut rt2);
    assert!(ren2.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Cached { cache: Some(_), .. })));
    assert!(ren2.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })));
    assert_eq!(ren2.layer_stats().extra_passes, 0);

    // Frame 3: Hide A while B stays elided -> B must keep compositing from its warm tiles (no blank flash).
    rt2.update(|show_a, tx| { *show_a = false; tx.motion(crate::Spring::NONE); });
    rt2.frame(1.0 / 60.0);
    ren2.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &out2, &mut rt2);
    assert!(ren2.layers_fx().planner.dispositions.iter().any(|d| matches!(d, Disposition::Tiled { .. })));
    assert_eq!(ren2.layer_stats().extra_passes, 0);
    assert!(ren2.layer_stats().bytes <= CONTENTION_BUDGET);
    let px = out2.read(&gpu.device);
    let sample = ((250 * W2 + 500) * 4) as usize;
    assert_eq!(px[sample + 3], 255, "elided warm-tiled pane must never flash blank");
    assert!(px[sample + 1] > px[sample + 2], "green-dominant BGRA fill must remain visible");
}
