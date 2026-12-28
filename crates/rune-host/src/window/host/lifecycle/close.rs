//! Close requests, closing, hiding, winding down and releasing a window.

use super::*;
use crate::window::DriverBridge;

mod release;
#[doc(hidden)] pub mod request;

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use release::should_park_released_gpu;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use request::{quit_cleanup_hook_core, should_ask_quit_consent_on_last_window_close};
#[doc(hidden)] pub use request::should_defer_close_for_quit_cleanup;

impl Host {
    #[doc(hidden)] pub fn close(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.deferred_flash_close.clear();
        if crate::quit::cleanup::is_active()
            && (self.closed_for_quit_cleanup || self.app.keep_visible_during_quit_cleanup())
        {
            return;
        }
        if should_defer_close_for_quit_cleanup(
            crate::quit::quitting(),
            self.closed_for_quit_cleanup,
            self.keep_running,
            self.keeps_loop,
            self.app.keep_visible_during_quit_cleanup(),
            crate::quit::cleanup::should_hold_last_window_visible(),
        ) {
            self.ends_app = false;
            if !self.closes() {
                return;
            }
            self.closed_for_quit_cleanup = true;
            crate::marks::mark("window.close");
            self.close_hook();
            crate::marks::mark("window.close.hooked");
            let after = self
                .app
                .rt_mut()
                .shell_request
                .take()
                .and_then(Shell::after)
                .unwrap_or(crate::quit::After::Exit);
            self.app.popup_cancel(&mut self.popup);
            self.app.file_dialog_cancel(&mut self.file_dialog);
            if crate::runtime::hooks::share_registered() { self.app.share_cancel(); }
            if crate::runtime::hooks::user_presence_registered() { self.app.user_presence_cancel(); }
            crate::quit::cleanup::queue_pending_quit(after, crate::QuitReason::User, true);
            if self.app.rt().needs_commit()
                && let Some(w) = self.shown_win()
            {
                if !self.life.covered() && !w.minimized() {
                    w.request_redraw();
                } else {
                    self.covered_frame();
                }
            }
            return;
        }
        self.revoke_stall_present();
        self.reset_frame_hold();
        self.app.rt_mut().minimize_step(MinimizeEvent::Lost);
        if let Some(w) = &mut self.win {
            w.first_frame.hide();
            #[cfg(target_os = "macos")]
            { w.native.prime.stop(); w.reset_launch_display(); w.native.dot_cycles.clear(); w.native.carets.clear(); }
        }
        self.secure_input.set(false);
        self.idle_inhibit.release(); self.release_shortcuts_inhibit();
        if !self.closes() { return; }
        #[cfg(target_os = "windows")]
        self.on_resize_sync_event(crate::window::win32::resize_sync::Event::Destroy);
        crate::marks::mark("window.close");
        // The last window of an app that ends fast goes as a bare window's close does: its hook,
        // then the window destroyed at once, with no hide before it. The quit runs after it and
        // the process ends without dropping the window.
        let ends = std::mem::take(&mut self.ends_app) && !self.keep_running && cfg!(target_os = "windows");
        // Snapshot live state before hiding so X11 unmapping or Win32 SW_HIDE cannot clear
        // maximized/full-screen state before `hide` destroys the window.
        if self.keep_running {
            self.record_live_window_state();
        }
        // Off the screen first: the close looks done at once and `on_close` runs unseen.
        if !ends && let Some(w) = self.shown_win() { w.hide(); }
        crate::marks::mark("window.close.hidden");
        if !self.keep_running {
            self.closed_for_quit_cleanup = true;
        }
        self.close_hook();
        crate::marks::mark("window.close.hooked");
        #[cfg(target_os = "windows")]
        if ends && self.win.is_some() {
            self.notify_window_released();
            if let Some(w) = &mut self.win {
                #[cfg(feature = "windows-system-material")]
                {
                    let native = &mut w.native;
                    native.materials.teardown(native.mode.handover_mut());
                }
                w.shutdown_cpu_presenter();
                w.shutdown_present_worker();
                w.native.drop_target = None;
                w.native.direct_manipulation = None;
                w.native.input_pane.clear();
                w.native.tooltip.destroy();
                {
                    let native = &mut w.native;
                    native.native_views.clear_under_visuals(native.mode.handover());
                    native.under_alpha.reset();
                }
                w.native.native_views.detach_all();
                self.menus.detach_window();
                self.app.rt_mut().set_has_native_menubar(false);
                self.native_handle.clear_minimized_state();
                crate::platform::win32::destroy_window_now(&w.window);
                crate::marks::mark("window.destroyed");
            }
            self.clear_native_handle();
        }
        #[cfg(target_os = "windows")]
        self.reset_windows_input_pane_inset();
        self.app.set_live_visible(false);
        // While the window still shows its last frames.
        self.settle_trace_presents();
        if self.keep_running {
            self.drain_frame_presented_with(false);
        } else {
            self.reset_frame_presented();
        }
        if crate::compose::offscreen_dialogs_suppressed() {
            self.app.driver(|rt, app| { rt.refuse_offscreen_requests(app, false); });
        }
        if let Some(after) = self.app.rt_mut().shell_request.take().and_then(Shell::after) {
            self.quit_from(event_loop, after);
            return;
        }
        if !self.keep_running {
            self.app.popup_cancel(&mut self.popup);
            self.app.file_dialog_cancel(&mut self.file_dialog);
            if crate::runtime::hooks::share_registered() { self.app.share_cancel(); }
            if crate::runtime::hooks::user_presence_registered() { self.app.user_presence_cancel(); }
            self.app.frame_capture_cancel(crate::CaptureError::WindowClosed);
            self.cancel_window_after_presented();
            self.app.rt_mut().reset_window_focus();
            self.app.rt_mut().cancel_pointer();
            self.files = FileDrop::default();
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            {
                if let Some(w) = &self.win {
                    crate::platform::wayland::pointer::clear_window_focus(&w.window);
                }
                self.cancel_wayland_activation();
                self.flush_wayland_external_links(None);
                self.wayland_drop_closed();
            }
            if !ends && let Some(w) = &mut self.win { w.apply_pointer_lock_core(self.app.rt_mut(), false); w.reset_cursor_core(self.app.rt()); w.hide(); }
            crate::marks::mark("window.hidden");
            self.recover_wake.disconnect();
            self.finish_host();
            if self.keeps_loop {
                crate::quit::cleanup::on_main_host_finished();
            }
            return;
        }
        self.hide_window(event_loop, true);
    }

    /// Tears down a native window that the OS or window manager already destroyed
    /// (`WindowEvent::Destroyed`) without invoking live native handle calls against a dead XID/HWND.
    #[doc(hidden)] pub fn destroyed(&mut self, event_loop: &ActiveEventLoop) {
        self.shutdown_stall_present();
        if self.life.finished() {
            return;
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.deferred_flash_close.clear();
        let window_existed = self.win.is_some();
        self.ends_app = false;
        self.reset_minimized_gpu(); self.reset_hidden_surface();
        self.reset_frame_hold();
        self.idle_inhibit.release(); self.release_shortcuts_inhibit();
        self.recover_wake.disconnect();
        self.secure_input.set(false);
        self.ime.clear();
        self.files = FileDrop::default();
        self.mods = ModifiersState::empty();
        #[cfg(target_os = "windows")]
        {
            self.look_stale();
            self.reset_windows_input_pane_inset();
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            if let Some(w) = &self.win {
                crate::platform::wayland::pointer::clear_window_focus(&w.window);
            }
            self.cancel_wayland_activation();
            self.flush_wayland_external_links(None);
            self.wayland_drop_closed();
        }
        if let Some(w) = &mut self.win {
            w.first_frame.hide();
            #[cfg(target_os = "macos")]
            {
                w.native.prime.stop();
                w.reset_launch_display();
                w.native.dot_cycles.clear(); w.native.carets.clear();
            }
            let _ = w.pointer_grab.sync_with(self.app.rt_mut(), false, |_| Ok::<(), ()>(()));
            #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
            {
                let native = &mut w.native;
                native.materials.teardown(native.mode.handover_mut());
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            w.native.native_views.detach_destroyed();
            #[cfg(target_os = "windows")]
            {
                w.shutdown_cpu_presenter();
                w.shutdown_present_worker();
                w.native.drop_target = None;
                w.native.direct_manipulation = None;
                w.native.input_pane.clear();
                w.native.tooltip.destroy();
                {
                    let native = &mut w.native;
                    native.native_views.clear_under_visuals(native.mode.handover());
                    native.under_alpha.reset();
                }
                w.native.native_views.detach_all();
            }
            self.native_handle.clear_concealed_on_hide(false);
        }
        self.app.set_live_visible(false);
        self.settle_trace_presents();
        self.reset_frame_presented();
        self.cancel_window_after_presented();
        if crate::compose::offscreen_dialogs_suppressed() {
            self.app.driver(|rt, app| { rt.refuse_offscreen_requests(app, false); });
        }
        self.notify_window_released();
        #[cfg(target_os = "windows")]
        self.on_resize_sync_event(crate::window::win32::resize_sync::Event::Destroy);
        #[cfg(any(target_os = "windows", all(target_os = "linux", feature = "dbus")))]
        {
            self.menus.detach_destroyed();
            self.app.rt_mut().set_has_native_menubar(false);
        }
        self.clear_native_handle();
        self.win = None;
        self.app.rt_mut().set_render_tier(None);
        self.sync_gpu_adapter_info(None);
        #[cfg(target_os = "macos")]
        self.app.rt_mut().paint.set_native_materials(false);
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        self.app.rt_mut().paint.set_windows_acrylic_materials(false);

        let outcome = finish_destroyed_core(FinishDestroyedState {
            life: &mut self.life,
            keep_running: self.keep_running,
            window_existed,
            closed_for_quit_cleanup: &mut self.closed_for_quit_cleanup,
            shared: &self.shared,
            native_handle: &self.native_handle,
            popup: &mut self.popup,
            file_dialog: &mut self.file_dialog,
            app: &mut *self.app,
            clipboard: &mut self.clipboard,
        });
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.flush_wayland_external_links(None);
        match outcome {
            DestroyedOutcome::Finished { quit_after } => {
                if self.keeps_loop {
                    crate::quit::cleanup::on_main_host_finished();
                }
                if let Some(after) = quit_after {
                    self.quit_from(event_loop, after);
                }
            }
            DestroyedOutcome::KeptRunning { quit_after } => {
                self.native_handle.clear_minimized_cache();
                self.land_frame();
                self.land_opacity();
                self.sync_opacity_wake_visible(false);
                #[cfg(target_os = "macos")]
                {
                    self.fn_key(None);
                    self.media_keys(None);
                }
                let rest_before = self.rest;
                self.rest_step(RestEvent::Unseen);
                let rest_ran = super::super::shell_requests::rest_hook_ran(rest_before, self.rest);
                if rest_ran {
                    self.clipboard.flush_core(self.app.rt_mut());
                }
                let launcher = self.launcher();
                if should_drop_images_on_unseen(launcher, rune_image::gpu_budget_active()) {
                    self.app.rt_mut().drop_images();
                }
                if self.release_gpu && !launcher && !super::super::minimized_gpu::rtss_hooks_loaded() {
                    self.release();
                } else {
                    self.clear_backdrop_runtime_state();
                }
                if rest_ran {
                    self.app.rt_mut().schedule_pending_wakes();
                }
                if let Some(after) = quit_after {
                    self.quit_from(event_loop, after);
                }
            }
        }
    }

    /// Marks this host permanently finished, closing its `WindowHandle` and `AppHandle` queues
    /// so queued and subsequent requests drop instead of waking a dead slot.
    #[doc(hidden)] pub fn finish_host(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(window) = self.native_handle.native_window() {
            crate::window::shell_hooks::taskbar_remove_window(&window);
        }
        self.reset_minimized_gpu(); self.reset_hidden_surface();
        self.life.finish();
        self.native_handle.mark_closed(None);
        self.app.close_shared();
    }

    /// Creates the native window. On failed initial creation, finishes the host (running
    /// `on_open_failed` then `on_close` once, freeing its key, and closing its handles) unless
    /// this is a startup `keep_running` / `windowless` host or a window that already showed.
    #[doc(hidden)] pub fn create(&mut self, event_loop: &ActiveEventLoop, token: Option<String>, focus: bool) {
        let result = self.try_create_with_fallback(event_loop, token, focus);
        if result.is_err() { self.first_present.create_failed(); }
        if let Err(ref error) = result && self.is_terminal_gpu_policy() {
            self.latch_loss_latch(crate::render::loss_latch::GpuFailureKind::InitFailed, error.clone());
        }
        self.finish_create(result);
        if self.life.finished()
            && let Some(after) = self.app.rt_mut().shell_request.take().and_then(Shell::after)
        {
            self.quit_from(event_loop, after);
        }
    }

    #[doc(hidden)] pub fn finish_create(&mut self, result: Result<(), String>) {
        let gpu_loss_failed = self.gpu_loss_failed();
        let finished = finish_create_core(
            FinishCreateState {
                life: &mut self.life,
                keep_running: self.keep_running,
                dynamic: self.dynamic,
                shown: self.shown,
                gpu_loss_failed,
                closed_for_quit_cleanup: &mut self.closed_for_quit_cleanup,
                startup_error: &mut self.startup_error,
                shared: &self.shared,
                native_handle: &self.native_handle,
                app: &mut *self.app,
                clipboard: &mut self.clipboard,
            },
            result,
        );
        if finished {
            self.recover_wake.disconnect();
            self.idle_inhibit.release(); self.release_shortcuts_inhibit();
            self.reset_frame_hold();
            self.app.popup_cancel(&mut self.popup);
            self.app.file_dialog_cancel(&mut self.file_dialog);
            self.cancel_window_after_presented();
            self.files = FileDrop::default();
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            {
                self.cancel_wayland_activation();
                self.flush_wayland_external_links(None);
                self.wayland_drop_closed();
            }
            if self.keeps_loop {
                crate::quit::cleanup::on_main_host_finished();
            }
        }
    }

    /// Detaches `self.native_handle` from a released or destroyed native window so queries
    /// (`placement`, `display`, `scale`, `with_raw_handle`, etc.) treat it as closed immediately
    /// even when `self.win` is intentionally kept alive for fast exit after `destroy_window_now`.
    #[doc(hidden)] pub fn clear_native_handle(&self) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(window) = self.native_handle.native_window() {
            crate::window::shell_hooks::taskbar_remove_window(&window);
        }
        *crate::sync::lock_unpoisoned(&self.native_handle.native.window) = std::sync::Weak::new();
        self.native_handle.clear_vanish_snapshot();
        self.native_handle.native.ready.store(false, Ordering::Release);
        self.native_handle.clear_minimized_state();
        self.native_handle.native.number.store(0, Ordering::Release);
        self.native_handle.native.concealed.store(false, Ordering::Release);
        self.native_handle.set_transient_outcome(None);
        self.native_handle.set_gpu_adapter_info(None);
    }

    /// Publishes or clears the live GPU adapter identity across `WindowHandle`, `AppHandle`, and
    /// `Cx` in lockstep.
    #[doc(hidden)] pub fn sync_gpu_adapter_info(&mut self, info: Option<std::sync::Arc<rune_gpu::AdapterInfo>>) {
        self.native_handle.set_gpu_adapter_info(info.clone());
        self.shared.set_gpu_adapter_info(info.clone());
        self.app.rt_mut().set_gpu_adapter_info(info);
    }

    /// Whether a close runs `on_close` (`Life::closes`).
    #[doc(hidden)] pub fn closes(&self) -> bool { self.life.closes(self.keep_running, self.win.is_some()) }

    #[doc(hidden)] pub fn close_hook(&mut self) {
        self.app.rt_mut().cancel_pending_pastes();
        self.app.run_on_close();
        // Before the window hides or the app exits: a lock or clear must reach the worker.
        self.clipboard.flush_core(self.app.rt_mut());
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.flush_wayland_external_links(None);
    }

    #[doc(hidden)] pub fn hide(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.deferred_flash_close.clear();
        self.hide_window(event_loop, false);
    }

    fn hide_window(&mut self, event_loop: &ActiveEventLoop, already_hidden: bool) {
        self.first_present.cancel();
        self.revoke_stall_present();
        if !already_hidden {
            self.record_live_window_state();
        }
        let rest_before = self.rest;
        self.rest_step(RestEvent::Unseen);
        let rest_ran = super::super::shell_requests::rest_hook_ran(rest_before, self.rest);
        if rest_ran {
            self.clipboard.flush_core(self.app.rt_mut());
        }
        self.cancel_minimized_gpu_wait();
        self.stop_showing();
        self.wind_down();
        let launcher = self.launcher();
        if should_drop_images_on_unseen(launcher, rune_image::gpu_budget_active()) {
            self.app.rt_mut().drop_images();
        }
        if self.release_gpu && !launcher && !super::super::minimized_gpu::rtss_hooks_loaded() {
            self.release_on_hide();
        } else if is_wayland(event_loop) {
            // Wayland has no hidden toplevel: unmap by destroying, recreate on open.
            self.reset_minimized_gpu();
            self.notify_window_released();
            self.reset_frame_presented();
            #[cfg(all(target_os = "linux", feature = "dbus"))]
            {
                self.menus.detach_window();
                self.app.rt_mut().set_has_native_menubar(false);
            }
            self.win = None;
            self.clear_native_handle();
            self.clear_backdrop_runtime_state();
        } else if let Some(w) = self.win.as_mut() {
            #[cfg(target_os = "windows")]
            w.native.tooltip.hide();
            w.stop_pacing();
            #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            let _ = w.native.poll_pace.step(crate::window::poll_pace::PollPaceEvent::Reset);
            w.backoff_step(BackoffEvent::Lapsed);
            w.presented = None;
            // Its hidden frame delivers the focus loss.
            if launcher { w.request_redraw(); }
            #[cfg(target_os = "macos")]
            let hidden_busy = crate::window::HiddenDrawable::should_shrink_window(launcher, self.release_gpu)
                && w.shrink_hidden_drawable_internal(crate::window::HiddenDrawableEvent::Hide);
            self.reset_frame_presented();
            #[cfg(target_os = "macos")]
            {
                let now = crate::time::now();
                if hidden_busy { self.arm_macos_hidden_drawable_retire(now); }
                self.note_hidden_surface_away(now);
            }
        }
        if rest_ran {
            self.app.rt_mut().schedule_pending_wakes();
        }
    }

    /// Ensures a retry deadline is armed after hiding while a macOS drawable was still checked out
    /// or in flight, without discarding a busy second purge when the GPU queue is empty.
    #[cfg(target_os = "macos")]
    pub(crate) fn arm_macos_hidden_drawable_retire(&mut self, now: crate::time::Instant) {
        if self.retire.deadline().is_none() && let Some((gpu, _)) = self.gpu.as_ref() {
            self.retire.retire_now(gpu, now);
        }
        let retire_armed = self.retire.deadline().is_some();
        if let Some(l) = self.win.as_mut() {
            l.schedule_hidden_drawable_drain(now, retire_armed);
        }
    }

    /// Re-runs a pending hidden-drawable purge once `Retire` finishes or the drain deadline fires.
    #[cfg(target_os = "macos")]
    pub(crate) fn poll_macos_hidden_drawable_drain(&mut self, now: crate::time::Instant, retired: bool) {
        let life = self.life;
        let retry_needed = self.win.as_mut().is_some_and(|l| {
            let due = retired || l.native.hidden_drawable_drain.is_due(now);
            if !l.native.hidden_drawable_drain.is_draining() || !due {
                return false;
            }
            if crate::window::surface::hidden_drawable::should_restore_on_cover(life, l.is_minimized_native()) {
                l.native.hidden_drawable_drain.clear();
                if l.restore_hidden_drawable_internal() {
                    l.request_redraw();
                }
                return false;
            }
            l.retry_hidden_drawable_shrink_internal()
        });
        if retry_needed {
            if self.retire.deadline().is_none() && let Some((gpu, _)) = self.gpu.as_ref() {
                self.retire.retire_now(gpu, now);
            }
            if let Some(l) = self.win.as_mut() {
                l.native.hidden_drawable_drain.record_busy(now);
            }
        }
        let minimized = self.is_minimized_now();
        let cover_due = self.win.as_mut().is_some_and(|l| {
            crate::window::surface::hidden_drawable::poll_system_cover_shrink(
                life,
                minimized,
                l.native.hidden_drawable,
                &mut l.native.system_cover_shrink_at,
                now,
            )
        });
        if cover_due {
            self.shrink_macos_unseen_drawable();
        }
    }

    #[inline]
    pub(crate) fn hidden_drawable_drain_deadline(&self) -> Option<crate::time::Instant> {
        #[cfg(target_os = "macos")]
        {
            self.win.as_ref().and_then(|w| {
                match (
                    w.native.hidden_drawable_drain.deadline(),
                    w.native.system_cover_shrink_at,
                ) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                }
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    /// What a window does just before it stops drawing: it leaves `Life` (a window that hid can
    /// be reopened), drops a pending minimize, lands a frame move where it was going, and (macOS)
    /// delivers the Fn key change a hide need not report. No event loop is needed, so a window
    /// whose surface can't be replaced does the same before `wind_down`
    /// (`Host::replace_lost_surface`).
    #[doc(hidden)] pub fn stop_showing(&mut self) {
        self.idle_inhibit.release(); self.release_shortcuts_inhibit();
        self.recover_wake.disconnect();
        self.life.hide(crate::platform::reopen::stamp);
        self.shared.set_visible(false);
        self.native_handle.set_shown(false);
        self.native_handle.clear_minimized_cache();
        self.app.rt_mut().minimize_step(MinimizeEvent::Lost);
        self.land_frame();
        self.land_opacity();
        self.sync_opacity_wake_visible(false);
        // Before the window can go: a hide need not report a blur. `about_to_wait` delivers it,
        // after any Fn change the monitor saw first.
        #[cfg(target_os = "macos")]
        {
            self.fn_key(None);
            self.media_keys(None);
        }
    }

    /// What a window stops doing when it hides: keys released, secure input and IME off, popups
    /// and file dialogs cancelled, the pointer cancelled, drops dropped, modifiers reset, the
    /// cursor back to normal, and the native window hidden. No event loop is needed, so a window
    /// that loses its surface does the same from `draw` (`Host::replace_lost_surface`).
    #[doc(hidden)] pub fn wind_down(&mut self) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            if let Some(w) = &self.win {
                crate::platform::wayland::pointer::clear_window_focus(&w.window);
            }
            self.cancel_wayland_activation();
            self.flush_wayland_external_links(None);
        }
        self.reset_frame_hold();
        #[cfg(target_os = "windows")]
        self.on_resize_sync_event(crate::window::win32::resize_sync::Event::Hide);
        self.app.keys_lost();
        self.app.rt_mut().reset_window_focus();
        if let Some(w) = &mut self.win {
            w.first_frame.hide();
            #[cfg(target_os = "macos")]
            { w.native.prime.stop(); w.reset_launch_display(); w.native.dot_cycles.clear(); w.native.carets.clear(); }
        }
        #[cfg(target_os = "windows")]
        self.look_stale();
        self.secure_input.set(false);
        self.ime.clear();
        if let Some(w) = &self.win { w.window.set_ime_allowed(false); }
        self.app.set_live_visible(false);
        self.app.rt_mut().cancel_timer_frame();
        self.app.popup_cancel(&mut self.popup);
        self.app.file_dialog_cancel(&mut self.file_dialog);
        if crate::runtime::hooks::share_registered() { self.app.share_cancel(); }
        if crate::runtime::hooks::user_presence_registered() { self.app.user_presence_cancel(); }
        self.app.frame_capture_cancel(crate::CaptureError::WindowClosed);
        self.cancel_window_after_presented();
        self.app.rt_mut().cancel_pointer();
        self.files = FileDrop::default();
        if let Some(w) = &mut self.win { w.apply_pointer_lock_core(self.app.rt_mut(), false); w.reset_cursor_core(self.app.rt()); }
        self.mods = ModifiersState::empty();
        if let Some(w) = &self.win {
            w.hide();
            #[cfg(target_os = "macos")]
            let restore_native = !w.is_panel();
            #[cfg(not(target_os = "macos"))]
            let restore_native = true;
            self.native_handle.clear_concealed_on_hide(restore_native);
        }
    }
}

