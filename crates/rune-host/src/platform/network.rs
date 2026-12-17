//! Cross-platform network reachability monitor driving [`Cx::network_status`](crate::Cx::network_status)
//! and [`App::on_network_change`](crate::App::on_network_change).
//!
//! Pure classification and transition-deduplication helpers live here so every platform's mapping
//! compiles and is unit-tested on all host targets:
//! - **macOS & iOS** ([`apple`]): `Network.framework` `nw_path_monitor` on a dedicated serial GCD
//!   queue.
//! - **Windows** (`win32`): IP Helper `NotifyRouteChange2` / `NotifyIpInterfaceChange` +
//!   `GetBestInterfaceEx` / `GetIfEntry2` + dynamic `GetNetworkConnectivityHint`, deregistered
//!   synchronously via `CancelMibChangeNotify2` on `Drop`.
//! - **Linux** (`linux`): non-blocking `AF_NETLINK` (`NETLINK_ROUTE`) socket on a tiny background
//!   thread with a `pipe2` shutdown channel, probing `/proc/net/route`, `/proc/net/ipv6_route`,
//!   and `/sys/class/net/*`.
//! - **Android**: `ConnectivityManager.registerDefaultNetworkCallback` (`NetworkCapabilities`)
//!   decoded via [`decode_android_status`].
//! - **Web (`wasm32`)**: `navigator.onLine`, `online`/`offline`, and optional `navigator.connection`
//!   decoded via [`classify_web_status`].

#[cfg(target_vendor = "apple")]
#[doc(hidden)] pub mod apple;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod win32;

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

use crate::{NetworkKind, NetworkStatus};

/// Shared emitter handed to platform network watchers so updates from OS callbacks or background
/// threads wake the event loop with [`WakeEvent::NetworkStatus`](crate::window::WakeEvent::NetworkStatus).
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(
        target_vendor = "apple",
        target_os = "windows",
        target_os = "linux",
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub type NetworkEmit = Arc<dyn Fn(NetworkStatus) + Send + Sync>;

/// Bit 31 marks a populated atomic `NetworkStatus` slot (`0` means no platform sample yet).
const PACK_PRESENT: u32 = 1 << 31;
const PACK_ONLINE: u32 = 1 << 0;
const PACK_EXPENSIVE: u32 = 1 << 1;
const PACK_CONSTRAINED: u32 = 1 << 2;
const PACK_KIND_SHIFT: u32 = 4;
const PACK_KIND_MASK: u32 = 0xF;

/// Losslessly packs an `Option<NetworkStatus>` into a single `u32` for wait-free atomic sharing.
#[cfg(any(
    test, feature = "test-hooks",
    target_os = "macos",
    target_os = "windows",
    target_os = "linux",
))]
#[inline]
#[doc(hidden)] pub const fn pack_status(status: Option<NetworkStatus>) -> u32 {
    let Some(raw) = status else {
        return 0;
    };
    let clean = raw.sanitized();
    let kind_bits = match clean.kind {
        NetworkKind::Unknown => 0u32,
        NetworkKind::Offline => 1u32,
        NetworkKind::Wifi => 2u32,
        NetworkKind::Cellular => 3u32,
        NetworkKind::Wired => 4u32,
        NetworkKind::Other => 5u32,
        _ => 0u32,
    };
    let mut bits = PACK_PRESENT | (kind_bits << PACK_KIND_SHIFT);
    if clean.online {
        bits |= PACK_ONLINE;
    }
    if clean.expensive {
        bits |= PACK_EXPENSIVE;
    }
    if clean.constrained {
        bits |= PACK_CONSTRAINED;
    }
    bits
}

