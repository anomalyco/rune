//! Shared-state secondary browser window (`SharedWindowSpec<S>`) support for
//! [`SharedIslandRuntime<S>`].
//!
//! Compiles on both `wasm32` and native targets so runtime wiring, hook forwarding, and
//! `on_close` / `Tx::open_shared_window` draining can be verified in headless unit tests.

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::sync::Arc;

use crate::el::Tx;
use crate::runtime::RuntimeHooks;
use crate::{Env, SharedWindowSpec, Waker, WindowHandle};

use super::{SharedIslandDefaults, SharedIslandRuntime, SharedStateCell, erased};

/// Extracts `SharedWindowSpec<S>`'s initial logical `(x, y)` position, preferring explicit
/// `logical_position`, then `initial_placement`, then `WindowOptions::position`.
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)]
pub fn shared_window_initial_position<S: 'static>(spec: &SharedWindowSpec<S>) -> Option<(f64, f64)> {
    if let Some(pos) = spec.placement.logical_position {
        return Some(pos);
    }
    if let Some(placement) = spec.placement.initial_placement.as_ref() {
        return Some(placement.logical_position());
    }
    spec.options.position.map(|(x, y)| (f64::from(x), f64::from(y)))
}

/// Extracts `SharedWindowSpec<S>`'s initial logical content size, honoring a restored
/// `initial_placement` when it carries a non-zero size.
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)]
pub fn shared_window_initial_size<S: 'static>(spec: &SharedWindowSpec<S>) -> (f32, f32) {
    if let Some(placement) = spec.placement.initial_placement.as_ref()
        && crate::window::placement::placement_has_size(placement)
    {
        return placement.logical_content_size();
    }
    spec.size
}

/// Downcasts `Tx::open_shared_window` requests drained from a `RuntimeCore`, closing handles
/// whose state type does not match `S`.
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
pub(crate) fn downcast_shared_window_requests<S: 'static>(
    raw: Vec<crate::el::SharedWindowRequest>,
    out: &mut Vec<(SharedWindowSpec<S>, WindowHandle)>,
) {
    for req in raw {
        let Some((boxed, handle)) = crate::window::spec::take_shared_window_request(&req) else {
            continue;
        };
        match boxed.downcast::<SharedWindowSpec<S>>() {
            Ok(spec) => out.push((*spec, handle)),
            Err(_) => {
                handle.mark_closed(Some(format!(
                    "Tx::open_shared_window state type mismatch (expected {})",
                    std::any::type_name::<S>()
                )));
            }
        }
    }
}

