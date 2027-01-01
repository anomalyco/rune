//! Per-window [`RuntimeCore`] and [`RuntimeHooks`] construction for shared secondary windows.
//!
//! Kept in `crate::app::shared_runtime` so `crate::runtime::shared_state` stays free of
//! [`SharedWindowDefaults`] (and its transitive `rune_gpu` / `GpuLossPolicy` types) and
//! [`SharedWindowSpec`].

use std::rc::Rc;

use super::SharedWindowDefaults;
use crate::runtime::shared_state::{SharedRuntime, SharedState};
use crate::runtime::{Env, RuntimeCore, RuntimeHooks, Waker};
use crate::text::TextSystem;
use crate::{SharedWindowSpec, Tx};

struct SharedWindowCoreParams<'a> {
    key: &'a str,
    title: &'a str,
    srgb_blend: Option<bool>,
    wheel_glide: Option<bool>,
    in_window_popup_menus: Option<bool>,
    modifier_keys: Option<bool>,
    tab_visits_controls: Option<bool>,
    blur_policy: Option<crate::BlurPolicy>,
    backdrop_blur_batching: Option<crate::BackdropBlurBatching>,
    text_drag_and_drop: Option<bool>,
    font_smoothing: Option<crate::FontSmoothing>,
    defaults: &'a SharedWindowDefaults,
    size: (f32, f32),
    env: Env,
    waker: Waker,
    font_smoothing_override: Option<crate::FontSmoothing>,
    respect_user_font_smoothing: bool,
}

#[inline(never)]
fn build_shared_window_core(p: SharedWindowCoreParams<'_>) -> RuntimeCore {
    let text = TextSystem::for_window(p.defaults.fonts, p.defaults.families);
    super::super::runtime_init::seed_default_svg_fonts(p.defaults.fonts, p.defaults.families);
    let mut core = RuntimeCore::new(p.size, p.env, text);
    core.enable_motion_needs_cause();
    core.set_window_key(Some(p.key));
    core.host.window_title.start(p.title);
    core.set_system_contrast(crate::runtime::host_hooks::contrast_preset());
    core.set_system_increased_contrast(crate::runtime::host_hooks::increased_contrast_preset());
    core.set_system_reduced_transparency(crate::runtime::host_hooks::reduced_transparency_preset());
    if let Some(text_scale) = crate::runtime::host_hooks::text_scale_preset() {
        core.set_system_text_scale(text_scale);
    }
    core.set_live_waker(p.waker.clone());
    #[cfg(feature = "hot")]
    if super::super::tooling_hooks::hot_enabled() {
        super::super::tooling_hooks::connect_hot_session(&mut core, p.waker);
    }
    #[cfg(not(feature = "hot"))]
    let _ = p.waker;
    core.set_srgb_blend(p.srgb_blend.unwrap_or(p.defaults.srgb_blend));
    core.set_dither(p.defaults.dither);
    let smoothing = p
        .font_smoothing_override
        .or(p.font_smoothing)
        .unwrap_or(p.defaults.font_smoothing);
    core.set_respect_user_font_smoothing(p.respect_user_font_smoothing);
    core.set_font_smoothing(smoothing);
    core.set_text_tuning(p.defaults.text_tuning);
    if let Some(emoji) = p.defaults.emoji_family.as_deref() {
        core.set_emoji_family(Some(emoji));
    }
    core.set_wheel_glide(p.wheel_glide.unwrap_or(p.defaults.wheel_glide));
    core.set_wheel_curve(p.defaults.wheel_curve);
    core.set_wheel_line(p.defaults.wheel_line);
    core.set_trackpad_scroll_multiplier(p.defaults.trackpad_scroll_multiplier);
    if let Some(on) = p.defaults.trackpad_momentum {
        core.set_trackpad_momentum(on);
    }
    core.set_scroll_physics(p.defaults.scroll_physics.clone());
    core.set_key_scroll(p.defaults.key_scroll);
    core.set_focus_reveal(p.defaults.focus_reveal);
    core.set_in_window_popup_menus(p.in_window_popup_menus.unwrap_or(p.defaults.in_window_popup_menus));
    core.set_modifier_keys(p.modifier_keys.unwrap_or(p.defaults.modifier_keys));
    core.set_media_keys(p.defaults.media_keys);
    if let Some(km) = p.defaults.keymap.clone() {
        core.set_keymap(km);
    }
    core.set_tab_visits_controls(p.tab_visits_controls.unwrap_or(p.defaults.tab_visits_controls));
    core.set_max_native_materials(p.defaults.max_native_materials);
    core.set_blur_policy(p.blur_policy.unwrap_or(p.defaults.blur_policy));
    core.set_backdrop_blur_batching(p.backdrop_blur_batching.unwrap_or(p.defaults.backdrop_blur_batching));
    core.set_text_drag_and_drop(p.text_drag_and_drop.unwrap_or(p.defaults.text_drag_and_drop));
    core.set_virtual_row_cold_budget(
        p.defaults.virtual_row_cold_budget.0,
        p.defaults.virtual_row_cold_budget.1,
    );
    core.set_reveal_fps(p.defaults.reveal_fps);
    core.commit.panic.set_enabled(p.defaults.recover_panics);
    core.commit
        .panic
        .set_capture_location(p.defaults.capture_panic_location);
    core
}

