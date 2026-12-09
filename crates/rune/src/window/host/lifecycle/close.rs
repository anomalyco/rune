//! Close requests, closing, hiding, winding down and releasing a window.

use super::*;
use crate::window::DriverBridge;

impl Host {
    /// Handles a native `WindowEvent::CloseRequested`. Runs [`App::on_close_request`] inside a
    /// normal update transaction before hiding the window or changing `Life`/`FirstFrame`;
    /// `CloseResponse::Defer` keeps the window open, applies any `Tx` requests made in the hook,
    /// and schedules a redraw (or covered frame / pending wakes).
    pub(in crate::window) fn close_requested(&mut self, event_loop: &ActiveEventLoop) {
        self.close_requested_with_native_dialogs(event_loop, true);
    }

    pub(super) fn close_requested_with_native_dialogs(&mut self, event_loop: &ActiveEventLoop, native_dialogs: bool) {
        if crate::quit::cleanup::is_active()
            && (self.closed_for_quit_cleanup || self.app.keep_visible_during_quit_cleanup())
        {
            return;
        }
        let closes = self.closes();
        let decision = close_request_core(
            &mut *self.app,
            &mut self.clipboard,
            closes,
            event_loop.exiting(),
            &mut self.ends_app,
        );
        match decision {
            CloseDecision::Close => {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                self.cancel_wayland_flash();
                self.close(event_loop);
            }
            CloseDecision::Defer => {
                self.shell_with_native_dialogs(event_loop, native_dialogs);
                if self.life.finished() || event_loop.exiting() || self.gpu_loss_failed() {
                    return;
                }
                if let Some(w) = self.shown_win() {
                    if !self.life.covered() && !w.minimized() {
                        w.request_redraw();
                    } else {
                        let _guard = (!native_dialogs).then(crate::compose::suppress_offscreen_dialogs);
                        self.covered_frame();
                        self.shell_with_native_dialogs(event_loop, native_dialogs);
                    }
                } else {
                    self.app.rt_mut().schedule_pending_wakes();
                }
            }
        }
    }

    /// Handles an OS application-level quit request on this host. Runs [`App::on_quit_request`]
    /// inside a normal update transaction, applies any `Tx` shell requests (for example `Tx::quit`
    /// or `Tx::show_window`), and on `QuitResponse::Defer` requests a redraw (or covered frame /
    /// pending wakes) so a confirmation dialog draws immediately once AppKit leaves modal mode.
    pub(in crate::window) fn quit_request_in_turn(&mut self, event_loop: &ActiveEventLoop, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        let response = quit_request_core(
            &mut *self.app,
            &mut self.clipboard,
            self.life.finished(),
            event_loop.exiting(),
            reason,
        )?;
        self.shell(event_loop);
        if response == crate::QuitResponse::Defer
            && !self.life.finished()
            && !event_loop.exiting()
            && !crate::quit::quitting()
            && !crate::quit::cleanup::has_pending_quit()
        {
            if let Some(w) = self.shown_win() {
                if !self.life.covered() && !w.minimized() {
                    w.request_redraw();
                } else {
                    self.covered_frame();
                    self.shell(event_loop);
                }
            } else {
                self.app.rt_mut().schedule_pending_wakes();
            }
        }
        Some(response)
    }