impl<S: 'static> SharedIslandRuntime<S> {
    /// Builds a sibling runtime and [`crate::frame::stage::HostObservability`] for a
    /// [`SharedWindowSpec<S>`] sharing `state`, with its own retained tree, focus, clocks, and
    /// `window_key`.
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)]
    pub fn start_shared_window(
        state: Rc<SharedStateCell<S>>,
        defaults: SharedIslandDefaults,
        spec: &mut SharedWindowSpec<S>,
        viewport: (f32, f32),
        env: Env,
        live_wake: Waker,
    ) -> (Self, crate::frame::stage::HostObservability) {
        let on_frame_stage = spec.on_frame_stage.take().map(|(gate, mut f)| {
            crate::frame::stage::StageRegistration {
                gate,
                hook: Box::new(move |e: &crate::FrameStageEvent| f(e)),
            }
        });
        let on_frame_observation = spec.on_frame_observation.take().map(|(gate, mut f)| {
            crate::frame::stage::ObservationRegistration {
                gate,
                hook: Box::new(move |e: crate::FrameObservation<'_>| f(e)),
            }
        });
        let observability = crate::frame::stage::new_host_observability(
            crate::frame::stage::WindowObservability {
                on_frame_stage,
                on_frame_observation,
                ..Default::default()
            },
            Some(&spec.key),
        );
        let sibling = {
            let _startup = observability.scope_stages(None);
            let mut core_slot = erased::init_sibling_core(
                &defaults,
                erased::SiblingCoreOpts {
                    canvas_id: &spec.key,
                    pointer_hook: None,
                    transparent: spec.options.transparent,
                    preserve_host_focus: false,
                    fit_content_height: spec.fit_content_height,
                    recover_panics: state.recover_panics.get(),
                    capture_panic_location: state.capture_panic_location.get(),
                },
                viewport,
                env,
                live_wake,
            );
            let core = erased::expect_core_mut(&mut core_slot);
            core.host.window_title.start(&spec.title);
            if let Some(srgb) = spec.srgb_blend {
                core.set_srgb_blend(srgb);
            }
            if let Some(smoothing) = spec.font_smoothing {
                core.set_font_smoothing(smoothing);
            }
            let color_scheme = spec.color_scheme.unwrap_or(crate::ColorScheme::System);
            if color_scheme != crate::ColorScheme::System {
                let _ = core.set_color_scheme(color_scheme);
            }
            if let Some(on) = spec.wheel_glide {
                core.set_wheel_glide(on);
            }
            if let Some(on) = spec.in_window_popup_menus {
                core.set_in_window_popup_menus(on);
            }
            if let Some(on) = spec.modifier_keys {
                core.set_modifier_keys(on);
            }
            if let Some(on) = spec.tab_visits_controls {
                core.set_tab_visits_controls(on);
            }
            core.host.inhibit_shortcuts = spec.inhibit_shortcuts;
            if let Some(policy) = spec.options.blur_policy_override() {
                core.set_blur_policy(policy);
            }
            if let Some(batch) = spec.options.backdrop_blur_batching_override() {
                core.set_backdrop_blur_batching(batch);
            }
            if let Some(dnd) = spec.options.text_drag_and_drop_override() {
                core.set_text_drag_and_drop(dnd);
            }
            if let Some(hook) = spec.options.window_pointer_hook() {
                core.set_window_pointer_hook(Some(hook.to_shared()));
            }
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
            hooks.on_field_menu = spec.on_field_menu;
            hooks.on_file_drag = spec.on_file_drag.as_ref().map(|f| {
                let f = Arc::clone(f);
                Rc::new(move |s: &mut S, active: bool, tx: &mut Tx| f(s, active, tx))
                    as Rc<dyn Fn(&mut S, bool, &mut Tx)>
            });
            core.set_has_on_file_drag(hooks.on_file_drag.is_some());
            hooks.on_frame_landed = spec.on_frame_landed.as_ref().map(|f| {
                let f = Arc::clone(f);
                Rc::new(move |s: &mut S, landed: crate::FrameLanded, tx: &mut Tx| f(s, landed, tx))
                    as crate::app::OnFrameLanded<S>
            });
            core.host.has_on_frame_landed = hooks.on_frame_landed.is_some();
            hooks.on_ime = spec.on_ime;
            hooks.on_back_gesture = spec.on_back_gesture;
            hooks.turn_scope = state.turn_scope();
            hooks.panic_fallback = state.panic_fallback.borrow().clone();
            hooks.on_panic = state.on_panic.borrow().clone();
            let seen_version = state.version();
            Self {
                core: core_slot,
                state,
                seen_version,
                poll: spec.poll,
                on_key: spec.on_key,
                on_quit_request: None,
                on_quit: None,
                on_close: spec.on_close,
                on_rest: None,
                on_active_trim: spec.on_active_trim,
                hooks: Some(hooks),
                shared: None,
                is_primary: false,
                defaults,
                redraw_key: None,
                last_redraw_key: None,
                #[cfg(debug_assertions)]
                dev_state: None,
            }
        };
        (sibling, observability)
    }

    /// Runs `SharedWindowSpec::on_close` once when a secondary shared window closes, bumping the
    /// shared-state version so sibling windows observe any state mutation.
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)]
    pub fn run_on_close(&mut self) -> bool {
        let Some(f) = self.on_close.take() else {
            return false;
        };
        self.in_turn_scope(|rt| {
            let (_, mutated) = rt.run_update_unscoped(
                erased::UpdateKind::AlwaysChanged("an `on_close` hook"),
                false,
                &mut |state, tx| {
                    f(state, tx);
                    true
                },
            );
            rt.note_mutated(mutated);
        });
        true
    }

    /// Drains pending `SharedWindowSpec<S>` requests queued via `Tx::open_shared_window` on this
    /// runtime and (when primary) via `AppHandle::open_shared_window` / `App::shared_window`.
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)]
    pub fn take_queued_shared_windows(&mut self) -> Vec<(SharedWindowSpec<S>, WindowHandle)> {
        let mut out = if self.is_primary {
            self.shared.as_ref().map_or_else(Vec::new, |s| s.take_shared_windows())
        } else {
            Vec::new()
        };
        if !self.rt().host.pending_shared_windows.is_empty() {
            let raw = std::mem::take(&mut self.rt_mut().host.pending_shared_windows);
            downcast_shared_window_requests(raw, &mut out);
        }
        out
    }
}
