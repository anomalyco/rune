//! Constructs a boxed [`Runtime`] from an [`AppSpec`] and optional [`RuntimeConfig`].

use crate::runtime::{Env, Runtime, Waker};
use crate::text::TextSystem;

use super::{AppSpec, RuntimeConfig};

/// Seeds `ImageCache`'s process-wide default SVG text font set once from app-bundled font bytes
/// when no SVG font set has been registered yet, skipping unsupported or malformed faces.
#[inline]
pub(crate) fn seed_default_svg_fonts(fonts: &[&'static [u8]], families: (&str, &str)) {
    #[cfg(feature = "svg-text")]
    if !fonts.is_empty() {
        let _seeded = crate::ImageCache::seed_default_svg_fonts_if_unset(fonts, families.0);
    }
    #[cfg(not(feature = "svg-text"))]
    let _ = (fonts, families);
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn runtime_for<S: 'static>(
    spec: &AppSpec<S>,
    state: S,
    size: (f32, f32),
    env: Env,
    waker: Waker,
) -> Runtime<S> {
    *runtime_for_configured(spec, Box::new(state), size, env, waker, None)
}

/// The state comes in boxed and the runtime goes out boxed: an unoptimised build gives every move
/// of a value its own stack slot, so moving an app's state and its runtime by value through the
/// launch made the debug frames grow with the state's size (a large state overflowed Windows' 1 MB
/// main-thread stack).
#[doc(hidden)] pub fn runtime_for_configured<S: 'static>(
    spec: &AppSpec<S>,
    state: Box<S>,
    size: (f32, f32),
    env: Env,
    waker: Waker,
    config: Option<RuntimeConfig<S>>,
) -> Box<Runtime<S>> {
    crate::marks::mark("text.begin");
    let text = TextSystem::for_window(spec.fonts, spec.families);
    seed_default_svg_fonts(spec.fonts, spec.families);
    crate::marks::mark("text.fonts");
    let mut rt = Runtime::boxed(state, spec.view, size, env, text);
    rt.poll = spec.poll;
    rt.on_key = spec.on_key;
    rt.core_mut().enable_motion_needs_cause();
    rt.host.window_title.start(&spec.title);
    // The capture presets (`RUNE_CONTRAST`, `RUNE_INCREASE_CONTRAST`,
    // `RUNE_REDUCE_TRANSPARENCY`, `RUNE_TEXT_SCALE`), never the machine's own settings, so a
    // headless snap shows an app in a contrast theme, under Increase Contrast / Reduce
    // Transparency, or at a scaled system text size.
    rt.set_system_contrast(crate::platform::preferences::contrast_preset());
    rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_preset());
    rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency_preset());
    if let Some(text_scale) = crate::platform::text_scale::preset() {
        rt.set_system_text_scale(text_scale);
    }
    rt.set_live_waker(waker.clone());
    #[cfg(feature = "hot")]
    if super::tooling_hooks::hot_enabled() {
        super::tooling_hooks::connect_hot_session(rt.core_mut(), waker.clone());
    }
    // Apply App-level runtime settings (including `emoji_family` and `font_smoothing`) before
    // `setup` runs so measurements in `setup` use the window's configured `TextSystem` and keep
    // their shaped layouts warm into the first frame.
    if let Some(config) = config {
        rt.configure(config);
    }
    if let Some(f) = spec.setup {
        #[cfg(feature = "hot")]
        {
            rt.hooks.setup = Some((f, waker.clone()));
        }
        crate::marks::mark("app.setup");
        let ((), setup, scene_windows) = crate::with_scene_setup_windows(|| {
            rt.in_turn_scope(|rt| {
                crate::text::lend(&mut rt.text, || {
                    #[cfg(feature = "hot")]
                    if super::tooling_hooks::hot_enabled() {
                        super::tooling_hooks::patched_or_original!("setup", f, &mut rt.state, waker);
                        return;
                    }
                    f(&mut rt.state, waker);
                })
            })
        });
        rt.core_mut().frame.merge_scene_setup(setup);
        #[cfg(not(target_arch = "wasm32"))]
        for spec in crate::downcast_scene_windows::<S>(scene_windows) {
            let handle = crate::WindowHandle::new(&spec.key);
            rt.core_mut()
                .host
                .pending_shared_windows
                .push(crate::window::spec::new_shared_window_request(spec, handle));
        }
        #[cfg(target_arch = "wasm32")]
        drop(scene_windows);
        crate::marks::mark("app.setup.done");
    }
    rt
}
