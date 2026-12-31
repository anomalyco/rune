//! Direct `libc::poll` Wayland event loop (`PlatformEventLoop`, `PlatformActiveLoop`, proxy).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use raw_window_handle::{DisplayHandle, HandleError};
use rune_wayland::{Connection, EventQueue, QueueHandle};
use rune_wayland::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::Mode as ZxdgDecoMode;

use crate::backend::{
    ActiveLoopBackend, DisplayBackend, EventLoopBackend, ProxyBackend,
};
use crate::unix::{UnixActiveLoop, UnixDisplayHandle, UnixProxy, UnixWindow};
use crate::dpi::LogicalSize;
#[cfg(any(feature = "wayland-full", feature = "x11"))]
use crate::event::{DeviceEvent, DeviceId};
use crate::event::{DeviceEvents, InnerSizeWriter, StartCause, WindowEvent};
use crate::event_loop::{
    ActiveEventLoop, ApplicationHandler, ControlFlow, EventLoopClosed, EventLoopError,
    EventLoopProxy, OsError, OwnedDisplayHandle,
};
use crate::monitor::{MonitorHandle, MonitorNativeId};
use crate::platform::startup_notify;
use crate::unix::QueuedEvent;
use crate::unix::io_source::IoPollState;
use crate::unix::poll_loop::{TimerId, WakePipe};
use crate::window::{ActivationToken, Fullscreen, Theme, WindowAttributes, WindowId};

use super::WaylandOwnedDisplay;
use super::output::OutputInfo;
use super::seat::keyboard::fire_repeat_timer;
use super::seat::serial::{register_live_display, unregister_live_display};
use super::state::{WaylandState, WindowObjectData, should_mark_dispatched};
use super::window::configure::{PendingConfigure, accept_requested_inner_size};
use super::window::{FrameCallbackState, WaylandWindow, WaylandWindowState};
use super::{logical_to_physical_rounded, make_window_id};

const SCRATCH_CAP_LIMIT: usize = 64;

#[inline]
fn restore_scratch<U>(slot: &mut Vec<U>, mut buf: Vec<U>) {
    buf.clear();
    if buf.capacity() > SCRATCH_CAP_LIMIT {
        buf.shrink_to(SCRATCH_CAP_LIMIT);
    }
    if slot.is_empty() && buf.capacity() > slot.capacity() {
        *slot = buf;
    }
}

#[cold]
#[inline(never)]
fn wayland_os_error(context: &str, err: &dyn std::fmt::Display) -> EventLoopError {
    EventLoopError::Os(OsError::new(format!("{context}: {err}")))
}

/// Treats a temporarily full Wayland socket (`WouldBlock`) as non-fatal while surfacing sticky
/// protocol (`EPROTO`) and transport errors so the event loop exits instead of spinning.
pub(super) fn check_wayland_flush(
    res: Result<(), rune_wayland::WaylandError>,
) -> Result<(), EventLoopError> {
    match res {
        Ok(()) => Ok(()),
        Err(rune_wayland::WaylandError::Io(ref e))
            if e.kind() == std::io::ErrorKind::WouldBlock =>
        {
            Ok(())
        }
        Err(err) => Err(wayland_os_error("Wayland display flush error", &err)),
    }
}

struct ProxyShared<T> {
    queue: Mutex<VecDeque<T>>,
    closed: AtomicBool,
    wake_pipe: Arc<WakePipe>,
}

pub(crate) struct WaylandProxy<T> {
    shared: Arc<ProxyShared<T>>,
}

impl<T: Send + 'static> Clone for WaylandProxy<T> {
    fn clone(&self) -> Self {
        Self { shared: Arc::clone(&self.shared) }
    }
}

impl<T: Send + 'static> ProxyBackend<T> for WaylandProxy<T> {
    fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(EventLoopClosed(event));
        }
        self.shared.queue.lock().unwrap().push_back(event);
        self.shared.wake_pipe.wake();
        Ok(())
    }
}

