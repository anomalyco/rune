//! Direct `libc::poll` X11 event loop (`PlatformEventLoop`, `PlatformActiveLoop`, proxy).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use raw_window_handle::{DisplayHandle, HandleError};
use rune_core::FxHashMap;
use rune_x11::{
    Event as XrbEvent, randr, xinput,
    xproto::{self, ConfigureWindowAux, EventMask},
};

use crate::backend::{
    ActiveLoopBackend, DisplayBackend, EventLoopBackend, ProxyBackend,
};
use crate::unix::{UnixActiveLoop, UnixDisplayHandle, UnixProxy, UnixWindow};
use crate::event::{DeviceEvent, DeviceEvents, DeviceId, InnerSizeWriter, StartCause, WindowEvent};
use crate::event_loop::{
    ActiveEventLoop, ApplicationHandler, ControlFlow, EventLoopClosed, EventLoopError,
    EventLoopProxy, OsError, OwnedDisplayHandle,
};
use crate::monitor::MonitorHandle;
use crate::platform::startup_notify;
use crate::unix::QueuedEvent;
use crate::unix::io_source::IoPollState;
use crate::unix::poll_loop::WakePipe;
use crate::unix::xkb;
use crate::window::{ActivationToken, Theme, WindowAttributes, WindowId};

use super::X11OwnedDisplay;
use super::connection::XConnection;
use super::cursor::X11CursorCache;
use super::events::{X11EventProcessor, is_keymap_reload_event};
use super::input::{RawEventSync, root_xinput_event_mask, sync_root_raw_events};
use super::make_window_id;
use super::window::{X11Window, X11WindowInner};
use super::xim::{ImeRequest, XimManager};

/// Pops the next queued XCB event, coalescing immediately following consecutive keymap-reload
/// notifications so bursts (such as `XkbNewKeyboardNotify` + `XkbMapNotify` or duplicate
/// `MappingNotify`) trigger one synchronous reload strictly before the next non-reload event.
pub(super) fn pop_next_xcb_event(pending: &mut VecDeque<XrbEvent>) -> Option<XrbEvent> {
    let ev = pending.pop_front()?;
    if is_keymap_reload_event(&ev) {
        while pending.front().is_some_and(is_keymap_reload_event) {
            pending.pop_front();
        }
    }
    Some(ev)
}

const SCRATCH_CAP_LIMIT: usize = 64;
const MAP_SCRATCH_SHRINK_TARGET: usize = 16;

/// Clears `buf`, caps retained capacity at `SCRATCH_CAP_LIMIT`, and restores it into `slot` when
/// `slot` is empty and smaller so re-entrant dispatch can never overwrite a live or larger buffer.
#[inline]
pub(super) fn restore_scratch<U>(slot: &mut Vec<U>, mut buf: Vec<U>) {
    buf.clear();
    if buf.capacity() > SCRATCH_CAP_LIMIT {
        buf.shrink_to(SCRATCH_CAP_LIMIT);
    }
    if slot.is_empty() && buf.capacity() > slot.capacity() {
        *slot = buf;
    }
}

/// Clears `map`, shrinks retained capacity when above `SCRATCH_CAP_LIMIT` (targeting
/// `MAP_SCRATCH_SHRINK_TARGET` so the power-of-two table settles below the limit), and restores it
/// into `slot` when `slot` is empty and smaller.
#[inline]
fn restore_map_scratch(
    slot: &mut FxHashMap<u32, Weak<X11WindowInner>>,
    mut map: FxHashMap<u32, Weak<X11WindowInner>>,
) {
    map.clear();
    if map.capacity() > SCRATCH_CAP_LIMIT {
        map.shrink_to(MAP_SCRATCH_SHRINK_TARGET);
    }
    if slot.is_empty() && map.capacity() > slot.capacity() {
        *slot = map;
    }
}

#[inline]
fn fill_windows_snapshot(
    windows: &RefCell<FxHashMap<u32, Weak<X11WindowInner>>>,
    out: &mut FxHashMap<u32, Weak<X11WindowInner>>,
) {
    out.clear();
    let map = windows.borrow();
    out.extend(map.iter().map(|(&id, weak)| (id, Weak::clone(weak))));
}

