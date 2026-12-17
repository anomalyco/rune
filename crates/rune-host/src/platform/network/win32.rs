//! Windows network reachability monitor backed by IP Helper (`NotifyRouteChange2`,
//! `NotifyIpInterfaceChange`, `CancelMibChangeNotify2`, `GetBestInterfaceEx`, `GetIfEntry2`, and
//! dynamically resolved `GetNetworkConnectivityHint` on Windows 10 2004+ / Windows 11).

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use rune_win32::Win32::Foundation::{HANDLE, NO_ERROR, WIN32_ERROR};
use rune_win32::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, GetBestInterfaceEx, GetIfEntry2, MIB_IF_ROW2, MIB_IPFORWARD_ROW2,
    MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, NotifyIpInterfaceChange, NotifyRouteChange2,
};
use rune_win32::Win32::NetworkManagement::Ndis::{IfOperStatusUp, MediaConnectStateConnected};
use rune_win32::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, NL_NETWORK_CONNECTIVITY_HINT, SOCKADDR, SOCKADDR_IN,
    SOCKADDR_IN6,
};
use rune_win32::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

use crate::NetworkStatus;

use super::{NetworkEmit, NetworkGate, WinConnectivityHint, classify_windows_probe};

type GetHintFn = unsafe extern "system" fn(*mut NL_NETWORK_CONNECTIVITY_HINT) -> WIN32_ERROR;

fn load_get_connectivity_hint() -> Option<GetHintFn> {
    static FN_PTR: OnceLock<Option<usize>> = OnceLock::new();
    let addr = *FN_PTR.get_or_init(|| {
        // SAFETY: `iphlpapi.dll` is already loaded by our direct links to `NotifyRouteChange2` /
        // `GetBestInterfaceEx`. Both strings are valid NUL-terminated ASCII literals.
        let module = unsafe { GetModuleHandleA(c"iphlpapi.dll".as_ptr().cast()) };
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is a live `HMODULE` for `iphlpapi.dll`.
        let proc = unsafe {
            GetProcAddress(
                module,
                c"GetNetworkConnectivityHint".as_ptr().cast(),
            )
        }?;
        Some(proc as usize)
    });
    // SAFETY: `GetNetworkConnectivityHint` in `iphlpapi.dll` matches `GetHintFn` ABI.
    addr.map(|p| unsafe { std::mem::transmute::<usize, GetHintFn>(p) })
}

fn query_connectivity_hint() -> Option<WinConnectivityHint> {
    let get_hint = load_get_connectivity_hint()?;
    let mut raw = NL_NETWORK_CONNECTIVITY_HINT::default();
    // SAFETY: `raw` is a valid writable `NL_NETWORK_CONNECTIVITY_HINT`.
    let rc = unsafe { get_hint(&mut raw) };
    if rc != NO_ERROR {
        return None;
    }
    Some(WinConnectivityHint {
        level: raw.ConnectivityLevel,
        cost: raw.ConnectivityCost,
        approaching_data_limit: raw.ApproachingDataLimit,
        over_data_limit: raw.OverDataLimit,
        roaming: raw.Roaming,
    })
}

fn best_interface_index() -> Option<u32> {
    // Probe IPv4 route first (1.1.1.1), then IPv6 route (2606:4700:4700::1111) for IPv6-only hosts.
    let mut addr4 = SOCKADDR_IN::default();
    addr4.sin_family = AF_INET;
    addr4.sin_addr.S_un.S_addr = u32::from_ne_bytes([1, 1, 1, 1]);
    let mut idx = 0u32;
    // SAFETY: `addr4` is a valid initialized `SOCKADDR_IN` with `AF_INET`; `GetBestInterfaceEx`
    // reads the family and IPv4 destination address and writes the winning interface index to `idx`.
    if unsafe { GetBestInterfaceEx((&raw const addr4).cast::<SOCKADDR>(), &mut idx) } == NO_ERROR
        && idx != 0
    {
        return Some(idx);
    }

    let mut addr6 = SOCKADDR_IN6::default();
    addr6.sin6_family = AF_INET6;
    addr6.sin6_addr.u.Byte = [
        0x26, 0x06, 0x47, 0x00, 0x47, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0x11, 0x11,
    ];
    // SAFETY: `addr6` is a valid initialized `SOCKADDR_IN6` with `AF_INET6`.
    if unsafe { GetBestInterfaceEx((&raw const addr6).cast::<SOCKADDR>(), &mut idx) } == NO_ERROR
        && idx != 0
    {
        return Some(idx);
    }
    None
}

fn probe_windows_network() -> NetworkStatus {
    let hint = query_connectivity_hint();
    let Some(if_index) = best_interface_index() else {
        return classify_windows_probe(false, 0, false, false, hint);
    };
    let mut row = MIB_IF_ROW2::default();
    row.InterfaceIndex = if_index;
    // SAFETY: `row` is zero-initialized with `InterfaceIndex` set; `GetIfEntry2` fills the row.
    if unsafe { GetIfEntry2(&mut row) } != NO_ERROR {
        return classify_windows_probe(false, 0, false, false, hint);
    }
    classify_windows_probe(
        true,
        row.Type,
        row.OperStatus == IfOperStatusUp,
        row.MediaConnectState == MediaConnectStateConnected,
        hint,
    )
}