/// Active Wayland event-loop context passed to [`ApplicationHandler`] callbacks.
pub(crate) struct WaylandActiveLoop {
    conn: Connection,
    owned_display: WaylandOwnedDisplay,
    qh: QueueHandle<WaylandState>,
    state: Rc<RefCell<WaylandState>>,
    wake_pipe: Arc<WakePipe>,
    control_flow: Rc<Cell<ControlFlow>>,
    exiting: Rc<Cell<bool>>,
}

impl WaylandActiveLoop {
    pub(crate) fn wayland_display_ptr(&self) -> Option<NonNull<c_void>> {
        NonNull::new(self.conn.backend().display_ptr().cast())
    }

    pub(crate) fn has_server_decorations(&self) -> bool {
        self.state.borrow().decoration_manager.is_some()
    }

    pub(crate) fn wayland_connection(&self) -> Connection {
        self.conn.clone()
    }

    pub(crate) fn set_wake_on_wayland_read(&self, wake: bool) {
        self.state.borrow_mut().wake_on_wayland_read = wake;
    }

    pub(crate) fn reap_closed_wayland_windows(&self) {
        // Drop removed `WaylandWindowState`s strictly outside any `RefCell` borrow.
        let removed = self.state.borrow_mut().take_closed_windows();
        drop(removed);
    }

    pub(crate) fn read_activation_token_from_env(&self) -> Option<ActivationToken> {
        startup_notify::read_activation_token_env(true)
    }
}

