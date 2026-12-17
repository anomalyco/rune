//! Deterministic tests for `WindfoilWarmCoordinator` state transitions, in-flight deduplication,
//! device eviction / `Drop` join guarantees, chained `WarmedEffects` retention + harvest +
//! duplicate-launch suppression, Android Frame-1 outline-support gating, and `RENDER_ATTACHMENT`
//! atlas preservation across Classic -> Windfoil adoption.

#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use crate::variant::windfoil_warm::{
    RetainedWarmedEffects, WarmWorkResult, WindfoilWarmAction, WindfoilWarmCoordinator,
    WindfoilWarmEvent, WindfoilWarmPhase, adopt_windfoil_preserving_atlas,
    atlas_needs_replacement, checked_atlas_rows_pow2, effective_outline_support_for,
    is_windfoil_cache_ready, should_adopt_windfoil_on_android,
    should_defer_effect_warm_for_android, step_windfoil_warm, windfoil_page_height,
};
use crate::{
    ATLAS_PAGE0_START_ROWS, ATLAS_SIZE, ATLAS_START_ROWS, OFFSCREEN_FORMAT, Renderer,
    effect_warm::{self, EffectWarm, PrewarmEffects, WarmedEffects},
    variant::Uber,
};

#[test]
fn pure_state_machine_transitions_dedup_publish_fail_and_shutdown() {
    crate::install_fx_bootstrap();
    // 1. Frame 1 finishes with cold cache -> Warming + SpawnWorker; second trigger deduplicates.
    let mut phase = WindfoilWarmPhase::Idle;
    assert_eq!(
        step_windfoil_warm(&mut phase, WindfoilWarmEvent::FirstFrameFinished { already_cached: false }),
        WindfoilWarmAction::SpawnWorker,
    );
    assert_eq!(phase, WindfoilWarmPhase::Warming);
    assert_eq!(
        step_windfoil_warm(&mut phase, WindfoilWarmEvent::FirstFrameFinished { already_cached: false }),
        WindfoilWarmAction::None,
    );
    assert_eq!(phase, WindfoilWarmPhase::Warming);

    // Publish succeeds -> Ready; subsequent triggers stay Ready with no spawn.
    assert_eq!(
        step_windfoil_warm(&mut phase, WindfoilWarmEvent::WorkerFinished { published: true }),
        WindfoilWarmAction::None,
    );
    assert_eq!(phase, WindfoilWarmPhase::Ready);
    assert_eq!(
        step_windfoil_warm(&mut phase, WindfoilWarmEvent::FirstFrameFinished { already_cached: false }),
        WindfoilWarmAction::None,
    );
    assert_eq!(phase, WindfoilWarmPhase::Ready);

    // 2. Frame 1 finishes with already-cached Windfoil -> Ready immediately, zero worker spawn.
    let mut cached_phase = WindfoilWarmPhase::Idle;
    assert_eq!(
        step_windfoil_warm(&mut cached_phase, WindfoilWarmEvent::FirstFrameFinished { already_cached: true }),
        WindfoilWarmAction::None,
    );
    assert_eq!(cached_phase, WindfoilWarmPhase::Ready);

    // 3. Compilation failure -> Failed; does not spin-retry on later frames.
    let mut failed_phase = WindfoilWarmPhase::Idle;
    assert_eq!(
        step_windfoil_warm(&mut failed_phase, WindfoilWarmEvent::FirstFrameFinished { already_cached: false }),
        WindfoilWarmAction::SpawnWorker,
    );
    assert_eq!(
        step_windfoil_warm(&mut failed_phase, WindfoilWarmEvent::WorkerFinished { published: false }),
        WindfoilWarmAction::None,
    );
    assert_eq!(failed_phase, WindfoilWarmPhase::Failed);
    assert_eq!(
        step_windfoil_warm(&mut failed_phase, WindfoilWarmEvent::FirstFrameFinished { already_cached: false }),
        WindfoilWarmAction::None,
    );
    assert_eq!(failed_phase, WindfoilWarmPhase::Failed);

    // 4. Shutdown is terminal from any state and ignores late WorkerFinished(true).
    for start in [
        WindfoilWarmPhase::Idle,
        WindfoilWarmPhase::Warming,
        WindfoilWarmPhase::Ready,
        WindfoilWarmPhase::Failed,
    ] {
        let mut p = start;
        assert_eq!(step_windfoil_warm(&mut p, WindfoilWarmEvent::Shutdown), WindfoilWarmAction::None);
        assert_eq!(p, WindfoilWarmPhase::Shutdown);
        assert_eq!(
            step_windfoil_warm(&mut p, WindfoilWarmEvent::WorkerFinished { published: true }),
            WindfoilWarmAction::None,
        );
        assert_eq!(p, WindfoilWarmPhase::Shutdown);
        assert_eq!(
            step_windfoil_warm(&mut p, WindfoilWarmEvent::FirstFrameFinished { already_cached: false }),
            WindfoilWarmAction::None,
        );
        assert_eq!(p, WindfoilWarmPhase::Shutdown);
    }
}

