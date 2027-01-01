//! Per-turn `Host` callbacks, redraw/polling helpers, and frame-presentation draining.

use std::sync::atomic::Ordering;
use std::time::Duration;

use winit::event::{StartCause, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use crate::time::Instant;
use crate::window::DriverBridge;
use crate::window::WakeEvent;
use crate::window::host::{Host, WindowApp};
use crate::window::state::{Cover, Life, RestEvent, Reveal};
use crate::window::surface::pacing::TIMER_FRAME_STALL;
use crate::window::surface::{BackoffEvent, Redraw, RedrawEffect, RedrawEvent, Win, timer_deadline_core};
#[cfg(target_os = "windows")]
use crate::window::win32::covered_draw::CoveredDrawEvent;

/// Whether a host's turn is inside its app's turn scope now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Turn {
    Between,
    Within,
}

impl Host {
    /// Windows: reconciles `El::system_material` native vs fallback state after a system effects
    /// policy notification (Transparency effects, Energy/Battery Saver, High Contrast, RDP, or
    /// `CompositionCapabilities`).
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    #[doc(hidden)] pub fn on_material_policy_changed_in_turn(&mut self) {
        let contrast = crate::platform::preferences::contrast();
        let mut effects = crate::window::shell_hooks::system_material_windows_current_policy();
        effects.high_contrast |= contrast.is_some();
        {
            let rt = self.app.rt_mut();
            rt.set_system_contrast(contrast);
            rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_with(contrast.is_some()));
            rt.set_system_text_scale(crate::platform::text_scale::current());
            rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
        }
        if let Some(l) = self.win.as_mut() {
            let native = &mut l.native;
            let redraw = native.materials.on_policy_changed(effects, native.mode.handover_mut());
            let now_native = native.materials.native();
            self.app.rt_mut().paint.set_windows_acrylic_materials(now_native);
            if redraw || self.app.rt().stale() {
                l.timer_frame.no_longer_quiet();
                l.loop_frame.touched();
                l.request_redraw();
            }
        }
    }

    /// Raw relative mouse motion while pointer lock is active and this window has focus.
    #[doc(hidden)] pub fn pointer_motion_in_turn(&mut self, dx: f64, dy: f64) {
        if self.poll_gpu_loss() { return; }
        let Some(w) = self.shown_win() else { return };
        if !self.app.rt().wants_raw_pointer_motion() || !w.window.has_focus() {
            return;
        }
        let [mx, my] = crate::window::pointer_lock::scale_motion(
            dx,
            dy,
            w.window.scale_factor(),
            crate::window::pointer_lock::MotionPlatform::for_host(self.wayland),
        );
        if !mx.is_finite() || !my.is_finite() || (mx == 0.0 && my == 0.0) {
            return;
        }
        let _input = crate::input::time::arrived_now();
        self.note_input_now();
        self.app.rt_mut().pointer_motion(mx, my);
        self.reset_frame_hold();
        if let Some(w) = self.win.as_mut() {
            w.timer_frame.no_longer_quiet();
            w.loop_frame.touched();
            w.request_redraw();
        }
    }

    /// The loop's turn ends: the frame the window wants next is asked for, and on Windows a
    /// window whose paint the system keeps putting off behind another's paints now (`Redraw`).
    #[doc(hidden)] pub fn turn_ends_in_turn(&mut self, event_loop: &ActiveEventLoop, now: Instant) {
        if self.poll_gpu_loss() { return; }
        self.paint_wayland_recovery_if_due(event_loop, now);
        let Some(w) = &self.win else { return };
        let paints = cfg!(target_os = "windows") && self.life.uncovered() && !w.minimized();
        let (next, effect) = w.advance_redraw(RedrawEvent::TurnEnds { now, paints });
        w.redraw.set(next);
        match effect {
            RedrawEffect::None => {}
            RedrawEffect::Request => w.window.request_redraw(),
            RedrawEffect::PaintNow => {
                #[cfg(target_os = "windows")]
                crate::platform::win32::drop_paint(&w.window);
                self.paint(event_loop);
                self.a11y_turn();
            }
        }
        // Guard: never let the event loop rest with user input still queued for a drawable
        // window when neither a redraw nor an active display link is already on its way.
        if let Some(w) = self.shown_win()
            && queued_input_needs_redraw(
                self.app.rt().has_input_waiting(),
                self.life.uncovered() && !w.minimized() && !w.backing_off(now) && !w.waits_for_slot(),
                w.paced(),
                w.redraw.get(),
            )
        {
            self.request_queued_input_redraw();
        }
        #[cfg(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        ))]
        self.sync_poll_pace(now);
        // Guard: if a staged Windows resize outlived `WM_EXITSIZEMOVE` (for example a dropped
        // compositor tick), ensure a redraw is queued so `gate_compositor_pace` flushes it.
        #[cfg(target_os = "windows")]
        if let Some(w) = self.shown_win()
            && w.has_pending_surface_resize()
            && !crate::platform::win32::in_size_move(&w.window)
            && self.life.uncovered()
            && !w.minimized()
            && !w.backing_off(now)
            && !w.waits_for_slot()
            && matches!(w.redraw.get(), Redraw::Idle | Redraw::Satisfied)
        {
            w.request_redraw();
        }
        #[cfg(target_os = "windows")]
        self.sync_modal_tick();
    }

    /// Windows/Linux: whether the window is shown, uncovered, not minimized and not waiting on a
    /// swap-chain slot, so poll-driven frames pace to the display's refresh grid.
    #[cfg(any(
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    ))]
    fn poll_pace_active(&self) -> bool {
        self.shown_win().is_some_and(|w| self.life.uncovered() && !w.minimized() && !w.waits_for_slot())
    }

    /// Windows/Linux: syncs the window's poll pacer with the runtime's current poll wake before
    /// the loop sleeps.
    #[cfg(any(
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    ))]
    fn sync_poll_pace(&mut self, now: Instant) {
        let active = self.poll_pace_active();
        let rt = self.app.rt();
        let Some(w) = self.win.as_mut() else { return };
        let mut poll_pace = w.native.poll_pace;
        poll_pace.sync_with(rt, now, active, |previous, polled| {
            #[cfg(target_os = "windows")]
            {
                let _ = polled;
                let mhz = w
                    .cached_display_hz()
                    .and_then(crate::window::host::draw::settle_pace::hz_to_millihertz);
                crate::platform::win32::vsync_grid(now, mhz, previous)
            }
            #[cfg(not(target_os = "windows"))]
            {
                let mhz = crate::window::poll_pace::window_refresh_mhz(&w.window);
                crate::window::poll_pace::monitor_grid(mhz, previous, polled)
            }
        });
        w.native.poll_pace = poll_pace;
    }

    /// The runtime's next timer as the loop waits for it and checks it on wake. On Windows and
    /// Linux, a shown uncovered window's sub-frame poll wake snaps to the display's refresh grid
    /// (`poll_pace`) instead of the 60 Hz `TIMER_FRAME` floor.
    #[doc(hidden)] pub fn poll_deadline(&self) -> Option<Instant> {
        #[cfg(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        ))]
        if let Some(w) = &self.win {
            return w.paced_poll_deadline(self.app.rt(), self.poll_pace_active(), crate::time::now());
        }
        timer_deadline_core(self.app.rt())
    }

    /// Runs `f` inside the app's turn scope, entered once however deep the turn's calls go.
    #[doc(hidden)] pub fn in_turn<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let _wd_window = crate::watchdog::enter_window(self.native_handle.key());
        if self.turn != Turn::Between || !self.app.enter_turn() { return f(self); }
        struct Guard<'a>(&'a mut Host);
        impl Drop for Guard<'_> {
            fn drop(&mut self) { self.0.app.leave_turn(); self.0.turn = Turn::Between; }
        }
        self.turn = Turn::Within;
        let guard = Guard(self);
        f(guard.0)
    }

    #[doc(hidden)] pub fn terminate_in_turn(&mut self) {
        self.shutdown_stall_present();
        self.idle_inhibit.release(); self.release_shortcuts_inhibit();
        self.reset_frame_hold();
        self.app.clear_menu_focus();
        self.peer_guard = None;
        self.native_handle.mark_closed(None);
        self.app.close_shared();
        // Once: a window that already closed ran its hook then.
        if !self.closes() && !self.retired_app_owner { return; }
        self.recover_wake.disconnect();
        self.life.finish();
        if !self.closed_for_quit_cleanup {
            self.closed_for_quit_cleanup = true;
            self.close_hook();
        }
        self.app.popup_cancel(&mut self.popup);
        self.app.file_dialog_cancel(&mut self.file_dialog);
        self.app.share_cancel();
        self.app.auth_session_cancel();
        self.app.user_presence_cancel();
        self.app.payment_cancel();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.cancel_wayland_activation();
            self.flush_wayland_external_links(None);
            self.wayland_drop_closed();
        }
    }

    #[doc(hidden)] pub fn quit_hook_in_turn(&mut self) {
        let redraw = quit_hook_core(&mut *self.app, &mut self.clipboard, self.life);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.flush_wayland_external_links(None);
        if redraw && let Some(w) = self.shown_win() {
            w.request_redraw();
        }
    }

    #[doc(hidden)] pub fn cancel_menus_in_turn(&mut self) {
        self.app.popup_cancel(&mut self.popup);
        self.app.file_dialog_cancel(&mut self.file_dialog);
        self.app.share_cancel();
        self.app.auth_session_cancel();
        self.app.user_presence_cancel();
        self.app.payment_cancel();
    }

    #[doc(hidden)] pub fn reopen_hook_in_turn(&mut self, event_loop: &ActiveEventLoop, has_visible_windows: bool) -> bool {
        if !self.started || self.life.finished() || self.poll_gpu_loss() { return false; }
        // As an update, so its frame, wakes, window requests and quit go as an update's do.
        let Some(handled) = self.app.queue_on_reopen(has_visible_windows) else { return false };
        self.drain(event_loop, false);
        self.publish();
        handled.load(Ordering::Relaxed)
    }

    #[doc(hidden)] pub fn run_app_hook_in_turn(&mut self, event_loop: &ActiveEventLoop, queue: impl FnOnce(&mut dyn WindowApp) -> bool) {
        if !self.started || self.life.finished() || self.poll_gpu_loss() { return; }
        // As an update, so state changes, Tx wakes/requests, and redraws run in the same turn.
        if !queue(&mut *self.app) { return; }
        self.drain(event_loop, false);
        self.publish();
    }

    #[doc(hidden)] pub fn apply_pending_in_turn(&mut self, event_loop: &ActiveEventLoop) {
        if !self.started || self.life.finished() || (!self.shared.asks_window() && !self.app.has_updates()) { return; }
        self.drain(event_loop, false);
        self.publish();
    }

    #[doc(hidden)] pub fn reopen_in_turn(&mut self, event_loop: &ActiveEventLoop) {
        if !self.started || self.life.finished() || self.poll_gpu_loss() || self.retired_app_owner { return; }
        self.open(event_loop, None);
        self.shell(event_loop);
        // winit's focus does nothing while the window is still deminiaturizing.
        #[cfg(target_os = "macos")]
        if let Some(w) = self.shown_win() { crate::platform::reopen::front(&w.window); }
        self.publish();
    }

    #[doc(hidden)] pub fn new_events_in_turn(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        if self.poll_gpu_loss() { return; }
        #[cfg(target_os = "macos")]
        if let Some(shadow) = self.win.as_ref().and_then(|w| w.native.shadow.as_ref()) { shadow.turn(); }
        self.after_presented_new_turn();
        self.drain_frame_presented();
        #[cfg(target_os = "macos")]
        self.poll_macos_launch_display(event_loop);
        self.meter.turn(matches!(cause, StartCause::ResumeTimeReached { .. } | StartCause::Poll), crate::frame::surface_stats::slept(cause));
        if matches!(cause, StartCause::ResumeTimeReached { .. }) && let Some(w) = &mut self.win { w.reassert_cursor_core(); }
        self.maybe_replay_window_script(crate::time::now());
        self.watch_turn_cloaks_and_handover(event_loop, crate::time::now());
        #[cfg(target_os = "windows")]
        self.watch_resize_sync(crate::time::now());
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.poll_wayland_activation(event_loop, crate::time::now());
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(attempt) = self.win.as_ref().and_then(|w| w.native.drop_binding.grace_attempt())
            && self.win.as_ref().and_then(|w| w.native.drop_binding.deadline()).is_some_and(|due| due <= crate::time::now())
        {
            self.step_wayland_drop_binding(crate::platform::wayland::drop::binding::Event::GraceDue {
                attempt,
                now: crate::time::now(),
            });
        }
        #[cfg(target_os = "windows")]
        if let Some(w) = &mut self.win && w.covered_draw.due(crate::time::now()) {
            w.covered_draw = w.covered_draw.step(CoveredDrawEvent::Due);
            w.request_redraw();
        }
        // No clip has wanted a layer for a while: a frame puts the swap chain back to opaque.
        #[cfg(all(target_os = "windows", feature = "media"))]
        if let Some(w) = &mut self.win && w.native.video_layers.opaque_due(crate::time::now) {
            w.request_redraw();
        }
        // No `El::native_view_under` has been mounted for `OPAQUE_AFTER`: redraw to restore opaque alpha.
        #[cfg(target_os = "windows")]
        if let Some(w) = &mut self.win && w.native.under_alpha.opaque_due(crate::time::now()) {
            w.request_redraw();
        }
        if let Some(w) = &mut self.win && let Some((retry, until)) = w.first_frame.deadline() && retry <= crate::time::now() {
            if until <= crate::time::now() {
                let notified = w.first_frame.notified();
                if w.first_frame.expire() {
                    self.reveal(event_loop, Reveal::Cached, None);
                    self.shell(event_loop);
                    if let Some(w) = &self.win { w.request_redraw(); }
                    self.publish();
                } else if !notified {
                    self.shared.set_window_error(Some("launcher first frame was not ready within two seconds".into()));
                }
            } else {
                // Bounded retries while the frame prepares, whatever stops each one (occlusion,
                // no drawable). A retry left due would turn the loop at once until it gives up.
                w.first_frame.retry_at(crate::time::now() + Duration::from_millis(16));
                w.request_redraw();
            }
        }
        let launcher = self.launcher();
        if let Some(w) = &mut self.win && w.backoff.deadline().is_some_and(|at| at <= crate::time::now()) {
            w.backoff_step(BackoffEvent::Lapsed);
            // A missed frame marked it occluded; look at the surface again.
            self.life.cover(Cover::Surface, false);
            if launcher || self.life.shown() { w.request_redraw(); }
        }
        self.tick_frame_hold(crate::time::now());
        let now = crate::time::now();
        if self.rest_step_and_flush(event_loop, RestEvent::Woke { now }) { return; }
        self.tick_minimized_gpu(now);
        self.tick_hidden_surface(now);
        self.retire_due(now);
        self.flush_due_frame_cap(now);
        if let Some(w) = &mut self.win && !self.life.shown() && w.hidden_pace.take_due(crate::time::now()) {
            w.request_redraw();
        }
        // A covered window with motion on screen looks again whether it's still covered (`look`),
        // without a frame: asked for while covered, one would draw (`CoveredDraw`) for no one.
        #[cfg(target_os = "windows")]
        if look_deadline(self.win.as_ref(), self.life).is_some_and(|at| at <= crate::time::now()) && self.look_and_flush_rest(event_loop) {
            return;
        }
        if matches!(cause, StartCause::ResumeTimeReached { .. } | StartCause::Poll)
            && self.poll_deadline().is_some_and(|deadline| deadline <= crate::time::now())
            && !self.win.as_ref().is_some_and(Win::waits_for_slot)
        {
            #[cfg(target_os = "windows")]
            self.chores.note_frame_turn();
            let hidden = self.shown_win().is_none();
            if hidden && !(launcher && self.hidden_launcher_renders()) {
                // Hidden or windowless: poll and due timers run, and the view waits for the
                // frame that shows the window. A launcher's cached frame follows, paced.
                let changed = self.app.hidden_wake();
                self.clipboard.flush_core(self.app.rt_mut());
                self.shell(event_loop);
                if changed && launcher { self.refresh_hidden(); }
            // A redraw while the window backs off would draw nothing and leave the timer due.
            } else if self.win.as_ref().is_some_and(|w| (launcher || self.life.uncovered()) && !w.minimized()
                && !w.backing_off(crate::time::now())) {
                let now = crate::time::now();
                // A frame the due timer asked for that the window never drew (a Wayland surface
                // covered before its frame callback fires) would come back here for the same
                // overdue timer and turn the loop at once. Let the timer run covered, and give
                // the next frame it asks for the stall bound afresh. On Wayland, also pause live
                // visibility and rest unseen (while keeping `redraw_flags` latched behind the
                // in-flight frame callback) so ambient loops and caret blink stop re-waking the
                // loop at `TIMER_FRAME_STALL`; the next draw on `wl_callback.done` restores
                // `live_visible` (`WindowFrame::acquire` / `LinuxCpuFrame::gate`).
                if self.win.as_ref().is_some_and(|w| w.timer_frame.stalled(now)) {
                    let wayland_stalled = if let Some(w) = &mut self.win {
                        w.timer_frame.stalled_again(now);
                        if self.wayland && !launcher && matches!(w.redraw.get(), Redraw::Asked { .. }) {
                            w.window.request_redraw();
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if wayland_stalled {
                        self.idle = true;
                        if self.app.rt().live_visible() {
                            self.app.set_live_visible(false);
                        }
                        if self.rest_step_and_flush(event_loop, RestEvent::Unseen) {
                            return;
                        }
                    }
                    self.app.covered_wake();
                    self.clipboard.flush_core(self.app.rt_mut());
                    self.shell(event_loop);
                } else {
                    // A resting window polls first and draws only for what that changed.
                    let rests = self.idle && !self.app.compositor_animating() && self.win.as_ref().is_some_and(Win::rests);
                    let frame = match rests.then(|| self.app.resting_wake()).flatten() {
                        Some(stale) => {
                            self.clipboard.flush_core(self.app.rt_mut());
                            self.shell(event_loop);
                            // A close the poll asked for may have hidden the window.
                            let frame = (stale || self.app.rt().stale()) && self.shown_win().is_some();
                            self.app.rt_mut().resting_wake_frame(frame);
                            frame
                        }
                        None => true,
                    };
                    if frame {
                        self.reset_frame_hold();
                        if let Some(w) = &mut self.win {
                            w.timer_frame.asked_quiet(now);
                            w.request_redraw();
                        }
                    }
                }
            } else {
                // Match `Host::covered_frame`: clear `loop_wake` and caret blink only when covered
                // or minimized, not when entering solely due to recoverable `backing_off`.
                if (!launcher && self.life.covered())
                    || self.win.as_ref().is_some_and(Win::minimized)
                {
                    self.app.set_live_visible(false);
                    #[cfg(target_os = "windows")]
                    self.sync_draws_while_covered();
                }
                self.app.covered_wake();
                self.clipboard.flush_core(self.app.rt_mut());
                self.shell(event_loop);
            }
        }
        // A Wayland surface whose compositor withholds `wl_surface.frame` never receives
        // `RedrawRequested` to drain batched input (such as a close-button click). Once
        // `TIMER_FRAME_STALL` elapses without a redraw, drain queued input directly so shell
        // requests (including close) execute within a bounded time; if capped chained input still
        // remains waiting, advance `Redraw::Asked` so `WaitUntil` never spins.
        if !self.gpu_loss_failed()
            && !self.life.finished()
            && !event_loop.exiting()
            && self
                .wayland_stalled_input_deadline()
                .is_some_and(|due| due <= crate::time::now())
        {
            let _ = self.run_immediate_dispatch(event_loop);
            if !self.life.finished()
                && !event_loop.exiting()
                && !self.gpu_loss_failed()
                && self.app.rt().has_input_waiting()
                && let Some(w) = self.win.as_ref()
                && matches!(w.redraw.get(), Redraw::Asked { .. })
            {
                w.redraw.set(Redraw::Asked { at: crate::time::now() });
            }
        }
    }

    /// Fallback deadline for draining queued user input on a shown, drawable Wayland window whose
    /// requested redraw has not arrived (`Redraw::Asked`).
    #[doc(hidden)] pub fn wayland_stalled_input_deadline(&self) -> Option<Instant> {
        let w = self.shown_win()?;
        wayland_stalled_input_deadline(
            self.wayland,
            self.started,
            self.life.uncovered() && !w.minimized(),
            self.app.rt().has_input_waiting(),
            w.redraw.get(),
        )
    }

    #[doc(hidden)] pub fn about_to_wait_in_turn(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if self.poll_gpu_loss() { return false; }
        #[cfg(target_os = "windows")]
        if self.flush_transparent_cpu_fallback(event_loop) && self.life.finished() {
            return false;
        }
        crate::window::host::draw::gpu_telemetry::release_gpu_timer_if_unobserved(self);
        if self.idle_geometry(event_loop) { return false; }
        if self.idle_placement(event_loop) { return false; }
        #[cfg(target_os = "macos")]
        {
            self.reconcile_macos_same_app_blur();
            self.finish_deferred_fullscreen_release();
            self.poll_deferred_hidden_surface();
            self.fn_key(Some(event_loop)); self.media_keys(Some(event_loop)); self.drain_macos_quick_look(); self.drain_macos_keyboard_lookup();
            if self.life.shown() && !self.gpu_loss_failed() && let Some(w) = self.win.as_mut() { w.flush_deferred_cursor_core(event_loop, self.app.rt()); }
        }
        self.poll_shortcuts_inhibit(Some(event_loop));
        self.flush_files(event_loop);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.flush_deferred_open_urls(Some(event_loop));
            self.poll_wayland_backdrop();
            self.poll_wayland_color();
            self.poll_wayland_activation(event_loop, crate::time::now());
            self.poll_native_view_focus_and_redraw();
        }
        self.drain_frame_presented();
        // Another window switched the font families (`Tx::set_font_families`) or mutated shared state.
        let fonts_changed = self.app.rt_mut().follow_font_families();
        let layout_changed = rune_el::shortcuts::keys::poll_keyboard_layout_change(&mut self.keyboard_layout_gen);
        if layout_changed {
            self.app.rt_mut().invalidate();
        }
        if (fonts_changed || self.app.sync_shared_state() || layout_changed) && let Some(w) = &mut self.win {
            #[cfg(target_os = "windows")]
            crate::window::win32::handover::waiting::note_turn_fonts_changed(
                &mut w.native.font_redraw_pending,
                fonts_changed,
                matches!(w.native.mode, crate::window::win32::handover::SurfaceMode::HandingOver { .. }),
            );
            w.timer_frame.no_longer_quiet();
            w.loop_frame.touched();
            w.request_redraw();
        }
        // Process queued hide/close requests before completing a pending first reveal.
        self.first_frame_ready(event_loop);
        if !self.win.as_ref().is_some_and(|w| self.life.shown() || w.first_frame.revealing()) {
            self.app.rt_mut().refuse_file_dialog("cannot open a file dialog while the window is hidden");
            self.app.rt_mut().refuse_share("cannot open a share sheet while the window is hidden");
            self.app.rt_mut().refuse_auth_session("cannot open an authentication session while the window is hidden");
            self.app.rt_mut().refuse_user_presence();
            self.app.rt_mut().refuse_payment("cannot open a payment sheet while the window is hidden");
        }
        self.hidden_input(event_loop);
        if !self.gpu_loss_failed() { self.apply_pending_drag_image(); }
        #[cfg(target_os = "macos")]
        self.run_macos_post_frame_chores();
        self.a11y_turn();
        // After the first frame: its on_ready, hooks, the GPU's start and the accessibility
        // adapter, one a turn, none while input waits; the loop turns again while some are owed.
        #[cfg(target_os = "windows")]
        return self.post_frame_turn();
        // Elsewhere `on_ready` ran with the first frame; a view asked to be prepared since runs now.
        // Linux: a window that opened on the CPU starts its GPU in the first of these turns.
        #[cfg(target_os = "linux")]
        self.cpu_idle();
        #[cfg(not(target_os = "windows"))]
        {
            let more = if !crate::marks::counting() && self.app.text_idle_owed() {
                let _stages = self.observability.scope_stages(None);
                self.app.text_idle_turn()
            } else {
                false
            };
            #[cfg(target_os = "macos")]
            if !self.ime_waits && let Some(w) = self.win.as_mut() {
                w.native.materials.flush_pending_turn_transaction();
            }
            more
        }
    }

    #[doc(hidden)] pub fn resumed_in_turn(&mut self, event_loop: &ActiveEventLoop) {
        self.resume(event_loop);
        self.publish();
    }

    #[doc(hidden)] pub fn user_event_in_turn(&mut self, event_loop: &ActiveEventLoop, event: WakeEvent) {
        #[cfg(feature = "frame-profile")]
        let logged = Some(crate::frame::live_log::now());
        let _stages = self.observability.scope_stages(None);
        self.meter.waited();
        self.handle_user_event(event_loop, event);
        self.publish();
        #[cfg(target_os = "windows")]
        self.sync_modal_tick();
        #[cfg(feature = "frame-profile")]
        if let Some(start) = logged { crate::frame::live_log::wake(start); }
    }

    #[doc(hidden)] pub fn window_event_in_turn(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        #[cfg(feature = "frame-profile")]
        let logged = (!matches!(event, WindowEvent::RedrawRequested)).then(crate::frame::live_log::now);
        let is_redraw = matches!(event, WindowEvent::RedrawRequested);
        let _stages = (!is_redraw).then(|| self.observability.scope_stages(None));
        if !is_redraw { self.meter.waited(); }
        self.handle_window_event(event_loop, id, event);
        self.publish();
        #[cfg(target_os = "windows")]
        self.sync_modal_tick();
        #[cfg(feature = "frame-profile")]
        if let Some(start) = logged { crate::frame::live_log::input(start); }
    }
}

