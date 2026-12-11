//! Non-generic boundary between [`super::Host`] and the typed `Runtime<S>`, `Shared<S>`,
//! `Compositor<S>`, native menus and lifecycle hooks.

use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

use crate::app::{Shared, TurnScope, WindowRequests};
use crate::compose::Compositor;
use crate::el::Tx;
use crate::frame::encoded::OnFrameDrawn;
use crate::runtime::{AppDriver, HostRuntime, RuntimeCore, SharedWindowDefaults, Waker};
#[cfg(test)]
use crate::runtime::Runtime;
use crate::window::DriverBridge;

/// Non-generic arguments passed to [`WindowApp::render_compositor`], which constructs
/// [`crate::compose::Frame<'_, S>`] in place through [`crate::frame::compositor::render`].
pub(crate) type CompositorFrame<'a> = crate::frame::compositor::CompositorArgs<'a>;

/// Runs the runtime and app half of [`crate::window::RestEffect::TrimUnused`]: trims Rune's own
/// unused caches first, then invokes the window's opt-in `on_active_trim` callback (if any) and
/// returns whether the view became stale and needs a redraw. When the callback returns `false`,
/// flushes pending `Tx::wake_after` / keyed wakes so they do not stall on a loop-only window.
pub(in crate::window) fn trim_unused_app(app: &mut dyn WindowApp) -> bool {
    app.rt_mut().trim_unused();
    let stale = app.run_on_active_trim();
    if !stale {
        app.rt_mut().schedule_pending_wakes();
    }
    stale
}

/// Runs the runtime and app half of [`crate::window::RestEffect::GiveBackUnused`] (`all == false`)
/// or [`crate::window::RestEffect::GiveBackAll`] (`all == true`): drops images on unseen
/// non-launcher windows, trims Rune's rest caches, invokes `on_rest` (if any), and returns whether
/// a still-visible window (`!all`) became stale and needs a redraw.
pub(in crate::window) fn give_back_app(app: &mut dyn WindowApp, all: bool, launcher: bool) -> bool {
    if all && !launcher {
        if rune_image::gpu_budget_active() {
            app.rt_mut().rest_unseen();
        } else {
            app.rt_mut().drop_images();
            app.rt_mut().rest();
        }
    } else {
        app.rt_mut().rest();
    }
    let stale = app.run_on_rest();
    !all && stale
}

/// Runs the runtime and app half of a desktop OS memory-pressure warning: drops images on unseen
/// non-launcher windows (or demotes/evicts budgeted heads according to severity), trims Rune's
/// rest caches, invokes `on_rest` (if any) followed by `on_memory_warning` (if any), and returns
/// whether a still-visible window (`!all`) became stale and needs a redraw.
pub(crate) fn memory_warning_app(app: &mut dyn WindowApp, all: bool, launcher: bool) -> bool {
    let critical =
        crate::platform::memory_pressure::current_level() == crate::platform::memory_pressure::MemoryPressure::Critical;
    if rune_image::gpu_budget_active() {
        app.rt_mut().on_memory_pressure(critical, all && !launcher);
        if all && !launcher {
            app.rt_mut().rest_unseen();
        } else {
            app.rt_mut().rest();
        }
    } else {
        if all && !launcher {
            app.rt_mut().drop_images();
        }
        app.rt_mut().rest();
    }
    let rest_stale = app.run_on_rest();
    let warn_stale = app.run_on_memory_warning();
    !all && (rest_stale || warn_stale)
}

