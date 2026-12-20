use std::sync::Arc;

use bytemuck::Zeroable;

use super::{
    BoundedList, BoundedLru, DeviceId, MAX_PIPELINES_PER_FAMILY, UberKey, for_device,
    is_registered, windfoil_precompiled, without_cache,
};
use crate::render::{
    Blend, Gpu, Instance, KIND_BACKDROP_BLUR, KIND_RECT, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT,
    OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer, backdrop_blur, layer_blur,
    surface_alpha::AlphaSurface,
};

#[cfg(not(target_arch = "wasm32"))]
use crate::render::csd_corners::CsdCorners;

#[cfg(feature = "test-gpu-counters")]
fn hal_counters(device: &rune_gpu::Device) -> (isize, isize) {
    let c = device.get_internal_counters().hal;
    (c.shader_modules.read(), c.render_pipelines.read())
}

fn rect(bounds: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance { rect: bounds, fill, clip: NO_CLIP, params: [0.0, KIND_RECT, 0.0, 1.0], ..Instance::zeroed() }
}

fn render_one(gpu: &Gpu, renderer: &mut Renderer, target: &Offscreen, instances: &[Instance]) -> Vec<u8> {
    let mut atlas = crate::text::TextSystem::default().atlas;
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, instances, (target.width, target.height));
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, [0.0; 4]);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

#[test]
fn bounded_list_evicts_oldest_entries_at_capacity() {
    let mut list = BoundedList::<usize, usize>::default();
    for i in 0..(MAX_PIPELINES_PER_FAMILY + 4) {
        list.insert(i, i * 10);
    }
    assert_eq!(list.len(), MAX_PIPELINES_PER_FAMILY);
    for evicted in 0..4 {
        assert_eq!(list.get(&evicted), None, "oldest entry {evicted} must be evicted");
    }
    for kept in 4..(MAX_PIPELINES_PER_FAMILY + 4) {
        assert_eq!(list.get(&kept), Some(kept * 10));
    }
}

#[test]
fn bounded_lru_refreshes_recency_and_evicts_least_recently_used() {
    let mut lru = BoundedLru::<usize, usize, 3>::default();
    assert_eq!(lru.insert(0, 0), None);
    assert_eq!(lru.insert(1, 10), None);
    assert_eq!(lru.insert(2, 20), None);
    assert_eq!(lru.len(), 3);

    // Accessing key 0 makes it MRU, so key 1 becomes the LRU victim.
    assert_eq!(lru.get(&0), Some(0));
    assert_eq!(lru.insert(3, 30), Some(10));
    assert_eq!(lru.len(), 3);
    assert_eq!(lru.get(&1), None, "least recently used key 1 must be evicted");
    assert_eq!(lru.get(&0), Some(0));
    assert_eq!(lru.get(&2), Some(20));
    assert_eq!(lru.get(&3), Some(30));

    // Overwriting an existing key returns its previous value and promotes it to MRU.
    assert_eq!(lru.insert(0, 100), Some(0));
    assert_eq!(lru.insert(4, 40), Some(20));
    assert_eq!(lru.get(&2), None, "key 2 should be evicted after key 0 was refreshed");
    assert_eq!(lru.get(&0), Some(100));
    assert_eq!(lru.get(&3), Some(30));
    assert_eq!(lru.get(&4), Some(40));

    // Zero-capacity LRU rejects inserts cleanly without panicking.
    let mut empty = BoundedLru::<usize, usize, 0>::default();
    assert_eq!(empty.insert(7, 70), Some(70));
    assert_eq!(empty.len(), 0);
}

#[test]
fn two_renderers_on_same_gpu_share_uber_shaders_layouts_and_pipelines() {
    let Some(gpu) = Gpu::test_headless() else { return };
    assert!(is_registered(&gpu.device));

    let mut r1 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r1.wait_pinned();

    #[cfg(feature = "test-gpu-counters")]
    let before = hal_counters(&gpu.device);

    let mut r2 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r2.wait_pinned();

    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(
        hal_counters(&gpu.device),
        before,
        "second Renderer on the same Gpu must create zero extra shader modules or render pipelines",
    );

    assert_eq!(r1.pipeline, r2.pipeline, "renderers on one device share the uber pipeline");
    let (s1, s2) = (r1.shader.as_ref().expect("r1 shader resident"), r2.shader.as_ref().expect("r2 shader resident"));
    assert_eq!(s1.vertex, s2.vertex, "renderers share uber vertex module");
    assert_eq!(s1.fragment, s2.fragment, "renderers share uber fragment module");
    assert_eq!(r1.bind_layout, r2.bind_layout, "renderers share uber bind group layout");
    assert_eq!(r1.layout, r2.layout, "renderers share uber pipeline layout");
    assert_ne!(r1.globals, r2.globals, "mutable uniform buffers remain per-Renderer");
    assert_ne!(r1.atlas, r2.atlas, "mutable glyph atlases remain per-Renderer");
    assert_ne!(r1.device_key(), r2.device_key(), "each Renderer keeps its own DeviceKey");

    // Both renderers draw independently without interfering with each other's state.
    let t1 = Offscreen::new(&gpu.device, 16, 16);
    let t2 = Offscreen::new(&gpu.device, 16, 16);
    let p1 = render_one(&gpu, &mut r1, &t1, &[rect([0.0, 0.0, 16.0, 16.0], [1.0, 0.0, 0.0, 1.0])]);
    let p2 = render_one(&gpu, &mut r2, &t2, &[rect([0.0, 0.0, 16.0, 16.0], [0.0, 0.0, 1.0, 1.0])]);
    let center = (8 * 16 + 8) * 4;
    assert_eq!(&p1[center..center + 4], &[255, 0, 0, 255]);
    assert_eq!(&p2[center..center + 4], &[0, 0, 255, 255]);
}