impl ActiveLoopBackend for WaylandActiveLoop {
    fn create_window(&self, attrs: WindowAttributes) -> Result<UnixWindow, OsError> {
        let mut state = self.state.borrow_mut();
        let compositor = state
            .compositor
            .clone()
            .ok_or_else(|| OsError::new("Wayland compositor global wl_compositor unavailable"))?;
        let xdg_wm_base = state
            .xdg_wm_base
            .clone()
            .ok_or_else(|| OsError::new("Wayland xdg_wm_base global unavailable"))?;
        state.activate_seats(&self.qh);

        let wl_surface = compositor.create_surface(&self.qh, ());
        let window_id = make_window_id(&wl_surface);
        let xdg_surface = xdg_wm_base.get_xdg_surface(&wl_surface, &self.qh, WindowObjectData(window_id));
        let xdg_toplevel = xdg_surface.get_toplevel(&self.qh, WindowObjectData(window_id));

        let decoration = state.decoration_manager.as_ref().map(|mgr| {
            let deco = mgr.get_toplevel_decoration(&xdg_toplevel, &self.qh, WindowObjectData(window_id));
            deco.set_mode(if attrs.decorations {
                ZxdgDecoMode::ServerSide
            } else {
                ZxdgDecoMode::ClientSide
            });
            deco
        });

        let fractional_scale = state.fractional_scale_manager.as_ref().map(|mgr| {
            mgr.get_fractional_scale(&wl_surface, &self.qh, WindowObjectData(window_id))
        });
        let viewport = state.viewporter.as_ref().map(|vp| vp.get_viewport(&wl_surface, &self.qh, ()));

        let initial_size = attrs
            .inner_size
            .map(|s| s.to_logical::<u32>(1.0))
            .unwrap_or_else(|| LogicalSize::new(800, 600));
        let initial_size = LogicalSize::new(initial_size.width.max(1), initial_size.height.max(1));

        xdg_toplevel.set_title(attrs.title.clone());
        if let Some(app_id) = attrs.wayland.app_id.as_deref() {
            xdg_toplevel.set_app_id(app_id.to_owned());
        }
        if attrs.maximized {
            xdg_toplevel.set_maximized();
        }
        match attrs.fullscreen {
            Some(Fullscreen::Borderless(monitor)) => {
                let output = monitor.and_then(|m| {
                    let MonitorNativeId::Wayland(id) = *m.native_id_info() else { return None };
                    state.monitors.lock().unwrap_or_else(|e| e.into_inner())
                        .iter().find(|o| o.global_name == id).map(|o| o.wl_output.clone())
                });
                xdg_toplevel.set_fullscreen(output.as_ref());
            }
            Some(Fullscreen::Exclusive(_)) => xdg_toplevel.set_fullscreen(None),
            None => {}
        }

        let mut win_state = WaylandWindowState {
            conn: self.conn.clone(),
            qh: self.qh.clone(),
            compositor,
            #[cfg(feature = "wayland-full")]
            shm: state.shm.clone(),
            wl_surface: wl_surface.clone(),
            xdg_surface,
            xdg_toplevel,
            decoration,
            fractional_scale,
            viewport,
            #[cfg(feature = "wayland-full")]
            pointer_constraints: state.pointer_constraints.clone(),
            #[cfg(feature = "wayland-full")]
            pointer_warp: state.pointer_warp.clone(),
            xdg_activation: state.xdg_activation.clone(),
            #[cfg(feature = "wayland-full")]
            icon_manager: state.toplevel_icon_manager.clone(),
            #[cfg(feature = "wayland-full")]
            toplevel_icon: None,
            #[cfg(feature = "wayland-full")]
            color: super::color::WindowColorState::new(Arc::clone(&state.color), window_id, &wl_surface, &self.qh),
            size: initial_size,
            floating_size: initial_size,
            min_inner_size: attrs.min_inner_size.map(|s| s.to_logical::<u32>(1.0)),
            max_inner_size: attrs.max_inner_size.map(|s| s.to_logical::<u32>(1.0)),
            sent_size_constraints: None,
            scale_factor: 1.0,
            preferred_buffer_scale: None,
            has_fractional_scale: false,
            has_subcompositor: Arc::clone(&state.has_subcompositor),
            entered_outputs: Vec::new(),
            title: attrs.title,
            transparent: attrs.transparent,
            decorate: attrs.decorations,
            resizable: attrs.resizable,
            enabled_buttons: attrs.enabled_buttons,
            theme: attrs.preferred_theme,
            content_corner_radius: None,
            input_region: None,
            initial_configure_done: false,
            frame_callback_state: FrameCallbackState::None,
            next_frame_callback_id: 0,
            pending_frame_callback: None,
            pending_configure: PendingConfigure::default(),
            last_configure: None,
            configured_resize_size: (None, None),
            focused_seats: Vec::new(),
            entered_pointers: Vec::new(),
            active_touches: Default::default(),
            #[cfg(feature = "wayland-full")] active_tablet_press: None,
            cursor: attrs.cursor,
            cursor_visible: true,
            cursor_dirty: false,
            #[cfg(feature = "wayland-full")]
            cursor_grab_mode: Default::default(),
            #[cfg(feature = "wayland-full")]
            locked_pointer: None,
            #[cfg(feature = "wayland-full")]
            confined_pointer: None,
            #[cfg(feature = "wayland-full")]
            ime_allowed: false,
            #[cfg(feature = "wayland-full")]
            ime_purpose: Default::default(), #[cfg(feature = "wayland-full")] ime_private: false,
            #[cfg(feature = "wayland-full")]
            ime_cursor_area: None,
            #[cfg(feature = "wayland-full")]
            ime_config_dirty: false,
            #[cfg(feature = "wayland-full")]
            ime_reset_pending: false,
            #[cfg(feature = "wayland-full")]
            ime_cursor_dirty: false,
        };

        win_state.apply_size_constraints();
        win_state.reload_opaque_region();
        #[cfg(feature = "wayland-full")]
        if let Some(icon) = attrs.window_icon {
            win_state.set_window_icon(Some(icon));
        }
        if let (Some(act), Some(token)) = (state.xdg_activation.as_ref(), attrs.activation_token) {
            act.activate(token.into_raw(), &wl_surface);
        }
        wl_surface.commit();
        self.conn.flush().ok();

        let shared = Arc::new(Mutex::new(win_state));
        let closed = Arc::new(AtomicBool::new(false));
        let redraw_requested = Arc::new(AtomicBool::new(false));
        state.windows.insert(window_id, Arc::clone(&shared));
        state.closed_flags.insert(window_id, Arc::clone(&closed));
        state.redraw_flags.insert(window_id, Arc::clone(&redraw_requested));
        let monitors = Arc::clone(&state.monitors);
        drop(state);

        Ok(UnixWindow::Wayland(WaylandWindow::new(
            shared,
            self.conn.clone(),
            monitors,
            closed,
            redraw_requested,
            Arc::clone(&self.wake_pipe),
        )))
    }