#[test]
fn coordinator_deduplicates_in_flight_work_and_publishes_once() {
    crate::install_fx_bootstrap();
    let coord = WindfoilWarmCoordinator::new();
    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let runs = Arc::new(AtomicUsize::new(0));

    let s = Arc::clone(&started);
    let r = Arc::clone(&release);
    let c = Arc::clone(&runs);
    assert!(coord.submit_work(false, move |cancel| {
        c.fetch_add(1, Ordering::SeqCst);
        s.wait();
        r.wait();
        if cancel.load(Ordering::Acquire) {
            WarmWorkResult::Failed
        } else {
            WarmWorkResult::Published { warmed_effects: None }
        }
    }));

    started.wait();
    assert_eq!(coord.phase(), WindfoilWarmPhase::Warming);
    // Concurrent Frame-2/second-renderer trigger while worker is active must deduplicate.
    assert!(!coord.submit_work(false, |_| {
        panic!("deduplicated submission must never run");
    }));

    release.wait();
    let deadline = rune_core::time::now() + std::time::Duration::from_secs(2);
    while coord.phase() == WindfoilWarmPhase::Warming && rune_core::time::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(coord.phase(), WindfoilWarmPhase::Ready);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(!coord.submit_work(false, |_| WarmWorkResult::Published { warmed_effects: None }));
}

#[test]
fn coordinator_eviction_cancels_worker_drops_retained_effects_and_drop_joins() {
    crate::install_fx_bootstrap();
    let started = Arc::new(Barrier::new(2));
    let saw_cancel = Arc::new(AtomicBool::new(false));
    let exited = Arc::new(AtomicBool::new(false));

    {
        let coord = WindfoilWarmCoordinator::new();
        let s = Arc::clone(&started);
        let sc = Arc::clone(&saw_cancel);
        let ex = Arc::clone(&exited);
        assert!(coord.submit_work(false, move |cancel| {
            s.wait();
            while !cancel.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            sc.store(true, Ordering::Release);
            std::thread::sleep(std::time::Duration::from_millis(10));
            ex.store(true, Ordering::Release);
            WarmWorkResult::Published { warmed_effects: None }
        }));
        started.wait();
        // Dropping `coord` calls `shutdown_and_join()`: must signal cancel AND block until the
        // worker exits cleanly (guaranteeing no worker outlives `wgpu::Device`).
    }

    assert!(saw_cancel.load(Ordering::Acquire), "Drop must signal worker cancellation");
    assert!(exited.load(Ordering::Acquire), "Drop must join the worker before returning");

    // Explicit `mark_shutdown` rejects later submissions immediately and drops retained effects.
    let evicted = WindfoilWarmCoordinator::new();
    let wanted = PrewarmEffects::ISOLATION;
    assert!(evicted.submit_work(false, move |_| WarmWorkResult::Published {
        warmed_effects: Some(RetainedWarmedEffects {
            format: OFFSCREEN_FORMAT,
            layer_format: OFFSCREEN_FORMAT,
            effects: Box::new(WarmedEffects {
                reported: wanted,
                isolation: Some(Err("placeholder".into())),
                ..WarmedEffects::default()
            }),
        }),
    }));
    let deadline = rune_core::time::now() + std::time::Duration::from_secs(2);
    while evicted.phase() == WindfoilWarmPhase::Warming && rune_core::time::now() < deadline {
        std::thread::yield_now();
    }
    assert!(evicted.has_retained_effects());
    evicted.mark_shutdown();
    assert_eq!(evicted.phase(), WindfoilWarmPhase::Shutdown);
    assert!(!evicted.has_retained_effects(), "eviction must drop retained WarmedEffects");
    assert!(!evicted.submit_work(false, |_| WarmWorkResult::Published { warmed_effects: None }));
    assert_eq!(evicted.phase(), WindfoilWarmPhase::Shutdown);
}

