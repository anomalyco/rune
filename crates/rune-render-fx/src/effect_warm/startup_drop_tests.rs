//! Unit tests for `StartupShaderDrop`, `EffectWarm` no-work settling, and uber-shader plan filtering.

#![forbid(unsafe_code)]

use super::{
    Event, PrewarmEffects, StartupShaderDrop, StartupShaderDropEffect, StartupShaderDropEvent,
    State, step, worker,
};

#[test]
fn prewarm_effects_needs_uber_shader_matches_isolation_and_plus_lighter_only() {
    assert!(!PrewarmEffects::NONE.needs_uber_shader());
    assert!(!PrewarmEffects::LAYER_BLUR.needs_uber_shader());
    assert!(!PrewarmEffects::BACKDROP_BLUR.needs_uber_shader());
    assert!(!PrewarmEffects::AFFINE.needs_uber_shader());
    assert!(!PrewarmEffects::MASK.needs_uber_shader());
    assert!(!PrewarmEffects::SCROLL_FADE_BLUR.needs_uber_shader());
    assert!(!PrewarmEffects::SECONDARY.needs_uber_shader());
    assert!(!(PrewarmEffects::LAYER_BLUR | PrewarmEffects::BACKDROP_BLUR).needs_uber_shader());

    assert!(PrewarmEffects::ISOLATION.needs_uber_shader());
    assert!(PrewarmEffects::PLUS_LIGHTER.needs_uber_shader());
    assert!(PrewarmEffects::BLEND_MODES.needs_uber_shader());
    assert!(!PrewarmEffects::ALL.contains(PrewarmEffects::BLEND_MODES));
    assert!(!PrewarmEffects::SECONDARY.contains(PrewarmEffects::BLEND_MODES));
    assert!((PrewarmEffects::ISOLATION | PrewarmEffects::BACKDROP_BLUR).needs_uber_shader());
    assert!((PrewarmEffects::PLUS_LIGHTER | PrewarmEffects::LAYER_BLUR).needs_uber_shader());
    assert!(PrewarmEffects::ALL.needs_uber_shader());
}

#[test]
fn startup_shader_drop_state_machine_is_one_shot_and_rearms_on_shader_change() {
    let mut state = StartupShaderDrop::default();
    assert_eq!(state, StartupShaderDrop::Pending);

    // First settle drops startup shader modules once; repeat settles are no-ops.
    assert_eq!(
        state.step(StartupShaderDropEvent::Settled),
        StartupShaderDropEffect::DropShaderModules
    );
    assert_eq!(state, StartupShaderDrop::Dropped);
    assert_eq!(
        state.step(StartupShaderDropEvent::Settled),
        StartupShaderDropEffect::None
    );

    // Shader change re-arms Pending so newly compiled startup modules drop after re-settling.
    assert_eq!(
        state.step(StartupShaderDropEvent::ShaderChanged),
        StartupShaderDropEffect::None
    );
    assert_eq!(state, StartupShaderDrop::Pending);
    assert_eq!(
        state.step(StartupShaderDropEvent::ShaderChanged),
        StartupShaderDropEffect::None
    );
    assert_eq!(state, StartupShaderDrop::Pending);
    assert_eq!(
        state.step(StartupShaderDropEvent::Settled),
        StartupShaderDropEffect::DropShaderModules
    );
    assert_eq!(state, StartupShaderDrop::Dropped);
}

#[test]
fn effect_warm_no_work_and_spawn_failure_settle_to_consumed_for_startup_drop() {
    let mut state: State<(), ()> = State::Idle;
    let effects = step(&mut state, Event::FirstFrameFinished { has_work: false });
    assert!(
        effects.is_empty(),
        "empty plan must not spawn a background worker"
    );
    assert!(
        matches!(state, State::Consumed),
        "empty plan must settle directly to Consumed"
    );

    let mut failed: State<(), ()> = State::Idle;
    let effects = step(&mut failed, Event::SpawnFailed);
    assert!(effects.is_empty());
    assert!(
        matches!(failed, State::Consumed),
        "spawn failure must settle to Consumed"
    );
}

