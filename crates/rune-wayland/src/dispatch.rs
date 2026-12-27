//! Single non-generic `extern "C"` Wayland event dispatcher shared by every managed proxy.

#![allow(unsafe_code)]

use core::cell::Cell;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use std::os::fd::FromRawFd;
use std::os::fd::OwnedFd;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::backend::{Backend, ProxyUserData};
use super::ffi::{RUNE_MANAGED, WlArgument, WlMessage, WlProxy};
use super::fx::FxHashMap;
use super::types::{
    ANONYMOUS_INTERFACE, Arg, ArgType, Interface, ObjectId, RawArgs, RawMessage, UninitObjectData,
    same_interface,
};

type LiveProxyEntry = (Weak<AtomicBool>, &'static Interface, u32);

fn live_proxies() -> &'static Mutex<FxHashMap<usize, LiveProxyEntry>> {
    static MAP: OnceLock<Mutex<FxHashMap<usize, LiveProxyEntry>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(FxHashMap::default()))
}

/// Registers a Rune-managed `wl_proxy*` so peer `Backend`s on the same display inherit its
/// shared `alive` flag instead of treating it as permanently live.
pub(crate) fn register_live_proxy(
    proxy: *mut WlProxy,
    alive: &Arc<AtomicBool>,
    interface: &'static Interface,
    version: u32,
) {
    if proxy.is_null() {
        return;
    }
    live_proxies()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(proxy as usize, (Arc::downgrade(alive), interface, version));
}

/// Removes a Rune-managed `wl_proxy*` before `wl_proxy_destroy` frees its address.
/// Only removes the entry when its `Weak` still matches `alive` (or has already expired) so a
/// reused allocator address registered by another thread is never evicted.
pub(crate) fn unregister_live_proxy(proxy: *mut WlProxy, alive: Option<&Arc<AtomicBool>>) {
    if proxy.is_null() {
        return;
    }
    let mut map = live_proxies()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = proxy as usize;
    let should_remove = map.get(&key).is_some_and(|(weak, _, _)| {
        alive.is_none_or(|a| weak.ptr_eq(&Arc::downgrade(a))) || weak.strong_count() == 0
    });
    if should_remove {
        map.remove(&key);
    }
}

/// Looks up a Rune-managed `wl_proxy*`'s shared `alive` flag without dereferencing another
/// backend's `ProxyUserData`.
pub(crate) fn lookup_live_proxy(proxy: *mut WlProxy) -> Option<(Arc<AtomicBool>, &'static Interface, u32)> {
    if proxy.is_null() {
        return None;
    }
    let map = live_proxies()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (weak, iface, version) = map.get(&(proxy as usize))?;
    let alive = weak.upgrade()?;
    alive.load(Ordering::Acquire).then_some((alive, *iface, *version))
}

thread_local! {
    static ACTIVE_BACKEND: Cell<*const Backend> = const { Cell::new(ptr::null()) };
    static DISPATCH_PANICKED: Cell<bool> = const { Cell::new(false) };
}

struct ActiveBackendGuard(*const Backend, bool);

impl Drop for ActiveBackendGuard {
    fn drop(&mut self) {
        ACTIVE_BACKEND.with(|cell| cell.set(self.0));
        DISPATCH_PANICKED.with(|cell| cell.set(self.1));
    }
}

pub(crate) fn with_active_backend<R>(backend: &Backend, f: impl FnOnce() -> R) -> (R, bool) {
    let prev_backend = ACTIVE_BACKEND.with(|cell| cell.replace(ptr::from_ref(backend)));
    let prev_panicked = DISPATCH_PANICKED.with(|cell| cell.replace(false));
    let _guard = ActiveBackendGuard(prev_backend, prev_panicked);
    let out = f();
    let panicked = DISPATCH_PANICKED.with(Cell::get);
    (out, panicked)
}

/// Single `extern "C"` dispatcher registered on every proxy managed by this crate.
///
/// Catches Rust panics at the FFI boundary (`-1`) so a panic never unwinds across C frames.
pub(crate) unsafe extern "C" fn raw_dispatcher(
    _impl_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    _message: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `target` and `args` are supplied by `libwayland-client` during event dispatch.
        unsafe { dispatch_inner(target.cast(), opcode, args) }
    }));
    match result {
        Ok(rc) => rc,
        Err(_) => {
            DISPATCH_PANICKED.with(|cell| cell.set(true));
            -1
        }
    }
}

/// Closes any valid (`>= 0`) file descriptors remaining in `args` when aborting event parsing.
///
/// # Safety
/// `args` must point to at least `remaining.len()` `WlArgument` entries matching `remaining`.
pub(crate) unsafe fn close_remaining_fds(remaining: &[ArgType], args: *const WlArgument) {
    for (offset, typ) in remaining.iter().enumerate() {
        if matches!(typ, ArgType::Fd) {
            // SAFETY: `args` has at least `remaining.len()` entries matching `remaining`.
            let raw_fd = unsafe { (*args.add(offset)).h };
            if raw_fd >= 0 {
                // SAFETY: `raw_fd >= 0` and `libwayland-client` transfers ownership of received
                // FDs to the dispatcher; dropping `OwnedFd` closes it once.
                drop(unsafe { OwnedFd::from_raw_fd(raw_fd) });
            }
        }
    }
}