/// Returns whether the X11 loop must snapshot `windows` and call `drain_ime_with` after
/// `process_ime_requests()` has already run (either XIM is dirty or an IME queue is non-empty).
#[inline]
pub(super) const fn should_drain_ime(
    xim_dirty: bool,
    pending_ime_len: usize,
    pending_xim_len: usize,
) -> bool {
    xim_dirty || pending_ime_len > 0 || pending_xim_len > 0
}

struct ProxyShared<T> {
    queue: Mutex<VecDeque<T>>,
    closed: AtomicBool,
    wake_pipe: Arc<WakePipe>,
}

pub(crate) struct X11Proxy<T> {
    shared: Arc<ProxyShared<T>>,
}

impl<T: Send + 'static> Clone for X11Proxy<T> {
    fn clone(&self) -> Self {
        Self { shared: Arc::clone(&self.shared) }
    }
}

impl<T: Send + 'static> ProxyBackend<T> for X11Proxy<T> {
    fn send_event(&self, event: T) -> Result<(), EventLoopClosed<T>> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(EventLoopClosed(event));
        }
        self.shared.queue.lock().unwrap().push_back(event);
        self.shared.wake_pipe.wake();
        Ok(())
    }
}

/// Active X11 event-loop context passed to [`ApplicationHandler`] callbacks.
pub(crate) struct X11ActiveLoop {
    xconn: Arc<XConnection>,
    owned_display: X11OwnedDisplay,
    cursor_cache: Arc<X11CursorCache>,
    windows: Rc<RefCell<FxHashMap<u32, Weak<X11WindowInner>>>>,
    new_window_ime_tx: Sender<u32>,
    ime_tx: Sender<ImeRequest>,
    destroyed_tx: Sender<xproto::Window>,
    wake_pipe: Arc<WakePipe>,
    control_flow: Rc<Cell<ControlFlow>>,
    device_events: Rc<Cell<DeviceEvents>>,
    raw_sync: Rc<Cell<RawEventSync>>,
    exiting: Rc<Cell<bool>>,
}

impl X11ActiveLoop {

    pub(crate) fn read_activation_token_from_env(&self) -> Option<ActivationToken> {
        startup_notify::read_activation_token_env(false)
    }
}

impl ActiveLoopBackend for X11ActiveLoop {
    fn create_window(&self, attrs: WindowAttributes) -> Result<UnixWindow, OsError> {
        let inner = X11WindowInner::create(
            Arc::clone(&self.xconn),
            Arc::clone(&self.cursor_cache),
            self.ime_tx.clone(),
            Arc::clone(&self.wake_pipe),
            attrs,
        )?;
        let xwin = inner.xwindow;
        self.windows.borrow_mut().insert(xwin, Arc::downgrade(&inner));
        self.new_window_ime_tx.send(xwin).ok();
        self.wake_pipe.wake();
        Ok(UnixWindow::X11(X11Window { inner, destroyed_tx: self.destroyed_tx.clone() }))
    }

    fn available_monitors(&self) -> Vec<MonitorHandle> {
        self.xconn.available_monitors()
    }

    fn primary_monitor(&self) -> Option<MonitorHandle> {
        self.xconn.primary_monitor()
    }

    fn listen_device_events(&self, allowed: DeviceEvents) {
        self.device_events.set(allowed);
        sync_root_raw_events(&self.xconn, &self.raw_sync, allowed, None);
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
        OwnedDisplayHandle::from_inner(UnixDisplayHandle::X11(X11OwnedDisplay::new(Arc::clone(
            &self.xconn,
        ))))
    }

    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.owned_display.display_handle()
    }
}

trait X11AppSink {
    fn new_events(&mut self, active: &ActiveEventLoop, cause: StartCause);
    fn resumed(&mut self, active: &ActiveEventLoop);
    fn window_event(&mut self, active: &ActiveEventLoop, window_id: WindowId, event: WindowEvent);
    fn device_event(&mut self, active: &ActiveEventLoop, device_id: DeviceId, event: DeviceEvent);
    fn about_to_wait(&mut self, active: &ActiveEventLoop);
    fn exiting(&mut self, active: &ActiveEventLoop);
    fn has_user_events(&self) -> bool;
    fn drain_user_events(&mut self, active: &ActiveEventLoop);
    fn io_source_event(&mut self, active: &ActiveEventLoop, ev: crate::io_source::IoSourceEvent);
    fn close_proxy(&self);
}