#[test]
fn dx12_shader_cache_fallback_respects_attached_host_lease_refusal() {
    // Standalone renderer before first upload (no attached host, no cached upload device):
    // safe to drain Windows DX12 shader_cache with the caller-supplied device.
    assert!(worker::should_fallback_clear_dx12_shader_cache(
        false, false
    ));

    // Standalone renderer after first upload already drained via live_device_for_trim().
    assert!(!worker::should_fallback_clear_dx12_shader_cache(
        false, true
    ));

    // Attached host: drop_shader_modules() already queried the host's weak device lease.
    // A refused lease must never bypass the host guard and touch a potentially removed device.
    assert!(!worker::should_fallback_clear_dx12_shader_cache(
        true, false
    ));
    assert!(!worker::should_fallback_clear_dx12_shader_cache(true, true));
}

#[test]
fn web_async_default_covers_isolation_backdrop_and_layer_blur() {
    assert!(super::WEB_ASYNC_DEFAULT.contains(PrewarmEffects::ISOLATION));
    assert!(super::WEB_ASYNC_DEFAULT.contains(PrewarmEffects::BACKDROP_BLUR));
    assert!(super::WEB_ASYNC_DEFAULT.contains(PrewarmEffects::LAYER_BLUR));
    assert!(!super::WEB_ASYNC_DEFAULT.contains(PrewarmEffects::PLUS_LIGHTER));
}

#[test]
fn secondary_wgsl_effects_are_excluded_from_primary_all_and_independent_of_isolation_claim() {
    let secondary = [
        PrewarmEffects::AFFINE,
        PrewarmEffects::MASK,
        PrewarmEffects::SCROLL_FADE_BLUR,
    ];
    for (i, bit) in secondary.into_iter().enumerate() {
        assert!(!bit.is_empty());
        assert!(!PrewarmEffects::ALL.contains(bit), "primary ALL must stay FXC-free (exclude {bit:?})");
        assert!(!PrewarmEffects::from(true).contains(bit), "from(true) must stay FXC-free");
        assert!(PrewarmEffects::SECONDARY.contains(bit));
        for (j, other) in secondary.into_iter().enumerate() {
            assert_eq!(bit.contains(other), i == j);
        }
    }
    assert_eq!(
        PrewarmEffects::AFFINE | PrewarmEffects::MASK | PrewarmEffects::SCROLL_FADE_BLUR,
        PrewarmEffects::SECONDARY,
    );

    // An early frame claiming primary ISOLATION or LAYER_BLUR must not prevent the worker from
    // starting explicitly requested AFFINE, MASK, or SCROLL_FADE_BLUR bits; once the worker starts
    // a secondary bit, a frame's `begun_or_claim` must observe it and wait rather than duplicating.
    let link = super::pace::Link::default();
    assert!(!link.begun_or_claim(PrewarmEffects::ISOLATION));
    assert!(!link.start(PrewarmEffects::ISOLATION));
    assert!(link.start(PrewarmEffects::AFFINE), "early ISOLATION claim must not skip AFFINE");
    assert!(link.begun_or_claim(PrewarmEffects::AFFINE), "in-flight AFFINE must make frame wait instead of compiling twice");
    assert!(link.start(PrewarmEffects::MASK), "early ISOLATION claim must not skip MASK");
    assert!(link.begun_or_claim(PrewarmEffects::MASK), "in-flight MASK must make frame wait instead of compiling twice");

    assert!(!link.begun_or_claim(PrewarmEffects::LAYER_BLUR));
    assert!(!link.start(PrewarmEffects::LAYER_BLUR));
    assert!(
        link.start(PrewarmEffects::SCROLL_FADE_BLUR),
        "early LAYER_BLUR claim must not skip SCROLL_FADE_BLUR",
    );
    assert!(
        link.begun_or_claim(PrewarmEffects::SCROLL_FADE_BLUR),
        "in-flight SCROLL_FADE_BLUR must make frame wait instead of compiling twice",
    );

    // Conversely, an early frame claiming any secondary bit via `warmed_for` / `begun_or_claim`
    // must cause the background worker's `start(bit)` to return false (zero duplicate compile),
    // while leaving sibling secondary and primary bits unaffected.
    let claim_first = super::pace::Link::default();
    for bit in secondary {
        assert!(!claim_first.begun_or_claim(bit), "unstarted {bit:?} claimed by frame");
        assert!(!claim_first.start(bit), "worker must skip frame-claimed {bit:?} (no duplicate compile)");
    }
    assert!(claim_first.start(PrewarmEffects::ISOLATION), "secondary claims must not block primary ISOLATION");
    assert!(claim_first.start(PrewarmEffects::LAYER_BLUR), "secondary claims must not block primary LAYER_BLUR");
}
