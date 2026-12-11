use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::Value;

use crate::el::El;
use crate::platform::android::stack::PageStack;
use crate::platform::android::stack::inspect::{AndroidIntentEndpointSlot, PageStackInspect};
use crate::runtime::{AppDriver, Cx, Env, Runtime, RuntimeCore};
use crate::{App, AppSpec, WindowOptions, WindowSpec};

use super::mobile::{MobileInspectBridge, MobileInspectHost, MobileWindowSummary};
use super::protocol::{
    ERR_INPUT_DENIED, ERR_INVALID_REQUEST, ERR_PARSE, ERR_SHUTDOWN, ERR_STALE_REVISION,
    SUPPORTED_METHODS,
};
use super::query::AppearancePatch;
use super::transport::InspectServer;
use super::transport::loopback::{
    LoopbackEndpoint, MAX_ABSTRACT_SOCKET_NAME_BYTES, is_strict_loopback, parse_loopback_endpoint,
    resolve_mobile_inspect_endpoint,
};
use super::{MAX_REQUEST_BYTES, PROTOCOL_NAME, PROTOCOL_VERSION, TOOLING_DISABLED_ERROR};

struct WakeFlag {
    state: Mutex<bool>,
    cvar: Condvar,
}

impl WakeFlag {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(false),
            cvar: Condvar::new(),
        })
    }

    fn notify(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *guard = true;
        self.cvar.notify_all();
    }

    fn wait(&self, timeout: Duration) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (mut guard, _) = self
            .cvar
            .wait_timeout_while(guard, timeout, |woke| !*woke)
            .unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *guard, false)
    }
}

struct CounterApp {
    count: u32,
}

fn counter_view(s: &CounterApp, _cx: &mut Cx<CounterApp>) -> El {
    crate::col()
        .key("root")
        .size(360.0, 640.0)
        .child(
            crate::el()
                .key("inc")
                .size(120.0, 48.0)
                .on_press(|s: &mut CounterApp| s.count += 1)
                .child(crate::text("Tap me")),
        )
        .child(crate::text(format!("count:{}", s.count)).key("readout"))
}

struct MockMobileHost {
    rt: Runtime<CounterApp>,
    presented: Arc<AtomicU64>,
    redraw_requested: bool,
    shown: bool,
}

impl MockMobileHost {
    fn new() -> Self {
        let mut rt = Runtime::new(
            CounterApp { count: 0 },
            counter_view,
            (360.0, 640.0),
            Env::new(true, 2.0),
        );
        rt.set_window_key(Some("main"));
        let presented = Arc::new(AtomicU64::new(0));
        let mut host = Self {
            rt,
            presented,
            redraw_requested: false,
            shown: true,
        };
        host.step_frame();
        host
    }

    fn step_frame(&mut self) {
        self.redraw_requested = false;
        drop(self.rt.frame(1.0 / 60.0));
        self.presented.fetch_add(1, Ordering::AcqRel);
    }
}

impl MobileInspectHost for MockMobileHost {
    fn windows(&self) -> Vec<MobileWindowSummary> {
        vec![MobileWindowSummary {
            key: "main".to_owned(),
            shown: self.shown,
            presented_frame: self.presented.load(Ordering::Acquire),
            idle: self.is_idle("main"),
            input_denied: false,
        }]
    }

    fn with_rt<R>(&self, key: &str, f: impl FnOnce(&RuntimeCore) -> R) -> Option<R> {
        (key == "main").then(|| f(self.rt.core()))
    }

    fn with_rt_driver<R>(
        &mut self,
        key: &str,
        f: impl FnOnce(&mut RuntimeCore, &mut dyn AppDriver) -> R,
    ) -> Option<R> {
        if key != "main" {
            return None;
        }
        let (core, mut app) = self.rt.split_mut();
        Some(f(core, &mut app))
    }

    fn is_shown(&self, key: &str) -> bool {
        key == "main" && self.shown
    }

