//! Deterministic tests for `WindfoilWarmCoordinator` state transitions, in-flight deduplication,
//! device eviction / `Drop` join guarantees, chained `WarmedEffects` retention + harvest +
//! duplicate-launch suppression, Android Frame-1 outline-support gating, and `RENDER_ATTACHMENT`
//! atlas preservation across Classic -> Windfoil adoption.

use std::sync::{
    Arc, Barrier,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use super::{
    RetainedWarmedEffects, WarmWorkResult, WindfoilWarmAction, WindfoilWarmCoordinator,
    WindfoilWarmEvent, WindfoilWarmPhase, adopt_windfoil_preserving_atlas,
    atlas_needs_replacement, effective_outline_support_for, install_retained_warmed_effects,
    is_windfoil_cache_ready, should_adopt_windfoil_on_android,
    should_defer_effect_warm_for_android, step_windfoil_warm,
};
use crate::{
    ATLAS_PAGE0_START_ROWS, OFFSCREEN_FORMAT, Renderer,
    effect_warm::{self, EffectWarm, PrewarmEffects, WarmedEffects},
    variant::Uber,
};

#[test]
fn pure_state_machine_transitions_dedup_publish_fail_and_shutdown() {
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
            wanted,
            effects: WarmedEffects {
                reported: wanted,
                isolation: Some(Err("placeholder".into())),
                ..WarmedEffects::default()
            },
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
fn chained_warmed_effects_are_retained_harvested_and_suppress_duplicate_effect_warm_spawn() {
    let coord = WindfoilWarmCoordinator::new();
    let wanted = PrewarmEffects::ISOLATION | PrewarmEffects::BACKDROP_BLUR;
    let format = OFFSCREEN_FORMAT;
    let layer_format = rune_gpu::TextureFormat::Rgba16Float;

    // 1. Background Windfoil -> FillPass -> chained EffectWarm job publishes retained WarmedEffects.
    assert!(coord.submit_work(false, move |cancel| {
        assert!(!cancel.load(Ordering::Acquire));
        let mut merged = WarmedEffects::default();
        merged.merge(WarmedEffects {
            reported: PrewarmEffects::ISOLATION,
            isolation: Some(Err("chained isolation sentinel".into())),
            ..WarmedEffects::default()
        });
        merged.merge(WarmedEffects {
            reported: PrewarmEffects::BACKDROP_BLUR,
            ..WarmedEffects::default()
        });
        WarmWorkResult::Published {
            warmed_effects: Some(RetainedWarmedEffects {
                format,
                layer_format,
                wanted,
                effects: merged,
            }),
        }
    }));

    let deadline = rune_core::time::now() + std::time::Duration::from_secs(2);
    while coord.phase() == WindfoilWarmPhase::Warming && rune_core::time::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(coord.phase(), WindfoilWarmPhase::Ready);
    assert!(coord.has_retained_effects(), "chained WarmedEffects must be retained on coordinator");

    // 2. Non-matching target format or wanted mask must not steal or drop the retained bundle.
    assert!(
        coord
            .take_warmed_effects_for(rune_gpu::TextureFormat::Bgra8Unorm, layer_format, wanted)
            .is_none()
    );
    assert!(
        coord
            .take_warmed_effects_for(format, layer_format, PrewarmEffects::LAYER_BLUR)
            .is_none()
    );
    assert!(coord.has_retained_effects(), "mismatched probe must leave retained bundle intact");

    // 3. Matching harvest consumes the retained WarmedEffects once and installs it into EffectWarm.
    let harvested = coord
        .take_warmed_effects_for(format, layer_format, wanted)
        .expect("matching harvest must return chained WarmedEffects");
    assert!(!coord.has_retained_effects(), "harvest must consume retained slot once");
    assert_eq!(harvested.reported, wanted);
    assert!(harvested.isolation.is_some());

    let mut ew = EffectWarm::default();
    ew.wanted = wanted;
    assert!(matches!(ew.state, effect_warm::State::Idle));
    install_retained_warmed_effects(&mut ew, harvested);
    assert!(
        matches!(&ew.state, effect_warm::State::Ready(w) if w.reported == wanted && w.isolation.is_some()),
        "harvested WarmedEffects must move EffectWarm directly to State::Ready",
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

    // 5. Empty retained WarmedEffects transitions directly to State::Consumed and also suppresses spawn.
    let mut empty_ew = EffectWarm::default();
    install_retained_warmed_effects(&mut empty_ew, WarmedEffects::default());
    assert!(matches!(empty_ew.state, effect_warm::State::Consumed));
    let empty_effects = effect_warm::step(
        &mut empty_ew.state,
        effect_warm::Event::FirstFrameFinished { has_work: true },
    );
    assert!(empty_effects.into_iter().next().is_none());
}

#[test]
fn atlas_replacement_predicate_requires_render_attachment() {
    let classic_usage = rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST;
    let android_usage = classic_usage | rune_gpu::TextureUsages::RENDER_ATTACHMENT;
    assert!(atlas_needs_replacement(classic_usage));
    assert!(!atlas_needs_replacement(android_usage));
}

fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok(pair) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some(pair);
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
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[test]
fn adopt_windfoil_preserves_render_attachment_atlas_without_invalidation() {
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

    // Case 2: Classic renderer whose Frame-1 atlas LACKS `RENDER_ATTACHMENT` (macOS).
    let mut macos_like =
        Renderer::try_create(&device, OFFSCREEN_FORMAT, true).expect("create Classic renderer");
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
}
