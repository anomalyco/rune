//! Generic per-state-type [`TypedWindowApp<S>`] backing [`super::WindowApp`].

use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

use super::{CompositorFrame, WindowApp};
use crate::app::{Shared, TurnScope, WindowRequests};
use crate::compose::Compositor;
use crate::el::Tx;
use crate::frame::encoded::OnFrameDrawn;
use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults};
use crate::runtime::{AppDriver, RuntimeCore, Waker};
#[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
use crate::runtime::Runtime;
use crate::overlay::runtime_hooks::shell_presenters::{NativeMenuGuard, OnClipboardChange, OnShare};
use crate::window::shell_hooks::{OnOpenArgs, ShortcutsGuard};

/// The only per-state-type structure owned by a native window host.
#[doc(hidden)] pub struct TypedWindowApp<S: 'static> {
    #[doc(hidden)] pub rt: HostRuntime<S>,
    #[doc(hidden)] pub shared: Arc<Shared<S>>,
    #[doc(hidden)] pub shared_waker: Waker,
    #[doc(hidden)] pub shared_defaults: Option<SharedWindowDefaults>,
    #[doc(hidden)] pub comp: Option<Box<dyn Compositor<S>>>,
    #[doc(hidden)] pub on_frame_drawn: Option<OnFrameDrawn<S>>,
    #[doc(hidden)] pub on_close_request: Option<fn(&mut S, &mut Tx) -> crate::CloseResponse>,
    #[doc(hidden)] pub on_quit_request: Option<crate::app::QuitRequestHook<S>>,
    #[doc(hidden)] pub on_quit_key: Option<crate::app::QuitKeyHook<S>>,
    #[doc(hidden)] pub on_open_failed: Option<fn(&mut S, &str, &mut Tx)>,
    #[doc(hidden)] pub on_close: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_rest: Option<fn(&mut S, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_memory_warning: Option<fn(&mut S, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_active_trim: Option<fn(&mut S, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_quit: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_quit_cleanup: Option<crate::app::QuitCleanupHook<S>>,
    #[doc(hidden)] pub keep_visible_during_quit_cleanup: bool,
    #[doc(hidden)] pub on_reopen: Option<fn(&mut S, bool, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_power: Option<crate::app::OnPower<S>>,
    #[doc(hidden)] pub on_clipboard_change: Option<OnClipboardChange<S>>,
    #[doc(hidden)] pub on_active_space: Option<crate::app::OnActiveSpace<S>>,
    #[doc(hidden)] pub on_open_args: Option<OnOpenArgs<S>>,
    #[doc(hidden)] pub on_spotlight_open: Option<crate::app::OnSpotlightOpen<S>>,
    #[doc(hidden)] pub on_share: Option<OnShare<S>>,
    #[doc(hidden)] pub on_services: crate::app::service::ServiceHandlers<S>,
    #[doc(hidden)] pub on_window_event: Option<crate::input::window_event::OnWindowEvent<S>>,
    #[doc(hidden)] pub on_geometry: Option<crate::window::geometry::OnWindowGeometry<S>>,
    #[doc(hidden)] pub on_placement: Option<crate::window::placement::OnPlacement<S>>,
    #[doc(hidden)] pub on_edr: Option<crate::window::displays::edr::OnEdrHeadroom<S>>,
    #[doc(hidden)] pub turn_scope: Option<TurnScope<S>>,
    #[doc(hidden)] pub turn_scope_key: Option<std::rc::Rc<str>>,
    /// `App::layout_seed`'s keeper, and the seed it was last given (or the launch's own).
    #[doc(hidden)] pub keep_layout: Option<Box<dyn FnMut(crate::LayoutSeed)>>,
    #[doc(hidden)] pub kept_layout: Option<crate::LayoutSeed>,
    #[doc(hidden)] pub remote_notifications: Option<crate::app::remote_notification::RemoteNotificationHost<S>>,
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    #[doc(hidden)] pub dev_state: Option<crate::app::DevState<S>>,
}

