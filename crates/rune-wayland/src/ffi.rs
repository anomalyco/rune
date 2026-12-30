//! Dynamic loader for `libwayland-client.so.0` and C ABI protocol descriptor types.
//!
//! Uses `libc::dlopen` / `libc::dlsym` so builds carry zero link-time dependency on
//! `libwayland-client` while preserving genuine `wl_display*` and `wl_surface*` C pointers for
//! Vulkan WSI (`vkCreateWaylandSurfaceKHR`). Every live [`super::backend::Backend`] and
//! [`super::backend::ReadEventsGuard`] holds an `Arc<WaylandLib>` alongside the process-wide
//! cache so `dlclose` can never unload the library while any proxy or function pointer exists.

#![allow(unsafe_code)]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::transmute_copy;
use core::ptr;
use std::sync::{Arc, OnceLock};

/// Flag passed to `wl_proxy_marshal_array_flags` to atomically destroy the proxy after marshaling.
pub const WL_MARSHAL_FLAG_DESTROY: u32 = 1 << 0;

/// Opaque C `struct wl_display`.
#[repr(C)]
pub struct WlDisplay {
    _private: [u8; 0],
}

/// Opaque C `struct wl_proxy`.
#[repr(C)]
pub struct WlProxy {
    _private: [u8; 0],
}

/// Opaque C `struct wl_event_queue`.
#[repr(C)]
pub struct WlEventQueue {
    _private: [u8; 0],
}

/// C ABI `struct wl_message`.
#[repr(C)]
pub struct WlMessage {
    pub name: *const c_char,
    pub signature: *const c_char,
    pub types: *const *const WlInterface,
}

// SAFETY: `WlMessage` descriptors are immutable `'static` compile-time tables whose pointers target
// static NUL-terminated byte strings and static `WlInterface` arrays.
unsafe impl Sync for WlMessage {}

/// C ABI `struct wl_interface`.
#[repr(C)]
pub struct WlInterface {
    pub name: *const c_char,
    pub version: c_int,
    pub method_count: c_int,
    pub methods: *const WlMessage,
    pub event_count: c_int,
    pub events: *const WlMessage,
}

// SAFETY: `WlInterface` descriptors are immutable `'static` compile-time tables.
unsafe impl Sync for WlInterface {}

/// C ABI `struct wl_array`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct WlArray {
    pub size: usize,
    pub alloc: usize,
    pub data: *mut c_void,
}

/// C ABI `union wl_argument`.
#[repr(C)]
#[derive(Clone, Copy)]
pub union WlArgument {
    pub i: i32,
    pub u: u32,
    /// `wl_fixed_t` (24.8 signed fixed-point: `f as f64 / 256.0`).
    pub f: i32,
    pub s: *const c_char,
    pub o: *mut c_void,
    pub n: u32,
    pub a: *const WlArray,
    pub h: i32,
}

/// C ABI `wl_dispatcher_func_t`.
pub type WlDispatcherFunc = unsafe extern "C" fn(
    implementation: *const c_void,
    target: *mut c_void,
    opcode: u32,
    message: *const WlMessage,
    args: *mut WlArgument,
) -> c_int;

/// `Sync` wrapper for static raw-pointer descriptor arrays.
#[repr(transparent)]
pub struct SyncSlice<T>(pub T);

// SAFETY: Used exclusively for immutable `'static` `WlMessage` / `*const WlInterface` tables.
unsafe impl<T> Sync for SyncSlice<T> {}

/// Shared all-null `WlInterface*` table for messages without typed object arguments.
/// Sized to 16 entries so expanded untyped `new_id` signatures (`usun`) stay strictly in bounds.
pub static TYPES_NULL: SyncSlice<[*const WlInterface; 16]> = SyncSlice([ptr::null(); 16]);

/// Stub C interface descriptor for `zwp_tablet_tool_v2`, referenced by opcode 2 of
/// `wp_cursor_shape_manager_v1` when `wayland-core` is built without `wayland`.
pub static DUMMY_ZWP_TABLET_TOOL_V2_INTERFACE: WlInterface = WlInterface {
    name: c"zwp_tablet_tool_v2".as_ptr(),
    version: 1,
    method_count: 0,
    methods: ptr::null(),
    event_count: 0,
    events: ptr::null(),
};