/// Host fields updated by [`finish_create_core`] after a native window creation attempt.
#[doc(hidden)] pub struct FinishCreateState<'a> {
    #[doc(hidden)] pub life: &'a mut Life,
    #[doc(hidden)] pub keep_running: bool,
    #[doc(hidden)] pub dynamic: bool,
    #[doc(hidden)] pub shown: bool,
    #[doc(hidden)] pub gpu_loss_failed: bool,
    #[doc(hidden)] pub closed_for_quit_cleanup: &'a mut bool,
    #[doc(hidden)] pub startup_error: &'a mut Option<String>,
    #[doc(hidden)] pub shared: &'a crate::app::SharedCore,
    #[doc(hidden)] pub native_handle: &'a crate::window::WindowHandle,
    #[doc(hidden)] pub app: &'a mut dyn WindowApp,
    #[doc(hidden)] pub clipboard: &'a mut dyn crate::overlay::runtime_hooks::shell_presenters::ClipboardClient,
}

/// Completes a native window creation attempt without touching platform handles.
///
/// Returns `true` when the host finished permanently: dynamically opened windows
/// (`open_window` / `open_shared_window`) always finish on a failed first create even if they
/// set `keep_running`, while startup `keep_running` / `windowless` hosts stay alive to retry.
/// When finishing, closes `native_handle` with the failure reason and closes `Shared` before
/// running optional `on_open_failed` followed by `on_close` once; `on_ready` never runs.
#[doc(hidden)] pub fn finish_create_core(
    state: FinishCreateState<'_>,
    result: Result<(), String>,
) -> bool {
    match result {
        Ok(()) => {
            if !state.gpu_loss_failed {
                state.shared.set_window_error(None);
                state.native_handle.set_failure(None);
            }
            false
        }
        Err(error) => {
            let key = state.native_handle.key();
            if !state.gpu_loss_failed {
                state.shared.set_window_error(Some(error.clone()));
            }
            let effective_keep_running = state.keep_running && !state.dynamic;
            if state.life.fail_create(effective_keep_running, state.shown) {
                state.native_handle.mark_closed(Some(error.clone()));
                state.app.close_shared();
                if !*state.closed_for_quit_cleanup {
                    *state.closed_for_quit_cleanup = true;
                    state.app.run_on_open_failed(&error);
                    state.app.run_on_close();
                    state.clipboard.flush_core(state.app.rt_mut());
                }
                if crate::runtime::hooks::share_registered() { state.app.share_cancel(); }
                if crate::runtime::hooks::user_presence_registered() { state.app.user_presence_cancel(); }
                state.app.frame_capture_cancel(crate::CaptureError::WindowClosed);
                state.app.rt_mut().cancel_pointer();
                *state.startup_error = Some(format!("could not create the window {key}: {error}"));
                true
            } else {
                state.native_handle.set_failure(Some(error.clone()));
                eprintln!("rune: could not create the window {key}: {error}");
                false
            }
        }
    }
}