    fn presented_frame(&self, key: &str) -> u64 {
        if key == "main" {
            self.presented.load(Ordering::Acquire)
        } else {
            0
        }
    }

    fn is_idle(&self, key: &str) -> bool {
        if key != "main" {
            return false;
        }
        let core = self.rt.core();
        self.presented.load(Ordering::Acquire) > 0
            && !core.animating
            && !core.stale()
            && !core.has_pending_input()
            && !core.has_pending_frame_captures()
    }

    fn apply_appearance(&mut self, key: &str, patch: AppearancePatch) -> bool {
        if key != "main" {
            return false;
        }
        if let Some(scheme) = patch.scheme {
            let dark = matches!(scheme, super::query::WindowAppearanceScheme::Dark);
            self.rt.set_system_dark(dark);
        }
        if let Some(scale) = patch.text_scale {
            self.rt.set_system_text_scale(scale);
        }
        true
    }

    fn request_redraw(&mut self) {
        self.redraw_requested = true;
    }

    fn cancel_frame_captures(&mut self, error: crate::CaptureError) {
        let (core, mut app) = self.rt.split_mut();
        core.cancel_frame_captures(&mut app, error);
    }

    fn presented_counter(&self, key: &str) -> Option<Arc<AtomicU64>> {
        (key == "main").then(|| Arc::clone(&self.presented))
    }
}