#[test]
fn classic_renderers_share_pipelines_and_shaders() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let c1 = Renderer::new_classic(&gpu.device, OFFSCREEN_FORMAT);
    let c2 = Renderer::new_classic(&gpu.device, OFFSCREEN_FORMAT);
    assert_eq!(c1.pipeline, c2.pipeline);
    assert_eq!(c1.shader.as_ref().expect("c1 shader").vertex, c2.shader.as_ref().expect("c2 shader").vertex);
    assert_eq!(c1.bind_layout, c2.bind_layout);
}

#[test]
fn builtin_passes_share_pipelines_and_shaders_on_same_device() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut r1 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut r2 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    // BlurAtlasPipelines is an optional per-renderer batching pass outside DevicePipelineCache.
    r1.breakers.blur_atlas = crate::render::breaker::Health::Broken;
    r2.breakers.blur_atlas = crate::render::breaker::Health::Broken;
    r1.wait_pinned();
    r2.wait_pinned();

    // Isolated layers + PlusLighter + LayerBlur + BackdropBlur on r1 populate the cache.
    let target = Offscreen::new(&gpu.device, 32, 32);
    let scene = [
        rect([0.0, 0.0, 32.0, 32.0], [0.2, 0.3, 0.4, 1.0]),
        Instance::begin_layer(
            [4.0, 4.0, 16.0, 16.0],
            NO_CLIP,
            LayerSpec { opacity: 0.7, blend: Blend::PlusLighter, blur: 3.0, ..Default::default() },
        ),
        rect([4.0, 4.0, 16.0, 16.0], [0.8, 0.2, 0.2, 1.0]),
        Instance::end_layer(),
        Instance {
            rect: [0.0, 16.0, 32.0, 16.0],
            fill: [0.0, 0.0, 0.0, 1.0],
            clip: NO_CLIP,
            params: [4.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
            ..Instance::zeroed()
        },
    ];
    let _ = render_one(&gpu, &mut r1, &target, &scene);
    r1.wait_pinned();

    // Trigger LayerBlur, AlphaSurface, CsdCorners, and BackdropBlur directly too.
    let lb1 = layer_blur::Pipeline::new(&gpu.device, r1.layer_format());
    let alpha1 = AlphaSurface::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR, (8, 8));
    #[cfg(not(target_arch = "wasm32"))]
    let csd1 = CsdCorners::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut bb1 = backdrop_blur::WarmedBackdropBlur::new(&gpu.device, &r1.bind_layout, r1.uber_key, r1.layer_format());
    bb1.ensure_composite(&gpu.device, OFFSCREEN_FORMAT);
    let blit1 = r1
        .prefer_backdrop_blit
        .then(|| crate::render::pass::blit::BackdropBlit::new(&gpu.device, OFFSCREEN_FORMAT));

    #[cfg(feature = "test-gpu-counters")]
    let before = hal_counters(&gpu.device);

    // Second renderer and second pass instances on the same device must hit the cache.
    let _ = render_one(&gpu, &mut r2, &target, &scene);
    let lb2 = layer_blur::Pipeline::new(&gpu.device, r2.layer_format());
    let alpha2 = AlphaSurface::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR, (8, 8));
    #[cfg(not(target_arch = "wasm32"))]
    let csd2 = CsdCorners::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut bb2 = backdrop_blur::WarmedBackdropBlur::new(&gpu.device, &r2.bind_layout, r2.uber_key, r2.layer_format());
    bb2.ensure_composite(&gpu.device, OFFSCREEN_FORMAT);
    let blit2 = r2
        .prefer_backdrop_blit
        .then(|| crate::render::pass::blit::BackdropBlit::new(&gpu.device, OFFSCREEN_FORMAT));

    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(
        hal_counters(&gpu.device),
        before,
        "recreating built-in passes on the same Gpu must allocate zero new shader modules or pipelines",
    );

    // Ensure r1 and r2 share the additive and layer-blur pipelines.
    assert_eq!(r1.layers.additive, r2.layers.additive);
    assert!(r1.layers.additive.is_some());
    assert!(r1.layers_fx().blur.is_some() && r2.layers_fx().blur.is_some());
    let _ = (lb1, lb2, alpha1, alpha2, bb1, bb2, blit1, blit2);
    #[cfg(not(target_arch = "wasm32"))]
    let _ = (csd1, csd2);

    // Format switch on r2 reuses the pipeline already cached by r1.
    r1.set_format(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    r1.wait_pinned();
    #[cfg(feature = "test-gpu-counters")]
    let before_switch = hal_counters(&gpu.device);
    r2.set_format(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    r2.wait_pinned();
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(
        hal_counters(&gpu.device),
        before_switch,
        "switching a second Renderer to an already-built format reuses cached pipelines",
    );
    assert_eq!(r1.pipeline, r2.pipeline);
}

#[test]
fn damage_blit_and_clear_pipelines_are_cached_per_device() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut r1 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut r2 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let target = Offscreen::new(&gpu.device, 32, 32);
    let rects = [rect([2.0, 2.0, 12.0, 12.0], [1.0, 0.5, 0.2, 1.0])];

    // Transparent clear + non-COPY_DST blit path builds both Clear and Blit pipelines on r1.
    for _ in 0..2 {
        r1.prepare(&gpu.device, &gpu.queue, &mut atlas, &rects, (32, 32));
        r1.arm_damage(&gpu.device, &gpu.queue, &[[2, 2, 12, 12]], [0.0; 4], (32, 32), OFFSCREEN_FORMAT, false);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        r1.draw(&mut enc, &target.view, [0.0; 4]);
        r1.submit(&gpu.queue, enc);
    }

    r1.wait_pinned();
    let cache = for_device(&gpu.device).expect("live cache");
    assert!(cache.get_damage_blit(OFFSCREEN_FORMAT).is_some(), "damage blit pipeline cached");
    assert!(cache.get_damage_clear(OFFSCREEN_FORMAT).is_some(), "damage clear pipeline cached");

    #[cfg(feature = "test-gpu-counters")]
    let before = hal_counters(&gpu.device);
    for _ in 0..2 {
        r2.prepare(&gpu.device, &gpu.queue, &mut atlas, &rects, (32, 32));
        r2.arm_damage(&gpu.device, &gpu.queue, &[[2, 2, 12, 12]], [0.0; 4], (32, 32), OFFSCREEN_FORMAT, false);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        r2.draw(&mut enc, &target.view, [0.0; 4]);
        r2.submit(&gpu.queue, enc);
    }
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(
        hal_counters(&gpu.device),
        before,
        "second Renderer damage blit & clear must reuse cached pipelines",
    );
}