/// Host fields updated by [`finish_destroyed_core`] when a native window is already gone
/// (`WindowEvent::Destroyed`).
#[doc(hidden)] pub struct FinishDestroyedState<'a> {
    #[doc(hidden)] pub life: &'a mut Life,
    #[doc(hidden)] pub keep_running: bool,
    #[doc(hidden)] pub window_existed: bool,
    #[doc(hidden)] pub closed_for_quit_cleanup: &'a mut bool,
    #[doc(hidden)] pub shared: &'a crate::app::SharedCore,
    #[doc(hidden)] pub native_handle: &'a crate::window::WindowHandle,
    #[doc(hidden)] pub popup: &'a mut dyn crate::overlay::runtime_hooks::shell_presenters::PopupMenuPresenter,
    #[doc(hidden)] pub file_dialog: &'a mut dyn crate::overlay::runtime_hooks::shell_presenters::FileDialogPresenter,
    #[doc(hidden)] pub app: &'a mut dyn WindowApp,
    #[doc(hidden)] pub clipboard: &'a mut dyn crate::overlay::runtime_hooks::shell_presenters::ClipboardClient,
}

/// Terminal vs. reusable outcome of [`finish_destroyed_core`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DestroyedOutcome {
    /// The host is permanently finished (`!keep_running` or already finished).
    Finished { quit_after: Option<crate::quit::After> },
    /// The host stays alive (`keep_running`) and hidden with no native window so a later
    /// `open()` / `show()` recreates a fresh native window.
    KeptRunning { quit_after: Option<crate::quit::After> },
}

