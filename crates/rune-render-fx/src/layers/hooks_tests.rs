//! Unit tests for lazy `OnceLock` hook registration across `layers`, `backdrop_blur`,
//! `effect_warm`, and `element_shader`.

use crate::backdrop_blur::{backdrop_blur_registered, register_backdrop_blur};
use crate::effect_warm::{
    EffectWarm, PrewarmEffects, effect_warm_registered, register_effect_warm,
};
use crate::element_shader::{
    CompileWorker, ShaderSpec, element_shader_render_registered, register_element_shader_render,
};
use crate::layers::{
    Layers, SparePolicy, layer_effects_registered, layer_shader_effects_registered,
    register_layer_effects,
};

#[test]
fn plain_lifecycle_stays_unregistered_until_effect_entrypoints_register_hooks() {
    // Phase 1: exercise plain `Layers`, `EffectWarm`, and `CompileWorker` lifecycles before any
    // effect entrypoint runs in this test. Because `OnceLock` hooks are process-global, capture
    // whether a sibling test already registered a hook before Phase 1 (when run in isolation or
    // under `layers`, all four start false and must remain false across every plain call).
    let before = (
        layer_effects_registered(),
        backdrop_blur_registered(),
        effect_warm_registered(),
        element_shader_render_registered(),
    );
    // Register the lazy bootstrap loader without activating any individual hook table, matching
    // `rune::runtime::host_hooks_bootstrap` so `rune-render-core` entrypoints such as
    // `PrewarmEffects::from(true)` can resolve `EFFECT_WARM_HOOK` on demand in isolated tests.
    crate::register_fx_bootstrap();

    let mut layers = crate::layers_core::LayersCore::with_spare_policy(SparePolicy::STANDARD);
    layers.fx = Some(Box::new(Layers::default()));
    layers.trim_spare(0);
    layers.drop_effect_shader_modules();
    layers.prune_stale_glyph_bindings();
    layers.prune_stale_image_bindings();
    layers.invalidate_caches_for_image_page(0);
    layers.invalidate_caches_for_image_rect(0, [0, 0, 16, 16]);
    layers.bump_image_page_content(0);
    layers.clear_images();
    layers.sync_cpu_gauge();
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    layers.clear_all();
    assert!(layers.layer_step_at(0).is_none());
    drop(layers);

    let mut warm = EffectWarm::default();
    warm.set_wanted(PrewarmEffects::NONE);
    warm.shader_changed();
    assert_eq!(PrewarmEffects::from(false), PrewarmEffects::NONE);
    assert_eq!(
        PrewarmEffects::NONE | PrewarmEffects::NONE,
        PrewarmEffects::NONE
    );
    drop(warm);

    let mut worker = CompileWorker::default();
    worker.set_prewarm_specs(std::iter::empty::<ShaderSpec>());
    worker.cancel_pending();
    worker.detach_shared_watchers();
    assert!(worker.prewarm_specs().is_empty());
    drop(worker);

    if !before.0 {
        assert!(
            !layer_effects_registered(),
            "plain Layers lifecycle must not register LAYER_EFFECTS_HOOK"
        );
    }
    if !before.1 {
        assert!(
            !backdrop_blur_registered(),
            "plain lifecycle must not register BACKDROP_BLUR_HOOK"
        );
    }
    if !before.2 {
        assert!(
            !effect_warm_registered(),
            "plain EffectWarm lifecycle must not register EFFECT_WARM_HOOK"
        );
    }
    if !before.3 {
        assert!(
            !element_shader_render_registered(),
            "plain CompileWorker lifecycle must not register ELEMENT_SHADER_RENDER_HOOK"
        );
    }

    // Phase 2: effect entrypoints register each hook table cleanly without cross-registering
    // unrelated families on pure bitset operations.
    let combined = PrewarmEffects::BACKDROP_BLUR | PrewarmEffects::ISOLATION;
    assert!(combined.contains(PrewarmEffects::BACKDROP_BLUR));
    assert!(combined.contains(PrewarmEffects::ISOLATION));

    let all = PrewarmEffects::from(true);
    assert_eq!(all, PrewarmEffects::ALL);
    assert!(
        effect_warm_registered(),
        "PrewarmEffects::from(true) must register EFFECT_WARM_HOOK"
    );
    crate::effect_warm::register_for_effects(combined);
    assert!(
        backdrop_blur_registered(),
        "register_for_effects(BACKDROP_BLUR) must register BACKDROP_BLUR_HOOK"
    );
    assert!(
        layer_effects_registered(),
        "register_for_effects(ISOLATION) must register LAYER_EFFECTS_HOOK"
    );

    let mut worker = CompileWorker::default();
    let spec = ShaderSpec::new(
        "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { return vec4<f32>(1.0); }",
    );
    worker.set_prewarm_specs([spec]);
    assert!(
        element_shader_render_registered(),
        "non-empty CompileWorker::set_prewarm_specs must register ELEMENT_SHADER_RENDER_HOOK"
    );
    assert_eq!(worker.prewarm_specs().len(), 1);
    worker.cancel_pending();
    drop(worker);

    // Explicit registration helpers are idempotent and keep post-registration paths working.
    register_layer_effects();
    assert!(
        layer_shader_effects_registered(),
        "register_layer_effects must register LAYER_SHADER_EFFECTS_HOOK"
    );
    register_backdrop_blur();
    register_effect_warm();
    register_element_shader_render();

    let mut layers = crate::layers_core::LayersCore::default();
    layers.fx = Some(Box::new(Layers::default()));
    layers.trim_spare(0);
    layers.drop_effect_shader_modules();
    layers.clear_images();
    layers.sync_cpu_gauge();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn isolation_prewarm_keeps_shader_effects_hook_unregistered() {
    const CHILD_ENV: &str = "RUNE_RENDER_ISOLATION_HOOK_CHILD";
    const TEST_NAME: &str =
        "layers::hooks::tests::isolation_prewarm_keeps_shader_effects_hook_unregistered";
    if rune_core::env::var(CHILD_ENV).is_some() {
        assert!(
            !layer_effects_registered() && !layer_shader_effects_registered(),
            "fresh child process must start with both layer hook tables unregistered"
        );
        let mut layers = crate::layers_core::LayersCore::with_spare_policy(SparePolicy::STANDARD);
        layers.fx = Some(Box::new(Layers::default()));
        layers.trim_spare(0);
        drop(layers);
        assert!(
            !layer_effects_registered() && !layer_shader_effects_registered(),
            "plain Layers lifecycle must leave both layer hook tables unregistered"
        );
        crate::effect_warm::register_for_effects(
            PrewarmEffects::BACKDROP_BLUR | PrewarmEffects::ISOLATION,
        );
        assert!(
            effect_warm_registered() && backdrop_blur_registered() && layer_effects_registered(),
            "register_for_effects(BACKDROP_BLUR | ISOLATION) must register warm, backdrop, and isolation hooks"
        );
        assert!(
            !layer_shader_effects_registered(),
            "register_for_effects(BACKDROP_BLUR | ISOLATION) must keep LAYER_SHADER_EFFECTS_HOOK unregistered"
        );
        register_layer_effects();
        assert!(
            layer_shader_effects_registered(),
            "register_layer_effects must register LAYER_SHADER_EFFECTS_HOOK"
        );
        return;
    }
    let exe = std::env::current_exe().expect("current test executable path");
    let output = std::process::Command::new(&exe)
        .arg("--exact")
        .arg(TEST_NAME)
        .arg("--nocapture")
        .env(CHILD_ENV, "1")
        .output()
        .expect("spawn isolated layer-hook child test process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("running 1 test"),
        "isolated child test failed ({:?})\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
        output.status
    );
}