fn send_rpc_line(
    writer: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    line: &str,
) -> Value {
    writer.write_all(line.as_bytes()).expect("write request");
    writer.write_all(b"\n").expect("write newline");
    writer.flush().expect("flush request");
    let mut resp = String::new();
    let n = reader.read_line(&mut resp).expect("read reply");
    assert!(n > 0, "expected JSON-RPC reply line before EOF");
    serde_json::from_str(&resp).unwrap_or_else(|e| panic!("invalid JSON reply {resp:?}: {e}"))
}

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
fn loopback_tcp_roundtrip_matches_desktop_vocabulary_and_enforces_size_cap() {
    let wake = WakeFlag::new();
    let wake_cb = Arc::clone(&wake);
    let ep = parse_loopback_endpoint("127.0.0.1:0").expect("ephemeral loopback");
    let mut bridge = MobileInspectBridge::bind(
        &ep,
        true,
        Arc::new(move || wake_cb.notify()),
        Some("main".to_owned()),
    )
    .expect("bind loopback inspect bridge");
    let addr = bridge.bound_tcp_addr().expect("bound tcp addr");
    assert!(is_strict_loopback(addr.ip()));

    let done = Arc::new(AtomicBool::new(false));
    let done_client = Arc::clone(&done);
    let wake_done = Arc::clone(&wake);

    let client = std::thread::spawn(move || {
        let mut writer = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .expect("connect loopback inspect socket");
        writer.set_read_timeout(Some(Duration::from_secs(5))).ok();
        writer.set_write_timeout(Some(Duration::from_secs(5))).ok();
        let mut reader = BufReader::new(writer.try_clone().expect("clone stream"));

        // 1. hello
        let hello = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":1,"method":"hello"}"#,
        );
        assert_eq!(hello["result"]["protocol"], PROTOCOL_NAME);
        assert_eq!(hello["result"]["version"], PROTOCOL_VERSION);
        assert_eq!(hello["result"]["transport"], "tcp-loopback");
        assert_eq!(hello["result"]["defaultWindow"], "main");
        let methods = hello["result"]["methods"].as_array().expect("methods list");
        for m in SUPPORTED_METHODS {
            assert!(
                methods.iter().any(|v| v.as_str() == Some(*m)),
                "hello missing desktop method {m}"
            );
        }

        // 2. windows & tree
        let tree = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":2,"method":"tree"}"#,
        );
        let rev0 = tree["result"]["revision"].as_u64().expect("revision");
        assert!(tree["result"]["tree"].to_string().contains("count:0"));

        // 3. find by key
        let found = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":3,"method":"find","params":{"key":"inc"}}"#,
        );
        assert_eq!(found["result"]["total"], 1);
        assert_eq!(found["result"]["matched"], true);

        // 4. desktop `--script` tap input with awaitFrame
        let tap = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":4,"method":"input","params":{"type":"tap","key":"inc","awaitFrame":true}}"#,
        );
        assert_eq!(tap["result"]["dispatched"], 1);
        assert_eq!(tap["result"]["presented"], true);

        // 5. wait for updated text + idle
        let waited = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":5,"method":"wait","params":{"text":"count:1","idle":true,"timeout":2}}"#,
        );
        assert_eq!(waited["result"]["matched"], true);

        // 6. tree.diff + revision-fenced semantic action (stale rejected, current succeeds)
        let diff = send_rpc_line(
            &mut writer,
            &mut reader,
            &format!(r#"{{"jsonrpc":"2.0","id":6,"method":"tree.diff","params":{{"sinceRevision":{rev0}}}}}"#),
        );
        let cur_rev = diff["result"]["revision"].as_u64().expect("current rev");
        let stale = send_rpc_line(
            &mut writer,
            &mut reader,
            &format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"action","params":{{"revision":{},"key":"inc","action":"click"}}}}"#,
                cur_rev.saturating_add(99)
            ),
        );
        assert_eq!(stale["error"]["code"], ERR_STALE_REVISION);

        let act = send_rpc_line(
            &mut writer,
            &mut reader,
            &format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"action","params":{{"revision":{cur_rev},"key":"inc","action":"click","awaitFrame":true}}}}"#
            ),
        );
        assert_eq!(act["result"]["dispatched"], true);
        assert_eq!(act["result"]["presented"], true);

        let waited2 = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":9,"method":"wait","params":{"text":"count:2","timeout":2}}"#,
        );
        assert_eq!(waited2["result"]["matched"], true);

        // 7. malformed JSON -> -32700
        let bad_json = send_rpc_line(&mut writer, &mut reader, "{not-valid-json");
        assert_eq!(bad_json["error"]["code"], ERR_PARSE);

        // 8. oversized line (> MAX_REQUEST_BYTES) -> -32600 and disconnect.
        // The server closes the socket as soon as the byte ceiling trips, so ignore BrokenPipe
        // on the tail of the oversized write and assert the -32600 reply still arrives.
        let mut oversized = vec![b'x'; MAX_REQUEST_BYTES + 64];
        oversized.push(b'
');
        writer.write_all(&oversized).ok();
        writer.flush().ok();
        let mut resp = String::new();
        let n = reader.read_line(&mut resp).expect("read oversized reply");
        assert!(n > 0, "expected -32600 reply before disconnect");
        let too_big: Value = serde_json::from_str(&resp).expect("parse oversized reply");
        assert_eq!(too_big["error"]["code"], ERR_INVALID_REQUEST);

        done_client.store(true, Ordering::Release);
        wake_done.notify();
    });

    let mut host = MockMobileHost::new();
    while !done.load(Ordering::Acquire) {
        let now = crate::time::now();
        drop(bridge.drain_requests(&mut host, now));
        if host.redraw_requested {
            host.step_frame();
        }
        bridge.poll_waits(&mut host, crate::time::now());
        if !done.load(Ordering::Acquire) {
            drop(wake.wait(Duration::from_millis(20)));
        }
    }

    client.join().expect("client thread finished cleanly");
    bridge.shutdown_with_host(&mut host);
}

