use super::*;
use crate::render::residency::GpuResourceKind;
use crate::{Color, Cx, El, Env, Runtime, el};

#[cfg(not(target_arch = "wasm32"))]
fn blur_atlas_gpu(gpu: Option<Gpu>) -> Option<Gpu> {
    gpu.filter(|g| !rune_gpu::present_policy::is_dx12_warp(&g.device.adapter_info()))
}

#[cfg(not(target_arch = "wasm32"))]
fn blurred_tile(bounds: [f32; 4], sigma: f32, color: [f32; 4]) -> Vec<Instance> {
    vec![
        Instance::begin_layer(bounds, NO_CLIP, LayerSpec { blur: sigma, ..Default::default() }),
        super::tests::rect(bounds, color),
        Instance::end_layer(),
    ]
}

#[cfg(not(target_arch = "wasm32"))]
fn blurred_tile_opacity(bounds: [f32; 4], sigma: f32, opacity: f32, color: [f32; 4]) -> Vec<Instance> {
    vec![
        Instance::begin_layer(bounds, NO_CLIP, LayerSpec { opacity, blur: sigma, ..Default::default() }),
        super::tests::rect(bounds, color),
        Instance::end_layer(),
    ]
}

#[cfg(not(target_arch = "wasm32"))]
fn cached_blurred_tile(bounds: [f32; 4], sigma: f32, color: [f32; 4], node: u64, sig: u64) -> Vec<Instance> {
    let mut open = Instance::begin_layer(bounds, NO_CLIP, LayerSpec { blur: sigma, ..Default::default() });
    open.params[3] = 1.0;
    open.radii = crate::render::pack_u64_f32(node);
    open.uv = crate::render::pack_u64_f32(sig);
    vec![open, super::tests::rect(bounds, color), Instance::end_layer()]
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn shared_blur_scratch_pool_and_atlas_batch_mixed_direct_and_reduced_with_pixel_parity() {
    use super::tests::pixels;
    let Some(gpu) = blur_atlas_gpu(Gpu::test_headless()) else { return };
    let viewport = (256u32, 256u32);
    let target = Offscreen::with_format(&gpu.device, viewport.0, viewport.1, OFFSCREEN_FORMAT_LINEAR);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    let mut atlas = crate::text::TextSystem::default().atlas;

    // 16 non-overlapping tiles with mixed Direct (sigma = 2.0) and Reduced (sigma = 6.0) blurs:
    // all 16 batch into 1 atlas page + 1 primary scratch + 1 reduced work scratch.
    let tiles: Vec<([f32; 4], f32, [f32; 4])> = (0..16usize)
        .map(|i| {
            let col = (i % 4) as f32;
            let row = (i / 4) as f32;
            let sigma = if i % 2 == 0 { 2.0 } else { 6.0 };
            let w = if i % 3 == 0 { 24.0 } else { 18.0 };
            let h = if i % 2 == 0 { 18.0 } else { 14.0 };
            let color = [0.2 + 0.05 * col, 0.3 + 0.15 * row, 0.8 - 0.1 * col, 1.0];
            ([col * 64.0 + 20.0, row * 64.0 + 20.0, w, h], sigma, color)
        })
        .collect();
    let mixed_scene: Vec<Instance> = tiles
        .iter()
        .flat_map(|&(bounds, sigma, color)| blurred_tile(bounds, sigma, color))
        .collect();

    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &mixed_scene, viewport);
    assert_eq!(renderer.layer_stats().targets, 1, "16 tiles pack into 1 blur atlas page");
    assert_eq!(renderer.blur_passes(), 4, "mixed Direct (1) + Reduced (3) = 4 blur passes");
    assert_eq!(
        renderer.layers_fx().blur_pool.allocations(),
        2,
        "16 mixed Direct+Reduced blurs share 1 primary + 1 reduced work scratch",
    );
    assert_eq!(renderer.gpu_resource_usage().count(GpuResourceKind::LayerBlurScratch), 2);
    let combined = pixels(&gpu, &renderer, &target);

    // Pixel parity against rendering representative Direct and Reduced tiles alone.
    for &check_idx in &[0usize, 1, 6, 15] {
        let (bounds, sigma, color) = tiles[check_idx];
        let single_scene = blurred_tile(bounds, sigma, color);
        let mut solo = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
        solo.prepare(&gpu.device, &gpu.queue, &mut atlas, &single_scene, viewport);
        assert!(solo.layers_fx().blur_atlas.has_active(), "N=1 uses the same blur atlas path");
        let solo_px = pixels(&gpu, &solo, &target);
        let x0 = (check_idx % 4) * 64;
        let y0 = (check_idx / 4) * 64;
        for y in y0..y0 + 64 {
            for x in x0..x0 + 64 {
                let at = (y * viewport.0 as usize + x) * 4;
                for c in 0..4 {
                    assert!(
                        combined[at + c].abs_diff(solo_px[at + c]) <= 2,
                        "tile {check_idx} ({x},{y}) ch={c}: batched={} solo={}",
                        combined[at + c],
                        solo_px[at + c],
                    );
                }
            }
        }
    }

    // Switching all 16 tiles to Direct (sigma = 2.0) drops the shared work texture and keeps 1 scratch.
    let direct_scene: Vec<Instance> = tiles
        .iter()
        .flat_map(|&(bounds, _, color)| blurred_tile(bounds, 2.0, color))
        .collect();
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &direct_scene, viewport);
    assert_eq!(renderer.blur_passes(), 1);
    assert_eq!(renderer.layers_fx().blur_pool.allocations(), 1);
    assert_eq!(renderer.gpu_resource_usage().count(GpuResourceKind::LayerBlurScratch), 1);

    // Switching all 16 tiles to Small-sigma (sigma = 1.0 <= 1.33) drops ALL scratch and runs 0 blur passes.
    let small_scene: Vec<Instance> = tiles
        .iter()
        .flat_map(|&(bounds, _, color)| blurred_tile(bounds, 1.0, color))
        .collect();
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &small_scene, viewport);
    assert_eq!(renderer.blur_passes(), 0, "sigma <= 1.33 px encodes 0 blur passes");
    assert!(renderer.layers_fx().blur_pool.is_empty(), "small-sigma batch allocates zero blur scratch");

    // Clearing the scene drops atlas and pool bindings completely.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], viewport);
    assert!(renderer.layers_fx().blur_pool.is_empty());
    assert!(!renderer.layers_fx().blur_atlas.has_targets());
    assert!(!renderer.layers_fx().has_blur_pool_bindings());
    assert_eq!(renderer.gpu_resource_usage().count(GpuResourceKind::LayerBlurScratch), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn small_sigma_2d_composite_matches_two_pass_reference_within_1_u8_with_zero_blur_passes() {
    use super::tests::{pixels, rgba};
    let Some(gpu) = blur_atlas_gpu(Gpu::test_headless()) else { return };
    let viewport = (96u32, 96u32);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let bounds = [24.0, 24.0, 40.0, 32.0];
    let color = [0.85, 0.35, 0.2, 1.0];
    let opacity = 0.8f32;

    // Independent discrete Gaussian oracle (zero intermediate 8-bit quantization).
    let cov1d = |pos: i32, start: i32, end: i32, sigma: f32| -> f32 {
        let radius = (3.0 * sigma).ceil() as i32;
        let w = |d: i32| (-0.5 * (d as f32 / sigma).powi(2)).exp();
        let total: f32 = (-radius..=radius).map(w).sum();
        (-radius..=radius)
            .filter(|d| (start..end).contains(&(pos + d)))
            .map(w)
            .sum::<f32>()
            / total
    };

    // 1. On SDR `OFFSCREEN_FORMAT` (Rgba8Unorm): 2D composite matches two-pass separable <= 1/255.
    let sdr_target = Offscreen::with_format(&gpu.device, viewport.0, viewport.1, OFFSCREEN_FORMAT);
    for sigma in [0.25f32, 0.67, 1.33] {
        let scene = blurred_tile_opacity(bounds, sigma, opacity, color);
        let mut batched = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        batched.prepare(&gpu.device, &gpu.queue, &mut atlas, &scene, viewport);
        assert!(batched.layers_fx().blur_atlas.has_active());
        assert_eq!(batched.blur_passes(), 0, "sigma={sigma} must run 0 blur passes");
        assert!(batched.layers_fx().blur_pool.is_empty(), "sigma={sigma} needs 0 scratch textures");
        let batched_px = pixels(&gpu, &batched, &sdr_target);

        let mut reference = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        reference.layers_fx_mut().blur_atlas.max_atlas_dim_override = Some(0);
        reference.prepare(&gpu.device, &gpu.queue, &mut atlas, &scene, viewport);
        assert!(!reference.layers_fx().blur_atlas.has_active());
        assert_eq!(reference.blur_passes(), 2, "reference runs two-pass separable blur");
        let ref_px = pixels(&gpu, &reference, &sdr_target);

        for y in 0..viewport.1 as usize {
            for x in 0..viewport.0 as usize {
                let at = (y * viewport.0 as usize + x) * 4;
                for c in 0..4 {
                    assert!(
                        batched_px[at + c].abs_diff(ref_px[at + c]) <= 1,
                        "SDR small-sigma={sigma} at ({x},{y}) ch={c}: 2d={} sep={}",
                        batched_px[at + c],
                        ref_px[at + c],
                    );
                }
            }
        }
    }

    // 2. On `OFFSCREEN_FORMAT_LINEAR` (Rgba8UnormSrgb): 2D composite avoids the two cascaded
    //    8-bit sRGB intermediate quantizations that drift in the 12.92x dark sRGB toe, matching
    //    the exact discrete Gaussian oracle within <= 1/255 and two-pass Rgba8UnormSrgb <= 2/255.
    let lin_target = Offscreen::with_format(&gpu.device, viewport.0, viewport.1, OFFSCREEN_FORMAT_LINEAR);
    for sigma in [0.25f32, 0.67, 1.33] {
        let scene = blurred_tile_opacity(bounds, sigma, opacity, color);
        let mut batched = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
        batched.prepare(&gpu.device, &gpu.queue, &mut atlas, &scene, viewport);
        assert_eq!(batched.blur_passes(), 0);
        let batched_px = pixels(&gpu, &batched, &lin_target);

        let mut reference = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
        reference.layers_fx_mut().blur_atlas.max_atlas_dim_override = Some(0);
        reference.prepare(&gpu.device, &gpu.queue, &mut atlas, &scene, viewport);
        let ref_px = pixels(&gpu, &reference, &lin_target);

        for y in 0..viewport.1 as usize {
            for x in 0..viewport.0 as usize {
                let k = cov1d(x as i32, 24, 64, sigma) * cov1d(y as i32, 24, 56, sigma) * opacity;
                let oracle = rgba([color[0] * k, color[1] * k, color[2] * k, color[3] * k]);
                let at = (y * viewport.0 as usize + x) * 4;
                for c in 0..4 {
                    assert!(
                        batched_px[at + c].abs_diff(oracle[c]) <= 1,
                        "linear small-sigma={sigma} at ({x},{y}) ch={c}: 2d={} oracle={}",
                        batched_px[at + c],
                        oracle[c],
                    );
                    assert!(
                        batched_px[at + c].abs_diff(ref_px[at + c]) <= 2,
                        "linear small-sigma={sigma} at ({x},{y}) ch={c}: 2d={} sep={}",
                        batched_px[at + c],
                        ref_px[at + c],
                    );
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn transition_blur_pass_and_state_switches_are_constant_from_n8_to_n256_and_release_at_rest() {
    let Some(gpu) = blur_atlas_gpu(Gpu::test_headless_or_noop()) else { return };
    fn grid_view(&(show, count): &(bool, usize), _: &mut Cx<(bool, usize)>) -> El {
        let tr = rune_motion::Transition::scale(0.96)
            .combined(rune_motion::Transition::opacity())
            .combined(rune_motion::Transition::blur(2.0));
        el().size(800.0, 800.0).children(
            show.then(|| {
                (0..count).map(move |i| {
                    el().key(format!("t-{i}"))
                        .absolute((i % 16) as f32 * 48.0 + 8.0, (i / 16) as f32 * 48.0 + 8.0)
                        .size(36.0, 36.0)
                        .fill(Color::WHITE)
                        .transition(tr)
                })
            })
            .into_iter()
            .flatten(),
        )
    }
    fn run_count(gpu: &Gpu, count: usize) -> (usize, usize, usize, u64, (u8, u16), (u64, u64)) {
        let mut rt = Runtime::new((false, count), grid_view, (800.0, 800.0), Env::new(true, 2.0));
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let out = Offscreen::with_format(&gpu.device, 1600, 1600, OFFSCREEN_FORMAT);
        rt.frame(0.0);
        rt.state.0 = true;
        rt.invalidate();
        rt.frame(0.0);
        rt.frame(0.04);
        let blurred_layers = rt
            .instances
            .iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[2] > 0.0)
            .count();
        assert_eq!(blurred_layers, count, "all {count} entering tiles must blur (zero cap)");
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (1600, 1600));
        let stats = renderer.layer_stats();
        let bp = renderer.blur_passes();
        let atlas_bytes = renderer.layers_fx().blur_atlas.bytes();

        // Encode an actual GPU frame to verify encoded pass/draw counts & O(pages) state switches.
        renderer.reset_frame_draw_stats();
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &out.view, [0.0; 4]);
        let draw_stats = renderer.take_frame_draw_stats();
        let encoded_stats = (draw_stats.render_passes, draw_stats.draw_calls);
        let switches = renderer.layers_fx().blur_atlas.encode_switch_counts();
        renderer.submit(&gpu.queue, encoder);

        // Settle cleanly and confirm zero retained atlas / scratch bytes at rest.
        for _ in 0..120 {
            rt.frame(1.0 / 30.0);
        }
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (1600, 1600));
        assert_eq!(renderer.layer_stats().targets, 0);
        assert_eq!(renderer.blur_passes(), 0);
        assert!(renderer.layers_fx().blur_pool.is_empty());
        assert!(!renderer.layers_fx().blur_atlas.has_targets());
        (stats.targets, stats.extra_passes, bp, atlas_bytes, encoded_stats, switches)
    }

    let (t8, ep8, bp8, _, enc8, sw8) = run_count(&gpu, 8);
    let (t256, ep256, bp256, bytes256, enc256, sw256) = run_count(&gpu, 256);
    assert_eq!(t8, 1);
    assert_eq!(t256, 1, "256 tiles pack into 1 atlas page");
    assert_eq!(ep8, ep256, "extra passes must be identical for N=8 ({ep8}) and N=256 ({ep256})");
    assert_eq!(bp8, bp256, "blur passes must be identical for N=8 ({bp8}) and N=256 ({bp256})");
    assert_eq!(
        enc8, enc256,
        "encoded (passes, draws) must be identical for N=8 ({enc8:?}) and N=256 ({enc256:?})",
    );
    assert_eq!(
        sw8, sw256,
        "encoded pipeline/bind switches must be constant in N: N=8 {sw8:?} vs N=256 {sw256:?}",
    );
    assert!(bp256 <= 6, "per depth at most 2 Direct + 4 Reduced, got {bp256}");
    let window_bytes = 1600u64 * 1600 * 4;
    assert!(bytes256 <= window_bytes * 2, "atlas bytes {bytes256} must stay <= 2x window ({window_bytes})");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn batched_100_tiles_match_solo_at_reduced_direct_and_small_sigma_and_isolate_overlaps() {
    use super::tests::pixels;
    let Some(gpu) = blur_atlas_gpu(Gpu::test_headless()) else { return };
    // 10x10 grid of 56x56 cells (16x16 tiles centered at +20 => 40 px gap > 2 * 12 px max 3*sigma
    // halo so neighbours never spill into a tile's solo-comparison cell).
    const CELL: usize = 56;
    let viewport = ((CELL * 10) as u32, (CELL * 10) as u32);
    let target = Offscreen::with_format(&gpu.device, viewport.0, viewport.1, OFFSCREEN_FORMAT_LINEAR);
    let mut atlas = crate::text::TextSystem::default().atlas;

    // 1. 100 tiles with Reduced (3.84), Direct (1.9), and Small (0.25) sigmas in one batch.
    let tiles: Vec<([f32; 4], f32, f32, [f32; 4])> = (0..100usize)
        .map(|i| {
            let col = (i % 10) as f32;
            let row = (i / 10) as f32;
            let sigma = match i {
                10 => 3.84,
                50 => 1.9,
                75 => 0.25,
                _ => [0.25, 1.0, 1.9, 3.84][i % 4],
            };
            let opacity = 0.6 + ((i % 4) as f32) * 0.1;
            let color = [0.2 + 0.07 * col, 0.2 + 0.07 * row, 0.9 - 0.05 * col, 1.0];
            ([col * CELL as f32 + 20.0, row * CELL as f32 + 20.0, 16.0, 16.0], sigma, opacity, color)
        })
        .collect();
    let batched_scene: Vec<Instance> = tiles
        .iter()
        .flat_map(|&(b, s, o, c)| blurred_tile_opacity(b, s, o, c))
        .collect();
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &batched_scene, viewport);
    assert_eq!(renderer.layer_stats().targets, 1);
    assert_eq!(renderer.blur_passes(), 4, "mixed Direct (1) + Reduced (3); Small adds 0");
    let batched_px = pixels(&gpu, &renderer, &target);

    for &idx in &[10usize, 50, 75] {
        let (bounds, sigma, opacity, color) = tiles[idx];
        let mut solo = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
        solo.prepare(&gpu.device, &gpu.queue, &mut atlas, &blurred_tile_opacity(bounds, sigma, opacity, color), viewport);
        let solo_px = pixels(&gpu, &solo, &target);
        let cell_x = (idx % 10) * CELL;
        let cell_y = (idx / 10) * CELL;
        for y in cell_y..cell_y + CELL {
            for x in cell_x..cell_x + CELL {
                let at = (y * viewport.0 as usize + x) * 4;
                for c in 0..4 {
                    assert!(
                        batched_px[at + c].abs_diff(solo_px[at + c]) <= 2,
                        "tile {idx} (sigma={sigma}) at ({x},{y}) ch={c}: batched={} solo={}",
                        batched_px[at + c],
                        solo_px[at + c],
                    );
                }
            }
        }
    }

    // 2. Overlapping tiles with different sigmas (Small + Direct + Reduced) and z-order:
    //    zero cross-tile bleed, matching uncached own-target reference (identical padded bounds) within <= 2/255.
    let ov_vp = (128u32, 128u32);
    let ov_target = Offscreen::with_format(&gpu.device, ov_vp.0, ov_vp.1, OFFSCREEN_FORMAT_LINEAR);
    let specs = [
        ([20.0, 20.0, 44.0, 44.0], 3.84f32, 0.85f32, [0.95, 0.15, 0.15, 1.0]),
        ([36.0, 32.0, 44.0, 44.0], 1.9f32, 0.75f32, [0.15, 0.90, 0.25, 1.0]),
        ([28.0, 44.0, 48.0, 36.0], 0.8f32, 0.80f32, [0.15, 0.30, 0.95, 1.0]),
    ];
    let ov_scene: Vec<Instance> = specs
        .iter()
        .flat_map(|&(b, s, o, c)| blurred_tile_opacity(b, s, o, c))
        .collect();
    let mut b_ren = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    b_ren.prepare(&gpu.device, &gpu.queue, &mut atlas, &ov_scene, ov_vp);
    assert!(b_ren.layers_fx().blur_atlas.has_active());
    let b_px = pixels(&gpu, &b_ren, &ov_target);
    let mut r_ren = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    r_ren.layers_fx_mut().blur_atlas.max_atlas_dim_override = Some(0);
    r_ren.prepare(&gpu.device, &gpu.queue, &mut atlas, &ov_scene, ov_vp);
    assert!(!r_ren.layers_fx().blur_atlas.has_active());
    assert_eq!(r_ren.layer_stats().targets, 3);
    let r_px = pixels(&gpu, &r_ren, &ov_target);
    for y in 0..ov_vp.1 as usize {
        for x in 0..ov_vp.0 as usize {
            let at = (y * ov_vp.0 as usize + x) * 4;
            for c in 0..4 {
                assert!(
                    b_px[at + c].abs_diff(r_px[at + c]) <= 2,
                    "overlap ({x},{y}) ch={c}: batched={} ref={}",
                    b_px[at + c],
                    r_px[at + c],
                );
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn oversized_blur_layer_past_atlas_side_falls_back_to_own_target_and_still_blurs() {
    use super::tests::pixels;
    let Some(gpu) = blur_atlas_gpu(Gpu::test_headless()) else { return };
    let viewport = (192u32, 192u32);
    let target = Offscreen::with_format(&gpu.device, viewport.0, viewport.1, OFFSCREEN_FORMAT_LINEAR);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let bounds = [16.0, 16.0, 140.0, 140.0];
    let scene = blurred_tile(bounds, 2.0, [1.0, 0.4, 0.2, 1.0]);

    // Force atlas side ceiling below the tile's padded width so it falls back to own-target Render.
    let mut fallback = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    fallback.layers_fx_mut().blur_atlas.max_atlas_dim_override = Some(64);
    fallback.prepare(&gpu.device, &gpu.queue, &mut atlas, &scene, viewport);
    assert!(!fallback.layers_fx().blur_atlas.has_active(), "tile exceeding atlas side falls back to own target");
    assert_eq!(fallback.layer_stats().targets, 1);
    assert_eq!(fallback.blur_passes(), 2, "oversized layer must still blur");
    let fb_px = pixels(&gpu, &fallback, &target);

    let mut batched = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    batched.prepare(&gpu.device, &gpu.queue, &mut atlas, &scene, viewport);
    assert!(batched.layers_fx().blur_atlas.has_active());
    let ba_px = pixels(&gpu, &batched, &target);

    for i in 0..fb_px.len() {
        assert!(fb_px[i].abs_diff(ba_px[i]) <= 2, "oversized fallback byte {i}: fb={} ba={}", fb_px[i], ba_px[i]);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn parked_retained_and_give_back_targets_hold_zero_stale_blur_bind_groups() {
    let Some(gpu) = blur_atlas_gpu(Gpu::test_headless_or_noop()) else { return };
    let viewport = (128u32, 128u32);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let images = ImageAtlas::default();
    let bounds = [16.0, 16.0, 48.0, 48.0];
    let color = [0.2, 0.6, 0.9, 1.0];

    // 1. Clearing an uncached Reduced-blur atlas layer drops atlas + pool bind groups.
    let uncached = blurred_tile(bounds, 6.0, color);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &uncached, viewport);
    assert_eq!(renderer.layers_fx().blur_pool.allocations(), 2);
    assert!(renderer.layers_fx().has_blur_pool_bindings());

    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], viewport);
    assert!(renderer.layers_fx().blur_pool.is_empty());
    assert!(!renderer.layers_fx().blur_atlas.has_targets());
    assert!(
        !renderer.layers_fx().has_blur_pool_bindings(),
        "cleared blur atlas must hold zero stale blur pool bind groups",
    );

    // 2. Hiding a cached Reduced-blur target moves it to `retained` and clears its pool bind groups.
    let cached_v1 = cached_blurred_tile(bounds, 6.0, color, 42, 1);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &cached_v1, viewport);
    assert_eq!(renderer.layers_fx().blur_pool.allocations(), 2);
    assert!(renderer.layers_fx().has_blur_pool_bindings());

    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], viewport);
    assert_eq!(renderer.layers_fx().retained.len(), 1);
    assert!(renderer.layers_fx().blur_pool.is_empty());
    assert!(
        !renderer.layers_fx().has_blur_pool_bindings(),
        "retained targets must hold zero stale blur pool bind groups after pool release",
    );

    // 3. `give_back(true)` after a fresh cache render keeps the cache target but drops blur
    //    scratch and pool bind groups so released scratch textures are never pinned in VRAM.
    let cached_v2 = cached_blurred_tile(bounds, 6.0, color, 42, 2);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &cached_v2, viewport);
    assert_eq!(renderer.layers_fx().blur_pool.allocations(), 2);
    assert!(renderer.layers_fx().has_blur_pool_bindings());

    renderer.give_back(true, &mut atlas.resident_caches, &images);
    assert_eq!(
        renderer.layers_fx().targets[0].as_ref().and_then(|t| t.cache),
        Some((42, 2)),
        "active non-image cache target survives give_back(true)",
    );
    assert!(
        renderer.layers_fx().targets[0].as_ref().unwrap().blur.is_none(),
        "give_back(true) must clear blur scratch on surviving newly rendered cache targets",
    );
    assert!(renderer.layers_fx().blur_pool.is_empty());
    assert!(
        !renderer.layers_fx().has_blur_pool_bindings(),
        "give_back(true) must leave zero blur pool bind groups",
    );

    // 4. Waking and calling `drop_layer_blur()` also releases pool textures and all bind groups.
    let cached_v3 = cached_blurred_tile(bounds, 6.0, color, 42, 3);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &cached_v3, viewport);
    assert_eq!(renderer.layers_fx().blur_pool.allocations(), 2);
    assert!(renderer.layers_fx().has_blur_pool_bindings());

    renderer.drop_layer_blur();
    assert!(renderer.layers_fx().blur_pool.is_empty());
    assert!(
        !renderer.layers_fx().has_blur_pool_bindings(),
        "drop_layer_blur must leave zero blur pool bind groups",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn explicit_el_blur_is_never_dropped_during_transition_blur_burst() {
    let Some(gpu) = blur_atlas_gpu(Gpu::test_headless_or_noop()) else { return };
    const EXPLICIT: usize = 16;
    const BURST: usize = 32;
    fn view(show_burst: &bool, _: &mut Cx<bool>) -> El {
        let tr = rune_motion::Transition::scale(0.96)
            .combined(rune_motion::Transition::opacity())
            .combined(rune_motion::Transition::blur(2.0));
        let mut children: Vec<El> = (0..EXPLICIT)
            .map(|i| {
                el().key(format!("static-{i}"))
                    .absolute((i % 8) as f32 * 40.0, (i / 8) as f32 * 40.0)
                    .size(28.0, 28.0)
                    .fill(Color::WHITE)
                    .blur(2.0)
            })
            .collect();
        if *show_burst {
            for i in 0..BURST {
                children.push(
                    el().key(format!("burst-{i}"))
                        .absolute((i % 8) as f32 * 40.0, 100.0 + (i / 8) as f32 * 40.0)
                        .size(28.0, 28.0)
                        .fill(Color::WHITE)
                        .transition(tr),
                );
            }
        }
        el().size(400.0, 320.0).children(children)
    }
    let mut rt = Runtime::new(false, view, (400.0, 320.0), Env::new(true, 1.0));
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    rt.frame(0.0);
    let static_blurred = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[2] > 0.0).count();
    assert_eq!(static_blurred, EXPLICIT);
    renderer.set_presence_blur_cohort(rt.presence_blur_cohort());
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (400, 320));
    assert_eq!(renderer.layer_stats().targets, 1);
    assert_eq!(renderer.layers_fx().blur_pool.allocations(), 1);

    rt.state = true;
    rt.invalidate();
    rt.frame(0.0);
    rt.frame(0.05);
    let active_blurred = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[2] > 0.0).count();
    assert_eq!(active_blurred, EXPLICIT + BURST, "all 48 explicit + transition blurs stay active");
    renderer.set_presence_blur_cohort(rt.presence_blur_cohort());
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (400, 320));
    assert_eq!(renderer.layer_stats().targets, 1, "all 48 tiles pack into 1 blur atlas page");
    assert_eq!(renderer.layers_fx().blur_pool.allocations(), 1);
    assert_eq!(renderer.gpu_resource_usage().count(GpuResourceKind::LayerBlurScratch), 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn real_non_plain_tiles_batch_on_blur_atlas_with_pixel_parity() {
    use super::tests::pixels;
    let Some(gpu) = blur_atlas_gpu(Gpu::test_headless()) else { return };
    fn grid(_: &(), _: &mut Cx<()>) -> El {
        el().size(240.0, 140.0).children((0..4usize).map(|i| {
            let x = (i % 2) as f32 * 110.0 + 16.0;
            let y = (i / 2) as f32 * 64.0 + 12.0;
            el().key(format!("card-{i}"))
                .absolute(x, y)
                .size(84.0, 44.0)
                .blur(2.0)
                .opacity(0.85)
                .child(
                    el().size(84.0, 44.0)
                        .radius(8.0)
                        .clip_rounded(8.0)
                        .fill(Color { r: 0.15 + 0.15 * i as f32, g: 0.35, b: 0.75, a: 1.0 })
                        .drop_shadow(0.0, 3.0, 6.0, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.45 })
                        .child(
                            el().absolute(6.0, 6.0)
                                .size(32.0, 20.0)
                                .opacity(0.6)
                                .fill(Color::WHITE)
                                .child(el().size(14.0, 14.0).fill(Color { r: 0.95, g: 0.3, b: 0.2, a: 1.0 })),
                        ),
                )
        }))
    }
    let viewport = (240u32, 140u32);
    let target = Offscreen::with_format(&gpu.device, viewport.0, viewport.1, OFFSCREEN_FORMAT_LINEAR);
    let mut rt = Runtime::new((), grid, (240.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut batched = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    batched.set_layer_drop_shadows(rt.layer_drop_shadows());
    batched.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, viewport);
    assert!(batched.layers_fx().blur_atlas.has_active(), "real non-plain tiles must batch on BlurAtlas");
    assert_eq!(batched.layers_fx().blur_atlas.active_pages().len(), 1);
    assert_eq!(batched.layers_fx().blur_atlas.active_pages()[0].tiles.len(), 4);
    let batched_px = pixels(&gpu, &batched, &target);

    let mut reference = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    reference.layers_fx_mut().blur_atlas.max_atlas_dim_override = Some(0);
    reference.set_layer_drop_shadows(rt.layer_drop_shadows());
    reference.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, viewport);
    assert!(!reference.layers_fx().blur_atlas.has_active());
    let ref_px = pixels(&gpu, &reference, &target);

    for i in 0..batched_px.len() {
        assert!(
            batched_px[i].abs_diff(ref_px[i]) <= 2,
            "non-plain tile parity mismatch at byte {i}: batched={} ref={}",
            batched_px[i],
            ref_px[i],
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cached_sharp_capture_skips_pass_0_across_presence_scale_opacity_sigma_animation() {
    use super::tests::pixels;
    use std::sync::atomic::Ordering;
    let Some(gpu) = blur_atlas_gpu(Gpu::test_headless()) else { return };
    fn view(show: &bool, _: &mut Cx<bool>) -> El {
        let tr = rune_motion::Transition::scale(0.92)
            .combined(rune_motion::Transition::opacity())
            .combined(rune_motion::Transition::blur(2.0))
            .springs(rune_motion::SpringPair::new(
                rune_motion::Spring::new(0.28, 0.0),
                rune_motion::Spring::new(0.20, 0.0),
            ));
        el().size(280.0, 140.0).children(
            show.then(|| {
                (0..4usize).map(move |i| {
                    el().key(format!("tile-{i}"))
                        .absolute((i % 2) as f32 * 130.0 + 16.0, (i / 2) as f32 * 64.0 + 12.0)
                        .size(100.0, 44.0)
                        .transition(tr)
                        .child(
                            el().size(100.0, 44.0)
                                .radius(8.0)
                                .fill(Color { r: 0.2, g: 0.45, b: 0.85, a: 1.0 })
                                .drop_shadow(0.0, 2.0, 4.0, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.4 })
                                .child(crate::text("Photo").color(Color::WHITE)),
                        )
                })
            })
            .into_iter()
            .flatten(),
        )
    }
    let viewport = (280u32, 140u32);
    let target = Offscreen::with_format(&gpu.device, viewport.0, viewport.1, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new(false, view, (280.0, 140.0), Env::new(true, 1.0));
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    rt.frame(0.0);
    rt.state = true;
    rt.invalidate();
    rt.frame(0.0);

    let mut first_captures = 0u64;
    let mut reused_frames = 0usize;
    let mut ds_blurs_after_first = 0u64;
    for step in 1..=8 {
        rt.frame(1.0 / 60.0);
        if !rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[2] > 0.0) {
            continue;
        }
        renderer.set_layer_drop_shadows(rt.layer_drop_shadows());
        renderer.set_presence_blur_cohort(rt.presence_blur_cohort());
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, viewport);
        assert!(renderer.layers_fx().blur_atlas.has_active(), "step {step}: presence scale+blur stays on BlurAtlas");
        let _ = pixels(&gpu, &renderer, &target);
        let caps = renderer.layers_fx().blur_atlas.capture_passes_encoded.load(Ordering::Relaxed);
        let ds_blurs = renderer.layers_fx().drop_shadow.blur_passes_encoded.load(Ordering::Relaxed);
        if first_captures == 0 {
            first_captures = caps;
            ds_blurs_after_first = ds_blurs;
            assert_eq!(caps, 1, "first animated frame captures sharp atlas once");
        } else {
            assert_eq!(caps, first_captures, "step {step}: pure scale/opacity/sigma animation must skip Pass 0");
            assert_eq!(ds_blurs, ds_blurs_after_first, "step {step}: drop_shadow children hit cache with 0 shadow blur passes");
            reused_frames += 1;
        }
    }
    assert!(reused_frames >= 3, "must observe multiple Pass-0-skipped animation frames, got {reused_frames}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cohort_presizing_allocates_once_on_frame_1_caps_slack_at_1_25x_and_releases_at_rest() {
    use super::tests::pixels;
    let Some(gpu) = blur_atlas_gpu(Gpu::test_headless()) else { return };
    fn staggered_grid(show: &bool, _: &mut Cx<bool>) -> El {
        el().size(480.0, 480.0).children(
            show.then(|| {
                (0..25usize).map(|i| {
                    let delay = (i / 5) as f32 * 0.04;
                    let tr = rune_motion::Transition::scale(0.95)
                        .combined(rune_motion::Transition::opacity())
                        .combined(rune_motion::Transition::blur(2.0))
                        .springs(rune_motion::SpringPair::new(
                            rune_motion::Spring::new(0.22, 0.0),
                            rune_motion::Spring::new(0.18, 0.0),
                        ));
                    el().key(format!("stagger-{i}"))
                        .absolute((i % 5) as f32 * 90.0 + 14.0, (i / 5) as f32 * 90.0 + 14.0)
                        .size(64.0, 64.0)
                        .fill(Color::WHITE)
                        .transition(tr)
                        .enter_delay(delay)
                })
            })
            .into_iter()
            .flatten(),
        )
    }
    let viewport = (480u32, 480u32);
    let target = Offscreen::with_format(&gpu.device, viewport.0, viewport.1, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new(false, staggered_grid, (480.0, 480.0), Env::new(true, 1.0));
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    rt.frame(0.0);
    rt.state = true;
    rt.invalidate();
    rt.frame(0.0);

    // Frame 1: first wave enters while later rows are still delayed at opacity == 0.
    // Cohort reserves all 25 tiles on Frame 1 within strict 1.25x of actual reserved padded area!
    rt.frame(0.02);
    assert_eq!(rt.presence_blur_cohort().len(), 25, "cohort reserves all 25 active + delayed tiles");
    let reserved_padded_area = |cohort: &[crate::render::BlurCohortSlot]| -> u64 {
        cohort
            .iter()
            .map(|s| (s.rect[2] as u64 + 1) * (s.rect[3] as u64 + 1))
            .sum()
    };
    renderer.set_presence_blur_cohort(rt.presence_blur_cohort());
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, viewport);
    let _ = pixels(&gpu, &renderer, &target);
    assert_eq!(renderer.layers_fx().blur_atlas.active_pages().len(), 1);
    let allocs_after_f1 = renderer.layer_stats().allocations;
    let f1_bytes = renderer.layers_fx().blur_atlas.bytes();
    let f1_padded = reserved_padded_area(rt.presence_blur_cohort());
    assert!(
        f1_bytes <= (f1_padded * 4) * 5 / 4,
        "Frame 1 atlas bytes {f1_bytes} must stay <= 1.25x reserved padded bytes {}",
        f1_padded * 4,
    );

    // Subsequent waves wake up over the next 12 frames -> ZERO atlas texture reallocations and
    // strict 1.25x padded-area bound on every frame!
    for step in 2..=14 {
        rt.frame(0.02);
        renderer.set_presence_blur_cohort(rt.presence_blur_cohort());
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, viewport);
        let _ = pixels(&gpu, &renderer, &target);
        if renderer.layers_fx().blur_atlas.has_active() {
            assert_eq!(
                renderer.layer_stats().allocations,
                allocs_after_f1,
                "step {step}: staggered cohort wake must allocate 0 new atlas textures after Frame 1",
            );
            let padded = reserved_padded_area(rt.presence_blur_cohort());
            let atlas_bytes = renderer.layers_fx().blur_atlas.bytes();
            assert!(atlas_bytes <= f1_bytes);
            assert!(
                atlas_bytes <= (padded * 4) * 5 / 4,
                "step {step}: atlas bytes {atlas_bytes} must stay <= 1.25x reserved padded bytes {}",
                padded * 4,
            );
        }
    }

    // Settle to rest -> 100% of blur_atlas + blur_pool released.
    for _ in 0..120 {
        rt.frame(1.0 / 30.0);
    }
    renderer.set_presence_blur_cohort(rt.presence_blur_cohort());
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, viewport);
    assert!(!renderer.layers_fx().blur_atlas.has_targets());
    assert!(renderer.layers_fx().blur_pool.is_empty());
    assert_eq!(renderer.layers_fx().blur_atlas.bytes(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn blur_atlas_recaptures_instead_of_clearing_empty_after_trim_unused_and_rest() {
    use rune_render_fx::layers::blur_atlas::PageCaptureMode;
    let Some(gpu) = blur_atlas_gpu(Gpu::test_headless_or_noop()) else { return };
    rune_render_fx::layers::register_layer_effects();
    let viewport = (256u32, 160u32);
    let target = Offscreen::new(&gpu.device, viewport.0, viewport.1);
    let images = ImageAtlas::default();
    let clear = [0.0; 4];

    let submit_draw = |renderer: &mut Renderer| {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        renderer.submit(&gpu.queue, enc);
        let _ = gpu.device.poll(rune_gpu::PollType::wait_indefinitely());
    };

    // 1. Across Small (1.0), Direct (2.0), and Reduced (8.0) blur tiers: after a prior `Skip`
    //    frame clears `page.capture_cmds`, `trim_unused()` and `give_back(false)` must force the
    //    next frame (even when only an outside animation changes) out of kept-layer reuse so
    //    `prepare_blur_atlas` rebuilds `capture_cmds` instead of clearing `page.view` empty.
    for sigma in [1.0f32, 2.0, 8.0] {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.attach_gpu(&gpu);
        let mut atlas = crate::text::TextSystem::default().atlas;
        let mut instances = vec![
            // Layer 0: static blurred element (`BlurAtlas`).
            Instance::begin_layer([8.0, 8.0, 80.0, 80.0], NO_CLIP, LayerSpec { blur: sigma, ..Default::default() }),
            super::tests::rect([8.0, 8.0, 80.0, 80.0], [0.9, 0.3, 0.2, 1.0]),
            Instance::end_layer(),
            // Layer 1: unrelated isolated layer touched on Frame 2 to drive a `Skip` capture pass.
            Instance::begin_layer([120.0, 8.0, 32.0, 32.0], NO_CLIP, LayerSpec { opacity: 0.7, ..Default::default() }),
            super::tests::rect([120.0, 8.0, 32.0, 32.0], [0.2, 0.5, 0.9, 1.0]),
            Instance::end_layer(),
            // Outside pulsing status dot overlapping the blurred background.
            super::tests::rect([24.0, 24.0, 12.0, 12.0], [0.1, 0.9, 0.3, 1.0]),
        ];
        let dot_idx = instances.len() - 1;
        let staging_of = |r: &Renderer| r.uploads.staging.as_ref().expect("staging").clone();

        // Frame 1: initial Full capture + submit confirms `page.encode_sync` and projection slab.
        renderer.next_instances(1, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, viewport);
        assert!(renderer.layers_fx().blur_atlas.has_active(), "sigma={sigma} must use BlurAtlas");
        assert_eq!(renderer.layers_fx().blur_atlas.active_pages()[0].capture_mode, PageCaptureMode::Full);
        assert!(!renderer.layers_fx().blur_atlas.active_pages()[0].capture_cmds.is_empty());
        submit_draw(&mut renderer);

        // Frame 2: touch unrelated Layer 1 so `prepare_blur_atlas` runs with `PageCaptureMode::Skip`,
        // clearing `page.capture_cmds` while `page.texture` stays valid and confirmed.
        instances[4].fill = [0.3, 0.6, 0.8, 1.0];
        renderer.next_instances(2, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, viewport);
        assert_eq!(renderer.layers_fx().blur_atlas.active_pages()[0].capture_mode, PageCaptureMode::Skip);
        assert!(renderer.layers_fx().blur_atlas.active_pages()[0].capture_cmds.is_empty());
        submit_draw(&mut renderer);

        // Frame 3: steady animation (only outside dot changes) stays on the kept-layer fast path.
        assert!(renderer.can_keep_unchanged_layers(instances.len(), viewport, &staging_of(&renderer)));
        let prepares_steady = renderer.layers_fx().prepares;
        instances[dot_idx].fill = [0.2, 0.8, 0.4, 1.0];
        renderer.next_instances(3, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, viewport);
        assert_eq!(renderer.layers_fx().prepares, prepares_steady, "sigma={sigma}: steady outside edit keeps plan");
        assert_eq!(renderer.layers_fx().blur_atlas.active_pages()[0].capture_mode, PageCaptureMode::Skip);
        assert!(renderer.layers_fx().blur_atlas.active_pages()[0].skip_blur);
        submit_draw(&mut renderer);

        // Periodic `trim_unused()` (~30 s) invalidates descriptor slab confirmation -> must reject
        // kept-layer reuse and rebuild full `capture_cmds` on the very next frame.
        renderer.trim_unused(&mut atlas.resident_caches, &images);
        assert!(!renderer.can_keep_unchanged_layers(instances.len(), viewport, &staging_of(&renderer)), "sigma={sigma}: trim_unused() must fail-close kept-layer reuse for BlurAtlas");
        instances[dot_idx].fill = [0.3, 0.7, 0.5, 1.0];
        renderer.next_instances(4, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, viewport);
        assert!(renderer.layers_fx().prepares > prepares_steady, "sigma={sigma}: must re-prepare after trim_unused");
        let page = &renderer.layers_fx().blur_atlas.active_pages()[0];
        assert_eq!(page.capture_mode, PageCaptureMode::Full);
        assert!(!page.capture_cmds.is_empty(), "sigma={sigma}: recapture after trim_unused must rebuild capture_cmds");
        if sigma > 1.33 { assert!(!page.skip_blur, "sigma={sigma}: must re-run blur passes after Full recapture"); }
        submit_draw(&mut renderer);

        // Next frame returns cleanly to the kept-layer Skip fast path.
        assert!(renderer.can_keep_unchanged_layers(instances.len(), viewport, &staging_of(&renderer)));
        let prepares_recovered = renderer.layers_fx().prepares;
        instances[dot_idx].fill = [0.4, 0.6, 0.6, 1.0];
        renderer.next_instances(5, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, viewport);
        assert_eq!(renderer.layers_fx().prepares, prepares_recovered);
        assert_eq!(renderer.layers_fx().blur_atlas.active_pages()[0].capture_mode, PageCaptureMode::Skip);
        submit_draw(&mut renderer);

        // Same invariant across `give_back(false)` (idle rest) after `capture_cmds` cleared.
        instances[4].fill = [0.4, 0.5, 0.7, 1.0];
        renderer.next_instances(6, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, viewport);
        assert!(renderer.layers_fx().blur_atlas.active_pages()[0].capture_cmds.is_empty());
        submit_draw(&mut renderer);
        renderer.give_back(false, &mut atlas.resident_caches, &images);
        assert!(!renderer.can_keep_unchanged_layers(instances.len(), viewport, &staging_of(&renderer)));
        instances[dot_idx].fill = [0.5, 0.5, 0.7, 1.0];
        renderer.next_instances(7, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, viewport);
        assert_eq!(renderer.layers_fx().blur_atlas.active_pages()[0].capture_mode, PageCaptureMode::Full);
        assert!(!renderer.layers_fx().blur_atlas.active_pages()[0].capture_cmds.is_empty());
        submit_draw(&mut renderer);

        // Dropping `blur_pool` on Direct/Reduced tiers also fails closed and recreates it next frame.
        if sigma > 1.33 {
            renderer.layers_fx_mut().release_blur_pool();
            assert!(!renderer.can_keep_unchanged_layers(instances.len(), viewport, &staging_of(&renderer)));
            instances[dot_idx].fill = [0.6, 0.4, 0.8, 1.0];
            renderer.next_instances(8, None, &instances);
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, viewport);
            assert!(!renderer.layers_fx().blur_pool.is_empty(), "sigma={sigma}: dropped blur_pool must be recreated");
            assert!(!renderer.layers_fx().blur_atlas.active_pages()[0].skip_blur);
            submit_draw(&mut renderer);
        }
    }

    // 2. Partial-damage `cycle_leaves_layers()` fast path (disjoint pulsing dot) right after
    //    `trim_unused()` must also exit kept-layer reuse and rebuild `capture_cmds`.
    {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.attach_gpu(&gpu);
        let copy_target = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("blur-atlas-trim-partial-target"),
            size: rune_gpu::Extent3d { width: viewport.0, height: viewport.1, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: rune_gpu::TextureDimension::D2, format: OFFSCREEN_FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let copy_view = copy_target.create_view(&Default::default());
        let mut atlas = crate::text::TextSystem::default().atlas;
        let mut instances = vec![
            Instance::begin_layer([8.0, 8.0, 80.0, 80.0], NO_CLIP, LayerSpec { blur: 8.0, ..Default::default() }),
            super::tests::rect([8.0, 8.0, 80.0, 80.0], [0.9, 0.3, 0.2, 1.0]),
            Instance::end_layer(),
            Instance::begin_layer([104.0, 8.0, 24.0, 24.0], NO_CLIP, LayerSpec { opacity: 0.7, ..Default::default() }),
            super::tests::rect([104.0, 8.0, 24.0, 24.0], [0.2, 0.5, 0.9, 1.0]),
            Instance::end_layer(),
        ];
        for _ in 0..18 { instances.push(super::tests::rect([8.0, 120.0, 4.0, 4.0], [0.3, 0.3, 0.3, 1.0])); }
        let dot_idx = instances.len() as u32;
        instances.push(super::tests::rect([210.0, 110.0, 16.0, 16.0], [0.1, 0.9, 0.3, 1.0]));

        for step in 1..=3u64 {
            if step == 2 { instances[4].fill = [0.3, 0.6, 0.8, 1.0]; }
            renderer.next_instances(if step == 1 { 1 } else { 2 }, None, &instances);
            if step >= 2 {
                renderer.arm_damage_culled(&gpu.device, &gpu.queue, &instances, &[[208, 108, 20, 20]], clear, viewport, OFFSCREEN_FORMAT, true);
            }
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, viewport);
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &copy_view, clear);
            let drawn = renderer.damage_drawn();
            renderer.submit(&gpu.queue, enc);
            let _ = gpu.device.poll(rune_gpu::PollType::wait_indefinitely());
            if step >= 2 { assert!(drawn.is_ok(), "step {step} damage_drawn failed: {drawn:?}"); }
        }
        instances[dot_idx as usize].fill = [0.2, 0.8, 0.4, 1.0];
        let warm = renderer.arm_loop(&gpu.device, &gpu.queue, 2, &instances, &[dot_idx], clear, viewport, OFFSCREEN_FORMAT, true);
        assert!(warm.is_ok() && renderer.cycle_leaves_layers());
        renderer.next_instances(2, Some(vec![dot_idx]), &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, viewport);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &copy_view, clear);
        let _ = renderer.damage_drawn();
        renderer.submit(&gpu.queue, enc);
        let _ = gpu.device.poll(rune_gpu::PollType::wait_indefinitely());
        assert_eq!(renderer.layers_fx().blur_atlas.active_pages()[0].capture_mode, PageCaptureMode::Skip);
        assert!(renderer.layers_fx().blur_atlas.active_pages()[0].capture_cmds.is_empty());

        renderer.trim_unused(&mut atlas.resident_caches, &images);
        let prepares_before = renderer.layers_fx().prepares;
        instances[dot_idx as usize].fill = [0.9, 0.8, 0.1, 1.0];
        let armed = renderer.arm_loop(&gpu.device, &gpu.queue, 2, &instances, &[dot_idx], clear, viewport, OFFSCREEN_FORMAT, true);
        assert!(armed.is_ok() && renderer.cycle_leaves_layers());
        renderer.next_instances(2, Some(vec![dot_idx]), &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, viewport);
        assert!(renderer.layers_fx().prepares > prepares_before, "cycle_leaves_layers must re-prepare after trim_unused");
        let page = &renderer.layers_fx().blur_atlas.active_pages()[0];
        assert_eq!(page.capture_mode, PageCaptureMode::Full);
        assert!(!page.capture_cmds.is_empty(), "cycle_leaves_layers recapture must rebuild capture_cmds");
        assert!(!page.skip_blur);
    }
}