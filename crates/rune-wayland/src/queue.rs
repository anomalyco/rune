//! High-level [`Connection`], [`EventQueue`], and [`QueueHandle`] adapters.
//!
//! Wire decoding runs once in the non-generic `raw_dispatcher` and per-interface `parse_event`,
//! keeping generic instantiations over caller state `S` minimal.

#![allow(unsafe_code)]

use core::any::Any;
use core::marker::PhantomData;
use std::collections::VecDeque;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use super::backend::{Backend, ReadEventsGuard};
use super::proto::all::wl_display::WlDisplay;
use super::types::{
    ConnectError, Dispatch, DispatchError, InvalidId, ObjectData, ObjectId, ObjectInfo,
    ProtocolError, Proxy, RawMessage, WaylandError,
};

type DispatchFn<S> = fn(
    &Connection,
    RawMessage,
    &mut S,
    Arc<dyn ObjectData>,
    &QueueHandle<S>,
) -> Result<(), DispatchError>;

struct QueuedEvent<S> {
    cb: DispatchFn<S>,
    msg: RawMessage,
    odata: Arc<dyn ObjectData>,
}

pub(crate) struct QueueInner<S> {
    events: VecDeque<QueuedEvent<S>>,
    closed: bool,
    _marker: PhantomData<fn(&mut S)>,
}

impl<S> Default for QueueInner<S> {
    fn default() -> Self {
        Self {
            events: VecDeque::new(),
            closed: false,
            _marker: PhantomData,
        }
    }
}

/// Handle used to attach newly created Wayland proxies to an [`EventQueue<S>`].
///
/// Holds a `Weak` reference to the queue storage so `QueueProxyData` -> `QueueHandle` ->
/// `QueueInner` -> `QueuedEvent::odata` cannot form a strong reference cycle after the owning
/// `EventQueue` drops.
pub struct QueueHandle<S> {
    inner: Weak<Mutex<QueueInner<S>>>,
}

impl<S> core::fmt::Debug for QueueHandle<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("QueueHandle")
    }
}

impl<S> Clone for QueueHandle<S> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<S: 'static> QueueHandle<S> {
    /// Creates the `ObjectData` routing events for proxy `I` to `S::event` with user data `udata`.
    pub fn make_data<I, U>(&self, udata: U) -> Arc<dyn ObjectData>
    where
        I: Proxy + 'static,
        U: Send + Sync + 'static,
        S: Dispatch<I, U>,
    {
        Arc::new(QueueProxyData {
            handle: self.clone(),
            udata,
            _iface: PhantomData,
        })
    }

    #[inline]
    pub(crate) fn upgrade_queue(&self) -> Option<Arc<Mutex<QueueInner<S>>>> {
        self.inner.upgrade()
    }

    pub(crate) fn enqueue_into<I, U>(
        inner: &Mutex<QueueInner<S>>,
        msg: RawMessage,
        odata: Arc<dyn ObjectData>,
    ) where
        I: Proxy + 'static,
        U: Send + Sync + 'static,
        S: Dispatch<I, U>,
    {
        let mut guard = inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed {
            return;
        }
        guard.events.push_back(QueuedEvent {
            cb: dispatch_typed::<S, I, U>,
            msg,
            odata,
        });
    }

    pub(crate) fn enqueue_event<I, U>(&self, msg: RawMessage, odata: Arc<dyn ObjectData>)
    where
        I: Proxy + 'static,
        U: Send + Sync + 'static,
        S: Dispatch<I, U>,
    {
        if let Some(inner) = self.upgrade_queue() {
            Self::enqueue_into::<I, U>(&inner, msg, odata);
        }
    }
}

fn dispatch_typed<S, I, U>(
    conn: &Connection,
    msg: RawMessage,
    state: &mut S,
    odata: Arc<dyn ObjectData>,
    qh: &QueueHandle<S>,
) -> Result<(), DispatchError>
where
    I: Proxy,
    U: Send + Sync + 'static,
    S: Dispatch<I, U>,
{
    let (proxy, event) = I::parse_event(conn, msg, Some(odata.clone()))?;
    if let Some(udata) = odata.data_as_any().downcast_ref::<U>() {
        S::event(state, &proxy, event, udata, conn, qh);
    }
    Ok(())
}

