//! Non-generic `libwayland-client.so.0` backend managing a display handle and private event queue.

#![allow(unsafe_code)]

use core::ffi::CStr;
use core::ptr;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, IntoRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use super::dispatch::{raw_dispatcher, register_live_proxy, unregister_live_proxy, with_active_backend};
use super::marshal::{MAX_SEND_ARGS, MAX_SEND_ARRAYS, pack_and_validate_args};
use super::ffi::{
    RUNE_MANAGED, WaylandLib, WlArgument, WlArray, WlDisplay, WlEventQueue, WlProxy,
};
use super::fx::FxHashSet;
use super::proto::all::wl_display::WL_DISPLAY_DESC;
use super::types::{
    ANONYMOUS_INTERFACE, ArgType, ConnectError, DumbObjectData, Interface, MessageDesc, SendArg,
};

pub use super::types::{InvalidId, ObjectData, ObjectId, ObjectInfo, ProtocolError, WaylandError};

pub mod client {
    pub use super::super::types::{InvalidId, ObjectData, ObjectId, ObjectInfo, WaylandError};
    pub use super::{Backend, ReadEventsGuard, WeakBackend};
}

pub mod protocol {
    pub use super::super::types::ProtocolError;
}

/// Heap-allocated user data stored in `wl_proxy_set_user_data` for every proxy owned by a
/// [`Backend`]. Freed exactly once when destroyed or when the owning [`BackendInner`] drops.
pub(crate) struct ProxyUserData {
    pub(crate) alive: Arc<AtomicBool>,
    pub(crate) data: Arc<dyn ObjectData>,
    pub(crate) interface: &'static Interface,
    pub(crate) version: u32,
}

impl Clone for ProxyUserData {
    fn clone(&self) -> Self {
        Self {
            alive: self.alive.clone(),
            data: self.data.clone(),
            interface: self.interface,
            version: self.version,
        }
    }
}

struct ConnectionState {
    last_error: Option<WaylandError>,
    known_proxies: FxHashSet<*mut WlProxy>,
}

// SAFETY: Access to `ConnectionState` is serialized by `BackendInner::state`, and `known_proxies`
// pointers are never dereferenced outside that lock or `BackendInner::drop`.
unsafe impl Send for ConnectionState {}

impl ConnectionState {
    #[inline]
    fn no_last_error(&self) -> Result<(), WaylandError> {
        if let Some(err) = &self.last_error {
            Err(err.clone())
        } else {
            Ok(())
        }
    }

    fn store_and_return_error(
        &mut self,
        lib: &WaylandLib,
        display: *mut WlDisplay,
        err: std::io::Error,
    ) -> WaylandError {
        let wrapped = if err.raw_os_error() == Some(libc::EPROTO) {
            let mut object_id = 0u32;
            let mut iface_ptr = ptr::null();
            // SAFETY: `display` is immutable and live while the owning `BackendInner` is alive.
            let code = unsafe {
                (lib.wl_display_get_protocol_error)(display, &mut iface_ptr, &mut object_id)
            };
            let object_interface = if iface_ptr.is_null() {
                String::new()
            } else {
                // SAFETY: `libwayland` populates `iface_ptr` with a static `wl_interface`.
                let name = unsafe { (*iface_ptr).name };
                if name.is_null() {
                    String::new()
                } else {
                    // SAFETY: `name` is a static NUL-terminated C string.
                    unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned()
                }
            };
            WaylandError::Protocol(ProtocolError {
                code,
                object_id,
                object_interface,
                message: String::new(),
            })
        } else {
            WaylandError::Io(err)
        };
        self.last_error = Some(wrapped.clone());
        wrapped
    }

    #[inline]
    fn store_if_not_wouldblock(
        &mut self,
        lib: &WaylandLib,
        display: *mut WlDisplay,
        err: std::io::Error,
    ) -> WaylandError {
        if err.kind() == std::io::ErrorKind::WouldBlock {
            WaylandError::Io(err)
        } else {
            self.store_and_return_error(lib, display, err)
        }
    }
}