/// Unpacks a `u32` produced by `pack_status`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn unpack_status(bits: u32) -> Option<NetworkStatus> {
    if bits & PACK_PRESENT == 0 {
        return None;
    }
    let online = bits & PACK_ONLINE != 0;
    let expensive = bits & PACK_EXPENSIVE != 0;
    let constrained = bits & PACK_CONSTRAINED != 0;
    let kind = match (bits >> PACK_KIND_SHIFT) & PACK_KIND_MASK {
        1 => NetworkKind::Offline,
        2 => NetworkKind::Wifi,
        3 => NetworkKind::Cellular,
        4 => NetworkKind::Wired,
        5 => NetworkKind::Other,
        _ => NetworkKind::Unknown,
    };
    Some(NetworkStatus::new(online, expensive, constrained, kind))
}

/// Pure transition-deduplicating gate shared by every platform watcher so redundant OS
/// notifications never spam wakes or callbacks.
#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        target_vendor = "apple",
        target_os = "windows",
        target_os = "linux",
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct NetworkGate {
    #[doc(hidden)] pub last: Option<NetworkStatus>,
}

#[cfg_attr(
    not(any(
        test, feature = "test-hooks",
        target_vendor = "apple",
        target_os = "windows",
        target_os = "linux",
    )),
    allow(dead_code)
)]
impl NetworkGate {
    #[inline]
    #[doc(hidden)] pub const fn new() -> Self {
        Self { last: None }
    }

    /// Sanitizes `raw` and returns `Some(clean)` only on the first observation or when the
    /// canonical [`NetworkStatus`] actually changed.
    #[inline]
    #[doc(hidden)] pub fn observe(&mut self, raw: NetworkStatus) -> Option<NetworkStatus> {
        let clean = raw.sanitized();
        if self.last == Some(clean) {
            return None;
        }
        self.last = Some(clean);
        Some(clean)
    }
}

/// Apple `Network.framework` `nw_path_status_satisfied`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_vendor = "apple")), allow(dead_code))]
#[doc(hidden)] pub const NW_PATH_STATUS_SATISFIED: i32 = 1;
/// Apple `nw_interface_type_other`.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
#[doc(hidden)] pub const NW_INTERFACE_TYPE_OTHER: i32 = 0;
/// Apple `nw_interface_type_wifi`.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
#[doc(hidden)] pub const NW_INTERFACE_TYPE_WIFI: i32 = 1;
/// Apple `nw_interface_type_cellular`.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
#[doc(hidden)] pub const NW_INTERFACE_TYPE_CELLULAR: i32 = 2;
/// Apple `nw_interface_type_wired`.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
#[doc(hidden)] pub const NW_INTERFACE_TYPE_WIRED: i32 = 3;

/// Pure classifier mapping Apple `Network.framework` `nw_path_t` properties into [`NetworkStatus`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_vendor = "apple")), allow(dead_code))]
#[doc(hidden)] pub const fn classify_apple_path(
    status: i32,
    expensive: bool,
    constrained: bool,
    uses_wifi: bool,
    uses_cellular: bool,
    uses_wired: bool,
    uses_other: bool,
) -> NetworkStatus {
    if status != NW_PATH_STATUS_SATISFIED {
        return NetworkStatus::OFFLINE;
    }
    let kind = if uses_wired {
        NetworkKind::Wired
    } else if uses_wifi {
        NetworkKind::Wifi
    } else if uses_cellular {
        NetworkKind::Cellular
    } else if uses_other {
        NetworkKind::Other
    } else {
        NetworkKind::Unknown
    };
    NetworkStatus::new(true, expensive, constrained, kind)
}

/// Windows IP Helper `IF_TYPE_*` constants used by [`classify_windows_probe`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_IF_TYPE_ETHERNET_CSMACD: u32 = 6;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_IF_TYPE_FASTETHER: u32 = 62;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_IF_TYPE_FASTETHER_FX: u32 = 69;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_IF_TYPE_IEEE80211: u32 = 71;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_IF_TYPE_GIGABITETHERNET: u32 = 117;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_IF_TYPE_WWANPP: u32 = 243;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_IF_TYPE_WWANPP2: u32 = 244;

