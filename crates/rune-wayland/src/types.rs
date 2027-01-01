//! Shared Wayland protocol metadata, object identifiers, errors, `WEnum`, and core traits.

#![allow(unsafe_code)]

use core::any::Any;
use core::ffi::CStr;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::ptr;
use std::ffi::CString;
use std::os::fd::{OwnedFd, RawFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::backend::{Backend, WeakBackend};
use super::dispatch::lookup_live_proxy;
use super::ffi::{RUNE_MANAGED, WaylandLib, WlInterface, WlProxy};
use super::queue::{Connection, QueueHandle};

/// Wire argument kind in a [`MessageDesc`] signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgType {
    Int,
    Uint,
    Fixed,
    /// Boolean indicates `allow-null="true"`.
    Str(bool),
    /// Boolean indicates `allow-null="true"`.
    Object(bool),
    NewId,
    /// Boolean indicates `allow-null="true"`.
    Array(bool),
    Fd,
}

/// Static description of a single Wayland request or event (defined from interface version `since >= 1`).
pub struct MessageDesc {
    pub name: &'static str,
    /// Wire argument kinds; an untyped `new_id` (`child_interface` is `None`, e.g.
    /// `wl_registry.bind`) has one [`ArgType::NewId`] where the wire has `(string, version, id)`.
    pub signature: &'static [ArgType],
    pub since: u32,
    pub is_destructor: bool,
    pub child_interface: Option<&'static Interface>,
    pub arg_interfaces: &'static [&'static Interface],
}

/// Static description of a Wayland interface paired with its C [`WlInterface`].
pub struct Interface {
    pub name: &'static str,
    pub version: u32,
    pub requests: &'static [MessageDesc],
    pub events: &'static [MessageDesc],
    pub c_ptr: &'static WlInterface,
}

impl fmt::Debug for Interface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

static ANONYMOUS_C_INTERFACE: WlInterface = WlInterface {
    name: c"<anonymous>".as_ptr(),
    version: 0,
    method_count: 0,
    methods: ptr::null(),
    event_count: 0,
    events: ptr::null(),
};

/// Placeholder interface for null/inert object identifiers.
pub static ANONYMOUS_INTERFACE: Interface = Interface {
    name: "<anonymous>",
    version: 0,
    requests: &[],
    events: &[],
    c_ptr: &ANONYMOUS_C_INTERFACE,
};

/// Returns `true` when two interface descriptors refer to the same Wayland interface.
#[inline]
pub fn same_interface(a: &'static Interface, b: &'static Interface) -> bool {
    ptr::eq(a, b) || a.name == b.name
}

/// Decoded argument received in an incoming Wayland event.
#[derive(Debug)]
pub enum Arg {
    Int(i32),
    Uint(u32),
    Fixed(i32),
    Str(Option<String>),
    Object(ObjectId),
    NewId(ObjectId),
    Array(Vec<u8>),
    Fd(OwnedFd),
}

