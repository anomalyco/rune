//! The `ApplicationHandler` itself: resume, user and window events, device motion, the idle
//! turn and exit.

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod lifecycle;

#[cfg(not(target_arch = "wasm32"))]
use super::*;

/// Per-turn deduplicated queue of deferred `WakeEvent::DisplayTick` host slots.
///
/// Deferring display ticks from `user_event` to `about_to_wait` lets same-turn input events and
/// queued `App`/`Live`/`Window` wakes land in the **current** tick instead of waiting a full
/// refresh interval, while coalescing duplicate ticks for the same window.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
#[doc(hidden)] pub struct PendingDisplayTicks {
    #[doc(hidden)] pub slots: Vec<usize>,
}

#[cfg(not(target_arch = "wasm32"))]
impl PendingDisplayTicks {
    #[doc(hidden)] pub fn push(&mut self, slot: usize) {
        if !self.slots.contains(&slot) {
            self.slots.push(slot);
        }
    }

    #[doc(hidden)] pub fn take(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.slots)
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.slots.clear();
    }
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static PENDING_DISPLAY_TICKS: std::cell::RefCell<PendingDisplayTicks> =
        const { std::cell::RefCell::new(PendingDisplayTicks { slots: Vec::new() }) };
}

#[cfg(not(target_arch = "wasm32"))]
fn defer_display_tick(slot: usize) {
    PENDING_DISPLAY_TICKS.with(|q| q.borrow_mut().push(slot));
}

#[cfg(not(target_arch = "wasm32"))]
fn take_pending_display_ticks() -> Vec<usize> {
    PENDING_DISPLAY_TICKS.with(|q| q.borrow_mut().take())
}

#[cfg(not(target_arch = "wasm32"))]
fn clear_pending_display_ticks() {
    PENDING_DISPLAY_TICKS.with(|q| q.borrow_mut().clear());
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DisplayTickRoute {
    Inline,
    Defer,
}

/// Dispatches `WakeEvent::DisplayTick(slot)` inline when `hosts[slot]` is inside a Windows modal
/// size-move loop (`WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE`), where `about_to_wait` does not run,
/// and defers it via `defer` otherwise.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn dispatch_or_defer_display_tick(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    slot: usize,
    mut defer: impl FnMut(usize),
    dispatch: impl FnOnce(&mut dyn AnyHost),
) -> DisplayTickRoute {
    if hosts
        .get(slot)
        .and_then(Option::as_ref)
        .is_some_and(|host| host.is_in_win32_size_move())
    {
        step_pending_hover(hosts, HoverCoalesceEvent::Flush);
        if let Some(Some(host)) = hosts.get_mut(slot) {
            dispatch(&mut **host);
        }
        DisplayTickRoute::Inline
    } else {
        defer(slot);
        DisplayTickRoute::Defer
    }
}

/// Latest coalesced pure-hover `CursorMoved` payload (verified mouse + arrival timestamp) waiting
/// to flush before the next non-hover event or `about_to_wait`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PendingHover<W, P, T> { #[doc(hidden)] pub slot: usize, #[doc(hidden)] pub window: W, #[doc(hidden)] pub position: P, #[doc(hidden)] pub arrived_at: T }

/// Explicit state machine for per-turn pure-hover `CursorMoved` coalescing.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum HoverCoalesceState<W, P, T> { #[default] Idle, Pending(PendingHover<W, P, T>) }

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HoverCoalesceEvent<W, P, T> { PureHover(PendingHover<W, P, T>), Flush, Discard }

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HoverCoalesceEffect<W, P, T> { Dispatch(PendingHover<W, P, T>) }

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn step_hover_coalesce<W: PartialEq + Copy, P: Copy, T: Copy>(
    state: &mut HoverCoalesceState<W, P, T>,
    event: HoverCoalesceEvent<W, P, T>,
) -> crate::machine::Effects<HoverCoalesceEffect<W, P, T>> {
    use {HoverCoalesceEffect as Eff, HoverCoalesceEvent as Ev, HoverCoalesceState as St};
    match (*state, event) {
        (St::Idle, Ev::PureHover(next)) => { *state = St::Pending(next); crate::machine::Effects::none() }
        (St::Pending(prev), Ev::PureHover(next)) if prev.slot == next.slot && prev.window == next.window => {
            *state = St::Pending(next);
            crate::machine::Effects::none()
        }
        (St::Pending(prev), Ev::PureHover(next)) => { *state = St::Pending(next); crate::machine::Effects::one(Eff::Dispatch(prev)) }
        (St::Pending(prev), Ev::Flush) => { *state = St::Idle; crate::machine::Effects::one(Eff::Dispatch(prev)) }
        (St::Idle, Ev::Flush) | (_, Ev::Discard) => { *state = St::Idle; crate::machine::Effects::none() }
    }
}