/// Windows `NL_NETWORK_CONNECTIVITY_LEVEL_HINT` / `COST_HINT` constants.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_CONNECTIVITY_LEVEL_NONE: i32 = 1;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_CONNECTIVITY_LEVEL_CONSTRAINED: i32 = 4;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_COST_FIXED: i32 = 2;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_COST_VARIABLE: i32 = 3;

/// Optional Windows 10 2004+ / Windows 11 `GetNetworkConnectivityHint` fields.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct WinConnectivityHint {
    #[doc(hidden)] pub level: i32,
    #[doc(hidden)] pub cost: i32,
    #[doc(hidden)] pub approaching_data_limit: bool,
    #[doc(hidden)] pub over_data_limit: bool,
    #[doc(hidden)] pub roaming: bool,
}

/// Pure classifier mapping Windows IP Helper interface + optional connectivity hint into
/// [`NetworkStatus`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const fn classify_windows_probe(
    has_route: bool,
    if_type: u32,
    oper_up: bool,
    media_connected: bool,
    hint: Option<WinConnectivityHint>,
) -> NetworkStatus {
    if let Some(h) = hint
        && h.level == WIN_CONNECTIVITY_LEVEL_NONE
    {
        return NetworkStatus::OFFLINE;
    }
    if !has_route || !oper_up || !media_connected || if_type == WIN_IF_TYPE_SOFTWARE_LOOPBACK {
        return NetworkStatus::OFFLINE;
    }
    let kind = match if_type {
        WIN_IF_TYPE_IEEE80211 => NetworkKind::Wifi,
        WIN_IF_TYPE_WWANPP | WIN_IF_TYPE_WWANPP2 => NetworkKind::Cellular,
        WIN_IF_TYPE_ETHERNET_CSMACD
        | WIN_IF_TYPE_FASTETHER
        | WIN_IF_TYPE_FASTETHER_FX
        | WIN_IF_TYPE_GIGABITETHERNET => NetworkKind::Wired,
        _ => NetworkKind::Other,
    };
    let (hint_expensive, constrained) = match hint {
        Some(h) => (
            h.cost == WIN_COST_FIXED || h.cost == WIN_COST_VARIABLE || h.roaming,
            h.over_data_limit
                || h.approaching_data_limit
                || h.level == WIN_CONNECTIVITY_LEVEL_CONSTRAINED,
        ),
        None => (false, false),
    };
    let expensive = matches!(kind, NetworkKind::Cellular) || hint_expensive;
    NetworkStatus::new(true, expensive, constrained, kind)
}

/// Linux interface metadata collected from `/sys/class/net/<iface>/`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct LinuxIfaceInfo {
    #[doc(hidden)] pub name: String,
    #[doc(hidden)] pub operstate: String,
    #[doc(hidden)] pub carrier: Option<bool>,
    #[doc(hidden)] pub arp_type: Option<u32>,
    #[doc(hidden)] pub has_wireless: bool,
    #[doc(hidden)] pub devtype: Option<String>,
    #[doc(hidden)] pub has_device: bool,
}

#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
const LINUX_ARPHRD_ETHER: u32 = 1;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
const LINUX_ARPHRD_LOOPBACK: u32 = 772;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
const LINUX_RTF_UP: u32 = 0x1;

/// Parses `/proc/net/route` and returns non-loopback interface names with an active IPv4 default
/// route (`Destination == 00000000`, `RTF_UP`), ordered by route metric ascending.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub fn parse_proc_net_route(text: &str) -> Vec<String> {
    let mut routes: Vec<(u32, String)> = Vec::new();
    for line in text.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let (Some(iface), Some(dest), Some(_gateway), Some(flags_hex)) =
            (cols.next(), cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        if iface == "lo" || dest != "00000000" {
            continue;
        }
        let Ok(flags) = u32::from_str_radix(flags_hex, 16) else {
            continue;
        };
        if flags & LINUX_RTF_UP == 0 {
            continue;
        }
        // Columns: 0=Iface 1=Dest 2=Gw 3=Flags 4=RefCnt 5=Use 6=Metric
        let metric = cols
            .nth(2)
            .and_then(|m| m.parse::<u32>().ok())
            .unwrap_or(u32::MAX);
        routes.push((metric, iface.to_owned()));
    }
    rune_core::sort::sort_by_u64_key_stable(&mut routes, |(metric, _)| u64::from(*metric));
    routes.into_iter().map(|(_, iface)| iface).collect()
}