/// Outgoing argument marshaled into a Wayland request.
pub enum SendArg<'a> {
    Int(i32),
    Uint(u32),
    Fixed(i32),
    Str(Option<CString>),
    Object(Option<&'a ObjectId>),
    NewId,
    Array(&'a [u8]),
    Fd(RawFd),
}

/// Converts a Rust `String` into a `CString`, truncating cleanly at any interior NUL byte.
#[inline]
pub fn to_cstring(s: String) -> CString {
    CString::new(s).unwrap_or_else(|e| {
        let pos = e.nul_position();
        let mut bytes = e.into_vec();
        bytes.truncate(pos);
        // SAFETY: Truncating at the first NUL byte guarantees no interior NUL bytes remain.
        unsafe { CString::from_vec_unchecked(bytes) }
    })
}

/// Inline capacity for [`RawArgs`] before spilling to a heap `Vec` (`len <= 8` in `Inline`).
pub const RAW_ARGS_INLINE_CAP: usize = 8;

/// Decoded event arguments stored inline up to [`RAW_ARGS_INLINE_CAP`] entries without allocation.
/// Unused trailing slots hold `Arg::Int(0)` so dropping stays trivial with zero `unsafe`.
pub enum RawArgs { Inline { items: [Arg; RAW_ARGS_INLINE_CAP], len: u8 }, Heap(Vec<Arg>) }

impl RawArgs {
    #[inline] pub fn new() -> Self { Self::Inline { items: [const { Arg::Int(0) }; RAW_ARGS_INLINE_CAP], len: 0 } }
    #[inline] pub fn with_capacity(cap: usize) -> Self { if cap <= RAW_ARGS_INLINE_CAP { Self::new() } else { Self::Heap(Vec::with_capacity(cap)) } }
    #[inline] pub fn as_slice(&self) -> &[Arg] { match self { Self::Inline { items, len } => &items[..usize::from(*len)], Self::Heap(v) => v.as_slice() } }
    #[inline] pub fn len(&self) -> usize { self.as_slice().len() }
    #[inline] pub fn is_empty(&self) -> bool { self.as_slice().is_empty() }
    #[inline] pub fn push(&mut self, arg: Arg) {
        match self {
            Self::Inline { items, len } if usize::from(*len) < RAW_ARGS_INLINE_CAP => { items[usize::from(*len)] = arg; *len += 1; }
            Self::Inline { items, .. } => {
                let mut v = Vec::with_capacity(RAW_ARGS_INLINE_CAP * 2);
                v.extend(items.iter_mut().map(|s| core::mem::replace(s, Arg::Int(0))));
                v.push(arg);
                *self = Self::Heap(v);
            }
            Self::Heap(v) => v.push(arg),
        }
    }
    #[inline] pub fn clear(&mut self) {
        match self { Self::Inline { items, len } => { items[..usize::from(*len)].fill_with(|| Arg::Int(0)); *len = 0; } Self::Heap(v) => v.clear() }
    }
}
impl Default for RawArgs { #[inline] fn default() -> Self { Self::new() } }
impl core::ops::Deref for RawArgs { type Target = [Arg]; #[inline] fn deref(&self) -> &[Arg] { self.as_slice() } }
impl fmt::Debug for RawArgs { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_list().entries(self.as_slice()).finish() } }
impl Extend<Arg> for RawArgs {
    fn extend<T: IntoIterator<Item = Arg>>(&mut self, iter: T) {
        match self { Self::Heap(v) => v.extend(iter), Self::Inline { .. } => iter.into_iter().for_each(|a| self.push(a)) }
    }
}
impl FromIterator<Arg> for RawArgs {
    fn from_iter<T: IntoIterator<Item = Arg>>(iter: T) -> Self {
        let iter = iter.into_iter();
        let mut out = Self::with_capacity(iter.size_hint().0);
        out.extend(iter);
        out
    }
}
impl<const N: usize> From<[Arg; N]> for RawArgs { #[inline] fn from(arr: [Arg; N]) -> Self { arr.into_iter().collect() } }
impl From<Vec<Arg>> for RawArgs { #[inline] fn from(v: Vec<Arg>) -> Self { if v.len() <= RAW_ARGS_INLINE_CAP { v.into_iter().collect() } else { Self::Heap(v) } } }

/// Owning iterator over a [`RawArgs`] buffer.
pub enum RawArgsIntoIter { Inline { items: [Arg; RAW_ARGS_INLINE_CAP], pos: u8, len: u8 }, Heap(std::vec::IntoIter<Arg>) }
impl Iterator for RawArgsIntoIter {
    type Item = Arg;
    #[inline] fn next(&mut self) -> Option<Arg> {
        match self {
            Self::Inline { items, pos, len } if *pos < *len => { let idx = usize::from(*pos); *pos += 1; Some(core::mem::replace(&mut items[idx], Arg::Int(0))) }
            Self::Inline { .. } => None,
            Self::Heap(iter) => iter.next(),
        }
    }
    #[inline] fn size_hint(&self) -> (usize, Option<usize>) {
        match self { Self::Inline { pos, len, .. } => { let r = usize::from(len.saturating_sub(*pos)); (r, Some(r)) } Self::Heap(iter) => iter.size_hint() }
    }
}
impl ExactSizeIterator for RawArgsIntoIter {}
impl core::iter::FusedIterator for RawArgsIntoIter {}
impl IntoIterator for RawArgs {
    type Item = Arg; type IntoIter = RawArgsIntoIter;
    #[inline] fn into_iter(self) -> RawArgsIntoIter {
        match self { Self::Inline { items, len } => RawArgsIntoIter::Inline { items, pos: 0, len }, Self::Heap(v) => RawArgsIntoIter::Heap(v.into_iter()) }
    }
}

/// Non-generic decoded incoming event message.
#[derive(Debug)]
pub struct RawMessage {
    pub sender_id: ObjectId,
    pub opcode: u16,
    pub args: RawArgs,
}