struct BackendInner {
    lib: Arc<WaylandLib>,
    /// Immutable non-null `wl_display*` kept live until `BackendInner::drop`.
    display: *mut WlDisplay,
    /// Immutable non-null private `wl_event_queue*` kept live until `BackendInner::drop`.
    evq: *mut WlEventQueue,
    display_id: ObjectId,
    owns_display: bool,
    state: Mutex<ConnectionState>,
    dispatch_lock: Mutex<()>,
}

// SAFETY: `display` and `evq` are immutable non-null handles destroyed only in `BackendInner::drop`
// once exclusive ownership is reached; all remaining fields are `Send`.
unsafe impl Send for BackendInner {}
// SAFETY: `display` and `evq` are immutable and remain valid for the entire lifetime of
// `BackendInner` (foreign displays outlive `Backend` by `from_foreign_display`'s contract);
// unlocked callers only call thread-safe `libwayland-client` entry points (`wl_display_get_fd`,
// `wl_display_prepare_read_queue`, `wl_display_read_events`, `wl_display_cancel_read`), dispatch is
// serialized by `dispatch_lock`, and mutable connection state is serialized by `state`.
unsafe impl Sync for BackendInner {}

impl Drop for BackendInner {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for proxy in state.known_proxies.drain() {
            // SAFETY: `proxy` was inserted by this backend and has not yet been destroyed;
            // `Drop` holds exclusive ownership of `BackendInner`.
            let udata_ptr = unsafe { (self.lib.wl_proxy_get_user_data)(proxy) };
            if !udata_ptr.is_null() {
                // SAFETY: Clearing `user_data` before reclaiming the `Box` prevents double-free.
                let udata = unsafe {
                    (self.lib.wl_proxy_set_user_data)(proxy, ptr::null_mut());
                    Box::from_raw(udata_ptr.cast::<ProxyUserData>())
                };
                udata.alive.store(false, Ordering::Release);
                unregister_live_proxy(proxy, Some(&udata.alive));
            } else {
                unregister_live_proxy(proxy, None);
            }
            // SAFETY: `proxy` is owned by this backend and has not been destroyed yet.
            unsafe {
                (self.lib.wl_proxy_destroy)(proxy);
            }
        }
        // SAFETY: `self.evq` was created by `wl_display_create_queue` for this `BackendInner` and
        // every owned proxy has been destroyed above.
        unsafe {
            (self.lib.wl_event_queue_destroy)(self.evq);
        }
        if self.owns_display {
            if let Some(alive) = &self.display_id.alive {
                alive.store(false, Ordering::Release);
            }
            // SAFETY: `self.display` is owned by this `BackendInner` and no `Backend` or
            // `ReadEventsGuard` remains alive.
            unsafe {
                (self.lib.wl_display_disconnect)(self.display);
            }
        }
    }
}

/// Thread-safe handle to a `libwayland-client` display and its private event queue.
#[derive(Clone)]
pub struct Backend {
    inner: Arc<BackendInner>,
}

impl PartialEq for Backend {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for Backend {}

impl core::fmt::Debug for Backend {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Backend")
            .field("display", &self.display_ptr())
            .finish()
    }
}

/// Weak counterpart to [`Backend`].
#[derive(Clone, Debug)]
pub struct WeakBackend {
    inner: Weak<BackendInner>,
}

impl WeakBackend {
    /// Upgrades to a strong [`Backend`] if the connection is still alive.
    #[inline]
    pub fn upgrade(&self) -> Option<Backend> {
        self.inner.upgrade().map(|inner| Backend { inner })
    }
}

/// Guard holding a prepared `wl_display_prepare_read_queue` token.
pub struct ReadEventsGuard {
    backend: Backend,
    done: bool,
}

