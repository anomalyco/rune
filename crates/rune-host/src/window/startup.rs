//! The event loop hosts: building every window and overlay, their slots and proxies, and the
//! startup errors a launch reports. The loop cleanup turn lives in `cleanup`.

use super::*;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod cleanup;

/// Admits `spec` when its key is non-empty and not held by any live (`!finished`) host.
/// Otherwise rejects it by closing its returned [`WindowHandle`] (and independent `AppHandle`
/// queues) with a failure message naming the error.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cold]
#[inline(never)]
fn reject_empty_window_key(spec: AnyWindowSpec) {
    let reason = "empty window key".to_owned();
    eprintln!("rune: {reason}");
    spec.reject(reason);
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cold]
#[inline(never)]
fn reject_duplicate_window_key(spec: AnyWindowSpec) {
    let reason = format!("a window keyed {:?} is already open", spec.key());
    eprintln!("rune: {reason}");
    spec.reject(reason);
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn admit_open_spec<H: ?Sized>(
    hosts: &[Option<Box<H>>],
    spec: AnyWindowSpec,
    is_finished: impl Fn(&H) -> bool,
    key_of: impl Fn(&H) -> Option<&str>,
) -> Option<AnyWindowSpec> {
    let key = spec.key();
    if key.is_empty() {
        reject_empty_window_key(spec);
        return None;
    }
    if hosts.iter().flatten().any(|h| !is_finished(h) && key_of(h) == Some(key)) {
        reject_duplicate_window_key(spec);
        return None;
    }
    Some(spec)
}

/// Drains pending shared secondary windows queued on every host (including hosts that finished
/// this turn, such as a closing window reopening a shared window inside `on_close`). Returns the
/// drained specs when at least one loop-keeping host remains alive and the app is not quitting;
/// otherwise rejects every drained spec with `"parent window is closed"` so no `WindowHandle`
/// leaks unbound.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn drain_host_shared_windows(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    quitting: bool,
) -> Vec<AnyWindowSpec> {
    let keep_alive = !quitting && hosts.iter().flatten().any(|h| !h.finished() && h.keeps_loop());
    let mut drained = Vec::new();
    for host in hosts.iter_mut().flatten() {
        if host.has_pending_shared_windows() {
            drained.extend(host.take_pending_shared_windows());
        }
    }
    if keep_alive {
        return drained;
    }
    for spec in crate::windows::flatten(drained) {
        spec.reject("parent window is closed".into());
    }
    Vec::new()
}

/// Drains and rejects pending host `pending_shared_windows` and `open_window` specs with
/// `"parent window is closed"` when the event loop is exiting or quit cleanup is active so no
/// returned `WindowHandle` leaks unbound.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn reject_pending_opens(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    opened: Vec<AnyWindowSpec>,
) {
    let _ = drain_host_shared_windows(hosts, true);
    for spec in crate::windows::flatten(opened) {
        spec.reject("parent window is closed".into());
    }
}

/// Collects startup creation errors from finished hosts and returns whether any loop-keeping host
/// remains alive. When another loop-keeping host stays alive or one has already created a window,
/// a finished host's startup error is logged to stderr; otherwise the first error is stored in
/// `startup_error` so `run` / `try_run` returns it.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn collect_startup_errors(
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
#[cfg(not(any(target_os = "macos", target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn reconcile_parked_hosts<H: ?Sized>(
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
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn start_all<T, H>(items: Vec<T>, mut build: impl FnMut(usize, T) -> Option<H>, resume: impl FnMut(&mut H)) -> Vec<Option<H>> {
    let mut hosts: Vec<_> = items.into_iter().enumerate().map(|(slot, item)| build(slot, item)).collect();
    hosts.iter_mut().flatten().for_each(resume);
    hosts
}

/// Drains pending overlays in batches, polling the session lock after each non-empty batch is
/// taken and before it connects. A `lock_session` pushed before its lock overlays were queued
/// (including while an earlier overlay batch was connecting) is then requested before any lock
/// surface in the batch tries to attach.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn drain_overlay_batches<W, O>(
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