/// Metadata returned by [`Connection::object_info`].
#[derive(Clone, Copy, Debug)]
pub struct ObjectInfo {
    pub id: u32,
    pub interface: &'static Interface,
    pub version: u32,
}

/// Identifier of a Wayland protocol object.
///
/// Intentionally does **not** retain any `Arc<dyn ObjectData>` so holding a stale `ObjectId` after
/// destruction never keeps a proxy's user data alive.
#[derive(Clone)]
pub struct ObjectId {
    pub(crate) id: u32,
    pub(crate) ptr: *mut WlProxy,
    /// Immutable negotiated protocol version cached at creation/adoption (`0` when null/inert).
    pub(crate) version: u32,
    /// `Some` for objects created and owned by a `linux_wayland` backend; `None` for null,
    /// inert, or externally managed foreign proxies.
    pub(crate) alive: Option<Arc<AtomicBool>>,
    pub(crate) interface: &'static Interface,
}

// SAFETY: `ObjectId` only carries an opaque C pointer validated via `alive` before dereference and
// an `Arc<AtomicBool>`.
unsafe impl Send for ObjectId {}
// SAFETY: `ObjectId` offers no unsynchronized mutation of the pointee.
unsafe impl Sync for ObjectId {}

impl PartialEq for ObjectId {
    fn eq(&self, other: &Self) -> bool {
        match (&self.alive, &other.alive) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => {
                ptr::eq(self.ptr, other.ptr)
                    && self.id == other.id
                    && same_interface(self.interface, other.interface)
            }
            _ => false,
        }
    }
}

impl Eq for ObjectId {}

impl Hash for ObjectId {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
        self.ptr.hash(state);
        self.alive
            .as_ref()
            .map_or(ptr::null(), Arc::as_ptr)
            .hash(state);
    }
}

impl fmt::Debug for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.interface.name, self.id)
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.interface.name, self.id)
    }
}

impl ObjectId {
    /// Creates a null `ObjectId` referencing no proxy.
    #[inline]
    pub(crate) fn null(interface: &'static Interface) -> Self {
        Self {
            id: 0,
            ptr: ptr::null_mut(),
            version: 0,
            alive: None,
            interface,
        }
    }

    /// Returns `true` when this identifier is null.
    #[inline]
    pub fn is_null(&self) -> bool {
        self.ptr.is_null()
    }

    /// Returns the Wayland wire protocol ID (`0` when null).
    #[inline]
    pub fn protocol_id(&self) -> u32 {
        self.id
    }

    /// Returns the raw `wl_proxy*` when live, or null if null or already destroyed.
    #[inline]
    pub fn as_ptr(&self) -> *mut WlProxy {
        if self.is_alive() {
            self.ptr
        } else {
            ptr::null_mut()
        }
    }

    /// Returns the static interface descriptor for this object.
    #[inline]
    pub fn interface(&self) -> &'static Interface {
        self.interface
    }

    /// Returns `true` when non-null and either still live or externally managed (foreign).
    #[inline]
    pub(crate) fn is_alive(&self) -> bool {
        !self.ptr.is_null()
            && self
                .alive
                .as_ref()
                .is_none_or(|flag| flag.load(Ordering::Acquire))
    }

    /// Wraps a raw `wl_proxy*` after verifying its class matches `interface`.
    ///
    /// # Safety
    /// `ptr` must be null or point to a valid, live `wl_proxy` that is not concurrently destroyed
    /// while this call runs.
    pub unsafe fn from_ptr(
        interface: &'static Interface,
        raw: *mut WlProxy,
    ) -> Result<Self, InvalidId> {
        if raw.is_null() {
            return Err(InvalidId);
        }
        let lib = WaylandLib::get().ok_or(InvalidId)?;
        // SAFETY: Caller guarantees `raw` is a live `wl_proxy*`.
        let class_ptr = unsafe { (lib.wl_proxy_get_class)(raw) };
        if class_ptr.is_null() {
            return Err(InvalidId);
        }
        // SAFETY: Both `class_ptr` and `interface.c_ptr.name` are valid NUL-terminated C strings.
        let actual = unsafe { CStr::from_ptr(class_ptr) };
        // SAFETY: `interface.c_ptr.name` is a static NUL-terminated C string literal.
        let expected = unsafe { CStr::from_ptr(interface.c_ptr.name) };
        if actual != expected {
            return Err(InvalidId);
        }
        // SAFETY: `raw` is a live `wl_proxy*`.
        let id = unsafe { (lib.wl_proxy_get_id)(raw) };
        // SAFETY: `raw` is a live `wl_proxy*`.
        let listener = unsafe { (lib.wl_proxy_get_listener)(raw) };
        let (alive, version) = if ptr::eq(listener, (&raw const RUNE_MANAGED).cast()) {
            let (alive, tracked_iface, ver) = lookup_live_proxy(raw).ok_or(InvalidId)?;
            if !same_interface(interface, tracked_iface) {
                return Err(InvalidId);
            }
            (Some(alive), ver)
        } else {
            let ver = if id == 1 {
                1
            } else {
                // SAFETY: Caller guarantees `raw` is live and not concurrently destroyed.
                unsafe { (lib.wl_proxy_get_version)(raw) }
            };
            (None, ver)
        };
        Ok(Self {
            id,
            ptr: raw,
            version,
            alive,
            interface,
        })
    }
}

