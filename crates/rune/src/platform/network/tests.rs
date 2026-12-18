//! Unit tests for cross-platform network classification, transition deduplication, atomic status
//! packing, and platform payload decoders.

use crate::{NetworkKind, NetworkStatus};

use super::{
    ANDROID_KIND_CELLULAR, ANDROID_KIND_OFFLINE, ANDROID_KIND_OTHER, ANDROID_KIND_UNKNOWN,
    ANDROID_KIND_WIFI, ANDROID_KIND_WIRED, LinuxIfaceInfo, NW_PATH_STATUS_SATISFIED, NetworkGate,
    WIN_CONNECTIVITY_LEVEL_CONSTRAINED, WIN_CONNECTIVITY_LEVEL_NONE, WIN_COST_FIXED,
    WIN_COST_VARIABLE, WIN_IF_TYPE_ETHERNET_CSMACD, WIN_IF_TYPE_IEEE80211,
    WIN_IF_TYPE_SOFTWARE_LOOPBACK, WIN_IF_TYPE_WWANPP, WinConnectivityHint, classify_apple_path,
    classify_linux_iface_kind, classify_linux_snapshot, classify_web_status,
    SNAPSHOT_GEN_MASK, classify_linux_active_path, classify_windows_probe, decode_android_status,
    fingerprint_active_path, is_trackable_unicast, pack_snapshot, pack_status,
    parse_proc_net_ipv6_route, parse_proc_net_route, unpack_snapshot, unpack_status,
};

#[test]
fn atomic_pack_roundtrips_all_canonical_states() {
    assert_eq!(unpack_status(pack_status(None)), None);
    let cases = [
        NetworkStatus::UNKNOWN,
        NetworkStatus::OFFLINE,
        NetworkStatus::online_with(NetworkKind::Wifi),
        NetworkStatus::online_with(NetworkKind::Wired),
        NetworkStatus::online_with(NetworkKind::Other),
        NetworkStatus::new(true, true, false, NetworkKind::Cellular),
        NetworkStatus::new(true, false, true, NetworkKind::Wifi),
        NetworkStatus::new(true, true, true, NetworkKind::Cellular),
    ];
    for status in cases {
        let bits = pack_status(Some(status));
        assert_ne!(bits, 0);
        assert_eq!(unpack_status(bits), Some(status));
    }
}

#[test]
fn network_gate_deduplicates_identical_and_non_canonical_updates() {
    let mut gate = NetworkGate::new();
    let wifi = NetworkStatus::online_with(NetworkKind::Wifi);
    assert_eq!(gate.observe(wifi), Some(wifi));
    assert_eq!(gate.observe(wifi), None);

    assert_eq!(gate.observe(NetworkStatus::OFFLINE), Some(NetworkStatus::OFFLINE));
    let mut dirty_offline = NetworkStatus::new(false, true, true, NetworkKind::Cellular);
    assert_eq!(dirty_offline, NetworkStatus::OFFLINE);
    dirty_offline.expensive = true;
    dirty_offline.constrained = true;
    dirty_offline.kind = NetworkKind::Cellular;
    assert_eq!(
        gate.observe(dirty_offline),
        None,
        "non-canonical offline state must sanitize and deduplicate"
    );

    let cell = NetworkStatus::new(true, true, true, NetworkKind::Cellular);
    assert_eq!(gate.observe(cell), Some(cell));
    assert_eq!(gate.observe(cell), None);
}