    fn available_monitors(&self) -> Vec<MonitorHandle> {
        self.state
            .borrow()
            .monitors
            .lock()
            .unwrap()
            .iter()
            .map(OutputInfo::to_monitor_handle)
            .collect()
    }

    fn primary_monitor(&self) -> Option<MonitorHandle> {
        None
    }

    fn listen_device_events(&self, allowed: DeviceEvents) {
        #[cfg(feature = "wayland-full")]
        {
            self.state.borrow_mut().device_events = allowed;
        }
        #[cfg(not(feature = "wayland-full"))]
        let _ = allowed;
    }

    fn system_theme(&self) -> Option<Theme> {
        None
    }

    fn set_control_flow(&self, control_flow: ControlFlow) {
        self.control_flow.set(control_flow);
    }

    fn control_flow(&self) -> ControlFlow {
        self.control_flow.get()
    }

    fn exit(&self) {
        self.exiting.set(true);
    }

    fn exiting(&self) -> bool {
        self.exiting.get()
    }

    fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle::from_inner(UnixDisplayHandle::Wayland(WaylandOwnedDisplay::new(
            self.conn.clone(),
        )))
    }

    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.owned_display.display_handle()
    }
}

trait WaylandAppSink {
    fn new_events(&mut self, active: &ActiveEventLoop, cause: StartCause);
    fn resumed(&mut self, active: &ActiveEventLoop);
    fn window_event(&mut self, active: &ActiveEventLoop, window_id: WindowId, event: WindowEvent);
    #[cfg(any(feature = "wayland-full", feature = "x11"))]
    fn device_event(&mut self, active: &ActiveEventLoop, device_id: DeviceId, event: DeviceEvent);
    fn about_to_wait(&mut self, active: &ActiveEventLoop);
    fn exiting(&mut self, active: &ActiveEventLoop);
    fn has_user_events(&self) -> bool;
    fn drain_user_events(&mut self, active: &ActiveEventLoop);
    fn io_source_event(&mut self, active: &ActiveEventLoop, ev: crate::io_source::IoSourceEvent);
    fn close_proxy(&self);
}

struct TypedWaylandSink<'a, T: Send + 'static> {
    app: &'a mut dyn ApplicationHandler<T>,
    proxy_shared: &'a ProxyShared<T>,
    scratch: &'a mut Vec<T>,
}

impl<T: Send + 'static> WaylandAppSink for TypedWaylandSink<'_, T> {
    fn new_events(&mut self, active: &ActiveEventLoop, cause: StartCause) { self.app.new_events(active, cause); }
    fn resumed(&mut self, active: &ActiveEventLoop) { self.app.resumed(active); }
    fn window_event(&mut self, active: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) {
        self.app.window_event(active, window_id, event);
    }
    #[cfg(any(feature = "wayland-full", feature = "x11"))]
    fn device_event(&mut self, active: &ActiveEventLoop, device_id: DeviceId, event: DeviceEvent) {
        self.app.device_event(active, device_id, event);
    }
    fn about_to_wait(&mut self, active: &ActiveEventLoop) { self.app.about_to_wait(active); }
    fn exiting(&mut self, active: &ActiveEventLoop) { self.app.exiting(active); }
    fn has_user_events(&self) -> bool { !self.proxy_shared.queue.lock().unwrap().is_empty() }
    fn drain_user_events(&mut self, active: &ActiveEventLoop) {
        let mut user_events = core::mem::take(self.scratch);
        user_events.clear();
        user_events.extend(self.proxy_shared.queue.lock().unwrap().drain(..));
        for ev in user_events.drain(..) { self.app.user_event(active, ev); }
        restore_scratch(self.scratch, user_events);
    }
    fn io_source_event(&mut self, active: &ActiveEventLoop, ev: crate::io_source::IoSourceEvent) { self.app.io_source_event(active, ev); }
    fn close_proxy(&self) { self.proxy_shared.closed.store(true, Ordering::Release); }
}

