//! Web host runtime startup and `setup` waker wiring (kept out of `platform/web/app.rs` so web
//! startup configuration and wake routing run in native unit tests).

use std::sync::Arc;

use crate::app::SharedCore;
use crate::{App, Env, Waker};

/// Builds the web host's `Runtime` and splits off its shared state, compositor, frame-drawn
/// hook and fonts. Kept out of `platform/web/app.rs` so web startup configuration runs in
/// native unit tests.
#[doc(hidden)] pub type StartedWebRuntime<S> = (
    crate::Runtime<S>,
    Arc<crate::app::Shared<S>>,
    Option<Box<dyn crate::compose::Compositor<S>>>,
    Option<crate::frame::encoded::OnFrameDrawn<S>>,
    &'static [&'static [u8]],
);

/// Wraps `setup`'s `Waker` so producer wakes always mark `SharedCore` (`requests.woken = true`),
/// matching desktop (`window::host::setup_waker`) and headless (`app::headless`).
///
/// When `core` is connected to a live host (`core.is_running()`), `core.wake_app()` sets
/// `requests.woken = true` and invokes the connected host waker once. When `core` is not yet
/// connected (such as standalone native unit tests calling `start_web_runtime` directly without
/// `shared.core.connect(...)`), `wake_app()` still records `requests.woken = true` and invokes
/// `fallback_wake` so those tests observe direct wake callbacks without double-waking live hosts.
#[doc(hidden)] pub fn web_setup_waker(core: &Arc<SharedCore>, fallback_wake: Waker) -> Waker {
    let core = Arc::clone(core);
    Arc::new(move || {
        let connected = core.is_running();
        core.wake_app();
        if !connected && !core.is_closed() {
            fallback_wake();
        }
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn start_web_runtime_with_dev_state<S: 'static>(
    mut app: App<S>,
    viewport: (f32, f32),
    env: Env,
    wake: Waker,
    live_wake: Waker,
    restored_dev_state: Option<Vec<u8>>,
) -> (StartedWebRuntime<S>, Option<crate::app::DevState<S>>) {
    let dev_state = app.dev_state.take();
    let transparent = app.window_options.transparent;
    let color_scheme = app.color_scheme;
    let confirm_leave = app.confirm_leave;
    let preserve_host_focus = app.preserve_host_focus && !app.web_document;
    let compositor = app.compositor.take();
    let on_frame_drawn = app.on_frame_drawn.take();
    let (playground, attach_playground) = (app.playground.take(), app.attach_playground);
    let spec_fonts = app.spec.fonts;
    let (spec, mut state, shared, runtime) = app.into_parts(None);
    if let (Some(ds), Some(bytes)) = (&dev_state, restored_dev_state) {
        if let Some(scope) = runtime.turn_scope {
            struct ScopeGuard<'a, S: 'static> {
                state: &'a mut S,
                scope: crate::app::TurnScope<S>,
            }
            impl<S: 'static> Drop for ScopeGuard<'_, S> {
                fn drop(&mut self) {
                    self.scope.leave(self.state, None);
                }
            }
            scope.enter(&mut *state, None);
            let guard = ScopeGuard { state: &mut *state, scope };
            ds.restore(guard.state, bytes);
        } else {
            ds.restore(&mut state, bytes);
        }
    }
    let setup_wake = web_setup_waker(&shared.core, wake);
    let mut rt = crate::app::runtime_for_configured(&spec, state, viewport, env, setup_wake, Some(runtime));
    rt.core_mut().transparent = transparent;
    rt.core_mut().set_preserve_host_focus(preserve_host_focus);
    rt.core_mut().host.set_color_scheme(color_scheme);
    rt.core_mut().host.confirm_leave.seed(confirm_leave);
    #[cfg(target_arch = "wasm32")]
    rt.core_mut().set_system_caret_blink(crate::platform::caret_blink::current());
    // Live values wake on their own lane so a value already drawn in the frame that published
    // it does not trigger Wake::App's invalidate and redundant redraw.
    rt.set_live_waker(live_wake);
    if let Some(attach) = attach_playground {
        attach(&mut rt, playground, &spec, None, None, true)
            .unwrap_or_else(|e| crate::app::die(&e));
    }
    rt.core_mut().set_touch_hold_policy(crate::runtime::TouchHoldPolicy::ConfirmingTimer);
    rt.track_marks = compositor.is_some();
    ((*rt, shared, compositor, on_frame_drawn, spec_fonts), dev_state)
}

#[doc(hidden)] pub fn start_web_runtime<S: 'static>(
    mut app: App<S>,
    viewport: (f32, f32),
    env: Env,
    wake: Waker,
    live_wake: Waker,
) -> StartedWebRuntime<S> {
    #[cfg(debug_assertions)]
    {
        let _ = &mut app;
        start_web_runtime_with_dev_state(app, viewport, env, wake, live_wake, None).0
    }
    #[cfg(not(debug_assertions))]
    {
        let transparent = app.window_options.transparent;
        let color_scheme = app.color_scheme;
        let confirm_leave = app.confirm_leave;
        let preserve_host_focus = app.preserve_host_focus && !app.web_document;
        let compositor = app.compositor.take();
        let on_frame_drawn = app.on_frame_drawn.take();
        let (playground, attach_playground) = (app.playground.take(), app.attach_playground);
        let spec_fonts = app.spec.fonts;
        let (spec, state, shared, runtime) = app.into_parts(None);
        let setup_wake = web_setup_waker(&shared.core, wake);
        let mut rt = crate::app::runtime_for_configured(&spec, state, viewport, env, setup_wake, Some(runtime));
        rt.core_mut().transparent = transparent;
        rt.core_mut().set_preserve_host_focus(preserve_host_focus);
        rt.core_mut().host.set_color_scheme(color_scheme);
        rt.core_mut().host.confirm_leave.seed(confirm_leave);
        #[cfg(target_arch = "wasm32")]
        rt.core_mut().set_system_caret_blink(crate::platform::caret_blink::current());
        // Live values wake on their own lane so a value already drawn in the frame that published
        // it does not trigger Wake::App's invalidate and redundant redraw.
        rt.set_live_waker(live_wake);
        if let Some(attach) = attach_playground {
            attach(&mut rt, playground, &spec, None, None, true)
                .unwrap_or_else(|e| crate::app::die(&e));
        }
        rt.core_mut().set_touch_hold_policy(crate::runtime::TouchHoldPolicy::ConfirmingTimer);
        rt.track_marks = compositor.is_some();
        (*rt, shared, compositor, on_frame_drawn, spec_fonts)
    }
}