#[test]
fn apple_path_classifier_maps_status_flags_and_transport_priority() {
    // Unsatisfied / invalid / satisfiable -> OFFLINE.
    assert_eq!(
        classify_apple_path(0, true, true, true, false, false, false),
        NetworkStatus::OFFLINE
    );
    assert_eq!(
        classify_apple_path(2, false, false, true, false, false, false),
        NetworkStatus::OFFLINE
    );
    assert_eq!(
        classify_apple_path(3, false, false, false, true, false, false),
        NetworkStatus::OFFLINE
    );

    // Satisfied wired takes precedence over VPN/other.
    assert_eq!(
        classify_apple_path(NW_PATH_STATUS_SATISFIED, false, false, false, false, true, true),
        NetworkStatus::online_with(NetworkKind::Wired)
    );
    // Satisfied Wi-Fi with Low Data Mode -> constrained Wifi.
    assert_eq!(
        classify_apple_path(NW_PATH_STATUS_SATISFIED, false, true, true, false, false, true),
        NetworkStatus::new(true, false, true, NetworkKind::Wifi)
    );
    // Satisfied cellular -> expensive Cellular.
    assert_eq!(
        classify_apple_path(NW_PATH_STATUS_SATISFIED, true, false, false, true, false, false),
        NetworkStatus::new(true, true, false, NetworkKind::Cellular)
    );
    // Satisfied other-only -> Other.
    assert_eq!(
        classify_apple_path(NW_PATH_STATUS_SATISFIED, false, false, false, false, false, true),
        NetworkStatus::online_with(NetworkKind::Other)
    );
    // Satisfied with no reported interface flag -> Unknown.
    assert_eq!(
        classify_apple_path(NW_PATH_STATUS_SATISFIED, false, false, false, false, false, false),
        NetworkStatus::UNKNOWN
    );
}

#[test]
fn windows_probe_classifier_handles_routes_interfaces_and_cost_hints() {
    assert_eq!(
        classify_windows_probe(false, WIN_IF_TYPE_IEEE80211, true, true, None),
        NetworkStatus::OFFLINE
    );
    assert_eq!(
        classify_windows_probe(true, WIN_IF_TYPE_SOFTWARE_LOOPBACK, true, true, None),
        NetworkStatus::OFFLINE
    );
    assert_eq!(
        classify_windows_probe(true, WIN_IF_TYPE_ETHERNET_CSMACD, false, true, None),
        NetworkStatus::OFFLINE
    );
    assert_eq!(
        classify_windows_probe(true, WIN_IF_TYPE_ETHERNET_CSMACD, true, false, None),
        NetworkStatus::OFFLINE
    );
    assert_eq!(
        classify_windows_probe(true, WIN_IF_TYPE_ETHERNET_CSMACD, true, true, None),
        NetworkStatus::online_with(NetworkKind::Wired)
    );
    assert_eq!(
        classify_windows_probe(true, WIN_IF_TYPE_WWANPP, true, true, None),
        NetworkStatus::new(true, true, false, NetworkKind::Cellular)
    );

    // Windows connectivity hint overrides to OFFLINE when level == None.
    assert_eq!(
        classify_windows_probe(
            true,
            WIN_IF_TYPE_IEEE80211,
            true,
            true,
            Some(WinConnectivityHint {
                level: WIN_CONNECTIVITY_LEVEL_NONE,
                ..WinConnectivityHint::default()
            })
        ),
        NetworkStatus::OFFLINE
    );

    // Fixed/Variable metered Wi-Fi with over_data_limit sets expensive + constrained.
    assert_eq!(
        classify_windows_probe(
            true,
            WIN_IF_TYPE_IEEE80211,
            true,
            true,
            Some(WinConnectivityHint {
                level: 3,
                cost: WIN_COST_FIXED,
                approaching_data_limit: false,
                over_data_limit: true,
                roaming: false,
            })
        ),
        NetworkStatus::new(true, true, true, NetworkKind::Wifi)
    );

    // Constrained internet access (captive portal) sets constrained.
    assert_eq!(
        classify_windows_probe(
            true,
            WIN_IF_TYPE_IEEE80211,
            true,
            true,
            Some(WinConnectivityHint {
                level: WIN_CONNECTIVITY_LEVEL_CONSTRAINED,
                cost: WIN_COST_VARIABLE,
                approaching_data_limit: false,
                over_data_limit: false,
                roaming: false,
            })
        ),
        NetworkStatus::new(true, true, true, NetworkKind::Wifi)
    );
}