struct TypedX11Sink<'a, T: Send + 'static> {
    app: &'a mut dyn ApplicationHandler<T>,
    proxy_shared: &'a ProxyShared<T>,
    scratch: &'a mut Vec<T>,
}

impl<T: Send + 'static> X11AppSink for TypedX11Sink<'_, T> {
    fn new_events(&mut self, active: &ActiveEventLoop, cause: StartCause) { self.app.new_events(active, cause); }
    fn resumed(&mut self, active: &ActiveEventLoop) { self.app.resumed(active); }
    fn window_event(&mut self, active: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) {
        self.app.window_event(active, window_id, event);
    }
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
        for ev in user_events.drain(..) {
            self.app.user_event(active, ev);
        }
        restore_scratch(self.scratch, user_events);
    }
    fn io_source_event(&mut self, active: &ActiveEventLoop, ev: crate::io_source::IoSourceEvent) { self.app.io_source_event(active, ev); }
    fn close_proxy(&self) { self.proxy_shared.closed.store(true, Ordering::Release); }
}

struct X11EventLoopCore {
    xconn: Arc<XConnection>,
    cursor_cache: Arc<X11CursorCache>,
    windows: Rc<RefCell<FxHashMap<u32, Weak<X11WindowInner>>>>,
    processor: X11EventProcessor,
    pending_xcb_events: VecDeque<XrbEvent>,
    new_window_ime_tx: Sender<u32>,
    new_window_ime_rx: Receiver<u32>,
    ime_tx: Sender<ImeRequest>,
    destroyed_tx: Sender<xproto::Window>,
    destroyed_rx: Receiver<xproto::Window>,
    io: IoPollState,
    wake_pipe: Arc<WakePipe>,
    control_flow: Rc<Cell<ControlFlow>>,
    device_events: Rc<Cell<DeviceEvents>>,
    raw_sync: Rc<Cell<RawEventSync>>,
    exiting: Rc<Cell<bool>>,
    owned_display: X11OwnedDisplay,
    redraws_scratch: Vec<u32>,
    events_scratch: Vec<QueuedEvent>,
    windows_scratch: FxHashMap<u32, Weak<X11WindowInner>>,
    sync_windows_scratch: Vec<Arc<X11WindowInner>>,
}

impl X11EventLoopCore {
    #[inline(never)]
    fn new() -> Result<Self, EventLoopError> {
        let xconn = Arc::new(XConnection::connect().map_err(EventLoopError::Os)?);
        let xkb = xkb::KeyboardContext::from_x11_xkb(xconn.xcb().get_raw_xcb_connection())
            .map_err(|err| EventLoopError::Os(OsError::new(err.message())))?;
        xconn.select_xkb_events();

        // Listen for RandR & root property changes (DPI / Xft / _NET_SUPPORTED).
        let root = xconn.default_root().root;
        xconn.xcb().change_window_attributes(
            root,
            &xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        ).ok();
        if xconn.randr_version() >= (1, 2) {
            xconn.xcb().randr_select_input(
                root,
                randr::NotifyMask::SCREEN_CHANGE
                    | randr::NotifyMask::CRTC_CHANGE
                    | randr::NotifyMask::OUTPUT_CHANGE,
            ).ok();
        }
        // Subscribe to XInput2 hierarchy and device-change notifications before reading initial
        // valuators so hotplugged or reconnected pointers with new device IDs refresh even when
        // the host never calls `listen_device_events`, without enabling global raw input events.
        xconn.select_xinput_events(root, xinput::Device::ALL.into(), root_xinput_event_mask());

        let cursor_cache = Arc::new(X11CursorCache::new(&xconn));
        let xim = XimManager::new();
        let (ime_tx, ime_rx) = mpsc::channel();
        let (new_window_ime_tx, new_window_ime_rx) = mpsc::channel();
        let (destroyed_tx, destroyed_rx) = mpsc::channel();
        let wake_pipe = Arc::new(WakePipe::new().map_err(|e| {
            EventLoopError::Os(OsError::new(format!("failed to create X11 wake pipe: {e}")))
        })?);
        let processor = X11EventProcessor::new(Arc::clone(&xconn), xkb, xim, ime_rx);
        let owned_display = X11OwnedDisplay::new(Arc::clone(&xconn));
        super::ops::register_primary_xconn(&xconn);

        Ok(Self {
            xconn,
            cursor_cache,
            windows: Rc::new(RefCell::new(FxHashMap::default())),
            processor,
            pending_xcb_events: VecDeque::new(),
            new_window_ime_tx,
            new_window_ime_rx,
            ime_tx,
            destroyed_tx,
            destroyed_rx,
            io: IoPollState::new(Arc::clone(&wake_pipe)),
            wake_pipe,
            control_flow: Rc::new(Cell::new(ControlFlow::Wait)),
            device_events: Rc::new(Cell::new(DeviceEvents::default())),
            raw_sync: Rc::new(Cell::new(RawEventSync::default())),
            exiting: Rc::new(Cell::new(false)),
            owned_display,
            redraws_scratch: Vec::new(),
            events_scratch: Vec::new(),
            windows_scratch: FxHashMap::default(),
            sync_windows_scratch: Vec::new(),
        })
    }

