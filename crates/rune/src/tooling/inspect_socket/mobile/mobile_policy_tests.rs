use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use crate::platform::android::stack::inspect::AndroidIntentEndpointSlot;

use super::super::TOOLING_DISABLED_ERROR;
use super::super::transport::InspectServer;
use super::super::transport::loopback::{
    LoopbackEndpoint, MAX_ABSTRACT_SOCKET_NAME_BYTES, is_strict_loopback, parse_loopback_endpoint,
    resolve_mobile_inspect_endpoint,
};

#[test]
fn loopback_endpoint_enforces_strict_loopback_and_rejects_wildcard_or_remote() {
    assert!(is_strict_loopback(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert!(is_strict_loopback(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    assert!(!is_strict_loopback(IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
    assert!(!is_strict_loopback(IpAddr::V6(Ipv6Addr::UNSPECIFIED)));
    assert!(!is_strict_loopback(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2))));
    assert!(!is_strict_loopback(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5))));
    assert!(!is_strict_loopback(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));

    assert_eq!(
        parse_loopback_endpoint("127.0.0.1:9222").expect("ipv4 loopback"),
        LoopbackEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 9222)))
    );
    assert_eq!(
        parse_loopback_endpoint("tcp://127.0.0.1:0").expect("tcp:// ipv4 loopback"),
        LoopbackEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)))
    );
    assert_eq!(
        parse_loopback_endpoint("[::1]:9222").expect("ipv6 loopback"),
        LoopbackEndpoint::Tcp(SocketAddr::from((Ipv6Addr::LOCALHOST, 9222)))
    );
    assert_eq!(
        parse_loopback_endpoint("tcp://[::1]:9222").expect("tcp:// ipv6 loopback"),
        LoopbackEndpoint::Tcp(SocketAddr::from((Ipv6Addr::LOCALHOST, 9222)))
    );
    assert_eq!(
        parse_loopback_endpoint("localabstract:rune-inspect_1.0:dev").expect("abstract unix"),
        LoopbackEndpoint::AbstractUnix("rune-inspect_1.0:dev".to_owned())
    );

    let oversized_abstract = format!(
        "localabstract:{}",
        "a".repeat(MAX_ABSTRACT_SOCKET_NAME_BYTES + 1)
    );
    for rejected in [
        "",
        "0.0.0.0:9222",
        "tcp://0.0.0.0:9222",
        "[::]:9222",
        "tcp://[::]:9222",
        "192.168.1.42:9222",
        "10.0.0.2:9222",
        "8.8.8.8:9222",
        "127.0.0.2:9222",
        "localhost:9222",
        "example.com:9222",
        "http://127.0.0.1:9222",
        "127.0.0.1:9222/path",
        " 127.0.0.1:9222",
        "127.0.0.1:9222\n",
        "127.0.0.1:9222\0",
        "localabstract:",
        "localabstract:foo/bar",
        "localabstract:foo\\bar",
        "localabstract:bad space",
        oversized_abstract.as_str(),
    ] {
        assert!(
            parse_loopback_endpoint(rejected).is_err(),
            "non-loopback or invalid endpoint must be rejected: {rejected:?}"
        );
    }

    // Defense-in-depth: even a manually constructed non-loopback LoopbackEndpoint::Tcp is refused.
    let bad = LoopbackEndpoint::Tcp(SocketAddr::from(([0, 0, 0, 0], 0)));
    let err = InspectServer::bind_loopback(&bad, true, Arc::new(|| {}))
        .err()
        .expect("0.0.0.0 bind must be refused");
    assert!(err.contains("loopback"), "unexpected error: {err}");
}

