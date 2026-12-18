//! Windows network reachability monitor backed by IP Helper (`NotifyRouteChange2`,
//! `NotifyIpInterfaceChange`, `CancelMibChangeNotify2`, `GetBestInterfaceEx`, `GetIfEntry2`, and
//! dynamically resolved `GetNetworkConnectivityHint` on Windows 10 2004+ / Windows 11).

#![allow(unsafe_code)]

use core::mem::{offset_of, size_of};
use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::ptr;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use rune_win32::Win32::Foundation::{HANDLE, NO_ERROR, WIN32_ERROR};
use rune_win32::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, FreeMibTable, GetBestInterfaceEx, GetBestRoute2, GetIfEntry2,
    GetUnicastIpAddressTable, MIB_IF_ROW2, MIB_IPFORWARD_ROW2, MIB_IPINTERFACE_ROW,
    MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW, MIB_UNICASTIPADDRESS_TABLE,
    NotifyIpInterfaceChange, NotifyRouteChange2, NotifyUnicastIpAddressChange,
};
use rune_win32::Win32::NetworkManagement::Ndis::{IfOperStatusUp, MediaConnectStateConnected};
use rune_win32::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, NL_NETWORK_CONNECTIVITY_HINT, SOCKADDR, SOCKADDR_IN,
    SOCKADDR_IN6, SOCKADDR_INET,
};
use rune_win32::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

use crate::NetworkStatus;

use super::{
    NetworkEmit, NetworkGate, WinConnectivityHint, classify_windows_probe, fingerprint_active_path,
};

const IP_DAD_STATE_PREFERRED: i32 = 4;

const _: () = {
    assert!(size_of::<MIB_UNICASTIPADDRESS_ROW>() == 80);
    assert!(offset_of!(MIB_UNICASTIPADDRESS_ROW, InterfaceLuid) == 32);
    assert!(offset_of!(MIB_UNICASTIPADDRESS_ROW, InterfaceIndex) == 40);
    assert!(offset_of!(MIB_UNICASTIPADDRESS_ROW, DadState) == 64);
    assert!(offset_of!(MIB_UNICASTIPADDRESS_ROW, CreationTimeStamp) == 72);
    assert!(offset_of!(MIB_UNICASTIPADDRESS_TABLE, Table) == 8);
};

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

fn sockaddr_inet_to_ip(addr: &SOCKADDR_INET) -> Option<IpAddr> {
    // SAFETY: `si_family` is the common leading `ADDRESS_FAMILY` discriminant of both union arms.
    match unsafe { addr.si_family } {
        AF_INET => {
            // SAFETY: `si_family == AF_INET` guarantees `Ipv4` is the active union arm.
            let raw = unsafe { addr.Ipv4.sin_addr.S_un.S_addr };
            Some(IpAddr::V4(Ipv4Addr::from(raw.to_ne_bytes())))
        }
        AF_INET6 => {
            // SAFETY: `si_family == AF_INET6` guarantees `Ipv6` is the active union arm.
            let bytes = unsafe { addr.Ipv6.sin6_addr.u.Byte };
            Some(IpAddr::V6(Ipv6Addr::from(bytes)))
        }
        _ => None,
    }
}

fn best_route_next_hop(if_index: u32, dest: &SOCKADDR_INET) -> Option<IpAddr> {
    let mut route = MIB_IPFORWARD_ROW2::default();
    let mut src = SOCKADDR_INET::default();
    // SAFETY: `dest`, `route`, and `src` are valid initialized structs for `GetBestRoute2`.
    let rc = unsafe {
        GetBestRoute2(ptr::null(), if_index, ptr::null(), dest, 0, &mut route, &mut src)
    };
    if rc != NO_ERROR || route.InterfaceIndex != if_index {
        return None;
    }
    sockaddr_inet_to_ip(&route.NextHop)
}