    fn make_active_loop(&self) -> ActiveEventLoop {
        ActiveEventLoop::from_inner(UnixActiveLoop::X11(X11ActiveLoop {
            xconn: Arc::clone(&self.xconn),
            owned_display: X11OwnedDisplay::new(Arc::clone(&self.xconn)),
            cursor_cache: Arc::clone(&self.cursor_cache),
            windows: Rc::clone(&self.windows),
            new_window_ime_tx: self.new_window_ime_tx.clone(),
            ime_tx: self.ime_tx.clone(),
            destroyed_tx: self.destroyed_tx.clone(),
            wake_pipe: Arc::clone(&self.wake_pipe),
            control_flow: Rc::clone(&self.control_flow),
            device_events: Rc::clone(&self.device_events),
            raw_sync: Rc::clone(&self.raw_sync),
            exiting: Rc::clone(&self.exiting),
        }))
    }

    fn sync_window_lifecycle(&mut self) {
        while let Ok(xwin) = self.new_window_ime_rx.try_recv() {
            if let Some(xim) = self.processor.xim.as_mut() {
                xim.create_context(xwin, false);
                self.processor.xim_needs_poll = true;
            }
        }
        while let Ok(xwin) = self.destroyed_rx.try_recv() {
            self.windows.borrow_mut().remove(&xwin);
            if let Some(xim) = self.processor.xim.as_mut() {
                xim.remove_context(xwin);
                self.processor.xim_needs_poll = true;
            }
            self.processor.on_window_destroyed(xwin);
            self.processor.ime_generations.remove(&xwin);
            sync_root_raw_events(&self.xconn, &self.raw_sync, self.device_events.get(), Some(self.processor.active_window.is_some()));
        }
    }

    /// Drains any events already queued inside libxcb's client buffer so `poll()` never sleeps
    /// with unread events sitting in memory after synchronous X11 replies.
    fn poll_xcb_nonblocking(&mut self) -> Result<(), EventLoopError> {
        loop {
            match self.xconn.xcb().poll_for_event() {
                Ok(Some(ev)) => self.pending_xcb_events.push_back(ev),
                Ok(None) => return Ok(()),
                Err(err) => {
                    return Err(EventLoopError::Os(OsError::new(format!(
                        "X11 connection error: {err}"
                    ))));
                }
            }
        }
    }

    fn has_pending_work(&self, app: &dyn X11AppSink) -> bool {
        !self.pending_xcb_events.is_empty()
            || app.has_user_events()
            || self.processor.has_pending_ime_events()
            || !self.processor.events_sink.is_empty()
            || self.windows.borrow().values().any(|w| {
                w.upgrade()
                    .is_some_and(|inner| inner.redraw_requested.load(Ordering::Acquire))
            })
    }