/// Sentinel address passed as `implementation` to `wl_proxy_add_dispatcher` to tag proxies owned
/// by this crate when inspecting `wl_proxy_get_listener`.
pub static RUNE_MANAGED: u8 = 0;

/// Dynamically resolved `libwayland-client.so.0` entry points.
pub struct WaylandLib {
    handle: *mut c_void,
    pub wl_display_connect: unsafe extern "C" fn(*const c_char) -> *mut WlDisplay,
    pub wl_display_connect_to_fd: unsafe extern "C" fn(c_int) -> *mut WlDisplay,
    pub wl_display_disconnect: unsafe extern "C" fn(*mut WlDisplay),
    pub wl_display_dispatch_pending: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    pub wl_display_prepare_read: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    pub wl_display_prepare_read_queue:
        unsafe extern "C" fn(*mut WlDisplay, *mut WlEventQueue) -> c_int,
    pub wl_display_read_events: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    pub wl_display_cancel_read: unsafe extern "C" fn(*mut WlDisplay),
    pub wl_display_flush: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    pub wl_display_roundtrip: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    pub wl_display_roundtrip_queue:
        unsafe extern "C" fn(*mut WlDisplay, *mut WlEventQueue) -> c_int,
    pub wl_display_get_fd: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    pub wl_display_get_error: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    pub wl_display_get_protocol_error:
        unsafe extern "C" fn(*mut WlDisplay, *mut *const WlInterface, *mut u32) -> u32,
    pub wl_display_create_queue: unsafe extern "C" fn(*mut WlDisplay) -> *mut WlEventQueue,
    pub wl_event_queue_destroy: unsafe extern "C" fn(*mut WlEventQueue),
    pub wl_display_dispatch_queue_pending:
        unsafe extern "C" fn(*mut WlDisplay, *mut WlEventQueue) -> c_int,
    /// Wayland >= 1.20 atomic marshal + optional destroy; falls back to `wl_proxy_marshal_array` /
    /// `wl_proxy_marshal_array_constructor_versioned` + `wl_proxy_destroy` when `None`.
    pub wl_proxy_marshal_array_flags: Option<
        unsafe extern "C" fn(
            *mut WlProxy,
            u32,
            *const WlInterface,
            u32,
            u32,
            *mut WlArgument,
        ) -> *mut WlProxy,
    >,
    pub wl_proxy_marshal_array: unsafe extern "C" fn(*mut WlProxy, u32, *mut WlArgument),
    pub wl_proxy_marshal_array_constructor_versioned: unsafe extern "C" fn(
        *mut WlProxy,
        u32,
        *mut WlArgument,
        *const WlInterface,
        u32,
    ) -> *mut WlProxy,
    pub wl_proxy_add_dispatcher:
        unsafe extern "C" fn(*mut WlProxy, WlDispatcherFunc, *const c_void, *mut c_void) -> c_int,
    pub wl_proxy_destroy: unsafe extern "C" fn(*mut WlProxy),
    pub wl_proxy_get_version: unsafe extern "C" fn(*mut WlProxy) -> u32,
    pub wl_proxy_get_id: unsafe extern "C" fn(*mut WlProxy) -> u32,
    pub wl_proxy_get_class: unsafe extern "C" fn(*mut WlProxy) -> *const c_char,
    pub wl_proxy_get_listener: unsafe extern "C" fn(*mut WlProxy) -> *const c_void,
    pub wl_proxy_get_user_data: unsafe extern "C" fn(*mut WlProxy) -> *mut c_void,
    pub wl_proxy_set_user_data: unsafe extern "C" fn(*mut WlProxy, *mut c_void),
    pub wl_proxy_set_queue: unsafe extern "C" fn(*mut WlProxy, *mut WlEventQueue),
    pub wl_proxy_create_wrapper: unsafe extern "C" fn(*mut c_void) -> *mut WlProxy,
    pub wl_proxy_wrapper_destroy: unsafe extern "C" fn(*mut WlProxy),
}