#[test]
fn android_frame1_outline_support_and_adoption_gate_match_cleanly() {
    crate::install_fx_bootstrap();
    use rune_text::outline::Support;

    // On Android while still on Classic (before adoption — even if DevicePipelineCache is already
    // warm), `effective_outline_support_for` ALWAYS returns `Support::Unavailable`.
    assert_eq!(effective_outline_support_for(Support::Untried, true, false), Support::Unavailable);
    assert_eq!(effective_outline_support_for(Support::Untried, true, true), Support::Unavailable);
    // Once Windfoil is adopted (`is_android_classic == false`), Drawn support activates cleanly.
    assert_eq!(effective_outline_support_for(Support::Drawn, false, false), Support::Drawn);
    assert_eq!(effective_outline_support_for(Support::Drawn, false, true), Support::MasksOnly);
    // Non-Android Classic keeps `Support::Untried`.
    assert_eq!(effective_outline_support_for(Support::Untried, false, false), Support::Untried);

    // Cache readiness requires ALL THREE: UberKey::Windfoil, frame pipeline, and R8Unorm FillPass.
    assert!(!is_windfoil_cache_ready(false, false, false));
    assert!(!is_windfoil_cache_ready(true, false, false));
    assert!(!is_windfoil_cache_ready(true, true, false));
    assert!(!is_windfoil_cache_ready(true, false, true));
    assert!(!is_windfoil_cache_ready(false, true, true));
    assert!(is_windfoil_cache_ready(true, true, true));

    // Frame 1 (`first_frame_submitted == false`) never adopts even when cache is warm.
    assert!(!should_adopt_windfoil_on_android(true, false, true));
    assert!(!should_adopt_windfoil_on_android(true, true, false));
    assert!(!should_adopt_windfoil_on_android(false, true, true));
    assert!(should_adopt_windfoil_on_android(true, true, true));

    // Deferral matrix: Classic defers during Idle/Warming/Ready; adopted Windfoil defers ONLY
    // while chained EffectWarm is still Warming (never spawning a duplicate worker).
    assert!(should_defer_effect_warm_for_android(true, WindfoilWarmPhase::Idle));
    assert!(should_defer_effect_warm_for_android(true, WindfoilWarmPhase::Warming));
    assert!(should_defer_effect_warm_for_android(true, WindfoilWarmPhase::Ready));
    assert!(!should_defer_effect_warm_for_android(true, WindfoilWarmPhase::Failed));
    assert!(!should_defer_effect_warm_for_android(true, WindfoilWarmPhase::Shutdown));
    assert!(!should_defer_effect_warm_for_android(false, WindfoilWarmPhase::Idle));
    assert!(should_defer_effect_warm_for_android(false, WindfoilWarmPhase::Warming));
    assert!(!should_defer_effect_warm_for_android(false, WindfoilWarmPhase::Ready));
    assert!(!should_defer_effect_warm_for_android(false, WindfoilWarmPhase::Failed));
}

