//! The event loop's view of a host, whatever its state type.

use std::sync::OnceLock;

use winit::event::{StartCause, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use super::Host;
use crate::time::Instant;
#[cfg(target_os = "linux")]
use crate::window::DriverBridge;
use crate::window::file_drop::DROP_SAMPLE;
use crate::window::surface::Win;
use crate::window::{AnyHost, WakeEvent};

/// Lazy `OnceLock` dispatch table for `AnyHost`'s cross-window in-app drag vtable methods so
/// binaries that never construct a [`crate::DragPayload`] dead-strip `Host::host_app_drag_*` and
/// OS z-order hit-testing (`NSWindow windowNumberAtPoint` / `WindowFromPoint`) from `AnyHost`.
#[allow(clippy::type_complexity)]
struct AppDragHostHooks {
    app_drag_screen: fn(&Host, winit::dpi::PhysicalPosition<f64>) -> Option<crate::window::app_drag::AppDragScreenPoint>,
    app_drag_last_screen: fn(&Host) -> Option<crate::window::app_drag::AppDragScreenPoint>,
    app_drag_target_candidate: fn(&Host, usize, i32, i32) -> Option<crate::window::app_drag::DragTargetCandidate>,
    deliver_cross_window_app_drag: fn(&mut Host, i32, i32, bool) -> bool,
    clear_cross_window_app_drag_hover: fn(&mut Host),
    track_covered_app_drag_move: fn(&mut Host, winit::dpi::PhysicalPosition<f64>),
    handoff_app_drag_to_os: fn(&mut Host, winit::dpi::PhysicalPosition<f64>) -> bool,
    note_app_drag_in_app: fn(&mut Host),
    finish_covered_app_drag_release: fn(&mut Host, bool, Option<(i32, i32)>) -> bool,
    wake_if_app_drag_pending: fn(&mut Host),
}

static APP_DRAG_HOST_HOOK: OnceLock<AppDragHostHooks> = OnceLock::new();

#[inline]
#[doc(hidden)] pub fn register_app_drag_host_hooks() {
    if APP_DRAG_HOST_HOOK.get().is_some() {
        return;
    }
    register_app_drag_host_hooks_cold();
}

#[cold]
#[inline(never)]
fn register_app_drag_host_hooks_cold() {
    APP_DRAG_HOST_HOOK
        .set(AppDragHostHooks {
            app_drag_screen: Host::host_app_drag_screen,
            app_drag_last_screen: Host::host_app_drag_last_screen,
            app_drag_target_candidate: Host::host_app_drag_target_candidate,
            deliver_cross_window_app_drag: |h, sx, sy, release| {
                h.in_turn(|h| h.host_deliver_cross_window_app_drag(sx, sy, release))
            },
            clear_cross_window_app_drag_hover: Host::host_clear_cross_window_app_drag_hover,
            track_covered_app_drag_move: Host::host_track_covered_app_drag_move,
            handoff_app_drag_to_os: |h, pos| h.in_turn(|h| h.host_handoff_app_drag_to_os(pos)),
            note_app_drag_in_app: Host::host_note_app_drag_in_app,
            finish_covered_app_drag_release: Host::host_finish_covered_app_drag_release,
            wake_if_app_drag_pending: Host::host_wake_if_app_drag_pending,
        })
        .ok();
}

#[inline(always)]
fn app_drag_host_hooks() -> Option<&'static AppDragHostHooks> {
    if let Some(h) = APP_DRAG_HOST_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::app_drag_used() {
        register_app_drag_host_hooks_cold();
        return APP_DRAG_HOST_HOOK.get();
    }
    None
}

mod turn;

#[doc(hidden)] pub use turn::Turn;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use turn::{queued_input_needs_redraw, quit_hook_core, wayland_stalled_input_deadline};
use turn::{dxgi_present_deadline, look_deadline, wayland_activation_deadline, wayland_drop_deadline};