fn collect_unicast_addrs(if_index: u32) -> Vec<IpAddr> {
    struct TableGuard(*mut MIB_UNICASTIPADDRESS_TABLE);
    impl Drop for TableGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` came from `GetUnicastIpAddressTable` and is freed once.
                unsafe { FreeMibTable(self.0.cast()) };
            }
        }
    }
    let mut table: *mut MIB_UNICASTIPADDRESS_TABLE = ptr::null_mut();
    // SAFETY: `table` is a valid writable out pointer for `GetUnicastIpAddressTable`.
    if unsafe { GetUnicastIpAddressTable(AF_UNSPEC, &mut table) } != NO_ERROR || table.is_null() {
        return Vec::new();
    }
    let _guard = TableGuard(table);
    // SAFETY: `table` is valid and starts with `NumEntries` followed by that many contiguous rows.
    let count = unsafe { (*table).NumEntries as usize };
    // SAFETY: `Table` is the trailing flexible array member of `MIB_UNICASTIPADDRESS_TABLE`.
    let base = unsafe { (*table).Table.as_ptr() };
    let mut addrs = Vec::new();
    for i in 0..count {
        // SAFETY: `i < NumEntries`, so `base.add(i)` stays within the allocation from IP Helper.
        let row = unsafe { &*base.add(i) };
        if row.InterfaceIndex != if_index || row.DadState != IP_DAD_STATE_PREFERRED {
            continue;
        }
        if let Some(ip) = sockaddr_inet_to_ip(&row.Address) {
            addrs.push(ip);
        }
    }
    addrs
}

fn probe_windows_network() -> (NetworkStatus, u64) {
    let hint = query_connectivity_hint();
    let Some(if_index) = best_interface_index() else {
        return (classify_windows_probe(false, 0, false, false, hint), 0);
    };
    let mut row = MIB_IF_ROW2::default();
    row.InterfaceIndex = if_index;
    // SAFETY: `row` is zero-initialized with `InterfaceIndex` set; `GetIfEntry2` fills the row.
    if unsafe { GetIfEntry2(&mut row) } != NO_ERROR {
        return (classify_windows_probe(false, 0, false, false, hint), 0);
    }
    let status = classify_windows_probe(
        true,
        row.Type,
        row.OperStatus == IfOperStatusUp,
        row.MediaConnectState == MediaConnectStateConnected,
        hint,
    );
    if !status.is_online() {
        return (status, 0);
    }
    let mut addr4 = SOCKADDR_IN::default();
    addr4.sin_family = AF_INET;
    addr4.sin_addr.S_un.S_addr = u32::from_ne_bytes([1, 1, 1, 1]);
    let mut dest4 = SOCKADDR_INET::default();
    dest4.Ipv4 = addr4;
    let mut addr6 = SOCKADDR_IN6::default();
    addr6.sin6_family = AF_INET6;
    addr6.sin6_addr.u.Byte =
        [0x26, 0x06, 0x47, 0x00, 0x47, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0x11, 0x11];
    let mut dest6 = SOCKADDR_INET::default();
    dest6.Ipv6 = addr6;
    let mut gw_bufs: Vec<Vec<u8>> = Vec::with_capacity(2);
    for gw in [best_route_next_hop(if_index, &dest4), best_route_next_hop(if_index, &dest6)]
        .into_iter()
        .flatten()
    {
        match gw {
            IpAddr::V4(v4) => {
                let mut b = Vec::with_capacity(5);
                b.push(4);
                b.extend_from_slice(&v4.octets());
                gw_bufs.push(b);
            }
            IpAddr::V6(v6) => {
                let mut b = Vec::with_capacity(17);
                b.push(6);
                b.extend_from_slice(&v6.octets());
                gw_bufs.push(b);
            }
        }
    }
    let gw_refs: Vec<&[u8]> = gw_bufs.iter().map(Vec::as_slice).collect();
    let addrs = collect_unicast_addrs(if_index);
    let fp = fingerprint_active_path(&if_index.to_le_bytes(), &gw_refs, &addrs);
    (status, fp)
}

struct PublishState {
    gate: NetworkGate,
    latest_gen: u64,
}

#[doc(hidden)] pub struct WatchContext {
    alive: AtomicBool,
    probe_gen: AtomicU64,
    publish: Mutex<PublishState>,
    emit: NetworkEmit,
}

impl WatchContext {
    fn refresh(&self) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        // Capture a monotonic generation before probing so concurrent callbacks cannot publish
        // stale snapshots out of order.
        let current_gen = self
            .probe_gen
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let (next, fp) = probe_windows_network();
        let mut state = self.publish.lock().unwrap_or_else(|e| e.into_inner());
        if !self.alive.load(Ordering::Acquire) || current_gen < state.latest_gen {
            return;
        }
        state.latest_gen = current_gen;
        if let Some(changed) = state.gate.observe_path(next, fp) {
            // Hold `publish` across `emit` so `latest_packed` / `WakeEvent` order matches
            // `latest_gen` (`emit` only stores atomics and posts to the event-loop proxy).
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

unsafe extern "system" fn on_unicast_change(
    caller_context: *const c_void,
    _row: *const MIB_UNICASTIPADDRESS_ROW,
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
        eprintln!("rune: Windows unicast-address callback panicked");
    }
}

/// Active Windows IP Helper network change monitor. Deregisters all notification handles
/// synchronously via `CancelMibChangeNotify2` on `Drop` before reclaiming callback state
/// (leaking the allocation if any cancellation fails so a still-registered callback cannot UAF).
#[doc(hidden)] pub struct Win32NetworkWatch {
    route_handle: HANDLE,
    iface_handle: HANDLE,
    unicast_handle: HANDLE,
    ctx: *mut WatchContext,
}

impl Win32NetworkWatch {
    #[doc(hidden)] pub fn new(emit: NetworkEmit) -> Option<Self> {
        let ctx = Box::into_raw(Box::new(WatchContext {
            alive: AtomicBool::new(true),
            probe_gen: AtomicU64::new(0),
            publish: Mutex::new(PublishState {
                gate: NetworkGate::new(),
                latest_gen: 0,
            }),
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

        let mut unicast_handle: HANDLE = ptr::null_mut();
        // SAFETY: `on_unicast_change` has the required `PUNICAST_IPADDRESS_CHANGE_CALLBACK` ABI,
        // `ctx` stays valid until `CancelMibChangeNotify2` finishes, and `unicast_handle` is writable.
        let unicast_ok = unsafe {
            NotifyUnicastIpAddressChange(
                AF_UNSPEC,
                Some(on_unicast_change),
                ctx.cast::<c_void>(),
                false,
                &mut unicast_handle,
            )
        } == NO_ERROR;

        if !route_ok && !iface_ok && !unicast_ok {
            // SAFETY: No callback registered, so `ctx` has no external references.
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
            unicast_handle: if unicast_ok { unicast_handle } else { ptr::null_mut() },
            ctx,
        })
    }
}

impl Drop for Win32NetworkWatch {
    fn drop(&mut self) {
        // SAFETY: `self.ctx` is valid until reclaimed below.
        unsafe { (&*self.ctx).alive.store(false, Ordering::Release) };
        let mut all_cancelled = true;
        for handle in [self.route_handle, self.iface_handle, self.unicast_handle] {
            if !handle.is_null() {
                // SAFETY: `handle` was returned by `NotifyRouteChange2`,
                // `NotifyIpInterfaceChange`, or `NotifyUnicastIpAddressChange`. When it returns
                // `NO_ERROR`, `CancelMibChangeNotify2` deregisters it and blocks until any
                // in-flight callback returns.
                if unsafe { CancelMibChangeNotify2(handle) } != NO_ERROR {
                    all_cancelled = false;
                }
            }
        }
        if all_cancelled {
            // SAFETY: Every registered handle returned `NO_ERROR` from `CancelMibChangeNotify2`,
            // so all callbacks have drained and `self.ctx` has no remaining external references.
            drop(unsafe { Box::from_raw(self.ctx) });
        }
        // If any `CancelMibChangeNotify2` failed, leave the `Box::into_raw` allocation leaked
        // (without reconstructing a `Box`, so we never alias an in-flight `&WatchContext`).
        // `alive` is already `false`, so any still-registered callback exits immediately without
        // risking a use-after-free.
    }
}
