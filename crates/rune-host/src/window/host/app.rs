//! Non-generic boundary between [`super::Host`] and the typed `Runtime<S>`, `Shared<S>`,
//! `Compositor<S>`, native menus and lifecycle hooks.

use std::sync::{Arc, atomic::AtomicBool};

#[cfg(any(test, feature = "test-hooks"))]
use crate::app::Shared;
use crate::app::WindowRequests;
#[cfg(any(test, feature = "test-hooks"))]
use crate::el::Tx;
#[cfg(any(test, feature = "test-hooks"))]
use crate::app::shared_runtime::HostRuntime;
#[cfg(any(test, feature = "test-hooks"))]
use crate::runtime::Runtime;
use crate::overlay::runtime_hooks::shell_presenters::NativeMenuGuard;
use crate::runtime::{AppDriver, RuntimeCore};
use crate::window::DriverBridge;
use crate::window::shell_hooks::ShortcutsGuard;

mod peer;
mod typed;

#[doc(hidden)] pub use typed::TypedWindowApp;

/// Hands the first view's layout reads to `App::layout_seed`'s keeper when they changed since
/// the last saved seed. Outlined once so `TypedWindowApp<S>` does not duplicate it per `S`.
#[inline(never)]
#[doc(hidden)] pub fn keep_layout_core(
    core: &RuntimeCore,
    keep: Option<&mut Box<dyn FnMut(crate::LayoutSeed)>>,
    kept: &mut Option<crate::LayoutSeed>,
) {
    let Some(keep) = keep else { return };
    let Some(seed) = core.first_layout_seed() else { return };
    if kept.as_ref() == Some(seed) {
        return;
    }
    keep(seed.clone());
    *kept = Some(seed.clone());
}

/// Drains one startup event queue under `shortcuts.receiving()`, draining native menus after each
/// dispatched item. Monomorphized once per queue payload type instead of per app state `S`.
#[inline(never)]
#[doc(hidden)] pub fn drain_startup_queue<T>(
    shortcuts: &ShortcutsGuard,
    menus: &mut dyn NativeMenuGuard,
    items: Vec<T>,
    dispatch: &mut dyn FnMut(T) -> bool,
) {
    if items.is_empty() {
        return;
    }
    let _receiving = shortcuts.receiving();
    for item in items {
        if dispatch(item) {
            menus.drain();
        }
    }
}

#[inline(never)]
#[doc(hidden)] pub fn sync_native_menubar_startup(
    core: &mut RuntimeCore,
    menus: &mut dyn NativeMenuGuard,
) {
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    core.set_has_native_menubar(menus.has_native_menubar());
    menus.sync_app_menu_title(core);
}

#[inline(never)]
#[doc(hidden)] pub fn sync_native_menubar_after_drain(
    core: &mut RuntimeCore,
    menus: &mut dyn NativeMenuGuard,
) -> bool {
    #[allow(unused_mut)]
    let mut dirtied = menus.sync_app_menu_title(core);
    #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
    {
        let before = core.needs_commit();
        core.set_has_native_menubar(menus.has_native_menubar());
        dirtied |= !before && core.needs_commit();
    }
    dirtied
}

/// Non-generic arguments passed to [`WindowApp::render_compositor`], which constructs
/// [`crate::compose::Frame<'_, S>`] in place through [`crate::frame::compositor::render`].
#[doc(hidden)] pub type CompositorFrame<'a> = crate::frame::compositor::CompositorArgs<'a>;

/// Runs the runtime and app half of [`crate::window::RestEffect::TrimUnused`]: trims Rune's own
/// unused caches first, then invokes the window's opt-in `on_active_trim` callback (if any) and
/// returns whether the view became stale and needs a redraw. When the callback returns `false`,
/// flushes pending `Tx::wake_after` / keyed wakes so they do not stall on a loop-only window.
#[doc(hidden)] pub fn trim_unused_app(app: &mut dyn WindowApp) -> bool {
    trim_unused_app_with_drop(app).0
}