#[test]
fn cache_evicts_cleanly_on_gpu_mark_lost_and_on_gpu_drop() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let r = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let cache = for_device(&gpu.device).expect("registered cache");
    assert!(cache.total_entries() > 0);
    assert!(cache.uber_pipeline_count() > 0);

    // Eviction on mark_lost clears every cached GPU handle immediately and refuses new inserts.
    gpu.mark_lost();
    assert!(!is_registered(&gpu.device), "mark_lost must unregister the device");
    assert!(for_device(&gpu.device).is_none(), "lost device must not return a cache");
    assert_eq!(cache.total_entries(), 0, "mark_lost must drop all cached pipelines/shaders");
    cache.put_uber_pipeline(
        super::UberPipelineKey {
            uber: super::UberKey::Classic { precompiled: false },
            format: OFFSCREEN_FORMAT,
            vertex_entry: "vs",
            blend: Blend::SourceOver,
        },
        r.pipeline.clone(),
    );
    assert_eq!(cache.total_entries(), 0, "evicted cache must reject post-eviction inserts");
    drop((r, cache, gpu));

    // Eviction on Gpu::drop releases the cache immediately without leaking any handles.
    let Some(gpu2) = Gpu::test_headless() else { return };
    let r2 = Renderer::new(&gpu2.device, OFFSCREEN_FORMAT);
    let weak = Arc::downgrade(&for_device(&gpu2.device).expect("registered cache"));
    assert!(weak.upgrade().is_some_and(|c| c.total_entries() > 0));
    drop(r2);
    drop(gpu2);
    assert!(weak.upgrade().is_none(), "dropping Gpu must release its DevicePipelineCache");
}

#[test]
fn cache_evicts_on_device_destroy_lost_callback() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let _r = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let cache = for_device(&gpu.device).expect("registered cache");
    assert!(cache.total_entries() > 0);

    gpu.device.destroy();
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).ok();
    assert!(gpu.is_lost(), "destroyed device triggers lost callback");
    assert!(!is_registered(&gpu.device), "lost callback must unregister the device");
    assert_eq!(cache.total_entries(), 0, "lost callback must clear all cached GPU handles");
}

#[test]
fn separate_gpu_devices_have_distinct_identities_and_never_collide() {
    let Some(gpu_a) = Gpu::test_headless() else { return };
    let Some(gpu_b) = Gpu::test_headless() else { return };
    assert_ne!(
        DeviceId::of(&gpu_a.device),
        DeviceId::of(&gpu_b.device),
        "distinct live wgpu::Devices must have distinct DeviceIds",
    );
    let mut ra = Renderer::new(&gpu_a.device, OFFSCREEN_FORMAT);
    let mut rb = Renderer::new(&gpu_b.device, OFFSCREEN_FORMAT);
    let ta = Offscreen::new(&gpu_a.device, 8, 8);
    let tb = Offscreen::new(&gpu_b.device, 8, 8);
    let pa = render_one(&gpu_a, &mut ra, &ta, &[rect([0.0, 0.0, 8.0, 8.0], [0.0, 1.0, 0.0, 1.0])]);
    let pb = render_one(&gpu_b, &mut rb, &tb, &[rect([0.0, 0.0, 8.0, 8.0], [1.0, 1.0, 0.0, 1.0])]);
    let center = (4 * 8 + 4) * 4;
    assert_eq!(&pa[center..center + 4], &[0, 255, 0, 255]);
    assert_eq!(&pb[center..center + 4], &[255, 255, 0, 255]);
}