/// Everything the non-generic window host needs of its typed app state `S`.
pub(crate) trait WindowApp {
    fn rt(&self) -> &RuntimeCore;
    fn rt_mut(&mut self) -> &mut RuntimeCore;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));

    fn enter_turn(&mut self) -> bool;
    fn leave_turn(&mut self);
    fn run_on_close_request(&mut self) -> Option<crate::CloseResponse>;
    fn has_quit_request(&self) -> bool;
    fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse>;
    fn run_on_open_failed(&mut self, reason: &str);
    fn run_on_close(&mut self);
    fn run_on_quit(&mut self) -> bool;
    fn quit_cleanup_timeout(&self) -> Option<std::time::Duration>;
    fn keep_visible_during_quit_cleanup(&self) -> bool;
    fn run_on_quit_cleanup(&mut self, cleanup: crate::QuitCleanup) -> bool;
    fn run_on_rest(&mut self) -> bool;
    fn run_on_memory_warning(&mut self) -> bool;
    fn run_on_active_trim(&mut self) -> bool;
    fn queue_on_reopen(&mut self, has_visible_windows: bool) -> Option<Arc<AtomicBool>>;
    fn has_power(&self) -> bool;
    fn queue_on_power(&mut self, event: crate::PowerEvent) -> bool;
    fn has_clipboard_change(&self) -> bool;
    fn queue_on_clipboard_change(&mut self) -> bool;
    /// Whether the app set `App::on_window_event`.
    fn has_window_event(&self) -> bool;
    /// Runs `App::on_window_event` synchronously for one translated native event.
    fn run_on_window_event(&mut self, event: &crate::WindowEvent) -> crate::input::window_event::WindowEventOutcome;
    /// Whether the app set `App::on_window_geometry`.
    fn watches_geometry(&self) -> bool;
    /// Runs `App::on_window_geometry` now.
    fn run_on_geometry(&mut self, geometry: crate::WindowGeometry);
    /// Queues `App::on_window_geometry` as an update for the next drain.
    fn queue_on_geometry(&mut self, geometry: crate::WindowGeometry);
    /// Whether the app set `App::on_placement`.
    fn watches_placement(&self) -> bool;
    /// Queues `App::on_placement` as an update for the next drain.
    fn queue_on_placement(&mut self, placement: crate::WindowPlacement);
    /// Whether the app set `App::on_edr_headroom`.
    fn watches_edr(&self) -> bool;
    /// Runs `App::on_edr_headroom` synchronously right before a frame's commit.
    fn run_on_edr(&mut self, headroom: crate::EdrHeadroom);
    fn drain_startup(&mut self, shortcuts: &crate::shortcuts::Guard, menus: &mut crate::native_menu::MenuGuard);
    fn drain_window(&mut self, shortcuts: &crate::shortcuts::Guard, menus: &mut crate::native_menu::MenuGuard) -> (WindowRequests, bool, bool);
    fn has_updates(&self) -> bool;
    /// Syncs this window's dirty flag against any shared-state mutation from a peer window.
    fn sync_shared_state(&mut self) -> bool;
    fn has_pending_shared_windows(&self) -> bool;
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec>;
    fn close_shared(&mut self);
    fn has_compositor(&self) -> bool;
    fn compositor_features(&self) -> wgpu::Features;
    fn compositor_animating(&self) -> bool;
    fn compositor_draws_own(&self) -> bool;
    /// `Compositor::partial_frames`.
    fn compositor_partial_frames(&self) -> bool;
    fn render_compositor(&mut self, args: CompositorFrame<'_>) -> bool;
    fn compositor_offscreen_pending(&self) -> bool;
    fn compositor_offscreen_wake(&mut self, gpu: Option<(&crate::render::Gpu, &mut crate::render::Renderer)>) -> Option<crate::compose::OffscreenUpdate>;
    fn compositor_offscreen_wake_finished(&mut self);
    fn release_compositor_gpu(&mut self);
    fn inspect_frame(&mut self);
    fn text_idle_owed(&self) -> bool;
    fn text_idle_turn(&mut self) -> bool;
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    fn has_dev_state(&self) -> bool;
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    fn save_dev_state(&self) -> Option<Vec<u8>>;
}

impl DriverBridge for dyn WindowApp + '_ {
    fn bridge(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.with_driver(f);
    }
}

/// The window host's calls into its app that an overlay host never makes (`DriverBridge` has
/// the shared ones).
impl dyn WindowApp + '_ {
    pub(in crate::window) fn covered_wake(&mut self) {
        self.driver(|rt, app| { rt.covered_wake(app); });
    }

    pub(in crate::window) fn hidden_wake(&mut self) -> bool {
        self.driver(|rt, app| rt.hidden_wake(app))
    }

    pub(in crate::window) fn build_for_show(&mut self) -> bool {
        self.driver(|rt, app| rt.build_for_show(app))
    }

    pub(in crate::window) fn content_height(&mut self) -> f32 {
        self.driver(|rt, app| rt.content_height(app))
    }

    pub(in crate::window) fn poll_hidden(&mut self) -> bool {
        self.driver(|rt, app| rt.poll_hidden(app))
    }

    pub(in crate::window) fn resting_wake(&mut self) -> Option<bool> {
        self.driver(|rt, app| rt.resting_wake(app))
    }

    pub(in crate::window) fn app_wake(&mut self) -> Option<bool> {
        self.driver(|rt, app| rt.app_wake(app))
    }

    pub(in crate::window) fn file_dialog_cancel(&mut self, file_dialog: &mut crate::file_dialog::Presenter) {
        self.driver(|rt, app| file_dialog.cancel_core(rt, app));
    }

    pub(in crate::window) fn share_cancel(&mut self) {
        self.driver(|rt, app| rt.cancel_shares(app));
    }

    pub(in crate::window) fn user_presence_cancel(&mut self) {
        self.driver(|rt, app| rt.cancel_user_presence(app));
    }

    pub(in crate::window) fn frame_capture_cancel(&mut self, error: crate::CaptureError) {
        self.driver(|rt, app| rt.cancel_frame_captures(app, error));
    }

}