pub(super) fn trim_unused_app_with_drop(app: &mut dyn WindowApp) -> (bool, bool) {
    let dirty_before = app.rt().needs_commit();
    app.rt_mut().trim_unused();
    let rt_dirty = !dirty_before && app.rt().needs_commit();
    let stale = app.run_on_active_trim() || rt_dirty;
    let comp_dropped = app.trim_compositor_caches(crate::compose::CacheTrim::Active);
    if !stale {
        app.rt_mut().schedule_pending_wakes();
    }
    (stale, comp_dropped)
}

/// Runs the runtime and app half of [`crate::window::RestEffect::GiveBackUnused`] (`all == false`)
/// or [`crate::window::RestEffect::GiveBackAll`] (`all == true`).
///
/// For visible idle rest (`!all`), invokes `on_rest` **before** `RuntimeCore::rest()` so any
/// `Pixels` / tile handles dropped by the app's `on_rest` hook immediately observe
/// `strong_count == 0` inside `ImageAtlas::rest_with_moves()` and release their `4 MiB` GPU shelf
/// pages on the exact same rest turn. For unseen rest (`all == true`), drops unseen images and
/// trims the runtime first, runs `on_rest`, and sweeps any remaining atlas pages if `on_rest`
/// dropped handles. Returns whether a still-visible window (`!all`) became stale and needs a redraw.
#[doc(hidden)] pub fn give_back_app(app: &mut dyn WindowApp, all: bool, launcher: bool) -> bool {
    give_back_app_with_drop(app, all, launcher).0
}

pub(super) fn give_back_app_with_drop(
    app: &mut dyn WindowApp,
    all: bool,
    launcher: bool,
) -> (bool, bool) {
    let trim = crate::compose::CacheTrim::Rest { all };
    if !all {
        let stale = app.run_on_rest();
        let comp_dropped = app.trim_compositor_caches(trim);
        let dirty_before = app.rt().needs_commit();
        app.rt_mut().rest();
        let rt_dirty = !dirty_before && app.rt().needs_commit();
        return (stale || rt_dirty, comp_dropped);
    }
    let unseen_budgeted = !launcher && rune_image::gpu_budget_active();
    if !launcher {
        if unseen_budgeted {
            app.rt_mut().rest_unseen();
        } else {
            app.rt_mut().drop_images();
            app.rt_mut().rest();
        }
    } else {
        app.rt_mut().rest();
    }
    let _ = app.run_on_rest();
    let comp_dropped = app.trim_compositor_caches(trim);
    app.rt_mut().sweep_images_after_on_rest(unseen_budgeted);
    (false, comp_dropped)
}

/// Runs the runtime and app half of a desktop OS memory-pressure warning: for visible windows
/// (`!all`), invokes `on_rest` followed by `on_memory_warning` **before** trimming the runtime so
/// handles dropped by either hook reclaim atlas pages on the same turn; for unseen windows
/// (`all == true`), drops unseen images and trims first, runs both hooks, and sweeps any remaining
/// atlas pages. Returns whether a still-visible window (`!all`) became stale and needs a redraw.
#[doc(hidden)] pub fn memory_warning_app(app: &mut dyn WindowApp, all: bool, launcher: bool) -> bool {
    memory_warning_app_with_drop(app, all, launcher).0
}