impl ReadEventsGuard {
    fn try_new(backend: &Backend) -> Option<Self> {
        let inner = &backend.inner;
        // SAFETY: `display` and `evq` are immutable and kept live by `backend.inner`;
        // `wl_display_prepare_read_queue` is thread-safe in `libwayland-client`.
        let ret = unsafe { (inner.lib.wl_display_prepare_read_queue)(inner.display, inner.evq) };
        if ret < 0 {
            None
        } else {
            Some(Self {
                backend: backend.clone(),
                done: false,
            })
        }
    }

    /// Borrows the underlying Wayland socket file descriptor for polling.
    #[inline]
    pub fn connection_fd(&self) -> BorrowedFd<'_> {
        self.backend.poll_fd()
    }

    /// Reads incoming bytes from the socket and moves pending C events into their Rust queues.
    pub fn read(mut self) -> Result<usize, WaylandError> {
        self.done = true;
        let inner = &self.backend.inner;
        // SAFETY: `self` owns a prepared read token on `inner.display`.
        let ret = unsafe { (inner.lib.wl_display_read_events)(inner.display) };
        if ret < 0 {
            let err = std::io::Error::last_os_error();
            return Err(self.backend.lock_state().store_if_not_wouldblock(
                &inner.lib,
                inner.display,
                err,
            ));
        }
        self.backend.dispatch_inner_queue()
    }

    #[cfg(test)]
    pub(crate) fn read_without_dispatch(mut self) -> Result<(), WaylandError> {
        self.done = true;
        let inner = &self.backend.inner;
        // SAFETY: `self` owns a prepared read token on `inner.display`.
        let ret = unsafe { (inner.lib.wl_display_read_events)(inner.display) };
        if ret < 0 {
            let err = std::io::Error::last_os_error();
            Err(self.backend.lock_state().store_if_not_wouldblock(
                &inner.lib,
                inner.display,
                err,
            ))
        } else {
            Ok(())
        }
    }
}

impl AsFd for ReadEventsGuard {
    #[inline]
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.connection_fd()
    }
}

impl AsRawFd for ReadEventsGuard {
    #[inline]
    fn as_raw_fd(&self) -> RawFd {
        self.connection_fd().as_raw_fd()
    }
}

impl AsFd for Backend {
    #[inline]
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.poll_fd()
    }
}

impl Drop for ReadEventsGuard {
    fn drop(&mut self) {
        if !self.done {
            let inner = &self.backend.inner;
            // SAFETY: `self` owns an unconsumed prepared read token on `inner.display`.
            unsafe {
                (inner.lib.wl_display_cancel_read)(inner.display);
            }
        }
    }
}

impl Backend {
    fn lock_state(&self) -> MutexGuard<'_, ConnectionState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[inline]
    pub(crate) fn lib(&self) -> &WaylandLib {
        &self.inner.lib
    }

    fn with_proxy_user_data<R>(
        &self,
        proxy: *mut WlProxy,
        f: impl FnOnce(&ProxyUserData) -> R,
    ) -> Option<R> {
        let guard = self.lock_state();
        if !guard.known_proxies.contains(&proxy) {
            return None;
        }
        // SAFETY: `proxy` is owned by this backend and serialized by `guard`.
        let raw = unsafe { (self.inner.lib.wl_proxy_get_user_data)(proxy) };
        if raw.is_null() {
            None
        } else {
            // SAFETY: `raw` points to a live `ProxyUserData` managed by this backend.
            Some(f(unsafe { &*raw.cast::<ProxyUserData>() }))
        }
    }

    pub(crate) fn clone_proxy_user_data(&self, proxy: *mut WlProxy) -> Option<ProxyUserData> {
        self.with_proxy_user_data(proxy, ProxyUserData::clone)
    }