#[cfg(test)]
pub(in crate::window) fn test_app<S: 'static>(
    rt: Runtime<S>,
    on_close: Option<fn(&mut S, &mut Tx)>,
    on_quit: Option<fn(&mut S, &mut Tx)>,
) -> Box<dyn WindowApp> {
    test_app_with_close_request(rt, None, on_close, on_quit)
}

#[cfg(test)]
pub(in crate::window) fn test_app_with_close_request<S: 'static>(
    rt: Runtime<S>,
    on_close_request: Option<fn(&mut S, &mut Tx) -> crate::CloseResponse>,
    on_close: Option<fn(&mut S, &mut Tx)>,
    on_quit: Option<fn(&mut S, &mut Tx)>,
) -> Box<dyn WindowApp> {
    test_app_with_requests(rt, on_close_request, None, on_close, on_quit)
}

#[cfg(test)]
pub(in crate::window) fn test_app_with_requests<S: 'static>(
    rt: Runtime<S>,
    on_close_request: Option<fn(&mut S, &mut Tx) -> crate::CloseResponse>,
    on_quit_request: Option<fn(&mut S, &mut Tx) -> crate::QuitResponse>,
    on_close: Option<fn(&mut S, &mut Tx)>,
    on_quit: Option<fn(&mut S, &mut Tx)>,
) -> Box<dyn WindowApp> {
    Box::new(TypedWindowApp {
        rt: HostRuntime::Owned(Box::new(rt)),
        shared: Arc::new(Shared::default()),
        shared_waker: Arc::new(|| {}),
        shared_defaults: None,
        comp: None,
        on_frame_drawn: None,
        on_close_request,
        on_quit_request: on_quit_request.map(crate::app::QuitRequestHook::Simple),
        on_open_failed: None,
        on_close,
        on_rest: None,
        on_memory_warning: None,
        on_active_trim: None,
        on_quit,
        on_quit_cleanup: None,
        keep_visible_during_quit_cleanup: false,
        on_reopen: None,
        on_power: None,
        on_clipboard_change: None,
        on_open_args: None,
        on_spotlight_open: None,
        on_share: None,
        on_services: Default::default(),
        on_window_event: None,
        on_geometry: None,
        on_placement: None,
        on_edr: None,
        turn_scope: None,
        turn_scope_key: None,
        keep_layout: None,
        kept_layout: None,
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        dev_state: None,
    })
}

/// The only per-state-type structure owned by a native window host.
pub(crate) struct TypedWindowApp<S: 'static> {
    pub(crate) rt: HostRuntime<S>,
    pub(crate) shared: Arc<Shared<S>>,
    pub(crate) shared_waker: Waker,
    pub(crate) shared_defaults: Option<SharedWindowDefaults>,
    pub(super) comp: Option<Box<dyn Compositor<S>>>,
    pub(super) on_frame_drawn: Option<OnFrameDrawn<S>>,
    pub(super) on_close_request: Option<fn(&mut S, &mut Tx) -> crate::CloseResponse>,
    pub(super) on_quit_request: Option<crate::app::QuitRequestHook<S>>,
    pub(super) on_open_failed: Option<fn(&mut S, &str, &mut Tx)>,
    pub(super) on_close: Option<fn(&mut S, &mut Tx)>,
    pub(super) on_rest: Option<fn(&mut S, &mut Tx) -> bool>,
    pub(super) on_memory_warning: Option<fn(&mut S, &mut Tx) -> bool>,
    pub(super) on_active_trim: Option<fn(&mut S, &mut Tx) -> bool>,
    pub(super) on_quit: Option<fn(&mut S, &mut Tx)>,
    pub(super) on_quit_cleanup: Option<crate::app::QuitCleanupHook<S>>,
    pub(super) keep_visible_during_quit_cleanup: bool,
    pub(super) on_reopen: Option<fn(&mut S, bool, &mut Tx) -> bool>,
    pub(super) on_power: Option<crate::power::OnPower<S>>,
    pub(super) on_clipboard_change: Option<crate::clipboard::watch::OnClipboardChange<S>>,
    pub(super) on_open_args: Option<crate::open_url::incoming::OnOpenArgs<S>>,
    pub(super) on_spotlight_open: Option<crate::spotlight::OnSpotlightOpen<S>>,
    pub(super) on_share: Option<crate::share::incoming::OnShare<S>>,
    pub(super) on_services: crate::app::service::ServiceHandlers<S>,
    pub(super) on_window_event: Option<crate::input::window_event::OnWindowEvent<S>>,
    pub(super) on_geometry: Option<crate::window::geometry::OnWindowGeometry<S>>,
    pub(super) on_placement: Option<crate::window::placement::OnPlacement<S>>,
    pub(super) on_edr: Option<crate::window::displays::edr::OnEdrHeadroom<S>>,
    pub(super) turn_scope: Option<TurnScope<S>>,
    pub(super) turn_scope_key: Option<std::rc::Rc<str>>,
    /// `App::layout_seed`'s keeper, and the seed it was last given (or the launch's own).
    pub(super) keep_layout: Option<Box<dyn FnMut(crate::LayoutSeed)>>,
    pub(super) kept_layout: Option<crate::LayoutSeed>,
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    pub(super) dev_state: Option<crate::app::DevState<S>>,
}