/// Drains queued `AppHandle::update` / `update_if` closures and syncs any pending app-menu title.
/// Returns `(had_updates_or_title, any_changed_or_title)`.
#[doc(hidden)] pub fn drain_runtime_updates_checked<S: 'static>(
    rt: &mut crate::Runtime<S>,
    shared: &crate::app::Shared<S>,
) -> (bool, bool) {
    let updates = shared.take_updates();
    let had_updates = !updates.is_empty();
    let mut any_changed = false;
    for update in updates {
        any_changed |= rt.update_if(update);
    }
    let title_changed = shared.menus.sync_app_menu_title(rt.core_mut());
    (had_updates || title_changed, any_changed || title_changed)
}

/// Same as [`drain_runtime_updates_checked`] for a [`crate::runtime::shared_state::SplitRuntime`].
pub(super) fn drain_split_runtime_updates_checked<S: 'static>(
    rt: &mut crate::runtime::shared_state::SplitRuntime<S>,
    shared: &crate::app::Shared<S>,
) -> (bool, bool) {
    let updates = shared.take_updates();
    let had_updates = !updates.is_empty();
    let mut any_changed = false;
    for update in updates {
        any_changed |= rt.update_if(update);
    }
    let title_changed = shared.menus.sync_app_menu_title(rt.core_mut());
    (had_updates || title_changed, any_changed || title_changed)
}