/// Completes teardown for an already-destroyed native window without touching platform handles.
///
/// Resets runtime focus/input/capture/dialog state, invokes `on_close` once when eligible and
/// flushes clipboard writes, captures any `Tx::quit` / `Tx::relaunch` requested inside `on_close`,
/// and either finishes the host (closing handles and freeing its key) or transitions a
/// `keep_running` host to hidden so a subsequent `open()` / `show()` recreates a native window.
#[doc(hidden)] pub fn finish_destroyed_core(
    state: FinishDestroyedState<'_>,
) -> DestroyedOutcome {
    if state.life.finished() {
        return DestroyedOutcome::Finished { quit_after: None };
    }
    let run_close = state.life.closes(state.keep_running, state.window_existed)
        && !*state.closed_for_quit_cleanup;

    state.app.keys_lost();
    state.app.rt_mut().reset_window_focus();
    state.app.rt_mut().minimize_step(MinimizeEvent::Lost);
    state.app.rt_mut().cancel_timer_frame();
    state.app.popup_cancel(state.popup);
    state.app.file_dialog_cancel(state.file_dialog);
    if crate::runtime::hooks::share_registered() { state.app.share_cancel(); }
    if crate::runtime::hooks::user_presence_registered() { state.app.user_presence_cancel(); }
    state.app.frame_capture_cancel(crate::CaptureError::WindowClosed);
    state.app.rt_mut().cancel_pointer();

    if run_close {
        state.app.rt_mut().cancel_pending_pastes();
        state.app.run_on_close();
        state.clipboard.flush_core(state.app.rt_mut());
    }
    let quit_after = state
        .app
        .rt_mut()
        .shell_request
        .take()
        .and_then(Shell::after);

    if !state.keep_running {
        *state.closed_for_quit_cleanup = true;
        state.life.finish();
        state.native_handle.mark_closed(None);
        state.app.close_shared();
        DestroyedOutcome::Finished { quit_after }
    } else {
        state.life.hide(crate::platform::reopen::stamp);
        state.shared.set_visible(false);
        state.native_handle.set_shown(false);
        DestroyedOutcome::KeptRunning { quit_after }
    }
}

/// Whether a window entering an unseen state (`Host::covered`, `Host::hide_window`, or
/// `Host::destroyed` under `keep_running`) should call `RuntimeCore::drop_images()` after
/// `RestEvent::Unseen`.
///
/// Launchers keep their atlas warm for instant re-open. Non-launcher windows under an active
/// `GpuBudget` rely on `RestEvent::Unseen` (`RuntimeCore::rest_unseen()`) to demote budgeted heads
/// to `Volatile` while keeping shared tails, atlas pages, and warm `El::memo` entries intact;
/// when `release_gpu_when_closed` is enabled, `Host::release()` immediately calls
/// `RuntimeCore::release_hidden()` (which calls `drop_images()`). Without a `GpuBudget`,
/// non-launcher windows still drop images immediately (#2675).
#[doc(hidden)]
pub const fn should_drop_images_on_unseen(launcher: bool, gpu_budget_active: bool) -> bool {
    !launcher && !gpu_budget_active
}