#[test]
fn linux_route_and_sysfs_classifier_picks_lowest_metric_usable_iface() {
    let routes_v4 = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
wlan0\t00000000\t0100A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
enp3s0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0
enp3s0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0
";
    assert_eq!(parse_proc_net_route(routes_v4), vec!["enp3s0", "wlan0"]);

    let ifaces = vec![
        LinuxIfaceInfo {
            name: "lo".into(),
            operstate: "unknown".into(),
            carrier: Some(true),
            arp_type: Some(772),
            has_wireless: false,
            devtype: None,
            has_device: false,
        },
        LinuxIfaceInfo {
            name: "enp3s0".into(),
            operstate: "up".into(),
            carrier: Some(true),
            arp_type: Some(1),
            has_wireless: false,
            devtype: None,
            has_device: true,
        },
        LinuxIfaceInfo {
            name: "wlan0".into(),
            operstate: "up".into(),
            carrier: Some(true),
            arp_type: Some(1),
            has_wireless: true,
            devtype: Some("wlan".into()),
            has_device: true,
        },
    ];
    assert_eq!(classify_linux_iface_kind(&ifaces[0]), NetworkKind::Offline);
    assert_eq!(classify_linux_iface_kind(&ifaces[1]), NetworkKind::Wired);
    assert_eq!(classify_linux_iface_kind(&ifaces[2]), NetworkKind::Wifi);

    assert_eq!(
        classify_linux_snapshot(routes_v4, "", &ifaces),
        NetworkStatus::online_with(NetworkKind::Wired)
    );

    // If wired is down, falls through to next default route (wlan0).
    let mut eth_down = ifaces.clone();
    eth_down[1].operstate = "down".into();
    assert_eq!(
        classify_linux_snapshot(routes_v4, "", &eth_down),
        NetworkStatus::online_with(NetworkKind::Wifi)
    );

    // IPv6-only cellular default route.
    let routes_v6 = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000064 00000001 00000000 00000003 wwan0\n";
    assert_eq!(parse_proc_net_ipv6_route(routes_v6), vec!["wwan0"]);
    let wwan_ifaces = vec![LinuxIfaceInfo {
        name: "wwan0".into(),
        operstate: "up".into(),
        carrier: Some(true),
        arp_type: Some(65534),
        has_wireless: false,
        devtype: Some("wwan".into()),
        has_device: true,
    }];
    assert_eq!(
        classify_linux_snapshot("", routes_v6, &wwan_ifaces),
        NetworkStatus::new(true, true, false, NetworkKind::Cellular)
    );

    // No default routes and only loopback -> OFFLINE.
    let only_lo = vec![ifaces[0].clone()];
    assert_eq!(classify_linux_snapshot("", "", &only_lo), NetworkStatus::OFFLINE);
}