#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[test]
fn live_surface_gpu_reuses_active_gpu_and_clears_on_loss_or_drop() {
    let _prewarm = crate::render::lock_prewarm_for_test();
    let Some(gpu) = Gpu::test_headless() else { return };
    let gpu = Arc::new(gpu);
    crate::render::surface_gpu(&gpu);

    let live = crate::render::live_surface_gpu().expect("live surface GPU should be reusable on Windows and Linux");
    assert!(Arc::ptr_eq(&live, &gpu));
    drop(live);

    gpu.mark_lost();
    assert!(crate::render::live_surface_gpu().is_none(), "lost GPU must not be reused");
    drop(gpu);

    let Some(gpu2) = Gpu::test_headless() else { return };
    let gpu2 = Arc::new(gpu2);
    crate::render::surface_gpu(&gpu2);
    assert!(crate::render::live_surface_gpu().is_some_and(|g| Arc::ptr_eq(&g, &gpu2)));
    drop(gpu2);
    assert!(crate::render::live_surface_gpu().is_none(), "dropped GPU must not stay alive in LIVE");
}

#[test]
fn without_cache_isolates_throwaway_renderer_and_restores_on_nested_or_unwind() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let cache = for_device(&gpu.device).expect("registered cache");
    assert_eq!(cache.total_entries(), 0);

    // Simulates web `pipelines::warm`, whose diverted `createRenderPipeline` returns a throwaway
    // `rgba8unorm` stand-in pipeline that must never enter the shared device cache.
    let warm = without_cache(|| {
        assert!(for_device(&gpu.device).is_none(), "for_device must return None inside without_cache");
        Renderer::new(&gpu.device, format)
    });
    assert_eq!(cache.total_entries(), 0, "throwaway renderer must not populate the device cache");
    assert_eq!(cache.uber_pipeline_count(), 0, "throwaway uber pipeline must not be cached");

    // The real renderer built afterwards builds real pipelines and populates the cache.
    let real1 = Renderer::new(&gpu.device, format);
    assert_ne!(real1.pipeline, warm.pipeline, "real renderer must not adopt the bypassed warm pipeline");
    assert_ne!(
        real1.shader.as_ref().expect("real1 shader").vertex,
        warm.shader.as_ref().expect("warm shader").vertex,
        "real renderer must not adopt the bypassed shader",
    );
    assert!(cache.total_entries() > 0, "real renderer must populate the device cache");

    // Subsequent real renderers (e.g. shared-device web islands) reuse the real cached pipeline.
    let real2 = Renderer::new(&gpu.device, format);
    assert_eq!(real2.pipeline, real1.pipeline, "subsequent real renderers share the cached real pipeline");

    // `without_cache` also bypasses reads when the cache is already populated.
    let warm2 = without_cache(|| Renderer::new(&gpu.device, format));
    assert_ne!(warm2.pipeline, real1.pipeline, "without_cache must bypass reads from populated cache");

    // Nested scopes and panics must restore cache access cleanly.
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        without_cache(|| {
            without_cache(|| {
                assert!(for_device(&gpu.device).is_none());
            });
            assert!(for_device(&gpu.device).is_none(), "outer without_cache must stay active");
            panic!("simulated unwind");
        });
    }));
    assert!(unwound.is_err(), "simulated panic must unwind");
    assert!(for_device(&gpu.device).is_some(), "without_cache must restore cache access after unwind");
}

#[test]
fn uber_refused_transitions_to_unavailable_and_ignores_outlines_wanted() {
    use crate::render::variant::{Effect, Event, Uber};
    use crate::text::outline::Support;

    let mut state = Uber::Classic;
    assert_eq!(state.support(), Support::Untried);

    let build: Vec<_> = state.step(Event::OutlinesWanted).into_iter().collect();
    assert_eq!(build, vec![Effect::Build]);
    assert_eq!(state.support(), Support::Untried);

    let refused: Vec<_> = state.step(Event::Refused("link failed".into())).into_iter().collect();
    assert_eq!(refused, vec![Effect::Fallback("link failed".into())]);
    assert_eq!(state.support(), Support::Unavailable);
    assert!(state.outlines().is_none());

    let retry: Vec<_> = state.step(Event::OutlinesWanted).into_iter().collect();
    assert!(retry.is_empty(), "Unavailable must ignore subsequent OutlinesWanted events");
    assert_eq!(state.support(), Support::Unavailable);
}