pub(super) fn memory_warning_app_with_drop(
    app: &mut dyn WindowApp,
    all: bool,
    launcher: bool,
) -> (bool, bool) {
    let critical =
        crate::platform::memory_pressure::current_level() == crate::platform::memory_pressure::MemoryPressure::Critical;
    let trim = crate::compose::CacheTrim::MemoryWarning { all };
    if !all {
        let rest_stale = app.run_on_rest();
        let warn_stale = app.run_on_memory_warning();
        let comp_dropped = app.trim_compositor_caches(trim);
        let dirty_before = app.rt().needs_commit();
        if rune_image::gpu_budget_active() {
            app.rt_mut().on_memory_pressure(critical, false);
        }
        app.rt_mut().rest();
        let rt_dirty = !dirty_before && app.rt().needs_commit();
        return (rest_stale || warn_stale || rt_dirty, comp_dropped);
    }
    let unseen_budgeted = !launcher && rune_image::gpu_budget_active();
    if rune_image::gpu_budget_active() {
        app.rt_mut().on_memory_pressure(critical, !launcher);
        if !launcher {
            app.rt_mut().rest_unseen();
        } else {
            app.rt_mut().rest();
        }
    } else {
        if !launcher {
            app.rt_mut().drop_images();
        }
        app.rt_mut().rest();
    }
    let _ = app.run_on_rest();
    let _ = app.run_on_memory_warning();
    let comp_dropped = app.trim_compositor_caches(trim);
    app.rt_mut().sweep_images_after_on_rest(unseen_budgeted);
    (false, comp_dropped)
}