#[test]
fn mobile_inspect_activation_is_strictly_opt_in_and_refused_without_tooling() {
    // Release builds without tooling never bind, even if explicit/intent/env are set.
    assert_eq!(
        resolve_mobile_inspect_endpoint(false, None, None, None).expect("unset ok"),
        None
    );
    for (exp, intent, env) in [
        (Some("127.0.0.1:9222"), None, None),
        (None, Some("localabstract:rune-inspect"), None),
        (None, None, Some("tcp://127.0.0.1:9222")),
    ] {
        let err = resolve_mobile_inspect_endpoint(false, exp, intent, env)
            .expect_err("release without tooling must refuse opt-in endpoint");
        assert_eq!(err, TOOLING_DISABLED_ERROR);
    }
    let ep = parse_loopback_endpoint("127.0.0.1:0").expect("valid loopback");
    assert_eq!(
        InspectServer::bind_loopback(&ep, false, Arc::new(|| {}))
            .err()
            .as_deref(),
        Some(TOOLING_DISABLED_ERROR)
    );

    // Debug/tooling builds NEVER bind by default when no opt-in source is supplied.
    assert_eq!(
        resolve_mobile_inspect_endpoint(true, None, None, None).expect("default off"),
        None
    );
    assert_eq!(
        resolve_mobile_inspect_endpoint(true, None, Some(""), Some("")).expect("empty off"),
        None
    );

    // Precedence: explicit App::inspect_socket > Android Intent extra > RUNE_INSPECT_SOCKET.
    assert_eq!(
        resolve_mobile_inspect_endpoint(
            true,
            Some("127.0.0.1:9222"),
            Some("localabstract:intent"),
            Some("tcp://127.0.0.1:9333"),
        )
        .expect("explicit wins"),
        Some(LoopbackEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 9222))))
    );
    assert_eq!(
        resolve_mobile_inspect_endpoint(
            true,
            None,
            Some("localabstract:intent"),
            Some("tcp://127.0.0.1:9333"),
        )
        .expect("intent beats env"),
        Some(LoopbackEndpoint::AbstractUnix("intent".to_owned()))
    );
    assert_eq!(
        resolve_mobile_inspect_endpoint(true, None, None, Some("tcp://127.0.0.1:9333"))
            .expect("env fallback"),
        Some(LoopbackEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 9333))))
    );
}

#[test]
fn android_intent_endpoint_is_consumed_once_and_cleared_on_host_destroy() {
    let mut slot = AndroidIntentEndpointSlot::new();
    let mut host1_intent: Option<String> = None;
    let mut host2_intent: Option<String> = None;

    // 1. Staged intent before host init is consumed once into host1 and never leaks to host2.
    slot.stage(Some("127.0.0.1:9421".to_owned()));
    slot.consume_into(&mut host1_intent);
    assert_eq!(host1_intent.as_deref(), Some("127.0.0.1:9421"));
    assert_eq!(
        resolve_mobile_inspect_endpoint(true, None, host1_intent.as_deref(), None)
            .expect("host1 endpoint resolves"),
        Some(LoopbackEndpoint::Tcp(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            9421,
        ))),
    );

    // Detach/reattach keeps host1_intent on the same host, while a second host sees nothing.
    slot.consume_into(&mut host2_intent);
    assert_eq!(host2_intent, None);
    assert_eq!(
        resolve_mobile_inspect_endpoint(true, None, host2_intent.as_deref(), None)
            .expect("host2 stays opted out"),
        None,
    );

    // 2. Active host assignment clears any stale staged value; host destroy clears both.
    slot.stage(Some("127.0.0.1:9422".to_owned()));
    slot.assign_active(&mut host1_intent, Some("localabstract:rune-test".to_owned()));
    assert_eq!(host1_intent.as_deref(), Some("localabstract:rune-test"));
    slot.clear_on_destroy(&mut host1_intent);
    assert_eq!(host1_intent, None);

    slot.consume_into(&mut host2_intent);
    assert_eq!(host2_intent, None);

    // 3. Staged intent abandoned before consumption is also cleared when the host is destroyed.
    slot.stage(Some("127.0.0.1:9423".to_owned()));
    slot.clear_on_destroy(&mut host1_intent);
    slot.consume_into(&mut host2_intent);
    assert_eq!(host2_intent, None);
    assert_eq!(
        resolve_mobile_inspect_endpoint(true, None, host2_intent.as_deref(), None)
            .expect("subsequent host never reopens stale listener"),
        None,
    );

    // 4. Blank strings normalize to None rather than staging an empty endpoint.
    slot.stage(Some(String::new()));
    slot.consume_into(&mut host2_intent);
    assert_eq!(host2_intent, None);
    slot.assign_active(&mut host2_intent, Some(String::new()));
    assert_eq!(host2_intent, None);
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
#[test]
fn abstract_unix_socket_returns_clear_error_on_non_linux_targets() {
    let ep = parse_loopback_endpoint("localabstract:rune-inspect").expect("parse abstract");
    let err = InspectServer::bind_loopback(&ep, true, Arc::new(|| {}))
        .err()
        .expect("localabstract unsupported on non-linux/android");
    assert!(err.contains("Android and Linux"), "unexpected error: {err}");
}