#[test]
fn chained_warmed_effects_harvest_handles_subset_wanted_and_suppresses_duplicate_spawn() {
    crate::install_fx_bootstrap();
    let coord = WindfoilWarmCoordinator::new();
    let original_wanted = PrewarmEffects::ISOLATION | PrewarmEffects::BACKDROP_BLUR | PrewarmEffects::AFFINE;
    let format = OFFSCREEN_FORMAT;
    let layer_format = rune_gpu::TextureFormat::Rgba16Float;

    // 1. Chained worker publishes WarmedEffects for the full initial mask (`ISOLATION | BACKDROP_BLUR | AFFINE`).
    assert!(coord.submit_work(false, move |cancel| {
        assert!(!cancel.load(Ordering::Acquire));
        let mut merged = WarmedEffects::default();
        merged.merge(WarmedEffects {
            reported: PrewarmEffects::ISOLATION,
            isolation: Some(Err("chained isolation".into())),
            ..WarmedEffects::default()
        });
        merged.merge(WarmedEffects {
            reported: PrewarmEffects::LAYER_BLUR,
            layer_blur: Some(Err("chained layer blur".into())),
            ..WarmedEffects::default()
        });
        WarmWorkResult::Published {
            warmed_effects: Some(RetainedWarmedEffects { format, layer_format, effects: Box::new(merged) }),
        }
    }));

    let deadline = rune_core::time::now() + std::time::Duration::from_secs(2);
    while coord.phase() == WindfoilWarmPhase::Warming && rune_core::time::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(coord.phase(), WindfoilWarmPhase::Ready);
    assert!(coord.has_retained_effects(), "chained WarmedEffects must be retained on coordinator");

    // 2. Surface/layer format mismatch must NOT steal or drop the retained bundle.
    let mut wrong_ew = EffectWarm::default();
    wrong_ew.wanted = original_wanted;
    assert!(!effect_warm::harvest_retained_effects_into(
        &coord,
        &mut wrong_ew,
        rune_gpu::TextureFormat::Bgra8Unorm,
        layer_format,
        PrewarmEffects::NONE,
        false,
    ));
    assert!(coord.has_retained_effects(), "format mismatch must leave retained bundle intact");

    // 3. Even when `ISOLATION` was already built during warming (so remaining wanted is a strict
    // subset of the original mask), harvesting MUST still succeed without brittle mask equality,
    // pruning the already-built `ISOLATION` entry while preserving remaining warmed pipelines.
    let mut ew = EffectWarm::default();
    ew.wanted = PrewarmEffects::LAYER_BLUR;
    assert!(effect_warm::harvest_retained_effects_into(
        &coord,
        &mut ew,
        format,
        layer_format,
        PrewarmEffects::ISOLATION,
        false,
    ));
    assert!(!coord.has_retained_effects(), "harvest must consume retained slot once");
    assert!(
        matches!(
            &ew.state,
            effect_warm::State::Ready(w) if w.isolation.is_none() && w.layer_blur.is_some()
        ),
        "harvest must prune already-built effects while keeping remaining warmed effects Ready",
    );

    // 4. Subsequent `FirstFrameFinished` on EffectWarm MUST NOT spawn a duplicate worker.
    let effects = effect_warm::step(
        &mut ew.state,
        effect_warm::Event::FirstFrameFinished { has_work: true },
    );
    assert!(
        effects.into_iter().next().is_none(),
        "EffectWarm must not spawn a second worker after harvesting chained WarmedEffects",
    );

    // 5. When every retained effect was already built during warming, pruning yields empty ->
    // `State::Consumed` and also suppresses duplicate spawn.
    let coord_empty = WindfoilWarmCoordinator::new();
    assert!(coord_empty.submit_work(false, move |_| WarmWorkResult::Published {
        warmed_effects: Some(RetainedWarmedEffects {
            format,
            layer_format,
            effects: Box::new(WarmedEffects {
                reported: PrewarmEffects::ISOLATION,
                isolation: Some(Err("already built".into())),
                ..WarmedEffects::default()
            }),
        }),
    }));
    let deadline = rune_core::time::now() + std::time::Duration::from_secs(2);
    while coord_empty.phase() == WindfoilWarmPhase::Warming && rune_core::time::now() < deadline {
        std::thread::yield_now();
    }
    let mut empty_ew = EffectWarm::default();
    empty_ew.wanted = PrewarmEffects::ISOLATION;
    assert!(effect_warm::harvest_retained_effects_into(
        &coord_empty,
        &mut empty_ew,
        format,
        layer_format,
        PrewarmEffects::ISOLATION,
        false,
    ));
    assert!(matches!(empty_ew.state, effect_warm::State::Consumed));
    let empty_effects = effect_warm::step(
        &mut empty_ew.state,
        effect_warm::Event::FirstFrameFinished { has_work: true },
    );
    assert!(empty_effects.into_iter().next().is_none());
}