/// Whether a window whose turn is ending must request a redraw rather than rest: user input is
/// still queued (`RuntimeCore::has_input_waiting`), the window can draw now, and neither a
/// redraw nor an active display link is already on its way.
#[doc(hidden)] pub fn queued_input_needs_redraw(
    has_input: bool,
    can_draw: bool,
    paced: bool,
    redraw: Redraw,
) -> bool {
    has_input && can_draw && !paced && matches!(redraw, Redraw::Idle | Redraw::Satisfied)
}

/// Runs a window's `App::on_quit`, flushes clipboard requests made there, and reports whether
/// a still-shown window should request a redraw. Runs even when `life` is `Life::Finished`
/// because the window whose close ended the app has already finished when the quit starts.
#[doc(hidden)] pub fn quit_hook_core(app: &mut dyn WindowApp, clipboard: &mut dyn crate::overlay::runtime_hooks::shell_presenters::ClipboardClient, life: Life) -> bool {
    if !app.run_on_quit() { return false; }
    // Before the loop ends or the session does: a lock or clear must reach the worker.
    clipboard.flush_core(app.rt_mut());
    life.shown()
}

/// When a covered window looks again whether it's still covered (`look`).
#[doc(hidden)] pub fn look_deadline(win: Option<&Win>, life: Life) -> Option<Instant> {
    #[cfg(target_os = "windows")]
    return win.and_then(|w| w.native.look.deadline(life).filter(|_| !w.minimized()));
    #[cfg(not(target_os = "windows"))]
    { let _ = (win, life); None }
}