#[doc(hidden)] pub type Factory = Box<dyn FnOnce(&[Display]) -> Vec<AnyWindowSpec>>;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub struct Windows {
    #[doc(hidden)] pub factory: Option<Factory>,
    #[doc(hidden)] pub args: Args,
    #[doc(hidden)] pub proxy: EventLoopProxy<WakeEvent>,
    #[doc(hidden)] pub hosts: Vec<Option<Box<dyn AnyHost>>>,
    // Weak pool preserves release_gpu_when_closed when the last GPU owner closes.
    #[doc(hidden)] pub gpu: Rc<RefCell<Weak<Gpu>>>,
    /// Deferred non-blocking retirements handed off by closed windows whose last GPU submission
    /// was still in flight when their `Host` dropped.
    #[doc(hidden)] pub retired_gpus: retire::RetireSet,
    /// True once any loop-keeping host has created a native window.
    #[doc(hidden)] pub any_shown: bool,
    /// First startup window creation error when no loop-keeping host stays alive or ever showed.
    #[doc(hidden)] pub startup_error: Option<String>,
    /// First panic caught at the macOS `ApplicationHandler` boundary, re-raised after `run_app` returns.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub panic: panic_trap::PanicTrap,
    /// Fatal Wayland display error captured while `ActiveEventLoop` is still alive.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub display_error: Option<String>,
    /// Scheduling state for waking winit on Wayland display reads and draining mid-turn layer events.
    #[doc(hidden)] pub wayland_wake: wayland_wake::State,
    /// `App::on_display_close` hooks collected from started windows, run once on the UI thread
    /// before the event loop drops windows and tears down the native display.
    #[doc(hidden)] pub on_display_close: Vec<crate::app::OnDisplayClose>,
    /// `App::on_displays` hooks, last snapshot, and platform display-change watcher.
    #[doc(hidden)] pub display_watch: displays::DisplayWatch,
    /// Lazy macOS active-Space observer driving `on_active_space` hooks (no-op elsewhere).
    #[doc(hidden)] pub active_space_watch: displays::ActiveSpaceWatch,
    /// Platform system sleep/wake and screen-lock watcher for `App::on_power`.
    #[doc(hidden)] pub power_watch: crate::window::shell_hooks::PowerWatch,
    /// Opt-in platform clipboard change watcher for `App::on_clipboard_change`.
    #[doc(hidden)] pub clipboard_watch: crate::overlay::runtime_hooks::shell_presenters::ClipboardWatch,
    /// Desktop OS memory-pressure monitor driving `rest::low_memory()` and `App::on_memory_warning`.
    #[doc(hidden)] pub memory_pressure: crate::platform::memory_pressure::MemoryPressureWatch,
    /// Lazy desktop OS network reachability monitor driving `Cx::network_status` and `App::on_network_change`.
    #[doc(hidden)] pub network_watch: crate::platform::network::NetworkWatch,
    /// Lazy desktop OS keyboard input source / IME monitor driving `Cx::input_source` and `App::on_input_source_change`.
    #[doc(hidden)] pub input_source_watch: crate::platform::input_source::InputSourceWatch,
    /// Lazy zero-polling OS wall-clock and time-zone watcher driving `App::on_clock_change`,
    /// `Cx::clock_generation`, and wall-clock deadline re-evaluation.
    #[doc(hidden)] pub clock_watch: crate::clock::ClockWatch,
    /// Wayland `ext_session_lock_v1` lifecycle controller (reports `Unsupported` off Wayland).
    #[doc(hidden)] pub session_lock: session_lock::SessionLockController,
    /// Front-to-back host focus/open order for cross-window in-app drag z-order fallback.
    #[doc(hidden)] pub focus_order: app_drag::FocusOrder,
    /// Closed overlay host slots available for reuse by subsequent overlays.
    #[doc(hidden)] pub free_overlay_slots: Vec<usize>,
    /// Bounded background cleanup phase controller (`App::on_quit_cleanup`).
    #[doc(hidden)] pub quit_cleanup: crate::quit::cleanup::CleanupDriver,
    /// Deferred programmatic quit/relaunch waiting on Wayland `flash(true)` confirmation.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub deferred_flash_quit: crate::platform::wayland::flash::QuitDefer,
    /// Desktop dev-restart state handoff (`App::dev_state` + `RUNE_DEV_STATE_FILE`).
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    #[doc(hidden)] pub dev_state: Option<dev_state::DevStateBridge>,
    /// Optional live inspector and synthetic input socket (`--inspect-socket`).
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[doc(hidden)] pub inspect: Option<host::inspect::InspectBridge>,
}
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl Windows {
    /// On macOS, catches panics before they cross winit's `extern "C"` AppKit delegate or view
    /// boundary, skips subsequent callbacks, and requests loop exit so `run` re-raises the
    /// original panic once `run_app` returns. Inside a nested tracking or modal run-loop mode
    /// where `event_loop.exit()` cannot return from `[NSApp run]`, logs the mode and re-raises
    /// immediately rather than hanging.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn guard(&mut self, event_loop: &ActiveEventLoop, f: impl FnOnce(&mut Self)) {
        let _wd_turn = crate::watchdog::enter_turn();
        if self.panic.is_panicking() {
            return;
        }
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self))) {
            crate::frame::work_interval::finish_turn();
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
    #[doc(hidden)] pub fn guard(&mut self, _event_loop: &ActiveEventLoop, f: impl FnOnce(&mut Self)) {
        let _wd_turn = crate::watchdog::enter_turn();
        f(self);
    }
    /// Drains and rejects any queued window/shared-window opens while exiting or running quit
    /// cleanup so handles returned during teardown (such as `on_close` calling both
    /// `Tx::open_shared_window` and `Tx::quit`) close immediately instead of leaking unbound.
    #[doc(hidden)] pub fn reject_requested_opens(&mut self) {
        if self.factory.is_some() { return; }
        reject_pending_opens(&mut self.hosts, crate::windows::take_opened());
    }

    /// Resolves a dynamically opened (`open_window`) root's own `App::args` while it is still an
    /// `AnyWindowSpec` (preserving its `WindowHandle` and `secondary = false` until
    /// `window/spec/erased.rs` exposes a `(spec, handle, secondary)` constructor), running it
    /// headless through `super::tooling_hooks::headless_window_spec` when requested.
    #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn resolve_opened_root(
        mut spec: AnyWindowSpec,
        mut args: Args,
    ) -> Option<(AnyWindowSpec, Args)> {
        if args.native {
            args.trace = None;
            args.frames = None;
        }
        // Match `tooling/args.rs::unwrap_parsed` so `--help` calls `crate::app::exit_process`
        // (preserving its `cfg(test)` guard) and parse errors call `crate::app::die`.
        let args = match spec.try_resolve_args(args) {
            Ok(resolved) => resolved,
            Err(crate::app::StartError::Help) => {
                eprintln!("{}", crate::app::tooling_hooks::help_text());
                crate::app::exit_process(0, "--help")
            }
            Err(err) => crate::app::die(&err.message()),
        };
        if args.headless() {
            let scale = args.scale.unwrap_or(2.0);
            crate::app::finish_start(super::tooling_hooks::headless_window_spec(
                spec, args, scale,
            ));
            return None;
        }
        Some((spec, args))
    }

    /// Starts the windows `crate::open_window` asked for this turn, in fresh slots, each like
    /// a window the factory returned but without `--scene` or `--size`, which describe the
    /// launch's windows.
    fn open_requested(&mut self, event_loop: &ActiveEventLoop) {
        if self.factory.is_some() { return; }
        loop {
            let opened = crate::windows::take_opened();
            let shared = drain_host_shared_windows(
                &mut self.hosts,
                crate::quit::quitting() || crate::quit::cleanup::has_pending_quit(),
            );
            if opened.is_empty() && shared.is_empty() { return; }
            #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            let specs = {
                let mut out = Vec::with_capacity(opened.len() + shared.len());
                for root in opened {
                    for (idx, spec) in crate::windows::flatten(std::iter::once(root)).into_iter().enumerate() {
                        out.push((spec, idx == 0));
                    }
                }
                out.extend(crate::windows::flatten(shared).into_iter().map(|spec| (spec, false)));
                out
            };
            #[cfg(not(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
            let specs = {
                let mut raw = opened;
                raw.extend(shared);
                crate::windows::flatten(raw)
            };
            let wayland = is_wayland(event_loop);
            for entry in specs {
                #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
                let (spec, is_opened_root) = entry;
                #[cfg(not(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
                let spec = entry;
                let Some(spec) = admit_open_spec(&self.hosts, spec, |h| h.finished(), |h| h.key()) else {
                    continue;
                };
                let mut args = self.args.clone();
                (args.scene, args.size, args.stage) = (None, None, None);
                #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
                let (spec, args, traced) = if is_opened_root {
                    let Some((spec, resolved)) = Self::resolve_opened_root(spec, args) else {
                        self.hosts.push(None);
                        continue;
                    };
                    (spec, resolved, true)
                } else {
                    (spec, args, false)
                };
                #[cfg(not(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
                let traced = false;
                let mut overlays = Vec::new();
                let mut on_displays = Vec::new();
                #[cfg(all(debug_assertions, not(target_os = "android")))]
                let mut empty_dev_states = std::collections::HashMap::new();
                let slot = self.hosts.len();
                let host = spec.start(args, Start { proxy: self.proxy.clone(), slot, gpu: self.gpu.clone(), wayland, traced, dynamic: true, #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))] inspect_socket: self.inspect.is_some(), overlays: &mut overlays, on_display_close: &mut self.on_display_close, on_displays: &mut on_displays, #[cfg(all(debug_assertions, not(target_os = "android")))] dev_states: &mut empty_dev_states });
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
                    let _ = self.display_watch.add_hooks(on_displays, event_loop, None, &self.proxy);
                    self.connect_overlays(overlays, event_loop);
                    let _ = self.display_watch.sync_hosts(&self.hosts, event_loop, None, &self.proxy);
                }
            }
            app_events::sync_quit_request_hooks(&self.hosts);
            self.power_watch.sync(&self.hosts, &self.proxy);
            self.clipboard_watch.sync(&self.hosts, &self.proxy);
            self.network_watch.sync(&self.hosts, &self.proxy);
            if let Some((status, watch_gen)) = self.network_watch.latest_snapshot() {
                self.network_status(event_loop, status, watch_gen);
            }
            self.input_source_watch.sync(&self.hosts, &self.proxy);
            self.deliver_input_source(event_loop);
            self.active_space_watch.sync(&self.hosts, &self.proxy);
            self.clock_watch.sync(&mut self.hosts, &self.proxy);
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
        if self.factory.is_some() || !crate::overlay::runtime_hooks::overlay_registered() {
            return;
        }
        drain_overlay_batches(
            self,
            Self::take_requested_overlays,
            |this| this.session_lock.poll(event_loop),
            |this, overlays| this.connect_overlay_batch(overlays, event_loop),
        );
    }

    #[doc(hidden)] pub fn connect_overlays(
        &mut self,
        overlays: Vec<Box<dyn crate::overlay::PendingOverlay>>,
        event_loop: &ActiveEventLoop,
    ) {
        if overlays.is_empty() || !crate::overlay::runtime_hooks::overlay_registered() {
            return;
        }
        self.session_lock.poll(event_loop);
        self.connect_overlay_batch(overlays, event_loop);
    }

    fn connect_overlay_batch(
        &mut self,
        overlays: Vec<Box<dyn crate::overlay::PendingOverlay>>,
        event_loop: &ActiveEventLoop,
    ) {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        let inspect_active = self.inspect.is_some() || self.args.inspect_socket.is_some();
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        let inspect_active = false;
        let session_lock = &mut self.session_lock;
        crate::overlay::runtime_hooks::connect_overlay_batch(
            overlays,
            &mut self.hosts,
            &mut self.free_overlay_slots,
            &self.proxy,
            &self.gpu,
            &mut |el| session_lock.poll(el),
            inspect_active,
            event_loop,
        );
    }

    /// Drains any `Tx::in_window(key, f)` callbacks queued this turn and runs each against the
    /// matching live host, bounded to avoid infinite cross-window ping-pong loops. Returns `true`
    /// when at least one callback was delivered.
    #[doc(hidden)] pub fn dispatch_window_txs(&mut self, event_loop: &ActiveEventLoop) -> bool {
        const MAX_WINDOW_TX_PASSES: usize = 8;
        if self.factory.is_some() { return false; }
        let mut any_delivered = false;
        for _ in 0..MAX_WINDOW_TX_PASSES {
            if event_loop.exiting() {
                self.drop_pending_window_txs();
                break;
            }
            let delivered = app_events::dispatch_window_txs_hosts(
                &mut self.hosts,
                |h| h.take_pending_window_txs(),
                |h| h.finished(),
                |h| h.key(),
                |h, f| h.apply_window_tx(event_loop, f),
            );
            if !delivered { break; }
            any_delivered = true;
            if !event_loop.exiting()
                && !self.quit_cleanup.is_active()
                && !crate::quit::quitting()
                && !crate::quit::cleanup::has_pending_quit()
                && (crate::windows::has_opened()
                    || self.hosts.iter().flatten().any(|h| h.has_pending_shared_windows()))
            {
                self.open_requested(event_loop);
            }
        }
        any_delivered
    }

    /// Drops any queued `Tx::in_window` callbacks when the event loop is exiting.
    #[doc(hidden)] pub fn drop_pending_window_txs(&mut self) {
        for host in self.hosts.iter_mut().flatten() {
            drop(host.take_pending_window_txs());
        }
    }

    /// Drains any `Tx::focus_window(key)` requests queued this turn and activates the latest
    /// matching live shown host via `Host::focus`.
    #[doc(hidden)] pub fn focus_requested(&mut self, event_loop: &ActiveEventLoop) {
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
}