    pub(crate) fn clone_proxy_meta(
        &self,
        proxy: *mut WlProxy,
    ) -> Option<(Arc<AtomicBool>, &'static Interface, u32)> {
        self.with_proxy_user_data(proxy, |u| (u.alive.clone(), u.interface, u.version))
    }

    pub(crate) fn register_known_proxy(&self, proxy: *mut WlProxy) {
        self.lock_state().known_proxies.insert(proxy);
    }

    /// # Safety
    /// `child_udata` must be the `ProxyUserData` pointer originally attached to `child_ptr` with
    /// liveness flag `child_alive`.
    pub(crate) unsafe fn install_child_data(
        &self,
        child_ptr: *mut WlProxy,
        child_udata: *mut ProxyUserData,
        child_alive: &AtomicBool,
        data: Arc<dyn ObjectData>,
    ) {
        let guard = self.lock_state();
        if !child_alive.load(Ordering::Acquire) || !guard.known_proxies.contains(&child_ptr) {
            return;
        }
        // SAFETY: `child_ptr` is in `known_proxies` and serialized by `guard`.
        let current = unsafe { (self.inner.lib.wl_proxy_get_user_data)(child_ptr) };
        if current == child_udata.cast() {
            // SAFETY: `child_alive` is still true and `child_ptr` still owns `child_udata` under
            // `guard`, so `child_udata` has not been freed or replaced by a reused proxy address.
            unsafe {
                (*child_udata).data = data;
            }
        }
    }

    pub(crate) fn destroy_if_known(&self, proxy: *mut WlProxy, id: &ObjectId) {
        let guard = self.lock_state();
        if id.alive.as_ref().is_some_and(|a| a.load(Ordering::Acquire))
            && guard.known_proxies.contains(&proxy)
        {
            self.destroy_object_inner(guard, id, true);
        }
    }

    /// Connects to a Wayland display over an existing `UnixStream`.
    pub fn connect(stream: UnixStream) -> Result<Self, ConnectError> {
        let lib = WaylandLib::get().ok_or(ConnectError::NoWaylandLib)?;
        let fd = stream.into_raw_fd();
        // SAFETY: Ownership of `fd` transfers to `wl_display_connect_to_fd`.
        let display = unsafe { (lib.wl_display_connect_to_fd)(fd) };
        if display.is_null() {
            return Err(ConnectError::NoCompositor);
        }
        Self::from_display(lib, display, true).ok_or(ConnectError::NoCompositor)
    }

    /// Connects using `wl_display_connect(NULL)` when `WAYLAND_SOCKET` is set.
    pub(crate) fn connect_default_socket() -> Result<Self, ConnectError> {
        let lib = WaylandLib::get().ok_or(ConnectError::NoWaylandLib)?;
        // SAFETY: `wl_display_connect(NULL)` consumes and unsets `WAYLAND_SOCKET`.
        let display = unsafe { (lib.wl_display_connect)(ptr::null()) };
        if display.is_null() {
            return Err(ConnectError::InvalidFd);
        }
        Self::from_display(lib, display, true).ok_or(ConnectError::NoCompositor)
    }

    /// Wraps a foreign `wl_display*` without taking ownership (never calls `wl_display_disconnect`).
    ///
    /// # Safety
    /// `display` must be a valid, non-null `wl_display*` that outlives this `Backend` and every
    /// object or guard derived from it (unless leaked before the host closes the display).
    pub unsafe fn from_foreign_display(display: *mut WlDisplay) -> Self {
        let lib = WaylandLib::get().expect("libwayland-client.so.0 is not available");
        Self::from_display(lib, display, false).expect("wl_display_create_queue failed")
    }