/// Parses `/proc/net/ipv6_route` and returns non-loopback interface names with an active IPv6
/// default route (`dest == 0..0`, `prefix_len == 00`, `RTF_UP`), ordered by metric ascending.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub fn parse_proc_net_ipv6_route(text: &str) -> Vec<String> {
    let mut routes: Vec<(u32, String)> = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        let dest = cols[0];
        let prefix = cols[1];
        let metric_hex = cols[5];
        let flags_hex = cols[8];
        let iface = cols[9];
        if iface == "lo" || dest != "00000000000000000000000000000000" || prefix != "00" {
            continue;
        }
        let Ok(flags) = u32::from_str_radix(flags_hex, 16) else {
            continue;
        };
        if flags & LINUX_RTF_UP == 0 {
            continue;
        }
        let metric = u32::from_str_radix(metric_hex, 16).unwrap_or(u32::MAX);
        routes.push((metric, iface.to_owned()));
    }
    rune_core::sort::sort_by_u64_key_stable(&mut routes, |(metric, _)| u64::from(*metric));
    routes.into_iter().map(|(_, iface)| iface).collect()
}

#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
fn linux_iface_is_loopback(iface: &LinuxIfaceInfo) -> bool {
    iface.name == "lo" || iface.arp_type == Some(LINUX_ARPHRD_LOOPBACK)
}

#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
fn linux_iface_is_usable(iface: &LinuxIfaceInfo) -> bool {
    if linux_iface_is_loopback(iface) {
        return false;
    }
    match iface.operstate.as_str() {
        "up" => iface.carrier != Some(false),
        // TUN/WireGuard/point-to-point interfaces often report "unknown" while carrying traffic.
        "unknown" => iface.carrier == Some(true),
        _ => false,
    }
}

/// Classifies a single Linux network interface's [`NetworkKind`] from sysfs metadata.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub fn classify_linux_iface_kind(iface: &LinuxIfaceInfo) -> NetworkKind {
    if linux_iface_is_loopback(iface) {
        return NetworkKind::Offline;
    }
    let devtype = iface.devtype.as_deref().unwrap_or("");
    if iface.has_wireless || devtype.eq_ignore_ascii_case("wlan") {
        return NetworkKind::Wifi;
    }
    if devtype.eq_ignore_ascii_case("wwan")
        || iface.name.starts_with("wwan")
        || iface.name.starts_with("rmnet")
        || iface.name.starts_with("cdc-wdm")
        || iface.name.starts_with("ccmni")
    {
        return NetworkKind::Cellular;
    }
    if iface.arp_type == Some(LINUX_ARPHRD_ETHER)
        && (iface.has_device || iface.name.starts_with("eth") || iface.name.starts_with("en"))
        && !devtype.eq_ignore_ascii_case("bridge")
        && !devtype.eq_ignore_ascii_case("vlan")
    {
        return NetworkKind::Wired;
    }
    NetworkKind::Other
}