type WaylandLoopParts = (Connection, Rc<RefCell<WaylandState>>, WaylandEventLoopCore);

struct WaylandEventLoopCore {
    event_queue: EventQueue<WaylandState>,
    io: IoPollState,
    wake_pipe: Arc<WakePipe>,
    control_flow: Rc<Cell<ControlFlow>>,
    exiting: Rc<Cell<bool>>,
    owned_display: WaylandOwnedDisplay,
    events_scratch: Vec<QueuedEvent>,
    due_timers_scratch: Vec<TimerId>,
    redraws_scratch: Vec<WindowId>,
    dirty_wins_scratch: Vec<(WindowId, Arc<Mutex<WaylandWindowState>>)>,
}

impl WaylandEventLoopCore {
    #[inline(never)]
    fn from_env() -> Result<WaylandLoopParts, EventLoopError> {
        let conn = Connection::connect_to_env()
            .map_err(|e| EventLoopError::Os(OsError::new(format!("Wayland connect failed: {e}"))))?;
        Self::from_connection(conn)
    }

    #[inline(never)]
    fn from_connection(conn: Connection) -> Result<WaylandLoopParts, EventLoopError> {
        let mut event_queue = conn.new_event_queue::<WaylandState>();
        let qh = event_queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());

        let mut state = WaylandState::new();
        // First roundtrip binds globals; second receives initial wl_output/wl_seat events.
        event_queue
            .roundtrip(&mut state)
            .map_err(|e| EventLoopError::Os(OsError::new(format!("Wayland roundtrip failed: {e}"))))?;
        event_queue
            .roundtrip(&mut state)
            .map_err(|e| EventLoopError::Os(OsError::new(format!("Wayland roundtrip failed: {e}"))))?;

        if state.compositor.is_none() || state.xdg_wm_base.is_none() {
            return Err(EventLoopError::Os(OsError::new(
                "Wayland compositor missing required wl_compositor or xdg_wm_base global",
            )));
        }

        let wake_pipe = Arc::new(WakePipe::new().map_err(|e| {
            EventLoopError::Os(OsError::new(format!("failed to create Wayland wake pipe: {e}")))
        })?);
        let owned_display = WaylandOwnedDisplay::new(conn.clone());
        let display_ptr = conn.backend().display_ptr() as usize;
        register_live_display(
            display_ptr,
            Arc::downgrade(&state.serial_tracker),
            Arc::downgrade(&state.monitors),
            Arc::downgrade(&state.outputs_generation),
        );