    fn from_display(
        lib: Arc<WaylandLib>,
        display: *mut WlDisplay,
        owns_display: bool,
    ) -> Option<Self> {
        if display.is_null() {
            return None;
        }
        // SAFETY: `display` is a valid, live `wl_display*`.
        let evq = unsafe { (lib.wl_display_create_queue)(display) };
        if evq.is_null() {
            if owns_display {
                // SAFETY: `display` was created by us and we are aborting construction.
                unsafe {
                    (lib.wl_display_disconnect)(display);
                }
            }
            return None;
        }
        let display_alive = owns_display.then(|| Arc::new(AtomicBool::new(true)));
        let inner = Arc::new(BackendInner {
            lib,
            display,
            evq,
            display_id: ObjectId {
                id: 1,
                ptr: display.cast(),
                version: 1,
                alive: display_alive,
                interface: &WL_DISPLAY_DESC,
            },
            owns_display,
            state: Mutex::new(ConnectionState {
                last_error: None,
                known_proxies: FxHashSet::default(),
            }),
            dispatch_lock: Mutex::new(()),
        });
        Some(Self { inner })
    }

    /// Downgrades to a [`WeakBackend`].
    #[inline]
    pub fn downgrade(&self) -> WeakBackend {
        WeakBackend {
            inner: Arc::downgrade(&self.inner),
        }
    }

    /// Returns the genuine underlying `wl_display*`.
    #[inline]
    pub fn display_ptr(&self) -> *mut WlDisplay {
        self.inner.display
    }

    /// Returns the `ObjectId` for `wl_display` (`id = 1`).
    #[inline]
    pub fn display_id(&self) -> ObjectId {
        self.inner.display_id.clone()
    }

    /// Returns the last recorded fatal error without invoking `libwayland-client`.
    #[inline]
    pub fn last_error(&self) -> Option<WaylandError> {
        self.lock_state().last_error.clone()
    }