/// Type-erased callback target attached to each managed Wayland proxy.
pub trait ObjectData: Send + Sync + 'static {
    /// Handles a decoded incoming event on `msg.sender_id`. Must return `Some` if and only if the
    /// event constructs a server-created child `new_id` object.
    fn event(self: Arc<Self>, backend: &Backend, msg: RawMessage) -> Option<Arc<dyn ObjectData>>;

    /// Invoked once when the proxy is destroyed on its owning backend.
    fn destroyed(&self, _object_id: ObjectId) {}

    /// Exposes typed user data for [`Proxy::data`].
    fn data_as_any(&self) -> &dyn Any;
}

/// Placeholder `ObjectData` installed briefly on a server-created child before the parent's
/// `event` callback supplies its real handler.
pub(crate) struct UninitObjectData;

impl ObjectData for UninitObjectData {
    fn event(self: Arc<Self>, _backend: &Backend, msg: RawMessage) -> Option<Arc<dyn ObjectData>> {
        panic!("Event received on uninitialized object {}", msg.sender_id);
    }

    fn data_as_any(&self) -> &dyn Any {
        self
    }
}

/// No-op `ObjectData` used for `wl_display` and internal objects that ignore all events.
pub(crate) struct DumbObjectData;

impl ObjectData for DumbObjectData {
    fn event(self: Arc<Self>, _backend: &Backend, _msg: RawMessage) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn data_as_any(&self) -> &dyn Any {
        self
    }
}

/// Protocol error reported by the Wayland compositor (`EPROTO`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolError {
    pub code: u32,
    pub object_id: u32,
    pub object_interface: String,
    pub message: String,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (code, iface, id) = (self.code, &self.object_interface, self.object_id);
        if self.message.is_empty() {
            return write!(f, "Protocol error {code} on object {iface}@{id}");
        }
        write!(f, "Protocol error {code} on object {iface}@{id}: {}", self.message)
    }
}

impl std::error::Error for ProtocolError {}

/// Error raised by the underlying `libwayland-client` connection.
#[derive(Debug)]
pub enum WaylandError {
    Protocol(ProtocolError),
    Io(std::io::Error),
}

impl Clone for WaylandError {
    fn clone(&self) -> Self {
        match self {
            Self::Protocol(err) => Self::Protocol(err.clone()),
            Self::Io(err) => {
                if let Some(code) = err.raw_os_error() {
                    Self::Io(std::io::Error::from_raw_os_error(code))
                } else {
                    Self::Io(std::io::Error::new(err.kind(), err.to_string()))
                }
            }
        }
    }
}

impl From<std::io::Error> for WaylandError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl fmt::Display for WaylandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol(err) => err.fmt(f),
            Self::Io(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for WaylandError {}

/// Error returned when an [`ObjectId`] is null, destroyed, or has a mismatched interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidId;

impl fmt::Display for InvalidId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid Wayland object id")
    }
}

impl std::error::Error for InvalidId {}

/// Error returned when connecting to a Wayland display fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectError {
    NoWaylandLib,
    NoCompositor,
    InvalidFd,
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoWaylandLib => f.write_str("libwayland-client.so.0 could not be loaded"),
            Self::NoCompositor => f.write_str("no Wayland compositor socket available"),
            Self::InvalidFd => f.write_str("invalid WAYLAND_SOCKET file descriptor"),
        }
    }
}

impl std::error::Error for ConnectError {}

