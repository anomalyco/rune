//! What the whole app hears, not one window: a quit (`crate::quit`) and a reopen.

use super::*;

#[doc(hidden)] pub mod cleanup;
#[doc(hidden)] pub mod exit;
#[cfg(test)] mod reopen_tests;

use cleanup::{
    CleanupStep, abort_quit_cleanup_hosts, begin_quit_cleanup_hosts, poll_quit_cleanup_hosts,
};
#[cfg(any(test, feature = "test-hooks"))]
use cleanup::{begin_quit_cleanup_hosts_with_hide, hide_early_for_quit_cleanup};
#[doc(hidden)] pub use cleanup::collect_quit_cleanup_hooks;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use exit::prepare_fast_exit_wayland;
#[cfg(any(test, feature = "test-hooks"))]
use exit::{prepare_fast_exit_wayland_with, run_display_close};
#[cfg(any(test, feature = "test-hooks", all(debug_assertions, not(target_os = "android"))))]
#[doc(hidden)] pub use exit::is_error_exit;
#[doc(hidden)] pub use exit::{
    ExitFlags, ExitStep, cleanup_hosts, exiting_hosts, finish_orderly_exiting,
    finish_wayland_teardown, quit_hosts,
};

/// Drains pending `Tx::focus_window(key)` requests across all hosts (including hosts that finished
/// this turn, so `tx.focus_window("main"); tx.close_window();` or a call inside `on_close` still
/// activates the target), picks the latest request by monotonic order, and focuses the matching
/// live non-finished host. Returns the focused slot when `focus_host` targeted a shown window.
#[doc(hidden)] pub fn focus_requested_host<H: ?Sized>(
    hosts: &mut [Option<Box<H>>],
    mut take_request: impl FnMut(&mut H) -> Option<(std::num::NonZeroU64, String)>,
    mut is_finished: impl FnMut(&H) -> bool,
    key_of: impl Fn(&H) -> Option<&str>,
    mut focus_host: impl FnMut(&mut H) -> bool,
) -> Option<usize> {
    let mut latest: Option<(std::num::NonZeroU64, String)> = None;
    for host in hosts.iter_mut().flatten() {
        if let Some((order, key)) = take_request(&mut **host)
            && latest.as_ref().is_none_or(|(prev, _)| order >= *prev)
        {
            latest = Some((order, key));
        }
    }
    let (_, target_key) = latest?;
    if target_key.is_empty() {
        return None;
    }
    let (slot, host) = hosts
        .iter_mut()
        .enumerate()
        .filter_map(|(i, h)| h.as_deref_mut().map(|h| (i, h)))
        .find(|(_, h)| !is_finished(h) && key_of(h) == Some(target_key.as_str()))?;
    focus_host(host).then_some(slot)
}

/// Drains one pass of queued [`Tx::in_window`](crate::Tx::in_window) requests from all hosts and
/// routes each callback in FIFO order to the matching live (non-finished) host by key. Requests
/// targeting empty, unknown, or already-finished keys are dropped. Returns `true` when at least
/// one callback was delivered to a live host.
#[doc(hidden)] pub fn dispatch_window_txs_hosts<H: ?Sized>(
    hosts: &mut [Option<Box<H>>],
    mut take_requests: impl FnMut(&mut H) -> Vec<crate::el::WindowTxRequest>,
    mut is_finished: impl FnMut(&H) -> bool,
    key_of: impl Fn(&H) -> Option<&str>,
    mut apply_tx: impl FnMut(&mut H, Box<dyn FnOnce(&mut crate::Tx)>),
) -> bool {
    let mut batch = Vec::new();
    for host in hosts.iter_mut().flatten() {
        let reqs = take_requests(&mut **host);
        if !reqs.is_empty() {
            batch.extend(reqs);
        }
    }
    if batch.is_empty() {
        return false;
    }
    let mut delivered = false;
    for req in batch {
        let key = req.key();
        if key.is_empty() {
            continue;
        }
        let Some(f) = req.take() else { continue };
        let target = hosts
            .iter_mut()
            .filter_map(Option::as_deref_mut)
            .find(|h| !is_finished(h) && key_of(h) == Some(key));
        if let Some(host) = target {
            apply_tx(host, f);
            delivered = true;
        }
    }
    delivered
}