struct QueueProxyData<S, I, U> {
    handle: QueueHandle<S>,
    udata: U,
    _iface: PhantomData<fn() -> I>,
}

// SAFETY: `QueueInner<S>` stores only `S`-indexed function pointers plus `Send + Sync`
// `RawMessage`/`Arc<dyn ObjectData>` payloads, and `U: Send + Sync`.
unsafe impl<S: 'static, I, U: Send + Sync> Send for QueueProxyData<S, I, U> {}
// SAFETY: Access to `QueueInner<S>` is guarded by a `Mutex`.
unsafe impl<S: 'static, I, U: Send + Sync> Sync for QueueProxyData<S, I, U> {}
// SAFETY: `QueueHandle<S>` holds a `Weak` to a mutex-guarded queue of `Send` `QueuedEvent`s.
unsafe impl<S> Send for QueueHandle<S> {}
// SAFETY: `QueueHandle<S>` synchronizes all mutations via `Mutex`.
unsafe impl<S> Sync for QueueHandle<S> {}
// SAFETY: `EventQueue<S>` owns a `Connection` and a `QueueHandle<S>`.
unsafe impl<S> Send for EventQueue<S> {}

impl<S, I, U> ObjectData for QueueProxyData<S, I, U>
where
    S: Dispatch<I, U> + 'static,
    I: Proxy + 'static,
    U: Send + Sync + 'static,
{
    fn event(self: Arc<Self>, _backend: &Backend, msg: RawMessage) -> Option<Arc<dyn ObjectData>> {
        let has_new_id = msg
            .sender_id
            .interface()
            .events
            .get(usize::from(msg.opcode))
            .is_some_and(|d| d.child_interface.is_some());
        let child = has_new_id.then(|| S::event_created_child(msg.opcode, &self.handle));
        if let Some(inner) = self.handle.upgrade_queue() {
            QueueHandle::<S>::enqueue_into::<I, U>(&inner, msg, self);
        }
        child
    }

    fn data_as_any(&self) -> &dyn Any {
        &self.udata
    }
}

/// Internal `ObjectData` for `wl_display.sync` roundtrip barriers.
#[derive(Default)]
pub(crate) struct SyncData {
    pub(crate) done: AtomicBool,
}

impl ObjectData for SyncData {
    fn event(self: Arc<Self>, _backend: &Backend, _msg: RawMessage) -> Option<Arc<dyn ObjectData>> {
        self.done.store(true, Ordering::Release);
        None
    }

    fn data_as_any(&self) -> &dyn Any {
        self
    }
}

/// Blocks on `poll(POLLIN)` and then reads + dispatches incoming events from `guard`.
pub(crate) fn blocking_read(guard: ReadEventsGuard) -> Result<usize, WaylandError> {
    let fd = guard.connection_fd().as_raw_fd();
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: `pfd` is a valid single-element `pollfd` array and `fd` is borrowed from `guard`.
        let rc = unsafe { libc::poll(&mut pfd, 1, -1) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(WaylandError::Io(err));
        }
        break;
    }
    match guard.read() {
        Ok(n) => Ok(n),
        Err(WaylandError::Io(ref err))
            if matches!(
                err.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            ) =>
        {
            Ok(0)
        }
        Err(err) => Err(err),
    }
}

impl AsFd for Connection {
    #[inline]
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.backend.poll_fd()
    }
}

impl AsRawFd for Connection {
    #[inline]
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.backend.poll_fd().as_raw_fd()
    }
}

/// Handle to an open Wayland client connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connection {
    backend: Backend,
}