    /// Runs `App::on_quit_cleanup` inside a normal update transaction, flushes clipboard
    /// updates, records any `Tx::relaunch` upgrade, and triggers a redraw (or covered frame /
    /// pending wakes) so a kept-visible progress window paints immediately.
    pub(in crate::window) fn quit_cleanup_hook_in_turn(
        &mut self,
        _event_loop: &ActiveEventLoop,
        cleanup: crate::QuitCleanup,
    ) {
        let (redraw, relaunch) =
            quit_cleanup_hook_core(&mut *self.app, &mut self.clipboard, self.life, cleanup);
        if relaunch {
            let reason = crate::quit::quit_reason().unwrap_or(crate::QuitReason::User);
            let _ = crate::quit::send(crate::quit::Event::Start {
                ending: false,
                after: crate::quit::After::Relaunch,
                reason,
            });
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.flush_wayland_external_links(None);
        if redraw {
            if let Some(w) = self.shown_win() {
                if !self.life.covered() && !w.minimized() {
                    w.request_redraw();
                } else {
                    self.covered_frame();
                }
            } else {
                self.app.rt_mut().schedule_pending_wakes();
            }
        } else if !self.life.finished() {
            self.app.rt_mut().schedule_pending_wakes();
        }
    }

    /// Programmatic window close (`WindowHandle::close`, `AppHandle::close`, `Tx::close_window`):
    /// defers on Wayland while an opted-in, non-latched `flash(true)` wait is still pending.
    pub(in crate::window) fn close_programmatic(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.try_defer_close_for_wayland_flash(event_loop) {
            return;
        }
        self.close(event_loop);
    }

    pub(in crate::window) fn close(&mut self, event_loop: &ActiveEventLoop) {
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
            self.app.share_cancel();
            self.app.user_presence_cancel();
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
        self.reset_frame_hold();
        self.app.rt_mut().minimize_step(MinimizeEvent::Lost);
        if let Some(w) = &mut self.win {
            w.first_frame.hide();
            #[cfg(target_os = "macos")]
            { w.native.prime.stop(); w.reset_launch_display(); w.native.dot_cycles.clear(); }
        }
        self.secure_input.set(false);
        self.idle_inhibit.release();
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
                w.native.drop_target = None;
                w.native.direct_manipulation = None;
                w.native.native_views.detach_all();
                self.menus.detach_window();
                crate::platform::win32::destroy_window_now(&w.window);
                crate::marks::mark("window.destroyed");
            }
            self.clear_native_handle();
        }
        self.app.set_live_visible(false);
        // While the window still shows its last frames.
        if let Some(trace) = &mut self.trace { trace.settle_presents(crate::frame::present_time::SETTLE); }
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
            self.app.share_cancel();
            self.app.user_presence_cancel();
            self.app.frame_capture_cancel(crate::CaptureError::WindowClosed);
            self.cancel_window_after_presented();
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

    /// Marks this host permanently finished, closing its `WindowHandle` and `AppHandle` queues
    /// so queued and subsequent requests drop instead of waking a dead slot.
    pub(in crate::window) fn finish_host(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(window) = self.native_handle.native_window() {
            crate::taskbar::linux::remove(u64::from(window.id()));
        }
        self.life.finish();
        self.native_handle.mark_closed(None);
        self.app.close_shared();
    }