/// Error returned when dispatching an [`super::queue::EventQueue`].
#[derive(Debug)]
pub enum DispatchError {
    Backend(WaylandError),
    BadMessage {
        sender_id: ObjectId,
        interface: &'static str,
        opcode: u16,
    },
}

impl From<WaylandError> for DispatchError {
    fn from(err: WaylandError) -> Self {
        Self::Backend(err)
    }
}

impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(err) => err.fmt(f),
            Self::BadMessage {
                sender_id,
                interface,
                opcode,
            } => write!(f, "bad message opcode {opcode} on {interface} ({sender_id})"),
        }
    }
}

impl std::error::Error for DispatchError {}

/// Open Wayland enum wrapper preserving unknown wire discriminants.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum WEnum<T> {
    Value(T),
    Unknown(u32),
}

impl<T: TryFrom<u32>> From<u32> for WEnum<T> {
    #[inline]
    fn from(value: u32) -> Self {
        match T::try_from(value) {
            Ok(v) => Self::Value(v),
            Err(_) => Self::Unknown(value),
        }
    }
}

impl<T: Into<u32>> From<WEnum<T>> for u32 {
    #[inline]
    fn from(value: WEnum<T>) -> Self {
        value.into_result().map_or_else(|raw| raw, Into::into)
    }
}

impl<T> WEnum<T> {
    /// Converts this wrapper into `Ok(T)` or `Err(raw_u32)`.
    #[inline]
    pub fn into_result(self) -> Result<T, u32> {
        match self {
            Self::Value(v) => Ok(v),
            Self::Unknown(raw) => Err(raw),
        }
    }
}

/// Shared backing storage for every generated typed Wayland proxy.
#[derive(Clone)]
pub struct ProxyInner {
    pub(crate) id: ObjectId,
    pub(crate) backend: WeakBackend,
    pub(crate) data: Option<Arc<dyn ObjectData>>,
}

impl PartialEq for ProxyInner {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for ProxyInner {}

impl Hash for ProxyInner {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl fmt::Debug for ProxyInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.id.fmt(f)
    }
}

impl ProxyInner {
    #[inline]
    pub(crate) fn new(id: ObjectId, backend: WeakBackend, data: Option<Arc<dyn ObjectData>>) -> Self {
        Self { id, backend, data }
    }

    #[inline]
    pub(crate) fn inert(backend: WeakBackend, interface: &'static Interface) -> Self {
        Self {
            id: ObjectId::null(interface),
            backend,
            data: None,
        }
    }