impl Connection {
    /// Connects using `WAYLAND_SOCKET` or `WAYLAND_DISPLAY` + `XDG_RUNTIME_DIR` (matching
    /// `wayland-client`: never falls back to `wayland-0` when `WAYLAND_DISPLAY` is unset).
    pub fn connect_to_env() -> Result<Self, ConnectError> {
        if std::env::var_os("WAYLAND_SOCKET").is_some_and(|v| !v.is_empty()) {
            let backend = Backend::connect_default_socket()?;
            return Ok(Self { backend });
        }
        let socket_name = std::env::var_os("WAYLAND_DISPLAY")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or(ConnectError::NoCompositor)?;
        let socket_path = if socket_name.is_absolute() {
            socket_name
        } else {
            let mut dir = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .ok_or(ConnectError::NoCompositor)?;
            if !dir.is_absolute() {
                return Err(ConnectError::NoCompositor);
            }
            dir.push(socket_name);
            dir
        };
        let stream = UnixStream::connect(socket_path).map_err(|_| ConnectError::NoCompositor)?;
        Self::from_socket(stream)
    }

    /// Connects over an already-open Unix domain socket stream.
    pub fn from_socket(stream: UnixStream) -> Result<Self, ConnectError> {
        Ok(Self {
            backend: Backend::connect(stream)?,
        })
    }

    /// Wraps an existing [`Backend`].
    #[inline]
    pub fn from_backend(backend: Backend) -> Self {
        Self { backend }
    }

    /// Returns a cloned handle to the underlying [`Backend`].
    #[inline]
    pub fn backend(&self) -> Backend {
        self.backend.clone()
    }

    /// Borrows the underlying [`Backend`] without cloning its `Arc`.
    #[inline]
    pub(crate) fn backend_ref(&self) -> &Backend {
        &self.backend
    }

    /// Returns the `WlDisplay` singleton proxy (`id = 1`).
    pub fn display(&self) -> WlDisplay {
        let id = self.backend.display_id();
        WlDisplay::from_id(self, id).expect("wl_display id is always valid")
    }

    /// Creates a new [`EventQueue<S>`] sharing this connection's private C event queue.
    pub fn new_event_queue<S>(&self) -> EventQueue<S> {
        let inner = Arc::new(Mutex::new(QueueInner::default()));
        let handle = QueueHandle {
            inner: Arc::downgrade(&inner),
        };
        EventQueue {
            conn: self.clone(),
            inner,
            handle,
        }
    }

    /// Flushes queued outgoing requests to the compositor.
    #[inline]
    pub fn flush(&self) -> Result<(), WaylandError> {
        self.backend.flush()
    }

    /// Prepares a synchronized read on this connection's C event queue.
    #[must_use]
    #[inline]
    pub fn prepare_read(&self) -> Option<ReadEventsGuard> {
        self.backend.prepare_read()
    }

    /// Performs a synchronous `wl_display.sync` roundtrip without dispatching Rust `EventQueue`s.
    pub fn roundtrip(&self) -> Result<usize, WaylandError> {
        let done = Arc::new(SyncData::default());
        let display_id = self.backend.display_id();
        self.backend
            .send_request(
                &display_id,
                0,
                &[super::types::SendArg::NewId],
                Some(done.clone()),
                None,
            )
            .map_err(|_| WaylandError::Io(std::io::Error::from_raw_os_error(libc::EPIPE)))?;
        let mut dispatched = 0usize;
        while !done.done.load(Ordering::Acquire) {
            self.backend.flush()?;
            if let Some(guard) = self.backend.prepare_read() {
                dispatched += blocking_read(guard)?;
            } else {
                dispatched += self.backend.dispatch_inner_queue()?;
            }
        }
        Ok(dispatched)
    }

    /// Queries metadata for a live `ObjectId`.
    #[inline]
    pub fn object_info(&self, id: ObjectId) -> Result<ObjectInfo, InvalidId> {
        self.backend.info(id)
    }

    /// Returns the recorded protocol error, if the connection failed with `EPROTO`.
    pub fn protocol_error(&self) -> Option<ProtocolError> {
        match self.backend.last_error()? {
            WaylandError::Protocol(err) => Some(err),
            WaylandError::Io(_) => None,
        }
    }
}