#[doc(hidden)] pub struct WatchContext {
    alive: AtomicBool,
    gate: Mutex<NetworkGate>,
    emit: NetworkEmit,
}

impl WatchContext {
    fn refresh(&self) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        let next = probe_windows_network();
        let transition = {
            let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
            gate.observe(next)
        };
        if let Some(changed) = transition
            && self.alive.load(Ordering::Acquire)
        {
            (self.emit)(changed);
        }
    }
}

unsafe extern "system" fn on_route_change(
    caller_context: *const c_void,
    _row: *const MIB_IPFORWARD_ROW2,
    _notification_type: MIB_NOTIFICATION_TYPE,
) {
    if caller_context.is_null() {
        return;
    }
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `caller_context` is the live `Box<WatchContext>` kept alive until
        // `CancelMibChangeNotify2` completes in `Win32NetworkWatch::drop`.
        let ctx = unsafe { &*caller_context.cast::<WatchContext>() };
        ctx.refresh();
    }))
    .is_err()
    {
        eprintln!("rune: Windows route-change callback panicked");
    }
}

unsafe extern "system" fn on_interface_change(
    caller_context: *const c_void,
    _row: *const MIB_IPINTERFACE_ROW,
    _notification_type: MIB_NOTIFICATION_TYPE,
) {
    if caller_context.is_null() {
        return;
    }
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `caller_context` is the live `Box<WatchContext>` kept alive until
        // `CancelMibChangeNotify2` completes in `Win32NetworkWatch::drop`.
        let ctx = unsafe { &*caller_context.cast::<WatchContext>() };
        ctx.refresh();
    }))
    .is_err()
    {
        eprintln!("rune: Windows interface-change callback panicked");
    }
}

/// Active Windows IP Helper network change monitor. Deregisters both notification handles
/// synchronously via `CancelMibChangeNotify2` on `Drop` before reclaiming callback state.
#[doc(hidden)] pub struct Win32NetworkWatch {
    route_handle: HANDLE,
    iface_handle: HANDLE,
    ctx: *mut WatchContext,
}

impl Win32NetworkWatch {
    #[doc(hidden)] pub fn new(emit: NetworkEmit) -> Option<Self> {
        let ctx = Box::into_raw(Box::new(WatchContext {
            alive: AtomicBool::new(true),
            gate: Mutex::new(NetworkGate::new()),
            emit,
        }));

        let mut route_handle: HANDLE = ptr::null_mut();
        // SAFETY: `on_route_change` has the required `PIPFORWARD_CHANGE_CALLBACK` ABI, `ctx` stays
        // valid until `CancelMibChangeNotify2` finishes, and `route_handle` is a valid out pointer.
        let route_ok = unsafe {
            NotifyRouteChange2(
                AF_UNSPEC,
                Some(on_route_change),
                ctx.cast::<c_void>(),
                false,
                &mut route_handle,
            )
        } == NO_ERROR;

        let mut iface_handle: HANDLE = ptr::null_mut();
        // SAFETY: `on_interface_change` has the required `PIPINTERFACE_CHANGE_CALLBACK` ABI, `ctx`
        // stays valid until `CancelMibChangeNotify2` finishes, and `iface_handle` is a valid out pointer.
        let iface_ok = unsafe {
            NotifyIpInterfaceChange(
                AF_UNSPEC,
                Some(on_interface_change),
                ctx.cast::<c_void>(),
                false,
                &mut iface_handle,
            )
        } == NO_ERROR;

        if !route_ok && !iface_ok {
            // SAFETY: Neither callback registered, so `ctx` has no external references.
            let owned = unsafe { Box::from_raw(ctx) };
            drop(owned);
            return None;
        }

        // Emit the initial connectivity snapshot immediately so callers know the starting state.
        // SAFETY: `ctx` is live and owned by `Self`.
        unsafe { (&*ctx).refresh() };

        Some(Self {
            route_handle: if route_ok { route_handle } else { ptr::null_mut() },
            iface_handle: if iface_ok { iface_handle } else { ptr::null_mut() },
            ctx,
        })
    }
}

impl Drop for Win32NetworkWatch {
    fn drop(&mut self) {
        // SAFETY: `self.ctx` is valid until reclaimed below.
        unsafe { (&*self.ctx).alive.store(false, Ordering::Release) };
        if !self.route_handle.is_null() {
            // SAFETY: `self.route_handle` came from `NotifyRouteChange2`; `CancelMibChangeNotify2`
            // deregisters it and blocks until any in-flight callback returns.
            let rc = unsafe { CancelMibChangeNotify2(self.route_handle) };
            debug_assert_eq!(rc, NO_ERROR);
        }
        if !self.iface_handle.is_null() {
            // SAFETY: `self.iface_handle` came from `NotifyIpInterfaceChange`;
            // `CancelMibChangeNotify2` deregisters it and blocks until any in-flight callback returns.
            let rc = unsafe { CancelMibChangeNotify2(self.iface_handle) };
            debug_assert_eq!(rc, NO_ERROR);
        }
        // SAFETY: Both notification handles have been cancelled and drained; no callbacks can
        // touch `self.ctx` anymore.
        let owned = unsafe { Box::from_raw(self.ctx) };
        drop(owned);
    }
}