// SAFETY: `WaylandLib` stores immutable function pointers from a loaded shared object and its
// `dlopen` handle, which is only closed in `Drop` when no references remain.
unsafe impl Send for WaylandLib {}
// SAFETY: All `libwayland-client` function pointers are immutable once resolved.
unsafe impl Sync for WaylandLib {}

impl Drop for WaylandLib {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was returned by `libc::dlopen` and `Drop` runs only after the
            // last `Arc<WaylandLib>` (including every backend and guard) has been dropped.
            unsafe {
                libc::dlclose(self.handle);
            }
        }
    }
}

/// # Safety
/// `T` must be the exact `unsafe extern "C" fn(...)` signature exported for `name`.
unsafe fn sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    // SAFETY: `handle` is a live `dlopen` handle and `name` is NUL-terminated.
    let raw = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: POSIX `dlsym` returns a function pointer convertible to `T`; caller guarantees the ABI.
    Some(unsafe { transmute_copy(&raw) })
}

impl WaylandLib {
    fn cached() -> &'static Option<Arc<Self>> {
        static LIB: OnceLock<Option<Arc<WaylandLib>>> = OnceLock::new();
        LIB.get_or_init(Self::load)
    }

    /// Returns the lazily loaded `libwayland-client.so.0` handle, or `None` if unavailable.
    pub fn get() -> Option<Arc<Self>> {
        Self::cached().clone()
    }

    /// Loads `libwayland-client.so.0` into the process-wide cache if not already attempted,
    /// returning whether the library and all required symbols are available.
    pub fn preload() -> bool {
        Self::cached().is_some()
    }

    fn load() -> Option<Arc<Self>> {
        // SAFETY: Passing a static NUL-terminated SONAME and standard `RTLD_*` flags is valid.
        let handle = unsafe {
            libc::dlopen(
                c"libwayland-client.so.0".as_ptr(),
                libc::RTLD_NOW | libc::RTLD_LOCAL,
            )
        };
        if handle.is_null() {
            return None;
        }
        // SAFETY: Each `sym` call matches the official `wayland-client-core.h` C ABI signature.
        let loaded = unsafe {
            let resolve = || -> Option<Self> {
                Some(Self {
                    handle,
                    wl_display_connect: sym(handle, c"wl_display_connect")?,
                    wl_display_connect_to_fd: sym(handle, c"wl_display_connect_to_fd")?,
                    wl_display_disconnect: sym(handle, c"wl_display_disconnect")?,
                    wl_display_dispatch_pending: sym(handle, c"wl_display_dispatch_pending")?,
                    wl_display_prepare_read: sym(handle, c"wl_display_prepare_read")?,
                    wl_display_prepare_read_queue: sym(handle, c"wl_display_prepare_read_queue")?,
                    wl_display_read_events: sym(handle, c"wl_display_read_events")?,
                    wl_display_cancel_read: sym(handle, c"wl_display_cancel_read")?,
                    wl_display_flush: sym(handle, c"wl_display_flush")?,
                    wl_display_roundtrip: sym(handle, c"wl_display_roundtrip")?,
                    wl_display_roundtrip_queue: sym(handle, c"wl_display_roundtrip_queue")?,
                    wl_display_get_fd: sym(handle, c"wl_display_get_fd")?,
                    wl_display_get_error: sym(handle, c"wl_display_get_error")?,
                    wl_display_get_protocol_error: sym(handle, c"wl_display_get_protocol_error")?,
                    wl_display_create_queue: sym(handle, c"wl_display_create_queue")?,
                    wl_event_queue_destroy: sym(handle, c"wl_event_queue_destroy")?,
                    wl_display_dispatch_queue_pending: sym(
                        handle,
                        c"wl_display_dispatch_queue_pending",
                    )?,
                    wl_proxy_marshal_array_flags: sym(handle, c"wl_proxy_marshal_array_flags"),
                    wl_proxy_marshal_array: sym(handle, c"wl_proxy_marshal_array")?,
                    wl_proxy_marshal_array_constructor_versioned: sym(
                        handle,
                        c"wl_proxy_marshal_array_constructor_versioned",
                    )?,
                    wl_proxy_add_dispatcher: sym(handle, c"wl_proxy_add_dispatcher")?,
                    wl_proxy_destroy: sym(handle, c"wl_proxy_destroy")?,
                    wl_proxy_get_version: sym(handle, c"wl_proxy_get_version")?,
                    wl_proxy_get_id: sym(handle, c"wl_proxy_get_id")?,
                    wl_proxy_get_class: sym(handle, c"wl_proxy_get_class")?,
                    wl_proxy_get_listener: sym(handle, c"wl_proxy_get_listener")?,
                    wl_proxy_get_user_data: sym(handle, c"wl_proxy_get_user_data")?,
                    wl_proxy_set_user_data: sym(handle, c"wl_proxy_set_user_data")?,
                    wl_proxy_set_queue: sym(handle, c"wl_proxy_set_queue")?,
                    wl_proxy_create_wrapper: sym(handle, c"wl_proxy_create_wrapper")?,
                    wl_proxy_wrapper_destroy: sym(handle, c"wl_proxy_wrapper_destroy")?,
                })
            };
            resolve()
        };
        if let Some(lib) = loaded {
            Some(Arc::new(lib))
        } else {
            // SAFETY: Symbol lookup failed before `WaylandLib` took ownership of `handle`.
            unsafe {
                libc::dlclose(handle);
            }
            None
        }
    }

    /// Marshals a non-constructor request, atomically destroying `proxy` when `destroy` is `true`
    /// on `libwayland-client` >= 1.20 (or marshaling then calling `wl_proxy_destroy` on older
    /// versions).
    ///
    /// # Safety
    /// `proxy` must be a live, non-wrapper `wl_proxy*` (never `wl_display*` when `destroy` is
    /// `true`), and `args` must match `opcode`'s `WlMessage` signature for `proxy`.
    #[inline]
    pub unsafe fn marshal(
        &self,
        proxy: *mut WlProxy,
        opcode: u32,
        version: u32,
        destroy: bool,
        args: *mut WlArgument,
    ) {
        if let Some(marshal_flags) = self.wl_proxy_marshal_array_flags {
            let flags = if destroy { WL_MARSHAL_FLAG_DESTROY } else { 0 };
            // SAFETY: Caller guarantees `proxy`, `opcode`, and `args` match the protocol signature.
            unsafe {
                marshal_flags(proxy, opcode, ptr::null(), version, flags, args);
            }
        } else {
            // SAFETY: Caller guarantees `proxy`, `opcode`, and `args` match the protocol signature.
            unsafe {
                (self.wl_proxy_marshal_array)(proxy, opcode, args);
                if destroy {
                    (self.wl_proxy_destroy)(proxy);
                }
            }
        }
    }

    /// Marshals a constructor request through a temporary wrapper bound to `evq` so child queue
    /// assignment is atomic with respect to concurrent reads on `wl_display`.
    ///
    /// # Safety
    /// `proxy` must be a live `wl_proxy*`, `evq` must belong to the same `wl_display`, and `args`
    /// must match `opcode`'s `WlMessage` signature with `child_interface` / `child_version`.
    #[inline]
    pub unsafe fn marshal_constructor(
        &self,
        proxy: *mut WlProxy,
        evq: *mut WlEventQueue,
        opcode: u32,
        child_interface: *const WlInterface,
        child_version: u32,
        args: *mut WlArgument,
    ) -> *mut WlProxy {
        // SAFETY: `proxy` and `evq` are live and share the same `wl_display`; `WL_MARSHAL_FLAG_DESTROY`
        // is never passed on a wrapper (`flags = 0`).
        unsafe {
            let wrapped = (self.wl_proxy_create_wrapper)(proxy.cast());
            if wrapped.is_null() {
                return ptr::null_mut();
            }
            (self.wl_proxy_set_queue)(wrapped, evq);
            let child = if let Some(marshal_flags) = self.wl_proxy_marshal_array_flags {
                marshal_flags(wrapped, opcode, child_interface, child_version, 0, args)
            } else {
                (self.wl_proxy_marshal_array_constructor_versioned)(
                    wrapped,
                    opcode,
                    args,
                    child_interface,
                    child_version,
                )
            };
            (self.wl_proxy_wrapper_destroy)(wrapped);
            child
        }
    }
}