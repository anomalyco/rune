//! The `ApplicationHandler` itself: resume, user and window events, device motion, the idle
//! turn and exit.

#[cfg(not(target_arch = "wasm32"))]
use super::*;

/// Per-turn deduplicated queue of deferred `WakeEvent::DisplayTick` host slots.
///
/// Deferring display ticks from `user_event` to `about_to_wait` lets same-turn input events and
/// queued `App`/`Live`/`Window` wakes land in the **current** tick instead of waiting a full
/// refresh interval, while coalescing duplicate ticks for the same window.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct PendingDisplayTicks {
    slots: Vec<usize>,
}

#[cfg(not(target_arch = "wasm32"))]
impl PendingDisplayTicks {
    fn push(&mut self, slot: usize) {
        if !self.slots.contains(&slot) {
            self.slots.push(slot);
        }
    }

    fn take(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.slots)
    }

    fn clear(&mut self) {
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

/// Latest coalesced pure-hover `CursorMoved` payload (verified mouse + arrival timestamp) waiting
/// to flush before the next non-hover event or `about_to_wait`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingHover<W, P, T> { slot: usize, window: W, position: P, arrived_at: T }

/// Explicit state machine for per-turn pure-hover `CursorMoved` coalescing.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum HoverCoalesceState<W, P, T> { #[default] Idle, Pending(PendingHover<W, P, T>) }

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoverCoalesceEvent<W, P, T> { PureHover(PendingHover<W, P, T>), Flush, Discard }

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoverCoalesceEffect<W, P, T> { Dispatch(PendingHover<W, P, T>) }

#[cfg(not(target_arch = "wasm32"))]
fn step_hover_coalesce<W: PartialEq + Copy, P: Copy, T: Copy>(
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
/// on macOS and Windows (X11 is left untouched because winit only applies `RAW_MOTION` on focus
/// transitions, so toggling `Never -> WhenFocused` while focused would break pointer lock).
#[cfg(any(target_os = "macos", target_os = "windows", all(test, not(target_arch = "wasm32"))))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DeviceEventListenState { #[default] Unknown, Never, WhenFocused }

#[cfg(any(target_os = "macos", target_os = "windows", all(test, not(target_arch = "wasm32"))))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceEventListenEvent { Sync { wants_raw_motion: bool }, Reset }

#[cfg(any(target_os = "macos", target_os = "windows", all(test, not(target_arch = "wasm32"))))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceEventListenEffect { Set(winit::event_loop::DeviceEvents) }

#[cfg(any(target_os = "macos", target_os = "windows", all(test, not(target_arch = "wasm32"))))]
fn step_device_event_listen(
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
    #[cfg(any(target_os = "macos", target_os = "windows"))]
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
            && let Some(win_host) = host.as_inspect_host()
        {
            win_host.dispatch_coalesced_hover(pending.window, pending.position, pending.arrived_at);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn clear_pending_hover() {
    PENDING_HOVER.with(|c| { let mut s = c.get(); let _ = step_hover_coalesce(&mut s, HoverCoalesceEvent::Discard); c.set(s); });
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn sync_device_events(hosts: &[Option<Box<dyn AnyHost>>], event_loop: &ActiveEventLoop) {
    let wants_raw_motion = hosts.iter().flatten().any(|h| {
        h.as_inspect_host_ref().is_some_and(|host| !host.life.finished() && host.app.rt().wants_raw_pointer_motion())
    });
    let effects = DEVICE_EVENT_LISTEN.with(|c| {
        let mut s = c.get();
        let eff = step_device_event_listen(&mut s, DeviceEventListenEvent::Sync { wants_raw_motion });
        c.set(s);
        eff
    });
    for DeviceEventListenEffect::Set(mode) in effects { event_loop.listen_device_events(mode); }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn reset_device_events() {
    DEVICE_EVENT_LISTEN.with(|c| { let mut s = c.get(); let _ = step_device_event_listen(&mut s, DeviceEventListenEvent::Reset); c.set(s); });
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
        self.guard(event_loop, |this| {
            let _handling = crate::quit::handling();
            let Some(factory) = this.factory.take() else { return };
            clear_pending_hover();
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            reset_device_events();
            crate::marks::mark("loop.resumed");
            #[cfg(all(feature = "accessibility", target_os = "macos"))]
            crate::a11y::install_macos_app_accessibility();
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
                spec.start(this.args.clone(), Start { proxy: this.proxy.clone(), slot, gpu: this.gpu.clone(), wayland, traced, dynamic: false, #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))] inspect_socket: this.inspect.is_some(), overlays: &mut overlays, on_display_close: &mut on_display_close, on_displays: &mut on_displays, #[cfg(all(debug_assertions, not(target_os = "android")))] dev_states: &mut pending_dev_states })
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
            this.display_watch.add_hooks(on_displays, event_loop, Some(&displays), &this.proxy);
            this.session_lock.resumed(event_loop, &this.proxy);
            this.connect_overlays(overlays, event_loop);
            // A launch with no window makes its menu bar now; a window's first frame made it.
            #[cfg(target_os = "macos")]
            crate::native_menu::bar_ready();
            #[cfg(target_os = "macos")]
            {
                let proxy = this.proxy.clone();
                crate::platform::reopen::install(move || proxy.send_event(WakeEvent::Reopen).is_ok());
            }
            // macOS: only a process outside a bundle takes later launches (`single_instance`).
            #[cfg(target_os = "macos")]
            let takes_launches = !crate::relaunch::bundled();
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            let takes_launches = true;
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            if takes_launches {
                let proxy = this.proxy.clone();
                crate::open_url::instance::on_relaunch(move || proxy.send_event(WakeEvent::Reopen).is_ok());
            }
            #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
            {
                let proxy = this.proxy.clone();
                crate::system_material::windows::set_policy_waker(std::sync::Arc::new(move || {
                    proxy.send_event(WakeEvent::MaterialPolicyChanged).ok();
                }));
            }
            app_events::install_quit(&this.hosts, &this.proxy);
            this.power_watch.sync(&this.hosts, &this.proxy);
            this.clipboard_watch.sync(&this.hosts, &this.proxy);
            crate::open_url::incoming::settle();
            // A window opened at launch took it; a GPU kept for a later one would sit idle until then.
            crate::render::discard_prewarm();
            this.cleanup(event_loop);
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if !event_loop.exiting() { sync_device_events(&this.hosts, event_loop); }
        });
    }
    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: WakeEvent) {
        self.guard(event_loop, |this| {
            let _handling = crate::quit::handling();
            if let WakeEvent::DisplayTick(slot) = event {
                defer_display_tick(slot);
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
                WakeEvent::App(i) | WakeEvent::Live(i) | WakeEvent::Window(i, _) | WakeEvent::Focus(i) | WakeEvent::Flash(i, _)
                    | WakeEvent::Position(i, _) | WakeEvent::LogicalPosition(i, _) | WakeEvent::OuterFrame(i, _, _) | WakeEvent::Zoom(i) | WakeEvent::Level(i, _) | WakeEvent::ExcludeFromCapture(i, _) | WakeEvent::ColorScheme(i, _) | WakeEvent::WindowBackdrop(i, _) | WakeEvent::WindowTransparent(i, _) | WakeEvent::ResizeAnchor(i, _) | WakeEvent::SizeLimits(i, _) | WakeEvent::AspectRatio(i, _) | WakeEvent::KeepAwake(i, _) | WakeEvent::Place(i, _) | WakeEvent::Frame(i, _) | WakeEvent::Opacity(i, _) | WakeEvent::BindOpacity(i, _)
                    | WakeEvent::A11y(i) | WakeEvent::FrameSlot(i, _) | WakeEvent::GpuReady(i) | WakeEvent::ResizeSync(i) | WakeEvent::EdrChanged(i) => *i,
                WakeEvent::Reopen => {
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
                WakeEvent::QuitRequest => { this.quit_request(event_loop); this.cleanup(event_loop); return; }
                WakeEvent::QuitCleanup => { this.poll_quit_cleanup(event_loop); return; }
                WakeEvent::Turn => { #[cfg(not(target_arch = "wasm32"))] this.turn(event_loop); return; }
                WakeEvent::FileDrop => return,
                WakeEvent::AppColorScheme => {
                    for host in this.hosts.iter_mut().flatten() {
                        host.apply_app_color_scheme();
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
                    this.display_watch.refresh(event_loop);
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
                #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                WakeEvent::MaterialPolicyChanged => {
                    for host in this.hosts.iter_mut().flatten() {
                        host.on_material_policy_changed();
                    }
                    return;
                }
                #[cfg(all(debug_assertions, not(target_os = "android")))]
                WakeEvent::SaveDevState(_) => return,
                #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))]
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
                && !this.hosts.iter().flatten().any(|h| !h.owns(id) && !h.finished() && h.keeps_loop())
                && let Some(host) = this.hosts.iter_mut().flatten().find(|h| h.owns(id) && h.keeps_loop())
            {
                host.closing_ends_app();
            }
            let owner_slot = this.hosts.iter().position(|h| h.as_ref().is_some_and(|h| h.owns(id)));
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
        self.guard(event_loop, |this| {
            let _handling = crate::quit::handling();
            if !event_loop.exiting() { step_pending_hover(&mut this.hosts, HoverCoalesceEvent::Flush); } else { clear_pending_hover(); }
            // Windows, Linux: a later launch handed to this loop (`single_instance`) is served once
            // the app goes on with a window shown. One that came as the app ended (its last window
            // already closing, the quit not started) isn't: the process starts the app again for it.
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            if crate::open_url::instance::launches_waiting() && !event_loop.exiting() && !crate::quit::quitting() {
                let windows: Vec<_> = this.hosts.iter().map(|h| h.as_ref().map(|h| h.reopen_candidate()).unwrap_or_default()).collect();
                if crate::platform::reopen::has_visible(&windows) {
                    crate::open_url::instance::served();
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
            crate::marks::loop_waits();
            #[cfg(target_os = "macos")]
            crate::native_menu::settle_standard_menus();
            #[cfg(target_os = "macos")]
            crate::platform::macos::launch::settle();
            #[cfg(target_os = "macos")]
            crate::platform::app_icon::settle();
            crate::cursor::os::make_pending(event_loop);
            if !event_loop.exiting() {
                this.display_watch.poll(event_loop);
                this.session_lock.poll(event_loop);
            }
            let mut animating = false;
            for host in this.hosts.iter_mut().flatten() {
                animating |= host.about_to_wait(event_loop);
            }
            let wayland = is_wayland(event_loop);
            if wayland && !event_loop.exiting() {
                wayland_wake::dispatch_pending_queues(&mut this.hosts);
            }
            // A window or overlay that closed, or an overlay queued via `AppHandle::overlay`,
            // is reconciled before the loop sleeps.
            if this.hosts.iter().flatten().any(|host| host.finished() || host.has_pending_overlays() || host.has_pending_focus_window())
                || crate::quit::cleanup::has_pending_quit()
                || this.needs_wayland_flash_cleanup()
            {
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
            #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))]
            if !event_loop.exiting()
                && let Some(inspect) = this.inspect.as_mut()
            {
                inspect.drain_requests(&mut this.hosts, event_loop, now);
                for host in this.hosts.iter_mut().flatten() {
                    host.apply_pending(event_loop);
                }
                if !event_loop.exiting() {
                    inspect.poll_waits(&mut this.hosts, now);
                }
            }
            for host in this.hosts.iter_mut().flatten() { host.turn_ends(event_loop, now); }
            if !event_loop.exiting() && !this.retired_gpus.is_empty() {
                this.retired_gpus.poll_due(now);
            }
            if !event_loop.exiting() && this.hosts.iter().flatten().any(|host| host.has_pending_focus_window()) {
                this.cleanup(event_loop);
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            let (primary_watch, primary_pending, clipboard_watch, clipboard_pending) =
                if wayland && !event_loop.exiting() {
                    let pw = crate::platform::wayland::primary_selection::wire::needs_wake_on_read();
                    let pp = pw && crate::platform::wayland::primary_selection::wire::has_pending_events();
                    let cw = crate::platform::wayland::drop::needs_clipboard_wake();
                    let cp = cw && crate::platform::wayland::drop::has_pending_clipboard_events();
                    (pw, pp, cw, cp)
                } else {
                    (false, false, false, false)
                };
            #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            let (primary_watch, primary_pending, clipboard_watch, clipboard_pending) = (false, false, false, false);
            let has_display_watch = wayland
                && !event_loop.exiting()
                && (display_queue::has_watches()
                    || this.display_watch.needs_wayland_wake()
                    || this.session_lock.needs_wayland_wake()
                    || primary_watch
                    || clipboard_watch);
            let has_pending_display = has_display_watch
                && (display_queue::has_pending()
                    || this.display_watch.has_pending_wayland_events()
                    || this.session_lock.has_pending_wayland_events()
                    || primary_pending
                    || clipboard_pending);
            let effects = wayland_wake::about_to_wait(&mut this.wayland_wake, &this.hosts, has_display_watch, has_pending_display);
            this.apply_wayland_wake(event_loop, effects);
            // Layer surfaces have no redraw events: keep turning while one animates (its vsync
            // paces the loop). Hosts whose only motion is an ambient loop sleep until its next step.
            #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))]
            let inspect_deadline = this.inspect.as_ref().and_then(|i| i.next_deadline());
            #[cfg(not(any(feature = "tooling", feature = "hot", debug_assertions, test)))]
            let inspect_deadline = None;
            let deadline = this
                .hosts
                .iter()
                .flatten()
                .filter_map(|host| host.wake_deadline())
                .chain((!event_loop.exiting()).then(|| this.retired_gpus.deadline()).flatten())
                .chain(this.quit_cleanup.deadline())
                .chain(inspect_deadline)
                .min();
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if !event_loop.exiting() { sync_device_events(&this.hosts, event_loop); }
            event_loop.set_control_flow(if animating { ControlFlow::Poll }
                else { deadline.map_or(ControlFlow::Wait, |at| ControlFlow::WaitUntil(crate::time::for_winit(at))) });
        });
    }
    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        clear_pending_display_ticks();
        clear_pending_hover();
        #[cfg(any(target_os = "macos", target_os = "windows"))]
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
            self.display_error = crate::platform::layer_shell::display_error(display.as_raw());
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
        #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))]
        if let Some(inspect) = self.inspect.as_mut() {
            inspect.shutdown_with_hosts(&mut self.hosts);
        }
        self.session_lock.exiting();
        self.display_watch.shutdown();
        self.power_watch.shutdown();
        self.clipboard_watch.shutdown();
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
                crate::tray::remove_all();
            },
            || {
                self.session_lock.release_wayland();
                app_events::finish_wayland_teardown(event_loop, has_display_error);
                crate::marks::mark("windows.dropped");
                crate::app::service::shutdown();
                crate::clipboard::shutdown();
            },
            crate::relaunch::spawn,
            || {
                #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
                crate::open_url::instance::exited();
            },
        );
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::{
        DeviceEventListenEffect, DeviceEventListenEvent, DeviceEventListenState,
        HoverCoalesceEffect, HoverCoalesceEvent, HoverCoalesceState, PendingDisplayTicks,
        PendingHover, step_device_event_listen, step_hover_coalesce,
    };

    #[test]
    fn pending_display_ticks_deduplicate_per_slot_and_preserve_order() {
        let mut q = PendingDisplayTicks::default();
        assert!(q.take().is_empty());
        q.push(2);
        q.push(0);
        q.push(2);
        q.push(1);
        q.push(0);
        assert_eq!(q.take(), vec![2, 0, 1]);
        assert!(q.take().is_empty(), "take drains the queue");

        q.push(3);
        q.clear();
        assert!(q.take().is_empty(), "clear discards pending ticks");
    }

    #[test]
    fn hover_coalesce_overwrites_same_window_and_flushes_before_other_events() {
        let mut state: HoverCoalesceState<u32, (i32, i32), u64> = HoverCoalesceState::default();
        let hover = |slot, window, position, arrived_at| PendingHover { slot, window, position, arrived_at };

        // Consecutive pure-hover moves on the same window overwrite in place, keeping latest arrival timestamp.
        assert!(step_hover_coalesce(&mut state, HoverCoalesceEvent::PureHover(hover(0, 10, (1, 2), 100))).is_empty());
        assert!(step_hover_coalesce(&mut state, HoverCoalesceEvent::PureHover(hover(0, 10, (3, 4), 101))).is_empty());
        assert!(step_hover_coalesce(&mut state, HoverCoalesceEvent::PureHover(hover(0, 10, (5, 6), 102))).is_empty());

        // Flushing before a click, wheel, leave, or about_to_wait dispatches only the latest move and timestamp.
        let flushed: Vec<_> = step_hover_coalesce(&mut state, HoverCoalesceEvent::Flush).into_iter().collect();
        assert_eq!(flushed, vec![HoverCoalesceEffect::Dispatch(hover(0, 10, (5, 6), 102))]);
        assert_eq!(state, HoverCoalesceState::Idle);
        assert!(step_hover_coalesce(&mut state, HoverCoalesceEvent::Flush).is_empty());

        // Moving onto a second window flushes the first window's pending hover in order.
        assert!(step_hover_coalesce(&mut state, HoverCoalesceEvent::PureHover(hover(0, 10, (7, 8), 200))).is_empty());
        let switched: Vec<_> = step_hover_coalesce(&mut state, HoverCoalesceEvent::PureHover(hover(1, 20, (9, 10), 201)))
            .into_iter()
            .collect();
        assert_eq!(switched, vec![HoverCoalesceEffect::Dispatch(hover(0, 10, (7, 8), 200))]);
        assert_eq!(state, HoverCoalesceState::Pending(hover(1, 20, (9, 10), 201)));

        // Discarding on exit drops pending hover without dispatching.
        assert!(step_hover_coalesce(&mut state, HoverCoalesceEvent::Discard).is_empty());
        assert_eq!(state, HoverCoalesceState::Idle);
    }

    #[test]
    fn device_event_listen_transitions_only_when_raw_motion_demand_changes() {
        use winit::event_loop::DeviceEvents;

        let mut state = DeviceEventListenState::default();
        let eff: Vec<_> = step_device_event_listen(
            &mut state,
            DeviceEventListenEvent::Sync { wants_raw_motion: false },
        )
        .into_iter()
        .collect();
        assert_eq!(eff, vec![DeviceEventListenEffect::Set(DeviceEvents::Never)]);
        assert!(
            step_device_event_listen(
                &mut state,
                DeviceEventListenEvent::Sync { wants_raw_motion: false },
            )
            .is_empty(),
            "steady false must not re-register OS raw input",
        );

        let eff: Vec<_> = step_device_event_listen(
            &mut state,
            DeviceEventListenEvent::Sync { wants_raw_motion: true },
        )
        .into_iter()
        .collect();
        assert_eq!(eff, vec![DeviceEventListenEffect::Set(DeviceEvents::WhenFocused)]);
        assert!(
            step_device_event_listen(
                &mut state,
                DeviceEventListenEvent::Sync { wants_raw_motion: true },
            )
            .is_empty(),
            "steady true must not re-register OS raw input",
        );

        let eff: Vec<_> = step_device_event_listen(
            &mut state,
            DeviceEventListenEvent::Sync { wants_raw_motion: false },
        )
        .into_iter()
        .collect();
        assert_eq!(eff, vec![DeviceEventListenEffect::Set(DeviceEvents::Never)]);

        assert!(step_device_event_listen(&mut state, DeviceEventListenEvent::Reset).is_empty());
        assert_eq!(state, DeviceEventListenState::Unknown);
    }
}