/// Everything the non-generic window host needs of its typed app state `S`.
#[doc(hidden)] pub trait WindowApp {
    fn rt(&self) -> &RuntimeCore;
    fn rt_mut(&mut self) -> &mut RuntimeCore;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));

    fn enter_turn(&mut self) -> bool;
    fn leave_turn(&mut self);
    fn run_on_close_request(&mut self) -> Option<crate::CloseResponse>;
    fn has_quit_request(&self) -> bool;
    fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse>;
    fn has_quit_key(&self) -> bool { false }
    fn run_on_quit_key(&mut self, _event: crate::QuitKeyEvent) -> Option<crate::QuitKeyResponse> { None }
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
    fn queue_on_power(&mut self, event: crate::app::shell_hooks::PowerEvent) -> bool;
    fn has_clipboard_change(&self) -> bool;
    fn queue_on_clipboard_change(&mut self) -> bool;
    fn has_active_space(&self) -> bool;
    fn queue_on_active_space(&mut self) -> bool;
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
    fn drain_startup(&mut self, shortcuts: &ShortcutsGuard, menus: &mut dyn NativeMenuGuard);
    fn drain_window(&mut self, shortcuts: &ShortcutsGuard, menus: &mut dyn NativeMenuGuard) -> (WindowRequests, bool, bool);
    /// Runs a [`Tx::in_window`](crate::Tx::in_window) callback against this window's runtime.
    fn run_window_tx(&mut self, f: Box<dyn FnOnce(&mut crate::Tx)>) -> bool;
    fn has_updates(&self) -> bool;
    /// Syncs this window's dirty flag against any shared-state mutation from a peer window.
    fn sync_shared_state(&mut self) -> bool;
    fn has_pending_shared_windows(&self) -> bool;
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec>;
    /// Whether this primary host's app still has live keep-alive shared peer windows.
    fn has_live_shared_peers(&self) -> bool { false }
    /// Records that this window's native menu bar now takes menu picks.
    fn set_menu_focus(&self, _focused: bool) {}
    /// Clears menu focus if this peer still owns the focused menu target.
    fn clear_menu_focus(&self) {}
    fn close_shared(&mut self);
    fn has_compositor(&self) -> bool;
    fn compositor_supports_cpu(&self) -> bool;
    fn compositor_features(&self) -> rune_gpu::Features;
    fn compositor_animating(&self) -> bool;
    fn compositor_draws_own(&self) -> bool;
    /// `Compositor::partial_frames`.
    fn compositor_partial_frames(&self) -> bool;
    fn render_compositor(&mut self, args: CompositorFrame<'_>) -> bool;
    fn render_cpu_compositor(&mut self, args: crate::frame::compositor::CpuCompositorArgs<'_>) -> crate::frame::compositor::CpuCompositorOutcome;
    fn compositor_offscreen_pending(&self) -> bool;
    fn compositor_offscreen_wake(&mut self, gpu: Option<(&crate::render::Gpu, &mut crate::render::Renderer)>) -> Option<crate::compose::OffscreenUpdate>;
    fn compositor_offscreen_wake_finished(&mut self);
    fn release_compositor_gpu(&mut self);
    fn trim_compositor_caches(&mut self, trim: crate::compose::CacheTrim) -> bool;
    fn has_frame_drawn_hook(&self) -> bool;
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
    #[doc(hidden)] pub fn covered_wake(&mut self) {
        self.driver(|rt, app| {
            let screen_reader = crate::a11y_host::system_screen_reader_active();
            rt.set_system_screen_reader(screen_reader);
            #[cfg(all(feature = "accessibility", target_os = "windows"))]
            rt.set_a11y_expand_static_text_runs(screen_reader);
            rt.covered_wake(app);
        });
    }

    #[doc(hidden)] pub fn hidden_wake(&mut self) -> bool {
        self.driver(|rt, app| rt.hidden_wake(app))
    }

    #[doc(hidden)] pub fn build_for_show(&mut self) -> bool {
        self.driver(|rt, app| rt.build_for_show(app))
    }

    #[doc(hidden)] pub fn content_height(&mut self) -> f32 {
        self.driver(|rt, app| rt.content_height(app))
    }

    #[doc(hidden)] pub fn poll_hidden(&mut self) -> bool {
        self.driver(|rt, app| rt.poll_hidden(app))
    }

    #[doc(hidden)] pub fn resting_wake(&mut self) -> Option<bool> {
        self.driver(|rt, app| rt.resting_wake(app))
    }

    #[doc(hidden)] pub fn app_wake(&mut self) -> Option<bool> {
        self.driver(|rt, app| rt.app_wake(app))
    }

    #[doc(hidden)] pub fn share_cancel(&mut self) {
        self.driver(|rt, app| rt.cancel_shares(app));
    }

    #[doc(hidden)] pub fn auth_session_cancel(&mut self) {
        self.driver(|rt, app| rt.cancel_auth_sessions(app));
    }

    #[doc(hidden)] pub fn user_presence_cancel(&mut self) {
        self.driver(|rt, app| rt.cancel_user_presence(app));
    }

    #[doc(hidden)] pub fn payment_cancel(&mut self) {
        self.driver(|rt, app| rt.cancel_payments(app));
    }

    #[doc(hidden)] pub fn cancel_registered_sheets(&mut self) {
        if crate::runtime::hooks::share_registered() { self.share_cancel(); }
        if crate::runtime::hooks::auth_session_registered() { self.auth_session_cancel(); }
        if crate::runtime::hooks::user_presence_registered() { self.user_presence_cancel(); }
        if crate::runtime::hooks::payment_registered() { self.payment_cancel(); }
    }

    #[doc(hidden)] pub fn frame_capture_cancel(&mut self, error: crate::CaptureError) {
        self.driver(|rt, app| rt.cancel_frame_captures(app, error));
    }

}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn test_app<S: 'static>(
    rt: Runtime<S>,
    on_close: Option<fn(&mut S, &mut Tx)>,
    on_quit: Option<fn(&mut S, &mut Tx)>,
) -> Box<dyn WindowApp> {
    test_app_with_close_request(rt, None, on_close, on_quit)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn test_app_with_close_request<S: 'static>(
    rt: Runtime<S>,
    on_close_request: Option<fn(&mut S, &mut Tx) -> crate::CloseResponse>,
    on_close: Option<fn(&mut S, &mut Tx)>,
    on_quit: Option<fn(&mut S, &mut Tx)>,
) -> Box<dyn WindowApp> {
    test_app_with_requests(rt, on_close_request, None, on_close, on_quit)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn test_app_with_requests<S: 'static>(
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
        on_quit_key: None,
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
    })
}