/// Typed event queue dispatching Wayland events to state `S`.
pub struct EventQueue<S> {
    conn: Connection,
    inner: Arc<Mutex<QueueInner<S>>>,
    handle: QueueHandle<S>,
}

impl<S> Drop for EventQueue<S> {
    fn drop(&mut self) {
        let drained = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.closed = true;
            core::mem::take(&mut guard.events)
        };
        drop(drained);
    }
}

impl<S> core::fmt::Debug for EventQueue<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("EventQueue")
    }
}

impl<S> EventQueue<S> {
    /// Returns a cloned [`QueueHandle<S>`].
    #[inline]
    pub fn handle(&self) -> QueueHandle<S> {
        self.handle.clone()
    }

    /// Flushes the underlying connection.
    #[inline]
    pub fn flush(&self) -> Result<(), WaylandError> {
        self.conn.flush()
    }

    /// Prepares a synchronized read if no events are already queued in Rust or C.
    #[must_use]
    pub fn prepare_read(&self) -> Option<ReadEventsGuard> {
        let empty = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .events
            .is_empty();
        if !empty {
            return None;
        }
        self.conn.prepare_read()
    }

    /// Drains the shared C event queue and dispatches all events queued for this `EventQueue`,
    /// returning `(moved, result)` where `moved` is the exact number of events newly moved from the
    /// shared C queue into Rust `EventQueue`s across all peers on this backend (even if a callback
    /// later returns `Err(DispatchError::BadMessage { .. })` or a backend error follows) and the
    /// `Ok` count is the number of events invoked on this queue.
    ///
    /// Already-queued events are still drained before propagating any backend error or caught
    /// dispatcher panic returned by `dispatch_inner_queue`.
    pub fn dispatch_pending_with_moved(
        &mut self,
        state: &mut S,
    ) -> (usize, Result<usize, DispatchError>) {
        let (moved, inner_err) = match self.conn.backend.dispatch_inner_queue() {
            Ok(n) => (n, None),
            Err(err) => (0, Some(err)),
        };
        let mut dispatched = 0usize;
        loop {
            let next = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .events
                .pop_front();
            let Some(ev) = next else {
                break;
            };
            if let Err(err) = (ev.cb)(&self.conn, ev.msg, state, ev.odata, &self.handle) {
                return (moved, Err(err));
            }
            dispatched += 1;
        }
        let res = match inner_err {
            Some(err) => Err(DispatchError::Backend(err)),
            None => Ok(dispatched),
        };
        (moved, res)
    }

    /// Drains the shared C event queue and dispatches all events queued for this `EventQueue`.
    ///
    /// Already-queued events are still drained before propagating any backend error or caught
    /// dispatcher panic returned by `dispatch_inner_queue`.
    pub fn dispatch_pending(&mut self, state: &mut S) -> Result<usize, DispatchError> {
        let (moved, res) = self.dispatch_pending_with_moved(state);
        Ok(moved + res?)
    }

    /// Dispatches pending events, or flushes and blocks until the socket becomes readable.
    pub fn blocking_dispatch(&mut self, state: &mut S) -> Result<usize, DispatchError> {
        let dispatched = self.dispatch_pending(state)?;
        if dispatched > 0 {
            return Ok(dispatched);
        }
        self.conn.flush()?;
        if let Some(guard) = self.conn.prepare_read() {
            blocking_read(guard)?;
        }
        self.dispatch_pending(state)
    }

    /// Sends `wl_display.sync` and dispatches until the server responds.
    pub fn roundtrip(&mut self, state: &mut S) -> Result<usize, DispatchError> {
        let done = Arc::new(SyncData::default());
        let display_id = self.conn.backend.display_id();
        self.conn
            .backend
            .send_request(
                &display_id,
                0,
                &[super::types::SendArg::NewId],
                Some(done.clone()),
                None,
            )
            .map_err(|_| {
                WaylandError::Io(std::io::Error::from_raw_os_error(libc::EPIPE))
            })?;
        let mut dispatched = 0usize;
        while !done.done.load(Ordering::Acquire) {
            dispatched += self.blocking_dispatch(state)?;
        }
        Ok(dispatched)
    }
}