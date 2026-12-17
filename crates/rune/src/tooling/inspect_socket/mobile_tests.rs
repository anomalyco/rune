use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rune_json::Value;

use crate::el::El;
use crate::platform::android::stack::PageStack;
use crate::platform::android::stack::inspect::PageStackInspect;
use crate::runtime::{AppDriver, Cx, Env, Runtime, RuntimeCore};
use crate::{App, AppSpec, WindowOptions, WindowSpec};

use super::mobile::{MobileInspectBridge, MobileInspectHost, MobileWindowSummary};
use super::protocol::{
    ERR_INPUT_DENIED, ERR_INVALID_REQUEST, ERR_PARSE, ERR_SHUTDOWN, ERR_STALE_REVISION,
    SUPPORTED_METHODS,
};
use super::query::{AppearancePatch, WindowAppearanceScheme};

const _: () = {
    use crate::runtime::tooling_hooks::mobile_inspect::{
        MobileAppearancePatch, MobileInspectTarget,
    };

    impl MobileInspectHost for PageStackInspect<'_> {
        fn windows(&self) -> Vec<MobileWindowSummary> {
            MobileInspectTarget::windows(self)
                .into_iter()
                .map(|w| MobileWindowSummary {
                    key: w.key,
                    shown: w.shown,
                    presented_frame: w.presented_frame,
                    idle: w.idle,
                    input_denied: w.input_denied,
                })
                .collect()
        }

        fn with_rt<R>(&self, key: &str, f: impl FnOnce(&RuntimeCore) -> R) -> Option<R> {
            let mut f = Some(f);
            let mut out = None;
            MobileInspectTarget::with_rt_dyn(self, key, &mut |rt| {
                if let Some(func) = f.take() {
                    out = Some(func(rt));
                }
            });
            out
        }

        fn with_rt_driver<R>(
            &mut self,
            key: &str,
            f: impl FnOnce(&mut RuntimeCore, &mut dyn AppDriver) -> R,
        ) -> Option<R> {
            let mut f = Some(f);
            let mut out = None;
            MobileInspectTarget::with_rt_driver_dyn(self, key, &mut |rt, driver| {
                if let Some(func) = f.take() {
                    out = Some(func(rt, driver));
                }
            });
            out
        }

        fn is_shown(&self, key: &str) -> bool {
            MobileInspectTarget::is_shown(self, key)
        }

        fn presented_frame(&self, key: &str) -> u64 {
            MobileInspectTarget::presented_frame(self, key)
        }

        fn is_idle(&self, key: &str) -> bool {
            MobileInspectTarget::is_idle(self, key)
        }

        fn input_denied(&self, key: &str) -> bool {
            MobileInspectTarget::input_denied(self, key)
        }

        fn apply_appearance(&mut self, key: &str, patch: AppearancePatch) -> bool {
            MobileInspectTarget::apply_appearance(
                self,
                key,
                MobileAppearancePatch {
                    scheme: patch.scheme.map(WindowAppearanceScheme::to_color_scheme),
                    prefer: patch.prefer,
                    text_scale: patch.text_scale,
                },
            )
        }

        fn request_redraw(&mut self) {
            MobileInspectTarget::request_redraw(self);
        }

        fn cancel_frame_captures(&mut self, error: crate::CaptureError) {
            MobileInspectTarget::cancel_frame_captures(self, error);
        }

        fn presented_counter(&self, key: &str) -> Option<Arc<AtomicU64>> {
            MobileInspectTarget::presented_counter(self, key)
        }
    }
};
use super::transport::loopback::{is_strict_loopback, parse_loopback_endpoint};
use super::{MAX_REQUEST_BYTES, PROTOCOL_NAME, PROTOCOL_VERSION};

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

/// Signals completion and wakes the host loop even if the client thread panics.
struct DoneGuard {
    done: Arc<AtomicBool>,
    wake: Arc<WakeFlag>,
}

impl DoneGuard {
    fn new(done: Arc<AtomicBool>, wake: Arc<WakeFlag>) -> Self {
        Self { done, wake }
    }
}

impl Drop for DoneGuard {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        self.wake.notify();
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
        let _ = self.rt.frame(1.0 / 60.0);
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
    rune_json::parse_owned(&resp).unwrap_or_else(|e| panic!("invalid JSON reply {resp:?}: {e}"))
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
        let _done_guard = DoneGuard::new(done_client, wake_done);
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