#[test]
fn android_and_web_decoders_map_all_transports_and_flags() {
    assert_eq!(
        decode_android_status(false, true, true, ANDROID_KIND_WIFI),
        NetworkStatus::OFFLINE
    );
    assert_eq!(
        decode_android_status(true, false, false, ANDROID_KIND_WIFI),
        NetworkStatus::online_with(NetworkKind::Wifi)
    );
    assert_eq!(
        decode_android_status(true, true, true, ANDROID_KIND_CELLULAR),
        NetworkStatus::new(true, true, true, NetworkKind::Cellular)
    );
    assert_eq!(
        decode_android_status(true, false, false, ANDROID_KIND_WIRED),
        NetworkStatus::online_with(NetworkKind::Wired)
    );
    assert_eq!(
        decode_android_status(true, false, false, ANDROID_KIND_OTHER),
        NetworkStatus::online_with(NetworkKind::Other)
    );
    assert_eq!(
        decode_android_status(true, false, false, ANDROID_KIND_OFFLINE),
        NetworkStatus::UNKNOWN
    );
    assert_eq!(
        decode_android_status(true, false, false, ANDROID_KIND_UNKNOWN),
        NetworkStatus::UNKNOWN
    );

    assert_eq!(
        classify_web_status(false, Some("wifi"), true),
        NetworkStatus::OFFLINE
    );
    assert_eq!(
        classify_web_status(true, Some("none"), false),
        NetworkStatus::OFFLINE
    );
    assert_eq!(
        classify_web_status(true, Some("wifi"), false),
        NetworkStatus::online_with(NetworkKind::Wifi)
    );
    assert_eq!(
        classify_web_status(true, Some("cellular"), true),
        NetworkStatus::new(true, true, true, NetworkKind::Cellular)
    );
    assert_eq!(
        classify_web_status(true, Some("ethernet"), false),
        NetworkStatus::online_with(NetworkKind::Wired)
    );
    assert_eq!(
        classify_web_status(true, Some("bluetooth"), false),
        NetworkStatus::online_with(NetworkKind::Other)
    );
    assert_eq!(
        classify_web_status(true, None, true),
        NetworkStatus::new(true, false, true, NetworkKind::Unknown)
    );
}
#[test]
fn ios_machine_deduplicates_and_replays_network_status_on_attach() {
    use crate::platform::ios::machine::{Effect, Event, State, step};

    let mut state = State::default();
    let offline = NetworkStatus::OFFLINE;

    // Before surface attach, records status and emits SetNetworkStatus without starting link.
    let fx: Vec<_> = step(&mut state, Event::NetworkStatusChanged(offline)).into_iter().collect();
    assert_eq!(fx, vec![Effect::SetNetworkStatus(offline)]);
    // Duplicate transition is suppressed.
    assert!(step(&mut state, Event::NetworkStatusChanged(offline)).is_empty());

    // Attaching the surface replays the latest stored network status.
    let attached: Vec<_> = step(
        &mut state,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    )
    .into_iter()
    .collect();
    assert!(attached.contains(&Effect::SetNetworkStatus(offline)));

    // Transition while attached emits SetNetworkStatus and starts/keeps display link running.
    let wifi = NetworkStatus::online_with(NetworkKind::Wifi);
    let next: Vec<_> = step(&mut state, Event::NetworkStatusChanged(wifi)).into_iter().collect();
    assert!(next.contains(&Effect::SetNetworkStatus(wifi)));
    assert!(step(&mut state, Event::NetworkStatusChanged(wifi)).is_empty());
    let roamed: Vec<_> = step(&mut state, Event::NetworkPathChanged).into_iter().collect();
    assert!(roamed.contains(&Effect::NetworkPathChanged));
}