impl<S: 'static> TypedWindowApp<S> {
    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    #[doc(hidden)] pub fn for_test(rt: Runtime<S>, on_frame_drawn: Option<OnFrameDrawn<S>>) -> Self {
        Self {
            rt: HostRuntime::Owned(Box::new(rt)),
            shared: Arc::new(Shared::default()),
            shared_waker: Arc::new(|| {}),
            shared_defaults: None,
            comp: None,
            on_frame_drawn,
            on_close_request: None,
            on_quit_request: None,
            on_quit_key: None,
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
            on_active_space: None,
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
            remote_notifications: None,
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            dev_state: None,
        }
    }

    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    #[doc(hidden)] pub fn with_test_compositor(
        mut self,
        comp: impl crate::compose::Compositor<S>,
    ) -> Self {
        self.rt.core_mut().track_marks = true;
        self.comp = Some(Box::new(comp));
        self
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn from_shared_spec(
        mut spec: crate::SharedWindowSpec<S>,
        shared_state: std::rc::Rc<crate::runtime::SharedState<S>>,
        waker: crate::runtime::Waker,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        shared.core.connect(waker.clone());
        let mut shared_rt = crate::app::shared_runtime::shared_runtime_for_spec(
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
            on_quit_key: None,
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
            on_active_space: None,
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
            remote_notifications: None,
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            dev_state: None,
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn from_app(mut app: crate::App<S>, waker: crate::runtime::Waker) -> Self {
        let (on_close_request, on_quit_request, on_open_failed, on_close, on_rest, on_memory_warning, on_active_trim, on_reopen, on_power, on_clipboard_change, on_quit, on_quit_cleanup, keep_visible_during_quit_cleanup) = (
            app.on_close_request, app.on_quit_request, app.on_open_failed, app.on_close, app.on_rest, app.on_memory_warning, app.on_active_trim, app.on_reopen, app.on_power, app.on_clipboard_change, app.on_quit, app.on_quit_cleanup, app.keep_visible_during_quit_cleanup,
        );
        let on_quit_key = app.on_quit_key;
        let on_active_space = app.on_active_space;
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
        let window_key = app.primary_window_key().to_owned();
        let shared_defaults = SharedWindowDefaults::from_app(&app);
        let shared_state = app.shared_state.take();
        let (spec, state, shared, runtime) = app.into_parts(None);
        let mut rt = crate::app::runtime_for_configured(&spec, state, spec.size, crate::runtime::Env::default(), waker.clone(), Some(runtime));
        rt.core_mut().set_window_key(Some(&window_key));
        shared.menus.sync_app_menu_title(rt.core_mut());
        rt.core_mut().set_trackpad_momentum(shared_defaults.trackpad_momentum.unwrap_or(crate::runtime::NATIVE_TRACKPAD_MOMENTUM));
        rt.core_mut().set_host_trackpad_momentum(cfg!(target_os = "macos"));
        let mut rt = match shared_state {
            Some(ss) => HostRuntime::from_owned_with_shared(rt, ss, waker.clone(), shared_defaults.clone()),
            None => HostRuntime::Owned(rt),
        };
        let turn_scope = rt.take_turn_scope();
        Self {
            rt, shared, shared_waker: waker, shared_defaults: Some(shared_defaults), comp, on_frame_drawn: None, on_close_request, on_quit_request, on_quit_key, on_open_failed, on_close, on_rest, on_memory_warning, on_active_trim, on_quit, on_quit_cleanup, keep_visible_during_quit_cleanup, on_reopen, on_power, on_clipboard_change, on_active_space, on_open_args, on_spotlight_open, on_share, on_services, on_window_event, on_geometry, on_placement, on_edr, turn_scope, turn_scope_key: None,
            keep_layout, kept_layout: layout_seed,
            remote_notifications: None,
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            dev_state,
        }
    }

    /// Hands the first view's layout reads to `App::layout_seed`'s keeper when they aren't the
    /// ones it last had. Before the app's own close, quit and rest hooks, which save.
    #[inline]
    fn keep_layout(&mut self) {
        super::keep_layout_core(self.rt.core(), self.keep_layout.as_mut(), &mut self.kept_layout);
    }

    #[inline(never)]
    fn run_turn_scope(&mut self, scope: TurnScope<S>, key: Option<&str>, enter: bool) {
        let invoke = |state: &mut S| {
            if enter {
                scope.enter(state, key);
            } else {
                scope.leave(state, key);
            }
        };
        if self.rt.core().panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(
                self.rt.core().panic_location_capture_enabled(),
            );
            let mut payload = crate::runtime::shared_state::catch_unwind_erased(&mut || {
                self.rt.with_state_mut(invoke);
            });
            if payload.is_some() {
                self.rt.with_driver(&mut |core, driver| {
                    crate::runtime::shared_state::report_caught_update_panic(core, driver, &mut payload);
                });
            }
        } else {
            self.rt.with_state_mut(invoke);
        }
    }

    #[cold]
    #[inline(never)]
    fn take_pending_shared_windows_cold(&mut self) -> Vec<crate::AnyWindowSpec> {
        let from_handle = self.shared.take_shared_windows();
        let waker = self.shared_waker.clone();
        let specs = self.rt.take_pending_shared_windows(waker, self.shared_defaults.as_ref(), from_handle);
        if let Some(scope) = self.turn_scope {
            self.rt.set_shared_turn_scope(scope);
        }
        specs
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
        self.run_turn_scope(scope, key.as_deref(), true);
        true
    }

    fn leave_turn(&mut self) {
        let key = self.turn_scope_key.take();
        if let Some(scope) = self.turn_scope {
            self.run_turn_scope(scope, key.as_deref(), false);
        }
    }

    fn run_on_close_request(&mut self) -> Option<crate::CloseResponse> {
        let f = self.on_close_request?;
        let mut response = crate::CloseResponse::Close;
        self.rt.update(|s, tx| {
            #[cfg(feature = "hot")]
            { response = crate::app::tooling_hooks::patched_or_original!("on_close_request", f, s, tx); }
            #[cfg(not(feature = "hot"))]
            { response = f(s, tx); }
        });
        Some(response)
    }

    fn has_quit_request(&self) -> bool {
        self.on_quit_request.is_some()
    }

    fn has_quit_key(&self) -> bool {
        self.on_quit_key.is_some()
    }

    fn run_on_quit_key(&mut self, event: crate::QuitKeyEvent) -> Option<crate::QuitKeyResponse> {
        let hook = self.on_quit_key?;
        let mut response = crate::QuitKeyResponse::PassThrough;
        self.rt.update(|s, tx| {
            response = hook(s, event, tx);
        });
        Some(response)
    }

    fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        let hook = self.on_quit_request?;
        let mut response = crate::QuitResponse::Quit;
        self.rt.update(|s, tx| match hook {
            crate::app::QuitRequestHook::Simple(f) => {
                #[cfg(feature = "hot")]
                { response = crate::app::tooling_hooks::patched_or_original!("on_quit_request", f, s, tx); }
                #[cfg(not(feature = "hot"))]
                { response = f(s, tx); }
            }
            crate::app::QuitRequestHook::WithReason(f) => {
                #[cfg(feature = "hot")]
                { response = crate::app::tooling_hooks::patched_or_original!("on_quit_request_with_reason", f, s, reason, tx); }
                #[cfg(not(feature = "hot"))]
                { response = f(s, reason, tx); }
            }
        });
        Some(response)
    }

    fn run_on_open_failed(&mut self, reason: &str) {
        if let Some(f) = self.on_open_failed {
            #[cfg(feature = "hot")]
            self.rt.update(|s, tx| crate::app::tooling_hooks::patched_or_original!("on_open_failed", f, s, reason, tx));
            #[cfg(not(feature = "hot"))]
            self.rt.update(|s, tx| f(s, reason, tx));
        }
    }

    fn run_on_close(&mut self) {
        self.keep_layout();
        if let Some(f) = self.on_close {
            #[cfg(feature = "hot")]
            self.rt.update(|s, tx| crate::app::tooling_hooks::patched_or_original!("on_close", f, s, tx));
            #[cfg(not(feature = "hot"))]
            self.rt.update(f);
        }
    }

    fn run_on_quit(&mut self) -> bool {
        self.keep_layout();
        let Some(f) = self.on_quit else { return false };
        #[cfg(feature = "hot")]
        self.rt.update(|s, tx| crate::app::tooling_hooks::patched_or_original!("on_quit", f, s, tx));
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
        let stale = self.rt.update_if(|s, tx| crate::app::tooling_hooks::patched_or_original!("on_rest", f, s, tx));
        #[cfg(not(feature = "hot"))]
        let stale = self.rt.update_if(f);
        stale
    }

    fn run_on_memory_warning(&mut self) -> bool {
        let Some(f) = self.on_memory_warning else { return false };
        #[cfg(feature = "hot")]
        let stale = self.rt.update_if(|s, tx| crate::app::tooling_hooks::patched_or_original!("on_memory_warning", f, s, tx));
        #[cfg(not(feature = "hot"))]
        let stale = self.rt.update_if(f);
        stale
    }

    fn run_on_active_trim(&mut self) -> bool {
        let Some(f) = self.on_active_trim else { return false };
        #[cfg(feature = "hot")]
        let stale = self.rt.update_if(|s, tx| crate::app::tooling_hooks::patched_or_original!("on_active_trim", f, s, tx));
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
            let took = crate::app::tooling_hooks::patched_or_original!("on_reopen", f, s, has_visible_windows, tx);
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

    fn queue_on_power(&mut self, event: crate::app::shell_hooks::PowerEvent) -> bool {
        let Some(f) = self.on_power else { return false };
        self.shared.queue_update(Box::new(move |s, tx| {
            #[cfg(feature = "hot")]
            crate::app::tooling_hooks::patched_or_original!("on_power", f, s, event, tx);
            #[cfg(not(feature = "hot"))]
            f(s, event, tx);
            true
        }));
        true
    }

    fn has_active_space(&self) -> bool { self.on_active_space.is_some() }

    fn queue_on_active_space(&mut self) -> bool {
        let Some(f) = self.on_active_space else { return false };
        self.shared.queue_update(Box::new(move |s, tx| {
            #[cfg(feature = "hot")]
            crate::app::tooling_hooks::patched_or_original!("on_active_space", f, s, tx);
            #[cfg(not(feature = "hot"))]
            f(s, tx);
            true
        }));
        true
    }

    fn has_clipboard_change(&self) -> bool { self.on_clipboard_change.is_some() }

    fn queue_on_clipboard_change(&mut self) -> bool {
        let Some(f) = self.on_clipboard_change else { return false };
        self.shared.queue_update(Box::new(move |s, tx| {
            #[cfg(feature = "hot")]
            crate::app::tooling_hooks::patched_or_original!("on_clipboard_change", f, s, tx);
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
            let took = crate::app::tooling_hooks::patched_or_original!("on_window_event", f, s, event, tx);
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
        self.rt.update_if(|s, tx| crate::app::tooling_hooks::patched_or_original!("on_window_geometry", f, s, geometry, tx));
        #[cfg(not(feature = "hot"))]
        self.rt.update_if(|s, tx| f(s, geometry, tx));
    }

    fn queue_on_geometry(&mut self, geometry: crate::WindowGeometry) {
        let Some(f) = self.on_geometry else { return };
        self.shared.queue_update(Box::new(move |s, tx| {
            #[cfg(feature = "hot")]
            return crate::app::tooling_hooks::patched_or_original!("on_window_geometry", f, s, geometry, tx);
            #[cfg(not(feature = "hot"))]
            f(s, geometry, tx)
        }));
    }

    fn watches_placement(&self) -> bool { self.on_placement.is_some() }

    fn queue_on_placement(&mut self, placement: crate::WindowPlacement) {
        let Some(f) = self.on_placement else { return };
        self.shared.queue_update(Box::new(move |s, tx| {
            #[cfg(feature = "hot")]
            return crate::app::tooling_hooks::patched_or_original!("on_placement", f, s, placement, tx);
            #[cfg(not(feature = "hot"))]
            f(s, placement, tx)
        }));
    }

    fn watches_edr(&self) -> bool { self.on_edr.is_some() }

    fn run_on_edr(&mut self, headroom: crate::EdrHeadroom) {
        let Some(f) = self.on_edr else { return };
        #[cfg(feature = "hot")]
        self.rt.update_if(|s, tx| crate::app::tooling_hooks::patched_or_original!("on_edr_headroom", f, s, headroom, tx));
        #[cfg(not(feature = "hot"))]
        self.rt.update_if(|s, tx| f(s, headroom, tx));
    }

    fn drain_startup(&mut self, shortcuts: &ShortcutsGuard, menus: &mut dyn NativeMenuGuard) {
        crate::window::host::events::startup_updates(&self.shared, shortcuts, |f| {
            self.rt.update_if(f);
            menus.drain();
        });
        if let Some(hook) = self.on_open_args.as_ref() {
            let items = self.shared.core.take_open_args();
            super::drain_startup_queue(shortcuts, menus, items, &mut |launch| {
                self.rt.update(|s, tx| hook(s, launch, tx));
                true
            });
        }
        if let Some(hook) = self.on_spotlight_open.as_ref() {
            let items = self.shared.core.take_spotlight_opens();
            super::drain_startup_queue(shortcuts, menus, items, &mut |id| {
                self.rt.update(|s, tx| hook(s, id, tx));
                true
            });
        }
        if !self.on_services.is_empty() {
            let items = self.shared.core.take_services();
            let on_services = &mut self.on_services;
            let rt = &mut self.rt;
            super::drain_startup_queue(shortcuts, menus, items, &mut |req| {
                if on_services.has(&req.message) {
                    rt.update(|s, tx| on_services.dispatch(&req.message, s, &req.input, tx));
                    true
                } else {
                    false
                }
            });
        }
        if let Some(hook) = self.on_share.as_ref() {
            let items = self.shared.core.take_shares();
            super::drain_startup_queue(shortcuts, menus, items, &mut |content| {
                self.rt.update(|s, tx| hook(s, content, tx));
                true
            });
        }
        if let Some(rn) = self.remote_notifications.as_ref() && rn.has_pending() {
            let _receiving = shortcuts.receiving();
            let _ran = rn.drain_host(&mut self.rt, || menus.drain());
        }
        super::sync_native_menubar_startup(self.rt.core_mut(), menus);
    }

    fn drain_window(&mut self, shortcuts: &ShortcutsGuard, menus: &mut dyn NativeMenuGuard) -> (WindowRequests, bool, bool) {
        shortcuts.drain();
        menus.drain();
        let (mut had_updates, mut updated) = (false, false);
        let _receiving = shortcuts.receiving();
        let requests = self.shared.drain_window_all(&mut self.rt, self.on_open_args.as_ref(), self.on_spotlight_open.as_ref(), Some(&mut self.on_services), self.on_share.as_ref(), |changed| {
            had_updates = true;
            updated |= changed;
            menus.drain();
        });
        if let Some(rn) = self.remote_notifications.as_ref() && rn.has_pending() && rn.drain_host(&mut self.rt, || menus.drain()) {
            had_updates = true;
            updated = true;
        }
        if super::sync_native_menubar_after_drain(self.rt.core_mut(), menus) {
            updated = true;
        }
        if self.rt.sync_shared_revision() {
            updated = true;
        }
        (requests, had_updates, updated)
    }

    fn has_updates(&self) -> bool {
        self.shared.has_updates()
            || self.rt.is_shared_stale()
            || self.remote_notifications.as_ref().is_some_and(crate::app::remote_notification::RemoteNotificationHost::has_pending)
    }

    fn sync_shared_state(&mut self) -> bool { self.rt.sync_shared_revision() }

    fn has_pending_shared_windows(&self) -> bool {
        !self.rt.core().host.pending_shared_windows.is_empty() || self.shared.has_shared_windows()
    }

    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> {
        if !self.has_pending_shared_windows() {
            return Vec::new();
        }
        self.take_pending_shared_windows_cold()
    }

    fn close_shared(&mut self) {
        if let Some(rn) = self.remote_notifications.as_mut() {
            rn.shutdown();
        }
        self.shared.close_host();
    }

    fn has_compositor(&self) -> bool { self.comp.is_some() }

    fn compositor_supports_cpu(&self) -> bool {
        self.comp.as_ref().is_some_and(|c| c.supports_cpu())
    }

    fn compositor_features(&self) -> rune_gpu::Features {
        self.comp.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features())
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
        let Some(hooks) = comp.__rune_compositor_hooks().downcast_ref::<crate::compose::CompositorHooks<S>>() else {
            return false;
        };
        (hooks.render)(comp, &mut self.rt, args)
    }

    fn render_cpu_compositor(
        &mut self,
        args: crate::frame::compositor::CpuCompositorArgs<'_>,
    ) -> crate::frame::compositor::CpuCompositorOutcome {
        let Some(comp) = self.comp.as_deref_mut() else {
            return crate::frame::compositor::CpuCompositorOutcome {
                painted: Err(crate::render::cpu_boot::NeedsGpu::Effect),
                animating: false,
            };
        };
        let Some(hooks) = comp.__rune_compositor_hooks().downcast_ref::<crate::compose::CompositorHooks<S>>() else {
            return crate::frame::compositor::CpuCompositorOutcome {
                painted: Err(crate::render::cpu_boot::NeedsGpu::Effect),
                animating: false,
            };
        };
        (hooks.render_cpu)(comp, &mut self.rt, args)
    }

    fn compositor_offscreen_pending(&self) -> bool {
        self.comp.as_ref().is_some_and(|c| c.offscreen_work_pending())
    }

    fn compositor_offscreen_wake(&mut self, gpu: Option<(&crate::render::Gpu, &mut crate::render::Renderer)>) -> Option<crate::compose::OffscreenUpdate> {
        let comp = self.comp.as_deref_mut()?;
        let hooks = comp.__rune_compositor_hooks().downcast_ref::<crate::compose::CompositorHooks<S>>()?;
        (hooks.offscreen_wake)(comp, &mut self.rt, gpu)
    }

    fn compositor_offscreen_wake_finished(&mut self) {
        if let Some(comp) = self.comp.as_deref_mut()
            && let Some(hooks) = comp.__rune_compositor_hooks().downcast_ref::<crate::compose::CompositorHooks<S>>()
        {
            (hooks.offscreen_wake_finished)(comp, &mut self.rt);
        }
    }

    fn release_compositor_gpu(&mut self) {
        if let Some(c) = self.comp.as_mut() {
            c.release_gpu();
        }
    }

    fn trim_compositor_caches(&mut self, trim: crate::compose::CacheTrim) -> bool {
        self.comp.as_mut().is_some_and(|c| c.trim_caches(trim))
    }

    fn has_frame_drawn_hook(&self) -> bool { self.on_frame_drawn.is_some() }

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
