//! The event loop cleanup turn and the Wayland flash-quit, wake and parked-GPU reconciliation it drives.

use super::*;

impl Windows {
    #[doc(hidden)] pub fn cleanup(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        if self.panic.is_panicking() {
            return;
        }
        if !event_loop.exiting() {
            self.session_lock.poll(event_loop);
            if !self.quit_cleanup.is_active()
                && !crate::quit::quitting()
                && !crate::quit::cleanup::has_pending_quit()
            {
                self.open_requested(event_loop);
                self.connect_requested_overlays(event_loop);
            } else {
                self.reject_requested_opens();
            }
            self.dispatch_window_txs(event_loop);
            self.focus_requested(event_loop);
        } else {
            self.reject_requested_opens();
            self.drop_pending_window_txs();
        }
        let _ = collect_startup_errors(&mut self.hosts, &mut self.any_shown, &mut self.startup_error);
        let ok = self.startup_error.is_none();
        self.reconcile_wayland_flash_quit(event_loop, ok);
        if let Some(pending) = crate::quit::cleanup::take_pending_quit()
            && !event_loop.exiting()
            && ok
        {
            self.begin_quit_cleanup(event_loop, pending.after, pending.reason, pending.terminate_open);
        }
        if self.quit_cleanup.is_active() {
            self.focus_order.retain(|slot| {
                self.hosts
                    .get(slot)
                    .and_then(Option::as_ref)
                    .is_some_and(|h| !h.finished())
            });
            app_events::sync_quit_request_hooks(&self.hosts);
            return;
        }
        if matches!(self.quit_cleanup.state, crate::quit::cleanup::CleanupState::Done { .. }) {
            self.focus_order.retain(|slot| {
                self.hosts
                    .get(slot)
                    .and_then(Option::as_ref)
                    .is_some_and(|h| !h.finished())
            });
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let fast_exit = ok && crate::quit::fast_exit_hook().is_some();
        #[cfg(target_arch = "wasm32")]
        let fast_exit = false;
        let exiting = event_loop.exiting();
        let no_main = !self.hosts.iter().flatten().any(|h| h.keeps_loop() && !h.finished());
        if no_main && !exiting && ok && !app_events::collect_quit_cleanup_hooks(&self.hosts).0.is_empty() {
            self.begin_quit_cleanup(event_loop, crate::quit::After::Exit, crate::QuitReason::User, true);
            self.focus_order.retain(|slot| {
                self.hosts
                    .get(slot)
                    .and_then(Option::as_ref)
                    .is_some_and(|h| !h.finished())
            });
            app_events::sync_quit_request_hooks(&self.hosts);
            return;
        }
        if no_main && !exiting {
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            if ok && self.dev_state.as_ref().is_some_and(|b| !b.saved_for_restart()) {
                let entries = self.collect_dev_states();
                if let Some(bridge) = self.dev_state.as_mut() {
                    let _ = bridge.save_sync(entries, dev_state::SAVE_TIMEOUT);
                }
            }
            self.display_watch.shutdown();
            self.active_space_watch.shutdown();
            self.power_watch.shutdown();
            self.clipboard_watch.shutdown();
            self.memory_pressure.shutdown();
            self.network_watch.shutdown();
            self.input_source_watch.shutdown();
            self.clock_watch.shutdown();
        }
        if !no_main && !exiting {
            for host in self.hosts.iter_mut().flatten() {
                host.reap_if_orphaned_owner();
            }
        }
        let closed_overlays: Vec<usize> = if !(no_main && fast_exit) {
            self.hosts
                .iter()
                .enumerate()
                .filter_map(|(i, h)| {
                    h.as_ref()
                        .filter(|h| h.finished() && !h.keeps_loop() && h.key().is_none() && !h.is_retired_owner())
                        .map(|_| i)
                })
                .collect()
        } else {
            Vec::new()
        };
        if !no_main && !exiting {
            for host in self.hosts.iter_mut().flatten() {
                if host.finished() {
                    host.cancel_menus();
                    if let Some(window_host) = host.as_inspect_host() {
                        window_host.release_gpu_for_drop(|gpu| {
                            self.retired_gpus.retire_now(&gpu, crate::time::now());
                        });
                    }
                }
            }
        }
        let should_exit = app_events::cleanup_hosts(&mut self.hosts, &mut self.on_display_close, !exiting && ok, exiting, fast_exit, crate::quit::send);
        self.focus_order.retain(|slot| {
            self.hosts
                .get(slot)
                .and_then(Option::as_ref)
                .is_some_and(|h| !h.finished())
        });
        self.free_overlay_slots.extend(closed_overlays);
        #[cfg(not(target_os = "macos"))]
        if !should_exit {
            self.reconcile_parked_gpus();
        }
        self.retired_gpus.prune_inactive();
        // Another window's quit: a menu still tracking would hold the loop open.
        if exiting || should_exit {
            for host in self.hosts.iter_mut().flatten() { host.cancel_menus(); }
        }
        if !exiting && !should_exit {
            let _ = self.display_watch.sync_hosts(&self.hosts, event_loop, None, &self.proxy);
            self.active_space_watch.sync(&self.hosts, &self.proxy);
            self.power_watch.sync(&self.hosts, &self.proxy);
            self.clipboard_watch.sync(&self.hosts, &self.proxy);
            self.network_watch.sync(&self.hosts, &self.proxy);
            self.input_source_watch.sync(&self.hosts, &self.proxy);
            self.clock_watch.sync(&mut self.hosts, &self.proxy);
        }
        if should_exit && !(ok && crate::quit::programmatic_quit()) {
            event_loop.exit();
        }
    }

    #[cfg(all(debug_assertions, not(target_os = "android")))]
    #[doc(hidden)] pub fn collect_dev_states(&mut self) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        for host in self.hosts.iter_mut().flatten() {
            if let Some(key) = host.key().map(str::to_owned)
                && let Some(bytes) = host.save_dev_state()
            {
                out.push((key, bytes));
            }
        }
        out
    }

    /// Drops any parked `(Arc<Gpu>, Renderer)` across hosts when the device is lost, `gpu_pool`
    /// rotated or cleared, or no live non-parked owner still holds that `Gpu`.
    #[cfg(not(target_os = "macos"))]
    #[doc(hidden)] pub fn reconcile_parked_gpus(&mut self) {
        let pool_gpu_id = self
            .gpu
            .borrow()
            .upgrade()
            .filter(|gpu| !gpu.is_lost())
            .map(|gpu| Arc::as_ptr(&gpu) as usize);
        reconcile_parked_hosts(
            &mut self.hosts,
            pool_gpu_id,
            |h| h.parked_gpu_info(),
            |h| h.drop_parked_gpu(),
        );
    }

    #[doc(hidden)] pub fn needs_wayland_flash_cleanup(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.deferred_flash_quit.is_pending()
                || crate::platform::wayland::flash::has_queued_quit()
                || crate::platform::wayland::flash::any_blocking()
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            false
        }
    }

    #[doc(hidden)] pub fn reconcile_wayland_flash_quit(&mut self, event_loop: &ActiveEventLoop, ok: bool) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            use crate::platform::wayland::flash::{self, FlashReconcile};
            if !self.deferred_flash_quit.is_pending()
                && !flash::has_queued_quit()
                && !flash::any_blocking()
            {
                return;
            }
            let mode = if self.display_error.is_some() || flash::has_display_error(event_loop) {
                FlashReconcile::CancelForDisplayError
            } else {
                FlashReconcile::Poll
            };
            let mut any_blocking = false;
            for host in self.hosts.iter_mut().flatten() {
                any_blocking |= host.reconcile_wayland_flash(event_loop, mode);
            }
            if let Some(queued) = flash::take_queued_quit() {
                self.deferred_flash_quit.record(queued);
            }
            flash::set_any_blocking(any_blocking);
            if let Some(after) = self.deferred_flash_quit.take_if_ready(any_blocking) {
                flash::set_deferred_quit_active(false);
                if !event_loop.exiting() && ok && crate::quit::request_programmatic_quit(after) {
                    event_loop.exit();
                }
            } else {
                flash::set_deferred_quit_active(self.deferred_flash_quit.is_pending());
            }
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let _ = (event_loop, ok);
    }

    #[doc(hidden)] pub fn cancel_wayland_flash_for_session_end(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            for host in self.hosts.iter_mut().flatten() {
                let _ = host.reconcile_wayland_flash(
                    event_loop,
                    crate::platform::wayland::flash::FlashReconcile::CancelForSessionEnd,
                );
            }
            self.deferred_flash_quit.clear();
            crate::platform::wayland::flash::reset_thread_state();
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let _ = event_loop;
    }

    #[doc(hidden)] pub fn reset_wayland_flash_wait(&mut self) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.deferred_flash_quit.clear();
            crate::platform::wayland::flash::reset_thread_state();
        }
    }

    #[doc(hidden)] pub fn apply_wayland_wake(
        &self,
        event_loop: &ActiveEventLoop,
        effects: crate::machine::Effects<wayland_wake::Effect>,
    ) {
        for effect in effects {
            match effect {
                wayland_wake::Effect::SetWakeOnRead(on) => {
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    winit::platform::wayland::ActiveEventLoopExtWayland::set_wake_on_wayland_read(event_loop, on);
                    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
                    let _ = (event_loop, on);
                }
                wayland_wake::Effect::SendWake => {
                    self.proxy.send_event(WakeEvent::LayerPending).ok();
                }
            }
        }
    }
}
