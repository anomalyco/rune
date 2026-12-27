#[cfg(any(unix, windows))]
#[test]
fn loopback_tcp_closes_on_http_csrf_and_invalid_utf8_without_dispatching_body() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use rune_json::{Value, json};

    use super::protocol::{ERR_PARSE, Method};
    use super::transport::InspectServer;
    use super::transport::loopback::LoopbackEndpoint;

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_bg = Arc::clone(&wakes);
    let ep = LoopbackEndpoint::Tcp("127.0.0.1:0".parse().unwrap());
    let server = InspectServer::bind_loopback(
        &ep,
        true,
        Arc::new(move || {
            wakes_bg.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .expect("bind loopback tcp");
    let addr = server.bound_tcp_addr().expect("bound tcp addr");

    let post_csrf = format!(
        "POST / HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Origin: https://evil.example\r\n\
         Content-Type: text/plain\r\n\
         Content-Length: 43\r\n\
         \r\n\
         {{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\"}}\n"
    );
    let payloads: &[(&str, &[u8])] = &[
        ("http-post-no-cors", post_csrf.as_bytes()),
        (
            "http-get",
            b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"hello\"}\n",
        ),
        (
            "http-options",
            b"OPTIONS / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"hello\"}\n",
        ),
        (
            "http2-preface",
            b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"hello\"}\n",
        ),
        (
            "invalid-utf8-tls-like",
            b"\x16\x03\x01\x00\x05\xff\xfe\n{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"hello\"}\n",
        ),
    ];

    for (label, payload) in payloads {
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .unwrap_or_else(|e| panic!("{label}: connect: {e}"));
        stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(3))).ok();
        stream.write_all(payload).ok();
        stream.flush().ok();

        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        let n1 = reader
            .read_line(&mut first)
            .unwrap_or_else(|e| panic!("{label}: read first line: {e}"));
        assert!(n1 > 0, "{label}: expected terminal error reply before disconnect");
        let err: Value = rune_json::parse_owned(&first)
            .unwrap_or_else(|e| panic!("{label}: invalid JSON reply {first:?}: {e}"));
        assert_eq!(err["error"]["code"], ERR_PARSE, "{label}: {err}");

        // Server must close immediately after the single error line (no header-by-header replies).
        let mut second = String::new();
        let n2 = reader.read_line(&mut second).unwrap_or(0);
        assert_eq!(n2, 0, "{label}: expected EOF after terminal error, got {second:?}");
        assert!(
            server.try_recv().is_none(),
            "{label}: HTTP/invalid-UTF8 payload must never dispatch a JSON-RPC request"
        );
    }
    assert_eq!(wakes.load(Ordering::SeqCst), 0, "rejected CSRF probes must not wake host");

    // Legitimate JSON-RPC clients still connect, recover from `{bad json`, and dispatch normally.
    let client = std::thread::spawn(move || {
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(3))).ok();
        let mut reader = BufReader::new(s.try_clone().expect("clone"));

        s.write_all(b"{bad json\n").expect("write bad json");
        let mut line = String::new();
        reader.read_line(&mut line).expect("read bad json err");
        let bad: Value = rune_json::parse_owned(&line).expect("json");
        assert_eq!(bad["error"]["code"], ERR_PARSE);

        s.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":77,\"method\":\"hello\"}\n")
            .expect("write hello");
        line.clear();
        reader.read_line(&mut line).expect("read hello");
        rune_json::parse_owned(&line).expect("hello json")
    });

    let deadline = crate::time::now() + Duration::from_secs(3);
    let incoming = loop {
        if let Some(req) = server.try_recv() {
            break req;
        }
        assert!(crate::time::now() < deadline, "timed out waiting for legitimate hello");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(matches!(incoming.request.method, Method::Hello));
    incoming.reply.send_ok(json!({ "ok": true }));

    let reply = client.join().expect("legitimate client finished");
    assert_eq!(reply["id"], 77);
    assert_eq!(reply["result"]["ok"], true);
}