/// Builds the per-window [`RuntimeCore`] and [`RuntimeHooks<S>`] for a shared secondary window
/// described by `spec`, applying app-level `defaults` and window-level overrides.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn shared_window_parts<S: 'static>(
    spec: &SharedWindowSpec<S>,
    defaults: &SharedWindowDefaults,
    turn_scope: Option<crate::app::TurnScope<S>>,
    size: (f32, f32),
    env: Env,
    waker: Waker,
    font_smoothing_override: Option<crate::FontSmoothing>,
    respect_user_font_smoothing: bool,
) -> (RuntimeCore, RuntimeHooks<S>) {
    let mut core = build_shared_window_core(SharedWindowCoreParams {
        key: &spec.key,
        title: &spec.title,
        srgb_blend: spec.srgb_blend,
        wheel_glide: spec.wheel_glide,
        in_window_popup_menus: spec.in_window_popup_menus,
        modifier_keys: spec.modifier_keys,
        tab_visits_controls: spec.tab_visits_controls,
        blur_policy: spec.options.blur_policy_override(),
        backdrop_blur_batching: spec.options.backdrop_blur_batching_override(),
        text_drag_and_drop: spec.options.text_drag_and_drop_override(),
        font_smoothing: spec.font_smoothing,
        defaults,
        size,
        env,
        waker,
        font_smoothing_override,
        respect_user_font_smoothing,
    });

    let mut hooks = RuntimeHooks::new(spec.view);
    hooks.on_key_capture = spec.on_key_capture;
    hooks.on_key_up_capture = spec.on_key_up_capture;
    core.set_has_on_key_up_capture(spec.on_key_up_capture.is_some());
    hooks.on_focus = spec.on_focus;
    hooks.on_mods = spec.on_mods;
    hooks.on_visibility = spec.on_visibility;
    hooks.on_network_change = spec.on_network_change;
    core.host.has_on_network_change = spec.on_network_change.is_some();
    hooks.on_input_source_change = spec.on_input_source_change;
    core.host.has_on_input_source_change = spec.on_input_source_change.is_some();
    hooks.on_clock_change = spec.on_clock_change;
    core.host.has_on_clock_change = spec.on_clock_change.is_some();
    hooks.on_popup_menu = spec.on_popup_menu;
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(sync) = spec.shared_popup_sync.clone() {
        core.enable_shared_popup_focus();
        hooks.shared_popup_sync = Some(sync);
    }
    hooks.on_field_menu = spec.on_field_menu;
    hooks.on_file_drag = spec.on_file_drag.as_ref().map(|f| {
        let f = std::sync::Arc::clone(f);
        std::rc::Rc::new(move |s: &mut S, active: bool, tx: &mut Tx| f(s, active, tx))
            as std::rc::Rc<dyn Fn(&mut S, bool, &mut Tx)>
    });
    core.set_has_on_file_drag(hooks.on_file_drag.is_some());
    hooks.on_frame_landed = spec.on_frame_landed.as_ref().map(|f| {
        let f = std::sync::Arc::clone(f);
        std::rc::Rc::new(move |s: &mut S, landed: crate::FrameLanded, tx: &mut Tx| f(s, landed, tx))
            as crate::app::OnFrameLanded<S>
    });
    core.host.has_on_frame_landed = hooks.on_frame_landed.is_some();
    hooks.on_ime = spec.on_ime;
    hooks.on_back_gesture = spec.on_back_gesture;
    hooks.turn_scope = turn_scope;
    if let Some(hook) = spec.options.window_pointer_hook() {
        core.set_window_pointer_hook(Some(hook.to_shared()));
    }

    (core, hooks)
}

/// Builds a [`SharedRuntime<S>`] for a shared secondary window described by `spec`.
#[cfg_attr(
    any(
        target_arch = "wasm32",
        all(
            target_os = "ios",
            not(any(feature = "devtools", feature = "tooling", test, feature = "test-hooks"))
        ),
    ),
    allow(dead_code)
)]
#[doc(hidden)] pub fn shared_runtime_for_spec<S: 'static>(
    spec: &SharedWindowSpec<S>,
    shared: Rc<SharedState<S>>,
    size: (f32, f32),
    env: Env,
    waker: Waker,
    font_smoothing_override: Option<crate::FontSmoothing>,
    respect_user_font_smoothing: bool,
) -> SharedRuntime<S> {
    let defaults = shared.defaults_clone::<SharedWindowDefaults>();
    let (core, hooks) = shared_window_parts(
        spec,
        &defaults,
        shared.turn_scope(),
        size,
        env,
        waker.clone(),
        font_smoothing_override,
        respect_user_font_smoothing,
    );
    let peer = shared.subscribe(waker);
    SharedRuntime::new(core, shared, peer, spec.poll, spec.on_key, hooks)
}