#[test]
fn android_machine_deduplicates_and_replays_network_status_on_surface_created() {
    use crate::platform::android::machine::{Effect, Event, State, step};

    let mut state = State::default();
    let cell = NetworkStatus::new(true, true, false, NetworkKind::Cellular);

    let fx: Vec<_> = step(&mut state, Event::NetworkStatusChanged(cell)).into_iter().collect();
    assert_eq!(fx, vec![Effect::SetNetworkStatus(cell)]);
    assert!(step(&mut state, Event::NetworkStatusChanged(cell)).is_empty());

    let created: Vec<_> = step(
        &mut state,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    )
    .into_iter()
    .collect();
    assert!(created.contains(&Effect::SetNetworkStatus(cell)));
    let roamed: Vec<_> = step(&mut state, Event::NetworkPathChanged).into_iter().collect();
    assert!(roamed.contains(&Effect::NetworkPathChanged));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn network_watch_shutdown_is_idempotent_and_clears_cached_status() {
    let mut watch = super::NetworkWatch::default();
    assert_eq!(watch.latest(), None);
    watch.latest.store(
        pack_status(Some(NetworkStatus::online_with(NetworkKind::Wifi))),
        std::sync::atomic::Ordering::Release,
    );
    assert_eq!(watch.latest(), Some(NetworkStatus::online_with(NetworkKind::Wifi)));
    watch.shutdown();
    assert_eq!(watch.latest(), None);
    watch.shutdown();
    assert_eq!(watch.latest(), None);
    assert_eq!(watch.latest_snapshot(), None);
}

#[test]
fn packed_snapshot_roundtrips_status_and_generation() {
    assert_eq!(unpack_snapshot(0), None);
    for status in [
        NetworkStatus::UNKNOWN,
        NetworkStatus::OFFLINE,
        NetworkStatus::online_with(NetworkKind::Wifi),
        NetworkStatus::online_with(NetworkKind::Wired),
        NetworkStatus::new(true, true, true, NetworkKind::Cellular),
    ] {
        for watch_gen in [0u64, 1, 42, SNAPSHOT_GEN_MASK] {
            assert_eq!(unpack_snapshot(pack_snapshot(status, watch_gen)), Some((status, watch_gen)));
        }
    }
}

#[test]
fn network_gate_emits_same_kind_online_path_changes_only_when_changed() {
    let mut gate = NetworkGate::new();
    let wifi = NetworkStatus::online_with(NetworkKind::Wifi);
    assert_eq!(gate.observe_path(wifi, 100), Some(wifi));
    assert_eq!(gate.observe_path(wifi, 100), None);
    assert_eq!(gate.observe_path(wifi, 200), Some(wifi));
    assert_eq!(gate.observe_path(wifi, 200), None);
    // Offline collapses fingerprints so repeated offline ticks never spam.
    assert_eq!(gate.observe_path(NetworkStatus::OFFLINE, 300), Some(NetworkStatus::OFFLINE));
    assert_eq!(gate.observe_path(NetworkStatus::OFFLINE, 400), None);

    let mut apple_gate = NetworkGate::new();
    assert_eq!(apple_gate.observe_with_changed(wifi, false), Some(wifi));
    assert_eq!(apple_gate.observe_with_changed(wifi, false), None);
    assert_eq!(apple_gate.observe_with_changed(wifi, true), Some(wifi));
    assert_eq!(apple_gate.observe_with_changed(NetworkStatus::OFFLINE, true), Some(NetworkStatus::OFFLINE));
    assert_eq!(apple_gate.observe_with_changed(NetworkStatus::OFFLINE, true), None);
}

#[test]
fn active_path_fingerprint_ignores_order_duplicates_and_non_trackable_ips() {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    assert!(!is_trackable_unicast(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert!(!is_trackable_unicast(IpAddr::V4(Ipv4Addr::new(169, 254, 1, 2))));
    assert!(!is_trackable_unicast(IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 1, 2, 3, 4))));
    assert!(is_trackable_unicast(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))));
    assert!(is_trackable_unicast(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1))));

    let v4 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10));
    let v6 = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1));
    let ll = IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 9));
    let fp_a = fingerprint_active_path(b"wlan0", &[b"4:0101A8C0", b"6:FE80"], &[v4, v6, ll]);
    let fp_b = fingerprint_active_path(b"wlan0", &[b"6:FE80", b"4:0101A8C0", b"4:0101A8C0"], &[v6, v4, v4]);
    assert_eq!(fp_a, fp_b);
    assert_ne!(fp_a, fingerprint_active_path(b"wlan1", &[b"4:0101A8C0", b"6:FE80"], &[v4, v6]));
    assert_ne!(fp_a, fingerprint_active_path(b"wlan0", &[b"4:0201A8C0", b"6:FE80"], &[v4, v6]));
    assert_ne!(fp_a, fingerprint_active_path(b"wlan0", &[b"4:0101A8C0", b"6:FE80"], &[IpAddr::V4(Ipv4Addr::new(192, 168, 1, 11)), v6]));

    let routes_v4 = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\nwlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\ndocker0\t000011AC\t00000000\t0001\t0\t0\t0\n";
    let ifaces = [LinuxIfaceInfo {
        name: "wlan0".into(),
        operstate: "up".into(),
        carrier: Some(true),
        arp_type: Some(1),
        has_wireless: true,
        devtype: Some("wlan".into()),
        has_device: true,
    }];
    let (status, iface, gws) = classify_linux_active_path(routes_v4, "", &ifaces);
    assert_eq!(status, NetworkStatus::online_with(NetworkKind::Wifi));
    assert_eq!(iface.as_deref(), Some("wlan0"));
    assert_eq!(gws, ["4:0101A8C0"]);
}