#[test]
fn loopback_listener_shutdown_is_deterministic_and_cancels_pending_waits() {
    let wake = WakeFlag::new();
    let wake_cb = Arc::clone(&wake);
    let ep = parse_loopback_endpoint("127.0.0.1:0").expect("ephemeral loopback");
    let mut bridge = MobileInspectBridge::bind(
        &ep,
        true,
        Arc::new(move || wake_cb.notify()),
        Some("main".to_owned()),
    )
    .expect("bind bridge");
    let addr = bridge.bound_tcp_addr().expect("bound tcp addr");

    let client = std::thread::spawn(move || {
        let mut writer = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .expect("connect client");
        writer.set_read_timeout(Some(Duration::from_secs(5))).ok();
        writer.set_write_timeout(Some(Duration::from_secs(5))).ok();
        let mut reader = BufReader::new(writer.try_clone().expect("clone stream"));
        send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":42,"method":"wait","params":{"text":"never-appears","timeout":30}}"#,
        )
    });

    let mut host = MockMobileHost::new();
    // Wait until the `wait` request is parked on the bridge.
    let deadline = crate::time::now() + Duration::from_secs(2);
    while bridge.next_deadline().is_none() && crate::time::now() < deadline {
        drop(wake.wait(Duration::from_millis(20)));
        drop(bridge.drain_requests(&mut host, crate::time::now()));
    }
    assert!(bridge.next_deadline().is_some(), "wait request should be parked");

    // Shut down deterministically: parked wait cancels immediately with ERR_SHUTDOWN and listener closes.
    bridge.shutdown_with_host(&mut host);

    let reply = client.join().expect("client thread exited cleanly");
    assert_eq!(reply["id"], 42);
    assert_eq!(reply["error"]["code"], ERR_SHUTDOWN);

    // Subsequent connects must fail because the listener socket is closed.
    assert!(
        TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err(),
        "listener must not accept connections after shutdown"
    );
}

#[test]
fn android_page_stack_adapter_roundtrips_over_loopback_socket() {
    drop(crate::windows::take_opened());
    let wake = WakeFlag::new();
    let wake_stack = Arc::clone(&wake);
    let wake_bridge = Arc::clone(&wake);

    let mut stack = PageStack::new(Arc::new(move || wake_stack.notify()));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    let app = App::new(AppSpec::new(
        "MobileTest",
        (360.0, 640.0),
        || CounterApp { count: 0 },
        counter_view,
    ));
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
    drop(stack.step_top_frame(1.0 / 60.0));

    let ep = parse_loopback_endpoint("127.0.0.1:0").expect("ephemeral loopback");
    let mut bridge = MobileInspectBridge::bind(
        &ep,
        true,
        Arc::new(move || wake_bridge.notify()),
        None,
    )
    .expect("bind bridge");
    let addr = bridge.bound_tcp_addr().expect("bound tcp addr");

    let done = Arc::new(AtomicBool::new(false));
    let done_c = Arc::clone(&done);
    let wake_c = Arc::clone(&wake);
    let client = std::thread::spawn(move || {
        let mut writer = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .expect("connect");
        writer.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut reader = BufReader::new(writer.try_clone().expect("clone"));

        let tap = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"type":"tap","key":"inc","awaitFrame":true}}"#,
        );
        assert_eq!(tap["result"]["window"], "main");
        assert_eq!(tap["result"]["dispatched"], 1);
        assert_eq!(tap["result"]["presented"], true);

        let tree = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":2,"method":"tree"}"#,
        );
        assert!(tree["result"]["tree"].to_string().contains("count:1"));

        done_c.store(true, Ordering::Release);
        wake_c.notify();
    });

    while !done.load(Ordering::Acquire) {
        let now = crate::time::now();
        let redraw = {
            let mut adapter = PageStackInspect::new(&mut stack);
            drop(bridge.drain_requests(&mut adapter, now));
            adapter.redraw_requested
        };
        if redraw {
            drop(stack.step_top_frame(1.0 / 60.0));
        }
        {
            let mut adapter = PageStackInspect::new(&mut stack);
            bridge.poll_waits(&mut adapter, crate::time::now());
        }
        if !done.load(Ordering::Acquire) {
            drop(wake.wait(Duration::from_millis(20)));
        }
    }

    client.join().expect("android stack client joined");
    let mut adapter = PageStackInspect::new(&mut stack);
    bridge.shutdown_with_host(&mut adapter);
}

