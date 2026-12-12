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
    assert!(!(PrewarmEffects::LAYER_BLUR | PrewarmEffects::BACKDROP_BLUR).needs_uber_shader());

    assert!(PrewarmEffects::ISOLATION.needs_uber_shader());
    assert!(PrewarmEffects::PLUS_LIGHTER.needs_uber_shader());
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