#[cfg(unix)]
#[test]
fn unix_peer_uid_policy_defaults_and_authorization() {
    use super::transport::unix::{ANDROID_AID_ROOT, ANDROID_AID_SHELL, PeerUidPolicy};

    let app_uid = 10_123;
    assert!(PeerUidPolicy::SameUidOnly.allows(app_uid, app_uid));
    assert!(!PeerUidPolicy::SameUidOnly.allows(app_uid + 1, app_uid));
    assert!(!PeerUidPolicy::SameUidOnly.allows(ANDROID_AID_ROOT, app_uid));
    assert!(!PeerUidPolicy::SameUidOnly.allows(ANDROID_AID_SHELL, app_uid));
    assert!(!PeerUidPolicy::SameUidOnly.allows(u32::MAX, app_uid));

    assert!(PeerUidPolicy::AndroidAdbForward.allows(app_uid, app_uid));
    assert!(PeerUidPolicy::AndroidAdbForward.allows(ANDROID_AID_ROOT, app_uid));
    assert!(PeerUidPolicy::AndroidAdbForward.allows(ANDROID_AID_SHELL, app_uid));
    assert!(!PeerUidPolicy::AndroidAdbForward.allows(app_uid + 1, app_uid));
    assert!(!PeerUidPolicy::AndroidAdbForward.allows(1000, app_uid));
    assert!(!PeerUidPolicy::AndroidAdbForward.allows(9999, app_uid));
    assert!(!PeerUidPolicy::AndroidAdbForward.allows(u32::MAX, app_uid));

    #[cfg(target_os = "android")]
    assert_eq!(PeerUidPolicy::for_abstract_unix(), PeerUidPolicy::AndroidAdbForward);
    #[cfg(not(target_os = "android"))]
    assert_eq!(PeerUidPolicy::for_abstract_unix(), PeerUidPolicy::SameUidOnly);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn abstract_unix_enforces_peer_uid_and_blocks_http_csrf() {
    use std::io::{BufRead, BufReader, Write};
    #[cfg(target_os = "android")]
    use std::os::android::net::SocketAddrExt;
    #[cfg(target_os = "linux")]
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr as UnixSocketAddr, UnixListener, UnixStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use rune_json::Value;

    use super::protocol::ERR_PARSE;
    use super::transport::InspectServer;
    use super::transport::loopback::LoopbackEndpoint;
    use super::transport::native::LoopDoneSignal;
    use super::transport::unix::{PeerUidAuth, PeerUidPolicy, accept_loop, current_euid, peer_uid};

    // 1. Live `localabstract:` server rejects HTTP POST CSRF (e.g. via `adb forward`) on line 1.
    let csrf_name = format!("rune-insp-abs-csrf-{}", std::process::id());
    let server = InspectServer::bind_loopback(
        &LoopbackEndpoint::AbstractUnix(csrf_name.clone()),
        true,
        Arc::new(|| {}),
    )
    .expect("bind abstract unix");
    let csrf_addr = UnixSocketAddr::from_abstract_name(csrf_name.as_bytes()).expect("addr");
    let mut stream = UnixStream::connect_addr(&csrf_addr).expect("connect abstract");
    assert_eq!(peer_uid(&stream), Some(current_euid()));
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
    stream
        .write_all(
            b"POST / HTTP/1.1\r\nHost: 127.0.0.1:9222\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\"}\n",
        )
        .ok();
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    let n1 = reader.read_line(&mut first).expect("read first");
    assert!(n1 > 0);
    let err: Value = rune_json::parse_owned(&first).expect("json");
    assert_eq!(err["error"]["code"], ERR_PARSE);
    let mut second = String::new();
    assert_eq!(reader.read_line(&mut second).unwrap_or(0), 0);
    assert!(server.try_recv().is_none());
    drop(server);

    // 2. `accept_loop` immediately drops a peer whose `SO_PEERCRED` UID fails the policy.
    let auth_name = format!("rune-insp-abs-uid-{}", std::process::id());
    let auth_addr = UnixSocketAddr::from_abstract_name(auth_name.as_bytes()).expect("addr");
    let listener = UnixListener::bind_addr(&auth_addr).expect("bind abstract listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let (wake_rx, mut wake_tx) = UnixStream::pair().expect("wake pipe");
    let stopped = Arc::new(AtomicBool::new(false));
    let active_clients = Arc::new(AtomicUsize::new(0));
    let idle = Arc::new(AtomicBool::new(false));
    let inflight = Arc::new(AtomicUsize::new(0));
    let (req_tx, req_rx) = std::sync::mpsc::sync_channel(8);
    let (done, done_guard) = LoopDoneSignal::new();

    let wrong_uid = current_euid().wrapping_add(1);
    let stopped_bg = Arc::clone(&stopped);
    let active_bg = Arc::clone(&active_clients);
    let handle = std::thread::spawn(move || {
        accept_loop(
            listener,
            wake_rx,
            stopped_bg,
            done_guard,
            active_bg,
            idle,
            req_tx,
            Arc::new(|| {}),
            inflight,
            PeerUidAuth::with_expected_uid(PeerUidPolicy::SameUidOnly, wrong_uid),
        );
    });

    let mut rejected = UnixStream::connect_addr(&auth_addr).expect("connect mismatched uid");
    rejected.set_read_timeout(Some(Duration::from_secs(3))).ok();
    rejected
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\"}\n")
        .ok();
    let mut reply = String::new();
    let n = BufReader::new(rejected).read_line(&mut reply).unwrap_or(0);
    assert_eq!(n, 0, "mismatched SO_PEERCRED UID must be dropped with no reply, got {reply:?}");
    assert!(req_rx.try_recv().is_err(), "mismatched peer must never enqueue requests");
    assert_eq!(active_clients.load(Ordering::Acquire), 0);

    stopped.store(true, Ordering::Release);
    wake_tx.write_all(&[1]).ok();
    drop(wake_tx);
    done.join_bounded(handle, Duration::from_secs(2));
}