/// Explicit state machine syncing `ActiveEventLoop::listen_device_events` with raw motion demand
/// on desktop hosts (macOS, Windows, and Unix X11/Wayland).
#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")), all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum DeviceEventListenState { #[default] Unknown, Never, WhenFocused }

#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")), all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DeviceEventListenEvent { Sync { wants_raw_motion: bool }, Reset }

#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")), all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DeviceEventListenEffect { Set(winit::event_loop::DeviceEvents) }

#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")), all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[doc(hidden)] pub fn step_device_event_listen(
    state: &mut DeviceEventListenState,
    event: DeviceEventListenEvent,
) -> crate::machine::Effects<DeviceEventListenEffect> {
    use winit::event_loop::DeviceEvents;
    use {DeviceEventListenEffect as Eff, DeviceEventListenEvent as Ev, DeviceEventListenState as St};
    match (*state, event) {
        (_, Ev::Reset) => { *state = St::Unknown; crate::machine::Effects::none() }
        (St::WhenFocused, Ev::Sync { wants_raw_motion: true })
        | (St::Never, Ev::Sync { wants_raw_motion: false }) => crate::machine::Effects::none(),
        (_, Ev::Sync { wants_raw_motion: true }) => { *state = St::WhenFocused; crate::machine::Effects::one(Eff::Set(DeviceEvents::WhenFocused)) }
        (_, Ev::Sync { wants_raw_motion: false }) => { *state = St::Never; crate::machine::Effects::one(Eff::Set(DeviceEvents::Never)) }
    }
}

#[cfg(not(target_arch = "wasm32"))]
type WindowPendingHover = PendingHover<WindowId, winit::dpi::PhysicalPosition<f64>, Instant>;

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static PENDING_HOVER: std::cell::Cell<HoverCoalesceState<WindowId, winit::dpi::PhysicalPosition<f64>, Instant>> =
        const { std::cell::Cell::new(HoverCoalesceState::Idle) };
    #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
    static DEVICE_EVENT_LISTEN: std::cell::Cell<DeviceEventListenState> =
        const { std::cell::Cell::new(DeviceEventListenState::Unknown) };
}