    fn any_pending_sync_configure(&self) -> bool {
        self.windows
            .borrow()
            .values()
            .filter_map(Weak::upgrade)
            .any(|w| w.has_pending_sync_configure())
    }

    fn next_dnd_offer_timeout(&self, now: rune_core::time::Instant) -> Option<Duration> {
        self.windows
            .borrow()
            .values()
            .filter_map(Weak::upgrade)
            .filter_map(|w| w.dnd_offer_read_deadline())
            .map(|dl| dl.saturating_duration_since(now))
            .min()
    }

    fn poll_dnd_offer_timeouts(&self, now: rune_core::time::Instant) {
        for w in self.windows.borrow().values().filter_map(Weak::upgrade) {
            w.poll_dnd_offer_timeout(now);
        }
    }

    #[inline]
    fn needs_ime_drain(&self) -> bool {
        should_drain_ime(
            self.processor.xim_needs_poll,
            0,
            self.processor.pending_xim_drained.len(),
        )
    }

    fn drain_xcb_and_xim(
        &mut self,
        active: &ActiveEventLoop,
        app: &mut dyn X11AppSink,
    ) -> Result<(), EventLoopError> {
        self.sync_window_lifecycle();
        self.processor.device_events = self.device_events.get();
        let mut snap = core::mem::take(&mut self.windows_scratch);
        snap.clear();
        let mut snap_ready = false;
        self.processor.process_ime_requests();
        if self.needs_ime_drain() {
            fill_windows_snapshot(&self.windows, &mut snap);
            snap_ready = true;
            self.processor.drain_ime_with(&snap, |wid, ev| app.window_event(active, wid, ev));
        }
        if let Err(err) = self.poll_xcb_nonblocking() {
            restore_map_scratch(&mut self.windows_scratch, snap);
            return Err(err);
        }
        while let Some(ev) = pop_next_xcb_event(&mut self.pending_xcb_events) {
            if !snap_ready {
                fill_windows_snapshot(&self.windows, &mut snap);
                snap_ready = true;
            }
            self.processor.device_events = self.device_events.get();
            self.processor.process_event(ev, &snap);
            sync_root_raw_events(&self.xconn, &self.raw_sync, self.device_events.get(), Some(self.processor.active_window.is_some()));
            self.flush_event_sink(active, app);
            self.processor.process_ime_requests();
            if self.needs_ime_drain() {
                self.processor.drain_ime_with(&snap, |wid, ev| app.window_event(active, wid, ev));
            }
        }
        restore_map_scratch(&mut self.windows_scratch, snap);
        Ok(())
    }

    fn flush_event_sink(
        &mut self,
        active: &ActiveEventLoop,
        app: &mut dyn X11AppSink,
    ) {
        let mut events = core::mem::take(&mut self.events_scratch);
        events.clear();
        events.extend(self.processor.events_sink.drain());
        for ev in events.drain(..) {
            match ev {
                QueuedEvent::Window { window_id, event } => {
                    app.window_event(active, window_id, event);
                }
                #[cfg(feature = "wayland-full")]
                QueuedEvent::WindowWithStylus { window_id, event, stylus } => {
                    crate::platform::stylus::with_stylus_telemetry(Some(stylus), || {
                        app.window_event(active, window_id, event);
                    });
                }
                QueuedEvent::Device { device_id, event } => {
                    app.device_event(active, device_id, event);
                }
                QueuedEvent::ScaleFactorChanged { window_id, scale_factor, size_cell } => {
                    let initial = *size_cell.lock().unwrap();
                    let writer = InnerSizeWriter::new(Arc::downgrade(&size_cell));
                    app.window_event(
                        active,
                        window_id,
                        WindowEvent::ScaleFactorChanged {
                            scale_factor,
                            inner_size_writer: writer,
                        },
                    );
                    let final_phys = *size_cell.lock().unwrap();
                    if final_phys != initial {
                        let xwin = window_id.0 as u32;
                        if let Some(win) = self.windows.borrow().get(&xwin).and_then(Weak::upgrade) {
                            let w = final_phys.width.max(1);
                            let h = final_phys.height.max(1);
                            win.state.lock().unwrap().inner_size = final_phys;
                            self.xconn
                                .xcb()
                                .configure_window(
                                    xwin,
                                    &ConfigureWindowAux::new().width(w).height(h),
                                )
                                .ok();
                            self.xconn.xcb().flush().ok();
                        }
                    }
                    app.window_event(active, window_id, WindowEvent::Resized(final_phys));
                }
            }
            self.processor.process_ime_requests();
        }
        restore_scratch(&mut self.events_scratch, events);
    }