#[test]
fn linux_active_path_picks_winning_default_gateway_per_family() {
    use std::net::{IpAddr, Ipv4Addr};

    let ifaces = [LinuxIfaceInfo {
        name: "wlan0".into(),
        operstate: "up".into(),
        carrier: Some(true),
        arp_type: Some(1),
        has_wireless: true,
        devtype: Some("wlan".into()),
        has_device: true,
    }];
    let wifi = NetworkStatus::online_with(NetworkKind::Wifi);
    let addrs = [IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))];
    let header = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\n";
    let fp_of = |v4: &str, v6: &str| {
        let (status, iface, gws) = classify_linux_active_path(v4, v6, &ifaces);
        assert_eq!(status, wifi);
        assert_eq!(iface.as_deref(), Some("wlan0"));
        let gw_refs: Vec<&[u8]> = gws.iter().map(String::as_bytes).collect();
        let fp = fingerprint_active_path(b"wlan0", &gw_refs, &addrs);
        (gws, fp)
    };

    let mut gate = NetworkGate::new();
    let v4_single = format!("{header}wlan0\t00000000\t0101A8C0\t0003\t0\t0\t100\n");
    let (gws1, fp1) = fp_of(&v4_single, "");
    assert_eq!(gws1, ["4:0101A8C0"]);
    assert_eq!(gate.observe_path(wifi, fp1), Some(wifi));

    // (a) Adding a higher-metric backup IPv4 gateway must not change the fingerprint or fire.
    let v4_with_backup = format!(
        "{header}\
wlan0\t00000000\t0101A8C0\t0003\t0\t0\t100\n\
wlan0\t00000000\t0201A8C0\t0003\t0\t0\t600\n"
    );
    let (gws2, fp2) = fp_of(&v4_with_backup, "");
    assert_eq!(gws2, ["4:0101A8C0"]);
    assert_eq!(fp2, fp1);
    assert_eq!(gate.observe_path(wifi, fp2), None);

    // (b) Lowering the backup IPv4 gateway metric below the active gateway fires a transition.
    let v4_promoted = format!(
        "{header}\
wlan0\t00000000\t0101A8C0\t0003\t0\t0\t100\n\
wlan0\t00000000\t0201A8C0\t0003\t0\t0\t50\n"
    );
    let (gws3, fp3) = fp_of(&v4_promoted, "");
    assert_eq!(gws3, ["4:0201A8C0"]);
    assert_ne!(fp3, fp1);
    assert_eq!(gate.observe_path(wifi, fp3), Some(wifi));

    // Equal-metric gateways tie-break deterministically by gateway address regardless of row order.
    let v4_tie_a = format!(
        "{header}\
wlan0\t00000000\t0201A8C0\t0003\t0\t0\t100\n\
wlan0\t00000000\t0101A8C0\t0003\t0\t0\t100\n"
    );
    let v4_tie_b = format!(
        "{header}\
wlan0\t00000000\t0101A8C0\t0003\t0\t0\t100\n\
wlan0\t00000000\t0201A8C0\t0003\t0\t0\t100\n"
    );
    assert_eq!(fp_of(&v4_tie_a, "").0, ["4:0101A8C0"]);
    assert_eq!(fp_of(&v4_tie_b, "").0, ["4:0101A8C0"]);

    // IPv6 independently selects only its winning (lowest-metric, address-tie-broken) gateway.
    let v6_single = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000064 00000001 00000000 00000003 wlan0\n";
    let (gws_v6_1, fp_v6_1) = fp_of(&v4_promoted, v6_single);
    assert_eq!(
        gws_v6_1,
        ["4:0201A8C0", "6:FE800000000000000000000000000001"]
    );
    assert_eq!(gate.observe_path(wifi, fp_v6_1), Some(wifi));

    let v6_backup = concat!(
        "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000064 00000001 00000000 00000003 wlan0\n",
        "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000002 00000200 00000001 00000000 00000003 wlan0\n",
    );
    let (gws_v6_2, fp_v6_2) = fp_of(&v4_promoted, v6_backup);
    assert_eq!(gws_v6_2, gws_v6_1);
    assert_eq!(fp_v6_2, fp_v6_1);
    assert_eq!(gate.observe_path(wifi, fp_v6_2), None);

    let v6_promoted = concat!(
        "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000064 00000001 00000000 00000003 wlan0\n",
        "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000002 00000020 00000001 00000000 00000003 wlan0\n",
    );
    let (gws_v6_3, fp_v6_3) = fp_of(&v4_promoted, v6_promoted);
    assert_eq!(
        gws_v6_3,
        ["4:0201A8C0", "6:FE800000000000000000000000000002"]
    );
    assert_ne!(fp_v6_3, fp_v6_1);
    assert_eq!(gate.observe_path(wifi, fp_v6_3), Some(wifi));
}