        let core = Self {
            event_queue,
            io: IoPollState::new(Arc::clone(&wake_pipe)),
            wake_pipe,
            control_flow: Rc::new(Cell::new(ControlFlow::Wait)),
            exiting: Rc::new(Cell::new(false)),
            owned_display,
            events_scratch: Vec::new(),
            due_timers_scratch: Vec::new(),
            redraws_scratch: Vec::new(),
            dirty_wins_scratch: Vec::new(),
        };
        Ok((conn, Rc::new(RefCell::new(state)), core))
    }

    #[inline(never)]
    fn make_active_loop(&self, conn: &Connection, state: &Rc<RefCell<WaylandState>>) -> ActiveEventLoop {
        ActiveEventLoop::from_inner(UnixActiveLoop::Wayland(WaylandActiveLoop {
            conn: conn.clone(),
            owned_display: WaylandOwnedDisplay::new(conn.clone()),
            qh: self.event_queue.handle(),
            state: Rc::clone(state),
            wake_pipe: Arc::clone(&self.wake_pipe),
            control_flow: Rc::clone(&self.control_flow),
            exiting: Rc::clone(&self.exiting),
        }))
    }

    fn sync_dirty_window_state(&mut self, state: &Rc<RefCell<WaylandState>>, qh: &QueueHandle<WaylandState>) {
        let mut dirty_wins = core::mem::take(&mut self.dirty_wins_scratch);
        state.borrow_mut().sync_dirty_window_state_into(qh, &mut dirty_wins);
        restore_scratch(&mut self.dirty_wins_scratch, dirty_wins);
    }

    #[inline(never)]
    fn poll_once(
        &mut self,
        conn: &Connection,
        state: &Rc<RefCell<WaylandState>>,
        timeout: Option<Duration>,
    ) -> Result<(), EventLoopError> {
        check_wayland_flush(conn.flush())?;
        if let Some(guard) = self.event_queue.prepare_read() {
            let display_fd = guard.connection_fd().as_raw_fd();
            let ready = self.io.poll(display_fd, self.wake_pipe.read_fd(), None, timeout)
                .map_err(|e| wayland_os_error("Wayland poll failed", &e))?;
            if ready.wake_readable { self.wake_pipe.drain(); }
            if ready.wake_readable || self.io.has_ready() { state.borrow_mut().dispatched_events = true; }
            if ready.display_readable || ready.display_error {
                let read_ok = match guard.read() {
                    Ok(_) => true,
                    Err(rune_wayland::backend::WaylandError::Io(ref e))
                        if e.kind() == std::io::ErrorKind::WouldBlock => false,
                    Err(err) => {
                        return Err(EventLoopError::Os(OsError::new(format!(
                            "Wayland display read error: {err}"
                        ))));
                    }
                };
                let mut st = state.borrow_mut();
                self.event_queue
                    .dispatch_pending(&mut *st)
                    .map_err(|err| wayland_os_error("Wayland dispatch error", &err))?;
                if should_mark_dispatched(
                    read_ok,
                    st.wake_on_wayland_read,
                    !st.events_sink.is_empty(),
                    st.has_pending_redraws(),
                ) {
                    st.dispatched_events = true;
                }
            }
        } else {
            let mut st = state.borrow_mut();
            let dispatched = self
                .event_queue
                .dispatch_pending(&mut *st)
                .map_err(|err| wayland_os_error("Wayland dispatch error", &err))?;
            if dispatched == 0
                && let Some(err) = conn.protocol_error()
            {
                return Err(wayland_os_error("Wayland protocol error", &err));
            }
            if !st.events_sink.is_empty() || st.has_pending_redraws() {
                st.dispatched_events = true;
            }
        }

        // Fire due key-repeat timers; skip sampling the monotonic clock when no timer is queued.
        if !state.borrow().timer_queue.is_empty() {
            let mut due_timers = core::mem::take(&mut self.due_timers_scratch);
            state.borrow_mut().timer_queue.pop_due_into(rune_core::time::now(), &mut due_timers);
            if !due_timers.is_empty() {
                let mut st = state.borrow_mut();
                for tid in due_timers.drain(..) {
                    if let Some(seat_id) = st.repeat_timer_seats.remove(&tid) {
                        fire_repeat_timer(&mut st, &seat_id, tid);
                    }
                }
            }
            restore_scratch(&mut self.due_timers_scratch, due_timers);
        }
        Ok(())
    }

    #[inline(never)]
    fn run_app(
        &mut self,
        conn: &Connection,
        state: &Rc<RefCell<WaylandState>>,
        app: &mut dyn WaylandAppSink,
    ) -> Result<(), EventLoopError> {
        let active = self.make_active_loop(conn, state);
        let qh = self.event_queue.handle();
        app.new_events(&active, StartCause::Init);
        app.resumed(&active);

        let mut run_result = Ok(());
        let mut first_turn = true;
        while !self.exiting.get() {
            // Reap any windows dropped during the previous turn outside any borrow.
            let removed = state.borrow_mut().take_closed_windows();
            drop(removed);
            // Sync cursor/IME changes queued by app methods.
            self.sync_dirty_window_state(state, &qh);
            if let Err(err) = check_wayland_flush(conn.flush()) {
                run_result = Err(err);
                break;
            }

            let cause = if first_turn {
                first_turn = false;
                None
            } else {
                let start = rune_core::time::now();
                let control_flow = self.control_flow.get();
                let pending_work = app.has_user_events() || {
                    let st = state.borrow();
                    !st.events_sink.is_empty() || st.has_pending_redraws()
                };
                let timer_deadline = state.borrow_mut().timer_queue.next_deadline();
                let (wait_timeout, requested_resume) = if pending_work {
                    (Some(Duration::ZERO), None)
                } else {
                    match control_flow {
                        ControlFlow::Poll => (Some(Duration::ZERO), None),
                        ControlFlow::Wait => (timer_deadline.map(|dl| dl.saturating_duration_since(start)), None),
                        ControlFlow::WaitUntil(dl) => {
                            let effective = timer_deadline.map_or(dl, |t| t.min(dl));
                            (Some(effective.saturating_duration_since(start)), Some(dl))
                        }
                    }
                };
                state.borrow_mut().dispatched_events = false;
                if let Err(err) = self.poll_once(conn, state, wait_timeout) {
                    run_result = Err(err);
                    break;
                }
                let now = rune_core::time::now();
                let dispatched = pending_work || state.borrow().dispatched_events || app.has_user_events();
                if !dispatched && matches!(control_flow, ControlFlow::Wait) { continue; }
                match control_flow {
                    ControlFlow::Poll => Some(StartCause::Poll),
                    ControlFlow::Wait => Some(StartCause::WaitCancelled { start, requested_resume: None }),
                    ControlFlow::WaitUntil(dl) if now >= dl => {
                        Some(StartCause::ResumeTimeReached { start, requested_resume: dl })
                    }
                    ControlFlow::WaitUntil(_) => Some(StartCause::WaitCancelled { start, requested_resume }),
                }
            };

            if let Some(cause) = cause { app.new_events(&active, cause); }

            // Drain protocol window/device events into scratch outside RefCell borrows.
            let mut events = core::mem::take(&mut self.events_scratch);
            events.clear();
            events.extend(state.borrow_mut().events_sink.drain());
            for ev in events.drain(..) {
                match ev {
                    QueuedEvent::Window { window_id, event } => app.window_event(&active, window_id, event),
                    #[cfg(feature = "wayland-full")]
                    QueuedEvent::WindowWithStylus { window_id, event, stylus } => crate::platform::stylus::with_stylus_telemetry(Some(stylus), || app.window_event(&active, window_id, event)),
                    #[cfg(any(feature = "wayland-full", feature = "x11"))]
                    QueuedEvent::Device { device_id, event } => app.device_event(&active, device_id, event),
                    QueuedEvent::ScaleFactorChanged { window_id, scale_factor, size_cell } => {
                        let initial = *size_cell.lock().unwrap();
                        let writer = InnerSizeWriter::new(Arc::downgrade(&size_cell));
                        app.window_event(
                            &active, window_id,
                            WindowEvent::ScaleFactorChanged { scale_factor, inner_size_writer: writer },
                        );
                        let final_phys = *size_cell.lock().unwrap();
                        let mut accepted_phys = final_phys;
                        if final_phys != initial {
                            if let Some(win) = state.borrow().windows.get(&window_id).cloned() {
                                let mut st = win.lock().unwrap();
                                let logical = final_phys.to_logical::<u32>(scale_factor);
                                let (floating_target, accepted) = accept_requested_inner_size(
                                    logical,
                                    st.initial_configure_done,
                                    st.last_configure,
                                    st.configured_resize_size,
                                    st.resizable,
                                    st.min_inner_size,
                                    st.max_inner_size,
                                );
                                if let Some(accepted) = accepted {
                                    st.floating_size = floating_target;
                                    st.size = accepted;
                                    st.apply_window_geometry();
                                    st.apply_viewport();
                                    st.reload_opaque_region();
                                }
                                accepted_phys = logical_to_physical_rounded(st.size, scale_factor);
                            }
                        }
                        app.window_event(&active, window_id, WindowEvent::Resized(accepted_phys));
                    }
                }
            }
            restore_scratch(&mut self.events_scratch, events);

            // Drain user and app I/O events outside the proxy mutex and `RefCell` borrows.
            app.drain_user_events(&active);
            self.io.drain_ready(|ev| app.io_source_event(&active, ev));

            // Emit RedrawRequested only for configured windows without an in-flight frame callback.
            let mut redraws = core::mem::take(&mut self.redraws_scratch);
            state.borrow().take_ready_redraws_into(&mut redraws);
            for wid in redraws.drain(..) { app.window_event(&active, wid, WindowEvent::RedrawRequested); }
            restore_scratch(&mut self.redraws_scratch, redraws);

            // Reap windows dropped during callbacks before `about_to_wait`.
            let removed = state.borrow_mut().take_closed_windows();
            drop(removed);
            self.sync_dirty_window_state(state, &qh);

            app.about_to_wait(&active);
            if let Err(err) = check_wayland_flush(conn.flush()) {
                if !self.exiting.get() {
                    run_result = Err(err);
                }
                break;
            }
        }

        app.close_proxy();
        self.io.close();
        app.exiting(&active);

        // Flush destruction of all dropped Wayland windows before exit roundtrip.
        let removed = state.borrow_mut().take_closed_windows();
        drop(removed);
        if run_result.is_ok() {
            self.event_queue.roundtrip(&mut *state.borrow_mut()).ok();
        }
        run_result
    }
}