    fn finish_sync_turn(&mut self) {
        let mut live = core::mem::take(&mut self.sync_windows_scratch);
        live.clear();
        live.extend(self.windows.borrow().values().filter_map(Weak::upgrade));
        for win in live.drain(..) {
            win.finish_sync_turn();
        }
        restore_scratch(&mut self.sync_windows_scratch, live);
    }

    #[inline(never)]
    fn run_app(&mut self, app: &mut dyn X11AppSink) -> Result<(), EventLoopError> {
        let active = self.make_active_loop();
        app.new_events(&active, StartCause::Init);
        app.resumed(&active);

        let mut run_result = Ok(());
        let mut first_turn = true;
        while !self.exiting.get() {
            self.sync_window_lifecycle();
            self.xconn.xcb().flush().ok();

            let cause = if first_turn {
                first_turn = false;
                None
            } else {
                // Pull any already-buffered XCB events into `pending_xcb_events` before sleeping.
                if let Err(err) = self.poll_xcb_nonblocking() {
                    run_result = Err(err);
                    break;
                }
                // Drain XIM before sleeping when a lifecycle/post-`about_to_wait` XIM call ran
                // or Xlib already buffered events in userspace, avoiding an empty spin turn.
                if self.processor.xim_needs_poll
                    || self.processor.xim.as_ref().is_some_and(XimManager::has_queued_events)
                {
                    self.processor.collect_xim_queue();
                }
                let start = rune_core::time::now();
                let control_flow = self.control_flow.get();
                let sync_fallback = [
                    self.any_pending_sync_configure().then_some(Duration::from_millis(16)),
                    self.next_dnd_offer_timeout(start),
                    self.processor.next_ime_spot_timeout(start),
                ]
                .into_iter()
                .flatten()
                .min();
                let (timeout, requested_resume) = if self.has_pending_work(app) {
                    (Some(Duration::ZERO), None)
                } else {
                    match control_flow {
                        ControlFlow::Poll => (Some(Duration::ZERO), None),
                        ControlFlow::Wait => (sync_fallback, None),
                        ControlFlow::WaitUntil(dl) => {
                            let rem = dl.saturating_duration_since(start);
                            let eff = sync_fallback.map_or(rem, |fb| rem.min(fb));
                            (Some(eff), Some(dl))
                        }
                    }
                };
                let xcb_fd = self.xconn.xcb().as_raw_fd();
                let xim_fd = self.processor.xim.as_ref().map(XimManager::fd);
                match self.io.poll(xcb_fd, self.wake_pipe.read_fd(), xim_fd, timeout) {
                    Ok(ready) => {
                        if ready.wake_readable {
                            self.wake_pipe.drain();
                        }
                        if ready.extra_readable {
                            self.processor.mark_xim_dirty();
                        }
                    }
                    Err(err) => {
                        run_result = Err(EventLoopError::Os(OsError::new(format!(
                            "X11 poll failed: {err}"
                        ))));
                        break;
                    }
                }
                let now = rune_core::time::now();
                match control_flow {
                    ControlFlow::Poll => Some(StartCause::Poll),
                    ControlFlow::Wait => {
                        Some(StartCause::WaitCancelled { start, requested_resume: None })
                    }
                    ControlFlow::WaitUntil(dl) => {
                        if now >= dl {
                            Some(StartCause::ResumeTimeReached { start, requested_resume: dl })
                        } else {
                            Some(StartCause::WaitCancelled { start, requested_resume })
                        }
                    }
                }
            };

            if let Some(cause) = cause {
                app.new_events(&active, cause);
            }

            if let Err(err) = self.drain_xcb_and_xim(&active, app) {
                run_result = Err(err);
                break;
            }
            self.flush_event_sink(&active, app);

            // Deliver user and app I/O events outside the proxy mutex and `RefCell` borrows.
            app.drain_user_events(&active);
            self.io.drain_ready(|ev| app.io_source_event(&active, ev));

            // Deliver RedrawRequested for every window that needs a redraw.
            let mut redraws = core::mem::take(&mut self.redraws_scratch);
            redraws.clear();
            {
                let windows = self.windows.borrow();
                for (&xwin, w) in windows.iter() {
                    if w.upgrade()
                        .is_some_and(|inner| inner.redraw_requested.swap(false, Ordering::AcqRel))
                    {
                        redraws.push(xwin);
                    }
                }
            }
            for xwin in redraws.drain(..) {
                app.window_event(&active, make_window_id(xwin), WindowEvent::RedrawRequested);
            }
            restore_scratch(&mut self.redraws_scratch, redraws);

            // Safety-net ack for `_NET_WM_SYNC_REQUEST` + flush IME changes before `about_to_wait`.
            self.finish_sync_turn();
            self.processor.process_ime_requests();
            if self.needs_ime_drain() {
                let mut snap = core::mem::take(&mut self.windows_scratch);
                fill_windows_snapshot(&self.windows, &mut snap);
                self.processor
                    .drain_ime_with(&snap, |wid, ev| app.window_event(&active, wid, ev));
                restore_map_scratch(&mut self.windows_scratch, snap);
            }

            self.poll_dnd_offer_timeouts(rune_core::time::now());
            app.about_to_wait(&active);
            // Apply IME requests queued inside `about_to_wait` without dispatching after it.
            self.processor.process_ime_requests();
            self.xconn.xcb().flush().ok();
        }

        app.close_proxy();
        self.io.close();
        app.exiting(&active);
        run_result
    }
}