/// # Safety
/// Must only be called from `raw_dispatcher` with valid `libwayland-client` pointers.
unsafe fn dispatch_inner(proxy: *mut WlProxy, opcode: u32, args: *mut WlArgument) -> c_int {
    let backend_ptr = ACTIVE_BACKEND.with(Cell::get);
    if backend_ptr.is_null() {
        return -1;
    }
    // SAFETY: `ACTIVE_BACKEND` is bound to the caller's `&Backend` for the duration of
    // `wl_display_dispatch_queue_pending` and cleared on exit; `Backend` is never mutated.
    let backend = unsafe { &*backend_ptr };
    let lib = backend.lib();

    let Some(udata) = backend.clone_proxy_user_data(proxy) else {
        return 0;
    };

    let Some(desc) = udata.interface.events.get(opcode as usize) else {
        return -1;
    };

    let mut parsed = RawArgs::with_capacity(desc.signature.len());
    let mut arg_ifaces = desc.arg_interfaces.iter().copied();
    let mut created: Option<(*mut WlProxy, *mut ProxyUserData, Arc<AtomicBool>)> = None;

    for (i, typ) in desc.signature.iter().enumerate() {
        // SAFETY: `args` has at least `desc.signature.len()` entries matching `desc.signature`.
        let arg = unsafe { *args.add(i) };
        match typ {
            // SAFETY: Union field matches `desc.signature[i]`.
            ArgType::Int => parsed.push(Arg::Int(unsafe { arg.i })),
            // SAFETY: Union field matches `desc.signature[i]`.
            ArgType::Uint => parsed.push(Arg::Uint(unsafe { arg.u })),
            // SAFETY: Union field matches `desc.signature[i]`.
            ArgType::Fixed => parsed.push(Arg::Fixed(unsafe { arg.f })),
            ArgType::Fd => {
                // SAFETY: Union field matches `desc.signature[i]`.
                let raw_fd = unsafe { arg.h };
                if raw_fd < 0 {
                    // SAFETY: `args` has at least `desc.signature.len()` entries matching `desc.signature`.
                    unsafe { close_remaining_fds(&desc.signature[i + 1..], args.add(i + 1)) };
                    return -1;
                }
                // SAFETY: `raw_fd >= 0` and `libwayland-client` transfers ownership of received
                // FDs to the dispatcher.
                parsed.push(Arg::Fd(unsafe { OwnedFd::from_raw_fd(raw_fd) }));
            }
            ArgType::Array(_) => {
                // SAFETY: `arg.a` points to a valid `WlArray` (or null) provided by libwayland.
                let arr_ptr = unsafe { arg.a };
                let bytes = if arr_ptr.is_null() {
                    Vec::new()
                } else {
                    // SAFETY: `arr_ptr` is non-null and valid for this callback.
                    let arr = unsafe { &*arr_ptr };
                    if arr.size == 0 || arr.data.is_null() {
                        Vec::new()
                    } else {
                        // SAFETY: `arr.data` holds `arr.size` initialized bytes.
                        unsafe { core::slice::from_raw_parts(arr.data.cast::<u8>(), arr.size) }
                            .to_vec()
                    }
                };
                parsed.push(Arg::Array(bytes));
            }
            ArgType::Str(_) => {
                // SAFETY: `arg.s` is null or a valid NUL-terminated C string.
                let s_ptr = unsafe { arg.s };
                if s_ptr.is_null() {
                    parsed.push(Arg::Str(None));
                } else {
                    // SAFETY: `s_ptr` is non-null and valid for this callback.
                    let s = unsafe { CStr::from_ptr(s_ptr) }
                        .to_string_lossy()
                        .into_owned();
                    parsed.push(Arg::Str(Some(s)));
                }
            }
            ArgType::Object(_) => {
                // SAFETY: `arg.o` is a `*mut wl_proxy` (possibly null).
                let obj = unsafe { arg.o }.cast::<WlProxy>();
                let expected = arg_ifaces.next().unwrap_or(&ANONYMOUS_INTERFACE);
                if obj.is_null() {
                    parsed.push(Arg::Object(ObjectId::null(expected)));
                    continue;
                }
                // SAFETY: `obj` is a live `wl_proxy*` provided by libwayland.
                let obj_wire_id = unsafe { (lib.wl_proxy_get_id)(obj) };
                let resolved = if let Some((alive, interface, version)) =
                    backend.clone_proxy_meta(obj)
                {
                    if !same_interface(expected, interface) {
                        // SAFETY: `args` has at least `desc.signature.len()` entries matching `desc.signature`.
                        unsafe { close_remaining_fds(&desc.signature[i + 1..], args.add(i + 1)) };
                        return -1;
                    }
                    ObjectId {
                        id: obj_wire_id,
                        ptr: obj,
                        version,
                        alive: Some(alive),
                        interface,
                    }
                } else {
                    // SAFETY: `obj` is a live, refcounted `wl_proxy*` for this callback.
                    let listener = unsafe { (lib.wl_proxy_get_listener)(obj) };
                    if ptr::eq(listener, (&raw const RUNE_MANAGED).cast()) {
                        if let Some((alive, iface, version)) = lookup_live_proxy(obj) {
                            if !same_interface(expected, iface) {
                                // SAFETY: `args` has at least `desc.signature.len()` entries matching `desc.signature`.
                                unsafe { close_remaining_fds(&desc.signature[i + 1..], args.add(i + 1)) };
                                return -1;
                            }
                            ObjectId {
                                id: obj_wire_id,
                                ptr: obj,
                                version,
                                alive: Some(alive),
                                interface: iface,
                            }
                        } else {
                            ObjectId::null(expected)
                        }
                    } else {
                        let version = if obj_wire_id == 1 {
                            1
                        } else {
                            // SAFETY: `obj` is a live, refcounted external `wl_proxy*` for this callback.
                            unsafe { (lib.wl_proxy_get_version)(obj) }
                        };
                        ObjectId {
                            id: obj_wire_id,
                            ptr: obj,
                            version,
                            alive: None,
                            interface: expected,
                        }
                    }
                };
                parsed.push(Arg::Object(resolved));
            }
            ArgType::NewId => {
                // SAFETY: In `wl_closure_dispatch`, server-created `new_id` proxies live in `arg.o`.
                let obj = unsafe { arg.o }.cast::<WlProxy>();
                let child_iface = desc.child_interface.unwrap_or(&ANONYMOUS_INTERFACE);
                if obj.is_null() {
                    parsed.push(Arg::NewId(ObjectId::null(child_iface)));
                    continue;
                }
                let child_alive = Arc::new(AtomicBool::new(true));
                // SAFETY: `obj` was just allocated by libwayland for this event.
                let child_wire_id = unsafe { (lib.wl_proxy_get_id)(obj) };
                // SAFETY: `obj` was just allocated by libwayland and cannot be destroyed concurrently.
                let child_version = unsafe { (lib.wl_proxy_get_version)(obj) };
                register_live_proxy(obj, &child_alive, child_iface, child_version);
                let child_id = ObjectId {
                    id: child_wire_id,
                    ptr: obj,
                    version: child_version,
                    alive: Some(child_alive.clone()),
                    interface: child_iface,
                };
                let child_udata = Box::into_raw(Box::new(ProxyUserData {
                    alive: child_alive.clone(),
                    data: Arc::new(UninitObjectData),
                    interface: child_iface,
                    version: child_version,
                }));
                // SAFETY: `obj` is a fresh proxy created by libwayland for this event.
                unsafe {
                    (lib.wl_proxy_add_dispatcher)(
                        obj,
                        raw_dispatcher,
                        (&raw const RUNE_MANAGED).cast(),
                        child_udata.cast(),
                    );
                }
                backend.register_known_proxy(obj);
                created = Some((obj, child_udata, child_alive));
                parsed.push(Arg::NewId(child_id));
            }
        }
    }

    // SAFETY: `proxy` is kept refcounted by libwayland throughout the callback.
    let proxy_wire_id = unsafe { (lib.wl_proxy_get_id)(proxy) };
    let sender_id = ObjectId {
        id: proxy_wire_id,
        ptr: proxy,
        version: udata.version,
        alive: Some(udata.alive),
        interface: udata.interface,
    };

    let destructor_id = desc.is_destructor.then(|| sender_id.clone());
    let msg = RawMessage {
        sender_id,
        opcode: opcode as u16,
        args: parsed,
    };
    let ret = udata.data.event(backend, msg);

    match (created, ret) {
        (Some((child_ptr, child_udata_ptr, child_alive)), Some(child_data)) => {
            // SAFETY: `child_udata_ptr` was attached to `child_ptr` with `child_alive`, and
            // `install_child_data` checks liveness, ownership, and matching user data under lock.
            unsafe {
                backend.install_child_data(child_ptr, child_udata_ptr, &child_alive, child_data);
            }
        }
        (Some(_), None) => return -1,
        (None, _) => {}
    }

    if let Some(destructor_id) = destructor_id {
        backend.destroy_if_known(proxy, &destructor_id);
    }

    0
}

#[cfg(test)]
pub(crate) fn invoke_raw_dispatcher_for_test(
    target: *mut c_void,
    opcode: u32,
    args: *mut WlArgument,
) -> c_int {
    // SAFETY: Exercising the `catch_unwind` FFI guard path in unit tests.
    unsafe { raw_dispatcher(ptr::null(), target, opcode, ptr::null(), args) }
}