#[test]
fn production_windfoil_warmup_chains_effect_warm_harvests_on_adopt_and_blocks_duplicate_launch() {
    crate::install_fx_bootstrap();
    let Some((adapter, device, _queue)) = test_adapter_device_and_queue() else { return };
    let _guard = crate::pipelines::cache::DevicePipelineGuard::register(&adapter, &device);
    let Some(cache) = crate::pipelines::cache::for_device(&device) else { return };

    let initial_wanted = PrewarmEffects::ISOLATION | PrewarmEffects::LAYER_BLUR;
    effect_warm::register_for_effects(initial_wanted);

    let mut renderer =
        Renderer::try_create(&device, OFFSCREEN_FORMAT, true).expect("create Classic renderer");
    renderer.atlas = Renderer::atlas_texture(&device, true, ATLAS_PAGE0_START_ROWS).into();
    renderer.set_prewarm_effects(initial_wanted);
    renderer.note_first_frame_submitted();

    // Drive the actual production `DevicePipelineCache::submit_windfoil_warmup` path with a
    // chained `DeferredEffectPlan` (Windfoil -> FillPass -> EffectWarm on the background worker).
    let plan = crate::variant::windfoil_warm::DeferredEffectPlan {
        wanted: initial_wanted,
        format: renderer.format,
        layer_format: renderer.layer_format(),
        prefer_backdrop_blit: renderer.prefer_backdrop_blit,
        observer_id: None,
    };
    assert!(cache.submit_windfoil_warmup(device.clone(), renderer.format, Some(plan)));
    let deadline = rune_core::time::now() + std::time::Duration::from_secs(10);
    while cache.windfoil_warm_phase() == WindfoilWarmPhase::Warming
        && rune_core::time::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(cache.windfoil_warm_phase(), WindfoilWarmPhase::Ready);
    assert!(
        cache.windfoil_coordinator.has_retained_effects(),
        "production chained warmup must retain WarmedEffects on coordinator until harvested",
    );

    // Narrow `wanted` to a subset (`LAYER_BLUR` only) before adoption to prove harvest succeeds
    // without brittle exact-mask equality when masks diverge during warming.
    renderer.effect_warm_fx_mut().wanted = PrewarmEffects::LAYER_BLUR;

    let mut atlas = rune_text::Atlas::new();
    let (adopted, _, _) = renderer.try_adopt_warmed_windfoil(&device, &mut atlas);
    assert!(adopted, "production try_adopt_warmed_windfoil must adopt once Windfoil+FillPass ready");
    assert!(matches!(renderer.uber, Uber::Windfoil { .. }));
    assert!(
        !cache.windfoil_coordinator.has_retained_effects(),
        "adoption must harvest retained WarmedEffects from coordinator",
    );
    assert!(
        renderer.effect_warm_fx().is_ready(),
        "harvested WarmedEffects must install directly into EffectWarm::Ready",
    );

    // Calling `warm_effects` after adoption MUST NOT spawn a duplicate `rune-effect-warm` worker.
    renderer.warm_effects(&device);
    assert!(
        !renderer.has_active_effect_warm_worker(),
        "normal EffectWarm must not spawn a duplicate worker after harvesting chained WarmedEffects",
    );
    assert!(renderer.effect_warm_fx().is_ready());
}
#[test]
fn atlas_replacement_predicate_requires_render_attachment() {
    crate::install_fx_bootstrap();
    let classic_usage = rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST;
    let android_usage = classic_usage | rune_gpu::TextureUsages::RENDER_ATTACHMENT;
    assert!(atlas_needs_replacement(classic_usage));
    assert!(!atlas_needs_replacement(android_usage));
}