    /// Sends a non-constructor request, silently ignoring dead/inert proxies (matching `wayland-client`).
    #[inline]
    pub fn send(&self, opcode: u16, args: &[SendArg<'_>]) {
        if let Some(backend) = self.backend.upgrade() {
            backend.send_request(&self.id, opcode, args, None, None).ok();
        }
    }

    /// Sends a constructor request, returning an inert proxy if the parent or backend is dead.
    #[inline]
    pub fn send_ctor<I: Proxy>(
        &self,
        opcode: u16,
        args: &[SendArg<'_>],
        data: Arc<dyn ObjectData>,
        version: Option<u32>,
    ) -> I {
        let Some(backend) = self.backend.upgrade() else {
            return I::from_inner(Self::inert(self.backend.clone(), I::interface()));
        };
        let spec = version.map(|v| (I::interface(), v));
        match backend.send_request(&self.id, opcode, args, Some(data.clone()), spec) {
            Ok(child_id) => I::from_inner(Self::new(child_id, self.backend.clone(), Some(data))),
            Err(_) => I::from_inner(Self::inert(self.backend.clone(), I::interface())),
        }
    }

    #[inline]
    pub(crate) fn version(&self) -> u32 {
        if !self.id.is_alive() {
            return 0;
        }
        self.id.version
    }
}

/// Common trait implemented by all generated Wayland client proxy types.
pub trait Proxy: Sized + Clone + PartialEq + Eq + Hash + fmt::Debug + Send + Sync {
    /// Decoded event enum for this interface.
    type Event;

    /// Returns the static interface descriptor.
    fn interface() -> &'static Interface;

    /// Returns this proxy's [`ObjectId`].
    fn id(&self) -> ObjectId {
        self.inner().id.clone()
    }

    /// Returns the negotiated protocol version (`1` for `wl_display`, `0` when dead/inert).
    fn version(&self) -> u32 {
        self.inner().version()
    }

    /// Downcasts the typed user data attached to this proxy, if any.
    fn data<U: Send + Sync + 'static>(&self) -> Option<&U> {
        self.inner().data.as_deref()?.data_as_any().downcast_ref()
    }

    /// Returns the type-erased [`ObjectData`] attached to this proxy, if owned by this backend.
    fn object_data(&self) -> Option<&Arc<dyn ObjectData>> {
        self.inner().data.as_ref()
    }

    /// Returns a weak handle to the owning [`Backend`].
    fn backend(&self) -> &WeakBackend {
        &self.inner().backend
    }

    /// Returns `true` when this proxy is non-null and has not been destroyed.
    fn is_alive(&self) -> bool {
        self.inner().id.is_alive()
    }

    /// Constructs a typed proxy handle from an [`ObjectId`] on `conn`.
    fn from_id(conn: &Connection, id: ObjectId) -> Result<Self, InvalidId> {
        if !same_interface(Self::interface(), id.interface()) || !id.is_alive() {
            return Err(InvalidId);
        }
        let data = conn.backend_ref().get_data(&id).ok();
        Ok(Self::from_inner(ProxyInner::new(
            id,
            conn.backend_ref().downgrade(),
            data,
        )))
    }

    #[doc(hidden)]
    fn from_inner(inner: ProxyInner) -> Self;

    #[doc(hidden)]
    fn inner(&self) -> &ProxyInner;

    #[doc(hidden)]
    fn parse_event(
        conn: &Connection,
        msg: RawMessage,
        sender_data: Option<Arc<dyn ObjectData>>,
    ) -> Result<(Self, Self::Event), DispatchError>;
}

/// Event dispatch handler for proxy `I` with user data `UserData`.
pub trait Dispatch<I: Proxy, UserData>: Sized {
    /// Invoked for each event dispatched on `proxy`.
    fn event(
        state: &mut Self,
        proxy: &I,
        event: I::Event,
        data: &UserData,
        conn: &Connection,
        qhandle: &QueueHandle<Self>,
    );

    /// Supplies [`ObjectData`] for a server-created child object in event `opcode`.
    fn event_created_child(opcode: u16, _qhandle: &QueueHandle<Self>) -> Arc<dyn ObjectData> {
        panic!(
            "Missing event_created_child specialization for event opcode {opcode} of {}",
            I::interface().name
        );
    }
}

/// Converts a decoded non-nullable `Arg::Object` / `Arg::NewId` into a typed proxy.
///
/// When `libwayland-client` delivers a null `arg.o` for a non-nullable argument (for example,
/// `wl_pointer.leave` or `wl_keyboard.leave` referencing an already-destroyed surface), returns
/// an inert proxy instead of failing with `DispatchError::BadMessage`.
#[inline]
pub fn take_proxy<I: Proxy>(conn: &Connection, id: ObjectId) -> Option<I> {
    if id.is_null() {
        return Some(I::from_inner(ProxyInner::inert(
            conn.backend_ref().downgrade(),
            I::interface(),
        )));
    }
    if !same_interface(I::interface(), id.interface()) {
        return None;
    }
    let data = conn.backend_ref().get_data(&id).ok();
    Some(I::from_inner(ProxyInner::new(
        id,
        conn.backend_ref().downgrade(),
        data,
    )))
}

/// Converts a decoded nullable `Arg::Object` into `Option<I>`.
#[inline]
pub fn take_opt_proxy<I: Proxy>(conn: &Connection, id: ObjectId) -> Option<Option<I>> {
    if id.is_null() {
        return Some(None);
    }
    take_proxy(conn, id).map(Some)
}

/// Helper building a [`DispatchError::BadMessage`] for malformed or unknown events.
#[inline]
pub fn bad_message<I: Proxy>(msg: &RawMessage) -> DispatchError {
    DispatchError::BadMessage {
        sender_id: msg.sender_id.clone(),
        interface: I::interface().name,
        opcode: msg.opcode,
    }
}

/// Helper building the sender proxy during event parsing (succeeds even after a destructor event).
#[inline]
pub fn sender_proxy<I: Proxy>(
    conn: &Connection,
    sender_id: ObjectId,
    sender_data: Option<Arc<dyn ObjectData>>,
) -> I {
    I::from_inner(ProxyInner::new(
        sender_id,
        conn.backend_ref().downgrade(),
        sender_data,
    ))
}

#[cfg(test)]
#[path = "args_fast_tests.rs"]
mod args_fast_tests;