/// Direct native Wayland [`PlatformEventLoop`] backed by `libc::poll` and [`WakePipe`].
pub struct WaylandEventLoop<T: Send + 'static = ()> {
    pub(super) conn: Connection,
    pub(super) state: Rc<RefCell<WaylandState>>,
    core: WaylandEventLoopCore,
    proxy_shared: Arc<ProxyShared<T>>,
    user_events_scratch: Vec<T>,
}

impl<T: Send + 'static> WaylandEventLoop<T> {
    fn from_parts((conn, state, core): WaylandLoopParts) -> Self {
        let proxy_shared = Arc::new(ProxyShared {
            queue: Mutex::new(VecDeque::new()),
            closed: AtomicBool::new(false),
            wake_pipe: Arc::clone(&core.wake_pipe),
        });
        Self { conn, state, core, proxy_shared, user_events_scratch: Vec::new() }
    }

    /// Connects to the Wayland compositor, binds globals, and performs initial roundtrips.
    pub fn new() -> Result<Self, EventLoopError> {
        WaylandEventLoopCore::from_env().map(Self::from_parts)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn from_connection(conn: Connection) -> Result<Self, EventLoopError> {
        WaylandEventLoopCore::from_connection(conn).map(Self::from_parts)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn make_active_loop(&self) -> ActiveEventLoop {
        self.core.make_active_loop(&self.conn, &self.state)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn poll_once(&mut self, timeout: Option<Duration>) -> Result<(), EventLoopError> {
        self.core.poll_once(&self.conn, &self.state, timeout)
    }
}

impl<T: Send + 'static> Drop for WaylandEventLoop<T> {
    fn drop(&mut self) {
        self.proxy_shared.closed.store(true, Ordering::Release);
        self.core.io.close();
        unregister_live_display(self.conn.backend().display_ptr() as usize);
    }
}

impl<T: Send + 'static> EventLoopBackend<T> for WaylandEventLoop<T> {
    fn create_proxy(&self) -> EventLoopProxy<T> {
        EventLoopProxy::from_inner(UnixProxy::Wayland(WaylandProxy { shared: Arc::clone(&self.proxy_shared) }))
    }
    fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle::from_inner(UnixDisplayHandle::Wayland(WaylandOwnedDisplay::new(self.conn.clone())))
    }
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.core.owned_display.display_handle()
    }
    fn listen_device_events(&self, allowed: DeviceEvents) {
        #[cfg(feature = "wayland-full")]
        { self.state.borrow_mut().device_events = allowed; }
        #[cfg(not(feature = "wayland-full"))]
        let _ = allowed;
    }
    fn set_control_flow(&self, control_flow: ControlFlow) { self.core.control_flow.set(control_flow); }
    fn io_source_registry(&self) -> Option<crate::io_source::IoSourceRegistry> { Some(self.core.io.registry()) }
    fn run_app(mut self, app: &mut dyn ApplicationHandler<T>) -> Result<(), EventLoopError> {
        let mut sink = TypedWaylandSink {
            app,
            proxy_shared: &self.proxy_shared,
            scratch: &mut self.user_events_scratch,
        };
        self.core.run_app(&self.conn, &self.state, &mut sink)
    }
}