fn test_adapter_device_and_queue() -> Option<(rune_gpu::Adapter, rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok((device, queue)) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some((adapter, device, queue));
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter =
            rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
                .ok()?;
        let (device, queue) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
                .ok()?;
        Some((adapter, device, queue))
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    test_adapter_device_and_queue().map(|(_, d, q)| (d, q))
}

#[test]
fn adopt_windfoil_preserves_render_attachment_atlas_without_invalidation() {
    crate::install_fx_bootstrap();
    let Some((device, _queue)) = test_device_and_queue() else { return };

    // Case 1: Classic renderer whose Frame-1 atlas ALREADY carries `RENDER_ATTACHMENT` (Android).
    let mut android_like =
        Renderer::try_create(&device, OFFSCREEN_FORMAT, true).expect("create Classic renderer");
    android_like.atlas =
        Renderer::atlas_texture(&device, true, ATLAS_PAGE0_START_ROWS).into();
    let before_tex = (*android_like.atlas).clone();
    android_like.uploads.set_atlas_page_state(0, (7, 42));

    let mut atlas = rune_text::Atlas::new();
    atlas.dirty = None;

    let (adopted, dropped_or_replaced, atlas_changed) =
        adopt_windfoil_preserving_atlas(&mut android_like, &device, &mut atlas);
    assert!(adopted, "Windfoil adoption must succeed");
    assert!(matches!(android_like.uber, Uber::Windfoil { .. }));
    assert!(!dropped_or_replaced, "RENDER_ATTACHMENT atlas must not be replaced");
    assert!(!atlas_changed, "unchanged page set must not flag atlas_changed");
    assert_eq!(
        *android_like.atlas, before_tex,
        "Frame-1 RENDER_ATTACHMENT glyph atlas texture must be preserved verbatim",
    );
    assert_eq!(
        android_like.uploads.atlas_page_state(0),
        (7, 42),
        "preserved atlas page epoch state must stay intact",
    );
    assert!(atlas.dirty.is_none(), "atlas.invalidate() must not run when no page was replaced");

    // Case 2: Hardware Classic renderer whose Frame-1 atlas LACKS `RENDER_ATTACHMENT` (macOS).
    let mut macos_like =
        Renderer::try_create(&device, OFFSCREEN_FORMAT, true).expect("create Classic renderer");
    macos_like.set_software_adapter_for_test(false);
    macos_like.atlas =
        Renderer::atlas_texture(&device, false, ATLAS_PAGE0_START_ROWS).into();
    let old_tex = (*macos_like.atlas).clone();
    macos_like.uploads.set_atlas_page_state(0, (3, 9));

    let mut macos_atlas = rune_text::Atlas::new();
    let (adopted, _, _) =
        adopt_windfoil_preserving_atlas(&mut macos_like, &device, &mut macos_atlas);
    assert!(adopted);
    assert!(matches!(macos_like.uber, Uber::Windfoil { .. }));
    assert_ne!(*macos_like.atlas, old_tex, "atlas lacking RENDER_ATTACHMENT must be recreated");
    assert!(
        macos_like.atlas.usage().contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT),
        "recreated atlas must include RENDER_ATTACHMENT for FillPass",
    );
    assert_eq!(
        macos_like.uploads.atlas_page_state(0),
        (0, 0),
        "recreated atlas must clear prior page epochs",
    );

    // Case 3: CPU-filled atlas renderer preserves a RENDER_ATTACHMENT-free atlas without invalidation.
    let mut cpu_fill =
        Renderer::try_create(&device, OFFSCREEN_FORMAT, true).expect("create Classic renderer");
    cpu_fill.is_software_adapter = false;
    cpu_fill.cpu_atlas_fills = true;
    cpu_fill.allow_atlas_t2t_copy = false;
    cpu_fill.atlas = cpu_fill.new_atlas_texture(&device, ATLAS_PAGE0_START_ROWS).into();
    let cpu_tex = (*cpu_fill.atlas).clone();
    let mut cpu_atlas = rune_text::Atlas::new();
    cpu_atlas.dirty = None;
    let (adopted, dropped, _) =
        adopt_windfoil_preserving_atlas(&mut cpu_fill, &device, &mut cpu_atlas);
    assert!(adopted);
    assert!(!dropped);
    assert_eq!(*cpu_fill.atlas, cpu_tex);
    assert!(!cpu_fill.atlas.usage().contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT));
    assert!(!cpu_fill.atlas.usage().contains(rune_gpu::TextureUsages::COPY_SRC));
    assert!(cpu_atlas.dirty.is_none());
}