impl<S: 'static> TypedWindowApp<S> {
    #[cfg(all(test, target_os = "windows"))]
    pub(in crate::window) fn for_test(rt: Runtime<S>, on_frame_drawn: Option<OnFrameDrawn<S>>) -> Self {
        Self {
            rt: HostRuntime::Owned(Box::new(rt)),
            shared: Arc::new(Shared::default()),
            shared_waker: Arc::new(|| {}),
            shared_defaults: None,
            comp: None,
            on_frame_drawn,
            on_close_request: None,
            on_quit_request: None,
            on_open_failed: None,
            on_close: None,
            on_rest: None,
            on_memory_warning: None,
            on_active_trim: None,
            on_quit: None,
            on_quit_cleanup: None,
            keep_visible_during_quit_cleanup: false,
            on_reopen: None,
            on_power: None,
            on_clipboard_change: None,
            on_open_args: None,
            on_spotlight_open: None,
            on_share: None,
            on_services: Default::default(),
            on_window_event: None,
            on_geometry: None,
            on_placement: None,
            on_edr: None,
            turn_scope: None,
            turn_scope_key: None,
            keep_layout: None,
            kept_layout: None,
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            dev_state: None,
        }
    }

    #[cfg(all(test, target_os = "windows"))]
    pub(in crate::window) fn with_test_compositor(
        mut self,
        comp: impl crate::compose::Compositor<S>,
    ) -> Self {
        self.rt.core_mut().track_marks = true;
        self.comp = Some(Box::new(comp));
        self
    }

    #[cfg(test)]
    pub(crate) fn from_shared_spec(
        mut spec: crate::SharedWindowSpec<S>,
        shared_state: std::rc::Rc<crate::runtime::SharedState<S>>,
        waker: crate::runtime::Waker,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        shared.core.connect(waker.clone());
        let mut shared_rt = crate::runtime::shared_runtime_for_spec(
            &spec,
            shared_state,
            spec.size,
            crate::runtime::Env::default(),
            waker.clone(),
            None,
            false,
        );
        let comp = spec.take_compositor();
        shared_rt.core_mut().track_marks = comp.is_some();
        let turn_scope = shared_rt.take_turn_scope();
        Self {
            rt: HostRuntime::Shared(shared_rt),
            shared,
            shared_waker: waker,
            shared_defaults: None,
            comp,
            on_frame_drawn: None,
            on_close_request: spec.on_close_request,
            on_quit_request: None,
            on_open_failed: spec.on_open_failed,
            on_close: spec.on_close,
            on_rest: None,
            on_memory_warning: None,
            on_active_trim: spec.on_active_trim,
            on_quit: None,
            on_quit_cleanup: None,
            keep_visible_during_quit_cleanup: false,
            on_reopen: None,
            on_power: None,
            on_clipboard_change: None,
            on_open_args: None,
            on_spotlight_open: None,
            on_share: None,
            on_services: Default::default(),
            on_window_event: spec.on_window_event,
            on_geometry: None,
            on_placement: spec.placement.on_placement,
            on_edr: spec.on_edr_headroom,
            turn_scope,
            turn_scope_key: None,
            keep_layout: None,
            kept_layout: None,
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            dev_state: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn from_app(mut app: crate::App<S>, waker: crate::runtime::Waker) -> Self {
        let (on_close_request, on_quit_request, on_open_failed, on_close, on_rest, on_memory_warning, on_active_trim, on_reopen, on_power, on_clipboard_change, on_quit, on_quit_cleanup, keep_visible_during_quit_cleanup) = (
            app.on_close_request, app.on_quit_request, app.on_open_failed, app.on_close, app.on_rest, app.on_memory_warning, app.on_active_trim, app.on_reopen, app.on_power, app.on_clipboard_change, app.on_quit, app.on_quit_cleanup, app.keep_visible_during_quit_cleanup,
        );
        let on_open_args = app.on_open_args.take();
        let on_spotlight_open = app.on_spotlight_open.take();
        let on_share = app.on_share.take();
        let on_services = std::mem::take(&mut app.on_services);
        let on_window_event = app.on_window_event;
        let on_geometry = app.on_window_geometry;
        let on_placement = app.placement.on_placement;
        let on_edr = app.on_edr_headroom;
        let comp = app.compositor.take();
        let (layout_seed, keep_layout) = (app.layout_seed.take(), app.keep_layout.take());
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        let dev_state = app.dev_state.take();
        let shared_defaults = SharedWindowDefaults::from_app(&app);
        let shared_state = app.shared_state.take();
        let (spec, state, shared, runtime) = app.into_parts(None);
        let mut rt = crate::tooling::runtime_for_configured(&spec, state, spec.size, crate::runtime::Env::default(), waker.clone(), Some(runtime));
        rt.core_mut().set_window_key(Some("main"));
        rt.core_mut().set_trackpad_momentum(shared_defaults.trackpad_momentum.unwrap_or(crate::runtime::NATIVE_TRACKPAD_MOMENTUM));
        let mut rt = match shared_state {
            Some(ss) => HostRuntime::from_owned_with_shared(rt, ss, waker.clone(), shared_defaults.clone()),
            None => HostRuntime::Owned(rt),
        };
        let turn_scope = rt.take_turn_scope();
        Self {
            rt, shared, shared_waker: waker, shared_defaults: Some(shared_defaults), comp, on_frame_drawn: None, on_close_request, on_quit_request, on_open_failed, on_close, on_rest, on_memory_warning, on_active_trim, on_quit, on_quit_cleanup, keep_visible_during_quit_cleanup, on_reopen, on_power, on_clipboard_change, on_open_args, on_spotlight_open, on_share, on_services, on_window_event, on_geometry, on_placement, on_edr, turn_scope, turn_scope_key: None,
            keep_layout, kept_layout: layout_seed,
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            dev_state,
        }
    }

    /// Hands the first view's layout reads to `App::layout_seed`'s keeper when they aren't the
    /// ones it last had. Before the app's own close, quit and rest hooks, which save.
    fn keep_layout(&mut self) {
        let Some(keep) = self.keep_layout.as_mut() else { return };
        let Some(seed) = self.rt.core().first_layout_seed() else { return };
        if self.kept_layout.as_ref() == Some(seed) { return; }
        keep(seed.clone());
        self.kept_layout = Some(seed.clone());
    }
}

impl<S: 'static> WindowApp for TypedWindowApp<S> {
    fn rt(&self) -> &RuntimeCore { self.rt.core() }

    fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.core_mut() }

    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.rt.with_driver(f);
    }

    fn enter_turn(&mut self) -> bool {
        let Some(scope) = self.turn_scope else { return false };
        let key = self.rt.core().window_key_rc();
        self.turn_scope_key = key.clone();
        let key_ref = key.as_deref();
        if self.rt.core().panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.rt.core().panic_location_capture_enabled());
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.rt.with_state_mut(|state| scope.enter(state, key_ref));
            }));
            if let Err(payload) = res {
                let mut payload = Some(payload);
                self.rt.with_driver(&mut |core, driver| {
                    if let Some(payload) = payload.take() {
                        core.handle_caught_panic(driver, crate::PanicPhase::Update, payload);
                    }
                });
            }
        } else {
            self.rt.with_state_mut(|state| scope.enter(state, key_ref));
        }
        true
    }

    fn leave_turn(&mut self) {
        let key = self.turn_scope_key.take();
        if let Some(scope) = self.turn_scope {
            let key_ref = key.as_deref();
            if self.rt.core().panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.rt.core().panic_location_capture_enabled());
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.rt.with_state_mut(|state| scope.leave(state, key_ref));
                }));
                if let Err(payload) = res {
                    let mut payload = Some(payload);
                    self.rt.with_driver(&mut |core, driver| {
                        if let Some(payload) = payload.take() {
                            core.handle_caught_panic(driver, crate::PanicPhase::Update, payload);
                        }
                    });
                }
            } else {
                self.rt.with_state_mut(|state| scope.leave(state, key_ref));
            }
        }
    }

    fn run_on_close_request(&mut self) -> Option<crate::CloseResponse> {
        let f = self.on_close_request?;
        let mut response = crate::CloseResponse::Close;
        self.rt.update(|s, tx| {
            #[cfg(feature = "hot")]
            { response = crate::hot::patched_or_original!("on_close_request", f, s, tx); }
            #[cfg(not(feature = "hot"))]
            { response = f(s, tx); }
        });
        Some(response)
    }

    fn has_quit_request(&self) -> bool {
        self.on_quit_request.is_some()
    }

    fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        let hook = self.on_quit_request?;
        let mut response = crate::QuitResponse::Quit;
        self.rt.update(|s, tx| match hook {
            crate::app::QuitRequestHook::Simple(f) => {
                #[cfg(feature = "hot")]
                { response = crate::hot::patched_or_original!("on_quit_request", f, s, tx); }
                #[cfg(not(feature = "hot"))]
                { response = f(s, tx); }
            }
            crate::app::QuitRequestHook::WithReason(f) => {
                #[cfg(feature = "hot")]
                { response = crate::hot::patched_or_original!("on_quit_request_with_reason", f, s, reason, tx); }
                #[cfg(not(feature = "hot"))]
                { response = f(s, reason, tx); }
            }
        });
        Some(response)
    }

    fn run_on_open_failed(&mut self, reason: &str) {
        if let Some(f) = self.on_open_failed {
            #[cfg(feature = "hot")]
            self.rt.update(|s, tx| crate::hot::patched_or_original!("on_open_failed", f, s, reason, tx));
            #[cfg(not(feature = "hot"))]
            self.rt.update(|s, tx| f(s, reason, tx));
        }
    }

    fn run_on_close(&mut self) {
        self.keep_layout();
        if let Some(f) = self.on_close {
            #[cfg(feature = "hot")]
            self.rt.update(|s, tx| crate::hot::patched_or_original!("on_close", f, s, tx));
            #[cfg(not(feature = "hot"))]
            self.rt.update(f);
        }
    }

    fn run_on_quit(&mut self) -> bool {
        self.keep_layout();
        let Some(f) = self.on_quit else { return false };
        #[cfg(feature = "hot")]
        self.rt.update(|s, tx| crate::hot::patched_or_original!("on_quit", f, s, tx));
        #[cfg(not(feature = "hot"))]
        self.rt.update(f);
        true
    }

    fn quit_cleanup_timeout(&self) -> Option<std::time::Duration> {
        self.on_quit_cleanup.map(|h| h.timeout)
    }

    fn keep_visible_during_quit_cleanup(&self) -> bool {
        self.keep_visible_during_quit_cleanup
    }

    fn run_on_quit_cleanup(&mut self, cleanup: crate::QuitCleanup) -> bool {
        self.keep_layout();
        let Some(hook) = self.on_quit_cleanup else {
            return false;
        };
        let mut token = Some(cleanup);
        self.rt.update(|s, tx| {
            if let Some(cleanup) = token.take() {
                (hook.f)(s, cleanup, tx);
            }
        });
        true
    }

    fn run_on_rest(&mut self) -> bool {
        self.keep_layout();
        let Some(f) = self.on_rest else { return false };
        #[cfg(feature = "hot")]
        let stale = self.rt.update_if(|s, tx| crate::hot::patched_or_original!("on_rest", f, s, tx));
        #[cfg(not(feature = "hot"))]
        let stale = self.rt.update_if(f);
        stale
    }

    fn run_on_memory_warning(&mut self) -> bool {
        let Some(f) = self.on_memory_warning else { return false };
        #[cfg(feature = "hot")]
        let stale = self.rt.update_if(|s, tx| crate::hot::patched_or_original!("on_memory_warning", f, s, tx));
        #[cfg(not(feature = "hot"))]
        let stale = self.rt.update_if(f);
        stale
    }

    fn run_on_active_trim(&mut self) -> bool {
        let Some(f) = self.on_active_trim else { return false };
        #[cfg(feature = "hot")]
        let stale = self.rt.update_if(|s, tx| crate::hot::patched_or_original!("on_active_trim", f, s, tx));
        #[cfg(not(feature = "hot"))]
        let stale = self.rt.update_if(f);
        stale
    }

    fn queue_on_reopen(&mut self, has_visible_windows: bool) -> Option<Arc<AtomicBool>> {
        let f = self.on_reopen?;
        let handled = Arc::new(AtomicBool::new(false));
        let answer = handled.clone();
        self.shared.queue_update(Box::new(move |s, tx| {
            #[cfg(feature = "hot")]
            let took = crate::hot::patched_or_original!("on_reopen", f, s, has_visible_windows, tx);
            #[cfg(not(feature = "hot"))]
            let took = f(s, has_visible_windows, tx);
            answer.store(took, Ordering::Relaxed);
            true
        }));
        Some(handled)
    }

    fn has_power(&self) -> bool {
        self.on_power.is_some()
    }

    fn queue_on_power(&mut self, event: crate::PowerEvent) -> bool {
        let Some(f) = self.on_power else { return false };
        self.shared.queue_update(Box::new(move |s, tx| {
            #[cfg(feature = "hot")]
            crate::hot::patched_or_original!("on_power", f, s, event, tx);
            #[cfg(not(feature = "hot"))]
            f(s, event, tx);
            true
        }));
        true
    }

    fn has_clipboard_change(&self) -> bool { self.on_clipboard_change.is_some() }

    fn queue_on_clipboard_change(&mut self) -> bool {
        let Some(f) = self.on_clipboard_change else { return false };
        self.shared.queue_update(Box::new(move |s, tx| {
            #[cfg(feature = "hot")]
            crate::hot::patched_or_original!("on_clipboard_change", f, s, tx);
            #[cfg(not(feature = "hot"))]
            f(s, tx);
            true
        }));
        true
    }

    fn has_window_event(&self) -> bool { self.on_window_event.is_some() }

    fn run_on_window_event(&mut self, event: &crate::WindowEvent) -> crate::input::window_event::WindowEventOutcome {
        let Some(f) = self.on_window_event else {
            return crate::input::window_event::WindowEventOutcome::default();
        };
        let mut consumed = false;
        let mut live_only = false;
        let mut sync_host = false;
        let stale = self.rt.update_if(|s, tx| {
            #[cfg(feature = "hot")]
            let took = crate::hot::patched_or_original!("on_window_event", f, s, event, tx);
            #[cfg(not(feature = "hot"))]
            let took = f(s, event, tx);
            consumed = took;
            live_only = tx.live_only;
            sync_host = tx.cold().is_some() || tx.pointer_mode_set.is_some();
            took && !tx.live_only
        });
        crate::input::window_event::WindowEventOutcome {
            consumed,
            redraw: stale || (consumed && live_only),
            sync_host,
        }
    }

    fn watches_geometry(&self) -> bool { self.on_geometry.is_some() }

    fn run_on_geometry(&mut self, geometry: crate::WindowGeometry) {
        let Some(f) = self.on_geometry else { return };
        #[cfg(feature = "hot")]
        self.rt.update_if(|s, tx| crate::hot::patched_or_original!("on_window_geometry", f, s, geometry, tx));
        #[cfg(not(feature = "hot"))]
        self.rt.update_if(|s, tx| f(s, geometry, tx));
    }

    fn queue_on_geometry(&mut self, geometry: crate::WindowGeometry) {
        let Some(f) = self.on_geometry else { return };
        self.shared.queue_update(Box::new(move |s, tx| {
            #[cfg(feature = "hot")]
            return crate::hot::patched_or_original!("on_window_geometry", f, s, geometry, tx);
            #[cfg(not(feature = "hot"))]
            f(s, geometry, tx)
        }));
    }

    fn watches_placement(&self) -> bool { self.on_placement.is_some() }

    fn queue_on_placement(&mut self, placement: crate::WindowPlacement) {
        let Some(f) = self.on_placement else { return };
        self.shared.queue_update(Box::new(move |s, tx| {
            #[cfg(feature = "hot")]
            return crate::hot::patched_or_original!("on_placement", f, s, placement, tx);
            #[cfg(not(feature = "hot"))]
            f(s, placement, tx)
        }));
    }

    fn watches_edr(&self) -> bool { self.on_edr.is_some() }

    fn run_on_edr(&mut self, headroom: crate::EdrHeadroom) {
        let Some(f) = self.on_edr else { return };
        #[cfg(feature = "hot")]
        self.rt.update_if(|s, tx| crate::hot::patched_or_original!("on_edr_headroom", f, s, headroom, tx));
        #[cfg(not(feature = "hot"))]
        self.rt.update_if(|s, tx| f(s, headroom, tx));
    }

    fn drain_startup(&mut self, shortcuts: &crate::shortcuts::Guard, menus: &mut crate::native_menu::MenuGuard) {
        super::events::startup_updates(&self.shared, shortcuts, |f| {
            self.rt.update_if(f);
            menus.drain();
        });
        if let Some(hook) = self.on_open_args.as_ref() {
            let _receiving = shortcuts.receiving();
            for launch in self.shared.core.take_open_args() {
                self.rt.update(|s, tx| hook(s, launch, tx));
                menus.drain();
            }
        }
        if let Some(hook) = self.on_spotlight_open.as_ref() {
            let _receiving = shortcuts.receiving();
            for id in self.shared.core.take_spotlight_opens() {
                self.rt.update(|s, tx| hook(s, id, tx));
                menus.drain();
            }
        }
        if !self.on_services.is_empty() {
            let _receiving = shortcuts.receiving();
            for req in self.shared.core.take_services() {
                if self.on_services.has(&req.message) {
                    let on_services = &mut self.on_services;
                    self.rt.update(|s, tx| on_services.dispatch(&req.message, s, &req.input, tx));
                    menus.drain();
                }
            }
        }
        if let Some(hook) = self.on_share.as_ref() {
            let _receiving = shortcuts.receiving();
            for content in self.shared.core.take_shares() {
                self.rt.update(|s, tx| hook(s, content, tx));
                menus.drain();
            }
        }
        #[cfg(target_os = "windows")]
        self.rt.core_mut().set_has_native_menubar(menus.has_native_menubar());
    }

    fn drain_window(&mut self, shortcuts: &crate::shortcuts::Guard, menus: &mut crate::native_menu::MenuGuard) -> (WindowRequests, bool, bool) {
        shortcuts.drain();
        menus.drain();
        let (mut had_updates, mut updated) = (false, false);
        let _receiving = shortcuts.receiving();
        let requests = self.shared.drain_window_all(&mut self.rt, self.on_open_args.as_ref(), self.on_spotlight_open.as_ref(), Some(&mut self.on_services), self.on_share.as_ref(), |changed| {
            had_updates = true;
            updated |= changed;
            menus.drain();
        });
        #[cfg(target_os = "windows")]
        {
            let before = self.rt.core().needs_commit();
            self.rt.core_mut().set_has_native_menubar(menus.has_native_menubar());
            if !before && self.rt.core().needs_commit() {
                updated = true;
            }
        }
        if self.rt.sync_shared_revision() {
            updated = true;
        }
        (requests, had_updates, updated)
    }

    fn has_updates(&self) -> bool { self.shared.has_updates() || self.rt.is_shared_stale() }

    fn sync_shared_state(&mut self) -> bool { self.rt.sync_shared_revision() }

    fn has_pending_shared_windows(&self) -> bool {
        !self.rt.core().host.pending_shared_windows.is_empty() || self.shared.has_shared_windows()
    }

    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> {
        let from_handle = self.shared.take_shared_windows();
        let waker = self.shared_waker.clone();
        let specs = self.rt.take_pending_shared_windows(waker, self.shared_defaults.as_ref(), from_handle);
        if let Some(scope) = self.turn_scope {
            self.rt.set_shared_turn_scope(scope);
        }
        specs
    }

    fn close_shared(&mut self) {
        self.shared.close_host();
    }

    fn has_compositor(&self) -> bool { self.comp.is_some() }

    fn compositor_features(&self) -> wgpu::Features {
        self.comp.as_ref().map_or(wgpu::Features::empty(), |c| c.features())
    }

    fn compositor_animating(&self) -> bool {
        self.comp.as_ref().is_some_and(|c| c.animating()) || self.rt.core().frame.compositor_redraw_requested()
    }

    fn compositor_draws_own(&self) -> bool {
        self.comp.as_ref().is_some_and(|c| c.draws_own())
    }

    fn compositor_partial_frames(&self) -> bool {
        self.comp.as_ref().is_some_and(|c| c.partial_frames())
    }

    fn render_compositor(&mut self, args: CompositorFrame<'_>) -> bool {
        let Some(comp) = self.comp.as_deref_mut() else { return false };
        self.rt.with_runtime_mut(|rt| crate::frame::compositor::render(Some(comp), rt, args))
    }

    fn compositor_offscreen_pending(&self) -> bool {
        self.comp.as_ref().is_some_and(|c| c.offscreen_work_pending())
    }

    fn compositor_offscreen_wake(&mut self, gpu: Option<(&crate::render::Gpu, &mut crate::render::Renderer)>) -> Option<crate::compose::OffscreenUpdate> {
        let comp = self.comp.as_mut()?;
        self.rt.with_runtime_mut(|rt| comp.offscreen_wake(rt, gpu))
    }

    fn compositor_offscreen_wake_finished(&mut self) {
        if let Some(c) = self.comp.as_mut() {
            self.rt.with_runtime_mut(|rt| c.offscreen_wake_finished(rt));
        }
    }

    fn release_compositor_gpu(&mut self) {
        if let Some(c) = self.comp.as_mut() {
            c.release_gpu();
        }
    }

    fn inspect_frame(&mut self) {
        if let Some(hook) = self.on_frame_drawn.as_mut() {
            self.rt.with_runtime_mut(|rt| hook(rt));
        }
    }

    fn text_idle_owed(&self) -> bool { self.rt.text_idle_owed() }

    fn text_idle_turn(&mut self) -> bool { self.rt.text_idle_turn() }

    #[cfg(all(debug_assertions, not(target_os = "android")))]
    fn has_dev_state(&self) -> bool { self.dev_state.is_some() }

    #[cfg(all(debug_assertions, not(target_os = "android")))]
    fn save_dev_state(&self) -> Option<Vec<u8>> {
        self.dev_state.as_ref().map(|ds| self.rt.with_state_ref(|s| ds.save(s)))
    }
}
