//! The event loop hosts: building every window and overlay, their slots and proxies, the
//! startup errors a launch reports, and the loop cleanup turn.

use super::*;

/// Admits `spec` when its key is non-empty and not held by any live (`!finished`) host.
/// Otherwise rejects it by closing its returned [`WindowHandle`] (and independent `AppHandle`
/// queues) with a failure message naming the error.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn admit_open_spec<H: ?Sized>(
    hosts: &[Option<Box<H>>],
    spec: AnyWindowSpec,
    is_finished: impl Fn(&H) -> bool,
    key_of: impl Fn(&H) -> Option<&str>,
) -> Option<AnyWindowSpec> {
    let key = spec.key();
    if key.is_empty() {
        let reason = "empty window key".to_owned();
        eprintln!("rune: {reason}");
        spec.reject(reason);
        return None;
    }
    if hosts.iter().flatten().any(|h| !is_finished(h) && key_of(h) == Some(key)) {
        let reason = format!("a window keyed {key:?} is already open");
        eprintln!("rune: {reason}");
        spec.reject(reason);
        return None;
    }
    Some(spec)
}

/// Collects startup creation errors from finished hosts and returns whether any loop-keeping host
/// remains alive. When another loop-keeping host stays alive or one has already created a window,
/// a finished host's startup error is logged to stderr; otherwise the first error is stored in
/// `startup_error` so `run` / `try_run` returns it.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn collect_startup_errors(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    any_shown: &mut bool,
    startup_error: &mut Option<String>,
) -> bool {
    *any_shown |= hosts.iter().flatten().any(|h| h.keeps_loop() && h.has_shown());
    let keeps_running = hosts.iter().flatten().any(|h| h.keeps_loop() && !h.finished());
    for host in hosts.iter_mut().flatten().filter(|h| h.finished()) {
        if let Some(error) = host.take_startup_error() {
            if keeps_running || *any_shown {
                eprintln!("rune: {error}");
            } else if startup_error.is_none() {
                *startup_error = Some(error);
            }
        }
    }
    keeps_running
}

/// Drops parked `(Arc<Gpu>, Renderer)` holds across `hosts` whenever a parked device is lost or
/// terminal-latched, `gpu_pool` is empty or rotated to another `Gpu`, or no non-parked live owner
/// remains (`strong_count <= parked_count_for(gpu_id)`).
#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
pub(in crate::window) fn reconcile_parked_hosts<H: ?Sized>(
    hosts: &mut [Option<Box<H>>],
    pool_gpu_id: Option<usize>,
    info: impl Fn(&H) -> Option<ParkedGpuInfo>,
    mut drop_parked: impl FnMut(&mut H),
) -> usize {
    let mut parked_counts: Vec<(usize, usize)> = Vec::new();
    for host in hosts.iter().flatten() {
        if let Some(p) = info(host) {
            if let Some((_, count)) = parked_counts.iter_mut().find(|(id, _)| *id == p.gpu_id) {
                *count += 1;
            } else {
                parked_counts.push((p.gpu_id, 1));
            }
        }
    }
    if parked_counts.is_empty() {
        return 0;
    }
    let mut dropped = 0;
    for host in hosts.iter_mut().flatten() {
        if let Some(p) = info(host) {
            let Some((_, count)) = parked_counts.iter_mut().find(|(id, _)| *id == p.gpu_id) else {
                continue;
            };
            let pool_rotated = pool_gpu_id != Some(p.gpu_id);
            let no_live_owners = p.strong_count <= *count;
            if p.invalid || pool_rotated || no_live_owners {
                drop_parked(host);
                *count -= 1;
                dropped += 1;
            }
        }
    }
    dropped
}

/// Builds every host, attaching its shortcut and menu guards, before any resumes: a window's
/// first updates drain on resume and may register on a later window.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn start_all<T, H>(items: Vec<T>, mut build: impl FnMut(usize, T) -> Option<H>, resume: impl FnMut(&mut H)) -> Vec<Option<H>> {
    let mut hosts: Vec<_> = items.into_iter().enumerate().map(|(slot, item)| build(slot, item)).collect();
    hosts.iter_mut().flatten().for_each(resume);
    hosts
}

/// Drains pending overlays in batches, polling the session lock after each non-empty batch is
/// taken and before it connects. A `lock_session` pushed before its lock overlays were queued
/// (including while an earlier overlay batch was connecting) is then requested before any lock
/// surface in the batch tries to attach.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn drain_overlay_batches<W, O>(
    state: &mut W,
    mut take: impl FnMut(&mut W) -> Vec<O>,
    mut poll_lock: impl FnMut(&mut W),
    mut connect: impl FnMut(&mut W, Vec<O>),
) {
    loop {
        let batch = take(state);
        if batch.is_empty() {
            return;
        }
        poll_lock(state);
        connect(state, batch);
    }
}