    /// Creates the native window. On failed initial creation, finishes the host (running
    /// `on_open_failed` then `on_close` once, freeing its key, and closing its handles) unless
    /// this is a startup `keep_running` / `windowless` host or a window that already showed.
    pub(in crate::window) fn create(&mut self, event_loop: &ActiveEventLoop, token: Option<String>, focus: bool) {
        let result = self.try_create(event_loop, token, focus);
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

    pub(crate) fn finish_create(&mut self, result: Result<(), String>) {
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
            self.idle_inhibit.release();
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
    pub(super) fn clear_native_handle(&self) {
        #[cfg(target_os = "linux")]
        if let Some(window) = self.native_handle.native_window() {
            crate::taskbar::linux::remove(u64::from(window.id()));
        }
        *crate::sync::lock_unpoisoned(&self.native_handle.native.window) = std::sync::Weak::new();
        self.native_handle.native.ready.store(false, Ordering::Release);
        self.native_handle.native.number.store(0, Ordering::Release);
        self.native_handle.native.concealed.store(false, Ordering::Release);
        self.native_handle.set_transient_outcome(None);
    }

    /// Whether a close runs `on_close` (`Life::closes`).
    pub(in crate::window) fn closes(&self) -> bool { self.life.closes(self.keep_running, self.win.is_some()) }

    pub(in crate::window) fn close_hook(&mut self) {
        self.app.rt_mut().cancel_pending_pastes();
        self.app.run_on_close();
        // Before the window hides or the app exits: a lock or clear must reach the worker.
        self.clipboard.flush_core(self.app.rt_mut());
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.flush_wayland_external_links(None);
    }

    pub(in crate::window) fn hide(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.deferred_flash_close.clear();
        self.hide_window(event_loop, false);
    }

    fn hide_window(&mut self, event_loop: &ActiveEventLoop, already_hidden: bool) {
        if !already_hidden {
            self.record_live_window_state();
        }
        let rest_before = self.rest;
        self.rest_step(RestEvent::Unseen);
        let rest_ran = super::super::shell_requests::rest_hook_ran(rest_before, self.rest);
        if rest_ran {
            self.clipboard.flush_core(self.app.rt_mut());
        }
        self.stop_showing();
        self.wind_down();
        let launcher = self.launcher();
        if !launcher {
            self.app.rt_mut().drop_images();
        }
        if self.release_gpu && !launcher {
            self.release();
        } else if is_wayland(event_loop) {
            // Wayland has no hidden toplevel: unmap by destroying, recreate on open.
            self.notify_window_released();
            self.reset_frame_presented();
            self.win = None;
            self.clear_native_handle();
            let rt = self.app.rt_mut();
            rt.set_window_backdrop(crate::WindowBackdrop::None);
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            {
                rt.set_window_backdrop_supported_mask(0);
                rt.set_wayland_blur_materials(false);
                rt.set_backdrop_opaque_fallback(false);
            }
        } else if let Some(w) = self.win.as_mut() {
            w.stop_pacing();
            #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            let _ = w.native.poll_pace.step(crate::window::poll_pace::PollPaceEvent::Reset);
            w.backoff_step(BackoffEvent::Lapsed);
            w.presented = None;
            // Its hidden frame delivers the focus loss.
            if launcher { w.request_redraw(); }
            #[cfg(target_os = "macos")]
            if crate::window::HiddenDrawable::should_shrink_window(launcher, self.release_gpu) {
                w.shrink_hidden_drawable();
            }
            self.reset_frame_presented();
        }
        if rest_ran {
            self.app.rt_mut().schedule_pending_wakes();
        }
    }

    /// What a window does just before it stops drawing: it leaves `Life` (a window that hid can
    /// be reopened), drops a pending minimize, lands a frame move where it was going, and (macOS)
    /// delivers the Fn key change a hide need not report. No event loop is needed, so a window
    /// whose surface can't be replaced does the same before `wind_down`
    /// (`Host::replace_lost_surface`).
    pub(in crate::window) fn stop_showing(&mut self) {
        self.idle_inhibit.release();
        self.recover_wake.disconnect();
        self.life.hide(crate::platform::reopen::stamp);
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
    pub(in crate::window) fn wind_down(&mut self) {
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
        self.app.rt_mut().keys_lost();
        if let Some(w) = &mut self.win {
            w.first_frame.hide();
            #[cfg(target_os = "macos")]
            { w.native.prime.stop(); w.reset_launch_display(); w.native.dot_cycles.clear(); }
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
        self.app.share_cancel();
        self.app.user_presence_cancel();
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

    /// Gives up the window and surface, and releases or parks the GPU and renderer when closed
    /// (`release_gpu_when_closed`). Outside macOS/wasm, if a healthy shared `Gpu` is kept alive
    /// by sibling windows/overlays, clears surface-specific textures/buffers and parks
    /// `(gpu, renderer)` for instant reopen without recompiling pipelines.
    pub(in crate::window) fn release(&mut self) {
        self.release_inner(true);
    }

    /// Unconditionally drops the window, GPU, and any parked renderer (used when giving up a
    /// repeatedly lost surface).
    pub(in crate::window) fn release_dropping_gpu(&mut self) {
        self.release_inner(false);
    }

    fn release_inner(&mut self, allow_park: bool) {
        self.idle_inhibit.release();
        self.reset_frame_hold();
        self.assert_no_live_frame_texture();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.cancel_wayland_activation();
            self.flush_wayland_external_links(None);
        }
        self.notify_window_released();
        #[cfg(target_os = "windows")]
        self.on_resize_sync_event(crate::window::win32::resize_sync::Event::Destroy);
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        if let Some(w) = self.win.as_mut() {
            let native = &mut w.native;
            native.materials.teardown(native.mode.handover_mut());
        }
        self.reset_frame_presented();
        self.shutdown_retained_present();
        #[cfg(target_os = "windows")]
        self.menus.detach_window();
        self.win = None;
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        self.app.rt_mut().paint.set_windows_acrylic_materials(false);
        self.clear_native_handle();
        // Release compositor holds before inspecting `self.gpu` so `Arc::strong_count(&gpu)`
        // reflects sibling live windows/overlays rather than this window's own compositor.
        self.app.release_compositor_gpu();
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        {
            self.parked_gpu = None;
        }
        self.recover_wake.disconnect();
        match self.gpu.take() {
            Some((gpu, mut renderer)) => {
                #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
                let can_park = should_park_released_gpu(
                    allow_park,
                    true,
                    gpu.is_lost(),
                    self.gpu_loss_failed(),
                    std::sync::Arc::strong_count(&gpu),
                    self.gpu_pool_matches(&gpu),
                );
                self.terminal_loss.prepare_clean_gpu_drop(Some(&gpu));
                #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
                if can_park {
                    renderer.clear_for_park();
                    let rt = self.app.rt();
                    let snap = renderer.residency_snapshot(rt.residency_window_id(), Some(&rt.text.atlas), Some(&rt.images));
                    rt.set_gpu_residency(Some(snap));
                    self.native_handle.set_residency(Some(snap));
                    crate::render::residency::publish_window_residency(snap);
                    self.retire.retire_now(&gpu, crate::time::now());
                    self.parked_gpu = Some((gpu, renderer));
                } else {
                    let lost_epoch = gpu.is_lost().then(|| renderer.device_key().as_u64());
                    self.clear_gpu_residency(lost_epoch);
                    drop(renderer);
                    if std::sync::Arc::strong_count(&gpu) > 1 {
                        self.retire.retire_now(&gpu, crate::time::now());
                    } else {
                        self.retire.clear();
                    }
                }
                #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
                {
                    let _ = (allow_park, &mut renderer);
                    let lost_epoch = gpu.is_lost().then(|| renderer.device_key().as_u64());
                    self.clear_gpu_residency(lost_epoch);
                    drop(renderer);
                    if std::sync::Arc::strong_count(&gpu) > 1 {
                        self.retire.retire_now(&gpu, crate::time::now());
                    } else {
                        self.retire.clear();
                    }
                }
            }
            None => {
                self.clear_gpu_residency(None);
                self.terminal_loss.prepare_clean_gpu_drop(None);
                self.retire.clear();
            }
        }
        let rt = self.app.rt_mut();
        rt.set_window_backdrop(crate::WindowBackdrop::None);
        #[cfg(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
        ))]
        {
            rt.set_window_backdrop_supported_mask(0);
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            rt.set_wayland_blur_materials(false);
            rt.set_backdrop_opaque_fallback(false);
        }
        rt.release_hidden();
    }

    /// Drops this host's GPU-owning state (`trace`, `idle_inhibit`, `win`, compositor GPU holds,
    /// subtree readback buffers, `initial_gpu`, `parked_gpu`, and `gpu`'s `Renderer`) in safe
    /// teardown order, detaches any terminal GPU-loss latch once, and invokes `on_shared` once per
    /// distinct healthy `Arc<Gpu>` still kept alive by another window or overlay.
    ///
    /// Idempotent: after `Windows::cleanup` drains a finished host into its loop-level
    /// `RetireSet`, the subsequent `Drop for Host` returns without double-polling or detaching a
    /// sibling's shared terminal latch.
    pub(in crate::window) fn release_gpu_for_drop(
        &mut self,
        on_shared: impl FnMut(std::sync::Arc<crate::render::Gpu>),
    ) {
        if self.gpu_dropped {
            return;
        }
        self.recover_wake.disconnect();
        self.terminal_loss.disconnect_wake();
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        let has_parked = self.parked_gpu.is_some();
        #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
        let has_parked = false;
        if self.gpu.is_some() || has_parked {
            // Preserve `Host` field drop order (`trace` -> `idle_inhibit` -> `win` -> `gpu`) so
            // tracing and Wayland idle inhibition settle before the surface drops, and surface,
            // compositor holds, and staging readbacks release before `strong_count` or polling.
            self.trace = None;
            self.idle_inhibit.release();
            if self.win.is_some() {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                self.flush_wayland_external_links(None);
                self.notify_window_released();
                #[cfg(target_os = "windows")]
                self.on_resize_sync_event(crate::window::win32::resize_sync::Event::Destroy);
                #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                if let Some(w) = self.win.as_mut() {
                    let native = &mut w.native;
                    native.materials.teardown(native.mode.handover_mut());
                }
                #[cfg(target_os = "windows")]
                self.menus.detach_window();
                self.win = None;
                self.clear_native_handle();
            }
            self.app.release_compositor_gpu();
            self.subtree_readbacks = Default::default();
        }
        self.clear_gpu_residency(None);
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        let parked = &mut self.parked_gpu;
        #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
        let mut no_parked = None;
        #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
        let parked = &mut no_parked;
        crate::window::retire::drain_host_gpus_for_drop(
            &mut self.gpu_dropped,
            &mut self.initial_gpu,
            parked,
            &mut self.gpu,
            &mut self.retire,
            &self.terminal_loss,
            on_shared,
        );
    }
}