/// Direct native X11 [`PlatformEventLoop`] backed by `libxcb` + `libc::poll` + optional XIM.
pub struct X11EventLoop<T: Send + 'static = ()> {
    core: X11EventLoopCore,
    proxy_shared: Arc<ProxyShared<T>>,
    user_events_scratch: Vec<T>,
}

impl<T: Send + 'static> X11EventLoop<T> {
    /// Connects to the X11 server, verifies `libxkbcommon-x11`, and initializes optional XIM.
    pub fn new() -> Result<Self, EventLoopError> {
        let core = X11EventLoopCore::new()?;
        let proxy_shared = Arc::new(ProxyShared {
            queue: Mutex::new(VecDeque::new()),
            closed: AtomicBool::new(false),
            wake_pipe: Arc::clone(&core.wake_pipe),
        });
        Ok(Self { core, proxy_shared, user_events_scratch: Vec::new() })
    }
}

impl<T: Send + 'static> Drop for X11EventLoop<T> {
    fn drop(&mut self) {
        self.proxy_shared.closed.store(true, Ordering::Release);
        self.core.io.close();
    }
}

impl<T: Send + 'static> EventLoopBackend<T> for X11EventLoop<T> {
    fn create_proxy(&self) -> EventLoopProxy<T> {
        EventLoopProxy::from_inner(UnixProxy::X11(X11Proxy {
            shared: Arc::clone(&self.proxy_shared),
        }))
    }

    fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle::from_inner(UnixDisplayHandle::X11(X11OwnedDisplay::new(Arc::clone(
            &self.core.xconn,
        ))))
    }

    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.core.owned_display.display_handle()
    }

    fn listen_device_events(&self, allowed: DeviceEvents) {
        self.core.device_events.set(allowed);
        sync_root_raw_events(&self.core.xconn, &self.core.raw_sync, allowed, Some(self.core.processor.active_window.is_some()));
    }

    fn set_control_flow(&self, control_flow: ControlFlow) {
        self.core.control_flow.set(control_flow);
    }

    fn io_source_registry(&self) -> Option<crate::io_source::IoSourceRegistry> {
        Some(self.core.io.registry())
    }

    fn run_app(
        mut self,
        app: &mut dyn ApplicationHandler<T>,
    ) -> Result<(), EventLoopError> {
        let mut sink = TypedX11Sink {
            app,
            proxy_shared: &self.proxy_shared,
            scratch: &mut self.user_events_scratch,
        };
        self.core.run_app(&mut sink)
    }
}