    /// Borrows the display socket FD.
    #[inline]
    pub fn poll_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: `self.inner.display` is immutable and stays alive for at least `&self`;
        // `wl_display_get_fd` is thread-safe in `libwayland-client`.
        unsafe { BorrowedFd::borrow_raw((self.inner.lib.wl_display_get_fd)(self.inner.display)) }
    }

    /// Flushes queued outgoing requests to the Wayland socket.
    pub fn flush(&self) -> Result<(), WaylandError> {
        let mut guard = self.lock_state();
        guard.no_last_error()?;
        // SAFETY: `self.inner.display` is live and `guard` serializes flush/error state.
        let ret = unsafe { (self.inner.lib.wl_display_flush)(self.inner.display) };
        if ret < 0 {
            Err(guard.store_if_not_wouldblock(
                &self.inner.lib,
                self.inner.display,
                std::io::Error::last_os_error(),
            ))
        } else {
            Ok(())
        }
    }

    /// Attempts to prepare a synchronized read on this backend's private C event queue.
    #[must_use]
    pub fn prepare_read(&self) -> Option<ReadEventsGuard> {
        ReadEventsGuard::try_new(self)
    }

    /// Drains pending events from the private C event queue into their Rust `ObjectData` sinks.
    pub fn dispatch_inner_queue(&self) -> Result<usize, WaylandError> {
        let _dispatch_guard = self
            .inner
            .dispatch_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let display = self.inner.display;
        let evq = self.inner.evq;
        let (ret, panicked) = with_active_backend(self, || {
            // SAFETY: `display` and `evq` are immutable and live; `ACTIVE_BACKEND` stays bound for the call.
            unsafe { (self.inner.lib.wl_display_dispatch_queue_pending)(display, evq) }
        });
        if panicked {
            let err = std::io::Error::other("wayland event dispatcher panicked");
            return Err(self
                .lock_state()
                .store_and_return_error(&self.inner.lib, display, err));
        }
        if ret < 0 {
            let os_err = std::io::Error::last_os_error();
            let err = if os_err.raw_os_error() == Some(0) {
                // SAFETY: `display` is live; query libwayland's sticky error if errno was cleared.
                let code = unsafe { (self.inner.lib.wl_display_get_error)(display) };
                if code != 0 {
                    std::io::Error::from_raw_os_error(code)
                } else {
                    std::io::Error::other("wayland dispatch failed")
                }
            } else {
                os_err
            };
            Err(self
                .lock_state()
                .store_if_not_wouldblock(&self.inner.lib, display, err))
        } else {
            Ok(ret as usize)
        }
    }

    /// Queries metadata for a live `ObjectId`.
    pub fn info(&self, id: ObjectId) -> Result<ObjectInfo, InvalidId> {
        if !id.is_alive() {
            return Err(InvalidId);
        }
        Ok(ObjectInfo {
            id: id.id,
            interface: id.interface,
            version: id.version,
        })
    }

    /// Fetches the `ObjectData` attached to a proxy owned by this backend.
    pub fn get_data(&self, id: &ObjectId) -> Result<Arc<dyn ObjectData>, InvalidId> {
        if !id.alive.as_ref().is_some_and(|a| a.load(Ordering::Acquire)) {
            return Err(InvalidId);
        }
        if id.id == 1 {
            return Ok(Arc::new(DumbObjectData));
        }
        self.with_proxy_user_data(id.ptr, |u| u.data.clone())
            .ok_or(InvalidId)
    }

    /// Destroys a client-side proxy owned by this backend without sending a wire request.
    pub fn destroy_object(&self, id: &ObjectId) -> Result<(), InvalidId> {
        let guard = self.lock_state();
        if !id.alive.as_ref().is_some_and(|a| a.load(Ordering::Acquire)) {
            return Err(InvalidId);
        }
        if !guard.known_proxies.contains(&id.ptr) {
            return Err(InvalidId);
        }
        self.destroy_object_inner(guard, id, true);
        Ok(())
    }

    fn detach_object(
        &self,
        guard: &mut ConnectionState,
        id: &ObjectId,
    ) -> Option<Box<ProxyUserData>> {
        if !guard.known_proxies.remove(&id.ptr) {
            if let Some(alive) = &id.alive {
                alive.store(false, Ordering::Release);
            }
            return None;
        }
        // SAFETY: `id.ptr` was in `known_proxies` and is serialized by `guard`.
        let udata_ptr = unsafe { (self.inner.lib.wl_proxy_get_user_data)(id.ptr) };
        // SAFETY: Clear `user_data` so subsequent lookups observe null.
        unsafe {
            (self.inner.lib.wl_proxy_set_user_data)(id.ptr, ptr::null_mut());
        }
        if let Some(alive) = &id.alive {
            alive.store(false, Ordering::Release);
        }
        if udata_ptr.is_null() {
            unregister_live_proxy(id.ptr, id.alive.as_ref());
            None
        } else {
            // SAFETY: `udata_ptr` came from `Box::into_raw` and has just been unlinked.
            let udata = unsafe { Box::from_raw(udata_ptr.cast::<ProxyUserData>()) };
            udata.alive.store(false, Ordering::Release);
            unregister_live_proxy(id.ptr, Some(&udata.alive));
            Some(udata)
        }
    }

    fn destroy_object_inner(
        &self,
        mut guard: MutexGuard<'_, ConnectionState>,
        id: &ObjectId,
        call_c_destroy: bool,
    ) {
        let udata = self.detach_object(&mut guard, id);
        if call_c_destroy {
            // SAFETY: `id.ptr` was just detached under `guard` and has not been destroyed.
            unsafe {
                (self.inner.lib.wl_proxy_destroy)(id.ptr);
            }
        }
        drop(guard);
        if let Some(udata) = udata {
            udata.data.destroyed(id.clone());
        }
    }

    fn manage_object_internal(
        &self,
        interface: &'static Interface,
        proxy: *mut WlProxy,
        version: u32,
        data: Arc<dyn ObjectData>,
        guard: &mut ConnectionState,
    ) -> ObjectId {
        let alive = Arc::new(AtomicBool::new(true));
        // SAFETY: `proxy` was just constructed by `libwayland-client`.
        let wire_id = unsafe { (self.inner.lib.wl_proxy_get_id)(proxy) };
        register_live_proxy(proxy, &alive, interface, version);
        let object_id = ObjectId {
            id: wire_id,
            ptr: proxy,
            version,
            alive: Some(alive.clone()),
            interface,
        };
        guard.known_proxies.insert(proxy);
        let udata = Box::into_raw(Box::new(ProxyUserData {
            alive,
            data,
            interface,
            version,
        }));
        // SAFETY: `proxy` is newly created; `udata` is reclaimed on destroy or `Drop`.
        unsafe {
            (self.inner.lib.wl_proxy_add_dispatcher)(
                proxy,
                raw_dispatcher,
                (&raw const RUNE_MANAGED).cast(),
                udata.cast(),
            );
        }
        object_id
    }

    /// Marshals a request (and optional constructor/destructor) on `sender`.
    pub(crate) fn send_request(
        &self,
        sender: &ObjectId,
        opcode: u16,
        args: &[SendArg<'_>],
        data: Option<Arc<dyn ObjectData>>,
        child_spec: Option<(&'static Interface, u32)>,
    ) -> Result<ObjectId, InvalidId> {
        let mut guard = self.lock_state();
        if !sender.is_alive() {
            return Err(InvalidId);
        }
        let desc: &'static MessageDesc =
            sender.interface.requests.get(opcode as usize).ok_or(InvalidId)?;
        let parent_version = if sender.id == 1 { 1 } else { sender.version };

        let resolved_child = if desc.signature.contains(&ArgType::NewId) {
            if let Some(spec) = child_spec {
                Some(spec)
            } else {
                Some((desc.child_interface.ok_or(InvalidId)?, parent_version))
            }
        } else {
            None
        };

        let mut c_args = [WlArgument { u: 0 }; MAX_SEND_ARGS];
        let mut c_arrays = [WlArray {
            size: 0,
            alloc: 0,
            data: ptr::null_mut(),
        }; MAX_SEND_ARRAYS];
        pack_and_validate_args(desc, args, &mut c_args, &mut c_arrays)?;

        let is_owned_sender = guard.known_proxies.contains(&sender.ptr);
        if let Some((child_iface, child_version)) = resolved_child {
            let child_data = data.expect("constructor request requires ObjectData");
            // SAFETY: `sender.ptr` and `self.inner.evq` are live; `c_args` and `c_arrays` outlive the call.
            let child_ptr = unsafe {
                self.inner.lib.marshal_constructor(
                    sender.ptr,
                    self.inner.evq,
                    u32::from(opcode),
                    child_iface.c_ptr,
                    child_version,
                    c_args.as_mut_ptr(),
                )
            };
            if child_ptr.is_null() {
                return Err(InvalidId);
            }
            let child_id = self.manage_object_internal(
                child_iface,
                child_ptr,
                child_version,
                child_data,
                &mut guard,
            );
            if desc.is_destructor {
                self.destroy_object_inner(guard, sender, is_owned_sender);
            }
            Ok(child_id)
        } else {
            let destroy_c = desc.is_destructor && is_owned_sender;
            let detached = if destroy_c {
                self.detach_object(&mut guard, sender)
            } else {
                None
            };
            // SAFETY: `sender.ptr` stays live until `marshal` returns; when `destroy_c` is `true`,
            // `marshal` uses `WL_MARSHAL_FLAG_DESTROY` (or falls back to `wl_proxy_destroy`).
            unsafe {
                self.inner.lib.marshal(
                    sender.ptr,
                    u32::from(opcode),
                    parent_version,
                    destroy_c,
                    c_args.as_mut_ptr(),
                );
            }
            drop(guard);
            if let Some(udata) = detached {
                udata.data.destroyed(sender.clone());
            }
            Ok(ObjectId::null(&ANONYMOUS_INTERFACE))
        }
    }
}