impl AnyHost for Host {
    fn owns(&self, id: WindowId) -> bool {
        self.win.as_ref().is_some_and(|w| w.window.id() == id)
    }
    #[cfg(target_os = "windows")]
    fn is_in_win32_size_move(&self) -> bool {
        self.win.as_ref().is_some_and(|w| crate::platform::win32::in_size_move(&w.window))
    }
    fn has_live_wayland_layer(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        return self.wayland
            && !self.gpu_loss_failed()
            && self.win.as_ref().is_some_and(|w| {
                w.native.wayland_backdrop.as_ref().is_some_and(|b| b.needs_wake_on_read())
                    || w.native.wayland_present.as_ref().is_some_and(|p| p.needs_wake_on_read())
                    || w.native.activator.needs_wake_on_read()
            });
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        false
    }
    fn has_pending_platform_events(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        return self.wayland
            && !self.gpu_loss_failed()
            && self.win.as_ref().is_some_and(|w| {
                w.native.wayland_backdrop.as_ref().is_some_and(|b| b.has_pending_events())
                    || w.native.wayland_present.as_ref().is_some_and(|p| p.has_pending_events())
                    || w.native.activator.has_pending_events()
            });
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        false
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn reconcile_wayland_flash(&mut self, el: &ActiveEventLoop, mode: crate::platform::wayland::flash::FlashReconcile) -> bool { self.in_turn(|h| h.reconcile_wayland_flash_in_turn(el, mode)) }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn primary_selection_lost(&mut self) {
        #[cfg(target_os = "linux")]
        self.app.rt_mut().primary_selection_lost();
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn primary_text_wanted(&mut self, source: u64) -> bool {
        #[cfg(target_os = "linux")]
        if self.app.rt_mut().primary_text_wanted(source) {
            self.in_turn(|h| {
                h.app.driver(|rt, app| rt.serve_primary(app));
                h.clipboard.flush_core(h.app.rt_mut());
            });
            return true;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = source;
        false
    }
    fn finished(&self) -> bool { self.life.finished() }
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    fn has_dev_state(&self) -> bool { self.app.has_dev_state() }
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    fn save_dev_state(&mut self) -> Option<Vec<u8>> { self.in_turn(|h| h.app.save_dev_state()) }
    fn as_inspect_host(&mut self) -> Option<&mut Host> { Some(self) }
    fn as_inspect_host_ref(&self) -> Option<&Host> { Some(self) }
    fn has_pending_overlays(&self) -> bool {
        crate::overlay::runtime_hooks::has_pending_overlays(&self.shared)
    }
    fn take_pending_overlays(&mut self) -> Vec<Box<dyn crate::overlay::PendingOverlay>> {
        crate::overlay::runtime_hooks::take_pending_overlays(&self.shared, &self.overlay_defaults)
    }
    fn has_pending_shared_windows(&self) -> bool { self.app.has_pending_shared_windows() }
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> { self.app.take_pending_shared_windows() }
    fn has_pending_window_txs(&self) -> bool { !self.app.rt().host.pending_window_txs.is_empty() }
    fn take_pending_window_txs(&mut self) -> Vec<crate::el::WindowTxRequest> {
        std::mem::take(&mut self.app.rt_mut().host.pending_window_txs)
    }
    fn apply_window_tx(&mut self, event_loop: &ActiveEventLoop, f: Box<dyn FnOnce(&mut crate::Tx)>) {
        self.in_turn(|h| h.apply_window_tx_in_turn(event_loop, f));
    }
    fn has_pending_focus_window(&self) -> bool { self.app.rt().host.pending_focus_window.is_some() }
    fn take_pending_focus_window(&mut self) -> Option<(std::num::NonZeroU64, String)> {
        self.app.rt_mut().host.pending_focus_window.take()
    }
    fn focus(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if self.retired_app_owner || !self.started || self.life.finished() || self.shown_win().is_none() { return false; }
        Host::focus(self, event_loop);
        true
    }
    fn has_shown(&self) -> bool { self.shown }
    fn take_startup_error(&mut self) -> Option<String> { self.startup_error.take() }
    fn keeps_loop(&self) -> bool { self.keeps_loop }
    fn closing_ends_app(&mut self) { self.ends_app = true; }
    fn close_after_quit_consent(&mut self, event_loop: &ActiveEventLoop) {
        self.in_turn(|h| h.close(event_loop));
    }
    fn is_retired_owner(&self) -> bool { self.retired_app_owner }
    fn reap_if_orphaned_owner(&mut self) -> bool {
        if self.retired_app_owner && !self.life.finished() && !self.app.has_live_shared_peers() {
            self.finish_host();
            true
        } else {
            false
        }
    }
    fn key(&self) -> Option<&str> {
        (!self.retired_app_owner).then(|| self.native_handle.key())
    }
    fn reopen_candidate(&self) -> crate::platform::reopen::Candidate {
        let shown = self.shown_win();
        let minimized = shown.is_some_and(Win::is_minimized_native);
        crate::platform::reopen::Candidate {
            reopenable: !self.life.finished() && !self.retired_app_owner && !self.macos_window.nonactivating_panel && !self.no_activate(),
            visible: shown.is_some() && !minimized,
            minimized,
            hidden_at: self.life.hidden_at(),
            main: self.keeps_loop,
        }
    }
    #[cfg(target_os = "macos")]
    fn is_on_active_space(&self) -> bool {
        self.shown_win().is_some_and(|w| crate::platform::reopen::is_on_active_space(&w.window))
    }

    fn wake_deadline(&self) -> Option<Instant> {
        if self.gpu_loss_failed() { return None; }
        // The next display tick consumes due timers too. Leaving an overdue timer
        // armed while its redraw waits for that tick would spin the event loop. Without a
        // running link, a timer due sooner than a frame waits a frame (`timer_deadline`).
        let now = crate::time::now();
        let win = self.win.as_ref();
        // A paced window (display link or swap-chain slot wait) wakes on its own cadence.
        let paced = win.is_some_and(|w| w.paced() || w.waits_for_slot());
        let runtime = self.poll_deadline().filter(|_| !paced);
        // A due timer whose frame is still on its way takes the frame's bound instead
        // (`TimerFrame`), so the loop sleeps rather than waking at once for a frame that can't
        // come.
        let shown = self.shown_win();
        let runtime = shown.map_or(runtime, |w| w.timer_frame.wait(runtime, now));
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let handover = win.and_then(|w| w.handover_deadline(now));
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        let handover = None;
        #[cfg(target_os = "windows")]
        let covered_draw = win.and_then(|w| w.covered_draw.deadline());
        #[cfg(not(target_os = "windows"))]
        let covered_draw = None;
        #[cfg(target_os = "windows")]
        let resize_sync = win.and_then(|w| w.native.resize_sync.deadline());
        #[cfg(not(target_os = "windows"))]
        let resize_sync = None;
        #[cfg(all(target_os = "windows", feature = "media"))]
        let video_opaque = win.and_then(|w| w.native.video_layers.opaque_deadline());
        #[cfg(not(all(target_os = "windows", feature = "media")))]
        let video_opaque = None;
        #[cfg(target_os = "windows")]
        let under_opaque = win.and_then(|w| w.native.under_alpha.opaque_deadline());
        #[cfg(not(target_os = "windows"))]
        let under_opaque = None;
        #[cfg(target_os = "macos")]
        let unphased_scroll_due = win.and_then(|w| w.native.pacing.as_ref()).and_then(|p| p.unphased_scroll_hold_deadline(now));
        #[cfg(target_os = "macos")]
        let gesturing = self.app.rt().wheel_gesture_active() || unphased_scroll_due.is_some() || win.is_some_and(|w| w.native.momentum_pace.has_pending());
        #[cfg(not(target_os = "macos"))]
        let (unphased_scroll_due, gesturing): (Option<Instant>, bool) = (None, false);
        let settled_idle = self.idle && !gesturing && !self.has_trace_frames();
        runtime.into_iter()
            .chain(unphased_scroll_due.filter(|_| !paced))
            .chain(handover)
            .chain(covered_draw)
            .chain(resize_sync)
            .chain(video_opaque)
            .chain(under_opaque)
            .chain(win.and_then(|w| w.first_frame.deadline().map(|(retry, _)| retry)))
            .chain(win.and_then(|w| w.first_frame.ready_deadline()))
            .chain(win.and_then(Win::cloak_deadline))
            .chain(self.frame_cap_deadline(now))
            .chain(win.and_then(|w| w.backoff.deadline()))
            .chain(win.filter(|_| shown.is_none()).and_then(|w| w.hidden_pace.deadline()))
            .chain(look_deadline(win, self.life))
            .chain(self.files.pointer.as_ref().filter(|_| shown.is_some()).map(|_| now + DROP_SAMPLE))
            .chain(shown.and_then(|w| w.cursor.reassert_at(now)))
            .chain(self.rest.wake_deadline(paced, settled_idle, now))
            .chain(self.minimized_gpu.deadline())
            .chain(self.hidden_surface.deadline())
            .chain(self.retire.deadline())
            .chain(self.hidden_drawable_drain_deadline())
            .chain(self.frame_hold.deadline())
            .chain(wayland_drop_deadline(win))
            .chain(wayland_activation_deadline(win))
            .chain(self.wayland_stalled_input_deadline())
            .chain(dxgi_present_deadline(win, self.frame_presented.has_pending() || self.after_presented.has_pending_drawable()))
            .chain(win.and_then(|w| w.a11y.as_ref().and_then(crate::a11y_host::Adapter::sync_deadline)))
            .chain(self.window_script_next_at())
            .min()
    }

    fn turn_ends(&mut self, event_loop: &ActiveEventLoop, now: Instant) { self.in_turn(|h| h.turn_ends_in_turn(event_loop, now)) }

    // What reaches the app's state runs in its turn scope (`App::turn_scope`).
    fn terminate(&mut self) { self.in_turn(Self::terminate_in_turn) }
    fn has_quit_request(&self) -> bool { !self.life.finished() && self.app.has_quit_request() }
    fn quit_request_hook(&mut self, event_loop: &ActiveEventLoop, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        self.in_turn(|h| h.quit_request_in_turn(event_loop, reason))
    }
    fn has_quit_key(&self) -> bool { !self.life.finished() && self.app.has_quit_key() }
    fn quit_key_hook(&mut self, event_loop: &ActiveEventLoop, event: crate::QuitKeyEvent) -> Option<crate::QuitKeyResponse> {
        self.in_turn(|h| h.quit_key_in_turn(event_loop, event))
    }
    fn quit_hook(&mut self) { self.in_turn(Self::quit_hook_in_turn) }
    fn quit_cleanup_timeout(&self) -> Option<std::time::Duration> { self.app.quit_cleanup_timeout() }
    fn keep_visible_during_quit_cleanup(&self) -> bool { self.app.keep_visible_during_quit_cleanup() }
    fn quit_cleanup_hook(&mut self, event_loop: &ActiveEventLoop, cleanup: crate::QuitCleanup) { self.in_turn(|h| h.quit_cleanup_hook_in_turn(event_loop, cleanup)) }
    fn vanish(&mut self) {
        self.idle_inhibit.release(); self.release_shortcuts_inhibit();
        if let Some(w) = self.shown_win() {
            self.native_handle.capture_vanish_snapshot(|| {
                crate::window::handle::frame::VanishSnapshot {
                    placement: crate::window::placement::sample_window_placement(w),
                    #[cfg(target_os = "macos")]
                    restorable_state: crate::platform::macos::restorable_state::capture(&w.window),
                }
            });
            w.hide();
        }
    }
    fn release_window_hook(&mut self) { self.notify_window_released(); }
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    fn release_wayland_surface(&mut self) {
        // Drop only `Win` (a11y, Wayland native helpers, `wgpu::Surface`, and `Arc<Window>`) in
        // protocol order while leaving `self.gpu` and `self.app` untouched for fast exit.
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland {
            self.idle_inhibit.release(); self.release_shortcuts_inhibit();
            self.flush_wayland_external_links(None);
            self.frame_reports.clear_input();
            self.notify_window_released();
            #[cfg(all(target_os = "linux", feature = "dbus"))]
            {
                self.menus.detach_window();
                self.app.rt_mut().set_has_native_menubar(false);
            }
            self.win = None;
        }
    }
    fn cancel_menus(&mut self) { self.in_turn(Self::cancel_menus_in_turn) }
    fn poll_file_dialog(&mut self) {
        self.in_turn(|h| {
            if h.file_dialog.answer_core(h.app.rt_mut()) && let Some(w) = h.shown_win() {
                w.request_redraw();
            }
        });
    }
    fn has_active_file_dialog(&self) -> bool { self.file_dialog.is_active(self.app.rt()) }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn stop_pacing(&mut self) {
        if let Some(w) = &mut self.win { w.stop_pacing(); }
    }
    fn reopen_hook(&mut self, event_loop: &ActiveEventLoop, has_visible_windows: bool) -> bool {
        self.in_turn(|h| h.reopen_hook_in_turn(event_loop, has_visible_windows))
    }
    fn has_power_hook(&self) -> bool { !self.life.finished() && self.app.has_power() }
    fn power_hook(&mut self, event_loop: &ActiveEventLoop, event: crate::app::shell_hooks::PowerEvent) { self.in_turn(|h| h.run_app_hook_in_turn(event_loop, |a| a.queue_on_power(event))) }
    fn has_clipboard_change_hook(&self) -> bool { !self.life.finished() && self.app.has_clipboard_change() }
    fn clipboard_change_hook(&mut self, event_loop: &ActiveEventLoop) { self.in_turn(|h| h.run_app_hook_in_turn(event_loop, |a| a.queue_on_clipboard_change())) }
    fn wants_display_watch(&self) -> bool {
        #[cfg(target_os = "macos")]
        { !self.life.finished() && !self.retired_app_owner && self.app.watches_placement() }
        #[cfg(not(target_os = "macos"))]
        { false }
    }
    fn wants_active_space_watch(&self) -> bool { !self.life.finished() && self.app.has_active_space() }
    fn active_space_changed(&mut self, event_loop: &ActiveEventLoop) { self.in_turn(|h| h.run_app_hook_in_turn(event_loop, |a| a.queue_on_active_space())) }
    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) { self.in_turn(|h| h.memory_warning_in_turn(event_loop)) }
    fn wants_network_watch(&self) -> bool { !self.life.finished() && self.app.rt().wants_network_watch() }
    fn network_status_changed(&mut self, event_loop: &ActiveEventLoop, status: crate::NetworkStatus, watch_gen: u64) { self.in_turn(|h| h.network_status_changed_in_turn(event_loop, status, watch_gen)) }
    fn wants_input_source_watch(&self) -> bool { !self.life.finished() && self.app.rt().wants_input_source_watch() }
    fn input_source_changed(&mut self, event_loop: &ActiveEventLoop, source: &crate::InputSource, watch_gen: u64) { self.in_turn(|h| h.input_source_changed_in_turn(event_loop, source, watch_gen)) }
    fn wants_clock_watch(&self) -> bool { !self.life.finished() && self.app.rt().wants_clock_watch() }
    fn invalidate_dormant_clock_memos(&mut self) { if !self.life.finished() { self.app.rt_mut().invalidate_dormant_clock_memos(); } }
    fn clock_change(&mut self, event_loop: &ActiveEventLoop, kind: crate::ClockChangeKind) { self.in_turn(|h| h.clock_change_in_turn(event_loop, kind)) }
    fn apply_pending(&mut self, event_loop: &ActiveEventLoop) { self.in_turn(|h| h.apply_pending_in_turn(event_loop)) }
    fn reopen(&mut self, event_loop: &ActiveEventLoop) { self.in_turn(|h| h.reopen_in_turn(event_loop)) }
    fn apply_app_color_scheme(&mut self) { self.sync_app_color_scheme(); }
    #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    fn apply_app_icon(&mut self) {
        if let Some(w) = &self.win { crate::platform::app_icon::apply_to_window(&w.window); }
    }
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    fn on_material_policy_changed(&mut self) { self.in_turn(Self::on_material_policy_changed_in_turn) }
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) { self.in_turn(|h| h.new_events_in_turn(event_loop, cause)) }
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) -> bool { self.in_turn(|h| h.about_to_wait_in_turn(event_loop)) }
    fn resumed(&mut self, event_loop: &ActiveEventLoop) { self.in_turn(|h| h.resumed_in_turn(event_loop)) }
    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: WakeEvent) { self.in_turn(|h| h.user_event_in_turn(event_loop, event)) }
    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) { self.in_turn(|h| h.window_event_in_turn(event_loop, id, event)) }
    #[cfg(target_os = "macos")]
    fn work_interval_budget(&self) -> Option<std::time::Duration> {
        if self.life.finished() || !self.life.shown() || !self.life.uncovered() {
            return None;
        }
        let w = self.win.as_ref()?;
        if w.minimized() {
            return None;
        }
        let now = crate::time::now();
        let period = w
            .native
            .pacing
            .as_ref()
            .map(|p| p.effective_period_at(now))
            .or_else(|| crate::frame::work_interval::period_from_hz(w.cached_display_hz()));
        Some(crate::frame::work_interval::frame_budget(period, None, now))
    }
    fn pointer_motion(&mut self, dx: f64, dy: f64) {
        if self.retired_app_owner || !self.app.rt().wants_raw_pointer_motion() { return; }
        #[cfg(target_os = "macos")]
        if let Some(budget) = self.work_interval_budget() {
            crate::frame::work_interval::begin_turn(budget);
        }
        self.in_turn(|h| h.pointer_motion_in_turn(dx, dy));
    }
    fn app_drag_screen(&self, pos: winit::dpi::PhysicalPosition<f64>) -> Option<crate::window::app_drag::AppDragScreenPoint> {
        app_drag_host_hooks().and_then(|h| (h.app_drag_screen)(self, pos))
    }
    fn app_drag_last_screen(&self) -> Option<crate::window::app_drag::AppDragScreenPoint> {
        app_drag_host_hooks().and_then(|h| (h.app_drag_last_screen)(self))
    }
    fn app_drag_target_candidate(&self, slot: usize, sx: i32, sy: i32) -> Option<crate::window::app_drag::DragTargetCandidate> {
        app_drag_host_hooks().and_then(|h| (h.app_drag_target_candidate)(self, slot, sx, sy))
    }
    fn deliver_cross_window_app_drag(&mut self, sx: i32, sy: i32, release: bool) -> bool {
        app_drag_host_hooks().is_some_and(|h| (h.deliver_cross_window_app_drag)(self, sx, sy, release))
    }
    fn clear_cross_window_app_drag_hover(&mut self) {
        if let Some(h) = app_drag_host_hooks() { (h.clear_cross_window_app_drag_hover)(self); }
    }
    fn track_covered_app_drag_move(&mut self, pos: winit::dpi::PhysicalPosition<f64>) {
        if let Some(h) = app_drag_host_hooks() { (h.track_covered_app_drag_move)(self, pos); }
    }
    fn handoff_app_drag_to_os(&mut self, pos: winit::dpi::PhysicalPosition<f64>) -> bool {
        app_drag_host_hooks().is_some_and(|h| (h.handoff_app_drag_to_os)(self, pos))
    }
    fn note_app_drag_in_app(&mut self) {
        if let Some(h) = app_drag_host_hooks() { (h.note_app_drag_in_app)(self); }
    }
    fn finish_covered_app_drag_release(&mut self, outside: bool, screen: Option<(i32, i32)>) -> bool {
        app_drag_host_hooks().is_some_and(|h| (h.finish_covered_app_drag_release)(self, outside, screen))
    }
    fn wake_if_app_drag_pending(&mut self) {
        if let Some(h) = app_drag_host_hooks() { (h.wake_if_app_drag_pending)(self); }
    }
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    fn parked_gpu_info(&self) -> Option<crate::window::ParkedGpuInfo> {
        self.parked_gpu.as_ref().map(|(gpu, _)| crate::window::ParkedGpuInfo {
            gpu_id: std::sync::Arc::as_ptr(gpu) as usize,
            strong_count: std::sync::Arc::strong_count(gpu),
            invalid: gpu.is_lost()
                || self.gpu_loss_failed()
                || crate::gpu::selector::is_policy_epoch_stale(
                    self.parked_gpu_policy_epoch,
                    gpu.policy_epoch(),
                    crate::gpu::selector::policy_epoch(),
                ),
        })
    }
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    fn drop_parked_gpu(&mut self) {
        self.parked_gpu_policy_epoch = 0;
        if let Some((gpu, renderer)) = self.parked_gpu.take() {
            drop(renderer);
            if !gpu.is_lost() && std::sync::Arc::strong_count(&gpu) > 1 {
                self.retire.retire_now(&gpu, crate::time::now());
            } else {
                self.retire.clear();
            }
        }
    }
}