/// Host fields updated by [`finish_create_core`] after a native window creation attempt.
pub(in crate::window) struct FinishCreateState<'a> {
    pub(in crate::window) life: &'a mut Life,
    pub(in crate::window) keep_running: bool,
    pub(in crate::window) dynamic: bool,
    pub(in crate::window) shown: bool,
    pub(in crate::window) gpu_loss_failed: bool,
    pub(in crate::window) closed_for_quit_cleanup: &'a mut bool,
    pub(in crate::window) startup_error: &'a mut Option<String>,
    pub(in crate::window) shared: &'a crate::app::SharedCore,
    pub(in crate::window) native_handle: &'a crate::window::WindowHandle,
    pub(in crate::window) app: &'a mut dyn WindowApp,
    pub(in crate::window) clipboard: &'a mut crate::clipboard::Client,
}

/// Completes a native window creation attempt without touching platform handles.
///
/// Returns `true` when the host finished permanently: dynamically opened windows
/// (`open_window` / `open_shared_window`) always finish on a failed first create even if they
/// set `keep_running`, while startup `keep_running` / `windowless` hosts stay alive to retry.
/// When finishing, closes `native_handle` with the failure reason and closes `Shared` before
/// running optional `on_open_failed` followed by `on_close` once; `on_ready` never runs.
pub(in crate::window) fn finish_create_core(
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
                state.app.share_cancel();
                state.app.user_presence_cancel();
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

/// Pure policy deciding whether `Host::close` defers hiding and destroying the last main window
/// so it can stay visible rendering `App::on_quit_cleanup` progress UI.
pub(in crate::window) const fn should_defer_close_for_quit_cleanup(
    quitting: bool,
    already_closed_for_cleanup: bool,
    keep_running: bool,
    keeps_loop: bool,
    keep_visible_during_quit_cleanup: bool,
    hold_last_window_visible: bool,
) -> bool {
    !quitting
        && !already_closed_for_cleanup
        && !keep_running
        && keeps_loop
        && keep_visible_during_quit_cleanup
        && hold_last_window_visible
}

/// Runs a window's `App::on_quit_cleanup` with its completion token, flushes clipboard requests
/// made there, and returns `(should_redraw, requested_relaunch)`.
pub(in crate::window) fn quit_cleanup_hook_core(
    app: &mut dyn WindowApp,
    clipboard: &mut crate::clipboard::Client,
    life: Life,
    cleanup: crate::QuitCleanup,
) -> (bool, bool) {
    if !app.run_on_quit_cleanup(cleanup) {
        return (false, false);
    }
    clipboard.flush_core(app.rt_mut());
    let relaunch = app
        .rt_mut()
        .shell_request
        .take()
        .and_then(Shell::after)
        == Some(crate::quit::After::Relaunch);
    (life.shown(), relaunch)
}

/// Pure policy deciding whether `Host::release` parks `(gpu, renderer)` for instant reopen
/// instead of dropping the compiled `Renderer`.
#[cfg_attr(any(target_os = "macos", target_arch = "wasm32"), allow(dead_code))]
pub(in crate::window) const fn should_park_released_gpu(
    allow_park: bool,
    platform_supports_park: bool,
    gpu_lost: bool,
    gpu_loss_failed: bool,
    strong_count: usize,
    pool_matches: bool,
) -> bool {
    allow_park
        && platform_supports_park
        && !gpu_lost
        && !gpu_loss_failed
        && strong_count > 1
        && pool_matches
}

#[cfg(test)]
#[path = "close_tests.rs"]
mod tests;