#[test]
fn checked_atlas_rows_pow2_and_windfoil_page_height_never_overflow() {
    crate::install_fx_bootstrap();
    assert_eq!(checked_atlas_rows_pow2(0, ATLAS_PAGE0_START_ROWS), ATLAS_PAGE0_START_ROWS);
    assert_eq!(checked_atlas_rows_pow2(1, ATLAS_START_ROWS), ATLAS_START_ROWS);
    assert_eq!(checked_atlas_rows_pow2(ATLAS_START_ROWS, ATLAS_START_ROWS), ATLAS_START_ROWS);
    assert_eq!(
        checked_atlas_rows_pow2(ATLAS_START_ROWS + 1, ATLAS_START_ROWS),
        (ATLAS_START_ROWS * 2).min(ATLAS_SIZE),
    );
    assert_eq!(checked_atlas_rows_pow2(ATLAS_SIZE, ATLAS_START_ROWS), ATLAS_SIZE);
    assert_eq!(checked_atlas_rows_pow2(1 << 31, ATLAS_START_ROWS), ATLAS_SIZE);
    assert_eq!(checked_atlas_rows_pow2((1 << 31) + 1, ATLAS_START_ROWS), ATLAS_SIZE);
    assert_eq!(checked_atlas_rows_pow2(u32::MAX, ATLAS_PAGE0_START_ROWS), ATLAS_SIZE);
    assert_eq!(checked_atlas_rows_pow2(128, ATLAS_SIZE.saturating_add(1)), ATLAS_SIZE);

    assert_eq!(windfoil_page_height(0, 1024, 0, 0), ATLAS_PAGE0_START_ROWS);
    assert_eq!(windfoil_page_height(1, 1024, 0, 0), ATLAS_START_ROWS);
    assert_eq!(windfoil_page_height(0, 1024, 16, 0), 1024);
    assert_eq!(
        windfoil_page_height(0, ATLAS_PAGE0_START_ROWS, 0, ATLAS_PAGE0_START_ROWS + 1),
        (ATLAS_PAGE0_START_ROWS * 2).min(ATLAS_SIZE),
    );
    assert_eq!(windfoil_page_height(0, ATLAS_PAGE0_START_ROWS, 0, (1 << 31) + 1), ATLAS_SIZE);
    assert_eq!(windfoil_page_height(2, ATLAS_START_ROWS, 0, u32::MAX), ATLAS_SIZE);
}
