//! macOS & iOS network reachability monitor backed by Apple's `Network.framework`
//! (`nw_path_monitor_create` / `nw_path_monitor_set_update_handler`) on a dedicated serial GCD
//! queue. Pure C FFI against system `Network.framework` and `libSystem` (`libdispatch`).

#![allow(unsafe_code)]

use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use rune_objc::RcBlock;

use super::{
    NW_INTERFACE_TYPE_CELLULAR, NW_INTERFACE_TYPE_OTHER, NW_INTERFACE_TYPE_WIFI,
    NW_INTERFACE_TYPE_WIRED, NetworkEmit, NetworkGate, classify_apple_path,
};

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
}

#[link(name = "Network", kind = "framework")]
unsafe extern "C" {
    fn nw_path_monitor_create() -> *mut c_void;
    fn nw_path_monitor_set_queue(monitor: *mut c_void, queue: *mut c_void);
    fn nw_path_monitor_set_update_handler(monitor: *mut c_void, handler: *const c_void);
    fn nw_path_monitor_start(monitor: *mut c_void);
    fn nw_path_monitor_cancel(monitor: *mut c_void);
    fn nw_retain(object: *mut c_void) -> *mut c_void;
    fn nw_release(object: *mut c_void);

    fn nw_path_get_status(path: *mut c_void) -> i32;
    fn nw_path_is_equal(path: *mut c_void, other_path: *mut c_void) -> bool;
    fn nw_path_is_expensive(path: *mut c_void) -> bool;
    fn nw_path_is_constrained(path: *mut c_void) -> bool;
    fn nw_path_uses_interface_type(path: *mut c_void, interface_type: i32) -> bool;
}

/// Active Apple `Network.framework` path monitor. Cancels and releases the monitor and serial
/// dispatch queue cleanly on `Drop`.
#[doc(hidden)] pub struct AppleNetworkWatch {
    monitor: *mut c_void,
    queue: *mut c_void,
    alive: Arc<AtomicBool>,
    _block: RcBlock<dyn Fn(*mut c_void)>,
}

impl AppleNetworkWatch {
    /// Creates and starts an `nw_path_monitor` forwarding deduplicated [`NetworkStatus`] updates
    /// to `emit`. Returns `None` if the OS refuses to allocate the queue or monitor.
    #[doc(hidden)] pub fn new(emit: NetworkEmit) -> Option<Self> {
        // SAFETY: `c"dev.rune.network-monitor"` is a valid NUL-terminated label and `NULL` selects
        // a serial dispatch queue (`DISPATCH_QUEUE_SERIAL`).
        let queue = unsafe { dispatch_queue_create(c"dev.rune.network-monitor".as_ptr(), ptr::null()) };
        if queue.is_null() {
            return None;
        }
        // SAFETY: `nw_path_monitor_create` allocates a new default path monitor watching all
        // network interface types.
        let monitor = unsafe { nw_path_monitor_create() };
        if monitor.is_null() {
            // SAFETY: `queue` is a valid non-null dispatch queue we own.
            unsafe { dispatch_release(queue) };
            return None;
        }

        let alive = Arc::new(AtomicBool::new(true));
        let cb_alive = Arc::clone(&alive);
        struct RetainedPath(*mut c_void);
        // SAFETY: `nw_path_t` is an immutable Network.framework object with atomic refcounting.
        unsafe impl Send for RetainedPath {}
        impl Drop for RetainedPath {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: `self.0` was retained with `nw_retain` and is released once here.
                    unsafe { nw_release(self.0) };
                }
            }
        }
        let state = Mutex::new((NetworkGate::new(), Option::<RetainedPath>::None));
        let block = RcBlock::new(move |path: *mut c_void| {
            if path.is_null() || !cb_alive.load(Ordering::Acquire) {
                return;
            }
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: `path` is a live `nw_path_t` handed to the update handler by
                // Network.framework for the duration of this callback.
                let (status, expensive, constrained, wifi, cellular, wired, other) = unsafe {
                    (
                        nw_path_get_status(path),
                        nw_path_is_expensive(path),
                        nw_path_is_constrained(path),
                        nw_path_uses_interface_type(path, NW_INTERFACE_TYPE_WIFI),
                        nw_path_uses_interface_type(path, NW_INTERFACE_TYPE_CELLULAR),
                        nw_path_uses_interface_type(path, NW_INTERFACE_TYPE_WIRED),
                        nw_path_uses_interface_type(path, NW_INTERFACE_TYPE_OTHER),
                    )
                };
                let next = classify_apple_path(
                    status,
                    expensive,
                    constrained,
                    wifi,
                    cellular,
                    wired,
                    other,
                );
                let transition = {
                    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    let (ref mut gate, ref mut prev_path) = *guard;
                    // SAFETY: `path` and `p.0` are live non-null `nw_path_t` objects.
                    let path_changed = prev_path
                        .as_ref()
                        .is_none_or(|p| !unsafe { nw_path_is_equal(path, p.0) });
                    let out = gate.observe_with_changed(next, path_changed);
                    if out.is_some() {
                        // SAFETY: `path` is a live `nw_path_t`; `nw_retain` yields an owned +1 ref.
                        *prev_path = Some(RetainedPath(unsafe { nw_retain(path) }));
                    }
                    out
                };
                if let Some(changed) = transition
                    && cb_alive.load(Ordering::Acquire)
                {
                    emit(changed);
                }
            }))
            .is_err()
            {
                eprintln!("rune: Apple network path monitor callback panicked");
            }
        });

        // SAFETY: `monitor` and `queue` are live objects created above, and `RcBlock::as_ptr`
        // points to a valid Objective-C/C block that Network.framework copies (`Block_copy`) and
        // retains until cancellation completes.
        unsafe {
            nw_path_monitor_set_queue(monitor, queue);
            nw_path_monitor_set_update_handler(monitor, RcBlock::as_ptr(&block).cast::<c_void>());
            nw_path_monitor_start(monitor);
        }

        Some(Self {
            monitor,
            queue,
            alive,
            _block: block,
        })
    }
}

impl Drop for AppleNetworkWatch {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        // SAFETY: `self.monitor` and `self.queue` were successfully created and started in `new`.
        // `nw_path_monitor_cancel` stops further callbacks and releases Network.framework's
        // internal block copy; `nw_release` and `dispatch_release` drop our ownership references.
        unsafe {
            nw_path_monitor_cancel(self.monitor);
            nw_release(self.monitor);
            dispatch_release(self.queue);
        }
    }
}