/// Pure classifier combining Linux routing tables and `/sys/class/net/*` metadata into a
/// canonical [`NetworkStatus`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub fn classify_linux_snapshot(
    routes_v4: &str,
    routes_v6: &str,
    ifaces: &[LinuxIfaceInfo],
) -> NetworkStatus {
    let mut default_ifaces = parse_proc_net_route(routes_v4);
    default_ifaces.extend(parse_proc_net_ipv6_route(routes_v6));

    // Prefer the lowest-metric default-route interface that is currently up/usable.
    for name in &default_ifaces {
        if let Some(info) = ifaces.iter().find(|i| i.name == *name) {
            if linux_iface_is_usable(info) {
                let kind = classify_linux_iface_kind(info);
                let expensive = matches!(kind, NetworkKind::Cellular);
                return NetworkStatus::new(true, expensive, false, kind);
            }
        } else if name != "lo" {
            return NetworkStatus::online_with(NetworkKind::Unknown);
        }
    }

    // If a default route existed only on interfaces that are down, we are offline.
    if !default_ifaces.is_empty() {
        return NetworkStatus::OFFLINE;
    }

    // When routing tables were empty/unreadable (e.g. restricted sandbox), fall back to usable
    // non-loopback physical interfaces in `/sys/class/net`.
    if routes_v4.trim().is_empty() && routes_v6.trim().is_empty() {
        for info in ifaces {
            if linux_iface_is_usable(info) {
                let kind = classify_linux_iface_kind(info);
                let expensive = matches!(kind, NetworkKind::Cellular);
                return NetworkStatus::new(true, expensive, false, kind);
            }
        }
    }

    NetworkStatus::OFFLINE
}

/// Wire codes sent by Android `RuneView.kt` into `nativeNetworkStatus(Z, Z, Z, I)`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const ANDROID_KIND_UNKNOWN: i32 = 0;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "android")), allow(dead_code))]
#[doc(hidden)] pub const ANDROID_KIND_OFFLINE: i32 = 1;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "android")), allow(dead_code))]
#[doc(hidden)] pub const ANDROID_KIND_WIFI: i32 = 2;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "android")), allow(dead_code))]
#[doc(hidden)] pub const ANDROID_KIND_CELLULAR: i32 = 3;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "android")), allow(dead_code))]
#[doc(hidden)] pub const ANDROID_KIND_WIRED: i32 = 4;
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "android")), allow(dead_code))]
#[doc(hidden)] pub const ANDROID_KIND_OTHER: i32 = 5;

/// Decodes an Android `ConnectivityManager` callback payload into a canonical [`NetworkStatus`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "android")), allow(dead_code))]
#[doc(hidden)] pub const fn decode_android_status(
    online: bool,
    expensive: bool,
    constrained: bool,
    kind_code: i32,
) -> NetworkStatus {
    let kind = match kind_code {
        ANDROID_KIND_OFFLINE => NetworkKind::Offline,
        ANDROID_KIND_WIFI => NetworkKind::Wifi,
        ANDROID_KIND_CELLULAR => NetworkKind::Cellular,
        ANDROID_KIND_WIRED => NetworkKind::Wired,
        ANDROID_KIND_OTHER => NetworkKind::Other,
        _ => NetworkKind::Unknown,
    };
    NetworkStatus::new(online, expensive, constrained, kind)
}

/// Classifies browser `navigator.onLine` + optional `navigator.connection.{type, saveData}` into
/// a canonical [`NetworkStatus`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_arch = "wasm32")), allow(dead_code))]
#[doc(hidden)] pub fn classify_web_status(
    online: bool,
    connection_type: Option<&str>,
    save_data: bool,
) -> NetworkStatus {
    if !online {
        return NetworkStatus::OFFLINE;
    }
    let kind = match connection_type
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("wifi") => NetworkKind::Wifi,
        Some("cellular") => NetworkKind::Cellular,
        Some("ethernet") => NetworkKind::Wired,
        Some("none") => return NetworkStatus::OFFLINE,
        Some("bluetooth" | "wimax" | "other") => NetworkKind::Other,
        _ => NetworkKind::Unknown,
    };
    let expensive = matches!(kind, NetworkKind::Cellular);
    NetworkStatus::new(true, expensive, save_data, kind)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[allow(dead_code)] // Variants own RAII platform monitors for their Drop impls.
