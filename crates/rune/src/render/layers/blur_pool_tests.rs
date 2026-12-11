use super::*;
use crate::render::residency::GpuResourceKind;
use crate::{Color, Cx, El, Env, Runtime, el};

#[cfg(not(target_arch = "wasm32"))]
fn blurred_tile(bounds: [f32; 4], sigma: f32, color: [f32; 4]) -> Vec<Instance> {
    vec![
        Instance::begin_layer(bounds, NO_CLIP, LayerSpec { blur: sigma, ..Default::default() }),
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
fn shared_blur_scratch_pool_reuses_one_scratch_across_many_blurs_with_pixel_parity() {
    use super::tests::pixels;
    let Some(gpu) = Gpu::test_headless() else { return };
    let viewport = (256u32, 256u32);
    let target = Offscreen::with_format(&gpu.device, viewport.0, viewport.1, OFFSCREEN_FORMAT_LINEAR);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    let mut atlas = crate::text::TextSystem::default().atlas;

    // 16 non-overlapping tiles with mixed Direct (sigma = 2.0) and Reduced (sigma = 6.0) blurs
    // and varying tile sizes: all 16 share ONE primary scratch + ONE work scratch.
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
    assert_eq!(renderer.layer_stats().targets, 16);
    assert_eq!(
        renderer.layers.blur_pool.allocations(),
        2,
        "16 mixed Direct+Reduced blurs must share 1 primary + 1 reduced work scratch",
    );
    let usage = renderer.gpu_resource_usage();
    assert_eq!(usage.count(GpuResourceKind::LayerBlurScratch), 2);
    let combined = pixels(&gpu, &renderer, &target);

    // Verify exact pixel parity against rendering representative Direct and Reduced tiles alone
    // on a fresh renderer (proving sequential reuse of the shared scratch leaves zero cross-tile bleed).
    for &check_idx in &[0usize, 1, 6, 15] {
        let (bounds, sigma, color) = tiles[check_idx];
        let single_scene = blurred_tile(bounds, sigma, color);
        let mut solo = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
        solo.prepare(&gpu.device, &gpu.queue, &mut atlas, &single_scene, viewport);
        let solo_px = pixels(&gpu, &solo, &target);
        let x0 = (check_idx % 4) * 64;
        let y0 = (check_idx / 4) * 64;
        for y in y0..y0 + 64 {
            for x in x0..x0 + 64 {
                let at = (y * viewport.0 as usize + x) * 4;
                for c in 0..4 {
                    assert!(
                        combined[at + c].abs_diff(solo_px[at + c]) <= 1,
                        "tile {check_idx} ({x},{y}) ch={c}: pooled={} solo={}",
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
    assert_eq!(renderer.layers.blur_pool.allocations(), 1);
    assert_eq!(renderer.gpu_resource_usage().count(GpuResourceKind::LayerBlurScratch), 1);

    // Clearing the scene drops the shared blur scratch pool and all target blur pool bindings.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], viewport);
    assert!(renderer.layers.blur_pool.is_empty());
    assert!(!renderer.layers.has_blur_pool_bindings());
    assert_eq!(renderer.gpu_resource_usage().count(GpuResourceKind::LayerBlurScratch), 0);
}

#[test]
fn small_transition_blur_entrances_blur_cleanly_with_one_shared_scratch() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    fn view(show: &bool, _: &mut Cx<bool>) -> El {
        let tr = rune_motion::Transition::scale(0.96)
            .combined(rune_motion::Transition::opacity())
            .combined(rune_motion::Transition::blur(2.0));
        el().size(256.0, 128.0).children(
            (*show)
                .then(|| {
                    (0..6usize).map(move |i| {
                        el().key(format!("small-{i}"))
                            .absolute(i as f32 * 40.0, 16.0)
                            .size(32.0, 32.0)
                            .fill(Color::WHITE)
                            .transition(tr)
                    })
                })
                .into_iter()
                .flatten(),
        )
    }
    let mut rt = Runtime::new(false, view, (256.0, 128.0), Env::new(true, 1.0));
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    rt.frame(0.0);
    rt.state = true;
    rt.invalidate();
    rt.frame(0.0);
    rt.frame(0.05);

    let blurred_layers = rt
        .instances
        .iter()
        .filter(|i| i.params[1] == KIND_LAYER && i.params[2] > 0.0)
        .count();
    assert_eq!(blurred_layers, 6, "all 6 (<= 8) Transition::blur entrances must blur");

    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (256, 128));
    assert_eq!(renderer.layer_stats().targets, 6);
    assert_eq!(
        renderer.layers.blur_pool.allocations(),
        1,
        "all 6 entering tiles must share 1 blur scratch texture",
    );
    assert_eq!(renderer.gpu_resource_usage().count(GpuResourceKind::LayerBlurScratch), 1);
}

#[test]
fn large_transition_blur_burst_bounds_targets_passes_and_scratch_memory() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    const COUNT: usize = 64;
    fn view(show: &bool, _: &mut Cx<bool>) -> El {
        let tr = rune_motion::Transition::scale(0.96)
            .combined(rune_motion::Transition::opacity())
            .combined(rune_motion::Transition::blur(2.0));
        el().size(640.0, 480.0).children(
            (*show)
                .then(|| {
                    (0..COUNT).map(move |i| {
                        el().key(format!("tile-{i}"))
                            .absolute((i % 8) as f32 * 76.0, (i / 8) as f32 * 56.0)
                            .size(64.0, 44.0)
                            .fill(Color::WHITE)
                            .transition(tr)
                            .enter_delay(i as f32 * 0.008)
                    })
                })
                .into_iter()
                .flatten(),
        )
    }
    let mut rt = Runtime::new(false, view, (640.0, 480.0), Env::new(true, 1.0));
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let cap = rune_motion::Scene::MAX_CONCURRENT_PRESENCE_BLURS;

    rt.frame(0.0);
    rt.state = true;
    rt.invalidate();
    rt.frame(0.0);

    let mut peak_targets = 0usize;
    let mut peak_extra_passes = 0usize;
    let mut peak_scratch_allocs = 0u32;
    let mut saw_blur = false;
    for _ in 0..20 {
        rt.frame(0.03);
        let blurred = rt
            .instances
            .iter()
            .filter(|i| i.params[1] == KIND_LAYER && i.params[2] > 0.0)
            .count();
        assert!(
            blurred <= cap,
            "concurrent Transition::blur layers ({blurred}) must stay <= {cap}",
        );
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (640, 480));
        let stats = renderer.layer_stats();
        let scratch_allocs = renderer.layers.blur_pool.allocations();
        peak_targets = peak_targets.max(stats.targets);
        peak_extra_passes = peak_extra_passes.max(stats.extra_passes);
        peak_scratch_allocs = peak_scratch_allocs.max(scratch_allocs);
        saw_blur |= blurred > 0;
        assert!(
            stats.targets <= cap,
            "64-tile burst targets ({}) must stay bounded <= {cap}",
            stats.targets,
        );
        assert!(
            stats.extra_passes <= cap * 3,
            "64-tile burst extra passes ({}) must stay bounded <= {}",
            stats.extra_passes,
            cap * 3,
        );
        assert!(
            scratch_allocs <= 1,
            "Direct blur scratch pool must hold at most 1 texture, got {scratch_allocs}",
        );
        assert_eq!(
            renderer.gpu_resource_usage().count(GpuResourceKind::LayerBlurScratch),
            scratch_allocs,
        );
    }
    assert!(saw_blur, "first {cap} tiles of the burst must still blur");
    assert!(peak_targets <= cap && peak_extra_passes <= cap * 3 && peak_scratch_allocs == 1);

    // Once the staggered entrance finishes, all targets and blur scratch release cleanly.
    for _ in 0..120 {
        rt.frame(1.0 / 30.0);
    }
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (640, 480));
    assert_eq!(renderer.layer_stats().targets, 0);
    assert_eq!(renderer.layer_stats().extra_passes, 0);
    assert!(renderer.layers.blur_pool.is_empty());
}

#[test]
fn explicit_el_blur_is_never_dropped_during_transition_blur_burst() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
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
    let cap = rune_motion::Scene::MAX_CONCURRENT_PRESENCE_BLURS;

    // Frame 0: 16 explicit El::blur elements all blur, sharing 1 scratch texture.
    rt.frame(0.0);
    let static_blurred = rt
        .instances
        .iter()
        .filter(|i| i.params[1] == KIND_LAYER && i.params[2] > 0.0)
        .count();
    assert_eq!(static_blurred, EXPLICIT);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (400, 320));
    assert_eq!(renderer.layer_stats().targets, EXPLICIT);
    assert_eq!(renderer.layers.blur_pool.allocations(), 1);

    // Frame 1: 32-element Transition::blur burst arrives alongside the 16 explicit blurs.
    // All 16 explicit blurs stay intact, at most `cap` burst tiles blur, and ALL share 1 scratch.
    rt.state = true;
    rt.invalidate();
    rt.frame(0.0);
    rt.frame(0.05);
    let active_blurred = rt
        .instances
        .iter()
        .filter(|i| i.params[1] == KIND_LAYER && i.params[2] > 0.0)
        .count();
    assert_eq!(
        active_blurred,
        EXPLICIT + cap,
        "all {EXPLICIT} explicit El::blur layers stay intact beside {cap} capped Transition::blur layers",
    );
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (400, 320));
    assert_eq!(renderer.layer_stats().targets, EXPLICIT + cap);
    assert_eq!(renderer.layers.blur_pool.allocations(), 1);
    assert_eq!(renderer.gpu_resource_usage().count(GpuResourceKind::LayerBlurScratch), 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn parked_retained_and_give_back_targets_hold_zero_stale_blur_bind_groups() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let viewport = (128u32, 128u32);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let images = ImageAtlas::default();
    let bounds = [16.0, 16.0, 48.0, 48.0];
    let color = [0.2, 0.6, 0.9, 1.0];

    // 1. Parking an uncached Reduced-blur target drops its blur scratch and pool bind groups.
    let uncached = blurred_tile(bounds, 6.0, color);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &uncached, viewport);
    assert_eq!(renderer.layers.blur_pool.allocations(), 2);
    assert!(renderer.layers.has_blur_pool_bindings());

    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], viewport);
    assert!(renderer.spare_layers() >= 1, "cleared uncached target should park in spare");
    assert!(renderer.layers.blur_pool.is_empty());
    assert!(
        !renderer.layers.has_blur_pool_bindings(),
        "parked spare targets must hold zero stale blur pool bind groups",
    );
    assert!(renderer.layers.spare.iter().all(|t| t.blur.is_none()));

    // 2. Hiding a cached Reduced-blur target moves it to `retained` and clears its pool bind groups.
    let cached_v1 = cached_blurred_tile(bounds, 6.0, color, 42, 1);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &cached_v1, viewport);
    assert_eq!(renderer.layers.blur_pool.allocations(), 2);
    assert!(renderer.layers.has_blur_pool_bindings());

    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], viewport);
    assert_eq!(renderer.layers.retained.len(), 1);
    assert!(renderer.layers.blur_pool.is_empty());
    assert!(
        !renderer.layers.has_blur_pool_bindings(),
        "retained targets must hold zero stale blur pool bind groups after pool release",
    );

    // 3. `give_back(true)` after a fresh cache render keeps the cache target but drops blur
    //    scratch and pool bind groups so released scratch textures are never pinned in VRAM.
    let cached_v2 = cached_blurred_tile(bounds, 6.0, color, 42, 2);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &cached_v2, viewport);
    assert_eq!(renderer.layers.blur_pool.allocations(), 2);
    assert!(renderer.layers.has_blur_pool_bindings());

    renderer.give_back(true, &mut atlas.resident_caches, &images);
    assert_eq!(
        renderer.layers.targets[0].as_ref().and_then(|t| t.cache),
        Some((42, 2)),
        "active non-image cache target survives give_back(true)",
    );
    assert!(
        renderer.layers.targets[0].as_ref().unwrap().blur.is_none(),
        "give_back(true) must clear blur scratch on surviving newly rendered cache targets",
    );
    assert!(renderer.layers.blur_pool.is_empty());
    assert!(
        !renderer.layers.has_blur_pool_bindings(),
        "give_back(true) must leave zero blur pool bind groups",
    );

    // 4. Waking and calling `drop_layer_blur()` also releases pool textures and all bind groups.
    let cached_v3 = cached_blurred_tile(bounds, 6.0, color, 42, 3);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &cached_v3, viewport);
    assert_eq!(renderer.layers.blur_pool.allocations(), 2);
    assert!(renderer.layers.has_blur_pool_bindings());

    renderer.drop_layer_blur();
    assert!(renderer.layers.blur_pool.is_empty());
    assert!(
        !renderer.layers.has_blur_pool_bindings(),
        "drop_layer_blur must leave zero blur pool bind groups",
    );
}