/// Syncs live `App::on_quit_request` / `App::on_quit_cleanup` hook presence and the live
/// loop-keeping host count into `crate::quit`.
#[doc(hidden)] pub fn sync_quit_request_hooks(hosts: &[Option<Box<dyn AnyHost>>]) {
    let mut has_request = false;
    let mut has_cleanup = false;
    let mut has_quit_key = false;
    let mut live_main_hosts = 0usize;
    for host in hosts.iter().flatten() {
        if host.finished() {
            continue;
        }
        has_request |= host.has_quit_request();
        has_cleanup |= host.quit_cleanup_timeout().is_some();
        has_quit_key |= host.has_quit_key();
        if host.keeps_loop() {
            live_main_hosts += 1;
        }
    }
    crate::quit::sync_hooks(has_request, has_cleanup, live_main_hosts);
    winit::platform::macos::set_quit_key_interception(has_quit_key);
}

/// Whether `WakeEvent::Reopen` and single-instance activation must be suppressed (during loop
/// exit or once an app quit / interactive quit cleanup phase has begun).
#[doc(hidden)] pub const fn should_suppress_reopen(
    quitting: bool,
    exiting: bool,
    cleanup_active: bool,
) -> bool {
    quitting || exiting || cleanup_active
}

/// Drains pending `AppHandle` requests, `Tx::in_window` callbacks, and `WindowHandle` requests
/// captured during `App::on_reopen` in bounded passes so the default reopen sees what the hooks
/// did to other windows (including follow-up requests from `on_close`).
#[doc(hidden)] pub fn drain_reopen_requests_with<S>(
    state: &mut S,
    capture: &handle::requests::BoundRequestCapture,
    mut is_exiting: impl FnMut(&S) -> bool,
    mut apply_pending: impl FnMut(&mut S),
    mut dispatch_window_txs: impl FnMut(&mut S) -> bool,
    mut dispatch_event: impl FnMut(&mut S, usize, WakeEvent),
) {
    const MAX_PASSES: usize = 8;
    for _ in 0..MAX_PASSES {
        if is_exiting(state) {
            break;
        }
        apply_pending(state);
        if is_exiting(state) {
            break;
        }
        let delivered_tx = dispatch_window_txs(state);
        let batch = capture.take();
        if batch.is_empty() && !delivered_tx {
            break;
        }
        for (sink, slot, event) in batch {
            if is_exiting(state) {
                sink.try_send(event);
                continue;
            }
            dispatch_event(state, slot, event);
        }
    }
}

/// Syncs quit-request hooks and installs the platform quit listeners into the event loop proxy.
#[doc(hidden)] pub fn install_quit(hosts: &[Option<Box<dyn AnyHost>>], proxy: &EventLoopProxy<WakeEvent>) {
    sync_quit_request_hooks(hosts);
    let quit_proxy = proxy.clone();
    let req_proxy = proxy.clone();
    crate::quit::install(
        move |ending| quit_proxy.send_event(WakeEvent::Quit(ending)).is_ok(),
        move || req_proxy.send_event(WakeEvent::QuitRequest).is_ok(),
    );
}

/// Delivers a system [`PowerEvent`](crate::PowerEvent) to every live non-finished host in
/// registration order.
#[doc(hidden)] pub fn power_hosts<H: ?Sized>(
    hosts: &mut [Option<Box<H>>],
    event: crate::app::shell_hooks::PowerEvent,
    mut deliver: impl FnMut(&mut H, crate::app::shell_hooks::PowerEvent),
    mut is_finished: impl FnMut(&H) -> bool,
) {
    for host in hosts.iter_mut().flatten() {
        if is_finished(&**host) {
            continue;
        }
        deliver(&mut **host, event);
    }
}