/// Fallback deadline for draining queued user input when a Wayland compositor withholds
/// `RedrawRequested` (no `wl_surface.frame` callback). Reuses [`TIMER_FRAME_STALL`] (250 ms) so
/// normal frame-paced input batching stays undisturbed while clicks (including caption close) still
/// run within a bounded time on a stalled surface. Returns `None` once `has_input` clears so the
/// loop returns to `ControlFlow::Wait` without spinning.
#[doc(hidden)] pub fn wayland_stalled_input_deadline(
    wayland: bool,
    started: bool,
    shown_drawable: bool,
    has_input: bool,
    redraw: Redraw,
) -> Option<Instant> {
    if !(wayland && started && shown_drawable && has_input) {
        return None;
    }
    match redraw {
        Redraw::Asked { at } => Some(at + TIMER_FRAME_STALL),
        _ => None,
    }
}

/// When a Wayland window's lazy `wl_data_device` teardown grace timer expires.
#[doc(hidden)] pub fn wayland_drop_deadline(win: Option<&Win>) -> Option<Instant> {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return win.and_then(|w| w.native.drop_binding.deadline());
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    { let _ = win; None }
}

/// When a Wayland window's in-flight `xdg_activation_token_v1` request times out.
#[doc(hidden)] pub fn wayland_activation_deadline(win: Option<&Win>) -> Option<Instant> {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return win.and_then(|w| w.native.activator.deadline());
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    { let _ = win; None }
}

/// When a Windows window polls DXGI `GetFrameStatistics` for an in-flight `on_frame_presented` frame.
#[doc(hidden)] pub fn dxgi_present_deadline(win: Option<&Win>, has_pending: bool) -> Option<Instant> {
    #[cfg(target_os = "windows")]
    return has_pending.then(|| win.and_then(|w| w.native.dxgi_present.next_deadline())).flatten();
    #[cfg(not(target_os = "windows"))]
    { let _ = (win, has_pending); None }
}
