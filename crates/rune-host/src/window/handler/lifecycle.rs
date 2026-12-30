use super::*;

impl Windows {
    #[doc(hidden)] pub fn resume_hosts(&mut self, event_loop: &ActiveEventLoop) {
        self.guard(event_loop, |this| {
            let _handling = crate::quit::handling();
            let Some(factory) = this.factory.take() else { return };
            clear_pending_hover();
            #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
            reset_device_events();
            crate::marks::mark("loop.resumed");
            #[cfg(target_os = "macos")]
            crate::app::launch_reason::capture_current_apple_event();
            #[cfg(all(feature = "accessibility", target_os = "macos"))]
            if !crate::a11y::env_a11y_disabled() {
                crate::a11y_host::install_macos_app_accessibility();
            }
            let wayland = is_wayland(event_loop);
            let displays = displays::collect(event_loop);
            let specs = crate::windows::flatten(factory(&displays));
            crate::windows::validate(&specs).expect("window keys");
            let trace_window = this.args.window.clone().or_else(|| specs.first().map(|s| s.key().to_owned()));
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            let dev_state_path = specs
                .iter()
                .any(AnyWindowSpec::has_dev_state)
                .then(dev_state::snapshot_path_from_env)
                .flatten();
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            let mut pending_dev_states = dev_state_path
                .as_deref()
                .map(dev_state::take_snapshot_file)
                .unwrap_or_default();
            let mut overlays = Vec::new();
            let mut on_display_close = Vec::new();
            let mut on_displays = Vec::new();
            this.hosts = start_all(specs, |slot, spec| {
                let traced = trace_window.as_deref() == Some(spec.key());
                spec.start(this.args.clone(), Start { proxy: this.proxy.clone(), slot, gpu: this.gpu.clone(), wayland, traced, dynamic: false, #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))] inspect_socket: this.inspect.is_some(), overlays: &mut overlays, on_display_close: &mut on_display_close, on_displays: &mut on_displays, #[cfg(all(debug_assertions, not(target_os = "android")))] dev_states: &mut pending_dev_states })
            }, |host| host.resumed(event_loop));
            for (slot, host) in this.hosts.iter().enumerate() {
                if host.is_some() {
                    this.focus_order.promote(slot);
                }
            }
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            if let Some(path) = dev_state_path
                && this.hosts.iter().flatten().any(|h| h.has_dev_state())
            {
                let wake_proxy = this.proxy.clone();
                let wake: Arc<dyn Fn(dev_state::SaveTrigger) -> bool + Send + Sync> = Arc::new(move |trigger| match trigger {
                    dev_state::SaveTrigger::Save(ack) => wake_proxy.send_event(WakeEvent::SaveDevState(ack)).is_ok(),
                    dev_state::SaveTrigger::SaveAndExit => wake_proxy.send_event(WakeEvent::SaveDevStateAndExit).is_ok(),
                });
                let bridge = dev_state::DevStateBridge::start(path, dev_state::control_addr_from_env(), Arc::clone(&wake));
                #[cfg(unix)]
                bridge.install_unix_sigterm(wake);
                this.dev_state = Some(bridge);
            }
            this.on_display_close.extend(on_display_close);
            let init_display_events = this.display_watch.add_hooks(on_displays, event_loop, Some(&displays), &this.proxy);
            this.session_lock.resumed(event_loop, &this.proxy);
            this.connect_overlays(overlays, event_loop);
            let overlay_display_events = this.display_watch.sync_hosts(&this.hosts, event_loop, Some(&displays), &this.proxy);
            this.on_display_events(event_loop, &init_display_events);
            this.on_display_events(event_loop, &overlay_display_events);
            // A launch with no window makes its menu bar now; a window's first frame made it.
            #[cfg(target_os = "macos")]
            crate::overlay::runtime_hooks::shell_presenters::native_menu_bar_ready();
            #[cfg(target_os = "macos")]
            {
                let proxy = this.proxy.clone();
                crate::platform::reopen::install(move || proxy.send_event(WakeEvent::Reopen).is_ok());
            }
            // macOS: `instance_on_relaunch` ignores bundled apps unless they opted into the socket
            // via `single_instance_with(..., SingleInstanceOptions::new().macos_bundled(true))`.
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            {
                let proxy = this.proxy.clone();
                crate::window::shell_hooks::instance_on_relaunch(move || proxy.send_event(WakeEvent::Reopen).is_ok());
            }
            #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
            {
                let proxy = this.proxy.clone();
                crate::window::shell_hooks::system_material_set_policy_waker(std::sync::Arc::new(move || {
                    proxy.send_event(WakeEvent::MaterialPolicyChanged).ok();
                }));
            }
            #[cfg(target_os = "windows")]
            {
                let proxy = this.proxy.clone();
                crate::platform::win32::session_lock::set_revalidate_waker(std::sync::Arc::new(move || {
                    proxy.send_event(WakeEvent::SessionRevalidate).ok();
                }));
            }
            app_events::install_quit(&this.hosts, &this.proxy);
            this.active_space_watch.sync(&this.hosts, &this.proxy);
            this.power_watch.sync(&this.hosts, &this.proxy);
            this.clipboard_watch.sync(&this.hosts, &this.proxy);
            this.memory_pressure.start(&this.proxy);
            this.network_watch.sync(&this.hosts, &this.proxy);
            this.input_source_watch.sync(&this.hosts, &this.proxy);
            this.deliver_input_source(event_loop);
            this.clock_watch.sync(&mut this.hosts, &this.proxy);
            crate::window::shell_hooks::incoming_settle();
            #[cfg(target_os = "macos")]
            crate::app::remote_notification::settle();
            // A window opened at launch took it; a GPU kept for a later one would sit idle until then.
            crate::render::discard_prewarm();
            this.cleanup(event_loop);
            #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
            if !event_loop.exiting() { sync_device_events(&this.hosts, event_loop); }
        });
    }

    #[doc(hidden)] pub fn finish_event_loop_turn(&mut self, event_loop: &ActiveEventLoop) {
        self.guard(event_loop, |this| {
            let _handling = crate::quit::handling();
            if !event_loop.exiting() { step_pending_hover(&mut this.hosts, HoverCoalesceEvent::Flush); } else { clear_pending_hover(); }
            // Windows, Linux: a later launch handed to this loop (`single_instance`) is served once
            // the app goes on with a window shown. One that came as the app ended (its last window
            // already closing, the quit not started) isn't: the process starts the app again for it.
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            if crate::window::shell_hooks::instance_launches_waiting() && !event_loop.exiting() && !crate::quit::quitting() {
                let windows: Vec<_> = this.hosts.iter().map(|h| h.as_ref().map(|h| h.reopen_candidate()).unwrap_or_default()).collect();
                if crate::platform::reopen::has_visible(&windows) {
                    crate::window::shell_hooks::instance_served();
                }
            }
            if !event_loop.exiting() {
                let pending = take_pending_display_ticks();
                let had_pending = !pending.is_empty();
                for slot in pending {
                    if let Some(Some(host)) = this.hosts.get_mut(slot) {
                        host.user_event(event_loop, WakeEvent::DisplayTick(slot));
                    }
                    if event_loop.exiting() {
                        break;
                    }
                }
                if had_pending {
                    this.cleanup(event_loop);
                }
            } else {
                clear_pending_display_ticks();
            }
            // Finish any turn-scoped macOS work interval after handlers and draws (including
            // deferred display ticks) and before idle housekeeping.
            #[cfg(target_os = "macos")]
            crate::frame::work_interval::finish_turn();
            crate::marks::loop_waits();
            #[cfg(target_os = "macos")]
            crate::overlay::runtime_hooks::shell_presenters::native_menu_settle_standard_menus();
            #[cfg(target_os = "macos")]
            crate::platform::macos::launch::settle();
            #[cfg(target_os = "macos")]
            crate::platform::app_icon::settle();
            if !event_loop.exiting() {
                let display_events = this.display_watch.poll(event_loop);
                this.on_display_events(event_loop, &display_events);
                this.session_lock.poll(event_loop);
                for host in this.hosts.iter_mut().flatten() {
                    host.poll_file_dialog();
                }
                reconcile_file_dialog_suspension(&mut this.hosts, event_loop);
            }
            let mut animating = false;
            for host in this.hosts.iter_mut().flatten() {
                animating |= host.about_to_wait(event_loop);
            }
            if !event_loop.exiting() {
                reconcile_file_dialog_suspension(&mut this.hosts, event_loop);
            }
            let wayland = is_wayland(event_loop);
            if wayland && !event_loop.exiting() {
                wayland_wake::dispatch_pending_queues(&mut this.hosts);
            }
            // A window or overlay that closed, or a window/overlay queued this turn,
            // is reconciled before the loop sleeps.
            if needs_turn_cleanup(
                this.hosts.iter().flatten().map(|host| TurnCleanupHostFlags {
                    finished: host.finished(),
                    pending_overlays: host.has_pending_overlays(),
                    pending_shared_windows: host.has_pending_shared_windows(),
                    pending_window_txs: host.has_pending_window_txs(),
                    pending_focus_window: host.has_pending_focus_window(),
                }),
                crate::windows::has_opened(),
                crate::quit::cleanup::has_pending_quit(),
                this.needs_wayland_flash_cleanup(),
            ) {
                this.cleanup(event_loop);
            }
            this.poll_quit_cleanup(event_loop);
            #[cfg(not(target_os = "macos"))]
            if !event_loop.exiting() {
                this.reconcile_parked_gpus();
            }
            // The frames windows want next (`redraw`), and on Windows the paints the system keeps
            // putting off behind another window's.
            let now = crate::time::now();
            if !event_loop.exiting() && this.memory_pressure.poll(now) {
                this.memory_warning(event_loop);
                this.cleanup(event_loop);
            }
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            if !event_loop.exiting()
                && let Some(inspect) = this.inspect.as_mut()
            {
                inspect.drain_requests(&mut this.hosts, event_loop, now);
                for host in this.hosts.iter_mut().flatten() {
                    host.apply_pending(event_loop);
                }
                if !event_loop.exiting() {
                    reconcile_file_dialog_suspension(&mut this.hosts, event_loop);
                    inspect.poll_waits(&mut this.hosts, now);
                }
            }
            for host in this.hosts.iter_mut().flatten() { host.turn_ends(event_loop, now); }
            if !event_loop.exiting() {
                this.network_watch.sync(&this.hosts, &this.proxy);
                if let Some((status, watch_gen)) = this.network_watch.latest_snapshot() {
                    this.network_status(event_loop, status, watch_gen);
                }
                this.input_source_watch.sync(&this.hosts, &this.proxy);
                this.deliver_input_source(event_loop);
                this.active_space_watch.sync(&this.hosts, &this.proxy);
                this.clock_watch.sync(&mut this.hosts, &this.proxy);
            }
            if !event_loop.exiting() && !this.retired_gpus.is_empty() {
                this.retired_gpus.poll_due(now);
            }
            if !event_loop.exiting() && this.hosts.iter().flatten().any(|host| host.has_pending_focus_window() || host.has_pending_window_txs()) {
                this.cleanup(event_loop);
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            let (primary_watch, primary_pending, drop_watch, drop_pending, transient_watch, transient_pending) =
                if wayland && !event_loop.exiting() {
                    let pw = crate::platform::wayland::primary_selection::wire::needs_wake_on_read();
                    let pp = pw && crate::platform::wayland::primary_selection::wire::has_pending_events();
                    crate::platform::wayland::drop::poll_feedback_timeouts(now);
                    let dw = crate::platform::wayland::drop::needs_wayland_wake();
                    let dp = crate::platform::wayland::drop::has_pending_wayland_events();
                    let tw = crate::platform::wayland::transient::wire::needs_wake_on_read();
                    let tp = tw && crate::platform::wayland::transient::wire::has_pending_events();
                    (pw, pp, dw, dp, tw, tp)
                } else {
                    (false, false, false, false, false, false)
                };
            #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            let (primary_watch, primary_pending, drop_watch, drop_pending, transient_watch, transient_pending) =
                (false, false, false, false, false, false);
            let has_display_watch = wayland
                && !event_loop.exiting()
                && (display_queue::has_watches()
                    || this.display_watch.needs_wayland_wake()
                    || this.session_lock.needs_wayland_wake()
                    || primary_watch
                    || drop_watch
                    || transient_watch);
            let has_pending_display = wayland
                && !event_loop.exiting()
                && (drop_pending
                    || (has_display_watch
                        && (display_queue::has_pending()
                            || this.display_watch.has_pending_wayland_events()
                            || this.session_lock.has_pending_wayland_events()
                            || primary_pending
                            || transient_pending)));
            let effects = wayland_wake::about_to_wait(&mut this.wayland_wake, &this.hosts, has_display_watch, has_pending_display);
            this.apply_wayland_wake(event_loop, effects);
            // Layer surfaces have no redraw events: keep turning while one animates (its vsync
            // paces the loop). Hosts whose only motion is an ambient loop sleep until its next step.
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
            let inspect_deadline = this.inspect.as_ref().and_then(|i| i.next_deadline());
            #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
            let inspect_deadline = None;
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            let wayland_drop_feedback_deadline = (wayland && !event_loop.exiting())
                .then(crate::platform::wayland::drop::next_feedback_deadline)
                .flatten();
            #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            let wayland_drop_feedback_deadline = None;
            let deadline = this
                .hosts
                .iter()
                .flatten()
                .filter_map(|host| host.wake_deadline())
                .chain((!event_loop.exiting()).then(|| this.retired_gpus.deadline()).flatten())
                .chain(this.quit_cleanup.deadline())
                .chain(inspect_deadline)
                .chain(wayland_drop_feedback_deadline)
                .min();
            if !event_loop.exiting()
                && !crate::quit::quitting()
                && this.startup_error.is_none()
                && this.factory.is_none()
                && !crate::platform::ready_signal::is_ready()
                && !this
                    .hosts
                    .iter()
                    .flatten()
                    .any(|host| host.has_shown() || host.reopen_candidate().visible)
            {
                crate::platform::ready_signal::note_ready(
                    crate::platform::ready_signal::ReadySource::WindowlessTurn,
                );
            }
            #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
            if !event_loop.exiting() { sync_device_events(&this.hosts, event_loop); }
            event_loop.set_control_flow(if animating { ControlFlow::Poll }
                else { deadline.map_or(ControlFlow::Wait, |at| ControlFlow::WaitUntil(crate::time::for_winit(at))) });
        });
    }

    #[doc(hidden)] pub fn exit_hosts(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        crate::frame::work_interval::finish_turn();
        clear_pending_display_ticks();
        clear_pending_hover();
        #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
        reset_device_events();
        // A panic caught at the macOS callback boundary skips quit hooks, close hooks and fast exit
        // (matching Windows and Linux where `exiting` does not run on panic), then unwinds from
        // `run_configured`. `exiting` itself stays unguarded because `applicationWillTerminate:`
        // never returns to `run_app`.
        #[cfg(target_os = "macos")]
        if self.panic.is_panicking() {
            return;
        }
        let _handling = crate::quit::handling();
        self.reset_wayland_flash_wait();
        self.retired_gpus.clear();
        self.quit_cleanup.on_exiting();
        crate::marks::mark("loop.exiting");
        #[cfg(not(target_arch = "wasm32"))]
        crate::render::cancel_prewarm();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.display_error.is_none()
            && let Ok(display) = winit::raw_window_handle::HasDisplayHandle::display_handle(event_loop)
        {
            self.display_error = crate::platform::wayland::teardown::display_error(display.as_raw());
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let has_display_error = self.display_error.is_some();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if has_display_error {
            if let Ok(display) = winit::raw_window_handle::HasDisplayHandle::display_handle(event_loop)
                && let winit::raw_window_handle::RawDisplayHandle::Wayland(wl) = display.as_raw()
            {
                crate::platform::wayland::teardown::mark_display_dead(wl.display.as_ptr().addr());
            }
            self.session_lock.mark_display_dead();
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let has_display_error = false;
        #[cfg(not(target_arch = "wasm32"))]
        let fast_hook = crate::quit::fast_exit_hook();
        #[cfg(target_arch = "wasm32")]
        let fast_hook: Option<fn()> = None;
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        {
            let error_exit = app_events::is_error_exit(
                self.startup_error.is_some(),
                has_display_error,
                event_loop.exiting(),
                crate::quit::quitting(),
            );
            if !error_exit && self.dev_state.as_ref().is_some_and(|b| !b.saved_for_restart()) {
                let entries = self.collect_dev_states();
                if let Some(bridge) = self.dev_state.as_mut() {
                    let _ = bridge.save_sync(entries, dev_state::SAVE_TIMEOUT);
                }
            }
            if let Some(bridge) = self.dev_state.as_mut() {
                bridge.shutdown();
            }
        }
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        if let Some(inspect) = self.inspect.as_mut() {
            inspect.shutdown_with_hosts(&mut self.hosts);
        }
        self.session_lock.exiting();
        self.display_watch.shutdown();
        self.active_space_watch.shutdown();
        self.power_watch.shutdown();
        self.clipboard_watch.shutdown();
        self.memory_pressure.shutdown();
        self.network_watch.shutdown();
        self.input_source_watch.shutdown();
        self.clock_watch.shutdown();
        let step = app_events::exiting_hosts(
            &mut self.hosts,
            &mut self.on_display_close,
            app_events::ExitFlags {
                has_startup_error: self.startup_error.is_some(),
                has_display_error,
                loop_exiting: event_loop.exiting(),
                quitting: crate::quit::quitting(),
                fast_exit: fast_hook.is_some(),
            },
            crate::quit::send,
        );
        #[cfg(not(target_arch = "wasm32"))]
        if step == app_events::ExitStep::FastExit && let Some(last) = fast_hook {
            #[cfg(target_os = "windows")]
            for host in self.hosts.iter_mut().flatten() {
                if let Some(window_host) = host.as_inspect_host()
                    && let Some(w) = window_host.win.as_mut()
                {
                    w.shutdown_cpu_presenter();
                    w.shutdown_present_worker();
                }
            }
            app_events::prepare_fast_exit_wayland(&mut self.hosts, event_loop);
            crate::quit::end_fast(last);
        }
        let effects = wayland_wake::step(&mut self.wayland_wake, wayland_wake::Event::Exiting);
        self.apply_wayland_wake(event_loop, effects);
        // Surfaces and tray icons go while winit's display connection is still open (layer
        // surfaces live on it) and before `run_app` returns to `shutdown_prewarm()`, so nothing
        // stays visible on screen if a background GPU warm-up thread is slow or hung.
        app_events::finish_orderly_exiting(
            &mut self.hosts,
            matches!(step, app_events::ExitStep::Orderly { relaunch: true }),
            || {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    crate::window::shell_hooks::tray_remove_all();
                    crate::overlay::runtime_hooks::shell_presenters::native_menu_shutdown();
                }
            },
            || {
                self.session_lock.release_wayland();
                app_events::finish_wayland_teardown(event_loop, has_display_error);
                crate::marks::mark("windows.dropped");
                crate::app::service::shutdown();
                crate::overlay::runtime_hooks::shell_presenters::clipboard_shutdown();
            },
            crate::relaunch::spawn,
            || {
                #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
                crate::window::shell_hooks::instance_exited();
            },
        );
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct TurnCleanupHostFlags {
    #[doc(hidden)] pub finished: bool,
    #[doc(hidden)] pub pending_overlays: bool,
    #[doc(hidden)] pub pending_shared_windows: bool,
    #[doc(hidden)] pub pending_window_txs: bool,
    #[doc(hidden)] pub pending_focus_window: bool,
}

/// Whether `Windows::finish_event_loop_turn` must run `Windows::cleanup` before sleeping so
/// closed hosts, pending overlays, dynamically opened windows or shared windows, focus requests,
/// pending quit cleanup, or Wayland flash-close waits are reconciled immediately.
#[doc(hidden)] pub fn needs_turn_cleanup(
    hosts: impl IntoIterator<Item = TurnCleanupHostFlags>,
    has_opened: bool,
    has_pending_quit: bool,
    needs_wayland_flash_cleanup: bool,
) -> bool {
    has_opened
        || has_pending_quit
        || needs_wayland_flash_cleanup
        || hosts.into_iter().any(|h| {
            h.finished || h.pending_overlays || h.pending_shared_windows || h.pending_window_txs || h.pending_focus_window
        })
}

fn reconcile_file_dialog_suspension(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    event_loop: &ActiveEventLoop,
) {
    let active = hosts.iter().flatten().any(|host| host.has_active_file_dialog());
    for host in hosts.iter_mut().flatten() {
        host.sync_file_dialog_suspension(event_loop, active);
    }
}