/// Asks live non-finished hosts in registration order until the first host returns
/// `QuitResponse::Defer` (short-circuiting so multiple windows never stack competing prompts)
/// or all return `QuitResponse::Quit`. Returns `true` to allow the quit and `false` to defer.
#[doc(hidden)] pub fn quit_request_hosts<H: ?Sized>(
    hosts: &mut [Option<Box<H>>],
    mut ask: impl FnMut(&mut H) -> Option<crate::QuitResponse>,
    mut is_finished: impl FnMut(&H) -> bool,
) -> bool {
    for host in hosts.iter_mut().flatten() {
        if is_finished(&**host) {
            continue;
        }
        if ask(&mut **host) == Some(crate::QuitResponse::Defer) {
            return false;
        }
    }
    true
}

impl Windows {
    /// The app starts to quit (`crate::quit`): every open window (and any window whose close this
    /// turn ended the app) runs `App::on_quit`, once per quit. A session ending now (`ending`)
    /// then closes the windows as their close buttons would, before the loop ends, as a macOS
    /// logout does: the OS may end the process next. With `hide`, every window leaves the screen
    /// first, so the quit looks done the moment it starts and the hooks run unseen.
    #[doc(hidden)] pub fn quit(&mut self, event_loop: &ActiveEventLoop, ending: bool, hide: bool) {
        crate::quit::on_os_session_end();
        self.cancel_wayland_flash_for_session_end(event_loop);
        let was_cleanup_active = self.quit_cleanup.is_active();
        let cleanup_step = abort_quit_cleanup_hosts(&mut self.quit_cleanup);
        if quit_hosts(
            &mut self.hosts,
            ending,
            hide || was_cleanup_active,
            event_loop.exiting(),
            crate::QuitReason::SessionEnd,
            crate::quit::send,
        ) {
            event_loop.exit();
        } else if let CleanupStep::ExitNow { terminate_open, .. } = cleanup_step {
            self.finish_quit_cleanup_exit(event_loop, terminate_open);
        }
    }

    /// Starts or joins an interactive quit cleanup phase across all hosts.
    #[doc(hidden)] pub fn begin_quit_cleanup(
        &mut self,
        event_loop: &ActiveEventLoop,
        after: crate::quit::After,
        reason: crate::QuitReason,
        terminate_open: bool,
    ) {
        let wake_proxy = self.proxy.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            wake_proxy.send_event(WakeEvent::QuitCleanup).ok();
        });
        let step = begin_quit_cleanup_hosts(
            &mut self.hosts,
            &mut self.quit_cleanup,
            after,
            reason,
            terminate_open,
            crate::time::now(),
            Some(wake),
            crate::quit::send,
            |host, token| host.quit_cleanup_hook(event_loop, token),
        );
        if let CleanupStep::ExitNow { terminate_open, .. } = step {
            self.finish_quit_cleanup_exit(event_loop, terminate_open);
        }
    }

    /// Checks whether all outstanding `QuitCleanup` tokens finished or the shared deadline expired.
    #[doc(hidden)] pub fn poll_quit_cleanup(&mut self, event_loop: &ActiveEventLoop) {
        if event_loop.exiting() || !self.quit_cleanup.is_active() {
            return;
        }
        if let CleanupStep::ExitNow { terminate_open, .. } =
            poll_quit_cleanup_hosts(&mut self.quit_cleanup, crate::time::now())
        {
            self.finish_quit_cleanup_exit(event_loop, terminate_open);
        }
    }

    #[doc(hidden)] pub fn finish_quit_cleanup_exit(
        &mut self,
        event_loop: &ActiveEventLoop,
        terminate_open: bool,
    ) {
        if exit::hide_before_quit_hooks(
            crate::quit::fast_exit_hook().is_some(),
            crate::quit::fast_exit_hides_after_last(),
        ) {
            for host in self.hosts.iter_mut().flatten() {
                host.vanish();
            }
        }
        if terminate_open {
            for host in self.hosts.iter_mut().flatten() {
                host.terminate();
            }
        }
        for host in self.hosts.iter_mut().flatten() {
            host.cancel_menus();
        }
        if !crate::quit::programmatic_quit() {
            event_loop.exit();
        }
    }

    /// Handles a pending application-level quit consent request (macOS `NSTerminateLater`,
    /// cross-platform `Tx::request_quit*` / `AppHandle::request_quit*`, or last-main-window
    /// `CloseRequested`): asks live non-finished hosts in registration order until one defers or
    /// all allow, enters the interactive quit cleanup phase when applicable, and executes the
    /// resolved action (`Exit`, `Relaunch`, `CloseLastWindow`, or `Handoff`), replying to AppKit
    /// iff `MacReply::Open`.
    #[doc(hidden)] pub fn quit_request(&mut self, event_loop: &ActiveEventLoop) {
        use crate::quit::request::{ConsentAction, MacReply};
        let Some((reason, _, _)) = crate::quit::quit_request_asking() else {
            return;
        };
        if self.quit_cleanup.is_active() {
            if reason.is_session_end() {
                let _ = abort_quit_cleanup_hosts(&mut self.quit_cleanup);
                for host in self.hosts.iter_mut().flatten() {
                    host.vanish();
                }
                let _ = crate::quit::finish_quit_request(true);
            } else {
                let _ = crate::quit::finish_quit_request(false);
            }
            return;
        }
        let allow = quit_request_hosts(
            &mut self.hosts,
            |h| {
                if crate::quit::cleanup::has_pending_quit()
                    || crate::quit::quit_request_asking().is_none()
                {
                    return Some(crate::QuitResponse::Quit);
                }
                h.quit_request_hook(event_loop, reason)
            },
            |h| h.finished(),
        );
        let Some((reason, action, mac)) = crate::quit::quit_request_asking() else {
            return;
        };
        let pending = crate::quit::cleanup::take_pending_quit();
        if pending.is_none() && !allow {
            let _ = crate::quit::finish_quit_request(false);
            return;
        }
        if matches!(action, ConsentAction::Handoff { .. }) {
            let _ = crate::quit::finish_quit_request(true);
            return;
        }
        if matches!(action, ConsentAction::CloseLastWindow { .. })
            && pending.is_none()
            && mac == MacReply::None
        {
            if let Some((exec_reason, ConsentAction::CloseLastWindow { slot })) =
                crate::quit::finish_quit_request(true)
            {
                if let Some(Some(host)) = self.hosts.get_mut(slot)
                    && !host.finished()
                {
                    host.close_after_quit_consent(event_loop);
                    return;
                }
                let _ = crate::quit::send(crate::quit::Event::Start {
                    ending: false,
                    after: crate::quit::After::Exit,
                    reason: exec_reason,
                });
                for host in self.hosts.iter_mut().flatten() {
                    host.cancel_menus();
                }
                event_loop.exit();
            }
            return;
        }
        let after = pending.map_or(action.after(), |p| action.after().max(p.after));
        let merged_reason = pending.map_or(reason, |p| reason.merge(p.reason));
        let terminate_open = pending.is_none() && mac == MacReply::Open;
        let has_cleanup = !collect_quit_cleanup_hooks(&self.hosts).0.is_empty();
        if !merged_reason.is_session_end() && has_cleanup {
            self.begin_quit_cleanup(event_loop, after, merged_reason, terminate_open);
            if mac == MacReply::Open {
                let _ = crate::quit::finish_quit_request(!self.quit_cleanup.is_active());
            } else {
                crate::quit::reset_quit_request();
            }
            return;
        }
        if after == crate::quit::After::Relaunch {
            let _ = crate::quit::send(crate::quit::Event::Start {
                ending: false,
                after,
                reason: merged_reason,
            });
        }
        if let Some((exec_reason, exec_action)) = crate::quit::finish_quit_request(true) {
            let final_after = after.max(exec_action.after());
            let final_reason = merged_reason.merge(exec_reason);
            let _ = crate::quit::send(crate::quit::Event::Start {
                ending: false,
                after: final_after,
                reason: final_reason,
            });
            for host in self.hosts.iter_mut().flatten() {
                host.cancel_menus();
            }
            event_loop.exit();
        }
    }

    /// Delivers a system sleep, wake, or screen-lock transition to every live host's
    /// `App::on_power` hook.
    #[doc(hidden)] pub fn power(&mut self, event_loop: &ActiveEventLoop, event: crate::app::shell_hooks::PowerEvent) {
        power_hosts(
            &mut self.hosts,
            event,
            |h, ev| h.power_hook(event_loop, ev),
            |h| h.finished(),
        );
    }

    /// Delivers an OS clipboard change notification to every live host's
    /// `App::on_clipboard_change` hook.
    #[doc(hidden)] pub fn clipboard_change(&mut self, event_loop: &ActiveEventLoop) {
        for host in self.hosts.iter_mut().flatten() {
            if !host.finished() {
                host.clipboard_change_hook(event_loop);
            }
        }
    }

    /// Delivers a desktop OS memory-pressure warning to every live host (trimming Rune's own
    /// caches first, then running `App::on_rest` and `App::on_memory_warning` if registered).
    #[doc(hidden)] pub fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        for host in self.hosts.iter_mut().flatten() {
            if !host.finished() {
                host.memory_warning(event_loop);
            }
        }
    }

    /// Delivers an OS network reachability update to every live host (`Cx::network_status` and
    /// `App::on_network_change`).
    #[doc(hidden)] pub fn network_status(&mut self, event_loop: &ActiveEventLoop, status: crate::NetworkStatus, watch_gen: u64) {
        for host in self.hosts.iter_mut().flatten() {
            if !host.finished() {
                host.network_status_changed(event_loop, status, watch_gen);
            }
        }
    }

    /// Delivers the latest OS keyboard input source snapshot, if any, to every live host
    /// (`Cx::input_source` and `App::on_input_source_change`).
    #[doc(hidden)] pub fn deliver_input_source(&mut self, event_loop: &ActiveEventLoop) {
        let Some((source, watch_gen)) = self.input_source_watch.latest_snapshot() else {
            return;
        };
        for host in self.hosts.iter_mut().flatten() {
            if !host.finished() {
                host.input_source_changed(event_loop, source, watch_gen);
            }
        }
    }

    /// Marks every live window host's `on_placement` watcher dirty (e.g. after display changes).
    #[doc(hidden)] pub fn mark_placements_dirty(&mut self) {
        for host in self.hosts.iter_mut().flatten() {
            if let Some(window_host) = host.as_inspect_host() {
                window_host.placement_watch.mark_dirty();
            }
        }
    }

    /// Delivers newly observed display change events to live hosts (such as overlays with
    /// `OverlaySpec::on_displays`) and marks window placement watchers dirty when non-empty.
    #[doc(hidden)] pub fn on_display_events(
        &mut self,
        event_loop: &ActiveEventLoop,
        events: &[crate::DisplayEvent],
    ) {
        if events.is_empty() {
            return;
        }
        let displays = &self.display_watch.last;
        for event in events {
            for host in self.hosts.iter_mut().flatten() {
                if !host.finished() {
                    host.displays_changed(event_loop, event, displays);
                }
            }
        }
        self.mark_placements_dirty();
    }

    /// Delivers a macOS active-Space change notification to every live host.
    #[doc(hidden)] pub fn active_space_changed(&mut self, event_loop: &ActiveEventLoop) {
        self.active_space_watch.clear_queued();
        for host in self.hosts.iter_mut().flatten() {
            if !host.finished() {
                host.active_space_changed(event_loop);
            }
        }
    }

    /// Delivers a system wall-clock, time-zone, or sleep/wake notification to every live host.
    #[doc(hidden)] pub fn clock_change(
        &mut self,
        event_loop: &ActiveEventLoop,
        kind: crate::ClockChangeKind,
    ) {
        for host in self.hosts.iter_mut().flatten() {
            if !host.finished() {
                host.clock_change(event_loop, kind);
            }
        }
    }

    fn drain_reopen_requests(
        &mut self,
        event_loop: &ActiveEventLoop,
        capture: &handle::requests::BoundRequestCapture,
    ) {
        drain_reopen_requests_with(
            self,
            capture,
            |_| event_loop.exiting(),
            |this| {
                for host in this.hosts.iter_mut().flatten() {
                    host.apply_pending(event_loop);
                }
            },
            |this| this.dispatch_window_txs(event_loop),
            |this, slot, event| {
                if matches!(event, WakeEvent::Focus(_)) {
                    this.focus_order.promote(slot);
                }
                if let Some(Some(host)) = this.hosts.get_mut(slot) {
                    host.user_event(event_loop, event);
                }
            },
        );
    }

    /// The app was reopened: every `on_reopen` hook runs, then, unless one handled it or the
    /// app is an accessory, the default brings back a window when none shows (`reopen::target`).
    #[doc(hidden)] pub fn reopen(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let flash_quit_pending = self.deferred_flash_quit.is_pending();
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let flash_quit_pending = false;
        if should_suppress_reopen(
            crate::quit::quitting(),
            event_loop.exiting(),
            self.quit_cleanup.is_active() || flash_quit_pending,
        ) {
            #[cfg(target_os = "linux")]
            crate::window::shell_hooks::instance_reopen_done();
            return;
        }
        let candidates = |hosts: &[Option<Box<dyn AnyHost>>]| -> Vec<_> {
            hosts.iter().map(|h| h.as_ref().map(|h| h.reopen_candidate()).unwrap_or_default()).collect()
        };
        let before = candidates(&self.hosts);
        let has_visible = crate::platform::reopen::has_visible(&before);
        let capture = handle::requests::BoundRequestCapture::start();
        let mut handled = false;
        for host in self.hosts.iter_mut().flatten() {
            handled |= host.reopen_hook(event_loop, has_visible);
        }
        if handled || event_loop.exiting() {
            // Linux: a window the hook opened takes the launch's token; then it goes.
            #[cfg(target_os = "linux")]
            {
                if handled && !event_loop.exiting() {
                    self.drain_reopen_requests(event_loop, &capture);
                }
                crate::window::shell_hooks::instance_reopen_done();
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if crate::platform::reopen::accessory() { return; }
        // The default sees what the hooks did, to other windows too.
        self.drain_reopen_requests(event_loop, &capture);
        drop(capture);
        if should_suppress_reopen(
            crate::quit::quitting(),
            event_loop.exiting(),
            self.quit_cleanup.is_active() || crate::quit::cleanup::has_pending_quit(),
        ) {
            #[cfg(target_os = "linux")]
            crate::window::shell_hooks::instance_reopen_done();
            return;
        }
        #[cfg(target_os = "macos")]
        crate::platform::reopen::unhide();
        let windows = candidates(&self.hosts);
        if let Some(Some(host)) = crate::platform::reopen::target_after_hooks(&before, &windows).and_then(|i| self.hosts.get_mut(i)) {
            host.reopen(event_loop);
        } else {
            // macOS: returning `YES` from `applicationShouldHandleReopen:hasVisibleWindows:` alone
            // does not always activate the app or raise a covered window on modern macOS (14+), so
            // explicitly activate and focus the frontmost visible window (preferring the active
            // Space).
            #[cfg(target_os = "macos")]
            {
                let slot = crate::platform::reopen::visible_target(
                    &windows,
                    self.focus_order.slots(),
                    |i| self.hosts.get(i).and_then(Option::as_ref).is_some_and(|h| h.is_on_active_space()),
                );
                if let Some(Some(host)) = slot.and_then(|i| self.hosts.get_mut(i)) {
                    crate::platform::reopen::activate();
                    host.focus(event_loop);
                }
            }
            // Linux: a launch that came with an activation token brings a window that already
            // shows forward with it, as the activation that comes with a reopen does on macOS.
            #[cfg(target_os = "linux")]
            if crate::window::shell_hooks::instance_token_waiting()
                && let Some(Some(host)) = windows.iter().position(|w| w.reopenable && w.visible).and_then(|i| self.hosts.get_mut(i))
            {
                host.reopen(event_loop);
            }
        }
        // Windows: a launch while the app runs brings its front window forward, restored, as
        // AppKit's activation does on macOS; the launch let this process take the foreground.
        #[cfg(target_os = "windows")]
        crate::window::shell_hooks::instance_raise_front();
        #[cfg(target_os = "linux")]
        crate::window::shell_hooks::instance_reopen_done();
    }
}