/// What a window needs from the shell to start, whatever its state type.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub struct Start<'a> {
    #[doc(hidden)] pub proxy: EventLoopProxy<WakeEvent>,
    #[doc(hidden)] pub slot: usize,
    #[doc(hidden)] pub gpu: Rc<RefCell<Weak<Gpu>>>,
    #[doc(hidden)] pub wayland: bool,
    /// Whether this window records `--native` traces.
    #[doc(hidden)] pub traced: bool,
    /// True for windows opened dynamically (`open_window` / `open_shared_window`).
    #[doc(hidden)] pub dynamic: bool,
    /// True when the event loop has an active `--inspect-socket` bridge.
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[doc(hidden)] pub inspect_socket: bool,
    #[doc(hidden)] pub overlays: &'a mut Vec<Box<dyn crate::overlay::PendingOverlay>>,
    #[doc(hidden)] pub on_display_close: &'a mut Vec<crate::app::OnDisplayClose>,
    #[doc(hidden)] pub on_displays: &'a mut Vec<crate::app::OnDisplays>,
    #[cfg(all(debug_assertions, not(target_os = "android")))]
    #[doc(hidden)] pub dev_states: &'a mut std::collections::HashMap<String, Vec<u8>>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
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
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn start<S: 'static>(mut spec: WindowSpec<S>, handle: Option<WindowHandle>, keeps_loop: bool, inherited: Args, cx: Start<'_>) -> Option<Box<dyn AnyHost>> {
    let args = spec.app.resolve_args(cx.inherit_args(inherited));
    #[cfg(not(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
    if args.headless() { crate::app::die(crate::app::WITHOUT_TOOLING); }
    #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    if args.headless() {
        let scale = args.scale.unwrap_or(2.0);
        let erased = match (handle, keeps_loop) {
            (None, true) => AnyWindowSpec::from(spec),
            (Some(handle), false) => AnyWindowSpec::secondary(spec, handle),
            (Some(_), true) | (None, false) => unreachable!(
                "dynamic open_window roots run headless in Windows::open_requested before window::start"
            ),
        };
        crate::app::finish_start(super::tooling_hooks::headless_window_spec(erased, args, scale));
        return None;
    }
    let incoming = super::shell_hooks::incoming_listen(&spec.app);
    Some(Box::new(Host::new(spec, handle, args, cx, keeps_loop, incoming)))
}

/// Starts a secondary native window sharing `shared_state` with its primary window.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn start_shared<S: 'static>(
    spec: crate::SharedWindowSpec<S>,
    shared_state: Rc<crate::runtime::SharedState<S>>,
    handle: WindowHandle,
    inherited: Args,
    cx: Start<'_>,
) -> Option<Box<dyn AnyHost>> {
    let args = cx.inherit_args(inherited);
    Some(Box::new(Host::new_shared(spec, shared_state, handle, args, cx)))
}