#[cfg(not(target_arch = "wasm32"))]
fn step_pending_hover(
    hosts: &mut [Option<Box<dyn AnyHost>>],
    event: HoverCoalesceEvent<WindowId, winit::dpi::PhysicalPosition<f64>, Instant>,
) {
    let effects = PENDING_HOVER.with(|c| { let mut s = c.get(); let eff = step_hover_coalesce(&mut s, event); c.set(s); eff });
    for HoverCoalesceEffect::Dispatch(pending) in effects {
        if let Some(Some(host)) = hosts.get_mut(pending.slot)
            && host.owns(pending.window)
        {
            #[cfg(target_os = "macos")]
            begin_turn_work_interval(&**host);
            if let Some(win_host) = host.as_inspect_host() {
                win_host.dispatch_coalesced_hover(pending.window, pending.position, pending.arrived_at);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn clear_pending_hover() {
    PENDING_HOVER.with(|c| { let mut s = c.get(); let _ = step_hover_coalesce(&mut s, HoverCoalesceEvent::Discard); c.set(s); });
}

#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
fn sync_device_events(hosts: &[Option<Box<dyn AnyHost>>], event_loop: &ActiveEventLoop) {
    let wants_raw_motion = hosts.iter().flatten().any(|h| {
        h.as_inspect_host_ref().is_some_and(|host| {
            !host.life.finished() && !host.retired_app_owner && host.app.rt().wants_raw_pointer_motion()
        })
    });
    let effects = DEVICE_EVENT_LISTEN.with(|c| {
        let mut s = c.get();
        let eff = step_device_event_listen(&mut s, DeviceEventListenEvent::Sync { wants_raw_motion });
        c.set(s);
        eff
    });
    for DeviceEventListenEffect::Set(mode) in effects { event_loop.listen_device_events(mode); }
}

#[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
fn reset_device_events() {
    DEVICE_EVENT_LISTEN.with(|c| { let mut s = c.get(); let _ = step_device_event_listen(&mut s, DeviceEventListenEvent::Reset); c.set(s); });
}

#[cfg(target_os = "macos")]
#[inline]
fn begin_turn_work_interval(host: &dyn AnyHost) {
    if let Some(budget) = host.work_interval_budget() {
        crate::frame::work_interval::begin_turn(budget);
    }
}

#[cfg(target_os = "macos")]
#[inline]
fn begin_turn_work_interval_any(hosts: &[Option<Box<dyn AnyHost>>]) {
    if let Some(budget) = hosts.iter().flatten().filter_map(|h| h.work_interval_budget()).min() {
        crate::frame::work_interval::begin_turn(budget);
    }
}

/// Startup spans for the launch's first `WakeEvent::GpuReady` wakes, in order
/// (`startup.gpu.ready.<n>`); later ones aren't timed.
#[cfg(not(target_arch = "wasm32"))]
const GPU_READY_WAKES: &[(&str, &str)] = &[
    ("startup.gpu.ready.1.begin", "startup.gpu.ready.1.end"),
    ("startup.gpu.ready.2.begin", "startup.gpu.ready.2.end"),
    ("startup.gpu.ready.3.begin", "startup.gpu.ready.3.end"),
    ("startup.gpu.ready.4.begin", "startup.gpu.ready.4.end"),
    ("startup.gpu.ready.5.begin", "startup.gpu.ready.5.end"),
    ("startup.gpu.ready.6.begin", "startup.gpu.ready.6.end"),
];

#[cfg(not(target_arch = "wasm32"))]
impl ApplicationHandler<WakeEvent> for Windows {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        self.guard(event_loop, |this| {
            #[cfg(target_os = "macos")]
            crate::frame::work_interval::finish_turn();
            let _handling = crate::quit::handling();
            this.poll_quit_cleanup(event_loop);
            for host in this.hosts.iter_mut().flatten() { host.new_events(event_loop, cause); }
            if !event_loop.exiting() && !this.retired_gpus.is_empty() {
                this.retired_gpus.poll_due(crate::time::now());
            }
            // Before resumed there are no hosts to clean up.
            if this.factory.is_none() { this.cleanup(event_loop); }
        });
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "windows")]
        {
            let proxy = self.proxy.clone();
            crate::platform::win32::dpi_drag::set_occlusion_waker(std::sync::Arc::new(move || {
                proxy.send_event(WakeEvent::Turn).ok();
            }));
            crate::platform::win32::occlusion::install_cloak_hook();
        }
        self.resume_hosts(event_loop);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: WakeEvent) {
        self.guard(event_loop, |this| {
            let _handling = crate::quit::handling();
            if let WakeEvent::DisplayTick(slot) = event {
                if dispatch_or_defer_display_tick(
                    &mut this.hosts,
                    slot,
                    defer_display_tick,
                    |host| host.user_event(event_loop, WakeEvent::DisplayTick(slot)),
                ) == DisplayTickRoute::Inline
                {
                    this.cleanup(event_loop);
                }
                return;
            }
            step_pending_hover(&mut this.hosts, HoverCoalesceEvent::Flush);
            #[cfg(all(debug_assertions, not(target_os = "android")))]
            if let WakeEvent::SaveDevState(ack) = event {
                let entries = this.collect_dev_states();
                if let Some(bridge) = this.dev_state.as_mut() {
                    bridge.enqueue_save(entries, ack);
                } else if let Some(ack) = ack {
                    ack.send(false).ok();
                }
                return;
            }
            let slot = match &event {
                WakeEvent::DisplayTick(_) => return,
                WakeEvent::App(i) | WakeEvent::Live(i) | WakeEvent::Window(i, _) | WakeEvent::ReleaseFirstPresent(i) | WakeEvent::Focus(i) | WakeEvent::Flash(i, _)
                    | WakeEvent::Position(i, _) | WakeEvent::LogicalPosition(i, _) | WakeEvent::OuterFrame(i, _, _) | WakeEvent::Zoom(i) | WakeEvent::Level(i, _) | WakeEvent::ExcludeFromCapture(i, _) | WakeEvent::ClickThrough(i, _) | WakeEvent::CollectionBehavior(i, _) | WakeEvent::ColorScheme(i, _) | WakeEvent::WindowBackdrop(i, _) | WakeEvent::WindowTransparent(i, _) | WakeEvent::ResizeAnchor(i, _) | WakeEvent::SizeLimits(i, _) | WakeEvent::AspectRatio(i, _) | WakeEvent::KeepAwake(i, _) | WakeEvent::InhibitShortcuts(i, _) | WakeEvent::SystemChrome(i, _) | WakeEvent::Place(i, _) | WakeEvent::FullScreen(i, _) | WakeEvent::Frame(i, _) | WakeEvent::Opacity(i, _) | WakeEvent::BindOpacity(i, _)
                    | WakeEvent::A11y(i) | WakeEvent::FrameSlot(i, _) | WakeEvent::GpuReady(i) | WakeEvent::ResizeSync(i) | WakeEvent::Paste(i) | WakeEvent::EdrChanged(i) => *i,
                WakeEvent::Reopen => {
                    #[cfg(target_os = "macos")]
                    begin_turn_work_interval_any(&this.hosts);
                    this.reopen(event_loop);
                    this.cleanup(event_loop);
                    return;
                }
                // A session query (`ending: false`) can still be cancelled: the windows stay up.
                WakeEvent::Quit(ending) => {
                    this.quit(event_loop, *ending, *ending);
                    this.cleanup(event_loop);
                    return;
                }
                WakeEvent::QuitRequest => {
                    #[cfg(target_os = "macos")]
                    begin_turn_work_interval_any(&this.hosts);
                    this.quit_request(event_loop);
                    this.cleanup(event_loop);
                    return;
                }
                WakeEvent::QuitCleanup => { this.poll_quit_cleanup(event_loop); return; }
                WakeEvent::Turn => { #[cfg(not(target_arch = "wasm32"))] this.turn(event_loop); return; }
                WakeEvent::FileDrop => return,
                WakeEvent::AppColorScheme => {
                    #[cfg(target_os = "macos")]
                    begin_turn_work_interval_any(&this.hosts);
                    for host in this.hosts.iter_mut().flatten() {
                        host.apply_app_color_scheme();
                    }
                    return;
                }
                #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
                WakeEvent::AppIconChanged => {
                    for host in this.hosts.iter_mut().flatten() {
                        host.apply_app_icon();
                    }
                    return;
                }
                WakeEvent::LayerPending => {
                    let _ = wayland_wake::step(&mut this.wayland_wake, wayland_wake::Event::WakeReceived);
                    return;
                }
                WakeEvent::SessionLock => {
                    this.session_lock.poll(event_loop);
                    this.cleanup(event_loop);
                    return;
                }
                WakeEvent::DisplaysChanged => {
                    let events = this.display_watch.refresh(event_loop);
                    this.on_display_events(event_loop, &events);
                    this.mark_placements_dirty();
                    #[cfg(target_os = "windows")]
                    {
                        crate::platform::win32::compositor_clock::notify_display_change();
                        for host in this.hosts.iter_mut().flatten() {
                            if let Some(window_host) = host.as_inspect_host() {
                                window_host.revalidate_surface();
                            }
                        }
                    }
                    this.cleanup(event_loop);
                    return;
                }
                WakeEvent::ActiveSpaceChanged => {
                    this.active_space_changed(event_loop);
                    this.cleanup(event_loop);
                    return;
                }
                WakeEvent::Power(power_event) => {
                    this.power(event_loop, *power_event);
                    this.cleanup(event_loop);
                    return;
                }
                WakeEvent::ClipboardChange => {
                    this.clipboard_change(event_loop);
                    this.cleanup(event_loop);
                    return;
                }
                WakeEvent::DesktopPointer => {
                    crate::window::shell_hooks::desktop_pointer_drain();
                    this.cleanup(event_loop);
                    return;
                }
                WakeEvent::MemoryWarning => {
                    this.memory_warning(event_loop);
                    this.cleanup(event_loop);
                    return;
                }
                WakeEvent::NetworkStatus(status, watch_gen) => {
                    this.network_status(event_loop, *status, *watch_gen);
                    this.cleanup(event_loop);
                    return;
                }
                WakeEvent::InputSourceChanged => {
                    this.input_source_watch.refresh();
                    this.deliver_input_source(event_loop);
                    this.cleanup(event_loop);
                    return;
                }
                WakeEvent::ClockChange(kind) => {
                    this.clock_change(event_loop, *kind);
                    this.cleanup(event_loop);
                    return;
                }
                #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                WakeEvent::MaterialPolicyChanged => {
                    for host in this.hosts.iter_mut().flatten() {
                        host.on_material_policy_changed();
                    }
                    return;
                }
                #[cfg(target_os = "windows")]
                WakeEvent::SessionRevalidate => {
                    if crate::platform::win32::session_lock::take_revalidate_pending() {
                        let inactive = crate::platform::win32::occlusion::is_session_inactive_for_desktop();
                        for host in this.hosts.iter_mut().flatten() {
                            if let Some(window_host) = host.as_inspect_host()
                                && !window_host.life.finished()
                            {
                                window_host.in_turn(|h| {
                                    if !inactive {
                                        h.revalidate_surface();
                                    }
                                    if let Some(hwnd) = h.win.as_ref().and_then(|w| crate::platform::win32::hwnd(&w.window)) {
                                        let _ = crate::platform::win32::dpi_drag::refresh_system_occluded(hwnd, h.life.covered_by(crate::window::state::Cover::System));
                                    }
                                    let uncovered_looked = h.reconcile_win32_system_occluded(event_loop);
                                    if h.life.finished() || event_loop.exiting() {
                                        return;
                                    }
                                    if !uncovered_looked {
                                        if !inactive {
                                            h.look_stale();
                                        }
                                        let _ = h.look_and_flush_rest(event_loop);
                                    }
                                    if !inactive && let Some(w) = h.win.as_mut() {
                                        let event = if h.life.shown() && h.life.covered() && !w.minimized() {
                                            crate::window::win32::covered_draw::CoveredDrawEvent::Resume(crate::time::now())
                                        } else {
                                            crate::window::win32::covered_draw::CoveredDrawEvent::Drawn
                                        };
                                        w.covered_draw = w.covered_draw.step(event);
                                    }
                                });
                            } else if !host.finished() {
                                host.user_event(event_loop, WakeEvent::SessionRevalidate);
                            }
                            if event_loop.exiting() {
                                break;
                            }
                        }
                        this.cleanup(event_loop);
                    }
                    return;
                }
                #[cfg(all(debug_assertions, not(target_os = "android")))]
                WakeEvent::SaveDevState(_) => return,
                #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
                WakeEvent::InspectSocket => {
                    if let Some(inspect) = this.inspect.as_mut() {
                        inspect.drain_requests(&mut this.hosts, event_loop, crate::time::now());
                    }
                    for host in this.hosts.iter_mut().flatten() {
                        host.apply_pending(event_loop);
                    }
                    this.cleanup(event_loop);
                    return;
                }
                #[cfg(all(debug_assertions, not(target_os = "android")))]
                WakeEvent::SaveDevStateAndExit => {
                    let needs_save = this.dev_state.as_ref().is_some_and(|b| !b.saved_for_restart());
                    if needs_save {
                        let entries = this.collect_dev_states();
                        if let Some(bridge) = this.dev_state.as_mut() {
                            let _ = bridge.save_sync(entries, dev_state::SAVE_TIMEOUT);
                        }
                    }
                    event_loop.exit();
                    return;
                }
            };
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if matches!(event, WakeEvent::App(_)) {
                crate::platform::wayland::primary_selection::wire::drain_completed_reads(false);
            }
            if matches!(event, WakeEvent::Focus(_)) {
                this.focus_order.promote(slot);
            }
            if matches!(event, WakeEvent::App(_))
                && let Some(Some(host)) = this.hosts.get_mut(slot)
                && host.prepare_session_lock_app_wake()
            {
                this.session_lock.poll(event_loop);
            }
            if let Some(Some(host)) = this.hosts.get_mut(slot) {
                // Startup spans: each of the first wakes the GPU thread sends (made, a quiet frame,
                // the hand-over frame done), timed on the UI thread. The `gpu.window.*` marks that
                // fall inside one say what it did (attached, deferred, handed, failed).
                let gpu_wake = if matches!(event, WakeEvent::GpuReady(_)) {
                    crate::marks::span_start()
                } else {
                    None
                };
                #[cfg(target_os = "macos")]
                if crate::frame::work_interval::wake_event_leads_to_frame(&event) {
                    begin_turn_work_interval(&**host);
                }
                host.user_event(event_loop, event);
                if gpu_wake.is_some()
                    && let Some(names) = crate::marks::next_span(GPU_READY_WAKES)
                {
                    crate::marks::span_end(gpu_wake, names);
                }
            }
            this.cleanup(event_loop);
        });
    }
    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        self.guard(event_loop, |this| {
            if rune_core::handover::is_input_frozen()
                && !matches!(
                    event,
                    WindowEvent::ActivationTokenDone { .. }
                        | WindowEvent::Resized(_)
                        | WindowEvent::Moved(_)
                        | WindowEvent::Destroyed
                        | WindowEvent::Focused(_)
                        | WindowEvent::CaptureLost
                        | WindowEvent::ScaleFactorChanged { .. }
                        | WindowEvent::ScreenChanged
                        | WindowEvent::ThemeChanged(_)
                        | WindowEvent::Occluded(_)
                        | WindowEvent::RedrawRequested
                )
            {
                return;
            }
            let _handling = crate::quit::handling();
            // Coalesce consecutive pure-hover `CursorMoved` events per turn; drags/hooks stay raw.
            if let WindowEvent::CursorMoved { position, .. } = &event
                && !crate::app_drag::is_globally_active()
                && let Some(slot) = this.hosts.iter().position(|h| h.as_ref().is_some_and(|h| h.owns(id)))
                && this.hosts[slot].as_ref().and_then(|h| h.as_inspect_host_ref()).is_some_and(Host::can_coalesce_hover)
            {
                let arrived_at = { let _s = crate::input::time::arrived(&event); crate::input::time::current().unwrap_or_else(crate::time::now) };
                step_pending_hover(
                    &mut this.hosts,
                    HoverCoalesceEvent::PureHover(WindowPendingHover { slot, window: id, position: *position, arrived_at }),
                );
                return;
            }
            step_pending_hover(&mut this.hosts, HoverCoalesceEvent::Flush);
            // The last window's close ends a fast-exiting app: the window can go at once.
            #[cfg(not(target_arch = "wasm32"))]
            if matches!(event, WindowEvent::CloseRequested) && crate::quit::fast_exit_hook().is_some()
                && !crate::quit::cleanup::has_hooks()
                && !crate::quit::has_quit_request_hooks()
                && !this.hosts.iter().flatten().any(|h| !h.owns(id) && !h.finished() && h.keeps_loop())
                && let Some(host) = this.hosts.iter_mut().flatten().find(|h| h.owns(id) && h.keeps_loop())
            {
                host.closing_ends_app();
            }
            let owner_slot = this.hosts.iter().position(|h| h.as_ref().is_some_and(|h| h.owns(id)));
            #[cfg(target_os = "macos")]
            if crate::frame::work_interval::window_event_leads_to_frame(&event)
                && let Some(host) = owner_slot.and_then(|s| this.hosts.get(s)).and_then(Option::as_ref)
            {
                begin_turn_work_interval(&**host);
            }
            if matches!(event, WindowEvent::Focused(true))
                && let Some(slot) = owner_slot
            {
                this.focus_order.promote(slot);
            }
            let was_app_dragging = crate::app_drag::is_globally_active();
            let moved_pos = match &event {
                WindowEvent::CursorMoved { position, .. } => Some(*position),
                _ => None,
            };
            let drag_route = if was_app_dragging
                && let Some(slot) = owner_slot
            {
                match &event {
                    WindowEvent::CursorMoved { position, .. } => app_drag::route_cross_window_app_drag(
                        &mut this.hosts,
                        &this.focus_order,
                        slot,
                        app_drag::DragRouteEvent::Move(*position),
                    ),
                    WindowEvent::MouseInput {
                        state: winit::event::ElementState::Released,
                        button: winit::event::MouseButton::Left,
                        ..
                    } => app_drag::route_cross_window_app_drag(
                        &mut this.hosts,
                        &this.focus_order,
                        slot,
                        app_drag::DragRouteEvent::Release,
                    ),
                    _ => app_drag::DragRouteOutcome { skip_source_event: false, wake_pending: false },
                }
            } else {
                app_drag::DragRouteOutcome { skip_source_event: false, wake_pending: false }
            };
            if !drag_route.skip_source_event
                && let Some(host) = owner_slot.and_then(|s| this.hosts.get_mut(s)).and_then(Option::as_mut)
            {
                let _input = crate::input::time::arrived(&event);
                host.window_event(event_loop, id, event);
            }
            let post_wake = if !was_app_dragging
                && crate::app_drag::is_globally_active()
                && let (Some(slot), Some(pos)) = (owner_slot, moved_pos)
            {
                app_drag::route_cross_window_app_drag(
                    &mut this.hosts,
                    &this.focus_order,
                    slot,
                    app_drag::DragRouteEvent::Move(pos),
                ).wake_pending
            } else {
                false
            };
            if crate::app_drag::has_pending_ends() || drag_route.wake_pending || post_wake {
                for host in this.hosts.iter_mut().flatten() {
                    host.wake_if_app_drag_pending();
                }
            }
            this.cleanup(event_loop);
        });
    }
    fn device_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _device_id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        let winit::event::DeviceEvent::MouseMotion { delta: (dx, dy) } = event else { return };
        self.guard(event_loop, |this| {
            let _handling = crate::quit::handling();
            for host in this.hosts.iter_mut().flatten() {
                host.pointer_motion(dx, dy);
            }
        });
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "windows")]
        if crate::platform::win32::dpi_drag::take_any_system_occluded_pending() {
            self.guard(event_loop, |this| {
                for host in this.hosts.iter_mut().flatten() {
                    if let Some(window_host) = host.as_inspect_host()
                        && !window_host.life.finished()
                    {
                        let _ = window_host.in_turn(|h| h.reconcile_win32_system_occluded(event_loop));
                    }
                    if event_loop.exiting() {
                        break;
                    }
                }
            });
        }
        self.finish_event_loop_turn(event_loop);
    }

    fn io_source_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        event: winit::io_source::IoSourceEvent,
    ) {
        self.guard(event_loop, |this| {
            let _handling = crate::quit::handling();
            if crate::app::io_source::dispatch_event(event) {
                for host in this.hosts.iter_mut().flatten() {
                    host.apply_pending(event_loop);
                }
                this.cleanup(event_loop);
            }
        });
    }

    fn macos_quit_key(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        phase: winit::platform::macos::QuitKeyPhase,
    ) -> bool {
        let event = match phase {
            winit::platform::macos::QuitKeyPhase::Pressed => crate::QuitKeyEvent::Pressed,
            winit::platform::macos::QuitKeyPhase::Released => crate::QuitKeyEvent::Released,
            winit::platform::macos::QuitKeyPhase::Cancelled => crate::QuitKeyEvent::Cancelled,
        };
        let mut consumed = false;
        self.guard(event_loop, |this| {
            let _handling = crate::quit::handling();
            let target = this
                .hosts
                .iter_mut()
                .flatten()
                .find(|h| h.owns(id) && !h.finished() && h.has_quit_key());
            let response = if let Some(host) = target {
                #[cfg(target_os = "macos")]
                begin_turn_work_interval(&**host);
                host.quit_key_hook(event_loop, event)
            } else if let Some(host) = this
                .hosts
                .iter_mut()
                .flatten()
                .find(|h| !h.finished() && h.has_quit_key())
            {
                #[cfg(target_os = "macos")]
                begin_turn_work_interval(&**host);
                host.quit_key_hook(event_loop, event)
            } else {
                None
            };
            consumed = response == Some(crate::QuitKeyResponse::Consume);
            this.cleanup(event_loop);
        });
        consumed
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "windows")]
        {
            crate::platform::win32::occlusion::uninstall_cloak_hook();
            crate::platform::win32::dpi_drag::clear_occlusion_waker();
        }
        self.exit_hosts(event_loop);
    }
}