        // 4. desktop `--script` tap input with awaitFrame ("tap" expands to Move, Down, Up)
        let tap = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":4,"method":"input","params":{"type":"tap","key":"inc","awaitFrame":true}}"#,
        );
        assert_eq!(tap["result"]["dispatched"], 3);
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
        oversized.push(b'\n');
        writer.write_all(&oversized).ok();
        writer.flush().ok();
        let mut resp = String::new();
        let n = reader.read_line(&mut resp).expect("read oversized reply");
        assert!(n > 0, "expected -32600 reply before disconnect");
        let too_big: Value = rune_json::parse_owned(&resp).expect("parse oversized reply");
        assert_eq!(too_big["error"]["code"], ERR_INVALID_REQUEST);

    });

    let mut host = MockMobileHost::new();
    let deadline = crate::time::now() + Duration::from_secs(10);
    while !done.load(Ordering::Acquire) && !client.is_finished() && crate::time::now() < deadline {
        let now = crate::time::now();
        let _ = bridge.drain_requests(&mut host, now);
        if host.redraw_requested {
            host.step_frame();
        }
        bridge.poll_waits(&mut host, crate::time::now());
        if !done.load(Ordering::Acquire) && !client.is_finished() {
            let _ = wake.wait(Duration::from_millis(20));
        }
    }

    assert!(done.load(Ordering::Acquire) || client.is_finished(), "loopback client timed out");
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
        let _ = wake.wait(Duration::from_millis(20));
        let _ = bridge.drain_requests(&mut host, crate::time::now());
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
    let _ = stack.step_top_frame(1.0 / 60.0);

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
        let _done_guard = DoneGuard::new(done_c, wake_c);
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
        assert_eq!(tap["result"]["dispatched"], 3);
        assert_eq!(tap["result"]["presented"], true);

        let tree = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":2,"method":"tree"}"#,
        );
        assert!(tree["result"]["tree"].to_string().contains("count:1"));
    });

    let deadline = crate::time::now() + Duration::from_secs(10);
    while !done.load(Ordering::Acquire) && !client.is_finished() && crate::time::now() < deadline {
        let now = crate::time::now();
        let redraw = {
            let mut adapter = PageStackInspect::new(&mut stack);
            let _ = bridge.drain_requests(&mut adapter, now);
            adapter.redraw_requested
        };
        if redraw {
            let _ = stack.step_top_frame(1.0 / 60.0);
        }
        {
            let mut adapter = PageStackInspect::new(&mut stack);
            bridge.poll_waits(&mut adapter, crate::time::now());
        }
        if !done.load(Ordering::Acquire) && !client.is_finished() {
            let _ = wake.wait(Duration::from_millis(20));
        }
    }

    assert!(done.load(Ordering::Acquire) || client.is_finished(), "android stack client timed out");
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
    let _ = stack.step_top_frame(1.0 / 60.0);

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
        let _done_guard = DoneGuard::new(done_c, wake_c);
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
        assert_eq!(allowed_tap["result"]["dispatched"], 3);
        assert_eq!(allowed_tap["result"]["presented"], true);

        let allowed_tree = send_rpc_line(
            &mut writer,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":8,"method":"tree","params":{"window":"allowed"}}"#,
        );
        assert!(allowed_tree["result"]["tree"].to_string().contains("count:1"));
    });

    let deadline = crate::time::now() + Duration::from_secs(10);
    while !done.load(Ordering::Acquire) && !client.is_finished() && crate::time::now() < deadline {
        let now = crate::time::now();
        let redraw = {
            let mut adapter = PageStackInspect::new(&mut stack);
            let _ = bridge.drain_requests(&mut adapter, now);
            adapter.redraw_requested
        };
        if redraw {
            let _ = stack.step_top_frame(1.0 / 60.0);
        }
        {
            let mut adapter = PageStackInspect::new(&mut stack);
            bridge.poll_waits(&mut adapter, crate::time::now());
        }
        if !done.load(Ordering::Acquire) && !client.is_finished() {
            let _ = wake.wait(Duration::from_millis(20));
        }
    }

    assert!(
        done.load(Ordering::Acquire) || client.is_finished(),
        "android inspect_deny_input client timed out"
    );
    client.join().expect("android inspect_deny_input client joined");
    let mut adapter = PageStackInspect::new(&mut stack);
    bridge.shutdown_with_host(&mut adapter);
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
        let _done_guard = DoneGuard::new(done_c, wake_c);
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
        let resp: Value = rune_json::parse_owned(&line).expect("json");
        assert_eq!(resp["result"]["transport"], "unix-abstract");
    });

    let mut host = MockMobileHost::new();
    let deadline = crate::time::now() + Duration::from_secs(10);
    while !done.load(Ordering::Acquire) && !client.is_finished() && crate::time::now() < deadline {
        let _ = bridge.drain_requests(&mut host, crate::time::now());
        if !done.load(Ordering::Acquire) && !client.is_finished() {
            let _ = wake.wait(Duration::from_millis(20));
        }
    }
    assert!(done.load(Ordering::Acquire) || client.is_finished(), "abstract client timed out");
    client.join().expect("abstract client joined");
    bridge.shutdown_with_host(&mut host);

    let addr = UnixSocketAddr::from_abstract_name(name.as_bytes()).expect("abstract addr");
    assert!(
        UnixStream::connect_addr(&addr).is_err(),
        "abstract unix listener must close on shutdown"
    );
}