#[test]
fn deferred_windfoil_fallback_leaves_cache_clean_and_marks_unavailable() {
    use crate::render::variant::Event;
    use crate::text::outline::{OutlineStore, Support, WIDTH};

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let format = OFFSCREEN_FORMAT;
    let cache = for_device(&gpu.device).expect("registered cache");
    let windfoil_key = UberKey::Windfoil { precompiled: windfoil_precompiled() };
    assert_eq!(cache.total_entries(), 0);

    // Simulate `platform::web::pipelines::build_deferred(device, format, false)`:
    // unverified Windfoil shaders and pipelines must not enter `DevicePipelineCache`.
    let unverified_windfoil = without_cache(|| {
        let mut r = Renderer::try_new(&gpu.device, format).expect("deferred windfoil build");
        if r.uber_shader() == "classic" {
            // macOS starts `try_new` in Classic; drive Windfoil inside the bypass scope so
            // every platform exercises Windfoil cache isolation.
            let switched = r.select(&gpu.device, Event::OutlinesWanted);
            assert!(switched || r.uber_shader() == "unavailable");
        }
        r
    });
    assert_eq!(cache.total_entries(), 0, "deferred Windfoil build must not populate cache");
    assert!(cache.get_uber(windfoil_key).is_none(), "unverified Windfoil uber must not be cached");
    assert!(
        cache.get_fill_pipeline(windfoil_key).is_none(),
        "unverified Windfoil fill pipeline must not be cached",
    );
    let rejected_pipeline = unverified_windfoil.pipeline.clone();
    let rejected_vertex = unverified_windfoil.shader.as_ref().expect("unverified shader").vertex.clone();
    drop(unverified_windfoil);

    // Simulate `GlLinkEffect::BuildClassic`: bypass cache for deferred Classic and mark Windfoil
    // permanently unavailable, while keeping plain `try_new_classic` in `Classic` (`Untried`).
    let mut fallback = without_cache(|| Renderer::try_new_classic(&gpu.device, format))
        .expect("deferred classic fallback");
    assert_eq!(
        fallback.uber_shader(),
        "classic",
        "try_new_classic must preserve desktop Untried default",
    );
    assert_eq!(fallback.uber.support(), Support::Untried);

    fallback.mark_windfoil_unavailable();
    fallback.mark_windfoil_unavailable();
    assert_eq!(fallback.uber_shader(), "unavailable");
    assert_eq!(fallback.uber.support(), Support::Unavailable);
    assert!(fallback.uber.outlines().is_none());
    assert_eq!(cache.total_entries(), 0, "deferred Classic build must not populate cache");

    let mut atlas = crate::text::TextSystem::default().atlas;
    fallback.attach_text(&mut atlas);
    assert_eq!(atlas.outlines.support(), Support::Unavailable);

    // First frame with outline records must stay Classic without compiling or caching Windfoil.
    atlas.outlines = OutlineStore::from_texels(vec![[0; 4]; WIDTH as usize]);
    assert!(atlas.outlines.has_records());
    let classic_pipeline = fallback.pipeline.clone();
    let classic_vertex = fallback.shader.as_ref().expect("classic shader").vertex.clone();
    fallback.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (32, 32));
    assert_eq!(fallback.uber_shader(), "unavailable");
    assert!(fallback.uber.outlines().is_none());
    assert_eq!(fallback.pipeline, classic_pipeline);
    assert_eq!(fallback.shader.as_ref().expect("classic shader").vertex, classic_vertex);
    assert_ne!(fallback.pipeline, rejected_pipeline);
    assert_ne!(fallback.shader.as_ref().expect("classic shader").vertex, rejected_vertex);
    assert_eq!(atlas.outlines.support(), Support::Unavailable);
    assert!(
        cache.get_uber(windfoil_key).is_none(),
        "prepare on Unavailable renderer must not compile or cache Windfoil",
    );

    // Even if the device cache later holds a Windfoil entry, an `Unavailable` renderer must stay Classic.
    let mut cached_windfoil = Renderer::try_new(&gpu.device, format).expect("cached renderer");
    if cached_windfoil.uber_shader() == "classic" {
        let switched = cached_windfoil.select(&gpu.device, Event::OutlinesWanted);
        assert!(switched || cached_windfoil.uber_shader() == "unavailable");
    }
    fallback.prepare(&gpu.device, &gpu.queue, &mut atlas, &[], (32, 32));
    assert_eq!(fallback.uber_shader(), "unavailable");
    assert_eq!(fallback.pipeline, classic_pipeline);
    assert_eq!(fallback.shader.as_ref().expect("classic shader").vertex, classic_vertex);
    assert_ne!(fallback.pipeline, cached_windfoil.pipeline);
    assert_eq!(atlas.outlines.support(), Support::Unavailable);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn drop_shader_modules_clears_modules_keeps_pipelines_and_rebuilds_lazily() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut r1 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    // Keep startup auto-drop from releasing `r1.shader` during 2-frame priming on platforms
    // without an async pinned worker (macOS), so `give_back` below exercises the drop path.
    r1.effect_warm_fx_mut().startup_shader_drop = crate::render::effect_warm::StartupShaderDrop::Dropped;
    let mut atlas = crate::text::TextSystem::default().atlas;
    let target = Offscreen::new(&gpu.device, 32, 32);
    let rects = [rect([2.0, 2.0, 12.0, 12.0], [1.0, 0.5, 0.2, 1.0])];
    for _ in 0..2 {
        r1.prepare(&gpu.device, &gpu.queue, &mut atlas, &rects, (32, 32));
        r1.arm_damage(&gpu.device, &gpu.queue, &[[2, 2, 12, 12]], [0.0; 4], (32, 32), OFFSCREEN_FORMAT, false);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        r1.draw(&mut enc, &target.view, [0.0; 4]);
        r1.submit(&gpu.queue, enc);
    }
    r1.wait_pinned();
    let precompiled = super::pass_precompiled();
    let _alpha1 = AlphaSurface::new(&gpu.device, OFFSCREEN_FORMAT, (8, 8));
    let _csd1 = CsdCorners::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut bb1 = backdrop_blur::WarmedBackdropBlur::new(&gpu.device, &r1.bind_layout, r1.uber_key, r1.layer_format());
    bb1.ensure_composite(&gpu.device, OFFSCREEN_FORMAT);

    let cache = for_device(&gpu.device).expect("live cache");
    assert!(r1.shader.is_some());
    assert!(cache.get_uber(r1.uber_key).and_then(|u| u.shader).is_some());
    assert!(cache.get_backdrop_composite_base(r1.uber_key, precompiled).and_then(|b| b.composite).is_some());
    assert!(cache.get_surface_alpha_base(precompiled).and_then(|b| b.shaders).is_some());
    assert!(cache.get_damage_blit_base().and_then(|b| b.module).is_some());
    assert!(cache.get_damage_clear_base().and_then(|b| b.module).is_some());
    assert!(cache.get_csd_corners_shader().is_some());

    // Simulate idle rest: clear retained ShaderModules on the renderer and device cache.
    r1.give_back(false, &mut atlas.resident_caches, &crate::pixels::ImageAtlas::default());
    assert!(r1.shader.is_none(), "give_back must release Renderer::shader");
    assert!(cache.get_uber(r1.uber_key).expect("uber base kept").shader.is_none());
    assert!(cache.get_backdrop_composite_base(r1.uber_key, precompiled).expect("composite base kept").composite.is_none());
    assert!(cache.get_surface_alpha_base(precompiled).expect("alpha base kept").shaders.is_none());
    assert!(cache.get_damage_blit_base().expect("damage blit base kept").module.is_none());
    assert!(cache.get_damage_clear_base().expect("damage clear base kept").module.is_none());
    assert!(cache.get_csd_corners_shader().is_none());
    assert!(cache.get_lcd_shader(false).is_none() && cache.get_lcd_shader(true).is_none());

    // Compiled RenderPipelines stay cached and serve new instances with zero shader compiles.
    #[cfg(feature = "test-gpu-counters")]
    let after_drop = hal_counters(&gpu.device);
    let mut r2 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r2.wait_pinned();
    let _alpha2 = AlphaSurface::new(&gpu.device, OFFSCREEN_FORMAT, (8, 8));
    let _csd2 = CsdCorners::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut bb2 = backdrop_blur::WarmedBackdropBlur::new(&gpu.device, &r2.bind_layout, r2.uber_key, r2.layer_format());
    bb2.ensure_composite(&gpu.device, OFFSCREEN_FORMAT);
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(
        hal_counters(&gpu.device),
        after_drop,
        "cached format hits after drop_shader_modules must allocate zero shaders or pipelines",
    );
    assert_eq!(r1.pipeline, r2.pipeline);
    assert!(r2.shader.is_none(), "cache hit after rest must not recreate uber shader");
    assert!(cache.get_uber(r1.uber_key).expect("uber base kept").shader.is_none());

    // A brand-new uncached TextureFormat lazily recreates modules and renders cleanly.
    r1.set_format(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    r1.wait_pinned();
    bb2.ensure_composite(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    let _alpha_lin = AlphaSurface::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR, (8, 8));
    let _csd_lin = CsdCorners::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    assert!(r1.shader.is_some(), "new uncached format lazily refills Renderer::shader");
    assert!(cache.get_uber(r1.uber_key).and_then(|u| u.shader).is_some());
    assert!(cache.get_backdrop_composite_base(r1.uber_key, precompiled).and_then(|b| b.composite).is_some());
    assert!(cache.get_surface_alpha_base(precompiled).and_then(|b| b.shaders).is_some());
    assert!(cache.get_csd_corners_shader().is_some());
    let _ = bb1;
    drop(bb2);

    let target_lin = Offscreen::with_format(&gpu.device, 16, 16, OFFSCREEN_FORMAT_LINEAR);
    let px = render_one(&gpu, &mut r1, &target_lin, &[rect([0.0, 0.0, 16.0, 16.0], [0.0, 1.0, 0.0, 1.0])]);
    let center = (8 * 16 + 8) * 4;
    assert_eq!(&px[center..center + 4], &[0, 255, 0, 255]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn trim_unused_keeps_shader_modules_warm_while_give_back_releases_them() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut r1 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r1.attach_gpu(&gpu);
    let precompiled = super::pass_precompiled();
    let _alpha1 = AlphaSurface::new(&gpu.device, OFFSCREEN_FORMAT, (8, 8));
    let _csd1 = CsdCorners::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut bb1 = backdrop_blur::WarmedBackdropBlur::new(&gpu.device, &r1.bind_layout, r1.uber_key, r1.layer_format());
    bb1.ensure_composite(&gpu.device, OFFSCREEN_FORMAT);

    let cache = for_device(&gpu.device).expect("live cache");
    assert!(r1.shader.is_some());
    assert!(cache.get_uber(r1.uber_key).and_then(|u| u.shader).is_some());
    assert!(cache.get_backdrop_composite_base(r1.uber_key, precompiled).and_then(|b| b.composite).is_some());
    assert!(cache.get_surface_alpha_base(precompiled).and_then(|b| b.shaders).is_some());
    assert!(cache.get_csd_corners_shader().is_some());

    // Active periodic soft trim (30 s sustained drawing) MUST keep ShaderModules and DX12
    // shader_cache warm so active frames never stall on synchronous recompilation.
    let mut resident = Default::default();
    r1.trim_unused(&mut resident, &crate::pixels::ImageAtlas::default());
    assert!(r1.shader.is_some(), "active trim_unused must keep Renderer::shader warm");
    assert!(cache.get_uber(r1.uber_key).and_then(|u| u.shader).is_some());
    assert!(cache.get_backdrop_composite_base(r1.uber_key, precompiled).and_then(|b| b.composite).is_some());
    assert!(cache.get_surface_alpha_base(precompiled).and_then(|b| b.shaders).is_some());
    assert!(cache.get_csd_corners_shader().is_some());

    // True idle rest (give_back) releases ShaderModules and drains Windows DX12 shader_cache.
    r1.give_back(false, &mut resident, &crate::pixels::ImageAtlas::default());
    assert!(r1.shader.is_none(), "idle give_back must release Renderer::shader");
    assert!(cache.get_uber(r1.uber_key).expect("uber base kept").shader.is_none());
    assert!(cache.get_backdrop_composite_base(r1.uber_key, precompiled).expect("composite base kept").composite.is_none());
    assert!(cache.get_surface_alpha_base(precompiled).expect("alpha base kept").shaders.is_none());
    assert!(cache.get_csd_corners_shader().is_none());
    #[cfg(target_os = "windows")]
    assert_eq!(Renderer::clear_dx12_shader_cache(&gpu.device), 0, "idle give_back must drain DX12 shader_cache");

    // Compiled RenderPipelines remain cached and serve new instances with zero shader compiles.
    #[cfg(feature = "test-gpu-counters")]
    let after_rest = hal_counters(&gpu.device);
    let r2 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let _alpha2 = AlphaSurface::new(&gpu.device, OFFSCREEN_FORMAT, (8, 8));
    let _csd2 = CsdCorners::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut bb2 = backdrop_blur::WarmedBackdropBlur::new(&gpu.device, &r2.bind_layout, r2.uber_key, r2.layer_format());
    bb2.ensure_composite(&gpu.device, OFFSCREEN_FORMAT);
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(hal_counters(&gpu.device), after_rest, "cached hits after give_back allocate zero shaders or pipelines");
    assert_eq!(r1.pipeline, r2.pipeline);
    assert!(r2.shader.is_none());

    // An uncached format lazily recreates shader modules after give_back and renders cleanly.
    r1.set_format(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    r1.wait_pinned();
    assert!(r1.shader.is_some(), "uncached format lazily refills Renderer::shader after give_back");
    assert!(cache.get_uber(r1.uber_key).and_then(|u| u.shader).is_some());
    let target_lin = Offscreen::with_format(&gpu.device, 16, 16, OFFSCREEN_FORMAT_LINEAR);
    let px = render_one(&gpu, &mut r1, &target_lin, &[rect([0.0, 0.0, 16.0, 16.0], [0.0, 1.0, 0.0, 1.0])]);
    let center = (8 * 16 + 8) * 4;
    assert_eq!(&px[center..center + 4], &[0, 255, 0, 255]);
    let _ = bb1;
    drop(bb2);
}

#[cfg(any(target_os = "android", target_os = "linux"))]
#[test]
fn vulkan_disk_cache_releases_on_rest_respects_borrows_and_pins_external_clones() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let cache = for_device(&gpu.device).expect("live device cache");
    if cache.disk_cache_handle_open().is_none() {
        assert!(super::borrow_pipeline_cache(&gpu.device).is_none());
        assert!(super::wgpu_pipeline_cache(&gpu.device).is_none());
        return;
    }

    let mut r = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r.wait_pinned();
    let mut resident = Default::default();

    // Active periodic trim_unused must NOT release the persistent PipelineCache handle.
    r.trim_unused(&mut resident, &crate::pixels::ImageAtlas::default());
    assert_eq!(
        cache.disk_cache_handle_open(),
        Some(true),
        "trim_unused must keep Vulkan PipelineCache open during active drawing"
    );

    // Idle rest (give_back) flushes and releases the driver handle.
    r.give_back(false, &mut resident, &crate::pixels::ImageAtlas::default());
    let deadline = crate::time::now() + std::time::Duration::from_secs(2);
    while cache.disk_cache_handle_open() == Some(true) && crate::time::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        cache.disk_cache_handle_open(),
        Some(false),
        "give_back must release the Vulkan PipelineCache handle once flushed"
    );

    // Internal borrow lazily reopens and pins the handle while held; dropping allows release.
    let guard = super::borrow_pipeline_cache(&gpu.device).expect("lazy reopen on internal borrow");
    assert_eq!(cache.disk_cache_handle_open(), Some(true));
    r.give_back(false, &mut resident, &crate::pixels::ImageAtlas::default());
    assert_eq!(
        cache.disk_cache_handle_open(),
        Some(true),
        "active PipelineCacheGuard borrow must prevent release during give_back"
    );
    drop(guard);
    r.give_back(false, &mut resident, &crate::pixels::ImageAtlas::default());
    assert_eq!(cache.disk_cache_handle_open(), Some(false));

    // External Gpu::pipeline_cache / wgpu_pipeline_cache clone reopens and pins across give_back.
    let _external = super::wgpu_pipeline_cache(&gpu.device).expect("lazy reopen on external clone");
    assert_eq!(cache.disk_cache_handle_open(), Some(true));
    r.give_back(false, &mut resident, &crate::pixels::ImageAtlas::default());
    assert_eq!(
        cache.disk_cache_handle_open(),
        Some(true),
        "external PipelineCache clone must keep store handle pinned across give_back"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn drop_effect_shader_modules_releases_modules_keeps_pipelines_and_recreates_on_miss() {
    use crate::render::BlendMode;
    use crate::render::layers::affine::AffinePipelines;
    use crate::render::layers::mask::MaskPipelines;
    use crate::render::layers::motion_blur::MotionBlurPipelines;
    use crate::render::layers::scroll_fade_blur::ScrollFadeBlurPipelines;

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    rune_render_fx::layers::register_layer_effects();
    let device = &gpu.device;
    let mut r = Renderer::new(device, OFFSCREEN_FORMAT);

    let mut affine = AffinePipelines::new(device, &r.bind_layout, r.uber_key);
    affine.ensure(device, OFFSCREEN_FORMAT, BlendMode::Normal);
    assert!(affine.has_shader_module());
    r.layers_fx_mut().affine = Some(affine);

    let mut mask = MaskPipelines::new(device, &r.bind_layout, r.uber_key);
    mask.ensure(device, OFFSCREEN_FORMAT, BlendMode::Normal);
    assert!(mask.has_shader_module());
    r.layers_fx_mut().mask = Some(mask);

    let mut mb = MotionBlurPipelines::new(device, &r.bind_layout);
    mb.ensure(device, OFFSCREEN_FORMAT, BlendMode::Normal);
    assert!(mb.has_shader_module());
    r.layers_fx_mut().motion_blur = Some(mb);

    let mut sfb = ScrollFadeBlurPipelines::new(device, &r.bind_layout, r.uber_key);
    sfb.ensure_pass1(device, OFFSCREEN_FORMAT);
    sfb.ensure_pass2(device, OFFSCREEN_FORMAT, BlendMode::Normal);
    assert_eq!(sfb.has_shader_modules(), (true, true));
    r.layers_fx_mut().scroll_fade_blur.pipelines = Some(sfb);

    // Dropping shader modules releases all four effect ShaderModules while keeping pipelines warm.
    r.drop_shader_modules();
    assert!(!r.layers_fx().affine.as_ref().unwrap().has_shader_module());
    assert!(r.layers_fx().affine.as_ref().unwrap().get(OFFSCREEN_FORMAT, BlendMode::Normal).is_some());
    assert!(!r.layers_fx().mask.as_ref().unwrap().has_shader_module());
    assert!(r.layers_fx().mask.as_ref().unwrap().get(OFFSCREEN_FORMAT, BlendMode::Normal).is_some());
    assert!(!r.layers_fx().motion_blur.as_ref().unwrap().has_shader_module());
    assert!(r.layers_fx().motion_blur.as_ref().unwrap().get(OFFSCREEN_FORMAT, BlendMode::Normal).is_some());
    assert_eq!(r.layers_fx().scroll_fade_blur.pipelines.as_ref().unwrap().has_shader_modules(), (false, false));
    assert!(r.layers_fx().scroll_fade_blur.pipelines.as_ref().unwrap().get_pass1(OFFSCREEN_FORMAT).is_some());
    assert!(r.layers_fx().scroll_fade_blur.pipelines.as_ref().unwrap().get_pass2(OFFSCREEN_FORMAT, BlendMode::Normal).is_some());

    // Cache hits must not recreate any dropped ShaderModule.
    r.layers_fx_mut().affine.as_mut().unwrap().ensure(device, OFFSCREEN_FORMAT, BlendMode::Normal);
    r.layers_fx_mut().mask.as_mut().unwrap().ensure(device, OFFSCREEN_FORMAT, BlendMode::Normal);
    r.layers_fx_mut().motion_blur.as_mut().unwrap().ensure(device, OFFSCREEN_FORMAT, BlendMode::Normal);
    r.layers_fx_mut().scroll_fade_blur.pipelines.as_mut().unwrap().ensure_pass1(device, OFFSCREEN_FORMAT);
    r.layers_fx_mut().scroll_fade_blur.pipelines.as_mut().unwrap().ensure_pass2(device, OFFSCREEN_FORMAT, BlendMode::Normal);
    assert!(!r.layers_fx().affine.as_ref().unwrap().has_shader_module());
    assert!(!r.layers_fx().mask.as_ref().unwrap().has_shader_module());
    assert!(!r.layers_fx().motion_blur.as_ref().unwrap().has_shader_module());
    assert_eq!(r.layers_fx().scroll_fade_blur.pipelines.as_ref().unwrap().has_shader_modules(), (false, false));

    // Pipeline cache misses lazily recreate each effect's ShaderModule and cache the new pipeline.
    r.layers_fx_mut().affine.as_mut().unwrap().ensure(device, OFFSCREEN_FORMAT_LINEAR, BlendMode::Normal);
    r.layers_fx_mut().mask.as_mut().unwrap().ensure(device, OFFSCREEN_FORMAT_LINEAR, BlendMode::Normal);
    r.layers_fx_mut().motion_blur.as_mut().unwrap().ensure(device, OFFSCREEN_FORMAT_LINEAR, BlendMode::Normal);
    r.layers_fx_mut().scroll_fade_blur.pipelines.as_mut().unwrap().ensure_pass1(device, OFFSCREEN_FORMAT_LINEAR);
    r.layers_fx_mut().scroll_fade_blur.pipelines.as_mut().unwrap().ensure_pass2(device, OFFSCREEN_FORMAT_LINEAR, BlendMode::Normal);
    assert!(r.layers_fx().affine.as_ref().unwrap().has_shader_module());
    assert!(r.layers_fx().affine.as_ref().unwrap().get(OFFSCREEN_FORMAT_LINEAR, BlendMode::Normal).is_some());
    assert!(r.layers_fx().mask.as_ref().unwrap().has_shader_module());
    assert!(r.layers_fx().mask.as_ref().unwrap().get(OFFSCREEN_FORMAT_LINEAR, BlendMode::Normal).is_some());
    assert!(r.layers_fx().motion_blur.as_ref().unwrap().has_shader_module());
    assert!(r.layers_fx().motion_blur.as_ref().unwrap().get(OFFSCREEN_FORMAT_LINEAR, BlendMode::Normal).is_some());
    assert_eq!(r.layers_fx().scroll_fade_blur.pipelines.as_ref().unwrap().has_shader_modules(), (true, true));
    assert!(r.layers_fx().scroll_fade_blur.pipelines.as_ref().unwrap().get_pass1(OFFSCREEN_FORMAT_LINEAR).is_some());
    assert!(r.layers_fx().scroll_fade_blur.pipelines.as_ref().unwrap().get_pass2(OFFSCREEN_FORMAT_LINEAR, BlendMode::Normal).is_some());
}