#[test]
fn android_page_stack_enforces_window_options_inspect_deny_input() {
    let wake = WakeFlag::new();
    let wake_stack = Arc::clone(&wake);
    let wake_bridge = Arc::clone(&wake);

    let mut stack = PageStack::new(Arc::new(move || wake_stack.notify()));
    stack.set_host_visible(true);
    stack.set_host_focused(true);

    let denied_app = App::new(AppSpec::new(
        "ReadOnly",
        (360.0, 640.0),
        || CounterApp { count: 0 },
        counter_view,
    ))
    .window_options(WindowOptions::default().inspect_deny_input(true));
    let allowed_spec = WindowSpec::new(
        "allowed",
        AppSpec::new(
            "Allowed",
            (360.0, 640.0),
            || CounterApp { count: 0 },
            counter_view,
        ),
    );
    stack.set_initial(vec![
        WindowSpec::from_app("denied", denied_app).into(),
        allowed_spec.into(),
    ]);
    {
        let mut adapter = PageStackInspect::new(&mut stack);
        assert!(adapter.input_denied("denied"));
        assert!(!adapter.input_denied("allowed"));
        assert!(
            adapter
                .with_rt_driver("denied", |rt, driver| {
                    _ = rt.frame(driver, 1.0 / 60.0);
                })
                .is_some()
        );
    }
    drop(stack.step_top_frame(1.0 / 60.0));

    let ep = parse_loopback_endpoint("127.0.0.1:0").expect("ephemeral loopback");
    let mut bridge = MobileInspectBridge::bind(
        &ep,
        true,
        Arc::new(move || wake_bridge.notify()),
        None,
    )
    .expect("bind bridge");
    let addr = bridge.bound_tcp_addr().expect("bound tcp addr");

    let done = Arc::new(AtomicBool::new(false));
    let done_c = Arc::clone(&done);
    let wake_c = Arc::clone(&wake);
    let client = std::thread::spawn(move || {
        let mut writer =
            TcpStream::connect_timeout(&addr, Duration::from_secs(2)).expect("connect");
        writer.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut reader = BufReader::new(writer.try_clone().expect("clone"));

        let wins = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":1,"method":"windows"}"#,
        );
        let list = wins["result"]["windows"].as_array().expect("windows array");
        let denied_win = list.iter().find(|w| w["key"] == "denied").expect("denied window");
        let allowed_win = list.iter().find(|w| w["key"] == "allowed").expect("allowed window");
        assert_eq!(denied_win["inputDenied"], true);
        assert_eq!(allowed_win["inputDenied"], false);

        // Read-only tree remains available on the denied window.
        let tree = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":2,"method":"tree","params":{"window":"denied"}}"#,
        );
        let rev = tree["result"]["revision"].as_u64().expect("denied revision");
        assert!(tree["result"]["tree"].to_string().contains("count:0"));

        // Direct input, semantic action, and cross-window SelectWindow batches targeting the
        // denied window are all rejected with ERR_INPUT_DENIED.
        let denied_tap = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":3,"method":"input","params":{"window":"denied","type":"tap","key":"inc","awaitFrame":true}}"#,
        );
        assert_eq!(denied_tap["error"]["code"], ERR_INPUT_DENIED);

        let denied_action = send_rpc_line(
            &mut writer,
            &mut reader,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"action","params":{{"window":"denied","revision":{rev},"key":"inc","action":"click","awaitFrame":true}}}}"#
            ),
        );
        assert_eq!(denied_action["error"]["code"], ERR_INPUT_DENIED);

        let denied_switch = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":5,"method":"input","params":{"window":"allowed","events":[{"t":0,"window":"denied","type":"tap","key":"inc"}]}}"#,
        );
        assert_eq!(denied_switch["error"]["code"], ERR_INPUT_DENIED);

        // Denied window state stayed untouched; allowed window still accepts input.
        let tree_after = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":6,"method":"tree","params":{"window":"denied"}}"#,
        );
        assert!(tree_after["result"]["tree"].to_string().contains("count:0"));

        let allowed_tap = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":7,"method":"input","params":{"window":"allowed","type":"tap","key":"inc","awaitFrame":true}}"#,
        );
        assert_eq!(allowed_tap["result"]["window"], "allowed");
        assert_eq!(allowed_tap["result"]["dispatched"], 1);
        assert_eq!(allowed_tap["result"]["presented"], true);

        let allowed_tree = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":8,"method":"tree","params":{"window":"allowed"}}"#,
        );
        assert!(allowed_tree["result"]["tree"].to_string().contains("count:1"));

        done_c.store(true, Ordering::Release);
        wake_c.notify();
    });

    while !done.load(Ordering::Acquire) {
        let now = crate::time::now();
        let redraw = {
            let mut adapter = PageStackInspect::new(&mut stack);
            drop(bridge.drain_requests(&mut adapter, now));
            adapter.redraw_requested
        };
        if redraw {
            drop(stack.step_top_frame(1.0 / 60.0));
        }
        {
            let mut adapter = PageStackInspect::new(&mut stack);
            bridge.poll_waits(&mut adapter, crate::time::now());
        }
        if !done.load(Ordering::Acquire) {
            drop(wake.wait(Duration::from_millis(20)));
        }
    }

    client.join().expect("android inspect_deny_input client joined");
    let mut adapter = PageStackInspect::new(&mut stack);
    bridge.shutdown_with_host(&mut adapter);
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

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn abstract_unix_socket_roundtrips_and_shuts_down_cleanly() {
    #[cfg(target_os = "android")]
    use std::os::android::net::SocketAddrExt;
    #[cfg(target_os = "linux")]
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr as UnixSocketAddr, UnixStream};

    let wake = WakeFlag::new();
    let wake_cb = Arc::clone(&wake);
    let name = format!("rune-inspect-abs-test-{}", std::process::id());
    let ep = parse_loopback_endpoint(&format!("localabstract:{name}")).expect("abstract ep");
    let mut bridge = MobileInspectBridge::bind(
        &ep,
        true,
        Arc::new(move || wake_cb.notify()),
        Some("main".to_owned()),
    )
    .expect("bind abstract unix socket");

    let done = Arc::new(AtomicBool::new(false));
    let done_c = Arc::clone(&done);
    let wake_c = Arc::clone(&wake);
    let name_c = name.clone();
    let client = std::thread::spawn(move || {
        let addr = UnixSocketAddr::from_abstract_name(name_c.as_bytes()).expect("abstract addr");
        let mut writer = UnixStream::connect_addr(&addr).expect("connect abstract socket");
        writer.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut reader = BufReader::new(writer.try_clone().expect("clone"));
        writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\"}\n")
            .expect("write");
        writer.flush().expect("flush");
        let mut line = String::new();
        reader.read_line(&mut line).expect("read");
        let resp: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(resp["result"]["transport"], "unix-abstract");
        done_c.store(true, Ordering::Release);
        wake_c.notify();
    });

    let mut host = MockMobileHost::new();
    while !done.load(Ordering::Acquire) {
        drop(bridge.drain_requests(&mut host, crate::time::now()));
        if !done.load(Ordering::Acquire) {
            drop(wake.wait(Duration::from_millis(20)));
        }
    }
    client.join().expect("abstract client joined");
    bridge.shutdown_with_host(&mut host);

    let addr = UnixSocketAddr::from_abstract_name(name.as_bytes()).expect("abstract addr");
    assert!(
        UnixStream::connect_addr(&addr).is_err(),
        "abstract unix listener must close on shutdown"
    );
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