#[doc(hidden)] pub enum PlatformNetworkWatch {
    #[default]
    None,
    #[cfg(target_os = "macos")]
    MacOS(apple::AppleNetworkWatch),
    #[cfg(target_os = "windows")]
    Win32(win32::Win32NetworkWatch),
    #[cfg(target_os = "linux")]
    Linux(linux::LinuxNetworkWatch),
}

/// Desktop event-loop subsystem owning the platform network reachability monitor.
///
/// Starts lazily when at least one live host registers [`App::on_network_change`](crate::App::on_network_change)
/// or commits a view that reads [`Cx::network_status`](crate::Cx::network_status), caches the
/// latest observed status atomically for newly opened hosts, and tears down cleanly when no live
/// host watches network status or when the event loop exits.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[doc(hidden)] pub struct NetworkWatch {
    #[doc(hidden)] pub started: bool,
    #[doc(hidden)] pub latest: Arc<AtomicU32>,
    #[doc(hidden)] pub platform: PlatformNetworkWatch,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl NetworkWatch {
    /// Returns the most recent OS-reported [`NetworkStatus`], if the monitor has reported one.
    #[inline]
    #[doc(hidden)] pub fn latest(&self) -> Option<NetworkStatus> {
        unpack_status(self.latest.load(Ordering::Acquire))
    }

    /// Starts the platform monitor once any live host wants network status, or tears it down if
    /// no live host remains that listens for network changes.
    #[doc(hidden)] pub fn sync(
        &mut self,
        hosts: &[Option<Box<dyn crate::window::AnyHost>>],
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
        let needed = hosts
            .iter()
            .flatten()
            .any(|h| !h.finished() && h.wants_network_watch());
        if !needed {
            self.shutdown();
            return;
        }
        if self.started {
            return;
        }
        self.started = true;
        self.start_platform(proxy);
    }

    fn start_platform(
        &mut self,
        _proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
        #[cfg(target_os = "macos")]
        {
            let wake_proxy = _proxy.clone();
            let latest = Arc::clone(&self.latest);
            let emit: NetworkEmit = Arc::new(move |status| {
                latest.store(pack_status(Some(status)), Ordering::Release);
                if wake_proxy
                    .send_event(crate::window::WakeEvent::NetworkStatus(status))
                    .is_err()
                {
                    // Event loop already closed.
                }
            });
            if let Some(watch) = apple::AppleNetworkWatch::new(emit) {
                self.platform = PlatformNetworkWatch::MacOS(watch);
            }
        }
        #[cfg(target_os = "windows")]
        {
            let wake_proxy = _proxy.clone();
            let latest = Arc::clone(&self.latest);
            let emit: NetworkEmit = Arc::new(move |status| {
                latest.store(pack_status(Some(status)), Ordering::Release);
                if wake_proxy
                    .send_event(crate::window::WakeEvent::NetworkStatus(status))
                    .is_err()
                {
                    // Event loop already closed.
                }
            });
            if let Some(watch) = win32::Win32NetworkWatch::new(emit) {
                self.platform = PlatformNetworkWatch::Win32(watch);
            }
        }
        #[cfg(target_os = "linux")]
        {
            let wake_proxy = _proxy.clone();
            let latest = Arc::clone(&self.latest);
            let emit: NetworkEmit = Arc::new(move |status| {
                latest.store(pack_status(Some(status)), Ordering::Release);
                if wake_proxy
                    .send_event(crate::window::WakeEvent::NetworkStatus(status))
                    .is_err()
                {
                    // Event loop already closed.
                }
            });
            if let Some(watch) = linux::LinuxNetworkWatch::new(emit) {
                self.platform = PlatformNetworkWatch::Linux(watch);
            }
        }
    }

    /// Tears down the platform monitor cleanly before the event loop closes.
    #[doc(hidden)] pub fn shutdown(&mut self) {
        self.platform = PlatformNetworkWatch::None;
        self.started = false;
        self.latest.store(0, Ordering::Release);
    }
}