pub(super) type Factory = Box<dyn FnOnce(&[Display]) -> Vec<AnyWindowSpec>>;

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct Windows {
    pub(super) factory: Option<Factory>,
    pub(super) args: Args,
    pub(super) proxy: EventLoopProxy<WakeEvent>,
    pub(super) hosts: Vec<Option<Box<dyn AnyHost>>>,
    // Weak pool preserves release_gpu_when_closed when the last GPU owner closes.
    pub(super) gpu: Rc<RefCell<Weak<Gpu>>>,
    /// Deferred non-blocking retirements handed off by closed windows whose last GPU submission
    /// was still in flight when their `Host` dropped.
    pub(super) retired_gpus: retire::RetireSet,
    /// True once any loop-keeping host has created a native window.
    pub(super) any_shown: bool,
    /// First startup window creation error when no loop-keeping host stays alive or ever showed.
    pub(super) startup_error: Option<String>,
    /// First panic caught at the macOS `ApplicationHandler` boundary, re-raised after `run_app` returns.
    #[cfg(target_os = "macos")]
    pub(super) panic: panic_trap::PanicTrap,
    /// Fatal Wayland display error captured while `ActiveEventLoop` is still alive.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub(super) display_error: Option<String>,
    /// Scheduling state for waking winit on Wayland display reads and draining mid-turn layer events.
    pub(super) wayland_wake: wayland_wake::State,
    /// `App::on_display_close` hooks collected from started windows, run once on the UI thread
    /// before the event loop drops windows and tears down the native display.
    pub(super) on_display_close: Vec<crate::app::OnDisplayClose>,
    /// `App::on_displays` hooks, last snapshot, and platform display-change watcher.
    pub(super) display_watch: displays::DisplayWatch,
    /// Platform system sleep/wake and screen-lock watcher for `App::on_power`.
    pub(super) power_watch: crate::power::PowerWatch,
    /// Opt-in platform clipboard change watcher for `App::on_clipboard_change`.
    pub(super) clipboard_watch: crate::clipboard::watch::ClipboardWatch,
    /// Wayland `ext_session_lock_v1` lifecycle controller (reports `Unsupported` off Wayland).
    pub(super) session_lock: session_lock::SessionLockController,
    /// Front-to-back host focus/open order for cross-window in-app drag z-order fallback.
    pub(super) focus_order: app_drag::FocusOrder,
    /// Closed overlay host slots available for reuse by subsequent overlays.
    pub(super) free_overlay_slots: Vec<usize>,
    /// Bounded background cleanup phase controller (`App::on_quit_cleanup`).
    pub(super) quit_cleanup: crate::quit::cleanup::CleanupDriver,
    /// Deferred programmatic quit/relaunch waiting on Wayland `flash(true)` confirmation.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub(super) deferred_flash_quit: crate::platform::wayland::flash::QuitDefer,
    /// Desktop dev-restart state handoff (`App::dev_state` + `RUNE_DEV_STATE_FILE`).
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    pub(super) dev_state: Option<dev_state::DevStateBridge>,
    /// Optional live inspector and synthetic input socket (`--inspect-socket`).
    #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))]
    pub(super) inspect: Option<host::inspect::InspectBridge>,
}
#[cfg(not(target_arch = "wasm32"))]
impl Windows {
    /// On macOS, catches panics before they cross winit's `extern "C"` AppKit delegate or view
    /// boundary, skips subsequent callbacks, and requests loop exit so `run` re-raises the
    /// original panic once `run_app` returns. Inside a nested tracking or modal run-loop mode
    /// where `event_loop.exit()` cannot return from `[NSApp run]`, logs the mode and re-raises
    /// immediately rather than hanging.
    #[cfg(target_os = "macos")]
    pub(super) fn guard(&mut self, event_loop: &ActiveEventLoop, f: impl FnOnce(&mut Self)) {
        if self.panic.is_panicking() {
            return;
        }
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self))) {
            for host in self.hosts.iter_mut().flatten() { host.stop_pacing(); }
            if let Some(mode) = panic_trap::nested_run_loop_mode() {
                eprintln!("rune: panic inside macOS nested run-loop mode {mode} cannot unwind out of run()");
                std::panic::resume_unwind(payload);
            }
            if self.panic.record(payload) {
                event_loop.exit();
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[inline(always)]
    pub(super) fn guard(&mut self, _event_loop: &ActiveEventLoop, f: impl FnOnce(&mut Self)) {
        f(self);
    }
    /// Starts the windows `crate::open_window` asked for this turn, in fresh slots, each like
    /// a window the factory returned but without `--scene` or `--size`, which describe the
    /// launch's windows.
    fn open_requested(&mut self, event_loop: &ActiveEventLoop) {
        if self.factory.is_some() { return; }
        loop {
            let mut raw = crate::windows::take_opened();
            for host in self.hosts.iter_mut().flatten() {
                if !host.finished() && host.has_pending_shared_windows() {
                    raw.extend(host.take_pending_shared_windows());
                }
            }
            let specs = crate::windows::flatten(raw);
            if specs.is_empty() { return; }
            let wayland = is_wayland(event_loop);
            for spec in specs {
                let Some(spec) = admit_open_spec(&self.hosts, spec, |h| h.finished(), |h| h.key()) else {
                    continue;
                };
                let mut args = self.args.clone();
                (args.scene, args.size, args.stage) = (None, None, None);
                let mut overlays = Vec::new();
                let mut on_displays = Vec::new();
                #[cfg(all(debug_assertions, not(target_os = "android")))]
                let mut empty_dev_states = std::collections::HashMap::new();
                let slot = self.hosts.len();
                let host = spec.start(args, Start { proxy: self.proxy.clone(), slot, gpu: self.gpu.clone(), wayland, traced: false, dynamic: true, #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))] inspect_socket: self.inspect.is_some(), overlays: &mut overlays, on_display_close: &mut self.on_display_close, on_displays: &mut on_displays, #[cfg(all(debug_assertions, not(target_os = "android")))] dev_states: &mut empty_dev_states });
                self.hosts.push(host);
                let mut live = false;
                if let Some(Some(host)) = self.hosts.get_mut(slot) {
                    host.resumed(event_loop);
                    live = !host.finished();
                    if live {
                        self.focus_order.promote(slot);
                    }
                }
                if live {
                    self.display_watch.add_hooks(on_displays, event_loop, None, &self.proxy);
                    self.connect_overlays(overlays, event_loop);
                }
            }
            app_events::sync_quit_request_hooks(&self.hosts);
            self.power_watch.sync(&self.hosts, &self.proxy);
            self.clipboard_watch.sync(&self.hosts, &self.proxy);
        }
    }

    fn take_requested_overlays(&mut self) -> Vec<Box<dyn crate::overlay::PendingOverlay>> {
        let mut overlays = Vec::new();
        for host in self.hosts.iter_mut().flatten() {
            if !host.finished() && host.has_pending_overlays() {
                overlays.extend(host.take_pending_overlays());
            }
        }
        overlays
    }

    /// Builds and connects any overlays queued through `AppHandle::overlay`.
    fn connect_requested_overlays(&mut self, event_loop: &ActiveEventLoop) {
        if self.factory.is_some() { return; }
        drain_overlay_batches(
            self,
            Self::take_requested_overlays,
            |this| this.session_lock.poll(event_loop),
            |this, overlays| this.connect_overlay_batch(overlays, event_loop),
        );
    }

    pub(super) fn connect_overlays(&mut self, overlays: Vec<Box<dyn crate::overlay::PendingOverlay>>, event_loop: &ActiveEventLoop) {
        if overlays.is_empty() { return; }
        self.session_lock.poll(event_loop);
        self.connect_overlay_batch(overlays, event_loop);
    }

    fn connect_overlay_batch(&mut self, overlays: Vec<Box<dyn crate::overlay::PendingOverlay>>, event_loop: &ActiveEventLoop) {
        for mut overlay in overlays {
            let reused = self.free_overlay_slots.pop();
            let slot = reused.unwrap_or(self.hosts.len());
            let proxy = self.proxy.clone();
            let frame_proxy = proxy.clone();
            #[cfg(target_os = "windows")]
            let ticket_proxy = proxy.clone();
            let slot_proxy = proxy.clone();
            let app_woken = WakeGate::new();
            let wake = app_woken.waker(move || proxy.send_event(WakeEvent::App(slot)).is_ok());
            overlay.set_app_wake_gate(app_woken);
            #[cfg(target_os = "windows")]
            overlay.set_slot_wake_ticketed(Arc::new(move |ticket| {
                ticket_proxy.send_event(WakeEvent::FrameSlot(slot, ticket)).ok();
            }));
            overlay.connect(wake,
                Arc::new(move || { frame_proxy.send_event(WakeEvent::DisplayTick(slot)).ok(); }),
                Arc::new(move || { slot_proxy.send_event(WakeEvent::FrameSlot(slot, 0)).ok(); }), self.gpu.clone());
            if overlay.prepare_session_lock_app_wake() {
                self.session_lock.poll(event_loop);
            }
            overlay.resumed(event_loop);
            if let Some(slot) = reused {
                self.hosts[slot] = Some(overlay);
            } else {
                self.hosts.push(Some(overlay));
            }
        }
    }

    /// Drains any `Tx::focus_window(key)` requests queued this turn and activates the latest
    /// matching live shown host via `Host::focus`.
    pub(super) fn focus_requested(&mut self, event_loop: &ActiveEventLoop) {
        if self.factory.is_some() { return; }
        if let Some(slot) = app_events::focus_requested_host(
            &mut self.hosts,
            |h| h.take_pending_focus_window(),
            |h| h.finished(),
            |h| h.key(),
            |h| h.focus(event_loop),
        ) {
            self.focus_order.promote(slot);
        }
    }

    pub(super) fn cleanup(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        if self.panic.is_panicking() {
            return;
        }
        if !event_loop.exiting() {
            self.session_lock.poll(event_loop);
            if !self.quit_cleanup.is_active() {
                self.open_requested(event_loop);
                self.connect_requested_overlays(event_loop);
            }
            self.focus_requested(event_loop);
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
            self.power_watch.shutdown();
            self.clipboard_watch.shutdown();
        }
        let closed_overlays: Vec<usize> = if !(no_main && fast_exit) {
            self.hosts
                .iter()
                .enumerate()
                .filter_map(|(i, h)| {
                    h.as_ref()
                        .filter(|h| h.finished() && !h.keeps_loop() && h.key().is_none())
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
            self.power_watch.sync(&self.hosts, &self.proxy);
            self.clipboard_watch.sync(&self.hosts, &self.proxy);
        }
        if should_exit && !(ok && crate::quit::programmatic_quit()) {
            event_loop.exit();
        }
    }

    #[cfg(all(debug_assertions, not(target_os = "android")))]
    pub(super) fn collect_dev_states(&mut self) -> Vec<(String, Vec<u8>)> {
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
    pub(super) fn reconcile_parked_gpus(&mut self) {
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

    pub(super) fn needs_wayland_flash_cleanup(&self) -> bool {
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

    pub(super) fn reconcile_wayland_flash_quit(&mut self, event_loop: &ActiveEventLoop, ok: bool) {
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

    pub(super) fn cancel_wayland_flash_for_session_end(&mut self, event_loop: &ActiveEventLoop) {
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

    pub(super) fn reset_wayland_flash_wait(&mut self) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.deferred_flash_quit.clear();
            crate::platform::wayland::flash::reset_thread_state();
        }
    }

    pub(super) fn apply_wayland_wake(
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

/// What a window needs from the shell to start, whatever its state type.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Start<'a> {
    pub(super) proxy: EventLoopProxy<WakeEvent>,
    pub(super) slot: usize,
    pub(super) gpu: Rc<RefCell<Weak<Gpu>>>,
    pub(super) wayland: bool,
    /// Whether this window records `--native` traces.
    pub(super) traced: bool,
    /// True for windows opened dynamically (`open_window` / `open_shared_window`).
    pub(super) dynamic: bool,
    /// True when the event loop has an active `--inspect-socket` bridge.
    #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))]
    pub(super) inspect_socket: bool,
    pub(super) overlays: &'a mut Vec<Box<dyn crate::overlay::PendingOverlay>>,
    pub(super) on_display_close: &'a mut Vec<crate::app::OnDisplayClose>,
    pub(super) on_displays: &'a mut Vec<crate::app::OnDisplays>,
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    pub(super) dev_states: &'a mut std::collections::HashMap<String, Vec<u8>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Start<'_> {
    fn inherit_args(&self, mut inherited: Args) -> Args {
        if inherited.native && !self.traced {
            inherited.trace = None;
            inherited.frames = None;
        }
        inherited
    }
}

/// Starts one window's host, or renders it headless when its own arguments ask for that.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn start<S: 'static>(mut spec: WindowSpec<S>, handle: Option<WindowHandle>, keeps_loop: bool, inherited: Args, cx: Start<'_>) -> Option<Box<dyn AnyHost>> {
    let args = spec.app.resolve_args(cx.inherit_args(inherited));
    #[cfg(not(any(feature = "tooling", debug_assertions)))]
    if args.headless() { crate::tooling::die(crate::tooling::WITHOUT_TOOLING); }
    #[cfg(any(feature = "tooling", debug_assertions))]
    if args.headless() {
        let scale = args.scale.unwrap_or(2.0);
        crate::tooling::finish_start(crate::tooling::headless_window_spec_keyed(spec.key, spec.app, spec.options, handle, !keeps_loop, args, scale));
        return None;
    }
    let incoming = crate::open_url::incoming::listen(&spec.app);
    Some(Box::new(Host::new(spec, handle, args, cx, keeps_loop, incoming)))
}

/// Starts a secondary native window sharing `shared_state` with its primary window.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn start_shared<S: 'static>(
    spec: crate::SharedWindowSpec<S>,
    shared_state: Rc<crate::runtime::SharedState<S>>,
    handle: WindowHandle,
    inherited: Args,
    cx: Start<'_>,
) -> Option<Box<dyn AnyHost>> {
    let args = cx.inherit_args(inherited);
    Some(Box::new(Host::new_shared(spec, shared_state, handle, args, cx)))
}
